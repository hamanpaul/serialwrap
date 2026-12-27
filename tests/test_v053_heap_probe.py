"""量測探針必須保留跨執行緒重用位址的存活配置。"""
from pathlib import Path
import subprocess
import sys

import pytest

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
