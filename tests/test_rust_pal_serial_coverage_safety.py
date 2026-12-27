"""Windows 補測的靜態生命週期防線；不代替原生 Win32 執行結果。"""

from pathlib import Path
import re

import pytest

pytestmark = [pytest.mark.core_portable, pytest.mark.memory_only]

SOURCE = (
    Path(__file__).resolve().parents[1]
    / "crates/sw-pal/src/serial/windows_coverage_tests.rs"
)


def _body(name: str) -> str:
    """限取指定測試，不讓別支測試的安全措施掩蓋缺漏。"""
    source = SOURCE.read_text(encoding="utf-8")
    body = source.split(f"fn {name}() {{", 1)[1].split("\n#[test]", 1)[0]
    return re.sub(r"//[^\n]*", "", body)


def test_pending_reader_is_heap_owned_before_submission_until_drop():
    body = _body("named_pipe_read_pending_timeout_wake_and_drop_cancel_are_collected")
    before_submit, after_submit = body.split("ReadFile(", 1)
    declaration = re.findall(r"let mut reader = ([^;]+);", before_submit)[-1]
    assert declaration == "Box::new(pipe_reader(server))", "在途 OVERLAPPED 必須固定配置位置"
    assert "&mut reader.overlapped" in after_submit
    assert "drop(reader);" in after_submit
    assert "drop(*reader)" not in after_submit, "不可搬移 Box 內含的在途 OVERLAPPED"
    assert "assert_eq!(pending.load(Ordering::SeqCst), 0);" in after_submit


def test_closed_pipe_handle_is_never_reused_for_invalid_io_assertion():
    body = _body("pipe_handle_split_close_and_invalid_io_report_results")
    after_close = body.split("close.close(rx, tx)", 1)[1]
    assert not re.search(r"\bport\.in_waiting\(", after_close), "已關閉值可能指向其他物件"
    invalid = _body("null_handle_in_waiting_reports_invalid_handle")
    assert "WinPort::new(std::ptr::null_mut())" in invalid
    assert re.search(r"assert_eq!\([^;]*in_waiting\(\)[^;]*Some\(6\)", invalid)


@pytest.mark.parametrize("side", ["read", "write"])
def test_split_waker_has_independent_result_assertions_for_both_ends(side):
    body = _body("pipe_handle_split_close_and_invalid_io_report_results")
    before_split, after_split = body.split("handle.split()", 1)
    assert f"Arc::clone(&handle.{side}_wake)" in before_split
    before_wake, after_wake = after_split.split("waker.wake();", 1)
    assert f"assert!(!{side}_wake.consume_if_signaled().unwrap());" in before_wake
    assert f"assert!({side}_wake.consume_if_signaled().unwrap());" in after_wake
