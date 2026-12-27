"""子行程測試的靜態收尾防線；不得依賴正在受測的終止功能。"""

from pathlib import Path
import re

import pytest

pytestmark = [pytest.mark.core_portable, pytest.mark.memory_only]


def test_child_guard_terminates_through_retained_handle_before_closing_it():
    source = (
        Path(__file__).resolve().parents[1]
        / "crates/sw-pal/src/process/windows_coverage_tests.rs"
    ).read_text(encoding="utf-8")
    guard = source.split("impl Drop for Child {", 1)[1].split("\n    for ", 1)[0]
    guard = re.sub(r"//[^\n]*", "", guard)
    assert re.search(r"self\.monitors\.first\(\)[\s\S]*?unwrap_or\(self\.info\.hProcess\)", guard)
    probe = guard.index("WaitForSingleObject(process, 0)")
    terminate = guard.index("TerminateProcess(process, 1)")
    wait = guard.index("WaitForSingleObject(process, 120_000)")
    close = guard.index("CloseHandle(handle)")
    assert probe < terminate < wait < close, "副本必須先獨立終止並有界等待，最後才關閉"
    assert "!= WAIT_OBJECT_0" in guard[probe:terminate]
