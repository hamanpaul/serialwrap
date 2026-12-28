"""0.5.3 量測台的 POSIX 設備層測試：PTY 假板、決定性 WAL、拋棄式 daemon 與 worker 回收。

daemon 一律用替身（純 Python 腳本，只回 session.list／wal.current_seq），不啟動任何真的 serialwrapd，
也不碰常駐 daemon、設定、狀態或實體序列埠。判定與作廢邏輯的測試在 tests/test_bench_v053.py。
"""
from __future__ import annotations

import hashlib
import json
import os
import select
import signal
import stat
import subprocess
import sys
import time
import zlib
from pathlib import Path

import pytest

from scripts.rust.bench_v053 import cli, isolation, rig, runner, scenarios, schedule

ROOT = Path(__file__).resolve().parents[1]

pytestmark = [pytest.mark.posix_only, pytest.mark.posix_pty, pytest.mark.process_rpc]

STARTUP_ID = "startup.ready_ms.s1"

STUB_DAEMON = '''#!{py}
import json, os, re, signal, socket, subprocess, sys, time
a = sys.argv[1:]
def opt(n):
    return a[a.index(n) + 1]
prof, sock_path = opt("--profile-dir"), opt("--socket")
here = os.path.dirname(os.path.realpath(__file__))
mf = os.path.join(here, "MODE")
mode = open(mf).read().strip() if os.path.exists(mf) else "normal"
if mode == "hang":
    time.sleep(600)
profile = open(os.path.join(prof, "p.yaml")).read()
devices = re.findall(r"^    device_by_id: (.*)$", profile, re.M)
n = len(devices)
if mode == "leak":
    subprocess.Popen([sys.executable, "-c", "import time; time.sleep(600)", sock_path], start_new_session=True,
                     stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
signal.signal(signal.SIGTERM, lambda *_: sys.exit(0))
srv = socket.socket(socket.AF_UNIX)
srv.bind(sock_path)
srv.listen(8)
def reply(m):
    if m == "session.list":
        return {{"ok": True, "sessions": [{{"com": "COM%d" % i, "state": "READY", "device_by_id": devices[i]}} for i in range(n)]}}
    if m == "wal.current_seq":
        return {{"ok": True, "seq": 1}}
    return {{"ok": True}}
while True:
    c, _ = srv.accept()
    f = c.makefile("rwb")
    for line in f:
        req = json.loads(line)
        f.write(json.dumps(dict(reply(req["method"]), id=req.get("id"))).encode() + b"\\n")
        f.flush()
    c.close()
'''


def _make_bin(tmp_path: Path, mode: str = "normal") -> Path:
    b = tmp_path / "bin"
    b.mkdir(exist_ok=True)
    d = b / "serialwrapd"
    d.write_text(STUB_DAEMON.format(py=sys.executable), encoding="utf-8")
    d.chmod(d.stat().st_mode | stat.S_IXUSR)
    (b / "serialwrap").write_text("#!/bin/sh\nexit 0\n", encoding="utf-8")
    (b / "serialwrap").chmod(0o755)
    (b / "MODE").write_text(mode, encoding="utf-8")
    return b


def _params() -> dict:
    p = dict(cli.PARAMS_QUICK)
    p["startup_reps"] = 1
    return p


def _gone(pid: int, wait: float = 5.0) -> bool:
    end = time.monotonic() + wait
    while time.monotonic() < end:
        try:
            with open(f"/proc/{pid}/stat") as f:
                if f.read().rsplit(")", 1)[1].split()[0] == "Z":
                    return True
        except OSError:
            return True
        time.sleep(0.05)
    return False


def _read_until(fd: int, needle: bytes, timeout: float = 10.0) -> bytes:
    buf = b""
    end = time.monotonic() + timeout
    while needle not in buf and time.monotonic() < end:
        r, _, _ = select.select([fd], [], [], 0.2)
        if r:
            buf += os.read(fd, 65536)
    return buf


@pytest.fixture
def spy_sandboxes(monkeypatch):
    made: list[str] = []
    real = runner.tempfile.mkdtemp

    def spy(*a, **kw):
        p = real(*a, **kw)
        if kw.get("dir") == isolation.SANDBOX_PARENT:  # 只記 worker 沙箱，不含測試自己建的目錄
            made.append(p)
        return p

    monkeypatch.setattr(runner.tempfile, "mkdtemp", spy)
    return made


@pytest.fixture
def bench_root():
    import shutil
    import tempfile

    root = Path(tempfile.mkdtemp(prefix="sw.bench."))
    yield root
    shutil.rmtree(root, ignore_errors=True)


# ------------------------------------------------------------------ PTY 假板

def test_board_echoes_command_and_prompt():
    boards = rig.Boards(1)
    fd = os.open(boards.path(0), os.O_RDWR | os.O_NOCTTY)
    try:
        os.write(fd, b"echo hello\r")
        out = _read_until(fd, rig.PROMPT)
        assert b"hello" in out and out.endswith(rig.PROMPT)
    finally:
        os.close(fd)
        boards.close()


def test_board_flood_delivers_exact_byte_count_then_prompt():
    boards = rig.Boards(1)
    fd = os.open(boards.path(0), os.O_RDWR | os.O_NOCTTY)
    try:
        boards.flood(0, 20000, then_prompt=True)
        out = _read_until(fd, rig.PROMPT)
        assert len(out) == 20000 + len(rig.PROMPT) and out.endswith(rig.PROMPT)
        # 讀端收到提示字元時，假板執行緒可能還沒做完寫出後的簿記（del out[:n]）；與 scenarios 一樣輪詢等它收尾
        end = time.monotonic() + 5.0
        while not boards.idle(0) and time.monotonic() < end:
            time.sleep(0.005)
        assert boards.idle(0)
    finally:
        os.close(fd)
        boards.close()


def test_paced_board_does_not_exceed_baud_rate():
    boards = rig.Boards(1, bauds=115200)
    fd = os.open(boards.path(0), os.O_RDWR | os.O_NOCTTY)
    try:
        n = 4600  # 11,520 B/s → 至少 0.4 s
        t0 = time.monotonic()
        boards.flood(0, n)
        got = 0
        while got < n and time.monotonic() - t0 < 30:
            r, _, _ = select.select([fd], [], [], 0.2)
            if r:
                got += len(os.read(fd, 65536))
        assert got == n
        assert time.monotonic() - t0 >= 0.3
    finally:
        os.close(fd)
        boards.close()


def test_board_paths_are_distinct_ptys_and_closed_after_close():
    boards = rig.Boards(3)
    paths = [boards.path(i) for i in range(3)]
    assert len(set(paths)) == 3 and all(p.startswith("/dev/pts/") for p in paths)
    masters = [b.master for b in boards.boards]
    boards.close()
    for fd in masters:  # master 全部關閉，PTY 由核心回收
        with pytest.raises(OSError):
            os.fstat(fd)


# ------------------------------------------------------------------ 決定性 WAL 樣板

def test_wal_template_is_byte_identical_across_runs_and_valid(tmp_path):
    a, b = tmp_path / "a", tmp_path / "b"
    seq_a = rig.make_wal_template(a, 0.25)
    seq_b = rig.make_wal_template(b, 0.25)
    assert seq_a == seq_b
    for name in ("raw.wal.ndjson", "raw.mirror.log"):
        assert (a / name).read_bytes() == (b / name).read_bytes()
    lines = (a / "raw.wal.ndjson").read_bytes().split(b"\n")
    assert lines[-1] == b"" and len(lines) - 1 == seq_a
    assert (a / "raw.wal.ndjson").stat().st_size >= 0.25 * 1048576
    prev = 0
    for raw in lines[:-1]:
        rec = json.loads(raw)
        assert rec["seq"] == prev + 1
        prev = rec["seq"]
        import base64

        payload = base64.b64decode(rec["payload_b64"])
        assert rec["crc32"] == "%08x" % zlib.crc32(payload) and rec["len"] == len(payload)
    assert (a / "raw.mirror.log").stat().st_size == sum(json.loads(x)["len"] for x in lines[:-1])


# ------------------------------------------------------------------ 拋棄式 daemon（替身）

def test_daemonproc_starts_stub_waits_ready_and_leaves_no_process(tmp_path, spy_sandboxes):
    root = Path(__import__("tempfile").mkdtemp(prefix="sw.rigtest."))
    try:
        env = isolation.make_sandbox(root)
        boards = rig.Boards(2)
        try:
            rig.write_profile(root, [boards.path(0), boards.path(1)])
            d = rig.DaemonProc(_make_bin(tmp_path), root, env, 2)
            d.start()
            assert d.t_connect > d.t_spawn > 0
            assert d.wait_ready() > 0
            assert d.rpc("wal.current_seq")["seq"] == 1
            pid = d.pid
            d.stop()
            assert _gone(pid)
        finally:
            boards.close()
    finally:
        import shutil

        shutil.rmtree(root, ignore_errors=True)


def test_daemonproc_refuses_paths_outside_the_sandbox(tmp_path):
    root = Path(__import__("tempfile").mkdtemp(prefix="sw.rigtest."))
    try:
        env = isolation.make_sandbox(root)
        env["SERIALWRAP_WAL_DIR"] = str(tmp_path / "elsewhere")
        d = rig.DaemonProc(_make_bin(tmp_path), root, env, 0)
        with pytest.raises(RuntimeError):
            d.start()
        assert d.p is None  # 沒有任何行程被啟動
    finally:
        import shutil

        shutil.rmtree(root, ignore_errors=True)


# ------------------------------------------------------------------ WorkerRunner（替身 daemon）

def test_runner_runs_a_scenario_with_stub_daemon_and_cleans_up(tmp_path, spy_sandboxes, bench_root):
    b = _make_bin(tmp_path)
    run = runner.WorkerRunner(b, b, _params(), bench_root)
    res = run("base", "host", "startup_s1", 0, False)
    assert res.errors == []
    assert res.values[STARTUP_ID] > 0
    assert res.procs and res.procs > 0 and res.load
    assert run.leftovers == []
    assert spy_sandboxes and all(not os.path.exists(p) for p in spy_sandboxes)


def test_startup_flushes_sandbox_writes_before_every_timed_spawn(tmp_path, monkeypatch, bench_root):
    """每輪剛建沙箱、刪上一輪的寫回，不得算進 daemon 第一個 fsync（實例鎖）的時間；兩側都要做。

    量測端在計時前建立的檔案（含 `daemon.err`）都要在落盤之前就存在，否則它的目錄更新仍由 daemon 代為等待。
    """
    events: list[str] = []

    def spy(owner, name, label):
        real = getattr(owner, name)
        monkeypatch.setattr(owner, name, lambda *a, **kw: (events.append(label), real(*a, **kw))[1])

    spy(rig, "write_profile", "profile")
    spy(rig.subprocess, "Popen", "spawn")
    flushed: list[set[str]] = []

    def sync():
        events.append("sync")
        rep = bench_root / f"rep{len(flushed)}"
        flushed.append({str(p.relative_to(rep)) for p in rep.rglob("*")})

    monkeypatch.setattr(os, "sync", sync)
    popen = rig.subprocess.Popen  # 已包過 spy

    def spawn(argv, **kw):
        rep = Path(kw["cwd"])
        assert {str(p.relative_to(rep)) for p in rep.rglob("*")} == flushed[-1], "落盤之後量測端又建立了檔案"
        return popen(argv, **kw)

    monkeypatch.setattr(rig.subprocess, "Popen", spawn)
    ctx = scenarios.Ctx(scenario="startup_s1", side="base", bin_dir=_make_bin(tmp_path), root=bench_root,
                        env=isolation.make_sandbox(bench_root), params=dict(_params(), startup_reps=3))
    try:
        assert scenarios.startup(ctx)[STARTUP_ID] > 0
    finally:
        assert ctx.cleanup.run() == []
    assert events == ["profile", "sync", "spawn"] * 3
    assert len(flushed) == 3 and all("daemon.err" in files for files in flushed)


def test_runner_reports_unknown_scenario_as_error_not_exception(tmp_path, spy_sandboxes, bench_root):
    b = _make_bin(tmp_path)
    res = runner.WorkerRunner(b, b, _params(), bench_root)("base", "host", "no_such_scenario", 0, False)
    assert res.errors and "no_such_scenario" in "".join(res.errors)
    assert res.values == {}
    assert all(not os.path.exists(p) for p in spy_sandboxes)


def test_runner_in_empty_pid_namespace_when_available(tmp_path, spy_sandboxes, bench_root):
    if not runner.pidns_available():
        pytest.skip("此環境無法建立 user＋pid namespace")
    b = _make_bin(tmp_path)
    res = runner.WorkerRunner(b, b, _params(), bench_root)("cand", "pidns", "startup_s1", 0, False)
    assert res.errors == []
    assert res.values[STARTUP_ID] > 0
    # 空 PID namespace 內的行程數遠小於主機（只有 worker、daemon 替身與少數工具）
    assert res.procs is not None and res.procs < 60


def test_runner_without_namespace_support_gives_error_not_unisolated_fallback(tmp_path, monkeypatch, spy_sandboxes,
                                                                             bench_root):
    monkeypatch.setattr(runner, "pidns_available", lambda: False)
    b = _make_bin(tmp_path)
    res = runner.WorkerRunner(b, b, _params(), bench_root)("base", "pidns", "startup_s1", 0, False)
    assert res.values == {} and res.errors and "namespace" in "".join(res.errors)
    assert all(not os.path.exists(p) for p in spy_sandboxes)  # 沒做任何事，沙箱也清掉了


def test_runner_mgmt_scenario_never_runs_outside_a_namespace(tmp_path, monkeypatch, bench_root):
    monkeypatch.setattr(runner, "pidns_available", lambda: False)
    b = _make_bin(tmp_path)
    res = runner.WorkerRunner(b, b, _params(), bench_root)("base", "host", "mgmt_main", 0, False)
    assert res.values == {} and res.errors


def test_runner_detects_and_kills_leaked_process_then_flags_the_run(tmp_path, spy_sandboxes, bench_root):
    b = _make_bin(tmp_path, "leak")
    run = runner.WorkerRunner(b, b, _params(), bench_root)
    res = run("base", "host", "startup_s1", 0, False)
    assert run.leftovers, "殘留的子行程必須被偵測到"
    assert any("殘留行程" in e for e in res.errors)
    assert all(_gone(pid) for pid in run.leftovers), "偵測到的殘留行程必須被終止"
    assert all(not os.path.exists(p) for p in spy_sandboxes)


def test_runner_timeout_with_hard_killed_worker_still_sweeps_its_daemon(tmp_path, monkeypatch, spy_sandboxes, bench_root):
    """worker 被 SIGKILL（例如 OOM）時不會有機會自己收 daemon；殘留掃描必須補上。"""
    monkeypatch.setattr(runner, "scenario_timeout", lambda scenario, params: 4.0)
    monkeypatch.setattr(runner.rig, "kill_group", lambda pid: os.killpg(pid, signal.SIGKILL))
    b = _make_bin(tmp_path, "hang")
    run = runner.WorkerRunner(b, b, _params(), bench_root)
    t0 = time.monotonic()
    res = run("base", "host", "startup_s1", 0, False)
    assert time.monotonic() - t0 < 40
    assert any("逾時" in e for e in res.errors)
    assert res.values == {}
    # worker 被終止後，自成 session 的替身 daemon 仍活著，必須被殘留掃描找到並終止（不得是空集合）
    assert run.leftovers and any("殘留行程" in e for e in res.errors)
    assert all(_gone(pid) for pid in run.leftovers)
    assert all(not os.path.exists(p) for p in spy_sandboxes)


def test_scenario_timeouts_scale_with_the_requested_work():
    p = dict(cli.PARAMS_FULL)
    short = runner.scenario_timeout("idle_s1", p)
    long_p = dict(p, idle_duration=cli.LONG_IDLE_S)
    assert runner.scenario_timeout("idle_s1", long_p) > short + 1000
    assert runner.scenario_timeout("startup_s1", p) > 0


def test_every_registered_scenario_has_a_timeout_and_a_known_metric():
    from scripts.rust.bench_v053 import judge, scenarios

    specs = judge.load_specs()
    used = {s.scenario for s in specs.values() if s.subcommand != "size"}
    assert used <= set(scenarios.SCENARIOS), used - set(scenarios.SCENARIOS)
    for name in scenarios.SCENARIOS:
        assert runner.scenario_timeout(name, dict(cli.PARAMS_FULL)) > 0


# ------------------------------------------------------------------ 主程序被終止時不得留下行程或沙箱

def _procs_mentioning(token: str) -> list[tuple[int, str]]:
    hits = []
    for n in os.listdir("/proc"):
        if not n.isdigit() or int(n) == os.getpid():
            continue
        try:
            cmd = Path(f"/proc/{n}/cmdline").read_bytes().replace(b"\0", b" ").decode("utf-8", "replace")
        except OSError:
            continue
        if token in cmd:
            hits.append((int(n), cmd))
    return hits


@pytest.mark.parametrize("sig", [signal.SIGTERM, signal.SIGINT])
def test_terminating_the_driver_kills_worker_daemon_and_removes_sandbox(tmp_path, sig):
    b = _make_bin(tmp_path, "hang")
    sha = {n: hashlib.sha256((b / n).read_bytes()).hexdigest() for n in ("serialwrapd", "serialwrap")}
    argv = [sys.executable, "-m", "scripts.rust.bench_v053", "startup", "--base-bin", str(b), "--cand-bin", str(b),
            "--base-sha256", f"serialwrapd={sha['serialwrapd']}", "--base-sha256", f"serialwrap={sha['serialwrap']}",
            "--quick", "--pidns", "host", "--rounds", "3", "--load-limit", "99", "--out", str(tmp_path / "out")]
    drv = subprocess.Popen(argv, cwd=ROOT, stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
                           start_new_session=True)
    try:
        roots: list[str] = []
        end = time.monotonic() + 40
        while time.monotonic() < end and not (roots and _procs_mentioning(f"{b}/serialwrapd")):
            roots = [c.split("--root ")[1].split(" ")[0] for _pid, c in _procs_mentioning("_worker --scenario") if str(b) in c]
            time.sleep(0.1)
        assert roots, "worker 沒有啟動"
        assert _procs_mentioning(f"{b}/serialwrapd"), "替身 daemon 沒有啟動"
        drv.send_signal(sig)
        drv.wait(30)
        assert drv.returncode != 0
        end = time.monotonic() + 10
        while time.monotonic() < end and _procs_mentioning(str(b)):
            time.sleep(0.1)
        assert _procs_mentioning(str(b)) == [], "主程序被終止後仍有 worker 或 daemon 殘留"
        assert all(not os.path.exists(r) for r in roots), "沙箱目錄沒有清掉"
        assert not list((tmp_path / "out").glob("*.json")), "被中斷的量測不得留下看似完整的報告"
    finally:
        if drv.poll() is None:
            os.killpg(drv.pid, signal.SIGKILL)
        for pid, _cmd in _procs_mentioning(str(b)):  # 測試失敗時也不留行程
            try:
                os.kill(pid, signal.SIGKILL)
            except OSError:
                pass


def test_runner_timeout_with_graceful_worker_lets_it_stop_its_own_daemon(tmp_path, monkeypatch, spy_sandboxes, bench_root):
    """一般逾時走 SIGTERM：worker 先收自己的 daemon；不論誰收，結束後都不得有任何殘留。"""
    monkeypatch.setattr(runner, "scenario_timeout", lambda scenario, params: 4.0)
    b = _make_bin(tmp_path, "hang")
    run = runner.WorkerRunner(b, b, _params(), bench_root)
    res = run("base", "host", "startup_s1", 0, False)
    assert any("逾時" in e for e in res.errors) and res.values == {}
    end = time.monotonic() + 10
    while time.monotonic() < end and _procs_mentioning(str(b)):
        time.sleep(0.1)
    assert _procs_mentioning(str(b)) == []
    assert all(not os.path.exists(p) for p in spy_sandboxes)


def test_runner_flushes_dirty_pages_before_each_worker(tmp_path, monkeypatch, bench_root):
    """前一次 worker 的寫回（WAL 樣板複製、刪沙箱）不得拖累下一次的量測：兩側每次開跑前都先 sync。"""
    calls = []
    monkeypatch.setattr(runner.os, "sync", lambda: calls.append(time.monotonic()))
    b = _make_bin(tmp_path)
    run = runner.WorkerRunner(b, b, _params(), bench_root)
    for side in ("base", "cand"):
        assert run(side, "host", "startup_s1", 0, False).errors == []
    assert len(calls) >= 2


# ------------------------------------------------------------------ 第 2 輪審查回歸：CPU 計數與相對路徑
#
# V053-548420e-3：窗內結束的執行緒，其 CPU 不得被漏算（漏算會讓候選看起來更省，造成虛假的達標）。

def _snap(t_ns, threads, ticks, proc_ns):
    return {"t": t_ns, "th": {tid: {"run_ns": ns, "vol": 0} for tid, ns in threads.items()}, "ticks": ticks,
            "proc_ns": proc_ns}


def test_delta_counts_cpu_of_threads_that_exited_inside_the_window():
    # 審查者的反例：1500 秒窗內有執行緒退出；存活執行緒累計 350 ms，行程（含已結束執行緒）400 ms。
    a = _snap(0, {1: 0, 2: 0}, 0, 0)
    b = _snap(1_500_000_000_000, {1: 350_000_000}, 40, 400_000_000)
    d = rig.delta(a, b)
    assert d["cpu_ms"] == pytest.approx(400.0)  # 不得是 350（舊的容差式選擇會漏掉這 50 ms）
    assert d["cpu_ms"] * 60.0 / d["secs"] == pytest.approx(16.0)  # 不是 14 ms／60 秒


def test_delta_uses_the_process_counter_even_when_no_thread_visibly_exited():
    # 窗內「新建又結束」的執行緒兩次快照都看不到：只有行程層級計數涵蓋它
    a = _snap(0, {1: 0}, 0, 0)
    b = _snap(60_000_000_000, {1: 5_000_000}, 30, 305_000_000)
    assert rig.delta(a, b)["cpu_ms"] == pytest.approx(305.0)  # 存活執行緒只看到 5 ms


def test_delta_without_a_reliable_process_counter_refuses_instead_of_guessing():
    a = _snap(0, {1: 0}, 0, None)
    b = _snap(60_000_000_000, {1: 5_000_000}, 1, None)
    with pytest.raises(rig.CpuAccountingError):
        rig.delta(a, b)
    with pytest.raises(rig.CpuAccountingError):  # 只有一側有也不行
        rig.delta(_snap(0, {1: 0}, 0, 0), b)


def test_delta_rejects_a_process_counter_that_disagrees_with_the_tick_accounting():
    # 兩者是同一個量的兩種讀法；差太多代表其中之一不可信，不挑對候選有利的那個
    with pytest.raises(rig.CpuAccountingError):
        rig.delta(_snap(0, {1: 0}, 0, 0), _snap(60_000_000_000, {1: 0}, 4, 305_000_000))
    with pytest.raises(rig.CpuAccountingError):
        rig.delta(_snap(0, {1: 0}, 0, 0), _snap(60_000_000_000, {1: 0}, 40, 5_000_000))


def test_wake_rate_is_withheld_when_threads_exited_because_their_switches_are_lost():
    th = {1: {"run_ns": 0, "vol": 0}, 2: {"run_ns": 0, "vol": 100}}
    a = {"t": 0, "th": th, "ticks": 0, "proc_ns": 0}
    stayed = {"t": 10_000_000_000, "th": {1: {"run_ns": 0, "vol": 20}, 2: {"run_ns": 0, "vol": 130}}, "ticks": 0,
              "proc_ns": 0}
    assert rig.wake_rate(rig.delta(a, stayed)) == pytest.approx(5.0)  # (20＋30)／10 s
    gone = {"t": 10_000_000_000, "th": {1: {"run_ns": 0, "vol": 20}}, "ticks": 0, "proc_ns": 0}
    d = rig.delta(a, gone)
    assert d["vol_complete"] == 0.0 and d["threads_gone"] == 1.0
    assert rig.wake_rate(d) is None  # 20／10 s＝2 只是下限（執行緒 2 的切換已丟失），不得當成喚醒數


@pytest.mark.parametrize("gone", [False, True])
def test_idle_conn4_records_raw_counters_without_weakening_missing_thread_guard(monkeypatch, gone):
    from types import SimpleNamespace
    from scripts.rust.bench_v053 import scenarios

    a = {"t": 0, "th": {1: {"run_ns": 0, "vol": 5}, 2: {"run_ns": 0, "vol": 10}},
         "ticks": 0, "proc_ns": 0}
    b = {"t": 10_000_000_000, "th": {1: {"run_ns": 0, "vol": 25}}, "ticks": 0, "proc_ns": 0}
    if not gone:
        b["th"][2] = {"run_ns": 0, "vol": 40}
    snaps = iter([a, b])
    calls = []

    class Conn:
        def __init__(self, sock):
            assert sock == "/fake/sw.sock"

        def call(self, method):
            calls.append(method)
            return {"ok": True, "pong": True}

        def close(self):
            pass

    # 取樣結束後的成果核對也要經過替身，兩個查詢都必須發生。
    checked = []

    def final_rpc(method):
        checked.append(method)
        return {"health.status": {"ok": True, "pid": 123, "running": True, "sessions": 1},
                "session.list": {"ok": True, "sessions": [{"com": "COM0", "state": "READY"}]}}[method]

    monkeypatch.setattr(scenarios.time, "sleep", lambda _: None)
    monkeypatch.setattr(rig, "RpcConn", Conn)
    monkeypatch.setattr(rig, "snap", lambda _: next(snaps))
    monkeypatch.setattr(rig, "status_kb", lambda *_: 0)
    ctx = SimpleNamespace(scenario="idle_conn4", boards=lambda _: None,
                          daemon=lambda *_: SimpleNamespace(pid=123, sock="/fake/sw.sock", rpc=final_rpc),
                          params={"idle_warmup": 15, "idle_duration": 60}, note_procs=lambda: None,
                          cleanup=rig.Cleanup(), extras={})
    scenarios.idle(ctx)
    raw = ctx.extras["idle_sample"]
    assert raw["start"] == a and raw["end"] == b
    assert raw["delta"] == rig.delta(a, b)
    assert raw["wake_per_s"] == (None if gone else 5.0)
    assert calls == ["health.ping"] * 4
    assert checked == ["health.status", "session.list"]


def test_delta_rejects_a_counter_that_went_backwards():
    with pytest.raises(rig.CpuAccountingError):
        rig.delta(_snap(0, {1: 0}, 0, 500_000_000), _snap(1_000_000_000, {1: 0}, 0, 100_000_000))


_BURNER = (
    "import sys, threading, time\n"
    "def burn(n):\n"
    "    end = time.thread_time() + n\n"
    "    while time.thread_time() < end:\n"
    "        pass\n"
    "print('ready', flush=True)\n"
    "sys.stdin.readline()\n"
    "t = threading.Thread(target=burn, args=(0.4,))\n"
    "t.start(); t.join()\n"
    "print('done', flush=True)\n"
    "sys.stdin.readline()\n")


def test_snap_and_delta_count_a_thread_that_started_and_exited_inside_the_window():
    p = subprocess.Popen([sys.executable, "-c", _BURNER], stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True)
    try:
        assert p.stdout.readline().strip() == "ready"
        a = rig.snap(p.pid)
        p.stdin.write("go\n")
        p.stdin.flush()
        assert p.stdout.readline().strip() == "done"
        b = rig.snap(p.pid)
        d = rig.delta(a, b)
        assert d["cpu_ms"] >= 350.0, d  # 該執行緒已結束、兩次快照都看不到，仍要被算進去
        assert d["cpu_ms"] < 5000.0
    finally:
        p.kill()
        p.wait()


def test_snap_records_the_process_counter_for_a_live_process():
    s = rig.snap(os.getpid())
    assert isinstance(s["proc_ns"], int) and s["proc_ns"] > 0


# V053-548420e-6：相對路徑的執行檔目錄在 worker 改變工作目錄後會失效

def test_runner_makes_relative_bin_dirs_absolute(tmp_path, monkeypatch, bench_root):
    b = _make_bin(tmp_path)
    monkeypatch.chdir(tmp_path)
    run = runner.WorkerRunner("bin", "./bin/../bin", _params(), bench_root)
    assert run.bins["base"] == b and run.bins["cand"] == b
    assert all(os.path.isabs(e) for e in run.exes)


def test_runner_relative_and_absolute_bin_dirs_give_the_same_result(tmp_path, monkeypatch, spy_sandboxes, bench_root):
    b = _make_bin(tmp_path)
    monkeypatch.chdir(tmp_path)
    rel = runner.WorkerRunner("bin", "bin", _params(), bench_root)("base", "host", "startup_s1", 0, False)
    ab = runner.WorkerRunner(b, b, _params(), bench_root)("base", "host", "startup_s1", 0, False)
    assert rel.errors == [] and ab.errors == []
    assert rel.values[STARTUP_ID] > 0 and ab.values[STARTUP_ID] > 0


def test_cli_hands_absolute_bin_dirs_to_the_worker_runner(tmp_path, monkeypatch):
    b = _make_bin(tmp_path)
    monkeypatch.chdir(tmp_path)
    seen = {}

    class Spy:
        leftovers: list = []

        def __init__(self, base_bin, cand_bin, params, bench_root, keep=False):
            seen.update(base=base_bin, cand=cand_bin)

        def __call__(self, side, variant, scenario, round_idx, warmup):
            return schedule.RunResult(errors=["spy"])

    monkeypatch.setattr(runner, "WorkerRunner", Spy)
    hexes = {n: hashlib.sha256((b / n).read_bytes()).hexdigest() for n in ("serialwrapd", "serialwrap")}
    argv = ["startup", "--base-bin", "bin", "--cand-bin", "./bin", "--quick", "--only", "startup_s1", "--pidns", "host",
            "--out", str(tmp_path / "out"), "--stem", "t", "--rounds", "4",
            *[a for n, h in hexes.items() for a in ("--base-sha256", f"{n}={h}")]]
    assert cli.main(argv, cli.Deps(load_fn=lambda: 1.0), out=lambda m: None) == 0
    assert seen["base"] == str(b) and seen["cand"] == str(b)  # 相對路徑在交給 worker 前已解析成絕對路徑


# ------------------------------------------------------------------ 殘留行程掃描（只讀假的 /proc 目錄樹）

def test_find_leftovers_matches_only_this_sandbox(tmp_path):
    proc = tmp_path / "proc"
    exe = tmp_path / "serialwrapd"
    exe.write_bytes(b"")
    root = "/tmp/sw.abc123"

    def mk(pid, cmd, environ=b"", exe_target=None):
        d = proc / str(pid)
        d.mkdir(parents=True)
        (d / "cmdline").write_bytes(cmd)
        (d / "environ").write_bytes(environ)
        if exe_target:
            os.symlink(exe_target, d / "exe")

    mk(10, f"python3\0-m\0worker\0--root\0{root}/w1\0".encode())
    mk(11, b"serialwrapd\0--socket\0x\0", environ=f"HOME={root}/h\0".encode(), exe_target=str(exe))
    mk(12, b"serialwrapd\0--socket\0x\0", environ=b"HOME=/srv/other\0", exe_target=str(exe))  # 別人的 daemon
    mk(13, b"bash\0")
    hits = isolation.find_leftovers(root, [str(exe)], proc_root=str(proc))
    assert sorted(hits) == [10, 11]
    assert isolation.find_leftovers("/tmp/sw.zzz", [str(exe)], proc_root=str(proc)) == []
