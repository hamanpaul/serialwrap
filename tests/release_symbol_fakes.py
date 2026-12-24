"""測試用的最小 ELF／PE 位元組與符號檔目錄（v053 S3）。

只產生 `scripts/rust/release_symbols.py` 會讀到的結構：ELF 的 section header 與 `.note.gnu.build-id`，
PE 的 COFF header、section table、長名稱字串表與 `.gnu_debuglink`。產物不能執行，只供配對與殘留檢查使用。
"""
from __future__ import annotations

import hashlib
import json
import struct
import zlib
from pathlib import Path


def fake_elf(*, build_id: bytes | None, debug: bool = False, symtab: bool = False, payload: bytes = b"") -> bytes:
    """回傳 ELF64 little-endian 檔案位元組；`debug` 加 `.debug_info`，`symtab` 加 `.symtab`。"""
    sections: list[tuple[str, int, bytes]] = [(".text", 1, b"\x90" * 16 + payload)]
    if build_id is not None:
        note = struct.pack("<III", 4, len(build_id), 3) + b"GNU\0" + build_id
        note += b"\0" * (-len(note) % 4)
        sections.insert(0, (".note.gnu.build-id", 7, note))
    if debug:
        sections.append((".debug_info", 1, b"\x01debug-info" + payload))
        sections.append((".debug_line", 1, b"\x02debug-line"))
    if symtab:
        sections.append((".symtab", 2, b"\0" * 24))
    names = [""] + [name for name, _, _ in sections] + [".shstrtab"]
    shstrtab = b""
    offsets = {}
    for name in names:
        offsets[name] = len(shstrtab)
        shstrtab += name.encode("ascii") + b"\0"
    body = bytearray(b"\0" * 64)
    placed: list[tuple[str, int, int, int]] = []
    for name, kind, content in sections:
        placed.append((name, kind, len(body), len(content)))
        body += content
    placed.append((".shstrtab", 3, len(body), len(shstrtab)))
    body += shstrtab
    body += b"\0" * (-len(body) % 8)
    shoff = len(body)
    headers = bytearray(b"\0" * 64)
    for name, kind, offset, size in placed:
        headers += struct.pack("<IIQQQQIIQQ", offsets[name], kind, 0, 0, offset, size, 0, 0, 1, 0)
    ident = b"\x7fELF" + bytes([2, 1, 1, 0]) + b"\0" * 8
    header = ident + struct.pack(
        "<HHIQQQIHHHHHH", 2, 0x3E, 1, 0, 0, shoff, 0, 64, 0, 0, 64, len(placed) + 1, len(placed)
    )
    body[:64] = header
    return bytes(body + headers)


def debuglink_content(debug_file: str, crc: int) -> bytes:
    """`.gnu_debuglink` 區段內容：檔名、NUL、補齊到 4 位元組邊界、CRC32（little-endian）。"""
    name = debug_file.encode("utf-8") + b"\0"
    name += b"\0" * (-len(name) % 4)
    return name + struct.pack("<I", crc)


def fake_pe(
    *, debug: bool = False, symtab: bool = False, payload: bytes = b"", debuglink: tuple[str, int] | None = None
) -> bytes:
    """回傳 PE32+ 檔案位元組。

    `debug` 加長名稱 `.debug_info`，`symtab` 只設 COFF 符號表；`debuglink=(檔名, CRC32)` 加長名稱 `.gnu_debuglink`。
    長名稱經 COFF 字串表解析；只有長名稱、沒有符號時與 MinGW objcopy 的輸出相同：符號表指標非 0、符號數為 0。
    """
    sections: list[tuple[bytes, bytes]] = [(b".text", b"\x90" * 32 + payload), (b".rdata", b"")]
    long_names: list[tuple[str, bytes]] = []
    if debug:
        long_names.append((".debug_info", b"\x01debug-info" + payload))
    if debuglink is not None:
        long_names.append((".gnu_debuglink", debuglink_content(*debuglink)))
    strings = b""
    for name, content in long_names:
        sections.append((f"/{4 + len(strings)}".encode("ascii"), content))
        strings += name.encode("ascii") + b"\0"
    optional_size = 240
    pe_offset = 0x80
    section_table = pe_offset + 24 + optional_size
    data_start = section_table + 40 * len(sections)
    data = b""
    placed: list[tuple[bytes, int, int]] = []
    for name, content in sections:
        placed.append((name, data_start + len(data), len(content)))
        data += content
    symbol_pointer = 0
    symbol_count = 0
    tail = b""
    if strings or symtab:
        symbol_pointer = data_start + len(data)
        symbol_count = 1 if (symtab or debug) else 0
        tail = b"\0" * (18 * symbol_count) + struct.pack("<I", 4 + len(strings)) + strings
    out = bytearray(b"MZ" + b"\0" * (pe_offset - 2))
    struct.pack_into("<I", out, 0x3C, pe_offset)
    out += b"PE\0\0" + struct.pack("<HHIIIHH", 0x8664, len(sections), 0, symbol_pointer, symbol_count, optional_size, 0x22)
    out += struct.pack("<H", 0x20B) + b"\0" * (optional_size - 2)
    for name, offset, size in placed:
        out += name.ljust(8, b"\0") + struct.pack("<IIIIIIHHI", size, 0x1000, size, offset, 0, 0, 0, 0, 0)
    out += data + tail
    return bytes(out)


def build_id_for(label: str) -> bytes:
    return hashlib.sha1(label.encode("utf-8")).digest()


def write_linux_pair(version_root: Path, symbols_dir: Path, names: tuple[str, ...], version: str) -> None:
    """在 `version_root/bin` 放剝除後的假 ELF，在 `symbols_dir` 放對應的 `.debug` 與 SYMBOLS.json。"""
    (version_root / "bin").mkdir(parents=True, exist_ok=True)
    symbols_dir.mkdir(parents=True, exist_ok=True)
    files = []
    for name in names:
        build_id = build_id_for(f"{version}:{name}")
        binary = fake_elf(build_id=build_id, payload=name.encode())
        debug = fake_elf(build_id=build_id, debug=True, payload=name.encode())
        (version_root / "bin" / name).write_bytes(binary)
        (symbols_dir / f"{name}.debug").write_bytes(debug)
        files.append({
            "binary": f"bin/{name}",
            "binary_sha256": hashlib.sha256(binary).hexdigest(),
            "build_id": build_id.hex(),
            "debug_file": f"{name}.debug",
            "debug_sha256": hashlib.sha256(debug).hexdigest(),
        })
    _write_manifest(symbols_dir, "linux", version, "gnu-build-id", files)


def write_windows_pair(version_root: Path, symbols_dir: Path, names: tuple[str, ...], version: str) -> None:
    """在 `version_root/bin` 放剝除後的假 PE，在 `symbols_dir` 放對應的 `.debug` 與 SYMBOLS.json。"""
    (version_root / "bin").mkdir(parents=True, exist_ok=True)
    symbols_dir.mkdir(parents=True, exist_ok=True)
    files = []
    for name in names:
        # 比照 mkbundle-windows.ps1：剝除後的執行檔以 `.gnu_debuglink` 記錄 `.debug` 的檔名與 CRC32。
        debug = fake_pe(debug=True, payload=name.encode())
        binary = fake_pe(payload=name.encode(), debuglink=(f"{name}.debug", zlib.crc32(debug)))
        (version_root / "bin" / name).write_bytes(binary)
        (symbols_dir / f"{name}.debug").write_bytes(debug)
        files.append({
            "binary": f"bin/{name}",
            "binary_sha256": hashlib.sha256(binary).hexdigest(),
            "build_id": None,
            "debug_file": f"{name}.debug",
            "debug_sha256": hashlib.sha256(debug).hexdigest(),
        })
    _write_manifest(symbols_dir, "windows", version, "sha256", files)


def _write_manifest(symbols_dir: Path, platform: str, version: str, pairing: str, files: list[dict]) -> None:
    manifest = {
        "schema_version": 1,
        "bundle_version": version,
        "platform": platform,
        "pairing": pairing,
        "files": sorted(files, key=lambda item: item["binary"]),
    }
    (symbols_dir / "SYMBOLS.json").write_text(
        json.dumps(manifest, ensure_ascii=False, indent=2, sort_keys=True) + "\n", encoding="utf-8"
    )
