"""C6 計數器：以自建子程序驗證分段與失敗傳遞，不連 daemon。"""
import json
import platform
from pathlib import Path
import subprocess
import sys

import pytest

pytestmark = [pytest.mark.posix_only, pytest.mark.process_rpc,
              pytest.mark.skipif(sys.platform != "linux" or platform.machine() != "x86_64",
                                 reason="ptrace 計數器只支援 Linux x86_64")]
TRACER = Path(__file__).resolve().parents[1] / "scripts/rust/c6_trace_syscalls.py"


@pytest.mark.parametrize("child_rc", [0, 7])
def test_c6_trace_marks_and_preserves_child_failure(child_rc):
    # 每段只做一次明確 syscall；工具不得把子程序 FAIL 轉成成功。
    child = """import os
for _ in range(4):
    os.write(2, b'C6_TRACE_BEGIN\\n')
    os.getpid()
    os.write(2, b'C6_TRACE_END\\n')
os._exit(CHILD_RC)
""".replace("CHILD_RC", str(child_rc))
    result = subprocess.run([sys.executable, str(TRACER), sys.executable, "-c", child],
                            capture_output=True, text=True, timeout=30)
    assert result.returncode == child_rc, result.stderr
    marker = next(line for line in result.stdout.splitlines() if line.startswith("C6_SYSCALLS "))
    assert json.loads(marker.removeprefix("C6_SYSCALLS ")) == [{"getpid": 1}] * 4


def test_c6_trace_preserves_failure_before_first_marker():
    result = subprocess.run([sys.executable, str(TRACER), sys.executable, "-c", "import os; os._exit(7)"],
                            capture_output=True, text=True, timeout=30)
    assert result.returncode == 7, result.stderr
    assert result.stdout.strip() == "C6_SYSCALLS []"
