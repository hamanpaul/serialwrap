"""本側資源清點（T6-2 L2／L3 接線設計 RS-1～RS-5，PR E）。

每側一個隨機標記（``SW_STAGE3_RESOURCE_TAG``，16 個小寫十六進位字元），本側起的所有行程都繼承它。本模組用標記反查
「這一側留下了什麼」，不看名稱、不看前綴：

- 行程（含拋棄式 daemon、ssh 通道、minicom）：自己的 uid、本側開始後才啟動、``/proc/<pid>/environ`` 含標記；
- tmux：呼叫端給的本側 socket 還連得上（記伺服器 pid 與 session 名稱）；
- 容器、網路（只有呼叫端要求時）：``docker`` 以標記查名稱；
- 來源報告目錄與帳密檔：呼叫端給的報告根目錄下，目錄名帶本側標記的目錄；其內任何名為 ``creds.env`` 的檔。

**只列清單，不刪除、不送訊號**（RS-4）。判定：

- 有殘留 → ``side resources left behind (<種類>:<數量>)``；
- 查不清楚 → ``side resource scan unavailable (<種類>)``。「查不清楚」永遠不是「沒有殘留」：docker 命令失敗、
  自己的 uid 且本側開始後才啟動、環境卻讀不到的行程（含主執行緒已成殭屍但其他執行緒仍在跑者）都屬此類。
  全部執行緒都已結束的殭屍行程、核心執行緒與本側開始前就在的行程不影響結果。
- 來源報告目錄本身不算殘留（只列出）；``creds.env`` 算殘留（種類 ``credentials``）。

「行程是否已結束」的判斷沿用 ``release_check.PosixProbe`` 的既有 helper（全部執行緒都是 Z／X、行程目錄是否整個消失、
UID 與啟動時間讀取），不另寫一份。

唯讀命令（給沒有報告時的人工清理用，只印清單）::

    python3 -m tools.stage3.side_resources --tag <標記> --instance <實例根> [--not-before <ticks>] [--containers]
        [--tmux-socket <路徑>]... [--report-root <目錄>]...

stdout 一份緊湊 JSON；結束碼 0＝清單乾淨、3＝有殘留或查不清楚、2＝引數不合法（含標記與實例根的
``resource-tag.txt`` 不符）。stderr 只有受控文字。
"""

from __future__ import annotations

import argparse
import json
import os
import re
import socket
import stat
import struct
import sys
import time
from dataclasses import dataclass
from pathlib import Path
from typing import Any, Callable, Sequence

from tools.stage3 import proc, release_check

TAG_ENV = "SW_STAGE3_RESOURCE_TAG"
TAG_FILE = "resource-tag.txt"
TAG_PATTERN = re.compile(r"[0-9a-f]{16}")
CREDENTIALS_NAME = "creds.env"

SETTLE_TIMEOUT_S = 10.0        # RS-3：最多輪詢 10 秒，等本側行程自然結束
SETTLE_POLL_S = 0.25
DOCKER_TIMEOUT_S = 30.0
TMUX_TIMEOUT_S = 5.0
_PF_KTHREAD = 0x00200000       # /proc/<pid>/stat 第 9 欄 flags：核心執行緒

KINDS = ("processes", "tmux", "containers", "networks", "credentials")
EXIT_CLEAN = 0
EXIT_INPUT = 2
EXIT_RESIDUE = 3

_ABSENT = object()             # 內部哨兵：socket 檔不存在或沒人在聽（有確切答案：沒有伺服器）


@dataclass(frozen=True)
class Survey:
    """一次清點的結果；``problems`` 空代表乾淨（沒有殘留、也沒有查不清楚）。"""

    tag: str
    processes: tuple[dict[str, Any], ...] = ()
    tmux: tuple[dict[str, Any], ...] = ()
    containers: tuple[dict[str, Any], ...] = ()
    networks: tuple[dict[str, Any], ...] = ()
    report_dirs: tuple[str, ...] = ()
    credentials: tuple[str, ...] = ()
    problems: tuple[str, ...] = ()

    def document(self) -> dict[str, Any]:
        return {
            "tag": self.tag,
            "processes": list(self.processes),
            "tmux": list(self.tmux),
            "containers": list(self.containers),
            "networks": list(self.networks),
            "report_dirs": list(self.report_dirs),
            "credentials": list(self.credentials),
            "problems": list(self.problems),
        }


# ---------------------------------------------------------------- 行程


def _is_kernel_thread(proc_dir: str) -> bool:
    """stat 的 flags 欄有 PF_KTHREAD 才算；格式不明回 False（不明就不能略過）。"""
    try:
        raw = Path(proc_dir, "stat").read_bytes().decode("utf-8", errors="replace")
    except OSError:
        return False
    close = raw.rfind(")")
    fields = raw[close + 1:].split() if close >= 0 else []
    if len(fields) <= 6 or not fields[6].isascii() or not fields[6].isdecimal():
        return False
    return bool(int(fields[6]) & _PF_KTHREAD)


def _mine(uids: tuple[int, int, int, int]) -> bool:
    """行程是否可能是自己的：root 看全部；非 root 時四欄 UID 都與自己的 effective／real UID 不同才排除。"""
    try:
        euid, ruid = os.geteuid(), os.getuid()
    except AttributeError:
        return True
    if euid == 0:
        return True
    return any(uid in (euid, ruid) for uid in uids)


def _scan_processes(proc_root: str, tag: str, not_before: int | None) -> tuple[list[dict[str, Any]], bool]:
    """掃一次本側行程；回傳（已列出的行程, 是否有查不清楚的行程）。"""
    posix = release_check.PosixProbe
    needle = f"{TAG_ENV}={tag}".encode("ascii")
    try:
        names = sorted(entry.name for entry in os.scandir(proc_root) if entry.name.isdigit())
    except OSError:
        return [], True
    found: list[dict[str, Any]] = []
    unknown = False
    for name in names:
        pid = int(name)
        if pid == os.getpid():
            continue
        proc_dir = os.path.join(proc_root, name)
        uids = posix._status_uids(proc_dir)
        if uids is None:
            if not posix._process_vanished(proc_dir):
                unknown = True
            continue
        if not _mine(uids):
            continue
        started = posix._read_starttime(proc_dir, pid)
        if started is None:
            if not posix._process_vanished(proc_dir):
                unknown = True
            continue
        comm, starttime = started
        if not_before is not None and starttime < not_before:
            continue                      # 本側開始前就在：不可能帶本側標記
        try:
            environ = Path(proc_dir, "environ").read_bytes()
        except OSError:
            # 檢查途中整個消失、或全部執行緒都已結束（殭屍）才略過，其餘一律查不清楚。
            if posix._process_vanished(proc_dir) or posix._all_threads_exited(proc_dir):
                continue
            unknown = True
            continue
        if needle in environ.split(b"\0"):
            try:
                exe: str | None = os.readlink(os.path.join(proc_dir, "exe"))
            except OSError:
                exe = None
            found.append({"pid": pid, "starttime": starttime, "exe": exe, "name": comm})
        elif not environ:
            # 讀得到但沒有內容：殭屍與核心執行緒的核心行為。主執行緒是殭屍、其他執行緒還在跑的行程也長這樣，
            # 單看環境認不出是不是本側，所以只有「全部執行緒都結束」或「核心執行緒」才可略過。
            if posix._all_threads_exited(proc_dir) or _is_kernel_thread(proc_dir):
                continue
            unknown = True
        # 環境有內容、沒有本側標記：不是本側的
    return found, unknown


# ---------------------------------------------------------------- tmux


def _server_pid(path: str) -> Any:
    """本側 tmux socket 的監聽者 pid；沒有伺服器回 ``_ABSENT``，查不清楚回 None。"""
    if not hasattr(socket, "AF_UNIX") or not hasattr(socket, "SO_PEERCRED"):
        return None
    client = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
    try:
        client.settimeout(TMUX_TIMEOUT_S)
        client.connect(path)
        pid, _uid, _gid = struct.unpack("3i", client.getsockopt(socket.SOL_SOCKET, socket.SO_PEERCRED,
                                                                struct.calcsize("3i")))
        return pid if pid > 0 else None
    except (FileNotFoundError, ConnectionRefusedError):
        return _ABSENT
    except (OSError, struct.error):
        return None
    finally:
        client.close()


def _text(value: Any) -> str:
    if isinstance(value, bytes):
        return value.decode("utf-8", errors="replace")
    return value if isinstance(value, str) else ""


def _tmux_sessions(run: Callable[..., Any], path: str) -> list[str] | None:
    """session 名稱只是補充資訊：命令失敗記 None，不影響「有伺服器」的判定。"""
    try:
        result = run(["tmux", "-S", path, "list-sessions", "-F", "#{session_name}"], timeout=TMUX_TIMEOUT_S)
    except Exception:  # noqa: BLE001 - 補充資訊取不到不改變判定
        return None
    if result.timed_out or result.rc != 0:
        return None
    return [line for line in _text(result.stdout).splitlines() if line]


def _scan_tmux(sockets: Sequence[str | os.PathLike[str]], run: Callable[..., Any]) -> tuple[list[dict[str, Any]], bool]:
    servers: list[dict[str, Any]] = []
    unknown = False
    for item in sockets:
        path = os.fspath(item)
        pid = _server_pid(path)
        if pid is _ABSENT:
            continue
        if pid is None:
            unknown = True
            continue
        servers.append({"socket": path, "pid": pid, "sessions": _tmux_sessions(run, path)})
    return servers, unknown


# ---------------------------------------------------------------- docker


def _docker_items(run: Callable[..., Any], argv: list[str], tag: str) -> list[dict[str, str]] | None:
    """以標記查名稱；命令失敗、逾時、輸出不合格式都回 None（查不清楚，不是沒有）。"""
    try:
        result = run(argv, timeout=DOCKER_TIMEOUT_S)
    except Exception:  # noqa: BLE001 - 找不到 docker、被拒絕等都算查不清楚
        return None
    if result.timed_out or not isinstance(result.rc, int) or isinstance(result.rc, bool) or result.rc != 0:
        return None
    items: list[dict[str, str]] = []
    for line in _text(result.stdout).splitlines():
        if not line.strip():
            continue
        ident, sep, name = line.partition("\t")
        if not sep or not ident or tag not in name:
            return None
        items.append({"id": ident, "name": name})
    return items


# ---------------------------------------------------------------- 來源報告目錄與帳密檔


def _find_credentials(top: str) -> tuple[list[str], bool]:
    """列出 ``top`` 底下所有名為 ``creds.env`` 的項；回傳（路徑, 是否有查不清楚）。

    不跟隨連結（符號連結一律不當目錄往下走）。每一項都要分得出是不是目錄：``DirEntry.is_dir`` 拋 ``OSError``（d_type
    未知又 stat 失敗、權限不足）、列不出子項，都記成查不清楚，不能像 ``os.walk`` 那樣悄悄當成「不是目錄」略過。
    只有確認消失（``FileNotFoundError``）的項目才略過。
    """
    found: list[str] = []
    unknown = False
    pending = [top]
    while pending:
        here = pending.pop()
        try:
            with os.scandir(here) as entries:
                for entry in entries:
                    try:
                        is_directory = entry.is_dir(follow_symlinks=False)
                    except FileNotFoundError:
                        continue                  # 列出後消失：沒有東西可查
                    except OSError:
                        unknown = True
                        continue
                    if is_directory:
                        pending.append(entry.path)
                    elif entry.name == CREDENTIALS_NAME:
                        found.append(entry.path)
        except FileNotFoundError:
            continue
        except OSError:
            unknown = True
    return sorted(found), unknown


def _scan_reports(roots: Sequence[str | os.PathLike[str]], tag: str) -> tuple[list[str], list[str], bool]:
    """回傳（來源報告目錄, 帳密檔, 是否有查不清楚）；目錄名只認 ``tp-*-<標記>``，不跟隨連結。

    報告目錄要以 ``lstat`` 確認：只有「確認是連結或一般檔」與「確認已消失」才略過；權限不足或其他 I/O 錯誤都是
    查不清楚（``os.path.islink``／``isdir`` 會把這些錯誤折成 ``False``，帳密檔就被當成不存在）。
    """
    dirs: list[str] = []
    creds: list[str] = []
    unknown = False

    for item in roots:
        root = os.fspath(item)
        try:
            names = sorted(os.listdir(root))
        except FileNotFoundError:
            continue
        except OSError:
            unknown = True
            continue
        for name in names:
            if not (name.startswith("tp-") and name.endswith(f"-{tag}")):
                continue
            path = os.path.join(root, name)
            try:
                mode = os.lstat(path).st_mode
            except FileNotFoundError:
                continue                          # 列出後消失
            except OSError:
                unknown = True                    # 權限不足、I/O 錯誤：分不出是不是報告目錄
                continue
            if not stat.S_ISDIR(mode):
                continue                          # 確認是連結（lstat 不跟隨）或一般檔：不是來源報告目錄
            dirs.append(path)
            found, walk_unknown = _find_credentials(path)
            creds.extend(found)
            unknown = unknown or walk_unknown
    return dirs, creds, unknown


# ---------------------------------------------------------------- 對外介面


def survey(
    tag: str,
    *,
    not_before: int | None,
    proc_root: str | os.PathLike[str] = "/proc",
    clock: Callable[[], float] = time.monotonic,
    sleep: Callable[[float], None] = time.sleep,
    containers: bool = False,
    run: Callable[..., Any] = proc.run_cmd,
    tmux_sockets: Sequence[str | os.PathLike[str]] = (),
    report_roots: Sequence[str | os.PathLike[str]] = (),
    settle_s: float = SETTLE_TIMEOUT_S,
) -> Survey:
    """清點本側留下的資源（只讀）。

    ``not_before`` 是本側開始時間（boot-relative clock ticks，同 ``release_check.boot_ticks_now``；None＝不做時間篩選）。
    行程與 tmux 先輪詢最多 ``settle_s`` 秒等它們自然結束（``clock``、``sleep`` 可注入）；容器、網路與報告目錄在輪詢
    結束後各查一次。``tag`` 格式不符或 ``not_before`` 不合法時不掃描，回「查不清楚」。
    """
    if not isinstance(tag, str) or not TAG_PATTERN.fullmatch(tag):
        return Survey(tag="", problems=("side resource scan unavailable (tag)",))
    valid_not_before = release_check._valid_not_before(not_before)
    root = os.fspath(proc_root)

    found: list[dict[str, Any]] = []
    servers: list[dict[str, Any]] = []
    unknown: set[str] = set()
    if not valid_not_before:
        unknown.add("processes")      # 起點時間不合法就不知道哪些行程算本側：不掃描，也不當成乾淨
    deadline: float | None = None
    while True:
        pending: set[str] = set()
        if valid_not_before:
            found, processes_unknown = _scan_processes(root, tag, not_before)
            if processes_unknown:
                pending.add("processes")
        servers, tmux_unknown = _scan_tmux(tmux_sockets, run)
        if tmux_unknown:
            pending.add("tmux")
        if not found and not servers and not pending:
            break                      # 兩者都乾淨且查得清楚
        now = clock()
        if deadline is None:
            deadline = now + max(float(settle_s), 0.0)
        remaining = deadline - now
        if remaining <= 1e-9:          # 容差吸收浮點累加誤差，避免在期限上多查一次
            break
        sleep(min(SETTLE_POLL_S, remaining))
    unknown |= pending

    docker_containers: list[dict[str, str]] = []
    docker_networks: list[dict[str, str]] = []
    if containers:
        listed = _docker_items(run, ["docker", "ps", "-a", "--filter", f"name={tag}",
                                     "--format", "{{.ID}}\t{{.Names}}"], tag)
        if listed is None:
            unknown.add("containers")
        else:
            docker_containers = listed
        listed = _docker_items(run, ["docker", "network", "ls", "--filter", f"name={tag}",
                                     "--format", "{{.ID}}\t{{.Name}}"], tag)
        if listed is None:
            unknown.add("networks")
        else:
            docker_networks = listed

    report_dirs: list[str] = []
    credentials: list[str] = []
    if report_roots:
        report_dirs, credentials, reports_unknown = _scan_reports(report_roots, tag)
        if reports_unknown:
            unknown.add("credentials")

    counts = {"processes": len(found), "tmux": len(servers), "containers": len(docker_containers),
              "networks": len(docker_networks), "credentials": len(credentials)}
    problems = [f"side resources left behind ({kind}:{counts[kind]})" for kind in KINDS if counts[kind]]
    problems.extend(f"side resource scan unavailable ({kind})" for kind in KINDS if kind in unknown)
    return Survey(
        tag=tag,
        processes=tuple(found),
        tmux=tuple(servers),
        containers=tuple(docker_containers),
        networks=tuple(docker_networks),
        report_dirs=tuple(report_dirs),
        credentials=tuple(credentials),
        problems=tuple(problems),
    )


# ---------------------------------------------------------------- 唯讀命令


def _build_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(
        prog="python3 -m tools.stage3.side_resources",
        description="列出一側留下的資源（唯讀：不刪除、不送訊號）",
    )
    parser.add_argument("--tag", required=True, help="本側資源標記（16 個小寫十六進位字元）")
    parser.add_argument("--instance", required=True, type=Path, help="本側實例根（若有 resource-tag.txt 必須與 --tag 相符）")
    parser.add_argument("--not-before", type=int, default=None, help="本側開始時間（boot-relative clock ticks）；不給則不做時間篩選")
    parser.add_argument("--containers", action="store_true", help="另以 docker 查容器與網路")
    parser.add_argument("--tmux-socket", action="append", default=[], help="本側 tmux 的 socket 路徑（可重複）")
    parser.add_argument("--report-root", action="append", default=[], help="來源報告根目錄（可重複）")
    return parser


def _tag_matches_instance(tag: str, instance: Path) -> bool:
    """實例根記了標記就必須相符；沒有記（或實例根已不在）不阻擋清點。"""
    try:
        recorded = (instance / TAG_FILE).read_text(encoding="utf-8").strip()
    except FileNotFoundError:
        return True
    except (OSError, UnicodeError):
        return False
    return recorded == tag


def main(argv: Sequence[str] | None = None) -> int:
    parser = _build_parser()
    try:
        args = parser.parse_args(argv)
    except SystemExit as stop:
        return stop.code if isinstance(stop.code, int) else EXIT_INPUT
    if not TAG_PATTERN.fullmatch(args.tag):
        print("invalid resource tag", file=sys.stderr)
        return EXIT_INPUT
    if not _tag_matches_instance(args.tag, args.instance):
        print("resource tag does not match the instance", file=sys.stderr)
        return EXIT_INPUT
    result = survey(args.tag, not_before=args.not_before, containers=args.containers, settle_s=0.0,
                    tmux_sockets=args.tmux_socket, report_roots=args.report_root)
    document = result.document()
    document["instance"] = str(args.instance)
    print(json.dumps(document, ensure_ascii=False, sort_keys=True, separators=(",", ":")))
    return EXIT_RESIDUE if result.problems else EXIT_CLEAN


if __name__ == "__main__":
    sys.exit(main())
