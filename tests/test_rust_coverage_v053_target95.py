"""0.5.3 覆蓋率目標改為 95%（擁有者 2026-12-25，裁決檔「測試覆蓋率目標改為 95%」K1～K6）的邊界測試。

與 `test_rust_coverage_v053.py` 共用假樹／假 lcov 工具，全部以記憶體內假資料驅動，不啟動 cargo、不碰實機。
重點是「任何輸入都不得在未達標時印出達標」：剛好 95%、少一行、單一 crate 89.99%、缺一個平台、四捨五入邊界、
分母為 0、分母缺口、兩平台不同 commit；以及 gate 達標前的棘輪與達標後的 K1／K2 下限、K3 的 PR 模式。
"""

from __future__ import annotations

import importlib
import json
import re
import subprocess
from pathlib import Path

import pytest

pytestmark = [pytest.mark.core_portable, pytest.mark.memory_only]

base = importlib.import_module("test_rust_coverage_v053")
C1, C2 = base.C1, base.C2
_write, _platform, _run, _thresholds, _exemptions, _entry = base._write, base._platform, base._run, base._thresholds, base._exemptions, base._entry


def _sized_tree(root: Path, sizes: dict[str, tuple[int, int]]) -> dict[str, dict[int, int]]:
    """每個 crate 一個檔：`sizes[crate] = (覆蓋行數, 總行數)`；回傳對應的 lcov（前 N 行計數 1，其餘 0）。"""
    out: dict[str, dict[int, int]] = {}
    for crate, (covered, total) in sizes.items():
        body = "".join(f"    let v{i} = {i};\n" for i in range(total))
        rel = f"crates/{crate}/src/lib.rs"
        _write(root, rel, "pub fn big() {\n" + body + "}\n")
        out[rel] = {i + 2: (1 if i < covered else 0) for i in range(total)}
    return out


def _judge(root: Path, inputs: list[Path], crates: tuple[str, ...] = (C1, C2), *extra: str) -> list[str]:
    argv = ["judge", "--root", str(root)]
    for c in crates:
        argv += ["--crate", c]
    for d in inputs:
        argv += ["--input", str(d)]
    return argv + list(extra)


def _both(tmp: Path, root: Path, lcov: dict, **kw) -> list[Path]:
    return base._both_platforms(tmp, root, lcov, **kw)


# --------------------------------------------------------------------------------------
# 步驟 1：judge 判定 95%／90%
# --------------------------------------------------------------------------------------
def test_exactly_95_percent_total_and_90_percent_crate_passes(tmp_path, capsys):
    lcov = _sized_tree(tmp_path, {C1: (90, 100), C2: (860, 900)})  # 合計 950/1000，sw-proto 剛好 90%
    code, out = _run(_judge(tmp_path, _both(tmp_path, tmp_path, lcov)), capsys)
    assert code == 0, out
    assert "判定：達標" in out
    assert "覆蓋 950/1000（95.00%）" in out


def test_one_line_short_of_95_percent_fails_and_says_how_many_lines_are_missing(tmp_path, capsys):
    lcov = _sized_tree(tmp_path, {C1: (90, 100), C2: (859, 900)})  # 合計 949/1000
    code, out = _run(_judge(tmp_path, _both(tmp_path, tmp_path, lcov)), capsys)
    assert code == 1, out
    assert "達標" not in out
    assert "判定：未達 95%／90% 目標" in out
    assert re.search(r"合計：總行數 1000，覆蓋 949，未覆蓋 51，覆蓋率 94\.90%.*距 95% 還差 1 行", out), out


def test_single_crate_at_89_99_percent_fails_even_if_the_total_is_far_above_95(tmp_path, capsys):
    lcov = _sized_tree(tmp_path, {C1: (8999, 10000), C2: (90000, 90000)})  # 合計 98999/100000，但 sw-proto 89.99%
    code, out = _run(_judge(tmp_path, _both(tmp_path, tmp_path, lcov)), capsys)
    assert code == 1, out
    assert "達標" not in out
    assert re.search(rf"crate {C1}：總行數 10000，覆蓋 8999，未覆蓋 1001.*覆蓋率 89\.99%.*距 95% 還差 501 行.*距 90% 還差 1 行", out), out
    assert "89.99%" in out and "90.00%" not in out, "89.99% 不得被四捨五入顯示成 90%"


def test_a_missing_platform_is_never_a_pass_even_with_full_coverage(tmp_path, capsys):
    lcov = _sized_tree(tmp_path, {C1: (100, 100), C2: (900, 900)})
    only_linux = [_platform(tmp_path / "in-linux", tmp_path, "linux", lcov)]
    code, out = _run(_judge(tmp_path, only_linux), capsys)
    assert code == 3, out
    assert "達標" not in out
    assert "判定：證據不足" in out
    only_windows = [_platform(tmp_path / "in-windows", tmp_path, "windows", lcov)]
    code2, out2 = _run(_judge(tmp_path, only_windows), capsys)
    assert code2 == 3, out2
    assert "達標" not in out2


def test_rounding_never_prints_the_target_value_when_the_actual_value_is_below(tmp_path, capsys):
    lcov = _sized_tree(tmp_path, {C2: (37999, 40000)})  # 94.9975%：四捨五入到兩位會變 95.00%
    code, out = _run(_judge(tmp_path, _both(tmp_path, tmp_path, lcov), (C2,)), capsys)
    assert code == 1, out
    assert "達標" not in out
    assert "95.00%" not in out
    assert "94.99%" in out


def test_a_crate_without_any_executable_line_is_insufficient_not_a_pass(tmp_path, capsys):
    lcov = _sized_tree(tmp_path, {C2: (900, 900)})
    _write(tmp_path, f"crates/{C1}/src/lib.rs", "pub fn empty() {}\n")
    code, out = _run(_judge(tmp_path, _both(tmp_path, tmp_path, lcov)), capsys)
    assert code != 0, out
    assert "達標" not in out
    assert C1 in out


def test_two_platforms_measured_at_different_commits_are_insufficient(tmp_path, capsys):
    lcov = _sized_tree(tmp_path, {C1: (100, 100), C2: (900, 900)})
    linux = _platform(tmp_path / "in-linux", tmp_path, "linux", lcov, commit="a" * 40)
    windows = _platform(tmp_path / "in-windows", tmp_path, "windows", lcov, commit="b" * 40)
    code, out = _run(_judge(tmp_path, [linux, windows]), capsys)
    assert code == 3, out
    assert "達標" not in out
    assert "commit 不同" in out


def test_exemptions_do_not_count_toward_the_95_percent_target(tmp_path, capsys):
    """K1 明寫「未扣豁免」：豁免只影響 K3 與 0.25% 上限，不能用來把 94.9% 墊成 95%。"""
    lcov = _sized_tree(tmp_path, {C1: (90, 100), C2: (859, 900)})
    uncovered_line = next(ln for ln, c in sorted(lcov[f"crates/{C2}/src/lib.rs"].items()) if c == 0)
    text = (tmp_path / f"crates/{C2}/src/lib.rs").read_text(encoding="utf-8").split("\n")[uncovered_line - 1]
    ex = _exemptions(tmp_path / "ex.json", [_entry(f"crates/{C2}/src/lib.rs", "big", text, occurrence=1, category="unreachable_defensive", reason="示範")])
    code, out = _run(_judge(tmp_path, _both(tmp_path, tmp_path, lcov), (C1, C2), "--exemptions", str(ex)), capsys)
    assert code == 1, out
    assert "達標" not in out


def test_denominator_gap_counts_as_uncovered_so_it_cannot_hide_a_miss(tmp_path, capsys):
    """cfg(not(feature = "test-fakes")) 產品碼不在 --all-features 的分母內；目標判定以最壞情況（當未覆蓋）計入。"""
    lcov = _sized_tree(tmp_path, {C1: (90, 100), C2: (860, 900)})  # 剛好 950/1000
    lib = tmp_path / f"crates/{C2}/src/lib.rs"
    text = lib.read_text(encoding="utf-8")
    # 加在函式尾端、閉括號之前：只有 `}` 行（非可執行行）被挪動，既有 lcov 的行號不變
    gap = '    #[cfg(not(feature = "test-fakes"))]\n    {\n        let _only_real = 1;\n    }\n'
    lib.write_text(text[: text.rindex("}")] + gap + "}\n", encoding="utf-8")
    code, out = _run(_judge(tmp_path, _both(tmp_path, tmp_path, lcov)), capsys)
    assert code == 1, out
    assert "達標" not in out
    assert "分母缺口" in out


def test_judge_output_lists_every_crate_with_total_uncovered_percent_and_distance_to_both_targets(tmp_path, capsys):
    lcov = _sized_tree(tmp_path, {C1: (80, 100), C2: (900, 900)})
    code, out = _run(_judge(tmp_path, _both(tmp_path, tmp_path, lcov)), capsys)
    assert code == 1, out
    assert re.search(rf"crate {C1}：總行數 100，覆蓋 80，未覆蓋 20.*覆蓋率 80\.00%.*距 95% 還差 15 行.*距 90% 還差 10 行", out), out
    assert re.search(rf"crate {C2}：總行數 900，覆蓋 900，未覆蓋 0.*覆蓋率 100\.00%.*距 95% 還差 0 行.*距 90% 還差 0 行", out), out
    assert "100%" not in out.replace("100.00%", ""), "判定文字不得再出現 100% 目標"


# --------------------------------------------------------------------------------------
# 步驟 2：gate——達標前逐 crate 棘輪不放寬；達標後以 K1、K2 為下限
# --------------------------------------------------------------------------------------
def _gate(root: Path, inputs: list[Path], thresholds: Path, *extra: str, crates: tuple[str, ...] = (C1, C2)) -> list[str]:
    argv = ["gate", "--root", str(root), "--thresholds", str(thresholds)]
    for c in crates:
        argv += ["--crate", c]
    for d in inputs:
        argv += ["--input", str(d)]
    return argv + list(extra)


def _flagged(path: Path, baseline: dict, reached: object = True) -> Path:
    path.write_text(json.dumps({"schema": 1, "baseline": baseline, "target_reached": reached}), encoding="utf-8")
    return path


def test_gate_before_the_target_is_reached_still_ratchets_per_crate(tmp_path, capsys):
    lcov = _sized_tree(tmp_path, {C1: (80, 100), C2: (800, 900)})  # 兩者都低於 90%
    inputs = _both(tmp_path, tmp_path, lcov)
    ok = _thresholds(tmp_path / "ok.json", {"union": {C1: 20, C2: 100}})
    code, out = _run(_gate(tmp_path, inputs, ok), capsys)
    assert code == 0, out
    assert "達標" not in out
    assert "門檻（棘輪）：通過" in out
    tight = _thresholds(tmp_path / "tight.json", {"union": {C1: 19, C2: 100}})
    code2, out2 = _run(_gate(tmp_path, inputs, tight), capsys)
    assert code2 == 1, out2
    assert "門檻（棘輪）：失敗" in out2


def test_gate_after_the_target_is_reached_uses_k1_k2_as_the_floor_instead_of_the_ratchet(tmp_path, capsys):
    lcov = _sized_tree(tmp_path, {C1: (95, 100), C2: (860, 900)})  # 955/1000＝95.5%，sw-proto 95%，sw-core 95.55%
    inputs = _both(tmp_path, tmp_path, lcov)
    # 登記的淨未覆蓋數比實測更小（棘輪會失敗），但目標已達成：改以下限判定，通過
    th = _flagged(tmp_path / "t.json", {"union": {C1: 1, C2: 1}})
    code, out = _run(_gate(tmp_path, inputs, th), capsys)
    assert code == 0, out
    assert "門檻（下限）：通過" in out
    assert "門檻（棘輪）" not in out


@pytest.mark.parametrize(
    "sizes",
    [
        {C1: (90, 100), C2: (859, 900)},  # 合計 949/1000：少一行
        {C1: (8999, 10000), C2: (90000, 90000)},  # 單一 crate 89.99%
    ],
)
def test_gate_after_the_target_is_reached_fails_below_the_floor_even_if_a_ratchet_would_pass(tmp_path, capsys, sizes):
    lcov = _sized_tree(tmp_path, sizes)
    inputs = _both(tmp_path, tmp_path, lcov)
    th = _flagged(tmp_path / "t.json", {"union": {C1: 100000, C2: 100000}})  # 棘輪數字再鬆也不得救
    code, out = _run(_gate(tmp_path, inputs, th), capsys)
    assert code == 1, out
    assert "門檻（下限）：失敗" in out
    assert "達標" not in out


def test_gate_target_reached_flag_cannot_be_withdrawn_relative_to_base(tmp_path, capsys):
    lcov = _sized_tree(tmp_path, {C1: (95, 100), C2: (860, 900)})
    inputs = _both(tmp_path, tmp_path, lcov)
    base_th = _flagged(tmp_path / "base.json", {"union": {C1: 5, C2: 40}})
    cur = _thresholds(tmp_path / "cur.json", {"union": {C1: 5, C2: 40}})  # 拿掉旗標＝退回棘輪，等於放寬
    code, out = _run(_gate(tmp_path, inputs, cur, "--base-thresholds", str(base_th)), capsys)
    assert code == 1, out
    assert "不得撤銷" in out


def test_gate_claiming_the_target_reached_without_meeting_it_fails(tmp_path, capsys):
    lcov = _sized_tree(tmp_path, {C1: (50, 100), C2: (800, 900)})
    th = _flagged(tmp_path / "t.json", {"union": {C1: 50, C2: 100}})
    code, out = _run(_gate(tmp_path, _both(tmp_path, tmp_path, lcov), th), capsys)
    assert code == 1, out
    assert "門檻（下限）：失敗" in out


def test_gate_target_reached_flag_with_a_missing_platform_is_insufficient(tmp_path, capsys):
    lcov = _sized_tree(tmp_path, {C1: (100, 100), C2: (900, 900)})
    only_linux = [_platform(tmp_path / "in-linux", tmp_path, "linux", lcov)]
    th = _flagged(tmp_path / "t.json", {"union": {C1: 0, C2: 0}, "linux": {C1: 0, C2: 0}})
    code, out = _run(_gate(tmp_path, only_linux, th, "--allow-missing", "windows"), capsys)
    assert code == 3, out
    assert "達標" not in out


@pytest.mark.parametrize("bad", ["yes", 1, None, []])
def test_gate_target_reached_flag_must_be_a_boolean(tmp_path, capsys, bad):
    lcov = _sized_tree(tmp_path, {C1: (100, 100), C2: (900, 900)})
    th = _flagged(tmp_path / "t.json", {"union": {C1: 0, C2: 0}}, reached=bad)
    code, out = _run(_gate(tmp_path, _both(tmp_path, tmp_path, lcov), th), capsys)
    assert code == 3, out
    assert "target_reached" in out


# --------------------------------------------------------------------------------------
# 步驟 3：K3——PR 模式：改動的可執行行必須被測到，或逐行登記理由
# --------------------------------------------------------------------------------------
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
    inputs = _both(tmp, root, lcov) if platforms == "both" else [_platform(tmp / "in-linux", root, "linux", lcov)]
    return _run(_judge(root, inputs, (C1, C2), "--base-ref", "base", *extra), capsys)


PAD = _fn("pad", _stmts("pad", 995))  # 墊高分母：整體覆蓋率與 0.25% 豁免上限不受單行影響
CORE_BASE = _fn("keep", _stmts("k", 60))


def _k3_files(extra_c2: str = "") -> dict[str, str]:
    return {
        f"crates/{C1}/src/lib.rs": PAD,
        f"crates/{C2}/src/lib.rs": CORE_BASE + extra_c2,
        "docs/readme.md": "舊\n",
    }


def test_k3_changed_uncovered_executable_line_without_a_reason_fails_and_names_file_and_line(tmp_path, capsys):
    _k3_setup(tmp_path, _k3_files())
    core = tmp_path / f"crates/{C2}/src/lib.rs"
    core.write_text(core.read_text(encoding="utf-8").replace("let k3 = 3 + 1;", "let k3 = 3 + 2;"), encoding="utf-8")
    _k3_commit(tmp_path)
    ln = next(i for i, t in enumerate(core.read_text(encoding="utf-8").split("\n"), 1) if "let k3" in t)
    lcov = {f"crates/{C1}/src/lib.rs": _lcov_of(tmp_path, f"crates/{C1}/src/lib.rs"), f"crates/{C2}/src/lib.rs": _lcov_of(tmp_path, f"crates/{C2}/src/lib.rs", {ln})}
    code, out = _k3_judge(tmp_path, tmp_path, lcov, capsys)
    assert code == 1, out
    assert "達標" not in out
    assert f"crates/{C2}/src/lib.rs:{ln}" in out
    assert "K3" in out


def test_k3_changed_line_that_is_covered_passes(tmp_path, capsys):
    _k3_setup(tmp_path, _k3_files())
    core = tmp_path / f"crates/{C2}/src/lib.rs"
    core.write_text(core.read_text(encoding="utf-8").replace("let k3 = 3 + 1;", "let k3 = 3 + 2;"), encoding="utf-8")
    _k3_commit(tmp_path)
    lcov = {f"crates/{C1}/src/lib.rs": _lcov_of(tmp_path, f"crates/{C1}/src/lib.rs"), f"crates/{C2}/src/lib.rs": _lcov_of(tmp_path, f"crates/{C2}/src/lib.rs")}
    code, out = _k3_judge(tmp_path, tmp_path, lcov, capsys)
    assert code == 0, out
    assert "判定：達標" in out


def test_k3_changed_uncovered_line_with_a_registered_reason_passes(tmp_path, capsys):
    _k3_setup(tmp_path, _k3_files())
    core = tmp_path / f"crates/{C2}/src/lib.rs"
    core.write_text(core.read_text(encoding="utf-8").replace("let k3 = 3 + 1;", "let k3 = 3 + 2;"), encoding="utf-8")
    _k3_commit(tmp_path)
    text = core.read_text(encoding="utf-8").split("\n")
    ln = next(i for i, t in enumerate(text, 1) if "let k3" in t)
    lcov = {f"crates/{C1}/src/lib.rs": _lcov_of(tmp_path, f"crates/{C1}/src/lib.rs"), f"crates/{C2}/src/lib.rs": _lcov_of(tmp_path, f"crates/{C2}/src/lib.rs", {ln})}
    ex = _exemptions(tmp_path / "ex.json", [_entry(f"crates/{C2}/src/lib.rs", "keep", text[ln - 1], category="unreachable_defensive", reason="示範：不可達的防禦行")])
    code, out = _k3_judge(tmp_path, tmp_path, lcov, capsys, "--exemptions", str(ex))
    assert code == 0, out
    assert "K3" in out and "未登記理由 0 行" in out


def test_k3_pr_without_any_change_under_crates_src_is_not_affected(tmp_path, capsys):
    _k3_setup(tmp_path, _k3_files())
    (tmp_path / "docs/readme.md").write_text("新\n", encoding="utf-8")
    _k3_commit(tmp_path)
    core_rel = f"crates/{C2}/src/lib.rs"
    lcov = {f"crates/{C1}/src/lib.rs": _lcov_of(tmp_path, f"crates/{C1}/src/lib.rs"), core_rel: _lcov_of(tmp_path, core_rel, {2, 3})}  # 既有未覆蓋行不算本 PR 的錯
    code, out = _k3_judge(tmp_path, tmp_path, lcov, capsys)
    assert code == 0, out
    assert "沒有改到 crates/*/src" in out


def _all_uncovered(root: Path, rel: str) -> dict[int, int]:
    return {ln: 0 for ln in _lcov_of(root, rel)}


def _k3_lcov(root: Path, core_rel: str | None = None, core: dict[int, int] | None = None, **others: dict[int, int]) -> dict:
    lcov = {f"crates/{C1}/src/lib.rs": _lcov_of(root, f"crates/{C1}/src/lib.rs")}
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
    lcov = _k3_lcov(tmp_path, f"crates/{C2}/src/lib.rs")
    inputs = _both(tmp_path, tmp_path, lcov)
    code, out = _run(_judge(tmp_path, inputs, (C1, C2), "--base-ref", "no-such-ref"), capsys)
    assert code == 3, out
    assert "達標" not in out
    assert "no-such-ref" in out


def test_k3_gate_fails_on_violations_even_when_the_ratchet_passes(tmp_path, capsys):
    core_rel = f"crates/{C2}/src/lib.rs"
    _k3_setup(tmp_path, _k3_files())
    core = tmp_path / core_rel
    core.write_text(core.read_text(encoding="utf-8").replace("let k3 = 3 + 1;", "let k3 = 3 + 2;"), encoding="utf-8")
    _k3_commit(tmp_path)
    ln = next(i for i, t in enumerate(core.read_text(encoding="utf-8").split("\n"), 1) if "let k3" in t)
    lcov = _k3_lcov(tmp_path, core_rel, {**_lcov_of(tmp_path, core_rel), ln: 0})
    th = _thresholds(tmp_path / "t.json", {"union": {C1: 100, C2: 100}})
    code, out = _run(_gate(tmp_path, _both(tmp_path, tmp_path, lcov), th, "--base-ref", "base"), capsys)
    assert code == 1, out
    assert "門檻（棘輪）：通過" in out
    assert f"{core_rel}:{ln}" in out


# --------------------------------------------------------------------------------------
# 步驟 4：K5——未覆蓋清單（逐檔、逐函式、行號），依優先路徑分組，隨 workflow 產物公開
# --------------------------------------------------------------------------------------
def _k5_tree(root: Path) -> dict[str, dict[int, int]]:
    """四條優先路徑各放一個檔，另加一個一般檔；每檔一個函式，部分行未覆蓋。"""
    layout = {
        f"crates/{C2}/src/arbiter.rs": ("submit", {2: 0, 3: 0, 4: 1}),
        f"crates/{C2}/src/login_fsm.rs": ("login", {2: 0, 3: 1}),
        f"crates/{C2}/src/wal/read.rs": ("read_wal", {2: 0, 3: 0, 4: 0}),
        f"crates/{C2}/src/custody.rs": ("release", {2: 0}),
        f"crates/{C2}/src/lib.rs": ("misc", {2: 0, 3: 1}),
    }
    out: dict[str, dict[int, int]] = {}
    for rel, (fn, cov) in layout.items():
        body = "".join(f"    let a{ln} = {ln};\n" for ln in sorted(cov))
        _write(root, rel, f"pub fn {fn}() {{\n{body}}}\n")
        out[rel] = dict(cov)
    # lib.rs 宣告子模組（讓這些檔案都在模組樹內）
    lib = root / f"crates/{C2}/src/lib.rs"
    lib.write_text("pub mod arbiter;\npub mod login_fsm;\npub mod wal;\npub mod custody;\n" + lib.read_text(encoding="utf-8"), encoding="utf-8")
    out[f"crates/{C2}/src/lib.rs"] = {ln + 4: c for ln, c in out[f"crates/{C2}/src/lib.rs"].items()}
    _write(root, f"crates/{C2}/src/wal.rs", "pub mod read;\n")
    return out


def test_k5_list_is_written_per_file_and_function_with_line_numbers_grouped_by_priority(tmp_path, capsys):
    lcov = _k5_tree(tmp_path)
    inputs = _both(tmp_path, tmp_path, lcov)
    rd = tmp_path / "report"
    code, out = _run(_judge(tmp_path, inputs, (C2,), "--report-dir", str(rd)), capsys)
    assert code == 1, out
    data = json.loads((rd / "k5-uncovered.json").read_text(encoding="utf-8"))
    groups = [g["name"] for g in data["groups"]]
    assert groups == ["命令送出", "登入與帳密", "WAL", "交接", "其他"]
    by_name = {g["name"]: g for g in data["groups"]}
    arb = by_name["命令送出"]["files"][0]
    assert arb["file"] == f"crates/{C2}/src/arbiter.rs"
    assert arb["uncovered"] == 2
    assert arb["functions"] == [{"function": "submit", "uncovered": 2, "lines": [2, 3], "ranges": ["2-3"]}]
    assert by_name["WAL"]["files"][0]["file"] == f"crates/{C2}/src/wal/read.rs"
    assert by_name["交接"]["files"][0]["file"] == f"crates/{C2}/src/custody.rs"
    assert by_name["其他"]["files"][0]["file"] == f"crates/{C2}/src/lib.rs"
    assert data["totals"]["uncovered"] == 2 + 1 + 3 + 1 + 1
    md = (rd / "k5-uncovered.md").read_text(encoding="utf-8")
    assert "## 命令送出" in md and "`submit`" in md and "2-3" in md
    assert md.index("## 命令送出") < md.index("## 登入與帳密") < md.index("## WAL") < md.index("## 交接") < md.index("## 其他")


def test_k5_list_excludes_covered_lines(tmp_path, capsys):
    lcov = _k5_tree(tmp_path)
    inputs = _both(tmp_path, tmp_path, lcov)
    rd = tmp_path / "report"
    _run(_judge(tmp_path, inputs, (C2,), "--report-dir", str(rd)), capsys)
    data = json.loads((rd / "k5-uncovered.json").read_text(encoding="utf-8"))
    listed = {(f["file"], ln) for g in data["groups"] for f in g["files"] for fn in f["functions"] for ln in fn["lines"]}
    assert (f"crates/{C2}/src/arbiter.rs", 4) not in listed, "已覆蓋的行不得列入"


def test_k5_workflow_publishes_the_list_as_its_own_artifact():
    text = base.COVERAGE_YML.read_text(encoding="utf-8")
    assert "coverage-k5-list" in text
    assert "k5-uncovered" in text


def test_k3_workflow_passes_the_pull_request_base_to_the_gate_only_for_pull_requests():
    text = base.COVERAGE_YML.read_text(encoding="utf-8")
    assert 'echo "k3=--base-ref origin/$BASE_REF"' in text
    assert "${{ steps.base.outputs.k3 }}" in text
    # 非 PR 事件不帶 --base-ref（沒有 base 可比）
    assert re.search(r'echo "k3=" >> "\$GITHUB_OUTPUT"', text)


def test_no_hundred_percent_judgement_wording_remains_in_tool_docs_or_workflow():
    pkg = base.PKG_DIR
    files = [*sorted(pkg.glob("*.py")), base.COVERAGE_YML, base.ROOT / "docs" / "rust-coverage-v053.md"]
    stale = ("未滿 100%", "100% 判定", "達標（100%）", "未達 100%", "達到 100%", "100% ＝", "判 100%")
    for f in files:
        text = f.read_text(encoding="utf-8")
        for phrase in stale:
            assert phrase not in text, f"{f.name} 仍有舊的 100% 判定文字：{phrase}"
    assert "0.25%" in (base.ROOT / "docs" / "rust-coverage-v053.md").read_text(encoding="utf-8"), "豁免上限 0.25% 不變"
