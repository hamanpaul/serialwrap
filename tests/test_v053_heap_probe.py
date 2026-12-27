"""量測探針必須保留跨執行緒重用位址的存活配置。"""
from pathlib import Path
import subprocess
import sys

import pytest

from wait_limits import EVENT_WAIT_S, GATE_HOLD_S, join_or_fail

pytestmark = [pytest.mark.posix_only, pytest.mark.process_rpc]


def test_realloc_address_reuse_is_atomic(tmp_path):
    if sys.platform != "linux":
        pytest.skip("探針只用於 Linux glibc 來源取樣")
    source = Path(__file__).resolve().parents[1] / "scripts/rust/memory_probe"
    # 測試以假配置器代替 glibc，關閉 preload constructor，避免測試程式配置被攔截。
    probe = (source / "heap_probe.c").read_text().replace("__attribute__((constructor))", "")
    (tmp_path / "probe_under_test.c").write_text(probe)
    exe = tmp_path / "reuse-test"
    subprocess.run(["cc", "-O0", "-g", "-pthread", "-I", str(tmp_path),
                    str(source / "reuse_test.c"), "-o", str(exe)], check=True, capture_output=True)
    try:
        result = subprocess.run([str(exe)], capture_output=True, text=True, timeout=15)
    except subprocess.TimeoutExpired as exc:
        pytest.fail(f"固定時序案例逾時：{exc.stdout!r} {exc.stderr!r}")
    assert result.returncode == 0, result.stdout + result.stderr


def test_dump_publishes_only_after_close(tmp_path):
    import os
    import select
    import time
    source = Path(__file__).resolve().parents[1] / "scripts/rust/memory_probe"
    probe = (source / "heap_probe.c").read_text().replace("__attribute__((constructor))", "")
    (tmp_path / "probe_under_test.c").write_text(probe)
    exe = tmp_path / "dump-test"
    subprocess.run(["cc", "-O0", "-pthread", "-I", str(tmp_path),
                    str(source / "dump_test.c"), "-o", str(exe)], check=True, capture_output=True)
    path = tmp_path / "this-sample.heap"
    proc = subprocess.Popen([str(exe)], env={**os.environ, "SW_HEAP_DUMP": str(path)},
                            stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.PIPE)
    try:
        assert select.select([proc.stdout], [], [], 5)[0], "dump 未到屏障"
        assert proc.stdout.readline() == b"paused\n"
        assert not path.exists(), "半份 dump 不得用最終檔名發布"
        proc.stdin.write(b"x"); proc.stdin.flush()
        deadline = time.monotonic() + 5
        while not path.exists() and time.monotonic() < deadline:
            time.sleep(0.01)
        assert path.exists(), "關檔後必須發布成品"
        assert path.read_text().startswith("mallinfo ")
    finally:
        proc.terminate()
        proc.communicate(timeout=5)


def test_sampler_times_out_on_partial_dump(tmp_path):
    from scripts.rust.memory_probe.profile import wait_dump
    final = tmp_path / "unique.heap"
    (tmp_path / "unique.heap.tmp.partial").write_text("mallinfo missed=0\n")
    with pytest.raises(TimeoutError, match="未完整發布"):
        wait_dump(final, timeout=0)
    final.write_text("mallinfo missed=0\n")
    wait_dump(final, timeout=0)


def _fake_sampler(monkeypatch, tmp_path):
    """執行正式 main，只有 daemon、板與來源資料由替身提供。"""
    import os
    from scripts.rust.memory_probe import profile
    stopped = []
    closed = []
    signaled = []

    class Boards:
        def __init__(self, n):
            pass

        def path(self, i):
            return "fake"

        def close(self):
            closed.append(True)

    class Daemon:
        pid = os.getpid()

        def __init__(self, binary, root, env, n):
            self.dump = env.get("SW_HEAP_DUMP")
            self.n = n

        def start(self):
            pass

        def wait_ready(self):
            pass

        def stop(self):
            final = tmp_path / f"out/profile-{self.n}-True.heap"
            stopped.append((self.dump, final.is_file()))

    out = tmp_path / "out"
    out.mkdir()
    for key, value in {"EVIDENCE": out, "TMPDIR": tmp_path, "SW_HEAP_PROBE": "fake",
                       "PROFILE_BIN": "fake"}.items():
        monkeypatch.setenv(key, str(value))
    monkeypatch.setattr(profile.rig, "Boards", Boards)
    monkeypatch.setattr(profile.rig, "DaemonProc", Daemon)
    monkeypatch.setattr(profile.rig, "write_profile", lambda *a: None)
    monkeypatch.setattr(profile.rig, "rollup", lambda pid: {})
    monkeypatch.setattr(profile.isolation, "make_sandbox", lambda root: {})
    real_sleep = profile.time.sleep
    monkeypatch.setattr(profile.time, "sleep", lambda n: real_sleep(n) if n < 1 else None)
    monkeypatch.setattr(profile.os, "kill", lambda pid, sig: signaled.append(True))
    return profile, stopped, closed, signaled


def test_sampler_main_waits_for_publication_before_stopping(monkeypatch, tmp_path):
    import threading
    from pathlib import Path
    profile, stopped, closed, signaled = _fake_sampler(monkeypatch, tmp_path)
    entered = threading.Event()
    release = threading.Event()
    real_wait = profile.wait_dump

    paths = []

    def wait(path):
        paths.append(path)
        if len(paths) == 1:
            entered.set()
            assert release.wait(GATE_HOLD_S), "測試未放行成品發布"
        else:
            path.write_text("complete")
        real_wait(path, timeout=EVENT_WAIT_S)

    monkeypatch.setattr(profile, "wait_dump", wait)
    errors = []

    def run():
        try:
            profile.main()
        except BaseException as exc:
            errors.append(exc)

    worker = threading.Thread(target=run)
    worker.start()
    try:
        assert entered.wait(EVENT_WAIT_S), "正式取樣流程必須等待成品"
        assert signaled == [True]
        assert stopped == [(None, False)], "插樁 daemon 在成品發布前不可停止"
        # 替身的 kill 已返回；成品只能由測試在屏障後發布。
        dump = next(iter((tmp_path / "out").glob("*.heap")), None)
        assert dump is None
        paths[0].write_text("complete")
    finally:
        release.set()
        join_or_fail(worker)
    assert not errors, errors
    assert len(stopped) == len(closed) == 8
    assert all(published for dump, published in stopped if dump)



def test_sampler_main_missing_dump_fails_and_reaps_daemon(monkeypatch, tmp_path):
    profile, stopped, closed, signaled = _fake_sampler(monkeypatch, tmp_path)
    real_wait = profile.wait_dump
    monkeypatch.setattr(profile, "wait_dump", lambda path: real_wait(path, timeout=0))
    with pytest.raises(TimeoutError, match="未完整發布"):
        profile.main()
    assert signaled == [True]
    assert len(stopped) == len(closed) == 2
    assert stopped[1][0] is not None
    assert stopped[1][1] is False
