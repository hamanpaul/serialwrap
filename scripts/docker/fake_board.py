#!/usr/bin/env python3
"""容器內獨立行程的真實 busybox ash 假板（雙 PTY 中繼＋115200 鮑率節流＋登入／免登入＋雜訊注入）。

架構：
  serialwrapd ──open──▶ S_wire (/dev/pts/N，由 /dev/serial/by-id/<name> 指向)
                            ▲  (僅 serialwrapd 或外部工具持有 S_wire；支援 TIOCEXCL／flock)
                            ▼
                       M_wire (由本行程獨占持有)
                            ▲  BaudPacer(115200) 雙向節流（RX 與 TX 獨立執行緒，全雙工）
                            │  預設濾掉 ash 的游標位置查詢（--cpr-query strip，見 strip_cpr_queries）
                            │  可選 LoginGate（login -> password -> BDK ` > ` -> `sh` -> shell）
                            │  可選背景雜訊注入（直接送往 M_wire，模擬 kernel printk）
                            ▼
                       M_shell ◀──▶ S_shell（控制終端 /dev/tty，真 stty 線規）◀── busybox ash -i

雙 PTY 設計讓主機側 serialwrapd 對 S_wire 做的 raw termios 設定不會覆蓋 DUT shell 自身的
線規（ECHO／ISIG／ONLCR／ICRNL／stty -echo），同時在 S_wire 關閉（device release 或
throwaway 重啟）時能依模式保留 shell（prpl）或重設回登入提示（bcm）。
"""
from __future__ import annotations

import argparse
import errno
import fcntl
import json
import os
import pty
import select
import signal
import subprocess
import sys
import termios
import threading
import time
from pathlib import Path
from typing import Callable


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


def _configure_console_termios(fd: int, baud: int) -> None:
    """將 DUT 控制終端設為貼近真實序列 console 的 stty 線規與速率。"""
    attrs = termios.tcgetattr(fd)
    # iflag: 映射 CR→NL、關閉軟體流控（xonxoff=false）
    attrs[0] = (attrs[0] | termios.ICRNL) & ~(termios.IXON | termios.IXOFF | termios.IXANY | termios.IGNCR | termios.INLCR)
    # oflag: 啟用 OPOST + ONLCR（輸出 NL 轉 CRLF，與真實串口一致）
    attrs[1] = attrs[1] | termios.OPOST | termios.ONLCR
    # cflag: 8N1、CLOCAL、CREAD、無硬體流控
    attrs[2] = (attrs[2] & ~(termios.CSIZE | termios.PARENB | termios.CSTOPB | termios.CRTSCTS)) | (
        termios.CS8 | termios.CREAD | termios.CLOCAL
    )
    # lflag: 啟用標準互動線規（ISIG/ICANON/ECHO/ECHOE/ECHOK/ECHOCTL/ECHOKE）
    attrs[3] = attrs[3] | (
        termios.ISIG | termios.ICANON | termios.ECHO | termios.ECHOE | termios.ECHOK
    )
    baud_const = getattr(termios, f"B{baud}", termios.B115200)
    attrs[4] = baud_const
    attrs[5] = baud_const
    cc = attrs[6]
    cc[termios.VINTR] = b"\x03"
    cc[termios.VEOF] = b"\x04"
    cc[termios.VERASE] = b"\x7f"
    cc[termios.VKILL] = b"\x15"
    termios.tcsetattr(fd, termios.TCSANOW, attrs)


def _configure_wire_termios(fd: int, baud: int) -> None:
    """將 wire PTY 設為 raw 8N1，避免雙重行編輯或回顯。"""
    attrs = termios.tcgetattr(fd)
    attrs[0] = 0
    attrs[1] = 0
    attrs[2] = (attrs[2] & ~(termios.CSIZE | termios.PARENB | termios.CSTOPB | termios.CRTSCTS)) | (
        termios.CS8 | termios.CREAD | termios.CLOCAL
    )
    attrs[3] = 0
    baud_const = getattr(termios, f"B{baud}", termios.B115200)
    attrs[4] = baud_const
    attrs[5] = baud_const
    attrs[6][termios.VMIN] = 1
    attrs[6][termios.VTIME] = 0
    termios.tcsetattr(fd, termios.TCSANOW, attrs)


def _set_winsize(fd: int, rows: int = 24, cols: int = 160) -> None:
    import struct

    winsz = struct.pack("HHHH", rows, cols, 0, 0)
    try:
        fcntl.ioctl(fd, termios.TIOCSWINSZ, winsz)
    except OSError:
        pass


def _find_busybox() -> str:
    for candidate in ("/bin/busybox", "/usr/bin/busybox"):
        if os.path.isfile(candidate) and os.access(candidate, os.X_OK):
            return candidate
    raise FileNotFoundError("找不到 busybox 執行檔（預期 /bin/busybox 或 /usr/bin/busybox）")


_CPR_QUERY = b"\x1b[6n"
_CPR_PREFIXES = (b"\x1b[6", b"\x1b[", b"\x1b")
_WIRE_WRITE_MAX_RETRIES = 4


def strip_cpr_queries(chunk: bytes, pending: bytes = b"") -> tuple[bytes, bytes]:
    """濾掉 ash 行編輯器送出的游標位置查詢（``ESC [ 6 n``），回傳（可送出的位元組, 留待下一批的殘段）。

    為什麼要濾：Ubuntu 的 busybox-static 編譯時開了 ``FEATURE_EDITING_ASK_TERMINAL``，每次印出 prompt
    之後都送這個查詢；busybox 上游與 OpenWrt／prplOS 的預設設定是關閉的。查詢經 daemon 送到 tmux 內的
    minicom 時，tmux 會自動回一段不帶換行的游標位置回應，daemon 依 BC-27 已知限制 (c) 把它算成 human
    半行。預設濾掉是為了讓假板的行為與 prpl／bcm 實板一致；``--cpr-query pass`` 可保留查詢以重現該限制。

    查詢可能被讀取邊界切開，因此結尾若是查詢的真前綴就先留著，下一批接上後再判斷。
    """
    buf = (pending + chunk).replace(_CPR_QUERY, b"")
    for pfx in _CPR_PREFIXES:
        if buf.endswith(pfx):
            return buf[: -len(pfx)], pfx
    return buf, b""


class FakeBoard:
    """獨立假板行程：建立 wire PTY、by-id 連結，並橋接真實 busybox ash。"""

    def __init__(
        self,
        *,
        by_id_link: Path,
        mode: str,
        baud: int,
        ps1: str,
        home_dir: Path,
        hostname: str = "brcm",
        username: str = "",
        password: str = "",
        reset_on_hangup: bool = False,
        noise_interval_s: float = 0.0,
        noise_text: str = "[kernel] fake-board background noise",
        noise_control: Path | None = None,
        ready_file: Path | None = None,
        strip_cpr: bool = True,
    ) -> None:
        self._by_id_link = by_id_link
        self._mode = mode  # "shell" | "login"
        self._baud = baud
        self._ps1 = ps1
        self._home_dir = home_dir
        self._hostname = hostname
        self._reset_on_hangup = reset_on_hangup
        self._noise_interval_s = max(0.0, float(noise_interval_s))
        self._noise_text = noise_text
        self._noise_control = noise_control
        self._ready_file = ready_file
        self._strip_cpr = strip_cpr
        self._busybox = _find_busybox()

        self._stop = threading.Event()
        self._wire_write_lock = threading.Lock()
        self._shell_lock = threading.Lock()
        self._rx_pacer = BaudPacer(baud=baud, burst_bytes=64)
        self._tx_pacer = BaudPacer(baud=baud, burst_bytes=64)
        self._login_gate = LoginGate(username, password, hostname=hostname) if mode == "login" else None

        self._wire_master: int = -1
        self._wire_slave_path: str = ""
        self._shell_master: int = -1
        self._shell_proc: subprocess.Popen | None = None

    def _spawn_shell_locked(self) -> None:
        """啟動或重建真實 busybox ash 互動 shell（呼叫端須持有 _shell_lock）。"""
        self._stop_shell_locked()
        self._home_dir.mkdir(parents=True, exist_ok=True)
        m_fd, s_fd = pty.openpty()
        _configure_console_termios(s_fd, self._baud)
        _set_winsize(s_fd, rows=24, cols=160)
        os.set_blocking(m_fd, False)

        env = {
            "PATH": "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin",
            "HOME": str(self._home_dir),
            "TERM": "vt100",
            "PS1": self._ps1,
            "HISTFILE": "/dev/null",
            "LANG": "C.UTF-8",
            "LC_ALL": "C.UTF-8",
        }

        def _preexec() -> None:
            os.setsid()
            fcntl.ioctl(s_fd, termios.TIOCSCTTY, 0)
            os.dup2(s_fd, 0)
            os.dup2(s_fd, 1)
            os.dup2(s_fd, 2)
            if s_fd > 2:
                os.close(s_fd)
            if m_fd > 2:
                os.close(m_fd)

        try:
            proc = subprocess.Popen(
                [self._busybox, "ash", "-i"],
                cwd=str(self._home_dir),
                env=env,
                stdin=subprocess.DEVNULL,
                stdout=subprocess.DEVNULL,
                stderr=subprocess.DEVNULL,
                close_fds=True,
                preexec_fn=_preexec,
            )
        except Exception:
            os.close(m_fd)
            os.close(s_fd)
            raise
        os.close(s_fd)
        self._shell_master = m_fd
        self._shell_proc = proc

    def _stop_shell_locked(self) -> None:
        proc, self._shell_proc = self._shell_proc, None
        m_fd, self._shell_master = self._shell_master, -1
        if proc is not None and proc.poll() is None:
            try:
                os.killpg(proc.pid, signal.SIGTERM)
            except ProcessLookupError:
                pass
            try:
                proc.wait(timeout=2.0)
            except subprocess.TimeoutExpired:
                try:
                    os.killpg(proc.pid, signal.SIGKILL)
                except ProcessLookupError:
                    pass
                try:
                    proc.wait(timeout=2.0)
                except subprocess.TimeoutExpired:
                    pass
        if m_fd >= 0:
            try:
                os.close(m_fd)
            except OSError:
                pass

    def _write_wire(self, data: bytes) -> None:
        """依 115200 鮑率節流分段寫入 M_wire（slave 未開啟時不崩潰）。"""
        if not data or self._wire_master < 0:
            return
        chunk_size = 128
        offset = 0
        while offset < len(data) and not self._stop.is_set():
            chunk = data[offset : offset + chunk_size]
            offset += len(chunk)
            self._rx_pacer.pace(len(chunk), stop=self._stop)
            if self._stop.is_set():
                return
            with self._wire_write_lock:
                view = memoryview(chunk)
                retries = 0
                while len(view) > 0 and not self._stop.is_set():
                    try:
                        written = os.write(self._wire_master, view)
                        if written <= 0:
                            break
                        view = view[written:]
                        retries = 0
                    except BlockingIOError:
                        retries += 1
                        if retries > _WIRE_WRITE_MAX_RETRIES:
                            # 無讀者（如 device release 交接期間）或對端停滯：模擬無流控真實 UART 溢位丟棄，
                            # 不無限持鎖阻塞、也不將過期資料留給下一個開埠者（V053-767220f-11）。
                            return
                        _, w, _ = select.select([], [self._wire_master], [], 0.05)
                        if not w:
                            continue
                    except OSError as exc:
                        if exc.errno in (errno.EIO, errno.EPIPE, errno.EBADF):
                            return
                        return

    def _write_shell(self, data: bytes) -> None:
        """依 115200 鮑率節流分段寫入 M_shell。"""
        if not data:
            return
        chunk_size = 64
        offset = 0
        while offset < len(data) and not self._stop.is_set():
            chunk = data[offset : offset + chunk_size]
            offset += len(chunk)
            self._tx_pacer.pace(len(chunk), stop=self._stop)
            if self._stop.is_set():
                return
            with self._shell_lock:
                m_fd = self._shell_master
            if m_fd < 0:
                return
            view = memoryview(chunk)
            while len(view) > 0 and not self._stop.is_set():
                try:
                    written = os.write(m_fd, view)
                    if written <= 0:
                        break
                    view = view[written:]
                except BlockingIOError:
                    select.select([], [m_fd], [], 0.05)
                except OSError:
                    return

    def _handle_wire_hangup(self) -> None:
        if self._mode == "login" and self._reset_on_hangup and self._login_gate is not None:
            with self._shell_lock:
                self._stop_shell_locked()
                self._login_gate.reset()

    def _tx_loop(self) -> None:
        """讀 M_wire（來自主機 serialwrapd），依模式交給 LoginGate 或 M_shell。"""
        was_connected = False
        while not self._stop.is_set():
            try:
                r, _, _ = select.select([self._wire_master], [], [], 0.05)
            except (OSError, ValueError):
                break
            if not r:
                continue
            try:
                data = os.read(self._wire_master, 4096)
            except BlockingIOError:
                continue
            except OSError as exc:
                if exc.errno == errno.EIO:
                    if was_connected:
                        was_connected = False
                        self._handle_wire_hangup()
                    self._stop.wait(0.02)
                    continue
                break
            if not data:
                if was_connected:
                    was_connected = False
                    self._handle_wire_hangup()
                self._stop.wait(0.02)
                continue
            was_connected = True

            if self._login_gate is not None:
                with self._shell_lock:
                    in_shell = self._login_gate.state == "shell"
                if not in_shell:
                    self._tx_pacer.pace(len(data), stop=self._stop)
                    with self._shell_lock:
                        reply = self._login_gate.feed(data)
                        entered_shell = self._login_gate.state == "shell"
                        if entered_shell:
                            self._spawn_shell_locked()
                    if reply:
                        self._write_wire(reply)
                    continue
            self._write_shell(data)

    def _rx_loop(self) -> None:
        """讀 M_shell（來自 busybox ash），依設定濾掉游標位置查詢後經 115200 節流寫往 M_wire。"""
        cpr_pending = b""
        while not self._stop.is_set():
            with self._shell_lock:
                m_fd = self._shell_master
                proc = self._shell_proc
            if m_fd < 0:
                if cpr_pending:
                    self._write_wire(cpr_pending)
                    cpr_pending = b""
                self._stop.wait(0.03)
                continue
            try:
                r, _, _ = select.select([m_fd], [], [], 0.05)
            except (OSError, ValueError):
                self._stop.wait(0.02)
                continue
            if not r:
                if cpr_pending:
                    self._write_wire(cpr_pending)
                    cpr_pending = b""
                if proc is not None and proc.poll() is not None:
                    self._on_shell_exit()
                continue
            try:
                data = os.read(m_fd, 4096)
            except BlockingIOError:
                continue
            except OSError as exc:
                if exc.errno == errno.EIO:
                    if cpr_pending:
                        self._write_wire(cpr_pending)
                        cpr_pending = b""
                    self._on_shell_exit()
                    continue
                self._stop.wait(0.02)
                continue
            if not data:
                if cpr_pending:
                    self._write_wire(cpr_pending)
                    cpr_pending = b""
                self._on_shell_exit()
                continue
            if self._strip_cpr:
                out, cpr_pending = strip_cpr_queries(data, cpr_pending)
            else:
                out = data
            if out:
                self._write_wire(out)

    def _on_shell_exit(self) -> None:
        """shell 結束（例如使用者送 exit／Ctrl-D）時：登入板退回 login，免登入板自動重生 ash。"""
        with self._shell_lock:
            self._stop_shell_locked()
            if self._mode == "login" and self._login_gate is not None:
                self._login_gate.reset()
                prompt = b"\r\n" + self._login_gate.prompt_bytes()
            else:
                self._spawn_shell_locked()
                prompt = b""
        if prompt:
            self._write_wire(prompt)

    def _noise_loop(self) -> None:
        """可選背景雜訊注入：週期性或透過控制檔即時寫入雜訊行至 M_wire。"""
        seq = 0
        last_emit = time.monotonic()
        ctrl = self._noise_control
        if ctrl is not None:
            ctrl.parent.mkdir(parents=True, exist_ok=True)
            if not ctrl.exists():
                ctrl.write_text("", encoding="utf-8")
        last_ctrl_size = 0
        while not self._stop.is_set():
            if ctrl is not None and ctrl.is_file():
                try:
                    content = ctrl.read_text(encoding="utf-8", errors="replace")
                except OSError:
                    content = ""
                if len(content) > last_ctrl_size:
                    new_part = content[last_ctrl_size:]
                    last_ctrl_size = len(content)
                    for raw_line in new_part.splitlines():
                        line = raw_line.strip()
                        if line.startswith("interval="):
                            try:
                                self._noise_interval_s = max(0.0, float(line.split("=", 1)[1]))
                            except ValueError:
                                pass
                        elif line.startswith("line="):
                            payload = line.split("=", 1)[1]
                            self._write_wire(f"\r\n{payload}\r\n".encode("utf-8"))
                        elif line.startswith("burst="):
                            try:
                                count = min(1000, max(1, int(line.split("=", 1)[1])))
                            except ValueError:
                                count = 1
                            for _ in range(count):
                                seq += 1
                                self._write_wire(f"\r\n{self._noise_text} #{seq}\r\n".encode("utf-8"))
            if self._noise_interval_s > 0.0:
                now = time.monotonic()
                if now - last_emit >= self._noise_interval_s:
                    last_emit = now
                    seq += 1
                    self._write_wire(f"\r\n{self._noise_text} #{seq}\r\n".encode("utf-8"))
            self._stop.wait(0.1)

    def start(self) -> None:
        m_fd, s_fd = pty.openpty()
        _configure_wire_termios(s_fd, self._baud)
        slave_path = os.ttyname(s_fd)
        os.chmod(slave_path, 0o660)
        os.set_blocking(m_fd, False)
        # 立即關閉 S_wire：假板只持 M_wire，讓 serialwrapd 取得 S_wire 的 TIOCEXCL／flock 獨占。
        os.close(s_fd)
        self._wire_master = m_fd
        self._wire_slave_path = slave_path

        self._by_id_link.parent.mkdir(parents=True, exist_ok=True)
        tmp_link = self._by_id_link.with_name(f".{self._by_id_link.name}.{os.getpid()}.tmp")
        try:
            tmp_link.unlink(missing_ok=True)
            os.symlink(slave_path, tmp_link)
            os.replace(tmp_link, self._by_id_link)
        finally:
            tmp_link.unlink(missing_ok=True)

        if self._mode == "shell":
            with self._shell_lock:
                self._spawn_shell_locked()

        if self._ready_file is not None:
            self._ready_file.parent.mkdir(parents=True, exist_ok=True)
            self._ready_file.write_text(
                json.dumps(
                    {
                        "pid": os.getpid(),
                        "mode": self._mode,
                        "baud": self._baud,
                        "by_id": str(self._by_id_link),
                        "pts": slave_path,
                    },
                    ensure_ascii=False,
                    indent=2,
                )
                + "\n",
                encoding="utf-8",
            )

    def serve_forever(self) -> None:
        threads = [
            threading.Thread(target=self._tx_loop, name="fake-board-tx", daemon=True),
            threading.Thread(target=self._rx_loop, name="fake-board-rx", daemon=True),
            threading.Thread(target=self._noise_loop, name="fake-board-noise", daemon=True),
        ]
        for th in threads:
            th.start()
        try:
            while not self._stop.is_set():
                self._stop.wait(0.2)
        finally:
            self.stop()
            for th in threads:
                th.join(timeout=2.0)

    def stop(self) -> None:
        self._stop.set()
        with self._shell_lock:
            self._stop_shell_locked()
        if self._wire_master >= 0:
            fd, self._wire_master = self._wire_master, -1
            try:
                os.close(fd)
            except OSError:
                pass
        try:
            if self._by_id_link.is_symlink():
                self._by_id_link.unlink()
        except OSError:
            pass


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description="容器內真實 busybox ash 假板行程")
    parser.add_argument("--by-id-link", required=True, help="要建立的 /dev/serial/by-id/<name> 符號連結")
    parser.add_argument("--mode", choices=("shell", "login"), default="shell", help="免登入（shell）或登入（login）")
    parser.add_argument("--baud", type=int, default=115200, help="鮑率節流（預設 115200；0 表停用）")
    parser.add_argument("--ps1", default="root@prplOS:$PWD# ", help="ash 提示符 PS1")
    parser.add_argument("--home-dir", required=True, help="假板 shell 的家目錄與初始工作目錄")
    parser.add_argument("--hostname", default="brcm", help="login 提示符主機名")
    parser.add_argument("--username", default="", help="login 模式帳號")
    parser.add_argument("--password-file", default="", help="login 模式密碼檔路徑（只讀第一行，不進命令列）")
    parser.add_argument("--reset-on-hangup", action="store_true", help="slave 關閉時將 login 板重設回登入提示")
    parser.add_argument("--noise-interval", type=float, default=0.0, help="背景雜訊間隔秒數（0 表預設安靜）")
    parser.add_argument("--noise-text", default="[kernel] fake-board background noise", help="背景雜訊文字")
    parser.add_argument("--noise-control", default="", help="動態雜訊控制檔路徑")
    parser.add_argument("--ready-file", default="", help="就緒後寫出的 JSON 狀態檔路徑")
    parser.add_argument(
        "--cpr-query",
        choices=("strip", "pass"),
        default="strip",
        help="strip（預設）：濾掉 ash 的游標位置查詢，與 prpl／bcm 實板一致；pass：原樣送出",
    )
    args = parser.parse_args(argv)

    password = ""
    if args.password_file:
        password = Path(args.password_file).read_text(encoding="utf-8").splitlines()[0].strip()

    board = FakeBoard(
        by_id_link=Path(args.by_id_link),
        mode=args.mode,
        baud=args.baud,
        ps1=args.ps1,
        home_dir=Path(args.home_dir),
        hostname=args.hostname,
        username=args.username,
        password=password,
        reset_on_hangup=args.reset_on_hangup,
        noise_interval_s=args.noise_interval,
        noise_text=args.noise_text,
        noise_control=Path(args.noise_control) if args.noise_control else None,
        ready_file=Path(args.ready_file) if args.ready_file else None,
        strip_cpr=args.cpr_query == "strip",
    )

    def _on_signal(_signum: int, _frame: object) -> None:
        board.stop()

    signal.signal(signal.SIGTERM, _on_signal)
    signal.signal(signal.SIGINT, _on_signal)

    board.start()
    board.serve_forever()
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
