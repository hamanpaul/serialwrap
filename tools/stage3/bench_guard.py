"""每側起 daemon 之前的動態守門（T6-2 L2／L3 接線設計 §2.4，BG-1～BG-5）。

``check`` 只做唯讀查詢：讀 ``/proc``、列 ``/dev/serial``、探測 endpoint，以及經 ``run`` 執行三類查詢命令（``systemctl
is-enabled``／``is-active``、``usbipd state``、manifest 指定的跨 OS 探測）。它不啟動 daemon、不開序列埠、不送訊號、不刪檔。

每一項查詢都有三種結果：成立、不成立、查不清楚。**查不清楚一律當成不成立**：

- BG-1 沒有其他 pytest、testpilot run；
- BG-2 沒有任何 serialwrapd；
- BG-3 沒有 systemd 監管（只有 L3），判讀沿用 L3 adapter（EN-1）；
- BG-4 另一個作業系統沒有持有板子，沿用 ``realhw.preflight.cross_os_holder_check``，探測輸出自己說失敗也算查不清楚；
- BG-5 endpoint 沒人用、主機上的序列裝置恰好是宣告的那幾個；L3 另核對 USB 身分（UB-1）。

任一項不成立就拋 ``HarnessError``：BG-3 是 ``HARNESS_FAILURE_RETENTION_UNVERIFIED``，其餘是
``HARNESS_SUITE_INFRA_ERROR``。說明文字只放受控字串，不含命令列、路徑或例外訊息。

``realhw`` 在函式內才載入：載入本模組不得連帶載入引擎。
"""

from __future__ import annotations

import json
import os
import re
from collections.abc import Callable, Iterable, Mapping, Sequence
from dataclasses import dataclass
from pathlib import Path
from types import SimpleNamespace
from typing import Any

from tools.stage3 import proc, release_check
from tools.stage3.reason_codes import HarnessError
from tools.stage3.suites import l2_regression, l3_realhw

INFRA_CODE = "HARNESS_SUITE_INFRA_ERROR"
USBIPD_TIMEOUT_S = 30.0

_SCAN_UNAVAILABLE = "serialwrapd scan unavailable"

# BG-1：與 realhw.preflight 的 _other_pytest、_external_testpilot 同一組判斷（那兩個函式寫死讀 /proc，而且會略過讀不到的
# 行程，所以不能直接呼叫）。引擎起跑時還會用它們再查一次：這裡若比較寬，就會拖到 reset 之後才被引擎拒跑。
_PYTEST_ARGV = re.compile(r"pytest", re.I)
_PYTEST_NAME = re.compile(r"pytest(?:\.exe)?", re.I)
_TESTPILOT_ARGV = re.compile(r"(?:^|[\\/])?testpilot(?:\.exe)?[\"']?\s+ru(?:n)?\b", re.I)
_TESTPILOT_NAME = re.compile(r"testpilot(?:\.exe)?", re.I)
_DAEMON_NAME = "serialwrapd"


@dataclass(frozen=True)
class Clearance:
    """守門通過；``notes`` 是要寫進報告的受控字串。"""

    notes: tuple[str, ...] = ()


def _refuse(detail: str, code: str = INFRA_CODE) -> HarnessError:
    return HarnessError(code, detail)


# ---------------------------------------------------------------- BG-1、BG-2：行程


def _is_serialwrapd_argv(argv: Sequence[str]) -> bool:
    """與 CLI 的 ``is_serialwrapd_argv``（``sw-pal`` 的 proc_scan）相同的四條規則。"""
    if not argv:
        return False
    return (
        argv[0].rsplit("/", 1)[-1] == _DAEMON_NAME
        or any(part.endswith("serialwrapd.py") for part in argv)
        or any("/" in part and part.rsplit("/", 1)[-1] == _DAEMON_NAME for part in argv[1:])
        or any(pair == ("-m", "sw_core.daemon") for pair in zip(argv, argv[1:]))
    )


def _exited(probe: release_check.PosixProbe, proc_dir: str, pid: int) -> bool | None:
    """沒有命令列的行程是否已經結束；查不清楚回 None。

    只看行程自己的狀態不夠：主執行緒先結束、其他執行緒還在跑時，它也顯示 ``Z``，而且命令列同樣是空的。這種行程認不出
    是什麼（Python 實作的 daemon 名稱只是 ``python3``），所以也算查不清楚。
    """
    try:
        status = probe._read_stat(pid)
    except (OSError, ValueError):
        return None
    if status is None:
        return True if probe._process_vanished(proc_dir) else None
    if status[0] not in ("Z", "X"):
        return False
    try:
        os.stat(os.path.join(proc_dir, "task"))
    except FileNotFoundError:
        return True                               # 執行緒清單已經不在：整個行程都結束了
    except OSError:
        return None
    if probe._all_threads_exited(proc_dir) or probe._process_vanished(proc_dir):
        return True
    return None


def _conflicting_process(proc_root: str) -> str | None:
    """回傳第一個衝突行程的受控說明；沒有衝突回 None。列舉失敗或讀不到某個行程就拒絕。"""
    probe = release_check.PosixProbe()
    probe._PROC_ROOT = proc_root
    # hidepid 會讓別人的行程整個看不見：列舉成功也不代表沒有。
    if probe._proc_scans_available() is not True:
        raise _refuse(_SCAN_UNAVAILABLE)
    try:
        names = sorted((name for name in os.listdir(proc_root) if name.isascii() and name.isdecimal()), key=int)
    except OSError:
        raise _refuse(_SCAN_UNAVAILABLE) from None
    for name in names:
        pid = int(name)
        if pid == os.getpid():
            continue
        proc_dir = os.path.join(proc_root, name)
        try:
            raw = Path(proc_dir, "cmdline").read_bytes()
        except OSError:
            if probe._process_vanished(proc_dir):
                continue
            raise _refuse(_SCAN_UNAVAILABLE) from None
        argv = [part.decode("utf-8", errors="replace") for part in raw.split(b"\0") if part]
        found: str | None = None
        if argv:
            text = " ".join(argv)
            if _PYTEST_ARGV.search(text):
                found = "another pytest process is running"
            elif _TESTPILOT_ARGV.search(text):
                found = "another testpilot run is in progress"
            elif _is_serialwrapd_argv(argv):
                found = "a serialwrapd process is running"
        else:
            # 沒有命令列（核心執行緒、殭屍、正在結束的行程）：只剩名稱可以判斷。
            named = probe._read_starttime(proc_dir, pid)
            if named is None:
                if probe._process_vanished(proc_dir):
                    continue
                raise _refuse(_SCAN_UNAVAILABLE)
            if _PYTEST_NAME.fullmatch(named[0]):
                found = "another pytest process is running"
            elif _TESTPILOT_NAME.fullmatch(named[0]):
                found = "another testpilot run is in progress"
            else:
                exited = _exited(probe, proc_dir, pid)
                if exited is None:
                    raise _refuse(_SCAN_UNAVAILABLE)
                if not exited and named[0] == _DAEMON_NAME:
                    found = "a serialwrapd process is running"
        if found is not None:
            return f"{found} (pid={pid})"
    return None


# ---------------------------------------------------------------- BG-3：systemd 監管


def _require_no_supervisor(run: Callable[..., Any]) -> None:
    """兩個 scope 的 ``is-enabled``、``is-active`` 都明確回「不存在、沒在跑」才通過；命令列與判讀同 L3 adapter。"""
    for scope in ("user", "system"):
        for verb in ("is-enabled", "is-active"):
            argv = ["systemctl", *(["--user"] if scope == "user" else []), verb, l3_realhw.SERVICE_UNIT]
            answer = l3_realhw._probe(run, argv, os.environ, l3_realhw._PROBE_TIMEOUT_S)
            if not l3_realhw._systemd_absent(answer, verb):
                raise _refuse(f"systemd {scope} unit present or unverifiable", l3_realhw.RETENTION_CODE)


# ---------------------------------------------------------------- BG-4：另一個作業系統


def _declares_failure(stdout: str) -> bool:
    """探測輸出是否自己說失敗：有 ``ok`` 而不是 ``true``。``cross_os_holder_check`` 不看 ``ok``，會把失敗時的空 sessions
    當成沒有人持有。沒有 ``ok``、只有 sessions 的形狀照舊有效。不是 JSON 時例外往外傳，由呼叫端算成查不清楚。
    """
    document = json.loads(stdout)
    return not isinstance(document, dict) or document.get("ok", True) is not True


def _cross_os_state(argv: Sequence[str], boards: Sequence[Mapping[str, Any]], run: Callable[..., Any]) -> str:
    """``clear``／``held``／``unconfigured``／``unknown``；它附帶的說明含原始輸出，一律丟掉。"""

    def bridged(command: Sequence[str], *, timeout: float | None = None, **_options: Any) -> Any:
        result = run(list(command), timeout=timeout)
        stdout = proc._text(result.stdout)
        succeeded = not result.timed_out and result.rc == 0 and not _declares_failure(stdout)
        return SimpleNamespace(returncode=0 if succeeded else 1, stdout=stdout, stderr="")

    try:
        from realhw.preflight import cross_os_holder_check

        config = {"cross_os_probe_argv": list(argv), "boards": [dict(board) for board in boards]}
        state, _detail = cross_os_holder_check(config, [], run=bridged)
    except Exception:  # noqa: BLE001 - 查不清楚（含過深的 JSON）
        return "unknown"
    return state if state in ("clear", "held", "unconfigured") else "unknown"


# ---------------------------------------------------------------- BG-5：endpoint、序列裝置、USB 身分


def _resolve(path: str | os.PathLike[str]) -> str | None:
    """解析到實際存在的檔；懸空或讀不到回 None（非 strict 的 realpath 會把懸空連結解析成看似正常的路徑）。"""
    try:
        return os.path.realpath(path, strict=True)
    except (OSError, ValueError):
        return None


def _host_devices(directories: Iterable[str | os.PathLike[str]]) -> set[str]:
    """by-id、by-path 解析後的實體路徑集合；只列目錄，不開裝置。目錄不存在是「沒有裝置」，其他錯誤是查不清楚。"""
    devices: set[str] = set()
    unresolved = 0
    for directory in directories:
        try:
            names = os.listdir(directory)
        except FileNotFoundError:
            continue
        except OSError:
            raise _refuse("serial device listing unavailable") from None
        for name in names:
            device = _resolve(os.path.join(directory, name))
            if device is None:
                unresolved += 1
            else:
                devices.add(device)
    if unresolved:
        raise _refuse(f"serial device link not resolvable ({unresolved})")
    return devices


def _require_declared_devices(device_paths: Sequence[str], directories: Iterable[str | os.PathLike[str]]) -> None:
    host = _host_devices(directories)
    declared = {device for device in map(_resolve, device_paths) if device is not None}
    undeclared = len(host - declared)
    if undeclared:
        raise _refuse(f"undeclared serial device on host ({undeclared})")
    # 與宣告的筆數比，不是與集合比：兩個宣告路徑指到同一個裝置時，集合仍會相等，但實際少了一塊板。
    missing = len(device_paths) - len(host & declared)
    if missing:
        raise _refuse(f"declared serial device missing ({missing})")


def _usb_identity_confirmed(usbipd_exe: str | os.PathLike[str] | None, by_id_dir: str | os.PathLike[str],
                            boards: Sequence[Mapping[str, Any]], run: Callable[..., Any]) -> bool:
    """UB-1：全部板子的 BUSID、serial 與宣告路徑逐項相符；沒有設定、命令失敗、輸出不合都不成立。"""
    if not usbipd_exe:
        return False
    try:
        from realhw.drivers import usb_identity_confirmed

        result = run([os.fspath(usbipd_exe), "state"], timeout=USBIPD_TIMEOUT_S)
        if result.timed_out or result.rc != 0:
            return False
        return usb_identity_confirmed(proc._text(result.stdout), Path(by_id_dir), [dict(board) for board in boards],
                                      require_link=True) is True
    except Exception:  # noqa: BLE001 - 查不清楚就是不成立
        return False


# ---------------------------------------------------------------- 對外介面


def check(
    layer: str,
    *,
    endpoint: str,
    device_paths: Sequence[str],
    by_id_dir: str | os.PathLike[str] = "/dev/serial/by-id",
    by_path_dir: str | os.PathLike[str] = "/dev/serial/by-path",
    boards: Sequence[Mapping[str, Any]] = (),
    cross_os_probe_argv: Sequence[str] = (),
    usbipd_exe: str | os.PathLike[str] | None = None,
    proc_root: str | os.PathLike[str] = "/proc",
    probe: release_check.ReleaseProbe,
    run: Callable[..., Any] = proc.run_cmd,
) -> Clearance:
    """依 BG-1～BG-5 逐項檢查；全部明確成立才回傳 ``Clearance``，否則拋 ``HarnessError``。

    ``boards`` 是 ``dut.boards`` 的逐板設定（``com``、``serial``、``busid``、``device_by_id``）；``device_paths`` 是
    ``release.device_paths``。
    """
    if layer not in (l2_regression.LAYER, l3_realhw.LAYER):
        raise _refuse("bench guard layer not supported")     # 不認得的層不能當成 L2：會少查 L3 的項目
    supervised_layer = layer == l3_realhw.LAYER
    notes: list[str] = []

    conflict = _conflicting_process(os.fspath(proc_root))
    if conflict is not None:
        raise _refuse(conflict)

    if supervised_layer:
        _require_no_supervisor(run)

    cross_os = _cross_os_state(cross_os_probe_argv, boards, run)
    if cross_os == "held":
        raise _refuse("bench device held by the other operating system")
    if cross_os == "unconfigured" and not supervised_layer:
        # L2 不拔 USB，BG-5 已證明板子在 Linux 這一側。
        notes.append("cross-os holder check not configured")
    elif cross_os != "clear":
        raise _refuse(f"cross-os holder state {cross_os}")

    connectable = release_check._safe_probe(probe, "endpoint_connectable", endpoint)
    if connectable is True:
        raise _refuse("side endpoint already has a listener")
    if connectable is not False:
        raise _refuse("side endpoint state unknown")
    _require_declared_devices(device_paths, (by_id_dir, by_path_dir))
    if supervised_layer and not _usb_identity_confirmed(usbipd_exe, by_id_dir, boards, run):
        raise _refuse("usb identity not confirmed")
    return Clearance(notes=tuple(notes))
