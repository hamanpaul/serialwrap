"""子程序執行與程序句柄（stdlib only）。

`run_cmd` 為唯一的同步執行入口；逾時回傳 `rc=-1` 與 `timed_out=True`，不丟例外。
`spawn` 啟動背景程序，stdout／stderr 導向 cwd 下的 `spawn-<pid>.log`。

`run_cmd` 的兩個選用參數只給 L2／L3 引擎呼叫（T6-2 L2／L3 接線設計 EN-6、LK-3），預設都不改變既有行為：

- ``stop_grace_s``：大於 0 時，子行程自成 session；逾時或被中斷時對它送**一次** SIGINT，等它結束或寬限到期，
  到期才殺整個行程群組。逾時仍回 ``timed_out=True``；被中斷則在收尾後重拋，不吞掉。只管得到引擎自己的行程群組，
  自成 session 的孫行程（例如拋棄式 daemon）殺不到，由殘留清點（``side_resources``）列出。
- ``pass_fds``：額外交給子行程繼承的檔案描述子（bench 鎖）；只有呼叫端明確傳入才會外流。
"""

from __future__ import annotations

import json
import math
import os
import signal
import subprocess
import threading
import time
from dataclasses import dataclass
from pathlib import Path
from typing import Any, Callable, Mapping, Protocol, Sequence


@dataclass(frozen=True)
class CmdResult:
    rc: int            # timeout 時為 -1
    stdout: str | bytes
    stderr: str | bytes
    elapsed_s: float
    timed_out: bool


Runner = Callable[..., CmdResult]   # run(argv, *, env=None, timeout=None, cwd=None, bytes_output=False, **選用) -> CmdResult

# 殺掉行程群組後等待收屍與排空輸出的上限：孫行程仍握著管線（自成 session 且沒關輸出）時，不能無限等下去。
_REAP_TIMEOUT_S = 10.0


def _text(value: Any) -> str:
    if value is None:
        return ""
    if isinstance(value, bytes):
        return value.decode("utf-8", errors="replace")
    return str(value)


def _check_grace(value: object) -> float:
    if isinstance(value, bool) or not isinstance(value, (int, float)) or not math.isfinite(value) or value < 0:
        raise ValueError("stop_grace_s must be a finite number >= 0")
    return float(value)


def _kill_group(process: subprocess.Popen) -> None:
    """殺掉引擎的整個行程群組（引擎自成 session，所以群組編號就是它的 pid），並有界地收屍。

    只在引擎尚未被收屍時才用群組編號：已收屍的 pid 可能被重用，這時對群組送訊號不能當成找得到自己人。
    """
    if process.returncode is None:
        try:
            if hasattr(os, "killpg"):
                os.killpg(process.pid, signal.SIGKILL)
            else:   # 沒有行程群組的平台：只能殺引擎本身
                process.kill()
        except (ProcessLookupError, PermissionError):
            pass
    try:
        process.wait(timeout=_REAP_TIMEOUT_S)
    except subprocess.TimeoutExpired:
        pass


def _stop_with_grace(process: subprocess.Popen, grace_s: float) -> tuple[Any, Any, bool]:
    """對引擎送**一次** SIGINT，等它結束或寬限到期；到期才殺整個行程群組。

    回傳（stdout, stderr, 引擎是否在寬限內自行結束）。寬限期間又被中斷（例外往外傳）時也一定殺掉群組。
    """
    ended = False
    try:
        try:
            process.send_signal(signal.SIGINT)
        except ProcessLookupError:
            pass
        try:
            stdout, stderr = process.communicate(timeout=grace_s)
            ended = True
            return stdout, stderr, True
        except subprocess.TimeoutExpired:
            pass
    finally:
        if not ended:
            _kill_group(process)
    # 寬限到期：群組已殺。孫行程若仍握著管線，排空只等有限時間，取得多少算多少。
    try:
        stdout, stderr = process.communicate(timeout=_REAP_TIMEOUT_S)
    except subprocess.TimeoutExpired as exc:
        stdout, stderr = exc.stdout, exc.stderr
    return stdout, stderr, False


def _run_with_grace(argv: Sequence[str], *, env: Mapping[str, str] | None, timeout: float | None, cwd: Path | None,
                    bytes_output: bool, text_options: Mapping[str, Any], grace_s: float,
                    pass_fds: Sequence[int], start: float) -> CmdResult:
    """EN-6：引擎自成 session；逾時或被中斷時給它一次 SIGINT 與寬限收尾。"""
    process = subprocess.Popen(
        list(argv),
        env=dict(env) if env is not None else None,
        cwd=str(cwd) if cwd is not None else None,
        stdin=subprocess.DEVNULL,        # 自成 session 之後讀不到終端機；不讓引擎卡在背景讀取
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        start_new_session=True,
        pass_fds=tuple(pass_fds),
        **text_options,
    )
    try:
        try:
            stdout, stderr = process.communicate(timeout=timeout)
        except subprocess.TimeoutExpired:
            stdout, stderr, _ended = _stop_with_grace(process, grace_s)
            if not bytes_output:
                stdout, stderr = _text(stdout), _text(stderr)
            empty = b"" if bytes_output else ""
            return CmdResult(rc=-1, stdout=stdout or empty, stderr=stderr or empty,
                             elapsed_s=time.monotonic() - start, timed_out=True)
        except BaseException:
            # 被中斷（含任何非同步例外）：先讓引擎收尾，再把原例外原樣往外傳。
            _stop_with_grace(process, grace_s)
            raise
        empty = b"" if bytes_output else ""
        return CmdResult(rc=process.returncode, stdout=stdout or empty, stderr=stderr or empty,
                         elapsed_s=time.monotonic() - start, timed_out=False)
    finally:
        for stream in (process.stdout, process.stderr):
            if stream is not None:
                try:
                    stream.close()
                except OSError:
                    pass
        process.poll()


def run_cmd(argv: Sequence[str], *, env: Mapping[str, str] | None = None, timeout: float | None = None,
            cwd: Path | None = None, bytes_output: bool = False, stop_grace_s: float = 0,
            pass_fds: Sequence[int] = ()) -> CmdResult:
    """同步執行命令並擷取 stdout／stderr；逾時回傳 `rc=-1`、`timed_out=True`。

    預設維持 UTF-8 文字輸出；`bytes_output=True` 時保留 stdout／stderr 原始位元組，
    適用於以 NUL 分隔且可能含換行字元的 Git 路徑清單。

    `stop_grace_s` 與 `pass_fds` 見模組說明（EN-6、LK-3）；預設值下行為與先前完全相同。
    """
    start = time.monotonic()
    grace_s = _check_grace(stop_grace_s)
    text_options = {} if bytes_output else {"encoding": "utf-8", "errors": "replace"}
    if grace_s > 0:
        return _run_with_grace(argv, env=env, timeout=timeout, cwd=cwd, bytes_output=bytes_output,
                               text_options=text_options, grace_s=grace_s, pass_fds=pass_fds, start=start)
    extra: dict[str, Any] = {"pass_fds": tuple(pass_fds)} if pass_fds else {}
    try:
        cp = subprocess.run(
            list(argv),
            env=dict(env) if env is not None else None,
            cwd=str(cwd) if cwd is not None else None,
            timeout=timeout,
            capture_output=True,
            **text_options,
            **extra,
        )
    except subprocess.TimeoutExpired as exc:
        stdout = exc.stdout or (b"" if bytes_output else "")
        stderr = exc.stderr or (b"" if bytes_output else "")
        if not bytes_output:
            stdout, stderr = _text(stdout), _text(stderr)
        return CmdResult(rc=-1, stdout=stdout, stderr=stderr,
                         elapsed_s=time.monotonic() - start, timed_out=True)
    empty = b"" if bytes_output else ""
    return CmdResult(rc=cp.returncode, stdout=cp.stdout or empty, stderr=cp.stderr or empty,
                     elapsed_s=time.monotonic() - start, timed_out=False)


# L2／L3 引擎那一次呼叫的收尾寬限（秒）與 runner 傳入的 bench 鎖描述子（實例環境的 SW_STAGE3_BENCH_LOCK_FD）。
ENGINE_STOP_GRACE_S = 120
BENCH_LOCK_FD_ENV = "SW_STAGE3_BENCH_LOCK_FD"
_MAX_FD = 0x7FFFFFFF


def engine_run_options(env: Mapping[str, str]) -> dict[str, Any]:
    """引擎（TestPilot、realhw）那一次 ``run_cmd`` 呼叫的選項（EN-6、LK-3）：收尾寬限 120 秒，以及實例環境指定的 bench 鎖描述子。

    只有引擎呼叫使用；監管探測、git、docker 等探測命令一律不帶（不得把鎖外流給它們）。環境值不是十進位整數時
    不傳描述子：引擎會因繼承不到鎖而拒跑（LK-3、LK-4），不會退回自行取鎖。
    """
    options: dict[str, Any] = {"stop_grace_s": ENGINE_STOP_GRACE_S}
    raw = env.get(BENCH_LOCK_FD_ENV)
    if isinstance(raw, str) and raw.isascii() and raw.isdecimal() and int(raw) <= _MAX_FD:
        options["pass_fds"] = (int(raw),)
    return options


def run_json(run: Runner, argv: Sequence[str], **kw: Any) -> tuple[CmdResult, dict | None]:
    """執行命令並把 stdout 解析為 JSON object；非 object 或解析失敗回傳 `None`。"""
    res = run(argv, **kw)
    try:
        doc = json.loads(res.stdout)
    except (ValueError, RecursionError, TypeError):   # JSONDecodeError 為 ValueError 子類；另含整數位數上限與過深巢狀
        return res, None
    return res, doc if isinstance(doc, dict) else None


class ProcHandle(Protocol):
    pid: int

    def poll(self) -> int | None: ...
    def terminate(self) -> None: ...
    def kill(self) -> None: ...
    def wait(self, timeout: float | None = None) -> int: ...


Spawner = Callable[..., ProcHandle]   # spawn(argv, *, env=None, cwd=None) -> ProcHandle


class _SpawnedProc:
    """包住 Popen；輸出由背景執行緒寫入 `spawn-<pid>.log`，避免管線塞滿。

    寫檔失敗（磁碟滿、檔案被關閉等）只記錄於 `log_error`，之後仍持續排空 stdout，
    子程序不會因管線塞滿而卡住；觀察者可依 `log_error` 判定輸出是否完整。
    """

    def __init__(self, popen: subprocess.Popen, log_path: Path) -> None:
        self._popen = popen
        self.pid = popen.pid
        self.log_path = log_path
        self.log_error: str | None = None
        try:
            self._log = log_path.open("wb")          # 在建構當下同步開檔：失敗要直接丟例外，不可留下無人讀取的管線
        except OSError:
            popen.kill()
            popen.wait()
            if popen.stdout is not None:
                popen.stdout.close()
            raise
        self._pump = threading.Thread(target=self._copy_output, daemon=True)
        self._pump.start()

    def _record_error(self, exc: BaseException) -> None:
        if self.log_error is None:                 # 只保留第一個錯誤，後續錯誤不覆寫
            self.log_error = f"{type(exc).__name__}: {exc}"

    def _copy_output(self) -> None:
        stream = self._popen.stdout
        try:
            if stream is None:
                return
            failed = False
            for chunk in iter(lambda: stream.read(4096), b""):
                if failed:                         # 寫檔已失敗：只排空、不再寫，避免子程序卡在滿的管線
                    continue
                try:
                    self._log.write(chunk)
                    self._log.flush()
                except (OSError, ValueError) as exc:
                    self._record_error(exc)
                    failed = True
        except (OSError, ValueError) as exc:       # 讀取端異常（管線被關閉等）
            self._record_error(exc)
        finally:
            try:
                self._log.close()
            except (OSError, ValueError) as exc:
                self._record_error(exc)

    def poll(self) -> int | None:
        return self._popen.poll()

    def terminate(self) -> None:
        self._popen.terminate()

    def kill(self) -> None:
        self._popen.kill()

    def wait(self, timeout: float | None = None) -> int:
        rc = self._popen.wait(timeout=timeout)
        self._pump.join(timeout=5)
        return rc


def spawn(argv: Sequence[str], *, env: Mapping[str, str] | None = None, cwd: Path | None = None) -> ProcHandle:
    """啟動背景程序；輸出寫入工作目錄下的 `spawn-<pid>.log`。"""
    base = Path(cwd) if cwd is not None else Path.cwd()
    popen = subprocess.Popen(
        list(argv),
        env=dict(env) if env is not None else None,
        cwd=str(base),
        stdout=subprocess.PIPE,
        stderr=subprocess.STDOUT,
    )
    return _SpawnedProc(popen, base / f"spawn-{popen.pid}.log")
