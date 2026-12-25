"""v053：``\\N{名稱}`` 精確名稱資料（``unicode_names_table.rs``）的重新產生與獨立解壓對照。

- 產生程式重跑的輸出必須與內嵌檔逐位元組相同。deflate 的位元組取決於 zlib 版本，內嵌檔標頭記錄了產生時的
  zlib 版本；執行環境的 zlib 不同時無法驗證逐位元組相同，以 SKIP 標示「證據不足」（不是 PASS）。
- 不經產生程式、由本檔自行從 ``unicode_names.tsv`` 依名稱位元組排序並重建紀錄格式，與 zlib 解壓內嵌資料的結果
  逐位元組相同；每塊的長度、筆數、CRC-32、第一個名稱與解壓緩衝區上限都與索引一致。與 zlib 版本無關。

紀錄格式：``與前一筆共用的前綴長度（1 位元組）‖ 其餘名稱 ‖ '\\n' ‖ zigzag varint（碼位 − 前一筆碼位）``；
每塊各自以 raw deflate 壓縮，第一筆的前綴長度為 0、前一筆碼位視為 0。
"""

from __future__ import annotations

import re
import subprocess
import sys
import zlib
from pathlib import Path

import pytest

ROOT = Path(__file__).resolve().parents[1]
GENERATOR = ROOT / "scripts/rust/goldens/gen_pyre_names.py"
TSV = ROOT / "crates/sw-proto/src/pyre/unicode_names.tsv"
TABLE = ROOT / "crates/sw-proto/src/pyre/unicode_names_table.rs"
RULE_PREFIXES = ("CJK UNIFIED IDEOGRAPH-", "HANGUL SYLLABLE ")
WINDOW = 32 * 1024


def embedded() -> dict:
    """解析內嵌檔：zlib 版本、常數、每塊第一個名稱、索引與壓縮資料。"""
    text = TABLE.read_text(encoding="utf-8")
    zlib_version = re.search(r"^// 壓縮：zlib ([0-9A-Za-z.\-]+)（", text, re.M)
    max_name = re.search(r"^pub\(super\) const MAX_NAME_LEN: usize = (\d+);$", text, re.M)
    max_chunk = re.search(r"^pub\(super\) const MAX_CHUNK_LEN: usize = (\d+);$", text, re.M)
    first_block = re.search(r'    first_names: b"\\\n(.*?)\n\s*",\n', text, re.S)
    deflate_block = re.search(r"    deflate: &\[\n(.*?)\n    \],\n", text, re.S)
    assert zlib_version and max_name and max_chunk and first_block and deflate_block, "內嵌檔格式不符"
    first_names = []
    for line in first_block.group(1).splitlines():
        name = line.strip()
        assert name.endswith("\\n\\"), line
        first_names.append(name[: -len("\\n\\")])
    chunks = [
        (int(end), int(length), int(records), int(crc, 16))
        for end, length, records, crc in re.findall(
            r"Chunk \{ end: (\d+), len: (\d+), records: (\d+), crc32: 0x([0-9a-f]{8}) \}", text
        )
    ]
    data = bytes(int(byte, 16) for byte in re.findall(r"0x([0-9a-f]{2}),", deflate_block.group(1)))
    return {
        "zlib": zlib_version.group(1),
        "max_name_len": int(max_name.group(1)),
        "max_chunk_len": int(max_chunk.group(1)),
        "first_names": first_names,
        "chunks": chunks,
        "data": data,
    }


def table_rows() -> list[tuple[bytes, int]]:
    rows = []
    for line in TSV.read_text(encoding="ascii").splitlines():
        name, codepoint = line.split("\t")
        if not name.startswith(RULE_PREFIXES):
            rows.append((name.encode("ascii"), int(codepoint, 16)))
    return sorted(rows)


def parse_records(raw: bytes) -> list[tuple[bytes, int]]:
    records = []
    previous_name = b""
    previous_codepoint = 0
    pos = 0
    while pos < len(raw):
        keep = raw[pos]
        end = raw.index(b"\n", pos + 1)
        assert keep <= len(previous_name)
        name = previous_name[:keep] + raw[pos + 1 : end]
        pos = end + 1
        value = shift = 0
        while True:
            byte = raw[pos]
            pos += 1
            value |= (byte & 0x7F) << shift
            shift += 7
            if byte < 0x80:
                break
        delta = (value >> 1) if value % 2 == 0 else -((value >> 1) + 1)
        codepoint = previous_codepoint + delta
        records.append((name, codepoint))
        previous_name, previous_codepoint = name, codepoint
    return records


@pytest.mark.core_portable
@pytest.mark.process_rpc
def test_names_table_regenerates_byte_identical(tmp_path):
    recorded = embedded()["zlib"]
    if recorded != zlib.ZLIB_RUNTIME_VERSION:
        pytest.skip(f"內嵌資料以 zlib {recorded} 產生，執行環境為 {zlib.ZLIB_RUNTIME_VERSION}：無法驗證逐位元組相同（證據不足）")
    out = tmp_path / "unicode_names_table.rs"
    subprocess.run([sys.executable, str(GENERATOR), "--tsv", str(TSV), "--out", str(out)], check=True)
    assert out.read_bytes() == TABLE.read_bytes()


@pytest.mark.core_portable
@pytest.mark.memory_only
def test_embedded_chunks_inflate_to_the_tsv_records():
    table = embedded()
    expected = table_rows()
    assert len(expected) == 35_296
    assert len({codepoint for _, codepoint in expected}) == 34_888
    assert table["max_name_len"] == max(len(name) for name, _ in expected)
    assert len(table["first_names"]) == len(table["chunks"]) > 1
    decoded = []
    start = 0
    for first, (end, length, records, crc) in zip(table["first_names"], table["chunks"]):
        inflater = zlib.decompressobj(-15)
        raw = inflater.decompress(table["data"][start:end]) + inflater.flush()
        assert inflater.eof and inflater.unused_data == b"", f"塊 {first} 不是剛好一個完整的 deflate 串流"
        assert len(raw) == length and zlib.crc32(raw) == crc, first
        chunk = parse_records(raw)
        assert len(chunk) == records and chunk[0][0] == first.encode("ascii"), first
        decoded.extend(chunk)
        start = end
    assert start == len(table["data"]), "壓縮資料結尾有多餘位元組"
    assert decoded == expected
    lengths = [length for _, length, _, _ in table["chunks"]]
    assert table["max_chunk_len"] == max(lengths) <= WINDOW


@pytest.mark.core_portable
@pytest.mark.process_rpc
@pytest.mark.parametrize(
    ("branch", "codepoint_hex", "entry_name"),
    [
        ("general", "D800", "INVALID SURROGATE LOW"),
        ("general", "DFFF", "INVALID SURROGATE HIGH"),
        ("general", "110000", "INVALID OUT OF RANGE"),
        ("cjk", "D800", "CJK UNIFIED IDEOGRAPH-D800"),
        ("cjk", "DFFF", "CJK UNIFIED IDEOGRAPH-DFFF"),
        ("cjk", "110000", "CJK UNIFIED IDEOGRAPH-110000"),
    ],
    ids=[
        "general-D800",
        "general-DFFF",
        "general-110000",
        "cjk-D800",
        "cjk-DFFF",
        "cjk-110000",
    ],
)
def test_g9_generator_rejects_surrogate_and_out_of_range_before_writing_output(
    tmp_path: Path, branch: str, codepoint_hex: str, entry_name: str,
) -> None:
    """G9／FR-proto-10：一般與 CJK 分支遇到 surrogate（D800、DFFF）或超界碼位（110000）時，必須在寫輸出前失敗。"""
    bad_tsv = tmp_path / f"bad-{branch}-{codepoint_hex}.tsv"
    bad_tsv.write_text(TSV.read_text(encoding="ascii") + f"{entry_name}\t{codepoint_hex}\n", encoding="ascii")
    out = tmp_path / "unicode_names_table.rs"
    res = subprocess.run(
        [sys.executable, str(GENERATOR), "--tsv", str(bad_tsv), "--out", str(out)],
        capture_output=True,
        text=True,
        encoding="utf-8",
        timeout=60,
        check=False,
    )
    assert res.returncode != 0, f"{branch} 分支不應接受 U+{codepoint_hex}：{res.stdout}\n{res.stderr}"
    assert not out.exists(), f"拒絕無效碼位 U+{codepoint_hex} 時不得寫出輸出檔"
