"""issue 322 U7：Windows 與 WSL 的交接步驟需雙語呈現。"""
from pathlib import Path

import pytest

pytestmark = [pytest.mark.core_portable, pytest.mark.memory_only]


def test_u7_usb_exclusion_and_handoff_are_documented_in_both_languages():
    text = (Path(__file__).resolve().parents[1] / "docs/usage.md").read_text(encoding="utf-8")
    assert_handoff(text)


def assert_handoff(text):
    for heading in [
        "### Sharing USB adapters between Windows and WSL",
        "### Windows 與 WSL 共用 USB adapter",
    ]:
        start = text.index(heading)
        end = text.index("\n### ", start + 4)
        section = text[start:end]
        assert "windows.exclude_usb" in section
        for before, after in [
            ("serialwrap device release", "usbipd attach --wsl --busid"),
            ("usbipd detach --busid", "serialwrap device attach"),
        ]:
            assert before in section and after in section
            assert section.index(before) < section.index(after)


@pytest.mark.parametrize("heading", [
    "### Sharing USB adapters between Windows and WSL",
    "### Windows 與 WSL 共用 USB adapter",
])
@pytest.mark.parametrize("command", ["serialwrap device release", "serialwrap device attach"])
def test_u7_judge_rejects_missing_handoff_command(heading, command):
    """U7：任一語言遺失 release／attach，都必須轉紅。"""
    text = (Path(__file__).resolve().parents[1] / "docs/usage.md").read_text(encoding="utf-8")
    start = text.index(heading)
    end = text.index("\n### ", start + 4)
    broken = text[:start] + text[start:end].replace(command, "遺失命令") + text[end:]
    with pytest.raises(AssertionError):
        assert_handoff(broken)


@pytest.mark.parametrize("heading", [
    "### Sharing USB adapters between Windows and WSL",
    "### Windows 與 WSL 共用 USB adapter",
])
@pytest.mark.parametrize("before,after", [
    ("serialwrap device release", "usbipd attach --wsl --busid"),
    ("usbipd detach --busid", "serialwrap device attach"),
])
def test_u7_judge_rejects_reversed_handoff_order(heading, before, after):
    """U7：兩個交接方向都必須先釋放原持有者。"""
    text = (Path(__file__).resolve().parents[1] / "docs/usage.md").read_text(encoding="utf-8")
    start = text.index(heading)
    end = text.index("\n### ", start + 4)
    section = text[start:end].replace(before, "__BEFORE__").replace(after, before).replace("__BEFORE__", after)
    with pytest.raises(AssertionError):
        assert_handoff(text[:start] + section + text[end:])



def test_u8_spec_requires_presence_refresh_instead_of_pending_ruling():
    text = (Path(__file__).resolve().parents[1] / "docs/serialwrap-spec.md").read_text(encoding="utf-8")
    section = text[text.index("## Windows USB 排除與 WSL 交接"): ]
    assert "待裁決的規格缺口：同號 COM" not in section
    assert "每次掃描" in section and "PnP" in section and "U8" in section
