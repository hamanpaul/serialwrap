# tests/test_stage3_no_exception_text_posix.py
"""「T5B／T3 回傳文字不含例外字串」的 POSIX 專屬列（需要真實 symlink）。規則與情況表見 test_stage3_no_exception_text.py。

N21  SN-18  檔案缺漏／異常 × symlink 目錄項目名（非 ASCII、空白）  `PLAIN: bridge run entry is a symlink: <withheld>`
"""
from __future__ import annotations

from pathlib import Path

import pytest

from test_stage3_suites import PLAIN, _flag, make_ctx  # noqa: F401

pytestmark = [pytest.mark.posix_only, pytest.mark.memory_only]


def test_notes_symlink_bridge_entry_name_is_withheld(make_ctx):
    ctx = make_ctx(case_ids=(PLAIN,))
    real = ctx.runner

    def runner(argv, **kwargs):
        result = real(argv, **kwargs)
        bridge = Path(_flag(list(argv), "--report-dir") or "") / PLAIN / "bridge"
        if bridge.is_dir():
            (bridge / "ünï secret").symlink_to(bridge / "0", target_is_directory=True)
        return result

    runner.spawn = real.spawn  # type: ignore[attr-defined]
    ctx.runner = runner  # type: ignore[assignment]
    _inst, result = ctx.run("B")
    assert f"{PLAIN}: bridge run entry is a symlink: <withheld>" in result.notes, result.notes
    assert result.status == "INFRA_ERROR"
    for note in result.notes:
        assert "ünï" not in note and "secret" not in note, note
