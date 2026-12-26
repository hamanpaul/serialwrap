"""0.5.3 覆蓋率目標 95%：目標 K3（PR 模式，新規則 N1～N4）的行為測試。

需要真的 `git`（建立暫存 repo、提交、改名、搬移、改排版）以驗證 merge-base 比對，因此資源分類為 `process_rpc`、
平台為 `posix_only`（與 `test_rust_coverage_v053_posix.py` 相同）；其餘 95% 目標的邊界測試在
`test_rust_coverage_v053_target95.py`（`memory_only`）。
"""

from __future__ import annotations

import importlib
import re
import subprocess
from pathlib import Path

import pytest

pytestmark = [pytest.mark.posix_only, pytest.mark.process_rpc]

t95 = importlib.import_module("test_rust_coverage_v053_target95")
base = t95.base
C1, C2 = base.C1, base.C2
_write, _platform, _run, _thresholds, _exemptions, _entry = (
    t95._write,
    t95._platform,
    t95._run,
    t95._thresholds,
    t95._exemptions,
    t95._entry,
)
_sized_tree, _judge, _gate, _both = t95._sized_tree, t95._judge, t95._gate, t95._both


def _git(root: Path, *args: str) -> str:
    env = {
        "GIT_AUTHOR_NAME": "t",
        "GIT_AUTHOR_EMAIL": "t@example.invalid",
        "GIT_COMMITTER_NAME": "t",
        "GIT_COMMITTER_EMAIL": "t@example.invalid",
        "HOME": str(root),
        "PATH": "/usr/bin:/bin",
    }
    return subprocess.run(["git", "-C", str(root), *args], env=env, check=True, capture_output=True, text=True).stdout


def _stmts(prefix: str, n: int) -> str:
    return "".join(f"    let {prefix}{i} = {i} + 1;\n" for i in range(n))


def _fn(name: str, body: str) -> str:
    return f"pub fn {name}() {{\n{body}}}\n"


def _lcov_of(root: Path, rel: str, uncovered: set[int] | frozenset[int] = frozenset()) -> dict[int, int]:
    """含 `let ` 的行是可執行行；uncovered 內的行號計數 0，其餘 1。"""
    lines = (root / rel).read_text(encoding="utf-8").split("\n")
    return {i: (0 if i in uncovered else 1) for i, text in enumerate(lines, 1) if "let " in text}


def _k3_setup(root: Path, files: dict[str, str]) -> None:
    for rel, text in files.items():
        _write(root, rel, text)
    _git(root, "init", "-q", "-b", "main")
    _git(root, "add", "-A")
    _git(root, "commit", "-q", "-m", "base")
    _git(root, "tag", "base")


def _k3_commit(root: Path) -> None:
    _git(root, "add", "-A")
    _git(root, "commit", "-q", "-m", "head")


def _k3_judge(tmp: Path, root: Path, lcov: dict, capsys, *extra: str, platforms: str = "both") -> tuple[int, str]:
    head = _git(root, "rev-parse", "HEAD").strip()
    if platforms == "both":
        inputs = _both(tmp, root, lcov, commit=head)
    else:
        inputs = [_platform(tmp / f"in-{platforms}", root, platforms, lcov, commit=head)]
    return _run(_judge(root, inputs, None, "--base-ref", "base", *extra), capsys)


PAD = _fn("pad", _stmts("pad", 995))  # 墊高分母：整體覆蓋率與 0.25% 豁免上限不受單行影響
CORE_BASE = _fn("keep", _stmts("k", 60))


def _k3_files(extra_c2: str = "") -> dict[str, str]:
    files = {
        f"crates/{C1}/src/lib.rs": PAD,
        f"crates/{C2}/src/lib.rs": CORE_BASE + extra_c2,
        "docs/readme.md": "舊\n",
    }
    for c in base.OTHER_CRATES:
        files[f"crates/{c}/src/lib.rs"] = _fn("ok", "    let o = 1;\n")
    return files


def _all_uncovered(root: Path, rel: str) -> dict[int, int]:
    return {ln: 0 for ln in _lcov_of(root, rel)}


def _k3_lcov(root: Path, core_rel: str | None = None, core: dict[int, int] | None = None, **others: dict[int, int]) -> dict:
    lcov = {f"crates/{C1}/src/lib.rs": _lcov_of(root, f"crates/{C1}/src/lib.rs")}
    for c in base.OTHER_CRATES:
        rel = f"crates/{c}/src/lib.rs"
        lcov[rel] = _lcov_of(root, rel)
    if core_rel is not None:
        lcov[core_rel] = core if core is not None else _lcov_of(root, core_rel)
    for rel, cov in others.items():
        lcov[rel] = cov
    return lcov


def _violations(out: str) -> list[str]:
    return re.findall(r"^  ! 目標 K3 違規 (.+)$", out, re.M)


# --------------------------------------------------------------------------------------
# N1：git diff --find-renames --unified=0 新增側行號 ∩ 兩平台聯集 LLVM DA，照既有結構排除測試碼
# --------------------------------------------------------------------------------------
def test_k3_changed_uncovered_executable_line_without_a_reason_fails_and_names_file_and_line(tmp_path, capsys):
    _k3_setup(tmp_path, _k3_files())
    core_rel = f"crates/{C2}/src/lib.rs"
    core = tmp_path / core_rel
    core.write_text(core.read_text(encoding="utf-8").replace("let k3 = 3 + 1;", "let k3 = 3 + 2;"), encoding="utf-8")
    _k3_commit(tmp_path)
    ln = next(i for i, t in enumerate(core.read_text(encoding="utf-8").split("\n"), 1) if "let k3" in t)
    lcov = _k3_lcov(tmp_path, core_rel, _lcov_of(tmp_path, core_rel, {ln}))
    code, out = _k3_judge(tmp_path, tmp_path, lcov, capsys)
    assert code == 1, out
    assert "達標" not in out
    assert f"crates/{C2}/src/lib.rs:{ln}" in out
    assert "K3" in out


def test_k3_changed_line_that_is_covered_passes(tmp_path, capsys):
    _k3_setup(tmp_path, _k3_files())
    core_rel = f"crates/{C2}/src/lib.rs"
    core = tmp_path / core_rel
    core.write_text(core.read_text(encoding="utf-8").replace("let k3 = 3 + 1;", "let k3 = 3 + 2;"), encoding="utf-8")
    _k3_commit(tmp_path)
    lcov = _k3_lcov(tmp_path, core_rel)
    code, out = _k3_judge(tmp_path, tmp_path, lcov, capsys)
    assert code == 0, out
    assert "判定：達標" in out


def test_k3_changed_uncovered_line_with_a_registered_reason_passes(tmp_path, capsys):
    _k3_setup(tmp_path, _k3_files())
    core_rel = f"crates/{C2}/src/lib.rs"
    core = tmp_path / core_rel
    core.write_text(core.read_text(encoding="utf-8").replace("let k3 = 3 + 1;", "let k3 = 3 + 2;"), encoding="utf-8")
    _k3_commit(tmp_path)
    text = core.read_text(encoding="utf-8").split("\n")
    ln = next(i for i, t in enumerate(text, 1) if "let k3" in t)
    lcov = _k3_lcov(tmp_path, core_rel, _lcov_of(tmp_path, core_rel, {ln}))
    ex = _exemptions(tmp_path / "ex.json", [_entry(core_rel, "keep", text[ln - 1], category="unreachable_defensive", reason="示範：不可達的防禦行")])
    code, out = _k3_judge(tmp_path, tmp_path, lcov, capsys, "--exemptions", str(ex))
    assert code == 0, out
    assert "K3" in out and "未登記理由 0 行" in out


def test_k3_pr_without_any_change_under_crates_src_is_not_affected(tmp_path, capsys):
    _k3_setup(tmp_path, _k3_files())
    (tmp_path / "docs/readme.md").write_text("新\n", encoding="utf-8")
    _k3_commit(tmp_path)
    core_rel = f"crates/{C2}/src/lib.rs"
    lcov = _k3_lcov(tmp_path, core_rel, _lcov_of(tmp_path, core_rel, {2, 3}))  # 既有未覆蓋行不算本 PR 的錯
    code, out = _k3_judge(tmp_path, tmp_path, lcov, capsys)
    assert code == 0, out
    assert "沒有改到 crates/*/src" in out


def test_k3_pure_comment_and_blank_line_changes_are_not_flagged(tmp_path, capsys):
    """N1（只改註解）：純註解行與空行不在 LLVM DA 內，與新增側行號取交集後為 0 行，不構成 K3 違規。"""
    core_rel = f"crates/{C2}/src/lib.rs"
    files = _k3_files()
    files[core_rel] = CORE_BASE + "/// 舊文件註解\npub fn doc_fn() {\n    // 舊註解\n    let a = 1;\n}\n"
    _k3_setup(tmp_path, files)
    (tmp_path / core_rel).write_text(
        CORE_BASE + "/// 新文件註解\npub fn doc_fn() {\n    // 新註解\n\n    // 再加一行純註解\n    let a = 1;\n}\n",
        encoding="utf-8",
    )
    _k3_commit(tmp_path)
    code, out = _k3_judge(tmp_path, tmp_path, _k3_lcov(tmp_path, core_rel, _all_uncovered(tmp_path, core_rel)), capsys)
    assert "改動且在分母內的可執行行 0 行" in out, out
    assert _violations(out) == [], out


def test_k3_structural_exclusions_in_changed_lines_are_still_excluded(tmp_path, capsys):
    """N1：測試模組、假實作、測試掛鉤照既有結構排除，即使在 diff 新增側且 lcov 計數為 0 也不計入 K3。"""
    core_rel = f"crates/{C2}/src/lib.rs"
    fake_rel = f"crates/{C2}/src/fakes.rs"
    files = _k3_files(
        extra_c2=(
            '\n#[cfg(feature = "test-fakes")]\nmod fakes;\n'
            '#[cfg(feature = "test-fakes")]\npub fn hook() {\n    let h = 1;\n}\n'
            "#[cfg(test)]\nmod tests {\n    #[test]\n    fn case() {\n        let t = 1;\n    }\n}\n"
        )
    )
    files[fake_rel] = "pub fn fake_step() {\n    let f = 1;\n}\n"
    _k3_setup(tmp_path, files)
    (tmp_path / core_rel).write_text(
        CORE_BASE
        + '\n#[cfg(feature = "test-fakes")]\nmod fakes;\n'
        + '#[cfg(feature = "test-fakes")]\npub fn hook() {\n    let h = 2;\n}\n'
        + "#[cfg(test)]\nmod tests {\n    #[test]\n    fn case() {\n        let t = 2;\n    }\n}\n",
        encoding="utf-8",
    )
    _write(tmp_path, fake_rel, "pub fn fake_step() {\n    let f = 2;\n}\n")
    _k3_commit(tmp_path)
    lines = (tmp_path / core_rel).read_text(encoding="utf-8").split("\n")
    ln_h = next(i for i, t in enumerate(lines, 1) if "let h = 2;" in t)
    ln_t = next(i for i, t in enumerate(lines, 1) if "let t = 2;" in t)
    cov = _lcov_of(tmp_path, core_rel, {ln_h, ln_t})
    lcov = _k3_lcov(tmp_path, core_rel, cov, **{fake_rel: {2: 0}})
    code, out = _k3_judge(tmp_path, tmp_path, lcov, capsys)
    assert code == 0, out
    assert _violations(out) == [], out
    assert "改動且在分母內的可執行行 0 行" in out, out


def test_k3_a_new_file_with_uncovered_executable_lines_is_flagged_line_by_line(tmp_path, capsys):
    _k3_setup(tmp_path, _k3_files())
    new_rel = f"crates/{C2}/src/extra.rs"
    _write(tmp_path, new_rel, _fn("extra", _stmts("e", 3)))
    lib = tmp_path / f"crates/{C2}/src/lib.rs"
    lib.write_text(lib.read_text(encoding="utf-8") + "mod extra;\n", encoding="utf-8")
    _k3_commit(tmp_path)
    code, out = _k3_judge(tmp_path, tmp_path, _k3_lcov(tmp_path, f"crates/{C2}/src/lib.rs", **{new_rel: _all_uncovered(tmp_path, new_rel)}), capsys)
    assert _violations(out) == [f"{new_rel}:2", f"{new_rel}:3", f"{new_rel}:4"], out
    assert code == 1


def test_k3_unresolvable_base_ref_is_insufficient_not_silently_skipped(tmp_path, capsys):
    _k3_setup(tmp_path, _k3_files())
    head = _git(tmp_path, "rev-parse", "HEAD").strip()
    lcov = _k3_lcov(tmp_path, f"crates/{C2}/src/lib.rs")
    inputs = _both(tmp_path, tmp_path, lcov, commit=head)
    code, out = _run(_judge(tmp_path, inputs, None, "--base-ref", "no-such-ref"), capsys)
    assert code == 3, out
    assert "達標" not in out
    assert "no-such-ref" in out


def test_k3_gate_fails_on_violations_even_when_the_ratchet_passes(tmp_path, capsys):
    core_rel = f"crates/{C2}/src/lib.rs"
    _k3_setup(tmp_path, _k3_files())
    core = tmp_path / core_rel
    core.write_text(core.read_text(encoding="utf-8").replace("let k3 = 3 + 1;", "let k3 = 3 + 2;"), encoding="utf-8")
    _k3_commit(tmp_path)
    head = _git(tmp_path, "rev-parse", "HEAD").strip()
    ln = next(i for i, t in enumerate(core.read_text(encoding="utf-8").split("\n"), 1) if "let k3" in t)
    base_cov = _lcov_of(tmp_path, core_rel)
    uncovered = {ln, *sorted(base_cov)[10:20]}
    lcov = _k3_lcov(tmp_path, core_rel, {k: (0 if k in uncovered else v) for k, v in base_cov.items()})
    th = _thresholds(tmp_path / "t.json", {"union": {C1: 100, C2: 100}})
    code, out = _run(_gate(tmp_path, _both(tmp_path, tmp_path, lcov, commit=head), th, "--base-ref", "base"), capsys)
    assert code == 1, out
    assert "門檻（棘輪）：通過" in out
    assert f"{core_rel}:{ln}" in out


def test_k3_inline_operator_deletion_on_surviving_line_fails_gate(tmp_path, capsys):
    """N1：存續行刪掉運算子（如 `if !ok` → `if ok`）在新增側必命中 K3；整行刪除不誤標相鄰未改動行。"""
    core_rel = f"crates/{C2}/src/lib.rs"
    files = _k3_files()
    files[core_rel] = (
        CORE_BASE
        + "pub fn guard(ok: bool) {\n"
        + "    let dead = 1;\n"
        + "    let stay = 2;\n"
        + "    if !ok { deny(); }\n"
        + "    let y = stay + 1;\n"
        + "}\n"
    )
    _k3_setup(tmp_path, files)
    core = tmp_path / core_rel
    core.write_text(
        CORE_BASE
        + "pub fn guard(ok: bool) {\n"
        + "    let stay = 2;\n"
        + "    if ok { deny(); }\n"
        + "    let y = stay;\n"
        + "}\n",
        encoding="utf-8",
    )
    _k3_commit(tmp_path)
    lines = core.read_text(encoding="utf-8").split("\n")
    ln_stay = next(i for i, t in enumerate(lines, 1) if "let stay = 2;" in t)
    ln_if = next(i for i, t in enumerate(lines, 1) if "if ok { deny(); }" in t)
    ln_y = next(i for i, t in enumerate(lines, 1) if "let y = stay;" in t)
    base_cov = _lcov_of(tmp_path, core_rel)
    cov = {k: (0 if k in set(sorted(base_cov)[10:20]) | {ln_stay, ln_y} else v) for k, v in base_cov.items()}
    cov[ln_if] = 0
    lcov = _k3_lcov(tmp_path, core_rel, cov)
    head = _git(tmp_path, "rev-parse", "HEAD").strip()
    th = _thresholds(tmp_path / "t.json", {"union": {C1: 100, C2: 100}})
    code, out = _run(_gate(tmp_path, _both(tmp_path, tmp_path, lcov, commit=head), th, "--base-ref", "base"), capsys)
    assert code == 1, out
    flagged = _violations(out)
    assert f"{core_rel}:{ln_if}" in flagged, out
    assert f"{core_rel}:{ln_y}" in flagged, out
    assert f"{core_rel}:{ln_stay}" not in flagged, "整行刪除不得誤標相鄰未改動行"


@pytest.mark.parametrize(
    ("old_lit", "new_lit"),
    [
        ('r"^yes$"', 'r"^no$"'),
        ('r#"a"yes"b"#', 'r#"a"no"b"#'),
        ('r#"\n        ^yes$\n    "#', 'r#"\n        ^no$\n    "#'),
    ],
    ids=["plain_raw", "hash_raw", "multiline_raw"],
)
def test_k3_raw_string_content_changes_are_flagged(tmp_path, capsys, old_lit, new_lit):
    """N1：raw string 改內容時，diff 新增側的可執行行必命中 K3。"""
    core_rel = f"crates/{C2}/src/lib.rs"
    files = _k3_files()
    files[core_rel] = CORE_BASE + f"pub fn pat() -> &'static str {{\n    let re = {old_lit};\n    re\n}}\n"
    _k3_setup(tmp_path, files)
    core = tmp_path / core_rel
    core.write_text(CORE_BASE + f"pub fn pat() -> &'static str {{\n    let re = {new_lit};\n    re\n}}\n", encoding="utf-8")
    _k3_commit(tmp_path)
    lines = core.read_text(encoding="utf-8").split("\n")
    ln_changed = next(i for i, t in enumerate(lines, 1) if "no" in t)
    cov = {**_lcov_of(tmp_path, core_rel), ln_changed: 0}
    lcov = _k3_lcov(tmp_path, core_rel, cov)
    code, out = _k3_judge(tmp_path, tmp_path, lcov, capsys)
    assert code == 1, out
    assert f"{core_rel}:{ln_changed}" in _violations(out), out


# --------------------------------------------------------------------------------------
# N2：取消搬移豁免與 token 比對——搬移、改排版都是新增行；測不到的用既有豁免格式逐行登記理由
# --------------------------------------------------------------------------------------
BLOCK = "    let m1 = alpha(1);\n    let m2 = beta(m1, 2);\n    let m3 = gamma(m2, 3);\n"


def test_k3_moved_block_between_functions_is_flagged_and_can_be_exempted_with_reason(tmp_path, capsys):
    """N2（搬移）：原樣搬移的未覆蓋行視為新增行、K3 必擋；逐行登記理由（如「原樣搬移，原處即未測」）後放行。"""
    core_rel = f"crates/{C2}/src/lib.rs"
    files = _k3_files()
    files[core_rel] = CORE_BASE + _fn("first", BLOCK) + _fn("second", _stmts("s", 2))
    _k3_setup(tmp_path, files)
    (tmp_path / core_rel).write_text(CORE_BASE + _fn("first", "") + _fn("second", _stmts("s", 2) + BLOCK), encoding="utf-8")
    _k3_commit(tmp_path)
    lines = (tmp_path / core_rel).read_text(encoding="utf-8").split("\n")
    moved_lns = [i for i, t in enumerate(lines, 1) if any(k in t for k in ("alpha(1)", "beta(m1", "gamma(m2"))]
    assert len(moved_lns) == 3
    # 搬移的 3 行未覆蓋，其餘覆蓋
    lcov = _k3_lcov(tmp_path, core_rel, _lcov_of(tmp_path, core_rel, set(moved_lns)))
    code, out = _k3_judge(tmp_path / "no-ex", tmp_path, lcov, capsys)
    assert code == 1, out
    assert "略過搬移" not in out
    assert _violations(out) == [f"{core_rel}:{ln}" for ln in moved_lns], out
    # 逐行以既有豁免格式登記理由 → K3 通過
    entries = [
        _entry(core_rel, "second", lines[ln - 1], category="unreachable_defensive", reason="原樣搬移，原處即未測")
        for ln in moved_lns
    ]
    ex = _exemptions(tmp_path / "ex.json", entries)
    # 3 行豁免須在 0.25% 上限內：墊高 sw-proto 分母到 1200+（現有 995 + core 65 = 1060 → 上限 2），只登記 2 行不夠；改搬 2 行測試放行
    files2 = _k3_files()
    two_lines = "    let m1 = alpha(1);\n    let m2 = beta(m1, 2);\n"
    root2 = tmp_path / "with-ex"
    files2[core_rel] = CORE_BASE + _fn("first", two_lines) + _fn("second", _stmts("s", 2))
    _k3_setup(root2, files2)
    (root2 / core_rel).write_text(CORE_BASE + _fn("first", "") + _fn("second", _stmts("s", 2) + two_lines), encoding="utf-8")
    _k3_commit(root2)
    lines2 = (root2 / core_rel).read_text(encoding="utf-8").split("\n")
    m2_lns = [i for i, t in enumerate(lines2, 1) if any(k in t for k in ("alpha(1)", "beta(m1"))]
    lcov2 = _k3_lcov(root2, core_rel, _lcov_of(root2, core_rel, set(m2_lns)))
    ex2 = _exemptions(
        tmp_path / "ex2.json",
        [_entry(core_rel, "second", lines2[ln - 1], category="unreachable_defensive", reason="原樣搬移，原處即未測") for ln in m2_lns],
    )
    code2, out2 = _k3_judge(tmp_path / "run-ex2", root2, lcov2, capsys, "--exemptions", str(ex2))
    assert code2 == 0, out2
    assert _violations(out2) == [], out2
    assert "未登記理由 0 行" in out2


def test_k3_reformatting_and_inline_comment_on_uncovered_executable_lines_are_flagged(tmp_path, capsys):
    """N2（改排版）：拆行、縮排改變與可執行行上的行尾註解改寫都是新增側行，未覆蓋時 K3 必擋（無 token 比對豁免）。"""
    core_rel = f"crates/{C2}/src/lib.rs"
    files = _k3_files()
    files[core_rel] = CORE_BASE + "pub fn fmt_fn() {\n    let a = 1; // 舊註解\n    let b = foo(1, 2);\n    let c = 3;\n}\n"
    _k3_setup(tmp_path, files)
    (tmp_path / core_rel).write_text(
        CORE_BASE
        + "pub fn fmt_fn() {\n"
        + "    let a = 1; // 新註解\n"
        + "    let b = foo(\n        1,\n        2,\n    );\n"
        + "        let c   =   3;\n"
        + "}\n",
        encoding="utf-8",
    )
    _k3_commit(tmp_path)
    lines = (tmp_path / core_rel).read_text(encoding="utf-8").split("\n")
    ln_a = next(i for i, t in enumerate(lines, 1) if "let a = 1;" in t)
    ln_b = next(i for i, t in enumerate(lines, 1) if "let b = foo(" in t)
    ln_c = next(i for i, t in enumerate(lines, 1) if "let c" in t)
    lcov = _k3_lcov(tmp_path, core_rel, _lcov_of(tmp_path, core_rel, {ln_a, ln_b, ln_c}))
    code, out = _k3_judge(tmp_path, tmp_path, lcov, capsys)
    assert code == 1, out
    assert _violations(out) == [f"{core_rel}:{ln_a}", f"{core_rel}:{ln_b}", f"{core_rel}:{ln_c}"], out


def test_changed_py_has_no_token_comparison_or_move_matching():
    """N2：確認 `changed.py` 已刪除 token 比對與搬移配對，不殘留舊推論。"""
    changed_mod = base._sub("changed")
    assert not hasattr(changed_mod, "_line_tokens")
    assert not hasattr(changed_mod, "_changed_in_file")
    assert not hasattr(changed_mod, "_match_moves")
    assert not hasattr(changed_mod, "MIN_MOVE_RUN")
    assert not hasattr(changed_mod.ChangeSet(), "moved")


# --------------------------------------------------------------------------------------
# N3：兩平台資料不齊全時，差異碰到 crates/*/src 一律「無法判定」回 3 並列出缺哪個平台；
#     沒碰到就略過 K3；刪除 absent_lines 一類逐行平台推論
# --------------------------------------------------------------------------------------
@pytest.mark.parametrize("missing_plat", ["windows", "linux"])
def test_k3_missing_platform_touching_crates_src_is_always_undecidable_and_names_missing_platform(
    tmp_path, capsys, missing_plat
):
    """N3（缺平台＋碰到 crates/*/src）：不論改的是註解、已覆蓋行或平台限定行，一律回 3 並列出缺少的平台。"""
    core_rel = f"crates/{C2}/src/lib.rs"
    win_rel = f"crates/{C2}/src/win_only.rs"
    files = _k3_files()
    files[core_rel] = "#[cfg(windows)]\npub mod win_only;\n" + CORE_BASE
    files[win_rel] = "pub fn win_step() -> u32 {\n    let w = 1; // 舊註解\n    w\n}\n"
    _k3_setup(tmp_path, files)
    # 即使只改 Windows 專屬檔的註解，差異仍碰到 crates/*/src → 缺任一平台都回 3
    _write(tmp_path, win_rel, "pub fn win_step() -> u32 {\n    let w = 1; // 新註解\n    w\n}\n")
    _k3_commit(tmp_path)
    sha = _git(tmp_path, "rev-parse", "HEAD").strip()
    present_plat = "linux" if missing_plat == "windows" else "windows"
    label = "Windows" if missing_plat == "windows" else "Linux"
    lcov = _k3_lcov(tmp_path, core_rel)
    if present_plat == "windows":
        lcov[win_rel] = {2: 1}
    solo = [_platform(tmp_path / f"in-{present_plat}", tmp_path, present_plat, lcov, commit=sha)]
    th = _thresholds(tmp_path / "t.json", {present_plat: {C1: 100, C2: 100}})
    code, out = _run(_gate(tmp_path, solo, th, "--allow-missing", missing_plat, "--base-ref", "base"), capsys)
    assert code == 3, out
    assert "達標" not in out
    assert "無法判定" in out
    assert label in out, out


def test_k3_missing_platform_not_touching_crates_src_skips_k3_and_runs_ratchet(tmp_path, capsys):
    """N3（缺平台＋未碰到 crates/*/src）：差異沒碰到 crates/*/src 時略過 K3，暫時門檻仍可依現有平台棘輪判定。"""
    core_rel = f"crates/{C2}/src/lib.rs"
    _k3_setup(tmp_path, _k3_files())
    (tmp_path / "docs/readme.md").write_text("僅改文件\n", encoding="utf-8")
    _k3_commit(tmp_path)
    sha = _git(tmp_path, "rev-parse", "HEAD").strip()
    lcov = _k3_lcov(tmp_path, core_rel)
    only_linux = [_platform(tmp_path / "in-linux", tmp_path, "linux", lcov, commit=sha)]
    th = _thresholds(tmp_path / "t.json", {"linux": {C1: 100, C2: 100}})
    code, out = _run(_gate(tmp_path, only_linux, th, "--allow-missing", "windows", "--base-ref", "base"), capsys)
    assert code == 0, out
    assert "門檻（棘輪）：通過" in out
    assert "沒有改到 crates/*/src" in out


def test_rustsrc_has_no_per_line_platform_absent_inference():
    """N3：刪除 `absent_lines` 一類逐行平台推論。"""
    rustsrc = base._sub("rustsrc")
    fs = rustsrc.scan_text("crates/sw-core/src/lib.rs", "#[cfg(windows)]\npub fn w() {}\n")
    assert not hasattr(fs, "absent_lines")
    assert not hasattr(rustsrc.TreeScan, "line_compiled_on")
    assert not hasattr(rustsrc.TreeScan, "function_range_at")
    assert not hasattr(rustsrc.TreeScan, "not_fakes_contains")


# --------------------------------------------------------------------------------------
# N4：純改名而內容沒變不算新增行（由 git 的改名偵測決定）；改名又改內容只算修改的行
# --------------------------------------------------------------------------------------
def test_k3_pure_rename_is_not_flagged_even_when_the_whole_file_is_uncovered(tmp_path, capsys):
    files = _k3_files()
    files[f"crates/{C2}/src/lib.rs"] = "mod part;\n" + CORE_BASE
    files[f"crates/{C2}/src/part.rs"] = _fn("part", _stmts("p", 12))
    _k3_setup(tmp_path, files)
    _git(tmp_path, "mv", f"crates/{C2}/src/part.rs", f"crates/{C2}/src/part2.rs")
    lib = tmp_path / f"crates/{C2}/src/lib.rs"
    lib.write_text(lib.read_text(encoding="utf-8").replace("mod part;", "mod part2;"), encoding="utf-8")
    _k3_commit(tmp_path)
    p2 = f"crates/{C2}/src/part2.rs"
    lcov = _k3_lcov(tmp_path, f"crates/{C2}/src/lib.rs", **{p2: _all_uncovered(tmp_path, p2)})
    code, out = _k3_judge(tmp_path, tmp_path, lcov, capsys)
    assert "改動且在分母內的可執行行 0 行" in out, out
    assert _violations(out) == [], out


def test_k3_rename_with_one_edited_line_flags_only_that_line(tmp_path, capsys):
    files = _k3_files()
    files[f"crates/{C2}/src/lib.rs"] = "mod part;\n" + CORE_BASE
    files[f"crates/{C2}/src/part.rs"] = _fn("part", _stmts("p", 12))
    _k3_setup(tmp_path, files)
    _git(tmp_path, "mv", f"crates/{C2}/src/part.rs", f"crates/{C2}/src/part3.rs")
    lib = tmp_path / f"crates/{C2}/src/lib.rs"
    lib.write_text(lib.read_text(encoding="utf-8").replace("mod part;", "mod part3;"), encoding="utf-8")
    p3 = tmp_path / f"crates/{C2}/src/part3.rs"
    p3.write_text(p3.read_text(encoding="utf-8").replace("let p5 = 5 + 1;", "let p5 = 5 + 9;"), encoding="utf-8")
    _k3_commit(tmp_path)
    rel3 = f"crates/{C2}/src/part3.rs"
    ln = next(i for i, t in enumerate(p3.read_text(encoding="utf-8").split("\n"), 1) if "let p5" in t)
    code, out = _k3_judge(tmp_path, tmp_path, _k3_lcov(tmp_path, f"crates/{C2}/src/lib.rs", **{rel3: _all_uncovered(tmp_path, rel3)}), capsys)
    assert _violations(out) == [f"{rel3}:{ln}"], out
    assert code == 1


# --------------------------------------------------------------------------------------
# PR 模式受測 commit 綁定（V053-6639887-2）
# --------------------------------------------------------------------------------------
def test_k3_rejects_manifests_measured_at_an_older_commit_even_when_source_hashes_match(tmp_path, capsys):
    """V053-6639887-2：PR 模式兩份 manifest 的 commit 必須等於實際比較的 HEAD；舊 SHA 即使產品檔雜湊吻合也回 3。"""
    core_rel = f"crates/{C2}/src/lib.rs"
    _k3_setup(tmp_path, _k3_files())
    core = tmp_path / core_rel
    core.write_text(core.read_text(encoding="utf-8").replace("let k3 = 3 + 1;", "let k3 = 3 + 2;"), encoding="utf-8")
    _k3_commit(tmp_path)
    sha_a = _git(tmp_path, "rev-parse", "HEAD").strip()
    _write(tmp_path, f"crates/{C2}/tests/it.rs", "// 刪掉覆蓋該路徑的測試\n")
    _k3_commit(tmp_path)
    sha_head = _git(tmp_path, "rev-parse", "HEAD").strip()
    assert sha_a != sha_head
    lcov = _k3_lcov(tmp_path, core_rel)
    stale_inputs = _both(tmp_path / "stale", tmp_path, lcov, commit=sha_a)
    locked = t95._flagged(tmp_path / "locked.json", {"union": {C1: 0, C2: 0}}, reached=True)
    code, out = _run(_gate(tmp_path, stale_inputs, locked, "--base-ref", "base"), capsys)
    assert code == 3, out
    assert "達標" not in out
    assert "判定：證據不足" in out
    assert sha_a[:12] in out and sha_head[:12] in out, out
    code_hist, out_hist = _run(
        _gate(tmp_path, stale_inputs, locked, "--base-ref", "base", "--head-ref", sha_a),
        capsys,
    )
    assert code_hist == 0, out_hist
    assert "門檻（下限）：通過" in out_hist
    doc_root = tmp_path / "doc_only"
    _k3_setup(doc_root, _k3_files())
    sha_base = _git(doc_root, "rev-parse", "HEAD").strip()
    (doc_root / "docs/readme.md").write_text("新文件\n", encoding="utf-8")
    _k3_commit(doc_root)
    doc_lcov = _k3_lcov(doc_root, core_rel)
    doc_stale = _both(tmp_path / "doc_stale", doc_root, doc_lcov, commit=sha_base)
    code_doc, out_doc = _run(_judge(doc_root, doc_stale, None, "--base-ref", "base"), capsys)
    assert code_doc == 3, out_doc
    assert "達標" not in out_doc


# --------------------------------------------------------------------------------------
# 審查反例回歸（由 N1～N3 消除）：75265e4-1、-2、-3、-6 與 6639887-7
# --------------------------------------------------------------------------------------
def test_counterexample_75265e4_1_reformat_source_and_copy_to_dest_is_flagged(tmp_path, capsys):
    """V053-75265e4-1：來源兩行 `a();`／`b();` 合為一行並加 `extra();`，目的另增未覆蓋 `a();`／`b();`；新規則必列目的兩行並回 1。"""
    core_rel = f"crates/{C2}/src/lib.rs"
    files = _k3_files(
        extra_c2=(
            "\npub fn src_fn() {\n    a();\n    b();\n}\n"
            "pub fn dst_fn() {\n    let d0 = 1;\n}\n"
        )
    )
    _k3_setup(tmp_path, files)
    (tmp_path / core_rel).write_text(
        CORE_BASE
        + "\npub fn src_fn() {\n    a(); b();\n    extra();\n}\n"
        + "pub fn dst_fn() {\n    let d0 = 1;\n    a();\n    b();\n}\n",
        encoding="utf-8",
    )
    _k3_commit(tmp_path)
    lines = (tmp_path / core_rel).read_text(encoding="utf-8").split("\n")
    ln_src_ab = next(i for i, t in enumerate(lines, 1) if "a(); b();" in t)
    ln_src_ex = next(i for i, t in enumerate(lines, 1) if "extra();" in t)
    ln_dst_a = next(i for i, t in enumerate(lines, 1) if t.strip() == "a();")
    ln_dst_b = next(i for i, t in enumerate(lines, 1) if t.strip() == "b();")
    cov = {**_lcov_of(tmp_path, core_rel), ln_src_ab: 1, ln_src_ex: 1, ln_dst_a: 0, ln_dst_b: 0}
    lcov = _k3_lcov(tmp_path, core_rel, cov)
    head = _git(tmp_path, "rev-parse", "HEAD").strip()
    th = _thresholds(tmp_path / "t.json", {"union": {C1: 100, C2: 100}})
    code, out = _run(_gate(tmp_path, _both(tmp_path, tmp_path, lcov, commit=head), th, "--base-ref", "base"), capsys)
    assert code == 1, out
    assert "達標" not in out
    assert _violations(out) == [f"{core_rel}:{ln_dst_a}", f"{core_rel}:{ln_dst_b}"], out


def test_counterexample_75265e4_2_deleted_from_test_and_added_to_product_is_flagged(tmp_path, capsys):
    """V053-75265e4-2：從 `#[test] fn case()` 刪除 `a();`／`b();` 並在產品函式新增未覆蓋副本；新規則必列產品兩行並回 1。"""
    core_rel = f"crates/{C2}/src/lib.rs"
    files = _k3_files(
        extra_c2=(
            "\npub fn prod_fn() {\n    let p0 = 1;\n}\n"
            "#[test]\nfn case() {\n    let keep_test = 1;\n    a();\n    b();\n}\n"
        )
    )
    _k3_setup(tmp_path, files)
    (tmp_path / core_rel).write_text(
        CORE_BASE
        + "\npub fn prod_fn() {\n    let p0 = 1;\n    a();\n    b();\n}\n"
        + "#[test]\nfn case() {\n    let keep_test = 1;\n}\n",
        encoding="utf-8",
    )
    _k3_commit(tmp_path)
    lines = (tmp_path / core_rel).read_text(encoding="utf-8").split("\n")
    ln_a = next(i for i, t in enumerate(lines, 1) if t.strip() == "a();")
    ln_b = next(i for i, t in enumerate(lines, 1) if t.strip() == "b();")
    cov = {**_lcov_of(tmp_path, core_rel), ln_a: 0, ln_b: 0}
    lcov = _k3_lcov(tmp_path, core_rel, cov)
    head = _git(tmp_path, "rev-parse", "HEAD").strip()
    th = _thresholds(tmp_path / "t.json", {"union": {C1: 100, C2: 100}})
    code, out = _run(_gate(tmp_path, _both(tmp_path, tmp_path, lcov, commit=head), th, "--base-ref", "base"), capsys)
    assert code == 1, out
    assert "達標" not in out
    assert _violations(out) == [f"{core_rel}:{ln_a}", f"{core_rel}:{ln_b}"], out


def test_counterexample_75265e4_3_same_line_dual_cfg_with_missing_platform_is_undecidable(tmp_path, capsys):
    """V053-75265e4-3：同一實體行有 `#[cfg(unix)] {} #[cfg(windows)] win_step(2);`，缺 Windows 時依 N3 必回 3 並列出 Windows。"""
    core_rel = f"crates/{C2}/src/lib.rs"
    files = _k3_files(
        extra_c2="\npub fn dual() {\n    let common = 1;\n    #[cfg(unix)] {} #[cfg(windows)] win_step(1);\n}\n"
    )
    _k3_setup(tmp_path, files)
    core = tmp_path / core_rel
    core.write_text(core.read_text(encoding="utf-8").replace("win_step(1)", "win_step(2)"), encoding="utf-8")
    _k3_commit(tmp_path)
    sha = _git(tmp_path, "rev-parse", "HEAD").strip()
    # Linux 的空區塊沒有該行 DA，只含 let 行
    lcov = _k3_lcov(tmp_path, core_rel)
    only_linux = [_platform(tmp_path / "in-linux", tmp_path, "linux", lcov, commit=sha)]
    th = _thresholds(tmp_path / "t.json", {"linux": {C1: 100, C2: 100}})
    code, out = _run(_gate(tmp_path, only_linux, th, "--allow-missing", "windows", "--base-ref", "base"), capsys)
    assert code == 3, out
    assert "達標" not in out
    assert "無法判定" in out and "Windows" in out, out


def test_counterexample_75265e4_6_unique_two_line_call_move_is_flagged_without_exemption(tmp_path, capsys):
    """V053-75265e4-6：唯一、完整的兩行呼叫 `long_operation(`／`);` 原樣搬移且未覆蓋；依 N2 取消搬移豁免，必回 1 並列出該行。"""
    core_rel = f"crates/{C2}/src/lib.rs"
    files = _k3_files(
        extra_c2=(
            "\npub fn first() {\n    let keep_first = 1;\n    long_operation(\n    );\n}\n"
            "pub fn second() {\n    let s0 = 1;\n}\n"
        )
    )
    _k3_setup(tmp_path, files)
    (tmp_path / core_rel).write_text(
        CORE_BASE
        + "\npub fn first() {\n    let keep_first = 1;\n}\n"
        + "pub fn second() {\n    let s0 = 1;\n    long_operation(\n    );\n}\n",
        encoding="utf-8",
    )
    _k3_commit(tmp_path)
    lines = (tmp_path / core_rel).read_text(encoding="utf-8").split("\n")
    ln_call = next(i for i, t in enumerate(lines, 1) if "long_operation(" in t)
    cov = {**_lcov_of(tmp_path, core_rel), ln_call: 0}
    lcov = _k3_lcov(tmp_path, core_rel, cov)
    code, out = _k3_judge(tmp_path / "no-ex", tmp_path, lcov, capsys)
    assert code == 1, out
    assert _violations(out) == [f"{core_rel}:{ln_call}"], out
    # 逐行登記理由後放行
    ex = _exemptions(
        tmp_path / "ex.json",
        [_entry(core_rel, "second", lines[ln_call - 1], category="unreachable_defensive", reason="原樣搬移，原處即未測")],
    )
    code2, out2 = _k3_judge(tmp_path / "with-ex", tmp_path, lcov, capsys, "--exemptions", str(ex))
    assert code2 == 0, out2
    assert _violations(out2) == [], out2


def test_counterexample_6639887_7_target_env_msvc_edit_with_missing_platform_is_undecidable(tmp_path, capsys):
    """V053-6639887-7：共用函式含 Linux DA 與 `#[cfg(target_env = "msvc")]`，只改 msvc 區塊且缺 Windows；依 N3 必回 3 並列出 Windows。"""
    core_rel = f"crates/{C2}/src/lib.rs"
    files = _k3_files(
        extra_c2=(
            "\npub fn shared() {\n"
            "    let common = 1;\n"
            '    #[cfg(target_env = "msvc")]\n'
            "    { win_step(1); }\n"
            "}\n"
        )
    )
    _k3_setup(tmp_path, files)
    core = tmp_path / core_rel
    core.write_text(core.read_text(encoding="utf-8").replace("win_step(1)", "win_step(2)"), encoding="utf-8")
    _k3_commit(tmp_path)
    sha = _git(tmp_path, "rev-parse", "HEAD").strip()
    lcov = _k3_lcov(tmp_path, core_rel)  # Linux 只含 let common = 1 的 DA
    only_linux = [_platform(tmp_path / "in-linux", tmp_path, "linux", lcov, commit=sha)]
    th = _thresholds(tmp_path / "t.json", {"linux": {C1: 100, C2: 100}})
    code, out = _run(_gate(tmp_path, only_linux, th, "--allow-missing", "windows", "--base-ref", "base"), capsys)
    assert code == 3, out
    assert "達標" not in out
    assert "無法判定" in out and "Windows" in out, out


# --------------------------------------------------------------------------------------
# 第 4 輪審查回歸：空白上下文行吞檔（7486365-1）、引號目的路徑消失（7486365-2）、
# PR 模式下單次讀取 manifest 與受測 commit 一致性（7486365-3）
# --------------------------------------------------------------------------------------
def test_counterexample_7486365_1_blank_inter_hunk_context_never_drops_next_file(tmp_path, capsys, monkeypatch):
    """V053-7486365-1：diff.interHunkContext=6 與 diff.suppressBlankEmpty=true 造成空白上下文行時，
    不得吞掉下一個產品檔使 gate 從 1 變 0；解析器遇到 hunk 內異常行亦須回證據不足。
    """
    core_rel = f"crates/{C2}/src/lib.rs"
    first_rel = f"crates/{C2}/src/a_first.rs"
    second_rel = f"crates/{C2}/src/b_second.rs"
    files = _k3_files()
    files[core_rel] = "pub mod a_first;\npub mod b_second;\n" + CORE_BASE
    files[first_rel] = (
        "pub fn first() {\n"
        "    let x1 = 1;\n"
        "    let gap1 = 10;\n"
        "\n"
        "    let gap2 = 20;\n"
        "    let x2 = 2;\n"
        "}\n"
    )
    files[second_rel] = "pub fn second() {\n    let y0 = 1;\n}\n"
    _k3_setup(tmp_path, files)
    # 同時在 repo config 與環境變數打開 diff.interHunkContext=6、diff.suppressBlankEmpty=true
    _git(tmp_path, "config", "diff.interHunkContext", "6")
    _git(tmp_path, "config", "diff.suppressBlankEmpty", "true")
    monkeypatch.setenv("GIT_CONFIG_PARAMETERS", "'diff.interHunkContext=6' 'diff.suppressBlankEmpty=true'")
    _write(
        tmp_path,
        first_rel,
        (
            "pub fn first() {\n"
            "    let x1 = 100;\n"
            "    let gap1 = 10;\n"
            "\n"
            "    let gap2 = 20;\n"
            "    let x2 = 200;\n"
            "}\n"
        ),
    )
    _write(tmp_path, second_rel, "pub fn second() {\n    let y0 = 1;\n    let y_uncovered = 2;\n}\n")
    _k3_commit(tmp_path)
    head = _git(tmp_path, "rev-parse", "HEAD").strip()
    ln_second = 3
    lcov = _k3_lcov(
        tmp_path,
        core_rel,
        **{
            first_rel: _lcov_of(tmp_path, first_rel),
            second_rel: _lcov_of(tmp_path, second_rel, {ln_second}),
        },
    )
    th = t95._flagged(tmp_path / "t.json", {"union": {C1: 100, C2: 100}}, reached=True)
    code, out = _run(_gate(tmp_path, _both(tmp_path, tmp_path, lcov, commit=head), th, "--base-ref", "base"), capsys)
    assert code == 1, out
    assert "達標" not in out
    assert _violations(out) == [f"{second_rel}:{ln_second}"], out

    # 解析器本身亦須 fail-closed：直接餵入含空白上下文行的 diff（模擬未帶旗標的輸出）必回解析錯誤、不吞檔
    bad_diff = _git(
        tmp_path,
        "-c", "diff.interHunkContext=6",
        "-c", "diff.suppressBlankEmpty=true",
        "diff", "--find-renames", "--unified=0", "--no-ext-diff", "--no-color",
        "--src-prefix=a/", "--dst-prefix=b/", "base", "HEAD", "--", f"crates/{C2}/src",
    )
    assert "\n\n" in bad_diff, "測試前題：git 應在合併 hunk 內輸出空白上下文行"
    changed_mod = base._sub("changed")
    _, parse_errs = changed_mod._parse_added_lines(bad_diff, t95.FIVE_CRATES)
    assert parse_errs, "hunk 未結束卻遇到空白上下文行／異常行時，解析器必須報錯（證據不足），不得繼續吞行"


def test_counterexample_7486365_2_quoted_destination_path_is_decoded_and_flagged(tmp_path, capsys):
    """V053-7486365-2：Git 對含雙引號或 Tab 的路徑做 C-style quoting 時，不得把目的路徑當成範圍外無聲吞掉。"""
    core_rel = f"crates/{C2}/src/lib.rs"
    quoted_rel = f'crates/{C2}/src/bin/q"/main.rs'
    tabbed_rel = f"crates/{C2}/src/bin/a\tb.rs"
    qspace_rel = f'crates/{C2}/src/bin/q" a.rs'
    files = _k3_files()
    files[quoted_rel] = "pub fn main() {\n    let q = 1;\n}\n"
    files[tabbed_rel] = "pub fn main() {\n    let t = 1;\n}\n"
    files[qspace_rel] = "pub fn main() {\n    let s = 1;\n}\n"
    _k3_setup(tmp_path, files)
    _write(tmp_path, quoted_rel, "pub fn main() {\n    let q = 1;\n    let q_new = 2;\n}\n")
    _write(tmp_path, tabbed_rel, "pub fn main() {\n    let t = 1;\n    let t_new = 2;\n}\n")
    _write(tmp_path, qspace_rel, "pub fn main() {\n    let s = 1;\n    let s_new = 2;\n}\n")
    _k3_commit(tmp_path)
    head = _git(tmp_path, "rev-parse", "HEAD").strip()
    lcov = _k3_lcov(
        tmp_path,
        core_rel,
        **{
            quoted_rel: _lcov_of(tmp_path, quoted_rel, {3}),
            tabbed_rel: _lcov_of(tmp_path, tabbed_rel, {3}),
            qspace_rel: _lcov_of(tmp_path, qspace_rel, {3}),
        },
    )
    th = t95._flagged(tmp_path / "t.json", {"union": {C1: 100, C2: 100}}, reached=True)
    code, out = _run(_gate(tmp_path, _both(tmp_path, tmp_path, lcov, commit=head), th, "--base-ref", "base"), capsys)
    assert code == 1, out
    assert "達標" not in out
    flagged = _violations(out)
    assert f"{quoted_rel}:3" in flagged, out
    assert f"{tabbed_rel}:3" in flagged, out
    assert f"{qspace_rel}:3" in flagged, out

    # 直接以審查者原始反例格式（含雙引號與巢狀 crates/sw-core/src）測試解析器：必須解出具體檔名與行號
    changed_mod = base._sub("changed")
    nested_rel = 'crates/sw-pal/src/q"/crates/sw-core/src/lib.rs'
    quoted_diff = (
        'diff --git "a/crates/sw-pal/src/q\\"/crates/sw-core/src/lib.rs" "b/crates/sw-pal/src/q\\"/crates/sw-core/src/lib.rs"\n'
        "index 1111111..2222222 100644\n"
        '--- "a/crates/sw-pal/src/q\\"/crates/sw-core/src/lib.rs"\n'
        '+++ "b/crates/sw-pal/src/q\\"/crates/sw-core/src/lib.rs"\n'
        "@@ -1,0 +2,2 @@\n"
        "+    let x = 1;\n"
        "+    let y = 2;\n"
    )
    parsed, errs = changed_mod._parse_added_lines(quoted_diff, t95.FIVE_CRATES)
    assert errs == [], errs
    assert parsed == {nested_rel: {2, 3}}, parsed

    # 無法解碼或缺少 b/ 前綴的 +++ 標頭必報錯誤（證據不足），不得當作零新增行放行
    broken_diff = (
        'diff --git "a/crates/sw-core/src/x.rs" "b/crates/sw-core/src/x.rs"\n'
        '--- "a/crates/sw-core/src/x.rs"\n'
        '+++ "b/crates/sw-core/src/unclosed\n'
        "@@ -1,0 +2,1 @@\n"
        "+    let x = 1;\n"
    )
    _, broken_errs = changed_mod._parse_added_lines(broken_diff, t95.FIVE_CRATES)
    assert broken_errs, "無法解碼的 +++ 引號路徑必須回報錯誤"

    # 八進位 UTF-8 跳脫路徑（如外部 git core.quotepath=true 產生的 diff）也能正確解碼
    oct_diff = (
        'diff --git "a/crates/sw-core/src/\\344\\270\\255.rs" "b/crates/sw-core/src/\\344\\270\\255.rs"\n'
        '--- "a/crates/sw-core/src/\\344\\270\\255.rs"\n'
        '+++ "b/crates/sw-core/src/\\344\\270\\255.rs"\n'
        "@@ -1,0 +2,1 @@\n"
        "+    let z = 1;\n"
    )
    oct_parsed, oct_errs = changed_mod._parse_added_lines(oct_diff, t95.FIVE_CRATES)
    assert oct_errs == [], oct_errs
    assert oct_parsed == {"crates/sw-core/src/中.rs": {2}}, oct_parsed

    # 含引號的二進位 .rs 檔亦會解碼並回報錯誤（無法取得新增側行號）
    bin_diff = (
        'diff --git "a/crates/sw-core/src/q\\"bin.rs" "b/crates/sw-core/src/q\\"bin.rs"\n'
        'Binary files "a/crates/sw-core/src/q\\"bin.rs" and "b/crates/sw-core/src/q\\"bin.rs" differ\n'
    )
    _, bin_errs = changed_mod._parse_added_lines(bin_diff, t95.FIVE_CRATES)
    assert any('crates/sw-core/src/q"bin.rs' in e and "二進位" in e for e in bin_errs), bin_errs


def test_k3_handles_no_newline_eof_mode_only_and_empty_new_file_cleanly(tmp_path, capsys):
    """邊界防回歸：無結尾換行（`\\ No newline at end of file`）、純權限變更與新建 0-byte 空檔不得造成誤判或解析錯誤。"""
    core_rel = f"crates/{C2}/src/lib.rs"
    nonl_rel = f"crates/{C2}/src/nonl.rs"
    mode_rel = f"crates/{C2}/src/mode_only.rs"
    empty_rel = f"crates/{C2}/src/empty_new.rs"
    files = _k3_files()
    files[core_rel] = "pub mod nonl;\npub mod mode_only;\n" + CORE_BASE
    files[nonl_rel] = "pub fn nonl() {\n    let a = 1; }"  # 刻意在最後一行改動且無結尾換行
    files[mode_rel] = "pub fn mode_only() {\n    let m = 1;\n}\n"
    _k3_setup(tmp_path, files)
    _write(tmp_path, nonl_rel, "pub fn nonl() {\n    let a = 2; }")  # 觸發 hunk 內與 hunk 後兩次 `\ No newline at end of file`
    (tmp_path / mode_rel).chmod(0o755)
    _write(tmp_path, empty_rel, "")
    (tmp_path / core_rel).write_text(
        "pub mod nonl;\npub mod mode_only;\npub mod empty_new;\n" + CORE_BASE,
        encoding="utf-8",
    )
    _k3_commit(tmp_path)
    lcov = _k3_lcov(
        tmp_path,
        core_rel,
        **{
            nonl_rel: _lcov_of(tmp_path, nonl_rel, {2}),  # nonl 第 2 行未覆蓋，應被 K3 準確點出
            mode_rel: _lcov_of(tmp_path, mode_rel, {2}),  # mode_only 未改內容，不應被 K3 誤標
        },
    )
    code, out = _k3_judge(tmp_path, tmp_path, lcov, capsys)
    assert code == 1, out
    assert _violations(out) == [f"{nonl_rel}:2"], out


def test_counterexample_7486365_2_missing_patch_header_for_modified_src_file_returns_3(tmp_path, capsys, monkeypatch):
    """V053-7486365-2：第一階段 raw -z 已看到產品 .rs 有內容變更，但第二階段 patch 缺該檔標頭時，K3 必回 3，不得零新增放行。"""
    core_rel = f"crates/{C2}/src/lib.rs"
    _k3_setup(tmp_path, _k3_files())
    core = tmp_path / core_rel
    core.write_text(core.read_text(encoding="utf-8").replace("let k3 = 3 + 1;", "let k3 = 3 + 2;"), encoding="utf-8")
    _k3_commit(tmp_path)
    head = _git(tmp_path, "rev-parse", "HEAD").strip()
    changed_mod = base._sub("changed")
    orig_git = changed_mod._git

    def drop_unified_diff(root: Path, *args: str):
        if "--unified=0" in args:
            return 0, b"", ""  # 模擬第二階段無聲遺失檔頭與 hunk
        return orig_git(root, *args)

    monkeypatch.setattr(changed_mod, "_git", drop_unified_diff)
    lcov = _k3_lcov(tmp_path, core_rel)
    th = t95._flagged(tmp_path / "t.json", {"union": {C1: 100, C2: 100}}, reached=True)
    code, out = _run(_gate(tmp_path, _both(tmp_path, tmp_path, lcov, commit=head), th, "--base-ref", "base"), capsys)
    assert code == 3, out
    assert "達標" not in out
    assert core_rel in out


def test_counterexample_7486365_3_pr_mode_verdict_and_k5_use_same_manifest_sha(tmp_path, capsys, monkeypatch):
    """V053-7486365-3（PR 模式）：第一次讀回舊 SHA A、第二次讀回受測 HEAD SHA B 時，
    舊版會以第二次讀的 B 通過 PR 檢核卻在 K5 印 A（rc=0）；修正後只讀一次 A，立即與 HEAD B 不符並回 3。
    """
    import json

    core_rel = f"crates/{C2}/src/lib.rs"
    _k3_setup(tmp_path, _k3_files())
    sha_a = _git(tmp_path, "rev-parse", "HEAD").strip()
    core = tmp_path / core_rel
    core.write_text(core.read_text(encoding="utf-8").replace("let k3 = 3 + 1;", "let k3 = 3 + 2;"), encoding="utf-8")
    _k3_commit(tmp_path)
    sha_b = _git(tmp_path, "rev-parse", "HEAD").strip()
    assert sha_a != sha_b
    lcov = _k3_lcov(tmp_path, core_rel)
    in_lin = _platform(tmp_path / "in-lin", tmp_path, "linux", lcov, commit=sha_a)
    in_win = _platform(tmp_path / "in-win", tmp_path, "windows", lcov, commit=sha_a)
    lin_meta, win_meta = in_lin / "meta.json", in_win / "meta.json"
    meta_a = {lin_meta: lin_meta.read_text(encoding="utf-8"), win_meta: win_meta.read_text(encoding="utf-8")}
    meta_b = {p: json.dumps({**json.loads(txt), "commit": sha_b}) for p, txt in meta_a.items()}
    orig_read_text = Path.read_text
    reads = {lin_meta: 0, win_meta: 0}

    def switching_read_text(self: Path, *args, **kwargs) -> str:
        if self in reads:
            reads[self] += 1
            return meta_a[self] if reads[self] == 1 else meta_b[self]
        return orig_read_text(self, *args, **kwargs)

    monkeypatch.setattr(Path, "read_text", switching_read_text)
    rd = tmp_path / "rd"
    code, out = _run(_judge(tmp_path, [in_lin, in_win], None, "--base-ref", "base", "--head-ref", sha_b, "--report-dir", str(rd)), capsys)
    assert code == 3, out
    assert "達標" not in out
    assert reads == {lin_meta: 1, win_meta: 1}, reads
    assert sha_a[:12] in out and sha_b[:12] in out, out
    j_k5 = json.loads((rd / "k5-uncovered.json").read_text(encoding="utf-8"))
    assert j_k5["status"] == "INSUFFICIENT"
    assert j_k5["commits"] == {"linux": sha_a, "windows": sha_a}



