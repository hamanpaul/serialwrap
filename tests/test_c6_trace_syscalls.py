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


def trace_child(child, *, optimized=False):
    args = [sys.executable] + (["-O"] if optimized else [])
    return subprocess.run(args + [str(TRACER), sys.executable, "-c", child],
                          capture_output=True, text=True, timeout=30)


MARKS = "import os\nfor _ in range(4):\n os.write(2,b'C6_TRACE_BEGIN\\n'); os.write(2,b'C6_TRACE_END\\n')\n"


def test_c6_trace_delivers_child_sigtrap():
    # High 1：signal-delivery stop 必須送回受測程式，不能吞掉失敗。
    result = trace_child(MARKS + "import signal\nsignal.signal(signal.SIGTRAP, lambda *_: os._exit(7))\nos.kill(os.getpid(), signal.SIGTRAP)\n")
    assert result.returncode == 7, result


@pytest.mark.parametrize("child,optimized", [
    ("pass", True),
    (MARKS + "os.write(2,b'C6_TRACE_BEGIN\\n')", False),
    ("import os; os.write(2,b'C6_TRACE_END\\n')", False),
    ("import os; os.write(2,b'C6_TRACE_BEGIN\\n'); os.write(2,b'C6_TRACE_BEGIN\\n')", False),
    (MARKS + "os.write(2,b'C6_TRACE_BEGIN\\n'); os.write(2,b'C6_TRACE_END\\n')", False),
])
def test_c6_trace_rejects_incomplete_or_invalid_marks(child, optimized):
    # High 2：標記驗證在 -O 下同樣有效，少段、多段、巢狀與未配對一律失敗。
    result = trace_child(child, optimized=optimized)
    assert result.returncode != 0, result


def test_c6_trace_counts_worker_threads():
    # Medium 4：只在 worker 執行的 syscall 也必須算進整段。
    result = trace_child("""import os, threading
for _ in range(4):
 os.write(2,b'C6_TRACE_BEGIN\\n')
 t = threading.Thread(target=lambda: [os.getppid() for _ in range(3)])
 t.start(); t.join()
 os.write(2,b'C6_TRACE_END\\n')
""")
    assert result.returncode == 0, result.stderr
    rows = json.loads(result.stdout.split("C6_SYSCALLS ")[1])
    assert [row.get("sys_110", 0) for row in rows] == [3] * 4, rows


def test_c6_trace_rejects_two_begins_in_one_write():
    result = trace_child("import os\nfor _ in range(4):\n os.write(2,b'C6_TRACE_BEGIN\\nC6_TRACE_BEGIN\\n'); os.write(2,b'C6_TRACE_END\\n')\n")
    assert result.returncode != 0, result


def test_c6_trace_retains_partial_lines_and_combined_markers():
    result = trace_child("""import os
for _ in range(4):
 os.write(2,b'C6_TRACE_BE')
 os.write(2,b'GIN\\n')
 os.getpid()
 os.write(2,b'C6_TRACE_END\\n')
""")
    assert result.returncode == 0, result.stderr
    rows = json.loads(result.stdout.split("C6_SYSCALLS ")[1])
    assert [row.get("getpid", 0) for row in rows] == [1] * 4
    result = trace_child("import os\nfor _ in range(4):\n os.write(2,b'C6_TRACE_BEGIN\\nC6_TRACE_END\\n')\n")
    assert result.returncode == 0, result.stderr
