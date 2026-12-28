"""POSIX 量測設備：PTY 假板、拋棄式 daemon、RPC 客戶端、/proc 取樣。

基準與候選使用同一份假板程式碼（同樣的提示字元、回應與輸出內容）；daemon 只在 isolation.make_sandbox
建立的 /tmp/sw.* 沙箱裡執行，by-id 目錄只放自建 PTY 的符號連結。
"""
from __future__ import annotations

import base64
import json
import os
import pty
import select
import signal
import socket
import subprocess
import threading
import time
import tty
import zlib
from dataclasses import dataclass, field
from pathlib import Path
from typing import Any, Callable

from . import isolation, verify

PROMPT = b"root@prplOS:/# "
ROW = b"[12345.678901] wlan0: STA aa:bb:cc:dd:ee:ff IEEE 802.11: associated (aid 1)\r\n"
BANNER = b"\r\nU-Boot 2021.04\r\nStarting kernel ...\r\n"
CLK_TCK = os.sysconf("SC_CLK_TCK")
Q_MS = 50.0 + 64 * 10 / 115200 * 1000  # BC-30：Q＝50 ms＋64 個字元時間（115200）；兩版規則相同


# ---------------------------------------------------------------- 假板

class _Board:
    def __init__(self, idx: int, bauds: int | None) -> None:
        self.idx = idx
        self.bps = None if bauds is None else bauds / 10.0
        self.master, slave = pty.openpty()
        tty.setraw(slave)
        self.path = os.ttyname(slave)
        os.close(slave)  # termios 設定在 slave 全關後仍保留；不留 slave 以免被 daemon 視為外部持有者
        os.set_blocking(self.master, False)
        self.rx = b""
        self.out = bytearray()
        self.flood_left = 0
        self.tail = b""          # flood 結束後要接的尾巴（提示字元）
        self.next_t = 0.0
        self.written = 0
        self.planned = 0
        self.marks: list[tuple[str, int, int]] = []
        self.log: list[tuple[str, int, int]] = []   # (命令, 收到整行 ns, 回完最後一個 byte ns)
        self.raw_echo = False
        self.raw_echo_t = 0
        self.sent_total = 0
        self.last_sent_mono = None

    def has_output(self) -> bool:
        return bool(self.out) or self.flood_left > 0 or bool(self.tail)

    def queue(self, data: bytes) -> None:
        self.out += data
        self.planned += len(data)


class Boards:
    """單一執行緒的 select 迴圈服務 N 個 PTY 假板。"""

    def __init__(self, n: int, bauds: int | None = None) -> None:
        self.boards = [_Board(i, bauds) for i in range(n)]
        self._stop = False
        self._lock = threading.Lock()
        self._t = threading.Thread(target=self._loop, name="bench-boards", daemon=True)
        self._t.start()

    # ---- 對外
    def path(self, i: int) -> str:
        return self.boards[i].path

    def flood(self, i: int, nbytes: int, *, then_prompt: bool = False) -> None:
        with self._lock:
            b = self.boards[i]
            b.flood_left += int(nbytes)
            b.planned += int(nbytes)
            if then_prompt:
                b.tail += PROMPT
                b.planned += len(PROMPT)

    def send(self, i: int, data: bytes) -> None:
        with self._lock:
            self.boards[i].queue(data)

    def idle(self, i: int) -> bool:
        b = self.boards[i]
        return not b.has_output()

    def close(self) -> None:
        self._stop = True
        self._t.join(3)
        for b in self.boards:
            try:
                os.close(b.master)
            except OSError:
                pass

    # ---- 內部
    def _handle_line(self, b: _Board, line: bytes) -> None:
        t0 = time.monotonic_ns()
        cmd = line.decode("utf-8", "replace").strip("\x03\x15 \t")
        if not cmd:
            b.queue(b"\r\n" + PROMPT)
        elif cmd.startswith("echo "):
            b.queue(line + b"\r\n" + cmd[5:].replace('"', "").encode() + b"\r\n" + PROMPT)
        elif cmd.split()[0] in ("cat", "gen", "bulk") and len(cmd.split()) == 2 and cmd.split()[1].isdigit():
            n = int(cmd.split()[1])
            b.queue(line + b"\r\n")
            b.flood_left += n
            b.planned += n
            b.tail += PROMPT
            b.planned += len(PROMPT)
        else:
            b.queue(line + b"\r\nOK\r\n" + PROMPT)
        b.marks.append((cmd, t0, b.planned))

    def _read(self, b: _Board) -> None:
        try:
            d = os.read(b.master, 65536)
        except (BlockingIOError, OSError):
            return
        if b.raw_echo:
            b.raw_echo_t = time.perf_counter_ns()
            try:
                os.write(b.master, d)
            except OSError:
                pass
            return
        b.rx += d
        while True:
            i = next((k for k, c in enumerate(b.rx) if c in (10, 13)), -1)
            if i < 0:
                break
            line, sep, rest = b.rx[:i], b.rx[i], b.rx[i + 1:]
            if sep == 13 and rest[:1] == b"\n":
                rest = rest[1:]
            b.rx = rest
            self._handle_line(b, bytes(line))

    def _refill(self, b: _Board) -> None:
        if not b.out and b.flood_left > 0:
            n = min(b.flood_left, 65536)
            reps = n // len(ROW) + 1
            b.out += (ROW * reps)[:n]
            b.flood_left -= n
        if not b.out and b.flood_left == 0 and b.tail:
            b.out += b.tail
            b.tail = b""

    def _write(self, b: _Board, now: float) -> None:
        self._refill(b)
        if not b.out:
            return
        step = len(b.out) if b.bps is None else max(1, int(b.bps * 0.004))
        chunk = bytes(b.out[:step])
        try:
            n = os.write(b.master, chunk)
        except (BlockingIOError, OSError):
            return
        del b.out[:n]
        b.written += n
        b.sent_total += n
        if n:
            b.last_sent_mono = time.monotonic()
        if b.bps is not None:
            b.next_t = max(now, b.next_t) + n / b.bps
        t = time.monotonic_ns()
        while b.marks and b.written >= b.marks[0][2]:
            cmd, t0, _ = b.marks.pop(0)
            b.log.append((cmd, t0, t))

    def _loop(self) -> None:
        while not self._stop:
            now = time.monotonic()
            timeout = 0.25
            wfds = []
            for b in self.boards:
                if b.has_output():
                    if b.bps is None or b.next_t <= now:
                        wfds.append(b.master)
                    else:
                        timeout = min(timeout, b.next_t - now)
            try:
                r, w, _ = select.select([b.master for b in self.boards], wfds, [], timeout)
            except (OSError, ValueError):
                return
            by_fd = {b.master: b for b in self.boards}
            with self._lock:
                for fd in r:
                    self._read(by_fd[fd])
                now = time.monotonic()
                for fd in w:
                    self._write(by_fd[fd], now)


# ---------------------------------------------------------------- RPC

class RpcConn:
    """重用單一連線的 JSON-RPC（每行一筆）。"""

    def __init__(self, sock_path: str, timeout: float = 120.0) -> None:
        self.s = socket.socket(socket.AF_UNIX)
        self.s.settimeout(timeout)
        self.s.connect(sock_path)
        self.f = self.s.makefile("rb", 1 << 20)

    def call(self, method: str, params: dict | None = None) -> dict:
        self.s.sendall(json.dumps({"id": 1, "method": method, "params": params or {}}).encode() + b"\n")
        line = self.f.readline()
        if not line:
            raise ConnectionError(f"{method}：連線被關閉")
        return json.loads(line)

    def close(self) -> None:
        try:
            self.f.close()
            self.s.close()
        except OSError:
            pass


def rpc_once(sock_path: str, method: str, params: dict | None = None, timeout: float = 60.0) -> dict:
    c = RpcConn(sock_path, timeout)
    try:
        return c.call(method, params)
    finally:
        c.close()


# ---------------------------------------------------------------- 拋棄式 daemon

PROFILE_HEAD = ("profiles:\n  t:\n    platform: prpl\n    prompt_regex: \"(?m)^root@prplOS:.*# \"\n"
                "    ready_probe: \"echo __READY__${nonce}\"\n    uart:\n      baud: 115200\n      data_bits: 8\n"
                "      parity: N\n      stop_bits: 1\n      flow_control: none\n      xonxoff: false\n\n")


def write_profile(root: Path, board_paths: list[str]) -> None:
    targets = []
    for i, p in enumerate(board_paths):
        link = root / "id" / f"usb-fake{i}"
        if link.is_symlink() or link.exists():
            link.unlink()
        os.symlink(p, link)
        targets.append(f"  - act_no: {i + 1}\n    com: COM{i}\n    alias: b{i}\n    profile: t\n    device_by_id: {link}\n")
    body = PROFILE_HEAD + ("targets:\n" + "".join(targets) if targets else "targets: []\n")
    (root / "prof" / "p.yaml").write_text(body, encoding="utf-8")


class DaemonProc:
    def __init__(self, bin_dir: Path, root: Path, env: dict[str, str], n_boards: int) -> None:
        self.bin_dir, self.root, self.env, self.n = Path(bin_dir), Path(root), env, n_boards
        self.sock = str(self.root / "run" / "s.sock")
        self.p: subprocess.Popen | None = None
        self.pid = 0
        self.t_spawn = self.t_connect = self.t_ready = 0
        self._err = None

    @property
    def cli(self) -> str:
        return str(self.bin_dir / "serialwrap")

    def start(self, connect_timeout: float = 60.0, *, flush: bool = False) -> None:
        """啟動並等到 socket 可連。`flush` 時在量測端的檔案都建好之後、計時之前先落盤。"""
        isolation.assert_inside(self.root, self.env, extra_paths=[self.sock])
        argv = [str(self.bin_dir / "serialwrapd"), "--profile-dir", str(self.root / "prof"), "--socket", self.sock,
                "--lock", str(self.root / "run" / "s.lock")]
        self._err = open(self.root / "daemon.err", "ab")
        if flush:
            os.sync()  # 必須在 daemon.err 建立之後：之後到 t_spawn 之間量測端不再建立檔案
        self.t_spawn = time.monotonic_ns()
        self.p = subprocess.Popen(argv, env=self.env, cwd=self.root, stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL,
                                  stderr=self._err, start_new_session=True)
        self.pid = self.p.pid
        deadline = time.monotonic() + connect_timeout
        while True:
            if self.p.poll() is not None:
                raise RuntimeError("daemon 提前結束：" + (self.root / "daemon.err").read_text(errors="replace")[-600:])
            try:
                s = socket.socket(socket.AF_UNIX)
                s.connect(self.sock)
                s.close()
                break
            except OSError:
                if time.monotonic() > deadline:
                    raise RuntimeError("daemon 逾時未開 socket")
                time.sleep(0.0005)
        self.t_connect = time.monotonic_ns()

    def rpc(self, method: str, params: dict | None = None, timeout: float = 60.0) -> dict:
        return rpc_once(self.sock, method, params, timeout)

    def wait_ready(self, n: int | None = None, timeout: float = 60.0) -> float:
        want = self.n if n is None else n
        end = time.monotonic() + timeout
        sessions: list[dict] = []
        while time.monotonic() < end:
            r = self.rpc("session.list")
            verify.success(r, "session.list")
            sessions = r.get("sessions") or []
            if len(sessions) == want and all(s.get("state") == "READY" for s in sessions):
                self.t_ready = time.monotonic_ns()
                expected = [str(self.root / "id" / f"usb-fake{i}") for i in range(want)]
                verify.sessions(r, want, expected)
                return (self.t_ready - self.t_spawn) / 1e6
            time.sleep(0.005)
        raise RuntimeError("逾時未 READY：" + json.dumps(sessions)[:500])

    def stop(self) -> None:
        if self.p is None:
            return
        forced = False
        if self.p.poll() is None:
            self.p.send_signal(signal.SIGTERM)
            try:
                self.p.wait(15)
            except subprocess.TimeoutExpired:
                forced = True
                try:
                    os.killpg(self.pid, signal.SIGKILL)
                except OSError:
                    self.p.kill()
                self.p.wait()
        if self._err:
            self._err.close()
        if forced:
            raise RuntimeError("daemon 未在期限內停止，已強制回收，本次量測作廢")
        if self.p.returncode != 0:
            detail = (self.root / "daemon.err").read_text(errors="replace")[-600:]
            raise RuntimeError(f"daemon 異常退出 rc={self.p.returncode}：{detail}")
        if os.path.exists(f"/proc/{self.pid}") and self.p.returncode is None:
            raise RuntimeError("daemon 停止後行程仍在")


# ---------------------------------------------------------------- /proc 取樣

def proc_count() -> int:
    return sum(1 for n in os.listdir("/proc") if n.isdigit())


def _threads(pid: int) -> dict[int, dict[str, int]]:
    out: dict[int, dict[str, int]] = {}
    for t in os.listdir(f"/proc/{pid}/task"):
        try:
            sch = Path(f"/proc/{pid}/task/{t}/schedstat").read_text().split()
            v = 0
            for line in Path(f"/proc/{pid}/task/{t}/status").read_text().splitlines():
                if line.startswith("voluntary_ctxt_switches"):
                    v = int(line.split()[1])
            out[int(t)] = {"run_ns": int(sch[0]), "vol": v}
        except (OSError, IndexError, ValueError):
            continue
    return out


class CpuAccountingError(RuntimeError):
    """取不到可靠的行程層級 CPU 計數：該次量測不可信（不退而求其次猜測）。"""


def proc_cpu_ns(pid: int) -> int | None:
    """行程（整個執行緒群組，含已結束的執行緒）累計 CPU 時間，ns 解析度；取不到回 None。

    用 POSIX CPU clock（CPUCLOCK_SCHED，行程層級）：clock id 的編碼為 `((~pid) << 3) | 2`
    （與 glibc `clock_getcpuclockid` 相同）。核心在群組總和裡加上已結束執行緒的累計值，所以窗內建立又結束的
    執行緒也算得到——逐執行緒讀 schedstat 或只看 10 ms tick 都做不到。
    """
    try:
        return int(time.clock_gettime_ns(((~pid) << 3) | 2))
    except (OSError, OverflowError, ValueError):
        return None


def snap(pid: int) -> dict[str, Any]:
    st = Path(f"/proc/{pid}/stat").read_text()
    f = st[st.rindex(")") + 2:].split()
    t = time.monotonic_ns()
    return {"t": t, "th": _threads(pid), "ticks": int(f[11]) + int(f[12]), "proc_ns": proc_cpu_ns(pid)}


# tick 計數（10 ms）與行程 CPU clock 是同一個量的兩種讀法；差距超過這個容許值代表兩者之一不可信
TICK_CROSSCHECK_MS = 30.0
TICK_CROSSCHECK_REL = 0.10


def delta(a: dict[str, Any], b: dict[str, Any]) -> dict[str, float]:
    """兩次取樣之間的 CPU（ms）與自願切換（喚醒）數。

    - CPU 一律取行程層級計數的差（`proc_ns`，ns 解析度，含窗內已結束的執行緒）。取不到、倒退、或與
      /proc 的 tick 計數差距過大就丟 CpuAccountingError：不以「存活執行緒加總」或容差式選擇替代，
      因為漏算已結束執行緒的 CPU 會讓候選看起來比實際更省。
    - 自願切換沒有行程層級計數：只加總兩次取樣時看得到的執行緒。窗內有執行緒結束時 `vol_complete` 為 0，
      數字只是下限，呼叫端不得把它當成完整的喚醒數（見 `wake_rate`）。
    """
    pa, pb = a.get("proc_ns"), b.get("proc_ns")
    if pa is None or pb is None:
        raise CpuAccountingError("取不到行程層級 CPU 計數（POSIX CPU clock），不以執行緒加總或 10 ms tick 猜測")
    if pb < pa:
        raise CpuAccountingError(f"行程 CPU 計數倒退（{pa} → {pb} ns）")
    cpu_ms = (pb - pa) / 1e6
    tick_ms = (b["ticks"] - a["ticks"]) * 1000.0 / CLK_TCK
    if abs(cpu_ms - tick_ms) > TICK_CROSSCHECK_MS + TICK_CROSSCHECK_REL * max(cpu_ms, tick_ms):
        raise CpuAccountingError(f"行程 CPU clock {cpu_ms:.1f} ms 與 /proc tick 計數 {tick_ms:.1f} ms 不一致，計數不可信")
    both = set(a["th"]) & set(b["th"])
    new = set(b["th"]) - set(a["th"])
    sched_ms = (sum(b["th"][t]["run_ns"] - a["th"][t]["run_ns"] for t in both)
                + sum(b["th"][t]["run_ns"] for t in new)) / 1e6
    vol = sum(b["th"][t]["vol"] - a["th"][t]["vol"] for t in both) + sum(b["th"][t]["vol"] for t in new)
    gone = len(set(a["th"]) - set(b["th"]))
    return {"secs": (b["t"] - a["t"]) / 1e9, "cpu_ms": cpu_ms, "vol": float(vol), "sched_ms": sched_ms,
            "tick_ms": tick_ms, "threads_gone": float(gone), "vol_complete": 0.0 if gone else 1.0}


def wake_rate(dl: dict[str, float]) -> float | None:
    """每秒喚醒數；窗內有執行緒結束時（其自願切換數已丟失）回 None，不輸出偏低的數字。"""
    if not dl["vol_complete"] or dl["secs"] <= 0:
        return None
    return dl["vol"] / dl["secs"]


def rollup(pid: int) -> dict[str, int]:
    d: dict[str, int] = {}
    for line in Path(f"/proc/{pid}/smaps_rollup").read_text().splitlines()[1:]:
        k, _, v = line.partition(":")
        if v.strip().endswith("kB"):
            d[k] = int(v.split()[0])
    return d


def status_kb(pid: int, key: str) -> int:
    for line in Path(f"/proc/{pid}/status").read_text().splitlines():
        if line.startswith(key + ":"):
            return int(line.split()[1])
    raise KeyError(key)


def reset_hwm(pid: int) -> bool:
    """把行程的 VmHWM 重設成目前 RSS（clear_refs 5）；失敗回 False，呼叫端必須判該指標無資料。"""
    try:
        Path(f"/proc/{pid}/clear_refs").write_text("5")
        return True
    except OSError:
        return False


def wal_total(root: Path) -> int:
    d = root / "wal"
    return sum(f.stat().st_size for f in d.iterdir() if f.is_file()) if d.is_dir() else 0


def wait_wal_quiet(root: Path, *, polls: int = 2, interval: float = 0.3, timeout: float = 120.0) -> None:
    """等 WAL 大小連續 polls 次不變（RX 都落盤）。"""
    last, same, end = -1, 0, time.monotonic() + timeout
    while time.monotonic() < end:
        cur = wal_total(root)
        same = same + 1 if cur == last else 0
        if same >= polls:
            return
        last = cur
        time.sleep(interval)
    raise RuntimeError("WAL 持續增長，無法確定 RX 已落盤")


# ---------------------------------------------------------------- 決定性 WAL

MONO_BASE_NS = 1_000_000_000_000
WALL_TS = "2026-12-23T15:46:14.910360+00:00"


def make_wal_template(dest: Path, mib: float, payload_len: int = 46) -> int:
    """產生固定內容的 WAL（兩版、各輪逐位元組相同）；回傳最後一筆 seq。"""
    dest.mkdir(parents=True, exist_ok=True)
    row = ROW * 200
    seq = 0
    size = 0
    with open(dest / "raw.wal.ndjson", "wb") as wal, open(dest / "raw.mirror.log", "wb") as mir:
        while size < mib * 1048576:
            seq += 1
            p = row[(seq * payload_len) % (len(row) - payload_len):][:payload_len]
            line = json.dumps({"seq": seq, "mono_ts_ns": MONO_BASE_NS + seq * 4_000_000, "wall_ts": WALL_TS,
                               "com": f"COM{seq % 4}", "dir": "RX", "source": "device", "cmd_id": None, "len": payload_len,
                               "crc32": "%08x" % zlib.crc32(p), "payload_b64": base64.b64encode(p).decode(),
                               "loss_flag": False, "meta": {}}, separators=(",", ":"), sort_keys=True).encode() + b"\n"
            wal.write(line)
            mir.write(p)
            size += len(line)
    return seq


# ---------------------------------------------------------------- 殘留清理

def kill_group(pid: int) -> None:
    for sig in (signal.SIGTERM, signal.SIGKILL):
        try:
            os.killpg(pid, sig)
        except OSError:
            return
        time.sleep(0.2)


@dataclass
class Cleanup:
    items: list[Callable[[], None]] = field(default_factory=list)

    def add(self, fn: Callable[[], None]) -> None:
        self.items.append(fn)

    def run(self) -> list[str]:
        errs: list[str] = []
        for fn in reversed(self.items):
            try:
                fn()
            except Exception as e:  # noqa: BLE001
                errs.append(repr(e))
        self.items.clear()
        return errs
