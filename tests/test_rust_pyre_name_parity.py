"""v053：Rust ``pyre`` 的 ``\\N{名稱}`` 對照資料必須反映 CPython 3.12.3 ``re`` 的實際行為。

Rust 端以 ``unicode_names.tsv`` 與 ``crates/sw-proto/tests/fixtures/pyre_name_probes.tsv`` 為對照；本檔在
CPython 3.12.3 上證明這兩份資料就是 ``re.compile(r"\\N{…}")`` 的結果：

- ``.tsv`` 的 143,514 筆名稱逐筆解析到同一碼位；CJK 統一漢字與韓文音節以外的名稱不分 ASCII 大小寫。
- CJK 統一漢字與韓文音節的名稱在 CPython 只接受全大寫（Rust 現行實作接受小寫，屬已知的既有差異）。
- 探測清單的 python 欄逐列等於 CPython 的結果。
"""

from __future__ import annotations

import re
import sys
import unicodedata
from pathlib import Path

import pytest

ROOT = Path(__file__).resolve().parents[1]
TSV = ROOT / "crates/sw-proto/src/pyre/unicode_names.tsv"
PROBES = ROOT / "crates/sw-proto/tests/fixtures/pyre_name_probes.tsv"
RULE_PREFIXES = ("CJK UNIFIED IDEOGRAPH-", "HANGUL SYLLABLE ")

needs_cpython_3123 = pytest.mark.skipif(
    sys.version_info[:3] != (3, 12, 3),
    reason="對照基準為 CPython 3.12.3（CI 釘 3.12.3；其他版本為證據不足，非 PASS）",
)


def resolve(name: str) -> int | None:
    """CPython ``re`` 對 ``\\N{name}`` 的結果：碼位，或 ``None`` 表示 re.error。"""
    try:
        pattern = re.compile(r"\N{%s}" % name)
    except re.error:
        return None
    codepoint = ord(unicodedata.lookup(name))
    assert pattern.fullmatch(chr(codepoint)), name
    return codepoint


def tsv_rows() -> list[tuple[str, int]]:
    rows = []
    for line in TSV.read_text(encoding="ascii").splitlines():
        name, codepoint = line.split("\t")
        rows.append((name, int(codepoint, 16)))
    return rows


@needs_cpython_3123
@pytest.mark.core_portable
@pytest.mark.memory_only
def test_tsv_names_resolve_like_cpython_re():
    rows = tsv_rows()
    assert len(rows) == 143_514
    mismatches = [name for name, codepoint in rows if resolve(name) != codepoint]
    assert mismatches == []
    table = [(name, codepoint) for name, codepoint in rows if not name.startswith(RULE_PREFIXES)]
    assert len(table) == 35_296
    assert len({codepoint for _, codepoint in table}) == 34_888
    folded = [name for name, codepoint in table if resolve(name.lower()) != codepoint]
    assert folded == []
    # CPython 只接受全大寫的推導名稱；Rust 現行實作接受小寫（既有差異，交編排者裁決，本項不改）。
    rule_lowercase_accepted = [name for name, _ in rows if name.startswith(RULE_PREFIXES) and resolve(name.lower()) is not None]
    assert rule_lowercase_accepted == []


@needs_cpython_3123
@pytest.mark.core_portable
@pytest.mark.memory_only
def test_probe_python_column_matches_cpython_re():
    rows = 0
    for line in PROBES.read_text(encoding="utf-8").splitlines():
        if line.startswith("#"):
            continue
        probe, python, _rust = line.split("\t")
        expected = None if python == "-" else int(python, 16)
        assert resolve(probe) == expected, probe
        rows += 1
    assert rows > 70
