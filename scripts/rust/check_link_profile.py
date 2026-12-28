#!/usr/bin/env python3
"""正式 bundle 執行檔的連結設定核對器（v053 裁決「執行檔瘦身」R7、R8；Linux／Windows 共用）。

建包時（`mkbundle.sh`、`mkbundle-windows.ps1`）對**放進安裝包的（剝除後）執行檔**核對：

1. **符號版本不高於 0.5.2**（Linux）：`readelf -V` 的版本需求，每個程式庫標籤（`GLIBC`、`GCC`）取數值最大者，
   不得高於 `scripts/rust/link_baseline_052.json` 登記的 0.5.2 安裝包；基準沒有的程式庫標籤一律拒收。
   `GLIBC_ABI_DT_RELR` 是 lld 在 RELR 時可能加上的標記（glibc 2.36 起提供），只在基準的 GLIBC 版本不低於 2.36 時放行。
2. **RELR 已啟用**（Linux）：動態區段有 `RELR` 標籤，且有 `.relr.dyn` 區段；沒有就代表 `-z pack-relative-relocs` 沒生效
   （例如連結器換成不認得旗標的、或 `RUSTFLAGS` 蓋掉了設定）。
3. **panic 仍是 unwind**（Linux）：動態符號有未定義的 `_Unwind_RaiseException`（unwind 的 panic 執行期以它啟動展開；`panic=abort` 連結的是
   panic_abort，不會引用它。`_Unwind_Resume` 不能當證據：預先編好的標準函式庫自帶 landing pad，abort 的建置也會引用它，實測兩種建置都有）。
   op lane 靠 unwind 攔 panic，這一道抓得到有人在剖面以外的地方（`RUSTFLAGS`、`--config`）改成 abort。
4. **建置路徑不外洩**（兩個平台）：`--forbid-path` 指定的路徑（工作樹、target 目錄）不得出現在執行檔裡，
   也不得出現在分離的除錯符號檔（`--debug-file`）裡，否則同一 commit 在不同目錄建出的位元組會不同（R8）。
   剝除後的執行檔不含這些路徑，路徑留在 `.debug` 的 `DW_AT_comp_dir` 與行號表；`.debug` 的 build-id 與 CRC32 又經
   `.gnu_debuglink` 影響剝除後的執行檔與內嵌的指紋，所以只掃執行檔會讓不可重現的建置過關（V053-16bb798-1）。
   Linux 的 `.debug` 以 `objcopy --compress-debug-sections=zlib` 壓縮，路徑只在解壓之後才找得到，這裡先以
   `objcopy --decompress-debug-sections` 解到暫存目錄再掃；Windows 的 `.debug` 不壓縮，直接掃。
   registry 相依的原始碼路徑含 `CARGO_HOME`，不在此列（見 docs/rust-link-size.md）。

Windows 沒有 ELF 的版本需求與 RELR，只做第 4 項。
"""
from __future__ import annotations

import argparse
import json
import os
import pathlib
import re
import subprocess
import sys
import tempfile

DEFAULT_BASELINE = pathlib.Path(__file__).resolve().with_name("link_baseline_052.json")
# 非數字版本的標記 → 它出現時，基準的 GLIBC 至少要有的版本。
SPECIAL_TAGS = {"GLIBC_ABI_DT_RELR": (2, 36)}
NEED_ENTRY = re.compile(r"Name:\s+(\S+)\s+Flags:")
NUMERIC_TAG = re.compile(r"^([A-Za-z][A-Za-z0-9]*)_([0-9]+(?:\.[0-9]+)*)$")
ROLES = {"serialwrapd": "serialwrapd", "serialwrapd.exe": "serialwrapd", "serialwrap": "serialwrap", "serialwrap.exe": "serialwrap",
         # 分享用執行檔（issue 414）是 0.5.3 新增的，比照主 CLI 的基準：不得要求比它更新的系統。
         "serialwrap-share-client": "serialwrap", "serialwrap-share.exe": "serialwrap"}


def _version(text: str) -> tuple[int, ...]:
    return tuple(int(part) for part in text.split("."))


def parse_version_needs(readelf_v: str) -> dict[str, tuple[int, ...]]:
    """`readelf -V` 的版本需求（`.gnu.version_r`）→ {程式庫標籤: 數值最大的版本}；非數字標記以空 tuple 記錄。"""
    needs: dict[str, tuple[int, ...]] = {}
    for match in NEED_ENTRY.finditer(readelf_v):
        name = match.group(1)
        numeric = NUMERIC_TAG.match(name)
        if numeric is None:
            needs.setdefault(name, ())
            continue
        family, version = numeric.group(1), _version(numeric.group(2))
        if version > needs.get(family, ()):
            needs[family] = version
    return needs


def version_problems(needs: dict[str, tuple[int, ...]], baseline: dict[str, str]) -> list[str]:
    problems = []
    for family, version in sorted(needs.items()):
        if version == ():
            minimum = SPECIAL_TAGS.get(family)
            glibc = _version(baseline["GLIBC"]) if "GLIBC" in baseline else ()
            if minimum is None:
                problems.append(f"版本標記 {family} 不在允許清單")
            elif glibc < minimum:
                problems.append(f"版本標記 {family} 需要 glibc {'.'.join(map(str, minimum))} 以上，基準的 GLIBC 只有 {baseline.get('GLIBC')}")
            continue
        if family not in baseline:
            problems.append(f"{family} 的版本需求 {'.'.join(map(str, version))} 不在 0.5.2 的基準裡（新增了程式庫標籤）")
        elif version > _version(baseline[family]):
            problems.append(f"{family} 版本需求 {'.'.join(map(str, version))} 高於 0.5.2 的 {baseline[family]}")
    return problems


def has_relr(readelf_d: str, readelf_s: str) -> bool:
    return bool(re.search(r"\(RELR\)", readelf_d)) and bool(re.search(r"\.relr\.dyn\s+RELR", readelf_s))


def has_unwind_runtime(dynsyms: str) -> bool:
    return bool(re.search(r"\bUND\s+_Unwind_RaiseException\b", dynsyms))


def leaked_paths(data: bytes, roots: list[str]) -> list[str]:
    """roots 之中出現在 data 裡的路徑（結尾斜線不計；後面接路徑字元的相似前綴，例如 /a/b2 對 /a/b，不算）。"""
    leaked = []
    for root in sorted({r.rstrip("/") for r in roots if r.rstrip("/")}):
        pattern = re.escape(root.encode()) + rb"(?![A-Za-z0-9_.\-])"
        if re.search(pattern, data):
            leaked.append(root)
    return leaked


def _debug_bytes(debug: pathlib.Path, platform: str) -> bytes:
    """分離的除錯符號檔的內容；Linux 的 `.debug` 是 zlib 壓縮過的，先解壓（路徑只在解壓之後才找得到）。"""
    if platform != "linux":
        return debug.read_bytes()
    objcopy = os.environ.get("OBJCOPY") or "objcopy"
    with tempfile.TemporaryDirectory(prefix="sw-debug-") as tmp:
        out = pathlib.Path(tmp) / "decompressed"
        try:
            subprocess.run([objcopy, "--decompress-debug-sections", str(debug), str(out)],
                           check=True, capture_output=True, text=True, timeout=300)
        except subprocess.CalledProcessError as error:
            raise RuntimeError(f"{objcopy} --decompress-debug-sections {debug.name} 失敗：{error.stderr.strip()}") from error
        except (OSError, subprocess.SubprocessError) as error:
            raise RuntimeError(f"{objcopy} --decompress-debug-sections {debug.name} 失敗：{error}") from error
        return out.read_bytes()


def check_debug_file(debug: pathlib.Path, platform: str, forbid: list[str]) -> list[str]:
    return [f"{debug.name}: 除錯符號檔內含建置路徑 {path}，須以 --remap-path-prefix 換掉，否則不同目錄建出的位元組會不同（R8）"
            for path in leaked_paths(_debug_bytes(debug, platform), forbid)]


def _readelf(args: list[str], binary: pathlib.Path) -> str:
    try:
        done = subprocess.run(["readelf", "-W", *args, str(binary)], check=True, capture_output=True, text=True, timeout=120)
    except (OSError, subprocess.SubprocessError) as error:
        raise RuntimeError(f"readelf {' '.join(args)} 失敗：{error}") from error
    return done.stdout


def check_binary(binary: pathlib.Path, platform: str, baseline: dict, forbid: list[str]) -> list[str]:
    role = ROLES.get(binary.name)
    if role is None:
        return [f"無法由檔名 {binary.name!r} 判斷角色（只接受 {sorted(ROLES)}）"]
    problems: list[str] = []
    if platform == "linux":
        if role not in baseline["linux"]:
            return [f"基準沒有 {role} 的登記"]
        problems += [f"{binary.name}: {p}" for p in version_problems(parse_version_needs(_readelf(["-V"], binary)), baseline["linux"][role])]
        if not has_relr(_readelf(["-d"], binary), _readelf(["-S"], binary)):
            problems.append(f"{binary.name}: 沒有 RELR（-z pack-relative-relocs 未生效）")
        if not has_unwind_runtime(_readelf(["--dyn-syms"], binary)):
            problems.append(f"{binary.name}: 沒有引用 _Unwind_RaiseException，panic 可能被改成 abort（op lane 靠 unwind）")
    leaked = leaked_paths(binary.read_bytes(), forbid)
    problems += [f"{binary.name}: 內含建置路徑 {path}，不同目錄建出的位元組會不同（R8）" for path in leaked]
    return problems


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--binary", action="append", default=[], type=pathlib.Path, help="放進安裝包的（剝除後）執行檔（可重複）")
    parser.add_argument("--debug-file", action="append", default=[], type=pathlib.Path, help="分離的除錯符號檔（可重複）；只核對建置路徑不外洩")
    parser.add_argument("--platform", choices=("linux", "windows"), required=True)
    parser.add_argument("--baseline", type=pathlib.Path, default=DEFAULT_BASELINE)
    parser.add_argument("--forbid-path", action="append", default=[], help="不得出現在執行檔內的路徑（可重複）")
    args = parser.parse_args(argv)
    if not args.binary and not args.debug_file:
        parser.error("至少要有一個 --binary 或 --debug-file")
    baseline = json.loads(args.baseline.read_text(encoding="utf-8"))
    problems: list[str] = []
    try:
        for binary in args.binary:
            if not binary.is_file():
                problems.append(f"找不到 {binary}")
                continue
            problems += check_binary(binary, args.platform, baseline, args.forbid_path)
        for debug in args.debug_file:
            if not debug.is_file():
                problems.append(f"找不到 {debug}")
                continue
            problems += check_debug_file(debug, args.platform, args.forbid_path)
    except RuntimeError as error:
        print(f"check_link_profile: {error}", file=sys.stderr)
        return 2
    if problems:
        for problem in problems:
            print(f"check_link_profile: {problem}", file=sys.stderr)
        return 1
    checked = [b.name for b in args.binary] + [d.name for d in args.debug_file]
    print(f"check_link_profile: OK（{args.platform}：{', '.join(checked)}）")
    return 0


if __name__ == "__main__":
    # Windows runner 的主控台編碼是 cp1252，直接印中文會 UnicodeEncodeError（-I 模式也不吃 PYTHONIOENCODING）。
    for stream in (sys.stdout, sys.stderr):
        reconfigure = getattr(stream, "reconfigure", None)
        if reconfigure is not None:
            reconfigure(encoding="utf-8", errors="backslashreplace")
    sys.exit(main())
