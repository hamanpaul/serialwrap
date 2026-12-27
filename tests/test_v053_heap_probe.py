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
