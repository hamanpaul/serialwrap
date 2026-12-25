"""0.5.3 覆蓋率目標改為 95%（擁有者 2026-12-25，裁決檔「測試覆蓋率目標改為 95%」K1～K6）的邊界測試。

與 `test_rust_coverage_v053.py` 共用假樹／假 lcov 工具，全部以記憶體內假資料驅動，不啟動 cargo、不碰實機。
重點是「任何輸入都不得在未達標時印出達標」：剛好 95%、少一行、單一 crate 89.99%、缺一個平台、四捨五入邊界、
分母為 0、分母缺口、兩平台不同 commit；以及 gate 達標前的棘輪與達標後的 K1／K2 下限、K3 的 PR 模式。
"""

from __future__ import annotations

import importlib
import json
import re
from pathlib import Path

import pytest

pytestmark = [pytest.mark.core_portable, pytest.mark.memory_only]

base = importlib.import_module("test_rust_coverage_v053")
C1, C2 = base.C1, base.C2
OTHER_CRATES = base.OTHER_CRATES
FIVE_CRATES = ("sw-proto", "sw-pal", "sw-cli", "sw-daemon", "sw-core")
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


def _five(c1: tuple[int, int], c2: tuple[int, int], *, filler: tuple[int, int] = (100, 100)) -> dict[str, tuple[int, int]]:
    """組完整五個 K1 crate 的大小配置，供目標邊界測試使用。"""
    return {C1: c1, "sw-pal": filler, "sw-cli": filler, "sw-daemon": filler, C2: c2}


def _judge(root: Path, inputs: list[Path], crates: tuple[str, ...] | None = None, *extra: str) -> list[str]:
    argv = ["judge", "--root", str(root)]
    if crates is not None:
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
    lcov = _sized_tree(tmp_path, _five((90, 100), (560, 600)))  # 合計 950/1000，sw-proto 剛好 90%
    code, out = _run(_judge(tmp_path, _both(tmp_path, tmp_path, lcov)), capsys)
    assert code == 0, out
    assert "判定：達標" in out
    assert "覆蓋 950/1000（95.00%）" in out


def test_one_line_short_of_95_percent_fails_and_says_how_many_lines_are_missing(tmp_path, capsys):
    lcov = _sized_tree(tmp_path, _five((90, 100), (559, 600)))  # 合計 949/1000
    code, out = _run(_judge(tmp_path, _both(tmp_path, tmp_path, lcov)), capsys)
    assert code == 1, out
    assert "達標" not in out
    assert "判定：未達 95%／90% 目標" in out
    assert re.search(r"合計：總行數 1000，覆蓋 949，未覆蓋 51，覆蓋率 94\.90%.*距 95% 還差 1 行", out), out


def test_single_crate_at_89_99_percent_fails_even_if_the_total_is_far_above_95(tmp_path, capsys):
    lcov = _sized_tree(tmp_path, _five((8999, 10000), (89700, 89700)))  # 合計 98999/100000，但 sw-proto 89.99%
    code, out = _run(_judge(tmp_path, _both(tmp_path, tmp_path, lcov)), capsys)
    assert code == 1, out
    assert "達標" not in out
    assert re.search(rf"crate {C1}：總行數 10000，覆蓋 8999，未覆蓋 1001.*覆蓋率 89\.99%.*距 95% 還差 501 行.*距 90% 還差 1 行", out), out
    assert "89.99%" in out and "90.00%" not in out, "89.99% 不得被四捨五入顯示成 90%"


def test_a_missing_platform_is_never_a_pass_even_with_full_coverage(tmp_path, capsys):
    lcov = _sized_tree(tmp_path, _five((100, 100), (600, 600)))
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
    lcov = _sized_tree(tmp_path, _five((100, 100), (37599, 39600)))  # 合計 37999/40000＝94.9975%：四捨五入到兩位會變 95.00%
    code, out = _run(_judge(tmp_path, _both(tmp_path, tmp_path, lcov)), capsys)
    assert code == 1, out
    assert "達標" not in out
    assert "95.00%" not in out
    assert "94.99%" in out


def test_a_crate_without_any_executable_line_is_insufficient_not_a_pass(tmp_path, capsys):
    lcov = _sized_tree(tmp_path, {"sw-pal": (100, 100), "sw-cli": (100, 100), "sw-daemon": (100, 100), C2: (600, 600)})
    _write(tmp_path, f"crates/{C1}/src/lib.rs", "pub fn empty() {}\n")
    code, out = _run(_judge(tmp_path, _both(tmp_path, tmp_path, lcov)), capsys)
    assert code != 0, out
    assert "達標" not in out
    assert C1 in out


def test_two_platforms_measured_at_different_commits_are_insufficient(tmp_path, capsys):
    lcov = _sized_tree(tmp_path, _five((100, 100), (600, 600)))
    linux = _platform(tmp_path / "in-linux", tmp_path, "linux", lcov, commit="a" * 40)
    windows = _platform(tmp_path / "in-windows", tmp_path, "windows", lcov, commit="b" * 40)
    code, out = _run(_judge(tmp_path, [linux, windows]), capsys)
    assert code == 3, out
    assert "達標" not in out
    assert "commit 不同" in out


def test_exemptions_do_not_count_toward_the_95_percent_target(tmp_path, capsys):
    """K1 明寫「未扣豁免」：豁免只影響 K3 與 0.25% 上限，不能用來把 94.9% 墊成 95%。"""
    lcov = _sized_tree(tmp_path, _five((90, 100), (559, 600)))
    uncovered_line = next(ln for ln, c in sorted(lcov[f"crates/{C2}/src/lib.rs"].items()) if c == 0)
    text = (tmp_path / f"crates/{C2}/src/lib.rs").read_text(encoding="utf-8").split("\n")[uncovered_line - 1]
    ex = _exemptions(tmp_path / "ex.json", [_entry(f"crates/{C2}/src/lib.rs", "big", text, occurrence=1, category="unreachable_defensive", reason="示範")])
    code, out = _run(_judge(tmp_path, _both(tmp_path, tmp_path, lcov), None, "--exemptions", str(ex)), capsys)
    assert code == 1, out
    assert "達標" not in out


def test_judge_output_lists_every_crate_with_total_uncovered_percent_and_distance_to_both_targets(tmp_path, capsys):
    lcov = _sized_tree(tmp_path, _five((80, 100), (600, 600)))
    code, out = _run(_judge(tmp_path, _both(tmp_path, tmp_path, lcov)), capsys)
    assert code == 1, out
    assert re.search(rf"crate {C1}：總行數 100，覆蓋 80，未覆蓋 20.*覆蓋率 80\.00%.*距 95% 還差 15 行.*距 90% 還差 10 行", out), out
    assert re.search(rf"crate {C2}：總行數 600，覆蓋 600，未覆蓋 0.*覆蓋率 100\.00%.*距 95% 還差 0 行.*距 90% 還差 0 行", out), out
    assert "100%" not in out.replace("100.00%", ""), "判定文字不得再出現 100% 目標"


# --------------------------------------------------------------------------------------
# 步驟 2：gate——達標前逐 crate 棘輪不放寬；達標後以 K1、K2 為下限
# --------------------------------------------------------------------------------------
def _gate(root: Path, inputs: list[Path], thresholds: Path, *extra: str, crates: tuple[str, ...] | None = None) -> list[str]:
    argv = ["gate", "--root", str(root), "--thresholds", str(thresholds)]
    if crates is not None:
        for c in crates:
            argv += ["--crate", c]
    for d in inputs:
        argv += ["--input", str(d)]
    return argv + list(extra)


def _flagged(path: Path, baseline: dict, reached: object = True) -> Path:
    norm = {b: {**{c: 0 for c in OTHER_CRATES}, **per} for b, per in baseline.items()}
    path.write_text(json.dumps({"schema": 1, "baseline": norm, "target_reached": reached}), encoding="utf-8")
    return path


def test_gate_before_the_target_is_reached_still_ratchets_per_crate(tmp_path, capsys):
    lcov = _sized_tree(tmp_path, _five((80, 100), (500, 600)))  # 兩者都低於 90%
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
    lcov = _sized_tree(tmp_path, _five((95, 100), (560, 600)))  # 955/1000＝95.5%，sw-proto 95%，sw-core 93.33%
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
        _five((90, 100), (559, 600)),  # 合計 949/1000：少一行
        _five((8999, 10000), (89700, 89700)),  # 單一 crate 89.99%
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
    lcov = _sized_tree(tmp_path, _five((95, 100), (560, 600)))
    inputs = _both(tmp_path, tmp_path, lcov)
    base_th = _flagged(tmp_path / "base.json", {"union": {C1: 5, C2: 40}})
    cur = _thresholds(tmp_path / "cur.json", {"union": {C1: 5, C2: 40}})  # 拿掉旗標＝退回棘輪，等於放寬
    code, out = _run(_gate(tmp_path, inputs, cur, "--base-thresholds", str(base_th)), capsys)
    assert code == 1, out
    assert "不得撤銷" in out


def test_gate_claiming_the_target_reached_without_meeting_it_fails(tmp_path, capsys):
    lcov = _sized_tree(tmp_path, _five((50, 100), (500, 600)))
    th = _flagged(tmp_path / "t.json", {"union": {C1: 50, C2: 100}})
    code, out = _run(_gate(tmp_path, _both(tmp_path, tmp_path, lcov), th), capsys)
    assert code == 1, out
    assert "門檻（下限）：失敗" in out


def test_gate_target_reached_flag_with_a_missing_platform_is_insufficient(tmp_path, capsys):
    lcov = _sized_tree(tmp_path, _five((100, 100), (600, 600)))
    only_linux = [_platform(tmp_path / "in-linux", tmp_path, "linux", lcov)]
    th = _flagged(tmp_path / "t.json", {"union": {C1: 0, C2: 0}, "linux": {C1: 0, C2: 0}})
    code, out = _run(_gate(tmp_path, only_linux, th, "--allow-missing", "windows"), capsys)
    assert code == 3, out
    assert "達標" not in out


@pytest.mark.parametrize("bad", ["yes", 1, None, []])
def test_gate_target_reached_flag_must_be_a_boolean(tmp_path, capsys, bad):
    lcov = _sized_tree(tmp_path, _five((100, 100), (600, 600)))
    th = _flagged(tmp_path / "t.json", {"union": {C1: 0, C2: 0}}, reached=bad)
    code, out = _run(_gate(tmp_path, _both(tmp_path, tmp_path, lcov), th), capsys)
    assert code == 3, out
    assert "target_reached" in out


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
    for c in (C1, *OTHER_CRATES):
        rel = f"crates/{c}/src/lib.rs"
        _write(root, rel, base.FILLER_RS)
        out[rel] = {2: 1}
    return out


def test_k5_list_is_written_per_file_and_function_with_line_numbers_grouped_by_priority(tmp_path, capsys):
    lcov = _k5_tree(tmp_path)
    inputs = _both(tmp_path, tmp_path, lcov)
    rd = tmp_path / "report"
    code, out = _run(_judge(tmp_path, inputs, None, "--report-dir", str(rd)), capsys)
    assert code == 1, out
    data = json.loads((rd / "k5-uncovered.json").read_text(encoding="utf-8"))
    groups = [g["name"] for g in data["groups"]]
    assert groups == ["命令送出", "登入與帳密", "WAL", "交接", "其他"]
    by_name = {g["name"]: g for g in data["groups"]}
    arb = by_name["命令送出"]["files"][0]
    assert arb["file"] == f"crates/{C2}/src/arbiter.rs"
    assert arb["uncovered"] == 2
    assert arb["unexempt"] == 2
    assert arb["exempt"] == 0
    assert arb["functions"] == [
        {
            "function": "submit",
            "uncovered": 2,
            "unexempt": 2,
            "exempt": 0,
            "lines": [2, 3],
            "ranges": ["2-3"],
            "entries": [
                {"line": 2, "status": "uncovered", "exempt": False, "reason": ""},
                {"line": 3, "status": "uncovered", "exempt": False, "reason": ""},
            ],
        }
    ]
    assert by_name["WAL"]["files"][0]["file"] == f"crates/{C2}/src/wal/read.rs"
    assert by_name["交接"]["files"][0]["file"] == f"crates/{C2}/src/custody.rs"
    assert by_name["其他"]["files"][0]["file"] == f"crates/{C2}/src/lib.rs"
    assert data["totals"]["uncovered"] == 2 + 1 + 3 + 1 + 1
    assert data["totals"]["unexempt"] == 2 + 1 + 3 + 1 + 1
    assert data["totals"]["exempt"] == 0
    md = (rd / "k5-uncovered.md").read_text(encoding="utf-8")
    assert "## 命令送出" in md and "`submit`" in md and "2-3" in md
    assert md.index("## 命令送出") < md.index("## 登入與帳密") < md.index("## WAL") < md.index("## 交接") < md.index("## 其他")


def test_k5_list_excludes_covered_lines(tmp_path, capsys):
    lcov = _k5_tree(tmp_path)
    inputs = _both(tmp_path, tmp_path, lcov)
    rd = tmp_path / "report"
    _run(_judge(tmp_path, inputs, None, "--report-dir", str(rd)), capsys)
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


# --------------------------------------------------------------------------------------
# 第 2 輪審查回歸：子集合不得宣稱達標（#1）、首次達標須鎖定下限（#8）、分母不以實體行距灌水（#9）
# --------------------------------------------------------------------------------------


def test_subset_crate_selection_never_declares_pass_and_marks_partial_result(tmp_path, capsys):
    """V053-6639887-1：正式達標判定須核對完整五個 crate；子集合保留診斷但明標「局部結果」、不發 PASS。"""
    # sw-proto 96/100，sw-core 80/100（低於 K2 90%），其餘 100/100：整包 476/500（95.20%），但 sw-core 未過 K2
    sizes_fail = {
        "sw-proto": (96, 100),
        "sw-pal": (100, 100),
        "sw-cli": (100, 100),
        "sw-daemon": (100, 100),
        "sw-core": (80, 100),
    }
    lcov = _sized_tree(tmp_path, sizes_fail)
    inputs = _both(tmp_path, tmp_path, lcov)
    # 同一份輸入走完整五個 crate（不帶 --crate）→ 未達目標
    code_full, out_full = _run(["judge", "--root", str(tmp_path), "--input", str(inputs[0]), "--input", str(inputs[1])], capsys)
    assert code_full == 1, out_full
    assert "達標" not in out_full
    assert "判定：未達 95%／90% 目標" in out_full
    assert re.search(r"crate sw-core：.*覆蓋率 80\.00%.*距 90% 還差 10 行", out_full), out_full
    # 同一份輸入走子集合（--crate sw-proto）→ 不可發 PASS，必須明標局部結果，但保留該 crate 的診斷數字
    code_sub, out_sub = _run(
        ["judge", "--root", str(tmp_path), "--crate", "sw-proto", "--input", str(inputs[0]), "--input", str(inputs[1])],
        capsys,
    )
    assert code_sub == 3, out_sub
    assert "達標" not in out_sub
    assert "局部結果" in out_sub
    assert "判定：證據不足" in out_sub
    assert re.search(r"crate sw-proto：總行數 100，覆蓋 96，未覆蓋 4.*覆蓋率 96\.00%", out_sub), out_sub
    # 即使整包五個 crate 全過，子集合呼叫仍不得發整包 PASS，gate 亦同
    ok_root = tmp_path / "all_pass"
    sizes_pass = {**sizes_fail, "sw-core": (90, 100)}  # 486/500＝97.20%，所有 crate ≥90%
    lcov_pass = _sized_tree(ok_root, sizes_pass)
    inputs_pass = _both(tmp_path / "pass_in", ok_root, lcov_pass)
    c_full_ok, o_full_ok = _run(["judge", "--root", str(ok_root), "--input", str(inputs_pass[0]), "--input", str(inputs_pass[1])], capsys)
    assert c_full_ok == 0, o_full_ok
    assert "判定：達標" in o_full_ok
    c_sub_ok, o_sub_ok = _run(
        ["judge", "--root", str(ok_root), "--crate", "sw-proto", "--input", str(inputs_pass[0]), "--input", str(inputs_pass[1])],
        capsys,
    )
    assert c_sub_ok == 3, o_sub_ok
    assert "達標" not in o_sub_ok
    assert "局部結果" in o_sub_ok
    th_sub = _flagged(tmp_path / "th_sub.json", {"union": {c: 10 for c in FIVE_CRATES}}, reached=True)
    c_gate_sub, o_gate_sub = _run(
        ["gate", "--root", str(ok_root), "--crate", "sw-proto", "--thresholds", str(th_sub), "--input", str(inputs_pass[0]), "--input", str(inputs_pass[1])],
        capsys,
    )
    assert c_gate_sub == 3, o_gate_sub
    assert "達標" not in o_gate_sub
    assert "局部結果" in o_gate_sub


def test_gate_first_time_reaching_target_requires_registering_target_reached_flag(tmp_path, capsys):
    """V053-6639887-8：兩平台完整且首次達標時，未登記 target_reached:true 不得放行，防止下一版刪覆蓋行跌破 95%。"""
    sizes_95 = {c: (95, 100) for c in FIVE_CRATES}  # 475/500＝95.00%，每個 crate 95%
    lcov = _sized_tree(tmp_path, sizes_95)
    inputs = _both(tmp_path, tmp_path, lcov)
    unflagged = _thresholds(tmp_path / "unflagged.json", {"union": {c: 5 for c in FIVE_CRATES}})
    code, out = _run(
        ["gate", "--root", str(tmp_path), "--thresholds", str(unflagged), "--input", str(inputs[0]), "--input", str(inputs[1])],
        capsys,
    )
    assert code == 1, out
    assert "target_reached" in out
    assert "門檻（棘輪）：失敗" in out
    # 同一變更登記 target_reached: true → 放行
    locked = _flagged(tmp_path / "locked.json", {"union": {c: 5 for c in FIVE_CRATES}}, reached=True)
    code_ok, out_ok = _run(
        ["gate", "--root", str(tmp_path), "--thresholds", str(locked), "--input", str(inputs[0]), "--input", str(inputs[1])],
        capsys,
    )
    assert code_ok == 0, out_ok
    assert "門檻（下限）：通過" in out_ok
    # 下一版刪一條已覆蓋行（474/499＝94.98%，未覆蓋數仍為 5）→ 鎖住後必失敗
    next_root = tmp_path / "next"
    sizes_drop = {**sizes_95, "sw-core": (94, 99)}
    lcov_drop = _sized_tree(next_root, sizes_drop)
    inputs_drop = _both(tmp_path / "next_in", next_root, lcov_drop)
    code_drop, out_drop = _run(
        ["gate", "--root", str(next_root), "--thresholds", str(locked), "--input", str(inputs_drop[0]), "--input", str(inputs_drop[1])],
        capsys,
    )
    assert code_drop == 1, out_drop
    assert "門檻（下限）：失敗" in out_drop
    assert "達標" not in out_drop


def test_denominator_uses_llvm_executable_lines_and_still_names_blind_and_not_test_fakes(tmp_path, capsys):
    """V053-6639887-9：正式分母為 LLVM coverage map 可執行行聯集；盲區與 cfg(not(test-fakes)) 具名列出但不以實體行距灌水。"""
    sizes = {
        "sw-proto": (90, 100),
        "sw-pal": (100, 100),
        "sw-cli": (100, 100),
        "sw-daemon": (100, 100),
        "sw-core": (560, 600),
    }  # 合計恰好 950/1000＝95.00%，每個 crate ≥90%
    lcov = _sized_tree(tmp_path, sizes)
    lib = tmp_path / "crates/sw-core/src/lib.rs"
    text = lib.read_text(encoding="utf-8")
    # 加上未進 --all-features map 的 cfg(not(test-fakes)) 區塊（含註解）與未實例化的泛型盲區函式
    gap = (
        '    #[cfg(not(feature = "test-fakes"))]\n'
        "    {\n"
        "        // 區塊內多寫註解不應拉低正式覆蓋率\n"
        "        // 第二行註解\n"
        "        let _only_real = 1;\n"
        "    }\n"
    )
    blind = "\npub fn blind_generic<T>(x: T) -> T {\n    // 未實例化泛型\n    x\n}\n"
    lib.write_text(text[: text.rindex("}")] + gap + "}\n" + blind, encoding="utf-8")
    inputs = _both(tmp_path, tmp_path, lcov)
    rd = tmp_path / "report"
    code, out = _run(
        ["judge", "--root", str(tmp_path), "--input", str(inputs[0]), "--input", str(inputs[1]), "--report-dir", str(rd)],
        capsys,
    )
    assert code == 0, out
    assert "判定：達標" in out
    assert "合計：總行數 1000，覆蓋 950，未覆蓋 50，覆蓋率 95.00%，距 95% 還差 0 行" in out, out
    assert "blind_generic" in out
    assert 'cfg(not(feature = "test-fakes"))' in out
    rep = json.loads((rd / "report.json").read_text(encoding="utf-8"))
    k5_data = json.loads((rd / "k5-uncovered.json").read_text(encoding="utf-8"))
    assert rep["numbers"]["denominator"] == 1000
    assert k5_data["totals"]["denominator"] == 1000
    assert any(b["function"] == "blind_generic" for b in rep["blind_functions"])
    assert len(rep["not_test_fakes_sites"]) == 1


# --------------------------------------------------------------------------------------
# 第 2 輪審查回歸：K5 納入已豁免未命中行（#10）與受測 commit（#11）
# --------------------------------------------------------------------------------------
def test_k5_list_includes_exempt_uncovered_lines_with_reason_and_separate_unexempt_subtotal(tmp_path, capsys):
    """V053-6639887-10：400 分母、399 覆蓋、1 行有效豁免時，K5 仍須計入未覆蓋總數 1 並單獨列待補測、未豁免 0 與理由。"""
    sizes = {
        "sw-proto": (297, 297),
        "sw-pal": (1, 1),
        "sw-cli": (1, 1),
        "sw-daemon": (1, 1),
    }
    lcov = _sized_tree(tmp_path, sizes)
    arb_rel = f"crates/{C2}/src/arbiter.rs"
    core_body = "".join(f"    let ok{i} = {i};\n" for i in range(99))
    _write(tmp_path, f"crates/{C2}/src/lib.rs", f"pub mod arbiter;\npub fn core_ok() {{\n{core_body}}}\n")
    _write(tmp_path, arb_rel, "pub fn submit() {\n    let guard = 1;\n}\n")
    lcov[f"crates/{C2}/src/lib.rs"] = {i + 3: 1 for i in range(99)}
    lcov[arb_rel] = {2: 0}  # 分母合計 400（sw-core 99/100），399 覆蓋，1 行未覆蓋且登記有效豁免（剛好 0.25%）
    ex = _exemptions(
        tmp_path / "ex.json",
        [_entry(arb_rel, "submit", "let guard = 1;", occurrence=1, category="unreachable_defensive", reason="防禦分支不可達")],
    )
    inputs = _both(tmp_path, tmp_path, lcov)
    rd = tmp_path / "report"
    code, out = _run(_judge(tmp_path, inputs, None, "--exemptions", str(ex), "--report-dir", str(rd)), capsys)
    assert code == 0, out
    data = json.loads((rd / "k5-uncovered.json").read_text(encoding="utf-8"))
    assert data["totals"] == {"denominator": 400, "covered": 399, "uncovered": 1, "unexempt": 0, "exempt": 1}
    by_name = {g["name"]: g for g in data["groups"]}
    cmd_g = by_name["命令送出"]
    assert (cmd_g["uncovered"], cmd_g["unexempt"], cmd_g["exempt"]) == (1, 0, 1)
    assert len(cmd_g["files"]) == 1
    f0 = cmd_g["files"][0]
    assert f0["file"] == arb_rel
    assert (f0["uncovered"], f0["unexempt"], f0["exempt"]) == (1, 0, 1)
    fn0 = f0["functions"][0]
    assert fn0["function"] == "submit"
    assert fn0["lines"] == [2]
    assert fn0["entries"] == [{"line": 2, "status": "exempt", "exempt": True, "reason": "unreachable_defensive：防禦分支不可達"}]
    md = (rd / "k5-uncovered.md").read_text(encoding="utf-8")
    assert "未覆蓋 1" in md and "待補測、未豁免 0" in md and "已登記豁免 1" in md
    assert arb_rel in md and "防禦分支不可達" in md
    # 同函式同時含 1 行未豁免與 1 行已豁免未命中時，兩種行與理由都必須列出
    _write(tmp_path, arb_rel, "pub fn submit() {\n    let missing = 0;\n    let guard = 1;\n}\n")
    lcov[arb_rel] = {2: 0, 3: 0}
    inputs_mix = _both(tmp_path / "in-mix", tmp_path, lcov)
    rd_mix = tmp_path / "report-mix"
    _run(_judge(tmp_path, inputs_mix, None, "--exemptions", str(ex), "--report-dir", str(rd_mix)), capsys)
    data_mix = json.loads((rd_mix / "k5-uncovered.json").read_text(encoding="utf-8"))
    assert data_mix["totals"] == {"denominator": 401, "covered": 399, "uncovered": 2, "unexempt": 1, "exempt": 1}
    fn_mix = {g["name"]: g for g in data_mix["groups"]}["命令送出"]["files"][0]["functions"][0]
    assert (fn_mix["uncovered"], fn_mix["unexempt"], fn_mix["exempt"]) == (2, 1, 1)
    assert fn_mix["entries"] == [
        {"line": 2, "status": "uncovered", "exempt": False, "reason": ""},
        {"line": 3, "status": "exempt", "exempt": True, "reason": "unreachable_defensive：防禦分支不可達"},
    ]
    md_mix = (rd_mix / "k5-uncovered.md").read_text(encoding="utf-8")
    assert "待補測、未豁免：2" in md_mix and "第 3 行：已登記豁免（unreachable_defensive：防禦分支不可達）" in md_mix


def test_k5_list_records_per_platform_commits_and_never_fabricates_a_common_sha(tmp_path, capsys):
    """V053-6639887-11：兩種 K5 檔須記錄各平台 manifest SHA；缺平台或 commit 不一致時不得捏造共同 SHA。"""
    sha_a = "1" * 40
    sha_b = "2" * 40
    lcov = _k5_tree(tmp_path)
    # 情況一：兩平台同 SHA
    rd_same = tmp_path / "rd-same"
    inputs_same = _both(tmp_path / "in-same", tmp_path, lcov, commit=sha_a)
    _run(_judge(tmp_path, inputs_same, None, "--report-dir", str(rd_same)), capsys)
    j_same = json.loads((rd_same / "k5-uncovered.json").read_text(encoding="utf-8"))
    md_same = (rd_same / "k5-uncovered.md").read_text(encoding="utf-8")
    rep_same = json.loads((rd_same / "report.json").read_text(encoding="utf-8"))
    assert j_same["commit"] == sha_a
    assert j_same["commits"] == {"linux": sha_a, "windows": sha_a}
    assert rep_same["commit"] == sha_a and rep_same["commits"] == {"linux": sha_a, "windows": sha_a}
    assert sha_a in md_same
    # 情況二：兩平台 SHA 不同（證據不足）→ 各列各自 SHA、commit 為 null
    rd_diff = tmp_path / "rd-diff"
    in_lin = _platform(tmp_path / "diff-l", tmp_path, "linux", lcov, commit=sha_a)
    in_win = _platform(tmp_path / "diff-w", tmp_path, "windows", lcov, commit=sha_b)
    code_diff, _ = _run(_judge(tmp_path, [in_lin, in_win], None, "--report-dir", str(rd_diff)), capsys)
    assert code_diff == 3
    j_diff = json.loads((rd_diff / "k5-uncovered.json").read_text(encoding="utf-8"))
    md_diff = (rd_diff / "k5-uncovered.md").read_text(encoding="utf-8")
    assert j_diff["commit"] is None
    assert j_diff["commits"] == {"linux": sha_a, "windows": sha_b}
    assert sha_a in md_diff and sha_b in md_diff and "不一致" in md_diff
    # 情況三：缺 Windows（證據不足）→ 仍列 linux SHA、commit 為 null
    rd_miss = tmp_path / "rd-miss"
    code_miss, _ = _run(_judge(tmp_path, [in_lin], None, "--report-dir", str(rd_miss)), capsys)
    assert code_miss == 3
    j_miss = json.loads((rd_miss / "k5-uncovered.json").read_text(encoding="utf-8"))
    md_miss = (rd_miss / "k5-uncovered.md").read_text(encoding="utf-8")
    assert j_miss["commit"] is None
    assert j_miss["commits"] == {"linux": sha_a}
    assert sha_a in md_miss


# --------------------------------------------------------------------------------------
# 第 3 輪審查回歸：雙平台 40 碼 commit 核對（75265e4-4 與既有待辦）、孤立 --head-ref（75265e4-5）、
# 失敗平台先記 commit 並列出（6639887-11）
# --------------------------------------------------------------------------------------
@pytest.mark.parametrize("bad_commit", ["", "abc123", "g" * 40, "A" * 40, "1" * 40 + "\n"])
def test_empty_or_invalid_platform_commit_never_fabricates_common_sha(tmp_path, capsys, bad_commit):
    """V053-75265e4-4：任一平台 commit 非合法非空 40 碼時回 3，共同 commit 必為 null，不得捏造共同 SHA。"""
    sha_a = "1" * 40
    lcov = _sized_tree(tmp_path, _five((100, 100), (600, 600)))
    in_lin = _platform(tmp_path / "in-l", tmp_path, "linux", lcov, commit=sha_a)
    in_win = _platform(tmp_path / "in-w", tmp_path, "windows", lcov, commit=bad_commit)
    rd = tmp_path / "rd"
    code, out = _run(_judge(tmp_path, [in_lin, in_win], None, "--report-dir", str(rd)), capsys)
    assert code == 3, out
    assert "達標" not in out
    assert "commit 無效" in out, out
    j_k5 = json.loads((rd / "k5-uncovered.json").read_text(encoding="utf-8"))
    j_rep = json.loads((rd / "report.json").read_text(encoding="utf-8"))
    md_k5 = (rd / "k5-uncovered.md").read_text(encoding="utf-8")
    assert j_k5["commit"] is None
    assert j_rep["commit"] is None
    assert j_k5["commits"] == {"linux": sha_a, "windows": bad_commit}
    assert j_rep["commits"] == {"linux": sha_a, "windows": bad_commit}
    assert f"- 受測 commit：`{sha_a}`" not in md_k5, md_k5
    assert "commit 無效" in md_k5, md_k5


@pytest.mark.parametrize("bad_commit", ["", "deadbeef", "Z" * 40])
def test_non_pr_mode_rejects_two_empty_or_invalid_commits_as_insufficient(tmp_path, capsys, bad_commit):
    """既有待辦：非 PR 模式下兩平台 commit 皆為空字串或非合法 40 碼時，不得視為相同而判達標。"""
    lcov = _sized_tree(tmp_path, _five((100, 100), (600, 600)))
    in_lin = _platform(tmp_path / "in-l", tmp_path, "linux", lcov, commit=bad_commit)
    in_win = _platform(tmp_path / "in-w", tmp_path, "windows", lcov, commit=bad_commit)
    rd = tmp_path / "rd"
    code, out = _run(_judge(tmp_path, [in_lin, in_win], None, "--report-dir", str(rd)), capsys)
    assert code == 3, out
    assert "達標" not in out
    assert "判定：證據不足" in out
    assert "commit 無效" in out
    j_k5 = json.loads((rd / "k5-uncovered.json").read_text(encoding="utf-8"))
    md_k5 = (rd / "k5-uncovered.md").read_text(encoding="utf-8")
    assert j_k5["commit"] is None
    assert j_k5["commits"] == {"linux": bad_commit, "windows": bad_commit}
    assert "commit 無效" in md_k5 and "缺平台" not in md_k5, md_k5
    # gate 模式亦必回 3
    th = _flagged(tmp_path / "t.json", {"union": {C1: 0, C2: 0}}, reached=True)
    code_g, out_g = _run(_gate(tmp_path, [in_lin, in_win], th), capsys)
    assert code_g == 3, out_g
    assert "達標" not in out_g


def test_head_ref_without_base_ref_is_a_cli_usage_error(tmp_path, capsys):
    """V053-75265e4-5：只給 `--head-ref` 沒給 `--base-ref` 時直接報用法錯誤（rc 2），不得靜默忽略受測版本。"""
    lcov = _sized_tree(tmp_path, _five((100, 100), (600, 600)))
    inputs = _both(tmp_path, tmp_path, lcov)
    cli = base._sub("cli")
    with pytest.raises(SystemExit) as exc:
        cli.main(_judge(tmp_path, inputs, None, "--head-ref", "not-a-revision"))
    assert exc.value.code == 2
    cap = capsys.readouterr()
    assert "達標" not in cap.out
    assert "--base-ref" in cap.err and "--head-ref" in cap.err
    # 即使傳預設值字面 "HEAD"，未給 --base-ref 仍應拒絕（gate 亦同）
    th = _flagged(tmp_path / "t.json", {"union": {C1: 0, C2: 0}}, reached=True)
    with pytest.raises(SystemExit) as exc_g:
        cli.main(_gate(tmp_path, inputs, th, "--head-ref", "HEAD"))
    assert exc_g.value.code == 2
    cap_g = capsys.readouterr()
    assert "--base-ref" in cap_g.err
    # 直接呼叫 evaluate 亦不得靜默忽略
    judge_mod = base._sub("judge")
    with pytest.raises(ValueError, match="--base-ref"):
        judge_mod.evaluate(tmp_path, inputs, head_ref="not-a-revision")


def test_failed_platform_commit_is_recorded_before_validity_check_and_printed(tmp_path, capsys):
    """V053-6639887-11：每個平台的 commit 在判斷有效與否之前就先記下，失敗／降級／缺 lcov 的平台也要列出。"""
    sha_w = "e" * 40
    sha_l = "f" * 40
    lcov = _sized_tree(tmp_path, _five((100, 100), (600, 600)))
    # 情境一：單獨送入 run_ok=False 的 Windows manifest 走 gate --allow-missing windows（原審查反例）
    win_fail = _platform(tmp_path / "win-fail", tmp_path, "windows", lcov, commit=sha_w, run_ok=False, failed=["sw-core::t"])
    th = _thresholds(tmp_path / "t.json", {"linux": {C1: 10, C2: 10}})
    rd1 = tmp_path / "rd1"
    code1, out1 = _run(_gate(tmp_path, [win_fail], th, "--allow-missing", "windows", "--report-dir", str(rd1)), capsys)
    assert code1 == 3, out1
    assert sha_w in out1, out1
    j1 = json.loads((rd1 / "k5-uncovered.json").read_text(encoding="utf-8"))
    r1 = json.loads((rd1 / "report.json").read_text(encoding="utf-8"))
    md1 = (rd1 / "k5-uncovered.md").read_text(encoding="utf-8")
    assert j1["commit"] is None and r1["commit"] is None
    assert j1["commits"] == {"windows": sha_w} and r1["commits"] == {"windows": sha_w}
    assert sha_w in md1
    # 情境二：Linux 成功＋Windows 合併失敗（run_ok=False 且沒有 lcov.info）走 gate --allow-missing windows
    lin_ok = _platform(tmp_path / "lin-ok", tmp_path, "linux", lcov, commit=sha_l, run_ok=True)
    win_no_lcov = _platform(tmp_path / "win-nolcov", tmp_path, "windows", lcov, commit=sha_w, run_ok=False)
    (win_no_lcov / "lcov.info").unlink()
    rd2 = tmp_path / "rd2"
    code2, out2 = _run(_gate(tmp_path, [lin_ok, win_no_lcov], th, "--allow-missing", "windows", "--report-dir", str(rd2)), capsys)
    assert code2 == 0, out2
    assert sha_l in out2 and sha_w in out2, out2
    j2 = json.loads((rd2 / "k5-uncovered.json").read_text(encoding="utf-8"))
    assert j2["commit"] is None
    assert j2["commits"] == {"linux": sha_l, "windows": sha_w}
    # 情境三：judge 模式下 Linux 失敗（有 lcov）＋Windows 失敗（無 lcov，同真實 CI a1）→ 回 3 並印兩平台 commit
    lin_fail = _platform(tmp_path / "lin-fail", tmp_path, "linux", lcov, commit=sha_l, run_ok=False, failed=["sw-core::command_exec"])
    win_no_lcov_same = _platform(tmp_path / "win-nolcov-same", tmp_path, "windows", lcov, commit=sha_l, run_ok=False)
    (win_no_lcov_same / "lcov.info").unlink()
    rd3 = tmp_path / "rd3"
    code3, out3 = _run(_judge(tmp_path, [lin_fail, win_no_lcov_same], None, "--report-dir", str(rd3)), capsys)
    assert code3 == 3, out3
    assert "判定：證據不足" in out3
    assert f"平台 linux：覆蓋" in out3 and sha_l in out3
    assert f"平台 windows：未量（commit {sha_l}）" in out3, out3
    j3 = json.loads((rd3 / "k5-uncovered.json").read_text(encoding="utf-8"))
    assert j3["commit"] is None
    assert j3["commits"] == {"linux": sha_l, "windows": sha_l}


# --------------------------------------------------------------------------------------
# 第 4 輪審查回歸：單次讀取 manifest 消除兩讀間換版分歧（V053-7486365-3）
# --------------------------------------------------------------------------------------
def test_counterexample_7486365_3_single_manifest_read_keeps_verdict_and_k5_commit_identical(tmp_path, capsys, monkeypatch):
    """V053-7486365-3：每個輸入的 meta.json 只能讀取一次，由同一份 manifest 記錄診斷 SHA、判斷降級、建立 Platform 並判定。

    反例：讓 Linux、Windows 的 meta.json 第 1 次讀取回傳合法 SHA A，第 2 次讀取回傳合法 SHA B（模擬兩讀之間換版）。
    舊版 _peek_platform_commit 讀到 A 並由 setdefault 留進 K5，load_platform 卻讀到 B 並讓判定 PASS，造成 B 版通過卻記在 A 版。
    修正後每個輸入只讀一次 meta.json，判定與 K5／report.json 的 SHA 完全一致。
    """
    sha_a = "a" * 40
    sha_b = "b" * 40
    lcov = _sized_tree(tmp_path, _five((100, 100), (600, 600)))
    in_lin = _platform(tmp_path / "in-lin", tmp_path, "linux", lcov, commit=sha_a)
    in_win = _platform(tmp_path / "in-win", tmp_path, "windows", lcov, commit=sha_a)
    lin_meta = in_lin / "meta.json"
    win_meta = in_win / "meta.json"
    meta_a = {lin_meta: lin_meta.read_text(encoding="utf-8"), win_meta: win_meta.read_text(encoding="utf-8")}
    meta_b = {p: json.dumps({**json.loads(txt), "commit": sha_b}) for p, txt in meta_a.items()}

    orig_read_text = Path.read_text
    reads: dict[Path, int] = {lin_meta: 0, win_meta: 0}

    def switching_read_text(self: Path, *args, **kwargs) -> str:
        if self in reads:
            reads[self] += 1
            return meta_a[self] if reads[self] == 1 else meta_b[self]
        return orig_read_text(self, *args, **kwargs)

    monkeypatch.setattr(Path, "read_text", switching_read_text)
    rd = tmp_path / "rd"
    code, out = _run(_judge(tmp_path, [in_lin, in_win], None, "--report-dir", str(rd)), capsys)
    assert code == 0, out
    assert reads == {lin_meta: 1, win_meta: 1}, f"每個輸入的 meta.json 只得讀取一次，實際：{reads}"
    j_k5 = json.loads((rd / "k5-uncovered.json").read_text(encoding="utf-8"))
    j_rep = json.loads((rd / "report.json").read_text(encoding="utf-8"))
    assert j_k5["commit"] == sha_a and j_k5["commits"] == {"linux": sha_a, "windows": sha_a}
    assert j_rep["commit"] == sha_a and j_rep["commits"] == {"linux": sha_a, "windows": sha_a}
    assert sha_b not in out

    # gate --allow-missing windows 帶入成功的 Linux 與失敗降級的 Windows：兩份 meta.json 也各只讀一次
    win_fail = _platform(tmp_path / "in-win-fail", tmp_path, "windows", lcov, commit=sha_a, run_ok=False, failed=["sw-core::t"])
    win_fail_meta = win_fail / "meta.json"
    meta_a[win_fail_meta] = win_fail_meta.read_text(encoding="utf-8")
    meta_b[win_fail_meta] = json.dumps({**json.loads(meta_a[win_fail_meta]), "commit": sha_b})
    reads[lin_meta] = 0
    reads[win_fail_meta] = 0
    th = _thresholds(tmp_path / "th.json", {"linux": {C1: 10, C2: 10}})
    rd_g = tmp_path / "rd-gate"
    code_g, out_g = _run(_gate(tmp_path, [in_lin, win_fail], th, "--allow-missing", "windows", "--report-dir", str(rd_g)), capsys)
    assert code_g == 0, out_g
    assert reads[lin_meta] == 1 and reads[win_fail_meta] == 1, f"gate 模式每個輸入的 meta.json 也只得讀取一次：{reads}"
    j_g = json.loads((rd_g / "k5-uncovered.json").read_text(encoding="utf-8"))
    assert j_g["commit"] is None
    assert j_g["commits"] == {"linux": sha_a, "windows": sha_a}




