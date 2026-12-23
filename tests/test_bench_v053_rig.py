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

from scripts.rust.bench_v053 import cli, isolation, rig, runner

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
n = len(re.findall(r"^  - act_no:", open(os.path.join(prof, "p.yaml")).read(), re.M))
if mode == "leak":
    subprocess.Popen([sys.executable, "-c", "import time; time.sleep(600)", sock_path], start_new_session=True,
                     stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
signal.signal(signal.SIGTERM, lambda *_: sys.exit(0))
srv = socket.socket(socket.AF_UNIX)
srv.bind(sock_path)
srv.listen(8)
def reply(m):
    if m == "session.list":
        return {{"ok": True, "sessions": [{{"com": "COM%d" % i, "state": "READY"}} for i in range(n)]}}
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
