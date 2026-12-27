"""量測情境（worker 端）：每個 scenario 啟動拋棄式 daemon＋PTY 假板，回傳 {指標 id: 數值}。

基準與候選跑同一份情境程式碼、同一份假板行為與 WAL 內容。指標 id 一律以 `mid("…")` 寫成字面值，
讓 tests/test_bench_v053.py 能靜態核對「情境產出的 id」與 metrics.json 一致。
"""
from __future__ import annotations

import os
import shutil
import subprocess
import threading
import time
import select
import tty
from dataclasses import dataclass, field
from pathlib import Path
from typing import Any, Callable

from . import isolation, rig
from .judge import median, percentile

SCENARIOS: dict[str, Callable[["Ctx"], dict[str, float | None]]] = {}


def mid(i: str) -> str:
    """標記指標 id（靜態核對用；執行期為恆等函式）。"""
    return i


def scenario(name: str):
    def deco(fn):
        SCENARIOS[name] = fn
        return fn
    return deco


@dataclass
class Ctx:
    scenario: str
    side: str
    bin_dir: Path
    root: Path
    env: dict[str, str]
    params: dict[str, Any]
    bench_root: Path | None = None
    extras: dict[str, Any] = field(default_factory=dict)
    errors: list[str] = field(default_factory=list)
    procs: list[int] = field(default_factory=list)
    cleanup: rig.Cleanup = field(default_factory=rig.Cleanup)

    def boards(self, n: int, bauds: int | None = None) -> rig.Boards:
        b = rig.Boards(n, bauds)
        self.cleanup.add(b.close)
        return b

    def daemon(self, n: int, boards: rig.Boards, *, root: Path | None = None, env: dict[str, str] | None = None,
               ready: bool = True) -> rig.DaemonProc:
        root = root or self.root
        env = env or self.env
        rig.write_profile(root, [boards.path(i) for i in range(n)])
        d = rig.DaemonProc(self.bin_dir, root, env, n)
        self.cleanup.add(d.stop)
        d.start()
        if ready and n:
            d.wait_ready()
        return d

    def note_procs(self) -> None:
        self.procs.append(rig.proc_count())


def _p(ctx: Ctx, key: str) -> Any:
    return ctx.params[key]


def _check(r: dict, what: str) -> dict:
    if r.get("ok") is False:
        raise RuntimeError(f"{what} 失敗：{str(r)[:300]}")
    return r


def run_cmd(c: rig.RpcConn, cmdline: str, *, selector: str = "COM0", timeout_s: int = 60, poll_s: float = 0.001,
            mode: str = "line") -> dict:
    x = _check(c.call("command.submit", {"selector": selector, "cmd": cmdline, "source": "agent:bench",
                                         "mode": mode, "timeout_s": timeout_s}), "command.submit")
    cid = x["cmd_id"]
    if mode == "background":
        return x
    while True:
        y = c.call("command.get", {"cmd_id": cid})
        cmd = y.get("command") or y
        if cmd.get("status") not in ("accepted", "running", "queued"):
            return cmd
        time.sleep(poll_s)


def wall_ms(argv: list[str], env: dict[str, str], cwd: Path) -> float:
    """fork＋exec→結束的牆鐘時間；stdout／stderr 導到 /dev/null；非 0 結束碼視為失敗。"""
    t = time.perf_counter_ns()
    pid = os.posix_spawn(argv[0], argv, env, file_actions=[(os.POSIX_SPAWN_OPEN, 1, "/dev/null", os.O_WRONLY, 0),
                                                            (os.POSIX_SPAWN_OPEN, 2, "/dev/null", os.O_WRONLY, 0)])
    _, st, _ = os.wait4(pid, 0)
    ms = (time.perf_counter_ns() - t) / 1e6
    if st != 0:
        raise RuntimeError(f"{' '.join(argv[-3:])} 結束狀態 {st}")
    return ms


def vtty_of(r: dict) -> str:
    v = r.get("vtty") or (r.get("console") or {}).get("vtty") or (r.get("result") or {}).get("vtty")
    if not v:
        raise RuntimeError(f"console_attach 沒有回 vtty：{str(r)[:300]}")
    return v


class Console:
    """以 raw 模式持有 vtty，並在背景把輸出讀掉（模擬一個正常使用中的 human console）。"""

    def __init__(self, d: rig.DaemonProc, selector: str = "COM0", label: str = "human:bench", drain: bool = True) -> None:
        r = _check(d.rpc("session.console_attach", {"selector": selector, "label": label}), "session.console_attach")
        self.fd = os.open(vtty_of(r), os.O_RDWR | os.O_NOCTTY | os.O_NONBLOCK)
        tty.setraw(self.fd)
        self._stop = threading.Event()
        self._t = None
        if drain:
            self._t = threading.Thread(target=self._drain, daemon=True)
            self._t.start()

    def _drain(self) -> None:
        while not self._stop.is_set():
            r, _, _ = select.select([self.fd], [], [], 0.5)
            if r:
                try:
                    os.read(self.fd, 65536)
                except OSError:
                    pass

    def close(self) -> None:
        self._stop.set()
        if self._t:
            self._t.join(2)
        try:
            os.close(self.fd)
        except OSError:
            pass


# ================================================================ 閒置

IDLE_IDS = {
    "idle_s0": (mid("idle.cpu_ms_60s.s0"), mid("idle.wake_per_s.s0")),
    "idle_s1": (mid("idle.cpu_ms_60s.s1"), mid("idle.wake_per_s.s1")),
    "idle_s4": (mid("idle.cpu_ms_60s.s4"), mid("idle.wake_per_s.s4")),
    "idle_s8": (mid("idle.cpu_ms_60s.s8"), mid("idle.wake_per_s.s8")),
    "idle_console1": (mid("idle.cpu_ms_60s.console1"), None),
    "idle_conn4": (mid("idle.cpu_ms_60s.conn4"), None),
}


@scenario("idle_s0")
@scenario("idle_s1")
@scenario("idle_s4")
@scenario("idle_s8")
@scenario("idle_console1")
@scenario("idle_conn4")
def idle(ctx: Ctx) -> dict[str, float | None]:
    name = ctx.scenario
    n = 1 if name in ("idle_console1", "idle_conn4") else int(name.split("_s")[1])
    boards = ctx.boards(n)
    d = ctx.daemon(n, boards)
    time.sleep(_p(ctx, "idle_warmup"))
    if name == "idle_console1":
        con = Console(d)
        ctx.cleanup.add(con.close)
    elif name == "idle_conn4":
        conns = [rig.RpcConn(d.sock) for _ in range(4)]
        for c in conns:
            _check(c.call("health.ping"), "health.ping")
        ctx.cleanup.add(lambda: [c.close() for c in conns])
    time.sleep(2)
    ctx.note_procs()
    a = rig.snap(d.pid)
    time.sleep(_p(ctx, "idle_duration"))
    b = rig.snap(d.pid)
    ctx.note_procs()
    dl = rig.delta(a, b)
    ctx.extras.update(threads=len(b["th"]), threads_gone=dl["threads_gone"], sched_ms=dl["sched_ms"],
                      tick_ms=dl["tick_ms"], rss_kb=rig.status_kb(d.pid, "VmRSS"))
    # 保留兩端原始計數；conn4 沒有獨立 wake 指標，也必須能由資料核對 J26。
    ctx.extras["idle_sample"] = {"start": a, "end": b, "delta": dl, "wake_per_s": rig.wake_rate(dl)}
    cpu_id, wake_id = IDLE_IDS[name]
    out: dict[str, float | None] = {cpu_id: dl["cpu_ms"] * 60.0 / dl["secs"]}
    if wake_id:
        out[wake_id] = rig.wake_rate(dl)
        if out[wake_id] is None:
            ctx.extras.setdefault("unreported", {})[wake_id] = (
                f"窗內有 {dl['threads_gone']:.0f} 個執行緒結束，其自願切換數已丟失，喚醒數只是下限，不輸出")
    return out


# ================================================================ RPC 與 CLI

@scenario("rpc_s1")
@scenario("rpc_s8")
def rpc(ctx: Ctx) -> dict[str, float | None]:
    n = 1 if ctx.scenario == "rpc_s1" else 8
    boards = ctx.boards(n)
    d = ctx.daemon(n, boards)
    time.sleep(_p(ctx, "settle_s"))
    ctx.note_procs()
    c = rig.RpcConn(d.sock)
    ctx.cleanup.add(c.close)
    out: dict[str, float | None] = {}
    if n == 1:
        for _ in range(100):
            c.call("health.ping")
        lat = []
        for _ in range(_p(ctx, "rpc_samples")):
            t = time.perf_counter_ns()
            c.call("health.ping")
            lat.append((time.perf_counter_ns() - t) / 1e3)
        out[mid("guard.rpc_ping_p50_us")] = percentile(lat, 0.5)
    for _ in range(3):
        _check(c.call("session.list"), "session.list")
    lat = []
    for _ in range(_p(ctx, "list_samples")):
        t = time.perf_counter_ns()
        _check(c.call("session.list"), "session.list")
        lat.append((time.perf_counter_ns() - t) / 1e6)
    out[mid("rpc.session_list_p50_ms.s1") if n == 1 else mid("rpc.session_list_p50_ms.s8")] = percentile(lat, 0.5)
    if n == 8:
        _check(c.call("health.status"), "health.status")  # 暖機；之後每次查詢間隔 ≥5 秒，防止靠快取變快
        lat = []
        for _ in range(_p(ctx, "status_samples")):
            time.sleep(max(5.0, float(_p(ctx, "status_interval"))))
            t = time.perf_counter_ns()
            _check(c.call("health.status"), "health.status")
            lat.append((time.perf_counter_ns() - t) / 1e6)
        out[mid("rpc.health_status_p50_ms.s8")] = percentile(lat, 0.5)
    argv = [d.cli, "--socket", d.sock, "daemon", "status"]
    for _ in range(2):
        wall_ms(argv, ctx.env, ctx.root)
    walls = [wall_ms(argv, ctx.env, ctx.root) for _ in range(_p(ctx, "cli_samples"))]
    out[mid("cli.daemon_status_p50_ms.s1") if n == 1 else mid("cli.daemon_status_p50_ms.s8")] = percentile(walls, 0.5)
    return out


# ================================================================ 命令

@scenario("command_latency")
def command_latency(ctx: Ctx) -> dict[str, float | None]:
    boards = ctx.boards(1, bauds=115200)
    d = ctx.daemon(1, boards)
    time.sleep(1.0)
    c = rig.RpcConn(d.sock)
    ctx.cleanup.add(c.close)
    b = boards.boards[0]
    extra, total = [], []
    ctx.note_procs()
    for i in range(5 + _p(ctx, "cmd_samples")):
        text = f"echo m{i}"
        t0 = time.monotonic_ns()
        x = _check(c.call("command.submit", {"selector": "COM0", "cmd": text, "source": "agent:bench", "mode": "line",
                                             "timeout_s": 10}), "command.submit")
        while True:
            y = c.call("command.get", {"cmd_id": x["cmd_id"]})
            cmd = y.get("command") or y
            if cmd.get("status") not in ("accepted", "running", "queued"):
                break
            time.sleep(0.0003)
        t_vis = time.monotonic_ns()
        if cmd.get("status") != "done":
            raise RuntimeError(f"命令未完成：{str(cmd)[:300]}")
        rec = [e for e in b.log if e[0] == text]
        if not rec:
            raise RuntimeError("假板沒有這筆命令的紀錄")
        if i >= 5:
            extra.append((t_vis - rec[-1][2]) / 1e6 - rig.Q_MS)
            total.append((t_vis - t0) / 1e6)
        time.sleep(0.02)
    ctx.extras.update(q_ms=rig.Q_MS, extra_p90=percentile(extra, 0.9), extra_p99=percentile(extra, 0.99))
    return {mid("command.extra_latency_ms"): percentile(extra, 0.5), mid("command.total_p50_ms"): percentile(total, 0.5)}


@scenario("command_16k")
def command_16k(ctx: Ctx) -> dict[str, float | None]:
    boards = ctx.boards(1)
    d = ctx.daemon(1, boards)
    time.sleep(_p(ctx, "settle_s"))
    c = rig.RpcConn(d.sock)
    ctx.cleanup.add(c.close)
    for _ in range(3):
        _check({"ok": run_cmd(c, "cat 16000").get("status") == "done"}, "16 KB 暖機命令")
    n = _p(ctx, "cmd16k_n")
    ctx.note_procs()
    a = rig.snap(d.pid)
    for _ in range(n):
        st = run_cmd(c, "cat 16000").get("status")
        if st != "done":
            raise RuntimeError(f"16 KB 命令狀態 {st}")
    dl = rig.delta(a, rig.snap(d.pid))
    return {mid("guard.cmd16k_cpu_ms"): dl["cpu_ms"] / n}


@scenario("command_echo")
def command_echo(ctx: Ctx) -> dict[str, float | None]:
    boards = ctx.boards(1)
    d = ctx.daemon(1, boards)
    time.sleep(0.5)
    r = _check(d.rpc("session.console_attach", {"selector": "COM0", "label": "human:bench"}), "session.console_attach")
    fd = os.open(vtty_of(r), os.O_RDWR | os.O_NOCTTY)
    tty.setraw(fd)
    ctx.cleanup.add(lambda: os.close(fd))
    time.sleep(4)
    b = boards.boards[0]
    b.raw_echo = True

    def drain() -> None:
        while select.select([fd], [], [], 0.05)[0]:
            os.read(fd, 4096)

    drain()
    lat = []
    ctx.note_procs()
    for i in range(_p(ctx, "echo_samples")):
        ch = bytes([97 + i % 26])
        t = time.perf_counter_ns()
        os.write(fd, ch)
        if not select.select([fd], [], [], 2.0)[0]:
            raise RuntimeError("console 回顯逾時")
        got = os.read(fd, 64)
        e = time.perf_counter_ns()
        if ch not in got:
            raise RuntimeError(f"console 回顯內容不符：{got!r}")
        lat.append((e - t) / 1e6)
        time.sleep(0.005)
    b.raw_echo = False
    os.write(fd, b"\x15")
    return {mid("guard.console_echo_ms"): percentile(lat, 0.5)}


# ================================================================ RX

def _rx_cpu_per_mb(ctx: Ctx, d: rig.DaemonProc, boards: rig.Boards, start: Callable[[], None], nbytes: int,
                   done: Callable[[], bool] | None = None) -> float:
    """量測窗：start() 前取樣 → 等 done()（若有）→ 等假板送完 → 等 WAL 落盤穩定 → 取樣。"""
    time.sleep(_p(ctx, "settle_s"))
    ctx.note_procs()
    a = rig.snap(d.pid)
    start()
    deadline = time.monotonic() + 600
    while done is not None and not done():
        if time.monotonic() > deadline:
            raise RuntimeError("命令一直沒結束")
        time.sleep(0.05)
    while not boards.idle(0):
        if time.monotonic() > deadline:
            raise RuntimeError("假板送不完")
        time.sleep(0.05)
    rig.wait_wal_quiet(ctx.root)
    dl = rig.delta(a, rig.snap(d.pid))
    ctx.extras.update(rx_secs=dl["secs"], rx_bytes=nbytes, sched_ms=dl["sched_ms"], tick_ms=dl["tick_ms"])
    return dl["cpu_ms"] / (nbytes / 1e6)


@scenario("rx_115200")
def rx_115200(ctx: Ctx) -> dict[str, float | None]:
    boards = ctx.boards(1, bauds=115200)
    d = ctx.daemon(1, boards)
    n = int(_p(ctx, "rx_seconds") * 11520)
    return {mid("rx.cpu_ms_per_mb.baud115200"): _rx_cpu_per_mb(ctx, d, boards, lambda: boards.flood(0, n), n)}


@scenario("rx_bootquiet")
def rx_bootquiet(ctx: Ctx) -> dict[str, float | None]:
    boards = ctx.boards(1, bauds=115200)
    d = ctx.daemon(1, boards)
    n = int(_p(ctx, "rx_seconds") * 11520)

    def start() -> None:
        boards.send(0, rig.BANNER)
        time.sleep(0.5)
        sess = (_check(d.rpc("session.list"), "session.list").get("sessions") or [{}])[0]
        ctx.extras["boot_quiet_remaining_s"] = sess.get("boot_quiet_remaining_s")
        boards.flood(0, n)

    v = _rx_cpu_per_mb(ctx, d, boards, start, n)
    rem = ctx.extras.get("boot_quiet_remaining_s")
    if isinstance(rem, (int, float)) and rem < _p(ctx, "rx_seconds") * 0.5:
        ctx.errors.append(f"開機靜默窗剩 {rem} s，不足以涵蓋 {_p(ctx, 'rx_seconds')} s 的量測窗")
    return {mid("rx.cpu_ms_per_mb.bootquiet"): v}


@scenario("rx_full")
def rx_full(ctx: Ctx) -> dict[str, float | None]:
    boards = ctx.boards(1)
    d = ctx.daemon(1, boards)
    n = int(_p(ctx, "rx_full_mb") * 1e6)
    out = {mid("guard.rx_fullspeed_cpu_ms_per_mb"): _rx_cpu_per_mb(ctx, d, boards, lambda: boards.flood(0, n), n)}
    c = rig.RpcConn(d.sock)
    ctx.cleanup.add(c.close)
    nb = int(_p(ctx, "rx_bigout_mb") * 1e6)
    state: dict[str, Any] = {}

    def start() -> None:
        def go() -> None:
            state["cmd"] = run_cmd(c, f"cat {nb}", timeout_s=300)

        t = threading.Thread(target=go, daemon=True)
        t.start()
        state["t"] = t

    out[mid("guard.cmd_bigout_cpu_ms_per_mb")] = _rx_cpu_per_mb(ctx, d, boards, start, nb,
                                                                 done=lambda: not state["t"].is_alive())
    state["t"].join(120)
    if (state.get("cmd") or {}).get("status") != "done":
        raise RuntimeError(f"大輸出命令未完成：{str(state.get('cmd'))[:300]}")
    return out


# ================================================================ WAL

@scenario("wal_main")
def wal_main(ctx: Ctx) -> dict[str, float | None]:
    tpl = Path(_p(ctx, "wal_template"))
    wal_dir = ctx.root / "wal"
    for f in ("raw.wal.ndjson", "raw.mirror.log"):
        shutil.copyfile(tpl / f, wal_dir / f)
        if (tpl / f).stat().st_size != (wal_dir / f).stat().st_size:
            raise RuntimeError("WAL 樣板複製後大小不符")
    os.sync()  # 複製出的 63 MiB 先寫回，啟動量測不與自己的寫回搶 I/O
    boards = ctx.boards(4)
    d = ctx.daemon(4, boards, ready=False)
    startup_ms = (d.t_connect - d.t_spawn) / 1e6
    d.wait_ready()
    ctx.extras["wal_bytes"] = (wal_dir / "raw.wal.ndjson").stat().st_size
    last = int(_check(d.rpc("wal.current_seq"), "wal.current_seq")["seq"])
    c = rig.RpcConn(d.sock)
    ctx.cleanup.add(c.close)
    # 一次性峰值必須在「全新 daemon 的第一次大查詢」上量：暖機或重複查詢會讓配置器保留的堆吃掉峰值，量成 0。
    # 查詢形狀與記憶體報告相同（從頭讀、limit 100），每輪只有這一個樣本。
    time.sleep(_p(ctx, "settle_s"))  # 讓啟動掃描後的記憶體先穩定，兩版相同
    if not rig.reset_hwm(d.pid):
        raise RuntimeError("無法重設 VmHWM（clear_refs）")
    rss_before = rig.status_kb(d.pid, "VmRSS")
    _check(c.call("wal.range", {"selector": "COM0", "from_seq": 1, "limit": 100}), "wal.range")
    peak_kb = max(0, rig.status_kb(d.pid, "VmHWM") - rss_before)
    tail = ("log.tail_text", {"selector": "COM0", "limit": 50})
    rng = ("wal.range", {"from_seq": last - 20, "to_seq": last, "limit": 1000})

    def timed(call: tuple[str, dict]) -> float:
        t = time.perf_counter_ns()
        _check(c.call(*call), call[0])
        return (time.perf_counter_ns() - t) / 1e6

    for call in (tail, rng):
        for _ in range(2):
            timed(call)
    ctx.note_procs()
    n = _p(ctx, "wal_samples")
    tail_ms = [timed(tail) for _ in range(n)]
    rng_ms = [timed(rng) for _ in range(n)]
    ctx.extras.update(peak_kb=peak_kb, wal_last_seq=last)
    return {mid("wal.tail50_p50_ms"): percentile(tail_ms, 0.5), mid("wal.range_tail_p50_ms"): percentile(rng_ms, 0.5),
            mid("wal.startup_ms"): startup_ms, mid("memory.wal_range_peak_delta_kb"): float(peak_kb)}


# ================================================================ 啟動

@scenario("startup_s1")
@scenario("startup_s4")
@scenario("startup_s8")
def startup(ctx: Ctx) -> dict[str, float | None]:
    n = int(ctx.scenario.split("_s")[1])
    boards = ctx.boards(n)
    vals = []
    ctx.note_procs()
    for rep in range(_p(ctx, "startup_reps")):
        sub = ctx.root / f"rep{rep}"  # 每輪全新狀態（空 WAL）；子沙箱仍在 worker 的 /tmp/sw.* 底下
        env = isolation.make_sandbox(sub)
        d = ctx.daemon(n, boards, root=sub, env=env, ready=False)
        vals.append(d.wait_ready())
        d.stop()
        shutil.rmtree(sub, ignore_errors=True)
    return {_startup_id(n): median(vals)}


def _startup_id(n: int) -> str:
    return {1: mid("startup.ready_ms.s1"), 4: mid("startup.ready_ms.s4"), 8: mid("startup.ready_ms.s8")}[n]


# ================================================================ 混合負載

@scenario("mixed_main")
def mixed(ctx: Ctx) -> dict[str, float | None]:
    boards = ctx.boards(2, bauds=115200)
    d = ctx.daemon(2, boards)
    con = Console(d)
    ctx.cleanup.add(con.close)
    time.sleep(8)
    c = rig.RpcConn(d.sock)
    ctx.cleanup.add(c.close)
    ctx.note_procs()
    a = rig.snap(d.pid)
    t0 = time.monotonic()
    nxt = 0
    burst = int(20 * 11520 // len(rig.ROW) * len(rig.ROW))
    dur = _p(ctx, "mixed_duration")
    while time.monotonic() - t0 < dur:
        k = int((time.monotonic() - t0) // 10)
        if k >= nxt:
            nxt = k + 1
            st = run_cmd(c, f"echo m{k}", selector=f"COM{k % 2}", timeout_s=10, poll_s=0.01).get("status")
            if st != "done":
                raise RuntimeError(f"混合負載命令狀態 {st}")
            if k % 6 == 3:
                _check(c.call("session.list"), "session.list")
            if k % 6 == 5:
                _check(d.rpc("health.status"), "health.status")
            if k % 30 == 7:
                boards.flood(1, burst)
        time.sleep(0.05)
    dl = rig.delta(a, rig.snap(d.pid))
    ctx.note_procs()
    return {mid("mixed.cpu_ms_per_min"): dl["cpu_ms"] * 60.0 / dl["secs"]}


# ================================================================ 管理命令（必須在空的 user＋pid＋mount＋net namespace 內）

@scenario("mgmt_main")
def mgmt(ctx: Ctx) -> dict[str, float | None]:
    if not ctx.params.get("in_namespace"):
        raise RuntimeError("mgmt 只能在隔離的 namespace 內執行；無法建立 namespace 時不得退而求其次")
    cli = str(ctx.bin_dir / "serialwrap")
    boards = ctx.boards(1)
    rig.write_profile(ctx.root, [boards.path(0)])
    sock = str(ctx.root / "run" / "s.sock")
    (ctx.root / "cfg" / "config.yaml").write_text(f"socket_path: {sock}\nsupervision_mode: on-demand\n", encoding="utf-8")
    isolation.assert_inside(ctx.root, ctx.env, extra_paths=[sock])
    reps = _p(ctx, "mgmt_reps")
    start_ms = []
    ctx.note_procs()
    for _ in range(reps + 1):
        start_ms.append(wall_ms([cli, "daemon", "start"], ctx.env, ctx.root))
        wall_ms([cli, "daemon", "stop"], ctx.env, ctx.root)
        time.sleep(0.5)
    start_ms = start_ms[1:]  # 第一次含冷載入
    d = ctx.daemon(1, boards)
    doc = [wall_ms([cli, "doctor"], ctx.env, ctx.root) for _ in range(max(3, reps * 5))]
    d.stop()
    rerun = []
    for i in range(reps):
        sub = ctx.root / f"setup{i}"
        env = isolation.make_sandbox(sub)
        env["PATH"] = f"{sub}/h/.local/bin:" + env["PATH"]
        wall_ms([cli, "setup", "--on-demand"], env, sub)
        rerun.append(wall_ms([cli, "setup", "--on-demand"], env, sub))
        subprocess.run([cli, "daemon", "stop"], env=env, capture_output=True, timeout=30)
    return {mid("mgmt.daemon_start_ms"): median(start_ms), mid("mgmt.doctor_ms"): percentile(doc, 0.5),
            mid("mgmt.setup_rerun_ms"): median(rerun)}


# ================================================================ 記憶體

def _mem(ctx: Ctx, d: rig.DaemonProc, tag: str) -> dict[str, float | None]:
    time.sleep(_p(ctx, "settle_s"))
    ctx.note_procs()
    r = rig.rollup(d.pid)
    ctx.extras.update(threads=rig.status_kb(d.pid, "Threads"), hwm_kb=rig.status_kb(d.pid, "VmHWM"))
    return {f"memory.rss_kb.{tag}": float(r["Rss"]), f"memory.anon_kb.{tag}": float(r["Anonymous"])}


MEM_IDS = {
    "memory_idle0": (mid("memory.rss_kb.idle0"), mid("memory.anon_kb.idle0")),
    "memory_ready1": (mid("memory.rss_kb.ready1"), mid("memory.anon_kb.ready1")),
    "memory_ready4": (mid("memory.rss_kb.ready4"), mid("memory.anon_kb.ready4")),
    "memory_ready8": (mid("memory.rss_kb.ready8"), mid("memory.anon_kb.ready8")),
    "memory_cmd1000": (mid("memory.rss_kb.cmd1000"), mid("memory.anon_kb.cmd1000")),
    "memory_capture5": (mid("memory.rss_kb.capture5"), mid("memory.anon_kb.capture5")),
}


def _mem_values(ctx: Ctx, d: rig.DaemonProc) -> dict[str, float | None]:
    rss_id, anon_id = MEM_IDS[ctx.scenario]
    tag = rss_id.rsplit(".", 1)[1]
    got = _mem(ctx, d, tag)
    return {rss_id: got[rss_id], anon_id: got[anon_id]}


@scenario("memory_idle0")
@scenario("memory_ready1")
@scenario("memory_ready4")
@scenario("memory_ready8")
def memory_ready(ctx: Ctx) -> dict[str, float | None]:
    n = {"memory_idle0": 0, "memory_ready1": 1, "memory_ready4": 4, "memory_ready8": 8}[ctx.scenario]
    boards = ctx.boards(n)
    d = ctx.daemon(n, boards)
    return _mem_values(ctx, d)


@scenario("memory_cmd1000")
def memory_cmd1000(ctx: Ctx) -> dict[str, float | None]:
    boards = ctx.boards(1)
    d = ctx.daemon(1, boards)
    c = rig.RpcConn(d.sock)
    ctx.cleanup.add(c.close)
    bad = 0
    for _ in range(_p(ctx, "memory_cmds")):
        bad += run_cmd(c, "cat 200", timeout_s=20).get("status") != "done"
    if bad:
        raise RuntimeError(f"{bad} 筆命令未完成")
    return _mem_values(ctx, d)


@scenario("memory_capture5")
def memory_capture5(ctx: Ctx) -> dict[str, float | None]:
    boards = ctx.boards(1)
    d = ctx.daemon(1, boards)
    c = rig.RpcConn(d.sock)
    ctx.cleanup.add(c.close)
    nbytes = int(_p(ctx, "capture_mb") * 1e6)
    for _ in range(_p(ctx, "capture_n")):
        x = run_cmd(c, f"cat {nbytes}", timeout_s=120, mode="background")
        deadline = time.monotonic() + 300
        while not boards.idle(0):
            if time.monotonic() > deadline:
                raise RuntimeError("capture 的輸出送不完")
            time.sleep(0.05)
        while True:
            t = c.call("command.result_tail", {"cmd_id": x["cmd_id"], "from_chunk": 0, "limit": 1})
            if t.get("status") != "active":
                break
            if time.monotonic() > deadline:
                raise RuntimeError("capture 一直是 active")
            time.sleep(0.1)
    return _mem_values(ctx, d)


@scenario("memory_restart")
def memory_restart(ctx: Ctx) -> dict[str, float | None]:
    boards = ctx.boards(1)
    d = ctx.daemon(1, boards)
    boards.flood(0, int(_p(ctx, "restart_flood_mb") * 1e6))
    while not boards.idle(0):
        time.sleep(0.1)
    rig.wait_wal_quiet(ctx.root)
    ctx.extras["wal_bytes"] = rig.wal_total(ctx.root)
    d.stop()
    d2 = rig.DaemonProc(ctx.bin_dir, ctx.root, ctx.env, 1)
    ctx.cleanup.add(d2.stop)
    d2.start()
    d2.wait_ready()
    time.sleep(_p(ctx, "settle_s"))
    ctx.note_procs()
    return {mid("memory.rss_kb.restart_peak"): float(rig.status_kb(d2.pid, "VmHWM"))}
