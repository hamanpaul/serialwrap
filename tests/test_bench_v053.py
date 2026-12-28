"""0.5.3 量測台（`scripts/rust/bench_v053`）：判定、作廢、雜湊、排程、隔離與 CI 體積門檻。

只測純邏輯與以替身注入的 runner：不啟動 daemon、不開 socket、不碰 PTY。
真正會起行程的替身測試在 `tests/test_bench_v053_rig.py`。
"""
from __future__ import annotations

import ast
import json
import math
import os
import re
import sys
from pathlib import Path

import pytest

pytestmark = [pytest.mark.core_portable, pytest.mark.memory_only]

ROOT = Path(__file__).resolve().parents[1]
if str(ROOT) not in sys.path:
    sys.path.insert(0, str(ROOT))

from scripts.rust.bench_v053 import (  # noqa: E402
    cli, identity, isolation, judge, report, schedule, size_gate, sizing, verify)

PKG = ROOT / "scripts" / "rust" / "bench_v053"
SPECS = judge.load_specs()


def S(v, load=1.0, procs=600.0, err=None):
    return judge.RoundSample(v, (load,) if load is not None else (), procs, err)


def samples(vals, **kw):
    return [S(v, **kw) for v in vals]


def auto_profile(spec_id):
    """該指標做出產品判定所需的量測設定：閒置列要 25 分鐘連續量（long），其餘為 full。"""
    return judge.PROFILE_LONG if spec_id.startswith("idle.") else judge.PROFILE_FULL


def params_for(profile):
    """該 profile 實際使用的參數快照（與命令列寫進每筆資料的一致）。"""
    p = dict(cli.PARAMS_FULL)
    if profile == judge.PROFILE_LONG:
        p["idle_duration"] = cli.LONG_IDLE_S
    elif profile == judge.PROFILE_QUICK:
        p = dict(cli.PARAMS_QUICK)
    return p


def run3(spec_id, base, cand, *, limits=judge.PLAN_LIMITS, calibration=False, profile="auto", params="auto", **kw):
    profile = auto_profile(spec_id) if profile == "auto" else profile
    return judge.judge_metric(SPECS[spec_id], samples(base, **kw), samples(cand, **kw), limits=limits,
                              calibration=calibration, profile=profile,
                              params=params_for(profile) if params == "auto" else params)


# ------------------------------------------------------------------ 統計

def test_statistics_basics():
    assert judge.median([3, 1, 2]) == 2
    assert judge.median([1, 2, 3, 4]) == 2.5
    assert judge.percentile([5, 1, 3, 2, 4], 0.5) == 3
    assert judge.percentile(list(range(1, 101)), 0.99) == 99
    assert judge.percentile([7], 0.99) == 7
    assert judge.spread([100, 110, 100]) == pytest.approx(0.10)
    assert judge.spread([5, 5, 5]) == 0.0
    assert judge.spread([0, 0, 1]) == math.inf
    for fn in (judge.median, judge.spread):
        with pytest.raises(ValueError):
            fn([])
    with pytest.raises(ValueError):
        judge.percentile([1], 1.5)


def test_fmt_ratio_truncates_never_rounds_up():
    assert judge.fmt_ratio(9.99999803) == "9.99×"
    assert judge.fmt_ratio(10.0) == "10.00×"
    assert judge.fmt_ratio(99.999) == "99.99×"
    assert judge.fmt_ratio(None) == "—"


# ------------------------------------------------------------------ 判定階梯

def test_size_exact_ten_times_is_achieved_and_one_byte_over_is_not():
    ok = run3("size.linux_daemon_bytes", [50_675_264], [5_067_526])
    assert ok.verdict == judge.VERDICT_ACHIEVED and ok.ratio >= 10
    over = run3("size.linux_daemon_bytes", [50_675_264], [5_067_527])
    assert over.verdict == judge.VERDICT_MISSED and over.ratio < 10
    assert judge.fmt_ratio(over.ratio) == "9.99×"  # 顯示不得四捨五入成 10


def test_below_owner_target_but_within_release_threshold_is_release_only():
    # Windows 解開後：本版門檻 24,000,000 B 比 10 倍線 20,181,368 B 寬
    r = run3("size.win_unpacked_bytes", [201_813_682], [22_000_000])
    assert r.verdict == judge.VERDICT_RELEASE and r.ratio < 10
    edge = run3("size.win_unpacked_bytes", [201_813_682], [20_181_368])
    assert edge.verdict == judge.VERDICT_ACHIEVED  # 201,813,682 ÷ 20,181,368 ≥ 10
    miss = run3("size.win_unpacked_bytes", [201_813_682], [24_000_001])
    assert miss.verdict == judge.VERDICT_MISSED


def test_achieved_requires_both_owner_target_and_release_threshold():
    # 倍數 ≥100 但絕對值超過本版門檻 3 ms：仍是未達，並寫明原因
    r = run3("wal.tail50_p50_ms", [1000.0] * 3, [4.0] * 3)
    assert r.ratio == 250 and r.verdict == judge.VERDICT_MISSED
    assert any("本版門檻" in x for x in r.reasons)
    ok = run3("wal.tail50_p50_ms", [585.0] * 3, [2.9] * 3)
    assert ok.verdict == judge.VERDICT_ACHIEVED


def test_never_achieved_below_owner_target_property():
    spec = SPECS["idle.cpu_ms_60s.s1"]
    assert spec.owner_target == 100
    for cand in [1440 / r for r in (1.0, 1.5, 2, 5, 10, 50, 99, 99.99, 99.999999)]:
        row = run3("idle.cpu_ms_60s.s1", [1440.0] * 3, [cand] * 3)
        assert row.ratio < 100
        assert row.verdict != judge.VERDICT_ACHIEVED
    for cand in (14.4, 10.0, 1.0):
        assert run3("idle.cpu_ms_60s.s1", [1440.0] * 3, [cand] * 3).verdict == judge.VERDICT_ACHIEVED


def test_guard_rows_have_no_owner_target_and_cap_at_release_threshold():
    spec = SPECS["guard.rpc_ping_p50_us"]
    assert spec.owner_target is None and spec.threshold.kind == "rel_max"
    assert run3("guard.rpc_ping_p50_us", [76.0] * 3, [0.001] * 3).verdict == judge.VERDICT_RELEASE
    assert run3("guard.rpc_ping_p50_us", [100.0] * 3, [110.0] * 3).verdict == judge.VERDICT_RELEASE  # 剛好 1.1 倍
    assert run3("guard.rpc_ping_p50_us", [100.0] * 3, [110.5] * 3).verdict == judge.VERDICT_MISSED
    assert run3("command.total_p50_ms", [57.7] * 3, [57.8] * 3).verdict == judge.VERDICT_MISSED  # 不得變慢
    assert run3("command.total_p50_ms", [57.7] * 3, [57.7] * 3).verdict == judge.VERDICT_RELEASE


def test_publish_only_rows_never_claim_release_threshold():
    spec = SPECS["memory.rss_kb.capture5"]
    assert spec.threshold.kind == "publish"
    assert run3("memory.rss_kb.capture5", [38_100] * 3, [20_000] * 3).verdict == judge.VERDICT_MISSED
    assert run3("memory.rss_kb.capture5", [38_100] * 3, [3_800] * 3).verdict == judge.VERDICT_ACHIEVED


def test_memory_rows_apply_same_validity_rules():
    # 記憶體也套用共同規則：基準各輪差距超過 10% 作廢
    r = run3("memory.anon_kb.ready8", [13_000.0, 13_532.0, 17_000.0], [900.0] * 3)
    assert r.verdict == judge.VERDICT_INVALID and r.ratio is None


# ------------------------------------------------------------------ 作廢與證據不足

def test_load_over_four_voids_and_hides_ratio():
    r = judge.judge_metric(SPECS["idle.cpu_ms_60s.s1"], samples([1440.0] * 3),
                           [S(14.0), S(14.0, load=4.5), S(14.0)])
    assert r.verdict == judge.VERDICT_INVALID and r.status == judge.STATUS_INVALID
    assert r.ratio is None and r.diagnostic_ratio is None
    assert any("load" in x for x in r.reasons)
    assert run3("idle.cpu_ms_60s.s1", [1440.0] * 3, [14.0] * 3, load=4.0).verdict == judge.VERDICT_ACHIEVED  # 剛好 4


def test_baseline_spread_limit_applies_to_baseline_only():
    spec = "idle.cpu_ms_60s.s1"
    assert run3(spec, [1000.0, 1100.0, 1000.0], [10.0] * 3).status == judge.STATUS_VALID  # 恰好 10%
    bad = run3(spec, [1000.0, 1101.0, 1000.0], [10.0] * 3)
    assert bad.verdict == judge.VERDICT_INVALID and bad.ratio is None
    # 候選各輪差距大不構成作廢（只記錄）
    assert run3(spec, [1000.0] * 3, [5.0, 14.0, 9.0]).status == judge.STATUS_VALID


def test_process_count_difference_limit():
    spec, b = SPECS["idle.cpu_ms_60s.s1"], samples([1440.0] * 3, procs=600.0)
    ctx = {"profile": judge.PROFILE_LONG, "params": params_for(judge.PROFILE_LONG)}
    edge = judge.judge_metric(spec, b, samples([14.0] * 3, procs=660.0), **ctx)
    assert edge.status == judge.STATUS_VALID
    far = judge.judge_metric(spec, b, samples([14.0] * 3, procs=661.0), **ctx)
    assert far.verdict == judge.VERDICT_INVALID and any("行程數" in x for x in far.reasons)
    gone = judge.judge_metric(spec, b, samples([14.0] * 3, procs=None), **ctx)
    assert gone.verdict == judge.VERDICT_INSUFFICIENT


def test_missing_round_is_insufficient_not_invalid_and_hides_ratio():
    spec = SPECS["idle.cpu_ms_60s.s1"]
    r = judge.judge_metric(spec, samples([1440.0] * 2), samples([14.0] * 3))
    assert r.verdict == judge.VERDICT_INSUFFICIENT and r.ratio is None
    r = judge.judge_metric(spec, samples([1440.0] * 3), samples([14.0] * 2))
    assert r.verdict == judge.VERDICT_INSUFFICIENT
    r = judge.judge_metric(spec, samples([1440.0] * 4), samples([14.0] * 3))  # 不對稱
    assert r.verdict == judge.VERDICT_INSUFFICIENT


def test_errored_round_is_not_dropped():
    spec = SPECS["idle.cpu_ms_60s.s1"]
    cand = [S(14.0), S(None, err="逾時"), S(14.0)]
    r = judge.judge_metric(spec, samples([1440.0] * 3), cand)
    assert r.verdict == judge.VERDICT_INSUFFICIENT and any("逾時" in x for x in r.reasons)
    # 即使多跑了一輪可湊滿 3 個有效值，也不得剔除壞輪次
    r = judge.judge_metric(spec, samples([1440.0] * 4), [*cand, S(14.0)])
    assert r.verdict == judge.VERDICT_INSUFFICIENT


def test_zero_nan_negative_values_are_insufficient():
    for bad in (0.0, float("nan"), -1.0, float("inf")):
        r = run3("idle.cpu_ms_60s.s1", [1440.0] * 3, [bad] * 3)
        assert r.verdict == judge.VERDICT_INSUFFICIENT and r.ratio is None
    assert run3("idle.cpu_ms_60s.s1", [0.0] * 3, [14.0] * 3).verdict == judge.VERDICT_INSUFFICIENT


def test_missing_load_record_is_insufficient():
    r = judge.judge_metric(SPECS["idle.cpu_ms_60s.s1"], samples([1440.0] * 3, load=None), samples([14.0] * 3, load=None))
    assert r.verdict == judge.VERDICT_INSUFFICIENT


def test_deterministic_rows_ignore_load_but_require_equal_rounds():
    r = judge.judge_metric(SPECS["size.linux_daemon_bytes"], [S(50_675_264, load=99)], [S(5_000_000, load=99)])
    assert r.verdict == judge.VERDICT_ACHIEVED
    ok = judge.judge_metric(SPECS["size.linux_daemon_bytes"], samples([100.0] * 3), samples([100.0] * 3))
    assert ok.status == judge.STATUS_VALID
    drift = judge.judge_metric(SPECS["size.linux_daemon_bytes"], samples([100.0, 101.0, 100.0]), samples([5.0] * 3))
    assert drift.verdict == judge.VERDICT_INVALID


def test_invalid_precedence_below_missing_rounds():
    # 缺輪時不評估 load：先判證據不足
    r = judge.judge_metric(SPECS["idle.cpu_ms_60s.s1"], samples([1440.0] * 2, load=50), samples([14.0] * 3, load=50))
    assert r.verdict == judge.VERDICT_INSUFFICIENT


# ------------------------------------------------------------------ 限值與校準

def test_relaxed_limits_only_for_calibration():
    with pytest.raises(ValueError):
        judge.resolve_limits(load_max=20.0, calibration=False)
    with pytest.raises(ValueError):
        judge.resolve_limits(rounds=1, calibration=False)
    lim = judge.resolve_limits(load_max=20.0, rounds=1, calibration=True)
    assert judge.is_relaxed(lim) and lim.load_max == 20.0
    assert judge.resolve_limits(load_max=2.0) == judge.Limits(load_max=2.0)  # 更嚴格可以
    assert not judge.is_relaxed(judge.resolve_limits())


def test_relaxed_limits_without_calibration_cannot_produce_a_verdict():
    lim = judge.Limits(load_max=50.0)
    r = judge.judge_metric(SPECS["idle.cpu_ms_60s.s1"], samples([1440.0] * 3, load=12), samples([14.0] * 3, load=12), limits=lim)
    assert r.verdict == judge.VERDICT_INSUFFICIENT and r.ratio is None and r.diagnostic_ratio is not None


def test_calibration_reports_bias_and_never_claims_a_product_verdict():
    same = run3("wal.tail50_p50_ms", [600.0, 610.0, 605.0], [602.0, 608.0, 606.0], calibration=True)
    assert same.verdict == judge.VERDICT_CALIBRATION and same.calibration["bias_ok"] is True
    assert abs(same.ratio - 1.0) < 0.05
    biased = run3("wal.tail50_p50_ms", [600.0] * 3, [800.0] * 3, calibration=True)
    assert biased.verdict == judge.VERDICT_CALIBRATION and biased.calibration["bias_ok"] is False
    # 校準若遇作廢條件仍然作廢，且不輸出倍數
    busy = run3("wal.tail50_p50_ms", [600.0] * 3, [600.0] * 3, calibration=True, load=12)
    assert busy.verdict == judge.VERDICT_INVALID and busy.ratio is None
    relaxed = run3("wal.tail50_p50_ms", [600.0] * 3, [600.0] * 3, calibration=True, load=12,
                   limits=judge.resolve_limits(load_max=30.0, calibration=True))
    assert relaxed.verdict == judge.VERDICT_CALIBRATION and relaxed.ratio == 1.0


def test_calibration_marks_cross_format_rows_as_not_applicable_instead_of_biased():
    """基準是 gzip 原包、候選是 xz 重壓的列，本來就不是 1.0：不得被當成量測台偏差。"""
    assert SPECS["size.linux_archive_xz_bytes"].cross_format is True
    r = run3("size.linux_archive_xz_bytes", [38_538_611], [20_670_396], calibration=True)
    assert r.verdict == judge.VERDICT_CALIBRATION
    assert r.calibration["bias_ok"] is None and r.calibration.get("applicable") is False
    same_format = run3("size.linux_archive_gzip_same_bytes", [38_538_611], [38_538_611], calibration=True)
    assert same_format.calibration["bias_ok"] is True and SPECS["size.linux_archive_gzip_same_bytes"].cross_format is False


def test_calibration_markdown_summarises_bias_and_names_rows_outside_tolerance():
    ids = ("wal.tail50_p50_ms", "wal.range_tail_p50_ms", "size.linux_archive_xz_bytes")
    raw = {"expect": list(ids), "variants": ["host"], "limits": {}, "calibration": True,
           "metrics": [
               {"id": ids[0], "variant": "host", "base": [S(600.0).to_dict()] * 3, "cand": [S(602.0).to_dict()] * 3},
               {"id": ids[1], "variant": "host", "base": [S(600.0).to_dict()] * 3, "cand": [S(800.0).to_dict()] * 3},
               {"id": ids[2], "variant": "host", "base": [S(38_538_611.0).to_dict()],
                "cand": [S(20_670_396.0).to_dict()]}]}
    md = report.render_markdown(report.build_report(raw, judge.rejudge(raw, SPECS)))
    section = md.split("## 校準偏差")[1].split("\n## ")[0]
    assert "在 ±10% 內 1 列" in section and "超出 1 列" in section and "不適用 1 列" in section
    assert "wal.range_tail_p50_ms" in section and "wal.tail50_p50_ms" not in section
    assert "size.linux_archive_xz_bytes" not in section
    non_cal = {**raw, "calibration": False}
    assert "## 校準偏差" not in report.render_markdown(report.build_report(non_cal, judge.rejudge(non_cal, SPECS)))


# ------------------------------------------------------------------ 不變式、重算與報告

def _raw(base, cand, spec_id="idle.cpu_ms_60s.s1", *, profile="auto", params="auto", **extra):
    raw = {"expect": [spec_id], "variants": ["host"], "limits": {},
           "metrics": [{"id": spec_id, "variant": "host", "base": [S(v).to_dict() for v in base],
                        "cand": [S(v).to_dict() for v in cand]}]}
    profile = auto_profile(spec_id) if profile == "auto" else profile
    if profile is not None:
        raw["metrics"][0]["profile"] = profile
    params = params_for(profile) if params == "auto" else params
    if params is not None:
        raw["metrics"][0]["params"] = params
    raw.update(extra)
    return raw


def test_invariants_catch_forged_rows():
    good = judge.rejudge(_raw([1440.0] * 3, [14.0] * 3), SPECS)
    assert judge.invariant_violations(good) == []
    forged = good[0].to_dict() | {"verdict": judge.VERDICT_ACHIEVED, "ratio": 5.0}
    assert judge.invariant_violations([forged])
    voided = good[0].to_dict() | {"verdict": judge.VERDICT_INVALID, "ratio": 3.0}
    assert judge.invariant_violations([voided])
    with pytest.raises(AssertionError):
        judge.check_invariants([forged])


def test_rejudge_ignores_hand_edited_verdicts():
    raw = _raw([1440.0] * 3, [1000.0] * 3)  # 實際只有 1.44 倍
    raw["rows"] = [{"id": "idle.cpu_ms_60s.s1", "verdict": judge.VERDICT_ACHIEVED, "ratio": 500.0}]
    raw["metrics"][0]["verdict"] = judge.VERDICT_ACHIEVED
    rows = judge.rejudge(raw, SPECS)
    assert [r.verdict for r in rows] == [judge.VERDICT_MISSED]
    assert rows[0].ratio == pytest.approx(1.44)


def test_rejudge_resets_hand_relaxed_limits_for_product_runs():
    raw = _raw([1440.0] * 3, [14.0] * 3)
    raw["limits"] = {"load_max": 99.0}
    for m in raw["metrics"][0]["base"] + raw["metrics"][0]["cand"]:
        m["load"] = [12.0]
    assert judge.rejudge(raw, SPECS)[0].verdict == judge.VERDICT_INVALID


def test_rejudge_marks_expected_but_missing_rows_insufficient():
    raw = {"expect": ["idle.cpu_ms_60s.s1", "idle.cpu_ms_60s.s4"], "variants": ["host", "pidns"], "metrics": [
        {"id": "idle.cpu_ms_60s.s1", "variant": "host", "profile": "long", "params": params_for("long"),
         "base": [S(1440.0).to_dict()] * 3, "cand": [S(14.0).to_dict()] * 3}]}
    rows = {(r.id, r.variant): r for r in judge.rejudge(raw, SPECS)}
    assert rows[("idle.cpu_ms_60s.s1", "host")].verdict == judge.VERDICT_ACHIEVED
    assert rows[("idle.cpu_ms_60s.s1", "pidns")].verdict == judge.VERDICT_INSUFFICIENT
    assert rows[("idle.cpu_ms_60s.s4", "host")].verdict == judge.VERDICT_INSUFFICIENT
    assert all(r.ratio is None for k, r in rows.items() if k != ("idle.cpu_ms_60s.s1", "host"))


def test_void_reason_voids_every_row():
    rows = judge.rejudge(_raw([1440.0] * 3, [14.0] * 3, void_reason="量測期間受測執行檔被改動"), SPECS)
    assert [r.verdict for r in rows] == [judge.VERDICT_INVALID] and rows[0].ratio is None


def test_report_json_and_markdown_contract(tmp_path):
    raw = _raw([1440.0] * 3, [14.0] * 3)
    raw["meta"] = {"host": {"hostname": "h", "system": "Linux", "release": "r", "cpu_count": 4},
                   "commit": {"commit": "abc", "dirty": False},
                   "artifacts": {"base": {"serialwrapd": {"sha256": "a" * 64, "verified": True}},
                                 "cand": {"serialwrapd": {"sha256": "b" * 64, "verified": False}}}}
    raw["limits"] = {"load_max": 4.0, "baseline_spread_max": 0.1, "proc_diff_max": 0.1, "min_rounds": 3}
    rep = report.build_report(raw, judge.rejudge(raw, SPECS))
    jp, mp = report.write_report(tmp_path, "t", rep)
    data = json.loads(jp.read_text(encoding="utf-8"))
    assert data["meta"]["host"]["hostname"] == "h" and data["meta"]["commit"]["commit"] == "abc"
    assert data["meta"]["artifacts"]["base"]["serialwrapd"]["sha256"] == "a" * 64
    assert data["metrics"][0]["base"][0]["load"] == [1.0]  # load 紀錄隨原始輪次輸出
    md = mp.read_text(encoding="utf-8")
    header = [l for l in md.splitlines() if l.startswith("| 指標")][0]
    for col in ("基準", "候選", "倍數", "擁有者目標", "本版門檻", "判定"):
        assert col in header
    assert "僅記錄，未核對期望值" in md and "已核對期望值" in md


def test_markdown_never_shows_multiple_for_invalid_or_insufficient():
    raw = _raw([1440.0] * 3, [14.0] * 3)
    raw["metrics"][0]["cand"][1]["load"] = [9.0]
    rep = report.build_report(raw, judge.rejudge(raw, SPECS))
    md = report.render_markdown(rep)
    line = [l for l in md.splitlines() if "idle.cpu_ms_60s.s1" in l and l.startswith("|")][0]
    assert "INVALID" in line and "×" not in line.split("|")[5]
    assert "達標" not in md.split("## 量測結果")[1].split("## 規則")[0].replace("達標＝", "")


def test_report_refuses_to_write_forged_rows(tmp_path):
    rows = judge.rejudge(_raw([1440.0] * 3, [1000.0] * 3), SPECS)
    rep = report.build_report(_raw([1440.0] * 3, [1000.0] * 3), rows)
    rep["rows"][0]["verdict"] = judge.VERDICT_ACHIEVED
    with pytest.raises(AssertionError):
        report.write_report(tmp_path, "bad", rep)
    assert list(tmp_path.iterdir()) == []


def test_merge_raw_later_part_overrides():
    a, b = _raw([1440.0] * 3, [14.0] * 3), _raw([1440.0] * 3, [28.0] * 3)
    merged = report.merge_raw([a, b])
    assert len(merged["metrics"]) == 1 and merged["metrics"][0]["cand"][0]["value"] == 28.0


# ------------------------------------------------------------------ 指標表

def test_metrics_table_is_consistent_with_plan():
    assert len(SPECS) >= 55
    for s in SPECS.values():
        assert s.owner_target in (10, 100, None), s.id
        assert s.threshold.text and s.scenario and s.subcommand, s.id
        if s.id.startswith("guard.") or s.id in ("command.total_p50_ms", "mgmt.setup_installed_ms"):
            assert s.owner_target is None, s.id
        elif s.subcommand in ("size",) or s.id.startswith("memory."):
            assert s.owner_target == 10, s.id
        else:
            assert s.owner_target == 100, s.id
        assert (s.threshold.kind == "publish") == (s.threshold.value is None), s.id
    spot = {"size.linux_daemon_bytes": 5_067_526, "size.linux_cli_bytes": 3_610_910, "size.win_daemon_bytes": 5_068_700,
            "size.win_cli_bytes": 3_623_257, "idle.cpu_ms_60s.s1": 14.4, "wal.tail50_p50_ms": 3, "wal.startup_ms": 50,
            "memory.wal_range_peak_delta_kb": 2048, "memory.anon_kb.ready8": 4950, "mixed.cpu_ms_per_min": 200}
    for k, v in spot.items():
        assert SPECS[k].threshold.value == v, k
    assert SPECS["guard.rx_fullspeed_cpu_ms_per_mb"].threshold.value == 1.1


def test_scenarios_cover_every_metric_and_exist_in_worker_source():
    names = {s.scenario for s in SPECS.values()}
    assert "size" in names
    src = (PKG / "scenarios.py").read_text(encoding="utf-8")
    registered = set(re.findall(r'^@scenario\("([a-z0-9_]+)"\)', src, re.M))
    assert names - {"size"} <= registered, sorted(names - {"size"} - registered)
    produced = set(re.findall(r'\bmid\("([a-z0-9_.]+)"\)', src))
    assert produced <= set(SPECS), sorted(produced - set(SPECS))
    assert {s.id for s in SPECS.values() if s.subcommand != "size"} <= produced


def test_pidns_rows_are_exactly_the_idle_and_scan_family():
    pid = {s.id for s in SPECS.values() if s.pidns}
    assert all(i.startswith(("idle.", "rpc.session_list", "rpc.health_status", "cli.daemon_status", "startup.ready")) for i in pid)
    assert {"idle.cpu_ms_60s.s8", "rpc.health_status_p50_ms.s8", "cli.daemon_status_p50_ms.s8"} <= pid
    assert "wal.tail50_p50_ms" not in pid


# ------------------------------------------------------------------ 雜湊

def _bins(tmp_path, name, payload=b"x"):
    d = tmp_path / name
    d.mkdir()
    for n, extra in (("serialwrapd", b"d"), ("serialwrap", b"c")):
        p = d / n
        p.write_bytes(payload + extra)
        p.chmod(0o755)
    return d


def _sha(d, n):
    return identity.sha256_file(d / n)


def test_pinned_052_hashes_present_and_well_formed():
    pin = identity.pinned("0.5.2")
    assert set(pin) == {"serialwrapd", "serialwrap"}
    assert pin["serialwrapd"].startswith("aec89de8") and pin["serialwrap"].startswith("f10bce55")
    assert all(re.fullmatch(r"[0-9a-f]{64}", v) for v in pin.values())
    with pytest.raises(identity.HashMismatch):
        identity.pinned("9.9.9")


def test_verify_dir_rejects_mismatch_missing_and_bad_expect(tmp_path):
    d = _bins(tmp_path, "b")
    info = identity.verify_dir("基準", d, {"serialwrapd": _sha(d, "serialwrapd")})
    assert info["serialwrapd"]["verified"] is True and info["serialwrap"]["verified"] is False
    with pytest.raises(identity.HashMismatch, match="雜湊不符"):
        identity.verify_dir("基準", d, {"serialwrap": "0" * 64})
    (d / "serialwrap").unlink()
    with pytest.raises(identity.HashMismatch, match="找不到"):
        identity.verify_dir("基準", d, None)
    with pytest.raises(identity.HashMismatch):
        identity.parse_expect(["serialwrapd=xyz"])
    with pytest.raises(identity.HashMismatch):
        identity.parse_expect(["other=" + "0" * 64])


def test_recheck_detects_modified_binary(tmp_path):
    d = _bins(tmp_path, "b")
    info = identity.verify_dir("基準", d, None)
    assert identity.recheck(info) == []
    (d / "serialwrapd").write_bytes(b"changed")
    assert identity.recheck(info) == ["serialwrapd"]


# ------------------------------------------------------------------ 排程

def test_round_order_is_abba_interleaved():
    assert [schedule.round_order(i) for i in range(4)] == [
        ("base", "cand"), ("cand", "base"), ("base", "cand"), ("cand", "base")]


def _result(**kw):
    return schedule.RunResult(values=kw.pop("values", {"idle.cpu_ms_60s.s1": 10.0}), load=kw.pop("load", [1.0]),
                              procs=kw.pop("procs", 600.0), **kw)


def test_collect_warms_up_both_sides_then_interleaves():
    calls = []

    def runner(side, variant, scenario, rnd, warm):
        calls.append((side, rnd, warm))
        return _result()

    entries, log = schedule.collect("idle_s1", ["idle.cpu_ms_60s.s1"], "host", 3, runner, load_fn=lambda: 1.0)
    assert calls[:2] == [("base", -1, True), ("cand", -1, True)]
    assert [c[:2] for c in calls[2:]] == [("base", 0), ("cand", 0), ("cand", 1), ("base", 1), ("base", 2), ("cand", 2)]
    assert len(entries[0]["base"]) == len(entries[0]["cand"]) == 3
    assert all(s["load"] == [1.0, 1.0, 1.0] for s in entries[0]["base"])  # 前後主機 load 併入
    assert log["order"][0] == "0:base"


def test_collect_turns_worker_exceptions_into_missing_rounds():
    def runner(side, variant, scenario, rnd, warm):
        if side == "cand" and rnd == 1:
            raise RuntimeError("daemon 起不來")
        return _result()

    entries, log = schedule.collect("idle_s1", ["idle.cpu_ms_60s.s1"], "host", 3, runner, load_fn=lambda: 1.0, warmup=False)
    cand = entries[0]["cand"]
    assert cand[1]["error"] and "daemon 起不來" in cand[1]["error"] and cand[1]["value"] is None
    raw = {"expect": ["idle.cpu_ms_60s.s1"], "variants": ["host"], "metrics": entries}
    assert judge.rejudge(raw, SPECS)[0].verdict == judge.VERDICT_INSUFFICIENT


def test_collect_preserves_raw_idle_counters_with_round_and_side():
    def runner(side, variant, scenario, rnd, warm):
        return _result(extras={"idle_sample": {"start": {"t": rnd}, "wake_per_s": None if side == "cand" else 0.5}})

    _, log = schedule.collect("idle_conn4", ["idle.cpu_ms_60s.s1"], "host", 2, runner,
                              load_fn=lambda: 1.0, warmup=False)
    samples = log["samples"]
    assert [(s["round"], s["side"]) for s in samples] == [(0, "base"), (0, "cand"), (1, "cand"), (1, "base")]
    assert samples[0]["extras"]["idle_sample"]["start"] == {"t": 0}
    assert samples[1]["extras"]["idle_sample"]["wake_per_s"] is None


def test_collect_uses_the_workers_reason_when_a_metric_is_withheld():
    def runner(side, variant, scenario, rnd, warm):
        return schedule.RunResult(values={"a": 1.0, "b": None}, load=[1.0], procs=600.0,
                                  extras={"unreported": {"b": "窗內有執行緒結束"}})

    entries, _ = schedule.collect("sc", ["a", "b"], "host", 2, runner, load_fn=lambda: 1.0, warmup=False)
    by = {e["id"]: e for e in entries}
    assert all(x["error"] is None for x in by["a"]["base"])
    assert all(x["value"] is None and "窗內有執行緒結束" in x["error"] for x in by["b"]["base"] + by["b"]["cand"])


def test_collect_flags_metric_not_reported_by_worker():
    def runner(side, variant, scenario, rnd, warm):
        return _result(values={})

    entries, _ = schedule.collect("s", ["idle.cpu_ms_60s.s1"], "host", 3, runner, load_fn=lambda: 1.0, warmup=False)
    assert all(s["error"] for s in entries[0]["base"])


def test_wait_for_quiet_is_bounded_and_honest():
    clock = {"t": 0.0}
    loads = iter([9.0, 9.0, 3.0])

    def sleep(s):
        clock["t"] += s

    ok, cur = schedule.wait_for_quiet(4.0, 100, load_fn=lambda: next(loads), sleep_fn=sleep, now_fn=lambda: clock["t"], poll_s=5)
    assert ok and cur == 3.0 and clock["t"] == 10
    clock["t"] = 0.0
    ok, cur = schedule.wait_for_quiet(4.0, 12, load_fn=lambda: 9.0, sleep_fn=sleep, now_fn=lambda: clock["t"], poll_s=5)
    assert not ok and cur == 9.0 and clock["t"] == 12  # 等不到就停，不放寬
    assert schedule.wait_for_quiet(4.0, 10, load_fn=lambda: None, sleep_fn=sleep)[0] is False


# ------------------------------------------------------------------ 隔離

def test_build_env_is_hermetic(tmp_path, monkeypatch):
    monkeypatch.setenv("SERIALWRAP_CONFIG_DIR", "/real/config")
    monkeypatch.setenv("HOME", "/real/home")
    root = "/tmp/sw.testroot"
    env = isolation.build_env(root)
    assert "SERIALWRAP_ENDPOINT" not in env and env["SERIALWRAP_CONFIG_DIR"] == f"{root}/cfg"
    for k, v in env.items():
        if k.startswith(("SERIALWRAP_", "XDG_")) or k in ("HOME", "TMPDIR"):
            assert v.startswith(str(root) + "/"), k
    assert env["PATH"].split(":")[0] == f"{root}/stub" and "/mnt" not in env["PATH"]
    isolation.assert_inside(root, env)


def test_assert_inside_refuses_paths_outside_the_sandbox():
    root = "/tmp/sw.testroot"
    env = isolation.build_env(root)
    isolation.assert_inside(root, env)  # 對照：原樣可過，下面每一格才是因為那一處越界而被拒
    for k, v in (("SERIALWRAP_WAL_DIR", "/var/lib/real"), ("HOME", "/srv/someone"), ("XDG_STATE_HOME", "/tmp/sw.testrootx/xs")):
        with pytest.raises(RuntimeError):
            isolation.assert_inside(root, {**env, k: v})
    with pytest.raises(RuntimeError):
        isolation.assert_inside(root, {**env, "PATH": "/mnt/c/Windows:" + env["PATH"]})
    with pytest.raises(RuntimeError):
        isolation.assert_inside(root, env, extra_paths=["/run/user/1000/serialwrap.sock"])
    with pytest.raises(RuntimeError):
        isolation.assert_inside("/srv/x/sw.root", env)
    assert not isolation.is_sandbox_root("/tmp/other")
    assert not isolation.is_sandbox_root("/tmp/sw.")
    # 非 POSIX 只整理字面：不加磁碟機代號，`..` 仍會被算出沙箱外
    assert isolation.canonical(root, posix=False) == root
    assert isolation.canonical(f"{root}/../other", posix=False) == "/tmp/other"


# ------------------------------------------------------------------ size 子命令與 size-gate

def test_sizing_tree_pack_and_counter(tmp_path):
    (tmp_path / "a").mkdir()
    (tmp_path / "a" / "f").write_bytes(b"a" * 1000)
    (tmp_path / "g").write_bytes(b"b" * 500)
    os.symlink(tmp_path / "g", tmp_path / "ln")
    assert sizing.tree_bytes(tmp_path) == 1500  # 連結不重複計算
    gz1, gz2 = sizing.pack_size(tmp_path, "gzip"), sizing.pack_size(tmp_path, "gzip")
    assert gz1 == gz2 and 0 < gz1 < 1500  # 決定性
    assert sizing.pack_size(tmp_path, "xz") > 0 and sizing.zip_size(tmp_path) > 0
    with pytest.raises(ValueError):
        sizing.pack_size(tmp_path, "zstd")


def _metrics_file(tmp_path, thr=100, ref=1000):
    p = tmp_path / "metrics.json"
    p.write_text(json.dumps({"schema": 1, "metrics": [{
        "id": "size.linux_daemon_bytes", "title": "d", "unit": "bytes", "subcommand": "size", "scenario": "size",
        "owner_target": 10, "threshold": {"kind": "abs_max", "value": thr, "text": f"≤{thr}"}, "ref_base": ref,
        "deterministic": True, "pidns": False}]}), encoding="utf-8")
    return p


def _measure_args(tmp_path, base, cand, *extra, sub="size"):
    if not (tmp_path / "metrics.json").exists():
        _metrics_file(tmp_path)
    return [sub, "--base-bin", str(base), "--cand-bin", str(cand), "--out", str(tmp_path / "out"),
            "--base-sha256", f"serialwrapd={_sha(base, 'serialwrapd')}", "--base-sha256", f"serialwrap={_sha(base, 'serialwrap')}",
            "--metrics", str(tmp_path / "metrics.json"), "--stem", "t", *extra]


def _deps(runner, **kw):
    kw.setdefault("load_fn", lambda: 1.0)  # 不讀真實主機 load：本機可能很忙
    return cli.Deps(runner=runner, **kw)


def _boom_runner(*a, **k):
    raise AssertionError("runner 不該被呼叫")


def _report_rows(tmp_path):
    return {(r["id"], r["variant"]): r for r in json.loads((tmp_path / "out" / "t.json").read_text(encoding="utf-8"))["rows"]}


def test_cli_size_product_verdict_from_real_file_sizes(tmp_path):
    base = _bins(tmp_path, "base", b"x" * 999)   # serialwrapd = 1000 bytes
    cand = _bins(tmp_path, "cand", b"y" * 89)    # serialwrapd = 90 bytes → 11.1 倍
    rc = cli.main(_measure_args(tmp_path, base, cand), cli.Deps(runner=_boom_runner, stripper=None, metrics_trusted=True),
                  out=lambda m: None)
    assert rc == 0
    row = _report_rows(tmp_path)[("size.linux_daemon_bytes", "host")]
    assert row["verdict"] == judge.VERDICT_ACHIEVED and row["ratio"] == pytest.approx(1000 / 90)
    cand2 = _bins(tmp_path, "cand2", b"y" * 100)  # 101 bytes > 100
    cli.main(_measure_args(tmp_path, base, cand2), cli.Deps(runner=_boom_runner, stripper=None, metrics_trusted=True),
             out=lambda m: None)
    assert _report_rows(tmp_path)[("size.linux_daemon_bytes", "host")]["verdict"] == judge.VERDICT_MISSED


def test_cli_custom_baseline_label_accepts_complete_explicit_hashes(tmp_path):
    base, cand = _bins(tmp_path, "base"), _bins(tmp_path, "cand", b"z")
    argv = _measure_args(tmp_path, base, cand, "--base-label", "707226f95")
    rc = cli.main(argv, cli.Deps(runner=_boom_runner, stripper=None), out=lambda m: None)
    assert rc == 0
    meta = json.loads((tmp_path / "out" / "t.json").read_text(encoding="utf-8"))["meta"]
    assert meta["base_label"] == "707226f95"
    assert all(info["verified"] for info in meta["artifacts"]["base"].values())


@pytest.mark.parametrize("incomplete", [False, True])
def test_cli_custom_baseline_label_still_refuses_missing_or_wrong_hashes(tmp_path, incomplete):
    base, cand = _bins(tmp_path, "base"), _bins(tmp_path, "cand", b"z")
    argv = _measure_args(tmp_path, base, cand, "--base-label", "707226f95")
    idx = argv.index("--base-sha256")
    if incomplete:
        del argv[idx:idx + 2]
    else:
        argv[idx + 1] = "serialwrapd=" + "0" * 64
    errs = []
    assert cli.main(argv, cli.Deps(runner=_boom_runner), out=lambda m: None, err=errs.append) == cli.RC_HASH
    assert errs
    assert not (tmp_path / "out").exists()


def test_cli_size_self_comparison_is_calibration_with_ratio_one(tmp_path):
    base = _bins(tmp_path, "base", b"x" * 999)
    rc = cli.main(_measure_args(tmp_path, base, base), cli.Deps(runner=_boom_runner, stripper=None), out=lambda m: None)
    assert rc == 0
    row = _report_rows(tmp_path)[("size.linux_daemon_bytes", "host")]
    assert row["verdict"] == judge.VERDICT_CALIBRATION and row["ratio"] == 1.0 and row["calibration"]["bias_ok"]
    assert json.loads((tmp_path / "out" / "t.json").read_text(encoding="utf-8"))["calibration"] is True


def test_cli_size_stripper_rows_and_missing_artifacts(tmp_path):
    base = _bins(tmp_path, "base", b"x" * 999)
    cand = _bins(tmp_path, "cand", b"y" * 89)
    mf = tmp_path / "metrics.json"
    data = json.loads(_metrics_file(tmp_path).read_text(encoding="utf-8"))
    data["metrics"].append({**data["metrics"][0], "id": "size.linux_daemon_stripped_bytes",
                            "threshold": {"kind": "publish", "value": None, "text": "僅公布"}})
    data["metrics"].append({**data["metrics"][0], "id": "size.win_daemon_bytes"})
    mf.write_text(json.dumps(data), encoding="utf-8")
    cli.main(_measure_args(tmp_path, base, cand),
             cli.Deps(runner=_boom_runner, stripper=lambda p: p.stat().st_size // 2, metrics_trusted=True),
             out=lambda m: None)
    rows = _report_rows(tmp_path)
    assert rows[("size.linux_daemon_stripped_bytes", "host")]["ratio"] == pytest.approx(1000 / 90)
    miss = rows[("size.win_daemon_bytes", "host")]  # 沒給 Windows 產物：證據不足，不是省略
    assert miss["verdict"] == judge.VERDICT_INSUFFICIENT and miss["ratio"] is None


def test_cli_refuses_hash_mismatch_without_running_or_writing(tmp_path):
    base, cand = _bins(tmp_path, "base"), _bins(tmp_path, "cand", b"z")
    argv = _measure_args(tmp_path, base, cand, sub="idle")
    argv[argv.index("--base-sha256") + 1] = "serialwrapd=" + "0" * 64
    errs = []
    rc = cli.main(argv, cli.Deps(runner=_boom_runner), out=lambda m: None, err=errs.append)
    assert rc == cli.RC_HASH and "雜湊不符" in errs[0]
    assert not (tmp_path / "out").exists()
    # 候選給了期望值也同樣核對
    argv = _measure_args(tmp_path, base, cand, "--cand-sha256", "serialwrap=" + "1" * 64, sub="idle")
    assert cli.main(argv, cli.Deps(runner=_boom_runner), out=lambda m: None, err=errs.append) == cli.RC_HASH
    # 預設基準是內建 0.5.2 雜湊：任意檔案拒跑
    argv = ["idle", "--base-bin", str(base), "--cand-bin", str(cand), "--out", str(tmp_path / "out2")]
    assert cli.main(argv, cli.Deps(runner=_boom_runner), out=lambda m: None, err=errs.append) == cli.RC_HASH


def test_cli_relaxed_limits_refused_for_product_comparison(tmp_path):
    base, cand = _bins(tmp_path, "base"), _bins(tmp_path, "cand", b"z")
    errs = []
    rc = cli.main(_measure_args(tmp_path, base, cand, "--load-limit", "20", sub="idle"), cli.Deps(runner=_boom_runner),
                  out=lambda m: None, err=errs.append)
    assert rc == cli.RC_USAGE and "校準" in errs[0]
    assert not (tmp_path / "out").exists()


def _fake_runner(log=None, *, cand_factor=150.0, load=1.0, procs=600.0, mutate=None):
    by_scn: dict[str, list[str]] = {}
    for s in SPECS.values():
        by_scn.setdefault(s.scenario, []).append(s.id)

    def runner(side, variant, scenario, rnd, warm):
        if log is not None:
            log.append((side, variant, scenario, rnd, warm))
        if mutate and not warm:
            mutate(side, rnd)
        vals = {}
        for mid in by_scn[scenario]:
            ref = SPECS[mid].ref_base or 100.0
            vals[mid] = ref if side == "base" else ref / cand_factor
        return schedule.RunResult(values=vals, load=[load], procs=procs)

    return runner


def _idle_argv(tmp_path, base, cand, *extra):
    # 閒置列要有 25 分鐘連續量（--long）才能判定；假 runner 不真的等，所以測試可以直接用
    return _measure_args(tmp_path, base, cand, "--pidns", "host", "--long", *extra, sub="idle")


def _use_real_metrics(argv):
    i = argv.index("--metrics")
    return argv[:i] + argv[i + 2:]


def test_cli_idle_with_stand_in_runner_end_to_end(tmp_path):
    base, cand = _bins(tmp_path, "base"), _bins(tmp_path, "cand", b"z")
    log = []
    argv = _use_real_metrics(_idle_argv(tmp_path, base, cand))
    rc = cli.main(argv, _deps(_fake_runner(log)), out=lambda m: None)
    assert rc == 0
    rows = _report_rows(tmp_path)
    assert len(rows) == 10  # 4×(cpu＋喚醒)＋console1＋conn4
    assert {r["verdict"] for r in rows.values()} == {judge.VERDICT_ACHIEVED}
    assert all(r["rounds_base"] == r["rounds_cand"] == cli.DEFAULT_ROUNDS == 4 for r in rows.values())
    scenarios = [c[2] for c in log if not c[4]]
    assert scenarios[:8] == ["idle_s0"] * 8  # 一個 scenario 做完 8 次（4 輪×2 側）再換下一個
    first = [c for c in log if c[2] == "idle_s0"]
    assert not any(c[4] for c in first)  # --long：25 分鐘的量測不再多做整輪暖機
    assert [c[0] for c in first] == ["base", "cand", "cand", "base", "base", "cand", "cand", "base"]  # 兩組 ABBA


def test_cli_all_runs_every_scenario_and_covers_every_metric(tmp_path):
    base, cand = _bins(tmp_path, "base"), _bins(tmp_path, "cand", b"z")
    log = []
    argv = _use_real_metrics(_measure_args(tmp_path, base, cand, "--pidns", "host", sub="all"))
    assert cli.main(argv, _deps(_fake_runner(log), stripper=None), out=lambda m: None) == 0
    rows = _report_rows(tmp_path)
    assert {i for (i, _v) in rows} == set(SPECS), "all 必須讓每個登記的指標都有一列（沒資料的列也要在，判證據不足）"
    measured = {s.scenario for s in SPECS.values() if s.subcommand != "size"}
    assert {c[2] for c in log} == measured
    for scenario in measured:  # 每個 scenario 恰好 2 次暖機＋4 輪×2 側
        runs = [c for c in log if c[2] == scenario]
        assert sum(1 for c in runs if c[4]) == 2 and sum(1 for c in runs if not c[4]) == 8, scenario
    win = [r for (i, _v), r in rows.items() if i.startswith("size.win_")]
    assert win and {r["verdict"] for r in win} == {judge.VERDICT_INSUFFICIENT}  # 沒給 Windows 產物就是證據不足
    assert all(r["ratio"] is None for r in win)


def _wal_argv(tmp_path, base, cand, *extra):
    return _use_real_metrics(_measure_args(tmp_path, base, cand, "--pidns", "host", *extra, sub="wal"))


def test_quick_profile_data_never_yields_a_product_verdict(tmp_path):
    """--quick 的 WAL 只有 8 MiB，卻要套在「64 MiB WAL」的列上：再快也不得判達標／未達。"""
    base, cand = _bins(tmp_path, "base"), _bins(tmp_path, "cand", b"z")
    assert cli.main(_wal_argv(tmp_path, base, cand, "--quick"), _deps(_fake_runner(cand_factor=500.0)),
                    out=lambda m: None) == 0
    rows = _report_rows(tmp_path).values()
    assert {r["verdict"] for r in rows} == {judge.VERDICT_INSUFFICIENT}
    assert all(r["ratio"] is None and any("最短設定" in x for x in r["reasons"]) for r in rows)
    data = json.loads((tmp_path / "out" / "t.json").read_text(encoding="utf-8"))
    assert {m["profile"] for m in data["metrics"]} == {"quick"}
    # 重新判定（report）同樣不採信：換成 plan 限值也一樣
    assert cli.main(["report", str(tmp_path / "out" / "t.json"), "--plan-limits", "--out", str(tmp_path / "o2"),
                     "--stem", "r"], out=lambda m: None) == 0
    again = json.loads((tmp_path / "o2" / "r.json").read_text(encoding="utf-8"))["rows"]
    assert {r["verdict"] for r in again} == {judge.VERDICT_INSUFFICIENT}


def test_full_profile_wal_data_can_reach_a_verdict_and_quick_is_the_only_difference(tmp_path):
    base, cand = _bins(tmp_path, "base"), _bins(tmp_path, "cand", b"z")
    assert cli.main(_wal_argv(tmp_path, base, cand), _deps(_fake_runner(cand_factor=500.0)), out=lambda m: None) == 0
    assert {r["verdict"] for r in _report_rows(tmp_path).values()} == {judge.VERDICT_ACHIEVED}


def test_quick_calibration_still_reports_bias_but_claims_no_product_verdict(tmp_path):
    base = _bins(tmp_path, "base")
    argv = _wal_argv(tmp_path, base, base, "--quick", "--load-limit", "30")
    assert cli.main(argv, _deps(_fake_runner(cand_factor=1.0, load=12.0), load_fn=lambda: 12.0), out=lambda m: None) == 0
    assert {r["verdict"] for r in _report_rows(tmp_path).values()} == {judge.VERDICT_CALIBRATION}


def test_idle_rows_need_the_25_minute_run_before_any_product_verdict(tmp_path):
    base, cand = _bins(tmp_path, "base"), _bins(tmp_path, "cand", b"z")
    argv = _use_real_metrics(_measure_args(tmp_path, base, cand, "--pidns", "host", sub="idle"))  # 60 秒設定
    assert cli.main(argv, _deps(_fake_runner(cand_factor=500.0)), out=lambda m: None) == 0
    rows = _report_rows(tmp_path).values()
    assert {r["verdict"] for r in rows} == {judge.VERDICT_INSUFFICIENT}
    assert all(r["ratio"] is None and any("25 分鐘" in x for x in r["reasons"]) for r in rows)
    long_argv = _use_real_metrics(_measure_args(tmp_path, base, cand, "--pidns", "host", "--long", sub="idle"))
    log = []
    assert cli.main(long_argv, _deps(_fake_runner(log, cand_factor=500.0)), out=lambda m: None) == 0
    assert {r["verdict"] for r in _report_rows(tmp_path).values()} == {judge.VERDICT_ACHIEVED}
    data = json.loads((tmp_path / "out" / "t.json").read_text(encoding="utf-8"))
    assert data["meta"]["params"]["idle_duration"] == cli.LONG_IDLE_S == 1500
    assert not any(c[4] for c in log), "25 分鐘的量測不再多做整輪暖機（worker 內仍有暖機秒數）"


def test_long_flag_only_lengthens_idle_and_does_not_upgrade_other_subcommands(tmp_path):
    base, cand = _bins(tmp_path, "base"), _bins(tmp_path, "cand", b"z")
    argv = _wal_argv(tmp_path, base, cand, "--long")
    assert cli.main(argv, _deps(_fake_runner(cand_factor=500.0)), out=lambda m: None) == 0
    data = json.loads((tmp_path / "out" / "t.json").read_text(encoding="utf-8"))
    assert {m["profile"] for m in data["metrics"]} == {"full"}


def test_quick_and_long_together_are_refused(tmp_path):
    base, cand = _bins(tmp_path, "base"), _bins(tmp_path, "cand", b"z")
    errs = []
    argv = _use_real_metrics(_measure_args(tmp_path, base, cand, "--quick", "--long", sub="idle"))
    assert cli.main(argv, _deps(_boom_runner), out=lambda m: None, err=errs.append) == cli.RC_USAGE and errs


def test_custom_metrics_table_cannot_produce_a_product_verdict(tmp_path):
    base = _bins(tmp_path, "base", b"x" * 999)
    cand = _bins(tmp_path, "cand", b"y" * 500)  # 只有 2 倍；自訂表把擁有者目標調成 1 倍、門檻放寬
    _metrics_file(tmp_path, thr=10_000)
    data = json.loads((tmp_path / "metrics.json").read_text(encoding="utf-8"))
    data["metrics"][0]["owner_target"] = 1
    (tmp_path / "metrics.json").write_text(json.dumps(data), encoding="utf-8")
    assert cli.main(_measure_args(tmp_path, base, cand), cli.Deps(runner=_boom_runner, stripper=None),
                    out=lambda m: None) == 0
    row = _report_rows(tmp_path)[("size.linux_daemon_bytes", "host")]
    assert row["verdict"] == judge.VERDICT_INSUFFICIENT and row["ratio"] is None
    assert any("指標表" in x for x in row["reasons"])
    raw = json.loads((tmp_path / "out" / "t.json").read_text(encoding="utf-8"))
    assert raw["metrics_canonical"] is False and len(raw["metrics_sha256"]) == 64
    # 校準不產生產品判定，所以自訂表不影響
    assert judge.load_specs().canonical is True


def test_metrics_table_hash_mismatch_between_data_and_judge_is_insufficient():
    raw = _raw([1440.0] * 3, [14.0] * 3, metrics_sha256="0" * 64)
    raw["metrics"][0]["profile"] = "long"
    rows = judge.rejudge(raw, SPECS)
    assert rows[0].verdict == judge.VERDICT_INSUFFICIENT and any("指標表" in x for x in rows[0].reasons)
    raw["metrics_sha256"] = SPECS.sha256
    assert judge.rejudge(raw, SPECS)[0].verdict == judge.VERDICT_ACHIEVED


def test_only_limits_the_scenarios_and_reports_the_rest_as_not_measured(tmp_path):
    base, cand = _bins(tmp_path, "base"), _bins(tmp_path, "cand", b"z")
    log = []
    argv = _use_real_metrics(_measure_args(tmp_path, base, cand, "--pidns", "host", "--long", "--only", "idle_s8,idle_s1",
                                           sub="idle"))
    assert cli.main(argv, _deps(_fake_runner(log, cand_factor=500.0)), out=lambda m: None) == 0
    assert {c[2] for c in log} == {"idle_s8", "idle_s1"}
    rows = _report_rows(tmp_path)
    assert rows[("idle.cpu_ms_60s.s8", "host")]["verdict"] == judge.VERDICT_ACHIEVED
    skipped = rows[("idle.cpu_ms_60s.s0", "host")]
    assert skipped["verdict"] == judge.VERDICT_INSUFFICIENT and any("未量測" in x for x in skipped["reasons"])
    errs = []
    bad = _use_real_metrics(_measure_args(tmp_path, base, cand, "--only", "idle_s99", sub="idle"))
    assert cli.main(bad, _deps(_boom_runner), out=lambda m: None, err=errs.append) == cli.RC_USAGE and errs


def test_commit_is_recorded_at_start_and_end_and_a_change_is_flagged(tmp_path, monkeypatch):
    base, cand = _bins(tmp_path, "base"), _bins(tmp_path, "cand", b"z")
    calls = []

    def fake_commit(_root):
        calls.append(1)
        return {"commit": "a" * 40 if len(calls) == 1 else "b" * 40, "dirty": len(calls) == 1}

    monkeypatch.setattr(cli.identity, "commit_info", fake_commit)
    assert cli.main(_wal_argv(tmp_path, base, cand), _deps(_fake_runner()), out=lambda m: None) == 0
    data = json.loads((tmp_path / "out" / "t.json").read_text(encoding="utf-8"))
    meta = data["meta"]
    assert meta["commit"]["commit"] == "a" * 40 and meta["commit_end"]["commit"] == "b" * 40
    assert meta["commit_changed"] is True
    md = (tmp_path / "out" / "t.md").read_text(encoding="utf-8")
    assert "量測期間 commit 變動" in md and "a" * 12 in md and "b" * 12 in md


def test_default_rounds_keep_first_and_second_position_balanced():
    """校準實測：同一對裡後跑的一側系統性較慢；奇數輪的 ABBA 讓某一側多先跑一次，倍數會因此偏離 1.0。"""
    assert cli.DEFAULT_ROUNDS >= judge.PLAN_LIMITS.min_rounds
    assert cli.DEFAULT_ROUNDS % 2 == 0
    args = cli.build_parser().parse_args(["wal", "--base-bin", "a", "--cand-bin", "b"])
    assert args.rounds == cli.DEFAULT_ROUNDS
    firsts = [schedule.round_order(i)[0] for i in range(cli.DEFAULT_ROUNDS)]
    assert firsts.count("base") == firsts.count("cand")
    odd = [schedule.round_order(i)[0] for i in range(3)]
    assert odd.count("base") != odd.count("cand")  # 這就是預設不用 3 輪的原因


def test_odd_round_count_is_flagged_as_not_position_balanced(tmp_path):
    base, cand = _bins(tmp_path, "base"), _bins(tmp_path, "cand", b"z")
    assert cli.main(_wal_argv(tmp_path, base, cand, "--rounds", "3"), _deps(_fake_runner()), out=lambda m: None) == 0
    data = json.loads((tmp_path / "out" / "t.json").read_text(encoding="utf-8"))
    assert data["meta"]["order_balanced"] is False
    assert "輪數為奇數" in (tmp_path / "out" / "t.md").read_text(encoding="utf-8")
    assert cli.main(_wal_argv(tmp_path, base, cand), _deps(_fake_runner()), out=lambda m: None) == 0
    data = json.loads((tmp_path / "out" / "t.json").read_text(encoding="utf-8"))
    assert data["meta"]["order_balanced"] is True
    assert "輪數為奇數" not in (tmp_path / "out" / "t.md").read_text(encoding="utf-8")


def test_cli_two_rounds_yield_insufficient_evidence(tmp_path):
    base, cand = _bins(tmp_path, "base"), _bins(tmp_path, "cand", b"z")
    argv = _use_real_metrics(_idle_argv(tmp_path, base, cand, "--rounds", "2"))
    assert cli.main(argv, _deps(_fake_runner()), out=lambda m: None) == 0
    rows = _report_rows(tmp_path).values()
    assert {r["verdict"] for r in rows} == {judge.VERDICT_INSUFFICIENT} and all(r["ratio"] is None for r in rows)


def test_cli_high_load_on_this_host_is_invalid_not_achieved(tmp_path):
    base, cand = _bins(tmp_path, "base"), _bins(tmp_path, "cand", b"z")
    argv = _use_real_metrics(_idle_argv(tmp_path, base, cand))
    cli.main(argv, _deps(_fake_runner(load=12.0), load_fn=lambda: 12.0), out=lambda m: None)
    rows = _report_rows(tmp_path).values()
    assert {r["verdict"] for r in rows} == {judge.VERDICT_INVALID} and all(r["ratio"] is None for r in rows)


def test_cli_calibration_allows_relaxed_limits_and_report_replays_plan_limits(tmp_path):
    base = _bins(tmp_path, "base")
    argv = _use_real_metrics(_idle_argv(tmp_path, base, base, "--load-limit", "30"))
    rc = cli.main(argv, _deps(_fake_runner(cand_factor=1.0, load=12.0), load_fn=lambda: 12.0), out=lambda m: None)
    assert rc == 0
    rows = _report_rows(tmp_path).values()
    assert {r["verdict"] for r in rows} == {judge.VERDICT_CALIBRATION}
    assert all(r["ratio"] == 1.0 and r["calibration"]["bias_ok"] for r in rows)
    out = []
    assert cli.main(["report", str(tmp_path / "out" / "t.json"), "--plan-limits", "--out", str(tmp_path / "out2"),
                     "--stem", "plan"], out=out.append) == 0
    plan = json.loads((tmp_path / "out2" / "plan.json").read_text(encoding="utf-8"))["rows"]
    assert {r["verdict"] for r in plan} == {judge.VERDICT_INVALID} and all(r["ratio"] is None for r in plan)


def test_cli_binary_modified_during_run_voids_everything(tmp_path):
    base, cand = _bins(tmp_path, "base"), _bins(tmp_path, "cand", b"z")

    def mutate(side, rnd):
        if side == "cand" and rnd == 1:
            (cand / "serialwrapd").write_bytes(b"swapped-while-running")

    argv = _use_real_metrics(_idle_argv(tmp_path, base, cand))
    cli.main(argv, _deps(_fake_runner(mutate=mutate)), out=lambda m: None)
    rows = _report_rows(tmp_path).values()
    assert {r["verdict"] for r in rows} == {judge.VERDICT_INVALID}
    assert any("被改動" in x for r in rows for x in r["reasons"])


def test_cli_pidns_unavailable_yields_insufficient_pidns_rows(tmp_path):
    base, cand = _bins(tmp_path, "base"), _bins(tmp_path, "cand", b"z")
    argv = [a for a in _use_real_metrics(_idle_argv(tmp_path, base, cand)) if a not in ("--pidns", "host")] + ["--pidns", "both"]
    cli.main(argv, _deps(_fake_runner(), pidns_ok=lambda: False), out=lambda m: None)
    rows = _report_rows(tmp_path)
    assert rows[("idle.cpu_ms_60s.s1", "host")]["verdict"] == judge.VERDICT_ACHIEVED
    assert rows[("idle.cpu_ms_60s.s1", "pidns")]["verdict"] == judge.VERDICT_INSUFFICIENT
    assert ("idle.cpu_ms_60s.console1", "pidns") in rows


def test_cli_report_recomputes_from_raw_even_if_file_was_edited(tmp_path):
    base, cand = _bins(tmp_path, "base"), _bins(tmp_path, "cand", b"z")
    argv = _use_real_metrics(_idle_argv(tmp_path, base, cand))
    cli.main(argv, _deps(_fake_runner(cand_factor=1.2)), out=lambda m: None)
    path = tmp_path / "out" / "t.json"
    data = json.loads(path.read_text(encoding="utf-8"))
    assert {r["verdict"] for r in data["rows"]} == {judge.VERDICT_MISSED}
    for r in data["rows"]:
        r["verdict"], r["ratio"] = judge.VERDICT_ACHIEVED, 500.0
    path.write_text(json.dumps(data), encoding="utf-8")
    assert cli.main(["report", str(path), "--out", str(tmp_path / "out3"), "--stem", "r"], out=lambda m: None) == 0
    again = json.loads((tmp_path / "out3" / "r.json").read_text(encoding="utf-8"))["rows"]
    assert {r["verdict"] for r in again} == {judge.VERDICT_MISSED}
    assert "達標" not in (tmp_path / "out3" / "r.md").read_text(encoding="utf-8").split("## 量測結果")[1].split("## 規則")[0]


# ------------------------------------------------------------------ CI 體積上限

def _gate_bin(tmp_path, d, daemon=6000, cli_=3000):
    b = tmp_path / d
    b.mkdir()
    (b / "serialwrapd").write_bytes(b"d" * daemon)
    (b / "serialwrap").write_bytes(b"c" * cli_)
    return b


def _gate_cfg(tmp_path, mode):
    p = tmp_path / f"limits-{mode}.json"
    p.write_text(json.dumps({"schema": 1, "mode": mode, "strip_cmd": ["strip"],
                             "limits": {"linux": {"serialwrapd": 5000, "serialwrap": 4000}}}), encoding="utf-8")
    return p


def _sizer(p, cmd):
    return p.stat().st_size


def test_size_gate_config_is_warn_only_for_now_and_has_plan_limits():
    cfg = size_gate.load_config()
    # 保留凍結的案例名稱；E9 體積達標後，實際設定必須以非零結束碼拒絕超限。
    assert cfg["mode"] == "fail"
    assert cfg["limits"]["linux"] == {"serialwrapd": 5_067_526, "serialwrap": 3_610_910}
    assert cfg["limits"]["windows"] == {"serialwrapd.exe": 5_068_700, "serialwrap.exe": 3_623_257}


def test_size_gate_warn_mode_warns_and_exits_zero(tmp_path):
    lines = []
    rc = size_gate.run(_gate_bin(tmp_path, "b"), config_path=_gate_cfg(tmp_path, "warn"), sizer=_sizer, out=lines.append)
    assert rc == size_gate.EXIT_OK
    warn = [l for l in lines if l.startswith("::warning")]
    assert len(warn) == 1 and "serialwrapd" in warn[0] and "E4 定案前只警告" in warn[0]
    assert any("serialwrap：" in l and "未超限" in l for l in lines)


def test_size_gate_fail_mode_exits_nonzero_only_when_over(tmp_path):
    cfg = _gate_cfg(tmp_path, "fail")
    lines = []
    assert size_gate.run(_gate_bin(tmp_path, "b"), config_path=cfg, sizer=_sizer, out=lines.append) == size_gate.EXIT_OVER_LIMIT
    assert any(l.startswith("::error") for l in lines)
    assert size_gate.run(_gate_bin(tmp_path, "ok", 4000, 3000), config_path=cfg, sizer=_sizer, out=lambda m: None) == size_gate.EXIT_OK


def test_size_gate_infrastructure_errors_fail_in_every_mode(tmp_path):
    for mode in ("warn", "fail"):
        cfg = _gate_cfg(tmp_path, mode)
        empty = tmp_path / f"empty-{mode}"
        empty.mkdir()
        assert size_gate.run(empty, config_path=cfg, sizer=_sizer, out=lambda m: None) == size_gate.EXIT_ERROR

        def boom(p, cmd):
            raise OSError("strip 不存在")

        assert size_gate.run(_gate_bin(tmp_path, f"b-{mode}"), config_path=cfg, sizer=boom, out=lambda m: None) == size_gate.EXIT_ERROR
    bad = tmp_path / "bad.json"
    bad.write_text(json.dumps({"mode": "off", "strip_cmd": ["strip"], "limits": {}}))
    with pytest.raises(ValueError):
        size_gate.load_config(bad)


def test_size_gate_strips_a_copy_never_the_bundle(tmp_path):
    seen = []

    def sizer(p, cmd):
        seen.append(p)
        return 1

    b = _gate_bin(tmp_path, "b")
    before = {n: (b / n).read_bytes() for n in ("serialwrapd", "serialwrap")}
    size_gate.run(b, config_path=_gate_cfg(tmp_path, "warn"), sizer=sizer, out=lambda m: None)
    assert seen and {n: (b / n).read_bytes() for n in before} == before
    src = (PKG / "size_gate.py").read_text(encoding="utf-8")
    assert "copyfile(src, dst)" in src and "TemporaryDirectory" in src


def test_cli_size_gate_subcommand_wires_to_gate(tmp_path):
    cfg = _gate_cfg(tmp_path, "warn")
    out = []
    # 經由 cli.main：超限只警告、結束碼 0（strip 以本機實際可用為前提，所以改用小檔＋預設 strip 不可靠 → 只驗缺檔路徑）
    empty = tmp_path / "none"
    empty.mkdir()
    assert cli.main(["size-gate", "--bin-dir", str(empty), "--config", str(cfg)], out=out.append) == size_gate.EXIT_ERROR


def test_ci_workflow_runs_size_gate_after_release_bundle_build():
    text = (ROOT / ".github" / "workflows" / "rust.yml").read_text(encoding="utf-8")
    build = text.index("建置 Stage 2 正式候選 bundle")
    gate = text.index("scripts.rust.bench_v053 size-gate")
    assert gate > build
    step = text[text.rfind("- name:", 0, gate):]
    step = step[: step.find("- name:", 10) if "- name:" in step[10:] else None]
    assert "target/s24-bundle" in step and "continue-on-error" not in step
    assert "size_limits.json" in step or "體積上限" in step
    # 閘門只量複本：步驟本身不得直接對 bundle 內檔案執行 strip
    assert not re.search(r"^\s*strip\b", step, re.M)


def test_size_limits_file_only_changes_mode_when_e4_lands():
    raw = json.loads((PKG / "size_limits.json").read_text(encoding="utf-8"))
    assert set(raw) >= {"mode", "mode_note", "limits", "strip_cmd"} and "E4" in raw["mode_note"]


# ------------------------------------------------------------------ 套件結構與文件

def test_pure_modules_do_not_import_posix_only_modules():
    banned = {"pty", "termios", "fcntl", "select", "resource", "tty"}
    for name in ("judge", "identity", "schedule", "report", "size_gate", "sizing", "isolation", "cli", "__init__"):
        tree = ast.parse((PKG / f"{name}.py").read_text(encoding="utf-8"))
        top = set()
        for node in tree.body:
            if isinstance(node, ast.Import):
                top |= {a.name.split(".")[0] for a in node.names}
            elif isinstance(node, ast.ImportFrom) and node.module and node.level == 0:
                top.add(node.module.split(".")[0])
        assert not (top & banned), (name, top & banned)
    judge_src = (PKG / "judge.py").read_text(encoding="utf-8")
    assert "subprocess" not in judge_src and "socket" not in judge_src


def test_entry_points_exist_and_no_namespace_init_files_added():
    assert (PKG / "__main__.py").is_file() and (PKG / "run.py").is_file()
    assert not (ROOT / "scripts" / "__init__.py").exists() and not (ROOT / "scripts" / "rust" / "__init__.py").exists()


def test_usage_doc_mentions_every_subcommand_and_the_honesty_rules():
    doc = (ROOT / "docs" / "bench-v053.md").read_text(encoding="utf-8")
    for sub in (*cli.MEASURE_SUBS, "all", "report", "size-gate"):
        assert f"`{sub}`" in doc, sub
    for phrase in ("INVALID", "證據不足", "只過本版門檻", "校準", "擁有者目標", "本版門檻"):
        assert phrase in doc, phrase
    assert "/home/" not in doc and "b-log" not in doc


# ------------------------------------------------------------------ 第 2 輪審查回歸（先寫會紅的測試再修）
#
# 每個測試對應審查者實際重現過的「把作廢／缺資料／未達標寫成達標」路徑。

WAL_ID = "wal.startup_ms"
WAL_OTHER_ID = "wal.tail50_p50_ms"


def _wal_raw(base=(600.0,) * 4, cand=(2.0,) * 4, **extra):
    return _raw(list(base), list(cand), WAL_ID, **extra)


# ---- V053-548420e-1：作廢原因必須跟著資料走

def test_void_reason_survives_report_output_and_replay(tmp_path):
    reason = "量測期間受測執行檔被改動（cand:serialwrapd），整次結果作廢"
    raw = _wal_raw(void_reason=reason)
    rows = judge.rejudge(raw, SPECS)
    assert [r.verdict for r in rows] == [judge.VERDICT_INVALID]
    rep = report.build_report(raw, rows)
    assert rep["void_reason"] == reason  # 輸出必須保存作廢原因，否則讀回重算會把作廢資料變成倍數
    jp, mp = report.write_report(tmp_path, "v", rep)
    for replay in (report.rebuild(jp), report.rebuild(json.loads(jp.read_text(encoding="utf-8")))):
        assert [r["verdict"] for r in replay["rows"]] == [judge.VERDICT_INVALID]
        assert all(r["ratio"] is None for r in replay["rows"])
    assert cli.main(["report", str(jp), "--out", str(tmp_path / "o"), "--stem", "r"], out=lambda m: None) == 0
    final = json.loads((tmp_path / "o" / "r.json").read_text(encoding="utf-8"))
    assert [r["verdict"] for r in final["rows"]] == [judge.VERDICT_INVALID] and final["rows"][0]["ratio"] is None
    assert reason in final["rows"][0]["reasons"]
    assert "達標" not in (tmp_path / "o" / "r.md").read_text(encoding="utf-8").split("## 量測結果")[1].split("## 規則")[0]


def test_void_reason_of_one_merged_part_voids_only_that_parts_rows():
    voided = _wal_raw(void_reason="結束後仍有殘留行程 [1]，整次結果作廢")
    clean = _raw([100.0] * 4, [1.0] * 4, WAL_OTHER_ID)
    merged = report.merge_raw([voided, clean])
    rows = {r.id: r for r in judge.rejudge(merged, SPECS)}
    assert rows[WAL_ID].verdict == judge.VERDICT_INVALID and rows[WAL_ID].ratio is None
    assert rows[WAL_OTHER_ID].verdict == judge.VERDICT_ACHIEVED  # 另一份沒被作廢，照常判定
    again = report.build_report(merged, list(rows.values()))
    replay = {r["id"]: r for r in report.rebuild(again)["rows"]}
    assert replay[WAL_ID]["verdict"] == judge.VERDICT_INVALID  # 讀回再重算仍是作廢


def test_a_later_clean_part_replaces_the_voided_entry_for_the_same_row():
    voided = _wal_raw(void_reason="量測期間受測執行檔被改動，整次結果作廢")
    clean = _wal_raw()
    assert judge.rejudge(report.merge_raw([voided, clean]), SPECS)[0].verdict == judge.VERDICT_ACHIEVED
    assert judge.rejudge(report.merge_raw([clean, voided]), SPECS)[0].verdict == judge.VERDICT_INVALID


# ---- V053-548420e-2：NaN／無限／負值不得關掉閘門

@pytest.mark.parametrize("field", ["load_max", "baseline_spread_max", "proc_diff_max", "calibration_tol"])
@pytest.mark.parametrize("bad", [math.nan, math.inf, -math.inf, -0.5])
def test_limits_refuse_non_finite_or_negative_values(field, bad):
    with pytest.raises(ValueError):
        judge.Limits(**{field: bad})


@pytest.mark.parametrize("bad", [0, -1, 2.5, True, math.nan])
def test_limits_refuse_invalid_min_rounds(bad):
    with pytest.raises(ValueError):
        judge.Limits(min_rounds=bad)


def test_resolve_limits_refuses_nan_even_for_calibration():
    for cal in (False, True):
        with pytest.raises(ValueError):
            judge.resolve_limits(load_max=math.nan, calibration=cal)
    with pytest.raises(ValueError):
        judge.resolve_limits(load_max=math.inf, calibration=True)


def test_cli_load_limit_nan_is_refused_before_any_measurement(tmp_path):
    base, cand = _bins(tmp_path, "base"), _bins(tmp_path, "cand", b"z")
    for lim in ("nan", "inf", "-1"):
        errs = []
        argv = _use_real_metrics(_idle_argv(tmp_path, base, cand, "--load-limit", lim))
        assert cli.main(argv, _deps(_boom_runner), out=lambda m: None, err=errs.append) == cli.RC_USAGE and errs
    base2 = _bins(tmp_path, "same")
    errs = []  # 校準（同一個檔案）也不得用 NaN
    argv = _use_real_metrics(_idle_argv(tmp_path, base2, base2, "--load-limit", "nan"))
    assert cli.main(argv, _deps(_boom_runner), out=lambda m: None, err=errs.append) == cli.RC_USAGE and errs


@pytest.mark.parametrize("limits,gate", [
    ({"load_max": math.nan}, "load"), ({"load_max": "nan"}, "load"), ({"load_max": "inf"}, "load"),
    ({"load_max": None}, "load"), ({"min_rounds": 0}, "load"),
    ({"baseline_spread_max": math.nan}, "spread"), ({"baseline_spread_max": "nan"}, "spread"),
    ({"proc_diff_max": math.nan}, "procs"), ({"proc_diff_max": "nan"}, "procs")])
def test_rejudge_replaces_unusable_raw_limits_with_plan_limits(limits, gate):
    """壞掉的限值（NaN 與任何比較都為 false）不得讓對應的閘門失效：一律回到計畫限值重算。"""
    def build(**extra):
        raw = _wal_raw(limits=dict(limits), **extra)
        m = raw["metrics"][0]
        if gate == "load":
            for x in m["base"] + m["cand"]:
                x["load"] = [20.0]
        elif gate == "spread":
            for x, v in zip(m["base"], (300.0, 600.0, 900.0, 600.0)):
                x["value"] = v
        else:
            for x in m["cand"]:
                x["procs"] = 900.0
        return raw

    assert judge.rejudge(build(), SPECS)[0].verdict == judge.VERDICT_INVALID  # 以計畫限值重算
    # 校準資料的限值壞掉也一樣回到計畫限值：照樣作廢，不是放行
    assert judge.rejudge(build(calibration=True), SPECS)[0].verdict == judge.VERDICT_INVALID


@pytest.mark.parametrize("what", ["load", "procs"])
@pytest.mark.parametrize("bad", [math.nan, math.inf, -1.0])
def test_non_finite_load_or_process_records_are_missing_evidence_not_a_pass(what, bad):
    def run(load, procs):
        cand = [judge.RoundSample(2.0, (1.0,), 600.0) for _ in range(4)]
        cand[1] = judge.RoundSample(2.0, (load,), procs)
        base = samples([600.0] * 4, load=1.0, procs=600.0)
        # 其他條件（profile、參數快照、輪數）都齊全：不通過的唯一原因只能是這一輪的紀錄無效。
        return judge.judge_metric(SPECS[WAL_ID], base, cand, profile=judge.PROFILE_FULL, params=params_for(judge.PROFILE_FULL))

    control = run(1.0, 600.0)
    assert control.verdict == judge.VERDICT_ACHIEVED and control.ratio is not None, control.reasons
    r = run(bad if what == "load" else 1.0, bad if what == "procs" else 600.0)
    assert r.verdict == judge.VERDICT_INSUFFICIENT and r.ratio is None, r
    assert any(("load" if what == "load" else "行程") in reason for reason in r.reasons), r.reasons


# ---- V053-548420e-4：沒有量測設定檔（profile）的資料不作產品判定

def test_dynamic_rows_without_a_recorded_profile_are_never_a_product_verdict():
    for sid, base, cand in (("idle.cpu_ms_60s.s1", [1440.0] * 4, [14.0] * 4), (WAL_ID, [600.0] * 4, [2.0] * 4)):
        raw = _raw(base, cand, sid, profile=None,
                   meta={"params": {"idle_duration": 60, "wal_mib": 63}})  # 舊版產生的原始檔：沒有 profile
        r = judge.rejudge(raw, SPECS)[0]
        assert r.verdict == judge.VERDICT_INSUFFICIENT and r.ratio is None, sid
        assert any("profile" in x or "設定檔" in x for x in r.reasons), r.reasons
        assert r.diagnostic_ratio is not None  # 僅診斷：不是產品倍數


def test_judge_metric_without_profile_cannot_reach_the_verdict_ladder():
    r = judge.judge_metric(SPECS["idle.cpu_ms_60s.s1"], samples([1440.0] * 4), samples([14.0] * 4))
    assert r.verdict == judge.VERDICT_INSUFFICIENT and r.ratio is None


def test_unknown_profile_value_is_not_a_product_verdict():
    r = run3(WAL_ID, [600.0] * 4, [2.0] * 4, profile="turbo")
    assert r.verdict == judge.VERDICT_INSUFFICIENT


def test_deterministic_rows_do_not_need_a_profile():
    r = judge.judge_metric(SPECS["size.linux_daemon_bytes"], [S(50_675_264)], [S(5_067_526)])
    assert r.verdict == judge.VERDICT_ACHIEVED


# ---- V053-548420e-5：合併報告不得把一份候選的資料歸到另一份候選的身分下

def _meta(*, cand="c", base="b", host="h", commit="a", label="0.5.2"):
    def art(ch):
        return {n: {"sha256": ch * 64, "verified": True} for n in ("serialwrapd", "serialwrap")}

    return {"host": {"hostname": host}, "commit": {"commit": commit * 40, "dirty": False},
            "artifacts": {"base": art(base), "cand": art(cand)}, "base_label": label}


def _part(spec_id, *, meta=None, **extra):
    base, cand = ([600.0] * 4, [2.0] * 4) if spec_id.startswith("wal.") else ([100.0] * 4, [1.0] * 4)
    raw = _raw(base, cand, spec_id, **extra)
    raw["meta"] = meta if meta is not None else _meta()
    raw["limits"] = {"load_max": 4.0, "baseline_spread_max": 0.1, "proc_diff_max": 0.1, "min_rounds": 3}
    return raw


@pytest.mark.parametrize("field,other", [("cand", "d"), ("base", "e"), ("host", "other-host"), ("commit", "f"),
                                         ("label", "0.5.1")])
def test_merge_raw_refuses_parts_with_different_identity(field, other):
    a = _part(WAL_ID, meta=_meta())
    b = _part(WAL_OTHER_ID, meta=_meta(**{field: other}))
    with pytest.raises(report.MergeError) as e:
        report.merge_raw([a, b])
    assert "身分" in str(e.value) or "不同" in str(e.value)


def test_merge_raw_refuses_mixed_calibration_or_limits_or_identity_presence():
    a = _part(WAL_ID)
    with pytest.raises(report.MergeError):
        report.merge_raw([a, _part(WAL_OTHER_ID, calibration=True)])
    other_limits = _part(WAL_OTHER_ID)
    other_limits["limits"] = dict(other_limits["limits"], load_max=30.0)
    with pytest.raises(report.MergeError):
        report.merge_raw([a, other_limits])
    nameless = _part(WAL_OTHER_ID)
    del nameless["meta"]
    with pytest.raises(report.MergeError):  # 一份有身分、一份沒有：無法證明來自同一份候選
        report.merge_raw([a, nameless])


def test_merge_raw_keeps_every_row_when_identity_matches():
    merged = report.merge_raw([_part(WAL_ID), _part(WAL_OTHER_ID)])
    assert {m["id"] for m in merged["metrics"]} == {WAL_ID, WAL_OTHER_ID}
    assert merged["meta"]["artifacts"]["cand"]["serialwrapd"]["sha256"] == "c" * 64
    assert {r.id: r.verdict for r in judge.rejudge(merged, SPECS)} == {
        WAL_ID: judge.VERDICT_ACHIEVED, WAL_OTHER_ID: judge.VERDICT_ACHIEVED}


def test_cli_report_refuses_to_merge_different_candidates_and_writes_nothing(tmp_path):
    files = []
    for i, (sid, meta) in enumerate(((WAL_ID, _meta(cand="c")), (WAL_OTHER_ID, _meta(cand="d")))):
        raw = _part(sid, meta=meta)
        f = tmp_path / f"p{i}.json"
        f.write_text(json.dumps(raw), encoding="utf-8")
        files.append(str(f))
    errs = []
    rc = cli.main(["report", *files, "--out", str(tmp_path / "o"), "--stem", "r"], out=lambda m: None, err=errs.append)
    assert rc == cli.RC_USAGE and errs and "合併" in errs[0]
    assert not (tmp_path / "o").exists()


# ---- V053-548420e-4（補強）：profile 必須與實際參數相符，不能只信字串

def test_long_profile_with_a_60_second_idle_window_is_not_a_product_verdict():
    raw = _raw([1440.0] * 4, [14.0] * 4, "idle.cpu_ms_60s.s1", params=params_for("full"))  # 標 long，實際只量 60 秒
    assert raw["metrics"][0]["profile"] == judge.PROFILE_LONG and raw["metrics"][0]["params"]["idle_duration"] == 60
    r = judge.rejudge(raw, SPECS)[0]
    assert r.verdict == judge.VERDICT_INSUFFICIENT and r.ratio is None and r.diagnostic_ratio is not None
    assert any("idle_duration" in x for x in r.reasons), r.reasons


def test_full_profile_with_a_shrunk_wal_is_not_a_product_verdict():
    params = dict(params_for("full"), wal_mib=8)  # 標 full，實際 WAL 只有 8 MiB
    r = judge.rejudge(_raw([600.0] * 4, [2.0] * 4, WAL_ID, params=params), SPECS)[0]
    assert r.verdict == judge.VERDICT_INSUFFICIENT and r.ratio is None
    assert any("wal_mib" in x for x in r.reasons), r.reasons


def test_profile_without_a_parameter_snapshot_is_not_a_product_verdict():
    r = judge.rejudge(_raw([600.0] * 4, [2.0] * 4, WAL_ID, params=None), SPECS)[0]
    assert r.verdict == judge.VERDICT_INSUFFICIENT and r.ratio is None
    assert any("參數" in x for x in r.reasons), r.reasons


@pytest.mark.parametrize("bad", [None, "60", math.nan, -1, True])
def test_unusable_parameter_values_are_not_a_product_verdict(bad):
    params = dict(params_for("full"), wal_mib=bad)
    r = judge.rejudge(_raw([600.0] * 4, [2.0] * 4, WAL_ID, params=params), SPECS)[0]
    assert r.verdict == judge.VERDICT_INSUFFICIENT and r.ratio is None


def test_matching_profile_and_parameters_reach_the_verdict_ladder():
    assert judge.rejudge(_raw([600.0] * 4, [2.0] * 4, WAL_ID), SPECS)[0].verdict == judge.VERDICT_ACHIEVED
    idle = _raw([1440.0] * 4, [14.0] * 4, "idle.cpu_ms_60s.s1")
    assert idle["metrics"][0]["params"]["idle_duration"] == cli.LONG_IDLE_S
    assert judge.rejudge(idle, SPECS)[0].verdict == judge.VERDICT_ACHIEVED


def test_cli_records_the_parameter_snapshot_with_every_dynamic_entry(tmp_path):
    base, cand = _bins(tmp_path, "base"), _bins(tmp_path, "cand", b"z")
    assert cli.main(_wal_argv(tmp_path, base, cand), _deps(_fake_runner(cand_factor=500.0)), out=lambda m: None) == 0
    data = json.loads((tmp_path / "out" / "t.json").read_text(encoding="utf-8"))
    assert data["metrics"] and all(m["params"] == cli.PARAMS_FULL for m in data["metrics"])
    # 手動把記錄的參數改小再重算：不再是產品判定
    for m in data["metrics"]:
        m["params"] = dict(m["params"], wal_mib=8)
    f = tmp_path / "shrunk.json"
    f.write_text(json.dumps(data), encoding="utf-8")
    assert cli.main(["report", str(f), "--out", str(tmp_path / "o"), "--stem", "r"], out=lambda m: None) == 0
    assert {r["verdict"] for r in json.loads((tmp_path / "o" / "r.json").read_text(encoding="utf-8"))["rows"]} == {
        judge.VERDICT_INSUFFICIENT}


def test_cli_long_idle_records_the_25_minute_window_in_the_snapshot(tmp_path):
    base, cand = _bins(tmp_path, "base"), _bins(tmp_path, "cand", b"z")
    argv = _use_real_metrics(_measure_args(tmp_path, base, cand, "--pidns", "host", "--long", sub="idle"))
    assert cli.main(argv, _deps(_fake_runner(cand_factor=500.0)), out=lambda m: None) == 0
    data = json.loads((tmp_path / "out" / "t.json").read_text(encoding="utf-8"))
    assert {m["params"]["idle_duration"] for m in data["metrics"]} == {cli.LONG_IDLE_S}


def test_validation_evidence_is_additive_and_legacy_raw_can_be_rejudged():
    legacy = _raw([1440.0] * 3, [14.0] * 3)
    updated = json.loads(json.dumps(legacy))
    updated['meta'] = {'collect_logs': [{'run_details': [
        {'round': 0, 'side': 'base', 'extras': {'validated_outputs': [{'result': {'ok': True}}]}}
    ]}]}
    assert [r.to_dict() for r in judge.rejudge(legacy, SPECS)] == [
        r.to_dict() for r in judge.rejudge(updated, SPECS)]


def test_collect_keeps_output_summary_without_a_failed_metric_number():
    def runner(*_):
        return _result(values={}, extras={'unreported': {'mgmt.doctor_ms': 'rc=0 stdout={"ok":false}'}})
    entries, log = schedule.collect('mgmt_main', ['mgmt.doctor_ms'], 'host', 1, runner,
                                    load_fn=lambda: 1, warmup=False)
    assert all(s['value'] is None and '"ok":false' in s['error'] for side in ('base', 'cand') for s in entries[0][side])
    assert log['run_details'][0]['extras']['unreported']['mgmt.doctor_ms'] == 'rc=0 stdout={"ok":false}'


def _doctor_result(failed=()):
    advisory = {'other_serialwrap_installs', 'serialwrap_minicom_on_path', 'jq_on_path', 'minicom_on_path', 'systemd',
                'daemon_code_current', 'wal_dir', 'profile_bootloader_prompts', 'profile_template_fields', 'devices',
                'wsl_systemd'}
    names = advisory | {'python', 'pyyaml', 'serialwrap_on_path', 'serialwrapd_on_path', 'dialout', 'supervision_mode',
                        'single_daemon', 'endpoint_reachable', 'wal_writable', 'version_pairing'}
    return {'ok': not failed, 'checks': [{'check': n, 'detail': '3.12.3', 'ok': n not in failed,
                                          'advisory': n in advisory} for n in sorted(names)]}


def test_doctor_only_tolerates_dialout_inside_the_namespace():
    verify.doctor(_doctor_result())
    verify.doctor(_doctor_result(), True)
    verify.doctor(_doctor_result({'dialout'}), True)
    for result, in_namespace in (
        (_doctor_result({'dialout'}), False),
        (_doctor_result({'dialout', 'wal_writable'}), True),
        (_doctor_result({'single_daemon'}), True),
        (_doctor_result({'dialout'}) | {'ok': True}, True),
        (_doctor_result() | {'ok': False}, True),
    ):
        with pytest.raises(RuntimeError):
            verify.doctor(result, in_namespace)
