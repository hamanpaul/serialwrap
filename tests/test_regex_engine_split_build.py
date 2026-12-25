"""daemon 與 CLI 必須分開建置（v053 裁決「執行檔瘦身」R3）。

cargo 會合併同一次建置的 feature：`cargo build -p sw-daemon -p sw-cli`（或 `--workspace`）會讓 CLI 跟著 daemon 帶上 lazy DFA。
所以所有產出執行檔的路徑都要各自呼叫 cargo；建包時以 `scripts/rust/check_regex_engine.py` 核對。守門共三道，本檔負責前兩道：

1. 建包與 CI 的建置檔不得有合併建置（含 `--workspace`），也不得有沒登記理由的新合併建置；
2. 兩支建包腳本在組裝之前核對引擎標記。
3. `cargo tree` 解析單一套件時 regex-automata 的特徵集合（`test_regex_engine_cargo_tree.py`）。
"""
from __future__ import annotations

import re
from pathlib import Path

import pytest

ROOT = Path(__file__).resolve().parents[1]
pytestmark = [pytest.mark.core_portable, pytest.mark.memory_only]

# 產出出貨或測試用執行檔的建置檔：一律不得合併建置。
MUST_SPLIT = (
    "scripts/rust/mkbundle.sh",
    "scripts/rust/mkbundle-windows.ps1",
    ".github/workflows/release.yml",
    ".github/workflows/tests.yml",
    ".github/workflows/rust.yml",
    ".github/workflows/package.yml",
)
# 只在開發或歷史 gate 內使用、不產出安裝包的合併建置：行為由 R4 保證與分開建置相同，但體積與效能不同，不得拿來當出貨證據。
# 新增合併建置前須先在這裡登記理由，否則下面的掃描會失敗。
DEV_OR_GATE_ONLY = {
    "scripts/rust/p7_gate.sh": "P7 gate 的偵錯／release 建置，只供該 gate 的 A/B 比對與快照，不出貨",
    "scripts/rust/slice21_gate.sh": "Slice 2.1 gate 的 release 建置（Linux 與 Windows 交叉），只供該 gate 比對，不出貨",
    "scripts/rust/gate_shared.sh": "共用 gate 前置的偵錯與 release 建置，只供 gate 內測試，不出貨",
    "scripts/rust/slice24_exit.sh": "Slice 2.4 出口 gate 的候選建置，只供該 gate，不出貨",
    "scripts/rust/stage1_exit_driver.sh": "Stage 1 出口 driver 的 release 建置，只供該 driver，不出貨",
}
BUILD_CONTEXT = re.compile(r"cargo\s+build|BUILD_ARGS=|releasePackages")
SCAN_ROOTS = ("scripts", ".github/workflows", "tools")
SCAN_SUFFIXES = {".sh", ".ps1", ".yml", ".yaml", ".py"}


def _code_lines(path: Path) -> list[tuple[int, str]]:
    lines = []
    for number, raw in enumerate(path.read_text(encoding="utf-8").splitlines(), 1):
        stripped = raw.strip()
        if stripped.startswith("#"):
            continue
        lines.append((number, re.split(r"\s#\s", raw, maxsplit=1)[0]))
    return lines


def _combined(line: str) -> bool:
    if not BUILD_CONTEXT.search(line):
        return False
    selected = re.sub(r"--exclude[ =]\S+", "", line)  # `--workspace --exclude sw-daemon --exclude sw-cli` 並沒有選到那兩支
    both = "sw-daemon" in selected and "sw-cli" in selected
    workspace = "--workspace" in line and not ("--exclude sw-daemon" in line and "--exclude sw-cli" in line)
    return both or workspace


def _combined_in(relative: str) -> list[str]:
    return [f"{relative}:{number}: {line.strip()}" for number, line in _code_lines(ROOT / relative) if _combined(line)]


@pytest.mark.parametrize("relative", MUST_SPLIT)
def test_shipping_and_ci_build_files_never_merge_daemon_and_cli(relative: str):
    assert _combined_in(relative) == []


def test_every_build_file_names_the_two_executables_separately():
    for relative in ("scripts/rust/mkbundle.sh", "scripts/rust/mkbundle-windows.ps1", ".github/workflows/release.yml",
                     ".github/workflows/tests.yml"):
        text = "\n".join(line for _, line in _code_lines(ROOT / relative))
        assert re.search(r"-p['\", ]+sw-daemon|-p sw-daemon", text), relative
        assert re.search(r"-p['\", ]+sw-cli|-p sw-cli", text), relative


def test_new_merged_builds_must_be_registered():
    unexpected = []
    for base in SCAN_ROOTS:
        for path in sorted((ROOT / base).rglob("*")):
            relative = path.relative_to(ROOT).as_posix()
            if not path.is_file() or path.suffix not in SCAN_SUFFIXES or relative in MUST_SPLIT or relative in DEV_OR_GATE_ONLY:
                continue
            if path.suffix == ".py" and not relative.startswith("scripts/rust/"):
                continue
            try:
                unexpected.extend(_combined_in(relative))
            except UnicodeDecodeError:
                continue
    assert unexpected == [], "合併建置未登記（請改成各自的 cargo 呼叫，或在 DEV_OR_GATE_ONLY 登記理由）"


def test_registered_dev_or_gate_files_still_need_their_entry():
    """登記表不得累積過期項目：列了卻沒有合併建置的檔案要移除。"""
    stale = [relative for relative in DEV_OR_GATE_ONLY if not _combined_in(relative)]
    assert stale == []


def test_bundle_scripts_check_the_regex_engine_before_assembling():
    shell = (ROOT / "scripts/rust/mkbundle.sh").read_text(encoding="utf-8")
    assembly = shell.index("# cargo 建置成功後才動輸出目錄")
    calls = [match.start() for match in re.finditer(r"check_regex_engine\.py", shell)]
    assert calls and all(position < assembly for position in calls)
    # 檢查的是實際放進安裝包的（剝除後）檔案，以及剝除前的 cargo 原檔。
    assert re.search(r'check_regex_engine\.py"?\s+\\?\s*--binary "\$BIN_SRC" --binary "\$DAEMON_SRC"', shell)
    assert len(calls) >= 2
    powershell = (ROOT / "scripts/rust/mkbundle-windows.ps1").read_text(encoding="utf-8-sig")
    check = powershell.index("(Join-Path $ScriptRoot 'check_regex_engine.py')")
    # 剝除後的檔案才複製進 bundle；核對必須在複製與組裝（manifest）之前，預編路徑也一樣。
    assert check < powershell.index("Copy-Item -LiteralPath (Join-Path $SymbolStage $name) -Destination (Join-Path $VBin $name)")
    assert check < powershell.index("'manifest', '--version-dir'")
    assert "Join-Path $SymbolStage 'serialwrap.exe'" in powershell[check:check + 400]
    assert "Join-Path $SymbolStage 'serialwrapd.exe'" in powershell[check:check + 400]


def _checker_expected() -> dict[str, str]:
    import importlib.util
    import sys

    path = ROOT / "scripts/rust/check_regex_engine.py"
    spec = importlib.util.spec_from_file_location("check_regex_engine_for_markers", path)
    module = importlib.util.module_from_spec(spec)
    sys.modules[spec.name] = module
    spec.loader.exec_module(module)
    return dict(module.EXPECTED)


def test_each_executable_declares_the_marker_its_role_expects():
    """標記不是由特徵推導（平台 cfg 邊界只允許 `test-fakes`，`check_cfg_boundary.py`），而是各執行檔宣告自己的角色。

    宣告是否屬實由 `check_regex_engine.py` 對建出的執行檔核對（標記與引擎程式碼不符就中止）；這裡確保三處不漂移：
    sw-proto 的兩個常數等於核對器的 `EXPECTED`，daemon 的 `main` 只引用 daemon 的標記，CLI 的 `main` 只引用 CLI 的標記。
    """
    expected = _checker_expected()
    source = (ROOT / "crates/sw-proto/src/regex_engine.rs").read_text(encoding="utf-8")
    declared = dict(re.findall(r'pub const (DAEMON|CLI)_MARKER: &str = "SW-REGEX-ENGINE=([A-Za-z0-9+_-]*);";', source))
    assert declared == {"DAEMON": expected["daemon"], "CLI": expected["cli"]}
    daemon_main = (ROOT / "crates/sw-daemon/src/main.rs").read_text(encoding="utf-8")
    cli_main = (ROOT / "crates/sw-cli/src/main.rs").read_text(encoding="utf-8")
    assert "sw_proto::regex_engine::daemon_marker()" in daemon_main
    assert "cli_marker" not in daemon_main
    assert "sw_proto::regex_engine::cli_marker()" in cli_main
    assert "daemon_marker" not in cli_main


def test_regex_engine_code_has_no_feature_or_profile_cfg():
    """cfg 邊界（`check_cfg_boundary.py`）只放行 `test`／`test-fakes`：引擎選擇只走 Cargo 特徵轉送，Rust 原始碼不得依特徵分支。"""
    for relative in (
        "crates/sw-proto/src/regex_engine.rs",
        "crates/sw-proto/tests/regex_engine_marker.rs",
        "crates/sw-proto/tests/regex_engine_fallback.rs",
    ):
        text = (ROOT / relative).read_text(encoding="utf-8")
        code = "\n".join(line for line in text.splitlines() if not line.lstrip().startswith("//"))
        assert not re.search(r"\bcfg\s*!?\s*\(", code), f"{relative} 含 cfg 謂詞"
