#!/usr/bin/env python3
"""發布執行檔的符號檔配對與殘留檢查（v053 體積 S3）。

發布 bundle 內的執行檔一律剝除符號；除錯資訊另存成 ``<執行檔名>.debug``，與 ``SYMBOLS.json`` 放在 bundle
之外的符號目錄，打包成獨立發布資產（不放進安裝包）。配對方式由平台決定，呼叫端不得覆寫：

- Linux（``gnu-build-id``）：剝除後的執行檔與 ``.debug`` 必須帶同一個非空 GNU build-id，且等於 ``SYMBOLS.json``
  記錄的值；``.debug`` 由 ``objcopy --only-keep-debug`` 產生，執行檔另以 ``--add-gnu-debuglink`` 指向它。
- Windows（``sha256``）：MinGW 連結的 PE 沒有 build-id，``SYMBOLS.json`` 記錄剝除後執行檔與 ``.debug`` 的
  SHA-256。``SYMBOLS.json`` 是依當下檔案寫出的，本身不能證明兩者來自同一次建置（錯配後重新產生一樣會相符），
  所以內在配對改由執行檔的 ``.gnu_debuglink`` 負責：剝除時以 ``objcopy --add-gnu-debuglink`` 寫入 ``.debug`` 的
  檔名與 CRC32（gdb 找符號檔用的同一機制），驗證時要求檔名等於 ``debug_file``、CRC32 等於 ``.debug`` 的實際值。

兩個平台都另外核對：``SYMBOLS.json`` 的版本與平台、列出的執行檔恰為版本根 ``bin/`` 的全部檔案、每個雜湊相符、
執行檔與 ``.debug`` 都是該平台的格式（Linux ELF、Windows PE）、符號目錄只含 ``SYMBOLS.json`` 與列出的 ``.debug``、
執行檔沒有除錯區段或符號表殘留、``.debug`` 確實含除錯區段。

子命令（mkbundle 使用）::

    release_symbols.py write-manifest --platform linux --version X.Y.Z --bin-dir <版本根>/bin --symbols-dir <符號目錄>
    release_symbols.py verify-dir     --platform linux --version X.Y.Z --bin-dir <版本根>/bin --symbols-dir <符號目錄>
"""
from __future__ import annotations

import argparse
import hashlib
import json
import struct
import sys
import zlib
from pathlib import Path
from typing import Any, Mapping

SCHEMA_VERSION = 1
MANIFEST_NAME = "SYMBOLS.json"
DEBUG_SUFFIX = ".debug"
# mkbundle 的輸出目錄所有權標記；不屬於符號資產內容，讀目錄與打包時一律略過。
OWNER_MARKER = ".mkbundle-owner"
PAIRING = {"linux": "gnu-build-id", "windows": "sha256"}
# 各平台的執行檔與符號檔格式（`_format` 的回傳值）；跨平台的符號檔一律拒收。
FORMAT = {"linux": "elf", "windows": "pe"}
DEBUGLINK_SECTION = ".gnu_debuglink"
_ENTRY_KEYS = {"binary", "binary_sha256", "build_id", "debug_file", "debug_sha256"}

_SHT_NOTE = 7
_NT_GNU_BUILD_ID = 3
_COFF_SYMBOL_SIZE = 18


class SymbolError(ValueError):
    """符號檔與執行檔不配對，或執行檔帶有除錯殘留。"""


def _sha256(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


# ---- ELF ----


def _elf_sections(data: bytes) -> list[tuple[str, int, bytes]]:
    """回傳 ELF64 little-endian 檔案的 ``(名稱, 型別, 內容)``；``SHT_NOBITS`` 的內容為空。"""
    if len(data) < 64 or data[:4] != b"\x7fELF":
        raise SymbolError("不是 ELF 檔案")
    if data[4] != 2 or data[5] != 1:
        raise SymbolError("只支援 ELF64 little-endian")
    shoff = struct.unpack_from("<Q", data, 0x28)[0]
    shentsize, shnum, shstrndx = struct.unpack_from("<HHH", data, 0x3A)
    if shentsize != 64 or shnum == 0 or shstrndx >= shnum or shoff + shnum * 64 > len(data):
        raise SymbolError("ELF section header 表損毀")
    headers = []
    for index in range(shnum):
        name, kind, _flags, _addr, offset, size = struct.unpack_from("<IIQQQQ", data, shoff + index * 64)
        headers.append((name, kind, offset, size))
    _, _, str_offset, str_size = headers[shstrndx]
    if str_offset + str_size > len(data):
        raise SymbolError("ELF section 名稱表超出檔案")
    names = data[str_offset:str_offset + str_size]
    sections = []
    for name_offset, kind, offset, size in headers:
        end = names.find(b"\0", name_offset)
        if name_offset >= len(names) or end == -1:
            raise SymbolError("ELF section 名稱超出名稱表")
        name = names[name_offset:end].decode("ascii", "replace")
        if kind == 8:  # SHT_NOBITS：不佔檔案空間
            content = b""
        else:
            if offset + size > len(data):
                raise SymbolError(f"ELF section {name} 超出檔案")
            content = data[offset:offset + size]
        sections.append((name, kind, content))
    return sections


def elf_build_id(data: bytes) -> str | None:
    """回傳 ELF 的 GNU build-id（小寫十六進位）；沒有時回傳 ``None``。"""
    for name, kind, content in _elf_sections(data):
        if kind != _SHT_NOTE:
            continue
        position = 0
        while position + 12 <= len(content):
            namesz, descsz, note_type = struct.unpack_from("<III", content, position)
            name_start = position + 12
            desc_start = name_start + ((namesz + 3) & ~3)
            desc_end = desc_start + descsz
            if desc_end > len(content):
                break
            if note_type == _NT_GNU_BUILD_ID and content[name_start:name_start + namesz] == b"GNU\0" and descsz:
                return content[desc_start:desc_end].hex()
            position = desc_start + ((descsz + 3) & ~3)
    return None


# ---- PE／COFF ----


def _pe_sections(data: bytes) -> tuple[list[tuple[str, int, int, int]], int]:
    """回傳 PE 的 section（名稱、VirtualSize、SizeOfRawData、PointerToRawData）與 COFF 符號數。

    長名稱（``/<offset>``）經 COFF 字串表解析；解析不了時名稱帶「無法解析的長名稱」，由 ``debug_residue`` 拒收。
    """
    if len(data) < 0x40 or data[:2] != b"MZ":
        raise SymbolError("不是 PE 檔案")
    pe_offset = struct.unpack_from("<I", data, 0x3C)[0]
    if pe_offset + 24 > len(data) or data[pe_offset:pe_offset + 4] != b"PE\0\0":
        raise SymbolError("PE 標頭損毀")
    _machine, count, _stamp, symbol_pointer, symbol_count, optional_size, _flags = struct.unpack_from(
        "<HHIIIHH", data, pe_offset + 4
    )
    table = pe_offset + 24 + optional_size
    if table + count * 40 > len(data):
        raise SymbolError("PE section 表超出檔案")
    strings = b""
    if symbol_pointer:
        start = symbol_pointer + symbol_count * _COFF_SYMBOL_SIZE
        if start + 4 <= len(data):
            size = struct.unpack_from("<I", data, start)[0]
            strings = data[start:start + max(size, 4)]
    sections = []
    for index in range(count):
        header = table + index * 40
        raw = data[header:header + 8].rstrip(b"\0")
        virtual_size, _address, raw_size, raw_pointer = struct.unpack_from("<IIII", data, header + 8)
        name = raw.decode("ascii", "replace")
        if name.startswith("/") and name[1:].isdigit():
            offset = int(name[1:])
            end = strings.find(b"\0", offset) if offset < len(strings) else -1
            name = strings[offset:end].decode("ascii", "replace") if offset >= 4 and end != -1 else f"{name}（無法解析的長名稱）"
        sections.append((name, virtual_size, raw_size, raw_pointer))
    return sections, symbol_count if symbol_pointer else 0


def _pe_layout(data: bytes) -> tuple[list[str], int]:
    """回傳 PE 的 section 名稱（長名稱經 COFF 字串表解析）與 COFF 符號數。"""
    sections, symbol_count = _pe_sections(data)
    return [name for name, _virtual, _raw, _pointer in sections], symbol_count


def pe_debuglink(data: bytes) -> tuple[str, int] | None:
    """回傳 PE ``.gnu_debuglink`` 記錄的（符號檔名、CRC32）；沒有此區段時回傳 ``None``。

    內容格式：檔名、NUL、補齊到 4 位元組邊界、CRC32（little-endian）。VirtualSize 是實際長度，
    SizeOfRawData 是補齊到檔案對齊後的長度。
    """
    found = [section for section in _pe_sections(data)[0] if section[0] == DEBUGLINK_SECTION]
    if not found:
        return None
    if len(found) > 1:
        raise SymbolError(f"PE 有 {len(found)} 個 {DEBUGLINK_SECTION}")
    _name, virtual_size, raw_size, raw_pointer = found[0]
    size = virtual_size if 0 < virtual_size <= raw_size else raw_size
    if raw_pointer + size > len(data):
        raise SymbolError(f"PE {DEBUGLINK_SECTION} 超出檔案")
    content = data[raw_pointer:raw_pointer + size]
    end = content.find(b"\0")
    if end <= 0:
        raise SymbolError(f"PE {DEBUGLINK_SECTION} 沒有符號檔名")
    crc_offset = (end + 1 + 3) & ~3
    if crc_offset + 4 > len(content):
        raise SymbolError(f"PE {DEBUGLINK_SECTION} 缺少 CRC32")
    try:
        debug_file = content[:end].decode("utf-8")
    except UnicodeDecodeError as exc:
        raise SymbolError(f"PE {DEBUGLINK_SECTION} 的符號檔名不是 UTF-8：{exc}") from exc
    return debug_file, struct.unpack_from("<I", content, crc_offset)[0]


def _format(data: bytes) -> str:
    if data[:4] == b"\x7fELF":
        return "elf"
    if data[:2] == b"MZ":
        return "pe"
    raise SymbolError("無法辨識的執行檔格式（不是 ELF 或 PE）")


def _is_debug_section(name: str) -> bool:
    # `.debug_gdb_scripts` 是 rustc 放進可載入區段的 gdb pretty-printer 引用（SHF_ALLOC，數十位元組），
    # strip 不會也不該移除它；它不是除錯資訊。
    return name.startswith((".debug", ".zdebug")) and name != ".debug_gdb_scripts"


def debug_residue(data: bytes) -> list[str]:
    """列出執行檔中的除錯區段與符號表；剝除乾淨時回傳空串列。"""
    if _format(data) == "elf":
        return sorted(
            name for name, _kind, _content in _elf_sections(data) if _is_debug_section(name) or name == ".symtab"
        )
    names, symbol_count = _pe_layout(data)
    found = sorted(name for name in names if _is_debug_section(name) or "無法解析" in name)
    if symbol_count:
        found.append(f"COFF 符號表（{symbol_count} 筆）")
    return found


def _has_debug_info(data: bytes) -> bool:
    return any(name in {".debug_info", ".zdebug_info"} for name in debug_residue(data))


# ---- 配對 ----


def _load_manifest(raw: bytes, *, platform: str, version: str) -> list[dict[str, Any]]:
    try:
        manifest = json.loads(raw.decode("utf-8"))
    except (UnicodeDecodeError, json.JSONDecodeError) as exc:
        raise SymbolError(f"{MANIFEST_NAME} 無法解析：{exc}") from exc
    if not isinstance(manifest, dict):
        raise SymbolError(f"{MANIFEST_NAME} 根節點不是 object")
    expected = {
        "schema_version": SCHEMA_VERSION,
        "bundle_version": version,
        "platform": platform,
        "pairing": PAIRING[platform],
    }
    for key, value in expected.items():
        if manifest.get(key) != value:
            raise SymbolError(f"{MANIFEST_NAME} {key}={manifest.get(key)!r}，預期 {value!r}")
    files = manifest.get("files")
    if not isinstance(files, list) or not files:
        raise SymbolError(f"{MANIFEST_NAME} files 必須是非空陣列")
    entries = []
    for entry in files:
        if not isinstance(entry, dict) or set(entry) != _ENTRY_KEYS:
            raise SymbolError(f"{MANIFEST_NAME} 項目欄位不符：{entry!r}")
        binary = entry["binary"]
        if not isinstance(binary, str) or not binary.startswith("bin/") or "/" in binary[4:] or binary == "bin/":
            raise SymbolError(f"{MANIFEST_NAME} binary 必須是 bin/<檔名>：{binary!r}")
        if entry["debug_file"] != binary[4:] + DEBUG_SUFFIX:
            raise SymbolError(f"{MANIFEST_NAME} {binary} 的 debug_file 必須是 {binary[4:]}{DEBUG_SUFFIX}")
        entries.append(entry)
    names = [entry["binary"] for entry in entries]
    if len(set(names)) != len(names):
        raise SymbolError(f"{MANIFEST_NAME} 有重複的 binary")
    return entries


def verify_pairing(
    *, platform: str, version: str, binaries: Mapping[str, bytes], symbols: Mapping[str, bytes]
) -> dict[str, Any]:
    """核對版本根 ``bin/`` 的執行檔（``{"bin/<名稱>": bytes}``）與符號目錄（``{檔名: bytes}``）是否配對。"""
    if platform not in PAIRING:
        raise SymbolError(f"不支援的平台：{platform!r}")
    if MANIFEST_NAME not in symbols:
        raise SymbolError(f"符號目錄缺少 {MANIFEST_NAME}")
    entries = _load_manifest(symbols[MANIFEST_NAME], platform=platform, version=version)
    listed = {entry["binary"] for entry in entries}
    if listed != set(binaries):
        raise SymbolError(
            f"{MANIFEST_NAME} 列出的執行檔與版本根 bin/ 不符：missing={sorted(set(binaries) - listed)} "
            f"extra={sorted(listed - set(binaries))}"
        )
    expected_files = {MANIFEST_NAME} | {entry["debug_file"] for entry in entries}
    if set(symbols) != expected_files:
        raise SymbolError(
            f"符號目錄檔案不符：missing={sorted(expected_files - set(symbols))} "
            f"extra={sorted(set(symbols) - expected_files)}"
        )
    report = []
    for entry in sorted(entries, key=lambda item: item["binary"]):
        binary = binaries[entry["binary"]]
        debug = symbols[entry["debug_file"]]
        if _sha256(binary) != entry["binary_sha256"]:
            raise SymbolError(f"{entry['binary']} 的 SHA-256 與 {MANIFEST_NAME} 不符（執行檔與符號檔不是同一次建置）")
        if _sha256(debug) != entry["debug_sha256"]:
            raise SymbolError(f"{entry['debug_file']} 的 SHA-256 與 {MANIFEST_NAME} 不符")
        for label, data in ((entry["binary"], binary), (entry["debug_file"], debug)):
            if _format(data) != FORMAT[platform]:
                raise SymbolError(f"{label} 不是 {platform} 的 {FORMAT[platform].upper()} 檔案")
        residue = debug_residue(binary)
        if residue:
            raise SymbolError(f"{entry['binary']} 未剝除乾淨：{residue}")
        if not _has_debug_info(debug):
            raise SymbolError(f"{entry['debug_file']} 不含除錯資訊（.debug_info）")
        build_id = None
        if platform == "linux":
            build_id = elf_build_id(binary)
            if build_id is None:
                raise SymbolError(f"{entry['binary']} 沒有 GNU build-id")
            debug_id = elf_build_id(debug)
            if debug_id != build_id or entry["build_id"] != build_id:
                raise SymbolError(
                    f"{entry['binary']} build-id 不符：執行檔={build_id} 符號檔={debug_id} "
                    f"{MANIFEST_NAME}={entry['build_id']}"
                )
        else:
            if entry["build_id"] is not None:
                raise SymbolError(f"{MANIFEST_NAME} Windows 項目的 build_id 必須為 null（以 SHA-256 配對）")
            # SYMBOLS.json 的雜湊是依當下檔案寫出的；同一次建置的證明來自剝除時寫進執行檔的 .gnu_debuglink。
            link = pe_debuglink(binary)
            if link is None:
                raise SymbolError(f"{entry['binary']} 沒有 {DEBUGLINK_SECTION}（剝除後須以 objcopy --add-gnu-debuglink 指向符號檔）")
            link_name, link_crc = link
            if link_name != entry["debug_file"]:
                raise SymbolError(f"{entry['binary']} 的 {DEBUGLINK_SECTION} 指向 {link_name!r}，預期 {entry['debug_file']!r}")
            if link_crc != zlib.crc32(debug):
                raise SymbolError(
                    f"{entry['binary']} 的 {DEBUGLINK_SECTION} CRC32={link_crc:08x}，{entry['debug_file']} 實際為 "
                    f"{zlib.crc32(debug):08x}（執行檔與符號檔不是同一次建置）"
                )
        report.append({"binary": entry["binary"], "build_id": build_id, "debug_file": entry["debug_file"]})
    return {"platform": platform, "pairing": PAIRING[platform], "bundle_version": version, "files": report}


# ---- 目錄介面（mkbundle） ----


def _read_flat_dir(directory: Path, *, what: str, skip: frozenset[str] = frozenset()) -> dict[str, bytes]:
    if directory.is_symlink() or not directory.is_dir():
        raise SymbolError(f"{what}不存在或不是一般目錄：{directory}")
    found: dict[str, bytes] = {}
    for path in sorted(directory.iterdir()):
        if path.name in skip:
            continue
        if path.is_symlink() or not path.is_file():
            raise SymbolError(f"{what}只允許一般檔案：{path}")
        found[path.name] = path.read_bytes()
    return found


def _binaries(bin_dir: Path) -> dict[str, bytes]:
    return {f"bin/{name}": data for name, data in _read_flat_dir(bin_dir, what="版本根 bin/ ").items()}


def write_manifest(*, platform: str, version: str, bin_dir: Path, symbols_dir: Path) -> dict[str, Any]:
    """依版本根 ``bin/`` 與符號目錄內的 ``.debug`` 寫出 ``SYMBOLS.json``（覆寫既有檔）。"""
    if platform not in PAIRING:
        raise SymbolError(f"不支援的平台：{platform!r}")
    files = []
    for relative, binary in sorted(_binaries(bin_dir).items()):
        name = relative[4:]
        debug_path = symbols_dir / f"{name}{DEBUG_SUFFIX}"
        if debug_path.is_symlink() or not debug_path.is_file():
            raise SymbolError(f"缺少 {name} 的符號檔：{debug_path}")
        debug = debug_path.read_bytes()
        files.append({
            "binary": relative,
            "binary_sha256": _sha256(binary),
            "build_id": elf_build_id(binary) if platform == "linux" else None,
            "debug_file": debug_path.name,
            "debug_sha256": _sha256(debug),
        })
    manifest = {
        "schema_version": SCHEMA_VERSION,
        "bundle_version": version,
        "platform": platform,
        "pairing": PAIRING[platform],
        "files": files,
    }
    (symbols_dir / MANIFEST_NAME).write_text(
        json.dumps(manifest, ensure_ascii=False, indent=2, sort_keys=True) + "\n", encoding="utf-8", newline="\n"
    )
    return manifest


def verify_dir(*, platform: str, version: str, bin_dir: Path, symbols_dir: Path) -> dict[str, Any]:
    symbols = _read_flat_dir(symbols_dir, what="符號目錄", skip=frozenset({OWNER_MARKER}))
    return verify_pairing(platform=platform, version=version, binaries=_binaries(bin_dir), symbols=symbols)


def _cmd_write_manifest(args: argparse.Namespace) -> dict[str, Any]:
    write_manifest(platform=args.platform, version=args.version, bin_dir=args.bin_dir, symbols_dir=args.symbols_dir)
    return verify_dir(platform=args.platform, version=args.version, bin_dir=args.bin_dir, symbols_dir=args.symbols_dir)


def _cmd_verify_dir(args: argparse.Namespace) -> dict[str, Any]:
    return verify_dir(platform=args.platform, version=args.version, bin_dir=args.bin_dir, symbols_dir=args.symbols_dir)


def build_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(description="發布執行檔的符號檔配對（v053 S3）")
    commands = parser.add_subparsers(dest="command", required=True)
    for name, handler, help_text in (
        ("write-manifest", _cmd_write_manifest, "寫出 SYMBOLS.json 並立即驗證配對"),
        ("verify-dir", _cmd_verify_dir, "驗證版本根 bin/ 與符號目錄配對"),
    ):
        command = commands.add_parser(name, help=help_text)
        command.add_argument("--platform", choices=sorted(PAIRING), required=True)
        command.add_argument("--version", required=True)
        command.add_argument("--bin-dir", type=Path, required=True)
        command.add_argument("--symbols-dir", type=Path, required=True)
        command.set_defaults(handler=handler)
    return parser


def _utf8_stdio() -> None:
    """Windows runner 的 stdout／stderr 是 cp1252，且以 `python -I` 執行時忽略 PYTHONIOENCODING；印中文前改成 UTF-8。"""
    for stream in (sys.stdout, sys.stderr):
        reconfigure = getattr(stream, "reconfigure", None)
        if reconfigure is not None:
            reconfigure(encoding="utf-8", errors="backslashreplace")


def main(argv: list[str] | None = None) -> int:
    _utf8_stdio()
    args = build_parser().parse_args(argv)
    try:
        report = args.handler(args)
    except (SymbolError, OSError) as exc:
        print(f"release_symbols: {exc}", file=sys.stderr)
        return 1
    print(json.dumps(report, ensure_ascii=False, sort_keys=True))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
