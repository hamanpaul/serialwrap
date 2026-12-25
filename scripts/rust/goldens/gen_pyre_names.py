#!/usr/bin/env python3
"""由 ``unicode_names.tsv`` 產生 pyre ``\\N{名稱}`` 的精確名稱資料 ``unicode_names_table.rs``（v053）。

``.tsv`` 留在 repo 當產生來源與測試對照，不再內嵌進執行檔。查表規則與
``crates/sw-proto/src/pyre/unicode_tables.rs`` 的 ``unicode_name`` 一致：

- ``CJK UNIFIED IDEOGRAPH-<碼位>``：碼位為不補零的大寫十六進位，只接受表內的 CJK 區間（輸出為 ``CJK_UNIFIED_RANGES``）。
- ``HANGUL SYLLABLE <初聲><中聲><終聲>``：依 Unicode 3.12 節由碼位推導；11,172 個音節必須全在表內。
- 其餘名稱（含別名）：精確資料（輸出為 ``NAME_DATA``），由 ``crates/sw-proto/src/pyre/unicode_names.rs`` 解壓比對。

精確資料的格式：名稱依位元組排序，每 ``--chunk-records`` 筆為一塊，每塊各自以 raw deflate 壓縮。塊內每筆紀錄為
``與前一筆共用的前綴長度（1 位元組）‖ 其餘名稱 ‖ '\\n' ‖ zigzag varint（碼位 − 前一筆碼位）``，第一筆的前綴長度
為 0、前一筆碼位視為 0。索引記錄每塊的第一個名稱、壓縮資料的結束位移、解壓後長度、筆數與 CRC-32。

產生時檢查並在違反時失敗：名稱只含 A–Z、0–9、空白、連字號，沒有前後空白或連續空白；兩條規則與 ``.tsv`` 完全一致；
每塊解壓後不超過 32 KiB（查詢只配置一塊的解壓緩衝區）；zlib 解壓每塊後與原始紀錄逐位元組相同。

deflate 的位元組取決於 zlib 版本；輸出標頭記錄產生時的 zlib 版本，重新產生的比對只在同版本 zlib 上有效。

用法::

    python3 scripts/rust/goldens/gen_pyre_names.py \\
        --tsv crates/sw-proto/src/pyre/unicode_names.tsv --out crates/sw-proto/src/pyre/unicode_names_table.rs
"""

from __future__ import annotations

import argparse
import json
import re
import zlib
from pathlib import Path

CJK_PREFIX = "CJK UNIFIED IDEOGRAPH-"
HANGUL_PREFIX = "HANGUL SYLLABLE "
CHUNK_RECORDS = 256
WINDOW = 32 * 1024
# zlib 參數：level 9、raw deflate（wbits -15，32 KiB 視窗）、memLevel 8、預設策略。
ZLIB_LEVEL = 9
ZLIB_WBITS = -15
ZLIB_MEMLEVEL = 8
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


def build(names: dict[str, int]) -> tuple[list[tuple[int, int]], list[tuple[bytes, int]], int]:
    """回傳 (CJK 區間, 依名稱位元組排序的其餘名稱, 最長名稱位元組數)；任何規則不符即失敗。"""
    cjk: list[int] = []
    hangul: dict[int, str] = {}
    exact: list[tuple[bytes, int]] = []
    for name, codepoint in names.items():
        if NAME_RE.fullmatch(name) is None:
            raise SystemExit(f"名稱含表外字元或空白結構不符：{name!r}")
        if not (0 <= codepoint <= 0x10FFFF) or 0xD800 <= codepoint <= 0xDFFF:
            raise SystemExit(f"碼位不是合法 Unicode scalar value（surrogate 或超界）：{name} U+{codepoint:X}")
        if name.startswith(CJK_PREFIX):
            if name[len(CJK_PREFIX):] != f"{codepoint:X}":
                raise SystemExit(f"CJK 名稱與碼位不符：{name}")
            cjk.append(codepoint)
        elif name.startswith(HANGUL_PREFIX):
            if not 0xAC00 <= codepoint <= 0xD7A3 or hangul_name(codepoint) != name:
                raise SystemExit(f"韓文音節名稱與碼位不符：{name}")
            hangul[codepoint] = name
        else:
            exact.append((name.encode("ascii"), codepoint))
    if len(hangul) != 11172:
        raise SystemExit(f"韓文音節應有 11,172 個，實際 {len(hangul)}")
    exact.sort()
    return _ranges(cjk), exact, max(len(name) for name in names)


def _zigzag_varint(delta: int) -> bytes:
    value = delta << 1 if delta >= 0 else ((-delta) << 1) - 1
    out = bytearray()
    while True:
        low = value & 0x7F
        value >>= 7
        if value:
            out.append(low | 0x80)
        else:
            out.append(low)
            return bytes(out)


def chunk_stream(records: list[tuple[bytes, int]]) -> bytes:
    """一塊的原始紀錄串流（前綴共用＋其餘名稱＋'\\n'＋zigzag varint 碼位差值）。"""
    out = bytearray()
    previous_name = b""
    previous_codepoint = 0
    for name, codepoint in records:
        keep = 0
        while keep < min(len(name), len(previous_name)) and name[keep] == previous_name[keep]:
            keep += 1
        out.append(keep)
        out += name[keep:] + b"\n"
        out += _zigzag_varint(codepoint - previous_codepoint)
        previous_name, previous_codepoint = name, codepoint
    return bytes(out)


def deflate(raw: bytes) -> bytes:
    compressor = zlib.compressobj(ZLIB_LEVEL, zlib.DEFLATED, ZLIB_WBITS, ZLIB_MEMLEVEL, zlib.Z_DEFAULT_STRATEGY)
    data = compressor.compress(raw) + compressor.flush()
    inflater = zlib.decompressobj(ZLIB_WBITS)
    if inflater.decompress(data) + inflater.flush() != raw or not inflater.eof or inflater.unused_data:
        raise SystemExit("zlib 解壓結果與原始紀錄不同")
    return data


def chunks(records: list[tuple[bytes, int]], chunk_records: int) -> list[dict]:
    """切塊並壓縮；回傳每塊的第一個名稱、原始長度、筆數、CRC-32 與壓縮資料。"""
    out = []
    for start in range(0, len(records), chunk_records):
        part = records[start:start + chunk_records]
        raw = chunk_stream(part)
        if len(raw) > WINDOW:
            raise SystemExit(f"第 {len(out)} 塊解壓後 {len(raw)} 位元組，超過 32 KiB；請調小 --chunk-records")
        out.append({"first": part[0][0], "len": len(raw), "records": len(part), "crc32": zlib.crc32(raw),
                    "data": deflate(raw)})
    return out


def layout(names: dict[str, int], chunk_records: int) -> tuple[list[tuple[int, int]], int, int, list[dict]]:
    """回傳 (CJK 區間, 規則以外的名稱數, 最長名稱位元組數, 各塊)。"""
    if not 1 <= chunk_records <= 0xFFFF:
        raise SystemExit(f"--chunk-records 必須介於 1 與 65535：{chunk_records}")
    ranges, exact, max_len = build(names)
    return ranges, len(exact), max_len, chunks(exact, chunk_records)


def render(names: dict[str, int], chunk_records: int = CHUNK_RECORDS) -> str:
    return render_layout(layout(names, chunk_records), chunk_records)


def render_layout(laid_out: tuple[list[tuple[int, int]], int, int, list[dict]], chunk_records: int) -> str:
    ranges, exact_count, max_len, parts = laid_out
    lines = [
        "// @generated 由 scripts/rust/goldens/gen_pyre_names.py 依 unicode_names.tsv 產生；請勿手改。",
        "// v053：CJK 統一漢字與韓文音節以規則計算，其餘名稱以精確名稱資料逐塊解壓比對；.tsv 不再內嵌。",
        f"// 壓縮：zlib {zlib.ZLIB_RUNTIME_VERSION}（level {ZLIB_LEVEL}、raw deflate、wbits {ZLIB_WBITS}、"
        f"memLevel {ZLIB_MEMLEVEL}）；每塊 {chunk_records} 筆。",
        "",
        "/// 名稱表最長名稱的位元組數；更長的輸入不可能在表內。",
        f"pub(super) const MAX_NAME_LEN: usize = {max_len};",
        "",
        "/// CJK 統一漢字的碼位區間（含首尾）；名稱為 `CJK UNIFIED IDEOGRAPH-<不補零的大寫十六進位碼位>`。",
        "pub(super) const CJK_UNIFIED_RANGES: &[(u32, u32)] = &[",
    ]
    lines.extend(f"    (0x{start:x}, 0x{end:x})," for start, end in ranges)
    lines.extend([
        "];",
        "",
        "/// 單塊解壓後的最大位元組數（查詢只配置一塊的解壓緩衝區；不超過 32 KiB）。",
        f"pub(super) const MAX_CHUNK_LEN: usize = {max(part['len'] for part in parts)};",
        "",
        f"/// 規則以外的 {exact_count:,} 個名稱（含別名），依名稱位元組排序、每 {chunk_records} 筆一塊（共 {len(parts)} 塊）。",
        "pub(super) static NAME_DATA: NameData<'static> = NameData {",
        '    first_names: b"\\',
    ])
    lines.extend(f"        {part['first'].decode('ascii')}\\n\\" for part in parts)
    lines.extend([
        '    ",',
        "    chunks: &[",
    ])
    end = 0
    for part in parts:
        end += len(part["data"])
        lines.append(
            f"        Chunk {{ end: {end}, len: {part['len']}, records: {part['records']}, crc32: 0x{part['crc32']:08x} }},"
        )
    lines.extend([
        "    ],",
        "    deflate: &[",
    ])
    data = b"".join(part["data"] for part in parts)
    for start in range(0, len(data), 24):
        lines.append("        " + " ".join(f"0x{byte:02x}," for byte in data[start:start + 24]))
    lines.extend([
        "    ],",
        "};",
    ])
    return "\n".join(lines) + "\n"


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--tsv", type=Path, required=True, help="unicode_names.tsv")
    parser.add_argument("--out", type=Path, required=True, help="unicode_names_table.rs 輸出路徑")
    parser.add_argument("--chunk-records", type=int, default=CHUNK_RECORDS, help="每塊筆數")
    args = parser.parse_args()
    names = read_tsv(args.tsv)
    laid_out = layout(names, args.chunk_records)
    args.out.write_text(render_layout(laid_out, args.chunk_records), encoding="utf-8", newline="\n")
    ranges, exact_count, max_len, parts = laid_out
    print(json.dumps({
        "names": len(names),
        "cjk_ranges": len(ranges),
        "exact": exact_count,
        "chunks": len(parts),
        "deflate_bytes": sum(len(part["data"]) for part in parts),
        "first_name_bytes": sum(len(part["first"]) + 1 for part in parts),
        "max_chunk_len": max(part["len"] for part in parts),
        "max_name_len": max_len,
        "zlib": zlib.ZLIB_RUNTIME_VERSION,
    }, sort_keys=True))


if __name__ == "__main__":
    main()
