"""OD-50：安裝文件改以 `install.sh`／bundle 為主要方式（README 英文與繁中兩段內容一致）。

- README 的 English 章與 繁體中文 章不再以 `pipx install git+...@v0.3.2` 為安裝方式；兩段都寫明 `install.sh`、`--bundle`、
  `--version`、`SHA256SUMS`、系統需求與「不需要 Python」，並連到 `docs/install.md`；
- `docs/install.md` 寫明從原始碼建包、舊版才需要的 `/usr/bin/python3.12`，以及 pipx 套件保留時的處置；
- 兩段都有升級說明（OD-48：可在 daemon 執行中升級並明確帶入監管模式；先停再升級亦可，但 setup 不代為啟動）；
- CLAUDE.md「實際命令」段與 release 計畫 RELEASE-TODO-02 同步。
"""

from __future__ import annotations

import re
from pathlib import Path

import pytest

pytestmark = [pytest.mark.core_portable, pytest.mark.memory_only]

ROOT = Path(__file__).resolve().parents[1]
README = (ROOT / "README.md").read_text(encoding="utf-8")
INSTALL_GUIDE = (ROOT / "docs" / "install.md").read_text(encoding="utf-8")
LEGACY_PIPX = 'pipx install "git+https://github.com/hamanpaul/serialwrap@v0.3.2"'


def _sections() -> tuple[str, str]:
    en_start = README.index("\n## English\n")
    zh_start = README.index("\n## 繁體中文\n")
    assert en_start < zh_start
    return README[:zh_start], README[zh_start:]


@pytest.mark.parametrize("index", [0, 1], ids=["english", "zh-tw"])
def test_readme_install_uses_bundle(index):
    text = _sections()[index]
    assert LEGACY_PIPX not in text
    for token in ("./install.sh", "--bundle", "--version", "x86_64", "2.39", "Ubuntu 24.04", "SHA256SUMS",
                  "serialwrap daemon stop", "0.3.x", "](docs/install.md)",
                  ("no Python is included or needed", "不含也不需要 Python")[index]):
        assert token in text, token
    assert "python3.12" not in text  # 1.0.0 起不是需求
    assert LEGACY_PIPX not in INSTALL_GUIDE
    for token in ("./install.sh", "--bundle", "--version", "x86_64", "2.39", "/usr/bin/python3.12", "Ubuntu 24.04",
                  "SHA256SUMS", "mkbundle.sh --release-bundle --stage 3 --profile release", "serialwrap daemon stop",
                  "pipx uninstall serialwrap", "0.3.x", "不含也不需要 Python"):
        assert token in INSTALL_GUIDE, token


def _upgrade_from_03x(text: str, *, english: bool) -> str:
    start = text.index("\n### Upgrading\n" if english else "\n### 升級\n")
    return text[start:text.index("\n## ", start)]


@pytest.mark.parametrize("index", [0, 1], ids=["english", "zh-tw"])
def test_readme_upgrade_from_03x_states_od48(index):
    """OD-48 已實作：升級段不得再寫「先停、待實作後再更新」，中英段要帶同一組監管模式。"""
    paragraph = _upgrade_from_03x(_sections()[index], english=(index == 0))
    assert "TODO(OD-48)" not in paragraph
    for token in ("--user", "--system --with-sudo", "--on-demand", "serialwrap daemon stop",
                  "serialwrap service start", "serialwrap daemon start", "serialwrap doctor",
                  "0.3.x", "setup --rollback"):
        assert token in paragraph, token
    if index == 0:
        assert "does not start" in paragraph and "removed automatically" in paragraph and "it is kept" in paragraph
    else:
        assert "不會代為啟動" in paragraph and "自動移除" in paragraph and "會保留並說明原因" in paragraph


def test_claude_md_install_command_synced():
    text = (ROOT / "CLAUDE.md").read_text(encoding="utf-8")
    start = text.index("## 實際命令")
    section = text[start:text.index("\n## ", start + 1)]
    assert "pipx install + `serialwrap setup`" not in section
    assert "--bundle" in section and "SHA256SUMS" in section


def test_release_plan_records_od50():
    plan = (ROOT / "docs" / "rust-refactor" / "release-0.4.0-plan.md").read_text(encoding="utf-8")
    todo = plan[plan.index("**RELEASE-TODO-02"):]
    todo = todo[:todo.index("\n\n")]
    assert "OD-50" in todo and "--bundle" in todo
    assert "目前仍為 pipx 安裝" not in plan


def test_release_install_guide_matches_current_version():
    """發布流程把這份文件當成 RELEASE-INSTALL.md 上傳；tag、檔名與版本目錄必須是 repo 目前的 VERSION，升版漏改即紅。"""
    version = (ROOT / "VERSION").read_text(encoding="utf-8").strip()
    guide = (ROOT / "docs" / "rust-refactor" / "stage2-release-install.md").read_text(encoding="utf-8")
    title = guide.splitlines()[0]
    assert re.findall(r"\d+\.\d+\.\d+", title) == [version], title
    pinned = {
        "tag": re.findall(r"(?m)^\s*TAG=v(\d+\.\d+\.\d+)$", guide),
        "資產檔名": re.findall(r"serialwrap-(\d+\.\d+\.\d+)-(?:linux|windows)-x86_64", guide),
        "版本目錄": re.findall(r"versions[/\\](\d+\.\d+\.\d+)[/\\]bin", guide),
    }
    for what, found in pinned.items():
        assert found, f"安裝說明沒有{what}，這項核對失去意義"
        assert set(found) == {version}, f"安裝說明的{what}不是 {version}：{sorted(set(found))}"
