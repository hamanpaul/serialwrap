"""起停本側 daemon（T6-2 L2／L3 接線設計 §2.6，AC-1、AC-2、AC-4）。

- ``listener``（AC-2）：現在監聽本側 endpoint 的行程是誰。pid 由核心的 ``SO_PEERCRED`` 提供，不靠對方自報，也不比對
  先前記錄的 pid（L3 有案例會重啟本側 daemon）。
- ``activate``（AC-1）：執行一次起動命令，確認監聽者就是它回報的那個行程，回傳所有權紀錄。
- ``deactivate``（AC-4）：依判定表決定要不要送 stop。**只有當下核對為本側才送**；核對不了就不送，交人工處理。

本模組不送訊號、不呼叫 systemctl、不執行 ``setup``、不帶 ``--force-spawn``、不刪檔；命令列由呼叫端給定，只經 ``run`` 執行。
回報文字只放受控字串。只攔一般例外：中斷原樣往外傳，由執行器決定要不要再試一次。
"""

from __future__ import annotations

import json
import os
import re
import socket
import struct
import time
from collections.abc import Callable, Mapping, Sequence
from dataclasses import dataclass
from pathlib import Path
from typing import Any

from tools.stage3 import daemon_identity, proc, release_check
from tools.stage3.reason_codes import HarnessError
from tools.stage3.safe_text import exception_label, value_label

INFRA_CODE = "HARNESS_SUITE_INFRA_ERROR"
UNCONFIRMED_CODE = "HARNESS_RELEASE_UNCONFIRMED"

COMMAND_TIMEOUT_S = 60          # 起、停各一次命令的上限；``daemon start`` 自己最多等約 10 秒
CONNECT_TIMEOUT_S = 2.0
LISTENER_WAIT_S = 15.0          # 判定表列 6：等監聽者出現的上限與間隔
LISTENER_POLL_S = 0.5

# 監聽者核對的四種結果（AC-2）
NONE = "none"
OURS = "ours"
OTHER = "other"
UNKNOWN = "unknown"

# 起 daemon 的結果（AC-4 判定表第二欄）
NOT_ENTERED = "not_entered"
STARTED = "ok"
START_FAILED = "failed"
NO_RETURN = "no_return"         # 逾時或被中斷，包括 daemon 已起來、所有權還沒存下的時刻

_ERROR_CODE = re.compile(r"[A-Z][A-Z0-9_]*")


@dataclass(frozen=True)
class Listener:
    """監聽者核對結果；只有 ``ours`` 的 ``pid``、``starttime``、``image`` 都有值。"""

    state: str
    pid: int | None = None
    starttime: int | None = None
    image: str | None = None


@dataclass(frozen=True)
class Ownership:
    """本側 daemon 的所有權紀錄。"""

    pid: int
    starttime: int
    image: str


@dataclass(frozen=True)
class Deactivation:
    """停止結果：判定表列號、決定動作時的監聽者、stop 命令的 rc（沒送為 None）與問題。"""

    row: int
    listener: str | None = None
    listener_pid: int | None = None
    rc: int | None = None
    problems: tuple[str, ...] = ()

    @property
    def reason_code(self) -> str | None:
        return UNCONFIRMED_CODE if self.problems else None


# ---------------------------------------------------------------- AC-2：監聽者核對


def _known_start(not_before: Any) -> bool:
    """本側開始時間是否明確。別處的 None 是「不篩選」，這裡不能照用：不知道何時開始，就證明不了是本側起的。"""
    return type(not_before) is int and not_before >= 0


def _socket_path(endpoint: Any) -> bool:
    """endpoint 是否為 socket 的絕對路徑；其他寫法連不上只代表寫法不合，不代表沒有人在聽。"""
    return isinstance(endpoint, str) and os.path.isabs(endpoint)


def _identify(client: socket.socket, *, manifest: Any, bundle_root: Any, not_before: Any, proc_root: str) -> Listener:
    """已經連上：每一項都明確成立才是本側，任何一項不成立或讀不到都是別人。"""
    try:
        size = struct.calcsize("3i")
        pid, uid, _gid = struct.unpack("3i", client.getsockopt(socket.SOL_SOCKET, socket.SO_PEERCRED, size))
    except (AttributeError, OSError, struct.error):
        return Listener(OTHER)
    if pid <= 0:
        return Listener(OTHER)
    other = Listener(OTHER, pid=pid)
    if uid != os.geteuid() or not _known_start(not_before):
        return other
    proc_dir = os.path.join(proc_root, str(pid))
    started = release_check.PosixProbe._read_starttime(proc_dir, pid)
    if started is None or started[1] < not_before:
        return other
    try:
        from realhw.deployed_content import live_daemon

        measured = live_daemon(pid, Path(bundle_root), proc_root=proc_root)
        implementation, _reason = daemon_identity.classify(measured, manifest, bundle_root)
        # 分類器不讀宣告，所以要另外確認分出來的正是本側宣告的實作。
        if implementation is None or implementation != manifest["components"]["daemon"]["implementation"]:
            return other
        image = measured["image_path"]
    except Exception:  # noqa: BLE001 - 量測途中檔案消失、權限不足、manifest 形狀不合：都證明不了是本側
        return other
    # 量測期間這個 pid 換了行程（結束後編號被重用）：上面量到的就不是同一個行程。
    again = release_check.PosixProbe._read_starttime(proc_dir, pid)
    if again is None or again[1] != started[1]:
        return other
    return Listener(OURS, pid=pid, starttime=started[1], image=image)


def listener(
    endpoint: str,
    *,
    manifest: Mapping[str, Any],
    bundle_root: str | os.PathLike[str],
    not_before: int | None,
    proc_root: str | os.PathLike[str] = "/proc",
) -> Listener:
    """核對現在監聽 ``endpoint`` 的行程（AC-2）。

    ``none``：連線被拒或 socket 檔不存在；``ours``：uid、啟動時間、映像與命令列都是本側；``other``：連得上但不能證明是
    本側；``unknown``：其他連線錯誤。
    """
    if not _socket_path(endpoint) or not hasattr(socket, "AF_UNIX"):
        return Listener(UNKNOWN)
    try:
        client = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
    except OSError:
        return Listener(UNKNOWN)
    with client:
        try:
            client.settimeout(CONNECT_TIMEOUT_S)
            client.connect(endpoint)
        except (FileNotFoundError, ConnectionRefusedError):
            return Listener(NONE)
        except (OSError, ValueError):
            return Listener(UNKNOWN)
        return _identify(client, manifest=manifest, bundle_root=bundle_root, not_before=not_before,
                         proc_root=os.fspath(proc_root))


def _observe(listener: Callable[..., Any], endpoint: str, not_before: int | None) -> Listener:
    """呼叫監聽者核對；拋例外或回傳不認得的狀態都是 ``unknown``。"""
    try:
        seen = listener(endpoint, not_before=not_before)
        if seen.state in (NONE, OURS, OTHER):
            return Listener(seen.state, pid=seen.pid, starttime=seen.starttime, image=seen.image)
    except Exception:  # noqa: BLE001 - 核對不了就不能當成沒有人、更不能當成本側
        pass
    return Listener(UNKNOWN)


# ---------------------------------------------------------------- 命令結果


def _last_document(stdout: Any) -> dict[str, Any] | None:
    """stdout 最後一行的 JSON 物件；只以換行切行（JSON 字串內可能有 ``splitlines`` 會切開的字元）。"""
    line = proc._text(stdout).rstrip("\r\n").rsplit("\n", 1)[-1]
    try:
        document = json.loads(line)
    except (ValueError, RecursionError):
        return None
    return document if isinstance(document, dict) else None


def _command_problem(result: Any, document: Mapping[str, Any] | None) -> str | None:
    """起、停命令共同的成功條件：沒逾時、rc 0、最後一行是 JSON 物件、``ok`` 為真。"""
    if result.timed_out:
        return "timed out"
    if result.rc != 0:
        return f"rc={value_label(result.rc)}"
    if document is None:
        return "output is not a json object"
    if document.get("ok") is not True:
        return "not ok"
    return None


def _with_error_code(reason: str, document: Mapping[str, Any] | None) -> str:
    code = document.get("error_code") if document is not None else None
    if isinstance(code, str) and _ERROR_CODE.fullmatch(code):
        return f"{reason} error_code={code}"
    return reason


# ---------------------------------------------------------------- AC-1：起


def _activate_failed(reason: str) -> HarnessError:
    return HarnessError(INFRA_CODE, f"activate failed: {reason}")


def activate(
    argv: Sequence[str],
    *,
    env: Mapping[str, str],
    endpoint: str,
    not_before: int | None,
    listener: Callable[..., Any],
    run: Callable[..., Any] = proc.run_cmd,
) -> Ownership:
    """起本側 daemon 並回傳所有權紀錄；任何一項不成立都拋 ``HarnessError``，不重試、不停止（AC-1）。"""
    # 這兩項不成立時，起動之後一定核對不出本側，``deactivate`` 也就不會送 stop：必須在任何副作用之前拒絕。
    if not _known_start(not_before):
        raise _activate_failed("side start time unknown")
    if not _socket_path(endpoint):
        raise _activate_failed("endpoint is not an absolute path")
    try:
        os.makedirs(os.path.dirname(endpoint), mode=0o700, exist_ok=True)
    except OSError as exc:
        raise _activate_failed(f"endpoint directory unavailable ({exception_label(exc)})") from None
    try:
        result = run(list(argv), env=dict(env), timeout=COMMAND_TIMEOUT_S)
    except Exception as exc:  # noqa: BLE001 - 找不到執行檔、權限不足等
        raise _activate_failed(f"command not executed ({exception_label(exc)})") from None
    document = _last_document(result.stdout)
    problem = _command_problem(result, document)
    if problem is None:
        if document.get("already_running"):
            problem = "daemon already running"      # 同一 endpoint 原本就有 daemon：不是本側剛起的
        elif type(document.get("pid")) is not int or document["pid"] <= 0:
            problem = "pid not reported"
    if problem is not None:
        raise _activate_failed(_with_error_code(problem, document))
    seen = _observe(listener, endpoint, not_before)
    if seen.state != OURS:
        raise _activate_failed(f"listener not confirmed ({seen.state})")
    if seen.pid != document["pid"]:
        raise _activate_failed("listener is not the reported process")
    return Ownership(pid=seen.pid, starttime=seen.starttime, image=seen.image)


# ---------------------------------------------------------------- AC-4：停


def _side_processes(probe: release_check.ReleaseProbe, match_paths: Sequence[str], not_before: int | None) -> bool | None:
    """測試包的行程：有、確定沒有、掃描失敗（None）。只掃一次；沒有比對路徑時掃不到不代表沒有。"""
    if not match_paths:
        return None
    raw = release_check._safe_probe(probe, "scan_by_exe", match_paths, not_before=not_before)
    scan = release_check.validate_exe_scan(raw, not_before=not_before)
    return None if scan is None else bool(scan.pids)


def _stop(seen: Listener, argv: Sequence[str], env: Mapping[str, str], run: Callable[..., Any]) -> Deactivation:
    """判定表列 2：送一次 stop。"""
    rc: int | None = None
    try:
        result = run(list(argv), env=dict(env), timeout=COMMAND_TIMEOUT_S)
    except Exception as exc:  # noqa: BLE001 - 停不了要回報，不能讓後面的釋放驗證跟著略過
        problem: str | None = f"command not executed ({exception_label(exc)})"
    else:
        rc = result.rc if type(result.rc) is int else None
        document = _last_document(result.stdout)
        problem = _command_problem(result, document)
        if problem is not None:
            problem = _with_error_code(problem, document)
    problems = () if problem is None else (f"deactivate failed: {problem}",)
    return Deactivation(row=2, listener=seen.state, listener_pid=seen.pid, rc=rc, problems=problems)


def deactivate(
    outcome: str,
    *,
    argv: Sequence[str],
    env: Mapping[str, str],
    endpoint: str,
    not_before: int | None,
    listener: Callable[..., Any],
    probe: release_check.ReleaseProbe,
    match_paths: Sequence[str],
    run: Callable[..., Any] = proc.run_cmd,
    clock: Callable[[], float] = time.monotonic,
    sleep: Callable[[float], None] = time.sleep,
) -> Deactivation:
    """依 AC-4 判定表停止本側 daemon；結果寫在回傳值，不拋一般例外。

    先核對監聽者，是本側就立刻送 stop，中間不做別的事。``outcome`` 只決定沒有人監聽時怎麼判：不認得的值走「成功起過」
    的列，那幾列一定會留下問題，不會被當成乾淨。
    """
    if outcome == NOT_ENTERED:
        return Deactivation(row=1)
    seen = _observe(listener, endpoint, not_before)
    if seen.state == NONE:
        present = _side_processes(probe, match_paths, not_before)
        if outcome not in (START_FAILED, NO_RETURN):
            if present is False:
                return Deactivation(row=4, listener=NONE, problems=("side daemon exited before deactivate",))
            return Deactivation(row=5, listener=NONE, problems=("side daemon present but not listening",))
        if present is None:
            return Deactivation(row=8, listener=NONE, problems=("side process scan unavailable",))
        if present is False:
            return Deactivation(row=7, listener=NONE)     # 起 daemon 失敗本身已經記為 INFRA
        # 列 6：行程在、還沒開始監聽。等它出現監聽者，再照列 2 或列 3 處理。
        deadline = clock() + LISTENER_WAIT_S
        while seen.state == NONE:
            remaining = deadline - clock()
            if remaining <= 1e-9:                         # 容差吸收浮點累加誤差
                return Deactivation(row=5, listener=NONE, problems=("side daemon present but not listening",))
            sleep(min(LISTENER_POLL_S, remaining))
            seen = _observe(listener, endpoint, not_before)
    if seen.state != OURS:
        return Deactivation(row=3, listener=seen.state, listener_pid=seen.pid,
                            problems=("side endpoint listener not confirmed; not stopped",))
    return _stop(seen, argv, env, run)
