#!/usr/bin/env python3
"""由 ``unicode_names.tsv`` 產生 pyre ``\\N{名稱}`` 的查表資料 ``unicode_names_table.rs``（v053 體積 S1）。

``.tsv`` 留在 repo 當產生來源與測試對照，不再內嵌進執行檔。查表規則與
``crates/sw-proto/src/pyre/unicode_tables.rs`` 的 ``unicode_name`` 一致：

- ``CJK UNIFIED IDEOGRAPH-<碼位>``：碼位為不補零的大寫十六進位，只接受表內的 CJK 區間（輸出為 ``CJK_UNIFIED_RANGES``）。
- ``HANGUL SYLLABLE <初聲><中聲><終聲>``：依 Unicode 3.12 節由碼位推導；11,172 個音節必須全在表內。
- 其餘名稱（含別名）：鍵＝SHA-256(名稱) 前 8 位元組（big-endian）右移 20 位元，共 44 位元；
  每筆 8 位元組 ``鍵 << 20 | 碼位``，依值遞增排序（輸出為 ``NAME_TABLE``）。

產生時檢查並在違反時失敗：名稱只含 A–Z、0–9、空白、連字號，沒有前後空白或連續空白；兩條規則與 ``.tsv`` 完全一致；
雜湊名稱的碼位小於 2^20；44 位元鍵兩兩不同（表內無碰撞）。

不存在的名稱被誤認的機率：只有鍵恰好等於表內 N 個鍵之一才會誤認，視 SHA-256 為均勻分布時 ≤ N / 2^44。

用法::

    python3 scripts/rust/goldens/gen_pyre_names.py \\
        --tsv crates/sw-proto/src/pyre/unicode_names.tsv --out crates/sw-proto/src/pyre/unicode_names_table.rs
"""

from __future__ import annotations

import argparse
import hashlib
import json
import re
from pathlib import Path

CJK_PREFIX = "CJK UNIFIED IDEOGRAPH-"
HANGUL_PREFIX = "HANGUL SYLLABLE "
CODEPOINT_BITS = 20
KEY_BITS = 64 - CODEPOINT_BITS
# Unicode 3.12 節的 Jamo short name；與 unicode_tables.rs 的 HANGUL_LEADS／VOWELS／TAILS 相同。
HANGUL_LEADS = ("G", "GG", "N", "D", "DD", "R", "M", "B", "BB", "S", "SS", "", "J", "JJ", "C", "K", "T", "P", "H")
HANGUL_VOWELS = (
    "A", "AE", "YA", "YAE", "EO", "E", "YEO", "YE", "O", "WA", "WAE", "OE", "YO", "U", "WEO", "WE", "WI", "YU", "EU",
    "YI", "I",
)
HANGUL_TAILS = (
    "", "G", "GG", "GS", "N", "NJ", "NH", "D", "L", "LG", "LM", "LB", "LS", "LT", "LP", "LH", "M", "B", "BS", "S",
    "SS", "NG", "J", "C", "K", "T", "P", "H",
)
NAME_RE = re.compile(r"[A-Z0-9-]+(?: [A-Z0-9-]+)*")


def name_key(name: str) -> int:
    """44 位元名稱鍵：SHA-256 前 8 位元組（big-endian）右移 20 位元。"""
    return int.from_bytes(hashlib.sha256(name.encode("ascii")).digest()[:8], "big") >> CODEPOINT_BITS


def hangul_name(codepoint: int) -> str:
    index = codepoint - 0xAC00
    lead, rest = divmod(index, 21 * 28)
    vowel, tail = divmod(rest, 28)
    return HANGUL_PREFIX + HANGUL_LEADS[lead] + HANGUL_VOWELS[vowel] + HANGUL_TAILS[tail]


def read_tsv(path: Path) -> dict[str, int]:
    names: dict[str, int] = {}
    for line in path.read_text(encoding="ascii").splitlines():
        name, codepoint = line.split("\t")
        if name in names:
            raise SystemExit(f"名稱重複：{name}")
        names[name] = int(codepoint, 16)
    return names


def _ranges(codepoints: list[int]) -> list[tuple[int, int]]:
    ranges: list[list[int]] = []
    for codepoint in sorted(codepoints):
        if ranges and ranges[-1][1] + 1 == codepoint:
            ranges[-1][1] = codepoint
        else:
            ranges.append([codepoint, codepoint])
    return [(start, end) for start, end in ranges]


def build(names: dict[str, int]) -> tuple[list[tuple[int, int]], list[int], int]:
    """回傳 (CJK 區間, 排序後的雜湊表, 最長名稱位元組數)；任何規則不符即失敗。"""
    cjk: list[int] = []
    hangul: dict[int, str] = {}
    hashed: list[tuple[str, int]] = []
    for name, codepoint in names.items():
        if NAME_RE.fullmatch(name) is None:
            raise SystemExit(f"名稱含表外字元或空白結構不符：{name!r}")
        if name.startswith(CJK_PREFIX):
            if name[len(CJK_PREFIX):] != f"{codepoint:X}":
                raise SystemExit(f"CJK 名稱與碼位不符：{name}")
            cjk.append(codepoint)
        elif name.startswith(HANGUL_PREFIX):
            if not 0xAC00 <= codepoint <= 0xD7A3 or hangul_name(codepoint) != name:
                raise SystemExit(f"韓文音節名稱與碼位不符：{name}")
            hangul[codepoint] = name
        else:
            if codepoint >= 1 << CODEPOINT_BITS:
                raise SystemExit(f"碼位放不進 {CODEPOINT_BITS} 位元：{name} U+{codepoint:X}")
            hashed.append((name, codepoint))
    if len(hangul) != 11172:
        raise SystemExit(f"韓文音節應有 11,172 個，實際 {len(hangul)}")
    seen: dict[int, str] = {}
    table: list[int] = []
    for name, codepoint in hashed:
        key = name_key(name)
        if key in seen:
            raise SystemExit(f"44 位元鍵碰撞：{name!r} 與 {seen[key]!r}")
        seen[key] = name
        table.append((key << CODEPOINT_BITS) | codepoint)
    table.sort()
    return _ranges(cjk), table, max(len(name) for name in names)


def render(names: dict[str, int]) -> str:
    ranges, table, max_len = build(names)
    lines = [
        "// @generated 由 scripts/rust/goldens/gen_pyre_names.py 依 unicode_names.tsv 產生；請勿手改。",
        "// v053 體積 S1：CJK 統一漢字與韓文音節以規則計算，其餘名稱以 8 位元組雜湊表查詢；.tsv 不再內嵌。",
        "",
        "/// 名稱表最長名稱的位元組數；更長的輸入不可能在表內。",
        f"const MAX_NAME_LEN: usize = {max_len};",
        "",
        "/// CJK 統一漢字的碼位區間（含首尾）；名稱為 `CJK UNIFIED IDEOGRAPH-<不補零的大寫十六進位碼位>`。",
        "const CJK_UNIFIED_RANGES: &[(u32, u32)] = &[",
    ]
    lines.extend(f"    (0x{start:x}, 0x{end:x})," for start, end in ranges)
    lines.extend([
        "];",
        "",
        f"/// 規則以外的 {len(table):,} 個名稱（含別名）：鍵＝SHA-256(名稱) 前 8 位元組（big-endian）右移 {CODEPOINT_BITS} 位元，",
        f"/// 每筆 `鍵 << {CODEPOINT_BITS} | 碼位`，依值遞增；鍵兩兩不同。",
        "static NAME_TABLE: &[u64] = &[",
    ])
    for start in range(0, len(table), 4):
        lines.append("    " + " ".join(f"0x{value:016x}," for value in table[start:start + 4]))
    lines.append("];")
    return "\n".join(lines) + "\n"


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--tsv", type=Path, required=True, help="unicode_names.tsv")
    parser.add_argument("--out", type=Path, required=True, help="unicode_names_table.rs 輸出路徑")
    args = parser.parse_args()
    names = read_tsv(args.tsv)
    text = render(names)
    args.out.write_text(text, encoding="utf-8", newline="\n")
    ranges, table, max_len = build(names)
    print(json.dumps({
        "names": len(names),
        "cjk_ranges": len(ranges),
        "hashed": len(table),
        "table_bytes": 8 * len(table),
        "max_name_len": max_len,
        "false_positive_bound": len(table) / 2 ** KEY_BITS,
    }, sort_keys=True))


if __name__ == "__main__":
    main()
