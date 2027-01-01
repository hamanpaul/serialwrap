"""0.5.3 A4 覆蓋率量測工具（`scripts/rust/coverage_v053/`）的行為測試（規則 K1～K7）。

全部以小型假 lcov、假原始碼樹、假豁免檔與假門檻檔驅動，不啟動 cargo、不碰實機。
每個測試函式內才載入被測模組（`_pkg()`／`_sub()`），工具缺席時每格各自失敗，而不是整個檔案 collection error。

測試分區：
- K1 分母：`src/` 內測試模組、`fakes/`、`conformance/`、`test-fakes` 掛鉤以「程式結構」扣除（cfg 求值＋括號平衡），不看檔名。
- K2 合併：缺平台、commit 不同、原始碼對不上、行號越界、量測失敗皆為「證據不足」。
- K3 豁免：逐行登記（檔案、函式、行內容雜湊、第幾次出現、分類、說明）；萬用字元、整檔、整函式、過期、失效皆失敗。
- K4／K5 門檻與輸出：未覆蓋數棘輪（只能往下調）、豁免上限 0.25%、四個數字永遠列出、未達成不得印「達標」。
- K6 執行：測試紅燈即量測失敗、不重跑、計數檔遺失偵測。
- K7 CI：`coverage.yml` 的 job 結構。
"""

from __future__ import annotations

import hashlib
import importlib
import importlib.util
import json
import re
import shutil
import sys
import tempfile
from pathlib import Path

import pytest

pytestmark = [pytest.mark.core_portable, pytest.mark.memory_only]

ROOT = Path(__file__).resolve().parents[1]
PKG_DIR = ROOT / "scripts" / "rust" / "coverage_v053"
COVERAGE_YML = ROOT / ".github" / "workflows" / "coverage.yml"

C1 = "sw-proto"
C2 = "sw-core"
CRATES = (C1, C2)
OTHER_CRATES = ("sw-pal", "sw-cli", "sw-daemon")
FILLER_RS = "pub fn ok() -> u32 {\n    1\n}\n"
COMMIT = "a" * 40
OTHER_COMMIT = "b" * 40


# --------------------------------------------------------------------------------------
# 載入與假資料工具
# --------------------------------------------------------------------------------------
def _pkg():
    name = "coverage_v053_under_test"
    if name in sys.modules:
        return sys.modules[name]
    spec = importlib.util.spec_from_file_location(
        name, PKG_DIR / "__init__.py", submodule_search_locations=[str(PKG_DIR)]
    )
    assert spec is not None and spec.loader is not None, "scripts/rust/coverage_v053 尚未存在"
    module = importlib.util.module_from_spec(spec)
    sys.modules[name] = module
    try:
        spec.loader.exec_module(module)
    except BaseException:
        sys.modules.pop(name, None)
        raise
    return module


def _sub(name: str):
    return importlib.import_module(f"{_pkg().__name__}.{name}")


def _write(root: Path, rel: str, text: str) -> Path:
    path = root / rel
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(text, encoding="utf-8")
    return path


def _ln(text: str, needle: str, nth: int = 1) -> int:
    """第 nth 個含 needle 的行號（1 起算）。"""
    seen = 0
    for i, line in enumerate(text.split("\n"), 1):
        if needle in line:
            seen += 1
            if seen == nth:
                return i
    raise AssertionError(f"找不到第 {nth} 個 {needle!r}")


def _sha(path: Path) -> str:
    # 與量測工具同一套規則：換行視為 LF（Windows 上 write_text 會寫成 CRLF）。
    return hashlib.sha256(path.read_bytes().replace(b"\r\n", b"\n")).hexdigest()


def _line_hash(text: str) -> str:
    return hashlib.sha256(text.strip().encode("utf-8")).hexdigest()


def _lcov(per_file: dict[str, dict[int, int]], *, prefix: str = "/work/repo/") -> str:
    out = []
    for rel, lines in per_file.items():
        out.append(f"SF:{prefix}{rel}")
        for n, c in sorted(lines.items()):
            out.append(f"DA:{n},{c}")
        out.append(f"LF:{len(lines)}")
        out.append(f"LH:{sum(1 for c in lines.values() if c > 0)}")
        out.append("end_of_record")
    return "\n".join(out) + "\n"


def _platform(
    out: Path,
    root: Path,
    platform: str,
    per_file: dict[str, dict[int, int]],
    *,
    commit: str = COMMIT,
    dirty: bool = False,
    run_ok: bool = True,
    prefix: str = "/work/repo/",
    sources: dict[str, str] | None = None,
    failed: list[str] | None = None,
) -> Path:
    """寫一個平台的輸出目錄（lcov.info＋meta.json）；sources 預設為目前樹內所有 crates/*/src/**/*.rs 的 sha256。"""
    out.mkdir(parents=True, exist_ok=True)
    (out / "lcov.info").write_text(_lcov(per_file, prefix=prefix), encoding="utf-8")
    if sources is None:
        sources = {
            p.relative_to(root).as_posix(): _sha(p)
            for p in sorted((root / "crates").glob("*/src/**/*.rs"))
        }
    meta = {
        "schema": 1,
        "platform": platform,
        "commit": commit,
        "dirty": dirty,
        "run_ok": run_ok,
        "failed_binaries": failed or [],
        "sources": sources,
        "selfcheck": {"ok": True, "message": "假自檢通過"},
        # 量測時 coverage map 的檔案清單與行數（runner 由 llvm-cov 匯出寫入）
        "coverage_map": {rel: len(lines) for rel, lines in per_file.items()},
    }
    (out / "meta.json").write_text(json.dumps(meta, ensure_ascii=False), encoding="utf-8")
    return out


def _exemptions(path: Path, entries: list[dict]) -> Path:
    path.write_text(json.dumps({"schema": 1, "exemptions": entries}, ensure_ascii=False), encoding="utf-8")
    return path


def _thresholds(path: Path, baseline: dict[str, dict[str, int]]) -> Path:
    norm = {b: {**{c: 0 for c in OTHER_CRATES}, **per} for b, per in baseline.items()}
    path.write_text(json.dumps({"schema": 1, "baseline": norm}, ensure_ascii=False), encoding="utf-8")
    return path


def _entry(rel: str, function: str, text: str, *, occurrence: int = 1, category: str = "closing_brace", reason: str = "插樁假缺口") -> dict:
    return {
        "file": rel,
        "function": function,
        "line_sha256": _line_hash(text),
        "occurrence": occurrence,
        "category": category,
        "reason": reason,
    }


def _run(argv: list[str], capsys) -> tuple[int, str]:
    code = _sub("cli").main(argv)
    out = capsys.readouterr().out
    return code, out


def _judge_args(root: Path, inputs: list[Path], exemptions: Path | None = None, thresholds: Path | None = None, *extra: str) -> list[str]:
    argv = ["judge", "--root", str(root)]
    for d in inputs:
        argv += ["--input", str(d)]
    if exemptions is not None:
        argv += ["--exemptions", str(exemptions)]
    if thresholds is not None:
        argv += ["--thresholds", str(thresholds)]
    return argv + list(extra)


def _add_other_crates(root: Path, *lcovs: dict[str, dict[int, int]]) -> None:
    """補齊另外三個 K1 crate（各 1 行已覆蓋產品碼），讓完整五 crate 判定能真實執行。"""
    for c in OTHER_CRATES:
        rel = f"crates/{c}/src/lib.rs"
        _write(root, rel, FILLER_RS)
        for lc in lcovs:
            lc[rel] = {2: 1}


# 兩個 crate、兩個檔案的基本假樹：lib.rs 全為產品碼，work.rs 有 if/else（兩個 `}` 內容相同）。
LIB_RS = """pub mod work;

pub fn answer() -> u32 {
    let x = 40;
    x + 2
}
"""
WORK_RS = """pub fn pick(x: u32) -> u32 {
    if x > 0 {
        1
    } else {
        2
    }
}
"""
CORE_RS = """pub fn core_fn() -> u32 {
    let y = 1;
    y
}
"""


def _basic_tree(root: Path) -> dict[str, dict[int, int]]:
    """建立基本假樹並回傳「全覆蓋」的 lcov 內容（含完整五個 K1 crate，共 18 行）。"""
    _write(root, f"crates/{C1}/src/lib.rs", LIB_RS)
    _write(root, f"crates/{C1}/src/work.rs", WORK_RS)
    _write(root, f"crates/{C2}/src/lib.rs", CORE_RS)
    lcov = {
        f"crates/{C1}/src/lib.rs": {3: 1, 4: 1, 5: 1, 6: 1},
        f"crates/{C1}/src/work.rs": {1: 1, 2: 1, 3: 1, 4: 1, 5: 1, 6: 1, 7: 1},
        f"crates/{C2}/src/lib.rs": {1: 1, 2: 1, 3: 1, 4: 1},
    }
    _add_other_crates(root, lcov)
    return lcov


def _both_platforms(tmp_path: Path, root: Path, linux: dict, windows: dict | None = None, **kw) -> list[Path]:
    win = windows if windows is not None else linux
    return [
        _platform(tmp_path / "in-linux", root, "linux", linux, **kw),
        _platform(tmp_path / "in-windows", root, "windows", win, **kw),
    ]


# --------------------------------------------------------------------------------------
# K1：分母（結構式扣除）
# --------------------------------------------------------------------------------------
def test_default_crates_are_the_five_in_k1():
    rustsrc = _sub("rustsrc")
    assert set(rustsrc.DEFAULT_CRATES) == {"sw-proto", "sw-pal", "sw-cli", "sw-daemon", "sw-core"}


def test_k1_inline_cfg_test_module_is_excluded(tmp_path):
    rustsrc = _sub("rustsrc")
    text = """pub fn product() -> u32 {
    1
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn it_works() {
        assert_eq!(product(), 1);
    }
}

pub fn after_tests() -> u32 {
    2
}
"""
    _write(tmp_path, f"crates/{C1}/src/lib.rs", text)
    scan = rustsrc.scan_tree(tmp_path, crates=(C1,))
    rel = f"crates/{C1}/src/lib.rs"
    assert not scan.errors
    assert scan.exclusion(rel, _ln(text, "    1")) is None
    for needle in ("mod tests {", "use super::*;", "fn it_works()", "assert_eq!"):
        assert scan.exclusion(rel, _ln(text, needle)), needle
    assert scan.exclusion(rel, _ln(text, "    2")) is None, "測試模組之後的產品碼不得被連帶扣除"


def test_k1_external_test_module_file_is_excluded_by_declaration(tmp_path):
    rustsrc = _sub("rustsrc")
    _write(tmp_path, f"crates/{C1}/src/lib.rs", "pub fn a() {}\n#[cfg(test)]\nmod tests;\n")
    _write(tmp_path, f"crates/{C1}/src/tests.rs", "fn t() {\n    let _ = 1;\n}\n")
    scan = rustsrc.scan_tree(tmp_path, crates=(C1,))
    assert scan.file_excluded(f"crates/{C1}/src/tests.rs")
    assert not scan.file_excluded(f"crates/{C1}/src/lib.rs")


def test_k1_exclusion_is_structural_not_by_file_name(tmp_path):
    """名為 fakes 但沒有 cfg 掛鉤的模組是產品碼；名為 helpers 但以 test-fakes 掛入的模組要扣除。"""
    rustsrc = _sub("rustsrc")
    _write(
        tmp_path,
        f"crates/{C1}/src/lib.rs",
        'pub mod fakes;\n#[cfg(feature = "test-fakes")]\npub mod helpers;\n',
    )
    _write(tmp_path, f"crates/{C1}/src/fakes/mod.rs", "pub fn real() {\n    let _ = 1;\n}\n")
    _write(tmp_path, f"crates/{C1}/src/helpers/mod.rs", "pub mod deep;\npub fn h() {}\n")
    _write(tmp_path, f"crates/{C1}/src/helpers/deep.rs", "pub fn d() {\n    let _ = 2;\n}\n")
    scan = rustsrc.scan_tree(tmp_path, crates=(C1,))
    assert not scan.file_excluded(f"crates/{C1}/src/fakes/mod.rs"), "沒有 cfg 掛鉤的 fakes 是產品碼"
    assert scan.file_excluded(f"crates/{C1}/src/helpers/mod.rs")
    assert scan.file_excluded(f"crates/{C1}/src/helpers/deep.rs"), "被扣除模組的子模組一併扣除"


def test_k1_conformance_and_fakes_mounted_with_cfg_are_excluded(tmp_path):
    rustsrc = _sub("rustsrc")
    _write(
        tmp_path,
        f"crates/{C1}/src/lib.rs",
        '#[cfg(any(test, feature = "test-fakes"))]\npub mod fakes;\n#[cfg(any(test, feature = "test-fakes"))]\npub mod conformance;\n',
    )
    _write(tmp_path, f"crates/{C1}/src/fakes/mod.rs", "pub fn f() {}\n")
    _write(tmp_path, f"crates/{C1}/src/conformance/mod.rs", "pub fn c() {}\n")
    scan = rustsrc.scan_tree(tmp_path, crates=(C1,))
    assert scan.file_excluded(f"crates/{C1}/src/fakes/mod.rs")
    assert scan.file_excluded(f"crates/{C1}/src/conformance/mod.rs")


def test_k1_path_attribute_resolves_module_file(tmp_path):
    rustsrc = _sub("rustsrc")
    _write(tmp_path, f"crates/{C1}/src/lib.rs", '#[cfg(test)]\n#[path = "other/t.rs"]\nmod t;\n')
    _write(tmp_path, f"crates/{C1}/src/other/t.rs", "fn x() {}\n")
    scan = rustsrc.scan_tree(tmp_path, crates=(C1,))
    assert scan.file_excluded(f"crates/{C1}/src/other/t.rs")


def test_k1_inner_cfg_attribute_excludes_whole_file(tmp_path):
    rustsrc = _sub("rustsrc")
    _write(tmp_path, f"crates/{C1}/src/lib.rs", "pub mod gated;\n")
    _write(tmp_path, f"crates/{C1}/src/gated.rs", '#![cfg(feature = "test-fakes")]\npub fn g() {}\n')
    scan = rustsrc.scan_tree(tmp_path, crates=(C1,))
    assert scan.file_excluded(f"crates/{C1}/src/gated.rs")


@pytest.mark.parametrize(
    ("predicate", "excluded"),
    [
        ("test", True),
        ('feature = "test-fakes"', True),
        ('any(test, feature = "test-fakes")', True),
        ('all(unix, feature = "test-fakes")', True),
        ('all(windows, any(test, feature = "test-fakes"))', True),
        ("all(test, windows)", True),
        ('all(test, target_os = "linux")', True),
        ('any(test, all(unix, feature = "test-fakes"))', True),
        ('all(not(test), feature = "test-fakes")', True),
        ("not(test)", False),
        ('not(feature = "test-fakes")', False),
        ("any(windows, test)", False),
        ("any(test, unix)", False),
        ("unix", False),
        ("windows", False),
        ("not(unix)", False),
        ("all(unix, not(test))", False),
        ('target_os = "linux"', False),
        ("debug_assertions", False),
    ],
)
def test_k1_cfg_predicate_evaluation(tmp_path, predicate, excluded):
    """只有「test=假、test-fakes=假時，不論 unix／windows 都不成立」的述詞才算測試碼；組合條件逐一判定。"""
    rustsrc = _sub("rustsrc")
    text = f"""pub fn keep() {{
    let a = 1;
}}

#[cfg({predicate})]
fn gated() {{
    let g = 2;
}}
"""
    _write(tmp_path, f"crates/{C1}/src/lib.rs", text)
    scan = rustsrc.scan_tree(tmp_path, crates=(C1,))
    rel = f"crates/{C1}/src/lib.rs"
    assert not scan.errors
    assert scan.exclusion(rel, _ln(text, "let a = 1;")) is None
    assert bool(scan.exclusion(rel, _ln(text, "let g = 2;"))) is excluded


def test_k1_stacked_and_multiline_cfg_attributes(tmp_path):
    rustsrc = _sub("rustsrc")
    text = """#[cfg(unix)]
#[cfg(test)]
fn stacked() {
    let s = 1;
}

#[cfg(any(
    test,
    feature = "test-fakes"
))]
fn multiline() {
    let m = 2;
}

#[cfg(unix)]
#[inline]
fn product() {
    let p = 3;
}
"""
    _write(tmp_path, f"crates/{C1}/src/lib.rs", text)
    scan = rustsrc.scan_tree(tmp_path, crates=(C1,))
    rel = f"crates/{C1}/src/lib.rs"
    assert scan.exclusion(rel, _ln(text, "let s = 1;"))
    assert scan.exclusion(rel, _ln(text, "let m = 2;"))
    assert scan.exclusion(rel, _ln(text, "feature = \"test-fakes\""))
    assert scan.exclusion(rel, _ln(text, "let p = 3;")) is None


def test_k1_test_fakes_hooks_inside_functions_are_excluded_by_shape(tmp_path):
    rustsrc = _sub("rustsrc")
    text = """pub fn host(a: u32) -> u32 {
    let keep1 = 1;
    #[cfg(feature = "test-fakes")]
    let hook = make_hook(
        a,
        b,
    );
    let keep2 = 2;
    #[cfg(feature = "test-fakes")]
    {
        record(a);
    }
    let keep3 = 3;
    #[cfg(feature = "test-fakes")]
    if a > 1 {
        probe();
    } else {
        other();
    }
    let keep4 = 4;
    #[cfg(feature = "test-fakes")]
    let typed: std::collections::HashMap<u32, u32> = Default::default();
    #[cfg(not(feature = "test-fakes"))]
    let product_only = 5;
    match a {
        #[cfg(feature = "test-fakes")]
        1 => fake_arm(),
        #[cfg(feature = "test-fakes")]
        2 => {
            multi();
        }
        _ => real_arm(),
    }
    let s = Cfg {
        #[cfg(feature = "test-fakes")]
        fake: build(a, b),
        real: 1,
    };
    a + 1
}
"""
    _write(tmp_path, f"crates/{C1}/src/lib.rs", text)
    scan = rustsrc.scan_tree(tmp_path, crates=(C1,))
    rel = f"crates/{C1}/src/lib.rs"
    assert not scan.errors, scan.errors
    for needle in ("let keep1", "let keep2", "let keep3", "let keep4", "let product_only", "_ => real_arm()", "real: 1,", "a + 1", "match a {"):
        assert scan.exclusion(rel, _ln(text, needle)) is None, needle
    for needle in (
        "let hook = make_hook(",
        "record(a);",
        "probe();",
        "other();",
        "let typed",
        "1 => fake_arm()",
        "multi();",
        "fake: build(a, b),",
    ):
        assert scan.exclusion(rel, _ln(text, needle)), needle
    # 多行 let 的每一行都在範圍內
    for n in range(_ln(text, "let hook = make_hook("), _ln(text, ");") + 1):
        assert scan.exclusion(rel, n), n
    # else 分支屬於同一個 if 陳述式
    assert scan.exclusion(rel, _ln(text, "} else {"))


def test_k1_strings_chars_comments_and_lifetimes_do_not_break_scanning(tmp_path):
    rustsrc = _sub("rustsrc")
    text = r'''pub fn tricky<'a>(s: &'a str) -> &'a str {
    let brace = '{';
    let quote = '"';
    let text = "} #[cfg(test)] fn fake() {";
    let raw = r#"}}} #[cfg(test)]"#;
    // } 註解中的右括號 #[cfg(test)]
    /* { 區塊註解 /* 巢狀 } */ } */
    let _ = (brace, quote, text, raw);
    s
}

#[cfg(test)]
mod tests {
    fn t() {
        let s = "}";
    }
}

pub fn after() -> u32 {
    7
}
'''
    _write(tmp_path, f"crates/{C1}/src/lib.rs", text)
    scan = rustsrc.scan_tree(tmp_path, crates=(C1,))
    rel = f"crates/{C1}/src/lib.rs"
    assert not scan.errors, scan.errors
    assert scan.exclusion(rel, _ln(text, "let brace")) is None
    assert scan.exclusion(rel, _ln(text, 'let text = "}')) is None, "字串內的 #[cfg(test)] 不是屬性"
    assert scan.exclusion(rel, _ln(text, "let s = \"}\";"))
    assert scan.exclusion(rel, _ln(text, "    7")) is None
    assert scan.function_at(rel, _ln(text, "    7")) == "after"


def test_k1_test_attribute_function_outside_test_module_is_excluded(tmp_path):
    rustsrc = _sub("rustsrc")
    text = """pub fn product() {}

#[test]
fn stray_test() {
    let t = 1;
}

pub fn product_two() {
    let q = 2;
}
"""
    _write(tmp_path, f"crates/{C1}/src/lib.rs", text)
    scan = rustsrc.scan_tree(tmp_path, crates=(C1,))
    rel = f"crates/{C1}/src/lib.rs"
    assert scan.exclusion(rel, _ln(text, "let t = 1;"))
    assert scan.exclusion(rel, _ln(text, "let q = 2;")) is None


def test_k1_cargo_bin_requiring_test_fakes_is_excluded(tmp_path):
    rustsrc = _sub("rustsrc")
    _write(
        tmp_path,
        f"crates/{C1}/Cargo.toml",
        '[package]\nname = "sw-proto"\n\n[[bin]]\nname = "harness"\npath = "src/test_support/harness.rs"\nrequired-features = ["test-fakes"]\n\n[[bin]]\nname = "real"\npath = "src/main.rs"\n',
    )
    _write(tmp_path, f"crates/{C1}/src/lib.rs", "pub fn lib_fn() {}\n")
    _write(tmp_path, f"crates/{C1}/src/main.rs", "fn main() {}\n")
    _write(tmp_path, f"crates/{C1}/src/test_support/harness.rs", "mod inner;\nfn main() {}\n")
    _write(tmp_path, f"crates/{C1}/src/test_support/inner.rs", "pub fn i() {}\n")
    scan = rustsrc.scan_tree(tmp_path, crates=(C1,))
    assert scan.file_excluded(f"crates/{C1}/src/test_support/harness.rs")
    assert scan.file_excluded(f"crates/{C1}/src/test_support/inner.rs")
    assert not scan.file_excluded(f"crates/{C1}/src/main.rs")


def test_k1_dangling_cfg_attribute_is_a_scan_error_not_a_guess(tmp_path):
    rustsrc = _sub("rustsrc")
    _write(tmp_path, f"crates/{C1}/src/lib.rs", 'pub fn f() {\n    let a = 1;\n    #[cfg(feature = "test-fakes")]\n}\n')
    scan = rustsrc.scan_tree(tmp_path, crates=(C1,))
    assert scan.errors, "屬性後沒有可判定的語法節點時必須回報錯誤，不得靜默猜測範圍"


def test_k1_function_at_names_methods_and_nested_items(tmp_path):
    rustsrc = _sub("rustsrc")
    text = """pub struct Foo;

impl Foo {
    pub fn bar(&self) -> u32 {
        let closure = |v: u32| {
            v + 1
        };
        closure(1)
    }
}

impl<T> std::fmt::Display for Wrapper<T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "x")
    }
}

pub fn free() {
    let z = 0;
}
"""
    _write(tmp_path, f"crates/{C1}/src/lib.rs", text)
    scan = rustsrc.scan_tree(tmp_path, crates=(C1,))
    rel = f"crates/{C1}/src/lib.rs"
    assert scan.function_at(rel, _ln(text, "v + 1")) == "Foo::bar"
    assert scan.function_at(rel, _ln(text, "closure(1)")) == "Foo::bar"
    assert scan.function_at(rel, _ln(text, 'write!(f, "x")')) == "Wrapper::fmt"
    assert scan.function_at(rel, _ln(text, "let z = 0;")) == "free"
    assert scan.function_at(rel, 1) == "-"


def test_k1_not_test_fakes_product_code_is_reported_not_silently_dropped(tmp_path):
    """`cfg(not(feature = "test-fakes"))` 是產品碼，但 --all-features 量測不會編譯它：工具必須列出，不得無聲消失。"""
    rustsrc = _sub("rustsrc")
    text = """pub fn f() {
    #[cfg(not(feature = "test-fakes"))]
    let injected = false;
    let other = 1;
}
"""
    _write(tmp_path, f"crates/{C1}/src/lib.rs", text)
    scan = rustsrc.scan_tree(tmp_path, crates=(C1,))
    rel = f"crates/{C1}/src/lib.rs"
    assert scan.exclusion(rel, _ln(text, "let injected")) is None
    regions = scan.not_test_fakes
    assert [(r.file, r.start, r.end) for r in regions] == [(rel, _ln(text, "#[cfg(not(feature"), _ln(text, "let injected"))]


def test_k1_denominator_excludes_test_lines_even_when_lcov_lists_them(tmp_path, capsys):
    """lcov 把 `src/` 內測試模組的行也列為可執行行；分母不得算進去（否則缺口被灌水）。"""
    lib = """pub fn product() -> u32 {
    1
}

#[cfg(test)]
mod tests {
    #[test]
    fn t() {
        assert_eq!(1, 1);
    }
}
"""
    _write(tmp_path, f"crates/{C1}/src/lib.rs", lib)
    _write(tmp_path, f"crates/{C2}/src/lib.rs", CORE_RS)
    linux = {
        f"crates/{C1}/src/lib.rs": {1: 1, 2: 1, 3: 1, 8: 0, 9: 0, 10: 0},
        f"crates/{C2}/src/lib.rs": {1: 1, 2: 1, 3: 1, 4: 1},
    }
    _add_other_crates(tmp_path, linux)
    inputs = _both_platforms(tmp_path, tmp_path, linux)
    code, out = _run(_judge_args(tmp_path, inputs), capsys)
    assert code == 0, out
    assert "判定：達標" in out
    assert re.search(r"未扣豁免：覆蓋 10/10", out), out
    assert re.search(rf"crate {C1}：總行數 3，覆蓋 3，未覆蓋 0", out), out


# --------------------------------------------------------------------------------------
# K1：平台聯集
# --------------------------------------------------------------------------------------
UNION_LIB = """#[cfg(unix)]
pub fn only_unix() -> u32 {
    let u = 1;
    u
}

#[cfg(windows)]
pub fn only_windows() -> u32 {
    let w = 2;
    w
}

pub fn shared() -> u32 {
    let s = 3;
    s
}
"""


def _union_tree(root: Path) -> tuple[dict, dict]:
    _write(root, f"crates/{C1}/src/lib.rs", UNION_LIB)
    _write(root, f"crates/{C2}/src/lib.rs", CORE_RS)
    core = {f"crates/{C2}/src/lib.rs": {1: 1, 2: 1, 3: 1, 4: 1}}
    linux = {
        f"crates/{C1}/src/lib.rs": {2: 1, 3: 1, 4: 1, 13: 0, 14: 5, 15: 5},
        **core,
    }
    windows = {
        f"crates/{C1}/src/lib.rs": {8: 1, 9: 1, 10: 1, 13: 4, 14: 0, 15: 0},
        **core,
    }
    _add_other_crates(root, linux, windows)
    return linux, windows


def test_k1_union_of_unix_and_windows_lines_is_the_denominator(tmp_path, capsys):
    linux, windows = _union_tree(tmp_path)
    inputs = _both_platforms(tmp_path, tmp_path, linux, windows)
    code, out = _run(_judge_args(tmp_path, inputs), capsys)
    # sw-proto：unix 3 行＋windows 3 行＋共用 3 行＝9；sw-core 4 行；其餘三個 crate 各 1 行
    assert code == 0, out
    assert re.search(r"未扣豁免：覆蓋 16/16", out), out
    assert re.search(r"平台 linux：覆蓋 12/13", out), out
    assert re.search(r"平台 windows：覆蓋 11/13", out), out


def test_k1_line_covered_on_either_platform_counts_as_covered(tmp_path, capsys):
    linux, windows = _union_tree(tmp_path)
    inputs = _both_platforms(tmp_path, tmp_path, linux, windows)
    code, out = _run(_judge_args(tmp_path, inputs), capsys)
    assert code == 0, out
    # 共用函式第 13 行在 linux 為 0、windows 為 4；第 14、15 行反過來——聯集後全覆蓋


def test_k1_windows_only_uncovered_line_is_not_hidden_by_linux(tmp_path, capsys):
    linux, windows = _union_tree(tmp_path)
    windows[f"crates/{C1}/src/lib.rs"][9] = 0  # Windows 專用函式的一行沒跑到，Linux 沒有這行
    inputs = _both_platforms(tmp_path, tmp_path, linux, windows)
    code, out = _run(_judge_args(tmp_path, inputs), capsys)
    assert code == 1, out
    assert "達標" not in out
    assert re.search(r"未扣豁免：覆蓋 15/16", out), out


def test_k2_windows_backslash_source_paths_are_normalised(tmp_path, capsys):
    linux, windows = _union_tree(tmp_path)
    inputs = [
        _platform(tmp_path / "in-linux", tmp_path, "linux", linux),
        _platform(tmp_path / "in-windows", tmp_path, "windows", windows),
    ]
    # 把 Windows lcov 的路徑改寫成反斜線＋磁碟機代號
    lcov_path = inputs[1] / "lcov.info"
    text = lcov_path.read_text(encoding="utf-8")
    text = re.sub(r"SF:/work/repo/(\S+)", lambda m: "SF:D:\\a\\repo\\repo\\" + m.group(1).replace("/", "\\"), text)
    lcov_path.write_text(text, encoding="utf-8")
    code, out = _run(_judge_args(tmp_path, inputs), capsys)
    assert code == 0, out
    assert re.search(r"平台 windows：覆蓋 11/13", out), out


# --------------------------------------------------------------------------------------
# K2：證據不足
# --------------------------------------------------------------------------------------
def test_k2_missing_platform_is_insufficient_and_not_reported_as_total(tmp_path, capsys):
    full = _basic_tree(tmp_path)
    linux = _platform(tmp_path / "in-linux", tmp_path, "linux", full)
    code, out = _run(_judge_args(tmp_path, [linux]), capsys)
    assert code == 3, out
    assert "判定：證據不足" in out
    assert "Windows 未量" in out
    assert "達標" not in out
    assert "總計" not in out, "缺平台時不得把單一平台的數字當總數"


def test_k2_missing_linux_is_insufficient_too(tmp_path, capsys):
    full = _basic_tree(tmp_path)
    win = _platform(tmp_path / "in-windows", tmp_path, "windows", full)
    code, out = _run(_judge_args(tmp_path, [win]), capsys)
    assert code == 3, out
    assert "Linux 未量" in out


def test_k2_commit_mismatch_is_insufficient(tmp_path, capsys):
    full = _basic_tree(tmp_path)
    linux = _platform(tmp_path / "in-linux", tmp_path, "linux", full, commit=COMMIT)
    win = _platform(tmp_path / "in-windows", tmp_path, "windows", full, commit=OTHER_COMMIT)
    code, out = _run(_judge_args(tmp_path, [linux, win]), capsys)
    assert code == 3, out
    assert "commit 不同" in out
    assert "達標" not in out


def test_k2_line_endings_do_not_count_as_a_source_change(tmp_path):
    """Windows checkout 的 CRLF 與 Linux 的 LF 是同一份原始碼；內容真的不同仍要抓到。"""
    digest = _sub("rustsrc").source_sha256
    assert digest(b"fn a() {}\r\nfn b() {}\r\n") == digest(b"fn a() {}\nfn b() {}\n")
    assert digest(b"fn a() {}\n") != digest(b"fn a() { }\n")
    source = tmp_path / "crates" / "sw-x" / "src" / "lib.rs"
    source.parent.mkdir(parents=True)
    source.write_bytes(b"pub fn f() {\r\n}\r\n")
    assert _sub("runner")._sources(tmp_path, ("sw-x",)) == {"crates/sw-x/src/lib.rs": digest(b"pub fn f() {\n}\n")}


def test_k2_source_changed_after_measurement_is_insufficient(tmp_path, capsys):
    full = _basic_tree(tmp_path)
    inputs = _both_platforms(tmp_path, tmp_path, full)
    work = tmp_path / "crates" / C1 / "src" / "work.rs"
    work.write_text(work.read_text(encoding="utf-8") + "// 量測後才改的註解\n", encoding="utf-8")
    code, out = _run(_judge_args(tmp_path, inputs), capsys)
    assert code == 3, out
    assert "對不上目前的原始碼" in out
    assert f"crates/{C1}/src/work.rs" in out


def test_k2_da_line_beyond_end_of_file_is_insufficient(tmp_path, capsys):
    full = _basic_tree(tmp_path)
    full[f"crates/{C1}/src/lib.rs"][999] = 1
    inputs = _both_platforms(tmp_path, tmp_path, full)
    code, out = _run(_judge_args(tmp_path, inputs), capsys)
    assert code == 3, out
    assert "超出檔案行數" in out


def test_k2_file_missing_from_manifest_is_insufficient(tmp_path, capsys):
    full = _basic_tree(tmp_path)
    sources = {
        p.relative_to(tmp_path).as_posix(): _sha(p)
        for p in sorted((tmp_path / "crates").glob("*/src/**/*.rs"))
        if p.name != "work.rs"
    }
    inputs = _both_platforms(tmp_path, tmp_path, full, sources=sources)
    code, out = _run(_judge_args(tmp_path, inputs), capsys)
    assert code == 3, out
    assert "對不上目前的原始碼" in out


def test_k2_product_file_with_functions_but_absent_from_every_lcov_is_insufficient(tmp_path, capsys):
    full = _basic_tree(tmp_path)
    del full[f"crates/{C1}/src/work.rs"]
    inputs = _both_platforms(tmp_path, tmp_path, full)
    code, out = _run(_judge_args(tmp_path, inputs), capsys)
    assert code == 3, out
    assert f"crates/{C1}/src/work.rs" in out
    assert "未出現在任何平台的 lcov" in out


def test_k2_dirty_worktree_is_insufficient_unless_allowed(tmp_path, capsys):
    full = _basic_tree(tmp_path)
    inputs = _both_platforms(tmp_path, tmp_path, full, dirty=True)
    code, out = _run(_judge_args(tmp_path, inputs), capsys)
    assert code == 3, out
    assert "工作樹不乾淨" in out
    code2, out2 = _run(_judge_args(tmp_path, inputs, None, None, "--allow-dirty"), capsys)
    assert code2 == 0, out2


def test_k6_failed_test_binary_means_measurement_failure_not_a_number(tmp_path, capsys):
    full = _basic_tree(tmp_path)
    inputs = _both_platforms(tmp_path, tmp_path, full, run_ok=False, failed=["sw-core::command_exec"])
    code, out = _run(_judge_args(tmp_path, inputs), capsys)
    assert code == 3, out
    assert "量測失敗" in out
    assert "sw-core::command_exec" in out
    assert "達標" not in out


# --------------------------------------------------------------------------------------
# K5：輸出與退出碼
# --------------------------------------------------------------------------------------
def test_k5_full_coverage_passes_with_exit_zero(tmp_path, capsys):
    full = _basic_tree(tmp_path)
    inputs = _both_platforms(tmp_path, tmp_path, full)
    code, out = _run(_judge_args(tmp_path, inputs), capsys)
    assert code == 0, out
    assert "判定：達標" in out
    assert "未扣豁免：覆蓋 18/18（100.00%）" in out
    assert "扣除後：覆蓋 18/18（100.00%）" in out
    assert "豁免：0 行" in out


def test_k5_unmet_prints_all_four_numbers_and_never_the_pass_word(tmp_path, capsys):
    full = _basic_tree(tmp_path)
    full[f"crates/{C1}/src/lib.rs"][4] = 0
    full[f"crates/{C1}/src/lib.rs"][5] = 0
    inputs = _both_platforms(tmp_path, tmp_path, full)
    code, out = _run(_judge_args(tmp_path, inputs), capsys)
    assert code == 1, out
    assert "達標" not in out
    assert "判定：未達 95%／90% 目標" in out
    assert re.search(r"未扣豁免：覆蓋 16/18（88\.88%）", out), out
    assert re.search(r"扣除後：覆蓋 16/18（88\.88%）", out), out
    assert re.search(r"平台 linux：覆蓋 16/18", out), out
    assert re.search(r"平台 windows：覆蓋 16/18", out), out
    assert re.search(r"豁免：0 行", out), out
    assert re.search(r"crate sw-proto：.*未覆蓋 2", out), out


def test_k5_report_lists_uncovered_blocks_per_file_and_per_crate(tmp_path, capsys):
    full = _basic_tree(tmp_path)
    full[f"crates/{C1}/src/lib.rs"][4] = 0
    full[f"crates/{C1}/src/lib.rs"][5] = 0
    full[f"crates/{C1}/src/work.rs"][3] = 0
    inputs = _both_platforms(tmp_path, tmp_path, full)
    report_dir = tmp_path / "report"
    code, _ = _run(_judge_args(tmp_path, inputs, None, None, "--report-dir", str(report_dir)), capsys)
    assert code == 1
    data = json.loads((report_dir / "report.json").read_text(encoding="utf-8"))
    assert data["crates"][C1]["uncovered"] == 3
    blocks = data["uncovered_blocks"]
    lib_blocks = [b for b in blocks if b["file"] == f"crates/{C1}/src/lib.rs"]
    assert [(b["start"], b["end"], b["function"]) for b in lib_blocks] == [(4, 5, "answer")]
    assert any(b["file"] == f"crates/{C1}/src/work.rs" and b["start"] == 3 == b["end"] and b["function"] == "pick" for b in blocks)
    files = {f["file"]: f for f in data["files"]}
    assert files[f"crates/{C1}/src/lib.rs"]["uncovered"] == 2
    lines = (report_dir / "lines.tsv").read_text(encoding="utf-8").splitlines()
    assert any(l.split("\t")[:3] == [f"crates/{C1}/src/lib.rs", "4", "uncovered"] for l in lines)
    assert any(l.split("\t")[:3] == [f"crates/{C1}/src/lib.rs", "3", "covered"] for l in lines)


def test_k5_report_records_why_a_line_was_excluded(tmp_path, capsys):
    lib = """pub fn product() -> u32 {
    1
}

#[cfg(test)]
mod tests {
    fn t() {
        let _ = 1;
    }
}
"""
    _write(tmp_path, f"crates/{C1}/src/lib.rs", lib)
    _write(tmp_path, f"crates/{C2}/src/lib.rs", CORE_RS)
    linux = {
        f"crates/{C1}/src/lib.rs": {1: 1, 2: 1, 3: 1, 8: 0},
        f"crates/{C2}/src/lib.rs": {1: 1, 2: 1, 3: 1, 4: 1},
    }
    _add_other_crates(tmp_path, linux)
    inputs = _both_platforms(tmp_path, tmp_path, linux)
    report_dir = tmp_path / "report"
    code, _ = _run(_judge_args(tmp_path, inputs, None, None, "--report-dir", str(report_dir)), capsys)
    assert code == 0
    rows = [l.split("\t") for l in (report_dir / "lines.tsv").read_text(encoding="utf-8").splitlines()]
    row = next(r for r in rows if r[:2] == [f"crates/{C1}/src/lib.rs", "8"])
    assert row[2] == "excluded"
    assert "cfg(test)" in row[-1]


# --------------------------------------------------------------------------------------
# K3：豁免
# --------------------------------------------------------------------------------------
def _uncovered_brace_setup(tmp_path: Path):
    """work.rs 第 7 行（函式結尾的 `}`）未覆蓋；第 6 行也是 `}`（第 1 次出現），第 7 行是第 2 次。"""
    full = _basic_tree(tmp_path)
    full[f"crates/{C1}/src/work.rs"][7] = 0
    inputs = _both_platforms(tmp_path, tmp_path, full)
    return full, inputs


def test_k3_valid_exemption_removes_the_line_from_net_uncovered(tmp_path, capsys):
    _, inputs = _uncovered_brace_setup(tmp_path)
    # 分母只有 18 行時 0.25% 上限為 0；把門檻放寬的測試見 test_k4_*。這裡先確認「有效豁免」被計入且仍受上限約束。
    ex = _exemptions(tmp_path / "ex.json", [_entry(f"crates/{C1}/src/work.rs", "pick", "}", occurrence=2)])
    code, out = _run(_judge_args(tmp_path, inputs, ex), capsys)
    assert re.search(r"未扣豁免：覆蓋 17/18", out), out
    assert re.search(r"扣除後：覆蓋 18/18", out), out
    assert re.search(r"豁免：1 行", out), out
    assert "豁免超過分母的 0.25%" in out
    assert code == 1, "分母只有 18 行時 1 行豁免已超過 0.25%"


def test_k3_exemption_within_budget_reaches_pass(tmp_path, capsys):
    # 把 work.rs 墊到 400 行以上的分母，1 行豁免 ≤ 0.25%
    body = "pub fn pick(x: u32) -> u32 {\n    if x > 0 {\n        1\n    } else {\n        2\n    }\n}\n"
    filler = "pub fn filler() {\n" + "".join(f"    let v{i} = {i};\n" for i in range(400)) + "}\n"
    _write(tmp_path, f"crates/{C1}/src/lib.rs", "pub mod work;\npub mod filler;\n")
    _write(tmp_path, f"crates/{C1}/src/work.rs", body)
    _write(tmp_path, f"crates/{C1}/src/filler.rs", filler)
    _write(tmp_path, f"crates/{C2}/src/lib.rs", CORE_RS)
    full = {
        f"crates/{C1}/src/work.rs": {1: 1, 2: 1, 3: 1, 4: 1, 5: 1, 6: 1, 7: 0},
        f"crates/{C1}/src/filler.rs": {n: 1 for n in range(1, 403)},
        f"crates/{C2}/src/lib.rs": {1: 1, 2: 1, 3: 1, 4: 1},
    }
    _add_other_crates(tmp_path, full)
    inputs = _both_platforms(tmp_path, tmp_path, full)
    ex = _exemptions(tmp_path / "ex.json", [_entry(f"crates/{C1}/src/work.rs", "pick", "}", occurrence=2)])
    code, out = _run(_judge_args(tmp_path, inputs, ex), capsys)
    assert code == 0, out
    assert "判定：達標" in out
    assert re.search(r"豁免：1 行", out), out


def test_k3_exemption_on_wrong_occurrence_is_ineffective(tmp_path, capsys):
    _, inputs = _uncovered_brace_setup(tmp_path)
    # 第 1 次出現的 `}`（第 6 行）是已覆蓋行：豁免它＝過期；第 7 行仍未覆蓋
    ex = _exemptions(tmp_path / "ex.json", [_entry(f"crates/{C1}/src/work.rs", "pick", "}", occurrence=1)])
    code, out = _run(_judge_args(tmp_path, inputs, ex), capsys)
    assert code == 1, out
    assert "過期豁免" in out
    assert re.search(r"豁免：0 行", out), out


def test_k3_exemption_of_a_covered_line_is_expired_and_fails(tmp_path, capsys):
    full = _basic_tree(tmp_path)
    inputs = _both_platforms(tmp_path, tmp_path, full)
    ex = _exemptions(tmp_path / "ex.json", [_entry(f"crates/{C2}/src/lib.rs", "core_fn", "y", category="unreachable_defensive")])
    code, out = _run(_judge_args(tmp_path, inputs, ex), capsys)
    assert code == 1, out
    assert "過期豁免" in out
    assert "達標" not in out


def test_k3_changed_line_content_invalidates_the_exemption(tmp_path, capsys):
    _, inputs = _uncovered_brace_setup(tmp_path)
    ex = _exemptions(tmp_path / "ex.json", [_entry(f"crates/{C1}/src/work.rs", "pick", "}  // 舊內容", occurrence=2)])
    code, out = _run(_judge_args(tmp_path, inputs, ex), capsys)
    assert code == 1, out
    assert "失效豁免" in out
    assert re.search(r"未扣豁免：覆蓋 17/18", out), out
    assert re.search(r"扣除後：覆蓋 17/18", out), out


def test_k3_wrong_function_invalidates_the_exemption(tmp_path, capsys):
    _, inputs = _uncovered_brace_setup(tmp_path)
    ex = _exemptions(tmp_path / "ex.json", [_entry(f"crates/{C1}/src/work.rs", "other_fn", "}", occurrence=2)])
    code, out = _run(_judge_args(tmp_path, inputs, ex), capsys)
    assert code == 1, out
    assert "失效豁免" in out


@pytest.mark.parametrize(
    "mutation",
    [
        {"file": "crates/sw-proto/src/*.rs"},
        {"file": "crates/sw-proto/src/work.rs?"},
        {"function": "*"},
        {"function": "pick*"},
        {"function": ""},
        {"function": None},
        {"line_sha256": ""},
        {"line_sha256": None},
        {"line_sha256": "*"},
        {"line_sha256": "abc"},
        {"category": "whole_file"},
        {"category": ""},
        {"occurrence": 0},
        {"occurrence": "2"},
        {"reason": ""},
    ],
    ids=lambda m: "-".join(f"{k}={v!r}" for k, v in m.items()),
)
def test_k3_invalid_entries_are_rejected_not_applied(tmp_path, capsys, mutation):
    """萬用字元、整檔、整函式（缺雜湊）、未知分類、空說明一律拒收；拒收的條目不得讓任何行被扣除。"""
    _, inputs = _uncovered_brace_setup(tmp_path)
    entry = _entry(f"crates/{C1}/src/work.rs", "pick", "}", occurrence=2)
    entry.update(mutation)
    ex = _exemptions(tmp_path / "ex.json", [entry])
    code, out = _run(_judge_args(tmp_path, inputs, ex), capsys)
    assert code == 1, out
    assert "豁免檔不合規" in out
    assert re.search(r"豁免：0 行", out), out
    assert "達標" not in out


def test_k3_missing_required_key_is_rejected(tmp_path, capsys):
    _, inputs = _uncovered_brace_setup(tmp_path)
    entry = _entry(f"crates/{C1}/src/work.rs", "pick", "}", occurrence=2)
    del entry["function"]
    ex = _exemptions(tmp_path / "ex.json", [entry])
    code, out = _run(_judge_args(tmp_path, inputs, ex), capsys)
    assert code == 1, out
    assert "豁免檔不合規" in out


def test_k3_only_the_three_categories_are_allowed(tmp_path):
    exemptions = _sub("exemptions")
    assert set(exemptions.CATEGORIES) == {"closing_brace", "unreachable_defensive", "post_fork"}


def test_k3_duplicate_exemption_for_the_same_line_is_rejected(tmp_path, capsys):
    _, inputs = _uncovered_brace_setup(tmp_path)
    e = _entry(f"crates/{C1}/src/work.rs", "pick", "}", occurrence=2)
    ex = _exemptions(tmp_path / "ex.json", [e, dict(e, reason="另一個說法")])
    code, out = _run(_judge_args(tmp_path, inputs, ex), capsys)
    assert code == 1, out
    assert "重複登記" in out


def test_k3_exemption_pointing_into_excluded_test_code_is_ineffective(tmp_path, capsys):
    lib = """pub fn product() -> u32 {
    1
}

#[cfg(test)]
mod tests {
    fn t() {
        let _ = 1;
    }
}
"""
    _write(tmp_path, f"crates/{C1}/src/lib.rs", lib)
    _write(tmp_path, f"crates/{C2}/src/lib.rs", CORE_RS)
    linux = {
        f"crates/{C1}/src/lib.rs": {1: 1, 2: 1, 3: 1, 8: 0},
        f"crates/{C2}/src/lib.rs": {1: 1, 2: 1, 3: 1, 4: 1},
    }
    _add_other_crates(tmp_path, linux)
    inputs = _both_platforms(tmp_path, tmp_path, linux)
    ex = _exemptions(tmp_path / "ex.json", [_entry(f"crates/{C1}/src/lib.rs", "t", "let _ = 1;", category="unreachable_defensive")])
    code, out = _run(_judge_args(tmp_path, inputs, ex), capsys)
    assert code == 1, out
    assert "失效豁免" in out


def test_k3_helper_suggests_a_ready_to_paste_entry(tmp_path):
    exemptions = _sub("exemptions")
    rustsrc = _sub("rustsrc")
    _basic_tree(tmp_path)
    scan = rustsrc.scan_tree(tmp_path, crates=CRATES)
    entry = exemptions.suggest_entry(scan, f"crates/{C1}/src/work.rs", 7, category="closing_brace", reason="插樁假缺口")
    assert entry == _entry(f"crates/{C1}/src/work.rs", "pick", "}", occurrence=2)


# --------------------------------------------------------------------------------------
# K4：0.25% 上限與棘輪
# --------------------------------------------------------------------------------------
def _big_tree(root: Path, n: int = 1000) -> dict:
    """sw-proto 一個函式 n 行；回傳全覆蓋 lcov（含完整五個 K1 crate）。第 1 行為簽名。"""
    text = "pub fn big() {\n" + "".join(f"    let v{i} = {i};\n" for i in range(n - 2)) + "}\n"
    _write(root, f"crates/{C1}/src/lib.rs", text)
    _write(root, f"crates/{C2}/src/lib.rs", "pub fn c() {\n}\n")
    lcov = {
        f"crates/{C1}/src/lib.rs": {i: 1 for i in range(1, n + 1)},
        f"crates/{C2}/src/lib.rs": {1: 1, 2: 1},
    }
    _add_other_crates(root, lcov)
    return lcov


def test_k4_exemptions_over_a_quarter_percent_of_denominator_fail_even_when_net_zero(tmp_path, capsys):
    full = _big_tree(tmp_path)  # 分母 1002；上限 2 行（2*400 ≤ 1002）
    rel = f"crates/{C1}/src/lib.rs"
    for n in (10, 11, 12):
        full[rel][n] = 0
    inputs = _both_platforms(tmp_path, tmp_path, full)
    text = (tmp_path / rel).read_text(encoding="utf-8").split("\n")
    entries = [
        _entry(rel, "big", text[n - 1], category="unreachable_defensive") for n in (10, 11, 12)
    ]
    ex = _exemptions(tmp_path / "ex.json", entries)
    code, out = _run(_judge_args(tmp_path, inputs, ex), capsys)
    assert code == 1, out
    assert "豁免超過分母的 0.25%" in out
    assert "達標" not in out
    # 少一條就在上限內
    ex2 = _exemptions(tmp_path / "ex2.json", entries[:2])
    full[rel][12] = 1
    inputs2 = _both_platforms(tmp_path / "again", tmp_path, full)
    code2, out2 = _run(_judge_args(tmp_path, inputs2, ex2), capsys)
    assert code2 == 0, out2
    assert "判定：達標" in out2


def test_k4_ratchet_gate_passes_at_registered_count_and_fails_above(tmp_path, capsys):
    full = _basic_tree(tmp_path)
    full[f"crates/{C1}/src/lib.rs"][4] = 0
    full[f"crates/{C1}/src/lib.rs"][5] = 0
    inputs = _both_platforms(tmp_path, tmp_path, full)
    ok = _thresholds(tmp_path / "t.json", {"union": {C1: 2, C2: 0}})
    argv = ["gate", "--root", str(tmp_path), "--thresholds", str(ok)]
    for d in inputs:
        argv += ["--input", str(d)]
    code, out = _run(argv, capsys)
    assert code == 0, out
    assert "達標" not in out, "棘輪通過不等於達到 95%／90% 目標"
    assert "判定：未達 95%／90% 目標" in out
    assert "門檻（棘輪）：通過" in out
    tight = _thresholds(tmp_path / "t2.json", {"union": {C1: 1, C2: 0}})
    argv2 = ["gate", "--root", str(tmp_path), "--thresholds", str(tight)]
    for d in inputs:
        argv2 += ["--input", str(d)]
    code2, out2 = _run(argv2, capsys)
    assert code2 == 1, out2
    assert "門檻（棘輪）：失敗" in out2
    assert f"crate {C1}" in out2


def test_k4_ratchet_net_uncovered_subtracts_valid_exemptions(tmp_path, capsys):
    _, inputs = _uncovered_brace_setup(tmp_path)
    ex = _exemptions(tmp_path / "ex.json", [_entry(f"crates/{C1}/src/work.rs", "pick", "}", occurrence=2)])
    th = _thresholds(tmp_path / "t.json", {"union": {C1: 0, C2: 0}})
    argv = ["gate", "--root", str(tmp_path), "--thresholds", str(th), "--exemptions", str(ex)]
    for d in inputs:
        argv += ["--input", str(d)]
    code, out = _run(argv, capsys)
    # 淨未覆蓋 0 ≤ 門檻 0；但豁免超過 0.25% 上限仍使目標判定失敗，棘輪亦須反映（豁免不合規不得放行）
    assert "豁免超過分母的 0.25%" in out
    assert code == 1


def test_k4_ratchet_can_only_be_lowered_against_base(tmp_path, capsys):
    full = _basic_tree(tmp_path)
    # 留 2 行未覆蓋（sw-proto 81.81% < 90%），處於達標前棘輪階段
    full[f"crates/{C1}/src/lib.rs"][4] = 0
    full[f"crates/{C1}/src/lib.rs"][5] = 0
    inputs = _both_platforms(tmp_path, tmp_path, full)
    cur = _thresholds(tmp_path / "cur.json", {"union": {C1: 5, C2: 0}})
    base = _thresholds(tmp_path / "base.json", {"union": {C1: 3, C2: 0}})
    argv = ["gate", "--root", str(tmp_path), "--thresholds", str(cur), "--base-thresholds", str(base)]
    for d in inputs:
        argv += ["--input", str(d)]
    code, out = _run(argv, capsys)
    assert code == 1, out
    assert "門檻被調高" in out
    assert C1 in out
    lowered = _thresholds(tmp_path / "cur2.json", {"union": {C1: 3, C2: 0}})
    argv2 = ["gate", "--root", str(tmp_path), "--thresholds", str(lowered), "--base-thresholds", str(base)]
    for d in inputs:
        argv2 += ["--input", str(d)]
    code2, out2 = _run(argv2, capsys)
    assert code2 == 0, out2


def test_k4_new_basis_key_is_first_registration_not_a_raise(tmp_path, capsys):
    full = _basic_tree(tmp_path)
    full[f"crates/{C1}/src/lib.rs"][4] = 0
    full[f"crates/{C1}/src/lib.rs"][5] = 0
    inputs = _both_platforms(tmp_path, tmp_path, full)
    cur = _thresholds(tmp_path / "cur.json", {"linux": {C1: 2, C2: 0}, "union": {C1: 2, C2: 0}})
    base = _thresholds(tmp_path / "base.json", {"linux": {C1: 2, C2: 0}})
    argv = ["gate", "--root", str(tmp_path), "--thresholds", str(cur), "--base-thresholds", str(base)]
    for d in inputs:
        argv += ["--input", str(d)]
    code, out = _run(argv, capsys)
    assert code == 0, out
    assert "門檻被調高" not in out


def test_k4_gate_without_registered_basis_for_the_measured_platforms_is_insufficient(tmp_path, capsys):
    full = _basic_tree(tmp_path)
    inputs = _both_platforms(tmp_path, tmp_path, full)
    th = _thresholds(tmp_path / "t.json", {"linux": {C1: 0, C2: 0}})  # 只登記 linux，兩平台都有時要 union
    argv = ["gate", "--root", str(tmp_path), "--thresholds", str(th)]
    for d in inputs:
        argv += ["--input", str(d)]
    code, out = _run(argv, capsys)
    assert code == 3, out
    assert "未登記" in out


def test_k7_gate_allow_missing_windows_uses_linux_basis_and_says_windows_unmeasured(tmp_path, capsys):
    full = _basic_tree(tmp_path)
    full[f"crates/{C1}/src/lib.rs"][4] = 0
    linux = _platform(tmp_path / "in-linux", tmp_path, "linux", full)
    th = _thresholds(tmp_path / "t.json", {"linux": {C1: 1, C2: 0}})
    argv = ["gate", "--root", str(tmp_path), "--thresholds", str(th), "--input", str(linux), "--allow-missing", "windows"]
    code, out = _run(argv, capsys)
    assert code == 0, out
    assert "Windows 未量" in out
    assert "總數證據不足" in out
    assert "達標" not in out
    # 超過 linux 基準仍失敗
    th2 = _thresholds(tmp_path / "t2.json", {"linux": {C1: 0, C2: 0}})
    argv2 = ["gate", "--root", str(tmp_path), "--thresholds", str(th2), "--input", str(linux), "--allow-missing", "windows"]
    code2, out2 = _run(argv2, capsys)
    assert code2 == 1, out2
    assert "Windows 未量" in out2


def test_k7_gate_without_allow_missing_is_insufficient_when_windows_missing(tmp_path, capsys):
    full = _basic_tree(tmp_path)
    linux = _platform(tmp_path / "in-linux", tmp_path, "linux", full)
    th = _thresholds(tmp_path / "t.json", {"linux": {C1: 0, C2: 0}})
    argv = ["gate", "--root", str(tmp_path), "--thresholds", str(th), "--input", str(linux)]
    code, out = _run(argv, capsys)
    assert code == 3, out
    assert "Windows 未量" in out


def test_k7_allow_missing_never_makes_a_total_claim(tmp_path, capsys):
    full = _basic_tree(tmp_path)
    linux = _platform(tmp_path / "in-linux", tmp_path, "linux", full)
    th = _thresholds(tmp_path / "t.json", {"linux": {C1: 0, C2: 0}})
    argv = ["gate", "--root", str(tmp_path), "--thresholds", str(th), "--input", str(linux), "--allow-missing", "windows"]
    code, out = _run(argv, capsys)
    assert code == 0, out
    assert "總計" not in out
    assert "未扣豁免" in out and "扣除後" in out, "缺平台時四個數字仍要列出（標示為僅 linux）"


# --------------------------------------------------------------------------------------
# K6：執行、計數檔、紅燈
# --------------------------------------------------------------------------------------
def test_k6_profile_env_uses_merge_and_continuous_mode_so_children_and_killed_processes_count():
    runner = _sub("runner")
    env = runner.profile_env(Path("/pool"), platform="linux")
    pattern = env["LLVM_PROFILE_FILE"]
    assert pattern.startswith("/pool/")
    assert "%m" in pattern and "%c" in pattern, "連續模式（%c）讓被 SIGKILL／abort 的子行程計數也留在檔案內"
    flags = runner.rustflags(platform="linux")
    assert "-C instrument-coverage" in flags
    assert "-runtime-counter-relocation" in flags


def test_k6_windows_also_uses_continuous_mode_so_the_selfcheck_can_pass():
    """沒有連續模式，被 abort 的子行程在 Windows 一定遺失計數，自檢永遠失敗、Windows 永遠「未量」。

    LLVM compiler-rt 的連續模式在 windows-msvc 需要 runtime counter relocation；實際能否運作由 CI 的自檢回答。
    """
    runner = _sub("runner")
    pattern = runner.profile_env(Path("/pool"), platform="windows")["LLVM_PROFILE_FILE"]
    assert "%m" in pattern and "%c" in pattern, pattern
    flags = runner.rustflags(platform="windows")
    assert "-C instrument-coverage" in flags
    assert "-runtime-counter-relocation" in flags


def test_k6_collect_profraw_reports_empty_and_stray_files(tmp_path):
    runner = _sub("runner")
    pool = tmp_path / "pool"
    pool.mkdir()
    (pool / "good-1.profraw").write_bytes(b"x" * 64)
    (pool / "empty-2.profraw").write_bytes(b"")
    stray_dir = tmp_path / "crate_cwd"
    stray_dir.mkdir()
    (stray_dir / "default_123_0.profraw").write_bytes(b"y" * 64)
    result = runner.collect_profraw(pool, stray_roots=[tmp_path])
    assert {p.name for p in result.good} == {"good-1.profraw", "default_123_0.profraw"}
    assert [p.name for p in result.empty] == ["empty-2.profraw"]
    assert [p.name for p in result.stray] == ["default_123_0.profraw"]
    assert result.problems, "空檔與未歸位的計數檔都是需要回報的問題"


def test_k6_merge_command_fails_on_any_bad_input():
    runner = _sub("runner")
    cmd = runner.merge_command(Path("/llvm/llvm-profdata"), Path("/pool/files.txt"), Path("/out/m.profdata"))
    assert "--failure-mode=any" in cmd
    assert "-sparse" in cmd


def test_k6_run_all_never_retries_and_marks_any_nonzero_as_failure():
    runner = _sub("runner")
    calls: list[str] = []

    def fake_run(binary):
        calls.append(binary.name)
        return runner.BinaryResult(name=binary.name, returncode=0 if binary.name != "bad" else 101, seconds=0.1, passed=3, failed=1 if binary.name == "bad" else 0, log=Path("/dev/null"))

    bins = [runner.TestBinary(crate="sw-core", name="ok", path=Path("/x/ok"), ignored_filter=None), runner.TestBinary(crate="sw-core", name="bad", path=Path("/x/bad"), ignored_filter=None), runner.TestBinary(crate="sw-core", name="last", path=Path("/x/last"), ignored_filter=None)]
    outcome = runner.run_all(bins, run_one=fake_run)
    assert calls == ["ok", "bad", "last"], "紅燈後仍跑完其餘 binary（一輪露出全部失敗），且每個只跑一次"
    assert outcome.ok is False
    assert [r.name for r in outcome.failed] == ["bad"]


def test_k6_plan_binaries_picks_test_executables_and_bins_from_cargo_json():
    runner = _sub("runner")
    lines = [
        json.dumps({"reason": "compiler-artifact", "manifest_path": "/r/crates/sw-core/Cargo.toml", "executable": "/t/debug/deps/lib_tests-1", "profile": {"test": True}, "target": {"name": "sw_core", "kind": ["lib"]}}),
        json.dumps({"reason": "compiler-artifact", "manifest_path": "/r/crates/sw-core/Cargo.toml", "executable": "/t/debug/deps/ipc-2", "profile": {"test": True}, "target": {"name": "ipc", "kind": ["test"]}}),
        json.dumps({"reason": "compiler-artifact", "manifest_path": "/r/crates/sw-daemon/Cargo.toml", "executable": "/t/debug/serialwrapd", "profile": {"test": False}, "target": {"name": "serialwrapd", "kind": ["bin"]}}),
        json.dumps({"reason": "compiler-artifact", "manifest_path": "/r/crates/sw-core/Cargo.toml", "executable": None, "profile": {"test": False}, "target": {"name": "sw_core", "kind": ["lib"]}}),
        json.dumps({"reason": "build-script-executed"}),
        "not json",
    ]
    plan = runner.plan_binaries(lines)
    assert [(b.crate, b.name) for b in plan.tests] == [("sw-core", "sw_core"), ("sw-core", "ipc")]
    assert [b.name for b in plan.bins] == ["serialwrapd"]


def test_k6_selfcheck_source_calls_abort_in_the_child_to_prove_counters_survive():
    runner = _sub("runner")
    src = runner.SELFCHECK_RS
    assert "abort" in src
    assert "Command" in src


def test_k6_slow_exhaustive_libs_get_extended_timeout_while_others_keep_default():
    """opt-level=1 在 Linux 實證造成函式計數不符，故維持 opt-level=0，只調高窮舉 binary 的逾時；v053_convergence 實測 121.5 秒已回到預設。"""
    runner = _sub("runner")
    for platform in ("linux", "windows"):
        assert "opt-level" not in runner.rustflags(platform)
    proto_lib = runner.TestBinary(crate="sw-proto", name="sw_proto", path=Path("/x/sw_proto"), kind="lib")
    core_lib = runner.TestBinary(crate="sw-core", name="sw_core", path=Path("/x/sw_core"), kind="lib")
    conv = runner.TestBinary(crate="sw-core", name="v053_convergence", path=Path("/x/v053_convergence"), kind="test")
    core_it = runner.TestBinary(crate="sw-core", name="wal_writer", path=Path("/x/wal_writer"), kind="test")
    cli_lib = runner.TestBinary(crate="sw-cli", name="sw_cli", path=Path("/x/sw_cli"), kind="lib")
    assert runner.binary_timeout(proto_lib, 900) == 2400
    assert runner.binary_timeout(core_lib, 900) == 2400
    assert runner.binary_timeout(conv, 900) == 900
    assert runner.binary_timeout(conv, 4000) == 4000
    assert runner.binary_timeout(core_lib, 3000) == 3000
    assert runner.binary_timeout(core_it, 900) == 900
    assert runner.binary_timeout(cli_lib, 900) == 900


def test_k6_workspace_wrapper_source_targets_only_workspace_crates_at_opt_level_0():
    """工作區插樁包裝程式原始碼由 rustflags() 產生，且 build_invocation 正確接線 wrapper、清掉 RUSTFLAGS 並對外部相依設 opt-level=3。"""
    import shlex

    runner = _sub("runner")
    assert runner.EXTERNAL_DEPS_OPT_LEVEL == 3
    for platform in ("linux", "windows"):
        src = runner.workspace_wrapper_source(platform)
        assert "build_script_build" in src
        assert "proc-macro" in src
        assert "--print" in src
        # 包裝程式植入的插樁旗標須與 rustflags(platform) 完全一致（單一事實來源）
        embedded = re.findall(r'cmd\.arg\("([^"]+)"\)', src)
        assert embedded == shlex.split(runner.rustflags(platform)), (platform, embedded)

    wrapper_exe = Path("/tmp/fake-wrap/ws-cov-wrap")
    dirty_env = {
        "PATH": "/usr/bin",
        "RUSTFLAGS": "-C opt-level=1",
        "CARGO_ENCODED_RUSTFLAGS": "-C\x1fopt-level=1",
    }
    env, cmd = runner.build_invocation(wrapper_exe, None, base_env=dirty_env)
    assert env.get("RUSTC_WORKSPACE_WRAPPER") == str(wrapper_exe)
    assert "RUSTFLAGS" not in env
    assert "CARGO_ENCODED_RUSTFLAGS" not in env
    assert "--config" in cmd
    cfg_idx = cmd.index("--config")
    assert cmd[cfg_idx + 1] == f'profile.dev.package."*".opt-level={runner.EXTERNAL_DEPS_OPT_LEVEL}'
    assert "--workspace" in cmd

    env_pkg, cmd_pkg = runner.build_invocation(wrapper_exe, ["sw-proto", "sw-core"], base_env=dirty_env)
    assert env_pkg.get("RUSTC_WORKSPACE_WRAPPER") == str(wrapper_exe)
    assert "RUSTFLAGS" not in env_pkg
    assert "CARGO_ENCODED_RUSTFLAGS" not in env_pkg
    assert "--workspace" not in cmd_pkg
    assert cmd_pkg[-4:] == ["-p", "sw-proto", "-p", "sw-core"]

    # 確保 _run 實際呼叫 build_invocation（避免測到未接線的孤立函式）
    import ast

    tree = ast.parse((PKG_DIR / "runner.py").read_text(encoding="utf-8"))
    run_fn = next(node for node in tree.body if isinstance(node, ast.FunctionDef) and node.name == "_run")
    called = {
        node.func.id
        for node in ast.walk(run_fn)
        if isinstance(node, ast.Call) and isinstance(node.func, ast.Name)
    }
    assert "build_invocation" in called, "_run 須經由 build_invocation 組裝建置環境與命令"


def test_k6_binary_env_sets_coverage_instrumented_marker():
    """覆蓋率執行期透過專屬環境變數通知 T9 延遲測試切換可計數模式，一般 CI 不設該變數。"""
    runner = _sub("runner")
    assert runner.COVERAGE_INSTRUMENTED_ENV == "SW_COVERAGE_INSTRUMENTED"
    b = runner.TestBinary(crate="sw-core", name="console_echo_latency", path=Path("/x/t"), kind="test", cwd=Path("/repo/crates/sw-core"))
    env = runner.binary_env({"PATH": "/usr/bin", "RUSTFLAGS": "-C x", "RUSTC_WORKSPACE_WRAPPER": "/w"}, b, threads="4")
    assert env[runner.COVERAGE_INSTRUMENTED_ENV] == "1"
    assert "RUSTFLAGS" not in env
    assert "RUSTC_WORKSPACE_WRAPPER" not in env
    assert env["RUST_TEST_THREADS"] == "4"
    assert env["CARGO_PKG_NAME"] == "sw-core"
    assert env["CARGO_MANIFEST_DIR"] == str(Path("/repo/crates/sw-core"))
    # 測試內的巢狀 cargo 必須沿用 repo 釘住的工具鏈，不得依相依套件的 rust-toolchain.toml 自行補裝元件
    assert f'channel = "{env["RUSTUP_TOOLCHAIN"]}"' in (ROOT / "rust-toolchain.toml").read_text(encoding="utf-8")
    kept = runner.binary_env({"PATH": "/usr/bin", "RUSTUP_TOOLCHAIN": "custom"}, b, threads="4")
    assert kept["RUSTUP_TOOLCHAIN"] == "custom"


def test_k6_console_echo_latency_enables_show_output_for_t9_logs(tmp_path):
    """V053-e4151c9-2：T9 通過案例的延遲數字須留在 CI 產物 log，故對 console_echo_latency 啟用 --show-output。"""
    import os

    runner = _sub("runner")
    t9_bin = runner.TestBinary(crate="sw-core", name="console_echo_latency", path=Path("/x/echo"), kind="test")
    other_bin = runner.TestBinary(crate="sw-core", name="wal_writer", path=Path("/x/wal"), kind="test")
    assert "--show-output" in runner.binary_args(t9_bin, ignored=None)
    assert "--show-output" not in runner.binary_args(other_bin, ignored=None)
    # 真實呼叫 run_binary（以模擬 libtest 行為的小腳本驗證：有 --show-output 才印出成功案例的延遲數字）
    if os.name == "posix":
        fake = tmp_path / "fake-echo"
        fake.write_text(
            "#!/bin/sh\n"
            "echo 'running 1 test'\n"
            "echo 'test console_input_flood_keeps_control_latency ... ok'\n"
            "for a in \"$@\"; do\n"
            "  if [ \"$a\" = '--show-output' ]; then\n"
            "    echo 'successes:'\n"
            "    echo '---- console_input_flood_keeps_control_latency stdout ----'\n"
            "    echo '[T9 instrumented=true] p50=1.2ms p95=2.3ms p99=3.4ms max=4.5ms'\n"
            "  fi\n"
            "done\n"
            "echo 'test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out'\n",
            encoding="utf-8",
        )
        fake.chmod(0o755)
    else:
        fake = tmp_path / "fake-echo.cmd"
        fake.write_text(
            "@echo off\r\n"
            "echo running 1 test\r\n"
            "echo test console_input_flood_keeps_control_latency ... ok\r\n"
            "if \"%1\"==\"--show-output\" (\r\n"
            "  echo successes:\r\n"
            "  echo ---- console_input_flood_keeps_control_latency stdout ----\r\n"
            "  echo [T9 instrumented=true] p50=1.2ms p95=2.3ms p99=3.4ms max=4.5ms\r\n"
            ")\r\n"
            "echo test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out\r\n",
            encoding="utf-8",
        )
    real_bin = runner.TestBinary(crate="sw-core", name="console_echo_latency", path=fake, kind="test", cwd=tmp_path)
    res = runner.run_binary(real_bin, dict(os.environ), tmp_path, timeout=30, ignored=None, threads="1")
    assert res.returncode == 0
    log_text = res.log.read_text(encoding="utf-8")
    for needle in ("p50=", "p95=", "p99=", "max="):
        assert needle in log_text, f"通過案例的 log 須含 {needle}：{log_text!r}"


def test_k6_run_validates_shard_before_building(tmp_path, capsys):
    """--shard 格式不合法時須於自檢與建置之前立即以退出碼 2 失敗。"""
    cli = _sub("cli")
    rc = cli.main(["run", "--root", str(tmp_path), "--out", str(tmp_path / "out"), "--shard", "bad"])
    assert rc == 2
    assert "shard" in capsys.readouterr().err.lower()


def test_k6_run_rejects_explicit_empty_shard(tmp_path, capsys):
    """顯式 `--shard ''`（含只有空白）不得被當成未指定而跑全部測試；須以退出碼 2 失敗。"""
    cli = _sub("cli")
    for spec in ("", "  "):
        out = tmp_path / ("out" + str(len(spec)))
        rc = cli.main(["run", "--root", str(tmp_path), "--out", str(out), "--shard", spec])
        assert rc == 2, spec
        assert "shard" in capsys.readouterr().err.lower()
        assert not out.exists(), "格式錯誤須在建立輸出目錄之前失敗"


def test_k6_shard_partition_covers_every_binary_once_and_separates_heavy_targets():
    runner = _sub("runner")
    bins = [
        runner.TestBinary(crate="sw-proto", name="sw_proto", path=Path("/x/1"), kind="lib"),
        runner.TestBinary(crate="sw-core", name="v053_convergence", path=Path("/x/2"), kind="test"),
        runner.TestBinary(crate="sw-core", name="sw_core", path=Path("/x/3"), kind="lib"),
        runner.TestBinary(crate="sw-core", name="command_exec", path=Path("/x/4"), kind="test"),
        runner.TestBinary(crate="sw-core", name="arbiter", path=Path("/x/5"), kind="test"),
        runner.TestBinary(crate="sw-daemon", name="handoff_stop", path=Path("/x/6"), kind="test"),
        runner.TestBinary(crate="sw-cli", name="mgmt_daemon", path=Path("/x/7"), kind="test"),
        runner.TestBinary(crate="sw-pal", name="lock", path=Path("/x/8"), kind="test"),
    ]
    parts = [runner.select_shard_binaries(bins, i, 4) for i in range(1, 5)]
    ids = [runner.binary_id(b) for part in parts for b in part]
    assert len(ids) == len(bins)
    assert set(ids) == {runner.binary_id(b) for b in bins}
    # 最重的三個窮舉 binary 必須分散在不同 shard
    heavy = {"sw-proto::lib::sw_proto", "sw-core::test::v053_convergence", "sw-core::lib::sw_core"}
    heavy_shards = {i for i, part in enumerate(parts) if any(runner.binary_id(b) in heavy for b in part)}
    assert len(heavy_shards) == 3


def test_k6_merge_shards_sums_counts_and_rejects_missing_or_incomplete_shards(tmp_path, capsys):
    runner = _sub("runner")
    root = tmp_path / "repo"
    full = _basic_tree(root)
    rel1 = f"crates/{C1}/src/lib.rs"
    rel2 = f"crates/{C2}/src/lib.rs"
    all_bins = ["sw-proto::lib::sw_proto", "sw-core::lib::sw_core"]

    def make_shard(name: str, idx: int, total: int, bins: list[str], data: dict, **meta_extra) -> Path:
        d = _platform(tmp_path / name, root, "windows", data)
        meta = json.loads((d / "meta.json").read_text(encoding="utf-8"))
        meta["target"] = "x86_64-pc-windows-msvc"
        meta["toolchain"] = "rustc 1.96.1"
        meta["rustflags"] = runner.rustflags("windows")
        meta["profraw"] = {"good": 2, "empty": 0, "stray": 0}
        meta["shard"] = {"index": idx, "total": total, "binaries": bins, "all_binaries": all_bins}
        meta.update(meta_extra)
        (d / "meta.json").write_text(json.dumps(meta, ensure_ascii=False), encoding="utf-8")
        return d

    d1_data = {k: {ln: (1 if k == rel1 else 0) for ln in v} for k, v in full.items()}
    d2_data = {k: {ln: (2 if k == rel2 else 0) for ln in v} for k, v in full.items()}
    s1 = make_shard("s1", 1, 2, [all_bins[0]], d1_data)
    s2 = make_shard("s2", 2, 2, [all_bins[1]], d2_data)

    merged = tmp_path / "merged-ok"
    ok, meta = runner.merge_shards([s1, s2], merged, expected_shards=2)
    assert ok is True, meta
    assert meta["run_ok"] is True
    lcov, stats = _sub("lcovfile").parse_lcov((merged / "lcov.info").read_text(encoding="utf-8"))
    assert stats["bad_lines"] == 0
    assert lcov[rel1] == {ln: 1 for ln in full[rel1]}
    assert lcov[rel2] == {ln: 2 for ln in full[rel2]}

    # 缺批必須失敗
    ok_miss, meta_miss = runner.merge_shards([s1], tmp_path / "merged-miss", expected_shards=2)
    assert ok_miss is False
    assert any("缺少 shard" in p for p in meta_miss["problems"])
    assert not (tmp_path / "merged-miss" / "lcov.info").exists()

    # 重複 binary 必須失敗
    s2_dup = make_shard("s2-dup", 2, 2, [all_bins[0]], d2_data)
    ok_dup, meta_dup = runner.merge_shards([s1, s2_dup], tmp_path / "merged-dup", expected_shards=2)
    assert ok_dup is False
    assert any("重複執行" in p for p in meta_dup["problems"])
    assert any("漏跑" in p for p in meta_dup["problems"])

    # 任一批 run_ok 為假必須失敗
    s2_fail = make_shard("s2-fail", 2, 2, [all_bins[1]], d2_data, run_ok=False, failed_binaries=["sw-core::sw_core[tests] rc=101"])
    ok_fail, meta_fail = runner.merge_shards([s1, s2_fail], tmp_path / "merged-fail", expected_shards=2)
    assert ok_fail is False
    assert meta_fail["failed_binaries"] == ["[shard-2] sw-core::sw_core[tests] rc=101"]

    # 各批的 target／toolchain／rustflags 不一致必須失敗
    for field_name, bad_val in (
        ("target", "x86_64-pc-windows-gnu"),
        ("toolchain", "rustc 1.95.0"),
        ("rustflags", "-C instrument-coverage"),
    ):
        s2_bad = make_shard(f"s2-bad-{field_name}", 2, 2, [all_bins[1]], d2_data, **{field_name: bad_val})
        ok_bad, meta_bad = runner.merge_shards([s1, s2_bad], tmp_path / f"merged-bad-{field_name}", expected_shards=2)
        assert ok_bad is False, (field_name, meta_bad)
        assert any(field_name in p for p in meta_bad["problems"]), (field_name, meta_bad["problems"])


def test_k4_registered_thresholds_file_is_valid_and_covers_the_five_crates():
    """起始門檻檔必須能被 gate 載入：linux 與 union（兩平台合計）基準都登記五個 crate 的淨未覆蓋數（非負整數）。"""
    judge = _sub("judge")
    path = PKG_DIR / "data" / "thresholds.json"
    assert path.is_file(), "缺 scripts/rust/coverage_v053/data/thresholds.json（起始門檻）"
    table, errors = judge._load_thresholds(path)
    assert not errors, errors
    assert table is not None and set(table) == {"linux", "union"}
    for basis in ("linux", "union"):
        assert set(table[basis]) == {"sw-proto", "sw-pal", "sw-cli", "sw-daemon", "sw-core"}
        assert all(isinstance(v, int) and not isinstance(v, bool) and v >= 0 for v in table[basis].values())


# --------------------------------------------------------------------------------------
# K7：CI workflow 結構
# --------------------------------------------------------------------------------------
def _workflow() -> dict:
    import yaml

    assert COVERAGE_YML.is_file(), "缺 .github/workflows/coverage.yml"
    return yaml.safe_load(COVERAGE_YML.read_text(encoding="utf-8"))


def test_k7_workflow_has_linux_windows_and_merge_jobs():
    wf = _workflow()
    jobs = wf["jobs"]
    assert set(jobs) == {"coverage-linux", "coverage-windows", "coverage-merge"}
    assert jobs["coverage-linux"]["runs-on"].startswith("ubuntu")
    assert jobs["coverage-windows"]["runs-on"].startswith("windows")
    merge = jobs["coverage-merge"]
    assert set(merge["needs"]) == {"coverage-linux", "coverage-windows"}
    assert "!cancelled()" in str(merge["if"]), "任一平台 job 失敗時合併判定仍要執行並印出「Windows 未量」"


def test_k5_output_survives_a_console_that_is_not_utf8(monkeypatch, tmp_path):
    """hosted Windows 的 stdout 預設是 cp1252：第一句中文就讓量測崩潰，什麼資料都留不下來。"""
    import io

    raw = io.BytesIO()
    monkeypatch.setattr(sys, "stdout", io.TextIOWrapper(raw, encoding="cp1252"))
    monkeypatch.setattr(sys, "stderr", io.TextIOWrapper(io.BytesIO(), encoding="cp1252"))
    code = _sub("cli").main(["judge", "--root", str(tmp_path), "--crate", C1])
    sys.stdout.flush()
    assert code == 3
    assert "證據不足" in raw.getvalue().decode("utf-8")


def test_k7_linux_job_installs_what_the_shared_gate_prerequisites_need():
    """`gate_prereqs.sh` 建 handoff bundle 需要 jsonschema；量測 job 的前置必須與 rust.yml 的 cargo job 一致。"""
    import yaml

    rust = yaml.safe_load((ROOT / ".github" / "workflows" / "rust.yml").read_text(encoding="utf-8"))
    pins = lambda steps: {p for s in steps for p in re.findall(r"(?:pyyaml|jsonschema)==[\d.]+", str(s.get("run", "")))}  # noqa: E731
    want = pins(rust["jobs"]["rust-linux-cargo"]["steps"])
    assert len(want) == 2
    linux = _workflow()["jobs"]["coverage-linux"]["steps"]
    assert any("gate_prereqs.sh" in str(s.get("run", "")) for s in linux)
    assert pins(linux) == want


def test_k7_windows_job_uses_msvc_and_llvm_tools_and_does_not_block_via_continue_on_error():
    wf = _workflow()
    win = wf["jobs"]["coverage-windows"]
    text = json.dumps(win)
    assert "x86_64-pc-windows-msvc" in text
    assert "llvm-tools-preview" in text
    assert "continue-on-error" not in text, "不用 continue-on-error 默默放行；Windows job 不列為必要檢查即不擋 PR"


def test_k7_windows_job_installs_same_python_pins_and_gate_prereqs(tmp_path):
    """Windows 量測 job 必須裝齊與 Linux 相同的 pyyaml／jsonschema 釘版並執行 gate_prereqs_windows.py。"""
    import yaml

    rust = yaml.safe_load((ROOT / ".github" / "workflows" / "rust.yml").read_text(encoding="utf-8"))
    pins = lambda steps: {p for s in steps for p in re.findall(r"(?:pyyaml|jsonschema)==[\d.]+", str(s.get("run", "")))}  # noqa: E731
    want = pins(rust["jobs"]["rust-linux-cargo"]["steps"])
    assert len(want) == 2
    win_steps = _workflow()["jobs"]["coverage-windows"]["steps"]
    assert pins(win_steps) == want
    assert any("gate_prereqs_windows.py" in str(s.get("run", "")) for s in win_steps)

    # 驗證 gate_prereqs_windows.assemble_stage2_dev_bundle 產出的 manifest 與 Linux gate_prereqs.sh（Stage 2 dev）
    # 形狀一致（含 state_schema，否則 rollback.rs::schemas_incompatible(None, None) 會拒絕更新）、並通過 schema 與 SHA256SUMS。
    spec = importlib.util.spec_from_file_location("gate_prereqs_windows_under_test", ROOT / "scripts" / "rust" / "gate_prereqs_windows.py")
    assert spec is not None and spec.loader is not None
    mod = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(mod)
    cli_bin = tmp_path / "serialwrap.exe"
    daemon_bin = tmp_path / "serialwrapd.exe"
    py_bin = tmp_path / "python.exe"
    cli_bin.write_bytes(b"MZ-fake-cli")
    daemon_bin.write_bytes(b"MZ-fake-daemon")
    py_bin.write_bytes(b"MZ-fake-python")
    out = tmp_path / "win-dev-bundle"
    vdir = mod.assemble_stage2_dev_bundle(
        repo=ROOT,
        out_dir=out,
        version="0.5.2",
        cli_exe=cli_bin,
        daemon_exe=daemon_bin,
        target_triple="x86_64-pc-windows-msvc",
        git_revision="a" * 40,
        contract_revision="b" * 40,
        python_exe=py_bin,
        python_version="3.12.3",
    )
    manifest = json.loads((vdir / "release-manifest.json").read_text(encoding="utf-8"))
    # 與 Linux scripts/rust/gate_prereqs.sh（mkbundle.sh --dev --stage 2）同形狀：rust-2-dev、無 retirement、具 state_schema
    linux_prereqs = (ROOT / "scripts" / "rust" / "gate_prereqs.sh").read_text(encoding="utf-8")
    assert "--dev --stage 2" in linux_prereqs
    assert manifest["stage"] == "rust-2-dev"
    assert "retirement" not in manifest
    assert set(manifest.keys()) == {
        "schema_version", "bundle_version", "stage", "created_at", "target",
        "git_revision", "contract_revision", "components", "pairing",
    }
    assert set(manifest["components"].keys()) == {"cli", "python_cli_delegate", "daemon", "assets", "supervisor"}
    daemon = manifest["components"]["daemon"]
    assert daemon["implementation"] == "rust"
    assert daemon["entry"] == ["bin/serialwrapd.exe"]
    assert daemon["state_schema"] == "python-state-v0"
    assert daemon["code_fingerprint"] == hashlib.sha256(b"MZ-fake-daemon").hexdigest()[:12]
    assert daemon["runtime"] == {
        "path": "py/python.exe",
        "python_version": "3.12.3",
        "sha256": hashlib.sha256(b"MZ-fake-python").hexdigest(),
    }
    assert daemon["package"]["tree_sha256"] == manifest["components"]["python_cli_delegate"]["tree_sha256"]
    assert (out / "bin" / "serialwrap.exe").is_file()
    assert (out / "bin" / "current-release.json").is_file()
    sums = (vdir / "SHA256SUMS").read_text(encoding="utf-8").splitlines()
    listed = {line.split("  ", 1)[1]: line.split("  ", 1)[0] for line in sums}
    for rel in (
        "bin/serialwrap.exe",
        "bin/serialwrapd.exe",
        "py/python.exe",
        "py/sw_core/assets/skill/SKILL.md",
        "py/sw_core/assets/skill/SKILL_WINDOWS.md",
        "py/sw_core/systemd_units.py",
    ):
        assert rel in listed, f"SHA256SUMS 缺列 {rel}"
    assert listed["bin/serialwrap.exe"] == hashlib.sha256(b"MZ-fake-cli").hexdigest()
    assert listed["bin/serialwrapd.exe"] == hashlib.sha256(b"MZ-fake-daemon").hexdigest()
    assert listed["py/python.exe"] == hashlib.sha256(b"MZ-fake-python").hexdigest()


def test_k7_merge_job_runs_the_gate_with_allow_missing_windows_and_uploads_report():
    wf = _workflow()
    steps = wf["jobs"]["coverage-merge"]["steps"]
    runs = "\n".join(str(s.get("run", "")) for s in steps)
    assert "scripts.rust.coverage_v053" in runs and " gate " in runs
    assert "--allow-missing windows" in runs
    assert "--base-thresholds" in runs
    assert "mkdir -p target/coverage" in runs
    assert runs.index("mkdir -p target/coverage") < runs.index("tee target/coverage-gate.txt")
    assert any("upload-artifact" in str(s.get("uses", "")) for s in steps)


def test_k7_linux_and_windows_jobs_upload_their_lcov_and_manifest():
    wf = _workflow()
    for job in ("coverage-linux", "coverage-windows"):
        steps = wf["jobs"][job]["steps"]
        uploads = [s for s in steps if "upload-artifact" in str(s.get("uses", ""))]
        assert uploads, job
        expected_prefix = job.replace("coverage-", "coverage-data-")
        actual_name = uploads[0]["with"]["name"]
        if "matrix" in wf["jobs"][job].get("strategy", {}):
            assert actual_name == f"{expected_prefix}-shard-${{{{ matrix.shard }}}}"
        else:
            assert actual_name == expected_prefix
        assert uploads[0].get("if") is not None and "always()" in str(uploads[0]["if"]), "量測失敗時也要上傳 manifest 供合併判定顯示「量測失敗」"


def test_k7_workflow_does_not_use_pull_request_target_or_secrets():
    text = COVERAGE_YML.read_text(encoding="utf-8")
    assert "pull_request_target" not in text
    assert "secrets." not in text
    wf = _workflow()
    assert wf["permissions"] == {"contents": "read"}


# --------------------------------------------------------------------------------------
# 審查回歸：共行扣除、lcov 完整性、逐平台缺檔、子行程自檢
# --------------------------------------------------------------------------------------
def _gate_argv(root: Path, inputs: list[Path], thresholds: Path, *extra: str) -> list[str]:
    argv = ["gate", "--root", str(root), "--thresholds", str(thresholds)]
    for d in inputs:
        argv += ["--input", str(d)]
    return argv + list(extra)


def _edit_meta(platform_dir: Path, **changes) -> None:
    path = platform_dir / "meta.json"
    meta = json.loads(path.read_text(encoding="utf-8"))
    for key, value in changes.items():
        if value is None:
            meta.pop(key, None)
        else:
            meta[key] = value
    path.write_text(json.dumps(meta, ensure_ascii=False), encoding="utf-8")


def _edit_lcov(platform_dir: Path, old: str, new: str, count: int = 1) -> None:
    path = platform_dir / "lcov.info"
    text = path.read_text(encoding="utf-8")
    assert old in text, old
    path.write_text(text.replace(old, new, count), encoding="utf-8")


SHARED_LIB = """pub fn f(x: bool) -> i32 {
    if x {
        #[cfg(any(test, feature = "test-fakes"))] { let _fake = 1; } return 42;
    }
    0
}
"""


def test_k1_test_hook_sharing_a_line_with_product_code_keeps_the_line(tmp_path, capsys):
    """同一行在扣除區段之後還有產品敘述：整行保留在分母，未覆蓋就是未覆蓋（不得判達標）。"""
    _write(tmp_path, f"crates/{C1}/src/lib.rs", SHARED_LIB)
    _write(tmp_path, f"crates/{C2}/src/lib.rs", CORE_RS)
    lcov = {
        f"crates/{C1}/src/lib.rs": {1: 1, 2: 1, 3: 0, 5: 1},
        f"crates/{C2}/src/lib.rs": {1: 1, 2: 1, 3: 1, 4: 1},
    }
    _add_other_crates(tmp_path, lcov)
    inputs = _both_platforms(tmp_path, tmp_path, lcov)
    scan = _sub("rustsrc").scan_tree(tmp_path, crates=CRATES)
    assert scan.exclusion(f"crates/{C1}/src/lib.rs", 3) is None
    code, out = _run(_judge_args(tmp_path, inputs), capsys)
    assert code == 1, out
    assert "達標" not in out
    assert re.search(r"未扣豁免：覆蓋 10/11", out), out


def test_k1_product_code_before_or_after_a_region_on_the_same_line_is_not_excluded(tmp_path):
    rustsrc = _sub("rustsrc")
    text = """pub fn g(x: bool) -> u32 {
    let before = 1; #[cfg(feature = "test-fakes")] hook();
    #[cfg(feature = "test-fakes")]
    if x {
        probe();
    } let after = 2;
    before + after
}
"""
    _write(tmp_path, f"crates/{C1}/src/lib.rs", text)
    scan = rustsrc.scan_tree(tmp_path, crates=(C1,))
    rel = f"crates/{C1}/src/lib.rs"
    assert not scan.errors, scan.errors
    assert scan.exclusion(rel, _ln(text, "let before = 1;")) is None
    assert scan.exclusion(rel, _ln(text, "} let after = 2;")) is None
    assert scan.exclusion(rel, _ln(text, "probe();"))
    assert scan.exclusion(rel, _ln(text, "if x {"))


def test_k1_two_test_regions_on_one_line_are_still_excluded(tmp_path):
    """整行的 token 都落在某個扣除區段內（聯集）才扣除；兩個相鄰掛鉤互相不算產品碼。"""
    rustsrc = _sub("rustsrc")
    text = """pub fn k() {
    #[cfg(feature = "test-fakes")] a(); #[cfg(test)] b();
    c();
}
"""
    _write(tmp_path, f"crates/{C1}/src/lib.rs", text)
    scan = rustsrc.scan_tree(tmp_path, crates=(C1,))
    rel = f"crates/{C1}/src/lib.rs"
    assert scan.exclusion(rel, _ln(text, "a();"))
    assert scan.exclusion(rel, _ln(text, "c();")) is None


LIB_LCOV_MUTATIONS = {
    "count_not_a_number": ("DA:3,1", "DA:3,broken"),
    "negative_count": ("DA:3,1", "DA:3,-1"),
    "line_zero": ("DA:3,1", "DA:0,1"),
    "truncated_da": ("DA:3,1", "DA:3"),
    "unknown_directive": ("DA:3,1", "DX:3,1"),
    "missing_first_end_of_record": ("end_of_record\n", ""),
    "da_outside_record": ("SF:", "DA:1,1\nSF:"),
    "end_of_record_outside_record": ("SF:", "end_of_record\nSF:"),
}


@pytest.mark.parametrize("name", sorted(LIB_LCOV_MUTATIONS))
def test_k2_damaged_lcov_is_insufficient_not_silently_cleaned(tmp_path, capsys, name):
    """解析不了的列、結構不完整的記錄一律證據不足；不得丟掉那一列後照算百分比。"""
    full = _basic_tree(tmp_path)
    inputs = _both_platforms(tmp_path, tmp_path, full)
    for d in inputs:
        _edit_lcov(d, *LIB_LCOV_MUTATIONS[name])
    code, out = _run(_judge_args(tmp_path, inputs), capsys)
    assert code == 3, out
    assert "lcov.info 損壞" in out, out
    assert "達標" not in out


def test_k2_lcov_truncated_inside_the_last_record_is_insufficient(tmp_path, capsys):
    full = _basic_tree(tmp_path)
    inputs = _both_platforms(tmp_path, tmp_path, full)
    path = inputs[0] / "lcov.info"
    text = path.read_text(encoding="utf-8")
    path.write_text(text[: text.rindex("end_of_record")], encoding="utf-8")
    code, out = _run(_judge_args(tmp_path, inputs), capsys)
    assert code == 3, out
    assert "lcov.info 損壞" in out, out


def test_k2_llvm_cov_record_keywords_are_accepted():
    lcovfile = _sub("lcovfile")
    text = (
        f"SF:/r/crates/{C1}/src/lib.rs\nFN:1,f\nFNDA:2,f\nFNF:1\nFNH:1\nDA:1,2\nDA:2,0,abcDEF+/\n"
        "BRDA:1,0,0,-\nBRF:1\nBRH:0\nLF:2\nLH:1\nend_of_record\n"
    )
    data, stats = lcovfile.parse_lcov(text, CRATES)
    assert stats["bad_lines"] == 0, stats
    assert data == {f"crates/{C1}/src/lib.rs": {1: 2, 2: 0}}


def test_k2_damaged_linux_lcov_blocks_the_gate_even_with_allow_missing_windows(tmp_path, capsys):
    full = _basic_tree(tmp_path)
    linux = _platform(tmp_path / "in-linux", tmp_path, "linux", full)
    _edit_lcov(linux, "DA:3,1", "DA:3,broken")
    th = _thresholds(tmp_path / "t.json", {"linux": {C1: 0, C2: 0}})
    code, out = _run(_gate_argv(tmp_path, [linux], th, "--allow-missing", "windows"), capsys)
    assert code == 3, out
    assert "lcov.info 損壞" in out


def test_k2_empty_linux_data_cannot_pass_the_ratchet(tmp_path, capsys):
    """有效 manifest（run_ok＝真）＋空 lcov＋門檻 0：分母 0 是沒有證據，不是「淨未覆蓋 0」。"""
    _basic_tree(tmp_path)
    linux = _platform(tmp_path / "in-linux", tmp_path, "linux", {})
    th = _thresholds(tmp_path / "t.json", {"linux": {C1: 0, C2: 0}})
    code, out = _run(_gate_argv(tmp_path, [linux], th, "--allow-missing", "windows"), capsys)
    assert code == 3, out
    assert "沒有任何產品碼行" in out, out
    assert "棘輪）：通過" not in out


def test_k2_file_missing_from_the_only_present_platform_is_insufficient(tmp_path, capsys):
    """缺另一平台不得停用缺檔檢查：Linux 會編譯的產品檔沒有出現在 Linux lcov，就是少量一個 object。"""
    full = _basic_tree(tmp_path)
    del full[f"crates/{C1}/src/work.rs"]
    linux = _platform(tmp_path / "in-linux", tmp_path, "linux", full)
    th = _thresholds(tmp_path / "t.json", {"linux": {C1: 0, C2: 0}})
    code, out = _run(_gate_argv(tmp_path, [linux], th, "--allow-missing", "windows"), capsys)
    assert code == 3, out
    assert f"crates/{C1}/src/work.rs" in out
    assert "未出現在 linux 的 lcov" in out, out


def test_k2_file_missing_from_one_of_two_platforms_is_insufficient(tmp_path, capsys):
    full = _basic_tree(tmp_path)
    windows = {k: v for k, v in full.items() if not k.endswith("work.rs")}
    inputs = _both_platforms(tmp_path, tmp_path, full, windows)
    code, out = _run(_judge_args(tmp_path, inputs), capsys)
    assert code == 3, out
    assert "未出現在 windows 的 lcov" in out, out


def test_k2_record_without_any_da_line_does_not_count_as_present(tmp_path, capsys):
    full = _basic_tree(tmp_path)
    full[f"crates/{C1}/src/work.rs"] = {}
    inputs = _both_platforms(tmp_path, tmp_path, full)
    code, out = _run(_judge_args(tmp_path, inputs), capsys)
    assert code == 3, out
    assert f"crates/{C1}/src/work.rs" in out


def test_k2_lcov_differing_from_the_measured_coverage_map_list_is_insufficient(tmp_path, capsys):
    """lcov 被截掉一個 DA 列（檔案仍在、語法仍合法）：與量測時記下的 coverage map 清單對不上。"""
    full = _basic_tree(tmp_path)
    inputs = _both_platforms(tmp_path, tmp_path, full)
    for d in inputs:
        _edit_lcov(d, "DA:5,1\n", "")
    code, out = _run(_judge_args(tmp_path, inputs), capsys)
    assert code == 3, out
    assert "coverage map 清單" in out, out


def test_k2_manifest_without_coverage_map_list_is_insufficient(tmp_path, capsys):
    full = _basic_tree(tmp_path)
    inputs = _both_platforms(tmp_path, tmp_path, full)
    for d in inputs:
        _edit_meta(d, coverage_map=None)
    code, out = _run(_judge_args(tmp_path, inputs), capsys)
    assert code == 3, out
    assert "coverage_map" in out, out


def _platform_gated_tree(root: Path) -> tuple[dict, dict]:
    """平台限定的模組、內層模組、檔頭屬性與單一函式；各平台 lcov 只含自己會編譯的部分。"""
    _write(
        root,
        f"crates/{C1}/src/lib.rs",
        "#[cfg(unix)]\npub mod nix;\n#[cfg(windows)]\npub mod win;\n#[cfg(windows)]\npub mod outer {\n    pub mod inner;\n}\n"
        "pub mod gated;\n#[cfg(not(target_os = \"linux\"))]\npub mod nonlinux;\npub fn shared() {}\n",
    )
    body = "pub fn f() {\n    let _ = 1;\n}\n"
    _write(root, f"crates/{C1}/src/nix.rs", body)
    _write(root, f"crates/{C1}/src/win.rs", body)
    _write(root, f"crates/{C1}/src/outer/inner.rs", body)
    _write(root, f"crates/{C1}/src/gated.rs", "#![cfg(windows)]\n" + body)
    _write(root, f"crates/{C1}/src/nonlinux.rs", "#[cfg(windows)]\npub fn only_windows() {}\n")
    _write(root, f"crates/{C2}/src/lib.rs", CORE_RS)
    lib = {12: 1}
    core = {f"crates/{C2}/src/lib.rs": {1: 1, 2: 1, 3: 1, 4: 1}}
    three = {1: 1, 2: 1, 3: 1}
    linux = {f"crates/{C1}/src/lib.rs": lib, f"crates/{C1}/src/nix.rs": three, **core}
    windows = {
        f"crates/{C1}/src/lib.rs": lib,
        f"crates/{C1}/src/win.rs": three,
        f"crates/{C1}/src/outer/inner.rs": three,
        f"crates/{C1}/src/gated.rs": {2: 1, 3: 1, 4: 1},
        f"crates/{C1}/src/nonlinux.rs": {2: 1},
        **core,
    }
    _add_other_crates(root, linux, windows)
    return linux, windows


def test_k2_platform_gated_files_are_not_required_from_the_other_platform(tmp_path, capsys):
    linux, windows = _platform_gated_tree(tmp_path)
    inputs = _both_platforms(tmp_path, tmp_path, linux, windows)
    code, out = _run(_judge_args(tmp_path, inputs), capsys)
    assert code == 0, out
    th = _thresholds(tmp_path / "t.json", {"linux": {C1: 0, C2: 0}})
    code2, out2 = _run(_gate_argv(tmp_path, [inputs[0]], th, "--allow-missing", "windows"), capsys)
    assert code2 == 0, out2


@pytest.mark.parametrize("dropped", ["win.rs", "outer/inner.rs", "gated.rs", "nonlinux.rs"])
def test_k2_platform_gated_file_is_required_on_the_platform_that_compiles_it(tmp_path, capsys, dropped):
    linux, windows = _platform_gated_tree(tmp_path)
    del windows[f"crates/{C1}/src/{dropped}"]
    inputs = _both_platforms(tmp_path, tmp_path, linux, windows)
    code, out = _run(_judge_args(tmp_path, inputs), capsys)
    assert code == 3, out
    assert f"crates/{C1}/src/{dropped}" in out
    assert "未出現在 windows 的 lcov" in out, out


def test_k2_module_behind_an_unknown_cfg_is_still_required(tmp_path, capsys):
    """無法判定該平台會不會編譯時照樣要求（寧可證據不足，不默默放掉整個檔案）。"""
    _write(tmp_path, f"crates/{C1}/src/lib.rs", "#[cfg(debug_assertions)]\npub mod dbg;\npub fn a() {}\n")
    _write(tmp_path, f"crates/{C1}/src/dbg.rs", "pub fn d() {}\n")
    _write(tmp_path, f"crates/{C2}/src/lib.rs", CORE_RS)
    lcov = {f"crates/{C1}/src/lib.rs": {3: 1}, f"crates/{C2}/src/lib.rs": {1: 1, 2: 1, 3: 1, 4: 1}}
    _add_other_crates(tmp_path, lcov)
    inputs = _both_platforms(tmp_path, tmp_path, lcov)
    code, out = _run(_judge_args(tmp_path, inputs), capsys)
    assert code == 3, out
    assert f"crates/{C1}/src/dbg.rs" in out


@pytest.mark.parametrize("selfcheck", [None, {"ok": False, "message": "子行程計數遺失"}])
def test_k6_measurement_without_a_passed_selfcheck_is_insufficient(tmp_path, capsys, selfcheck):
    full = _basic_tree(tmp_path)
    inputs = _both_platforms(tmp_path, tmp_path, full)
    _edit_meta(inputs[1], selfcheck=selfcheck)
    code, out = _run(_judge_args(tmp_path, inputs), capsys)
    assert code == 3, out
    assert "自檢" in out, out
    assert "達標" not in out


def _linux_and_windows(tmp_path: Path) -> tuple[Path, Path, Path]:
    full = _basic_tree(tmp_path)
    linux, windows = _both_platforms(tmp_path, tmp_path, full)
    th = _thresholds(tmp_path / "t.json", {"linux": {C1: 0, C2: 0}})
    return linux, windows, th


@pytest.mark.parametrize(
    "failure",
    ["run_failed", "selfcheck_failed", "no_lcov", "no_manifest"],
)
def test_k7_failed_windows_measurement_is_reported_as_unmeasured_not_blocking(tmp_path, capsys, failure):
    """K7：Windows 量測跑不起來時，合併門檻印「Windows 未量」、只用 Linux 基準；judge 仍是證據不足。"""
    linux, windows, th = _linux_and_windows(tmp_path)
    if failure == "run_failed":
        _edit_meta(windows, run_ok=False, failed_binaries=["sw-pal::serial"])
    elif failure == "selfcheck_failed":
        _edit_meta(windows, run_ok=False, selfcheck={"ok": False, "message": "子行程計數遺失"})
    elif failure == "no_lcov":
        _edit_meta(windows, run_ok=False, coverage_map={}, sources={})
        (windows / "lcov.info").unlink()
    else:
        (windows / "meta.json").unlink()
        (windows / "lcov.info").unlink()
    code, out = _run(_gate_argv(tmp_path, [linux, windows], th, "--allow-missing", "windows"), capsys)
    assert code == 0, out
    assert "Windows 未量" in out
    assert "總數證據不足" in out
    assert "平台 windows：未量" in out, out
    assert "達標" not in out
    code2, out2 = _run(_judge_args(tmp_path, [linux, windows]), capsys)
    assert code2 == 3, out2


@pytest.mark.parametrize("damage", ["corrupt_lcov", "other_commit", "no_selfcheck_linux", "linux_run_failed"])
def test_k7_allow_missing_windows_does_not_excuse_other_evidence_problems(tmp_path, capsys, damage):
    """只有「自己表明量測沒成功」的 Windows 輸入可降為未量；資料宣稱成功卻損壞、對不上，或 Linux 失敗，照舊證據不足。"""
    linux, windows, th = _linux_and_windows(tmp_path)
    if damage == "corrupt_lcov":
        _edit_lcov(windows, "DA:3,1", "DA:3,broken")
    elif damage == "other_commit":
        _edit_meta(windows, commit=OTHER_COMMIT)
    elif damage == "no_selfcheck_linux":
        _edit_meta(linux, selfcheck={"ok": False, "message": "x"})
    else:
        _edit_meta(linux, run_ok=False)
    code, out = _run(_gate_argv(tmp_path, [linux, windows], th, "--allow-missing", "windows"), capsys)
    assert code == 3, out
    reason = {"corrupt_lcov": "lcov.info 損壞", "other_commit": "commit 不同", "no_selfcheck_linux": "自檢", "linux_run_failed": "量測失敗"}
    assert reason[damage] in out, out


CONTRADICTIONS = {
    # 宣稱成功（run_ok 為真）卻自我矛盾：不得降為「未量」，一律證據不足
    "selfcheck_false_but_run_ok": lambda d: _edit_meta(d, selfcheck={"ok": False, "message": "子行程計數遺失"}),
    "selfcheck_missing_but_run_ok": lambda d: _edit_meta(d, selfcheck=None),
    "lcov_missing_but_run_ok": lambda d: (d / "lcov.info").unlink(),
    "failed_binaries_listed_but_run_ok": lambda d: _edit_meta(d, failed_binaries=["sw-pal::serial"]),
    "empty_profraw_but_run_ok": lambda d: _edit_meta(d, profraw={"good": 1, "empty": 2, "stray": 0}),
    "export_warning_but_run_ok": lambda d: _edit_meta(d, problems=["llvm-cov export 有警告（見 logs/export.log）"]),
    "merge_failure_reported_but_run_ok": lambda d: _edit_meta(d, problems=["llvm-profdata merge 失敗（rc=1）：壞檔"]),
    "selfcheck_failure_reported_but_run_ok": lambda d: _edit_meta(d, problems=["自檢失敗：子行程計數遺失"]),
    "no_counters_reported_but_run_ok": lambda d: _edit_meta(d, problems=["沒有任何可用的計數檔"]),
    "no_good_profraw_but_run_ok": lambda d: _edit_meta(d, profraw={"good": 0, "empty": 0, "stray": 0}),
    "damaged_lcov_lines_but_run_ok": lambda d: _edit_meta(d, lcov={"files": 1, "lines": 1, "bad_lines": 3}),
    # 型別損壞：不論 run_ok 真假都是證據問題（不得拋例外，也不得當成「未量」）
    "failed_binaries_not_a_list_run_ok_true": lambda d: _edit_meta(d, failed_binaries=123),
    "failed_binaries_not_a_list_run_ok_false": lambda d: _edit_meta(d, run_ok=False, failed_binaries=123),
    "failed_binaries_missing_run_ok_false": lambda d: _edit_meta(d, run_ok=False, failed_binaries=None),
    "run_ok_not_a_bool": lambda d: _edit_meta(d, run_ok="false"),
    "commit_missing_run_ok_false": lambda d: _edit_meta(d, run_ok=False, commit=None),
    "dirty_not_a_bool_run_ok_false": lambda d: _edit_meta(d, run_ok=False, dirty="x"),
    "coverage_map_not_a_dict_run_ok_false": lambda d: _edit_meta(d, run_ok=False, coverage_map=[]),
    "selfcheck_not_a_dict_run_ok_false": lambda d: _edit_meta(d, run_ok=False, selfcheck="x"),
    "unknown_platform_name": lambda d: _edit_meta(d, platform="plan9", run_ok=False),
    "unknown_schema": lambda d: _edit_meta(d, schema=2, run_ok=False),
    "manifest_not_utf8": lambda d: (d / "meta.json").write_bytes(b"\xff\xfe{"),
}


@pytest.mark.parametrize("name", sorted(CONTRADICTIONS))
def test_k7_allow_missing_windows_rejects_contradictory_or_malformed_manifests(tmp_path, capsys, name):
    linux, windows, th = _linux_and_windows(tmp_path)
    CONTRADICTIONS[name](windows)
    code, out = _run(_gate_argv(tmp_path, [linux, windows], th, "--allow-missing", "windows"), capsys)
    assert code == 3, out
    assert "門檻（棘輪）：通過" not in out, out
    code2, out2 = _run(_judge_args(tmp_path, [linux, windows]), capsys)
    assert code2 == 3, out2
    assert "判定：達標" not in out2, out2


def test_k7_a_stray_counter_report_alone_is_not_a_contradiction(tmp_path, capsys):
    """量測端只有「計數檔未歸位（已併入）」這一種訊息能與 run_ok 為真並存；以量測端實際產生的訊息驗證。"""
    linux, windows, th = _linux_and_windows(tmp_path)
    pool, elsewhere = tmp_path / "pool", tmp_path / "elsewhere"
    pool.mkdir()
    elsewhere.mkdir()
    (pool / "a.profraw").write_bytes(b"x")
    (elsewhere / "default_1_0.profraw").write_bytes(b"x")
    report = _sub("runner").collect_profraw(pool, [elsewhere])
    assert len(report.problems) == 1, report.problems
    for d in (linux, windows):
        _edit_meta(d, problems=report.problems, profraw={"good": 2, "empty": 0, "stray": 1}, lcov={"bad_lines": 0})
    code, out = _run(_judge_args(tmp_path, [linux, windows]), capsys)
    assert code == 0, out


@pytest.mark.parametrize("kind", ["does_not_exist", "is_a_file"])
def test_k7_an_input_that_is_not_a_directory_is_an_evidence_problem(tmp_path, capsys, kind):
    """呼叫端拼錯目錄不是「未量」：不得默默略過後放行。"""
    linux, _windows, th = _linux_and_windows(tmp_path)
    bogus = tmp_path / "bogus-input"
    if kind == "is_a_file":
        bogus.write_text("x", encoding="utf-8")
    code, out = _run(_gate_argv(tmp_path, [linux, bogus], th, "--allow-missing", "windows"), capsys)
    assert code == 3, out
    assert str(bogus) in out, out


@pytest.mark.parametrize("second", ["failed", "failed_twice"])
def test_k7_a_platform_supplied_twice_is_not_silently_dropped(tmp_path, capsys, second):
    """同一平台既有成功又有失敗的輸入（或兩份失敗）：不得丟掉其中一份後照常判定。"""
    linux, windows, th = _linux_and_windows(tmp_path)
    other = tmp_path / "windows-other"
    shutil.copytree(windows, other)
    _edit_meta(other, run_ok=False, failed_binaries=["sw-pal::serial"])
    inputs = [linux, windows, other]
    if second == "failed_twice":
        _edit_meta(windows, run_ok=False)
    code, out = _run(_gate_argv(tmp_path, inputs, th, "--allow-missing", "windows"), capsys)
    assert code == 3, out
    assert "windows 重複提供" in out, out


@pytest.mark.parametrize("extra", ["both_platforms_present", "two_empty_directories"])
def test_k7_surplus_directories_without_a_manifest_are_not_swallowed(tmp_path, capsys, extra):
    """沒有 meta.json 的目錄只能對應「允許缺席且實際缺席」的平台；多出來的要列為證據問題。"""
    linux, windows, th = _linux_and_windows(tmp_path)
    empties = [tmp_path / "empty-a", tmp_path / "empty-b"]
    for d in empties:
        d.mkdir()
    inputs = [linux, windows, empties[0]] if extra == "both_platforms_present" else [linux, *empties]
    code, out = _run(_gate_argv(tmp_path, inputs, th, "--allow-missing", "windows"), capsys)
    assert code == 3, out
    assert "沒有 meta.json 的輸入" in out, out


def _fake_toolchain(monkeypatch, runner, *, selfcheck_ok: bool, export_text: str) -> list[list[str]]:
    """以假的 rustc／cargo／llvm 工具驅動 `run`，不啟動任何建置。回傳被呼叫過的命令。"""
    import subprocess

    calls: list[list[str]] = []
    monkeypatch.setattr(
        runner, "llvm_tools", lambda rustc="rustc", **kw: (Path("/llvm/llvm-profdata"), Path("/llvm/llvm-cov"), "x86_64-pc-windows-msvc")
    )
    monkeypatch.setattr(runner, "_git", lambda root, *a: f"{COMMIT}\n" if a[0] == "rev-parse" else "")
    monkeypatch.setattr(runner, "selfcheck", lambda work, platform="linux", **kw: (selfcheck_ok, "假自檢"))
    monkeypatch.setattr(runner, "collect_profraw", lambda pool, stray_roots=None: runner.PoolReport([Path(pool) / "a.profraw"], [], [], []))

    def fake_run(cmd, **kw):
        calls.append([str(c) for c in cmd])
        stdout = "rustc 1.96.1\n" if cmd[0] == "rustc" else export_text if "export" in cmd else ""
        return subprocess.CompletedProcess(cmd, 0, stdout, "")

    monkeypatch.setattr(runner.subprocess, "run", fake_run)
    monkeypatch.setattr(runner, "build_with_timeout", lambda cmd, **kw: fake_run(cmd, **kw).returncode)
    return calls


def _fake_run_cli(tmp_path: Path, platform: str) -> tuple[int, dict, Path]:
    out = tmp_path / "out"
    code = _sub("cli").main(["run", "--root", str(tmp_path), "--out", str(out), "--platform", platform, "--crate", C1])
    return code, json.loads((out / "meta.json").read_text(encoding="utf-8")), out


GOOD_EXPORT = f"SF:/work/repo/crates/{C1}/src/lib.rs\nFN:1,f\nDA:1,1\nDA:2,1\nLF:2\nLH:2\nend_of_record\n"


def test_k6_run_records_the_selfcheck_and_the_coverage_map_list(tmp_path, monkeypatch, capsys):
    _write(tmp_path, f"crates/{C1}/src/lib.rs", "pub fn f() {\n}\n")
    _fake_toolchain(monkeypatch, _sub("runner"), selfcheck_ok=True, export_text=GOOD_EXPORT)
    code, meta, out = _fake_run_cli(tmp_path, "windows")
    assert code == 0, capsys.readouterr().out
    assert meta["run_ok"] is True
    assert meta["selfcheck"]["ok"] is True
    assert meta["coverage_map"] == {f"crates/{C1}/src/lib.rs": 2}
    assert (out / "lcov.info").is_file()


def test_k6_windows_selfcheck_failure_fails_the_measurement(tmp_path, monkeypatch, capsys):
    """Windows 自檢失敗：仍跑完建置與量測（讓 CI 看得到工具鏈能不能跑），但 run_ok＝假、退出碼非 0。"""
    _write(tmp_path, f"crates/{C1}/src/lib.rs", "pub fn f() {\n}\n")
    calls = _fake_toolchain(monkeypatch, _sub("runner"), selfcheck_ok=False, export_text=GOOD_EXPORT)
    code, meta, _ = _fake_run_cli(tmp_path, "windows")
    assert code != 0, capsys.readouterr().out
    assert meta["run_ok"] is False
    assert meta["selfcheck"]["ok"] is False
    assert any("自檢" in p for p in meta["problems"]), meta["problems"]
    assert any(c[0] == "cargo" for c in calls)


def test_k6_run_rejects_a_damaged_llvm_cov_export_instead_of_cleaning_it(tmp_path, monkeypatch, capsys):
    _write(tmp_path, f"crates/{C1}/src/lib.rs", "pub fn f() {\n}\n")
    damaged = GOOD_EXPORT.replace("DA:2,1", "DA:2,broken")
    _fake_toolchain(monkeypatch, _sub("runner"), selfcheck_ok=True, export_text=damaged)
    code, meta, out = _fake_run_cli(tmp_path, "windows")
    assert code != 0, capsys.readouterr().out
    assert meta["run_ok"] is False
    assert any("損壞" in p for p in meta["problems"]), meta["problems"]
    assert not (out / "lcov.info").exists()


# --------------------------------------------------------------------------------------
# 扣除邊界：測試掛鉤的語法節點不得吞掉後面的產品碼，也不得把自己的分號或泛型欄位留在分母
# --------------------------------------------------------------------------------------
def _scan_one_file(tmp_path: Path, text: str):
    rel = f"crates/{C1}/src/lib.rs"
    _write(tmp_path, rel, text)
    scan = _sub("rustsrc").scan_tree(tmp_path, crates=(C1,))
    assert not scan.errors, scan.errors
    return scan, rel


def test_k1_trailing_semicolon_of_a_test_only_block_is_excluded_with_it(tmp_path):
    text = """pub fn f() {
    #[cfg(any(test, feature = "test-fakes"))] { let _a = 1; };
    #[cfg(any(test, feature = "test-fakes"))]
    {
        let _b = 2;
    };
    done();
}
"""
    scan, rel = _scan_one_file(tmp_path, text)
    for needle in ("let _a = 1;", "let _b = 2;", "    };"):
        assert scan.exclusion(rel, _ln(text, needle)), needle
    assert scan.exclusion(rel, _ln(text, "done();")) is None


BLOCK_STATEMENTS = {
    "if": "if x { hook(); }",
    "if_else": "if x { hook(); } else { hook2(); }",
    "match": "match x { _ => hook() }",
    "loop": "loop { break; }",
    "while": "while x { hook(); }",
    "for": "for _ in 0..1 { hook(); }",
    "labelled_loop": "'a: loop { break 'a; }",
    "unsafe_block": "unsafe { hook(); }",
    "brace_macro": "trace_hook! { x }",
}
PREFIXED_FOLLOWERS = {"deref": "*p = 42;", "negation": "-1", "reference": "&42", "closure": "|a: u8| a"}


@pytest.mark.parametrize("layout", ["next_line", "same_line"])
@pytest.mark.parametrize(
    "head,follower",
    [(h, "deref") for h in sorted(BLOCK_STATEMENTS)] + [("if", f) for f in sorted(PREFIXED_FOLLOWERS) if f != "deref"],
)
def test_k1_unary_prefix_after_a_block_statement_stays_in_the_denominator(tmp_path, head, follower, layout):
    """陳述式位置的區塊型運算式不接二元運算子：後面的 `*`、`-`、`&`、`|` 是下一段產品碼。"""
    stmt, after = BLOCK_STATEMENTS[head], PREFIXED_FOLLOWERS[follower]
    sep = "\n    " if layout == "next_line" else " "
    text = f'pub fn f(x: bool, p: &mut i32) {{\n    #[cfg(feature = "test-fakes")]\n    {stmt}{sep}{after}\n}}\n'
    scan, rel = _scan_one_file(tmp_path, text)
    assert scan.exclusion(rel, _ln(text, after)) is None, text
    if layout == "next_line":
        assert scan.exclusion(rel, _ln(text, stmt)), text


def test_k1_block_like_match_arm_body_does_not_swallow_the_next_arm(tmp_path):
    text = """pub fn f(v: i32, x: bool) -> i32 {
    match v {
        #[cfg(feature = "test-fakes")]
        1 => if x { 0 } else { 1 }
        -1 => 2,
        _ => 3,
    }
}
"""
    scan, rel = _scan_one_file(tmp_path, text)
    assert scan.exclusion(rel, _ln(text, "1 => if x"))
    assert scan.exclusion(rel, _ln(text, "-1 => 2,")) is None


def test_k1_block_like_element_inside_brackets_still_takes_the_following_operator(tmp_path):
    """引數／陣列元素位置的 `if` 仍可接二元運算子，整個元素一起扣除。"""
    text = """pub fn f(x: bool) -> [i32; 2] {
    [
        #[cfg(feature = "test-fakes")]
        if x { 1 } else { 2 }
        - 1,
        5,
    ]
}
"""
    scan, rel = _scan_one_file(tmp_path, text)
    assert scan.exclusion(rel, _ln(text, "- 1,"))
    assert scan.exclusion(rel, _ln(text, "5,")) is None


def test_k1_statement_with_method_chain_or_struct_literal_is_still_excluded_to_its_semicolon(tmp_path):
    text = """pub fn f(x: bool) {
    #[cfg(feature = "test-fakes")]
    match x { _ => hook() }
        .finish();
    #[cfg(feature = "test-fakes")]
    total = S { a: 1 }
        - 1;
    keep();
}
"""
    scan, rel = _scan_one_file(tmp_path, text)
    assert scan.exclusion(rel, _ln(text, ".finish();"))
    assert scan.exclusion(rel, _ln(text, "- 1;"))
    assert scan.exclusion(rel, _ln(text, "keep();")) is None


@pytest.mark.parametrize(
    "following",
    ["b > 0,", "b > -1,", "b > (0),", "c,", "c >> 1,", "c > ::core::i32::MAX,", "c > { 1 },"],
)
def test_k1_less_than_after_an_upper_case_name_is_a_comparison_not_a_generic(tmp_path, following):
    text = f"""pub fn g(b: u32, c: bool) {{
    h([
        #[cfg(feature = "test-fakes")]
        MAX < b,
        {following}
    ]);
}}
"""
    scan, rel = _scan_one_file(tmp_path, text)
    assert scan.exclusion(rel, _ln(text, "MAX < b,"))
    assert scan.exclusion(rel, _ln(text, following)) is None, text


@pytest.mark.parametrize("condition", ["unsafe { probe() } == 0", "unsafe { probe() } && x"])
def test_k1_unsafe_block_inside_a_condition_does_not_end_the_if(tmp_path, condition):
    """條件式裡的 `unsafe { … }` 不是 `if` 的本體：整個 `if` 仍要一起扣除。"""
    text = f"""fn f(x: bool) {{
    #[cfg(feature = "test-fakes")]
    if {condition} {{
        hook();
    }}
    product();
}}
"""
    scan, rel = _scan_one_file(tmp_path, text)
    assert scan.exclusion(rel, _ln(text, "hook();")), text
    assert scan.exclusion(rel, _ln(text, "product();")) is None


def test_k1_unsafe_match_arm_body_does_not_swallow_the_next_arm(tmp_path):
    text = """pub fn f(v: i32) -> i32 {
    match v {
        #[cfg(feature = "test-fakes")]
        1 => unsafe { hook() }
        -1 => 2,
        _ => 3,
    }
}
"""
    scan, rel = _scan_one_file(tmp_path, text)
    assert scan.exclusion(rel, _ln(text, "1 => unsafe"))
    assert scan.exclusion(rel, _ln(text, "-1 => 2,")) is None


def test_k1_generic_field_types_are_still_excluded_whole(tmp_path):
    text = """pub struct S<'a> {
    #[cfg(feature = "test-fakes")]
    m: HashMap<K, Vec<u8>>,
    #[cfg(feature = "test-fakes")]
    f: Option<Box<dyn Fn(u8, u8) -> Vec<u8>>>,
    #[cfg(feature = "test-fakes")]
    g: Wrapper<'a, [u8; 4], { 1 }>,
    after: u32,
    #[cfg(feature = "test-fakes")]
    last: PhantomData<(K, V)>
}
"""
    scan, rel = _scan_one_file(tmp_path, text)
    for needle in ("m: HashMap", "f: Option", "g: Wrapper", "last: Phantom"):
        assert scan.exclusion(rel, _ln(text, needle)), needle
    assert scan.exclusion(rel, _ln(text, "after: u32,")) is None


# --------------------------------------------------------------------------------------
# K6：測試行程的暫存目錄每次專屬，不掃整個系統暫存目錄
# --------------------------------------------------------------------------------------
def _fake_system_tmp(tmp_path: Path, monkeypatch) -> Path:
    system_tmp = tmp_path / "system-tmp"
    system_tmp.mkdir()
    monkeypatch.setattr(tempfile, "tempdir", str(system_tmp))
    for name in ("TMPDIR", "TEMP", "TMP"):
        monkeypatch.delenv(name, raising=False)
    _write(tmp_path, f"crates/{C1}/src/lib.rs", "pub fn f() {\n}\n")
    return system_tmp


def _spy_collect(monkeypatch, runner, real_collect) -> dict:
    seen: dict = {}

    def spy(pool, stray_roots=None):
        report = real_collect(pool, stray_roots)
        seen.update(roots=[Path(r) for r in stray_roots or []], stray=list(report.stray))
        return report

    monkeypatch.setattr(runner, "collect_profraw", spy)
    return seen


def _run_cli_in(tmp_path: Path, platform: str, *extra: str) -> dict:
    out = tmp_path / "out"
    _sub("cli").main(["run", "--root", str(tmp_path), "--out", str(out), "--platform", platform, "--crate", C1, *extra])
    return json.loads((out / "meta.json").read_text(encoding="utf-8"))


def test_k6_run_does_not_sweep_leftover_counters_from_the_system_temp_dir(tmp_path, monkeypatch, capsys):
    """別的行程（例如 pytest 的殘留）在系統暫存目錄留下的計數檔不得併入本次量測。"""
    system_tmp = _fake_system_tmp(tmp_path, monkeypatch)
    leftover = system_tmp / "pytest-of-someone" / "default_123_0.profraw"
    leftover.parent.mkdir()
    leftover.write_bytes(b"junk")
    runner = _sub("runner")
    real_collect = runner.collect_profraw
    _fake_toolchain(monkeypatch, runner, selfcheck_ok=True, export_text=GOOD_EXPORT)
    seen = _spy_collect(monkeypatch, runner, real_collect)
    meta = _run_cli_in(tmp_path, "windows")
    assert seen["stray"] == [], capsys.readouterr().out
    assert meta["profraw"]["stray"] == 0


@pytest.mark.parametrize("platform,extra", [("windows", []), ("linux", []), ("linux", ["--no-isolate"])])
def test_k6_run_gives_test_processes_a_private_temp_dir_and_scans_only_it(tmp_path, monkeypatch, capsys, platform, extra):
    system_tmp = _fake_system_tmp(tmp_path, monkeypatch)
    runner = _sub("runner")
    real_collect = runner.collect_profraw
    _fake_toolchain(monkeypatch, runner, selfcheck_ok=True, export_text=GOOD_EXPORT)
    seen = _spy_collect(monkeypatch, runner, real_collect)
    binary = runner.TestBinary(crate=C1, name="t", path=tmp_path / "t")
    monkeypatch.setattr(runner, "plan_binaries", lambda lines: runner.Plan(tests=[binary]))
    given: list[str] = []

    def fake_binary(b, env, log_dir, *, timeout, ignored, threads):
        given.extend(env[name] for name in ("TMPDIR", "TEMP", "TMP"))
        # 子行程清空環境時計數檔落在它的 cwd；cwd 在 TMPDIR 底下的要收得到
        (Path(env["TMPDIR"]) / "default_7_0.profraw").write_bytes(b"data")
        log = log_dir / "t.log"
        log.write_text("", encoding="utf-8")
        return runner.BinaryResult(b.name, 0, 0.0, 1, 0, log, "tests", b.crate)

    monkeypatch.setattr(runner, "run_binary", fake_binary)
    meta = _run_cli_in(tmp_path, platform, *extra)
    assert meta["run_ok"] is True, capsys.readouterr().out
    private = Path(given[0])
    assert set(given) == {str(private)}
    assert private.parent == system_tmp and private != system_tmp
    assert seen["roots"] == [tmp_path / "crates", private]
    assert [p.name for p in seen["stray"]] == ["default_7_0.profraw"]
    assert not private.exists(), "合併讀完後清掉專屬暫存目錄"


def test_k6_run_removes_its_private_temp_dir_when_a_step_raises(tmp_path, monkeypatch, capsys):
    system_tmp = _fake_system_tmp(tmp_path, monkeypatch)
    runner = _sub("runner")
    _fake_toolchain(monkeypatch, runner, selfcheck_ok=True, export_text=GOOD_EXPORT)
    binary = runner.TestBinary(crate=C1, name="t", path=tmp_path / "t")
    monkeypatch.setattr(runner, "plan_binaries", lambda lines: runner.Plan(tests=[binary]))
    made: list[Path] = []

    def boom(b, env, log_dir, *, timeout, ignored, threads):
        made.append(Path(env["TMPDIR"]))
        raise RuntimeError("測試行程啟動失敗")

    monkeypatch.setattr(runner, "run_binary", boom)
    with pytest.raises(RuntimeError):
        _run_cli_in(tmp_path, "windows")
    assert made and made[0].parent == system_tmp
    assert not made[0].exists()


def test_v1_completed_binary_is_durable_before_the_next_binary(tmp_path, monkeypatch):
    """取消下一支程式時，上一支結果與失敗 manifest 已在磁碟，不等整批結束。"""
    _fake_system_tmp(tmp_path, monkeypatch)
    runner = _sub("runner")
    _fake_toolchain(monkeypatch, runner, selfcheck_ok=True, export_text=GOOD_EXPORT)
    bins = [runner.TestBinary(C1, n, tmp_path / n) for n in ("first", "second")]
    monkeypatch.setattr(runner, "plan_binaries", lambda lines: runner.Plan(tests=bins))
    out = tmp_path / "out"

    def execute(b, env, logs, **kw):
        meta = json.loads((out / "meta.json").read_text())
        assert meta["run_ok"] is False
        if b.name == "second":
            assert "first\ttests\t0" in (out / "run.tsv").read_text()
            raise KeyboardInterrupt("模擬取消")
        log = logs / "first.log"
        log.write_text("test result: ok. 1 passed; 0 failed\n")
        return runner.BinaryResult(b.name, 0, 1.0, 1, 0, log, "tests", b.crate)

    monkeypatch.setattr(runner, "run_binary", execute)
    with pytest.raises(KeyboardInterrupt):
        _run_cli_in(tmp_path, "windows")
    assert "first\ttests\t0" in (out / "run.tsv").read_text()
    assert json.loads((out / "meta.json").read_text())["run_ok"] is False


def test_v1_budget_stops_before_next_binary_and_keeps_failure(tmp_path, monkeypatch):
    """預算耗盡停止派發，不能把未執行的程式算成成功。"""
    _fake_system_tmp(tmp_path, monkeypatch)
    runner = _sub("runner")
    _fake_toolchain(monkeypatch, runner, selfcheck_ok=True, export_text=GOOD_EXPORT)
    bins = [runner.TestBinary(C1, n, tmp_path / n) for n in ("first", "second")]
    monkeypatch.setattr(runner, "plan_binaries", lambda lines: runner.Plan(tests=bins))
    now = [0.0]
    monkeypatch.setattr(runner.time, "monotonic", lambda: now[0])
    seen = []

    def execute(b, env, logs, **kw):
        seen.append(b.name)
        assert 0 < kw["timeout"] <= 10
        now[0] = 11.0
        return runner.BinaryResult(b.name, 101, 11.0, 0, 1, logs / "first.log", "tests", b.crate)

    monkeypatch.setattr(runner, "run_binary", execute)
    meta = _run_cli_in(tmp_path, "windows", "--max-seconds", "10")
    assert seen == ["first"]
    assert meta["run_ok"] is False
    assert meta["budget_exhausted"] is True
    assert meta["failed_binaries"] and "rc=101" in meta["failed_binaries"][0]
    assert meta["unrun_binaries"] == [runner.binary_id(bins[1])]


def test_v1_build_budget_retains_incomplete_records(tmp_path, monkeypatch):
    """預算亦涵蓋建置，不能只限制每支測試程式。"""
    _fake_system_tmp(tmp_path, monkeypatch)
    runner = _sub("runner")
    _fake_toolchain(monkeypatch, runner, selfcheck_ok=True, export_text=GOOD_EXPORT)

    def build(*args, **kw):
        assert 0 < kw["timeout"] <= 10
        raise runner.subprocess.TimeoutExpired("cargo", kw["timeout"])

    monkeypatch.setattr(runner, "build_with_timeout", build)
    meta = _run_cli_in(tmp_path, "windows", "--max-seconds", "10")
    assert meta["run_ok"] is False
    assert meta["budget_exhausted"] is True
    assert (tmp_path / "out" / "run.tsv").read_text() == ""
    assert (tmp_path / "out" / "logs").is_dir()


def test_v2_observed_plan_is_complete_balanced_and_order_independent():
    runner = _sub("runner")
    data = runner.WINDOWS_DURATIONS
    bins = [runner.TestBinary(crate, name, Path(name), kind=kind)
            for crate, kind, name in (ident.split("::") for ident in data["binaries"])]
    parts = [runner.select_shard_binaries(bins, index, 4) for index in range(1, 5)]
    ids = [runner.binary_id(b) for part in parts for b in part]
    assert len(ids) == len(set(ids)) == len(bins)
    assert set(ids) == set(data["binaries"])
    for index, part in enumerate(parts, 1):
        assert sum(runner.SHARD_WEIGHTS[(b.crate, b.kind, b.name)] for b in part) + data["build_seconds"] <= 3600
        assert part == runner.select_shard_binaries(list(reversed(bins)), index, 4)
    assert data["binaries"]["sw-core::test::i363_quiet_starvation"]["seconds"] >= 900
    assert data["binaries"]["sw-core::test::v053_convergence"]["seconds"] >= 900


@pytest.mark.parametrize("skip,ok", [([], True), (["sw-b"], True), (["sw-typo"], False)])
def test_run_skips_only_execution_of_named_crates(tmp_path, monkeypatch, capsys, skip, ok):
    """略過的 crate 仍照常建置；名稱打錯要失敗，不得悄悄少跑。"""
    runner = _sub("runner")
    calls = _fake_toolchain(monkeypatch, runner, selfcheck_ok=True, export_text=GOOD_EXPORT)
    # 只看選了誰：記下要執行的測試程式，不真的啟動（本檔標為 memory_only，不得啟動子行程）。
    tests = [runner.TestBinary(c, "t", Path("t"), kind="test") for c in ("sw-a", "sw-b")]
    monkeypatch.setattr(runner, "plan_binaries", lambda lines: runner.Plan(tests=tests, bins=[]))
    ran = []

    def execute(b, env, logs, **kw):
        ran.append(b.crate)
        return runner.BinaryResult(b.name, 0, 0.1, 0, 1, logs / "t.log", "tests", b.crate)

    monkeypatch.setattr(runner, "run_binary", execute)
    _write(tmp_path, f"crates/{C1}/src/lib.rs", "pub fn f() {\n}\n")
    meta = _run_cli_in(tmp_path, "windows", "--shard", "1/1", *[x for c in skip for x in ("--skip-tests-of", c)])
    build = next(c for c in calls if c[:2] == ["cargo", "test"])
    assert "--workspace" in build and "-p" not in build
    if ok:
        assert meta["skipped_test_crates"] == skip
        assert meta["shard"]["all_binaries"] == [f"{c}::test::t" for c in ("sw-a", "sw-b") if c not in skip]
        assert ran == [c for c in ("sw-a", "sw-b") if c not in skip]
    else:
        assert meta["run_ok"] is False and "sw-typo" in str(meta["problems"])


def test_v2_observed_plan_includes_every_integration_test_source():
    """接續分支新增測試程式時，不能只驗證舊清單自身完整。"""
    root = Path(__file__).resolve().parents[1]
    required = {
        f"{crate.name}::test::{source.stem}"
        for crate in (root / "crates").glob("sw-*")
        for source in (crate / "tests").glob("*.rs")
    }
    assert required <= set(_sub("runner").WINDOWS_DURATIONS["binaries"])


def test_v1_workflow_preserves_records_after_cancel_or_prerequisite_failure():
    for name in ("coverage-linux", "coverage-windows"):
        job = _workflow()["jobs"][name]
        steps = job["steps"]
        upload = next(i for i, s in enumerate(steps) if "upload-artifact" in str(s.get("uses", "")))
        fallback = steps[upload - 1]
        assert "always()" in str(fallback["if"])
        assert all(part in fallback["run"] for part in ("run.tsv", "meta.json", '"logs"', '"run_ok": False'))
        assert "--max-seconds 4200" in "\n".join(s.get("run", "") for s in steps)
        assert job["timeout-minutes"] * 60 > 4200 + 600
        assert all(part in steps[upload]["with"]["path"] for part in ("run.tsv", "meta.json", "/logs"))


def test_v1_job_deadline_deducts_25_minute_prerequisites(tmp_path, monkeypatch):
    """共同期限從 job 第一個步驟起算，前置 25 分鐘須扣掉。"""
    _fake_system_tmp(tmp_path, monkeypatch)
    runner = _sub("runner")
    _fake_toolchain(monkeypatch, runner, selfcheck_ok=True, export_text=GOOD_EXPORT)
    monkeypatch.setattr(runner.time, "time", lambda: 1500.0)
    monkeypatch.setattr(runner.time, "monotonic", lambda: 100.0)

    def build(*args, **kw):
        assert kw["timeout"] == 2700
        raise runner.subprocess.TimeoutExpired("cargo", kw["timeout"])

    monkeypatch.setattr(runner, "build_with_timeout", build)
    meta = _run_cli_in(tmp_path, "windows", "--max-seconds", "4200", "--deadline-epoch", "4200")
    assert meta["run_ok"] is False
    assert meta["budget_exhausted"] is True
    assert (tmp_path / "out" / "run.tsv").exists()


def test_v1_windows_deadline_precedes_checkout_and_bounds_prerequisites():
    steps = _workflow()["jobs"]["coverage-windows"]["steps"]
    assert "SW_COVERAGE_DEADLINE_EPOCH" in steps[0]["run"]
    assert "AddSeconds(4200)" in steps[0]["run"]
    assert all(s.get("timeout-minutes", 0) > 0 for s in steps[1:5])
    run = next(s["run"] for s in steps if "coverage_v053 run" in s.get("run", ""))
    assert "--deadline-epoch" in run and "$env:SW_COVERAGE_DEADLINE_EPOCH" in run


def test_v1_expired_job_deadline_keeps_records_without_starting_tools(tmp_path, monkeypatch):
    """前置已用盡預算時，仍保留未完成紀錄且不再啟動工具。"""
    _fake_system_tmp(tmp_path, monkeypatch)
    runner = _sub("runner")
    monkeypatch.setattr(runner.time, "time", lambda: 5000.0)
    monkeypatch.setattr(runner, "llvm_tools", lambda **kw: pytest.fail("已過共同截止時刻"))
    meta = _run_cli_in(tmp_path, "windows", "--deadline-epoch", "4200")
    assert meta["run_ok"] is False
    assert meta["budget_exhausted"] is True
    assert (tmp_path / "out" / "run.tsv").exists()
    assert (tmp_path / "out" / "logs").is_dir()
