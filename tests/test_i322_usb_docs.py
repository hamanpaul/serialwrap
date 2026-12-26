"""issue 322 U7：Windows 與 WSL 的交接步驟需雙語呈現。"""
from pathlib import Path

import pytest

pytestmark = [pytest.mark.core_portable, pytest.mark.memory_only]


def test_u7_usb_exclusion_and_handoff_are_documented_in_both_languages():
    text = (Path(__file__).resolve().parents[1] / "README.md").read_text()
    assert text.count("windows.exclude_usb") >= 2
    assert text.count("usbipd attach --wsl --busid") >= 2
    assert text.count("usbipd detach --busid") >= 2
