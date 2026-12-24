"""A/B 兩側切換前的程序、端點、鎖與裝置釋放確認。

若 PTY 持有者遭 SIGKILL、而 PTY master 仍保持開啟，核心可能留下 TIOCEXCL：
後續 open 仍回 EBUSY，但 `/proc/locks` 沒有 flock 記錄，程序掃描也找不到持有者。
此狀況必須判為 held；先關閉殘留的 PTY master，或對該 session 重新 attach，再重跑釋放檢查。

POSIX 下 root 或具 CAP_SYS_ADMIN 有效能力時，TIOCEXCL 不能單獨證明釋放；改查 TIOCGEXCL 與 flock。
此分支尚未實測驗證，故在 `ROOT_DEVICE_PROBE_VERIFIED` 啟用前，沒有持有證據時回 unknown。
"""

from __future__ import annotations

import errno
import ipaddress
import json
import math
import ntpath
import os
import posixpath
import re
import socket
import stat
import struct
import sys
import time
from array import array
from dataclasses import dataclass
from pathlib import Path
from typing import TYPE_CHECKING, Callable, Mapping, Protocol, Sequence
from urllib.parse import urlsplit

from . import python_launcher
from .proc import Runner, run_cmd
from .reason_codes import HarnessError

if TYPE_CHECKING:
    from .ab_manifest import ReleaseSpec


# 被排除程序的理由。
# - EXCLUDE_STARTED_BEFORE_RUN：exe 讀不到、啟動時間早於本次 run（2026-12-01 編排者裁決）。
# - EXCLUDE_UID_SWITCHED：exe 讀不到，real UID 等於本工具 UID、其餘三個 UID 都不同，且受測映像已確認沒有
#   setuid／setgid 位元與 file capability（2026-12-23 編排者裁決）；四個 UID 一併記入證據。
EXCLUDE_STARTED_BEFORE_RUN = "started_before_run"
EXCLUDE_UID_SWITCHED = "uid_switched_image_verified"


@dataclass(frozen=True)
class ExcludedProcess:
    pid: int
    comm: str
    starttime: int
    # real、effective、saved、fs UID；只有 EXCLUDE_UID_SWITCHED 的排除項帶這個欄位。
    uids: tuple[int, int, int, int] | None = None
    reason: str = EXCLUDE_STARTED_BEFORE_RUN


@dataclass(frozen=True)
class ExeScan:
    pids: tuple[int, ...]
    excluded: tuple[ExcludedProcess, ...]


@dataclass(frozen=True)
class PreStopSnapshot:
    daemon_pid: int | None
    descendant_pids: tuple[int, ...]
    match_paths: tuple[str, ...]
    endpoints: tuple[str, ...]
    device_paths: tuple[str, ...]
    lock_paths: tuple[str, ...]
    captured_at: float
    evidence_gaps: tuple[str, ...] = ()
    not_before: int | None = None
    # 受測映像已確認沒有 setuid／setgid 位元與 file capability（2026-12-23 編排者裁決）；預設未確認。
    image_checked: bool = False


@dataclass(frozen=True)
class CheckOutcome:
    name: str
    target: str
    status: str
    detail: str

    def __post_init__(self) -> None:
        if self.name not in _CHECK_NAMES:
            raise ValueError(f"unsupported release check name: {self.name!r}")
        if self.status not in _CHECK_STATUSES:
            raise ValueError(f"unsupported release check status: {self.status!r}")


@dataclass(frozen=True)
class ReleaseResult:
    released: bool
    checks: tuple[CheckOutcome, ...]
    elapsed_s: float


class ReleaseProbe(Protocol):
    def pid_alive(self, pid: int) -> bool | None: ...

    def descendants(self, pid: int) -> tuple[int, ...] | None: ...

    def pids_by_exe(self, match_paths: Sequence[str]) -> tuple[int, ...] | None: ...

    def scan_by_exe(
        self, match_paths: Sequence[str], *, not_before: int | None, image_checked: bool = False,
    ) -> ExeScan | None: ...

    def process_images(self, pid: int) -> tuple[str, ...] | None: ...

    def endpoint_connectable(self, endpoint: str) -> bool | None: ...

    def lock_acquirable(self, path: str) -> bool | None: ...

    def device_holders(self, path: str) -> tuple[tuple[int, ...], int] | None: ...

    def device_exclusive_open(self, path: str) -> bool | None: ...


_CHECK_NAMES = frozenset(
    {"daemon_pid", "descendant", "leaked_daemon", "endpoint", "lock", "device_holders", "device_exclusive"}
)
_CHECK_STATUSES = frozenset({"released", "held", "unknown"})
_COM_PATH = re.compile(r"(?:\\\\\.\\)?COM[1-9][0-9]*", re.IGNORECASE)

# 前提證據：Python 由 tests/test_stage0_uart_exclusive.py::test_close_clears_tiocexcl_reopen_with_master_open
#（close 先 TIOCNXCL 再 LOCK_UN）與 ::test_external_open_without_flock_is_rejected 鎖定；Rust 由
# crates/sw-pal/tests/serial_posix_process.rs::cap_posix_pty__holder_exit_releases_flock_excl_persists_while_master_open
# 及 crates/sw-pal/src/serial/posix.rs 的 open→flock→TIOCEXCL 序鎖定。
PRODUCT_DEVICE_FLOCK = True
# 目前沒有 root 或具 CAP_SYS_ADMIN 的實測環境；只有受控反例，故驗證前該分支不可判 released。
ROOT_DEVICE_PROBE_VERIFIED = False
TIOCGEXCL = 0x80045440
# 掃描不明時的重查間隔與上限：剛好正在結束的行程會讓單次掃描不明，下一刻就消失。
SCAN_SETTLE_POLL_S = 0.2
SCAN_SETTLE_TIMEOUT_S = 10.0


def _unique(values: Sequence[str]) -> tuple[str, ...]:
    """保留首次出現順序，只移除重複值；路徑驗證由呼叫端負責。"""
    unique: list[str] = []
    for value in values:
        if value not in unique:
            unique.append(value)
    return tuple(unique)


def _clean_path(value: object) -> bool:
    return (
        isinstance(value, str)
        and bool(value)
        and "~" not in value
        and "{" not in value
        and "}" not in value
    )


def _absolute_path(value: object) -> bool:
    return _clean_path(value) and (posixpath.isabs(value) or ntpath.isabs(value))


def _valid_lock_path(value: object) -> bool:
    return _absolute_path(value)


def _valid_unix_path(value: str) -> bool:
    path = value[len("unix://") :] if value.startswith("unix://") else value
    return _absolute_path(path)


def _valid_endpoint(value: object) -> bool:
    if not _clean_path(value):
        return False
    assert isinstance(value, str)
    if value.startswith("unix://") or (posixpath.isabs(value) or ntpath.isabs(value)):
        return _valid_unix_path(value)
    try:
        parsed = urlsplit(value)
        hostname = parsed.hostname
        port = parsed.port
    except ValueError:
        return False
    if parsed.scheme.lower() != "tcp" or not hostname:
        return False
    if parsed.username is not None or parsed.password is not None or parsed.path or parsed.query or parsed.fragment:
        return False
    if port is None or not 1 <= port <= 65535:
        return False
    try:
        ipaddress.ip_address(hostname)
    except ValueError:
        return False
    return True


def _valid_device_path(value: object) -> bool:
    if not _clean_path(value):
        return False
    assert isinstance(value, str)
    return bool(_COM_PATH.fullmatch(value) or posixpath.isabs(value) or ntpath.isabs(value))


def _windows_lock_path_has_drive(path: str) -> bool:
    """Windows 實際開鎖前要求磁碟機或帶 server/share 的 UNC 根。"""
    drive, _ = ntpath.splitdrive(path)
    if not drive:
        return False
    if drive.startswith(("\\\\", "//")):
        parts = [part for part in re.split(r"[\\/]+", drive.lstrip("\\/")) if part]
        return len(parts) >= 2
    return True


def _validate_launch_paths(paths: Sequence[str | Path], *, context: str) -> None:
    """拒絕會切換身分的 POSIX 啟動映像與 Linux 檔案 capability。"""
    if os.name == "nt":
        return
    for candidate in paths:
        path = Path(candidate)
        try:
            mode = path.stat().st_mode
        except FileNotFoundError:
            continue
        except OSError as exc:
            raise _release_unconfirmed(f"無法確認啟動鏈 {context} 的 setuid/setgid 位元：{path}: {exc}") from exc
        if mode & (stat.S_ISUID | stat.S_ISGID):
            raise _release_unconfirmed(f"啟動鏈 {context} 帶有 setuid/setgid 位元，無法安全排除 UID 切換：{path}")

        if not sys.platform.startswith("linux"):
            continue
        getxattr = getattr(os, "getxattr", None)
        if getxattr is None:
            continue
        try:
            getxattr(path, "security.capability")
        except OSError as exc:
            absent_or_unsupported = {
                getattr(errno, "ENODATA", 61),
                getattr(errno, "ENOTSUP", 95),
                getattr(errno, "EOPNOTSUPP", 95),
            }
            if exc.errno in absent_or_unsupported:
                continue
            raise _release_unconfirmed(
                f"無法確認啟動鏈 {context} 的 security.capability：{path}: {exc}"
            ) from exc
        except Exception as exc:
            raise _release_unconfirmed(
                f"無法確認啟動鏈 {context} 的 security.capability：{path}: {exc}"
            ) from exc
        raise _release_unconfirmed(f"啟動鏈 {context} 帶有 security.capability，無法安全排除 UID 切換：{path}")


def launch_images_verified(paths: Sequence[str | Path]) -> bool:
    """受測映像都存在，且確認沒有 setuid／setgid 位元與 file capability 才回 True（2026-12-23 編排者裁決）。

    比 `_validate_launch_paths` 嚴格：後者遇到不存在的路徑會略過、沒有 `os.getxattr` 時略過 capability 檢查，
    那些情況只代表「沒發現問題」；排除 setuid 執行中的程序需要「已確認」，所以映像不存在、非 Linux、
    沒有 `os.getxattr`、xattr 讀取失敗（`ENODATA`／`ENOTSUP`／`EOPNOTSUPP` 以外）都回 False。
    檔案系統不支援 xattr（`ENOTSUP`）時 capability 不可能存在，與啟動鏈檢查同樣視為沒有。
    本函式不拋例外；False 等同「映像檢查沒做或結果不明」。
    """
    if os.name == "nt" or not sys.platform.startswith("linux"):
        return False
    if getattr(os, "getxattr", None) is None:
        return False
    try:
        images = tuple(paths)
        if not images:
            return False
        for candidate in images:
            if not isinstance(candidate, (str, os.PathLike)) or not os.fspath(candidate):
                return False
            Path(candidate).stat()
        _validate_launch_paths(images, context="leaked_daemon scan")
    except (OSError, HarnessError, TypeError, ValueError):
        return False
    return True


def _strip_deleted(path: str) -> str:
    suffix = " (deleted)"
    return path[: -len(suffix)] if path.endswith(suffix) else path


def _status(value: object, *, true_status: str, false_status: str) -> str:
    if value is True:
        return true_status
    if value is False:
        return false_status
    return "unknown"


def _safe_probe(probe: ReleaseProbe, method: str, *args: object, **kwargs: object) -> object:
    """把平台探測例外收斂成 unknown，避免例外被誤當成資源已釋放。"""
    try:
        return getattr(probe, method)(*args, **kwargs)
    except Exception:
        return None


def _pid_values(value: object) -> tuple[int, ...] | None:
    """驗證程序探測結果只包含正整數 PID。"""
    if not isinstance(value, (tuple, list, set)):
        return None
    pids: set[int] = set()
    for pid in value:
        if not isinstance(pid, int) or isinstance(pid, bool) or pid <= 0:
            return None
        pids.add(pid)
    return tuple(sorted(pids))


def _valid_not_before(value: object) -> bool:
    return value is None or (isinstance(value, int) and not isinstance(value, bool) and value >= 0)


def _valid_uid_quad(value: object) -> bool:
    """real、effective、saved、fs 四個非負整數 UID，且 real 與其餘三個都不同。"""
    if not isinstance(value, tuple) or len(value) != 4:
        return False
    if any(not isinstance(uid, int) or isinstance(uid, bool) or uid < 0 for uid in value):
        return False
    return value[0] not in value[1:]


def excluded_audit_suffix(item: ExcludedProcess) -> str:
    """suite 稽核紀錄用：setuid 排除項的四個 UID 與理由；舊式排除項沒有後綴。"""
    if item.uids is None:
        return ""
    return f" uids={','.join(str(uid) for uid in item.uids)} reason={item.reason}"


def validate_exe_scan(
    value: object, *, not_before: int | None, image_checked: bool = False,
) -> ExeScan | None:
    """驗證程序掃描與排除證據，供 T4 與 L1.5 共用。

    EXCLUDE_UID_SWITCHED 的排除項只在映像檢查已通過（`image_checked` 為 True）時接受，不看啟動時間；
    其餘排除項照舊要求啟動時間早於 `not_before`。
    """
    if not isinstance(value, ExeScan) or not _valid_not_before(not_before):
        return None
    pids = _pid_values(value.pids)
    excluded = value.excluded
    if pids is None or not isinstance(excluded, Sequence) or isinstance(excluded, (str, bytes, bytearray)):
        return None
    checked_excluded: list[ExcludedProcess] = []
    for entry in excluded:
        if not isinstance(entry, ExcludedProcess):
            return None
        if (not isinstance(entry.pid, int) or isinstance(entry.pid, bool) or entry.pid <= 0
                or not isinstance(entry.comm, str)
                or not isinstance(entry.starttime, int) or isinstance(entry.starttime, bool) or entry.starttime < 0):
            return None
        if entry.reason == EXCLUDE_UID_SWITCHED:
            if image_checked is not True or not _valid_uid_quad(entry.uids):
                return None
        elif entry.reason == EXCLUDE_STARTED_BEFORE_RUN:
            if entry.uids is not None or not_before is None or entry.starttime >= not_before:
                return None
        else:
            return None
        checked_excluded.append(entry)
    return ExeScan(pids=pids, excluded=tuple(checked_excluded))


def settled_exe_scan(
    probe: ReleaseProbe,
    match_paths: Sequence[str],
    *,
    not_before: int | None,
    image_checked: bool = False,
    clock: Callable[[], float] | None = None,
    sleep: Callable[[float], None] | None = None,
) -> ExeScan | None:
    """給只掃一次的呼叫端：結果不明才重查，逾時仍不明回 None。

    得到有效結果就回傳，不論有沒有殘留；不得為了等殘留消失而重查。
    `image_checked` 是呼叫端對受測映像做的檢查結果（見 `launch_images_verified`），原樣交給每一次掃描與驗證；
    沒傳等同映像檢查沒做。
    """
    clock = clock or time.monotonic
    sleep = sleep or time.sleep
    deadline: float | None = None
    while True:
        raw_scan = _safe_probe(
            probe, "scan_by_exe", match_paths, not_before=not_before, image_checked=image_checked is True,
        )
        scan = validate_exe_scan(raw_scan, not_before=not_before, image_checked=image_checked is True)
        if scan is not None:
            return scan
        now = clock()
        if deadline is None:
            deadline = now + SCAN_SETTLE_TIMEOUT_S
        remaining = deadline - now
        # 容差吸收浮點累加誤差，避免在期限上多查一次。
        if remaining <= 1e-9:
            return None
        sleep(min(SCAN_SETTLE_POLL_S, remaining))


def boot_ticks_now() -> int | None:
    """以 /proc stat 使用的 boot-relative clock ticks 取得目前時間。"""
    try:
        clock_id = time.CLOCK_BOOTTIME
        seconds = time.clock_gettime(clock_id)
        ticks_per_second = os.sysconf("SC_CLK_TCK")
        if (not isinstance(seconds, (int, float)) or isinstance(seconds, bool)
                or not math.isfinite(float(seconds)) or seconds < 0):
            return None
        if (not isinstance(ticks_per_second, int) or isinstance(ticks_per_second, bool)
                or ticks_per_second <= 0):
            return None
        ticks = float(seconds) * ticks_per_second
        if not math.isfinite(ticks):
            return None
        return math.floor(ticks)
    except Exception:
        return None


class PosixProbe:
    """以 procfs、Unix/TCP socket、flock 與 fd 掃描觀測 POSIX 資源。"""

    _PROC_ROOT = "/proc"
    _MOUNTINFO = "/proc/self/mountinfo"
    _SOCKET_TIMEOUT_S = 0.5

    def __init__(self) -> None:
        # 綁定至實例，讓測試能替換單一探測器的系統呼叫，不影響 pytest 全域狀態。
        self._open = os.open
        self._close = os.close
        self._geteuid = getattr(os, "geteuid", lambda: -1)
        self._getuid = getattr(os, "getuid", lambda: -1)
        self._cap_eff = self._read_cap_eff
        self._ioctl = self._call_ioctl
        self._flock = self._call_flock
        self._kill = os.kill

    def _read_cap_eff(self) -> int | None:
        """讀取本程序的有效 capability bitset；無法確認時回傳 None。"""
        try:
            lines = Path(self._PROC_ROOT, "self", "status").read_text(encoding="utf-8").splitlines()
        except (OSError, UnicodeError):
            return None
        values = [line.partition(":")[2].strip() for line in lines if line.startswith("CapEff:")]
        if len(values) != 1 or not re.fullmatch(r"[0-9a-fA-F]+", values[0]):
            return None
        try:
            return int(values[0], 16)
        except ValueError:
            return None

    @staticmethod
    def _status_uids(proc_dir: str) -> tuple[int, int, int, int] | None:
        """讀取程序 status 的 real、effective、saved 與 fs UID。"""
        try:
            lines = Path(proc_dir, "status").read_text(encoding="utf-8").splitlines()
        except (OSError, UnicodeError):
            return None
        rows = [line.split() for line in lines if line.startswith("Uid:")]
        if len(rows) != 1 or len(rows[0]) != 5:
            return None
        try:
            values = [int(value, 10) for value in rows[0][1:]]
        except ValueError:
            return None
        if any(value < 0 for value in values):
            return None
        return values[0], values[1], values[2], values[3]

    @staticmethod
    def _call_ioctl(fd: int, request: int, arg: object = 0, mutate: bool = True) -> object:
        import fcntl

        return fcntl.ioctl(fd, request, arg, mutate)

    @staticmethod
    def _call_flock(fd: int, operation: int) -> None:
        import fcntl

        fcntl.flock(fd, operation)

    @staticmethod
    def _is_script_interpreter(path: str | None) -> bool:
        if not path:
            return False
        basename = os.path.basename(path).casefold()
        return basename.startswith(("python", "pypy"))

    def _proc_scans_available(self) -> bool | None:
        if not os.path.isdir(self._PROC_ROOT):
            return None
        try:
            lines = Path(self._MOUNTINFO).read_text(encoding="utf-8").splitlines()
        except (OSError, UnicodeError):
            return None
        for line in lines:
            halves = line.split(" - ", 1)
            if len(halves) != 2:
                continue
            before, after = halves
            pre_fields = before.split()
            post_fields = after.split()
            if len(pre_fields) < 6 or len(post_fields) < 3 or post_fields[0] != "proc":
                continue
            options = ",".join((pre_fields[5], post_fields[2])).split(",")
            for option in options:
                if option.startswith("hidepid=") and option.partition("=")[2].lower() not in {"0", "off"}:
                    return False
        return True

    def _read_stat(self, pid: int) -> tuple[str, int] | None:
        """讀取 proc stat 的 state 與 parent PID；程序消失時回傳 None。"""
        try:
            raw = (Path(self._PROC_ROOT) / str(pid) / "stat").read_bytes().decode(
                "utf-8", errors="replace"
            )
        except (FileNotFoundError, ProcessLookupError):
            return None
        except PermissionError:
            raise
        except OSError:
            raise
        close = raw.rfind(")")
        if close < 0:
            raise ValueError("proc stat 格式無效")
        fields = raw[close + 1 :].split()
        if len(fields) < 2:
            raise ValueError("proc stat 欄位不足")
        return fields[0], int(fields[1])

    @staticmethod
    def _read_starttime(proc_dir: str, pid: int) -> tuple[str, int] | None:
        """讀取 proc stat 的 comm 與第 22 欄；格式或讀取不明時回傳 None。"""
        try:
            raw = (Path(proc_dir) / "stat").read_bytes().decode("utf-8", errors="replace")
        except OSError:
            return None
        open_paren = raw.find("(")
        close_paren = raw.rfind(")")
        if open_paren <= 0 or close_paren <= open_paren:
            return None
        pid_text = raw[:open_paren].strip()
        if not pid_text.isascii() or not pid_text.isdecimal():
            return None
        try:
            if int(pid_text, 10) != pid:
                return None
        except ValueError:
            return None
        fields = raw[close_paren + 1 :].split()
        # 尾端欄位由第 3 欄開始，故第 22 欄位於索引 19。
        if len(fields) <= 19:
            return None
        starttime_text = fields[19]
        if not starttime_text or any(char < "0" or char > "9" for char in starttime_text):
            return None
        try:
            starttime = int(starttime_text, 10)
        except ValueError:
            return None
        return raw[open_paren + 1 : close_paren], starttime

    @staticmethod
    def _all_threads_exited(proc_dir: str) -> bool:
        """task/ 內每一個執行緒都是 Z 或 X 才回 True；任何一項讀不清楚或 stat 格式不對都回 False。

        只看行程的 stat 不夠：主執行緒先結束、其他執行緒仍在跑時它也顯示 Z。
        讀完後再列一次，清單有變（讀取途中開了新執行緒或執行緒消失）就不算。
        """
        task_dir = os.path.join(proc_dir, "task")
        try:
            threads = sorted(os.listdir(task_dir))
            if not threads:
                return False
            # 主執行緒最後讀：非主執行緒做 execve 會接手它的 tid，先讀主執行緒可能拼到換手前的殭屍狀態。
            leader = os.path.basename(proc_dir)
            for tid in sorted(threads, key=lambda name: name == leader):
                raw = Path(task_dir, tid, "stat").read_bytes().decode("utf-8", errors="replace")
                open_paren = raw.find("(")
                close_paren = raw.rfind(")")
                if open_paren <= 0 or close_paren <= open_paren or raw[:open_paren].strip() != tid:
                    return False
                fields = raw[close_paren + 1 :].split()
                if len(fields) < 2 or fields[0] not in ("Z", "X") or fields[1].startswith("-"):
                    return False
                # 狀態之後的欄位核心一律寫十進位整數（部分可為負），ppid 不為負。
                # 不用 int() 判定：它另外收加號、底線與非 ASCII 數字。
                numbers = [field.removeprefix("-") for field in fields[1:]]
                if not all(number.isascii() and number.isdecimal() for number in numbers):
                    return False
            return sorted(os.listdir(task_dir)) == threads
        except OSError:
            return False

    @staticmethod
    def _process_vanished(proc_dir: str) -> bool:
        """整個行程目錄已經不存在才回 True；權限或其他錯誤不算消失。"""
        try:
            os.stat(proc_dir)
        except (FileNotFoundError, ProcessLookupError):
            return True
        except OSError:
            return False
        return False

    def pid_alive(self, pid: int) -> bool | None:
        if pid <= 0:
            return None
        if not os.path.isdir(self._PROC_ROOT):
            return None
        try:
            result = self._read_stat(pid)
        except PermissionError:
            return True
        except (OSError, ValueError):
            return None
        if result is None:
            try:
                self._kill(pid, 0)
            except ProcessLookupError:
                return False
            except PermissionError:
                return True
            except OSError as exc:
                if exc.errno == errno.ESRCH:
                    return False
                if exc.errno in (errno.EPERM, errno.EACCES):
                    return True
                return None
            return True
        return result[0] != "Z"

    def descendants(self, pid: int) -> tuple[int, ...] | None:
        if pid <= 0 or self._proc_scans_available() is not True:
            return None
        try:
            entries = list(os.scandir(self._PROC_ROOT))
        except OSError:
            return None

        parents: dict[int, int] = {}
        for entry in entries:
            if not entry.name.isdigit():
                continue
            child_pid = int(entry.name)
            try:
                stat = self._read_stat(child_pid)
            except (FileNotFoundError, ProcessLookupError):
                continue
            except (OSError, ValueError):
                return None
            if stat is not None:
                parents[child_pid] = stat[1]

        children: dict[int, list[int]] = {}
        for child_pid, parent_pid in parents.items():
            children.setdefault(parent_pid, []).append(child_pid)

        found: set[int] = set()
        pending = list(children.get(pid, ()))
        while pending:
            child_pid = pending.pop()
            if child_pid in found:
                continue
            found.add(child_pid)
            pending.extend(children.get(child_pid, ()))
        return tuple(sorted(found))

    def pids_by_exe(self, match_paths: Sequence[str]) -> tuple[int, ...] | None:
        scan = self.scan_by_exe(match_paths, not_before=None)
        return None if scan is None else scan.pids

    def _uid_switched_exclusion(
        self,
        proc_dir: str,
        pid: int,
        *,
        first_read: tuple[int, int, int, int] | None,
        current_euid: int | None,
        current_ruid: int | None,
    ) -> ExcludedProcess | None:
        """exe 讀不到的程序呈 setuid 執行中的狀態，且受測映像已確認無 setuid／capability 時回排除項，否則回 None。

        2026-12-23 編排者裁決：real UID 等於本工具 UID，effective、saved、fs 三個 UID 都不等於本工具 UID。
        本工具是 root，或 effective 與 real UID 不同時沒有單一「本工具 UID」可比，不套用。
        排除前讀 starttime（證據需要）並再讀一次 UID，兩次不一致（掃描途中身分改變）就不排除。
        """
        if first_read is None or current_euid is None or current_ruid is None:
            return None
        if current_euid == 0 or current_euid != current_ruid:
            return None
        real, effective, saved, fs = first_read
        if real != current_euid or current_euid in (effective, saved, fs):
            return None
        start = self._read_starttime(proc_dir, pid)
        if start is None:
            return None
        if self._status_uids(proc_dir) != first_read:
            return None
        return ExcludedProcess(
            pid=pid, comm=start[0], starttime=start[1], uids=first_read, reason=EXCLUDE_UID_SWITCHED,
        )

    def scan_by_exe(
        self, match_paths: Sequence[str], *, not_before: int | None, image_checked: bool = False,
    ) -> ExeScan | None:
        if not _valid_not_before(not_before):
            return None
        if self._proc_scans_available() is not True:
            return None
        wanted = {os.path.normcase(os.path.normpath(os.path.realpath(path))) for path in match_paths if path}
        if not wanted:
            return ExeScan(pids=(), excluded=())
        try:
            entries = list(os.scandir(self._PROC_ROOT))
        except OSError:
            return None

        found: set[int] = set()
        excluded: list[ExcludedProcess] = []
        unreadable = False
        for entry in entries:
            if not entry.name.isdigit():
                continue
            pid = int(entry.name)
            if pid == os.getpid():
                continue
            proc_dir = os.path.join(self._PROC_ROOT, entry.name)
            matched = False
            exe_unreadable = False
            exe_missing = False
            exe_path: str | None = None
            try:
                exe = os.readlink(os.path.join(proc_dir, "exe"))
                exe_path = os.path.realpath(_strip_deleted(exe))
                if os.path.normcase(os.path.normpath(exe_path)) in wanted:
                    matched = True
            except (FileNotFoundError, ProcessLookupError):
                exe_missing = True
                exe_unreadable = True
            except PermissionError:
                exe_unreadable = True
            except OSError:
                exe_unreadable = True

            cmdline_unreadable = False
            try:
                raw = Path(proc_dir, "cmdline").read_bytes()
            except (FileNotFoundError, ProcessLookupError):
                continue
            except PermissionError:
                cmdline_unreadable = True
                raw = b""
            except OSError:
                cmdline_unreadable = True
                raw = b""

            cwd: str | None = None
            script_argument_unresolved = False
            for argument in raw.split(b"\0"):
                if not argument:
                    continue
                candidate = os.fsdecode(argument)
                if posixpath.isabs(candidate):
                    resolved = os.path.realpath(candidate)
                else:
                    if not candidate.casefold().endswith(".py"):
                        continue
                    if cwd is None:
                        try:
                            cwd = os.readlink(os.path.join(proc_dir, "cwd"))
                        except (FileNotFoundError, ProcessLookupError):
                            cwd = ""
                        except OSError:
                            cwd = ""
                    if not cwd:
                        script_argument_unresolved = True
                        continue
                    resolved = os.path.realpath(os.path.join(cwd, candidate))
                if os.path.normcase(os.path.normpath(resolved)) in wanted:
                    matched = True
                    break

            if matched:
                found.add(pid)
            elif exe_unreadable:
                try:
                    current_euid = self._geteuid()
                    current_ruid = self._getuid()
                except (AttributeError, OSError, TypeError, ValueError):
                    current_euid = None
                    current_ruid = None
                # Root 可啟動任意 UID 的程序；非 root 時也只有四欄都與 harness
                # 的 effective／real UID 不同，才能排除這個映像不可讀的候選程序。
                process_uids: tuple[int, int, int, int] | None = None
                if current_euid == 0 or current_euid is None or current_ruid is None:
                    needs_exclusion = True
                else:
                    process_uids = self._status_uids(proc_dir)
                    needs_exclusion = (
                        process_uids is None
                        or any(uid in (current_euid, current_ruid) for uid in process_uids)
                    )
                if needs_exclusion:
                    # 全部執行緒都結束的行程沒有記憶體與 fd，不是候選。
                    if self._all_threads_exited(proc_dir):
                        continue
                    start = None if not_before is None else self._read_starttime(proc_dir, pid)
                    switched = None
                    if start is None or start[1] >= not_before:
                        # 啟動於本次 run 之後（或沒有 not_before）：只有 setuid 執行中且映像檢查已通過才可排除。
                        switched = (
                            self._uid_switched_exclusion(
                                proc_dir, pid, first_read=process_uids,
                                current_euid=current_euid, current_ruid=current_ruid,
                            )
                            if image_checked is True
                            else None
                        )
                    if start is not None and start[1] < not_before:
                        excluded.append(ExcludedProcess(pid=pid, comm=start[0], starttime=start[1]))
                    elif switched is not None:
                        excluded.append(switched)
                    elif not self._process_vanished(proc_dir):
                        # 檢查途中整個行程已經結束的才略過，其餘一律不明。
                        unreadable = True
            elif (
                (cmdline_unreadable and (exe_missing or self._is_script_interpreter(exe_path)))
                or script_argument_unresolved
            ):
                unreadable = True
        if unreadable:
            return None
        return ExeScan(pids=tuple(sorted(found)), excluded=tuple(excluded))

    def process_images(self, pid: int) -> tuple[str, ...] | None:
        if pid <= 0:
            return None
        proc_dir = os.path.join(self._PROC_ROOT, str(pid))
        try:
            exe = os.readlink(os.path.join(proc_dir, "exe"))
            raw_cmdline = Path(proc_dir, "cmdline").read_bytes()
        except (FileNotFoundError, ProcessLookupError):
            return None
        except OSError:
            return None
        images = [os.path.realpath(_strip_deleted(exe))]
        arguments = [os.fsdecode(argument) for argument in raw_cmdline.split(b"\0") if argument]
        script_args = [argument for argument in arguments if argument.casefold().endswith(".py")]
        # v053 E3 P3：bundle 的 py/bin/python3 是啟動檔，exec 主機的 /usr/bin/python3.12；這類行程的 exe 是主機直譯器，
        # 放進比對集合會把主機上所有 python3.12 行程都當成殘留 daemon。argv[0] 是內容等於啟動檔的檔案時，改報 argv[0]；
        # 判不了（argv[0] 不是啟動檔）時維持回報 exe。
        relative_launcher = False
        if images[0] == python_launcher.interpreter_realpath() and arguments:
            head = arguments[0]
            # 不含 "/" 的裸名（例如 python3）是依 PATH 找到的，不能以 cwd 解析；啟動檔經 PATH 執行時 argv[0] 已是絕對路徑。
            relative_launcher = "/" in head and not posixpath.isabs(head)
            if not relative_launcher and python_launcher.is_launcher_file(head):
                images = [os.path.realpath(head)]
        if script_args or relative_launcher:
            try:
                cwd = os.readlink(os.path.join(proc_dir, "cwd"))
            except OSError:
                return None
            if relative_launcher:
                candidate = os.path.join(cwd, arguments[0])
                if python_launcher.is_launcher_file(candidate):
                    images = [os.path.realpath(candidate)]
            for candidate in script_args:
                path = candidate if posixpath.isabs(candidate) else os.path.join(cwd, candidate)
                images.append(os.path.realpath(path))
        return _unique(images)

    def endpoint_connectable(self, endpoint: str) -> bool | None:
        if not _valid_endpoint(endpoint):
            return None
        try:
            parsed = urlsplit(endpoint)
        except ValueError:
            return None
        if parsed.scheme.lower() == "tcp":
            if not parsed.hostname:
                return None
            try:
                port = parsed.port
            except ValueError:
                return None
            if port is None:
                return None
            address: object = (parsed.hostname, port)
            use_tcp = True
        elif endpoint.startswith("unix://"):
            path = endpoint[len("unix://") :]
            if not path or not posixpath.isabs(path) or not hasattr(socket, "AF_UNIX"):
                return None
            address = path
            use_tcp = False
        elif posixpath.isabs(endpoint):
            if not hasattr(socket, "AF_UNIX"):
                return None
            address = endpoint
            use_tcp = False
        else:
            return None

        try:
            if use_tcp:
                with socket.create_connection(address, timeout=self._SOCKET_TIMEOUT_S):  # type: ignore[arg-type]
                    pass
            else:
                with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as connection:
                    connection.settimeout(self._SOCKET_TIMEOUT_S)
                    connection.connect(address)  # type: ignore[arg-type]
            return True
        except socket.timeout:
            return None
        except OSError as exc:
            if isinstance(exc, ConnectionRefusedError) or exc.errno in (errno.ENOENT, errno.ECONNREFUSED):
                return False
            return None

    def lock_acquirable(self, path: str) -> bool | None:
        if not _valid_lock_path(path) or not posixpath.isabs(path):
            return None
        try:
            fd = self._open(path, os.O_RDWR)
        except FileNotFoundError:
            return True
        except OSError as exc:
            if exc.errno == errno.ENOENT:
                return True
            return None
        try:
            try:
                import fcntl

                self._flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
            except BlockingIOError:
                return False
            except OSError:
                return None
            try:
                self._flock(fd, fcntl.LOCK_UN)
            except OSError:
                return None
            return True
        finally:
            self._close(fd)

    def device_holders(self, path: str) -> tuple[tuple[int, ...], int] | None:
        if not _valid_device_path(path) or not posixpath.isabs(path):
            return None
        if self._proc_scans_available() is not True:
            return None
        try:
            target_stat = os.stat(path)
        except OSError:
            return None
        try:
            processes = list(os.scandir(self._PROC_ROOT))
        except OSError:
            return None

        holders: set[int] = set()
        unreadable = 0
        for process in processes:
            if not process.name.isdigit():
                continue
            pid = int(process.name)
            fd_dir = os.path.join(self._PROC_ROOT, process.name, "fd")
            try:
                descriptors = list(os.scandir(fd_dir))
            except FileNotFoundError:
                continue
            except PermissionError:
                unreadable += 1
                continue
            except ProcessLookupError:
                continue
            except OSError as exc:
                if exc.errno == errno.ENOENT:
                    continue
                return None

            process_unreadable = False
            for descriptor in descriptors:
                try:
                    fd_stat = os.stat(descriptor.path)
                except FileNotFoundError:
                    continue
                except PermissionError:
                    process_unreadable = True
                    continue
                except OSError as exc:
                    if exc.errno == errno.ENOENT:
                        continue
                    return None
                if (fd_stat.st_dev, fd_stat.st_ino) == (target_stat.st_dev, target_stat.st_ino):
                    holders.add(pid)
            if process_unreadable:
                unreadable += 1
        return tuple(sorted(holders)), unreadable

    def device_exclusive_open(self, path: str) -> bool | None:
        if not _valid_device_path(path) or not posixpath.isabs(path):
            return None
        euid = self._geteuid()
        if euid == 0:
            privileged = True
        else:
            cap_eff = self._cap_eff()
            if cap_eff is None:
                return None
            privileged = bool(cap_eff & (1 << 21))
        if privileged and not PRODUCT_DEVICE_FLOCK:
            # 裁決 4 的前提不成立：root／CAP_SYS_ADMIN 下一律 unknown，連開檔都不做（含開檔會回 EBUSY 的情況）。
            return None
        flags = os.O_RDWR | getattr(os, "O_NOCTTY", 0) | getattr(os, "O_NONBLOCK", 0)
        try:
            fd = self._open(path, flags)
        except OSError as exc:
            # root／CAP_SYS_ADMIN 下的 EBUSY 不是 TIOCEXCL 保護造成的；它仍代表驅動或裝置本身拒絕開啟。
            if exc.errno == errno.EBUSY:
                return False
            return None
        try:
            if not privileged:
                try:
                    import fcntl

                    self._flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
                    self._flock(fd, fcntl.LOCK_UN)
                except BlockingIOError as exc:
                    if exc.errno in (errno.EAGAIN, errno.EWOULDBLOCK, errno.EACCES):
                        return False
                    return None
                except OSError as exc:
                    if exc.errno in (errno.EAGAIN, errno.EWOULDBLOCK, errno.EACCES):
                        return False
                    return None
                return True

            flag = array("i", [0])
            try:
                observed = self._ioctl(fd, TIOCGEXCL, flag, True)
            except OSError:
                return None
            if isinstance(observed, (bytes, bytearray)):
                try:
                    exclusive = struct.unpack("i", bytes(observed[:4]))[0]
                except struct.error:
                    return None
            elif isinstance(observed, int) and observed not in (0,):
                exclusive = observed
            else:
                exclusive = int(flag[0])
            if exclusive == 1:
                return False
            if exclusive != 0:
                return None
            try:
                import fcntl

                self._flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
                self._flock(fd, fcntl.LOCK_UN)
            except BlockingIOError as exc:
                if exc.errno in (errno.EAGAIN, errno.EWOULDBLOCK, errno.EACCES):
                    return False
                return None
            except OSError as exc:
                if exc.errno in (errno.EAGAIN, errno.EWOULDBLOCK, errno.EACCES):
                    return False
                return None
            if ROOT_DEVICE_PROBE_VERIFIED and PRODUCT_DEVICE_FLOCK:
                return True
            return None
        finally:
            self._close(fd)


class WindowsProbe:
    """以原生 Win32 程序、檔案鎖與 COM 獨占開啟 API 觀測資源。"""

    _SOCKET_TIMEOUT_S = 5.0
    _PROCESS_QUERY_LIMITED_INFORMATION = 0x1000
    _SYNCHRONIZE = 0x00100000
    _WAIT_OBJECT_0 = 0
    _WAIT_TIMEOUT = 258
    _ERROR_ACCESS_DENIED = 5
    _ERROR_INVALID_PARAMETER = 87
    _ERROR_FILE_NOT_FOUND = 2
    _ERROR_SHARING_VIOLATION = 32
    _TH32CS_SNAPPROCESS = 0x00000002
    _GENERIC_READ_WRITE = 0xC0000000
    _OPEN_EXISTING = 3
    _device_holders_supported = False

    def __init__(self) -> None:
        import ctypes
        from ctypes import wintypes

        class ProcessEntry32W(ctypes.Structure):
            _fields_ = [
                ("dwSize", wintypes.DWORD),
                ("cntUsage", wintypes.DWORD),
                ("th32ProcessID", wintypes.DWORD),
                ("th32DefaultHeapID", ctypes.c_size_t),
                ("th32ModuleID", wintypes.DWORD),
                ("cntThreads", wintypes.DWORD),
                ("th32ParentProcessID", wintypes.DWORD),
                ("pcPriClassBase", wintypes.LONG),
                ("dwFlags", wintypes.DWORD),
                ("szExeFile", wintypes.WCHAR * 260),
            ]

        self._ctypes = ctypes
        self._wintypes = wintypes
        self._process_entry_type = ProcessEntry32W
        self._kernel32 = ctypes.WinDLL("kernel32", use_last_error=True)
        self._declare_apis()

    def _declare_apis(self) -> None:
        ctypes = self._ctypes
        wintypes = self._wintypes
        kernel32 = self._kernel32

        kernel32.OpenProcess.argtypes = [wintypes.DWORD, wintypes.BOOL, wintypes.DWORD]
        kernel32.OpenProcess.restype = wintypes.HANDLE
        kernel32.GetExitCodeProcess.argtypes = [wintypes.HANDLE, ctypes.POINTER(wintypes.DWORD)]
        kernel32.GetExitCodeProcess.restype = wintypes.BOOL
        kernel32.WaitForSingleObject.argtypes = [wintypes.HANDLE, wintypes.DWORD]
        kernel32.WaitForSingleObject.restype = wintypes.DWORD
        kernel32.CreateToolhelp32Snapshot.argtypes = [wintypes.DWORD, wintypes.DWORD]
        kernel32.CreateToolhelp32Snapshot.restype = wintypes.HANDLE
        entry_pointer = ctypes.POINTER(self._process_entry_type)
        kernel32.Process32FirstW.argtypes = [wintypes.HANDLE, entry_pointer]
        kernel32.Process32FirstW.restype = wintypes.BOOL
        kernel32.Process32NextW.argtypes = [wintypes.HANDLE, entry_pointer]
        kernel32.Process32NextW.restype = wintypes.BOOL
        kernel32.QueryFullProcessImageNameW.argtypes = [
            wintypes.HANDLE,
            wintypes.DWORD,
            wintypes.LPWSTR,
            ctypes.POINTER(wintypes.DWORD),
        ]
        kernel32.QueryFullProcessImageNameW.restype = wintypes.BOOL
        kernel32.CreateFileW.argtypes = [
            wintypes.LPCWSTR,
            wintypes.DWORD,
            wintypes.DWORD,
            ctypes.c_void_p,
            wintypes.DWORD,
            wintypes.DWORD,
            wintypes.HANDLE,
        ]
        kernel32.CreateFileW.restype = wintypes.HANDLE
        kernel32.CloseHandle.argtypes = [wintypes.HANDLE]
        kernel32.CloseHandle.restype = wintypes.BOOL

    def _last_error(self) -> int:
        return int(self._ctypes.get_last_error())

    def _process_rows(self) -> list[tuple[int, int, str]] | None:
        ctypes = self._ctypes
        snapshot = self._kernel32.CreateToolhelp32Snapshot(self._TH32CS_SNAPPROCESS, 0)
        value = snapshot.value if isinstance(snapshot, ctypes.c_void_p) else snapshot
        if value in (None, 0, -1, ctypes.c_void_p(-1).value):
            return None
        rows: list[tuple[int, int, str]] = []
        try:
            entry = self._process_entry_type()
            entry.dwSize = ctypes.sizeof(entry)
            if not self._kernel32.Process32FirstW(snapshot, ctypes.byref(entry)):
                return None
            while True:
                rows.append(
                    (
                        int(entry.th32ProcessID),
                        int(entry.th32ParentProcessID),
                        str(entry.szExeFile),
                    )
                )
                entry.dwSize = ctypes.sizeof(entry)
                if not self._kernel32.Process32NextW(snapshot, ctypes.byref(entry)):
                    if self._last_error() == 18:  # ERROR_NO_MORE_FILES
                        return rows
                    return None
        finally:
            self._kernel32.CloseHandle(snapshot)

    def _image_path(self, pid: int) -> tuple[bool | None, str | None]:
        access = self._PROCESS_QUERY_LIMITED_INFORMATION | self._SYNCHRONIZE
        handle = self._kernel32.OpenProcess(access, False, pid)
        if not handle:
            error = self._last_error()
            if error == self._ERROR_INVALID_PARAMETER:
                return False, None
            return None, None
        try:
            wait_result = self._kernel32.WaitForSingleObject(handle, 0)
            if wait_result == self._WAIT_OBJECT_0:
                return False, None
            if wait_result != self._WAIT_TIMEOUT:
                return None, None
            size = self._wintypes.DWORD(32768)
            buffer = self._ctypes.create_unicode_buffer(size.value)
            if not self._kernel32.QueryFullProcessImageNameW(
                handle, 0, buffer, self._ctypes.byref(size)
            ):
                if self._last_error() == self._ERROR_INVALID_PARAMETER:
                    return False, None
                return None, None
            return True, buffer.value
        finally:
            self._kernel32.CloseHandle(handle)

    def pid_alive(self, pid: int) -> bool | None:
        if pid <= 0:
            return None
        access = self._PROCESS_QUERY_LIMITED_INFORMATION | self._SYNCHRONIZE
        handle = self._kernel32.OpenProcess(access, False, pid)
        if not handle:
            error = self._last_error()
            if error == self._ERROR_INVALID_PARAMETER:
                return False
            if error == self._ERROR_ACCESS_DENIED:
                return True
            return None
        try:
            wait_result = self._kernel32.WaitForSingleObject(handle, 0)
            if wait_result == self._WAIT_OBJECT_0:
                return False
            if wait_result == self._WAIT_TIMEOUT:
                return True
            if self._last_error() == self._ERROR_ACCESS_DENIED:
                return True
            return None
        finally:
            self._kernel32.CloseHandle(handle)

    def process_images(self, pid: int) -> tuple[str, ...] | None:
        if pid <= 0:
            return None
        readable, image = self._image_path(pid)
        if readable is not True or not image:
            return None
        return (os.path.realpath(image),)

    def descendants(self, pid: int) -> tuple[int, ...] | None:
        rows = self._process_rows()
        if rows is None:
            return None
        children: dict[int, list[int]] = {}
        for child_pid, parent_pid, _ in rows:
            children.setdefault(parent_pid, []).append(child_pid)
        found: set[int] = set()
        pending = list(children.get(pid, ()))
        while pending:
            child_pid = pending.pop()
            if child_pid in found:
                continue
            found.add(child_pid)
            pending.extend(children.get(child_pid, ()))
        return tuple(sorted(found))

    def pids_by_exe(self, match_paths: Sequence[str]) -> tuple[int, ...] | None:
        rows = self._process_rows()
        if rows is None:
            return None
        wanted = {os.path.normcase(os.path.realpath(path)) for path in match_paths if path}
        if not wanted:
            return ()
        wanted_names = {ntpath.basename(path).casefold() for path in wanted}
        found: list[int] = []
        for pid, _, exe_name in rows:
            if exe_name.casefold() not in wanted_names:
                continue
            readable, image = self._image_path(pid)
            if readable is None:
                return None
            if not readable or image is None:
                continue
            if os.path.normcase(os.path.realpath(image)) in wanted:
                found.append(pid)
        return tuple(sorted(set(found)))

    def scan_by_exe(
        self, match_paths: Sequence[str], *, not_before: int | None, image_checked: bool = False,
    ) -> ExeScan | None:
        # Windows 沒有 UID 判定，不使用 image_checked。
        pids = self.pids_by_exe(match_paths)
        if pids is None:
            return None
        return ExeScan(pids=pids, excluded=())

    def endpoint_connectable(self, endpoint: str) -> bool | None:
        if not _valid_endpoint(endpoint):
            return None
        try:
            parsed = urlsplit(endpoint)
            hostname = parsed.hostname
            port = parsed.port
        except ValueError:
            return None
        if parsed.scheme.lower() != "tcp" or not hostname:
            return None
        if port is None:
            return None
        try:
            with socket.create_connection((hostname, port), timeout=self._SOCKET_TIMEOUT_S):
                return True
        except socket.timeout:
            return None
        except OSError as exc:
            if isinstance(exc, ConnectionRefusedError) or exc.errno in (errno.ECONNREFUSED, errno.ENOENT):
                return False
            return None

    def lock_acquirable(self, path: str) -> bool | None:
        if not _valid_lock_path(path) or not ntpath.isabs(path) or not _windows_lock_path_has_drive(path):
            return None
        import msvcrt

        flags = os.O_RDWR | getattr(os, "O_BINARY", 0)
        try:
            fd = os.open(path, flags)
        except FileNotFoundError:
            return True
        except OSError as exc:
            if exc.errno == errno.ENOENT:
                return True
            return None
        try:
            os.lseek(fd, 0, os.SEEK_SET)
            try:
                msvcrt.locking(fd, msvcrt.LK_NBLCK, 1)
            except OSError as exc:
                if exc.errno in (errno.EACCES, errno.EDEADLK) or getattr(exc, "winerror", None) in (32, 33):
                    return False
                return None
            try:
                os.lseek(fd, 0, os.SEEK_SET)
                msvcrt.locking(fd, msvcrt.LK_UNLCK, 1)
            except OSError:
                return None
            return True
        finally:
            os.close(fd)

    def device_holders(self, path: str) -> tuple[tuple[int, ...], int] | None:
        return None

    def device_exclusive_open(self, path: str) -> bool | None:
        if not _COM_PATH.fullmatch(path):
            return None
        device = path
        if not device.startswith("\\\\.\\"):
            device = "\\\\.\\" + device
        handle = self._kernel32.CreateFileW(
            device,
            self._GENERIC_READ_WRITE,
            0,
            None,
            self._OPEN_EXISTING,
            0,
            None,
        )
        import ctypes

        value = getattr(handle, "value", handle)
        invalid = ctypes.c_void_p(-1).value
        if value in (None, 0, -1, invalid):
            if self._last_error() in (self._ERROR_ACCESS_DENIED, self._ERROR_SHARING_VIOLATION):
                return False
            return None
        self._kernel32.CloseHandle(handle)
        return True


def default_probe() -> ReleaseProbe:
    """依執行平台選擇程序與裝置探測器。"""
    if os.name == "nt":
        return WindowsProbe()
    return PosixProbe()


def _release_unconfirmed(detail: str) -> HarnessError:
    return HarnessError("HARNESS_RELEASE_UNCONFIRMED", detail)


def capture_pre_stop(
    cli_exe: Path,
    env: Mapping[str, str],
    spec: ReleaseSpec,
    *,
    daemon_exe: Path,
    entry_scripts: Sequence[str] = (),
    endpoint: str | None = None,
    status_timeout_s: float = 15.0,
    run: Runner = run_cmd,
    probe: ReleaseProbe | None = None,
    clock: Callable[[], float] = time.monotonic,
    not_before: int | None = None,
) -> PreStopSnapshot:
    """在停止 A 前取得程序樹與需釋放資源的快照。"""
    if not _valid_not_before(not_before):
        raise _release_unconfirmed("not_before 必須是非負整數或 None")
    if endpoint is None:
        if not spec.endpoints:
            raise _release_unconfirmed("daemon status 沒有可信的端點查詢目標")
        status_endpoint = spec.endpoints[0]
    else:
        status_endpoint = endpoint

    if not _valid_endpoint(status_endpoint):
        raise _release_unconfirmed(f"daemon status 的端點路徑不合法：{status_endpoint}")
    for item in spec.endpoints:
        if not _valid_endpoint(item):
            raise _release_unconfirmed(f"daemon status 的端點路徑不合法：{item}")
    for path in spec.device_paths:
        if not _valid_device_path(path):
            raise _release_unconfirmed(f"daemon status 正向對照裝置路徑不合法：{path}")
    for path in spec.lock_paths:
        if not _valid_lock_path(path):
            raise _release_unconfirmed(f"daemon status 正向對照鎖路徑不合法：{path}")

    endpoints = _unique((status_endpoint,) + tuple(spec.endpoints))

    _validate_launch_paths((daemon_exe, *entry_scripts), context="capture_pre_stop")

    argv = [str(cli_exe)]
    argv.extend(("--endpoint", status_endpoint))
    argv.extend(("daemon", "status"))
    try:
        result = run(argv, env=env, timeout=status_timeout_s)
    except Exception as exc:
        raise _release_unconfirmed(f"無法查詢 daemon status：{exc}") from exc

    stdout = result.stdout.decode("utf-8", errors="replace") if isinstance(result.stdout, bytes) else str(result.stdout or "")
    status_doc: dict[str, object] | None = None
    nonempty_lines = [line for line in stdout.splitlines() if line.strip()]
    if nonempty_lines:
        try:
            decoded = json.loads(nonempty_lines[-1])
        except (ValueError, TypeError, RecursionError):
            decoded = None
        if isinstance(decoded, dict):
            status_doc = decoded

    daemon_pid: int | None
    if result.timed_out:
        raise _release_unconfirmed("daemon status 查詢逾時")
    selected_probe = probe or default_probe()
    if result.rc == 2:
        if status_doc is None or status_doc.get("error_code") != "SOCKET_ERROR":
            raise _release_unconfirmed("daemon status 不是可確認的 SOCKET_ERROR")
        if not endpoints:
            raise _release_unconfirmed("daemon status 失敗且沒有端點可確認 daemon 已停止")
        for item in endpoints:
            if not _valid_endpoint(item):
                raise _release_unconfirmed(f"daemon status 的端點路徑不合法：{item}")
            state = _safe_probe(selected_probe, "endpoint_connectable", item)
            if state is not False:
                raise _release_unconfirmed(f"daemon status 無法確認端點已關閉：{item} ({state!r})")
        daemon_pid = None
    elif result.rc == 0 and status_doc is not None and status_doc.get("ok") is True:
        pid = status_doc.get("pid")
        if isinstance(pid, int) and not isinstance(pid, bool) and pid > 0:
            daemon_pid = pid
        else:
            raise _release_unconfirmed("daemon status 缺少有效 PID")
    else:
        raise _release_unconfirmed("daemon status 無法解析或回報失敗")

    base_paths = tuple(os.path.realpath(str(path)) for path in (daemon_exe, *entry_scripts))
    if not base_paths:
        raise _release_unconfirmed("daemon 執行檔比對路徑為空")

    descendants: tuple[int, ...] = ()
    observed_images: tuple[str, ...] = ()
    if daemon_pid is not None:
        if not endpoints:
            raise _release_unconfirmed("daemon status 已知，但沒有端點可進行正向對照")
        for item in endpoints:
            if not _valid_endpoint(item):
                raise _release_unconfirmed(f"daemon status 正向對照端點路徑不合法：{item}")
            connected = _safe_probe(selected_probe, "endpoint_connectable", item)
            if connected is not True:
                raise _release_unconfirmed(f"daemon status 正向對照端點無法連線：{item} ({connected!r})")
        for path in spec.lock_paths:
            if not _valid_lock_path(path):
                raise _release_unconfirmed(f"daemon status 正向對照鎖路徑不合法：{path}")
            acquirable = _safe_probe(selected_probe, "lock_acquirable", path)
            if acquirable is not False:
                raise _release_unconfirmed(f"daemon status 正向對照鎖未被持有：{path} ({acquirable!r})")
        found = _safe_probe(selected_probe, "descendants", daemon_pid)
        descendants_result = _pid_values(found)
        if descendants_result is None:
            raise _release_unconfirmed("daemon status 無法取得子程序清單")
        descendants = descendants_result
        images = _safe_probe(selected_probe, "process_images", daemon_pid)
        if not isinstance(images, (tuple, list)) or not images:
            raise _release_unconfirmed("daemon status 沒有取得實測映像")
        if any(not isinstance(path, str) or not path for path in images):
            raise _release_unconfirmed("daemon status 取得的實測映像無效")
        observed_images = tuple(os.path.realpath(path) for path in images)

    match_paths = _unique(base_paths + observed_images)
    _validate_launch_paths(match_paths, context="capture_pre_stop match_paths")

    return PreStopSnapshot(
        daemon_pid=daemon_pid,
        descendant_pids=descendants,
        match_paths=match_paths,
        endpoints=endpoints,
        device_paths=tuple(spec.device_paths),
        lock_paths=tuple(spec.lock_paths),
        captured_at=clock(),
        not_before=not_before,
        image_checked=launch_images_verified(match_paths),
    )


def snapshot_from_endpoints(
    endpoints_json: Path | None,
    spec: ReleaseSpec,
    *,
    match_paths: Sequence[str],
    clock: Callable[[], float] = time.monotonic,
    not_before: int | None = None,
) -> PreStopSnapshot:
    """建立 L1.5 快照；合併 manifest 與 suite adapter 的端點資料。"""
    if not _valid_not_before(not_before):
        raise _release_unconfirmed("not_before 必須是非負整數或 None")
    evidence_gaps: tuple[str, ...] = ()
    missing_document = endpoints_json is None
    try:
        if endpoints_json is None:
            document = {}
            evidence_gaps = ("<endpoints.json:none>",)
        else:
            document = json.loads(Path(endpoints_json).read_text(encoding="utf-8"))
    except FileNotFoundError:
        document = {}
        missing_document = True
        evidence_gaps = (str(endpoints_json),)
    except (OSError, json.JSONDecodeError, UnicodeDecodeError) as exc:
        raise _release_unconfirmed(f"endpoints.json 無法讀取：{exc}") from exc
    if not isinstance(document, dict):
        raise _release_unconfirmed("endpoints.json 頂層必須是 object")

    merged: dict[str, tuple[str, ...]] = {}
    for key in ("endpoints", "device_paths", "lock_paths"):
        if not missing_document and key not in document:
            raise _release_unconfirmed(f"endpoints.json 缺少必要欄位：{key}")
        supplied = document.get(key, [])
        if not isinstance(supplied, list) or any(not isinstance(value, str) or not value for value in supplied):
            raise _release_unconfirmed(f"endpoints.json 的 {key} 必須是字串清單且不得含空值")
        merged[key] = _unique(tuple(getattr(spec, key)) + tuple(supplied))

    normalized_paths = _unique(tuple(os.path.realpath(path) for path in match_paths))
    if not normalized_paths:
        raise _release_unconfirmed("daemon 執行檔比對路徑為空")
    _validate_launch_paths(normalized_paths, context="snapshot_from_endpoints match_paths")
    return PreStopSnapshot(
        daemon_pid=None,
        descendant_pids=(),
        match_paths=normalized_paths,
        endpoints=merged["endpoints"],
        device_paths=merged["device_paths"],
        lock_paths=merged["lock_paths"],
        captured_at=clock(),
        evidence_gaps=evidence_gaps,
        not_before=not_before,
        image_checked=launch_images_verified(normalized_paths),
    )


def _excluded_evidence(item: ExcludedProcess) -> dict[str, object]:
    """釋放證據中的被排除程序；setuid 排除項另帶四個 UID 與理由，舊式排除項格式不變。"""
    evidence: dict[str, object] = {"pid": item.pid, "comm": item.comm, "starttime": item.starttime}
    if item.uids is not None:
        evidence["uids"] = list(item.uids)
        evidence["reason"] = item.reason
    return evidence


def _evaluate(snapshot: PreStopSnapshot, spec: ReleaseSpec, probe: ReleaseProbe) -> tuple[CheckOutcome, ...]:
    checks: list[CheckOutcome] = []

    def add(name: str, target: str, value: str, detail: str) -> None:
        checks.append(CheckOutcome(name=name, target=target, status=value, detail=detail))

    for gap in snapshot.evidence_gaps:
        add("endpoint", gap, "unknown", f"endpoints.json 缺檔：{gap}")

    if snapshot.daemon_pid is not None:
        if not isinstance(snapshot.daemon_pid, int) or isinstance(snapshot.daemon_pid, bool) or snapshot.daemon_pid <= 0:
            add("daemon_pid", str(snapshot.daemon_pid), "unknown", "PID 必須為正整數")
        else:
            alive = _safe_probe(probe, "pid_alive", snapshot.daemon_pid)
            status = _status(alive, true_status="held", false_status="released")
            add("daemon_pid", str(snapshot.daemon_pid), status, f"pid_alive={alive!r}")

    for pid in snapshot.descendant_pids:
        if not isinstance(pid, int) or isinstance(pid, bool) or pid <= 0:
            add("descendant", str(pid), "unknown", "PID 必須為正整數")
            continue
        alive = _safe_probe(probe, "pid_alive", pid)
        status = _status(alive, true_status="held", false_status="released")
        add("descendant", str(pid), status, f"pid_alive={alive!r}")

    if not snapshot.match_paths:
        add("leaked_daemon", "", "unknown", "daemon 執行檔比對路徑為空")
    else:
        image_checked = snapshot.image_checked is True
        raw_scan = _safe_probe(
            probe, "scan_by_exe", snapshot.match_paths, not_before=snapshot.not_before,
            image_checked=image_checked,
        )
        scan = validate_exe_scan(raw_scan, not_before=snapshot.not_before, image_checked=image_checked)
        if scan is None:
            add("leaked_daemon", ",".join(snapshot.match_paths), "unknown", "程序掃描結果不明或含無效資料")
        else:
            leaked = tuple(pid for pid in scan.pids if pid != os.getpid())
            status = "released" if not leaked else "held"
            detail = json.dumps(
                {
                    "pids": list(leaked),
                    "excluded": [_excluded_evidence(item) for item in scan.excluded],
                    "not_before": snapshot.not_before,
                },
                ensure_ascii=False,
                separators=(",", ":"),
            )
            add("leaked_daemon", ",".join(snapshot.match_paths), status, detail)

    for endpoint in snapshot.endpoints:
        if not _valid_endpoint(endpoint):
            add("endpoint", endpoint, "unknown", "端點路徑不合法")
            continue
        connected = _safe_probe(probe, "endpoint_connectable", endpoint)
        status = _status(connected, true_status="held", false_status="released")
        add("endpoint", endpoint, status, f"connectable={connected!r}")

    for path in snapshot.lock_paths:
        if not _valid_lock_path(path):
            add("lock", path, "unknown", "鎖路徑不合法")
            continue
        acquirable = _safe_probe(probe, "lock_acquirable", path)
        status = _status(acquirable, true_status="released", false_status="held")
        add("lock", path, status, f"acquirable={acquirable!r}")

    holders_supported = bool(getattr(probe, "_device_holders_supported", True))
    for path in snapshot.device_paths:
        if not _valid_device_path(path):
            if holders_supported:
                add(
                    "device_holders",
                    path,
                    "unknown",
                    f"holders=unknown; unreadable=unknown; accept_unreadable_holders={bool(spec.accept_unreadable_holders)}; 不合法裝置路徑",
                )
            else:
                add("device_exclusive", path, "unknown", "不合法裝置路徑")
            continue

        if holders_supported:
            observed = _safe_probe(probe, "device_holders", path)
            if (
                not isinstance(observed, tuple)
                or len(observed) != 2
                or not isinstance(observed[1], int)
                or isinstance(observed[1], bool)
                or observed[1] < 0
            ):
                add(
                    "device_holders",
                    path,
                    "unknown",
                    f"holders=unknown; unreadable=unknown; accept_unreadable_holders={bool(spec.accept_unreadable_holders)}",
                )
            else:
                holders = _pid_values(observed[0])
                if holders is None:
                    add(
                        "device_holders",
                        path,
                        "unknown",
                        f"holders=unknown; unreadable={observed[1]}; accept_unreadable_holders={bool(spec.accept_unreadable_holders)}",
                    )
                else:
                    unreadable = observed[1]
                    if holders:
                        status = "held"
                    elif unreadable and not spec.accept_unreadable_holders:
                        status = "unknown"
                    else:
                        status = "released"
                    detail = (
                        f"holders={holders!r}; unreadable={unreadable}; "
                        f"accept_unreadable_holders={bool(spec.accept_unreadable_holders)}"
                    )
                    add("device_holders", path, status, detail)

        if spec.device_open_probe:
            opened = _safe_probe(probe, "device_exclusive_open", path)
            status = _status(opened, true_status="released", false_status="held")
            add("device_exclusive", path, status, f"exclusive_open={opened!r}")

    return tuple(checks)


def verify_released(
    snap: PreStopSnapshot,
    spec: ReleaseSpec,
    *,
    probe: ReleaseProbe | None = None,
    clock: Callable[[], float] = time.monotonic,
    sleep: Callable[[float], None] = time.sleep,
) -> ReleaseResult:
    """輪詢全部資源；逾時或任何 unknown 都不得宣告已釋放。"""
    try:
        timeout_s = float(spec.timeout_s)
        poll_s = float(spec.poll_s)
    except (TypeError, ValueError, OverflowError) as exc:
        raise _release_unconfirmed("釋放檢查 timeout_s 與 poll_s 必須是有限正數") from exc
    if (
        isinstance(spec.timeout_s, bool)
        or isinstance(spec.poll_s, bool)
        or not math.isfinite(timeout_s)
        or not math.isfinite(poll_s)
        or timeout_s <= 0
        or poll_s <= 0
    ):
        raise _release_unconfirmed("釋放檢查 timeout_s 與 poll_s 必須是有限正數")
    selected_probe = probe or default_probe()
    started = clock()
    deadline = started + timeout_s
    last_checks: tuple[CheckOutcome, ...] = ()

    while True:
        last_checks = _evaluate(snap, spec, selected_probe)
        now = clock()
        elapsed = min(timeout_s, max(0.0, now - started))
        if last_checks and all(check.status == "released" for check in last_checks):
            return ReleaseResult(released=True, checks=last_checks, elapsed_s=elapsed)
        remaining = deadline - now
        if remaining <= max(1e-12, timeout_s * 1e-15):
            return ReleaseResult(released=False, checks=last_checks, elapsed_s=elapsed)
        sleep(min(poll_s, remaining))
