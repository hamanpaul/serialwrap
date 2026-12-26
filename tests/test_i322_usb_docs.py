"""issue 322 U7：Windows 與 WSL 的交接步驟需雙語呈現。"""
from pathlib import Path

import pytest

pytestmark = [pytest.mark.core_portable, pytest.mark.memory_only]


def test_u7_usb_exclusion_and_handoff_are_documented_in_both_languages():
    text = (Path(__file__).resolve().parents[1] / "README.md").read_text()
    assert_handoff(text)


def assert_handoff(text):
    assert text.count("windows.exclude_usb") >= 2
    assert text.count("usbipd attach --wsl --busid") >= 2
    assert text.count("usbipd detach --busid") >= 2


@pytest.mark.parametrize("heading", [
    "### Sharing USB adapters between Windows and WSL",
    "### Windows 與 WSL 共用 USB adapter",
])
@pytest.mark.parametrize("command", ["serialwrap device release", "serialwrap device attach"])
def test_u7_judge_rejects_missing_handoff_command(heading, command):
    """U7：任一語言遺失 release／attach，都必須轉紅。"""
    text = (Path(__file__).resolve().parents[1] / "README.md").read_text()
    start = text.index(heading)
    end = text.index("\n### ", start + 4)
    broken = text[:start] + text[start:end].replace(command, "遺失命令") + text[end:]
    with pytest.raises(AssertionError):
        assert_handoff(broken)
