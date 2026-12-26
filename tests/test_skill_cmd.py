"""#131 點 4：`serialwrap skill` 子命令——輸出操作指南原文到 stdout。

- ``--platform windows`` → ``sw_core/assets/skill/SKILL_WINDOWS.md`` 原文
  （兼守打包 glob：資產遺失時測試即失敗）；
- ``--platform linux`` → 既有 ``SKILL.md`` 原文；
- ``auto``（預設）依實際平台選擇；
- 唯讀、不需 daemon。
"""
from __future__ import annotations

import argparse
import shlex
import sys
from pathlib import Path

import pytest

import sw_core.assets
from sw_core import cli

pytestmark = [pytest.mark.core_portable, pytest.mark.memory_only]

_ASSET_DIR = Path(sw_core.assets.__file__).parent / "skill"


def _asset_text(name: str) -> str:
    return (_ASSET_DIR / name).read_text(encoding="utf-8")


def test_skill_windows_prints_asset_verbatim(capsys: pytest.CaptureFixture[str]) -> None:
    rc = cli._run_skill(argparse.Namespace(platform="windows"))
    out = capsys.readouterr().out
    assert rc == 0
    assert out == _asset_text("SKILL_WINDOWS.md")
    assert "Tera Term" in out
    assert "Telnet" in out
    assert "Profile 設定" in out  # #131 補強：profile 章節（路徑/三區段/targets 範例）


def test_skill_linux_prints_existing_skill(capsys: pytest.CaptureFixture[str]) -> None:
    rc = cli._run_skill(argparse.Namespace(platform="linux"))
    out = capsys.readouterr().out
    assert rc == 0
    assert out == _asset_text("SKILL.md")


def test_skill_auto_matches_current_platform(capsys: pytest.CaptureFixture[str]) -> None:
    rc = cli._run_skill(argparse.Namespace(platform="auto"))
    out = capsys.readouterr().out
    assert rc == 0
    expected = "SKILL_WINDOWS.md" if sys.platform.startswith("win") else "SKILL.md"
    assert out == _asset_text(expected)


def test_parser_accepts_skill_subcommand() -> None:
    args = cli.build_parser().parse_args(["skill", "--platform", "windows"])
    assert args.cmd == "skill"
    assert args.platform == "windows"


def test_parser_skill_platform_defaults_to_auto() -> None:
    args = cli.build_parser().parse_args(["skill"])
    assert args.platform == "auto"


def test_wal_export_uses_original_range() -> None:
    text = _asset_text("SKILL.md")
    assert "serialwrap wal export --from-seq 150 --limit 1" in text


def test_background_examples_fit_256_byte_limit() -> None:
    text = _asset_text("SKILL.md")
    block = text.split("## `cmd submit` 的期限語意", 1)[1].split("### `--completion-regex`", 1)[0]
    lines = [line.strip() for line in block.splitlines() if line.strip().startswith("serialwrap cmd submit")]
    commands = [shlex.split(line)[-1] for line in lines]
    launches = [cmd for cmd in commands if "sleep 5" in cmd]
    assert len(launches) == 2
    assert all(len(cmd.encode()) <= 256 for cmd in launches)
    assert any(cmd.startswith("setsid ") for cmd in launches)
    assert any(cmd.startswith("sh ") for cmd in launches)


def _powershell_single_quoted(argument: str) -> str:
    """整個引數必須是 PowerShell 單引號字串（不展開變數）；回傳解開成對單引號後、實際傳給板端的內容。"""
    assert argument.startswith("'") and argument.endswith("'") and len(argument) >= 2, argument
    body = argument[1:-1]
    assert "'" not in body.replace("''", ""), f"單引號沒有成對：{argument}"
    return body.replace("''", "'")


def test_windows_background_examples_do_not_expand_on_host() -> None:
    text = _asset_text("SKILL_WINDOWS.md")
    section = text.split("### 背景工作、WAL 與 stdout 排查", 1)[1].split("### 板子停在 bootloader", 1)[0]
    assert "serialwrap wal export --from-seq 150 --limit 1" in section
    blocks = section.split("```powershell")[1:]
    lines = [line for block in blocks for line in block.split("```", 1)[0].splitlines() if " --cmd " in line]
    commands = [_powershell_single_quoted(line.split(" --cmd ", 1)[1].strip()) for line in lines]
    launches = {cmd.split()[0]: cmd for cmd in commands if "sleep 5" in cmd}
    assert set(launches) == {"setsid", "sh"}
    for cmd in launches.values():
        assert 'trap "" INT HUP' in cmd and "echo $? >/tmp/sw-job.rc" in cmd
        assert len(cmd.encode()) <= 256


def test_windows_example_check_rejects_expandable_strings() -> None:
    """雙引號會讓 PowerShell 先在本機展開 `$?`（審查 V053-04d84ba-1 的變體）。"""
    with pytest.raises(AssertionError):
        _powershell_single_quoted('"sh -c \'sleep 5; echo $? >/tmp/sw-job.rc\' &"')
