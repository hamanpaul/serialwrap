"""0.5.3 覆蓋率目標 95%：目標 K3（PR 模式）的行為測試。

需要真的 `git`（建立暫存 repo、提交、改名、搬移）以驗證 merge-base 比對，因此資源分類為 `process_rpc`、平台為 `posix_only`
（與 `test_rust_coverage_v053_posix.py` 相同）；其餘 95% 目標的邊界測試在 `test_rust_coverage_v053_target95.py`（`memory_only`）。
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
_write, _platform, _run, _thresholds, _exemptions, _entry = t95._write, t95._platform, t95._run, t95._thresholds, t95._exemptions, t95._entry
_sized_tree, _judge, _gate, _both = t95._sized_tree, t95._judge, t95._gate, t95._both


def _git(root: Path, *args: str) -> str:
    env = {"GIT_AUTHOR_NAME": "t", "GIT_AUTHOR_EMAIL": "t@example.invalid", "GIT_COMMITTER_NAME": "t", "GIT_COMMITTER_EMAIL": "t@example.invalid", "HOME": str(root), "PATH": "/usr/bin:/bin"}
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
    inputs = _both(tmp, root, lcov, commit=head) if platforms == "both" else [_platform(tmp / "in-linux", root, "linux", lcov, commit=head)]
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
    return re.findall(r"^  ! 目標 K3 違規 (\S+)$", out, re.M)


def test_k3_comment_only_and_whitespace_only_changes_are_not_flagged(tmp_path, capsys):
    core_rel = f"crates/{C2}/src/lib.rs"
    files = _k3_files()
    files[core_rel] = _fn("keep", "    let a = 1; // 舊註解\n    let b = foo(1, 2);\n    let c = 3;\n")
    _k3_setup(tmp_path, files)
    # 行尾註解改寫、整行註解新增、縮排與空白改變、一行拆成多行（記號序列不變）
    (tmp_path / core_rel).write_text(
        _fn("keep", "    let a = 1; // 新註解\n    // 新增整行註解\n    let b = foo(\n        1,\n        2,\n    );\n        let c   =   3;\n"),
        encoding="utf-8",
    )
    _k3_commit(tmp_path)
    code, out = _k3_judge(tmp_path, tmp_path, _k3_lcov(tmp_path, core_rel, _all_uncovered(tmp_path, core_rel)), capsys)
    assert "改動且在分母內的可執行行 0 行" in out, out
    assert _violations(out) == [], out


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


BLOCK = "    let m1 = alpha(1);\n    let m2 = beta(m1, 2);\n    let m3 = gamma(m2, 3);\n    let m4 = delta(m3, 4);\n"


def test_k3_block_moved_between_functions_is_not_flagged(tmp_path, capsys):
    core_rel = f"crates/{C2}/src/lib.rs"
    files = _k3_files()
    files[core_rel] = _fn("first", BLOCK) + _fn("second", _stmts("s", 3))
    _k3_setup(tmp_path, files)
    (tmp_path / core_rel).write_text(_fn("first", "") + _fn("second", _stmts("s", 3) + BLOCK), encoding="utf-8")
    _k3_commit(tmp_path)
    code, out = _k3_judge(tmp_path, tmp_path, _k3_lcov(tmp_path, core_rel, _all_uncovered(tmp_path, core_rel)), capsys)
    assert _violations(out) == [], out
    assert re.search(r"略過搬移 [1-9]\d* 行", out), out  # 差異對齊不唯一時邊緣的 `}`／函式標頭可能一併算入，故不鎖死行數


def test_k3_edited_line_inside_a_moved_block_is_still_flagged(tmp_path, capsys):
    core_rel = f"crates/{C2}/src/lib.rs"
    files = _k3_files()
    files[core_rel] = _fn("first", BLOCK) + _fn("second", _stmts("s", 3))
    _k3_setup(tmp_path, files)
    edited = BLOCK.replace("gamma(m2, 3)", "gamma(m2, 33)")
    (tmp_path / core_rel).write_text(_fn("first", "") + _fn("second", _stmts("s", 3) + edited), encoding="utf-8")
    _k3_commit(tmp_path)
    code, out = _k3_judge(tmp_path, tmp_path, _k3_lcov(tmp_path, core_rel, _all_uncovered(tmp_path, core_rel)), capsys)
    text = (tmp_path / core_rel).read_text(encoding="utf-8").split("\n")
    ln_m3 = next(i for i, t in enumerate(text, 1) if "gamma(m2, 33)" in t)
    ln_m1 = next(i for i, t in enumerate(text, 1) if "alpha(1)" in t)
    flagged = _violations(out)
    assert f"{core_rel}:{ln_m3}" in flagged, out
    assert f"{core_rel}:{ln_m1}" not in flagged, out


def test_k3_a_single_line_that_merely_equals_a_removed_line_elsewhere_is_still_new(tmp_path, capsys):
    """搬移只認連續兩行以上；單行與別處被移除的行相同不得當作搬移（否則重複的 `Ok(())` 之類會讓新行無聲過關）。"""
    core_rel = f"crates/{C2}/src/lib.rs"
    files = _k3_files()
    files[core_rel] = _fn("first", "    let only = compute(1);\n") + _fn("second", _stmts("s", 3))
    _k3_setup(tmp_path, files)
    (tmp_path / core_rel).write_text(_fn("first", "") + _fn("second", _stmts("s", 3) + "    let only = compute(1);\n"), encoding="utf-8")
    _k3_commit(tmp_path)
    code, out = _k3_judge(tmp_path, tmp_path, _k3_lcov(tmp_path, core_rel, _all_uncovered(tmp_path, core_rel)), capsys)
    assert len(_violations(out)) == 1, out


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


def test_k3_cannot_be_decided_with_a_missing_platform_when_changed_lines_are_uncovered(tmp_path, capsys):
    core_rel = f"crates/{C2}/src/lib.rs"
    _k3_setup(tmp_path, _k3_files())
    core = tmp_path / core_rel
    core.write_text(core.read_text(encoding="utf-8").replace("let k3 = 3 + 1;", "let k3 = 3 + 2;"), encoding="utf-8")
    _k3_commit(tmp_path)
    ln = next(i for i, t in enumerate(core.read_text(encoding="utf-8").split("\n"), 1) if "let k3" in t)
    lcov = _k3_lcov(tmp_path, core_rel, {**_lcov_of(tmp_path, core_rel), ln: 0})
    code, out = _k3_judge(tmp_path / "solo", tmp_path, lcov, capsys, platforms="linux")
    assert code == 3, out
    assert "達標" not in out
    assert "K3" in out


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
    # 留 10 行既有未覆蓋（sw-core < 90%），確保在達標前棘輪階段驗證 K3 獨立攔截
    base_cov = _lcov_of(tmp_path, core_rel)
    uncovered = {ln, *sorted(base_cov)[10:20]}
    lcov = _k3_lcov(tmp_path, core_rel, {k: (0 if k in uncovered else v) for k, v in base_cov.items()})
    th = _thresholds(tmp_path / "t.json", {"union": {C1: 100, C2: 100}})
    code, out = _run(_gate(tmp_path, _both(tmp_path, tmp_path, lcov, commit=head), th, "--base-ref", "base"), capsys)
    assert code == 1, out
    assert "門檻（棘輪）：通過" in out
    assert f"{core_rel}:{ln}" in out


# --------------------------------------------------------------------------------------
# 第 2 輪審查回歸：K3 記號刪除（#3）、raw string（#4）、一對一搬移與複製（#5）、短敘述純搬移（#6）
# --------------------------------------------------------------------------------------
def test_k3_inline_operator_deletion_on_surviving_line_fails_gate(tmp_path, capsys):
    """V053-6639887-3：存續行刪掉運算子（如 `if !ok` → `if ok`）必須命中 K3；整行刪除則不得誤判相鄰行。"""
    core_rel = f"crates/{C2}/src/lib.rs"
    files = _k3_files()
    files[core_rel] = (
        CORE_BASE
        + "pub fn guard(ok: bool) {\n"
        + "    let dead = 1;\n"
        + "    let keep = foo(1, 2);\n"
        + "    if !ok { deny(); }\n"
        + "    let y = keep + 1;\n"
        + "}\n"
    )
    _k3_setup(tmp_path, files)
    core = tmp_path / core_rel
    # 整行刪掉 dead、把 keep 單純重新換行、把 if !ok 刪掉 `!`、把 y = keep + 1 刪掉 `+ 1`
    core.write_text(
        CORE_BASE
        + "pub fn guard(ok: bool) {\n"
        + "    let keep = foo(\n"
        + "        1,\n"
        + "        2\n"
        + "    );\n"
        + "    if ok { deny(); }\n"
        + "    let y = keep;\n"
        + "}\n",
        encoding="utf-8",
    )
    _k3_commit(tmp_path)
    lines = core.read_text(encoding="utf-8").split("\n")
    ln_keep = next(i for i, t in enumerate(lines, 1) if "let keep = foo(" in t)
    ln_if = next(i for i, t in enumerate(lines, 1) if "if ok { deny(); }" in t)
    ln_y = next(i for i, t in enumerate(lines, 1) if "let y = keep;" in t)
    # 設為達標前棘輪（sw-core 留 10 行既有未覆蓋），且 guard 內全部未覆蓋
    base_cov = _lcov_of(tmp_path, core_rel)
    cov = {k: (0 if k in set(sorted(base_cov)[10:20]) | {ln_keep, ln_y} else v) for k, v in base_cov.items()}
    cov[ln_if] = 0
    lcov = _k3_lcov(tmp_path, core_rel, cov)
    head = _git(tmp_path, "rev-parse", "HEAD").strip()
    th = _thresholds(tmp_path / "t.json", {"union": {C1: 100, C2: 100}})
    code, out = _run(_gate(tmp_path, _both(tmp_path, tmp_path, lcov, commit=head), th, "--base-ref", "base"), capsys)
    assert code == 1, out
    flagged = _violations(out)
    assert f"{core_rel}:{ln_if}" in flagged, out
    assert f"{core_rel}:{ln_y}" in flagged, out
    assert f"{core_rel}:{ln_keep}" not in flagged, "整行刪除與相鄰行的單純換行不得誤判為改動"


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
    """V053-6639887-4：一般 raw string、帶 `#` 與跨行 raw string 改內容必須命中新版產品行。"""
    core_rel = f"crates/{C2}/src/lib.rs"
    files = _k3_files()
    files[core_rel] = CORE_BASE + f"pub fn pat() -> &'static str {{\n    let re = {old_lit};\n    re\n}}\n"
    _k3_setup(tmp_path, files)
    core = tmp_path / core_rel
    core.write_text(CORE_BASE + f"pub fn pat() -> &'static str {{\n    let re = {new_lit};\n    re\n}}\n", encoding="utf-8")
    _k3_commit(tmp_path)
    lines = core.read_text(encoding="utf-8").split("\n")
    ln_start = next(i for i, t in enumerate(lines, 1) if "let re =" in t)
    ln_end = next(i for i in range(ln_start, len(lines) + 1) if lines[i - 1].rstrip().endswith(";"))
    # 同時測試 DA 落在起始行與（跨行時）結尾行
    for da_line in sorted({ln_start, ln_end}):
        cov = {**_lcov_of(tmp_path, core_rel), ln_start: 1, da_line: 0}
        if da_line != ln_start:
            cov.pop(ln_start, None)
        lcov = _k3_lcov(tmp_path, core_rel, cov)
        code, out = _k3_judge(tmp_path / f"run-{da_line}", tmp_path, lcov, capsys)
        assert code == 1, out
        assert f"{core_rel}:{da_line}" in _violations(out), out


def test_k3_one_deleted_block_cannot_exempt_two_added_copies(tmp_path, capsys):
    """V053-6639887-5：一份刪除區塊不得替多份新增副本取得搬移豁免；不能唯一辨認時保留為改動。"""
    files = _k3_files()
    old_rel = f"crates/{C2}/src/old_part.rs"
    files[f"crates/{C2}/src/lib.rs"] = "mod old_part;\n" + CORE_BASE
    files[old_rel] = (
        _fn("stay", _stmts("st", 10))
        + "pub fn old_run() {\n    let a = one_step();\n    let b = next_step(a);\n}\n"
    )
    _k3_setup(tmp_path, files)
    # 從 old_part.rs 刪除兩行（檔案保留，不觸發 git -M 改名），在 new_a.rs（有覆蓋）與 new_b.rs（未覆蓋）各加一份副本
    _write(tmp_path, old_rel, _fn("stay", _stmts("st", 10)))
    rel_a = f"crates/{C2}/src/new_a.rs"
    rel_b = f"crates/{C2}/src/new_b.rs"
    body = "pub fn dup_run() {\n    let a = one_step();\n    let b = next_step(a);\n}\n"
    _write(tmp_path, rel_a, body)
    _write(tmp_path, rel_b, body)
    (tmp_path / f"crates/{C2}/src/lib.rs").write_text("mod old_part;\nmod new_a;\nmod new_b;\n" + CORE_BASE, encoding="utf-8")
    _k3_commit(tmp_path)
    lcov = _k3_lcov(
        tmp_path,
        f"crates/{C2}/src/lib.rs",
        **{old_rel: _lcov_of(tmp_path, old_rel), rel_a: _lcov_of(tmp_path, rel_a), rel_b: _all_uncovered(tmp_path, rel_b)},
    )
    code, out = _k3_judge(tmp_path, tmp_path, lcov, capsys)
    assert code == 1, out
    assert _violations(out) == [f"{rel_b}:2", f"{rel_b}:3"], out
    # 兩份都未覆蓋時，兩份都不得取得搬移豁免
    lcov_both_uncov = _k3_lcov(
        tmp_path,
        f"crates/{C2}/src/lib.rs",
        **{old_rel: _lcov_of(tmp_path, old_rel), rel_a: _all_uncovered(tmp_path, rel_a), rel_b: _all_uncovered(tmp_path, rel_b)},
    )
    code2, out2 = _k3_judge(tmp_path / "both_uncov", tmp_path, lcov_both_uncov, capsys)
    assert code2 == 1, out2
    assert _violations(out2) == [f"{rel_a}:2", f"{rel_a}:3", f"{rel_b}:2", f"{rel_b}:3"], out2


def test_k3_short_unique_two_line_move_is_not_flagged(tmp_path, capsys):
    """V053-6639887-6：短且唯一的兩行純搬移（如 `a();`、`b();`）應以一對一定位判為搬移，不受字元長度門檻誤擋。"""
    core_rel = f"crates/{C2}/src/lib.rs"
    files = _k3_files()
    files[core_rel] = (
        "pub fn first() {\n    a();\n    b();\n}\n"
        "pub fn second() {\n    let s0 = 1;\n    let s1 = 2;\n}\n"
    )
    _k3_setup(tmp_path, files)
    (tmp_path / core_rel).write_text(
        "pub fn first() {\n}\n"
        "pub fn second() {\n    let s0 = 1;\n    let s1 = 2;\n    a();\n    b();\n}\n",
        encoding="utf-8",
    )
    _k3_commit(tmp_path)
    lines = (tmp_path / core_rel).read_text(encoding="utf-8").split("\n")
    da = {i: 0 for i, t in enumerate(lines, 1) if any(k in t for k in ("let ", "a();", "b();"))}
    code, out = _k3_judge(tmp_path, tmp_path, _k3_lcov(tmp_path, core_rel, da), capsys)
    assert _violations(out) == [], out
    assert re.search(r"略過搬移 [2-9]\d* 行", out), out


def test_k3_consumed_source_block_cannot_also_exempt_a_second_partial_copy(tmp_path, capsys):
    """V053-6639887-5：來源區塊已被一對一認領後，不得再替第二份部分副本取得搬移豁免。"""
    files = _k3_files()
    old_rel = f"crates/{C2}/src/old_part.rs"
    files[f"crates/{C2}/src/lib.rs"] = "mod old_part;\n" + CORE_BASE
    files[old_rel] = (
        _fn("stay", _stmts("st", 10))
        + "pub fn run() {\n    let x = init();\n    let a = one_step(x);\n    let b = next_step(a);\n}\n"
    )
    _k3_setup(tmp_path, files)
    _write(tmp_path, old_rel, _fn("stay", _stmts("st", 10)))
    rel_a = f"crates/{C2}/src/new_a.rs"
    rel_b = f"crates/{C2}/src/new_b.rs"
    _write(tmp_path, rel_a, "pub fn moved_run() {\n    let x = init();\n    let a = one_step(x);\n    let b = next_step(a);\n}\n")
    _write(tmp_path, rel_b, "pub fn dup() {\n    let a = one_step(x);\n    let b = next_step(a);\n}\n")
    (tmp_path / f"crates/{C2}/src/lib.rs").write_text("mod old_part;\nmod new_a;\nmod new_b;\n" + CORE_BASE, encoding="utf-8")
    _k3_commit(tmp_path)
    lcov = _k3_lcov(
        tmp_path,
        f"crates/{C2}/src/lib.rs",
        **{old_rel: _lcov_of(tmp_path, old_rel), rel_a: _all_uncovered(tmp_path, rel_a), rel_b: _all_uncovered(tmp_path, rel_b)},
    )
    code, out = _k3_judge(tmp_path, tmp_path, lcov, capsys)
    assert code == 1, out
    flagged = _violations(out)
    assert f"{rel_b}:2" in flagged and f"{rel_b}:3" in flagged, out
    assert f"{rel_a}:2" not in flagged and f"{rel_a}:3" not in flagged and f"{rel_a}:4" not in flagged, out


# --------------------------------------------------------------------------------------
# 第 2 輪審查回歸：K3 PR 版本綁定（#2）與缺平台逐行判定（#7）
# --------------------------------------------------------------------------------------
def test_k3_rejects_manifests_measured_at_an_older_commit_even_when_source_hashes_match(tmp_path, capsys):
    """V053-6639887-2：PR 模式兩份 manifest 的 commit 必須等於實際比較的 HEAD；舊 SHA 即使產品檔雜湊吻合也回 3。"""
    core_rel = f"crates/{C2}/src/lib.rs"
    _k3_setup(tmp_path, _k3_files())
    # commit A：改產品行，假設舊測試測到了它
    core = tmp_path / core_rel
    core.write_text(core.read_text(encoding="utf-8").replace("let k3 = 3 + 1;", "let k3 = 3 + 2;"), encoding="utf-8")
    _k3_commit(tmp_path)
    sha_a = _git(tmp_path, "rev-parse", "HEAD").strip()
    # commit B（HEAD）：只改測試檔，產品碼雜湊與 commit A 完全相同，但舊報告不可當作 HEAD 的命中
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
    # 離線判定歷史 commit A 時，以 --head-ref 明確指定受測 SHA 即可放行
    code_hist, out_hist = _run(
        _gate(tmp_path, stale_inputs, locked, "--base-ref", "base", "--head-ref", sha_a),
        capsys,
    )
    assert code_hist == 0, out_hist
    assert "門檻（下限）：通過" in out_hist
    # 即使本 PR 完全沒改到 crates/*/src，拿舊 SHA 的 manifest 當 HEAD 報告仍必回 3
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


def test_k3_missing_platform_catches_windows_only_edit_in_shared_file_with_line_number(tmp_path, capsys):
    """V053-6639887-7（方向一）：共用檔有 Linux DA，改的是 Windows 專屬敘述；缺 Windows 時必列出檔名與行號並回 3。"""
    core_rel = f"crates/{C2}/src/lib.rs"
    files = _k3_files(
        extra_c2=(
            "\n#[cfg(windows)]\n"
            "pub fn only_win() -> u32 {\n"
            "    let win_v = 1;\n"
            "    win_v\n"
            "}\n"
            "pub fn mixed() -> u32 {\n"
            "    let shared_v = 1;\n"
            "    #[cfg(windows)]\n"
            "    { let win_inner = 1; }\n"
            "    shared_v\n"
            "}\n"
        )
    )
    _k3_setup(tmp_path, files)
    core = tmp_path / core_rel
    core.write_text(
        core.read_text(encoding="utf-8").replace("let win_v = 1;", "let win_v = 2;").replace("let win_inner = 1;", "let win_inner = 2;"),
        encoding="utf-8",
    )
    _k3_commit(tmp_path)
    sha_head = _git(tmp_path, "rev-parse", "HEAD").strip()
    lines = core.read_text(encoding="utf-8").split("\n")
    ln_win = next(i for i, t in enumerate(lines, 1) if "let win_v = 2;" in t)
    ln_inner = next(i for i, t in enumerate(lines, 1) if "let win_inner = 2;" in t)
    # Linux lcov 只含 Linux 編譯的敘述（不含兩個 #[cfg(windows)] 行）
    linux_cov = {ln: c for ln, c in _lcov_of(tmp_path, core_rel).items() if ln not in (ln_win, ln_inner)}
    lcov = _k3_lcov(tmp_path, core_rel, linux_cov)
    only_linux = [_platform(tmp_path / "in-linux", tmp_path, "linux", lcov, commit=sha_head)]
    th = _thresholds(tmp_path / "t.json", {"linux": {C1: 100, C2: 100}})
    code, out = _run(_gate(tmp_path, only_linux, th, "--allow-missing", "windows", "--base-ref", "base"), capsys)
    assert code == 3, out
    assert "達標" not in out
    assert f"{core_rel}:{ln_win}" in out, out
    assert f"{core_rel}:{ln_inner}" in out, out


def test_k3_missing_platform_allows_comment_only_edit_in_windows_only_file(tmp_path, capsys):
    """V053-6639887-7（方向二）：Windows 專屬檔只改註解時，不應擋下 Linux 棘輪；改了產品行則列檔名行號並回 3。"""
    core_rel = f"crates/{C2}/src/lib.rs"
    win_rel = f"crates/{C2}/src/win_only.rs"
    files = _k3_files()
    files[core_rel] = "#[cfg(windows)]\npub mod win_only;\n" + CORE_BASE
    files[win_rel] = "pub fn win_step() -> u32 {\n    let w = 1; // 舊註解\n    w\n}\n"
    _k3_setup(tmp_path, files)
    # 只改 Windows 專屬檔的註解
    _write(tmp_path, win_rel, "pub fn win_step() -> u32 {\n    let w = 1; // 新註解\n    w\n}\n")
    _k3_commit(tmp_path)
    sha1 = _git(tmp_path, "rev-parse", "HEAD").strip()
    lcov1 = _k3_lcov(tmp_path, core_rel)  # 注意：不含 win_only.rs（Linux 不編譯它）
    only_linux1 = [_platform(tmp_path / "in-linux-1", tmp_path, "linux", lcov1, commit=sha1)]
    th = _thresholds(tmp_path / "t.json", {"linux": {C1: 100, C2: 100}})
    code1, out1 = _run(_gate(tmp_path, only_linux1, th, "--allow-missing", "windows", "--base-ref", "base"), capsys)
    assert code1 == 0, out1
    assert "門檻（棘輪）：通過" in out1
    # 接著改動 win_only.rs 的產品行 → 無法於缺 Windows 下判定，必列檔名與行號並回 3
    _write(tmp_path, win_rel, "pub fn win_step() -> u32 {\n    let w = 2; // 新註解\n    w\n}\n")
    _k3_commit(tmp_path)
    sha2 = _git(tmp_path, "rev-parse", "HEAD").strip()
    only_linux2 = [_platform(tmp_path / "in-linux-2", tmp_path, "linux", lcov1, commit=sha2)]
    code2, out2 = _run(_gate(tmp_path, only_linux2, th, "--allow-missing", "windows", "--base-ref", "base"), capsys)
    assert code2 == 3, out2
    assert f"{win_rel}:2" in out2, out2





