"""容器假板可攜核心邏輯（鮑率節流、登入狀態機、游標查詢過濾、有界線速寫入）。

刻意不匯入任何 POSIX 專用模組（``fcntl``／``pty``／``termios``／``select``），
讓 ``core_portable`` 單元測試於原生 Windows 亦可直接載入與執行（V053-dab4b0c-7／T4）。
"""
from __future__ import annotations

import errno
import threading
import time
from typing import Callable

_CPR_QUERY = b"\x1b[6n"
_CPR_PREFIXES = (b"\x1b[6", b"\x1b[", b"\x1b")
WIRE_WRITE_MAX_RETRIES = 4


class BaudPacer:
    """115200 8N1（10 bits/byte = 11520 B/s）令牌桶節流器。"""

    def __init__(
        self,
        baud: int = 115200,
        *,
        burst_bytes: int = 64,
        clock: Callable[[], float] = time.monotonic,
        sleeper: Callable[[float], None] = time.sleep,
    ) -> None:
        self._baud = int(baud)
        self._bytes_per_sec = (float(baud) / 10.0) if baud > 0 else 0.0
        self._burst = float(max(1, int(burst_bytes)))
        self._clock = clock
        self._sleeper = sleeper
        self._tokens = self._burst
        self._last = self._clock()
        self._lock = threading.Lock()

    def pace(self, nbytes: int, stop: threading.Event | None = None) -> None:
        """消耗 nbytes 個位元組令牌；超額時依真實線速分段等待。"""
        if nbytes <= 0 or self._bytes_per_sec <= 0.0:
            return
        with self._lock:
            now = self._clock()
            elapsed = max(0.0, now - self._last)
            self._last = now
            self._tokens = min(self._burst, self._tokens + elapsed * self._bytes_per_sec)
            self._tokens -= float(nbytes)
            if self._tokens >= 0.0:
                return
            wait_s = (-self._tokens) / self._bytes_per_sec
        if stop is not None:
            stop.wait(timeout=wait_s)
        else:
            self._sleeper(wait_s)
        with self._lock:
            now2 = self._clock()
            elapsed2 = max(0.0, now2 - self._last)
            self._last = now2
            self._tokens = min(self._burst, self._tokens + elapsed2 * self._bytes_per_sec)


class LoginGate:
    """登入型假板狀態機：login → password → BDK（前導空白 ` > `）→ 收到 `sh` 進入真 shell。"""

    def __init__(self, username: str, password: str, *, hostname: str = "brcm") -> None:
        self._username = username
        self._password = password
        self._hostname = hostname
        self.state: str = "login"  # login | password | bdk | shell
        self._line_buf = bytearray()
        self._entered_user = ""
        self._saw_cr = False

    def reset(self) -> None:
        self.state = "login"
        self._line_buf.clear()
        self._entered_user = ""
        self._saw_cr = False

    def prompt_bytes(self) -> bytes:
        if self.state == "login":
            return f"({self._hostname}) login: ".encode("utf-8")
        if self.state == "password":
            return b"Password: "
        if self.state == "bdk":
            return b" > "
        return b""

    def feed(self, data: bytes) -> bytes:
        """餵入來自 wire 的位元組，回傳要送回 wire 的回應；轉入 shell 狀態後呼叫端接管代理。"""
        out = bytearray()
        for b in data:
            if self.state == "shell":
                break
            if b == 0x0A and self._saw_cr:
                self._saw_cr = False
                continue
            self._saw_cr = b == 0x0D
            if b in (0x0D, 0x0A):
                out.extend(self._commit_line())
            elif b in (0x08, 0x7F):  # Backspace / DEL
                if self._line_buf:
                    del self._line_buf[-1]
                    if self.state != "password":
                        out.extend(b"\x08 \x08")
            elif b == 0x15:  # Ctrl-U
                if self.state != "password":
                    out.extend(b"\x08 \x08" * len(self._line_buf))
                self._line_buf.clear()
            elif b == 0x03:  # Ctrl-C
                self._line_buf.clear()
                out.extend(b"^C\r\n" + self.prompt_bytes())
            elif 0x20 <= b <= 0x7E:
                self._line_buf.append(b)
                if self.state != "password":
                    out.append(b)
        return bytes(out)

    def _commit_line(self) -> bytes:
        text = self._line_buf.decode("utf-8", errors="replace").strip()
        self._line_buf.clear()
        if self.state == "login":
            if not text:
                return b"\r\n" + self.prompt_bytes()
            self._entered_user = text
            self.state = "password"
            return b"\r\nPassword: "
        if self.state == "password":
            if self._entered_user == self._username and text == self._password:
                self.state = "bdk"
                return b"\r\nWelcome to BDK Console\r\n > "
            self.reset()
            return b"\r\nLogin incorrect\r\n" + self.prompt_bytes()
        if self.state == "bdk":
            if not text:
                return b"\r\n > "
            if text == "sh":
                self.state = "shell"
                return b"\r\n"
            if text in ("exit", "logout"):
                self.reset()
                return b"\r\n" + self.prompt_bytes()
            return f"\r\nbdk: unknown command: {text}\r\n > ".encode("utf-8")
        return b""


def strip_cpr_queries(chunk: bytes, pending: bytes = b"") -> tuple[bytes, bytes]:
    """濾掉 ash 行編輯器送出的游標位置查詢（``ESC [ 6 n``），回傳（可送出的位元組, 留待下一批的殘段）。

    查詢可能被讀取邊界切開，因此結尾若是查詢的真前綴就先留著，下一批接上後再判斷。
    """
    buf = (pending + chunk).replace(_CPR_QUERY, b"")
    for pfx in _CPR_PREFIXES:
        if buf.endswith(pfx):
            return buf[: -len(pfx)], pfx
    return buf, b""


def write_wire_bounded(
    data: bytes,
    *,
    write_fn: Callable[[memoryview], int],
    wait_writable_fn: Callable[[float], bool],
    pacer: BaudPacer,
    stop: threading.Event,
    lock: threading.Lock,
    chunk_size: int = 128,
    max_retries: int = WIRE_WRITE_MAX_RETRIES,
    wait_timeout_s: float = 0.05,
) -> int:
    """依鮑率節流分段寫入 wire，遇到持續 BlockingIOError（無讀者）時有界放棄並釋放鎖。"""
    if not data:
        return 0
    total_written = 0
    offset = 0
    while offset < len(data) and not stop.is_set():
        chunk = data[offset : offset + chunk_size]
        offset += len(chunk)
        pacer.pace(len(chunk), stop=stop)
        if stop.is_set():
            return total_written
        with lock:
            view = memoryview(chunk)
            retries = 0
            while len(view) > 0 and not stop.is_set():
                try:
                    written = write_fn(view)
                    if written <= 0:
                        break
                    total_written += written
                    view = view[written:]
                    retries = 0
                except BlockingIOError:
                    retries += 1
                    if retries > max_retries:
                        # 無讀者（如 device release 交接期間）或對端停滯：模擬無流控真實 UART 溢位丟棄，
                        # 不無限持鎖阻塞、也不將過期資料留給下一個開埠者（V053-767220f-11）。
                        return total_written
                    wait_writable_fn(wait_timeout_s)
                except OSError as exc:
                    if exc.errno in (errno.EIO, errno.EPIPE, errno.EBADF):
                        return total_written
                    return total_written
    return total_written
