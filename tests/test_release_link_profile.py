"""發布執行檔的建置設定守門（v053 裁決「執行檔瘦身」R7、R8）。

R7：fat LTO、`codegen-units=1`、ICF、RELR；分 crate 最佳化等級（預設 `"z"`；原訂 `sw-proto`、`sw-core` 用 `"s"`，
實測 R5 的 CPU 列過不了，熱路徑改為 sw-proto 用 3、sw-core 用 2、regex 搜尋相關 crate 用 `"s"`，見 docs/rust-link-size.md）。
**不得改 `panic="abort"`**（op lane 靠 unwind 攔 panic），不得提高執行所需的 glibc 版本（與 0.5.2 的安裝包比較符號版本）。
R8：同一 commit 建兩次位元組相同。

守門共三道，本檔負責前兩道：

1. 設定面：`Cargo.toml` 的 release 剖面、`.cargo/config.toml` 的 ICF／RELR（只給 Linux 目標；放 build.rs 會違反平台 cfg 邊界）、
   整個 repo 沒有任何 `panic=abort` 的設定；
2. 核對器面：`scripts/rust/check_link_profile.py` 的純函式（符號版本不高於 0.5.2、RELR、unwind、建置路徑外洩），
   以及兩支建包腳本在組裝之前呼叫核對器；
3. 實際建出的執行檔由 `mkbundle.sh`／`mkbundle-windows.ps1` 呼叫核對器（上一點），
   可重現性由 `scripts/rust/check_reproducible_build.sh` 以兩個不同目錄各建一次實測（腳本本身的行為見 tests/test_release_link_profile_tools.py）。
"""
from __future__ import annotations

import importlib.util
import json
import re
import tomllib
from pathlib import Path

import pytest

ROOT = Path(__file__).resolve().parents[1]
pytestmark = [pytest.mark.core_portable, pytest.mark.memory_only]

CHECKER = ROOT / "scripts/rust/check_link_profile.py"
BASELINE = ROOT / "scripts/rust/link_baseline_052.json"
CARGO_CONFIG = ROOT / ".cargo/config.toml"
# Linux 目標的連結選項（lld 的旗標；rustc 1.96 在 x86_64 Linux 預設就用 rust-lld）。
LINK_ARGS = ("-Wl,--icf=all", "-Wl,-z,pack-relative-relocs")


def _load_checker():
    assert CHECKER.is_file(), "scripts/rust/check_link_profile.py 不存在"
    spec = importlib.util.spec_from_file_location("check_link_profile", CHECKER)
    module = importlib.util.module_from_spec(spec)
    assert spec.loader is not None
    spec.loader.exec_module(module)
    return module


def _cargo() -> dict:
    return tomllib.loads((ROOT / "Cargo.toml").read_text(encoding="utf-8"))


# ------------------------------------------------------------------ 設定面


def test_release_profile_is_fat_lto_single_codegen_unit_unwind():
    release = _cargo()["profile"]["release"]
    assert release["lto"] == "fat"
    assert release["codegen-units"] == 1
    assert release["panic"] == "unwind"
    assert release["opt-level"] == "z"


def test_per_crate_opt_levels_are_the_measured_ones():
    """預設 "z"；熱路徑的 crate 另設。裁決 R7 原訂 sw-proto、sw-core 為 "s"，實測 R5 的 CPU 列過不了（docs/rust-link-size.md），
    所以 sw-proto 用 3、sw-core 用 2、regex 搜尋相關的 crate 用 "s"；任何改動都要連同量測一起進來，不得只為了縮小體積調低。"""
    packages = _cargo()["profile"]["release"].get("package", {})
    assert {name: cfg["opt-level"] for name, cfg in packages.items()} == {
        "sw-proto": 3,
        "sw-core": 2,
        "regex-automata": "s",
        "regex-syntax": "s",
        "aho-corasick": "s",
        "memchr": "s",
        "fancy-regex": "s",
    }


def test_no_panic_abort_anywhere():
    """op lane 靠 unwind 攔 panic：任何剖面、任何 rustflags 都不得改成 abort。"""
    hits = []
    scanned = [ROOT / "Cargo.toml", *sorted((ROOT / "crates").glob("*/Cargo.toml")), *sorted((ROOT / "vendor").glob("*/Cargo.toml"))]
    cargo_config = ROOT / ".cargo/config.toml"
    if cargo_config.exists():
        scanned.append(cargo_config)
    for path in scanned:
        for number, line in enumerate(path.read_text(encoding="utf-8").splitlines(), 1):
            code = line.split("#", 1)[0]
            if re.search(r"panic\s*=\s*[\"']abort[\"']", code) or "panic=abort" in code.replace(" ", ""):
                hits.append(f"{path.relative_to(ROOT)}:{number}")
    assert hits == []


def test_cargo_config_adds_icf_and_relr_only_for_the_linux_target():
    config = tomllib.loads(CARGO_CONFIG.read_text(encoding="utf-8"))
    flags = config["target"]["x86_64-unknown-linux-gnu"]["rustflags"]
    pairs = [flags[i + 1] for i, flag in enumerate(flags) if flag == "-C"]
    for arg in LINK_ARGS:
        assert f"link-arg={arg}" in pairs, arg
    assert set(config["target"]) == {"x86_64-unknown-linux-gnu"}, "ICF／RELR 是 lld 的 Linux 旗標，不得套到其他目標"
    assert "rustflags" not in config.get("build", {}), "[build] rustflags 會套到所有目標（含 Windows）"


def test_no_crate_has_a_build_script():
    """平台 cfg 邊界（arch §2.1）只允許 sw-pal 有 build script；連結選項因此放在 .cargo/config.toml。"""
    scripts = sorted(path.parent.name for path in (ROOT / "crates").glob("*/build.rs"))
    assert scripts == [] or scripts == ["sw-pal"]


# ------------------------------------------------------------------ 核對器：符號版本


READELF_V = """\

Version needs section '.gnu.version_r' contains 3 entries:
 Addr: 0x0000000000000a44  Offset: 0x00000a44  Link: 8 (.dynstr)
  000000: Version: 1  File: libgcc_s.so.1  Cnt: 3
  0x0030:   Name: GCC_3.0  Flags: none  Version: 4
  0x0040:   Name: GCC_3.3  Flags: none  Version: 9
  0x0050:   Name: GCC_4.2.0  Flags: none  Version: 16
  0x0010: Version: 1  File: libc.so.6  Cnt: 4
  0x0060:   Name: GLIBC_2.2.5  Flags: none  Version: 3
  0x0070:   Name: GLIBC_2.14  Flags: none  Version: 5
  0x0080:   Name: GLIBC_2.39  Flags: none  Version: 8
  0x0090:   Name: GLIBC_2.9  Flags: none  Version: 7
"""


def test_parse_version_needs_takes_the_numeric_maximum_per_library():
    needs = _load_checker().parse_version_needs(READELF_V)
    assert needs == {"GCC": (4, 2, 0), "GLIBC": (2, 39)}


def test_version_problems_accepts_equal_and_lower():
    checker = _load_checker()
    baseline = {"GLIBC": "2.39", "GCC": "4.2.0"}
    assert checker.version_problems({"GLIBC": (2, 39), "GCC": (4, 2, 0)}, baseline) == []
    assert checker.version_problems({"GLIBC": (2, 34)}, baseline) == []


def test_version_problems_rejects_a_higher_glibc_or_gcc_or_unknown_library():
    checker = _load_checker()
    baseline = {"GLIBC": "2.39", "GCC": "4.2.0"}
    assert any("GLIBC" in p for p in checker.version_problems({"GLIBC": (2, 40)}, baseline))
    assert any("GCC" in p for p in checker.version_problems({"GCC": (4, 3, 0)}, baseline))
    assert any("CXXABI" in p for p in checker.version_problems({"CXXABI": (1, 3)}, baseline))


def test_baseline_covers_both_linux_binaries_and_matches_installer_minimum():
    data = json.loads(BASELINE.read_text(encoding="utf-8"))
    assert set(data["linux"]) == {"serialwrapd", "serialwrap"}
    install = (ROOT / "install.sh").read_text(encoding="utf-8")
    minimum = tuple(int(x) for x in re.search(r'^MIN_GLIBC="([0-9.]+)"', install, re.M).group(1).split("."))
    for name, needs in data["linux"].items():
        assert tuple(int(x) for x in needs["GLIBC"].split(".")) <= minimum, name
        assert set(needs) <= {"GLIBC", "GCC"}, name


# ------------------------------------------------------------------ 核對器：RELR、unwind、路徑外洩


READELF_D = """\
 0x0000000000000001 (NEEDED)             Shared library: [libc.so.6]
 0x0000000000000024 (RELR)               0x1600
 0x0000000000000023 (RELRSZ)             200 (bytes)
 0x0000000000000025 (RELRENT)            8 (bytes)
"""
READELF_S = "  [10] .relr.dyn         RELR             0000000000001600  00001600\n"


def test_has_relr_needs_the_dynamic_tag_and_the_section():
    checker = _load_checker()
    assert checker.has_relr(READELF_D, READELF_S) is True
    assert checker.has_relr(READELF_D, "  [10] .rela.dyn         RELA             0000000000001600\n") is False
    assert checker.has_relr(" 0x0000000000000001 (NEEDED)  Shared library: [libc.so.6]\n", READELF_S) is False


def test_has_unwind_runtime_needs_an_undefined_raise_exception():
    """`_Unwind_Resume` 不是證據：預先編好的標準函式庫自帶 landing pad，panic=abort 的建置也會引用它（以舊的 abort 建置實測）。"""
    checker = _load_checker()
    raise_exc = "     7: 0000000000000000     0 FUNC    GLOBAL DEFAULT  UND _Unwind_RaiseException@GCC_3.0 (4)\n"
    resume = "     6: 0000000000000000     0 FUNC    GLOBAL DEFAULT  UND _Unwind_Resume@GCC_3.0 (4)\n"
    assert checker.has_unwind_runtime(resume + raise_exc) is True
    assert checker.has_unwind_runtime(resume) is False
    assert checker.has_unwind_runtime("     6: 0000000000000000     0 FUNC    GLOBAL DEFAULT  UND abort@GLIBC_2.2.5 (2)\n") is False


def test_leaked_paths_finds_workspace_and_target_roots_but_not_prefix_lookalikes():
    checker = _load_checker()
    blob = b"\x00panic at /build/src/crates/sw-core/src/lib.rs\x00other /build/src2/x\x00"
    assert checker.leaked_paths(blob, ["/build/src"]) == ["/build/src"]
    assert checker.leaked_paths(blob, ["/elsewhere"]) == []
    assert checker.leaked_paths(blob, ["/build/src/", "/build/src"]) == ["/build/src"]


# ------------------------------------------------------------------ 建包腳本呼叫核對器


def test_mkbundle_scripts_call_the_link_checker_on_the_packaged_binaries():
    sh = (ROOT / "scripts/rust/mkbundle.sh").read_text(encoding="utf-8")
    ps1 = (ROOT / "scripts/rust/mkbundle-windows.ps1").read_text(encoding="utf-8")
    assert "check_link_profile.py" in sh and "check_link_profile.py" in ps1
    # 核對放進 bundle 的（剝除後）檔案：Linux 在剝除之後那一次引擎核對旁邊，且要求 RELR 與 unwind。
    after_strip = sh[sh.index("split_release_symbols \"$BIN_SRC\""):]
    assert "check_link_profile.py" in after_strip
    assert "--platform windows" in ps1 or "'windows'" in ps1


def test_reproducible_build_script_builds_in_two_directories_and_compares_bytes():
    """文字面的最低要求；腳本能不能真的跑通由 tests/test_release_link_profile_tools.py 在小型 Git 儲存庫上實跑。"""
    script = ROOT / "scripts/rust/check_reproducible_build.sh"
    assert script.is_file()
    text = script.read_text(encoding="utf-8")
    code = "\n".join(line for line in text.splitlines() if not line.lstrip().startswith("#"))
    assert "cmp" in code and "CARGO_TARGET_DIR" in code
    # mkbundle.sh --release-bundle 需要可核對的 Git 工作樹（require_clean_release_source）；`git archive` 展開的目錄沒有 .git，
    # 每次都會以 exit 3 停在建置之前（V053-16bb798-3），所以來源必須是帶 .git 的乾淨工作樹。
    assert not re.search(r"\bgit\b[^\n]*\barchive\b", code), "git archive 展開的目錄沒有 .git"


def test_mkbundle_scripts_also_check_the_split_debug_files_for_build_paths():
    """剝除後的執行檔不含路徑，路徑留在分離的除錯符號檔（DW_AT_comp_dir、行號表）：核對器也要掃 .debug（V053-16bb798-1）。"""
    sh = (ROOT / "scripts/rust/mkbundle.sh").read_text(encoding="utf-8")
    ps1 = (ROOT / "scripts/rust/mkbundle-windows.ps1").read_text(encoding="utf-8")
    link_call_sh = sh[sh.index("check_link_profile.py"):]
    assert '--debug-file "$SYMBOL_STAGE/$CLI_NAME.debug"' in link_call_sh
    assert '--debug-file "$SYMBOL_STAGE/$DAEMON_NAME.debug"' in link_call_sh
    link_call_ps1 = ps1[ps1.index("check_link_profile.py"):]
    assert "--debug-file" in link_call_ps1


def test_windows_bundle_script_remaps_source_and_target_paths_in_every_cargo_build():
    """Windows 腳本不能在本機實跑（不透過 WSL interop 執行 Windows 程式），這裡只釘文字面：
    每個 `& cargo build` 都帶 remap 設定，且設定先於第一次 cargo build 定義、鍵為 `target.<host>.rustflags`。"""
    ps1 = (ROOT / "scripts/rust/mkbundle-windows.ps1").read_text(encoding="utf-8")
    builds = [line.strip() for line in ps1.splitlines() if line.strip().startswith("& cargo build")]
    assert len(builds) >= 2
    assert all("@remapConfig" in line for line in builds), builds
    definition = ps1.index("$remapConfig")
    assert definition < ps1.index("& cargo build")
    assert "--remap-path-prefix=${SourceRoot}=/workspace" in ps1
    assert "--remap-path-prefix=${targetRoot}=/target" in ps1
    assert "target.${hostTriple}.rustflags" in ps1
    # 工作樹先於 target 目錄：兩者有包含關係時 rustc 取最後符合的那條。
    assert ps1.index("--remap-path-prefix=${SourceRoot}") < ps1.index("--remap-path-prefix=${targetRoot}")


def test_mkbundle_checks_do_not_write_to_stdout():
    """mkbundle.sh 成功時 stdout 只有 bundle 的絕對目錄（呼叫端直接取用）；每個核對腳本的訊息一律改到 stderr。"""
    text = (ROOT / "scripts/rust/mkbundle.sh").read_text(encoding="utf-8").replace("\\\n", " ")
    calls = [
        line.strip()
        for line in text.splitlines()
        if line.strip().startswith("python3 ") and re.search(r"/scripts/rust/(check_\w+|third_party_licenses)\.py", line)
    ]
    assert len(calls) >= 7, calls
    assert [line for line in calls if not line.endswith(">&2")] == []
