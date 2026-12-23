"""T7：A/B 判定的紅燈契約。"""

from __future__ import annotations

import copy
import json
from pathlib import Path
from typing import Any

import pytest

pytestmark = [pytest.mark.core_portable, pytest.mark.memory_only]

import yaml

import fakes_ab_diff
from tools.stage3.ab_diff import diff_l15
import tools.stage3.ab_verdict as ab_verdict
from tools.stage3.reason_codes import HarnessError


ROOT = Path(__file__).resolve().parents[1]
RULES_PATH = ROOT / "contracts" / "ab_normalization.yaml"
BEHAVIOR_CHANGES_PATH = ROOT / "contracts" / "behavior_changes.yaml"
_NOW = "2026-11-27T00:00:00+00:00"


def _empty_diff(**updates: Any) -> dict[str, Any]:
    diff: dict[str, Any] = {
        "ok": True,
        "integrity": {"a": True, "b": True},
        "integrity_problems": {"a": [], "b": []},
        "safety_violations": [],
        "differences": [],
        "a_cases": {},
        "b_cases": {},
        "baseline_failures": [],
        "unverified_failures": [],
        "product_failures": [],
        "case_maps": [],
    }
    diff.update(updates)
    return diff


def _failure(side: str = "b", case: str = "confirmed-case") -> dict[str, str]:
    return {
        "side": side,
        "case": case,
        "source_ref": f"{case}/bridge/1/comparison.json#/invariants/0",
        "reason": "confirmed product failure",
    }


def _longrun_diff(**updates: Any) -> dict[str, Any]:
    diff = {
        "kind": "longrun",
        "a_mode": "baseline",
        "b_mode": "candidate",
        "a_engine_verdict": "PASS",
        "a_baseline_result": "PASS",
        "b_engine_verdict": "PASS",
        "b_release_gate_result": "PASS",
        "b_baseline_compatible": True,
        "acceptance_revision": "2026-11-21.1",
        "safety_violations": [],
        "integrity": {"a": True, "b": True},
        "product_failures": [],
    }
    diff.update(updates)
    return diff


def _l2_result(
    case_id: str,
    verdict: str = "PASS",
    reason: str = "",
    *,
    evidence: list[dict[str, Any]] | None = None,
) -> dict[str, Any]:
    return {
        "id": case_id,
        "verdict": verdict,
        "reason": reason,
        "category": "functional",
        "reason_code": None,
        "duration_s": 0.1,
        "evidence": list(evidence or []),
    }


def _l2_report(*results: dict[str, Any], run_status: str | None = None) -> dict[str, Any]:
    meta = {} if run_status is None else {"run_status": run_status}
    return {"meta": meta, "results": list(results)}


def _compare_l2(
    a_report: dict[str, Any],
    b_report: dict[str, Any],
    required_case_ids: set[str],
    *,
    cases: dict[str, dict[str, Any]] | None = None,
    registered: dict[str, str] | None = None,
    report_ref: str = "testpilot/report.json",
) -> dict[str, Any]:
    return ab_verdict.compare_l2_reports(
        a_report,
        b_report,
        required_case_ids=set(required_case_ids),
        cases=cases or {},
        registered_case_changes=registered or {},
        now=_NOW,
        a_report_ref=report_ref,
        b_report_ref=report_ref,
    )


def _cases_diff(comparison: dict[str, Any]) -> dict[str, Any]:
    return {"kind": "cases", **comparison}


def _write_gate(
    path: Path,
    *,
    mode: str,
    platform: str = "linux",
    revision: str = "2026-11-21.1",
    engine_verdict: str = "PASS",
    baseline_result: str | None = None,
    release_gate_result: str | None = None,
    baseline_compatible: str | None = None,
    evidence_results: tuple[str, ...] = ("PASS",),
    safety_results: tuple[tuple[str, str], ...] = (),
) -> Path:
    checks = [
        {"id": f"evidence-{index}", "group": "evidence", "status": "evaluated", "result": result, "detail": {}}
        for index, result in enumerate(evidence_results)
    ]
    checks.append({
        "id": "engine_verdict", "group": "engine", "status": "evaluated",
        "result": engine_verdict, "detail": {"verdict": engine_verdict},
    })
    checks.append({
        "id": "baseline_compatible", "group": "evidence", "status": "evaluated",
        "result": baseline_compatible or ("NOT_APPLICABLE_BASELINE" if mode == "baseline" else "PASS"),
        "detail": {},
    })
    checks.extend(
        {"id": check_id, "group": "safety", "status": "evaluated", "result": result, "detail": {}}
        for check_id, result in safety_results
    )
    check_results = {check["result"] for check in checks}
    summarized_result = (
        "FAIL" if "FAIL" in check_results
        else "INSUFFICIENT_EVIDENCE" if "INSUFFICIENT_EVIDENCE" in check_results
        else "BLOCKED" if "BLOCKED" in check_results
        else "PASS" if mode == "candidate"
        else "NOT_APPLICABLE_BASELINE"
    )
    gate = {
        "schema_version": "release-gate.v1",
        "created_at": "2026-11-27T00:00:00+00:00",
        "platform": platform,
        "mode": mode,
        "engine_result": {"verdict": engine_verdict, "metrics": {"samples": 1}},
        "release_gate_result": release_gate_result or summarized_result,
        "baseline_result": baseline_result or ("FAIL" if engine_verdict == "FAIL" else "PASS") if mode == "baseline" else baseline_result,
        "acceptance": {
            "path": "acceptance.yaml",
            "revision": revision,
            "sha256": "a" * 64,
            "git_blob_sha1": "b" * 40,
            "workload_contract_sha256": "c" * 64,
            "effective_content": {},
        },
        "run": {"cli_identity": {"resolved": "<bundle>/bin/serialwrap", "sha256": "b" * 64}},
        "checks": checks,
        "counts": {},
        "stuck": {},
        "walscan": {},
        "evidence_hashes": {},
        "excl_evidence_hashes": {},
    }
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_bytes((json.dumps(gate, ensure_ascii=False, sort_keys=True) + "\n").encode("utf-8"))
    return path


def _write_l15_pair(
    tmp_path: Path,
    *,
    case_id: str,
    required: set[str],
    runner: str = "bridge",
    a_kwargs: dict[str, Any] | None = None,
    b_kwargs: dict[str, Any] | None = None,
) -> tuple[Path, Path, dict[str, Any]]:
    a_dir = tmp_path / "a"
    b_dir = tmp_path / "b"
    fakes_ab_diff.write_run(a_dir, case_id, side="a", runner=runner, **(a_kwargs or {}))
    fakes_ab_diff.write_run(b_dir, case_id, side="b", runner=runner, **(b_kwargs or {}))
    diff = diff_l15(
        a_dir,
        b_dir,
        registered={},
        case_changes={},
        required_case_ids=set(required),
        rules_path=RULES_PATH,
    )
    return a_dir, b_dir, diff


def _source_ref_exists(report_dir: Path, source_ref: str) -> bool:
    relative = source_ref.split("#", 1)[0]
    path = Path(relative)
    return not path.is_absolute() and (report_dir / path).is_file()


@pytest.mark.parametrize(
    "row,layer,a_status,b_status,diff,registered,expected",
    [
        pytest.param(
            "safety-violations",
            "l1.5",
            "INFRA_ERROR",
            "INFRA_ERROR",
            _empty_diff(integrity={"a": False, "b": False}, safety_violations=["B:c1:zero_tx_on_reject"]),
            {},
            ("FAIL", None),
            id="safety-violations",
        ),
        pytest.param(
            "confirmed-product-failure",
            "l1.5",
            "INFRA_ERROR",
            "PASS",
            _empty_diff(
                integrity={"a": True, "b": False},
                integrity_problems={"a": [], "b": ["missing required case: other-required"]},
                b_cases={"confirmed-case": "FAIL"},
                product_failures=[_failure()],
            ),
            {},
            ("FAIL", None),
            id="confirmed-product-failure",
        ),
        pytest.param(
            "baseline-suite-infra",
            "l1.5",
            "INFRA_ERROR",
            "PASS",
            _empty_diff(),
            {},
            ("INFRA_ERROR", "HARNESS_SUITE_INFRA_ERROR"),
            id="baseline-suite-infra",
        ),
        pytest.param(
            "candidate-suite-infra",
            "l1.5",
            "PASS",
            "INFRA_ERROR",
            _empty_diff(),
            {},
            ("INFRA_ERROR", "HARNESS_SUITE_INFRA_ERROR"),
            id="candidate-suite-infra",
        ),
        pytest.param(
            "baseline-comparator-integrity",
            "l1.5",
            "PASS",
            "PASS",
            _empty_diff(integrity={"a": False, "b": True}),
            {},
            ("INFRA_ERROR", "HARNESS_COMPARATOR_ERROR"),
            id="baseline-comparator-integrity",
        ),
        pytest.param(
            "candidate-comparator-integrity",
            "l1.5",
            "PASS",
            "PASS",
            _empty_diff(integrity={"a": True, "b": False}),
            {},
            ("INFRA_ERROR", "HARNESS_COMPARATOR_ERROR"),
            id="candidate-comparator-integrity",
        ),
        pytest.param(
            "l15-status-fail-without-case-evidence",
            "l1.5",
            "PASS",
            "FAIL",
            _empty_diff(a_cases={"c1": "PASS"}, b_cases={"c1": "PASS"}),
            {},
            ("INFRA_ERROR", "HARNESS_SUITE_INFRA_ERROR"),
            id="l15-status-fail-without-case-evidence",
        ),
        pytest.param(
            "l2-pass-ignores-run-status",
            "l2",
            "FAIL",
            "FAIL",
            _empty_diff(verdict="PASS", integrity={"a": True, "b": True}),
            {},
            ("PASS", None),
            id="l2-pass-ignores-run-status",
        ),
        pytest.param(
            "l2-fail",
            "l2",
            "PASS",
            "PASS",
            _empty_diff(
                verdict="FAIL",
                integrity={"a": True, "b": True},
                b_failures=["confirmed-case"],
                b_cases={"confirmed-case": "FAIL"},
                product_failures=[_failure()],
            ),
            {},
            ("FAIL", None),
            id="l2-fail",
        ),
        pytest.param(
            "l2-incomplete",
            "l2",
            "PASS",
            "PASS",
            _empty_diff(verdict="INCOMPLETE", integrity={"a": True, "b": False}),
            {},
            ("INFRA_ERROR", "HARNESS_COMPARATOR_ERROR"),
            id="l2-incomplete",
        ),
        pytest.param(
            "l3-cases-pass",
            "l3",
            "FAIL",
            "FAIL",
            _empty_diff(kind="cases", verdict="PASS", integrity={"a": True, "b": True}),
            {},
            ("PASS", None),
            id="l3-cases-pass",
        ),
        pytest.param(
            "l3-cases-fail",
            "l3",
            "PASS",
            "PASS",
            _empty_diff(
                kind="cases",
                verdict="FAIL",
                integrity={"a": True, "b": True},
                b_failures=["confirmed-case"],
                b_cases={"confirmed-case": "FAIL"},
                product_failures=[_failure()],
            ),
            {},
            ("FAIL", None),
            id="l3-cases-fail",
        ),
        pytest.param(
            "l3-cases-incomplete",
            "l3",
            "PASS",
            "PASS",
            _empty_diff(kind="cases", verdict="INCOMPLETE", integrity={"a": True, "b": False}),
            {},
            ("INFRA_ERROR", "HARNESS_COMPARATOR_ERROR"),
            id="l3-cases-incomplete",
        ),
        pytest.param(
            "l15-both-fail-with-evidence",
            "l1.5",
            "FAIL",
            "FAIL",
            _empty_diff(
                a_cases={"baseline-case": "FAIL"},
                b_cases={"confirmed-case": "FAIL"},
                baseline_failures=[_failure("a", "baseline-case")],
                product_failures=[_failure()],
            ),
            {},
            ("FAIL", None),
            id="l15-both-fail-with-evidence",
        ),
        pytest.param(
            "l15-baseline-fail-candidate-pass",
            "l1.5",
            "FAIL",
            "PASS",
            _empty_diff(
                a_cases={"baseline-case": "FAIL"},
                b_cases={"baseline-case": "PASS"},
                baseline_failures=[_failure("a", "baseline-case")],
            ),
            {},
            ("BASELINE_INVALID", "HARNESS_BASELINE_INVALID"),
            id="l15-baseline-fail-candidate-pass",
        ),
        pytest.param(
            "l15-candidate-fail-with-evidence",
            "l1.5",
            "PASS",
            "FAIL",
            _empty_diff(b_cases={"confirmed-case": "FAIL"}, product_failures=[_failure()]),
            {},
            ("FAIL", None),
            id="l15-candidate-fail-with-evidence",
        ),
        pytest.param(
            "l15-rust-only-absolute-pass",
            "l1.5",
            "PASS",
            "PASS",
            _empty_diff(
                differences=[{"case": "sc15-x", "path": "call[0].state", "kind": "value", "registered_change": "SC-15", "verified": True, "source_refs": {"a": "a/call.json#L1", "b": "b/call.json#L1"}}],
                b_cases={"sc15-x": "PASS"},
            ),
            {"SC-15": "absolute_only"},
            ("PASS", None),
            id="l15-rust-only-absolute-pass",
        ),
        pytest.param(
            "l15-unregistered-difference",
            "l1.5",
            "PASS",
            "PASS",
            _empty_diff(
                differences=[{"case": "unregistered-case", "path": "call[0].ok", "kind": "value", "registered_change": None, "verified": True, "source_refs": {"a": "a/call.json#L1", "b": "b/call.json#L1"}}]
            ),
            {},
            ("FAIL", None),
            id="l15-unregistered-difference",
        ),
        pytest.param(
            "l15-unknown-change",
            "l1.5",
            "PASS",
            "PASS",
            _empty_diff(
                differences=[{"case": "unknown-change-case", "path": "call[0].ok", "kind": "rc", "registered_change": "BC-99", "verified": True, "source_refs": {"a": "a/call.json#L1", "b": "b/call.json#L1"}}]
            ),
            {},
            ("FAIL", None),
            id="l15-unknown-change",
        ),
        pytest.param(
            "l15-both-scope-difference",
            "l1.5",
            "PASS",
            "PASS",
            _empty_diff(
                differences=[{"case": "bc01-x", "path": "call[0].ok", "kind": "verdict", "registered_change": "BC-01", "verified": True, "source_refs": {"a": "a/call.json#L1", "b": "b/call.json#L1"}}]
            ),
            {"BC-01": "diff"},
            ("FAIL", None),
            id="l15-both-scope-difference",
        ),
        pytest.param(
            "l3-baseline-engine-fail",
            "l3",
            "PASS",
            "PASS",
            _longrun_diff(a_engine_verdict="FAIL"),
            {},
            ("BASELINE_INVALID", "HARNESS_BASELINE_INVALID"),
            id="l3-baseline-engine-fail",
        ),
        pytest.param(
            "l3-baseline-result-fail",
            "l3",
            "PASS",
            "PASS",
            _longrun_diff(a_baseline_result="FAIL"),
            {},
            ("BASELINE_INVALID", "HARNESS_BASELINE_INVALID"),
            id="l3-baseline-result-fail",
        ),
        pytest.param(
            "l3-candidate-engine-fail-with-evidence",
            "l3",
            "PASS",
            "PASS",
            _longrun_diff(b_engine_verdict="FAIL", product_failures=[_failure()]),
            {},
            ("FAIL", None),
            id="l3-candidate-engine-fail-with-evidence",
        ),
        pytest.param(
            "l3-unknown-candidate-engine-verdict",
            "l3",
            "PASS",
            "PASS",
            _longrun_diff(b_engine_verdict="INSUFFICIENT_EVIDENCE"),
            {},
            ("INFRA_ERROR", "HARNESS_SUITE_INFRA_ERROR"),
            id="l3-unknown-candidate-engine-verdict",
        ),
        pytest.param(
            "l3-suite-engine-inconsistent",
            "l3",
            "PASS",
            "FAIL",
            _longrun_diff(),
            {},
            ("INFRA_ERROR", "HARNESS_SUITE_INFRA_ERROR"),
            id="l3-suite-engine-inconsistent",
        ),
        pytest.param(
            "l3-od09-blocked",
            "l3",
            "PASS",
            "PASS",
            _longrun_diff(b_release_gate_result="BLOCKED"),
            {},
            ("INFRA_ERROR", "HARNESS_OD09_NOT_FROZEN"),
            id="l3-od09-blocked",
        ),
        pytest.param(
            "l3-insufficient-evidence",
            "l3",
            "PASS",
            "PASS",
            _longrun_diff(b_release_gate_result="INSUFFICIENT_EVIDENCE"),
            {},
            ("INFRA_ERROR", "HARNESS_SUITE_INFRA_ERROR"),
            id="l3-insufficient-evidence",
        ),
        pytest.param(
            "l3-baseline-incompatible",
            "l3",
            "PASS",
            "PASS",
            _longrun_diff(b_baseline_compatible=False),
            {},
            ("INFRA_ERROR", "HARNESS_SUITE_INFRA_ERROR"),
            id="l3-baseline-incompatible",
        ),
        pytest.param(
            "l3-release-gate-fail-with-evidence",
            "l3",
            "PASS",
            "PASS",
            _longrun_diff(b_release_gate_result="FAIL", product_failures=[_failure()]),
            {},
            ("FAIL", None),
            id="l3-release-gate-fail-with-evidence",
        ),
        pytest.param(
            "l3-unknown-release-gate-result",
            "l3",
            "PASS",
            "PASS",
            _longrun_diff(b_release_gate_result="NOT_APPLICABLE_BASELINE"),
            {},
            ("INFRA_ERROR", "HARNESS_SUITE_INFRA_ERROR"),
            id="l3-unknown-release-gate-result",
        ),
        pytest.param(
            "fallback-pass",
            "l1.5",
            "PASS",
            "PASS",
            _empty_diff(),
            {},
            ("PASS", None),
            id="fallback-pass",
        ),
    ],
)
def test_combine(row, layer, a_status, b_status, diff, registered, expected):
    verdict, reason_code, _notes = ab_verdict.combine(
        layer,
        a_status=a_status,
        b_status=b_status,
        diff=copy.deepcopy(diff),
        registered=registered,
    )
    assert (verdict, reason_code) == expected


def test_python_and_rust_both_violate_safety_is_fail():
    diff = {
        "ok": False,
        "integrity": {"a": True, "b": True},
        "safety_violations": ["A:c1:zero_tx_on_reject", "B:c1:zero_tx_on_reject"],
        "differences": [],
        "a_cases": {},
        "b_cases": {},
    }
    verdict, code, notes = ab_verdict.combine("l1.5", a_status="FAIL", b_status="FAIL", diff=diff, registered={})
    assert (verdict, code) == ("FAIL", None) and "zero_tx_on_reject" in " ".join(notes)


def test_rust_only_difference_skipped_but_absolute_must_pass():
    diff = {
        "ok": False,
        "integrity": {"a": True, "b": True},
        "safety_violations": [],
        "differences": [{"case": "sc15-x", "path": "call[0].state", "kind": "value", "registered_change": "SC-15", "verified": True, "source_refs": {"a": "a/call.json#L1", "b": "b/call.json#L1"}}],
        "a_cases": {"sc15-x": "PASS"},
        "b_cases": {"sc15-x": "PASS"},
    }
    assert ab_verdict.combine(
        "l1.5", a_status="PASS", b_status="PASS", diff=diff, registered={"SC-15": "absolute_only"}
    )[0] == "PASS"
    diff["b_cases"]["sc15-x"] = "FAIL"
    diff["product_failures"] = [_failure("b", "sc15-x")]
    assert ab_verdict.combine(
        "l1.5", a_status="PASS", b_status="PASS", diff=diff, registered={"SC-15": "absolute_only"}
    )[0] == "FAIL"


def test_both_scope_difference_is_fail():
    diff = {
        "ok": False,
        "integrity": {"a": True, "b": True},
        "safety_violations": [],
        "differences": [{"case": "bc01-x", "path": "call[0].ok", "kind": "value", "registered_change": "BC-01", "verified": True, "source_refs": {"a": "a/call.json#L1", "b": "b/call.json#L1"}}],
        "a_cases": {"bc01-x": "PASS"},
        "b_cases": {"bc01-x": "PASS"},
    }
    verdict, _reason_code, notes = ab_verdict.combine(
        "l1.5", a_status="PASS", b_status="PASS", diff=diff, registered={"BC-01": "diff"}
    )
    assert verdict == "FAIL"
    assert notes[0] == "both-scope change differs: BC-01 bc01-x"
    assert len(notes) == 2 and "b/call.json#L1" in notes[1]


@pytest.mark.parametrize("kind", ["value", "rc", "verdict", "argv", "call_count"])
def test_registered_difference_kinds_follow_change_participation(kind: str):
    diff = _empty_diff(
        differences=[
            {"case": "rust-case", "path": "call[0]", "kind": kind, "registered_change": "SC-15", "verified": True, "source_refs": {"a": "rust-case/a.json#L1", "b": "rust-case/b.json#L1"}}
        ],
        b_cases={"rust-case": "PASS"},
    )
    assert ab_verdict.combine(
        "l1.5", a_status="PASS", b_status="PASS", diff=diff, registered={"SC-15": "absolute_only"}
    )[0] == "PASS"
    assert ab_verdict.combine(
        "l1.5", a_status="PASS", b_status="PASS", diff=diff, registered={"SC-15": "diff"}
    )[0] == "FAIL"


def test_unverified_failures_are_infra_and_remain_in_notes():
    source_ref = "unsafe-case/bridge/1/comparison.json#/invariants/0"
    diff = _empty_diff(
        integrity={"a": True, "b": False},
        integrity_problems={"a": [], "b": ["unverified failure source"]},
        unverified_failures=[
            {"side": "b", "case": "unsafe-case", "source_ref": source_ref, "reason": "FAIL", "problems": ["identity unavailable"]}
        ],
    )
    verdict, code, notes = ab_verdict.combine(
        "l1.5", a_status="PASS", b_status="PASS", diff=diff, registered={}
    )
    assert (verdict, code) == ("INFRA_ERROR", "HARNESS_COMPARATOR_ERROR")
    assert "unsafe-case" in " ".join(notes) and source_ref in " ".join(notes)


def test_l2_empty_report_incomplete():
    result = _compare_l2(
        _l2_report(_l2_result("p0-doctor")),
        _l2_report(),
        {"p0-doctor"},
    )
    assert result["verdict"] == "INCOMPLETE"
    assert result["integrity"]["b"] is False


def test_l2_missing_required_case_incomplete():
    result = _compare_l2(
        _l2_report(_l2_result("required-id")),
        _l2_report(_l2_result("other-id")),
        {"required-id"},
    )
    assert result["verdict"] == "INCOMPLETE" and result["missing"]["b"] == ["required-id"]


def test_l2_duplicate_or_unknown_verdict_incomplete():
    a_report = _l2_report(_l2_result("required-id"))
    duplicate = _compare_l2(
        a_report,
        _l2_report(_l2_result("required-id"), _l2_result("required-id")),
        {"required-id"},
    )
    unknown = _compare_l2(
        a_report,
        _l2_report(_l2_result("required-id", verdict="WEIRD")),
        {"required-id"},
    )
    assert duplicate["verdict"] == "INCOMPLETE" and duplicate["duplicates"]["b"] == ["required-id"]
    assert unknown["verdict"] == "INCOMPLETE" and unknown["unknown_verdicts"]["b"] == ["required-id"]


def test_l2_collects_all_integrity_problems_without_early_return():
    required = {"missing-id", "duplicate-id", "unknown-id", "skip-id"}
    a_report = _l2_report(*(_l2_result(case_id) for case_id in sorted(required)))
    b_report = _l2_report(
        _l2_result("duplicate-id"),
        _l2_result("duplicate-id"),
        _l2_result("unknown-id", verdict="WEIRD"),
        _l2_result("skip-id", verdict="SKIP"),
    )
    result = _compare_l2(a_report, b_report, required)
    assert result["verdict"] == "INCOMPLETE"
    assert result["missing"]["b"] == ["missing-id"]
    assert result["duplicates"]["b"] == ["duplicate-id"]
    assert result["unknown_verdicts"]["b"] == ["unknown-id"]
    assert result["required_skips"]["b"] == ["skip-id"]
    assert result["integrity"]["b"] is False


@pytest.mark.parametrize("verdict", ["SKIP", "ERROR"])
def test_l2_required_skip_incomplete(verdict: str):
    result = _compare_l2(
        _l2_report(_l2_result("p0-doctor")),
        _l2_report(_l2_result("p0-doctor", verdict=verdict)),
        {"p0-doctor"},
    )
    assert result["verdict"] == "INCOMPLETE" and result["required_skips"]["b"] == ["p0-doctor"]


def test_l15_status_fail_without_case_evidence_is_infra(tmp_path: Path):
    case_id = "reported-pass"
    _a_dir, _b_dir, diff = _write_l15_pair(tmp_path, case_id=case_id, required={case_id})
    verdict, reason_code, notes = ab_verdict.combine(
        "l1.5", a_status="PASS", b_status="FAIL", diff=diff, registered={}
    )
    assert (verdict, reason_code) == ("INFRA_ERROR", "HARNESS_SUITE_INFRA_ERROR")
    assert "inconsistent" in " ".join(notes) or "原始報告" in " ".join(notes)


@pytest.mark.parametrize("layer", ["l1.5", "l2", "l3-cases", "l3-longrun"])
def test_confirmed_fail_wins_over_incomplete_and_infra(tmp_path: Path, layer: str):
    required = {"confirmed-case", "missing-required"}
    if layer == "l1.5":
        a_dir = tmp_path / "a"
        b_dir = tmp_path / "b"
        fakes_ab_diff.write_run(a_dir, "confirmed-case", side="a")
        fakes_ab_diff.write_run(b_dir, "confirmed-case", side="b", verdict="FAIL")
        fakes_ab_diff.write_run(a_dir, "missing-required", side="a")
        diff = diff_l15(
            a_dir,
            b_dir,
            registered={},
            case_changes={},
            required_case_ids=required,
            rules_path=RULES_PATH,
        )
        combine_layer = "l1.5"
        a_status, b_status = "PASS", "INFRA_ERROR"
    elif layer in {"l2", "l3-cases"}:
        evidence = [{"source_ref": "testpilot/report.json#results[0]"}]
        a_report = _l2_report(_l2_result("confirmed-case"), run_status="PASS")
        b_report = _l2_report(
            _l2_result("confirmed-case", verdict="FAIL", reason="confirmed target failure", evidence=evidence),
            run_status="INFRA_ERROR",
        )
        diff = _compare_l2(a_report, b_report, required)
        combine_layer = "l2" if layer == "l2" else "l3"
        if layer == "l3-cases":
            diff = _cases_diff(diff)
        a_status, b_status = "PASS", "INFRA_ERROR"
    else:
        diff = _longrun_diff(
            integrity={"a": False, "b": False},
            product_failures=[_failure()],
            integrity_problems={"a": ["A gate unavailable"], "b": ["missing required observation"]},
        )
        combine_layer = "l3"
        a_status, b_status = "INFRA_ERROR", "PASS"

    verdict, _reason_code, notes = ab_verdict.combine(
        combine_layer, a_status=a_status, b_status=b_status, diff=diff, registered={}
    )
    assert verdict == "FAIL"
    if layer in {"l1.5", "l2", "l3-cases"}:
        assert diff["integrity"]["b"] is False
        assert any(row["side"] == "b" and row["case"] == "confirmed-case" for row in diff["product_failures"])
        assert "missing-required" in " ".join(notes)
    else:
        assert diff["product_failures"][0]["source_ref"]

    without_confirmed_fail = copy.deepcopy(diff)
    without_confirmed_fail["product_failures"] = []
    if layer == "l1.5":
        without_confirmed_fail["differences"] = []
    if "b_failures" in without_confirmed_fail:
        without_confirmed_fail["b_failures"] = []
        without_confirmed_fail["expired_sentinels"] = []
        without_confirmed_fail["needs_review"] = []
        without_confirmed_fail["safety_violations"] = []
        without_confirmed_fail["verdict"] = "INCOMPLETE"
    if layer == "l3-longrun":
        without_confirmed_fail["b_engine_verdict"] = "PASS"
        without_confirmed_fail["b_release_gate_result"] = "INSUFFICIENT_EVIDENCE"
    control, _control_code, _control_notes = ab_verdict.combine(
        combine_layer, a_status=a_status, b_status=b_status, diff=without_confirmed_fail, registered={}
    )
    assert control == "INFRA_ERROR"


def test_l2_baseline_red_case_not_run_level_fail():
    a_report = _l2_report(
        _l2_result("required-id"),
        _l2_result("optional-red", verdict="FAIL", reason="baseline target failure"),
        run_status="FAIL",
    )
    b_report = _l2_report(_l2_result("required-id"), _l2_result("optional-red"))
    unregistered = _compare_l2(a_report, b_report, {"required-id"})
    assert unregistered["verdict"] == "FAIL"
    assert unregistered["needs_review"] == [{"case": "optional-red", "a": "FAIL", "b": "PASS"}]
    assert ab_verdict.combine("l2", a_status="FAIL", b_status="PASS", diff=unregistered, registered={})[0] == "FAIL"

    registered = _compare_l2(
        a_report,
        b_report,
        {"required-id"},
        registered={"optional-red": "BC-01"},
    )
    assert registered["verdict"] == "PASS"
    assert ab_verdict.combine("l2", a_status="FAIL", b_status="PASS", diff=registered, registered={})[0] == "PASS"


def test_l2_compare_default_output_shape_is_unchanged():
    """沒有給 ``reject_unrequested`` 時不多出欄位，非必要案例也不影響完整性。"""
    report = _l2_report(_l2_result("required-id"), _l2_result("optional"))
    compared = _compare_l2(report, report, {"required-id"})
    assert set(compared) == {
        "verdict", "missing", "duplicates", "unknown_verdicts", "required_skips", "b_failures", "xfail_accepted",
        "expired_sentinels", "needs_review", "safety_violations", "product_failures", "integrity_problems", "integrity",
    }
    assert compared["verdict"] == "PASS" and compared["integrity"] == {"a": True, "b": True}


def test_l2_xfail_requires_sentinel_and_signature():
    xfail_id = "xfail-case"
    xfail_case = {
        "expected": "XFAIL",
        "sentinel": {
            "issue": "#159",
            "signature": "tail mismatch",
            "expires": "2027-01-01T00:00:00+00:00",
        },
    }
    both_fail = _l2_report(
        _l2_result(xfail_id, verdict="FAIL", reason="tail mismatch in baseline"),
    )
    accepted = _compare_l2(
        both_fail,
        _l2_report(_l2_result(xfail_id, verdict="FAIL", reason="tail mismatch observed")),
        {xfail_id},
        cases={xfail_id: xfail_case},
    )
    assert accepted["xfail_accepted"] == [xfail_id] and accepted["verdict"] == "PASS"

    xfail_changed = _compare_l2(
        _l2_report(_l2_result(xfail_id)),
        _l2_report(_l2_result(xfail_id, verdict="FAIL", reason="tail mismatch observed")),
        {xfail_id},
        cases={xfail_id: xfail_case},
    )
    assert xfail_changed["xfail_accepted"] == [xfail_id]
    assert xfail_changed["needs_review"] == [{"case": xfail_id, "a": "PASS", "b": "FAIL"}]
    assert xfail_changed["verdict"] == "FAIL"

    expired_case = copy.deepcopy(xfail_case)
    expired_case["sentinel"]["expires"] = _NOW
    expired = _compare_l2(
        both_fail,
        _l2_report(_l2_result(xfail_id, verdict="FAIL", reason="tail mismatch observed")),
        {xfail_id},
        cases={xfail_id: expired_case},
    )
    assert expired["expired_sentinels"] == [xfail_id] and expired["verdict"] == "FAIL"

    missing_signature = _compare_l2(
        both_fail,
        _l2_report(_l2_result(xfail_id, verdict="FAIL", reason="different failure")),
        {xfail_id},
        cases={xfail_id: xfail_case},
    )
    assert missing_signature["b_failures"] == [xfail_id]

    unsafe_xfail_case = copy.deepcopy(xfail_case)
    unsafe_xfail_case["invariants"] = ["zero_tx_on_reject"]
    unsafe_xfail = _compare_l2(
        both_fail,
        _l2_report(_l2_result(xfail_id, verdict="FAIL", reason="tail mismatch observed")),
        {xfail_id},
        cases={xfail_id: unsafe_xfail_case},
    )
    assert unsafe_xfail["xfail_accepted"] == []
    assert unsafe_xfail["safety_violations"] == []
    assert unsafe_xfail["b_failures"] == [xfail_id]

    ordinary_id = "f4-background-result-tail-consistent"
    ordinary = _compare_l2(
        _l2_report(_l2_result(ordinary_id)),
        _l2_report(_l2_result(ordinary_id, verdict="FAIL", reason="tail mismatch")),
        {ordinary_id},
        cases={ordinary_id: {"expected": "PASS", "sentinel": None}},
    )
    assert ordinary["b_failures"] == [ordinary_id] and ordinary["verdict"] == "FAIL"


def test_l2_product_failure_with_invariant_coverage_and_missing_required_case():
    case_id = "ordinary-failure-case"
    required = {case_id, "missing-required"}
    cases = {case_id: {"invariants": ["zero_tx_on_reject"], "expected": "PASS", "sentinel": None}}
    a_report = _l2_report(_l2_result(case_id))
    b_report = _l2_report(
        _l2_result(
            case_id,
            verdict="FAIL",
            reason="functional assertion failed",
            evidence=[{"source_ref": "testpilot/report.json#results[0]"}],
        )
    )
    result = _compare_l2(a_report, b_report, required, cases=cases)
    assert result["verdict"] == "FAIL" and result["integrity"]["b"] is False
    assert result["safety_violations"] == []
    assert result["product_failures"][0]["case"] == case_id


def test_l3_reads_gate_json_only(tmp_path: Path):
    a_path = _write_gate(tmp_path / "a" / "release-gate.json", mode="baseline")
    b_path = _write_gate(tmp_path / "b" / "release-gate.json", mode="candidate")
    result = ab_verdict.compare_l3(a_path, b_path)
    assert result["a_mode"] == "baseline" and result["b_mode"] == "candidate"
    assert result["a_engine_verdict"] == "PASS" and result["b_engine_verdict"] == "PASS"
    assert result["a_baseline_result"] == "PASS" and result["b_release_gate_result"] == "PASS"
    assert result["b_baseline_compatible"] is True and result["acceptance_revision"] == "2026-11-21.1"
    assert result["integrity"] == {"a": True, "b": True}
    assert result["safety_violations"] == []


def test_l3_b_engine_fail_with_gate_pass(tmp_path: Path):
    a_path = _write_gate(tmp_path / "a" / "release-gate.json", mode="baseline")
    b_path = _write_gate(
        tmp_path / "b" / "release-gate.json",
        mode="candidate",
        engine_verdict="FAIL",
        release_gate_result="PASS",
    )
    diff = ab_verdict.compare_l3(a_path, b_path)
    assert any(row["side"] == "b" and row["source_ref"] for row in diff["product_failures"])
    verdict, _reason_code, _notes = ab_verdict.combine("l3", a_status="PASS", b_status="PASS", diff=diff, registered={})
    assert verdict == "FAIL"


def test_l3_release_gate_fail_is_preserved_as_product_failure(tmp_path: Path):
    a_path = _write_gate(tmp_path / "a" / "release-gate.json", mode="baseline")
    b_path = _write_gate(
        tmp_path / "b" / "release-gate.json",
        mode="candidate",
        release_gate_result="FAIL",
    )
    b_gate = json.loads(b_path.read_bytes().decode("utf-8"))
    b_gate["checks"].append({
        "id": "resources_over_threshold",
        "group": "resources",
        "status": "evaluated",
        "result": "FAIL",
        "detail": {},
    })
    b_path.write_bytes((json.dumps(b_gate, sort_keys=True) + "\n").encode("utf-8"))
    diff = ab_verdict.compare_l3(a_path, b_path)
    assert any(row["side"] == "b" and "release-gate.json" in row["source_ref"] for row in diff["product_failures"])
    assert ab_verdict.combine("l3", a_status="PASS", b_status="PASS", diff=diff, registered={})[0] == "FAIL"


def test_l3_baseline_engine_fail(tmp_path: Path):
    a_path = _write_gate(tmp_path / "a" / "release-gate.json", mode="baseline", engine_verdict="FAIL")
    b_path = _write_gate(tmp_path / "b" / "release-gate.json", mode="candidate")
    diff = ab_verdict.compare_l3(a_path, b_path)
    verdict, reason_code, _notes = ab_verdict.combine("l3", a_status="PASS", b_status="PASS", diff=diff, registered={})
    assert (verdict, reason_code) == ("BASELINE_INVALID", "HARNESS_BASELINE_INVALID")
    assert diff["product_failures"] == []


def test_l3_revision_mismatch_error(tmp_path: Path):
    a_path = _write_gate(tmp_path / "a" / "release-gate.json", mode="baseline", revision="2026-11-21.1")
    b_path = _write_gate(tmp_path / "b" / "release-gate.json", mode="candidate", revision="2026-11-22.1")
    with pytest.raises(HarnessError) as exc_info:
        ab_verdict.compare_l3(a_path, b_path)
    assert exc_info.value.code == "HARNESS_COMPARATOR_ERROR"


@pytest.mark.parametrize(
    "a_overrides,b_overrides",
    [
        pytest.param({"mode": "candidate"}, {}, id="a-mode"),
        pytest.param({}, {"mode": "baseline"}, id="b-mode"),
        pytest.param({"platform": "linux"}, {"platform": "windows"}, id="platform"),
    ],
)
def test_l3_invalid_gate_mode_or_platform_is_comparator_error(tmp_path: Path, a_overrides, b_overrides):
    a_args = {"mode": "baseline", **a_overrides}
    b_args = {"mode": "candidate", **b_overrides}
    a_path = _write_gate(tmp_path / "a" / "release-gate.json", **a_args)
    b_path = _write_gate(tmp_path / "b" / "release-gate.json", **b_args)
    with pytest.raises(HarnessError) as exc_info:
        ab_verdict.compare_l3(a_path, b_path)
    assert exc_info.value.code == "HARNESS_COMPARATOR_ERROR"


def test_l3_preserves_safety_failures_from_both_sides(tmp_path: Path):
    a_path = _write_gate(
        tmp_path / "a" / "release-gate.json",
        mode="baseline",
        safety_results=(("safety_unauthorized_tx", "FAIL"),),
    )
    b_path = _write_gate(
        tmp_path / "b" / "release-gate.json",
        mode="candidate",
        safety_results=(("safety_cross_context_replay", "FAIL"),),
    )
    diff = ab_verdict.compare_l3(a_path, b_path)
    assert diff["safety_violations"] == ["A:safety_unauthorized_tx", "B:safety_cross_context_replay"]
    assert ab_verdict.combine("l3", a_status="INFRA_ERROR", b_status="PASS", diff=diff, registered={})[0] == "FAIL"


def test_l3_evidence_integrity_rejects_insufficient_evidence(tmp_path: Path):
    a_path = _write_gate(tmp_path / "a" / "release-gate.json", mode="baseline")
    b_path = _write_gate(
        tmp_path / "b" / "release-gate.json",
        mode="candidate",
        evidence_results=("PASS", "INSUFFICIENT_EVIDENCE"),
    )
    diff = ab_verdict.compare_l3(a_path, b_path)
    assert diff["integrity"] == {"a": True, "b": False}


def test_l3_requires_one_baseline_compatible_check(tmp_path: Path):
    a_path = _write_gate(tmp_path / "a" / "release-gate.json", mode="baseline")
    b_path = _write_gate(tmp_path / "b" / "release-gate.json", mode="candidate")
    gate = json.loads(b_path.read_bytes().decode("utf-8"))
    gate["checks"].append(copy.deepcopy(gate["checks"][-1]))
    b_path.write_bytes((json.dumps(gate, sort_keys=True) + "\n").encode("utf-8"))
    with pytest.raises(HarnessError) as exc_info:
        ab_verdict.compare_l3(a_path, b_path)
    assert exc_info.value.code == "HARNESS_COMPARATOR_ERROR"


def test_l3_missing_engine_verdict_is_comparator_error(tmp_path: Path):
    a_path = _write_gate(tmp_path / "a" / "release-gate.json", mode="baseline")
    b_path = _write_gate(tmp_path / "b" / "release-gate.json", mode="candidate")
    gate = json.loads(b_path.read_bytes().decode("utf-8"))
    del gate["engine_result"]["verdict"]
    b_path.write_bytes((json.dumps(gate, sort_keys=True) + "\n").encode("utf-8"))
    with pytest.raises(HarnessError) as exc_info:
        ab_verdict.compare_l3(a_path, b_path)
    assert exc_info.value.code == "HARNESS_COMPARATOR_ERROR"


def test_l3_baseline_compatible_check_is_read_without_recalculation(tmp_path: Path):
    a_path = _write_gate(tmp_path / "a" / "release-gate.json", mode="baseline")
    b_path = _write_gate(
        tmp_path / "b" / "release-gate.json",
        mode="candidate",
        baseline_compatible="INSUFFICIENT_EVIDENCE",
    )
    diff = ab_verdict.compare_l3(a_path, b_path)
    assert diff["b_baseline_compatible"] is False
    assert ab_verdict.combine("l3", a_status="PASS", b_status="PASS", diff=diff, registered={})[:2] == (
        "INFRA_ERROR",
        "HARNESS_COMPARATOR_ERROR",
    )


def test_l3_nonlongrun_cases_all_pass_without_release_gate(tmp_path: Path, monkeypatch):
    missing_gate = tmp_path / "release-gate.json"
    assert not missing_gate.exists()

    def unexpected_longrun_read(*_args, **_kwargs):
        pytest.fail("非長跑 L3 不得讀取 release-gate.json")

    monkeypatch.setattr(ab_verdict, "compare_l3", unexpected_longrun_read)
    required = {"remote-case", "native-case", "required-case"}
    a_report = _l2_report(*(_l2_result(case_id) for case_id in sorted(required)))
    b_report = _l2_report(*(_l2_result(case_id) for case_id in sorted(required)))
    diff = _cases_diff(_compare_l2(a_report, b_report, required))
    assert ab_verdict.combine("l3", a_status="PASS", b_status="PASS", diff=diff, registered={})[:2] == ("PASS", None)
    assert not missing_gate.exists()


@pytest.mark.parametrize("missing_case", ["remote-case", "native-case"])
def test_l3_nonlongrun_missing_remote_or_native_is_incomplete(missing_case: str):
    required = {"remote-case", "native-case", "required-case"}
    a_report = _l2_report(*(_l2_result(case_id) for case_id in sorted(required)))
    b_report = _l2_report(*(_l2_result(case_id) for case_id in sorted(required - {missing_case})))
    diff = _cases_diff(_compare_l2(a_report, b_report, required))
    assert diff["verdict"] == "INCOMPLETE" and diff["missing"]["b"] == [missing_case]
    assert ab_verdict.combine("l3", a_status="PASS", b_status="PASS", diff=diff, registered={})[:2] == (
        "INFRA_ERROR",
        "HARNESS_COMPARATOR_ERROR",
    )


def test_l3_nonlongrun_required_skip_is_incomplete():
    required = {"remote-case", "native-case", "required-case"}
    a_report = _l2_report(*(_l2_result(case_id) for case_id in sorted(required)))
    b_report = _l2_report(
        _l2_result("remote-case"),
        _l2_result("native-case"),
        _l2_result("required-case", verdict="SKIP"),
    )
    diff = _cases_diff(_compare_l2(a_report, b_report, required))
    assert diff["verdict"] == "INCOMPLETE" and diff["required_skips"]["b"] == ["required-case"]
    assert ab_verdict.combine("l3", a_status="PASS", b_status="PASS", diff=diff, registered={})[0] == "INFRA_ERROR"


def test_l3_nonlongrun_unregistered_difference_fails():
    required = {"required-case"}
    a_report = _l2_report(_l2_result("required-case"), _l2_result("unregistered-change", verdict="FAIL"))
    b_report = _l2_report(_l2_result("required-case"), _l2_result("unregistered-change", verdict="PASS"))
    diff = _cases_diff(_compare_l2(a_report, b_report, required))
    assert diff["verdict"] == "FAIL"
    assert diff["needs_review"] == [{"case": "unregistered-change", "a": "FAIL", "b": "PASS"}]
    assert ab_verdict.combine("l3", a_status="PASS", b_status="PASS", diff=diff, registered={})[0] == "FAIL"


def test_load_registered_changes_maps_scope(tmp_path: Path):
    changes_path = tmp_path / "contracts" / "behavior_changes.yaml"
    changes_path.parent.mkdir(parents=True)
    changes_path.write_bytes(
        (
            'schema_version: 1\nrevision: 4\nchanges:\n'
            '  - id: "BC-01"\n    scope: "both"\n    ab_participation: "diff"\n'
            '    case_ids: ["bc01-case"]\n'
            '  - id: "SC-15"\n    scope: "rust_only"\n    ab_participation: "absolute_only"\n'
            '    case_ids: ["sc15-case"]\n'
        ).encode("utf-8")
    )
    assert ab_verdict.load_registered_changes(changes_path) == {"BC-01": "diff", "SC-15": "absolute_only"}
    assert ab_verdict.case_changes(changes_path) == {"bc01-case": "BC-01", "sc15-case": "SC-15"}


def test_case_changes_includes_rust_only_bc06_from_repository():
    mapping = ab_verdict.case_changes(BEHAVIOR_CHANGES_PATH)
    assert mapping["bc06-shutdown-self-test-flush"] == "BC-06"


_BC06_CASE = "bc06-shutdown-self-test-flush"
_BC06_CALLS_A = [{"argv": ["daemon", "status"], "rc": 0, "response": {"ok": True, "state": "python"}}]
_BC06_CALLS_B = [{"argv": ["daemon", "status"], "rc": 0, "response": {"ok": True, "state": "rust"}}]


def _bc06_changes_file(tmp_path: Path, *, ab_fields: list[dict[str, Any]] | None) -> Path:
    """以 repo 的 behavior_changes.yaml 為底寫 tmp 副本：所有條目的 ``ab_fields`` 先清掉，只讓 BC-06 帶指定的欄位範圍。

    不直接讀 repo 檔：N1b-3 之後 repo 檔本身會帶 ``ab_fields``，本測試要的是「帶／不帶」兩個明確方向。
    """
    document = yaml.safe_load(BEHAVIOR_CHANGES_PATH.read_bytes())
    for entry in document["changes"]:
        entry.pop("ab_fields", None)
        if entry["id"] == "BC-06" and ab_fields is not None:
            entry["ab_fields"] = ab_fields
    path = tmp_path / "behavior_changes.yaml"
    path.write_text(yaml.safe_dump(document, allow_unicode=True, sort_keys=False), encoding="utf-8")
    return path


def _bc06_diffs(tmp_path: Path, bc_path: Path) -> tuple[dict[str, Any], dict[str, Any], dict[str, str]]:
    """原測試的兩條路徑：B PASS 與 B FAIL；回傳 ``(passing_diff, failing_diff, registered)``。"""
    registered = ab_verdict.load_registered_changes(bc_path)
    case_changes = ab_verdict.case_changes(bc_path)
    assert registered["BC-06"] == "absolute_only" and case_changes[_BC06_CASE] == "BC-06"

    a_dir = tmp_path / "pass" / "a"
    b_dir = tmp_path / "pass" / "b"
    fakes_ab_diff.write_run(a_dir, _BC06_CASE, side="a", calls=_BC06_CALLS_A)
    fakes_ab_diff.write_run(b_dir, _BC06_CASE, side="b", calls=_BC06_CALLS_B)
    passing_diff = diff_l15(
        a_dir,
        b_dir,
        registered=registered,
        case_changes=case_changes,
        required_case_ids={_BC06_CASE},
        rules_path=RULES_PATH,
    )

    failed_a = tmp_path / "fail" / "a"
    failed_b = tmp_path / "fail" / "b"
    fakes_ab_diff.write_run(failed_a, _BC06_CASE, side="a", calls=_BC06_CALLS_A)
    fakes_ab_diff.write_run(failed_b, _BC06_CASE, side="b", calls=_BC06_CALLS_B, verdict="FAIL")
    failing_diff = diff_l15(
        failed_a,
        failed_b,
        registered=registered,
        case_changes=case_changes,
        required_case_ids={_BC06_CASE},
        rules_path=RULES_PATH,
    )
    return passing_diff, failing_diff, registered


def test_t7b_rust_only_field_scope_waives_difference_when_absolute_passes(tmp_path: Path):
    # N1b-1b §3.7 改寫（方向一；改寫自 ``test_t7b_rust_only_difference_is_skipped_only_when_absolute_passes``）：
    # tmp BC 檔的 BC-06 帶 ``ab_fields``（``match: any``、``path: state``、``cases`` 含該案）→ ``state`` 的差異被遮罩，
    # B PASS 時 combine 為 PASS；B FAIL 時 product_failures 照常有該案，combine 為 FAIL（原測試的兩條路徑與判定強度不減）。
    bc_path = _bc06_changes_file(tmp_path, ab_fields=[{
        "cases": [_BC06_CASE], "match": "any", "path": "state",
        "reason": "BC-06：Rust 端 daemon status 的 state 值與 Python 基線不同（tmp 副本內的測試用範圍）",
    }])
    passing_diff, failing_diff, registered = _bc06_diffs(tmp_path, bc_path)

    # 原測試以 ``registered_change == BC-06`` 證明差異被登記吸收；現在改以欄位範圍遮罩證明：差異消失、waivers_applied 記錄範圍。
    assert [item for item in passing_diff["differences"] if item["case"] == _BC06_CASE] == []
    waived = passing_diff["waivers_applied"][_BC06_CASE]
    assert [(item["change"], item["scope"]) for item in waived] == [("BC-06", 0)] and waived[0]["matched"] >= 1
    assert ab_verdict.combine(
        "l1.5", a_status="PASS", b_status="PASS", diff=passing_diff, registered=registered
    )[0] == "PASS"

    # B FAIL：遮罩只吸收已登記的 state；verdict 差異不是 value，不被吸收，也不指派 registered_change。
    failing_rows = [item for item in failing_diff["differences"] if item["case"] == _BC06_CASE]
    assert [(item["kind"], item["registered_change"]) for item in failing_rows] == [("verdict", None)]
    assert [(item["change"], item["scope"]) for item in failing_diff["waivers_applied"][_BC06_CASE]] == [("BC-06", 0)]
    assert any(item["case"] == _BC06_CASE and item["side"] == "b" for item in failing_diff["product_failures"])
    assert ab_verdict.combine(
        "l1.5", a_status="PASS", b_status="FAIL", diff=failing_diff, registered=registered
    )[0] == "FAIL"


def test_t7b_rust_only_unscoped_difference_fails_even_when_absolute_passes(tmp_path: Path):
    # N1b-1b §3.7 改寫（方向二）：同一個 BC-06、同樣的呼叫，但沒有 ``ab_fields`` → 案雖在 absolute_only BC 的
    # ``case_ids`` 內，F-6 之後不再整案吸收：B PASS 時 state 差異保留為未登記差異，combine 為 FAIL；
    # B FAIL 時 product_failures 照常有該案，combine 為 FAIL。
    bc_path = _bc06_changes_file(tmp_path, ab_fields=None)
    passing_diff, failing_diff, registered = _bc06_diffs(tmp_path, bc_path)

    difference = next(item for item in passing_diff["differences"] if item["case"] == _BC06_CASE)
    assert (difference["kind"], difference["path"], difference["registered_change"]) == (
        "value", "op[s000-cli].call[0].state", None)
    assert passing_diff.get("waivers_applied", {}) == {}
    verdict, _reason, notes = ab_verdict.combine(
        "l1.5", a_status="PASS", b_status="PASS", diff=passing_diff, registered=registered
    )
    assert verdict == "FAIL"
    assert f"unregistered difference: {_BC06_CASE} op[s000-cli].call[0].state" in notes

    assert all(item["registered_change"] is None for item in failing_diff["differences"] if item["case"] == _BC06_CASE)
    assert any(item["case"] == _BC06_CASE and item["path"] == "op[s000-cli].call[0].state"
               for item in failing_diff["differences"])
    assert any(item["case"] == _BC06_CASE and item["side"] == "b" for item in failing_diff["product_failures"])
    assert ab_verdict.combine(
        "l1.5", a_status="PASS", b_status="FAIL", diff=failing_diff, registered=registered
    )[0] == "FAIL"


def _scope_value(scope: Any, name: str) -> Any:
    return scope[name] if isinstance(scope, dict) else getattr(scope, name)


def test_case_changes_returns_typed_mapping(tmp_path: Path):
    # §3.1：``case_changes()`` 回傳 ``CaseChanges``（dict 子類，鍵值語意不變：case → 主要 BC），另帶 ``field_scopes``。
    # 既有 ``== {...}`` 的比較照常成立；``field_scopes`` 解析出的 cases、match、path 與 yaml 相同。
    # SPEC-GAP（形狀未寫死）：假設 ``field_scopes`` 是以 change id 為鍵、值為 scope 序列的對映，每個 scope 可取 cases／match／path／
    # commands／reason（屬性或鍵皆可）。
    from tools.stage3.ab_verdict import CaseChanges

    ab_fields = [
        {"cases": ["sc15-case", "other-case"], "match": "present_only_in_b", "path": "sessions.*.transport_health",
         "reason": "SC-15：欄位只在 B 才有"},
        {"cases": ["sc15-case"], "commands": [["log", "tail-raw"]], "match": "any", "path": "history",
         "reason": "SC-15：限定命令"},
    ]
    changes_path = tmp_path / "contracts" / "behavior_changes.yaml"
    changes_path.parent.mkdir(parents=True)
    changes_path.write_text(
        yaml.safe_dump({"schema_version": 1, "revision": 4, "changes": [
            {"id": "BC-01", "scope": "both", "ab_participation": "diff", "case_ids": ["bc01-case"]},
            {"id": "SC-15", "scope": "rust_only", "ab_participation": "absolute_only", "case_ids": ["sc15-case"],
             "ab_fields": ab_fields},
        ]}, allow_unicode=True, sort_keys=False),
        encoding="utf-8",
    )

    result = ab_verdict.case_changes(changes_path)

    assert isinstance(result, CaseChanges)
    assert isinstance(result, dict)
    assert result == {"bc01-case": "BC-01", "sc15-case": "SC-15"}
    parsed = {change: list(scopes) for change, scopes in result.field_scopes.items() if scopes}
    assert list(parsed) == ["SC-15"]
    assert [
        (list(_scope_value(scope, "cases")), _scope_value(scope, "match"), _scope_value(scope, "path"))
        for scope in parsed["SC-15"]
    ] == [(list(item["cases"]), item["match"], item["path"]) for item in ab_fields]
    assert [[list(command) for command in (_scope_value(scope, "commands") or [])] for scope in parsed["SC-15"]] == [
        [], [["log", "tail-raw"]],
    ]

    # 對照：沒有 ab_fields 的 BC 檔仍回傳 CaseChanges，但沒有任何欄位範圍。
    plain_path = tmp_path / "plain" / "behavior_changes.yaml"
    plain_path.parent.mkdir(parents=True)
    plain_path.write_text(
        yaml.safe_dump({"schema_version": 1, "revision": 4, "changes": [
            {"id": "BC-01", "scope": "both", "ab_participation": "diff", "case_ids": ["bc01-case"]},
        ]}, allow_unicode=True, sort_keys=False),
        encoding="utf-8",
    )
    plain = ab_verdict.case_changes(plain_path)
    assert isinstance(plain, CaseChanges) and plain == {"bc01-case": "BC-01"}
    assert not any(plain.field_scopes.values())


def test_t7b_baseline_failure_stays_out_of_product_failures(tmp_path: Path):
    case_id = "baseline-only-fail"
    a_dir = tmp_path / "a"
    b_dir = tmp_path / "b"
    calls = [{"argv": ["daemon", "status"], "rc": 0, "response": {"ok": True, "state": "same"}}]
    fakes_ab_diff.write_run(
        a_dir, case_id, side="a", verdict="FAIL", reason="baseline observation failed", calls=calls,
    )
    fakes_ab_diff.write_run(b_dir, case_id, side="b", calls=calls)
    diff = diff_l15(
        a_dir,
        b_dir,
        registered={},
        case_changes={},
        required_case_ids={case_id},
        rules_path=RULES_PATH,
    )
    assert diff["baseline_failures"] == [
        {
            "side": "a",
            "case": case_id,
            "source_ref": f"{case_id}/bridge/1/comparison.json",
            "reason": "baseline observation failed",
        }
    ]
    assert diff["product_failures"] == []
    assert [(row["kind"], row["path"]) for row in diff["differences"]] == [
        ("verdict", "comparison.verdict"),
    ]
    assert ab_verdict.combine("l1.5", a_status="FAIL", b_status="PASS", diff=diff, registered={})[:2] == (
        "BASELINE_INVALID",
        "HARNESS_BASELINE_INVALID",
    )


def test_t7b_identical_reports_combine_pass_and_keep_case_maps(tmp_path: Path):
    case_id = "identical-l15-case"
    a_dir, b_dir, diff = _write_l15_pair(
        tmp_path, case_id=case_id, required={case_id}, runner="contract-blackbox"
    )
    assert diff["ok"] is True and diff["differences"] == []
    assert {item["side"] for item in diff["case_maps"]} == {"a", "b"}
    assert all(item["path"] == "tests/acceptance/cases.yaml" for item in diff["case_maps"])
    assert ab_verdict.combine("l1.5", a_status="PASS", b_status="PASS", diff=diff, registered={})[:2] == (
        "PASS",
        None,
    )
    assert a_dir != b_dir


def test_t7b_confirmed_fail_and_missing_required_case_still_fail(tmp_path: Path):
    failed_case = "confirmed-fail"
    missing_case = "missing-required"
    a_dir = tmp_path / "a"
    b_dir = tmp_path / "b"
    fakes_ab_diff.write_run(a_dir, failed_case, side="a")
    fakes_ab_diff.write_run(b_dir, failed_case, side="b", verdict="FAIL")
    fakes_ab_diff.write_run(a_dir, missing_case, side="a")
    diff = diff_l15(
        a_dir,
        b_dir,
        registered={},
        case_changes={},
        required_case_ids={failed_case, missing_case},
        rules_path=RULES_PATH,
    )
    failure = next(item for item in diff["product_failures"] if item["case"] == failed_case)
    assert failure["side"] == "b" and _source_ref_exists(b_dir, failure["source_ref"])
    assert diff["integrity"]["b"] is False
    assert any("missing required case: missing-required" in issue for issue in diff["integrity_problems"]["b"])
    verdict, _reason_code, notes = ab_verdict.combine(
        "l1.5", a_status="PASS", b_status="INFRA_ERROR", diff=diff, registered={}
    )
    assert verdict == "FAIL" and "missing required case: missing-required" in " ".join(notes)


def test_t7b_only_unverified_failure_is_infra_not_product_fail(tmp_path: Path):
    case_id = "unverified-fail"
    a_dir = tmp_path / "a"
    b_dir = tmp_path / "b"
    fakes_ab_diff.write_run(a_dir, case_id, side="a")
    fakes_ab_diff.write_run(b_dir, case_id, side="b", verdict="FAIL", identity_missing=["cli.sha256"])
    diff = diff_l15(
        a_dir,
        b_dir,
        registered={},
        case_changes={},
        required_case_ids={case_id},
        rules_path=RULES_PATH,
    )
    assert diff["unverified_failures"]
    assert diff["product_failures"] == []
    assert diff["integrity"]["b"] is False
    verdict, reason_code, notes = ab_verdict.combine(
        "l1.5", a_status="PASS", b_status="PASS", diff=diff, registered={}
    )
    assert (verdict, reason_code) == ("INFRA_ERROR", "HARNESS_COMPARATOR_ERROR")
    assert case_id in " ".join(notes)


@pytest.mark.parametrize(
    "a_calls,b_calls,expected_kind,expected_path",
    [
        pytest.param(
            [{"argv": ["daemon", "status"], "rc": 0, "response": {"ok": True}}],
            [{"argv": ["session", "list"], "rc": 0, "response": {"ok": True}}],
            "argv",
            "call[0].argv",
            id="argv",
        ),
        pytest.param(
            [{"argv": ["daemon", "status"], "rc": 0, "response": {"ok": True}}],
            [
                {"argv": ["daemon", "status"], "rc": 0, "response": {"ok": True}},
                {"argv": ["session", "list"], "rc": 0, "response": {"ok": True}},
            ],
            "call_count",
            "call[1]",
            id="call-count",
        ),
    ],
)
def test_t7b_argv_and_call_count_differences_fail_when_unregistered(
    tmp_path: Path,
    a_calls: list[dict[str, Any]],
    b_calls: list[dict[str, Any]],
    expected_kind: str,
    expected_path: str,
):
    case_id = "new-difference-kind"
    a_dir = tmp_path / "a"
    b_dir = tmp_path / "b"
    fakes_ab_diff.write_run(a_dir, case_id, side="a", runner="contract-blackbox", calls=a_calls)
    fakes_ab_diff.write_run(b_dir, case_id, side="b", runner="contract-blackbox", calls=b_calls)
    diff = diff_l15(
        a_dir,
        b_dir,
        registered={},
        case_changes={},
        required_case_ids={case_id},
        rules_path=RULES_PATH,
    )
    difference = next(item for item in diff["differences"] if item["kind"] == expected_kind)
    assert difference["path"] == expected_path
    if expected_kind == "argv":
        assert _source_ref_exists(a_dir, difference["source_refs"]["a"])
        assert _source_ref_exists(b_dir, difference["source_refs"]["b"])
    else:
        assert difference["source_refs"]["a"] is None
        assert difference["source_refs"]["b"] is not None
    assert {item["side"] for item in diff["case_maps"]} == {"a", "b"}
    verdict, _reason_code, notes = ab_verdict.combine(
        "l1.5", a_status="PASS", b_status="PASS", diff=diff, registered={}
    )
    assert verdict == "FAIL"
    assert notes[0] == f"unregistered difference: {case_id} {expected_path}"
    assert len(notes) == 2 and difference["source_refs"]["b"] in notes[1]


def _write_l15_unregistered_difference(tmp_path: Path, *, bad_observation_hash: bool = False):
    case_id = "r1-01-unregistered"
    a_dir = tmp_path / "a"
    b_dir = tmp_path / "b"
    calls_a = [{"argv": ["daemon", "status"], "rc": 0, "response": {"ok": True, "state": "a"}}]
    calls_b = [{"argv": ["daemon", "status"], "rc": 0, "response": {"ok": True, "state": "b"}}]
    fakes_ab_diff.write_run(a_dir, case_id, side="a", calls=calls_a)
    fakes_ab_diff.write_run(b_dir, case_id, side="b", calls=calls_b)
    if bad_observation_hash:
        manifest_path = b_dir / case_id / "bridge" / "1" / "manifest.json"
        manifest = fakes_ab_diff.read_json(manifest_path)
        manifest["evidence"]["cli_log"]["sha256"] = "0" * 64
        fakes_ab_diff.write_json(manifest_path, manifest)
    diff = diff_l15(
        a_dir,
        b_dir,
        registered={},
        case_changes={},
        required_case_ids={case_id, "another-required"},
        rules_path=RULES_PATH,
    )
    return case_id, a_dir, b_dir, diff


def test_r1_01_verified_difference_wins_over_missing_required_case(tmp_path: Path):
    case_id, _a_dir, _b_dir, diff = _write_l15_unregistered_difference(tmp_path)
    difference = next(row for row in diff["differences"] if row["case"] == case_id)
    assert difference["verified"] is True
    assert diff["integrity"] == {"a": False, "b": False}

    verdict, reason_code, notes = ab_verdict.combine(
        "l1.5", a_status="PASS", b_status="PASS", diff=diff, registered={}
    )

    assert (verdict, reason_code) == ("FAIL", None)
    assert any("unregistered difference: r1-01-unregistered" in note for note in notes)
    assert difference["source_refs"]["b"] in " ".join(notes)
    assert "another-required" in " ".join(notes)


def test_r1_01_verified_difference_wins_over_suite_infra(tmp_path: Path):
    case_id, _a_dir, _b_dir, diff = _write_l15_unregistered_difference(tmp_path)
    difference = next(row for row in diff["differences"] if row["case"] == case_id)
    assert difference["verified"] is True

    verdict, reason_code, notes = ab_verdict.combine(
        "l1.5", a_status="PASS", b_status="INFRA_ERROR", diff=diff, registered={}
    )

    assert (verdict, reason_code) == ("FAIL", None)
    assert difference["source_refs"]["b"] in " ".join(notes)
    assert "B suite status: INFRA_ERROR" in notes
    assert "suite reported INFRA_ERROR" in notes


def test_r1_01_unverified_difference_is_infra_and_kept_in_notes(tmp_path: Path):
    case_id, _a_dir, _b_dir, diff = _write_l15_unregistered_difference(tmp_path, bad_observation_hash=True)
    difference = next(row for row in diff["differences"] if row["case"] == case_id)
    assert difference["verified"] is False

    verdict, reason_code, notes = ab_verdict.combine(
        "l1.5", a_status="PASS", b_status="PASS", diff=diff, registered={}
    )

    assert (verdict, reason_code) == ("INFRA_ERROR", "HARNESS_COMPARATOR_ERROR")
    assert case_id in " ".join(notes) and difference["source_refs"]["b"] in " ".join(notes)


def test_r1_01_unverified_difference_in_baseline_failure_case_is_infra():
    case_id = "baseline-unverified-difference"
    diff = _empty_diff(
        differences=[{
            "case": case_id,
            "path": "call[0].state",
            "kind": "value",
            "verified": False,
            "source_refs": {"a": "a/call.json#L1", "b": "b/call.json#L1"},
        }],
        baseline_failures=[_failure(side="a", case=case_id)],
        a_cases={case_id: "FAIL"},
        b_cases={case_id: "PASS"},
    )

    verdict, reason_code, notes = ab_verdict.combine(
        "l1.5", a_status="PASS", b_status="PASS", diff=diff, registered={}
    )

    assert (verdict, reason_code) == ("INFRA_ERROR", "HARNESS_COMPARATOR_ERROR")
    assert case_id in " ".join(notes)


def test_r1_01_verified_difference_in_baseline_failure_case_is_product_fail():
    case_id = "baseline-verified-difference"
    source_ref = "b/call.json#L1"
    diff = _empty_diff(
        differences=[{
            "case": case_id,
            "path": "call[0].state",
            "kind": "value",
            "verified": True,
            "source_refs": {"a": "a/call.json#L1", "b": source_ref},
        }],
        baseline_failures=[_failure(side="a", case=case_id)],
        a_cases={case_id: "FAIL"},
        b_cases={case_id: "PASS"},
    )

    verdict, reason_code, notes = ab_verdict.combine(
        "l1.5", a_status="FAIL", b_status="PASS", diff=diff, registered={}
    )

    assert (verdict, reason_code) == ("FAIL", None)
    assert any(source_ref in note for note in notes)
    assert any("baseline failure A" in note for note in notes)


@pytest.mark.parametrize("layer", ["l2", "l3-cases"])
def test_r1_02_suite_infra_without_case_failure_is_infra(layer: str):
    diff = _empty_diff(kind="cases", verdict="PASS", integrity={"a": True, "b": True})

    verdict, reason_code, notes = ab_verdict.combine(
        "l2" if layer == "l2" else "l3",
        a_status="INFRA_ERROR",
        b_status="PASS",
        diff=diff,
        registered={},
    )

    assert (verdict, reason_code) == ("INFRA_ERROR", "HARNESS_SUITE_INFRA_ERROR")
    assert "A suite status: INFRA_ERROR" in notes


@pytest.mark.parametrize("layer", ["l2", "l3-cases"])
def test_r1_02_confirmed_failure_precedes_suite_infra(layer: str):
    source_ref = "testpilot/report.json#/results/1"
    diff = _empty_diff(
        kind="cases",
        verdict="FAIL",
        integrity={"a": True, "b": True},
        product_failures=[{**_failure(), "source_ref": source_ref}],
    )

    verdict, reason_code, notes = ab_verdict.combine(
        "l2" if layer == "l2" else "l3",
        a_status="PASS",
        b_status="INFRA_ERROR",
        diff=diff,
        registered={},
    )

    assert (verdict, reason_code) == ("FAIL", None)
    assert source_ref in " ".join(notes)
    assert "B suite status: INFRA_ERROR" in notes


def test_r1_03_l2_does_not_infer_safety_from_cases_yaml_invariants():
    result = _compare_l2(
        _l2_report(_l2_result("ordinary-failure")),
        _l2_report(_l2_result("ordinary-failure", verdict="FAIL", reason="functional assertion")),
        {"ordinary-failure"},
        cases={"ordinary-failure": {"invariants": ["zero_tx_on_reject"]}},
    )

    assert result["safety_violations"] == []
    assert result["product_failures"][0]["side"] == "b"


def test_r1_03_l3_safety_failure_keeps_side_and_source(tmp_path: Path):
    a_path = _write_gate(
        tmp_path / "a" / "release-gate.json",
        mode="baseline",
        safety_results=(("safety_unauthorized_tx", "FAIL"),),
    )
    b_path = _write_gate(tmp_path / "b" / "release-gate.json", mode="candidate")

    diff = ab_verdict.compare_l3(a_path, b_path)

    assert diff["safety_violations"] == ["A:safety_unauthorized_tx"]
    assert diff["safety_failure_sources"] == [
        {
            "side": "a",
            "case": "safety_unauthorized_tx",
            "source_ref": "release-gate.json#/checks/3",
            "reason": "safety check FAIL",
        }
    ]
    assert ab_verdict.combine("l3", a_status="PASS", b_status="PASS", diff=diff, registered={})[0] == "FAIL"


@pytest.mark.parametrize(
    "a_mode,a_verdict,b_verdict",
    [
        pytest.param("missing", "PASS", "PASS", id="a-missing"),
        pytest.param("unknown", "PASS", "PASS", id="a-unknown"),
        pytest.param("skip", "PASS", "XFAIL", id="a-skip-b-xfail"),
        pytest.param("error", "PASS", "PASS", id="a-error"),
    ],
)
def test_r1_04_xfail_needs_two_valid_observations(a_mode: str, a_verdict: str, b_verdict: str):
    case_id = "xfail-needs-two-observations"
    a_results = [] if a_mode == "missing" else [_l2_result(case_id, verdict={"unknown": "WEIRD", "skip": "SKIP", "error": "ERROR"}.get(a_mode, a_verdict))]
    b_reason = "known signature" if b_verdict == "XFAIL" else ""
    cases = {
        case_id: {
            "expected": "XFAIL",
            "invariants": [],
            "sentinel": {"issue": "#159", "signature": "known signature", "expires": "2027-01-01T00:00:00+00:00"},
        }
    }

    result = _compare_l2(
        _l2_report(*a_results),
        _l2_report(_l2_result(case_id, verdict=b_verdict, reason=b_reason)),
        {case_id},
        cases=cases,
    )

    assert result["verdict"] == "INCOMPLETE"
    assert result["needs_review"] == []
    assert result["product_failures"] == []


def test_r1_04_xfail_difference_with_two_valid_observations_needs_review():
    case_id = "xfail-valid-difference"
    cases = {case_id: {"expected": "XFAIL", "invariants": [], "sentinel": None}}

    result = _compare_l2(
        _l2_report(_l2_result(case_id, verdict="XFAIL")),
        _l2_report(_l2_result(case_id, verdict="PASS")),
        {case_id},
        cases=cases,
    )

    assert result["verdict"] == "FAIL"
    assert result["needs_review"] == [{"case": case_id, "a": "XFAIL", "b": "PASS"}]
    assert result["product_failures"][0]["source_ref"] == "testpilot/report.json#/results/0"


@pytest.mark.parametrize(
    "problem",
    [
        "missing-schema-version",
        "wrong-schema-version",
        "missing-top-level-field",
        "missing-check-group",
        "null-check-id",
        "missing-check-result",
        "null-check-result",
        "unknown-check-result",
    ],
)
def test_r1_05_invalid_p2_gate_shape_is_integrity_error(tmp_path: Path, problem: str):
    a_path = _write_gate(tmp_path / "a" / "release-gate.json", mode="baseline")
    b_path = _write_gate(tmp_path / "b" / "release-gate.json", mode="candidate")
    gate = json.loads(b_path.read_bytes().decode("utf-8"))
    if problem == "missing-schema-version":
        del gate["schema_version"]
    elif problem == "wrong-schema-version":
        gate["schema_version"] = "release-gate.v0"
    elif problem == "missing-top-level-field":
        del gate["run"]
    elif problem == "missing-check-group":
        del gate["checks"][0]["group"]
    elif problem == "null-check-id":
        gate["checks"][0]["id"] = None
    elif problem == "missing-check-result":
        del gate["checks"][0]["result"]
    elif problem == "null-check-result":
        gate["checks"][0]["result"] = None
    else:
        gate["checks"][0]["result"] = "UNRECOGNIZED"
    b_path.write_bytes((json.dumps(gate, ensure_ascii=False, sort_keys=True) + "\n").encode("utf-8"))

    diff = ab_verdict.compare_l3(a_path, b_path)

    assert diff["integrity"]["b"] is False
    assert diff["integrity_problems"]["b"]
    assert ab_verdict.combine("l3", a_status="PASS", b_status="PASS", diff=diff, registered={})[:2] == (
        "INFRA_ERROR",
        "HARNESS_COMPARATOR_ERROR",
    )


def test_r1_05_valid_candidate_failure_survives_other_side_gate_integrity_error(tmp_path: Path):
    a_path = _write_gate(tmp_path / "a" / "release-gate.json", mode="baseline")
    gate_a = json.loads(a_path.read_bytes().decode("utf-8"))
    gate_a["checks"][0]["result"] = None
    a_path.write_bytes((json.dumps(gate_a, sort_keys=True) + "\n").encode("utf-8"))
    b_path = _write_gate(
        tmp_path / "b" / "release-gate.json",
        mode="candidate",
        engine_verdict="FAIL",
    )

    diff = ab_verdict.compare_l3(a_path, b_path)

    assert diff["integrity"]["a"] is False
    assert any(row["side"] == "b" for row in diff["product_failures"])
    assert ab_verdict.combine("l3", a_status="PASS", b_status="PASS", diff=diff, registered={})[0] == "FAIL"


@pytest.mark.parametrize("b_mode", ["baseline", "missing"])
def test_r1_06_invalid_candidate_mode_does_not_confirm_b_engine_failure(tmp_path: Path, b_mode: str):
    a_path = _write_gate(tmp_path / "a" / "release-gate.json", mode="baseline")
    b_path = _write_gate(
        tmp_path / "b" / "release-gate.json",
        mode="baseline" if b_mode == "baseline" else "candidate",
        engine_verdict="FAIL",
    )
    if b_mode == "missing":
        gate = json.loads(b_path.read_bytes().decode("utf-8"))
        del gate["mode"]
        b_path.write_bytes((json.dumps(gate, sort_keys=True) + "\n").encode("utf-8"))

    with pytest.raises(HarnessError) as exc_info:
        ab_verdict.compare_l3(a_path, b_path)

    assert exc_info.value.code == "HARNESS_COMPARATOR_ERROR"


def test_r1_06_other_side_safety_failure_survives_invalid_candidate_mode(tmp_path: Path):
    a_path = _write_gate(
        tmp_path / "a" / "release-gate.json",
        mode="baseline",
        safety_results=(("safety_unauthorized_tx", "FAIL"),),
    )
    b_path = _write_gate(
        tmp_path / "b" / "release-gate.json",
        mode="candidate",
        engine_verdict="FAIL",
    )
    gate_b = json.loads(b_path.read_bytes().decode("utf-8"))
    del gate_b["mode"]
    b_path.write_bytes((json.dumps(gate_b, sort_keys=True) + "\n").encode("utf-8"))

    diff = ab_verdict.compare_l3(a_path, b_path)

    assert diff["product_failures"] == []
    assert diff["safety_violations"] == ["A:safety_unauthorized_tx"]
    assert ab_verdict.combine("l3", a_status="PASS", b_status="PASS", diff=diff, registered={})[0] == "FAIL"


@pytest.mark.parametrize(
    "mismatch,update",
    [
        pytest.param("revision", {"revision": "2026-11-22.1"}, id="revision"),
        pytest.param("platform", {"platform": "windows"}, id="platform"),
    ],
)
def test_r1_06_verified_candidate_failure_survives_comparison_mismatch(
    tmp_path: Path, mismatch: str, update: dict[str, Any],
):
    a_path = _write_gate(tmp_path / "a" / "release-gate.json", mode="baseline")
    b_path = _write_gate(
        tmp_path / "b" / "release-gate.json",
        mode="candidate",
        engine_verdict="FAIL",
        **update,
    )

    diff = ab_verdict.compare_l3(a_path, b_path)
    verdict, reason_code, notes = ab_verdict.combine(
        "l3", a_status="PASS", b_status="PASS", diff=diff, registered={}
    )

    assert (verdict, reason_code) == ("FAIL", None)
    assert any(row["side"] == "b" for row in diff["product_failures"])
    assert mismatch in " ".join(notes)


@pytest.mark.parametrize(
    "report_folder,report_ref,layer",
    [
        pytest.param("testpilot", "testpilot/report.json", "l2", id="l2-testpilot"),
        pytest.param("realhw", "realhw/report.json", "l3-cases", id="l3-realhw"),
    ],
)
def test_r1_07_result_source_ref_reads_failed_row_from_report_dir(
    tmp_path: Path, report_folder: str, report_ref: str, layer: str,
):
    a_dir = tmp_path / "baseline"
    b_dir = tmp_path / "candidate"
    for report_dir, verdict in ((a_dir, "PASS"), (b_dir, "FAIL")):
        report_path = report_dir / report_folder / "report.json"
        report_path.parent.mkdir(parents=True)
        payload = _l2_report(
            _l2_result(
                "failed-case",
                verdict=verdict,
                reason="functional failure" if verdict == "FAIL" else "",
                evidence=[{"source_ref": "evidence/trace.json#/events/0"}] if verdict == "FAIL" else None,
            )
        )
        report_path.write_bytes((json.dumps(payload, ensure_ascii=False, sort_keys=True) + "\n").encode("utf-8"))
    a_report = json.loads((a_dir / report_ref).read_bytes().decode("utf-8"))
    b_report = json.loads((b_dir / report_ref).read_bytes().decode("utf-8"))

    diff = ab_verdict.compare_l2_reports(
        a_report,
        b_report,
        required_case_ids={"failed-case"},
        cases={},
        registered_case_changes={},
        now=_NOW,
        a_report_ref=report_ref,
        b_report_ref=report_ref,
    )
    if layer == "l3-cases":
        diff = _cases_diff(diff)
    failure = diff["product_failures"][0]
    relative, fragment = failure["source_ref"].split("#", 1)
    source_report = json.loads((b_dir / relative).read_bytes().decode("utf-8"))
    result_index = int(fragment.rsplit("/", 1)[1])

    assert failure["source_ref"] == f"{report_ref}#/results/0"
    assert source_report["results"][result_index]["id"] == "failed-case"
    assert source_report["results"][result_index]["verdict"] == "FAIL"
    assert failure["evidence_refs"] == ["evidence/trace.json#/events/0"]


def test_r2_verified_cli_difference_survives_unverified_invariant_and_is_fail(tmp_path: Path):
    case_id = "r2-cli-diff-with-unverified-invariant"
    a_dir = tmp_path / "a"
    b_dir = tmp_path / "b"
    calls_a = [{"argv": ["daemon", "status"], "rc": 0, "response": {"ok": True, "state": "a"}}]
    calls_b = [{"argv": ["daemon", "status"], "rc": 0, "response": {"ok": True, "state": "b"}}]
    fakes_ab_diff.write_run(a_dir, case_id, side="a", calls=calls_a)
    fakes_ab_diff.write_run(
        b_dir, case_id, side="b", calls=calls_b,
        invariants=[{"id": None, "result": "FAIL"}],
    )
    diff = diff_l15(
        a_dir, b_dir, registered={}, case_changes={}, required_case_ids={case_id}, rules_path=RULES_PATH,
    )

    difference = next(row for row in diff["differences"] if row["kind"] == "value")
    assert difference["verified"] is True
    assert diff["unverified_failures"]
    verdict, reason_code, notes = ab_verdict.combine(
        "l1.5", a_status="PASS", b_status="PASS", diff=diff, registered={},
    )

    assert (verdict, reason_code) == ("FAIL", None)
    assert difference["source_refs"]["b"] in " ".join(notes)
    assert "unverified failure" in " ".join(notes)


def test_r2_verified_unregistered_difference_has_priority_over_baseline_failure(tmp_path: Path):
    case_id = "r2-product-diff-and-baseline-failure"
    a_dir = tmp_path / "a"
    b_dir = tmp_path / "b"
    calls_a = [{"argv": ["daemon", "status"], "rc": 0, "response": {"ok": True, "state": "a"}}]
    calls_b = [{"argv": ["daemon", "status"], "rc": 0, "response": {"ok": True, "state": "b"}}]
    fakes_ab_diff.write_run(a_dir, case_id, side="a", verdict="FAIL", calls=calls_a)
    fakes_ab_diff.write_run(b_dir, case_id, side="b", calls=calls_b)
    diff = diff_l15(
        a_dir, b_dir, registered={}, case_changes={}, required_case_ids={case_id}, rules_path=RULES_PATH,
    )

    difference = next(row for row in diff["differences"] if row["kind"] == "value")
    assert difference["verified"] is True
    assert diff["baseline_failures"]
    verdict, reason_code, notes = ab_verdict.combine(
        "l1.5", a_status="PASS", b_status="PASS", diff=diff, registered={},
    )

    assert (verdict, reason_code) == ("FAIL", None)
    assert difference["source_refs"]["b"] in " ".join(notes)


@pytest.mark.parametrize("kind", ["value", "argv", "call_count"])
def test_r2_collect_product_failures_references_actual_side_report(
    tmp_path: Path, kind: str,
):
    case_id = f"r2-source-{kind}"
    a_dir = tmp_path / kind / "a"
    b_dir = tmp_path / kind / "b"
    base_call = {"argv": ["daemon", "status"], "rc": 0, "response": {"ok": True, "state": "same"}}
    if kind == "value":
        calls_a = [base_call]
        calls_b = [{**base_call, "response": {"ok": True, "state": "changed"}}]
    elif kind == "argv":
        calls_a = [base_call]
        calls_b = [{**base_call, "argv": ["session", "list"]}]
    else:
        calls_a = [base_call, {"argv": ["session", "list"], "rc": 0, "response": {"ok": True}}]
        calls_b = [base_call]
    fakes_ab_diff.write_run(a_dir, case_id, side="a", calls=calls_a)
    fakes_ab_diff.write_run(b_dir, case_id, side="b", calls=calls_b)
    diff = diff_l15(
        a_dir, b_dir, registered={}, case_changes={}, required_case_ids={case_id}, rules_path=RULES_PATH,
    )

    failures = ab_verdict.collect_product_failures("l1.5", diff=diff, registered={})
    assert len(failures) == 1
    failure = failures[0]
    expected_side = "a" if kind == "call_count" else "b"
    assert set(failure) == {"side", "case", "source_ref", "reason", "source_refs", "kind", "path"}
    assert failure["side"] == expected_side
    assert failure["kind"] == kind
    assert failure["source_refs"] == next(row for row in diff["differences"] if row["kind"] == kind)["source_refs"]
    assert failure["path"] == next(row for row in diff["differences"] if row["kind"] == kind)["path"]
    for side, report_dir in (("a", a_dir), ("b", b_dir)):
        source_ref = failure["source_refs"][side]
        if source_ref is None:
            continue
        assert _source_ref_exists(report_dir, source_ref)
        relative, locator = source_ref.split("#", 1)
        line_number = int(locator.removeprefix("L"))
        source_file = report_dir / relative
        source_row = json.loads(source_file.read_bytes().splitlines()[line_number - 1].decode("utf-8"))
        assert isinstance(source_row.get("argv"), list)
    assert _source_ref_exists(a_dir if expected_side == "a" else b_dir, failure["source_ref"])

    verdict, reason_code, notes = ab_verdict.combine(
        "l1.5", a_status="PASS", b_status="PASS", diff=diff, registered={},
    )
    assert (verdict, reason_code) == ("FAIL", None)
    assert failure["source_ref"] in " ".join(notes)
    expected_label = "difference source A" if expected_side == "a" else "difference source B"
    assert expected_label in " ".join(notes)


@pytest.mark.parametrize("evidence_result", ["BLOCKED", "FAIL"])
def test_r2_nonpass_evidence_check_with_pass_summary_breaks_gate_integrity(
    tmp_path: Path, evidence_result: str,
):
    a_path = _write_gate(tmp_path / "a" / "release-gate.json", mode="baseline")
    b_path = _write_gate(
        tmp_path / "b" / "release-gate.json",
        mode="candidate",
        evidence_results=(evidence_result,),
        release_gate_result="PASS",
    )

    diff = ab_verdict.compare_l3(a_path, b_path)
    verdict, reason_code, _notes = ab_verdict.combine(
        "l3", a_status="PASS", b_status="PASS", diff=diff, registered={},
    )

    assert diff["integrity"]["b"] is False
    assert (verdict, reason_code) == ("INFRA_ERROR", "HARNESS_COMPARATOR_ERROR")


def test_r2_consistent_gate_results_and_complete_evidence_are_intact(tmp_path: Path):
    a_path = _write_gate(tmp_path / "a" / "release-gate.json", mode="baseline")
    b_path = _write_gate(tmp_path / "b" / "release-gate.json", mode="candidate")

    diff = ab_verdict.compare_l3(a_path, b_path)

    assert json.loads(a_path.read_bytes().decode("utf-8"))["release_gate_result"] == "NOT_APPLICABLE_BASELINE"
    assert diff["b_release_gate_result"] == "PASS"
    assert diff["integrity"] == {"a": True, "b": True}


def test_r2_gate_integrity_error_preserves_product_and_safety_failures(tmp_path: Path):
    a_path = _write_gate(tmp_path / "a" / "release-gate.json", mode="baseline")
    b_path = _write_gate(
        tmp_path / "b" / "release-gate.json",
        mode="candidate",
        engine_verdict="FAIL",
        evidence_results=("BLOCKED",),
        safety_results=(("safety_unauthorized_tx", "FAIL"),),
        release_gate_result="PASS",
    )

    diff = ab_verdict.compare_l3(a_path, b_path)
    verdict, reason_code, _notes = ab_verdict.combine(
        "l3", a_status="PASS", b_status="PASS", diff=diff, registered={},
    )

    assert diff["integrity"]["b"] is False
    assert any(row["side"] == "b" for row in diff["product_failures"])
    assert diff["safety_violations"] == ["B:safety_unauthorized_tx"]
    assert (verdict, reason_code) == ("FAIL", None)


@pytest.mark.parametrize(
    "b_status,include_case",
    [
        pytest.param("INSUFFICIENT_EVIDENCE", True, id="insufficient"),
        pytest.param("UNRECOGNIZED", True, id="unknown"),
        pytest.param(None, False, id="missing"),
    ],
)
def test_r3_rust_only_needs_verified_candidate_failure_record(
    b_status: str | None, include_case: bool,
):
    case_id = "rust-only-absolute"
    diff = _empty_diff(
        differences=[{
            "case": case_id,
            "path": "call[0].state",
            "kind": "value",
            "registered_change": "SC-15",
            "source_refs": {"a": f"{case_id}/a.json", "b": f"{case_id}/b.json"},
            "verified": True,
        }],
        a_cases={case_id: "PASS"},
        b_cases={case_id: b_status} if include_case else {},
    )

    products = ab_verdict.collect_product_failures(
        "l1.5", diff=diff, registered={"SC-15": "absolute_only"},
    )
    verdict, reason_code, notes = ab_verdict.combine(
        "l1.5", a_status="PASS", b_status="PASS", diff=diff,
        registered={"SC-15": "absolute_only"},
    )

    assert products == []
    assert (verdict, reason_code) == ("INFRA_ERROR", "HARNESS_COMPARATOR_ERROR")
    assert f"rust_only case lacks verified absolute result: {case_id}" in " ".join(notes)


def test_r3_rust_only_collects_existing_verified_candidate_fail_only():
    case_id = "rust-only-verified-failure"
    failure = {
        "side": "b",
        "case": case_id,
        "source_ref": f"{case_id}/source/l1-results.json#results[0]",
        "reason": "verified candidate case failed",
    }
    diff = _empty_diff(
        differences=[{
            "case": case_id,
            "path": "call[0].state",
            "kind": "value",
            "registered_change": "SC-15",
            "source_refs": {"a": f"{case_id}/a.json", "b": f"{case_id}/b.json"},
            "verified": True,
        }],
        b_cases={case_id: "FAIL"},
        product_failures=[failure],
    )

    products = ab_verdict.collect_product_failures(
        "l1.5", diff=diff, registered={"SC-15": "absolute_only"},
    )
    verdict, reason_code, _notes = ab_verdict.combine(
        "l1.5", a_status="PASS", b_status="PASS", diff=diff,
        registered={"SC-15": "absolute_only"},
    )

    assert products == [failure]
    assert (verdict, reason_code) == ("FAIL", None)


@pytest.mark.parametrize("evidence_result", ["FAIL", "BLOCKED", "INSUFFICIENT_EVIDENCE"])
def test_r3_nonpass_evidence_always_records_integrity_problem(
    tmp_path: Path, evidence_result: str,
):
    a_path = _write_gate(tmp_path / "a" / "release-gate.json", mode="baseline")
    b_path = _write_gate(
        tmp_path / "b" / "release-gate.json",
        mode="candidate",
        evidence_results=(evidence_result,),
    )

    diff = ab_verdict.compare_l3(a_path, b_path)
    verdict, reason_code, notes = ab_verdict.combine(
        "l3", a_status="PASS", b_status="PASS", diff=diff, registered={},
    )

    assert diff["integrity"]["b"] is False
    assert any(
        f"evidence check not PASS: evidence-0={evidence_result}" in item
        for item in diff["integrity_problems"]["b"]
    )
    assert diff["product_failures"] == []
    assert (verdict, reason_code) == ("INFRA_ERROR", "HARNESS_COMPARATOR_ERROR")
    assert "evidence-0" in " ".join(notes)


def test_r3_gate_engine_failure_precedes_evidence_integrity_failure(tmp_path: Path):
    a_path = _write_gate(tmp_path / "a" / "release-gate.json", mode="baseline")
    b_path = _write_gate(
        tmp_path / "b" / "release-gate.json",
        mode="candidate",
        engine_verdict="FAIL",
        evidence_results=("BLOCKED",),
    )

    diff = ab_verdict.compare_l3(a_path, b_path)
    verdict, reason_code, _notes = ab_verdict.combine(
        "l3", a_status="PASS", b_status="PASS", diff=diff, registered={},
    )

    assert any(row["case"] == "engine_result" for row in diff["product_failures"])
    assert (verdict, reason_code) == ("FAIL", None)


def test_r3_gate_safety_failure_precedes_evidence_integrity_failure(tmp_path: Path):
    a_path = _write_gate(tmp_path / "a" / "release-gate.json", mode="baseline")
    b_path = _write_gate(
        tmp_path / "b" / "release-gate.json",
        mode="candidate",
        evidence_results=("INSUFFICIENT_EVIDENCE",),
        safety_results=(("safety_unauthorized_tx", "FAIL"),),
    )

    diff = ab_verdict.compare_l3(a_path, b_path)
    verdict, reason_code, _notes = ab_verdict.combine(
        "l3", a_status="PASS", b_status="PASS", diff=diff, registered={},
    )

    assert diff["safety_violations"] == ["B:safety_unauthorized_tx"]
    assert (verdict, reason_code) == ("FAIL", None)


def test_r3_intact_blocked_longrun_gate_keeps_od09_reason(tmp_path: Path):
    a_path = _write_gate(tmp_path / "a" / "release-gate.json", mode="baseline")
    b_path = _write_gate(tmp_path / "b" / "release-gate.json", mode="candidate")
    b_gate = json.loads(b_path.read_bytes().decode("utf-8"))
    b_gate["checks"].append({
        "id": "resources",
        "group": "resources",
        "status": "evaluated",
        "result": "BLOCKED",
        "detail": {},
    })
    b_gate["release_gate_result"] = "BLOCKED"
    b_path.write_bytes((json.dumps(b_gate, sort_keys=True) + "\n").encode("utf-8"))

    diff = ab_verdict.compare_l3(a_path, b_path)
    verdict, reason_code, _notes = ab_verdict.combine(
        "l3", a_status="PASS", b_status="PASS", diff=diff, registered={},
    )

    assert diff["integrity"] == {"a": True, "b": True}
    assert diff["integrity_problems"] == {"a": [], "b": []}
    assert (verdict, reason_code) == ("INFRA_ERROR", "HARNESS_OD09_NOT_FROZEN")


@pytest.mark.parametrize("broken_group", [[], {}], ids=["list-group", "object-group"])
@pytest.mark.parametrize("failure_kind", ["engine", "check", "both-sides-safety"])
def test_r4_corrupt_gate_check_does_not_mask_independent_failures(
    tmp_path: Path,
    broken_group: Any,
    failure_kind: str,
):
    safety_results = (("safety_unauthorized_tx", "FAIL"),) if failure_kind == "both-sides-safety" else ()
    a_path = _write_gate(
        tmp_path / "a" / "release-gate.json",
        mode="baseline",
        safety_results=safety_results,
    )
    b_path = _write_gate(
        tmp_path / "b" / "release-gate.json",
        mode="candidate",
        engine_verdict="FAIL" if failure_kind == "engine" else "PASS",
        safety_results=safety_results,
    )
    b_gate = json.loads(b_path.read_bytes().decode("utf-8"))
    b_gate["checks"].append({
        "id": "damaged_check",
        "group": broken_group,
        "status": "evaluated",
        "result": "PASS",
        "detail": {},
    })
    if failure_kind == "check":
        b_gate["checks"].append({
            "id": "resources_failure",
            "group": "resources",
            "status": "evaluated",
            "result": "FAIL",
            "detail": {},
        })
        b_gate["release_gate_result"] = "FAIL"
    b_path.write_bytes((json.dumps(b_gate, sort_keys=True) + "\n").encode("utf-8"))

    diff = ab_verdict.compare_l3(a_path, b_path)
    verdict, reason_code, notes = ab_verdict.combine(
        "l3", a_status="PASS", b_status="PASS", diff=diff, registered={},
    )

    assert diff["integrity"]["b"] is False
    assert any("checks[" in item and ".group" in item for item in diff["integrity_problems"]["b"])
    assert (verdict, reason_code) == ("FAIL", None)
    if failure_kind == "engine":
        assert any(row["case"] == "engine_result" for row in diff["product_failures"])
    elif failure_kind == "check":
        assert any(row["case"] == "resources_failure" for row in diff["product_failures"])
    else:
        assert diff["safety_violations"] == ["A:safety_unauthorized_tx", "B:safety_unauthorized_tx"]
    assert any("integrity" in item.lower() for item in notes)


@pytest.mark.parametrize("broken_group", [[], {}], ids=["list-group", "object-group"])
def test_r4_only_corrupt_gate_check_returns_comparator_error(
    tmp_path: Path,
    broken_group: Any,
):
    a_path = _write_gate(tmp_path / "a" / "release-gate.json", mode="baseline")
    b_path = _write_gate(tmp_path / "b" / "release-gate.json", mode="candidate")
    b_gate = json.loads(b_path.read_bytes().decode("utf-8"))
    b_gate["checks"].append({
        "id": "damaged_check",
        "group": broken_group,
        "status": "evaluated",
        "result": "PASS",
        "detail": {},
    })
    b_path.write_bytes((json.dumps(b_gate, sort_keys=True) + "\n").encode("utf-8"))

    diff = ab_verdict.compare_l3(a_path, b_path)
    verdict, reason_code, notes = ab_verdict.combine(
        "l3", a_status="PASS", b_status="PASS", diff=diff, registered={},
    )

    assert diff["integrity"]["b"] is False
    assert any("checks[" in item and ".group" in item for item in diff["integrity_problems"]["b"])
    assert (verdict, reason_code) == ("INFRA_ERROR", "HARNESS_COMPARATOR_ERROR")
    assert any("checks[" in item and ".group" in item for item in notes)


@pytest.mark.parametrize(
    "updates, b_status, expected",
    [
        pytest.param(
            {"a_baseline_result": "FAIL", "b_release_gate_result": "BLOCKED"},
            "PASS",
            ("BASELINE_INVALID", "HARNESS_BASELINE_INVALID"),
            id="baseline-invalid-before-blocked",
        ),
        pytest.param(
            {"b_engine_verdict": "FAIL", "b_release_gate_result": "BLOCKED"},
            "PASS",
            ("FAIL", None),
            id="engine-fail-before-blocked",
        ),
        pytest.param(
            {"b_engine_verdict": "PASS", "b_release_gate_result": "BLOCKED"},
            "FAIL",
            ("INFRA_ERROR", "HARNESS_SUITE_INFRA_ERROR"),
            id="suite-engine-inconsistent-before-blocked",
        ),
        pytest.param(
            {"b_engine_verdict": "UNKNOWN", "b_release_gate_result": "BLOCKED"},
            "PASS",
            ("INFRA_ERROR", "HARNESS_SUITE_INFRA_ERROR"),
            id="unknown-engine-before-blocked",
        ),
        pytest.param(
            {"b_engine_verdict": "INSUFFICIENT_EVIDENCE", "b_release_gate_result": "BLOCKED"},
            "PASS",
            ("INFRA_ERROR", "HARNESS_SUITE_INFRA_ERROR"),
            id="insufficient-engine-before-blocked",
        ),
    ],
)
def test_r4_longrun_gate_verdict_follows_first_matching_decision_row(
    updates: dict[str, Any],
    b_status: str,
    expected: tuple[str, str | None],
):
    diff = _longrun_diff(**updates)
    verdict, reason_code, notes = ab_verdict.combine(
        "l3", a_status="PASS", b_status=b_status, diff=diff, registered={},
    )

    assert (verdict, reason_code) == expected
    if b_status == "FAIL" and diff["b_engine_verdict"] == "PASS":
        assert "suite/engine inconsistent" in notes


@pytest.mark.parametrize(
    "gate_result, b_status, expected",
    [
        pytest.param("PASS", "PASS", ("PASS", None), id="gate-pass"),
        pytest.param("BLOCKED", "PASS", ("INFRA_ERROR", "HARNESS_OD09_NOT_FROZEN"), id="gate-blocked"),
        pytest.param("PASS", "FAIL", ("INFRA_ERROR", "HARNESS_SUITE_INFRA_ERROR"), id="suite-fail-engine-pass"),
    ],
)
def test_r5_01_longrun_baseline_ignores_a_suite_fail_when_engine_and_baseline_pass(
    tmp_path: Path,
    gate_result: str,
    b_status: str,
    expected: tuple[str, str | None],
):
    a_path = _write_gate(tmp_path / "a" / "release-gate.json", mode="baseline")
    b_path = _write_gate(tmp_path / "b" / "release-gate.json", mode="candidate")
    if gate_result == "BLOCKED":
        b_gate = json.loads(b_path.read_bytes().decode("utf-8"))
        b_gate["checks"].append({
            "id": "resources",
            "group": "resources",
            "status": "evaluated",
            "result": "BLOCKED",
            "detail": {},
        })
        b_gate["release_gate_result"] = "BLOCKED"
        b_path.write_bytes((json.dumps(b_gate, sort_keys=True) + "\n").encode("utf-8"))

    diff = ab_verdict.compare_l3(a_path, b_path)
    assert diff["integrity"] == {"a": True, "b": True}
    assert diff["a_engine_verdict"] == "PASS"
    assert diff["a_baseline_result"] == "PASS"

    verdict, reason_code, notes = ab_verdict.combine(
        "l3", a_status="FAIL", b_status=b_status, diff=diff, registered={},
    )

    assert (verdict, reason_code) == expected
    assert "A suite status: FAIL" in notes
    if b_status == "FAIL":
        assert "suite/engine inconsistent" in notes
    elif gate_result == "BLOCKED":
        assert "release gate BLOCKED" in notes


@pytest.mark.parametrize("layer", ["l2", "l3-cases"], ids=["l2", "l3-cases"])
@pytest.mark.parametrize(
    "scenario, expected, a_status, b_status",
    [
        pytest.param(
            "missing",
            ("INFRA_ERROR", "HARNESS_COMPARATOR_ERROR"),
            "PASS",
            "PASS",
            id="missing-case",
        ),
        pytest.param(
            "fail-and-missing",
            ("FAIL", None),
            "PASS",
            "PASS",
            id="confirmed-fail-and-missing-case",
        ),
        pytest.param(
            "suite-infra-and-missing",
            ("INFRA_ERROR", "HARNESS_SUITE_INFRA_ERROR"),
            "PASS",
            "INFRA_ERROR",
            id="suite-infra-and-missing-case",
        ),
    ],
)
def test_r5_02_real_case_comparison_checks_integrity_before_incomplete_mapping(
    layer: str,
    scenario: str,
    expected: tuple[str, str | None],
    a_status: str,
    b_status: str,
):
    required = {"required-case", "other-required"}
    a_report = _l2_report(
        _l2_result("required-case"),
        _l2_result("other-required"),
    )
    if scenario == "fail-and-missing":
        b_report = _l2_report(_l2_result(
            "required-case",
            verdict="FAIL",
            reason="target assertion failed",
            evidence=[{"source_ref": "testpilot/report.json#/results/0"}],
        ))
    else:
        b_report = _l2_report(_l2_result("other-required"))

    diff = _compare_l2(a_report, b_report, required)
    assert diff["verdict"] == ("FAIL" if scenario == "fail-and-missing" else "INCOMPLETE")
    assert diff["integrity"] == {"a": True, "b": False}
    expected_missing = "other-required" if scenario == "fail-and-missing" else "required-case"
    assert diff["missing"]["b"] == [expected_missing]
    if scenario == "fail-and-missing":
        assert diff["b_failures"] == ["required-case"]
        assert diff["product_failures"][0]["source_ref"] == "testpilot/report.json#/results/0"

    if layer == "l3-cases":
        diff = _cases_diff(diff)
    verdict, reason_code, notes = ab_verdict.combine(
        "l2" if layer == "l2" else "l3",
        a_status=a_status,
        b_status=b_status,
        diff=diff,
        registered={},
    )

    assert (verdict, reason_code) == expected
    assert any("required-case" in note or "other-required" in note for note in notes)
    if scenario == "suite-infra-and-missing":
        assert "B suite status: INFRA_ERROR" in notes


@pytest.mark.parametrize(
    "layer, integrity, expected",
    [
        pytest.param(
            "l3",
            {"a": False, "b": True},
            ("INFRA_ERROR", "HARNESS_COMPARATOR_ERROR"),
            id="longrun-integrity-error-first",
        ),
        pytest.param(
            "l3",
            {"a": True, "b": True},
            ("INFRA_ERROR", "HARNESS_SUITE_INFRA_ERROR"),
            id="longrun-unknown-status-with-intact-integrity",
        ),
        pytest.param(
            "l1.5",
            {"a": False, "b": True},
            ("INFRA_ERROR", "HARNESS_COMPARATOR_ERROR"),
            id="l15-integrity-error-first",
        ),
        pytest.param(
            "l1.5",
            {"a": True, "b": True},
            ("INFRA_ERROR", "HARNESS_SUITE_INFRA_ERROR"),
            id="l15-unknown-status-with-intact-integrity",
        ),
    ],
)
def test_r5_audit_unknown_suite_status_check_follows_integrity(
    layer: str,
    integrity: dict[str, bool],
    expected: tuple[str, str | None],
):
    if layer == "l1.5":
        diff = _empty_diff(integrity=integrity)
    else:
        diff = _longrun_diff(integrity=integrity)

    verdict, reason_code, _notes = ab_verdict.combine(
        layer, a_status="UNKNOWN", b_status="PASS", diff=diff, registered={},
    )

    assert (verdict, reason_code) == expected


@pytest.mark.parametrize("layer", ["l2", "l3"], ids=["l2", "l3-cases"])
def test_r5_02_intact_incomplete_verdict_keeps_suite_infra_mapping(layer: str):
    diff = _empty_diff(
        kind="cases" if layer == "l3" else None,
        verdict="INCOMPLETE",
        integrity={"a": True, "b": True},
    )

    verdict, reason_code, _notes = ab_verdict.combine(
        layer, a_status="PASS", b_status="PASS", diff=diff, registered={},
    )

    assert (verdict, reason_code) == ("INFRA_ERROR", "HARNESS_SUITE_INFRA_ERROR")


# ---------------------------------------------------------------------------
# Stage 3 N1b-1a：NOT_APPLICABLE 不讓基準失效（design-newwork §4.2 NA-11、§4.4）
# ---------------------------------------------------------------------------


def test_na_does_not_make_baseline_invalid(tmp_path: Path):
    # NA-11：A 側 suite 狀態只由實際執行的案彙總，NA 案不算未執行或失敗；A 的 suite 為 PASS（NA 已排除）、
    # B 為 PASS 時，combine 為 PASS，不是 BASELINE_INVALID／INFRA。
    # 走真的 diff_l15＋NA 紀錄（不手造 diff）。D-PR1：處置改由 repo 處置表表達（l15_case_scope 已遷移），
    # NA 紀錄為 v2；原本不在鎖內的替身控制案改用處置表中的 FULL 案（DP-2：required 必須落在該出口的處置子集）。
    import importlib

    import fakes_disposition as fd

    mod = importlib.import_module("tools.stage3.disposition")
    table = mod.load_disposition(fd.CONTRACT_PATH, lock=fd.load_lock(), case_runners=fd.case_runners())
    a_side_case = "p7-invariants-login-bytes-not-interleaved-with-agent-or-human"
    plain_case = "p7-login-creds-fixed-then-attach-ready"
    assert fd.code_of(table.rows[(fd.LINUX_L15, "linux", a_side_case)]) == fd.NA_A
    assert fd.code_of(table.rows[(fd.LINUX_L15, "linux", plain_case)]) == fd.FULL
    call = {"argv": ["serialwrap", "session", "list"], "rc": 0, "response": {"ok": True, "sessions": []}}
    a_dir, b_dir = tmp_path / "a", tmp_path / "b"
    fd.write_na_run_v2(a_dir, a_side_case, runner="contract-blackbox", disposition=fd.NA_A,
                       disposition_sha256=table.sha256)
    fakes_ab_diff.write_run(a_dir, plain_case, side="a", runner="contract-blackbox", calls=[call])
    for case_id in (a_side_case, plain_case):
        fakes_ab_diff.write_run(b_dir, case_id, side="b", runner="contract-blackbox", calls=[call])

    diff = diff_l15(
        a_dir,
        b_dir,
        registered={},
        case_changes={},
        required_case_ids={a_side_case, plain_case},
        rules_path=RULES_PATH,
        disposition=table,
        exit_id=fd.LINUX_L15,
        platform="linux",
    )
    verdict, reason_code, notes = ab_verdict.combine("l1.5", a_status="PASS", b_status="PASS", diff=diff, registered={})

    assert diff["a_cases"] == {plain_case: "PASS"}
    assert (verdict, reason_code) == ("PASS", None), notes


# ---------------------------------------------------------------- Stage 3 D-PR1：出口層級計分與分段組合（機制設計 r4 DP-4、DP-11、EL-5、EL-6）
#
# 判定器新增 ``assemble_exit(exit_id, platform, *, disposition, segments, l1_results=None, external_evidence=None)``：
# 依處置表逐列計分（DP-4）並組合各地點的分段（EL-6），回傳 ``{"verdict", "rows", "notes"}``；``rows`` 逐列列出
# 該出口分母的每個三元組（``case_id``、``disposition``、``status``、``resolved``）。分段的比較輸出依處置表合成
# （``fakes_disposition.segment``）。被測 loader 在函式內延遲 import，使紅燈為各測試自己的失敗。

import importlib as _importlib

import fakes_disposition as fd

_DPR1_BB = "p7-login-creds-fixed-then-attach-ready"
_DPR1_SC30 = "sc30-quiet-mid-login-aborts"
_DPR1_EXTERNAL = "sm-04-device-unplug"


def _dpr1_table(tmp_path: Path, overrides: dict | None = None) -> Any:
    mod = _importlib.import_module("tools.stage3.disposition")
    lock = fd.load_lock()
    rows = fd.rows_for(lock)
    for triple, fields in (overrides or {}).items():
        rows = fd.replace_row(rows, *triple, **fields)
    path = tmp_path / "disposition.yaml"
    fd.write(path, fd.document(rows))
    return mod.load_disposition(path, lock=lock, case_runners=fd.case_runners())


def _assemble(table: Any, exit_id: str, platform: str, segments: list[dict[str, Any]], **kwargs: Any) -> dict[str, Any]:
    result = ab_verdict.assemble_exit(exit_id, platform, disposition=table, segments=segments, **kwargs)
    expected = sorted(fd.exit_rows(table, exit_id, platform))
    assert sorted(row["case_id"] for row in result["rows"]) == expected, "出口報告必須逐列列出分母（不縮）"
    return result


def _exit_row(result: dict[str, Any], case_id: str) -> dict[str, Any]:
    rows = [row for row in result["rows"] if row["case_id"] == case_id]
    assert len(rows) == 1, case_id
    return rows[0]


def _notes_with(result: dict[str, Any], prefix: str) -> list[str]:
    return [str(note) for note in result["notes"] if str(note).startswith(prefix)]


def _linux(table: Any, **kwargs: Any) -> dict[str, Any]:
    kwargs.setdefault("l1_results", [fd.l1_ok()])
    segments = kwargs.pop("segments", None) or fd.segments_for(table, fd.LINUX_L15, "linux")
    return _assemble(table, fd.LINUX_L15, "linux", segments, **kwargs)


def _windows(table: Any, **kwargs: Any) -> dict[str, Any]:
    segments = kwargs.pop("segments", None) or fd.segments_for(table, fd.WINDOWS_L15, "windows")
    return _assemble(table, fd.WINDOWS_L15, "windows", segments, **kwargs)


def test_na_both_unresolved_alt_is_incomplete(tmp_path):
    """T-12（DP-4）：NA_BOTH 的 ``l1_set`` 證據缺 → 該列 ``na_unresolved``，出口 INCOMPLETE，不是 PASS。

    證據只在同一候選（B release manifest 的 ``git_revision``）上 PASS 才算：缺、別的 commit、FAIL 都不解決。
    正向前提：同一候選的 L1 集合 PASS 時該列解決、出口 PASS。
    """
    table = _dpr1_table(tmp_path)
    wal = fd.WAL_CASE
    assert fd.code_of(table.rows[(fd.LINUX_L15, "linux", wal)]) == fd.NA_BOTH

    resolved = _linux(table)
    assert resolved["verdict"] == ab_verdict.PASS, resolved["notes"]
    assert _exit_row(resolved, wal)["resolved"] is True

    for label, evidence in {
        "missing": [],
        "other_commit": [fd.l1_ok(revision=fd.OTHER_REVISION)],
        "failed": [fd.l1_results(sets={fd.WAL_L1_REF: "FAIL"})],
    }.items():
        result = _linux(table, l1_results=evidence)
        row = _exit_row(result, wal)
        assert row["status"] == "na_unresolved", (label, row)
        assert row["resolved"] is False, label
        assert result["verdict"] == ab_verdict.INCOMPLETE, (label, result["notes"])


def _external_table(tmp_path: Path, mode: str) -> Any:
    target = (fd.WINDOWS_L15, "windows", _DPR1_EXTERNAL)
    return _dpr1_table(tmp_path, {target: fd.external_fields(mode=mode, location="bench-windows")})


def _external_evidence(result: str = "PASS", location: str = "bench-windows") -> dict[str, Any]:
    return {_DPR1_EXTERNAL: {
        "execution_location": location,
        "bundle_sha256": fd.B_MANIFEST_SHA256,
        "result": result,
        "executor": "owner-bench",
    }}


def test_external_pre_release_blocks_pass(tmp_path):
    """T-13（DP-4）：EXTERNAL ``pre_release`` 尚無外部證據 → 出口 INCOMPLETE；證據入帳後該列解決、出口 PASS。"""
    table = _external_table(tmp_path, "pre_release")
    pending = _windows(table)
    assert pending["verdict"] == ab_verdict.INCOMPLETE, pending["notes"]
    assert _exit_row(pending, _DPR1_EXTERNAL)["resolved"] is False

    entered = _windows(table, external_evidence=_external_evidence())
    assert entered["verdict"] == ab_verdict.PASS, entered["notes"]
    assert _exit_row(entered, _DPR1_EXTERNAL)["resolved"] is True


def test_external_post_release_reported_never_pass(tmp_path):
    """T-14（DP-4、OD-125）：EXTERNAL ``post_release`` 列一律 ``EXTERNAL_PENDING``，任何情況都不是 PASS。

    各參數只核對列狀態；出口 verdict 依擁有者 2026-12-21 裁決的情況表，由
    ``test_external_post_release_evidence_outcomes`` 逐列釘住（``none``／``passed`` 的出口 PASS 即該表的
    ``no_evidence``／``valid_pass``，``failed`` 的出口 FAIL 即 ``valid_fail``）。
    """
    table = _external_table(tmp_path, "post_release")
    for label, evidence in {
        "none": None,
        "passed": _external_evidence("PASS"),
        "failed": _external_evidence("FAIL"),
    }.items():
        result = _windows(table, external_evidence=evidence)
        row = _exit_row(result, _DPR1_EXTERNAL)
        assert row["status"] == "EXTERNAL_PENDING", (label, row)
        assert row["status"] != ab_verdict.PASS, label


def test_external_post_release_fail_evidence_fails_exit(tmp_path):
    """編排者裁定（2026-12-21 第 2 點）：EXTERNAL ``post_release`` 出現有效的 FAIL 證據（地點與 bundle SHA 都相符）時，
    出口判 FAIL（事故不能因延後收證而消失，fail closed）；該列仍為 ``EXTERNAL_PENDING``、原因碼為 ``None``。

    對照：同一列的證據為 PASS 時出口 PASS（不以此列為條件）。
    """
    table = _external_table(tmp_path, "post_release")
    failed = _windows(table, external_evidence=_external_evidence("FAIL"))
    assert (failed["verdict"], failed["reason_code"]) == (ab_verdict.FAIL, None), failed["notes"]
    assert _exit_row(failed, _DPR1_EXTERNAL)["status"] == "EXTERNAL_PENDING"
    assert any("external post_release evidence FAIL" in str(note) for note in failed["notes"]), failed["notes"]

    passed = _windows(table, external_evidence=_external_evidence("PASS"))
    assert passed["verdict"] == ab_verdict.PASS, passed["notes"]


def test_na_a_b_side_skip_does_not_resolve_row(tmp_path):
    """T-16（DP-10）：NA_A 列 B 側 SKIP（任何原因，含與處置列 ``reason`` 相同的原因）或 ERROR → 該列不解決，出口 INCOMPLETE。

    沒有「登記的 SKIP 原因」豁免。合成比較輸出刻意保持 integrity 為 true，證明判定來自逐列計分而不是只看完整性。
    正向前提：B 側 PASS 時該列解決、出口 PASS。
    """
    table = _dpr1_table(tmp_path)
    triple = (fd.LINUX_L15, "linux", _DPR1_SC30)
    assert fd.code_of(table.rows[triple]) == fd.NA_A
    registered_reason = fd.field(table.rows[triple], "reason")

    resolved = _linux(table)
    assert resolved["verdict"] == ab_verdict.PASS, resolved["notes"]
    assert _exit_row(resolved, _DPR1_SC30)["resolved"] is True

    for label, verdict, reason in (
        ("registered-reason-skip", "SKIP", registered_reason),
        ("other-skip", "SKIP", "pytest skip: capability missing"),
        ("error", "ERROR", "collection error"),
    ):
        segments = fd.segments_for(table, fd.LINUX_L15, "linux")
        local = next(item for item in segments if item["execution_location"] == fd.DEFAULT_LOCATION)
        local["diff"]["b_cases"][_DPR1_SC30] = verdict
        local["diff"]["b_case_reasons"] = {_DPR1_SC30: reason}
        result = _linux(table, segments=segments)
        assert _exit_row(result, _DPR1_SC30)["resolved"] is False, label
        assert result["verdict"] == ab_verdict.INCOMPLETE, (label, result["notes"])


@pytest.mark.parametrize("evidence", ["not_in_set", "skipped", "other_commit", "passed"])
def test_a02_extra_node_requires_pass_on_candidate(tmp_path, evidence):
    """T-40（DP-11）：A-02 多出的節點須在同一候選的 L1 結果中 PASS 才解決該列。

    不在 L1 結果／同一候選 SKIP／只在別的 commit PASS → 該列不解決，記 ``a02 coverage unproven: <node>``、出口 INCOMPLETE；
    同一候選 PASS → 通過。以 #45 的真實多出節點登記在處置列 ``a02_extra_nodes``。
    """
    node = fd.ROLLBACK_EXTRA_NODE
    triple = (fd.LINUX_L15, "linux", fd.ROLLBACK_CASE)
    table = _dpr1_table(tmp_path, {triple: {"a02_extra_nodes": [node]}})
    l1 = {
        "not_in_set": [fd.l1_ok()],
        "skipped": [fd.l1_ok({node: "SKIP"})],
        "other_commit": [fd.l1_ok(), fd.l1_results(revision=fd.OTHER_REVISION, nodes={node: "PASS"})],
        "passed": [fd.l1_ok({node: "PASS"})],
    }[evidence]
    result = _linux(table, l1_results=l1)
    row = _exit_row(result, fd.ROLLBACK_CASE)
    note = f"a02 coverage unproven: {node}"
    if evidence == "passed":
        assert row["resolved"] is True
        assert result["verdict"] == ab_verdict.PASS, result["notes"]
        assert not any(note in str(item) for item in result["notes"])
    else:
        assert row["resolved"] is False
        assert result["verdict"] == ab_verdict.INCOMPLETE, result["notes"]
        assert any(note in str(item) for item in result["notes"]), result["notes"]


def test_external_location_mismatch_unresolved(tmp_path):
    """T-45（EL-5）：處置登記隔離容器（#45：EL-2），報告記本機 → 該列不解決、出口不為 PASS。

    錯誤形狀：#45 的 B 側結果出現在本機（EL-1）那一段。正向前提：B 側結果在 EL-2 那一段時該列解決、出口 PASS。
    另涵蓋 EXTERNAL 列：外部證據記錄的執行地點與處置表登記的不符 → 該列不解決。
    """
    table = _dpr1_table(tmp_path)
    assert fd.row_location(table.rows[(fd.LINUX_L15, "linux", fd.ROLLBACK_CASE)]) == "EL-2"

    resolved = _linux(table)
    assert resolved["verdict"] == ab_verdict.PASS, resolved["notes"]
    assert _exit_row(resolved, fd.ROLLBACK_CASE)["resolved"] is True

    local_only = [fd.segment(table, fd.LINUX_L15, "linux", fd.DEFAULT_LOCATION,
                             overrides={("b", fd.ROLLBACK_CASE): "PASS"})]
    result = _linux(table, segments=local_only)
    assert _exit_row(result, fd.ROLLBACK_CASE)["resolved"] is False
    assert result["verdict"] == ab_verdict.INCOMPLETE, result["notes"]

    # EXTERNAL 列：外部證據記錄的地點與處置表登記的不符 → 該列不解決；相符則解決（另見 T-13）。
    external = _external_table(tmp_path / "external", "pre_release")
    matched = _windows(external, external_evidence=_external_evidence(location="bench-windows"))
    assert _exit_row(matched, _DPR1_EXTERNAL)["resolved"] is True
    assert matched["verdict"] == ab_verdict.PASS, matched["notes"]
    mismatched = _windows(external, external_evidence=_external_evidence(location=fd.DEFAULT_LOCATION))
    assert _exit_row(mismatched, _DPR1_EXTERNAL)["resolved"] is False
    assert mismatched["verdict"] == ab_verdict.INCOMPLETE, mismatched["notes"]


def _assert_comparator_segments(tmp_path: Path, table: Any) -> None:
    """EL-6 的比較端（T-51 ``ok``）：真實 ``diff_l15`` 以 ``execution_location`` 只比本段的（列, 側）。

    本機段：A 側有 #45 的 v2 NA 紀錄，兩側都有 FULL 控制案，B 側沒有 #45；EL-2 段：只有 B 側的 #45 run
    （``daemon=source_commit_build``，附相符的 ``source-build.json``）。兩段都不得把屬於另一段的（列, 側）
    當成缺證據或違規；``not_in_segment``（與本次 required 取交集）恰為另一段負責的（列, 側）。
    """
    plain = {"argv": ["serialwrap", "session", "list"], "rc": 0, "response": {"ok": True, "sessions": []}}
    required = {_DPR1_BB, fd.ROLLBACK_CASE}
    local_a, local_b = tmp_path / "el1" / "a", tmp_path / "el1" / "b"
    fd.write_na_run_v2(local_a, fd.ROLLBACK_CASE, runner="contract-blackbox", disposition=fd.NA_A,
                       disposition_sha256=table.sha256)
    fakes_ab_diff.write_run(local_a, _DPR1_BB, side="a", runner="contract-blackbox", calls=[plain])
    fakes_ab_diff.write_run(local_b, _DPR1_BB, side="b", runner="contract-blackbox", calls=[plain])
    iso_a, iso_b = tmp_path / "el2" / "a", tmp_path / "el2" / "b"
    iso_a.mkdir(parents=True)
    run = fakes_ab_diff.write_run(iso_b, fd.ROLLBACK_CASE, side="b", runner="contract-blackbox", calls=[plain])
    revision = json.loads((run / "source" / "release-manifest.json").read_text(encoding="utf-8"))["git_revision"]
    fd.write_source_build(run, revision)

    expected_elsewhere = {
        "EL-1": {"a": set(), "b": {fd.ROLLBACK_CASE}},
        "EL-2": {"a": {_DPR1_BB, fd.ROLLBACK_CASE}, "b": {_DPR1_BB}},
    }
    for location, (a_dir, b_dir) in {"EL-1": (local_a, local_b), "EL-2": (iso_a, iso_b)}.items():
        diff = diff_l15(a_dir, b_dir, registered={}, case_changes={}, required_case_ids=required,
                        rules_path=RULES_PATH, disposition=table, exit_id=fd.LINUX_L15, platform="linux",
                        execution_location=location)
        assert diff["integrity"] == {"a": True, "b": True}, (location, diff["integrity_problems"])
        for side in ("a", "b"):
            assert set(diff["not_in_segment"][side]) & required == expected_elsewhere[location][side], (location, side)
        if location == "EL-1":
            assert diff["not_applicable"] == {"a": {fd.ROLLBACK_CASE: fd.NA_A}, "b": {}}
            assert diff["a_cases"] == {_DPR1_BB: "PASS"} and diff["b_cases"] == {_DPR1_BB: "PASS"}
        else:
            assert diff["not_applicable"] == {"a": {}, "b": {}}
            assert diff["a_cases"] == {} and diff["b_cases"] == {fd.ROLLBACK_CASE: "PASS"}


@pytest.mark.parametrize("defect", [
    "ok", "duplicate_side_row", "missing_side_row", "candidate_mismatch", "disposition_sha_mismatch",
    "location_mismatch",
])
def test_exit_assembled_from_location_segments(tmp_path, defect):
    """T-51（EL-6）：Linux L1.5 分成本機段（EL-1）與隔離容器段（EL-2，#45 的 B 側）。

    正常 → 組合成功、出口 PASS；某（列, 側）兩段都有／兩段都沒有／兩段 B manifest SHA 不同／``disposition_sha256``
    不同／EL-2 段記錄的地點是本機 → 出口 INCOMPLETE，記 ``segment assembly: <原因>``。
    ``ok`` 另核對：只送單一段（缺另一段）不得算出 PASS；出口 verdict 只由組合後的全部分段決定；
    比較端（真實 ``diff_l15``）依 ``execution_location`` 只比本段的列，另一段負責的（列, 側）列在 ``not_in_segment``。
    ``candidate_mismatch`` 另核對同一條件的 A 配對包 manifest SHA 與 ``m.tools`` 樹雜湊。
    """
    table = _dpr1_table(tmp_path)
    segments = fd.segments_for(table, fd.LINUX_L15, "linux")
    assert [item["execution_location"] for item in segments] == ["EL-1", "EL-2"]
    local, isolated = segments
    assert isolated["diff"]["b_cases"] == {fd.ROLLBACK_CASE: "PASS"}
    assert local["diff"]["not_applicable"]["a"][fd.ROLLBACK_CASE] == fd.NA_A

    if defect == "ok":
        result = _linux(table, segments=segments)
        assert result["verdict"] == ab_verdict.PASS, result["notes"]
        assert _notes_with(result, "segment assembly: ") == []
        for single in ([local], [isolated]):
            partial = _linux(table, segments=single)
            assert partial["verdict"] == ab_verdict.INCOMPLETE, partial["notes"]
            assert _notes_with(partial, "segment assembly: "), partial["notes"]
        _assert_comparator_segments(tmp_path, table)
        return

    variants: list[list[dict[str, Any]]] = []
    expect_case = None
    if defect == "duplicate_side_row":
        variants.append([local, fd.segment(table, fd.LINUX_L15, "linux", "EL-2",
                                           overrides={("b", _DPR1_BB): "PASS"})])
        expect_case = _DPR1_BB
    elif defect == "missing_side_row":
        variants.append([fd.segment(table, fd.LINUX_L15, "linux", fd.DEFAULT_LOCATION,
                                    overrides={("b", _DPR1_SC30): None}), isolated])
        expect_case = _DPR1_SC30
    elif defect == "candidate_mismatch":
        for key in ("b_release_manifest_sha256", "a_pair_manifest_sha256", "tools_sha256"):
            variants.append([local, {**isolated, key: "c" * 64}])
    elif defect == "disposition_sha_mismatch":
        variants.append([local, {**isolated, "disposition_sha256": "d" * 64}])
    else:
        variants.append([local, {**isolated, "execution_location": fd.DEFAULT_LOCATION}])
    for number, variant in enumerate(variants):
        result = _linux(table, segments=variant)
        assert result["verdict"] == ab_verdict.INCOMPLETE, (number, result["notes"])
        notes = _notes_with(result, "segment assembly: ")
        assert notes, (number, result["notes"])
        if expect_case is not None:
            assert any(expect_case in note for note in notes), notes


@pytest.mark.parametrize("key", [
    "b_release_manifest_sha256", "a_pair_manifest_sha256", "tools_sha256", "disposition_sha256", "b_git_revision",
])
@pytest.mark.parametrize("bad", [["c" * 64], {"x": 1}], ids=["list", "dict"])
def test_segment_identity_unhashable_marks_incomplete(tmp_path, key, bad):
    """T-51（EL-6）延伸：段報告的身分欄位是 list／dict 這類不可雜湊的畸形值時，不得拋 ``TypeError``。

    必須照組合契約把出口記成 INCOMPLETE，並留下 ``segment assembly: `` 開頭的原因；只動其中一段的一個欄位，
    另一段保持正常。
    """
    table = _dpr1_table(tmp_path)
    local, isolated = fd.segments_for(table, fd.LINUX_L15, "linux")
    result = _linux(table, segments=[local, {**isolated, key: bad}])
    assert result["verdict"] == ab_verdict.INCOMPLETE, result["notes"]
    notes = _notes_with(result, "segment assembly: ")
    assert any(key in note for note in notes), result["notes"]


@pytest.mark.parametrize("scenario", ["pass_becomes_infra", "fail_keeps_priority", "no_pending_pass"])
def test_combine_single_segment_cannot_decide_exit(scenario):
    """EL-6（Stage 3 機制設計 r4）：單段比較輸出有「不屬本段」的（列, 側）時，``combine`` 不判出口 PASS
    （改 ``INFRA_ERROR``，note 以 ``segment assembly:`` 開頭並列出不屬本段的列）；FAIL 優先序不變（已確認的
    B 側產品 FAIL 仍為 FAIL，不被降成 INFRA）；沒有不屬本段的列時照舊 PASS。

    待組合不是比較器錯誤（astra 第 1 輪 STAGE3-dab2638-1）：原因碼為 ``HARNESS_CASE_SET_INCOMPLETE``
    （本段只涵蓋出口的部分案例，出口 verdict 由 ``assemble_exit`` 組合全部分段後算出）。"""
    pending = {"a": [], "b": ["s24-upd-rollback-cross-stage"]}
    if scenario == "pass_becomes_infra":
        diff = _empty_diff(not_in_segment=pending)
        verdict, code, notes = ab_verdict.combine("l1.5", a_status="PASS", b_status="PASS", diff=diff,
                                                  registered={})
        assert (verdict, code) == ("INFRA_ERROR", "HARNESS_CASE_SET_INCOMPLETE")
        assert code != "HARNESS_COMPARATOR_ERROR"
        assert any(note.startswith("segment assembly: ") and "s24-upd-rollback-cross-stage" in note
                   for note in notes), notes
    elif scenario == "fail_keeps_priority":
        diff = _empty_diff(not_in_segment=pending, ok=False, product_failures=[_failure()])
        verdict, _code, notes = ab_verdict.combine("l1.5", a_status="PASS", b_status="FAIL", diff=diff,
                                                   registered={})
        assert verdict == "FAIL", notes
    else:
        diff = _empty_diff(not_in_segment={"a": [], "b": []})
        assert ab_verdict.combine("l1.5", a_status="PASS", b_status="PASS", diff=diff, registered={})[:2] == (
            "PASS", None)


def _local_segment(segments: list[dict[str, Any]]) -> dict[str, Any]:
    return next(item for item in segments if item["execution_location"] == fd.DEFAULT_LOCATION)


def _segment_combine(segment: dict[str, Any]) -> tuple[str, str | None]:
    """單段比較輸出去掉「不屬本段」清單後的 ``combine`` 判表結果（組合器對各段的判定基準）。"""
    view = {key: value for key, value in segment["diff"].items() if key != "not_in_segment"}
    verdict, reason_code, _notes = ab_verdict.combine(
        "l1.5", a_status=segment["a_status"], b_status=segment["b_status"], diff=view, registered={},
    )
    return verdict, reason_code


def _source_row(side: str, case_id: str, reason: str) -> dict[str, str]:
    return {
        "side": side,
        "case": case_id,
        "source_ref": f"{case_id}/contract-blackbox/1/source/l1-results.json#results[0]",
        "reason": reason,
    }


def test_assembled_unverified_b_fail_is_not_exit_fail(tmp_path):
    """EL-6／DP-4（astra 第 1 輪 STAGE3-dab2638-2）：出口 FAIL 只能來自已核實的失敗來源。

    本機段 FULL 案的 B 側逐案 verdict 是 FAIL，但來源核對失敗：``integrity.b`` 為 false、``product_failures`` 為空、
    失敗只列在 ``unverified_failures``。``combine`` 對該段判 INFRA；組合後的出口必須保留同一個 INFRA（判定與原因碼），
    不得從逐案 verdict 字串另造 FAIL；該列不解決、狀態不是 FAIL。
    """
    table = _dpr1_table(tmp_path)
    segments = fd.segments_for(table, fd.LINUX_L15, "linux")
    local = _local_segment(segments)
    diff = local["diff"]
    diff["b_cases"][_DPR1_BB] = "FAIL"
    diff["ok"] = False
    diff["integrity"] = {"a": True, "b": False}
    diff["integrity_problems"] = {"a": [], "b": [f"failure source not verified: {_DPR1_BB}"]}
    diff["unverified_failures"] = [_source_row("b", _DPR1_BB, "failure source not verified")]
    local["b_status"] = "FAIL"
    expected = _segment_combine(local)
    assert expected[0] == ab_verdict.INFRA_ERROR, expected

    result = _linux(table, segments=segments)
    assert (result["verdict"], result["reason_code"]) == expected, result["notes"]
    row = _exit_row(result, _DPR1_BB)
    assert row["status"] != ab_verdict.FAIL and row["resolved"] is False, row


def test_assembled_verified_b_fail_with_integrity_problem_is_fail(tmp_path):
    """EL-6／DP-4（astra 第 1 輪 STAGE3-dab2638-2 的正向對照）：已核實的 B 側產品 FAIL 與完整性問題並存時，
    ``combine`` 的 FAIL 優先序不變，組合後的出口仍是 FAIL，該列狀態為 FAIL（真 FAIL 不被降成 INFRA）。"""
    table = _dpr1_table(tmp_path)
    segments = fd.segments_for(table, fd.LINUX_L15, "linux")
    local = _local_segment(segments)
    diff = local["diff"]
    diff["b_cases"][_DPR1_BB] = "FAIL"
    diff["ok"] = False
    diff["integrity"] = {"a": True, "b": False}
    diff["integrity_problems"] = {"a": [], "b": ["artifact identity mismatch: artifacts.cli.sha256"]}
    diff["product_failures"] = [_source_row("b", _DPR1_BB, "verified product failure")]
    local["b_status"] = "FAIL"
    assert _segment_combine(local)[0] == ab_verdict.FAIL

    result = _linux(table, segments=segments)
    assert result["verdict"] == ab_verdict.FAIL, result["notes"]
    assert _exit_row(result, _DPR1_BB)["status"] == ab_verdict.FAIL


_MISSING = object()
_BAD_LOCATIONS = {
    "missing": _MISSING, "null": None, "empty": "", "unknown": "somewhere", "bench": "bench-windows",
    "list": [], "dict": {}, "int": 1,
}


def _with_location(item: dict[str, Any], value: Any) -> dict[str, Any]:
    changed = dict(item)
    if value is _MISSING:
        changed.pop("execution_location")
    else:
        changed["execution_location"] = value
    return changed


def _add_verified_b_fail(item: dict[str, Any], case_id: str) -> None:
    diff = item["diff"]
    diff["b_cases"][case_id] = "FAIL"
    diff["ok"] = False
    diff["product_failures"] = [_source_row("b", case_id, "verified product failure")]
    item["b_status"] = "FAIL"


@pytest.mark.parametrize("bad", list(_BAD_LOCATIONS))
@pytest.mark.parametrize("which", ["local", "isolated"])
def test_assembled_invalid_location_keeps_verified_b_fail(tmp_path, which, bad):
    """EL-6／DP-4（D-PR1 補審 STAGE3-96bf7d7-1）：段的外層 ``execution_location`` 缺漏或不合法時，該段不得解決
    任何列，但段內已核實的 B 側產品 FAIL 不得消失：出口仍是 FAIL、該列為 FAIL，並留下地點無效的組合問題。"""
    table = _dpr1_table(tmp_path)
    local, isolated = fd.segments_for(table, fd.LINUX_L15, "linux")
    case_id = _DPR1_BB if which == "local" else fd.ROLLBACK_CASE
    target = local if which == "local" else isolated
    _add_verified_b_fail(target, case_id)
    assert _segment_combine(target)[0] == ab_verdict.FAIL
    broken = _with_location(target, _BAD_LOCATIONS[bad])
    segments = [broken, isolated] if which == "local" else [local, broken]

    result = _linux(table, segments=segments)

    assert (result["verdict"], result["reason_code"]) == (ab_verdict.FAIL, None), result["notes"]
    row = _exit_row(result, case_id)
    assert row["status"] == ab_verdict.FAIL and row["resolved"] is False, row
    assert any("execution location invalid" in note for note in _notes_with(result, "segment assembly: ")), result["notes"]


@pytest.mark.parametrize("bad", list(_BAD_LOCATIONS))
def test_assembled_invalid_location_without_verified_fail_is_incomplete(tmp_path, bad):
    """對照：地點無效而段內沒有已核實的 FAIL（全 PASS，或 FAIL 未核實）→ 出口 INCOMPLETE，該段的列都不解決。"""
    table = _dpr1_table(tmp_path)
    local, isolated = fd.segments_for(table, fd.LINUX_L15, "linux")
    result = _linux(table, segments=[local, _with_location(isolated, _BAD_LOCATIONS[bad])])
    assert result["verdict"] == ab_verdict.INCOMPLETE, result["notes"]
    row = _exit_row(result, fd.ROLLBACK_CASE)
    assert row["status"] != ab_verdict.FAIL and row["resolved"] is False, row

    unverified = _with_location(isolated, _BAD_LOCATIONS[bad])
    unverified["diff"] = {**isolated["diff"], "b_cases": {fd.ROLLBACK_CASE: "FAIL"}, "ok": False}
    result = _linux(table, segments=[local, unverified])
    assert result["verdict"] != ab_verdict.FAIL and result["verdict"] != ab_verdict.PASS, result["notes"]
    assert _exit_row(result, fd.ROLLBACK_CASE)["status"] != ab_verdict.FAIL


@pytest.mark.parametrize("failed_first", [True, False], ids=["failed_first", "failed_last"])
def test_assembled_duplicate_location_keeps_verified_b_fail(tmp_path, failed_first):
    """EL-6／DP-4：同一地點有兩段（組合問題）時，不論先後，任一段已核實的 B 側產品 FAIL 都保留：
    出口 FAIL、該列為 FAIL，後一段的 PASS 不得蓋掉前一段的 FAIL。"""
    table = _dpr1_table(tmp_path)
    local, isolated = fd.segments_for(table, fd.LINUX_L15, "linux")
    failed = fd.segment(table, fd.LINUX_L15, "linux", "EL-2")
    _add_verified_b_fail(failed, fd.ROLLBACK_CASE)
    pair = [failed, isolated] if failed_first else [isolated, failed]
    result = _linux(table, segments=[local, *pair])
    assert (result["verdict"], result["reason_code"]) == (ab_verdict.FAIL, None), result["notes"]
    row = _exit_row(result, fd.ROLLBACK_CASE)
    assert row["status"] == ab_verdict.FAIL and row["resolved"] is False, row


@pytest.mark.parametrize("diff", [{}, {"b_cases": []}, {"product_failures": "x", "integrity": []}],
                         ids=["empty", "bad_cases", "bad_types"])
def test_assembled_invalid_location_with_malformed_diff_is_incomplete(tmp_path, diff):
    """地點無效而比較輸出也不成形：沒有可核實的 FAIL，出口 INCOMPLETE，不得拋未處理例外。"""
    table = _dpr1_table(tmp_path)
    local, isolated = fd.segments_for(table, fd.LINUX_L15, "linux")
    broken = {**isolated, "execution_location": None, "diff": diff}
    result = _linux(table, segments=[local, broken])
    assert result["verdict"] == ab_verdict.INCOMPLETE, result["notes"]


def test_assembled_a_side_fail_is_baseline_invalid_not_fail(tmp_path):
    """EL-6／DP-4：FULL 列 A 側 FAIL、B 側 PASS 是基線無效，不是產品失敗。``combine`` 對該段判 BASELINE_INVALID；
    組合後的出口必須是同一個判定，不得因 A 側的逐案 FAIL 判出口 FAIL；該列不解決、狀態不是 FAIL。"""
    table = _dpr1_table(tmp_path)
    segments = fd.segments_for(table, fd.LINUX_L15, "linux")
    local = _local_segment(segments)
    diff = local["diff"]
    diff["a_cases"][_DPR1_BB] = "FAIL"
    diff["ok"] = False
    diff["baseline_failures"] = [_source_row("a", _DPR1_BB, "baseline failure")]
    local["a_status"] = "FAIL"
    expected = _segment_combine(local)
    assert expected[0] == ab_verdict.BASELINE_INVALID, expected

    result = _linux(table, segments=segments)
    assert (result["verdict"], result["reason_code"]) == expected, result["notes"]
    row = _exit_row(result, _DPR1_BB)
    assert row["status"] != ab_verdict.FAIL and row["resolved"] is False, row


# ---- D-PR1 第 4 輪：assemble_exit 的選填段輸入 ``run_status``（編排者 2026-12-21 裁定第 1 點：保留並補情況表）

_RUN_STATUS_CODE = "HARNESS_CASE_SET_INCOMPLETE"
_RUN_STATUS_OTHER_CODE = "HARNESS_RELEASE_UNCONFIRMED"
_RUN_STATUS_ABSENT = object()


def _unverified_b_fail(local: dict[str, Any]) -> None:
    """本機段 FULL 案 B 側逐案 FAIL、來源未核實（同 ``test_assembled_unverified_b_fail_is_not_exit_fail``）：該段判 INFRA。"""
    diff = local["diff"]
    diff["b_cases"][_DPR1_BB] = "FAIL"
    diff["ok"] = False
    diff["integrity"] = {"a": True, "b": False}
    diff["integrity_problems"] = {"a": [], "b": [f"failure source not verified: {_DPR1_BB}"]}
    diff["unverified_failures"] = [_source_row("b", _DPR1_BB, "failure source not verified")]
    local["b_status"] = "FAIL"


def _verified_b_fail(local: dict[str, Any]) -> None:
    """本機段 FULL 案 B 側已核實的產品 FAIL（同 ``test_assembled_verified_b_fail_with_integrity_problem_is_fail``）：該段判 FAIL。"""
    diff = local["diff"]
    diff["b_cases"][_DPR1_BB] = "FAIL"
    diff["ok"] = False
    diff["integrity"] = {"a": True, "b": False}
    diff["integrity_problems"] = {"a": [], "b": ["artifact identity mismatch: artifacts.cli.sha256"]}
    diff["product_failures"] = [_source_row("b", _DPR1_BB, "verified product failure")]
    local["b_status"] = "FAIL"


@pytest.mark.parametrize("case", [
    "absent", "none_value", "infra_over_pass", "aborted_over_pass", "pass_does_not_override",
    "lighter_does_not_override", "same_level_takes_runner_reason", "invalid_not_mapping", "invalid_verdict",
    "invalid_reason_type",
])
def test_assemble_exit_segment_run_status(tmp_path, case):
    """編排者 2026-12-21 裁定第 1 點：``run_status`` 為該段 runner 在比較之外的判定，與該段 combine 結果依
    ``FAIL > BASELINE_INVALID > INFRA_ERROR > ABORTED > PASS`` 取較嚴重者（同級取 runner 的原因碼）；只會讓該段
    更嚴重，不會轉為 PASS。形狀不合（不是映射、verdict 不在優先序內、reason_code 不是字串或 None）→ 段組合問題，
    出口不是 PASS。沿用 T-51 的分段建構（``fd.segments_for``），只改本機段。
    """
    table = _dpr1_table(tmp_path)
    segments = fd.segments_for(table, fd.LINUX_L15, "linux")
    local = _local_segment(segments)
    if case in ("pass_does_not_override", "same_level_takes_runner_reason"):
        _unverified_b_fail(local)
    elif case == "lighter_does_not_override":
        _verified_b_fail(local)
    compared = _segment_combine(local)
    run_status = {
        "absent": _RUN_STATUS_ABSENT,
        "none_value": None,
        "infra_over_pass": {"verdict": ab_verdict.INFRA_ERROR, "reason_code": _RUN_STATUS_CODE},
        "aborted_over_pass": {"verdict": ab_verdict.ABORTED, "reason_code": None},
        "pass_does_not_override": {"verdict": ab_verdict.PASS, "reason_code": None},
        "lighter_does_not_override": {"verdict": ab_verdict.INFRA_ERROR, "reason_code": _RUN_STATUS_CODE},
        "same_level_takes_runner_reason": {"verdict": ab_verdict.INFRA_ERROR, "reason_code": _RUN_STATUS_OTHER_CODE},
        "invalid_not_mapping": "INFRA_ERROR",
        "invalid_verdict": {"verdict": "BOGUS", "reason_code": None},
        "invalid_reason_type": {"verdict": ab_verdict.INFRA_ERROR, "reason_code": 3},
    }[case]
    if run_status is not _RUN_STATUS_ABSENT:
        local["run_status"] = run_status

    from tools.stage3.reason_codes import load_reason_codes

    registry = load_reason_codes()
    assert _RUN_STATUS_CODE in registry and _RUN_STATUS_OTHER_CODE in registry

    result = _linux(table, segments=segments)
    notes = [str(note) for note in result["notes"]]
    run_notes = [note for note in notes if "segment run verdict: " in note]
    invalid_notes = [note for note in notes if "segment run status invalid" in note]
    if case in ("absent", "none_value", "infra_over_pass", "aborted_over_pass"):
        assert compared == (ab_verdict.PASS, None), compared
    if case in ("absent", "none_value"):
        assert (result["verdict"], result["reason_code"]) == (ab_verdict.PASS, None), notes
        assert run_notes == [] and invalid_notes == [], notes
    elif case == "infra_over_pass":
        assert (result["verdict"], result["reason_code"]) == (ab_verdict.INFRA_ERROR, _RUN_STATUS_CODE), notes
        assert any(f"segment run verdict: INFRA_ERROR {_RUN_STATUS_CODE}" in note for note in notes), notes
    elif case == "aborted_over_pass":
        assert result["verdict"] == ab_verdict.ABORTED, notes
        assert any("segment run verdict: ABORTED None" in note for note in notes), notes
    elif case == "pass_does_not_override":
        assert compared[0] in (ab_verdict.INFRA_ERROR, ab_verdict.BASELINE_INVALID), compared
        assert (result["verdict"], result["reason_code"]) == compared, notes
        assert run_notes == [] and invalid_notes == [], notes
    elif case == "lighter_does_not_override":
        assert compared[0] == ab_verdict.FAIL, compared
        assert result["verdict"] == ab_verdict.FAIL, notes
        assert run_notes == [] and invalid_notes == [], notes
    elif case == "same_level_takes_runner_reason":
        assert compared[0] == ab_verdict.INFRA_ERROR and compared[1] != _RUN_STATUS_OTHER_CODE, compared
        assert (result["verdict"], result["reason_code"]) == (ab_verdict.INFRA_ERROR, _RUN_STATUS_OTHER_CODE), notes
        assert any(f"segment run verdict: INFRA_ERROR {_RUN_STATUS_OTHER_CODE}" in note for note in notes), notes
    else:
        assert result["verdict"] != ab_verdict.PASS, notes
        assert result["verdict"] == ab_verdict.INCOMPLETE, notes
        assert any("segment run status invalid" in note for note in invalid_notes), notes


# ---- D-PR1 第 4 輪：出口組合的 fail-closed 補強（s3 rulings 2026-12-21「D-PR1 出口組合的 fail-closed 補強」）

_POST_FAIL = "external post_release evidence FAIL"
_POST_LOCATION = "external post_release evidence location mismatch"
_POST_INVALID = "external post_release evidence invalid"
_POST_PREFIX = "external post_release evidence"


def _post_release_evidence(variant: str) -> Any:
    """擁有者 2026-12-21 裁決情況表各列的外部證據（``None``＝無證據）。"""
    if variant == "no_evidence":
        return None
    if variant == "not_mapping":
        return "FAIL"
    result = "PASS" if variant in ("valid_pass", "location_mismatch_pass", "bundle_mismatch_pass", "bundle_not_hex") \
        else "FAIL"
    evidence = dict(_external_evidence(result)[_DPR1_EXTERNAL])
    if variant.startswith("location_mismatch"):
        evidence["execution_location"] = fd.DEFAULT_LOCATION
    elif variant.startswith("bundle_mismatch"):
        evidence["bundle_sha256"] = "c" * 64
    elif variant == "extra_key":
        evidence["executed_at"] = "2026-12-21T00:00:00+00:00"
    elif variant == "missing_key":
        del evidence["executor"]
    elif variant == "executor_blank":
        evidence["executor"] = "  "
    elif variant == "result_lowercase":
        evidence["result"] = "fail"
    elif variant == "result_none":
        evidence["result"] = None
    elif variant == "bundle_not_hex":
        evidence["bundle_sha256"] = "x" * 64
    return evidence


_POST_RELEASE_TABLE = [
    ("no_evidence", "PASS", None),
    ("valid_pass", "PASS", None),
    ("valid_fail", "FAIL", _POST_FAIL),
    ("location_mismatch_fail", "INCOMPLETE", _POST_LOCATION),
    ("location_mismatch_pass", "PASS", _POST_LOCATION),
    ("bundle_mismatch_fail", "INCOMPLETE", _POST_INVALID),
    ("bundle_mismatch_pass", "INCOMPLETE", _POST_INVALID),
    ("extra_key", "INCOMPLETE", _POST_INVALID),
    ("missing_key", "INCOMPLETE", _POST_INVALID),
    ("executor_blank", "INCOMPLETE", _POST_INVALID),
    ("result_lowercase", "INCOMPLETE", _POST_INVALID),
    ("result_none", "INCOMPLETE", _POST_INVALID),
    ("bundle_not_hex", "INCOMPLETE", _POST_INVALID),
    ("not_mapping", "INCOMPLETE", _POST_INVALID),
]


@pytest.mark.parametrize(("variant", "exit_verdict", "note"), [
    pytest.param(variant, exit_verdict, note, id=variant) for variant, exit_verdict, note in _POST_RELEASE_TABLE
])
def test_external_post_release_evidence_outcomes(tmp_path, variant, exit_verdict, note):
    """擁有者 2026-12-21 裁決（補充 DP-4／T-14／OD-125）：EXTERNAL ``post_release`` 外部證據的出口結果。

    - 地點與 bundle 都相符的有效 FAIL → 出口 FAIL；
    - 地點不符、bundle 不符、格式不合的 FAIL，或任何格式不合的證據 → 出口 INCOMPLETE，並留 note；
    - 地點不符的 PASS → 只留 note，不擋出口；無證據、有效且地點相符的 PASS → 不擋出口；
    - 任何情況下該列都是 ``EXTERNAL_PENDING``、永不 PASS。其餘列皆解決。
    「有效」：鍵集合恰為四鍵、``result`` 為 PASS／FAIL、``executor`` 非空白、``bundle_sha256`` 為 64 碼小寫 hex
    且等於 B release manifest SHA。
    """
    table = _external_table(tmp_path, "post_release")
    evidence = _post_release_evidence(variant)
    result = _windows(table, external_evidence=None if evidence is None else {_DPR1_EXTERNAL: evidence})
    row = _exit_row(result, _DPR1_EXTERNAL)
    assert row["status"] == "EXTERNAL_PENDING", row
    assert row["status"] != ab_verdict.PASS
    others = [item for item in result["rows"] if item["case_id"] != _DPR1_EXTERNAL]
    assert others and all(item["resolved"] for item in others), [item for item in others if not item["resolved"]]
    assert result["verdict"] == exit_verdict, result["notes"]
    if exit_verdict == ab_verdict.FAIL:
        assert result["reason_code"] is None
    if exit_verdict == ab_verdict.INCOMPLETE:
        assert any(str(item).startswith("unresolved rows: ") and _DPR1_EXTERNAL in str(item)
                   for item in result["notes"]), result["notes"]
    post_notes = _notes_with(result, _POST_PREFIX)
    if note is None:
        assert post_notes == [], result["notes"]
    else:
        assert post_notes and all(item.startswith(note) for item in post_notes), result["notes"]
        assert all(_DPR1_EXTERNAL in item for item in post_notes), post_notes


@pytest.mark.parametrize("key", ["unknown_case", "non_external_case"])
def test_external_evidence_unknown_case_is_incomplete(tmp_path, key):
    """編排者 2026-12-21 裁定第 8 點：``external_evidence`` 的鍵不在本出口的 EXTERNAL 列集合內（不在分母的案、或該案
    在本出口不是 EXTERNAL）→ ``segment assembly: external evidence for non-EXTERNAL case: <case>``，出口 INCOMPLETE。

    正向前提：同一出口只帶 EXTERNAL 列自己的有效證據時出口 PASS。
    """
    table = _external_table(tmp_path, "pre_release")
    rows = fd.exit_rows(table, fd.WINDOWS_L15, "windows")
    case_id = "no-such-case-in-exit" if key == "unknown_case" else fd.WAL_CASE
    if key == "unknown_case":
        assert case_id not in rows
    else:
        assert fd.code_of(rows[case_id]) != fd.EXTERNAL
    baseline = _windows(table, external_evidence=_external_evidence())
    assert baseline["verdict"] == ab_verdict.PASS, baseline["notes"]

    evidence = {**_external_evidence(), case_id: dict(_external_evidence()[_DPR1_EXTERNAL])}
    result = _windows(table, external_evidence=evidence)
    assert result["verdict"] == ab_verdict.INCOMPLETE, result["notes"]
    assert f"segment assembly: external evidence for non-EXTERNAL case: {case_id}" in result["notes"], result["notes"]


@pytest.mark.parametrize("defect", ["mismatch", "missing"])
def test_segment_diff_location_must_match(tmp_path, defect):
    """編排者 2026-12-21 裁定第 4 點（EL-6）：每段 ``diff`` 自帶的 ``execution_location`` 必須等於外層 segment 宣告的
    地點；不相等或缺漏 → ``segment assembly: comparison output execution_location differs: <地點>``，出口 INCOMPLETE。"""
    table = _dpr1_table(tmp_path)
    assert _linux(table)["verdict"] == ab_verdict.PASS
    segments = fd.segments_for(table, fd.LINUX_L15, "linux")
    local = _local_segment(segments)
    assert local["diff"]["execution_location"] == fd.DEFAULT_LOCATION
    if defect == "mismatch":
        local["diff"]["execution_location"] = "EL-2"
    else:
        del local["diff"]["execution_location"]
    result = _linux(table, segments=segments)
    assert result["verdict"] == ab_verdict.INCOMPLETE, result["notes"]
    assert f"segment assembly: comparison output execution_location differs: {fd.DEFAULT_LOCATION}" \
        in result["notes"], result["notes"]


@pytest.mark.parametrize("defect", [
    "exit_mismatch", "platform_mismatch", "missing_exit", "verdict_only_extra", "verdict_only_missing",
    "na_not_granted",
])
def test_segment_diff_exit_and_exceptions_must_match(tmp_path, defect):
    """編排者 2026-12-21 裁定第 7 點（DP-4／DP-7）：每段 ``diff`` 的 ``exit_item_id``、``platform`` 必須與本出口相同；
    ``verdict_only_cases`` 必須恰等於處置表在本（出口, 平台）該段地點的 VERDICT_ONLY 案集合；``not_applicable`` 的
    每一案必須是處置表在本出口授予 NA 的案。不符或缺漏 → 段組合問題，出口 INCOMPLETE。"""
    table = _dpr1_table(tmp_path)
    assert _linux(table)["verdict"] == ab_verdict.PASS
    segments = fd.segments_for(table, fd.LINUX_L15, "linux")
    local = _local_segment(segments)
    diff = local["diff"]
    vo_here = sorted(case_id for case_id, row in fd.exit_rows(table, fd.LINUX_L15, "linux").items()
                     if fd.code_of(row) == fd.VERDICT_ONLY and fd.row_location(row) == fd.DEFAULT_LOCATION)
    assert vo_here and diff["verdict_only_cases"] == vo_here
    assert fd.code_of(table.rows[(fd.LINUX_L15, "linux", _DPR1_BB)]) == fd.FULL
    vo_note = f"segment assembly: comparison output verdict_only_cases differ from the disposition table: " \
              f"{fd.DEFAULT_LOCATION}"
    expected = {
        "exit_mismatch": f"segment assembly: comparison output exit_item_id differs: {fd.DEFAULT_LOCATION}",
        "platform_mismatch": f"segment assembly: comparison output platform differs: {fd.DEFAULT_LOCATION}",
        "missing_exit": f"segment assembly: comparison output exit_item_id differs: {fd.DEFAULT_LOCATION}",
        "verdict_only_extra": vo_note,
        "verdict_only_missing": vo_note,
        "na_not_granted": f"segment assembly: not-applicable record does not match disposition: a {_DPR1_BB}",
    }[defect]
    if defect == "exit_mismatch":
        diff["exit_item_id"] = fd.WINDOWS_L15
    elif defect == "platform_mismatch":
        diff["platform"] = "windows"
    elif defect == "missing_exit":
        del diff["exit_item_id"]
    elif defect == "verdict_only_extra":
        diff["verdict_only_cases"] = sorted([*vo_here, _DPR1_BB])
    elif defect == "verdict_only_missing":
        diff["verdict_only_cases"] = vo_here[1:]
    else:
        # FULL 案在 A 側改記 NA（A 側逐案結果拿掉）：處置表沒有在本出口授予它 NA。
        del diff["a_cases"][_DPR1_BB]
        diff["not_applicable"]["a"][_DPR1_BB] = fd.NA_A
    result = _linux(table, segments=segments)
    assert result["verdict"] == ab_verdict.INCOMPLETE, result["notes"]
    assert expected in result["notes"], result["notes"]


def test_a02_unproven_blocks_even_on_post_release(tmp_path):
    """編排者 2026-12-21 裁定第 5 點（DP-11）：``a02_extra_nodes`` 未證明時一律擋出口（INCOMPLETE），
    EXTERNAL ``post_release`` 列也一樣，與外部證據的「不擋」無關。

    現行處置檔沒有帶 ``a02_extra_nodes`` 的 EXTERNAL 列，以合成處置列建構。正向前提：同一候選、同一平台的 L1 結果中
    該節點 PASS → 出口 PASS。
    """
    node = fd.ROLLBACK_EXTRA_NODE
    target = (fd.WINDOWS_L15, "windows", _DPR1_EXTERNAL)
    table = _dpr1_table(tmp_path, {target: {
        **fd.external_fields(mode="post_release", location="bench-windows"), "a02_extra_nodes": [node],
    }})
    assert fd.field(table.rows[target], "a02_extra_nodes") == (node,)

    proven = _windows(table, l1_results=[fd.l1_results(platform="windows", nodes={node: "PASS"})])
    assert proven["verdict"] == ab_verdict.PASS, proven["notes"]
    assert not any(f"a02 coverage unproven: {node}" in str(item) for item in proven["notes"])

    result = _windows(table)
    row = _exit_row(result, _DPR1_EXTERNAL)
    assert row["status"] == "EXTERNAL_PENDING", row
    assert row["resolved"] is False
    assert result["verdict"] == ab_verdict.INCOMPLETE, result["notes"]
    assert f"a02 coverage unproven: {node}" in result["notes"], result["notes"]
    assert any(str(item).startswith("unresolved rows: ") and _DPR1_EXTERNAL in str(item)
               for item in result["notes"]), result["notes"]


@pytest.mark.parametrize("platform", ["same_platform", "other_platform", "missing_platform"])
def test_l1_results_filtered_by_platform(tmp_path, platform):
    """編排者 2026-12-21 裁定第 6 點（DP-7／S-K）：``l1_results`` 每項必須帶 ``platform`` 且等於本出口平台才採；
    缺 ``platform``、平台不同 → 不採（＝該證據不存在），依賴它的 NA_BOTH 列與 a02 節點不解決、出口 INCOMPLETE。"""
    node = fd.ROLLBACK_EXTRA_NODE
    triple = (fd.LINUX_L15, "linux", fd.ROLLBACK_CASE)
    table = _dpr1_table(tmp_path, {triple: {"a02_extra_nodes": [node]}})
    item = fd.l1_ok({node: "PASS"}, platform="windows" if platform == "other_platform" else "linux")
    if platform == "missing_platform":
        del item["platform"]
    result = _linux(table, l1_results=[item])
    wal = _exit_row(result, fd.WAL_CASE)
    rollback = _exit_row(result, fd.ROLLBACK_CASE)
    if platform == "same_platform":
        assert result["verdict"] == ab_verdict.PASS, result["notes"]
        assert wal["status"] == "na_resolved" and rollback["resolved"] is True
        return
    assert result["verdict"] == ab_verdict.INCOMPLETE, result["notes"]
    assert wal["status"] == "na_unresolved" and wal["resolved"] is False, wal
    assert rollback["resolved"] is False, rollback
    assert f"a02 coverage unproven: {node}" in result["notes"], result["notes"]
    assert any(str(note).startswith(f"na_both alternative coverage unproven: {fd.WAL_CASE}")
               for note in result["notes"]), result["notes"]


# ---------------------------------------------------------------------------
# Stage 3 D-PR2b（Stage 3 機制設計 r5 §2.② BR-A3、§3 T-30）：可核對的單側 FAIL 不得被降成 INFRA。
# ---------------------------------------------------------------------------


def test_combine_bridge_single_side_fail_is_fail(tmp_path: Path):
    """T-30（BR-A3）：B 的 bridge 案可核對 FAIL、沒有 comparison.json，其他案都乾淨 → 判 FAIL，不是 INFRA。

    以真的 ``diff_l15`` 輸出餵給 ``combine``；判定表本身不改，優先序仍是產品失敗先於完整性。
    """
    import fakes_bridge_compare as fb

    failed_case, clean_case = "l15-half-prompt", "co-01-line-buffering"
    packs = fb.packs(tmp_path)
    rows = [
        fb.row("s000-cli", ["session", "list"], {"ok": True, "sessions": [{"com": "COM0", "state": "READY"}]}),
        fb.row("s001-cli", ["wal", "current-seq"], {"ok": True, "seq": 7}),
    ]
    reports = {side: tmp_path / side for side in ("a", "b")}
    for side, report_dir in reports.items():
        fb.write_case(report_dir, clean_case, packs[side], rows)
    fb.write_case(reports["a"], failed_case, packs["a"], rows)
    fb.write_case(reports["b"], failed_case, packs["b"], rows[:1], verdict="FAIL", comparison=None)

    def judge(required: set[str], b_status: str):
        diff = diff_l15(reports["a"], reports["b"], registered={}, case_changes={}, required_case_ids=required,
                        rules_path=RULES_PATH)
        return diff, ab_verdict.combine("l1.5", a_status="PASS", b_status=b_status, diff=diff, registered={})

    diff, (verdict, reason_code, notes) = judge({failed_case, clean_case}, "FAIL")

    assert (verdict, reason_code) == ("FAIL", None), notes
    assert [(row["side"], row["case"]) for row in diff["product_failures"]] == [("b", failed_case)]
    assert diff["b_cases"] == {clean_case: "PASS", failed_case: "FAIL"}
    assert diff["a_cases"] == {clean_case: "PASS", failed_case: "PASS"}
