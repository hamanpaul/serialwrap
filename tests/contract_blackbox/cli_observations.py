"""Stage 3 contract-blackbox 的 CLI 觀測寫入端（``stage3-cli-observations.v1``，Task 5B-2）。

設了 ``SW_STAGE3_CLI_LOG=<path>`` 時，四個黑箱 CLI helper（``bb_harness.run_cli``、slice21
``Slice21Daemon.sw``、``bb_p7.cli_json``、``bb_l15.run_cli``）以 ``observed_call()`` 包住每次 CLI 子行程，
把呼叫逐行寫進 ``<path>``；未設 env 時完全不動作（不取號、不建檔、不註冊退出處理）。

寫入規則（design-newwork §7.2）：

1. **開始時取號、完成後依號延後寫出**：呼叫開始時在行程內的鎖中取號 ``n``；完成後放進記憶體的 pending 表，
   寫出指標只在 ``n`` 等於下一個待寫號碼時前進，一次寫出所有連續完成的列。``call_index`` 因此依開始順序，
   且恆等於行號減 1；原始檔只 append，不改寫既有列。
2. **列格式**：``sort_keys``＋緊湊分隔符的 JSON 加 LF。
   - 正常完成：``{"argv","call_index","rc","stdout"}``（stdout 為字串；bytes 以 UTF-8 ``errors="replace"`` 解碼）；
   - 逾時（``subprocess.TimeoutExpired``）：``{"argv","call_index","rc":null,"stdout":null,"timeout":true}``，不寫部分輸出；
   - 其他例外：``{"argv","call_index","error":"<例外型別名>","rc":null,"stdout":null}``，只記型別名，不記訊息；
   - 行程結束時仍未完成：``error:"incomplete"``。
   例外一律原樣重新拋出，測試行為不變。
3. **退出處理**：第一次取號時註冊 ``atexit`` flush（不是第一次寫出時）；plugin 的 ``pytest_sessionfinish`` 另外呼叫
   同一個 ``flush()``。flush 可重複呼叫：把所有已取號未完成的號碼寫成 ``incomplete`` 列、寫出全部 pending，
   之後寫入端關閉；關閉後才到的完成事件與新的取號請求一律丟棄（不配號、不記錄）。
4. **建檔**：以 append 開檔，第一次寫出時才建檔；零呼叫時不建檔（pytest 模式由 plugin 在 sessionfinish 補 0 位元組檔）。

本模組以固定名稱 ``sw_stage3_cli_observations`` 登記在 ``sys.modules``（見 ``bb_harness``），使同一行程內
所有 helper 與 plugin 共用同一個寫入端；stdlib-only，不得 import sw_core／serialwrap／serialwrapd。
"""
from __future__ import annotations

import atexit
import json
import os
import subprocess
import threading
from typing import Any, Sequence

CLI_LOG_ENV = "SW_STAGE3_CLI_LOG"
MODULE_NAME = "sw_stage3_cli_observations"
INCOMPLETE = "incomplete"


def _token(value: Any) -> str:
    if isinstance(value, os.PathLike):
        value = os.fspath(value)
    if isinstance(value, bytes):
        return os.fsdecode(value)
    return str(value)


def _text(value: Any) -> str:
    if isinstance(value, bytes):
        return value.decode("utf-8", errors="replace")
    if value is None:
        return ""
    return str(value)


def _encode(row: dict[str, Any]) -> bytes:
    text = json.dumps(row, sort_keys=True, separators=(",", ":"), ensure_ascii=False)
    try:
        return (text + "\n").encode("utf-8")
    except UnicodeEncodeError:
        # 只有字串含孤立 surrogate 時才會走到這裡：改用 ASCII 轉義，仍是合法 UTF-8 的單行 JSON。
        return (json.dumps(row, sort_keys=True, separators=(",", ":"), ensure_ascii=True) + "\n").encode("ascii")


class CliObservationLog:
    """行程內唯一的 CLI 觀測寫入端；所有狀態只在 ``_lock`` 內讀寫。"""

    def __init__(self) -> None:
        self._lock = threading.Lock()
        self._path: str | None = None
        self._next_index = 0
        self._next_write = 0
        self._open: dict[int, list[str]] = {}
        self._done: dict[int, bytes] = {}
        self._closed = False
        self._atexit_registered = False
        self.write_error: str | None = None

    def allocate(self, argv: Sequence[Any]) -> int | None:
        """呼叫開始時取號；未設 env 或寫入端已關閉時回 None（不記錄）。"""
        path = os.environ.get(CLI_LOG_ENV)
        if not path:
            return None
        tokens = [_token(value) for value in argv]
        with self._lock:
            if self._closed:
                return None
            if self._path is None:
                self._path = path
            if not self._atexit_registered:
                atexit.register(self.flush)
                self._atexit_registered = True
            index = self._next_index
            self._next_index += 1
            self._open[index] = tokens
            return index

    def complete(self, index: int, **fields: Any) -> None:
        """記下第 ``index`` 號的結果；flush 之後才到的完成事件丟棄。"""
        with self._lock:
            argv = self._open.pop(index, None)
            if argv is None or self._closed:
                return
            self._done[index] = _encode({"argv": argv, "call_index": index, **fields})
            self._drain_locked()

    def flush(self) -> None:
        """寫成 incomplete 列並寫出全部 pending，然後關閉寫入端；可重複呼叫。"""
        with self._lock:
            if self._closed:
                return
            for index in sorted(self._open):
                self._done[index] = _encode({
                    "argv": self._open[index], "call_index": index, "error": INCOMPLETE, "rc": None, "stdout": None,
                })
            self._open.clear()
            self._drain_locked()
            self._closed = True

    def _drain_locked(self) -> None:
        chunks: list[bytes] = []
        while self._next_write in self._done:
            chunks.append(self._done.pop(self._next_write))
            self._next_write += 1
        if not chunks or self._path is None:
            return
        try:
            with open(self._path, "ab") as handle:
                handle.write(b"".join(chunks))
        except OSError as exc:
            # 不得讓觀測失敗改變測試行為；plugin 於 sessionfinish 依 write_error 使結束碼非 0（fail closed）。
            self.write_error = type(exc).__name__


WRITER = CliObservationLog()


class _ObservedCall:
    def __init__(self, argv: Sequence[Any], observe: bool) -> None:
        self._index = WRITER.allocate(argv) if observe else None

    def __enter__(self) -> "_ObservedCall":
        return self

    def done(self, rc: int, stdout: Any) -> None:
        if self._index is not None:
            WRITER.complete(self._index, rc=rc, stdout=_text(stdout))
            self._index = None

    def __exit__(self, exc_type: Any, exc: Any, tb: Any) -> bool:
        if self._index is not None and exc_type is not None:
            if issubclass(exc_type, subprocess.TimeoutExpired):
                WRITER.complete(self._index, rc=None, stdout=None, timeout=True)
            else:
                WRITER.complete(self._index, error=exc_type.__name__, rc=None, stdout=None)
            self._index = None
        return False


def observed_call(argv: Sequence[Any], *, observe: bool = True) -> _ObservedCall:
    """包住一次 CLI 子行程：``with observed_call(cmd, observe=...) as call: ...; call.done(rc, stdout)``。

    ``observe=False``（輪詢 helper 的內部呼叫，或測試明示排除的呼叫）不取號、不記錄。
    """
    return _ObservedCall(argv, observe)


def flush() -> None:
    WRITER.flush()


def write_error() -> str | None:
    return WRITER.write_error


__all__ = ["CLI_LOG_ENV", "MODULE_NAME", "CliObservationLog", "WRITER", "flush", "observed_call", "write_error"]
