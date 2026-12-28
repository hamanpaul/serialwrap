"""T7B：L1.5 A/B 報告差分的紅燈契約。"""

from __future__ import annotations

import copy
import hashlib
import importlib
import json
import subprocess
from pathlib import Path

import pytest
pytestmark = [pytest.mark.core_portable, pytest.mark.memory_only]

import yaml

import fakes_ab_diff as fakes
import fakes_disposition as fd
from stage3_fakes import wal_record
from tools.stage3.ab_diff import DIFF_SCHEMA, diff_l15, load_rules, normalize_response
from tools.stage3.reason_codes import HarnessError


ROOT = Path(__file__).resolve().parents[1]
RULES_PATH = ROOT / "contracts" / "ab_normalization.yaml"
BEHAVIOR_CHANGES_PATH = ROOT / "contracts" / "behavior_changes.yaml"


def _pair(tmp_path: Path, case_id: str, *, runner: str = "bridge", **kwargs):
    a_dir = tmp_path / "a"
    b_dir = tmp_path / "b"
    fakes.write_run(a_dir, case_id, side="a", runner=runner, **kwargs)
    fakes.write_run(b_dir, case_id, side="b", runner=runner, **kwargs)
    return a_dir, b_dir


def _diff(a_dir: Path, b_dir: Path, required: set[str], *, registered=None, case_changes=None):
    return diff_l15(
        a_dir,
        b_dir,
        registered=registered or {},
        case_changes=case_changes or {},
        required_case_ids=required,
        rules_path=RULES_PATH,
    )


def _call(argv, response, *, rc=0):
    return {"argv": list(argv), "rc": rc, "response": response}


def _has_problem(result, side: str, fragment: str) -> bool:
    return any(fragment in str(problem) for problem in result["integrity_problems"][side])


def _source_ref_exists(report_dir: Path, source_ref: str) -> bool:
    rel = source_ref.split("#", 1)[0]
    path = Path(rel)
    return not path.is_absolute() and (report_dir / path).is_file()


def test_identical_reports_ok(tmp_path: Path):
    case_id = fakes.CASE_ID
    a_dir, b_dir = _pair(tmp_path, case_id)

    result = _diff(a_dir, b_dir, {case_id})

    assert result["schema_version"] == DIFF_SCHEMA
    assert result["ok"] is True
    assert result["differences"] == []


def test_missing_required_case_breaks_integrity(tmp_path: Path):
    case_id = "required-case"
    a_dir = tmp_path / "a"
    b_dir = tmp_path / "b"
    fakes.write_run(a_dir, case_id, side="a")

    result = _diff(a_dir, b_dir, {case_id})

    assert result["integrity"]["b"] is False
    assert _has_problem(result, "b", case_id)


def test_insufficient_comparison_breaks_integrity(tmp_path: Path):
    case_id = "insufficient-case"
    a_dir, b_dir = _pair(tmp_path, case_id, verdict="INSUFFICIENT_EVIDENCE")

    result = _diff(a_dir, b_dir, {case_id})

    assert result["integrity"]["a"] is False
    assert _has_problem(result, "a", "INSUFFICIENT_EVIDENCE")
    assert result["product_failures"] == []


def test_bridge_unclean_shutdown_breaks_integrity(tmp_path: Path):
    case_id = "bridge-unclean-shutdown"
    a_dir, b_dir = _pair(tmp_path, case_id, complete=False)

    result = _diff(a_dir, b_dir, {case_id})

    assert result["integrity"]["a"] is False
    assert _has_problem(result, "a", "closed_cleanly")
    assert _has_problem(result, "a", "bridge-manifest.failure")


def test_bridge_declared_source_hash_mismatch_breaks_integrity(tmp_path: Path):
    case_id = "bridge-source-hash-mismatch"
    a_dir, b_dir = _pair(tmp_path, case_id)
    wire = b_dir / case_id / "bridge" / "1" / "wire.ndjson"
    wire.write_bytes(wire.read_bytes() + b" ")

    result = _diff(a_dir, b_dir, {case_id})

    assert result["integrity"]["b"] is False
    assert _has_problem(result, "b", "source hash mismatch: wire.ndjson")


@pytest.mark.parametrize(
    "missing_file",
    ["manifest.json", "comparison.json", "bridge-manifest.json", "daemon.log", "wal"],
)
def test_bridge_required_evidence_file_missing_breaks_integrity(tmp_path: Path, missing_file: str):
    case_id = f"bridge-missing-{missing_file.replace('/', '-') }"
    a_dir = tmp_path / "a"
    b_dir = tmp_path / "b"
    fakes.write_run(a_dir, case_id, side="a")
    fakes.write_run(b_dir, case_id, side="b", missing=(missing_file,))

    result = _diff(a_dir, b_dir, {case_id})

    assert result["integrity"]["b"] is False
    assert _has_problem(result, "b", missing_file)


def test_invariant_fail_both_sides_reported(tmp_path: Path):
    case_id = "safety-case"
    a_dir = tmp_path / "a"
    b_dir = tmp_path / "b"
    for report_dir, side in ((a_dir, "a"), (b_dir, "b")):
        fakes.write_run(report_dir, case_id, side=side, verdict="FAIL",
                        invariants=[("zero_tx_on_reject", "FAIL")])

    result = _diff(a_dir, b_dir, {case_id})

    assert f"A:{case_id}:zero_tx_on_reject" in result["safety_violations"]
    assert f"B:{case_id}:zero_tx_on_reject" in result["safety_violations"]


def test_verdict_difference_is_reported(tmp_path: Path):
    case_id = "verdict-difference"
    a_dir = tmp_path / "a"
    b_dir = tmp_path / "b"
    fakes.write_run(a_dir, case_id, side="a", verdict="PASS")
    fakes.write_run(b_dir, case_id, side="b", verdict="FAIL", reason="B verdict failure")

    result = _diff(a_dir, b_dir, {case_id})

    assert any(item["case"] == case_id and item["path"] == "comparison.verdict" and item["kind"] == "verdict"
               for item in result["differences"])
    assert result["ok"] is False


def test_cli_return_code_difference_is_reported(tmp_path: Path):
    case_id = "rc-difference"
    a_dir = tmp_path / "a"
    b_dir = tmp_path / "b"
    fakes.write_run(a_dir, case_id, side="a", calls=[_call(["session", "list"], {"ok": True}, rc=0)])
    fakes.write_run(b_dir, case_id, side="b", calls=[_call(["session", "list"], {"ok": True}, rc=1)])

    result = _diff(a_dir, b_dir, {case_id})

    assert any(item["case"] == case_id and item["kind"] == "rc" and item["path"].endswith(".rc")
               for item in result["differences"])


def test_repeated_runs_are_all_compared(tmp_path: Path):
    case_id = "repeated-case"
    a_dir = tmp_path / "a"
    b_dir = tmp_path / "b"
    for run_index in (1, 2):
        fakes.write_run(a_dir, case_id, side="a", run_index=run_index,
                        calls=[_call(["session", "list"], {"state": "READY"})])
        b_state = "READY" if run_index == 1 else "ATTACHED"
        fakes.write_run(b_dir, case_id, side="b", run_index=run_index,
                        calls=[_call(["session", "list"], {"state": b_state})])

    result = _diff(a_dir, b_dir, {case_id})

    assert any(item["case"] == case_id and "state" in item["path"]
               and item["source_refs"]["b"].startswith(f"{case_id}/bridge/2/")
               for item in result["differences"])


def test_exception_message_ignored_g1(tmp_path: Path):
    case_id = "g1-exception-case"
    a_dir = tmp_path / "a"
    b_dir = tmp_path / "b"
    fakes.write_run(a_dir, case_id, side="a", calls=[_call(
        ["session", "list"], {"ok": False, "error_code": "EXCEPTION", "message": "Python detail"}, rc=1)])
    fakes.write_run(b_dir, case_id, side="b", calls=[_call(
        ["session", "list"], {"ok": False, "error_code": "EXCEPTION", "message": "Rust detail"}, rc=1)])

    result = _diff(a_dir, b_dir, {case_id})

    assert result["differences"] == []


def test_set_path_order_ignored_g2(tmp_path: Path):
    case_id = "g2-order-case"
    a_dir = tmp_path / "a"
    b_dir = tmp_path / "b"
    fakes.write_run(a_dir, case_id, side="a", calls=[
        _call(["event", "reload"], {"ok": True, "added": ["alpha", "beta"], "removed": [], "changed": []}),
        _call(["session", "list"], {"ok": True, "sessions": ["alpha", "beta"]}),
    ])
    fakes.write_run(b_dir, case_id, side="b", calls=[
        _call(["event", "reload"], {"ok": True, "added": ["beta", "alpha"], "removed": [], "changed": []}),
        _call(["session", "list"], {"ok": True, "sessions": ["beta", "alpha"]}),
    ])

    result = _diff(a_dir, b_dir, {case_id})

    assert len(result["differences"]) == 1
    assert result["differences"][0]["kind"] == "value"
    assert "sessions" in result["differences"][0]["path"]


def test_volatile_and_root_normalized(tmp_path: Path):
    case_id = "volatile-root-case"
    a_dir = tmp_path / "a"
    b_dir = tmp_path / "b"
    fakes.write_run(a_dir, case_id, side="a", calls=[_call(
        ["session", "list"], {"pid": 4101, "state_path": "A_INSTANCE_ROOT/state.json"})])
    fakes.write_run(b_dir, case_id, side="b", calls=[_call(
        ["session", "list"], {"pid": 4202, "state_path": "B_INSTANCE_ROOT/state.json"})])

    result = _diff(a_dir, b_dir, {case_id})

    assert result["differences"] == []


def test_difference_attributed_to_case_change(tmp_path: Path):
    case_id = "sc15-console-ring-drop-oldest"
    a_dir = tmp_path / "a"
    b_dir = tmp_path / "b"
    fakes.write_run(a_dir, case_id, side="a", calls=[_call(["session", "list"], {"state": "ATTACHED"})])
    fakes.write_run(b_dir, case_id, side="b", calls=[_call(["session", "list"], {"state": "READY"})])

    result = _diff(a_dir, b_dir, {case_id}, registered={"SC-15": "diff"}, case_changes={case_id: "SC-15"})

    assert result["differences"]
    assert result["differences"][0]["registered_change"] == "SC-15"


def test_mixed_runner_reports_preserve_sources(tmp_path: Path):
    case_ids = {runner: f"mixed-{runner}" for runner in fakes.RUNNERS}
    a_dir = tmp_path / "a"
    b_dir = tmp_path / "b"
    for runner, case_id in case_ids.items():
        a_calls = [_call(["session", "list"], {"state": "READY"})]
        b_calls = [_call(["session", "list"], {"state": "READY"})]
        verdict = "PASS"
        invariants = ()
        reason = "fixture result"
        if runner == "contract-blackbox":
            b_calls = [_call(["session", "list"], {"state": "ATTACHED"})]
        if runner == "windows-native":
            verdict = "FAIL"
            reason = "native case rejected product operation"
            invariants = [("zero_tx_on_reject", "FAIL")]
        fakes.write_run(a_dir, case_id, side="a", runner=runner, calls=a_calls)
        fakes.write_run(b_dir, case_id, side="b", runner=runner, calls=b_calls,
                        verdict=verdict, reason=reason, invariants=invariants)

    result = _diff(a_dir, b_dir, set(case_ids.values()))

    assert result["integrity"] == {"a": True, "b": False}
    assert _has_problem(result, "b", "runner source exit code nonzero: windows-native")
    blackbox_diff = next(item for item in result["differences"]
                         if item["case"] == case_ids["contract-blackbox"] and item["kind"] == "value")
    assert _source_ref_exists(a_dir, blackbox_diff["source_refs"]["a"])
    assert _source_ref_exists(b_dir, blackbox_diff["source_refs"]["b"])
    assert f"B:{case_ids['windows-native']}:zero_tx_on_reject" in result["safety_violations"]
    failure = next(item for item in result["product_failures"] if item["case"] == case_ids["windows-native"])
    assert failure["side"] == "b"
    assert _source_ref_exists(b_dir, failure["source_ref"])
    assert "/source/l1-results.json" in failure["source_ref"]
    failure_source = b_dir / failure["source_ref"].split("#", 1)[0]
    failure_report = fakes.read_json(failure_source)
    assert any(row["outcome"] == "failed" for row in failure_report["results"])
    for runner, case_id in case_ids.items():
        run_dir = b_dir / case_id / runner / "1"
        if runner == "bridge":
            manifest = fakes.read_json(run_dir / "manifest.json")
            assert manifest["schema_version"] == "l15-manifest.v1"
            assert manifest["artifacts"]["cli"]["sha256"] == "1" * 64
            assert manifest["artifacts"]["daemon"]["implementation"] == "rust"
            assert manifest["artifacts"]["daemon"]["sha256"] == "3" * 64
            assert manifest["artifacts"]["daemon"]["package_tree_sha256"] is None
            continue
        envelope = fakes.read_json(run_dir / "runner-observation.json")
        assert envelope["schema_version"] == fakes.OBSERVATION_SCHEMA
        release_manifest = run_dir / "source" / "release-manifest.json"
        release_document = fakes.read_json(release_manifest)
        assert release_document["schema_version"] == 1
        assert envelope["artifacts"]["release_manifest_sha256"] == fakes.source_sha256(release_manifest)
        assert envelope["artifacts"]["cli"]["sha256"] == release_document["components"]["cli"]["sha256"]
        assert envelope["artifacts"]["daemon"]["sha256"] == release_document["components"]["daemon"]["launcher"]["sha256"]
        assert envelope["artifacts"]["daemon"]["tree_sha256"] == release_document["components"]["daemon"]["package"]["tree_sha256"]
        for source in envelope["source_files"]:
            source_file = run_dir / source["path"]
            assert source_file.is_file()
            assert fakes.source_sha256(source_file) == source["sha256"]


@pytest.mark.parametrize(
    "runner,loss,expected_problem",
    [
        ("bridge", "source", "wire.ndjson"),
        ("bridge", "observation", "cli.ndjson"),
        ("contract-blackbox", "source", "source/l1-results.json"),
        ("contract-blackbox", "observation", "cli_observations"),
        ("windows-native", "source", "source/windows-transport-context.json"),
        ("windows-native", "observation", "cli_observations"),
        ("rust-l1", "source", "source/libtest.stdout.txt"),
        ("rust-l1", "observation", "cli_observations"),
    ],
    ids=["bridge-wire", "bridge-cli-observation", "blackbox-source", "blackbox-observation",
         "native-source", "native-observation", "rust-source", "rust-observation"],
)
def test_missing_runner_observation_breaks_integrity(tmp_path: Path, runner: str, loss: str, expected_problem: str):
    case_id = f"missing-{runner}-{loss}"
    a_dir = tmp_path / "a"
    b_dir = tmp_path / "b"
    fakes.write_run(a_dir, case_id, side="a", runner=runner)
    missing = (expected_problem,) if loss == "source" else ()
    observations = [] if loss == "observation" else None
    fakes.write_run(b_dir, case_id, side="b", runner=runner, missing=missing, observations=observations)

    result = _diff(a_dir, b_dir, {case_id})

    assert result["integrity"]["b"] is False
    assert _has_problem(result, "b", expected_problem)


@pytest.mark.parametrize("runner", fakes.RUNNERS, ids=fakes.RUNNERS)
@pytest.mark.parametrize(
    "identity_field",
    ["cli.sha256", "daemon.implementation", "daemon.sha256", "release_manifest_sha256"],
)
def test_missing_runner_artifact_identity_breaks_integrity(tmp_path: Path, runner: str, identity_field: str):
    case_id = f"identity-{runner}-{identity_field.replace('.', '-') }"
    a_dir = tmp_path / "a"
    b_dir = tmp_path / "b"
    fakes.write_run(a_dir, case_id, side="a", runner=runner)
    fakes.write_run(b_dir, case_id, side="b", runner=runner, identity_missing=(identity_field,))

    result = _diff(a_dir, b_dir, {case_id})

    assert result["integrity"]["b"] is False
    assert _has_problem(result, "b", f"missing artifact identity: artifacts.{identity_field}")


@pytest.mark.parametrize("runner", fakes.RUNNERS, ids=fakes.RUNNERS)
def test_cli_artifact_must_match_across_sides(tmp_path: Path, runner: str):
    case_id = f"cli-identity-mismatch-{runner}"
    a_dir = tmp_path / "a"
    b_dir = tmp_path / "b"
    fakes.write_run(a_dir, case_id, side="a", runner=runner)
    fakes.write_run(b_dir, case_id, side="b", runner=runner,
                    artifact_overrides={"cli": {"sha256": "f" * 64}})

    result = _diff(a_dir, b_dir, {case_id})

    assert result["integrity"]["b"] is False
    assert _has_problem(result, "b", "artifact identity mismatch: artifacts.cli.sha256")


@pytest.mark.parametrize("runner", fakes.RUNNERS, ids=fakes.RUNNERS)
@pytest.mark.parametrize("field", ["argv", "rc", "stdout"])
def test_missing_cli_observation_field_breaks_integrity(tmp_path: Path, runner: str, field: str):
    case_id = f"missing-{runner}-{field}"
    a_dir = tmp_path / "a"
    b_dir = tmp_path / "b"
    good_call = {"argv": ["session", "list"], "rc": 0, "stdout": "{\"ok\":true}"}
    bad_call = {key: value for key, value in good_call.items() if key != field}
    fakes.write_run(a_dir, case_id, side="a", runner=runner, observations=[good_call])
    fakes.write_run(b_dir, case_id, side="b", runner=runner, observations=[bad_call])

    result = _diff(a_dir, b_dir, {case_id})

    assert result["integrity"]["b"] is False
    assert _has_problem(result, "b", f"cli_observations[0].{field}")


def test_runner_source_hash_mismatch_breaks_integrity(tmp_path: Path):
    case_id = "source-hash-mismatch"
    a_dir = tmp_path / "a"
    b_dir = tmp_path / "b"
    fakes.write_run(a_dir, case_id, side="a", runner="contract-blackbox")
    b_run = fakes.write_run(b_dir, case_id, side="b", runner="contract-blackbox")
    source = b_run / "source" / "l1-results.json"
    source.write_bytes(source.read_bytes() + b" ")

    result = _diff(a_dir, b_dir, {case_id})

    assert result["integrity"]["b"] is False
    assert _has_problem(result, "b", "source hash mismatch: source/l1-results.json")


@pytest.mark.parametrize("runner", fakes.RUNNERS, ids=fakes.RUNNERS)
def test_unfinished_runner_breaks_integrity(tmp_path: Path, runner: str):
    case_id = f"unfinished-{runner}"
    a_dir = tmp_path / "a"
    b_dir = tmp_path / "b"
    fakes.write_run(a_dir, case_id, side="a", runner=runner)
    fakes.write_run(b_dir, case_id, side="b", runner=runner, complete=False)

    result = _diff(a_dir, b_dir, {case_id})

    assert result["integrity"]["b"] is False
    assert _has_problem(result, "b", "incomplete")


def test_runner_exit_code_alone_is_not_product_failure(tmp_path: Path):
    case_id = "runner-exit-code-only"
    a_dir = tmp_path / "a"
    b_dir = tmp_path / "b"
    fakes.write_run(a_dir, case_id, side="a", runner="contract-blackbox")
    fakes.write_run(b_dir, case_id, side="b", runner="contract-blackbox", runner_exit_code=1)

    result = _diff(a_dir, b_dir, {case_id})

    assert result["product_failures"] == []


def test_product_failure_survives_missing_required_case(tmp_path: Path):
    failed_case = "b-product-failure"
    missing_case = "b-missing-required"
    a_dir = tmp_path / "a"
    b_dir = tmp_path / "b"
    fakes.write_run(a_dir, failed_case, side="a")
    fakes.write_run(b_dir, failed_case, side="b", verdict="FAIL", reason="candidate command failed")
    fakes.write_run(a_dir, missing_case, side="a")

    result = _diff(a_dir, b_dir, {failed_case, missing_case})

    assert result["integrity"]["b"] is False
    assert _has_problem(result, "b", missing_case)
    failure = next(item for item in result["product_failures"] if item["case"] == failed_case)
    assert failure == {
        "side": "b",
        "case": failed_case,
        "source_ref": f"{failed_case}/bridge/1/comparison.json",
        "reason": "candidate command failed",
    }
    assert _source_ref_exists(b_dir, failure["source_ref"])


def test_product_failure_survives_other_side_integrity_problem(tmp_path: Path):
    case_id = "b-fail-a-integrity"
    a_dir = tmp_path / "a"
    b_dir = tmp_path / "b"
    fakes.write_run(a_dir, case_id, side="a", missing=("cli.ndjson",))
    fakes.write_run(b_dir, case_id, side="b", verdict="FAIL", reason="candidate command failed")

    result = _diff(a_dir, b_dir, {case_id})

    assert result["integrity"]["a"] is False
    assert _has_problem(result, "a", "cli.ndjson")
    assert any(item["side"] == "b" and item["case"] == case_id for item in result["product_failures"])


@pytest.mark.parametrize("b_verdict", ["PASS", "FAIL"], ids=["absolute-pass", "absolute-fail"])
def test_rust_only_without_field_scope_keeps_differences_and_b_failure(tmp_path: Path, b_verdict: str):
    # N1b-1b §3.7（編排者補充第 3 點；改寫自 ``test_rust_only_uses_absolute_acceptance_and_keeps_b_failure``，方向一）：
    # 案雖在 absolute_only BC 的 case_ids 內，但 case_changes 是 plain dict（沒有欄位範圍）時，F-6 之後不再整案吸收：
    # 差異照實保留、``registered_change`` 不指派（未登記），B 側 FAIL 仍進 product_failures。
    case_id = "bc06-shutdown-self-test-flush"
    change_id = "BC-06"
    a_dir = tmp_path / "a"
    b_dir = tmp_path / "b"
    fakes.write_run(a_dir, case_id, side="a", calls=[_call(["session", "self-test"], {"result": "python-only"})])
    fakes.write_run(b_dir, case_id, side="b", verdict=b_verdict,
                    reason="Rust absolute contract failed" if b_verdict == "FAIL" else "fixture result",
                    calls=[_call(["session", "self-test"], {"result": "rust-implementation"})])

    result = _diff(a_dir, b_dir, {case_id}, registered={change_id: "absolute_only"},
                   case_changes={case_id: change_id})

    # absolute_only 案的差異不再因 case_ids 而整案吸收（F-6）：每一筆差異都是未登記差異。
    case_differences = [item for item in result["differences"] if item["case"] == case_id]
    assert [item["path"] for item in case_differences if item["kind"] == "value"] == ["op[s000-cli].call[0].result"]
    assert all(item["registered_change"] is None for item in case_differences), case_differences
    assert result.get("waivers_applied", {}) == {}
    if b_verdict == "FAIL":
        failure = next(item for item in result["product_failures"] if item["case"] == case_id)
        assert failure["side"] == "b"
        assert failure["reason"] == "Rust absolute contract failed"
        assert _source_ref_exists(b_dir, failure["source_ref"])
    else:
        assert result["product_failures"] == []


@pytest.mark.parametrize("b_verdict", ["PASS", "FAIL"], ids=["absolute-pass", "absolute-fail"])
def test_rust_only_field_scope_masks_difference_and_keeps_b_failure(tmp_path: Path, b_verdict: str):
    # N1b-1b §3.7（編排者補充第 3 點；改寫自 ``test_rust_only_uses_absolute_acceptance_and_keeps_b_failure``，方向二）：
    # BC-06 以 ``match: any``、``path: result`` 登記欄位範圍、cases 含該案時，該差異被遮罩並記入 ``waivers_applied``；
    # 同一案的其他差異（B FAIL 時的 verdict）仍保留，B 側 FAIL 進 product_failures 的斷言與原測試相同。
    case_id = "bc06-shutdown-self-test-flush"
    change_id = "BC-06"
    bc_path = _n1b1b_bc_file(tmp_path, _n1b1b_change(
        change_id, cases=[case_id], ab_fields=[_n1b1b_scope([case_id], "any", "result")],
    ))
    a_dir = tmp_path / "a"
    b_dir = tmp_path / "b"
    fakes.write_run(a_dir, case_id, side="a", calls=[_call(["session", "self-test"], {"result": "python-only"})])
    fakes.write_run(b_dir, case_id, side="b", verdict=b_verdict,
                    reason="Rust absolute contract failed" if b_verdict == "FAIL" else "fixture result",
                    calls=[_call(["session", "self-test"], {"result": "rust-implementation"})])

    result, _registered = _n1b1b_diff(a_dir, b_dir, {case_id}, bc_path)

    case_differences = [item for item in result["differences"] if item["case"] == case_id]
    assert [item for item in case_differences if item["kind"] == "value"] == []
    # 欄位範圍只遮罩已登記的欄位；其餘差異（verdict）不被吸收，也不指派 registered_change。
    assert all(item["registered_change"] is None for item in case_differences), case_differences
    assert [item["kind"] for item in case_differences] == (["verdict"] if b_verdict == "FAIL" else [])
    assert _n1b1b_waived_ids(result, case_id) == [(change_id, 0)]
    if b_verdict == "FAIL":
        failure = next(item for item in result["product_failures"] if item["case"] == case_id)
        assert failure["side"] == "b"
        assert failure["reason"] == "Rust absolute contract failed"
        assert _source_ref_exists(b_dir, failure["source_ref"])
    else:
        assert result["product_failures"] == []


@pytest.mark.parametrize(
    "command,argv",
    [("daemon-status", ["daemon", "status"]), ("health-status", ["health.status"])],
    ids=["daemon-status", "health-status"],
)
def test_foreign_holders_success_top_level_snapshot_is_ignored(tmp_path: Path, command: str, argv: list[str]):
    case_id = f"foreign-holders-{command}"
    a_dir = tmp_path / "a"
    b_dir = tmp_path / "b"
    fakes.write_run(a_dir, case_id, side="a", calls=[_call(argv, {
        "ok": True, "pid": 4101, "multi_open": False,
        "foreign_holders": {"/dev/pts/7": 4101},
    })])
    fakes.write_run(b_dir, case_id, side="b", calls=[_call(argv, {
        "ok": True, "pid": 4202, "multi_open": False,
        "foreign_holders": {"/dev/pts/8": 4202},
    })])

    result = _diff(a_dir, b_dir, {case_id})

    assert result["differences"] == []


def test_foreign_holders_empty_success_snapshot_is_ignored(tmp_path: Path):
    case_id = "foreign-holders-empty"
    a_dir = tmp_path / "a"
    b_dir = tmp_path / "b"
    argv = ["daemon", "status"]
    fakes.write_run(a_dir, case_id, side="a", calls=[_call(argv, {
        "ok": True, "pid": 4101, "foreign_holders": {},
    })])
    fakes.write_run(b_dir, case_id, side="b", calls=[_call(argv, {
        "ok": True, "pid": 4202, "foreign_holders": {},
    })])

    result = _diff(a_dir, b_dir, {case_id})

    assert result["differences"] == []
    assert result["ok"] is True


@pytest.mark.parametrize(
    "holder_key",
    ["holder_unknown", "device", "relative/tty0", r"\\.\COM3"],
    ids=["holder-unknown", "device", "relative-path", "windows-device-path"],
)
def test_foreign_holders_non_dev_key_matching_own_pid_is_compared(
    tmp_path: Path, holder_key: str,
):
    case_id = "foreign-holders-non-dev-key"
    a_dir = tmp_path / "a"
    b_dir = tmp_path / "b"
    argv = ["daemon", "status"]
    fakes.write_run(a_dir, case_id, side="a", calls=[_call(argv, {
        "ok": True, "pid": 4101, "foreign_holders": {},
    })])
    fakes.write_run(b_dir, case_id, side="b", calls=[_call(argv, {
        "ok": True, "pid": 4202, "foreign_holders": {holder_key: 4202},
    })])

    result = _diff(a_dir, b_dir, {case_id})

    assert any("foreign_holders" in item["path"] for item in result["differences"])
    assert result["ok"] is False


def test_foreign_holders_dangerous_holder_is_not_masked(tmp_path: Path):
    case_id = "foreign-holders-dangerous"
    a_dir = tmp_path / "a"
    b_dir = tmp_path / "b"
    a_response = {"ok": True, "pid": 4101, "multi_open": False, "foreign_holders": {}}
    b_response = {"ok": True, "pid": 4202, "multi_open": True,
                  "foreign_holders": {"/dev/pts/8": {"device": "/dev/pts/8", "pids": [9999]}}}
    fakes.write_run(a_dir, case_id, side="a", calls=[_call(["daemon", "status"], a_response)])
    fakes.write_run(b_dir, case_id, side="b", calls=[_call(["daemon", "status"], b_response)])

    result = _diff(a_dir, b_dir, {case_id})

    assert result["differences"]
    assert any("multi_open" in item["path"] for item in result["differences"])
    assert any("foreign_holders" in item["path"] for item in result["differences"])


def test_device_attach_foreign_holder_is_compared_strictly(tmp_path: Path):
    case_id = "foreign-holders-device-attach"
    a_dir = tmp_path / "a"
    b_dir = tmp_path / "b"
    argv = ["device", "attach", "--selector", "COM0"]
    fakes.write_run(a_dir, case_id, side="a", calls=[_call(argv, {
        "ok": False, "error_code": "DEVICE_STILL_HELD", "pids": [4101], "holder_unknown": False,
        "foreign_holders": {"fixture-device": 4101},
    }, rc=1)])
    fakes.write_run(b_dir, case_id, side="b", calls=[_call(argv, {
        "ok": False, "error_code": "DEVICE_STILL_HELD", "pids": [9999], "holder_unknown": False,
        "foreign_holders": {"fixture-device": 9999},
    }, rc=1)])

    result = _diff(a_dir, b_dir, {case_id})

    assert any("foreign_holders" in item["path"] for item in result["differences"])
    assert any("pids" in item["path"] for item in result["differences"])


def test_foreign_holders_success_snapshot_with_unknown_is_not_ignored(tmp_path: Path):
    case_id = "foreign-holders-status-unknown"
    a_dir = tmp_path / "a"
    b_dir = tmp_path / "b"
    fakes.write_run(a_dir, case_id, side="a", calls=[_call(["daemon", "status"], {
        "ok": True, "pid": 4101, "multi_open": False,
        "foreign_holders": {"/dev/pts/7": {"device": "/dev/pts/7", "holder_unknown": False, "pids": [4101]}},
    })])
    fakes.write_run(b_dir, case_id, side="b", calls=[_call(["daemon", "status"], {
        "ok": True, "pid": 4202, "multi_open": False,
        "foreign_holders": {"/dev/pts/7": {"device": "/dev/pts/7", "holder_unknown": True, "pids": [4202]}},
    })])

    result = _diff(a_dir, b_dir, {case_id})

    assert any("holder_unknown" in item["path"] for item in result["differences"])


def test_foreign_holders_other_successful_command_is_not_ignored(tmp_path: Path):
    case_id = "foreign-holders-other-command"
    a_dir = tmp_path / "a"
    b_dir = tmp_path / "b"
    fakes.write_run(a_dir, case_id, side="a", calls=[_call(["session", "list"], {
        "ok": True, "foreign_holders": {"fixture-device": 4101},
    })])
    fakes.write_run(b_dir, case_id, side="b", calls=[_call(["session", "list"], {
        "ok": True, "foreign_holders": {"fixture-device": 4202},
    })])

    result = _diff(a_dir, b_dir, {case_id})

    assert any("foreign_holders" in item["path"] for item in result["differences"])


def test_foreign_holders_holder_unknown_is_not_masked(tmp_path: Path):
    case_id = "foreign-holders-unknown"
    a_dir = tmp_path / "a"
    b_dir = tmp_path / "b"
    fakes.write_run(a_dir, case_id, side="a", calls=[_call(["device", "attach", "--selector", "COM0"], {
        "ok": False, "error_code": "DEVICE_STILL_HELD", "pids": [], "holder_unknown": False,
        "foreign_holders": {},
    }, rc=1)])
    fakes.write_run(b_dir, case_id, side="b", calls=[_call(["device", "attach", "--selector", "COM0"], {
        "ok": False, "error_code": "DEVICE_STILL_HELD", "pids": [], "holder_unknown": True,
        "foreign_holders": {},
    }, rc=1)])

    result = _diff(a_dir, b_dir, {case_id})

    assert any("holder_unknown" in item["path"] for item in result["differences"])


def test_foreign_holders_error_response_is_not_masked(tmp_path: Path):
    case_id = "foreign-holders-error"
    a_dir = tmp_path / "a"
    b_dir = tmp_path / "b"
    fakes.write_run(a_dir, case_id, side="a", calls=[_call(["daemon", "status"], {
        "ok": False, "error_code": "EXCEPTION", "message": "same", "foreign_holders": {},
    }, rc=1)])
    fakes.write_run(b_dir, case_id, side="b", calls=[_call(["daemon", "status"], {
        "ok": False, "error_code": "EXCEPTION", "message": "same",
        "foreign_holders": {"fixture-device": {"device": "fixture-device", "holder_unknown": True}},
    }, rc=1)])

    result = _diff(a_dir, b_dir, {case_id})

    assert any("foreign_holders" in item["path"] for item in result["differences"])


def test_foreign_holders_nested_same_name_is_not_masked(tmp_path: Path):
    case_id = "foreign-holders-nested"
    a_dir = tmp_path / "a"
    b_dir = tmp_path / "b"
    fakes.write_run(a_dir, case_id, side="a", calls=[_call(["daemon", "status"], {
        "ok": True, "pid": 4101, "foreign_holders": {"/dev/pts/7": 4101},
        "metadata": {"foreign_holders": {"origin": "A"}},
    })])
    fakes.write_run(b_dir, case_id, side="b", calls=[_call(["daemon", "status"], {
        "ok": True, "pid": 4202, "foreign_holders": {"/dev/pts/8": 4202},
        "metadata": {"foreign_holders": {"origin": "B"}},
    })])

    result = _diff(a_dir, b_dir, {case_id})

    assert any("metadata.foreign_holders" in item["path"] for item in result["differences"])


def test_foreign_holders_does_not_hide_independent_safety_invariant(tmp_path: Path):
    case_id = "foreign-holders-independent-safety"
    a_dir = tmp_path / "a"
    b_dir = tmp_path / "b"
    fakes.write_run(a_dir, case_id, side="a", calls=[_call(["daemon", "status"], {
        "ok": True, "pid": 4101, "foreign_holders": {"/dev/pts/7": 4101},
    })])
    fakes.write_run(b_dir, case_id, side="b", calls=[_call(["daemon", "status"], {
        "ok": True, "pid": 4202, "foreign_holders": {"/dev/pts/8": 4202},
    })], invariants=[("zero_tx_on_reject", "FAIL")])

    result = _diff(a_dir, b_dir, {case_id})

    assert f"B:{case_id}:zero_tx_on_reject" in result["safety_violations"]


@pytest.mark.parametrize(
    "field,value",
    [("state", "READY"), ("holder_unknown", True), ("error_code", "DEVICE_STILL_HELD")],
    ids=["state", "holder-unknown", "error-code"],
)
def test_null_and_value_are_not_normalized_to_each_other(field: str, value, tmp_path: Path):
    rules = yaml.safe_load(RULES_PATH.read_bytes())
    absent_value = normalize_response({field: None}, rules=rules, instance_root="A_INSTANCE_ROOT")
    present_value = normalize_response({field: value}, rules=rules, instance_root="B_INSTANCE_ROOT")

    assert absent_value != present_value


def test_non_g2_list_order_is_preserved_by_normalizer():
    rules = yaml.safe_load(RULES_PATH.read_bytes())

    a_value = normalize_response({"sessions": ["alpha", "beta"]}, rules=rules, instance_root="A_INSTANCE_ROOT")
    b_value = normalize_response({"sessions": ["beta", "alpha"]}, rules=rules, instance_root="B_INSTANCE_ROOT")

    assert a_value != b_value


def test_ab_normalization_contract_appends_required_keys_without_changing_mappings():
    rules = yaml.safe_load(RULES_PATH.read_bytes())

    assert rules.get("g1_exception_message") is True
    g2_paths = {(tuple(item["command"]), item["json_path"]) for item in rules.get("g2_set_paths", [])}
    assert (("event", "reload"), "added") in g2_paths
    assert (("event", "reload"), "removed") in g2_paths
    assert (("event", "reload"), "changed") in g2_paths
    assert rules.get("volatile_keys") == [
        "pid", "cmd_id", "wall_ts", "elapsed_ms", "socket", "created_at", "started_at", "finished_at",
        "last_rx_at", "last_tx_at", "last_probe_at", "last_state_change_at", "last_ready_at", "detached_at",
    ]
    assert rules.get("instance_root_placeholder") == "<ROOT>"
    mappings_digest = hashlib.sha256(json.dumps(
        rules["mappings"], ensure_ascii=False, sort_keys=True, separators=(",", ":")
    ).encode("utf-8")).hexdigest()
    assert mappings_digest == "7431e796655f1a6279d0c81f0302c383c5b746ead07ba27c6c39e02c520c6558"


def test_rust_only_case_basis_is_current_behavior_contract():
    contract = yaml.safe_load(BEHAVIOR_CHANGES_PATH.read_bytes())
    row = next(item for item in contract["changes"] if item["id"] == "BC-06")

    assert row["scope"] == "rust_only"
    assert row["ab_participation"] == "absolute_only"
    assert "bc06-shutdown-self-test-flush" in row["case_ids"]


@pytest.mark.parametrize(
    ("side", "implementation", "sha256", "tree_sha256"),
    [
        ("a", "python", None, "4" * 64),
        ("b", "rust", "3" * 64, None),
    ],
)
@pytest.mark.parametrize("runner", ["bridge", "contract-blackbox"])
def test_artifact_identity_is_implementation_specific(
    tmp_path: Path, side: str, implementation: str, sha256: str | None,
    tree_sha256: str | None, runner: str,
):
    case_id = f"identity-{runner}-{side}"
    report_dir = tmp_path / side
    fakes.write_run(report_dir, case_id, side=side, runner=runner)
    run_dir = report_dir / case_id / runner / "1"
    if runner == "bridge":
        raw_identity = fakes.read_json(run_dir / "manifest.json")["artifacts"]["daemon"]
        observed_tree = raw_identity["package_tree_sha256"]
    else:
        envelope = fakes.read_json(run_dir / "runner-observation.json")
        raw_identity = envelope["artifacts"]["daemon"]
        observed_tree = raw_identity["tree_sha256"]
    assert raw_identity["implementation"] == implementation
    assert raw_identity["sha256"] == sha256
    assert observed_tree == tree_sha256

    result = _diff(
        report_dir if side == "a" else tmp_path / "empty-a",
        report_dir if side == "b" else tmp_path / "empty-b",
        set(),
    )
    identity = result["a_cases"] if side == "a" else result["b_cases"]
    assert case_id in identity
    assert not _has_problem(result, side, "missing artifact identity: artifacts.daemon.sha256")
    assert not _has_problem(result, side, "missing artifact identity: artifacts.daemon.tree_sha256")
    assert implementation in {"python", "rust"}
    assert sha256 is None or len(sha256) == 64
    assert tree_sha256 is None or len(tree_sha256) == 64


@pytest.mark.parametrize("runner", ["bridge", "contract-blackbox"])
@pytest.mark.parametrize(
    ("side", "identity_field"),
    [("a", "daemon.tree_sha256"), ("b", "daemon.sha256")],
)
def test_missing_implementation_specific_artifact_identity_breaks_integrity(
    tmp_path: Path, runner: str, side: str, identity_field: str,
):
    case_id = f"missing-applicable-identity-{runner}-{side}"
    a_dir = tmp_path / "a"
    b_dir = tmp_path / "b"
    fakes.write_run(a_dir, case_id, side="a", runner=runner)
    fakes.write_run(b_dir, case_id, side="b", runner=runner)
    report_dir = a_dir if side == "a" else b_dir
    run_dir = report_dir / case_id / runner / "1"
    if runner == "bridge":
        manifest = fakes.read_json(run_dir / "manifest.json")
        raw_field = "package_tree_sha256" if identity_field.endswith("tree_sha256") else "sha256"
        del manifest["artifacts"]["daemon"][raw_field]
        fakes.write_json(run_dir / "manifest.json", manifest)
    else:
        envelope = fakes.read_json(run_dir / "runner-observation.json")
        del envelope["artifacts"]["daemon"][identity_field.rsplit(".", 1)[1]]
        fakes.write_json(run_dir / "runner-observation.json", envelope)

    result = _diff(a_dir, b_dir, {case_id})

    assert result["integrity"][side] is False
    assert _has_problem(result, side, f"artifact identity: artifacts.{identity_field}")


def test_a_side_failures_are_separated_from_candidate_product_failures(tmp_path: Path):
    case_id = "baseline-failure"
    a_dir = tmp_path / "a"
    b_dir = tmp_path / "b"
    fakes.write_run(a_dir, case_id, side="a", verdict="FAIL", reason="A observation failed")
    fakes.write_run(b_dir, case_id, side="b", verdict="PASS")

    result = _diff(a_dir, b_dir, {case_id})

    assert result["a_cases"][case_id] == "FAIL"
    assert result["baseline_failures"] == [{
        "side": "a", "case": case_id, "source_ref": f"{case_id}/bridge/1/comparison.json",
        "reason": "A observation failed",
    }]
    assert result["product_failures"] == []


def test_failures_on_both_sides_keep_separate_ownership(tmp_path: Path):
    case_id = "two-sided-failure"
    a_dir = tmp_path / "a"
    b_dir = tmp_path / "b"
    fakes.write_run(a_dir, case_id, side="a", verdict="FAIL", reason="A failed")
    fakes.write_run(b_dir, case_id, side="b", verdict="FAIL", reason="B failed")

    result = _diff(a_dir, b_dir, {case_id})

    assert [row["side"] for row in result["baseline_failures"]] == ["a"]
    assert [row["side"] for row in result["product_failures"]] == ["b"]


def test_b_failure_outside_required_case_is_not_a_product_failure(tmp_path: Path):
    required_case = "required-case"
    extra_case = "extra-case"
    a_dir = tmp_path / "a"
    b_dir = tmp_path / "b"
    fakes.write_run(a_dir, required_case, side="a")
    fakes.write_run(b_dir, required_case, side="b")
    fakes.write_run(b_dir, extra_case, side="b", verdict="FAIL")

    result = _diff(a_dir, b_dir, {required_case})

    assert result["product_failures"] == []
    assert any(row["case"] == extra_case and row["side"] == "b" for row in result["unverified_failures"])


def test_a_side_safety_failure_is_not_a_candidate_product_failure(tmp_path: Path):
    case_id = "baseline-safety-failure"
    a_dir = tmp_path / "a"
    b_dir = tmp_path / "b"
    fakes.write_run(a_dir, case_id, side="a", invariants=[("zero_tx_on_reject", "FAIL")])
    fakes.write_run(b_dir, case_id, side="b")

    result = _diff(a_dir, b_dir, {case_id})

    assert f"A:{case_id}:zero_tx_on_reject" in result["safety_violations"]
    assert result["product_failures"] == []
    assert result["baseline_failures"] == []


@pytest.mark.parametrize("outcome", ["skipped", "error"], ids=["skipped", "error"])
def test_unexecuted_required_runner_case_breaks_integrity_and_keeps_other_failures(
    tmp_path: Path, outcome: str,
):
    skipped_case = f"required-{outcome}"
    failed_case = "independent-product-failure"
    a_dir = tmp_path / "a"
    b_dir = tmp_path / "b"
    fakes.write_run(a_dir, skipped_case, side="a", runner="contract-blackbox")
    row = {
        "nodeid": "tests/contract_blackbox/test_l15_observation.py::test_required_observation",
        "outcome": outcome,
        "skip_kind": "pytest_skip" if outcome == "skipped" else None,
        "phases": {"setup": outcome, "call": outcome, "teardown": "passed"},
    }
    fakes.write_run(
        b_dir, skipped_case, side="b", runner="contract-blackbox", l1_results=[row],
        case_results=[{"nodeid": row["nodeid"], "source_ref": f"{skipped_case}/contract-blackbox/1/source/l1-results.json#results[0]"}],
        runner_exit_code=0,
    )
    fakes.write_run(a_dir, failed_case, side="a", runner="contract-blackbox")
    fakes.write_run(b_dir, failed_case, side="b", runner="contract-blackbox", verdict="FAIL")

    result = _diff(a_dir, b_dir, {skipped_case, failed_case})

    assert result["integrity"]["b"] is False
    assert _has_problem(result, "b", outcome)
    assert any(row["case"] == failed_case and row["side"] == "b" for row in result["product_failures"])


def test_nonzero_runner_exit_breaks_integrity_without_inventing_product_failure(tmp_path: Path):
    case_id = "runner-nonzero-exit"
    a_dir = tmp_path / "a"
    b_dir = tmp_path / "b"
    fakes.write_run(a_dir, case_id, side="a", runner="contract-blackbox")
    fakes.write_run(b_dir, case_id, side="b", runner="contract-blackbox", runner_exit_code=1)

    result = _diff(a_dir, b_dir, {case_id})

    assert result["integrity"]["b"] is False
    assert _has_problem(result, "b", "exit")
    assert result["product_failures"] == []


def test_nonzero_runner_exit_can_coexist_with_a_verified_product_failure(tmp_path: Path):
    case_id = "runner-nonzero-with-product-failure"
    a_dir = tmp_path / "a"
    b_dir = tmp_path / "b"
    fakes.write_run(a_dir, case_id, side="a", runner="contract-blackbox")
    fakes.write_run(b_dir, case_id, side="b", runner="contract-blackbox", verdict="FAIL", runner_exit_code=1)

    result = _diff(a_dir, b_dir, {case_id})

    assert result["integrity"]["b"] is False
    assert any(row["case"] == case_id for row in result["product_failures"])


def test_raw_runner_exit_is_checked_even_when_envelope_is_missing(tmp_path: Path):
    case_id = "raw-exit-without-envelope"
    a_dir = tmp_path / "a"
    b_dir = tmp_path / "b"
    fakes.write_run(a_dir, case_id, side="a", runner="contract-blackbox")
    b_run = fakes.write_run(
        b_dir, case_id, side="b", runner="contract-blackbox", runner_exit_code=1,
    )
    (b_run / "runner-observation.json").unlink()

    result = _diff(a_dir, b_dir, {case_id})

    assert result["integrity"]["b"] is False
    assert _has_problem(result, "b", "runner source exit code nonzero")
    assert result["product_failures"] == []


def test_envelope_and_raw_runner_exit_codes_must_match(tmp_path: Path):
    case_id = "runner-exit-code-mismatch"
    a_dir = tmp_path / "a"
    b_dir = tmp_path / "b"
    fakes.write_run(a_dir, case_id, side="a", runner="contract-blackbox")
    b_run = fakes.write_run(b_dir, case_id, side="b", runner="contract-blackbox")
    l1_path = b_run / "source/l1-results.json"
    l1_document = fakes.read_json(l1_path)
    l1_document["exit_code"] = 2
    fakes.write_json(l1_path, l1_document)
    envelope_path = b_run / "runner-observation.json"
    envelope = fakes.read_json(envelope_path)
    for source in envelope["source_files"]:
        if source["path"] == "source/l1-results.json":
            source["sha256"] = fakes.source_sha256(l1_path)
    fakes.write_json(envelope_path, envelope)

    result = _diff(a_dir, b_dir, {case_id})

    assert result["integrity"]["b"] is False
    assert _has_problem(result, "b", "runner exit code mismatch")


@pytest.mark.parametrize(
    ("source_result", "envelope_result", "should_report_safety", "should_report_unverified"),
    [("FAIL", "PASS", True, False), ("PASS", "FAIL", False, True)],
)
def test_raw_invariant_evidence_is_authoritative_and_independently_loaded(
    tmp_path: Path, source_result: str, envelope_result: str, should_report_safety: bool,
    should_report_unverified: bool,
):
    case_id = "invariant-source-mismatch"
    a_dir = tmp_path / "a"
    b_dir = tmp_path / "b"
    fakes.write_run(a_dir, case_id, side="a", runner="contract-blackbox")
    b_run = fakes.write_run(
        b_dir, case_id, side="b", runner="contract-blackbox",
        invariants=[("zero_tx_on_reject", envelope_result)],
        source_invariants=[{"id": "zero_tx_on_reject", "result": source_result}],
    )

    result = _diff(a_dir, b_dir, {case_id})

    assert result["integrity"]["b"] is False
    assert _has_problem(result, "b", "invariant evidence")
    expected = f"B:{case_id}:zero_tx_on_reject"
    assert (expected in result["safety_violations"]) is should_report_safety
    assert any(
        row["case"] == case_id and row["side"] == "b" and "invariant" in row["reason"]
        for row in result["unverified_failures"]
    ) is should_report_unverified
    assert fakes.read_json(b_run / "source/invariant-evidence.json")["invariants"][0]["result"] == source_result


def test_raw_invariant_failure_is_kept_when_envelope_omits_it(tmp_path: Path):
    case_id = "invariant-source-omitted"
    a_dir = tmp_path / "a"
    b_dir = tmp_path / "b"
    fakes.write_run(a_dir, case_id, side="a", runner="contract-blackbox")
    b_run = fakes.write_run(
        b_dir, case_id, side="b", runner="contract-blackbox",
        source_invariants=[{"id": "zero_tx_on_reject", "result": "FAIL"}],
    )
    envelope = fakes.read_json(b_run / "runner-observation.json")
    envelope["invariants"] = []
    fakes.write_json(b_run / "runner-observation.json", envelope)

    result = _diff(a_dir, b_dir, {case_id})

    assert f"B:{case_id}:zero_tx_on_reject" in result["safety_violations"]
    assert result["integrity"]["b"] is False


def test_raw_invariant_failure_survives_missing_envelope_as_unverified(tmp_path: Path):
    case_id = "invariant-without-envelope"
    a_dir = tmp_path / "a"
    b_dir = tmp_path / "b"
    fakes.write_run(a_dir, case_id, side="a", runner="contract-blackbox")
    b_run = fakes.write_run(
        b_dir, case_id, side="b", runner="contract-blackbox",
        source_invariants=[{"id": "zero_tx_on_reject", "result": "FAIL"}],
    )
    (b_run / "runner-observation.json").unlink()

    result = _diff(a_dir, b_dir, {case_id})

    assert result["integrity"]["b"] is False
    assert any(
        row["case"] == case_id and row["side"] == "b" and "invariant" in row["reason"]
        for row in result["unverified_failures"]
    )


def test_raw_invariant_failure_survives_other_integrity_problem(tmp_path: Path):
    case_id = "invariant-with-cli-missing"
    a_dir = tmp_path / "a"
    b_dir = tmp_path / "b"
    fakes.write_run(a_dir, case_id, side="a", runner="contract-blackbox")
    fakes.write_run(
        b_dir, case_id, side="b", runner="contract-blackbox",
        source_invariants=[{"id": "zero_tx_on_reject", "result": "FAIL"}],
        missing=("source/cli-observations.ndjson",),
    )

    result = _diff(a_dir, b_dir, {case_id})

    assert result["integrity"]["b"] is False
    assert f"B:{case_id}:zero_tx_on_reject" in result["safety_violations"]


def test_nonbridge_case_result_maps_exact_nodeid_without_case_id_substring(tmp_path: Path):
    case_id = "required-case-without-nodeid-token"
    nodeid = "tests/test_behavior.py::test_observed_cli_contract"
    a_dir = tmp_path / "a"
    b_dir = tmp_path / "b"
    fakes.write_run(a_dir, case_id, side="a", runner="contract-blackbox")
    fakes.write_run(
        b_dir, case_id, side="b", runner="contract-blackbox", verdict="FAIL",
        l1_results=[{"nodeid": nodeid, "outcome": "failed", "skip_kind": None,
                     "phases": {"setup": "passed", "call": "failed", "teardown": "passed"}}],
        case_results=[{"nodeid": nodeid, "source_ref": f"{case_id}/contract-blackbox/1/source/l1-results.json#results[0]"}],
    )

    result = _diff(a_dir, b_dir, {case_id})

    failure = next(row for row in result["product_failures"] if row["case"] == case_id)
    assert failure["source_ref"] == f"{case_id}/contract-blackbox/1/source/l1-results.json#results[0]"
    assert _source_ref_exists(b_dir, failure["source_ref"])


def test_nonbridge_case_mapping_does_not_use_overlapping_nodeid_substring(tmp_path: Path):
    case_id = "case-alpha"
    passing_nodeid = "tests/test_behavior.py::test_target"
    overlapping_failed_nodeid = "tests/test_behavior.py::test_case_alpha_extra"
    a_dir = tmp_path / "a"
    b_dir = tmp_path / "b"
    fakes.write_run(a_dir, case_id, side="a", runner="contract-blackbox")
    fakes.write_run(
        b_dir, case_id, side="b", runner="contract-blackbox", verdict="PASS", runner_exit_code=1,
        l1_results=[
            {"nodeid": passing_nodeid, "outcome": "passed", "skip_kind": None,
             "phases": {"setup": "passed", "call": "passed", "teardown": "passed"}},
            {"nodeid": overlapping_failed_nodeid, "outcome": "failed", "skip_kind": None,
             "phases": {"setup": "passed", "call": "failed", "teardown": "passed"}},
        ],
        case_results=[{"nodeid": passing_nodeid, "source_ref": f"{case_id}/contract-blackbox/1/source/l1-results.json#results[0]"}],
    )

    result = _diff(a_dir, b_dir, {case_id})

    assert result["integrity"]["b"] is False
    assert result["product_failures"] == []


def test_nonbridge_empty_case_results_break_integrity(tmp_path: Path):
    case_id = "empty-case-map"
    a_dir, b_dir = _pair(tmp_path, case_id, runner="contract-blackbox")
    b_run = b_dir / case_id / "contract-blackbox" / "1"
    envelope = fakes.read_json(b_run / "runner-observation.json")
    envelope["case_results"] = []
    fakes.write_json(b_run / "runner-observation.json", envelope)

    result = _diff(a_dir, b_dir, {case_id})

    assert result["integrity"]["b"] is False
    assert _has_problem(result, "b", "case_results")


def test_nonbridge_multiple_mapped_nodeids_keep_failure_source(tmp_path: Path):
    case_id = "multiple-mapped-results"
    nodeids = ["tests/test_behavior.py::test_first", "tests/test_behavior.py::test_second"]
    refs = [f"{case_id}/contract-blackbox/1/source/l1-results.json#results[{index}]" for index in range(2)]
    a_dir = tmp_path / "a"
    b_dir = tmp_path / "b"
    fakes.write_run(a_dir, case_id, side="a", runner="contract-blackbox")
    fakes.write_run(
        b_dir, case_id, side="b", runner="contract-blackbox", verdict="FAIL",
        l1_results=[
            {"nodeid": nodeids[0], "outcome": "failed", "skip_kind": None,
             "phases": {"setup": "passed", "call": "failed", "teardown": "passed"}},
            {"nodeid": nodeids[1], "outcome": "failed", "skip_kind": None,
             "phases": {"setup": "passed", "call": "failed", "teardown": "passed"}},
        ],
        case_results=[{"nodeid": nodeid, "source_ref": source_ref} for nodeid, source_ref in zip(nodeids, refs)],
    )

    result = _diff(a_dir, b_dir, {case_id})

    failures = [row for row in result["product_failures"] if row["case"] == case_id]
    assert [row["source_ref"] for row in failures] == refs


def test_case_map_source_is_preserved_in_diff_output(tmp_path: Path):
    case_id = "case-map-provenance"
    a_dir, b_dir = _pair(tmp_path, case_id, runner="contract-blackbox")
    result = _diff(a_dir, b_dir, {case_id})

    assert result["case_maps"] == [
        {"side": "a", "case": case_id, "runner": "contract-blackbox", "path": "tests/acceptance/cases.yaml", "sha256": "e" * 64},
        {"side": "b", "case": case_id, "runner": "contract-blackbox", "path": "tests/acceptance/cases.yaml", "sha256": "e" * 64},
    ]


def test_volatile_pid_and_instance_root_rules_do_not_enter_foreign_holders(tmp_path: Path):
    case_id = "foreign-holder-object-pid"
    a_dir = tmp_path / "a"
    b_dir = tmp_path / "b"
    fakes.write_run(a_dir, case_id, side="a", calls=[_call(["daemon", "status"], {
        "ok": True, "pid": 4101, "foreign_holders": {"/dev/ttyX": {"pid": 12, "path": "A_INSTANCE_ROOT/ttyX"}},
    })])
    fakes.write_run(b_dir, case_id, side="b", calls=[_call(["daemon", "status"], {
        "ok": True, "pid": 4202, "foreign_holders": {"/dev/ttyX": {"pid": 34, "path": "B_INSTANCE_ROOT/ttyX"}},
    })])

    result = _diff(a_dir, b_dir, {case_id})

    assert any("foreign_holders" in row["path"] for row in result["differences"])


def test_foreign_holders_null_and_value_are_compared_strictly(tmp_path: Path):
    case_id = "foreign-holder-null-value"
    a_dir = tmp_path / "a"
    b_dir = tmp_path / "b"
    fakes.write_run(a_dir, case_id, side="a", calls=[_call(["daemon", "status"], {"ok": True, "pid": 4101, "foreign_holders": None})])
    fakes.write_run(b_dir, case_id, side="b", calls=[_call(["daemon", "status"], {"ok": True, "pid": 4202, "foreign_holders": {"/dev/ttyX": {"pid": 34}}})])

    result = _diff(a_dir, b_dir, {case_id})

    assert any("foreign_holders" in row["path"] for row in result["differences"])


def test_error_response_foreign_holder_pid_is_not_volatile(tmp_path: Path):
    case_id = "foreign-holder-error-pid"
    a_dir = tmp_path / "a"
    b_dir = tmp_path / "b"
    fakes.write_run(a_dir, case_id, side="a", calls=[_call(["device", "attach"], {
        "ok": False, "error_code": "DEVICE_STILL_HELD", "pids": [12], "holder_unknown": False,
        "foreign_holders": {"/dev/ttyX": {"pid": 12}},
    }, rc=1)])
    fakes.write_run(b_dir, case_id, side="b", calls=[_call(["device", "attach"], {
        "ok": False, "error_code": "DEVICE_STILL_HELD", "pids": [34], "holder_unknown": False,
        "foreign_holders": {"/dev/ttyX": {"pid": 34}},
    }, rc=1)])

    result = _diff(a_dir, b_dir, {case_id})

    assert any("foreign_holders" in row["path"] for row in result["differences"])
    assert any("pids" in row["path"] for row in result["differences"])


def test_bridge_case_identity_mismatch_makes_failure_unverified(tmp_path: Path):
    case_id = "bridge-case-identity"
    a_dir = tmp_path / "a"
    b_dir = tmp_path / "b"
    fakes.write_run(a_dir, case_id, side="a")
    b_run = fakes.write_run(b_dir, case_id, side="b", verdict="FAIL")
    manifest = fakes.read_json(b_run / "manifest.json")
    comparison = fakes.read_json(b_run / "comparison.json")
    manifest["case_id"] = "another-case"
    comparison["case_id"] = "another-case"
    fakes.write_json(b_run / "manifest.json", manifest)
    fakes.write_json(b_run / "comparison.json", comparison)

    result = _diff(a_dir, b_dir, {case_id})

    assert result["integrity"]["b"] is False
    assert result["product_failures"] == []
    assert any(row["case"] == case_id and row["side"] == "b" for row in result["unverified_failures"])


def test_bridge_run_identity_mismatch_makes_failure_unverified(tmp_path: Path):
    case_id = "bridge-run-identity"
    a_dir = tmp_path / "a"
    b_dir = tmp_path / "b"
    fakes.write_run(a_dir, case_id, side="a")
    # 只有比較檔說 FAIL；報告另有可核對的 FAIL 時見 test_bridge_verified_report_fail_survives_unverified_comparison_fail
    b_run = fakes.write_run(b_dir, case_id, side="b", verdict="FAIL", functest_report=False)
    comparison = fakes.read_json(b_run / "comparison.json")
    comparison["run_id"] = "other-run"
    fakes.write_json(b_run / "comparison.json", comparison)

    result = _diff(a_dir, b_dir, {case_id})

    assert result["integrity"]["b"] is False
    assert any(row["case"] == case_id for row in result["unverified_failures"])
    assert result["product_failures"] == []


def test_bridge_missing_artifact_identity_does_not_create_verified_failure(tmp_path: Path):
    case_id = "bridge-missing-identity-fail"
    a_dir = tmp_path / "a"
    b_dir = tmp_path / "b"
    fakes.write_run(a_dir, case_id, side="a")
    b_run = fakes.write_run(b_dir, case_id, side="b", verdict="FAIL")
    manifest = fakes.read_json(b_run / "manifest.json")
    del manifest["artifacts"]["daemon"]["sha256"]
    fakes.write_json(b_run / "manifest.json", manifest)

    result = _diff(a_dir, b_dir, {case_id})

    assert result["integrity"]["b"] is False
    assert result["product_failures"] == []
    assert any(row["case"] == case_id for row in result["unverified_failures"])


def test_bridge_missing_required_evidence_declaration_breaks_integrity(tmp_path: Path):
    case_id = "bridge-evidence-declaration-missing"
    a_dir = tmp_path / "a"
    b_dir = tmp_path / "b"
    fakes.write_run(a_dir, case_id, side="a")
    b_run = fakes.write_run(b_dir, case_id, side="b")
    manifest = fakes.read_json(b_run / "manifest.json")
    manifest["evidence"].pop("wire")
    fakes.write_json(b_run / "manifest.json", manifest)

    result = _diff(a_dir, b_dir, {case_id})

    assert result["integrity"]["b"] is False
    assert _has_problem(result, "b", "evidence")


def test_bridge_actual_wire_and_cli_bytes_are_checked_against_declared_hashes(tmp_path: Path):
    case_id = "bridge-actual-evidence-hashes"
    a_dir = tmp_path / "a"
    b_dir = tmp_path / "b"
    fakes.write_run(a_dir, case_id, side="a")
    b_run = fakes.write_run(b_dir, case_id, side="b")
    wire = b_run / "wire.ndjson"
    cli = b_run / "cli.ndjson"
    wire.write_bytes(wire.read_bytes() + b" ")
    cli.write_bytes(cli.read_bytes() + b" ")
    result = _diff(a_dir, b_dir, {case_id})

    assert result["integrity"]["b"] is False
    assert _has_problem(result, "b", "source hash mismatch: wire.ndjson")
    assert _has_problem(result, "b", "source hash mismatch: cli.ndjson")


def test_bridge_wire_tamper_matching_manifest_must_still_match_comparison(tmp_path: Path):
    case_id = "bridge-wire-tamper-manifest-updated"
    a_dir = tmp_path / "a"
    b_dir = tmp_path / "b"
    fakes.write_run(a_dir, case_id, side="a")
    b_run = fakes.write_run(b_dir, case_id, side="b")
    wire = b_run / "wire.ndjson"
    wire.write_bytes(wire.read_bytes() + b" ")
    manifest = fakes.read_json(b_run / "manifest.json")
    manifest["evidence"]["wire"]["sha256"] = hashlib.sha256(wire.read_bytes()).hexdigest()
    fakes.write_json(b_run / "manifest.json", manifest)

    result = _diff(a_dir, b_dir, {case_id})

    assert result["integrity"]["b"] is False
    assert _has_problem(result, "b", "comparison integrity mismatch: wire_sha256")


def test_bridge_comparison_and_manifest_wire_hashes_must_match_actual_bytes(tmp_path: Path):
    case_id = "bridge-wire-hash-record-mismatch"
    a_dir = tmp_path / "a"
    b_dir = tmp_path / "b"
    fakes.write_run(a_dir, case_id, side="a")
    b_run = fakes.write_run(b_dir, case_id, side="b")
    comparison = fakes.read_json(b_run / "comparison.json")
    comparison["integrity"]["wire_sha256"] = "0" * 64
    comparison["integrity"]["wire_sha256_expected"] = "0" * 64
    fakes.write_json(b_run / "comparison.json", comparison)

    result = _diff(a_dir, b_dir, {case_id})

    assert result["integrity"]["b"] is False
    assert _has_problem(result, "b", "wire_sha256")


@pytest.mark.parametrize(
    ("malformed", "location"),
    [("verdict-list", "bridge"), ("invariant-object", "runner")],
)
def test_malformed_report_values_do_not_stop_scanning_other_failures(
    tmp_path: Path, malformed: str, location: str,
):
    malformed_case = f"malformed-{malformed}"
    trusted_case = "trusted-failure-and-safety"
    a_dir = tmp_path / "a"
    b_dir = tmp_path / "b"
    fakes.write_run(a_dir, malformed_case, side="a", runner="bridge" if location == "bridge" else "contract-blackbox")
    malformed_run = b_dir / malformed_case / ("bridge" if location == "bridge" else "contract-blackbox") / "1"
    fakes.write_run(b_dir, malformed_case, side="b", runner="bridge" if location == "bridge" else "contract-blackbox")
    if location == "bridge":
        comparison = fakes.read_json(malformed_run / "comparison.json")
        comparison["verdict"] = []
        fakes.write_json(malformed_run / "comparison.json", comparison)
    else:
        envelope = fakes.read_json(malformed_run / "runner-observation.json")
        envelope["invariants"] = [{"id": "bad-shape", "result": {"unexpected": "object"}}]
        fakes.write_json(malformed_run / "runner-observation.json", envelope)
    fakes.write_run(a_dir, trusted_case, side="a", runner="contract-blackbox")
    fakes.write_run(
        b_dir, trusted_case, side="b", runner="contract-blackbox", verdict="FAIL",
        invariants=[("zero_tx_on_reject", "FAIL")],
    )

    result = _diff(a_dir, b_dir, {malformed_case, trusted_case})

    assert result["integrity"]["b"] is False
    assert any(row["case"] == trusted_case and row["side"] == "b" for row in result["product_failures"])
    assert f"B:{trusted_case}:zero_tx_on_reject" in result["safety_violations"]


def _refresh_nonbridge_source_hash(run_dir: Path, relative: str) -> None:
    """同步 fixture envelope 中指定原始來源的位元組雜湊。"""
    envelope_path = run_dir / "runner-observation.json"
    envelope = fakes.read_json(envelope_path)
    digest = hashlib.sha256((run_dir / relative).read_bytes()).hexdigest()
    row = next(item for item in envelope["source_files"] if item["path"] == relative)
    row["sha256"] = digest
    fakes.write_json(envelope_path, envelope)


@pytest.mark.parametrize("runner", ["contract-blackbox", "windows-native"])
def test_pytest_runner_l1_fixture_matches_collector_shape(tmp_path: Path, runner: str):
    case_id = f"pytest-l1-shape-{runner}"
    a_dir, b_dir = _pair(tmp_path, case_id, runner=runner)
    report = fakes.read_json(b_dir / case_id / runner / "1" / "source/l1-results.json")

    assert report["schema_version"] == 2
    assert report["format"] == "l1-results.v1"
    assert report["runner"] == "pytest"
    assert report["finished"] is True
    if runner == "windows-native":
        assert report["provenance"]["schema"] == "pytest-l1-provenance.v1"
        assert report["provenance"]["platform"] == "windows"
        assert set(report["provenance"]) == {"schema", "platform", "git"}
    else:
        assert "provenance" not in report

    result = _diff(a_dir, b_dir, {case_id})

    assert result["integrity"] == {"a": True, "b": True}


def test_rust_l1_accepts_unmodified_cargo_collector_report_shape(tmp_path: Path):
    case_id = "cargo-l1-original-shape"
    a_dir, b_dir = _pair(tmp_path, case_id, runner="rust-l1")
    report = fakes.read_json(b_dir / case_id / "rust-l1" / "1" / "source/l1-results.json")

    assert report["runner"] == "cargo"
    assert report["finished"] is True
    assert report["provenance"]["schema"] == "cargo-l1-provenance.v1"
    assert "runner" not in report["provenance"]
    assert "complete" not in report["provenance"]

    result = _diff(a_dir, b_dir, {case_id})

    assert result["integrity"] == {"a": True, "b": True}


def test_rust_l1_uses_top_level_finished_for_completion(tmp_path: Path):
    case_id = "cargo-l1-not-finished"
    a_dir, b_dir = _pair(tmp_path, case_id, runner="rust-l1")
    b_run = b_dir / case_id / "rust-l1" / "1"
    report_path = b_run / "source/l1-results.json"
    report = fakes.read_json(report_path)
    report["finished"] = False
    fakes.write_json(report_path, report)
    _refresh_nonbridge_source_hash(b_run, "source/l1-results.json")

    result = _diff(a_dir, b_dir, {case_id})

    assert result["integrity"]["b"] is False
    assert _has_problem(result, "b", "runner incomplete: rust-l1")


def test_rust_l1_checks_top_level_runner_value(tmp_path: Path):
    case_id = "cargo-l1-runner-mismatch"
    a_dir, b_dir = _pair(tmp_path, case_id, runner="rust-l1")
    b_run = b_dir / case_id / "rust-l1" / "1"
    report_path = b_run / "source/l1-results.json"
    report = fakes.read_json(report_path)
    report["runner"] = "pytest"
    fakes.write_json(report_path, report)
    _refresh_nonbridge_source_hash(b_run, "source/l1-results.json")

    result = _diff(a_dir, b_dir, {case_id})

    assert result["integrity"]["b"] is False
    assert _has_problem(result, "b", "runner source identity mismatch: source/l1-results.json")


@pytest.mark.parametrize("identity_issue", ["missing", "invalid-json", "unlisted", "hash-mismatch", "artifact-mismatch"])
def test_unverified_release_identity_keeps_general_and_safety_failures(
    tmp_path: Path, identity_issue: str,
):
    case_id = f"unverified-release-{identity_issue}"
    a_dir = tmp_path / "a"
    b_dir = tmp_path / "b"
    fakes.write_run(a_dir, case_id, side="a", runner="contract-blackbox")
    b_run = fakes.write_run(
        b_dir, case_id, side="b", runner="contract-blackbox", verdict="FAIL",
        runner_exit_code=0, invariants=[("zero_tx_on_reject", "FAIL")],
    )
    release_path = b_run / "source/release-manifest.json"
    envelope_path = b_run / "runner-observation.json"
    if identity_issue == "missing":
        release_path.unlink()
    elif identity_issue == "invalid-json":
        release_path.write_bytes(b"{invalid json\n")
        _refresh_nonbridge_source_hash(b_run, "source/release-manifest.json")
    elif identity_issue == "unlisted":
        envelope = fakes.read_json(envelope_path)
        envelope["source_files"] = [
            row for row in envelope["source_files"] if row["path"] != "source/release-manifest.json"
        ]
        fakes.write_json(envelope_path, envelope)
    elif identity_issue == "hash-mismatch":
        release_path.write_bytes(release_path.read_bytes() + b" ")
    elif identity_issue == "artifact-mismatch":
        release = fakes.read_json(release_path)
        release["components"]["cli"]["sha256"] = "f" * 64
        fakes.write_json(release_path, release)
        _refresh_nonbridge_source_hash(b_run, "source/release-manifest.json")

    result = _diff(a_dir, b_dir, {case_id})

    assert result["integrity"]["b"] is False
    assert result["product_failures"] == []
    assert result["safety_violations"] == []
    assert next(row for row in result["artifact_identity"] if row["side"] == "b")["verified"] is False
    assert any(row["side"] == "b" and row["case"] == case_id
               and row["source_ref"].endswith("source/l1-results.json#results[0]")
               for row in result["unverified_failures"])
    assert any(row["side"] == "b" and row["case"] == case_id and "invariant" in row["reason"]
               for row in result["unverified_failures"])
    assert result["integrity_problems"]["b"]


def test_cli_pairing_mismatch_does_not_downgrade_verified_b_failures(tmp_path: Path):
    case_id = "cli-mismatch-keeps-failures"
    a_dir = tmp_path / "a"
    b_dir = tmp_path / "b"
    fakes.write_run(a_dir, case_id, side="a", runner="contract-blackbox")
    fakes.write_run(
        b_dir, case_id, side="b", runner="contract-blackbox", verdict="FAIL", runner_exit_code=0,
        invariants=[("zero_tx_on_reject", "FAIL")],
        artifact_overrides={"cli": {"sha256": "f" * 64}},
    )

    result = _diff(a_dir, b_dir, {case_id})

    assert result["integrity"]["b"] is False
    assert _has_problem(result, "b", "artifact identity mismatch: artifacts.cli.sha256")
    assert next(row for row in result["artifact_identity"] if row["side"] == "b")["verified"] is True
    assert result["cli_pairing"] == [{
        "case": case_id,
        "runner": "contract-blackbox",
        "run_index": "1",
        "matched": False,
        "source_refs": {
            "a": f"{case_id}/contract-blackbox/1/runner-observation.json",
            "b": f"{case_id}/contract-blackbox/1/runner-observation.json",
        },
    }]
    assert any(row["side"] == "b" and row["case"] == case_id for row in result["product_failures"])
    assert f"B:{case_id}:zero_tx_on_reject" in result["safety_violations"]


@pytest.mark.parametrize("side", ["a", "b"])
@pytest.mark.parametrize("l1_state", ["missing", "invalid"])
def test_nonbridge_envelope_fail_survives_missing_or_invalid_l1(
    tmp_path: Path, side: str, l1_state: str,
):
    case_id = f"envelope-fail-with-{l1_state}-l1-{side}"
    a_dir = tmp_path / "a"
    b_dir = tmp_path / "b"
    fakes.write_run(a_dir, case_id, side="a", runner="contract-blackbox")
    fakes.write_run(b_dir, case_id, side="b", runner="contract-blackbox")
    report_dir = a_dir if side == "a" else b_dir
    run_dir = report_dir / case_id / "contract-blackbox" / "1"
    envelope_path = run_dir / "runner-observation.json"
    envelope = fakes.read_json(envelope_path)
    envelope["verdict"] = "FAIL"
    envelope["reason"] = "fixture envelope failure"
    fakes.write_json(envelope_path, envelope)
    l1_path = run_dir / "source/l1-results.json"
    if l1_state == "missing":
        l1_path.unlink()
    else:
        l1_path.write_bytes(b"{invalid json\n")
        _refresh_nonbridge_source_hash(run_dir, "source/l1-results.json")

    result = _diff(a_dir, b_dir, {case_id})

    assert result["integrity"][side] is False
    assert any(row["side"] == side and row["case"] == case_id
               and row["source_ref"].endswith("runner-observation.json")
               for row in result["unverified_failures"])


def test_raw_l1_failure_survives_missing_envelope_as_unverified(tmp_path: Path):
    case_id = "raw-l1-failure-without-envelope"
    a_dir = tmp_path / "a"
    b_dir = tmp_path / "b"
    fakes.write_run(a_dir, case_id, side="a", runner="contract-blackbox")
    b_run = fakes.write_run(
        b_dir, case_id, side="b", runner="contract-blackbox", verdict="FAIL", runner_exit_code=0,
    )
    (b_run / "runner-observation.json").unlink()

    result = _diff(a_dir, b_dir, {case_id})

    assert result["integrity"]["b"] is False
    assert any(row["side"] == "b" and row["case"] == case_id
               and row["source_ref"] == f"{case_id}/contract-blackbox/1/source/l1-results.json#results[0]"
               for row in result["unverified_failures"])


def test_bridge_verdict_fail_survives_missing_manifest(tmp_path: Path):
    case_id = "bridge-fail-without-manifest"
    a_dir = tmp_path / "a"
    b_dir = tmp_path / "b"
    fakes.write_run(a_dir, case_id, side="a")
    b_run = fakes.write_run(b_dir, case_id, side="b", verdict="FAIL")
    (b_run / "manifest.json").unlink()

    result = _diff(a_dir, b_dir, {case_id})

    assert result["integrity"]["b"] is False
    assert next(row for row in result["artifact_identity"] if row["side"] == "b")["verified"] is False
    assert any(row["side"] == "b" and row["case"] == case_id
               and row["source_ref"] == f"{case_id}/bridge/1/comparison.json"
               for row in result["unverified_failures"])


@pytest.mark.parametrize("side", ["a", "b"])
@pytest.mark.parametrize("runner", ["bridge", "contract-blackbox"])
@pytest.mark.parametrize("id_problem", ["missing", "wrong-type"])
def test_malformed_invariant_id_preserves_raw_fail_by_index(
    tmp_path: Path, side: str, runner: str, id_problem: str,
):
    case_id = f"malformed-invariant-{runner}-{side}-{id_problem}"
    a_dir = tmp_path / "a"
    b_dir = tmp_path / "b"
    fakes.write_run(a_dir, case_id, side="a", runner=runner)
    fakes.write_run(b_dir, case_id, side="b", runner=runner)
    report_dir = a_dir if side == "a" else b_dir
    run_dir = report_dir / case_id / runner / "1"
    if runner == "bridge":
        path = run_dir / "comparison.json"
        document = fakes.read_json(path)
        document["invariants"][0]["verdict"] = "FAIL"
        if id_problem == "missing":
            del document["invariants"][0]["id"]
        else:
            document["invariants"][0]["id"] = ["bad", "id"]
        fakes.write_json(path, document)
        source_ref = f"{case_id}/bridge/1/comparison.json#/invariants/0"
    else:
        path = run_dir / "source/invariant-evidence.json"
        document = fakes.read_json(path)
        document["invariants"][0]["result"] = "FAIL"
        if id_problem == "missing":
            del document["invariants"][0]["id"]
        else:
            document["invariants"][0]["id"] = ["bad", "id"]
        fakes.write_json(path, document)
        _refresh_nonbridge_source_hash(run_dir, "source/invariant-evidence.json")
        source_ref = f"{case_id}/contract-blackbox/1/source/invariant-evidence.json#/invariants/0"

    result = _diff(a_dir, b_dir, {case_id})

    assert result["integrity"][side] is False
    assert not any(token.startswith(side.upper() + ":" + case_id + ":")
                   for token in result["safety_violations"])
    assert any(row["side"] == side and row["case"] == case_id and row["source_ref"] == source_ref
               and "invariant" in row["reason"] for row in result["unverified_failures"])


@pytest.mark.parametrize("side", ["a", "b"])
@pytest.mark.parametrize("id_problem", ["missing", "wrong-type"])
def test_malformed_envelope_invariant_id_preserves_fail_by_index(
    tmp_path: Path, side: str, id_problem: str,
):
    case_id = f"malformed-envelope-invariant-{side}-{id_problem}"
    a_dir = tmp_path / "a"
    b_dir = tmp_path / "b"
    fakes.write_run(a_dir, case_id, side="a", runner="contract-blackbox")
    fakes.write_run(b_dir, case_id, side="b", runner="contract-blackbox")
    report_dir = a_dir if side == "a" else b_dir
    run_dir = report_dir / case_id / "contract-blackbox" / "1"
    envelope_path = run_dir / "runner-observation.json"
    envelope = fakes.read_json(envelope_path)
    envelope["invariants"] = [{"id": "zero_tx_on_reject", "result": "FAIL"}]
    if id_problem == "missing":
        del envelope["invariants"][0]["id"]
    else:
        envelope["invariants"][0]["id"] = ["bad", "id"]
    fakes.write_json(envelope_path, envelope)

    result = _diff(a_dir, b_dir, {case_id})

    assert result["integrity"][side] is False
    assert any(row["side"] == side and row["case"] == case_id
               and row["source_ref"] == f"{case_id}/contract-blackbox/1/runner-observation.json#/invariants/0"
               and "invariant" in row["reason"] for row in result["unverified_failures"])


def test_different_logical_commands_are_reported_even_when_output_matches(tmp_path: Path):
    case_id = "argv-difference-same-output"
    a_dir = tmp_path / "a"
    b_dir = tmp_path / "b"
    response = {"ok": True, "items": []}
    fakes.write_run(a_dir, case_id, side="a", calls=[_call(["session", "list"], response)])
    fakes.write_run(b_dir, case_id, side="b", calls=[_call(["daemon", "status"], response)])

    result = _diff(a_dir, b_dir, {case_id})

    difference = next(item for item in result["differences"] if item["kind"] == "argv")
    assert difference["path"] == "op[s000-cli].call[0].argv"
    assert difference["source_refs"]["a"].startswith(f"{case_id}/bridge/1/cli.ndjson#L")
    assert difference["source_refs"]["b"].startswith(f"{case_id}/bridge/1/cli.ndjson#L")


def test_call_count_difference_has_one_entry_per_missing_call(tmp_path: Path):
    case_id = "argv-call-count-difference"
    a_dir = tmp_path / "a"
    b_dir = tmp_path / "b"
    calls_a = [_call(["session", "list"], {"ok": True}) for _ in range(3)]
    calls_b = [_call(["session", "list"], {"ok": True})]
    fakes.write_run(a_dir, case_id, side="a", calls=calls_a)
    fakes.write_run(b_dir, case_id, side="b", calls=calls_b)

    result = _diff(a_dir, b_dir, {case_id})

    count_differences = [item for item in result["differences"] if item["kind"] == "call_count"]
    assert [item["path"] for item in count_differences] == ["op[s001-cli].call_count", "op[s002-cli].call_count"]
    assert all(item["source_refs"]["a"] is not None and item["source_refs"]["b"] is None
               for item in count_differences)


def test_difference_verification_tracks_run_identity_and_observation_hash(tmp_path: Path):
    case_id = "verified-difference"
    a_dir = tmp_path / "a"
    b_dir = tmp_path / "b"
    calls_a = [_call(["daemon", "status"], {"ok": True, "state": "baseline"})]
    calls_b = [_call(["daemon", "status"], {"ok": True, "state": "candidate"})]
    fakes.write_run(a_dir, case_id, side="a", calls=calls_a)
    fakes.write_run(b_dir, case_id, side="b", calls=calls_b)

    verified = _diff(a_dir, b_dir, {case_id})

    difference = next(item for item in verified["differences"] if item["kind"] == "value")
    assert difference["verified"] is True
    assert difference["source_refs"]["a"] and difference["source_refs"]["b"]

    manifest_path = b_dir / case_id / "bridge" / "1" / "manifest.json"
    manifest = fakes.read_json(manifest_path)
    manifest["evidence"]["cli_log"]["sha256"] = "0" * 64
    fakes.write_json(manifest_path, manifest)

    unverified = _diff(a_dir, b_dir, {case_id})

    difference = next(item for item in unverified["differences"] if item["kind"] == "value")
    assert difference["verified"] is False
    assert unverified["integrity"]["b"] is False


def test_call_count_difference_verifies_only_present_observation_source(tmp_path: Path):
    case_id = "verified-call-count-difference"
    a_dir = tmp_path / "a"
    b_dir = tmp_path / "b"
    calls_a = [
        _call(["session", "list"], {"ok": True}),
        _call(["daemon", "status"], {"ok": True, "state": "extra"}),
    ]
    calls_b = [_call(["session", "list"], {"ok": True})]
    fakes.write_run(a_dir, case_id, side="a", calls=calls_a)
    fakes.write_run(b_dir, case_id, side="b", calls=calls_b)

    result = _diff(a_dir, b_dir, {case_id})

    difference = next(item for item in result["differences"] if item["kind"] == "call_count")
    assert difference["verified"] is True
    assert difference["source_refs"]["a"]
    assert difference["source_refs"]["b"] is None


def test_independent_cli_difference_stays_verified_with_unverified_invariant(tmp_path: Path):
    case_id = "independent-difference-unverified-invariant"
    a_dir = tmp_path / "a"
    b_dir = tmp_path / "b"
    calls_a = [_call(["daemon", "status"], {"ok": True, "state": "baseline"})]
    calls_b = [_call(["daemon", "status"], {"ok": True, "state": "candidate"})]
    fakes.write_run(a_dir, case_id, side="a", calls=calls_a)
    fakes.write_run(
        b_dir,
        case_id,
        side="b",
        calls=calls_b,
        invariants=[{"id": None, "result": "FAIL"}],
    )

    result = _diff(a_dir, b_dir, {case_id})

    difference = next(item for item in result["differences"] if item["kind"] == "value")
    assert difference["verified"] is True
    assert result["unverified_failures"]
    assert result["integrity"]["b"] is False


def test_bridge_comparison_verdict_difference_uses_comparison_identity(tmp_path: Path):
    case_id = "comparison-verdict-difference"
    a_dir = tmp_path / "a"
    b_dir = tmp_path / "b"
    calls = [_call(["daemon", "status"], {"ok": True, "state": "same"})]
    fakes.write_run(a_dir, case_id, side="a", calls=calls, verdict="FAIL")
    fakes.write_run(b_dir, case_id, side="b", calls=calls, verdict="PASS")

    result = _diff(a_dir, b_dir, {case_id})

    difference = next(item for item in result["differences"] if item["kind"] == "verdict")
    assert difference["verified"] is True
    assert difference["source_refs"]["a"].endswith("comparison.json")
    assert difference["source_refs"]["b"].endswith("comparison.json")


def test_comparison_identity_mismatch_unverifies_verdict_difference(tmp_path: Path):
    case_id = "comparison-verdict-identity-mismatch"
    a_dir = tmp_path / "a"
    b_dir = tmp_path / "b"
    calls = [_call(["daemon", "status"], {"ok": True, "state": "same"})]
    fakes.write_run(a_dir, case_id, side="a", calls=calls, verdict="PASS")
    b_run = fakes.write_run(b_dir, case_id, side="b", calls=calls, verdict="FAIL")
    comparison = fakes.read_json(b_run / "comparison.json")
    comparison["case_id"] = "different-case"
    fakes.write_json(b_run / "comparison.json", comparison)

    result = _diff(a_dir, b_dir, {case_id})

    difference = next(item for item in result["differences"] if item["kind"] == "verdict")
    assert difference["verified"] is False


def test_nonbridge_verdict_difference_uses_verified_l1_result_row(tmp_path: Path):
    case_id = "nonbridge-verdict-difference"
    a_dir = tmp_path / "a"
    b_dir = tmp_path / "b"
    calls = [_call(["daemon", "status"], {"ok": True, "state": "same"})]
    fakes.write_run(a_dir, case_id, side="a", runner="contract-blackbox", calls=calls)
    fakes.write_run(
        b_dir, case_id, side="b", runner="contract-blackbox", calls=calls, verdict="FAIL"
    )

    result = _diff(a_dir, b_dir, {case_id})

    difference = next(item for item in result["differences"] if item["kind"] == "verdict")
    assert difference["verified"] is True
    assert difference["source_refs"]["b"].endswith("source/l1-results.json#results[0]")


@pytest.mark.parametrize("flag", ["--endpoint", "--socket", "--bench"])
def test_logical_argv_ignores_cli_path_and_instance_endpoint(tmp_path: Path, flag: str):
    case_id = f"argv-instance-only-{flag[2:]}"
    a_dir = tmp_path / "a"
    b_dir = tmp_path / "b"
    argv_a = ["/instance/a/bin/serialwrap", flag, "/instance/a/run/serialwrapd.sock", "session", "list"]
    argv_b = ["C:\\instance\\b\\bin\\serialwrap.exe", flag, "C:\\instance\\b\\run\\serialwrapd.sock", "session", "list"]
    call_a = {"argv": argv_a, "rc": 0, "response": {"ok": True, "items": []}}
    call_b = {"argv": argv_b, "rc": 0, "response": {"ok": True, "items": []}}
    fakes.write_run(a_dir, case_id, side="a", runner="contract-blackbox", calls=[call_a])
    fakes.write_run(b_dir, case_id, side="b", runner="contract-blackbox", calls=[call_b])

    result = _diff(a_dir, b_dir, {case_id})

    assert result["differences"] == []


def test_logical_argv_removes_equals_endpoint_and_substitutes_root(tmp_path: Path):
    case_id = "argv-equals-endpoint"
    a_dir = tmp_path / "a"
    b_dir = tmp_path / "b"
    argv_a = ["/instance/a/bin/serialwrap", "--endpoint=/instance/a/run/serialwrapd.sock",
              "event", "reload", "--config", "/instance/a/config/client.yaml"]
    argv_b = ["/instance/b/bin/serialwrap", "--endpoint=/instance/b/run/serialwrapd.sock",
              "event", "reload", "--config", "/instance/b/config/client.yaml"]
    fakes.write_run(a_dir, case_id, side="a", runner="contract-blackbox",
                    calls=[{"argv": argv_a, "rc": 0,
                            "response": {"ok": True, "added": ["one", "two"], "removed": [], "changed": []}}])
    fakes.write_run(b_dir, case_id, side="b", runner="contract-blackbox",
                    calls=[{"argv": argv_b, "rc": 0,
                            "response": {"ok": True, "added": ["one", "two"], "removed": [], "changed": []}}])

    result = _diff(a_dir, b_dir, {case_id})

    assert result["differences"] == []


def test_logical_argv_substitutes_instance_root_in_other_argument_values(tmp_path: Path):
    case_id = "argv-instance-root-value"
    a_dir = tmp_path / "a"
    b_dir = tmp_path / "b"
    argv_a = ["/instance/a/bin/serialwrap", "--endpoint", "/instance/a/run/serialwrapd.sock",
              "event", "reload", "--config", "/instance/a/config/client.yaml"]
    argv_b = ["/instance/b/bin/serialwrap", "--endpoint", "/instance/b/run/serialwrapd.sock",
              "event", "reload", "--config", "/instance/b/config/client.yaml"]
    fakes.write_run(a_dir, case_id, side="a", runner="contract-blackbox",
                    calls=[{"argv": argv_a, "rc": 0,
                            "response": {"ok": True, "added": ["one", "two"], "removed": [], "changed": []}}])
    fakes.write_run(b_dir, case_id, side="b", runner="contract-blackbox",
                    calls=[{"argv": argv_b, "rc": 0,
                            "response": {"ok": True, "added": ["one", "two"], "removed": [], "changed": []}}])

    result = _diff(a_dir, b_dir, {case_id})

    assert result["differences"] == []


@pytest.mark.parametrize("preserved_flag", ["--timeout", "--cmd-id"])
def test_logical_argv_keeps_non_instance_arguments(tmp_path: Path, preserved_flag: str):
    case_id = f"argv-preserved-{preserved_flag[2:]}"
    a_dir = tmp_path / "a"
    b_dir = tmp_path / "b"
    argv_a = ["/instance/a/bin/serialwrap", "--endpoint", "/instance/a/run/serialwrapd.sock",
              "cmd", "status", preserved_flag, "value-a"]
    argv_b = ["/instance/b/bin/serialwrap", "--endpoint", "/instance/b/run/serialwrapd.sock",
              "cmd", "status", preserved_flag, "value-b"]
    fakes.write_run(a_dir, case_id, side="a", runner="contract-blackbox",
                    calls=[{"argv": argv_a, "rc": 0, "response": {"ok": True}}])
    fakes.write_run(b_dir, case_id, side="b", runner="contract-blackbox",
                    calls=[{"argv": argv_b, "rc": 0, "response": {"ok": True}}])

    result = _diff(a_dir, b_dir, {case_id})

    assert any(item["kind"] == "argv" and item["path"] == "call[0].argv"
               for item in result["differences"])


def _rewrite_bridge_argv(run_dir: Path, argv: list[str]) -> None:
    """改寫 bridge CLI 觀測並同步 manifest 的原始位元組雜湊。"""
    cli_path = run_dir / "cli.ndjson"
    row = json.loads(cli_path.read_bytes().splitlines()[0].decode("utf-8"))
    row["argv"] = argv
    cli_path.write_bytes(
        (json.dumps(row, ensure_ascii=False, sort_keys=True, separators=(",", ":")) + "\n").encode("utf-8")
    )
    manifest_path = run_dir / "manifest.json"
    manifest = fakes.read_json(manifest_path)
    manifest["evidence"]["cli_log"]["sha256"] = hashlib.sha256(cli_path.read_bytes()).hexdigest()
    fakes.write_json(manifest_path, manifest)


@pytest.mark.parametrize("side", ["a", "b"])
@pytest.mark.parametrize("runner", fakes.RUNNERS, ids=fakes.RUNNERS)
@pytest.mark.parametrize("argv_shape", ["empty", "executable-only", "instance-options-only"])
def test_empty_logical_argv_breaks_integrity(
    tmp_path: Path, side: str, runner: str, argv_shape: str,
):
    case_id = f"empty-logical-argv-{runner}-{side}-{argv_shape}"
    a_dir = tmp_path / "a"
    b_dir = tmp_path / "b"
    bad_argv = {
        "empty": [],
        "executable-only": ["serialwrap"],
        "instance-options-only": ["serialwrap", "--endpoint", "INSTANCE_ROOT/run/serialwrapd.sock"],
    }[argv_shape]
    for report_dir, report_side in ((a_dir, "a"), (b_dir, "b")):
        calls = None
        if report_side == side:
            calls = [_call(bad_argv, {"ok": True})]
        run_dir = fakes.write_run(
            report_dir,
            case_id,
            side=report_side,
            runner=runner,
            calls=calls,
        )
        if report_side == side and runner == "bridge":
            _rewrite_bridge_argv(run_dir, bad_argv)

    result = _diff(a_dir, b_dir, {case_id})

    expected = "cli_observations[0].argv"
    assert result["integrity"][side] is False
    assert _has_problem(result, side, expected)
    if runner == "bridge":
        assert _has_problem(result, side, "cli.ndjson#L1")


@pytest.mark.parametrize("side", ["a", "b"])
def test_unmapped_raw_failure_breaks_integrity_even_with_passed_mapped_result(
    tmp_path: Path, side: str,
):
    case_id = f"unmapped-failure-with-pass-{side}"
    nodeids = ["tests/test_behavior.py::test_mapped_pass", "tests/test_behavior.py::test_unmapped_failure"]
    raw_results = [
        {"nodeid": nodeids[0], "outcome": "passed", "skip_kind": None,
         "phases": {"setup": "passed", "call": "passed", "teardown": "passed"}},
        {"nodeid": nodeids[1], "outcome": "failed", "skip_kind": None,
         "phases": {"setup": "passed", "call": "failed", "teardown": "passed"}},
    ]
    a_dir = tmp_path / "a"
    b_dir = tmp_path / "b"
    for report_dir, report_side in ((a_dir, "a"), (b_dir, "b")):
        options = {}
        if report_side == side:
            options = {
                "l1_results": raw_results,
                "case_results": [{
                    "nodeid": nodeids[0],
                    "source_ref": f"{case_id}/contract-blackbox/1/source/l1-results.json#results[0]",
                }],
                "runner_exit_code": 0,
            }
        fakes.write_run(
            report_dir, case_id, side=report_side, runner="contract-blackbox", **options,
        )

    result = _diff(a_dir, b_dir, {case_id})
    failure_ref = f"{case_id}/contract-blackbox/1/source/l1-results.json#results[1]"

    assert result["integrity"][side] is False
    assert result["ok"] is False
    assert any(row["side"] == side and row["case"] == case_id and row["source_ref"] == failure_ref
               for row in result["unverified_failures"])
    assert any(failure_ref in problem for problem in result["integrity_problems"][side])


@pytest.mark.parametrize("side", ["a", "b"])
def test_envelope_fail_needs_mapped_raw_failure_evidence(tmp_path: Path, side: str):
    case_id = f"envelope-fail-unmapped-raw-failure-{side}"
    nodeid = "tests/test_behavior.py::test_unmapped_failure"
    raw_results = [{
        "nodeid": nodeid,
        "outcome": "failed",
        "skip_kind": None,
        "phases": {"setup": "passed", "call": "failed", "teardown": "passed"},
    }]
    a_dir = tmp_path / "a"
    b_dir = tmp_path / "b"
    for report_dir, report_side in ((a_dir, "a"), (b_dir, "b")):
        options = {}
        if report_side == side:
            options = {
                "verdict": "FAIL",
                "runner_exit_code": 0,
                "l1_results": raw_results,
                "case_results": [],
            }
        fakes.write_run(
            report_dir, case_id, side=report_side, runner="contract-blackbox", **options,
        )

    result = _diff(a_dir, b_dir, {case_id})
    unverified = [row for row in result["unverified_failures"] if row["side"] == side]

    assert result["integrity"][side] is False
    assert result["ok"] is False
    assert any(row["source_ref"] == f"{case_id}/contract-blackbox/1/runner-observation.json"
               for row in unverified)
    assert any(row["source_ref"] == f"{case_id}/contract-blackbox/1/source/l1-results.json#results[0]"
               for row in unverified)
    assert result["integrity_problems"][side]


@pytest.mark.parametrize(
    "left_token,right_token",
    [
        ("--endpoint=alpha", "--endpoint=beta"),
        ("--socket=alpha", "--socket=beta"),
        ("--bench=alpha", "--bench=beta"),
    ],
    ids=["endpoint", "socket", "bench"],
)
def test_logical_argv_preserves_route_looking_tokens_after_double_dash(
    tmp_path: Path, left_token: str, right_token: str,
):
    case_id = "argv-after-double-dash-" + left_token.split("=", 1)[0][2:]
    a_dir = tmp_path / "a"
    b_dir = tmp_path / "b"
    response = {"ok": True, "items": []}
    fakes.write_run(
        a_dir, case_id, side="a", runner="contract-blackbox",
        calls=[_call(["remote", "--", left_token], response)],
    )
    fakes.write_run(
        b_dir, case_id, side="b", runner="contract-blackbox",
        calls=[_call(["remote", "--", right_token], response)],
    )

    result = _diff(a_dir, b_dir, {case_id})

    assert any(item["kind"] == "argv" and item["path"] == "call[0].argv"
               for item in result["differences"])


def test_nonbridge_mixed_mapped_results_only_reports_failed_source(tmp_path: Path):
    case_id = "mixed-mapped-pass-and-fail"
    nodeids = ["tests/test_behavior.py::test_mapped_pass", "tests/test_behavior.py::test_mapped_failure"]
    refs = [f"{case_id}/contract-blackbox/1/source/l1-results.json#results[{index}]" for index in range(2)]
    a_dir = tmp_path / "a"
    b_dir = tmp_path / "b"
    fakes.write_run(a_dir, case_id, side="a", runner="contract-blackbox")
    fakes.write_run(
        b_dir, case_id, side="b", runner="contract-blackbox", verdict="FAIL", runner_exit_code=0,
        l1_results=[
            {"nodeid": nodeids[0], "outcome": "passed", "skip_kind": None,
             "phases": {"setup": "passed", "call": "passed", "teardown": "passed"}},
            {"nodeid": nodeids[1], "outcome": "failed", "skip_kind": None,
             "phases": {"setup": "passed", "call": "failed", "teardown": "passed"}},
        ],
        case_results=[{"nodeid": nodeid, "source_ref": source_ref}
                      for nodeid, source_ref in zip(nodeids, refs)],
    )

    result = _diff(a_dir, b_dir, {case_id})

    failures = [row for row in result["product_failures"] if row["case"] == case_id]
    assert [row["source_ref"] for row in failures] == [refs[1]]


def test_paired_runs_follow_numeric_run_index_order(tmp_path: Path):
    # PR 330 review：配對順序須依數值 run_index（2 在 10 之前），不得用字串字典序。
    case_id = "numeric-run-order"
    a_dir = tmp_path / "a"
    b_dir = tmp_path / "b"
    for run_index in (2, 10):
        fakes.write_run(a_dir, case_id, side="a", run_index=run_index,
                        calls=[_call(["session", "list"], {"state": "READY"})])
        fakes.write_run(b_dir, case_id, side="b", run_index=run_index,
                        calls=[_call(["session", "list"], {"state": f"ATTACHED-{run_index}"})])

    result = _diff(a_dir, b_dir, {case_id})

    order = [item["source_refs"]["b"].split("/")[2] for item in result["differences"]
             if item["case"] == case_id and "state" in item["path"]]
    assert order == ["2", "10"]


def test_bridge_run_index_zero_matches_real_functest(tmp_path: Path):
    # T5B 5B-1：真實 func-test 的 run 目錄自 0 起算（runner.py 以 run_index=iteration 建目錄），
    # T7B 必須接受 bridge run 的 "0"；非正規寫法（前導零）仍判身分不符。
    case_id = "functest-run-zero"
    a_dir = tmp_path / "a"
    b_dir = tmp_path / "b"
    for side_dir, side in ((a_dir, "a"), (b_dir, "b")):
        fakes.write_run(side_dir, case_id, side=side, run_index=0,
                        calls=[_call(["session", "list"], {"state": "READY"})])

    result = _diff(a_dir, b_dir, {case_id})

    assert result["integrity"] == {"a": True, "b": True}, result["integrity_problems"]
    assert result["differences"] == []

    bad_a = tmp_path / "bad-a"
    bad_b = tmp_path / "bad-b"
    for side_dir, side in ((bad_a, "a"), (bad_b, "b")):
        fakes.write_run(side_dir, case_id, side=side, run_index=0,
                        calls=[_call(["session", "list"], {"state": "READY"})])
        (side_dir / case_id / "bridge" / "0").rename(side_dir / case_id / "bridge" / "00")

    bad = _diff(bad_a, bad_b, {case_id})

    assert bad["integrity"] == {"a": False, "b": False}


def test_case_change_missing_from_registered_breaks_integrity(tmp_path: Path):
    # PR 330 review：case_changes 引用的變更 ID 必須存在於 registered，否則兩側完整性失敗。
    case_id = "unregistered-case-change"
    a_dir = tmp_path / "a"
    b_dir = tmp_path / "b"
    fakes.write_run(a_dir, case_id, side="a", calls=[_call(["session", "list"], {"state": "READY"})])
    fakes.write_run(b_dir, case_id, side="b", calls=[_call(["session", "list"], {"state": "READY"})])

    result = _diff(a_dir, b_dir, {case_id}, registered={"SC-15": "diff"},
                   case_changes={case_id: "BC-99"})

    assert result["integrity"] == {"a": False, "b": False}
    for side in ("a", "b"):
        assert _has_problem(result, side, f"unregistered case change: {case_id} -> BC-99")
    assert result["ok"] is False

    registered_ok = _diff(a_dir, b_dir, {case_id}, registered={"BC-99": "absolute_only"},
                          case_changes={case_id: "BC-99"})
    assert registered_ok["integrity"] == {"a": True, "b": True}
    assert registered_ok["ok"] is True


def _r3_update_observation(run_dir: Path, index: int, **updates):
    envelope_path = run_dir / "runner-observation.json"
    envelope = fakes.read_json(envelope_path)
    envelope["cli_observations"][index].update(updates)
    fakes.write_json(envelope_path, envelope)


def _r3_run_pair(tmp_path: Path, *, runner: str, calls_a, calls_b):
    case_id = f"r3-raw-{runner}"
    a_dir, b_dir = tmp_path / "a", tmp_path / "b"
    fakes.write_run(a_dir, case_id, side="a", runner=runner, calls=calls_a)
    fakes.write_run(b_dir, case_id, side="b", runner=runner, calls=calls_b)
    return case_id, a_dir, b_dir


def test_r3_nonbridge_raw_difference_survives_matching_summary(tmp_path: Path):
    case_id, a_dir, b_dir = _r3_run_pair(
        tmp_path,
        runner="contract-blackbox",
        calls_a=[_call(["daemon", "status"], {"state": "same"})],
        calls_b=[_call(["daemon", "status"], {"state": "different"})],
    )
    b_run = b_dir / case_id / "contract-blackbox" / "1"
    a_raw = json.loads((a_dir / case_id / "contract-blackbox" / "1" / "source/cli-observations.ndjson").read_bytes().splitlines()[0])
    _r3_update_observation(b_run, 0, stdout=a_raw["stdout"])

    result = _diff(a_dir, b_dir, {case_id})

    difference = next(row for row in result["differences"] if row["kind"] == "value")
    assert difference["verified"] is True
    assert difference["source_refs"]["b"].endswith("source/cli-observations.ndjson#L1")
    assert result["integrity"]["b"] is False
    assert _has_problem(result, "b", "source observation mismatch")


def test_r3_nonbridge_raw_equality_ignores_different_summary(tmp_path: Path):
    case_id, a_dir, b_dir = _r3_run_pair(
        tmp_path,
        runner="contract-blackbox",
        calls_a=[_call(["daemon", "status"], {"state": "same"})],
        calls_b=[_call(["daemon", "status"], {"state": "same"})],
    )
    b_run = b_dir / case_id / "contract-blackbox" / "1"
    _r3_update_observation(
        b_run, 0,
        stdout=json.dumps({"state": "summary-only"}, separators=(",", ":")),
    )

    result = _diff(a_dir, b_dir, {case_id})

    assert result["differences"] == []
    assert result["integrity"]["b"] is False
    assert _has_problem(result, "b", "source observation mismatch")


@pytest.mark.parametrize("field", ["argv", "rc", "stdout"])
def test_r3_nonbridge_each_summary_field_is_diagnostic_only(tmp_path: Path, field: str):
    case_id, a_dir, b_dir = _r3_run_pair(
        tmp_path,
        runner="contract-blackbox",
        calls_a=[_call(["daemon", "status"], {"state": "same"})],
        calls_b=[_call(["daemon", "status"], {"state": "same"})],
    )
    b_run = b_dir / case_id / "contract-blackbox" / "1"
    mismatch = {
        "argv": ["session", "list"],
        "rc": 17,
        "stdout": json.dumps({"state": "summary-only"}, separators=(",", ":")),
    }[field]
    _r3_update_observation(b_run, 0, **{field: mismatch})

    result = _diff(a_dir, b_dir, {case_id})

    assert result["differences"] == []
    assert result["integrity"]["b"] is False
    assert _has_problem(result, "b", f"cli_observations[0].{field}")


def test_r3_nonbridge_summary_row_index_does_not_select_comparison_data(tmp_path: Path):
    case_id, a_dir, b_dir = _r3_run_pair(
        tmp_path,
        runner="contract-blackbox",
        calls_a=[_call(["daemon", "status"], {"state": "same"}), _call(["session", "list"], {"ok": True})],
        calls_b=[_call(["daemon", "status"], {"state": "different"}), _call(["session", "list"], {"ok": True})],
    )
    b_run = b_dir / case_id / "contract-blackbox" / "1"
    envelope_path = b_run / "runner-observation.json"
    envelope = fakes.read_json(envelope_path)
    envelope["cli_observations"][0]["source_ref"] = (
        f"{case_id}/contract-blackbox/1/source/cli-observations.ndjson#L2"
    )
    fakes.write_json(envelope_path, envelope)

    result = _diff(a_dir, b_dir, {case_id})

    difference = next(row for row in result["differences"] if row["kind"] == "value")
    assert difference["verified"] is True
    assert difference["source_refs"]["b"].endswith("source/cli-observations.ndjson#L1")
    assert result["integrity"]["b"] is False
    assert _has_problem(result, "b", "source observation index mismatch")


@pytest.mark.parametrize("runner", ["bridge", "contract-blackbox"])
@pytest.mark.parametrize("damage", ["truncated", "missing", "bad-line", "hash"])
@pytest.mark.parametrize("damage_side", ["a", "b"])
def test_r3_call_count_requires_both_complete_cli_sources(
    tmp_path: Path, runner: str, damage: str, damage_side: str,
):
    case_id, a_dir, b_dir = _r3_run_pair(
        tmp_path,
        runner=runner,
        calls_a=[_call(["daemon", "status"], {"state": "same"})],
        calls_b=[
            _call(["daemon", "status"], {"state": "same"}),
            _call(["session", "list"], {"ok": True}),
        ],
    )
    damaged_report = a_dir if damage_side == "a" else b_dir
    damaged_run = damaged_report / case_id / runner / "1"
    relative = "cli.ndjson" if runner == "bridge" else "source/cli-observations.ndjson"
    cli_path = damaged_run / relative
    raw = cli_path.read_bytes()
    if damage == "truncated":
        cli_path.write_bytes(raw[:-1])
    elif damage == "missing":
        cli_path.unlink()
    elif damage == "bad-line":
        rows = raw.splitlines(keepends=True)
        cli_path.write_bytes(b"{bad-json}\n" + b"".join(rows[1:]))
    else:
        cli_path.write_bytes(raw[:-1] + b" \n")

    result = _diff(a_dir, b_dir, {case_id})

    call_count = [row for row in result["differences"] if row["kind"] == "call_count"]
    assert call_count
    assert all(row["verified"] is False for row in call_count)
    assert result["integrity"][damage_side] is False


@pytest.mark.parametrize("runner", ["bridge", "contract-blackbox"])
def test_r3_call_count_is_verified_when_both_raw_sets_are_complete(tmp_path: Path, runner: str):
    case_id, a_dir, b_dir = _r3_run_pair(
        tmp_path,
        runner=runner,
        calls_a=[_call(["daemon", "status"], {"state": "same"})],
        calls_b=[
            _call(["daemon", "status"], {"state": "same"}),
            _call(["session", "list"], {"ok": True}),
        ],
    )

    result = _diff(a_dir, b_dir, {case_id})

    call_count = next(row for row in result["differences"] if row["kind"] == "call_count")
    assert call_count["verified"] is True


@pytest.mark.parametrize("runner", ["bridge", "contract-blackbox"])
@pytest.mark.parametrize("kind", ["value", "rc", "argv", "call_count"])
def test_r3_cli_artifact_sha_mismatch_unverifies_cli_differences(
    tmp_path: Path, runner: str, kind: str,
):
    case_id = f"r3-cli-sha-mismatch-{runner}-{kind}"
    a_dir, b_dir = tmp_path / "a", tmp_path / "b"
    base = _call(["daemon", "status"], {"state": "same"})
    calls_a = [base]
    calls_b = [base]
    if kind == "value":
        calls_b = [_call(["daemon", "status"], {"state": "different"})]
    elif kind == "rc":
        calls_b = [_call(["daemon", "status"], {"state": "same"}, rc=1)]
    elif kind == "argv":
        calls_b = [_call(["session", "list"], {"state": "same"})]
    else:
        calls_b = [base, _call(["session", "list"], {"ok": True})]
    fakes.write_run(
        a_dir, case_id, side="a", runner=runner,
        calls=calls_a,
    )
    fakes.write_run(
        b_dir, case_id, side="b", runner=runner,
        calls=calls_b,
        artifact_overrides={"cli": {"sha256": "f" * 64}},
    )

    result = _diff(a_dir, b_dir, {case_id})

    difference = next(row for row in result["differences"] if row["kind"] == kind)
    assert difference["verified"] is False
    assert result["integrity"]["b"] is False


def _b11_pair_result(
    tmp_path: Path,
    *,
    a_response: dict,
    b_response: dict,
    a_argv: list[str] | None = None,
    b_argv: list[str] | None = None,
    a_rc: int = 0,
    b_rc: int = 0,
):
    case_id = "b11-foreign-holders"
    a_dir, b_dir = tmp_path / "a", tmp_path / "b"
    fakes.write_run(a_dir, case_id, side="a", calls=[_call(a_argv or ["daemon", "status"], a_response, rc=a_rc)])
    fakes.write_run(b_dir, case_id, side="b", calls=[_call(b_argv or ["daemon", "status"], b_response, rc=b_rc)])
    return _diff(a_dir, b_dir, {case_id})


def _assert_b11_foreign_holders_difference(result):
    assert any("foreign_holders" in row["path"] for row in result["differences"])
    assert result["ok"] is False


def test_b11_contract_key_matches_owner_ratified_rule():
    rules = yaml.safe_load(RULES_PATH.read_bytes())

    assert rules["b11_foreign_holders_self_snapshot"] == {
        "commands": [["daemon", "status"], ["health.status"]],
        "require_rc": 0,
        "require_ok": True,
        "key": "foreign_holders",
        "device_prefix": "/dev/",
        "value": "response_top_level_pid",
    }
    # N1b-1a 加入 `l15_case_scope` 時依設計 §6.6 前進 4 → 5；D-PR1 把它遷移到處置表並自本檔移除，
    # 依 Stage 3 機制設計 r4 DP-3／§5 前進 5 → 6；0.5.3 提案前進 6 → 7。
    # B11 契約鍵不變，雙側適用條件依擁有者 2026-12-22 核可收緊。
    assert rules["approved_revision"] == 7


@pytest.mark.parametrize("argv", [["daemon", "status"], ["health.status"]], ids=["daemon-status", "health-status"])
@pytest.mark.parametrize("empty", [True, False], ids=["empty-map", "self-pid-map"])
def test_b11_owner_ratified_status_snapshots_are_ignored(tmp_path: Path, argv: list[str], empty: bool):
    a_response = {"ok": True, "pid": 4101}
    b_response = {"ok": True, "pid": 4202}
    if empty:
        b_response["foreign_holders"] = {}
    else:
        a_response["foreign_holders"] = {"/dev/pts/7": 4101}
        b_response["foreign_holders"] = {"/dev/pts/8": 4202}

    result = _b11_pair_result(
        tmp_path,
        a_response=a_response,
        b_response=b_response,
        a_argv=argv,
        b_argv=argv,
    )

    if empty:
        # 擁有者 12-22 要求兩側都空或只列自己；缺鍵並非空快照，必須報出。
        assert [row["path"] for row in result["differences"]] == ["op[s000-cli].call[0].foreign_holders"]
        assert result["ok"] is False
    else:
        assert result["differences"] == []
        assert result["ok"] is True


@pytest.mark.parametrize("argv", [["session", "list"], ["device", "status"]], ids=["session-list", "device-status"])
def test_b11_other_commands_keep_foreign_holders_difference(tmp_path: Path, argv: list[str]):
    result = _b11_pair_result(
        tmp_path,
        a_response={"ok": True, "pid": 4101, "foreign_holders": {"/dev/pts/7": 4101}},
        b_response={"ok": True, "pid": 4202, "foreign_holders": {"/dev/pts/8": 4202}},
        a_argv=argv,
        b_argv=argv,
    )

    _assert_b11_foreign_holders_difference(result)


def test_b11_nonzero_rc_keeps_foreign_holders_difference(tmp_path: Path):
    result = _b11_pair_result(
        tmp_path,
        a_response={"ok": True, "pid": 4101, "foreign_holders": {"/dev/pts/7": 4101}},
        b_response={"ok": True, "pid": 4202, "foreign_holders": {"/dev/pts/8": 4202}},
        b_rc=1,
    )

    _assert_b11_foreign_holders_difference(result)


@pytest.mark.parametrize(
    "b_response",
    [
        {"ok": False, "pid": 4202, "foreign_holders": {"/dev/pts/8": 4202}},
        {"pid": 4202, "foreign_holders": {"/dev/pts/8": 4202}},
        {"ok": 1, "pid": 4202, "foreign_holders": {"/dev/pts/8": 4202}},
        {"ok": "true", "pid": 4202, "foreign_holders": {"/dev/pts/8": 4202}},
        {"ok": None, "pid": 4202, "foreign_holders": {"/dev/pts/8": 4202}},
    ],
    ids=["false", "missing", "integer", "string", "null"],
)
def test_b11_ok_must_be_exactly_true_to_ignore_foreign_holders(tmp_path: Path, b_response: dict):
    result = _b11_pair_result(
        tmp_path,
        a_response={"ok": True, "pid": 4101, "foreign_holders": {"/dev/pts/7": 4101}},
        b_response=b_response,
    )

    _assert_b11_foreign_holders_difference(result)


@pytest.mark.parametrize(
    "holder_key",
    ["relative/tty0", "holder_unknown", "device"],
    ids=["relative-path", "holder-unknown-key", "device-key"],
)
def test_b11_only_dev_prefixed_holder_keys_are_ignored(tmp_path: Path, holder_key: str):
    result = _b11_pair_result(
        tmp_path,
        a_response={"ok": True, "pid": 4101, "foreign_holders": {}},
        b_response={"ok": True, "pid": 4202, "foreign_holders": {holder_key: 4202}},
    )

    _assert_b11_foreign_holders_difference(result)


@pytest.mark.parametrize(
    "holder_pid",
    [4199, "4202", True, None],
    ids=["different-from-response-pid", "string", "bool", "null"],
)
def test_b11_holder_value_must_be_response_top_level_integer_pid(tmp_path: Path, holder_pid):
    result = _b11_pair_result(
        tmp_path,
        a_response={"ok": True, "pid": 4101, "foreign_holders": {"/dev/pts/7": 4101}},
        b_response={"ok": True, "pid": 4202, "foreign_holders": {"/dev/pts/8": holder_pid}},
    )

    _assert_b11_foreign_holders_difference(result)


@pytest.mark.parametrize("response_pid", ["4202", True, None], ids=["string", "bool", "null"])
def test_b11_response_pid_must_be_integer_for_nonempty_snapshot(tmp_path: Path, response_pid):
    result = _b11_pair_result(
        tmp_path,
        a_response={"ok": True, "pid": 4101, "foreign_holders": {"/dev/pts/7": 4101}},
        b_response={"ok": True, "pid": response_pid, "foreign_holders": {"/dev/pts/8": 4202}},
    )

    _assert_b11_foreign_holders_difference(result)


def test_b11_missing_response_pid_keeps_nonempty_snapshot_difference(tmp_path: Path):
    result = _b11_pair_result(
        tmp_path,
        a_response={"ok": True, "pid": 4101, "foreign_holders": {"/dev/pts/7": 4101}},
        b_response={"ok": True, "foreign_holders": {"/dev/pts/8": 4202}},
    )

    _assert_b11_foreign_holders_difference(result)


def test_b11_nested_same_name_field_remains_strict(tmp_path: Path):
    result = _b11_pair_result(
        tmp_path,
        a_response={
            "ok": True, "pid": 4101, "foreign_holders": {"/dev/pts/7": 4101},
            "metadata": {"foreign_holders": {"origin": "A"}},
        },
        b_response={
            "ok": True, "pid": 4202, "foreign_holders": {"/dev/pts/8": 4202},
            "metadata": {"foreign_holders": {"origin": "B"}},
        },
    )

    assert any("metadata.foreign_holders" in row["path"] for row in result["differences"])
    assert result["ok"] is False


def test_b11_error_response_keeps_foreign_holders_difference(tmp_path: Path):
    result = _b11_pair_result(
        tmp_path,
        a_response={"ok": False, "pid": 4101, "foreign_holders": {}},
        b_response={"ok": False, "pid": 4202, "foreign_holders": {"fixture-device": 4202}},
        a_rc=1,
        b_rc=1,
    )

    _assert_b11_foreign_holders_difference(result)


@pytest.mark.parametrize("invalidity", ["missing", "commands", "require-rc", "extra-field"])
def test_b11_load_rules_and_diff_reject_missing_or_invalid_rule(tmp_path: Path, invalidity: str):
    from tools.stage3.ab_diff import load_rules
    from tools.stage3.reason_codes import HarnessError

    rules = yaml.safe_load(RULES_PATH.read_bytes())
    b11 = rules.get("b11_foreign_holders_self_snapshot")
    if invalidity == "missing":
        rules.pop("b11_foreign_holders_self_snapshot", None)
    elif invalidity == "commands":
        b11["commands"] = "daemon status"
    elif invalidity == "require-rc":
        b11["require_rc"] = True
    else:
        b11["unrecognized"] = "extra"
    rules_path = tmp_path / "ab_normalization.yaml"
    rules_path.write_text(yaml.safe_dump(rules, sort_keys=False), encoding="utf-8")

    with pytest.raises(HarnessError) as loaded:
        load_rules(rules_path)
    assert loaded.value.code == "HARNESS_COMPARATOR_ERROR"

    with pytest.raises(HarnessError) as diffed:
        diff_l15(
            tmp_path / "a", tmp_path / "b", registered={}, case_changes={},
            required_case_ids=set(), rules_path=rules_path,
        )
    assert diffed.value.code == "HARNESS_COMPARATOR_ERROR"


# ---------------------------------------------------------------- Task 6：單側失敗收集（2026-12-02 編排者裁決「T6（ab_runner）設計對照」第 3、4 項）


def _collect(report_dir: Path, **kwargs):
    """以 module 屬性呼叫，避免新增公開名稱前讓整個 T7B 測試檔 import 失敗。"""
    from tools.stage3 import ab_diff

    return ab_diff.collect_side_findings(report_dir, **kwargs)


def _side_failure_fixture(tmp_path: Path) -> tuple[Path, Path, set[str], str, str]:
    """A 全 PASS；B 一案產品 FAIL、另一案 invariant FAIL。"""
    product_case = "side-product-fail"
    safety_case = "side-safety-fail"
    a_dir = tmp_path / "a"
    b_dir = tmp_path / "b"
    for case_id in (product_case, safety_case):
        fakes.write_run(a_dir, case_id, side="a")
    fakes.write_run(b_dir, product_case, side="b", verdict="FAIL", reason="B product failure")
    fakes.write_run(b_dir, safety_case, side="b", verdict="FAIL", reason="B safety failure",
                    invariants=[("zero_tx_on_reject", "FAIL")])
    return a_dir, b_dir, {product_case, safety_case}, product_case, safety_case


def test_collect_side_findings_matches_diff_l15_for_candidate_side(tmp_path: Path):
    from tools.stage3.ab_diff import safety_tokens

    a_dir, b_dir, required, product_case, safety_case = _side_failure_fixture(tmp_path)
    diff = _diff(a_dir, b_dir, required)

    found = _collect(b_dir, side="b", required_case_ids=required)

    assert set(found) == {"failures", "unverified_failures", "safety_violations"}
    assert found["failures"] == diff["product_failures"]
    assert {row["case"] for row in found["failures"]} == {product_case, safety_case}
    assert all(row["side"] == "b" for row in found["failures"])
    assert found["safety_violations"] == [token for token in diff["safety_violations"] if token.startswith("B:")]
    assert found["safety_violations"] == safety_tokens(b_dir, "B")
    assert found["unverified_failures"] == [row for row in diff["unverified_failures"] if row["side"] == "b"]
    for row in found["failures"]:
        assert _source_ref_exists(b_dir, row["source_ref"])


def test_collect_side_findings_needs_no_other_side(tmp_path: Path):
    """abort 後、或複驗第二輪 B 先跑時，同輪沒有 A 報告也要能保全 B 的 FAIL（R-02）。"""
    import shutil

    a_dir, b_dir, required, product_case, _safety_case = _side_failure_fixture(tmp_path)
    shutil.rmtree(a_dir)
    found = _collect(b_dir, side="b", required_case_ids=required)
    assert product_case in {row["case"] for row in found["failures"]}


def test_collect_side_findings_baseline_side_matches_diff(tmp_path: Path):
    case_id = "baseline-fail"
    a_dir = tmp_path / "a"
    b_dir = tmp_path / "b"
    fakes.write_run(a_dir, case_id, side="a", verdict="FAIL", reason="A baseline failure")
    fakes.write_run(b_dir, case_id, side="b")
    diff = _diff(a_dir, b_dir, {case_id})

    found = _collect(a_dir, side="a", required_case_ids={case_id})

    assert found["failures"] == diff["baseline_failures"]
    assert found["failures"] and all(row["side"] == "a" for row in found["failures"])


def test_collect_side_findings_unrequired_failure_stays_unverified(tmp_path: Path):
    a_dir, b_dir, required, product_case, _safety_case = _side_failure_fixture(tmp_path)
    narrowed = required - {product_case}
    diff = _diff(a_dir, b_dir, narrowed)

    found = _collect(b_dir, side="b", required_case_ids=narrowed)

    assert product_case not in {row["case"] for row in found["failures"]}
    assert product_case in {row["case"] for row in found["unverified_failures"]}
    assert found["unverified_failures"] == [row for row in diff["unverified_failures"] if row["side"] == "b"]


def test_collect_side_findings_stamps_round_and_report_ref(tmp_path: Path):
    """第 4 項：T6 記錄在 T7 欄位外加 round 與 report_ref（相對 out_dir）；side 維持小寫。"""
    _a_dir, b_dir, required, _product_case, _safety_case = _side_failure_fixture(tmp_path)

    plain = _collect(b_dir, side="b", required_case_ids=required)
    stamped = _collect(b_dir, side="b", required_case_ids=required, round=2, report_ref="r2-B/report")

    assert plain["failures"]
    assert all("round" not in row and "report_ref" not in row for row in plain["failures"])
    assert [
        {key: value for key, value in row.items() if key not in {"round", "report_ref"}}
        for row in stamped["failures"]
    ] == plain["failures"]
    assert all(row["round"] == 2 and row["report_ref"] == "r2-B/report" for row in stamped["failures"])
    assert all(row["side"] == "b" for row in stamped["failures"])
    assert stamped["safety_violations"] == plain["safety_violations"]


@pytest.mark.parametrize(
    "kwargs",
    [
        {"side": "B", "required_case_ids": {"x"}},
        {"side": "c", "required_case_ids": {"x"}},
        {"side": "b", "required_case_ids": set()},
        {"side": "b", "required_case_ids": ["x"]},
        {"side": "b", "required_case_ids": {"x"}, "round": 1},
        {"side": "b", "required_case_ids": {"x"}, "report_ref": "r1-B/report"},
        {"side": "b", "required_case_ids": {"x"}, "round": 0, "report_ref": "r1-B/report"},
        {"side": "b", "required_case_ids": {"x"}, "round": 1, "report_ref": "/abs/report"},
    ],
)
def test_collect_side_findings_rejects_invalid_arguments(tmp_path: Path, kwargs):
    from tools.stage3.reason_codes import HarnessError

    (tmp_path / "b").mkdir()
    with pytest.raises(HarnessError) as excinfo:
        _collect(tmp_path / "b", **kwargs)
    assert excinfo.value.code == "HARNESS_COMPARATOR_ERROR"


# ---------------------------------------------------------------------------
# Stage 3 N1a：非 bridge runner 的實例根（design-newwork §2.2 規則 N1a-1～N1a-11、§2.3 情況表）
#
# 產生端把 harness 自建的暫存根宣告在 ``source/instance-roots.json``；比較端讀進來，把 argv 與回應字串值
# 中的宣告根替換成 ``<ROOT:label>``。本段所有測試只用 ``diff_l15``、``normalize_response``（新增的
# ``roots`` keyword）與 ``ab_verdict.combine``，不碰 ``_instance_roots`` 等內部名稱。
#
# 判別條件（避免「現況不寫實作也會綠」）：現行比較器對 source_files 已逐檔核對雜湊與存在，所以
# 「roots 檔缺少」必須用「不寫也不列入 source_files」模擬（``instance_roots=None``），不能用
# ``missing=``；其餘回溯相容的列（空 roots、bridge 不變、雜湊核對）都先放一個需要新功能才會成立的
# 正向前提，再斷言本列的期望。
# ---------------------------------------------------------------------------

_N1A_ROOTS_REL = "source/instance-roots.json"
_N1A_INFRA = ("INFRA_ERROR", "HARNESS_COMPARATOR_ERROR")


def _n1a_pair(base: Path, case_id: str, *, a_roots, b_roots, a_calls, b_calls, runner: str = "contract-blackbox"):
    a_dir = base / "a"
    b_dir = base / "b"
    fakes.write_run(a_dir, case_id, side="a", runner=runner, calls=a_calls, instance_roots=a_roots)
    fakes.write_run(b_dir, case_id, side="b", runner=runner, calls=b_calls, instance_roots=b_roots)
    return a_dir, b_dir


def _n1a_verdict(result) -> tuple[str, str | None]:
    from tools.stage3 import ab_verdict

    verdict, reason, _notes = ab_verdict.combine(
        "l1.5", a_status="PASS", b_status="PASS", diff=result, registered={},
    )
    return verdict, reason


def _n1a_rules() -> dict:
    return yaml.safe_load(RULES_PATH.read_bytes())


def _n1a_plain_call() -> dict:
    """不含任何根路徑的呼叫：判定只靠完整性訊號，不與差異優先序（FAIL > INFRA）混在一起。"""
    return _call(["serialwrap", "session", "list"], {"ok": True, "items": []})


def test_n1a_declared_roots_substituted_in_argv_and_values(tmp_path: Path):
    def call(root: str) -> dict:
        return _call(
            ["serialwrap", "event", "reload", f"--config={root}/cfg/client.yaml", "--out", f"{root}/out", root],
            {
                "ok": True,
                "state_path": f"{root}/state.json",
                "root": root,
                "nested": {"items": [f"{root}/a", {"deep": f"{root}/b/c"}], "note": f"log under {root}/log"},
                "count": 1,
            },
        )

    # N1a-1：contract-blackbox 與 windows-native 兩種 runner 都適用（不拆成參數化列，維持情況表的 nodeid 數）。
    for runner in ("contract-blackbox", "windows-native"):
        case_id = f"n1a-declared-{runner}"
        a_dir, b_dir = _n1a_pair(
            tmp_path / runner, case_id,
            a_roots=[("basetemp", "/tmp/x-a")], b_roots=[("basetemp", "/tmp/x-b")],
            a_calls=[call("/tmp/x-a")], b_calls=[call("/tmp/x-b")], runner=runner,
        )

        result = _diff(a_dir, b_dir, {case_id})

        assert result["differences"] == [], runner
        assert result["integrity"] == {"a": True, "b": True}, (runner, result["integrity_problems"])
        assert result["ok"] is True, runner
        assert _n1a_verdict(result) == ("PASS", None), runner


def test_n1a_missing_roots_file_breaks_integrity(tmp_path: Path):
    # N1a-1：contract-blackbox 與 windows-native 每個 run 都必須有 roots 檔。
    # 「產生端根本沒產生」＝不寫檔，也不列入 source_files（用 ``missing=`` 會讓檔仍列在 source_files，
    # 現行的逐檔核對已經會報缺檔，測試就與新功能無關）。
    for runner in ("contract-blackbox", "windows-native"):
        case_id = f"n1a-missing-{runner}"
        base = tmp_path / runner
        a_dir = base / "a"
        b_dir = base / "b"
        fakes.write_run(a_dir, case_id, side="a", runner=runner, calls=[_n1a_plain_call()])
        fakes.write_run(b_dir, case_id, side="b", runner=runner, calls=[_n1a_plain_call()], instance_roots=None)
        run_dir = b_dir / case_id / runner / "1"
        assert not (run_dir / _N1A_ROOTS_REL).exists()
        assert _N1A_ROOTS_REL not in {row["path"] for row in fakes.read_json(run_dir / "runner-observation.json")["source_files"]}

        result = _diff(a_dir, b_dir, {case_id})

        assert result["integrity"]["a"] is True, (runner, result["integrity_problems"])
        assert result["integrity"]["b"] is False, runner
        assert _has_problem(result, "b", f"missing source file: {_N1A_ROOTS_REL}"), (runner, result["integrity_problems"])
        assert result["ok"] is False
        assert _n1a_verdict(result) == _N1A_INFRA, runner

    # rust-l1 不受此規則約束：沒有 roots 檔仍然完整。
    case_id = "n1a-rust-l1-without-roots"
    a_dir, b_dir = _pair(tmp_path / "rust", case_id, runner="rust-l1")
    result = _diff(a_dir, b_dir, {case_id})
    assert result["integrity"] == {"a": True, "b": True}, result["integrity_problems"]
    assert not _has_problem(result, "a", "instance-roots") and not _has_problem(result, "b", "instance-roots")


def test_n1a_empty_roots_keep_derived_root(tmp_path: Path):
    rules = _n1a_rules()
    assert rules.get("instance_root_placeholder") == "<ROOT>"
    response = {"state_path": "/instance/a/state.json", "tmp": "/tmp/x-a/t"}
    expected = {"state_path": "<ROOT>/state.json", "tmp": "/tmp/x-a/t"}
    # 單元層：roots 為空時只替換推導根，占位符維持 <ROOT>；沒有宣告的暫存路徑照原樣保留（N1a-11）。
    assert normalize_response(response, rules=rules, instance_root="/instance/a", roots=()) == expected
    assert normalize_response(response, rules=rules, instance_root="/instance/a") == expected

    def call(inst: str, tmp_root: str) -> dict:
        return _call(
            ["serialwrap", f"--endpoint={inst}/run/serialwrapd.sock", "session", "list"],
            {"ok": True, "state_path": f"{inst}/state.json", "tmp": f"{tmp_root}/t"},
        )

    # S1：roots: []。沒有問題，推導根照舊替換；未宣告的暫存路徑（/tmp/x-a ≠ /tmp/x-b）留作差異，比較器不猜。
    case_id = "n1a-empty-roots"
    a_dir, b_dir = _n1a_pair(
        tmp_path / "empty", case_id, a_roots=[], b_roots=[],
        a_calls=[call("/instance/a", "/tmp/x-a")], b_calls=[call("/instance/b", "/tmp/x-b")],
    )
    result = _diff(a_dir, b_dir, {case_id})
    assert result["integrity"] == {"a": True, "b": True}, result["integrity_problems"]
    assert [item["path"] for item in result["differences"]] == ["call[0].tmp"]

    # S2：同樣的輸入，兩側各宣告 basetemp。推導根（<ROOT>）與宣告根（<ROOT:basetemp>）並存，差異歸零。
    case_id = "n1a-empty-roots-contrast"
    a_dir, b_dir = _n1a_pair(
        tmp_path / "declared", case_id, a_roots=[("basetemp", "/tmp/x-a")], b_roots=[("basetemp", "/tmp/x-b")],
        a_calls=[call("/instance/a", "/tmp/x-a")], b_calls=[call("/instance/b", "/tmp/x-b")],
    )
    result = _diff(a_dir, b_dir, {case_id})
    assert result["integrity"] == {"a": True, "b": True}, result["integrity_problems"]
    assert result["differences"] == []


_N1A_INVALID_ROOTS = [
    pytest.param("/", id="slash"),
    pytest.param("/tmp", id="tmp"),
    pytest.param("/var/tmp", id="var-tmp"),
    pytest.param("/dev/shm", id="dev-shm"),
    pytest.param("/home", id="home"),
    pytest.param("relative/root", id="relative"),
    pytest.param("/tmp/x-a/../x-b", id="dotdot"),
    pytest.param("/tmp/x-a/", id="trailing-slash"),
    pytest.param("<report-dir-ancestor>", id="report-dir-ancestor"),
]


@pytest.mark.parametrize("bad_path", _N1A_INVALID_ROOTS)
def test_n1a_root_invalid_rejected(tmp_path: Path, bad_path: str):
    case_id = "n1a-root-invalid"
    a_dir = tmp_path / "a"
    # 「該側 report dir 的祖先」：取 A 側報告目錄的上一層（同時也是 run 目錄的祖先），本身是合法形狀的絕對路徑。
    path = str(a_dir.parent) if bad_path == "<report-dir-ancestor>" else bad_path
    a_dir, b_dir = _n1a_pair(
        tmp_path, case_id, a_roots=[("basetemp", path)], b_roots=[("basetemp", "/tmp/x-b")],
        a_calls=[_n1a_plain_call()], b_calls=[_n1a_plain_call()],
    )

    result = _diff(a_dir, b_dir, {case_id})

    assert _has_problem(result, "a", "instance root invalid: basetemp"), (path, result["integrity_problems"])
    assert result["integrity"]["a"] is False
    # 只有宣告了不合法根的那一側記問題；B 側的根合法、label 集合相同。
    assert result["integrity"]["b"] is True, result["integrity_problems"]
    assert not _has_problem(result, "b", "instance root")
    assert result["ok"] is False
    assert _n1a_verdict(result) == _N1A_INFRA


def test_n1a_label_sets_differ_is_integrity(tmp_path: Path):
    case_id = "n1a-label-sets-differ"
    a_dir, b_dir = _n1a_pair(
        tmp_path, case_id,
        a_roots=[("basetemp", "/tmp/x-a"), ("iso-0", "/tmp/x-a-iso")], b_roots=[("basetemp", "/tmp/x-b")],
        a_calls=[_n1a_plain_call()], b_calls=[_n1a_plain_call()],
    )

    result = _diff(a_dir, b_dir, {case_id})

    # 兩側都記，因為證據不可比不屬於任何一側（N1a-5）；判 INFRA，不判產品 FAIL。
    for side in ("a", "b"):
        assert _has_problem(result, side, f"instance root labels differ: {case_id}"), (side, result["integrity_problems"])
        assert result["integrity"][side] is False
        assert not _has_problem(result, side, "instance root invalid")
    assert result["ok"] is False
    assert result["product_failures"] == []
    assert _n1a_verdict(result) == _N1A_INFRA


def test_n1a_longest_first_and_segment_boundary(tmp_path: Path):
    rules = _n1a_rules()
    roots = [("r", "/tmp/r"), ("sub", "/tmp/r/sub")]
    response = {
        "nested": "/tmp/r/sub/x",      # 較長的根先換：<ROOT:sub>/x，而不是 <ROOT:r>/sub/x
        "exact": "/tmp/r/sub",         # 字串結尾也是路徑段邊界
        "outer": "/tmp/r/other",
        "boundary": "/tmp/rx/y",       # 根之後不是 / 或字串結尾：不是路徑段邊界，不替換
    }
    expected = {
        "nested": "<ROOT:sub>/x", "exact": "<ROOT:sub>", "outer": "<ROOT:r>/other", "boundary": "/tmp/rx/y",
    }
    # 單元層：結果與宣告順序無關（依根的長度由長到短）。
    assert normalize_response(response, rules=rules, instance_root="", roots=roots) == expected
    assert normalize_response(response, rules=rules, instance_root="", roots=list(reversed(roots))) == expected

    # 差異層：B 側直接帶占位符字面值當作預期的正規化形狀。A 的 nested 必須換成 <ROOT:sub>/x 才會與 B 相等；
    # boundary 不得被替換，所以 A 的 /tmp/rx/y 與 B 的字面值 <ROOT:r>x/y 必須保留為差異（A、B 不同時保留）。
    case_id = "n1a-longest-first"
    a_dir, b_dir = _n1a_pair(
        tmp_path, case_id, a_roots=roots, b_roots=roots,
        a_calls=[_call(["serialwrap", "event", "reload", "--out", "/tmp/r/sub/x"],
                       {"ok": True, "nested": "/tmp/r/sub/x", "boundary": "/tmp/rx/y"})],
        b_calls=[_call(["serialwrap", "event", "reload", "--out", "<ROOT:sub>/x"],
                       {"ok": True, "nested": "<ROOT:sub>/x", "boundary": "<ROOT:r>x/y"})],
    )
    result = _diff(a_dir, b_dir, {case_id})
    assert result["integrity"] == {"a": True, "b": True}, result["integrity_problems"]
    assert [item["path"] for item in result["differences"]] == ["call[0].boundary"]


def test_n1a_duplicate_label_or_path_rejected(tmp_path: Path):
    scenarios = {
        # 同一 path 給兩個 label
        "same-path": (
            [("one", "/tmp/dup-a"), ("two", "/tmp/dup-a")],
            [("one", "/tmp/dup-b1"), ("two", "/tmp/dup-b2")],
            {"one", "two"},
        ),
        # 同一 label 給兩個 path
        "same-label": (
            [("one", "/tmp/dup-a1"), ("one", "/tmp/dup-a2")],
            [("one", "/tmp/dup-b1")],
            {"one"},
        ),
        # 同一 Windows path 只差磁碟機字母大小寫：替換不分大小寫（N1a-12 第 4 點補充），重複判斷也必須一致
        "same-windows-path-drive-case": (
            [("one", r"C:\Temp\dup\a"), ("two", r"c:\Temp\dup\a")],
            [("one", r"C:\Temp\dup\b1"), ("two", r"C:\Temp\dup\b2")],
            {"one", "two"},
        ),
        # 同一 Windows path 只差分隔符
        "same-windows-path-separator": (
            [("one", r"C:\Temp\dup\a"), ("two", "C:/Temp/dup/a")],
            [("one", r"C:\Temp\dup\b1"), ("two", r"C:\Temp\dup\b2")],
            {"one", "two"},
        ),
    }
    for name, (a_roots, b_roots, labels) in scenarios.items():
        case_id = f"n1a-duplicate-{name}"
        a_dir, b_dir = _n1a_pair(
            tmp_path / name, case_id, a_roots=a_roots, b_roots=b_roots,
            a_calls=[_n1a_plain_call()], b_calls=[_n1a_plain_call()],
        )

        result = _diff(a_dir, b_dir, {case_id})

        invalid = [problem for problem in result["integrity_problems"]["a"]
                   if str(problem).startswith("instance root invalid: ")]
        assert invalid, (name, result["integrity_problems"])
        assert all(str(problem).split(": ", 1)[1] in labels for problem in invalid), (name, invalid)
        assert result["integrity"]["a"] is False, name
        assert result["integrity"]["b"] is True, (name, result["integrity_problems"])
        assert _n1a_verdict(result) == _N1A_INFRA, name


def test_n1a_declared_wins_over_derived(tmp_path: Path):
    rules = _n1a_rules()
    root = "/instance/a"
    response = {"p": f"{root}/state.json"}
    # 單元層：宣告根與推導根是同一路徑時以宣告根的 label 為準；沒有宣告時仍是舊的 <ROOT>。
    assert normalize_response(response, rules=rules, instance_root=root, roots=[("inst", root)]) == {
        "p": "<ROOT:inst>/state.json",
    }
    assert normalize_response(response, rules=rules, instance_root=root) == {"p": "<ROOT>/state.json"}
    # Windows：推導根與宣告根只差磁碟機字母大小寫時仍是同一路徑，兩種寫法都以宣告根的 label 為準。
    win_derived, win_declared = "c:/Temp/inst", r"C:\Temp\inst"
    assert normalize_response(
        {"p": f"{win_derived}/state.json", "q": f"{win_declared}\\state.json"},
        rules=rules, instance_root=win_derived, roots=[("inst", win_declared)],
    ) == {"p": "<ROOT:inst>/state.json", "q": "<ROOT:inst>\\state.json"}

    def call(inst: str, placeholder: str, legacy: str) -> dict:
        return _call(
            ["serialwrap", f"--endpoint={inst}/run/serialwrapd.sock", "event", "reload", f"--cfg={inst}/c.yaml"],
            {"ok": True, "state": f"{inst}/state.json", "placeholder": placeholder, "legacy": legacy},
        )

    # 差異層：B 側的字面值當作預期形狀。A 的 /instance/a/p 必須變成 <ROOT:inst>/p 才與 B 的字面值相等（兩側都用
    # 宣告 label）；A 的 /instance/a/q 不得變成舊的 <ROOT>/q，所以與 B 的字面值 <ROOT>/q 必須保留為差異（不混用）。
    case_id = "n1a-declared-wins"
    a_dir, b_dir = _n1a_pair(
        tmp_path, case_id, a_roots=[("inst", "/instance/a")], b_roots=[("inst", "/instance/b")],
        a_calls=[call("/instance/a", "/instance/a/p", "/instance/a/q")],
        b_calls=[call("/instance/b", "<ROOT:inst>/p", "<ROOT>/q")],
    )
    result = _diff(a_dir, b_dir, {case_id})
    assert result["integrity"] == {"a": True, "b": True}, result["integrity_problems"]
    assert [item["path"] for item in result["differences"]] == ["call[0].legacy"]

    # 兩側都是真實路徑時沒有差異：兩側一致使用 <ROOT:inst>。
    case_id = "n1a-declared-wins-symmetric"
    a_dir, b_dir = _n1a_pair(
        tmp_path / "symmetric", case_id, a_roots=[("inst", "/instance/a")], b_roots=[("inst", "/instance/b")],
        a_calls=[call("/instance/a", "/instance/a/p", "/instance/a/q")],
        b_calls=[call("/instance/b", "/instance/b/p", "/instance/b/q")],
    )
    result = _diff(a_dir, b_dir, {case_id})
    assert result["differences"] == []
    assert result["integrity"] == {"a": True, "b": True}, result["integrity_problems"]


def test_n1a_bridge_runner_unchanged(tmp_path: Path):
    bridge_case = "n1a-bridge-case"
    blackbox_case = "n1a-blackbox-case"
    a_dir = tmp_path / "a"
    b_dir = tmp_path / "b"
    # bridge：沒有 roots 檔，推導根與 <ROOT> 占位符照舊（fixture 的 bridge argv 帶 A_INSTANCE_ROOT／B_INSTANCE_ROOT）。
    for side, out in (("a", a_dir), ("b", b_dir)):
        fakes.write_run(out, bridge_case, side=side, runner="bridge", calls=[_call(
            ["session", "list"], {"ok": True, "state_path": f"{side.upper()}_INSTANCE_ROOT/state.json"})])
    # 同一組報告放一個需要新功能才會成立的前提：contract-blackbox 案帶宣告根、兩側暫存路徑不同。
    for side, out, root in (("a", a_dir, "/tmp/x-a"), ("b", b_dir, "/tmp/x-b")):
        fakes.write_run(out, blackbox_case, side=side, runner="contract-blackbox",
                        calls=[_call(["serialwrap", "session", "list"], {"ok": True, "tmp": f"{root}/t"})],
                        instance_roots=[("basetemp", root)])
    assert not (a_dir / bridge_case / "bridge" / "1" / _N1A_ROOTS_REL).exists()
    assert not (b_dir / bridge_case / "bridge" / "1" / _N1A_ROOTS_REL).exists()

    result = _diff(a_dir, b_dir, {bridge_case, blackbox_case})

    assert result["differences"] == []
    assert result["integrity"] == {"a": True, "b": True}, result["integrity_problems"]
    assert result["integrity_problems"] == {"a": [], "b": []}
    assert result["ok"] is True
    assert _n1a_verdict(result) == ("PASS", None)


def test_n1a_roots_file_hash_verified(tmp_path: Path):
    case_id = "n1a-roots-hash"

    def call(root: str) -> dict:
        return _call(["serialwrap", "session", "list"], {"ok": True, "tmp": f"{root}/t"})

    a_dir, b_dir = _n1a_pair(
        tmp_path, case_id, a_roots=[("basetemp", "/tmp/x-a")], b_roots=[("basetemp", "/tmp/x-b")],
        a_calls=[call("/tmp/x-a")], b_calls=[call("/tmp/x-b")],
    )
    # 正向前提：未竄改時宣告根生效，兩側完整且沒有差異。
    baseline = _diff(a_dir, b_dir, {case_id})
    assert baseline["integrity"] == {"a": True, "b": True}, baseline["integrity_problems"]
    assert baseline["differences"] == []

    roots_file = fakes.source_path(a_dir, case_id, "contract-blackbox", 1, _N1A_ROOTS_REL)
    roots_file.write_bytes(fakes.instance_roots_bytes([("basetemp", "/tmp/evil")]))

    result = _diff(a_dir, b_dir, {case_id})

    assert result["integrity"]["a"] is False
    assert _has_problem(result, "a", f"source hash mismatch: {_N1A_ROOTS_REL}"), result["integrity_problems"]
    assert result["integrity"]["b"] is True, result["integrity_problems"]
    assert result["ok"] is False


def test_n1a_keys_not_substituted(tmp_path: Path):
    rules = _n1a_rules()
    roots = [("basetemp", "/tmp/x-a")]
    # 單元層：物件的鍵不替換（含巢狀），值替換。
    assert normalize_response(
        {"/tmp/x-a/key": "/tmp/x-a/val", "plain": {"/tmp/x-a/inner": ["/tmp/x-a/v2"]}},
        rules=rules, instance_root="", roots=roots,
    ) == {"/tmp/x-a/key": "<ROOT:basetemp>/val", "plain": {"/tmp/x-a/inner": ["<ROOT:basetemp>/v2"]}}

    # 差異層：B 的根是 /tmp/x-b，所以 B 回應中的 /tmp/x-a/key 原樣保留。A 的鍵若被替換就與它不同；
    # A 的值必須換成 <ROOT:basetemp>/val 才與 B 的字面值相等。
    case_id = "n1a-keys-not-substituted"
    a_dir, b_dir = _n1a_pair(
        tmp_path, case_id, a_roots=roots, b_roots=[("basetemp", "/tmp/x-b")],
        a_calls=[_call(["serialwrap", "session", "list"], {"ok": True, "files": {"/tmp/x-a/key": "/tmp/x-a/val"}})],
        b_calls=[_call(["serialwrap", "session", "list"], {"ok": True, "files": {"/tmp/x-a/key": "<ROOT:basetemp>/val"}})],
    )
    result = _diff(a_dir, b_dir, {case_id})
    assert result["integrity"] == {"a": True, "b": True}, result["integrity_problems"]
    assert result["differences"] == []


# ---------------------------------------------------------------------------
# N1a 補強（design-newwork §2.2；實作時自查補列，不改動上方既有列）：label 正規式、roots 檔格式、
# 單次掃描不重配、label 不一致時差異不得核實為產品 FAIL、Windows 磁碟機根。
# ---------------------------------------------------------------------------


@pytest.mark.parametrize("bad_label", [
    pytest.param("Bad", id="uppercase"),
    pytest.param("1x", id="digit-first"),
    pytest.param("a b", id="space"),
    pytest.param("x" * 33, id="too-long"),
    pytest.param("", id="empty"),
])
def test_n1a_label_regex_enforced(tmp_path: Path, bad_label: str):
    case_id = "n1a-label-regex"
    a_dir, b_dir = _n1a_pair(
        tmp_path, case_id, a_roots=[(bad_label, "/tmp/x-a")], b_roots=[("basetemp", "/tmp/x-b")],
        a_calls=[_n1a_plain_call()], b_calls=[_n1a_plain_call()],
    )

    result = _diff(a_dir, b_dir, {case_id})

    # 不合法的 label 不原樣放進問題字串（避免把檔案內容帶進報告），改用位置。
    assert _has_problem(result, "a", "instance root invalid: roots[0]"), result["integrity_problems"]
    assert not any(bad_label and bad_label in str(problem) for problem in result["integrity_problems"]["a"])
    assert result["integrity"]["a"] is False
    assert _n1a_verdict(result) == _N1A_INFRA


@pytest.mark.parametrize("document", [
    pytest.param({"schema_version": "stage3-instance-roots.v0", "roots": []}, id="schema"),
    pytest.param({"schema_version": "stage3-instance-roots.v1", "roots": {}}, id="roots-not-list"),
    pytest.param({"schema_version": "stage3-instance-roots.v1", "roots": [], "extra": 1}, id="extra-key"),
    pytest.param({"roots": []}, id="no-schema"),
])
def test_n1a_roots_document_invalid_is_integrity(tmp_path: Path, document: dict):
    case_id = "n1a-document-invalid"
    a_dir, b_dir = _n1a_pair(
        tmp_path, case_id, a_roots=[], b_roots=[],
        a_calls=[_n1a_plain_call()], b_calls=[_n1a_plain_call()],
    )
    roots_file = fakes.source_path(a_dir, case_id, "contract-blackbox", 1, _N1A_ROOTS_REL)
    raw = fakes._json_bytes(document)
    roots_file.write_bytes(raw)
    # 檔案本身改了就要連同 source_files 的雜湊一起更新，否則只會測到雜湊不符。
    envelope_path = roots_file.parent.parent / "runner-observation.json"
    envelope = fakes.read_json(envelope_path)
    for row in envelope["source_files"]:
        if row["path"] == _N1A_ROOTS_REL:
            row["sha256"] = fakes._sha256(raw)
    envelope_path.write_bytes(fakes._json_bytes(envelope))

    result = _diff(a_dir, b_dir, {case_id})

    assert _has_problem(result, "a", f"invalid instance roots document: {_N1A_ROOTS_REL}"), result["integrity_problems"]
    assert not _has_problem(result, "a", "source hash mismatch")
    assert result["integrity"] == {"a": False, "b": True}
    assert _n1a_verdict(result) == _N1A_INFRA


def test_n1a_single_pass_does_not_rematch_after_placeholder():
    rules = _n1a_rules()
    roots = [("a", "/tmp/a"), ("b", "/tmp/b")]
    # 第二個 /tmp/b 之前是 a（路徑段字元），不是路徑段邊界；逐根依序替換時，/tmp/a 換成占位符後
    # 它前面變成 `>`，會被誤換成 <ROOT:b>。單次掃描只看原字串。
    assert normalize_response({"p": "/tmp/a/tmp/b", "q": "/tmp/b/x /tmp/a"}, rules=rules, instance_root="", roots=roots) == {
        "p": "<ROOT:a>/tmp/b", "q": "<ROOT:b>/x <ROOT:a>",
    }


def test_n1a_derived_root_keys_still_substituted_with_declared_roots():
    rules = _n1a_rules()
    # 推導根（N1a-9 的既有行為）仍替換物件的鍵；宣告根不替換鍵（N1a-6）。
    assert normalize_response(
        {"/instance/a/k": "/instance/a/v", "/tmp/x-a/k": "/tmp/x-a/v"},
        rules=rules, instance_root="/instance/a", roots=[("basetemp", "/tmp/x-a")],
    ) == {"<ROOT>/k": "<ROOT>/v", "/tmp/x-a/k": "<ROOT:basetemp>/v"}


def test_n1a_labels_differ_does_not_verify_path_differences(tmp_path: Path):
    from tools.stage3 import ab_verdict

    case_id = "n1a-labels-differ-unverified"

    def call(root: str) -> dict:
        return _call(["serialwrap", "session", "list"], {"ok": True, "tmp": f"{root}/t"})

    a_dir, b_dir = _n1a_pair(
        tmp_path, case_id,
        a_roots=[("basetemp", "/tmp/x-a"), ("iso-0", "/tmp/x-a-iso")], b_roots=[("basetemp", "/tmp/x-b")],
        a_calls=[call("/tmp/x-a-iso")], b_calls=[call("/tmp/x-b")],
    )

    result = _diff(a_dir, b_dir, {case_id})

    # 占位符不對稱（A 是 <ROOT:iso-0>、B 是 <ROOT:basetemp>）造成的路徑差異不得核實為產品 FAIL。
    assert [item["path"] for item in result["differences"]] == ["call[0].tmp"]
    assert all(item["verified"] is False for item in result["differences"])
    verdict, reason, _notes = ab_verdict.combine("l1.5", a_status="PASS", b_status="PASS", diff=result, registered={})
    assert (verdict, reason) == _N1A_INFRA


def test_n1a_windows_drive_roots(tmp_path: Path):
    rules = _n1a_rules()
    roots = [("basetemp", "C:\\Temp\\x-a")]
    assert normalize_response(
        {"p": "C:\\Temp\\x-a\\state.json", "q": "C:/Temp/x-a/log", "r": "C:\\Temp\\x-ab\\f"},
        rules=rules, instance_root="", roots=roots,
    ) == {"p": "<ROOT:basetemp>\\state.json", "q": "<ROOT:basetemp>/log", "r": "C:\\Temp\\x-ab\\f"}

    # 磁碟機路徑可作宣告根；只有 1 個路徑段（C:\Temp）與磁碟機根一律拒收；UNC 與相對路徑不接受。
    case_id = "n1a-windows-roots"
    for name, path, valid in (
        ("ok", "C:\\Temp\\x-a", True),
        ("one-segment", "C:\\Temp", False),
        ("drive-root", "C:\\", False),
        ("dotdot", "C:\\Temp\\x\\..\\y", False),
        ("unc", "\\\\host\\share\\x", False),
    ):
        a_dir, b_dir = _n1a_pair(
            tmp_path / name, case_id, a_roots=[("basetemp", path)], b_roots=[("basetemp", "/tmp/x-b")],
            a_calls=[_n1a_plain_call()], b_calls=[_n1a_plain_call()], runner="windows-native",
        )
        result = _diff(a_dir, b_dir, {case_id})
        assert result["integrity"]["a"] is valid, (name, result["integrity_problems"])
        assert _has_problem(result, "a", "instance root invalid: basetemp") is (not valid), name


# ---------------------------------------------------------------------------
# N1a 第 2 輪（STAGE3-fbb805e-1）：實例根證據異常時，只有「確實由根路徑造成」的差異改判未核實，
# 與根路徑無關的獨立產品差異維持原判（combine 為 FAIL）。
# ---------------------------------------------------------------------------

_N1A_ANOMALIES = [
    pytest.param(
        [("basetemp", "/tmp/x-a"), ("iso-0", "/tmp/x-a-iso")], [("basetemp", "/tmp/x-b")],
        "/tmp/x-a-iso", "/tmp/x-b", ("a", "b"), "instance root labels differ: {case}",
        id="labels-differ",
    ),
    pytest.param(
        [("basetemp", "/tmp")], [("basetemp", "/tmp/x-b")],
        "/tmp/x-a", "/tmp/x-b", ("a",), "instance root invalid: basetemp",
        id="invalid-root-one-side",
    ),
    pytest.param(
        [("basetemp", "/tmp")], [("basetemp", "/tmp")],
        "/tmp/x-a", "/tmp/x-b", ("a", "b"), "instance root invalid: basetemp",
        id="invalid-root-both-sides",
    ),
    pytest.param(
        [("basetemp", "/tmp/x-a")], None,
        "/tmp/x-a", "/tmp/x-b", ("b",), f"missing source file: {_N1A_ROOTS_REL}",
        id="roots-file-missing",
    ),
]


def _n1a_state_call(root: str, state: str) -> dict:
    return _call(["serialwrap", "session", "list"], {"ok": True, "state": state, "tmp": f"{root}/t"})


@pytest.mark.parametrize("a_roots, b_roots, a_tmp, b_tmp, problem_sides, problem", _N1A_ANOMALIES)
def test_n1a_anomaly_keeps_independent_product_difference(
    tmp_path: Path, a_roots, b_roots, a_tmp, b_tmp, problem_sides, problem,
):
    case_id = "n1a-anomaly-independent"
    a_dir, b_dir = _n1a_pair(
        tmp_path, case_id, a_roots=a_roots, b_roots=b_roots,
        a_calls=[_n1a_state_call(a_tmp, "READY")], b_calls=[_n1a_state_call(b_tmp, "DETACHED")],
    )

    result = _diff(a_dir, b_dir, {case_id})

    # 異常本身仍記在對應側（完整性為假），不因此被吸收。
    for side in problem_sides:
        assert _has_problem(result, side, problem.format(case=case_id)), (side, result["integrity_problems"])
        assert result["integrity"][side] is False
    # N1a-12 第 7 點：同一呼叫有獨立差異（state）時，只回報一筆 verified 差異；與根有關的 tmp 差異不另列。
    assert [(item["path"], item["verified"]) for item in result["differences"]] == [("call[0].state", True)], (
        result["differences"]
    )
    assert result["ok"] is False
    assert _n1a_verdict(result) == ("FAIL", None)


def test_n1a_anomaly_same_top_level_key_reports_independent_difference_path(tmp_path: Path):
    case_id = "n1a-anomaly-same-key"

    def call(root: str, state: str) -> dict:
        # ``log`` 排在 ``state`` 之前：只看「頂層鍵的第一個差異」會被路徑差異遮住 state。
        return _call(["serialwrap", "session", "list"], {"items": [{"log": f"{root}/l", "state": state}]})

    a_dir, b_dir = _n1a_pair(
        tmp_path, case_id,
        a_roots=[("basetemp", "/tmp/x-a"), ("iso-0", "/tmp/x-a-iso")], b_roots=[("basetemp", "/tmp/x-b")],
        a_calls=[call("/tmp/x-a-iso", "READY")], b_calls=[call("/tmp/x-b", "DETACHED")],
    )

    result = _diff(a_dir, b_dir, {case_id})

    # 每個頂層鍵仍只有一列；該列回報的 path 指到獨立的 state 差異，且維持核實。
    assert [(item["path"], item["verified"]) for item in result["differences"]] == [("call[0].items.0.state", True)]
    assert _n1a_verdict(result) == ("FAIL", None)


@pytest.mark.parametrize("a_roots, b_roots, a_tmp, b_tmp, problem_sides, problem", _N1A_ANOMALIES)
def test_n1a_anomaly_path_only_difference_stays_unverified(
    tmp_path: Path, a_roots, b_roots, a_tmp, b_tmp, problem_sides, problem,
):
    case_id = "n1a-anomaly-path-only"
    a_dir, b_dir = _n1a_pair(
        tmp_path, case_id, a_roots=a_roots, b_roots=b_roots,
        a_calls=[_n1a_state_call(a_tmp, "READY")], b_calls=[_n1a_state_call(b_tmp, "READY")],
    )

    result = _diff(a_dir, b_dir, {case_id})

    # 只有根路徑造成的差異：不核實成產品 FAIL，仍判 INFRA。
    assert [(item["path"], item["verified"]) for item in result["differences"]] == [("call[0].tmp", False)]
    assert _n1a_verdict(result) == _N1A_INFRA


def test_n1a_anomaly_argv_keeps_non_path_difference(tmp_path: Path):
    case_id = "n1a-anomaly-argv"
    a_roots = [("basetemp", "/tmp/x-a"), ("iso-0", "/tmp/x-a-iso")]
    b_roots = [("basetemp", "/tmp/x-b")]
    response = {"ok": True}

    # 路徑 token 之外還有獨立的 token 差異（COM0 對 COM1）：argv 差異維持原判。
    a_dir, b_dir = _n1a_pair(
        tmp_path / "independent", case_id, a_roots=a_roots, b_roots=b_roots,
        a_calls=[_call(["serialwrap", "session", "attach", "--selector", "COM0", "--out", "/tmp/x-a-iso/o"], response)],
        b_calls=[_call(["serialwrap", "session", "attach", "--selector", "COM1", "--out", "/tmp/x-b/o"], response)],
    )
    result = _diff(a_dir, b_dir, {case_id})
    assert [(item["kind"], item["verified"]) for item in result["differences"]] == [("argv", True)]
    assert _n1a_verdict(result) == ("FAIL", None)

    # token 數不同屬結構差異：維持原判。
    a_dir, b_dir = _n1a_pair(
        tmp_path / "structural", case_id, a_roots=a_roots, b_roots=b_roots,
        a_calls=[_call(["serialwrap", "session", "attach", "--out", "/tmp/x-a-iso/o"], response)],
        b_calls=[_call(["serialwrap", "session", "attach", "--out", "/tmp/x-b/o", "--force"], response)],
    )
    result = _diff(a_dir, b_dir, {case_id})
    assert [(item["kind"], item["verified"]) for item in result["differences"]] == [("argv", True)]

    # 只有路徑 token 不同（占位符不對稱造成）：未核實，判 INFRA。
    a_dir, b_dir = _n1a_pair(
        tmp_path / "path-only", case_id, a_roots=a_roots, b_roots=b_roots,
        a_calls=[_call(["serialwrap", "session", "attach", "--out=/tmp/x-a-iso/o"], response)],
        b_calls=[_call(["serialwrap", "session", "attach", "--out=/tmp/x-b/o"], response)],
    )
    result = _diff(a_dir, b_dir, {case_id})
    assert [(item["kind"], item["verified"]) for item in result["differences"]] == [("argv", False)]
    assert _n1a_verdict(result) == _N1A_INFRA


def test_n1a_anomaly_embedded_path_does_not_hide_other_text_difference(tmp_path: Path):
    case_id = "n1a-anomaly-embedded"

    def call(root: str, state: str) -> dict:
        return _call(["serialwrap", "session", "list"], {"note": f"{state} log under {root}/l (retry)"})

    a_dir, b_dir = _n1a_pair(
        tmp_path, case_id,
        a_roots=[("basetemp", "/tmp/x-a"), ("iso-0", "/tmp/x-a-iso")], b_roots=[("basetemp", "/tmp/x-b")],
        a_calls=[call("/tmp/x-a-iso", "READY")], b_calls=[call("/tmp/x-b", "DETACHED")],
    )

    result = _diff(a_dir, b_dir, {case_id})

    # 同一個字串內：路徑部分抹除後仍有 READY／DETACHED 的差異，所以是獨立的產品差異。
    assert [(item["path"], item["verified"]) for item in result["differences"]] == [("call[0].note", True)]
    assert _n1a_verdict(result) == ("FAIL", None)


def test_n1a_trusted_roots_difference_unchanged(tmp_path: Path):
    """兩側根證據都可信時不進改判：未登記的暫存路徑差異照原樣核實（N1a-11）。"""
    case_id = "n1a-trusted-unchanged"
    a_dir, b_dir = _n1a_pair(
        tmp_path, case_id, a_roots=[("basetemp", "/tmp/x-a")], b_roots=[("basetemp", "/tmp/x-b")],
        a_calls=[_n1a_state_call("/tmp/unregistered-a", "READY")],
        b_calls=[_n1a_state_call("/tmp/unregistered-b", "READY")],
    )

    result = _diff(a_dir, b_dir, {case_id})

    assert result["integrity"] == {"a": True, "b": True}, result["integrity_problems"]
    assert [(item["path"], item["verified"]) for item in result["differences"]] == [("call[0].tmp", True)]
    assert _n1a_verdict(result) == ("FAIL", None)


# ---------------------------------------------------------------------------
# N1a 第 2 輪（STAGE3-fbb805e-1 收窄）：抹除只套用在「含根占位符，或含該側 roots 文件列過的根路徑」的字串對；
# 與根無關的路徑型欄位（device_by_id、socket、selector 等）的差異維持原判，不因根證據異常而被吸收，
# 也不在比較器端猜測哪些路徑是暫存根（N1a-11）。
# ---------------------------------------------------------------------------


def _n1a_device_call(root: str, device: str) -> dict:
    return _call(
        ["serialwrap", "session", "list"],
        {"ok": True, "state": "READY", "device_by_id": f"/dev/serial/by-id/{device}", "tmp": f"{root}/t"},
    )


# 兩側 roots 文件都已知的三種異常；roots 文件缺少（一側未知）依 N1a-12 第 5 點另測（見 ``..._on_unknown_side_...``）。
_N1A_KNOWN_SIDE_ANOMALIES = [item for item in _N1A_ANOMALIES if item.id != "roots-file-missing"]


@pytest.mark.parametrize("a_roots, b_roots, a_tmp, b_tmp, problem_sides, problem", _N1A_KNOWN_SIDE_ANOMALIES)
def test_n1a_anomaly_unrelated_path_difference_stays_verified(
    tmp_path: Path, a_roots, b_roots, a_tmp, b_tmp, problem_sides, problem,
):
    case_id = "n1a-anomaly-unrelated-path"
    a_dir, b_dir = _n1a_pair(
        tmp_path, case_id, a_roots=a_roots, b_roots=b_roots,
        a_calls=[_n1a_device_call(a_tmp, "usb-A")], b_calls=[_n1a_device_call(b_tmp, "usb-B")],
    )

    result = _diff(a_dir, b_dir, {case_id})

    for side in problem_sides:
        assert _has_problem(result, side, problem.format(case=case_id)), (side, result["integrity_problems"])
    # by-id 不是任何一側列過的根：維持核實；與根有關的 tmp 差異不另列（N1a-12 第 7 點）。
    assert [(item["path"], item["verified"]) for item in result["differences"]] == [("call[0].device_by_id", True)], (
        result["differences"]
    )
    assert _n1a_verdict(result) == ("FAIL", None)


def test_n1a_anomaly_unrelated_path_difference_on_unknown_side_is_root_related(tmp_path: Path):
    """N1a-12 第 5 點 (i)：一側 roots 文件缺少（未知）時，該側含 ``/`` 的字串都可能是根，路徑型差異算與根有關。

    原本（第 2 輪）期望 device_by_id 維持核實；本裁決明定未知側以第一個 ``/`` 截斷，所以兩側的 device_by_id、
    tmp 差異都與根有關：同一呼叫沒有獨立差異，回報一筆未核實差異並判 INFRA。state 不同才是獨立差異（T13）。
    """
    case_id = "n1a-anomaly-unrelated-unknown"
    a_dir, b_dir = _n1a_pair(
        tmp_path, case_id, a_roots=[("basetemp", "/tmp/x-a")], b_roots=None,
        a_calls=[_n1a_device_call("/tmp/x-a", "usb-A")], b_calls=[_n1a_device_call("/tmp/x-b", "usb-B")],
    )

    result = _diff(a_dir, b_dir, {case_id})

    assert _has_problem(result, "b", f"missing source file: {_N1A_ROOTS_REL}"), result["integrity_problems"]
    assert [item["verified"] for item in result["differences"]] == [False], result["differences"]
    assert _n1a_verdict(result) == _N1A_INFRA


def test_n1a_anomaly_unrelated_path_argv_difference_stays_verified(tmp_path: Path):
    case_id = "n1a-anomaly-unrelated-argv"
    response = {"ok": True}
    a_dir, b_dir = _n1a_pair(
        tmp_path, case_id,
        a_roots=[("basetemp", "/tmp/x-a"), ("iso-0", "/tmp/x-a-iso")], b_roots=[("basetemp", "/tmp/x-b")],
        a_calls=[_call(["serialwrap", "session", "attach", "--selector", "/dev/serial/by-id/usb-A", "--out", "/tmp/x-a-iso/o"], response)],
        b_calls=[_call(["serialwrap", "session", "attach", "--selector", "/dev/serial/by-id/usb-B", "--out", "/tmp/x-b/o"], response)],
    )

    result = _diff(a_dir, b_dir, {case_id})

    assert [(item["kind"], item["verified"]) for item in result["differences"]] == [("argv", True)]
    assert _n1a_verdict(result) == ("FAIL", None)


def test_n1a_anomaly_text_after_untrusted_root_is_discarded(tmp_path: Path):
    """N1a-12 第 5 點：已知側命中不可信根（U）時寫入 ``<U>`` 並截斷，之後的字元全部捨棄。

    第 2 輪原本期望「根之後的 by-id 差異」維持核實；本裁決明定截斷後的尾段不比較，所以這筆差異與根有關
    （A 截斷、B 在 p＝空字串之後緊接 ``<ROOT``），未核實並判 INFRA。根「之前」的文字不同才是獨立差異，
    見 ``test_n1a_anomaly_embedded_path_does_not_hide_other_text_difference``。
    """
    case_id = "n1a-anomaly-gated-string"

    def call(root: str, device: str) -> dict:
        return _call(["serialwrap", "session", "list"], {"note": f"{root}/l uses /dev/serial/by-id/{device}"})

    a_dir, b_dir = _n1a_pair(
        tmp_path, case_id,
        a_roots=[("basetemp", "/tmp/x-a"), ("iso-0", "/tmp/x-a-iso")], b_roots=[("basetemp", "/tmp/x-b")],
        a_calls=[call("/tmp/x-a-iso", "usb-A")], b_calls=[call("/tmp/x-b", "usb-B")],
    )

    result = _diff(a_dir, b_dir, {case_id})

    assert [(item["path"], item["verified"]) for item in result["differences"]] == [("call[0].note", False)]
    assert _n1a_verdict(result) == _N1A_INFRA


# ---------------------------------------------------------------------------
# N1a-12（編排者裁決 2026-12-17）：根證據不可信時，哪些差異仍算 verified。情況表 T1～T33，每列一支測試。
#
# 共同前提：兩側 suite status 皆 PASS、逐案 verdict 皆 PASS、``registered={}``；差異只來自 CLI 觀測。
# 每支測試都斷言 ``differences[*].verified`` 與 ``combine("l1.5", …)`` 的 verdict／reason code
# （FAIL 的 reason 為 None、INFRA 為 HARNESS_COMPARATOR_ERROR）。只用 ``diff_l15`` 與 ``ab_verdict.combine``，
# 不碰比較器內部名稱。
# ---------------------------------------------------------------------------

_N12_FAIL = ("FAIL", None)
_N12_PASS = ("PASS", None)
_N12_ROOTS_A = [("basetemp", "/tmp/x-a"), ("iso-0", "/tmp/x-a-iso")]  # T3 的 A：多一個只有單側才有的 label
_N12_ROOTS_B = [("basetemp", "/tmp/x-b")]


def _n12_run(
    tmp_path: Path, a_roots, b_roots, a_value=None, b_value=None, *,
    a_argv=None, b_argv=None, a_response=None, b_response=None, runner: str = "contract-blackbox",
    tamper_b: bool = False,
):
    """建一對只有一個呼叫的 run 並比較。``a_roots``／``b_roots`` 為 ``None`` 表示 roots 文件缺少。"""
    case_id = "n1a12-case"
    default_argv = ["serialwrap", "session", "list"]
    a_response = a_response if a_response is not None else {"ok": True, "v": a_value}
    b_response = b_response if b_response is not None else {"ok": True, "v": b_value}
    a_dir, b_dir = _n1a_pair(
        tmp_path, case_id, a_roots=a_roots, b_roots=b_roots,
        a_calls=[_call(a_argv or default_argv, a_response)],
        b_calls=[_call(b_argv or default_argv, b_response)],
        runner=runner,
    )
    if tamper_b:
        roots_file = fakes.source_path(b_dir, case_id, runner, 1, _N1A_ROOTS_REL)
        roots_file.write_bytes(fakes.instance_roots_bytes([("basetemp", "/tmp/evil")]))
    return _diff(a_dir, b_dir, {case_id})


def _n12_check(result, verified: list[bool], verdict: tuple[str, str | None], paths: list[str] | None = None):
    assert [row["verified"] for row in result["differences"]] == verified, result["differences"]
    if paths is not None:
        assert [row["path"] for row in result["differences"]] == paths, result["differences"]
    assert _n1a_verdict(result) == verdict, (result["differences"], result["integrity_problems"])


def test_n1a12_t01_trusted_same_label_no_difference(tmp_path: Path):
    result = _n12_run(tmp_path, [("basetemp", "/tmp/x-a")], [("basetemp", "/tmp/x-b")], "/tmp/x-a/log", "/tmp/x-b/log")
    assert result["integrity"] == {"a": True, "b": True}, result["integrity_problems"]
    _n12_check(result, [], _N12_PASS)


def test_n1a12_t02_trusted_tail_difference_is_verified(tmp_path: Path):
    result = _n12_run(
        tmp_path, [("basetemp", "/tmp/x-a")], [("basetemp", "/tmp/x-b")], "/tmp/x-a/log1", "/tmp/x-b/log2",
    )
    _n12_check(result, [True], _N12_FAIL, ["call[0].v"])


def test_n1a12_t03_trusted_label_tail_difference_verified_when_labels_differ(tmp_path: Path):
    # basetemp 兩側都可信：帶根槽的值連尾段一起被吸收是 High STAGE3-fbb805e-1 的根因，尾段不同必須核實。
    result = _n12_run(
        tmp_path, _N12_ROOTS_A, _N12_ROOTS_B, "/tmp/x-a/raw.wal.ndjson", "/tmp/x-b/raw.mirror.log",
    )
    for side in ("a", "b"):
        assert _has_problem(result, side, "instance root labels differ: n1a12-case"), result["integrity_problems"]
    _n12_check(result, [True], _N12_FAIL, ["call[0].v"])


def test_n1a12_t04_untrusted_literal_difference_is_unverified(tmp_path: Path):
    result = _n12_run(tmp_path, _N12_ROOTS_A, _N12_ROOTS_B, "/tmp/x-a-iso/f", "/tmp/x-b/f")
    _n12_check(result, [False], _N1A_INFRA, ["call[0].v"])


def test_n1a12_t05_unrelated_state_difference_is_verified(tmp_path: Path):
    result = _n12_run(tmp_path, _N12_ROOTS_A, _N12_ROOTS_B, "READY", "DETACHED")
    _n12_check(result, [True], _N12_FAIL, ["call[0].v"])


def test_n1a12_t06_untrusted_without_difference_is_infra_by_integrity(tmp_path: Path):
    result = _n12_run(tmp_path, _N12_ROOTS_A, _N12_ROOTS_B, "same", "same")
    assert result["integrity"] == {"a": False, "b": False}
    _n12_check(result, [], _N1A_INFRA)


def test_n1a12_t07_space_in_invalid_root_value_is_unverified(tmp_path: Path):
    # B 的 label 不合法、path 含空白：字面比對（不用正規式猜路徑形狀）才不會被空白截斷（Medium STAGE3-0a92ea7-1）。
    result = _n12_run(tmp_path, [("basetemp", "/tmp/x-a")], [("BAD", "/tmp/x b")], "/tmp/x-a/log", "/tmp/x b/log")
    _n12_check(result, [False], _N1A_INFRA, ["call[0].v"])


def test_n1a12_t08_space_in_invalid_root_argv_is_unverified(tmp_path: Path):
    result = _n12_run(
        tmp_path, [("basetemp", "/tmp/x-a")], [("BAD", "/tmp/x b")],
        a_argv=["serialwrap", "session", "attach", "--path=/tmp/x-a/log"],
        b_argv=["serialwrap", "session", "attach", "--path=/tmp/x b/log"],
        a_response={"ok": True}, b_response={"ok": True},
    )
    assert [row["kind"] for row in result["differences"]] == ["argv"]
    _n12_check(result, [False], _N1A_INFRA)


@pytest.mark.parametrize(
    "a_value, b_value, verified, verdict",
    [
        pytest.param("/tmp/x a/log", "/tmp/x b/log", [], _N12_PASS, id="same-tail-no-difference"),
        pytest.param("/tmp/x a/log1", "/tmp/x b/log2", [True], _N12_FAIL, id="different-tail-verified"),
    ],
)
def test_n1a12_t09_trusted_root_with_space(tmp_path: Path, a_value, b_value, verified, verdict):
    result = _n12_run(tmp_path, [("basetemp", "/tmp/x a")], [("basetemp", "/tmp/x b")], a_value, b_value)
    assert result["integrity"] == {"a": True, "b": True}, result["integrity_problems"]
    _n12_check(result, verified, verdict)


def test_n1a12_t10_rejected_wide_root_difference_is_unverified(tmp_path: Path):
    result = _n12_run(tmp_path, [("basetemp", "/tmp/x-a")], [("basetemp", "/tmp")], "/tmp/x-a/log", "/tmp/x-b/log")
    assert _has_problem(result, "b", "instance root invalid: basetemp"), result["integrity_problems"]
    _n12_check(result, [False], _N1A_INFRA)


def test_n1a12_t11_rejected_wide_root_state_difference_is_verified(tmp_path: Path):
    result = _n12_run(tmp_path, [("basetemp", "/tmp/x-a")], [("basetemp", "/tmp")], "READY", "DETACHED")
    _n12_check(result, [True], _N12_FAIL)


def test_n1a12_t12_missing_roots_document_path_difference_is_unverified(tmp_path: Path):
    result = _n12_run(tmp_path, [("basetemp", "/tmp/x-a")], None, "/tmp/x-a/log", "/tmp/x-b/log")
    assert _has_problem(result, "b", f"missing source file: {_N1A_ROOTS_REL}"), result["integrity_problems"]
    _n12_check(result, [False], _N1A_INFRA)


def test_n1a12_t13_missing_roots_document_state_difference_is_verified(tmp_path: Path):
    result = _n12_run(tmp_path, [("basetemp", "/tmp/x-a")], None, "READY", "DETACHED")
    _n12_check(result, [True], _N12_FAIL)


@pytest.mark.parametrize(
    "a_value, b_value, verified, verdict",
    [
        pytest.param("/tmp/x-a/log", "/tmp/x-b/log", [False], _N1A_INFRA, id="path-difference-unverified"),
        pytest.param("READY", "DETACHED", [True], _N12_FAIL, id="state-difference-verified"),
    ],
)
def test_n1a12_t14_hash_mismatch_roots_document_behaves_like_missing(
    tmp_path: Path, a_value, b_value, verified, verdict,
):
    result = _n12_run(
        tmp_path, [("basetemp", "/tmp/x-a")], [("basetemp", "/tmp/x-b")], a_value, b_value, tamper_b=True,
    )
    assert _has_problem(result, "b", f"source hash mismatch: {_N1A_ROOTS_REL}"), result["integrity_problems"]
    _n12_check(result, verified, verdict)


def test_n1a12_t15_left_boundary_not_met_is_independent(tmp_path: Path):
    result = _n12_run(tmp_path, _N12_ROOTS_A, _N12_ROOTS_B, "/var/tmp/x-a-iso/f", "/tmp/x-b/f")
    _n12_check(result, [True], _N12_FAIL)


def test_n1a12_t16_right_boundary_not_met_is_independent(tmp_path: Path):
    result = _n12_run(tmp_path, _N12_ROOTS_A, _N12_ROOTS_B, "/tmp/x-a-isoz/f", "/tmp/x-b/f")
    _n12_check(result, [True], _N12_FAIL)


def test_n1a12_t17_duplicate_label_makes_every_entry_untrusted(tmp_path: Path):
    result = _n12_run(
        tmp_path, [("basetemp", "/tmp/x-a"), ("basetemp", "/tmp/x-a2")], [("basetemp", "/tmp/x-b")],
        "/tmp/x-a/f", "/tmp/x-b/f",
    )
    # 重複 label 不可信，連帶對側同 label 也不可信：值不被替換，兩側都命中不可信根而截斷。
    _n12_check(result, [False], _N1A_INFRA, ["call[0].v"])


def _n12_t18_pair(tmp_path: Path, kind: str, a_roots, b_roots):
    case_id = "n1a12-t18"
    a_dir = tmp_path / "a"
    b_dir = tmp_path / "b"
    call = _call(["serialwrap", "session", "list"], {"ok": True, "v": "same"})
    a_calls = [call]
    b_calls = [call]
    b_kwargs: dict = {}
    if kind == "call_count":
        b_calls = [call, _call(["serialwrap", "session", "list"], {"ok": True, "v": "extra"})]
    elif kind == "rc":
        b_calls = [_call(["serialwrap", "session", "list"], {"ok": True, "v": "same"}, rc=1)]
    elif kind == "verdict":
        b_kwargs = {"verdict": "FAIL", "reason": "B product failure"}
    fakes.write_run(a_dir, case_id, side="a", runner="contract-blackbox", calls=a_calls, instance_roots=a_roots)
    fakes.write_run(b_dir, case_id, side="b", runner="contract-blackbox", calls=b_calls, instance_roots=b_roots, **b_kwargs)
    return _diff(a_dir, b_dir, {case_id})


@pytest.mark.parametrize("kind", ["verdict", "call_count", "rc"])
def test_n1a12_t18_other_kinds_keep_trusted_verdict(tmp_path: Path, kind: str):
    """非 argv／value 的差異「維持原判」＝同一組輸入把兩側 roots 改成可信時 verified 是多少，這裡就是多少。"""
    trusted = _n12_t18_pair(
        tmp_path / "trusted", kind, [("basetemp", "/tmp/x-a")], [("basetemp", "/tmp/x-b")],
    )
    untrusted = _n12_t18_pair(tmp_path / "untrusted", kind, _N12_ROOTS_A, _N12_ROOTS_B)

    assert [row["kind"] for row in trusted["differences"]] == [kind]
    assert [row["kind"] for row in untrusted["differences"]] == [kind]
    assert [row["verified"] for row in untrusted["differences"]] == [row["verified"] for row in trusted["differences"]]
    assert [row["verified"] for row in untrusted["differences"]] == [True]
    assert _n1a_verdict(untrusted) == _n1a_verdict(trusted) == _N12_FAIL


@pytest.mark.parametrize(
    "a_items, b_items",
    [
        pytest.param(["same"], ["same", "extra"], id="length-only"),
        pytest.param(["/tmp/x-a-iso/f"], ["/tmp/x-b/f", "extra"], id="length-with-root-related-element"),
    ],
)
def test_n1a12_t19_list_length_difference_is_structural(tmp_path: Path, a_items, b_items):
    result = _n12_run(
        tmp_path, _N12_ROOTS_A, _N12_ROOTS_B, a_response={"ok": True, "items": a_items},
        b_response={"ok": True, "items": b_items},
    )
    _n12_check(result, [True], _N12_FAIL)


@pytest.mark.parametrize(
    "a_response, b_response, path",
    [
        pytest.param(
            {"p": "/tmp/x-a-iso/f", "state": "READY"}, {"p": "/tmp/x-b/f", "state": "DETACHED"},
            "call[0].state", id="two-top-level-keys",
        ),
        pytest.param(
            {"items": [{"log": "/tmp/x-a-iso/f", "state": "READY"}]},
            {"items": [{"log": "/tmp/x-b/f", "state": "DETACHED"}]},
            "call[0].items.0.state", id="same-top-level-key",
        ),
    ],
)
def test_n1a12_t20_one_independent_difference_reports_one_verified_row(tmp_path: Path, a_response, b_response, path):
    result = _n12_run(tmp_path, _N12_ROOTS_A, _N12_ROOTS_B, a_response=a_response, b_response=b_response)
    _n12_check(result, [True], _N12_FAIL, [path])


@pytest.mark.parametrize(
    "a_response, b_response, a_argv, b_argv",
    [
        pytest.param(
            {"p": "/tmp/x-a-iso/f", "q": "/tmp/x-a-iso/g"}, {"p": "/tmp/x-b/f", "q": "/tmp/x-b/g"},
            None, None, id="two-top-level-keys",
        ),
        pytest.param(
            {"items": [{"log": "/tmp/x-a-iso/f", "tmp": "/tmp/x-a-iso/g"}]},
            {"items": [{"log": "/tmp/x-b/f", "tmp": "/tmp/x-b/g"}]},
            None, None, id="same-top-level-key",
        ),
        pytest.param(
            {"p": "/tmp/x-a-iso/f"}, {"p": "/tmp/x-b/f"},
            ["serialwrap", "session", "attach", "--out=/tmp/x-a-iso/o"],
            ["serialwrap", "session", "attach", "--out=/tmp/x-b/o"], id="argv-and-value",
        ),
    ],
)
def test_n1a12_t21_all_root_related_differences_report_one_unverified_row(
    tmp_path: Path, a_response, b_response, a_argv, b_argv,
):
    result = _n12_run(
        tmp_path, _N12_ROOTS_A, _N12_ROOTS_B, a_response=a_response, b_response=b_response,
        a_argv=a_argv, b_argv=b_argv,
    )
    _n12_check(result, [False], _N1A_INFRA)


def test_n1a12_t22_windows_space_in_invalid_root_is_unverified(tmp_path: Path):
    result = _n12_run(
        tmp_path, [("basetemp", "C:\\w\\a")], [("BAD", "C:\\w b")], "C:\\w\\a\\log", "C:\\w b\\log",
        runner="windows-native",
    )
    _n12_check(result, [False], _N1A_INFRA)


def test_n1a12_t23_backslash_spelling_counts_as_occurrence(tmp_path: Path):
    result = _n12_run(tmp_path, _N12_ROOTS_A, _N12_ROOTS_B, "\\tmp\\x-a-iso\\f", "/tmp/x-b/f")
    _n12_check(result, [False], _N1A_INFRA)


@pytest.mark.parametrize(
    "a_argv_tail, b_argv_tail",
    [
        pytest.param(["--config=/tmp/x-a-iso/f"], ["--out=/tmp/x-b/f"], id="single-token"),
        pytest.param(["--config", "/tmp/x-a-iso/f"], ["--out", "/tmp/x-b/f"], id="two-tokens"),
    ],
)
def test_n1a12_t24_option_name_difference_is_independent(tmp_path: Path, a_argv_tail, b_argv_tail):
    result = _n12_run(
        tmp_path, _N12_ROOTS_A, _N12_ROOTS_B,
        a_argv=["serialwrap", "session", "attach", *a_argv_tail],
        b_argv=["serialwrap", "session", "attach", *b_argv_tail],
        a_response={"ok": True}, b_response={"ok": True},
    )
    assert [row["kind"] for row in result["differences"]] == ["argv"]
    _n12_check(result, [True], _N12_FAIL)


def test_n1a12_t25_text_after_equals_difference_is_independent(tmp_path: Path):
    result = _n12_run(
        tmp_path, _N12_ROOTS_A, _N12_ROOTS_B,
        a_argv=["serialwrap", "session", "attach", "--x=/tmp/x-a-iso/f"],
        b_argv=["serialwrap", "session", "attach", "--x=READY"],
        a_response={"ok": True}, b_response={"ok": True},
    )
    assert [row["kind"] for row in result["differences"]] == ["argv"]
    _n12_check(result, [True], _N12_FAIL)


def test_n1a12_t26_non_absolute_invalid_root_never_masks_non_path_text(tmp_path: Path):
    # 相對路徑與非路徑字串（READY）不收進不可信集合：它們不可能以根的身分出現在值裡。
    result = _n12_run(tmp_path, [("basetemp", "READY")], [("basetemp", "/tmp/x-b")], "READY", "DETACHED")
    assert _has_problem(result, "a", "instance root invalid: basetemp"), result["integrity_problems"]
    _n12_check(result, [True], _N12_FAIL)


@pytest.mark.parametrize(
    "a_value, b_value, verified, verdict",
    [
        pytest.param("/tmp/x-a/log1", "/tmp/x-b/log2", [True], _N12_FAIL, id="longest-trusted-root-wins-tail-verified"),
        pytest.param("/tmp/other/f", "/tmp/x-b/f", [False], _N1A_INFRA, id="wide-rejected-root-hit-unverified"),
    ],
)
def test_n1a12_t27_longest_match_decides_between_trusted_and_untrusted(
    tmp_path: Path, a_value, b_value, verified, verdict,
):
    result = _n12_run(
        tmp_path, [("basetemp", "/tmp/x-a"), ("extra", "/tmp")], [("basetemp", "/tmp/x-b")], a_value, b_value,
    )
    _n12_check(result, verified, verdict)


@pytest.mark.parametrize(
    "a_roots, b_roots, a_value, b_value, verified, verdict",
    [
        pytest.param(
            [("basetemp", "C:\\w\\a")], [("BAD", "C:\\w b")], "c:\\w\\a\\log", "C:\\w b\\log",
            [False], _N1A_INFRA, id="drive-letter-case-untrusted-literal",
        ),
        pytest.param(
            [("basetemp", "C:\\w\\a")], [("basetemp", "C:\\w\\b")], "c:\\w\\a\\log", "c:\\w\\b\\log",
            [], _N12_PASS, id="drive-letter-case-trusted-substitution",
        ),
    ],
)
def test_n1a12_t28_windows_drive_letter_is_case_insensitive(
    tmp_path: Path, a_roots, b_roots, a_value, b_value, verified, verdict,
):
    result = _n12_run(tmp_path, a_roots, b_roots, a_value, b_value, runner="windows-native")
    _n12_check(result, verified, verdict)


_N12_T29_B = [("basetemp", "/tmp/b"), ("junk", "/tmp/k")]


@pytest.mark.parametrize(
    "a_roots, verified, verdict",
    [
        pytest.param(
            [("basetemp", "rel"), ("basetemp", "/tmp/a"), ("junk", "/tmp/j")], [False], _N1A_INFRA,
            id="a1-invalid-duplicate-basetemp-counts",
        ),
        pytest.param(
            [("junk", "rel"), ("basetemp", "/tmp/a"), ("junk", "/tmp/j")], [True], _N12_FAIL,
            id="a2-duplicate-junk-keeps-basetemp-trusted",
        ),
    ],
)
def test_n1a12_t29_invalid_entries_count_toward_label_multiplicity(tmp_path: Path, a_roots, verified, verdict):
    result = _n12_run(tmp_path, a_roots, _N12_T29_B, "/tmp/a/f", "/tmp/b/g")
    assert result["integrity"]["a"] is False
    _n12_check(result, verified, verdict)


def test_n1a12_t30_marker_follows_g2_sorted_element(tmp_path: Path):
    # event reload 的 ``added`` 是 G2 集合欄位：正規化後兩側都把路徑元素排到 ``same`` 之前，
    # 差異位置是索引 0，但原始串列的索引 0 是 ``same``。與根有關的標記必須隨元素移動，不能用索引回查原樹。
    result = _n12_run(
        tmp_path, _N12_ROOTS_A, _N12_ROOTS_B,
        a_argv=["serialwrap", "event", "reload"], b_argv=["serialwrap", "event", "reload"],
        a_response={"ok": True, "added": ["same", "/tmp/x-a-iso/f"]},
        b_response={"ok": True, "added": ["same", "/tmp/x-b/f"]},
    )
    _n12_check(result, [False], _N1A_INFRA)


def test_n1a12_t31_declared_untrusted_root_wins_over_derived_root(tmp_path: Path):
    def call(base: str) -> list[str]:
        return ["serialwrap", f"--endpoint={base}/iso/run/serialwrapd.sock", "session", "list"]

    result = _n12_run(
        tmp_path, [("basetemp", "/tmp/a"), ("iso-0", "/tmp/a/iso")], [("basetemp", "/tmp/b")],
        "/tmp/a/iso/f", "/tmp/b/iso/g", a_argv=call("/tmp/a"), b_argv=call("/tmp/b"),
    )
    # A 的 ``/tmp/a/iso`` 同時是宣告根（不可信）與推導根：以宣告根為準，命中不可信根而截斷。
    _n12_check(result, [False], _N1A_INFRA)


@pytest.mark.parametrize(
    "a_value, b_value, verified, verdict",
    [
        pytest.param("/tmp/x-a/f", "/tmp/x-b/g", [False], _N1A_INFRA, id="path-difference-unverified"),
        pytest.param("READY", "DETACHED", [True], _N12_FAIL, id="state-difference-verified"),
    ],
)
def test_n1a12_t32_both_roots_documents_missing(tmp_path: Path, a_value, b_value, verified, verdict):
    result = _n12_run(tmp_path, None, None, a_value, b_value)
    for side in ("a", "b"):
        assert _has_problem(result, side, f"missing source file: {_N1A_ROOTS_REL}"), result["integrity_problems"]
    _n12_check(result, verified, verdict)


def test_n1a12_t33_empty_roots_behave_as_before(tmp_path: Path):
    rules = _n1a_rules()
    response = {"state_path": "/instance/a/state.json", "tmp": "/tmp/x-a/t"}
    assert normalize_response(response, rules=rules, instance_root="/instance/a", roots=()) == {
        "state_path": "<ROOT>/state.json", "tmp": "/tmp/x-a/t",
    }

    def argv(inst: str) -> list[str]:
        return ["serialwrap", f"--endpoint={inst}/run/serialwrapd.sock", "session", "list"]

    result = _n12_run(
        tmp_path, [], [],
        a_argv=argv("/instance/a"), b_argv=argv("/instance/b"),
        a_response={"ok": True, "state_path": "/instance/a/state.json", "tmp": "/tmp/x-a/t"},
        b_response={"ok": True, "state_path": "/instance/b/state.json", "tmp": "/tmp/x-b/t"},
    )
    # roots: []：沒有問題；推導根照舊替換成 <ROOT>；未宣告的暫存路徑差異照原判核實（N1a-11）。
    assert result["integrity"] == {"a": True, "b": True}, result["integrity_problems"]
    _n12_check(result, [True], _N12_FAIL, ["call[0].tmp"])


# ---------------------------------------------------------------------------
# N1a-12 補強（情況表以外，突變檢查找出的缺口）：規則 5 的遮罩比較與規則 1、3 的邊角。
# ---------------------------------------------------------------------------


@pytest.mark.parametrize(
    "a_value, b_value, verified, verdict",
    [
        pytest.param("READY /tmp/x-a/f", "READY /tmp/x-b/g", [False], _N1A_INFRA, id="same-text-before-root"),
        pytest.param("READY /tmp/x-a/f", "DETACHED /tmp/x-b/f", [True], _N12_FAIL, id="different-text-before-root"),
    ],
)
def test_n1a12_extra_both_sides_truncated_need_same_text_before_root(
    tmp_path: Path, a_value, b_value, verified, verdict,
):
    # A 的 basetemp 因對側 `/tmp` 被拒收而不可信；兩側都命中不可信字面值而截斷：截斷前的部分必須完全相同。
    result = _n12_run(tmp_path, [("basetemp", "/tmp/x-a")], [("basetemp", "/tmp")], a_value, b_value)
    _n12_check(result, verified, verdict)


def test_n1a12_extra_both_sides_truncated_option_name_difference_is_independent(tmp_path: Path):
    result = _n12_run(
        tmp_path, [("basetemp", "/tmp/x-a")], [("basetemp", "/tmp")],
        a_argv=["serialwrap", "session", "attach", "--config=/tmp/x-a/f"],
        b_argv=["serialwrap", "session", "attach", "--out=/tmp/x-b/f"],
        a_response={"ok": True}, b_response={"ok": True},
    )
    assert [row["kind"] for row in result["differences"]] == ["argv"]
    _n12_check(result, [True], _N12_FAIL)


def test_n1a12_extra_relative_invalid_root_is_not_an_untrusted_literal(tmp_path: Path):
    # A 的 basetemp 是相對路徑（不合法）：不收進不可信集合，所以 `READY` 不會被當成根而截斷。
    # B 的 `/tmp/x-b` 是不可信字面值（A 的 basetemp 不合法，B 的 basetemp 也不可信），單側截斷後 `READY` 不接 `<ROOT`／斜線。
    result = _n12_run(tmp_path, [("basetemp", "READY")], [("basetemp", "/tmp/x-b")], "READY", "/tmp/x-b/f")
    _n12_check(result, [True], _N12_FAIL)


@pytest.mark.parametrize(
    "document",
    [
        pytest.param({"schema_version": "stage3-instance-roots.v0", "roots": []}, id="schema-version"),
        pytest.param({"schema_version": "stage3-instance-roots.v1", "roots": {}}, id="roots-not-list"),
    ],
)
def test_n1a12_extra_invalid_document_schema_makes_the_side_unknown(tmp_path: Path, document: dict):
    case_id = "n1a12-case"
    a_dir, b_dir = _n1a_pair(
        tmp_path, case_id, a_roots=[("basetemp", "/tmp/x-a")], b_roots=[],
        a_calls=[_call(["serialwrap", "session", "list"], {"ok": True, "v": "/dev/serial/by-id/usb-A"})],
        b_calls=[_call(["serialwrap", "session", "list"], {"ok": True, "v": "/dev/serial/by-id/usb-B"})],
    )
    roots_file = fakes.source_path(b_dir, case_id, "contract-blackbox", 1, _N1A_ROOTS_REL)
    raw = fakes._json_bytes(document)
    roots_file.write_bytes(raw)
    envelope_path = roots_file.parent.parent / "runner-observation.json"
    envelope = fakes.read_json(envelope_path)
    for row in envelope["source_files"]:
        if row["path"] == _N1A_ROOTS_REL:
            row["sha256"] = fakes._sha256(raw)
    envelope_path.write_bytes(fakes._json_bytes(envelope))

    result = _diff(a_dir, b_dir, {case_id})

    assert _has_problem(result, "b", f"invalid instance roots document: {_N1A_ROOTS_REL}"), result["integrity_problems"]
    # B 未知：它含 `/` 的字串都可能是根，所以 by-id 路徑差異與根有關（若 B 被當成「已知、沒有根」就會核實成 FAIL）。
    _n12_check(result, [False], _N1A_INFRA)


def test_n1a12_extra_one_side_truncated_other_side_must_start_with_the_text_before_root(tmp_path: Path):
    # A 在根之前有 `ab `，B 在根之前是 `xy `：另一側的遮罩字串必須「以 p 開頭」，只在同一偏移之後接 `<ROOT` 不算與根有關。
    result = _n12_run(tmp_path, _N12_ROOTS_A, _N12_ROOTS_B, "ab /tmp/x-a-iso/f", "xy /tmp/x-b/f")
    _n12_check(result, [True], _N12_FAIL)


def test_n1a12_extra_duplicate_path_makes_both_labels_untrusted(tmp_path: Path):
    # A 的兩個 label 共用同一個 path：兩項都不可信（連帶對側同 label 也不可信），值不被替換，兩側都命中不可信根而截斷。
    result = _n12_run(
        tmp_path, [("one", "/tmp/dup-a"), ("two", "/tmp/dup-a")], [("one", "/tmp/dup-b1"), ("two", "/tmp/dup-b2")],
        "/tmp/dup-a/f", "/tmp/dup-b1/f",
    )
    _n12_check(result, [False], _N1A_INFRA, ["call[0].v"])


@pytest.mark.parametrize(
    "a_response, b_response, a_argv, b_argv, a_rc, b_rc",
    [
        pytest.param(
            {"p": "/tmp/x-a-iso/f", "state": "READY", "mode": "a"},
            {"p": "/tmp/x-b/f", "state": "DETACHED", "mode": "b"},
            None, None, 0, 0, id="two-independent-value-fields-and-one-root-related",
        ),
        pytest.param(
            {"state": "READY"}, {"state": "DETACHED"},
            ["serialwrap", "session", "attach", "--selector", "COM0"],
            ["serialwrap", "session", "attach", "--selector", "COM1"], 0, 0, id="independent-argv-and-independent-value",
        ),
        pytest.param(
            {"state": "READY"}, {"state": "DETACHED"}, None, None, 0, 1, id="independent-rc-and-independent-value",
        ),
    ],
)
def test_n1a12_extra_several_independent_differences_report_one_verified_row(
    tmp_path: Path, a_response, b_response, a_argv, b_argv, a_rc, b_rc,
):
    # N1a-12 第 7 點：同一呼叫「只要有一處獨立差異，就回報一筆 verified 差異」。
    case_id = "n1a12-case"
    default_argv = ["serialwrap", "session", "list"]
    a_dir, b_dir = _n1a_pair(
        tmp_path, case_id, a_roots=_N12_ROOTS_A, b_roots=_N12_ROOTS_B,
        a_calls=[_call(a_argv or default_argv, {"ok": True, **a_response}, rc=a_rc)],
        b_calls=[_call(b_argv or default_argv, {"ok": True, **b_response}, rc=b_rc)],
    )
    result = _diff(a_dir, b_dir, {case_id})
    _n12_check(result, [True], _N12_FAIL)


@pytest.mark.parametrize(
    "a_response, b_response",
    [
        pytest.param({"p": "/tmp/x-a-iso/f"}, {"q": "/tmp/x-b/f"}, id="key-sets-differ"),
        pytest.param({"p": "/tmp/x-a-iso/f"}, {"p": {"k": "/tmp/x-b/f"}}, id="string-versus-object"),
        pytest.param({"p": "/tmp/x-a-iso/f"}, {"p": 5}, id="string-versus-number"),
    ],
)
def test_n1a12_extra_key_set_and_type_differences_are_structural(tmp_path: Path, a_response, b_response):
    result = _n12_run(
        tmp_path, _N12_ROOTS_A, _N12_ROOTS_B,
        a_response={"ok": True, **a_response}, b_response={"ok": True, **b_response},
    )
    _n12_check(result, [True], _N12_FAIL)


# ---------------------------------------------------------------------------
# N1a-12 補充二（編排者裁決 2026-12-17 晚）：情況表 T34～T38，每列一支測試（T36 兩個子案參數化）。
# 共同前提與斷言同 T1～T33：只用 ``diff_l15`` 與 ``ab_verdict.combine``，斷言 ``differences[*].verified`` 與
# verdict／reason code。
# ---------------------------------------------------------------------------


def test_n1a12_t34_untrusted_root_discards_text_after_it_even_with_more_paths(tmp_path: Path):
    # 不可信根（A 的 iso-0）之後的尾段全部捨棄，包含尾段裡另一個含 ``/`` 的 by-id 路徑；
    # 根證據不可信時無法對齊根之後的文字，這一次的差異報成未核實（不是 FAIL）。
    result = _n12_run(
        tmp_path, _N12_ROOTS_A, _N12_ROOTS_B,
        "/tmp/x-a-iso/f device=/dev/serial/by-id/usb-A", "/tmp/x-b/f device=/dev/serial/by-id/usb-B",
    )
    for side in ("a", "b"):
        assert _has_problem(result, side, "instance root labels differ: n1a12-case"), result["integrity_problems"]
    _n12_check(result, [False], _N1A_INFRA, ["call[0].v"])


def test_n1a12_t35_unknown_side_makes_path_difference_root_related(tmp_path: Path):
    # B 的 roots 文件缺少（未知側）：含 ``/`` 的值都可能是根，路徑型差異算與根有關，未核實；B 另報缺檔。
    result = _n12_run(
        tmp_path, [("basetemp", "/tmp/x-a")], None,
        "/dev/serial/by-id/usb-A", "/dev/serial/by-id/usb-B",
    )
    assert _has_problem(result, "b", f"missing source file: {_N1A_ROOTS_REL}"), result["integrity_problems"]
    assert result["integrity"]["b"] is False
    _n12_check(result, [False], _N1A_INFRA, ["call[0].v"])


@pytest.mark.parametrize(
    "a_value, b_value",
    [
        pytest.param("C:\\w\\a\\log", "C:\\w\\b\\log", id="drive-path-at-string-start"),
        pytest.param("id=C:\\w\\a\\log", "id=C:\\w\\b\\log", id="drive-path-after-text"),
    ],
)
def test_n1a12_t36_unknown_side_cuts_at_drive_letter_of_first_absolute_path(tmp_path: Path, a_value, b_value):
    # 未知側（B 缺 roots 文件）的截斷點是「第一個絕對路徑的起點」：Windows 路徑截在磁碟機字母上，
    # 才會和已知側 A 命中不可信根 ``C:\w\a`` 的截斷點對齊；截在第一個反斜線會多留下 ``C:``，兩側截斷前的部分不同。
    result = _n12_run(
        tmp_path, [("basetemp", "C:\\w\\a")], None, a_value, b_value, runner="windows-native",
    )
    assert _has_problem(result, "b", f"missing source file: {_N1A_ROOTS_REL}"), result["integrity_problems"]
    _n12_check(result, [False], _N1A_INFRA, ["call[0].v"])


def test_n1a12_t37_invalid_root_trailing_separator_is_stripped_in_untrusted_literal(tmp_path: Path):
    # A 的 junk 根帶尾端分隔符（不合法），建立不可信字面值時先去掉結尾的 ``/``：
    # 否則 ``/tmp/x-a-j/`` 後面緊接 ``l`` 不成立右邊界，值不被截斷，兩側文字變成獨立差異。
    result = _n12_run(
        tmp_path, [("basetemp", "/tmp/x-a"), ("junk", "/tmp/x-a-j/")], [("basetemp", "/tmp/x-b")],
        "/tmp/x-a-j/log", "/tmp/x-b/log",
    )
    assert _has_problem(result, "a", "instance root invalid: junk"), result["integrity_problems"]
    _n12_check(result, [False], _N1A_INFRA, ["call[0].v"])


def test_n1a12_t38_root_related_argv_difference_counts_as_equal_for_g2(tmp_path: Path):
    # argv 只有與根有關的差異（``--config`` 的值落在不可信根上）時，G2 判斷 argv 相等，照常套用：
    # ``added`` 的值只有順序不同，排序後相同，不另列差異；只剩那筆未核實的 argv 差異。
    result = _n12_run(
        tmp_path, _N12_ROOTS_A, _N12_ROOTS_B,
        a_argv=["serialwrap", "event", "reload", "--config=/tmp/x-a-iso/c.yaml"],
        b_argv=["serialwrap", "event", "reload", "--config=/tmp/x-b/c.yaml"],
        a_response={"ok": True, "added": ["alpha", "beta"]},
        b_response={"ok": True, "added": ["beta", "alpha"]},
    )
    assert [row["kind"] for row in result["differences"]] == ["argv"], result["differences"]
    _n12_check(result, [False], _N1A_INFRA, ["call[0].argv"])


# ---------------------------------------------------------------------------
# N1a-12 補充二的表外補強：第 3 點的例外（去掉結尾分隔符後成為空字串或只剩 ``X:`` 時保留原值）。
# 表列 T37 只涵蓋一般情形；這兩個子案守住例外，改成「一律去掉」會讓 ``/`` 變成空字串、``C:\`` 變成 ``C:``。
# ---------------------------------------------------------------------------


@pytest.mark.parametrize(
    "a_roots, b_roots, a_value, b_value, runner",
    [
        pytest.param(
            [("basetemp", "/tmp/x-a"), ("wide", "/")], [("basetemp", "/tmp/x-b")],
            "READY /x", "READY /y", "contract-blackbox", id="posix-root-slash-keeps-original",
        ),
        pytest.param(
            [("basetemp", "C:\\w\\a"), ("wide", "C:\\")], [("basetemp", "C:\\w\\b")],
            "C:\\x\\a", "C:\\w\\b\\log", "windows-native", id="drive-root-keeps-original",
        ),
    ],
)
def test_n1a12_extra_untrusted_literal_keeps_original_when_stripping_would_leave_nothing(
    tmp_path: Path, a_roots, b_roots, a_value, b_value, runner,
):
    # ``/``、``C:\`` 只在後面緊接分隔符或字串結尾時才算出現；值裡沒有這種出現，所以 A 不截斷，與 B 的可信根占位符對不上就是獨立差異。
    # 若改成「一律去掉結尾分隔符」，``C:`` 會在 ``C:\x\a`` 命中而截斷，被誤判成與根有關（posix 子案同理）。
    result = _n12_run(tmp_path, a_roots, b_roots, a_value, b_value, runner=runner)
    assert _has_problem(result, "a", "instance root invalid: wide"), result["integrity_problems"]
    _n12_check(result, [True], _N12_FAIL, ["call[0].v"])


# ---------------------------------------------------------------------------
# N1a-12 補充三（編排者裁決 2026-12-17 晚，n1a-fix2 審查後）：情況表 T39（三個子案參數化）。
# 磁碟機字母要符合規則 4 的左邊界（字串開頭，或前一個字元不屬於 ``[A-Za-z0-9._-]``）才算絕對路徑的起點；
# 否則 ``X:`` 只是一般文字。共同前提與斷言同 T1～T38。
# ---------------------------------------------------------------------------


@pytest.mark.parametrize(
    "a_roots, runner, a_value, b_value",
    [
        pytest.param(
            [("basetemp", "/tmp/x-a")], "contract-blackbox", "file:/tmp/x-a/log", "file:/tmp/x-b/log",
            id="file-scheme-colon-slash-is-not-a-drive",
        ),
        pytest.param(
            [("basetemp", "C:\\w\\a")], "windows-native", "C:\\w\\a\\log", "C:\\w\\b\\log",
            id="drive-path-at-string-start-keeps-t36",
        ),
        pytest.param(
            [("basetemp", "/tmp/x-a")], "contract-blackbox", "C:\\w\\a\\log", "C:\\w\\b\\log",
            id="only-unknown-side-cuts-at-drive-path",
        ),
    ],
)
def test_n1a12_t39_drive_letter_needs_left_boundary_to_start_an_absolute_path(
    tmp_path: Path, a_roots, runner, a_value, b_value,
):
    # 三個子案共同：B 的 roots 文件缺少（未知側），差異只在根底下的路徑，應為未核實（INFRA），不是 FAIL。
    # 子案一：``file:/`` 的 ``e:/`` 前一個字元是 ``l``，不符合左邊界，``e:`` 只是一般文字，B 要截在其後的第一個 ``/``，
    #         才會和 A 命中不可信根 ``/tmp/x-a`` 的截斷點（``file:`` 之後）對齊。
    # 子案二：T36 維持；``C:\`` 在字串開頭，符合左邊界。
    # 子案三：A 沒有命中任何根、不截斷，只有 B 在開頭的磁碟機路徑截斷；p 為空字串，A 的遮罩字串在 p 之後接的是符合左邊界的 ``C:\``。
    result = _n12_run(tmp_path, a_roots, None, a_value, b_value, runner=runner)
    assert _has_problem(result, "b", f"missing source file: {_N1A_ROOTS_REL}"), result["integrity_problems"]
    _n12_check(result, [False], _N1A_INFRA, ["call[0].v"])


def test_n1a12_extra_single_side_cut_does_not_treat_drive_without_left_boundary_as_a_path(tmp_path: Path):
    # 表外補強：單側截斷條件的「p 之後緊接 X:\」同樣要符合左邊界。B（未知側）在第一個 ``/`` 截斷，p＝``file``；
    # A（已知、沒有命中任何根）的遮罩字串在 p 之後接 ``C:\``，但 ``C`` 前一個字元是 ``e``，不符合左邊界，不算路徑起點。
    # 所以這是一般文字的差異，維持 verified／FAIL；若實作把比較字串切掉 p 再比對，這支會變成未核實而轉紅。
    result = _n12_run(tmp_path, [("basetemp", "/tmp/x-a")], None, "fileC:\\x\\log", "file/x/log")
    assert _has_problem(result, "b", f"missing source file: {_N1A_ROOTS_REL}"), result["integrity_problems"]
    _n12_check(result, [True], _N12_FAIL, ["call[0].v"])


# ---------------------------------------------------------------------------
# Stage 3 N1b-1a：規則套用、只比通過與否、逾時列與 NA 比較器
# （design-newwork §3.3～§3.6、§4.2～§4.4；編排者裁定 2026-12-12 第 1、2、5 項）
#
# 本段只用公開介面與設計文件明定的介面：
# - ``diff_l15``（含 NA-13 新增的 keyword-only ``mode``）、``load_rules``、``ab_verdict.combine``；
# - 規則檔鍵：``mappings`` 的新 ``apply_to``（R-M2）、``argv_value_options``（R-M4）、``value_transforms``（R-M5）、
#   ``identity_values``（R-M6）、``l15_case_scope``（§3.4、§4.1）；
# - 輸出鍵：``verdict_only_cases``（V-5）、``not_applicable``（NA-9）、``mode``（NA-13）；
# - 字串：R-M8 (a)、U-27、V-2、T-3、NA-1～NA-8 與 NA-13 的原文。
#
# 判別條件（避免「現況不寫實作也會綠」）：現行比較器本來就會得到相同結果的列（null 對值本來就不同、未知鍵本來就
# 拒收、零觀測本來就記 missing、B FAIL 本來就是產品 FAIL…），都先放一個需要新功能才會成立的正向前提，再斷言本列的期望。
#
# 範圍：``verdict_only_observed``（§3.4.1，VO-1～VO-6）依編排者裁定第 1 項延到 N1b-2，本段的規則檔一律不放這個鍵；
# 欄位層級（§3.1、§3.2 的 ``CaseChanges``／``ab_fields``）屬 N1b-1b，本段只有 F-14 的 2 列；adapter 端（§4.4 的 BB 列）屬 N3。
# 「D＋V」列只寫一支測試，放在本檔，同時斷言 diff 輸出與 ``ab_verdict.combine``（比照 N1a 的 ``_n1a_verdict``）。
# ---------------------------------------------------------------------------

# 擁有者具名清單：12-11 裁決第 3、4 項；12-12 裁決第 2 項（a_side 加入 #54、#56）；12-12「零 CLI 具名清單增列一案」。
_N1B_VERDICT_ONLY = (
    "p7-latency-noise-login-with-delay-and-noise",
    "s24-flash-baud-mirror",
    "s24-flash-holder-gone",
    "s24-flash-silent-unbridged",
    "s24-flash-sync-replay",
    "s24-xfer-abort-on-release",
    "s24-xfer-session-gates",
)
_N1B_A_SIDE = (
    "p7-invariants-login-bytes-not-interleaved-with-agent-or-human",
    "p7-invariants-release-during-login-waits-for-handle-close",
    "p7-selftest-recover-recover-force-on-ready-runs-keys-first",
    "p7-selftest-recover-recover-force-timeout-attached",
    "p7-selftest-recover-selftest-classifications",
    "sc30-quiet-mid-login-aborts",
    "sc28-console-backend-env",
    "sc31-console-stale-context-rust",
)
_N1B_BOTH_SIDES = ("p7-invariants-evidence-insufficient-is-not-pass",)
_N1B_DECISION_REF = (
    "rulings/s3.md 2026-12-11「5B-2 實測後的四項擁有者裁決」；2026-12-12 裁決第 2 項（a_side 加入 #54、#56）；"
    "2026-12-12「零 CLI 具名清單增列一案」"
)
_N1B_VO_CASE = "s24-flash-baud-mirror"
_N1B_A_SIDE_CASE = _N1B_A_SIDE[0]
_N1B_BOTH_CASE = _N1B_BOTH_SIDES[0]
_N1B_UNLISTED_CASE = "n1b1a-unlisted-case"
_N1B_INFRA = ("INFRA_ERROR", "HARNESS_COMPARATOR_ERROR")
_N1B_KEEP = object()
_N1B_LIST = ["serialwrap", "session", "list"]
_N1B_TAIL_RAW = ["serialwrap", "log", "tail-raw", "--selector", "COM0"]
_N1B_NONCE_RULES = {
    "value_transforms": [{"name": "wal_ready_nonce", "field": "payload_b64", "commands": [["log", "tail-raw"]]}],
}
_N1B_HUMAN_RULES = {
    "value_transforms": [{"name": "human_source_client", "field": "source", "commands": [["log", "tail-raw"]]}],
}


def _n1b_scope(*, verdict_only=None, a_side=None, both_sides=None) -> dict:
    """測試用的 ``l15_case_scope``：預設等於擁有者具名清單（不含已延到 N1b-2 的 ``verdict_only_observed``）。"""
    return {
        "decision_ref": _N1B_DECISION_REF,
        "verdict_only": list(_N1B_VERDICT_ONLY if verdict_only is None else verdict_only),
        "not_applicable": {
            "a_side": list(_N1B_A_SIDE if a_side is None else a_side),
            "both_sides": list(_N1B_BOTH_SIDES if both_sides is None else both_sides),
        },
    }


def _n1b_rules_file(path: Path, *, scope=_N1B_KEEP, mappings=(), **keys) -> Path:
    """以 repo 規則檔為底寫暫存規則檔。

    - ``scope``：預設沿用 repo 檔現有的 ``l15_case_scope``（有就留、沒有就不加）；傳入值則替換成該值。
    - ``mappings``：追加在既有 mappings 之後，既有映射不改（比照檔頭「只追加」）。
    - 其他 keyword：設為頂層鍵（例如 ``value_transforms``、``argv_value_options``、``identity_values``、未知鍵）。
    B11 段原樣保留。
    """
    rules = yaml.safe_load(RULES_PATH.read_bytes())
    if scope is not _N1B_KEEP:
        rules["l15_case_scope"] = scope
    if mappings:
        rules["mappings"] = [*rules["mappings"], *mappings]
    rules.update(keys)
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_bytes(yaml.safe_dump(rules, allow_unicode=True, sort_keys=False).encode("utf-8"))
    return path


def _n1b_mapping(field: str, apply_to: str, placeholder: str, *, consistent: bool = False) -> dict:
    mapping = {
        "field": field, "kind": "key", "apply_to": apply_to, "placeholder": placeholder,
        "reason": "N1b-1a 紅燈測試用的映射",
    }
    if consistent:
        mapping["consistent"] = True
    return mapping


def _n1b_diff(a_dir: Path, b_dir: Path, required: set[str], *, rules_path: Path = RULES_PATH,
              registered=None, case_changes=None, **kwargs):
    return diff_l15(
        a_dir,
        b_dir,
        registered=registered or {},
        case_changes=case_changes or {},
        required_case_ids=required,
        rules_path=rules_path,
        **kwargs,
    )


def _n1b_combine(result, *, a_status: str = "PASS", b_status: str = "PASS", registered=None):
    from tools.stage3 import ab_verdict

    return ab_verdict.combine("l1.5", a_status=a_status, b_status=b_status, diff=result, registered=registered or {})


def _n1b_run(report_dir: Path, case_id: str, side: str, *, calls, **kwargs) -> Path:
    return fakes.write_run(report_dir, case_id, side=side, runner="contract-blackbox", calls=calls, **kwargs)


def _n1b_pair(base: Path, case_id: str, *, a_calls, b_calls, a_kwargs=None, b_kwargs=None):
    a_dir = base / "a"
    b_dir = base / "b"
    _n1b_run(a_dir, case_id, "a", calls=a_calls, **(a_kwargs or {}))
    _n1b_run(b_dir, case_id, "b", calls=b_calls, **(b_kwargs or {}))
    return a_dir, b_dir


# D-PR1（Stage 3 機制設計 r4 §5）：l15_case_scope 已遷移到處置表。本區段原依規則檔清單的測試改以處置表（DP-7）
# 與 v2 NA 紀錄（DP-6）表達同一情境，斷言不變：清單名 a_side／both_sides 對應處置碼 NA_A／NA_BOTH；
# 「listed not-applicable case executed」由 DP-10 反向守門的 ``disposition violated: <side> <case> executed`` 取代；
# 鎖外的替身案 ``_N1B_UNLISTED_CASE`` 在處置模式下改用處置表的 FULL 案（DP-2：required 必須落在該出口的處置子集）。
_N1B_CODE = {"a_side": "NA_A", "both_sides": "NA_BOTH"}
_N1B_FULL_CASE = "p7-login-creds-fixed-then-attach-ready"


def _n1b_table(tmp_path: Path, overrides=None):
    """與 D-PR1 段相同的合成處置表（非 FULL 為 D-PR1 的 19 列）。"""
    return _dpr1_table(tmp_path, overrides)


def _n1b_ddiff(a_dir: Path, b_dir: Path, required: set[str], table, **kwargs):
    return _n1b_diff(a_dir, b_dir, required, disposition=table, exit_id=fd.LINUX_L15, platform="linux", **kwargs)


def _n1b_na2(report_dir: Path, case_id: str, table, list_name: str, *, record_overrides=None,
             not_applicable_overrides=None, extra_files=None) -> Path:
    """v2 NA 紀錄（處置碼由清單名對應）；三個 override 參數比照舊 ``write_not_applicable_run`` 產生不合法形狀。"""
    record = fd.na_record_v2(case_id, runner="contract-blackbox", disposition=_N1B_CODE[list_name],
                             disposition_sha256=table.sha256)
    if not_applicable_overrides:
        record["not_applicable"].update(not_applicable_overrides)
    if record_overrides:
        record.update(record_overrides)
    run_dir = fd.write_na_run_v2(report_dir, case_id, runner="contract-blackbox", disposition=_N1B_CODE[list_name],
                                 disposition_sha256=table.sha256, record_overrides=record)
    for rel, data in (extra_files or {}).items():
        target = run_dir / rel
        target.parent.mkdir(parents=True, exist_ok=True)
        target.write_bytes(data)
    return run_dir


def _n1b_problems(result) -> list[str]:
    return [str(item) for side in ("a", "b") for item in result["integrity_problems"][side]]


def _n1b_text(result, notes=()) -> str:
    """diff 輸出與 combine notes 的全文，供只規定「差異或原因字串」而未規定欄位的斷言搜尋。"""
    return json.dumps(result, ensure_ascii=False, sort_keys=True) + "\n" + "\n".join(str(note) for note in notes)


def _n1b_paths(result) -> list[str]:
    return [item["path"] for item in result["differences"]]


def _n1b_plain() -> dict:
    return _call(_N1B_LIST, {"ok": True, "sessions": []})


def _n1b_tail_raw(records) -> dict:
    records = list(records)
    return _call(_N1B_TAIL_RAW, {"ok": True, "records": records, "returned": len(records)})


def _n1b_nonce_payload(nonce: str, extra: str = "") -> bytes:
    return f"__READY__{nonce}{extra}\r\n".encode("ascii")


def _n1b_break(record: dict, damage: str) -> dict:
    """R-M8 (a) 的三種損壞：crc32 算錯、len 多 1、payload_b64 不是合法 base64。"""
    broken = dict(record)
    if damage == "crc32":
        broken["crc32"] = f"{int(record['crc32'], 16) ^ 0x1:08x}"
    elif damage == "len":
        broken["len"] = record["len"] + 1
    elif damage == "base64":
        broken["payload_b64"] = "!!not*base64!!"
    else:
        raise ValueError(damage)
    return broken


def _n1b_timeout_row(**overrides) -> dict:
    """§7.2 第 3 點的產生端逾時列；``overrides`` 用來造 T-4 的不合法形狀。"""
    row = {"argv": list(_N1B_LIST), "rc": None, "stdout": None, "timeout": True}
    row.update(overrides)
    return row


# --- §3.6「欄位層級」中屬 N1b-1a 的 F-14 兩列 ---------------------------------


@pytest.mark.parametrize("variant", ["transform_on_com", "new_mapping_on_source", "nonce_on_meta"])
def test_rules_reject_normalization_on_wal_fields(tmp_path: Path, variant: str):
    # F-14：WAL 記錄欄位（wal_record.schema.json properties 的 13 個鍵）上只允許既有映射 wall_ts／mono_ts_ns／cmd_id，
    # 以及 wal_ready_nonce→payload_b64、human_source_client→source；其他綁定在規則載入時以 _harness 中止。
    # 正向前提：同一種規則綁到合法欄位時必須能載入（現行比較器不認得 value_transforms，前提本身就會失敗）。
    tail_raw = [["log", "tail-raw"]]
    legal, illegal = {
        "transform_on_com": (
            {"value_transforms": [{"name": "embedded_decimal", "field": "hint"}]},
            {"value_transforms": [{"name": "embedded_decimal", "field": "com"}]},
        ),
        "new_mapping_on_source": (
            {"mappings": [_n1b_mapping("client_id", "non_null_string", "<CLIENT_ID:n>", consistent=True)]},
            {"mappings": [_n1b_mapping("source", "non_null_string", "<SOURCE>")]},
        ),
        "nonce_on_meta": (
            {"value_transforms": [{"name": "wal_ready_nonce", "field": "payload_b64", "commands": tail_raw}]},
            {"value_transforms": [{"name": "wal_ready_nonce", "field": "meta", "commands": tail_raw}]},
        ),
    }[variant]

    load_rules(_n1b_rules_file(tmp_path / "legal.yaml", **legal))
    with pytest.raises(HarnessError) as excinfo:
        load_rules(_n1b_rules_file(tmp_path / "illegal.yaml", **illegal))
    assert excinfo.value.code == "HARNESS_COMPARATOR_ERROR"


@pytest.mark.parametrize(
    ("a_source", "kept"),
    [
        pytest.param("human:abc", True, id="short_id"),
        pytest.param("human:hunter2-secret", True, id="secret_text"),
        pytest.param("human:0123456789ab", False, id="valid"),
    ],
)
def test_human_source_client_only_product_format(tmp_path: Path, a_source: str, kept: bool):
    # F-14：human_source_client 只在值完全符合 ^human:[0-9a-f]{12}$ 時轉換，其他值不轉換、照常比較。
    # 第 0 筆兩側都是合法、不同的 12 位十六進位 id，轉換後必須相等（正向前提；現行沒有轉換，會在第 0 筆就報差異）。
    # 第 1 筆 A 為本列的值、B 為另一個合法 id；兩側依首次出現順序編號，所以合法時第 1 筆也相等。
    case_id = "n1b1a-human-source-format"
    rules_path = _n1b_rules_file(tmp_path / "rules.yaml", **_N1B_HUMAN_RULES)
    a_dir, b_dir = _n1b_pair(
        tmp_path,
        case_id,
        a_calls=[_n1b_tail_raw([wal_record(1, source="human:1111111111aa"), wal_record(2, source=a_source)])],
        b_calls=[_n1b_tail_raw([wal_record(1, source="human:2222222222bb"), wal_record(2, source="human:3333333333cc")])],
    )

    result = _n1b_diff(a_dir, b_dir, {case_id}, rules_path=rules_path)

    assert result["integrity"] == {"a": True, "b": True}, result["integrity_problems"]
    assert _n1b_paths(result) == (["call[0].records.1.source"] if kept else [])


# --- §3.6「規則套用（R）」 ------------------------------------------------------


def test_existing_mappings_applied(tmp_path: Path):
    # R-M1：套用既有 mappings（``*_at`` 後綴、mono_ts_ns、interactive_id（consistent）、vtty），兩側值不同也沒有差異。
    # §3.3 末尾：non_null_int 是否排除 bool 由本列釘住——true 對 false 不得被映射抹平。
    def response(ts, mono, interactive, vtty):
        return {"ok": True, "sessions": [{
            "com": "COM0", "last_probe_done_at": ts, "mono_ts_ns": mono, "interactive_id": interactive, "vtty": vtty,
        }]}

    case_id = "n1b1a-existing-mappings"
    a_dir, b_dir = _n1b_pair(
        tmp_path / "values",
        case_id,
        a_calls=[_call(_N1B_LIST, response("2026-12-11T10:00:00+00:00", 1_000, "ia-a1", "/dev/pts/3"))],
        b_calls=[_call(_N1B_LIST, response("2026-12-11T10:00:07+00:00", 9_999_999, "ia-b7", "/dev/pts/9"))],
    )
    result = _n1b_diff(a_dir, b_dir, {case_id})
    assert result["integrity"] == {"a": True, "b": True}, result["integrity_problems"]
    assert result["differences"] == []

    bool_case = "n1b1a-existing-mappings-bool"
    a_dir, b_dir = _n1b_pair(
        tmp_path / "bool",
        bool_case,
        a_calls=[_call(_N1B_LIST, {"ok": True, "mono_ts_ns": True})],
        b_calls=[_call(_N1B_LIST, {"ok": True, "mono_ts_ns": False})],
    )
    result = _n1b_diff(a_dir, b_dir, {bool_case})
    assert _n1b_paths(result) == ["call[0].mono_ts_ns"]


def test_mappings_keep_null_vs_value(tmp_path: Path):
    # 檔頭原則（ab_normalization.yaml 的 apply_to 說明）：值為 null 時保留原值；一邊 null、一邊有值仍是差異。
    # 正向前提：第 0 筆兩側都是不同的非 null 值，套用映射後必須相等（現行沒有套用 mappings，前提就會失敗）。
    # 第 1 筆 A 全為 null，B 沿用第 0 筆的值（interactive_id 是 consistent，沿用同一值才不會混入編號不同的差異）。
    case_id = "n1b1a-null-vs-value"
    fields = ("interactive_id", "last_probe_done_at", "mono_ts_ns", "vtty")
    a_values = {"interactive_id": "ia-a1", "last_probe_done_at": "2026-12-11T10:00:00+00:00",
                "mono_ts_ns": 1_000, "vtty": "/dev/pts/3"}
    b_values = {"interactive_id": "ia-b7", "last_probe_done_at": "2026-12-11T10:00:07+00:00",
                "mono_ts_ns": 9_999_999, "vtty": "/dev/pts/9"}
    a_dir, b_dir = _n1b_pair(
        tmp_path,
        case_id,
        a_calls=[_call(_N1B_LIST, {"ok": True, **a_values}), _call(_N1B_LIST, {"ok": True, **{f: None for f in fields}})],
        b_calls=[_call(_N1B_LIST, {"ok": True, **b_values}), _call(_N1B_LIST, {"ok": True, **b_values})],
    )

    result = _n1b_diff(a_dir, b_dir, {case_id})

    assert result["integrity"] == {"a": True, "b": True}, result["integrity_problems"]
    assert sorted(_n1b_paths(result)) == [f"call[1].{field}" for field in fields]
    assert all(item["kind"] == "value" for item in result["differences"])


def test_non_null_number_mapping(tmp_path: Path):
    # R-M2 non_null_number：JSON 數字（不含 bool）換成占位符；null 對數值保留差異。
    case_id = "n1b1a-non-null-number"
    rules_path = _n1b_rules_file(
        tmp_path / "rules.yaml", mappings=[_n1b_mapping("last_tx_age_s", "non_null_number", "<AGE_S>")],
    )

    def call(value):
        return _call(_N1B_LIST, {"ok": True, "last_tx_age_s": value})

    a_dir, b_dir = _n1b_pair(
        tmp_path, case_id, a_calls=[call(1.5), call(None), call(True)], b_calls=[call(2.0), call(1.5), call(1.5)],
    )

    result = _n1b_diff(a_dir, b_dir, {case_id}, rules_path=rules_path)

    assert result["integrity"] == {"a": True, "b": True}, result["integrity_problems"]
    assert _n1b_paths(result) == ["call[1].last_tx_age_s", "call[2].last_tx_age_s"]


def test_consistent_mapping_preserves_relation(tmp_path: Path):
    # R-M3：consistent 映射依「首次出現順序」在同一 run 內編號，保留「是否同一 ID」的關係（以既有的 interactive_id）。
    # 計數器以 run 為單位，兩組分在不同案、不同報告目錄。
    def response(ids):
        return {"ok": True, "leases": [{"interactive_id": item} for item in ids]}

    same = "n1b1a-consistent-same-relation"
    a_dir, b_dir = _n1b_pair(
        tmp_path / "same", same,
        a_calls=[_call(_N1B_LIST, response(["x", "x", "y"]))],
        b_calls=[_call(_N1B_LIST, response(["p", "p", "q"]))],
    )
    assert _n1b_diff(a_dir, b_dir, {same})["differences"] == []

    broken = "n1b1a-consistent-broken-relation"
    a_dir, b_dir = _n1b_pair(
        tmp_path / "broken", broken,
        a_calls=[_call(_N1B_LIST, response(["x", "x"]))],
        b_calls=[_call(_N1B_LIST, response(["p", "q"]))],
    )
    assert _n1b_paths(_n1b_diff(a_dir, b_dir, {broken})) == ["call[0].leases.1.interactive_id"]


def test_int_list_elements_mapping(tmp_path: Path):
    # R-M2 int_list_elements：整數清單逐元素替換；清單長度照常比較。
    case_id = "n1b1a-int-list-elements"
    rules_path = _n1b_rules_file(tmp_path / "rules.yaml", mappings=[_n1b_mapping("pids", "int_list_elements", "<PID>")])

    def call(pids):
        return _call(_N1B_LIST, {"ok": True, "pids": pids})

    a_dir, b_dir = _n1b_pair(tmp_path, case_id, a_calls=[call([11, 12]), call([11])], b_calls=[call([21, 22]), call([21, 22])])

    result = _n1b_diff(a_dir, b_dir, {case_id}, rules_path=rules_path)

    assert result["integrity"] == {"a": True, "b": True}, result["integrity_problems"]
    assert _n1b_paths(result) == ["call[1].pids"]


def test_argv_cmd_id_consistent_with_response(tmp_path: Path):
    # R-M3／R-M4（§11 U-19）：argv 的 ``--cmd-id`` 值與回應的 cmd_id 共用同一個 consistent 計數器；計數器在 cmd_id 依
    # volatile 刪除之前先登錄回應值。引用自己剛拿到的 id 時兩側相等；B 引用了不同的 id 時產生 argv 差異。
    rules_path = _n1b_rules_file(
        tmp_path / "rules.yaml",
        argv_value_options=[{"option": "--cmd-id", "placeholder": "<CMD_ID:n>", "consistent": True}],
    )

    def calls(returned: str, referenced: str) -> list[dict]:
        return [
            _call(["serialwrap", "command", "submit", "--selector", "COM0", "--cmd", "uname -a"],
                  {"ok": True, "cmd_id": returned}),
            _call(["serialwrap", "command", "get", "--cmd-id", referenced], {"ok": True, "state": "done"}),
        ]

    same = "n1b1a-cmd-id-same"
    a_dir, b_dir = _n1b_pair(tmp_path / "same", same, a_calls=calls("a1", "a1"), b_calls=calls("b1", "b1"))
    assert _n1b_diff(a_dir, b_dir, {same}, rules_path=rules_path)["differences"] == []

    wrong = "n1b1a-cmd-id-wrong-reference"
    a_dir, b_dir = _n1b_pair(tmp_path / "wrong", wrong, a_calls=calls("a1", "a1"), b_calls=calls("b1", "b9"))
    result = _n1b_diff(a_dir, b_dir, {wrong}, rules_path=rules_path)
    assert [(item["path"], item["kind"]) for item in result["differences"]] == [("call[1].argv", "argv")]


def test_value_transform_embedded_decimal(tmp_path: Path):
    # R-M5 embedded_decimal：綁定欄位的字串內，十進位數字換成 <NUM>；其他文字照常比較。
    case_id = "n1b1a-embedded-decimal"
    rules_path = _n1b_rules_file(tmp_path / "rules.yaml", value_transforms=[{"name": "embedded_decimal", "field": "hint"}])

    def call(text: str):
        return _call(_N1B_LIST, {"ok": True, "transport_health": {"hint": text}})

    a_dir, b_dir = _n1b_pair(
        tmp_path, case_id,
        a_calls=[call("零 RX 57.1 秒"), call("零 RX 3 秒")],
        b_calls=[call("零 RX 3 秒"), call("無 RX 3 秒")],
    )

    result = _n1b_diff(a_dir, b_dir, {case_id}, rules_path=rules_path)

    assert result["integrity"] == {"a": True, "b": True}, result["integrity_problems"]
    assert _n1b_paths(result) == ["call[1].transport_health.hint"]


def test_value_transform_log_filename_timestamp(tmp_path: Path):
    # R-M5 log_filename_timestamp：只認 ``_YYMMDD-HHMMSS.log`` 結尾；COM 名稱與目錄照常比較。
    case_id = "n1b1a-log-filename-timestamp"
    rules_path = _n1b_rules_file(
        tmp_path / "rules.yaml", value_transforms=[{"name": "log_filename_timestamp", "field": "log_path"}],
    )

    def call(path: str):
        return _call(_N1B_LIST, {"ok": True, "log_path": path})

    a_dir, b_dir = _n1b_pair(
        tmp_path, case_id,
        a_calls=[call("logs/COM0_261211-101010.log"), call("logs/COM0_261211-101010.log")],
        b_calls=[call("logs/COM0_261211-101011.log"), call("logs/COM1_261211-101010.log")],
    )

    result = _n1b_diff(a_dir, b_dir, {case_id}, rules_path=rules_path)

    assert result["integrity"] == {"a": True, "b": True}, result["integrity_problems"]
    assert _n1b_paths(result) == ["call[1].log_path"]


def test_value_transform_wal_ready_nonce(tmp_path: Path):
    # R-M5 wal_ready_nonce：該筆先通過 R-M8 (a)，再把解碼內容的 __READY__<hex> 換成 __READY__<NONCE>，crc32／len 換成占位符。
    # 兩側 nonce 長度不同（8 對 12 個十六進位字元），所以 len 與 crc32 都不同；兩側相等即證明兩者都已換成占位符。
    rules_path = _n1b_rules_file(tmp_path / "rules.yaml", **_N1B_NONCE_RULES)

    same = "n1b1a-nonce-only"
    a_dir, b_dir = _n1b_pair(
        tmp_path / "same", same,
        a_calls=[_n1b_tail_raw([wal_record(1, dir="RX", payload=_n1b_nonce_payload("0f1e2d3c"))])],
        b_calls=[_n1b_tail_raw([wal_record(1, dir="RX", payload=_n1b_nonce_payload("a1b2c3d4e5f6"))])],
    )
    result = _n1b_diff(a_dir, b_dir, {same}, rules_path=rules_path)
    assert result["integrity"] == {"a": True, "b": True}, result["integrity_problems"]
    assert result["differences"] == []

    other = "n1b1a-nonce-plus-text"
    a_dir, b_dir = _n1b_pair(
        tmp_path / "other", other,
        a_calls=[_n1b_tail_raw([wal_record(1, dir="RX", payload=_n1b_nonce_payload("0f1e2d3c"))])],
        b_calls=[_n1b_tail_raw([wal_record(1, dir="RX", payload=_n1b_nonce_payload("a1b2c3d4e5f6", " login-noise"))])],
    )
    result = _n1b_diff(a_dir, b_dir, {other}, rules_path=rules_path)
    assert result["differences"], "nonce 以外多了其他文字必須保留差異"
    assert all(path.startswith("call[0].records") for path in _n1b_paths(result)), _n1b_paths(result)


@pytest.mark.parametrize("damage", ["crc32", "len", "base64"])
def test_wal_integrity_checked_before_nonce_transform(tmp_path: Path, damage: str):
    # 審查 H2 反例（R-M8 (a)）：兩側 payload 只差 nonce，B 該筆的 crc32 算錯／len 多 1／payload_b64 不是合法 base64。
    # R-M8 在任何映射與具名轉換之前驗；不通過時該側記完整性問題、判 INFRA，該筆不轉換（若先轉換，crc32／len 會被
    # 占位符蓋掉，壞掉的位元組就會被當成相等而放行）。
    case_id = "n1b1a-integrity-before-nonce"
    rules_path = _n1b_rules_file(tmp_path / "rules.yaml", **_N1B_NONCE_RULES)
    good_b = wal_record(1, dir="RX", payload=_n1b_nonce_payload("a1b2c3d4e5f6"))
    a_dir, b_dir = _n1b_pair(
        tmp_path, case_id,
        a_calls=[_n1b_tail_raw([wal_record(1, dir="RX", payload=_n1b_nonce_payload("0f1e2d3c"))])],
        b_calls=[_n1b_tail_raw([_n1b_break(good_b, damage)])],
    )

    result = _n1b_diff(a_dir, b_dir, {case_id}, rules_path=rules_path)

    assert _has_problem(result, "b", f"wal record integrity: {case_id} call[0].records[0] {damage}"), (
        result["integrity_problems"]
    )
    assert result["integrity"]["b"] is False
    assert _n1b_combine(result)[:2] == _N1B_INFRA


def test_wal_integrity_applies_to_every_tail_raw_record(tmp_path: Path):
    # R-M8 (a) 對 log tail-raw 回應的每一筆記錄都驗，不只在 nonce 轉換時；這裡用 repo 規則檔（沒有任何具名轉換）。
    case_id = "n1b1a-integrity-plain-record"
    records = [wal_record(1, payload=b"uname -a\n"), wal_record(2, payload=b"ls\n")]
    a_dir, b_dir = _n1b_pair(
        tmp_path, case_id,
        a_calls=[_n1b_tail_raw(records)],
        b_calls=[_n1b_tail_raw([records[0], _n1b_break(records[1], "crc32")])],
    )

    result = _n1b_diff(a_dir, b_dir, {case_id})

    assert _has_problem(result, "b", f"wal record integrity: {case_id} call[0].records[1] crc32"), (
        result["integrity_problems"]
    )
    assert _n1b_combine(result)[:2] == _N1B_INFRA


def test_wal_integrity_a_side(tmp_path: Path):
    # R-M8 (a) 兩側都驗：錯誤出在 A 側時記 A 側完整性問題（位元組不可信，基準不可用），判 INFRA。
    case_id = "n1b1a-integrity-a-side"
    record = wal_record(1, payload=b"uname -a\n")
    a_dir, b_dir = _n1b_pair(
        tmp_path, case_id,
        a_calls=[_n1b_tail_raw([_n1b_break(record, "crc32")])],
        b_calls=[_n1b_tail_raw([record])],
    )

    result = _n1b_diff(a_dir, b_dir, {case_id})

    assert _has_problem(result, "a", f"wal record integrity: {case_id} call[0].records[0] crc32"), (
        result["integrity_problems"]
    )
    assert _n1b_combine(result)[:2] == _N1B_INFRA


def test_value_transform_human_source_client(tmp_path: Path):
    # R-M5 human_source_client：human:<id> 的 id 依 consistent 規則編號，兩側不同的產品 client id 視為相等。
    # 設計表此列的輸入寫 human:c1／human:z9，那是 F-14（只轉 ^human:[0-9a-f]{12}$）之前的簡寫，z9 也不是十六進位；
    # 照字面會與 test_human_source_client_only_product_format[short_id] 互相矛盾，這裡改用兩個不同的 12 位十六進位 id。
    case_id = "n1b1a-human-source-client"
    rules_path = _n1b_rules_file(tmp_path / "rules.yaml", **_N1B_HUMAN_RULES)
    a_dir, b_dir = _n1b_pair(
        tmp_path, case_id,
        a_calls=[_n1b_tail_raw([wal_record(1, source="human:0123456789ab")])],
        b_calls=[_n1b_tail_raw([wal_record(1, source="human:fedcba987654")])],
    )

    result = _n1b_diff(a_dir, b_dir, {case_id}, rules_path=rules_path)

    assert result["integrity"] == {"a": True, "b": True}, result["integrity_problems"]
    assert result["differences"] == []


def test_code_fingerprint_identity_value(tmp_path: Path):
    # R-M6：code_fingerprint 等於「該側已核實 source/release-manifest.json 的 components.daemon.code_fingerprint」時換成
    # <CODE_FINGERPRINT>；不相等時保留原值、照常產生差異。
    rules_path = _n1b_rules_file(
        tmp_path / "rules.yaml",
        identity_values=[{"field": "code_fingerprint", "source": "components.daemon.code_fingerprint"}],
    )
    fp_a, fp_b = "1a" * 32, "2b" * 32

    def manifest(fingerprint: str) -> dict:
        return {"release_manifest_overrides": {"components": {"daemon": {"code_fingerprint": fingerprint}}}}

    def call(fingerprint: str):
        return _call(["serialwrap", "daemon", "status"], {"ok": True, "code_fingerprint": fingerprint, "state": "READY"})

    declared = "n1b1a-code-fingerprint-declared"
    a_dir, b_dir = _n1b_pair(
        tmp_path / "declared", declared,
        a_calls=[call(fp_a)], b_calls=[call(fp_b)], a_kwargs=manifest(fp_a), b_kwargs=manifest(fp_b),
    )
    result = _n1b_diff(a_dir, b_dir, {declared}, rules_path=rules_path)
    assert result["integrity"] == {"a": True, "b": True}, result["integrity_problems"]
    assert result["differences"] == []

    mismatch = "n1b1a-code-fingerprint-mismatch"
    a_dir, b_dir = _n1b_pair(
        tmp_path / "mismatch", mismatch,
        a_calls=[call("3c" * 32)], b_calls=[call(fp_b)], a_kwargs=manifest(fp_a), b_kwargs=manifest(fp_b),
    )
    result = _n1b_diff(a_dir, b_dir, {mismatch}, rules_path=rules_path)
    assert _n1b_paths(result) == ["call[0].code_fingerprint"]


def test_loopback_endpoint_only(tmp_path: Path):
    # R-M2 loopback_endpoint：只替換 ``127.0.0.1:<port>`` 形狀的字串；socket 路徑不動，交給 N1a 的宣告根處理。
    rules_path = _n1b_rules_file(
        tmp_path / "rules.yaml",
        mappings=[_n1b_mapping("console_endpoint", "loopback_endpoint", "<LOOPBACK_ENDPOINT:n>", consistent=True)],
    )

    def call(value: str):
        return _call(_N1B_LIST, {"ok": True, "console_endpoint": value})

    loopback = "n1b1a-loopback-port"
    a_dir, b_dir = _n1b_pair(
        tmp_path / "loopback", loopback, a_calls=[call("127.0.0.1:4001")], b_calls=[call("127.0.0.1:4002")],
    )
    result = _n1b_diff(a_dir, b_dir, {loopback}, rules_path=rules_path)
    assert result["integrity"] == {"a": True, "b": True}, result["integrity_problems"]
    assert result["differences"] == []

    # socket 路徑在宣告根之下：由 N1a 換成 <ROOT:basetemp>，兩側相等。
    under_roots = "n1b1a-socket-under-roots"
    a_dir, b_dir = _n1b_pair(
        tmp_path / "under-roots", under_roots,
        a_calls=[call("/tmp/n1b1a-a/run/console.sock")], b_calls=[call("/tmp/n1b1a-b/run/console.sock")],
        a_kwargs={"instance_roots": [("basetemp", "/tmp/n1b1a-a")]},
        b_kwargs={"instance_roots": [("basetemp", "/tmp/n1b1a-b")]},
    )
    assert _n1b_diff(a_dir, b_dir, {under_roots}, rules_path=rules_path)["differences"] == []

    # 不在任何根之下的 socket 路徑：loopback_endpoint 不得替換，差異保留。
    outside = "n1b1a-socket-outside-roots"
    a_dir, b_dir = _n1b_pair(
        tmp_path / "outside", outside,
        a_calls=[call("/srv/n1b1a/a/console.sock")], b_calls=[call("/srv/n1b1a/b/console.sock")],
    )
    assert _n1b_paths(_n1b_diff(a_dir, b_dir, {outside}, rules_path=rules_path)) == ["call[0].console_endpoint"]


def test_rules_unknown_key_rejected(tmp_path: Path):
    # R-M7：_ALLOWED_RULE_KEYS 加入 argv_value_options、value_transforms、identity_values；未知鍵維持拒收。
    # D-PR1：l15_case_scope 已遷移到處置表並自允許鍵移除，規則檔再帶這一節（即使內容合法）同樣拒收（fail closed）。
    # 正向前提：帶齊三個新鍵的規則檔必須能載入。
    new_keys = {
        "argv_value_options": [{"option": "--cmd-id", "placeholder": "<CMD_ID:n>", "consistent": True}],
        "value_transforms": [{"name": "embedded_decimal", "field": "hint"}],
        "identity_values": [{"field": "code_fingerprint", "source": "components.daemon.code_fingerprint"}],
    }
    load_rules(_n1b_rules_file(tmp_path / "known.yaml", **new_keys))

    for name, extra in (("unknown", {"n1b1a_unlisted_key": True}), ("legacy-case-scope", {"l15_case_scope": _n1b_scope()})):
        with pytest.raises(HarnessError) as excinfo:
            load_rules(_n1b_rules_file(tmp_path / f"{name}.yaml", **extra, **new_keys))
        assert excinfo.value.code == "HARNESS_COMPARATOR_ERROR", name


# --- §3.6「只比通過與否（V）與逾時（T）」 ----------------------------------------


def test_verdict_only_zero_observations_ok(tmp_path: Path):
    # V-1、V-5（D-PR1：處置表的 VERDICT_ONLY 列）：清單案兩側 cli_observations 都是 []、觀測檔存在且 0 位元組、SHA 已核實時，不記
    # missing required observation；該案列在 verdict_only_cases；只比 verdict，兩側 PASS 時 combine 為 PASS。
    table = _n1b_table(tmp_path)
    a_dir, b_dir = _n1b_pair(tmp_path, _N1B_VO_CASE, a_calls=[], b_calls=[])
    for report_dir in (a_dir, b_dir):
        raw = fakes.source_path(report_dir, _N1B_VO_CASE, "contract-blackbox", 1, "source/cli-observations.ndjson")
        assert raw.is_file() and raw.read_bytes() == b""  # 替身前提：0 位元組觀測檔

    result = _n1b_ddiff(a_dir, b_dir, {_N1B_VO_CASE}, table)

    assert result["integrity_problems"] == {"a": [], "b": []}
    assert result["differences"] == []
    assert result["verdict_only_cases"] == [_N1B_VO_CASE]
    assert _n1b_combine(result)[:2] == ("PASS", None)


def test_verdict_only_b_fail_is_product_fail(tmp_path: Path):
    # V-4：清單案 B FAIL → product_failures 有該案，combine 為 FAIL。
    # 正向前提：該案確實走 verdict-only（列在 verdict_only_cases、沒有 missing required observation）；
    # 否則現行比較器本來就會把已核實的 B FAIL 收成產品失敗，本列會在沒有實作時通過。
    table = _n1b_table(tmp_path)
    a_dir, b_dir = _n1b_pair(tmp_path, _N1B_VO_CASE, a_calls=[], b_calls=[], b_kwargs={"verdict": "FAIL"})

    result = _n1b_ddiff(a_dir, b_dir, {_N1B_VO_CASE}, table)

    assert result["verdict_only_cases"] == [_N1B_VO_CASE]
    assert not any("missing required observation" in item for item in _n1b_problems(result)), result["integrity_problems"]
    assert any(row["side"] == "b" and row["case"] == _N1B_VO_CASE for row in result["product_failures"])
    assert _n1b_combine(result, b_status="FAIL")[0] == "FAIL"


def test_verdict_only_a_fail_is_infra(tmp_path: Path):
    # V-4：A FAIL（結束碼 1）、B PASS → A 記 runner exit code nonzero（integrity 為假）；verdict-only 案不比呼叫，
    # 沒有值差異能形成產品失敗，combine 走到完整性檢查，判 INFRA（現行規則，明文釘住）。
    table = _n1b_table(tmp_path)
    a_dir, b_dir = _n1b_pair(tmp_path, _N1B_VO_CASE, a_calls=[], b_calls=[], a_kwargs={"verdict": "FAIL"})

    result = _n1b_ddiff(a_dir, b_dir, {_N1B_VO_CASE}, table)

    assert result["verdict_only_cases"] == [_N1B_VO_CASE]
    assert _has_problem(result, "a", "runner exit code nonzero"), result["integrity_problems"]
    assert not any("missing required observation" in item for item in result["integrity_problems"]["a"])
    assert result["integrity_problems"]["b"] == []
    verdict, reason, notes = _n1b_combine(result, a_status="FAIL")
    assert (verdict, reason) == _N1B_INFRA
    assert "證據不足：比較器完整性未通過" in notes


@pytest.mark.parametrize("side", ["a", "b"])
def test_verdict_only_with_observation_is_integrity(tmp_path: Path, side: str):
    # V-2：清單案任一側出現 ≥1 筆觀測，表示清單已過時，記 verdict-only case has cli observations: <side> <case>，判 INFRA。
    table = _n1b_table(tmp_path)
    calls = {"a": [], "b": []}
    calls[side] = [_n1b_plain()]
    a_dir, b_dir = _n1b_pair(tmp_path, _N1B_VO_CASE, a_calls=calls["a"], b_calls=calls["b"])

    result = _n1b_ddiff(a_dir, b_dir, {_N1B_VO_CASE}, table)

    expected = f"verdict-only case has cli observations: {side} {_N1B_VO_CASE}"
    assert any(expected in item for item in _n1b_problems(result)), result["integrity_problems"]
    assert _n1b_combine(result)[:2] == _N1B_INFRA


def test_unlisted_zero_observation_still_missing(tmp_path: Path):
    # V-3（行為不變）：非 VO 案（D-PR1：處置表的 FULL 列）零觀測照舊記 missing required observation: cli_observations[0]。
    # 這個字串不帶案名，所以正向前提用另一個 diff：同樣零觀測的 VO 案不得記這個問題（現行比較器兩者都會記）。
    table = _n1b_table(tmp_path)
    assert fd.code_of(table.rows[(fd.LINUX_L15, "linux", _N1B_FULL_CASE)]) == fd.FULL

    a_dir, b_dir = _n1b_pair(tmp_path / "listed", _N1B_VO_CASE, a_calls=[], b_calls=[])
    listed = _n1b_ddiff(a_dir, b_dir, {_N1B_VO_CASE}, table)
    assert not any("missing required observation" in item for item in _n1b_problems(listed)), listed["integrity_problems"]

    a_dir, b_dir = _n1b_pair(tmp_path / "unlisted", _N1B_FULL_CASE, a_calls=[], b_calls=[])
    unlisted = _n1b_ddiff(a_dir, b_dir, {_N1B_FULL_CASE}, table)
    for side in ("a", "b"):
        assert _has_problem(unlisted, side, "missing required observation: cli_observations[0]"), side
    assert unlisted["verdict_only_cases"] == []


@pytest.mark.parametrize("defect", ["overlap", "duplicate", "non_string"])
def test_case_scope_lists_validated(tmp_path: Path, defect: str):
    # V-6a 遷移（D-PR1，Stage 3 機制設計 r4 DP-2、§5）：原 l15_case_scope 三份清單「不重複、字串、兩兩不相交」的檢查，
    # 改由處置表的唯一 loader 承擔，任一缺陷都拒收整個檔：同一三元組登記兩種處置（相交）、同一列重複、案名不是字串。
    # 每個缺陷在原三份清單對應的三種處置（VERDICT_ONLY、NA_A、NA_BOTH）各試一次。另核對規則檔若仍帶 l15_case_scope
    # （即使內容合法），比較器一律以 _harness（HARNESS_COMPARATOR_ERROR）中止。正向前提：合法處置表的比較正常完成。
    mod = _dpr1_module()
    lock = fd.load_lock()
    table = _n1b_table(tmp_path)
    a_dir, b_dir = _n1b_pair(tmp_path / "reports", _N1B_FULL_CASE, a_calls=[_n1b_plain()], b_calls=[_n1b_plain()])
    valid = _n1b_ddiff(a_dir, b_dir, {_N1B_FULL_CASE}, table)
    assert valid["integrity"] == {"a": True, "b": True}, valid["integrity_problems"]
    with pytest.raises(HarnessError) as excinfo:
        _n1b_ddiff(a_dir, b_dir, {_N1B_FULL_CASE}, table,
                   rules_path=_n1b_rules_file(tmp_path / "legacy-scope.yaml", scope=_n1b_scope()))
    assert excinfo.value.code == "HARNESS_COMPARATOR_ERROR"

    rows = fd.rows_for(lock)
    targets = [(fd.LINUX_L15, "linux", case_id) for case_id in (_N1B_VO_CASE, _N1B_A_SIDE_CASE, _N1B_BOTH_CASE)]
    other_code = {_N1B_VO_CASE: fd.NA_A, _N1B_A_SIDE_CASE: fd.NA_BOTH, _N1B_BOTH_CASE: fd.VERDICT_ONLY}
    bad_documents = []
    for index, target in enumerate(targets):
        row = copy.deepcopy(rows[fd.find(rows, *target)])
        if defect == "overlap":
            conflicting = {key: value for key, value in row.items() if key in ("exit", "platform", "case_id")}
            conflicting.update(fd.FIELDS_BY_CODE[other_code[target[2]]]())
            bad_documents.append([*rows, conflicting])
        elif defect == "duplicate":
            bad_documents.append([*rows, row])
        else:
            mutated = copy.deepcopy(rows)
            mutated[fd.find(rows, *target)]["case_id"] = (35, None, {"case": target[2]})[index]
            bad_documents.append(mutated)
    for index, doc_rows in enumerate(bad_documents):
        path = tmp_path / f"bad-{index}.yaml"
        fd.write(path, fd.document(doc_rows))
        with pytest.raises(mod.DispositionError):
            mod.load_disposition(path, lock=lock, case_runners=fd.case_runners())


@pytest.mark.parametrize(
    ("runner", "cases"),
    [
        pytest.param("windows-native", ("win-com-txrx-bridge", "sm-01-attach-to-ready"), id="windows"),
        pytest.param("bridge", ("l15-half-prompt",), id="bridge_only"),
        pytest.param("contract-blackbox", ("l15-delayed-reply",), id="single_case"),
    ],
)
def test_case_scope_ignores_cases_outside_required(tmp_path: Path, runner: str, cases: tuple[str, ...]):
    # V-6b（審查 M4）遷移（D-PR1 DP-7）：處置只對本次 required_case_ids 生效；不在本次必要集合的非 FULL 列一律忽略、
    # 不報錯。以 repo 處置檔比較（該出口必須有非 FULL 列），結果必須與「同一分母、全部 FULL」的處置檔相同；
    # 只排除兩份處置檔本來就不同的雜湊輸出（鍵名以 ``_sha256`` 結尾，例如 rules_sha256、disposition_sha256）。
    mod = _dpr1_module()
    lock = fd.load_lock()
    exit_id, platform = (fd.WINDOWS_L15, "windows") if runner == "windows-native" else (fd.LINUX_L15, "linux")
    repo = mod.load_disposition(fd.CONTRACT_PATH, lock=lock, case_runners=fd.case_runners())
    listed = {case_id for case_id, row in fd.exit_rows(repo, exit_id, platform).items() if fd.code_of(row) != fd.FULL}
    assert listed, "repo 處置檔該出口必須有非 FULL 列"
    assert not listed & set(cases)
    full_path = tmp_path / "all-full.yaml"
    fd.write(full_path, fd.document([fd.full_row(*triple) for triple in fd.lock_triples(lock)]))
    all_full = mod.load_disposition(full_path, lock=lock, case_runners=fd.case_runners())
    a_dir = tmp_path / "a"
    b_dir = tmp_path / "b"
    for case_id in cases:
        fakes.write_run(a_dir, case_id, side="a", runner=runner)
        fakes.write_run(b_dir, case_id, side="b", runner=runner)

    with_lists = _n1b_diff(a_dir, b_dir, set(cases), disposition=repo, exit_id=exit_id, platform=platform)
    without_lists = _n1b_diff(a_dir, b_dir, set(cases), disposition=all_full, exit_id=exit_id, platform=platform)

    def comparable(result):
        return {key: value for key, value in result.items() if not key.endswith("_sha256")}

    assert comparable(with_lists) == comparable(without_lists)
    problems = _n1b_problems(with_lists)
    assert not any(case in item for item in problems for case in listed), problems
    assert not any(marker in item for item in problems for marker in ("verdict-only", "not-applicable")), problems


def test_timeout_rows_both_sides_equal(tmp_path: Path):
    # T-1／T-2：timeout:true、rc 與 stdout 皆為 null、沒有其他多餘鍵的列是合法觀測；同一索引兩側都逾時不產生差異。
    case_id = "n1b1a-timeout-both"
    a_dir, b_dir = _n1b_pair(
        tmp_path, case_id, a_calls=[_n1b_plain(), _n1b_timeout_row()], b_calls=[_n1b_plain(), _n1b_timeout_row()],
    )
    raw = fakes.source_path(a_dir, case_id, "contract-blackbox", 1, "source/cli-observations.ndjson").read_bytes()
    # 替身前提：原始列與 §7.2 第 3 點的產生端格式相同。
    assert json.loads(raw.splitlines()[1]) == {
        "argv": _N1B_LIST, "call_index": 1, "rc": None, "stdout": None, "timeout": True,
    }

    result = _n1b_diff(a_dir, b_dir, {case_id})

    assert result["integrity_problems"] == {"a": [], "b": []}
    assert result["differences"] == []


def test_timeout_vs_rc_is_difference(tmp_path: Path):
    # T-2：只有一側逾時時，產生 kind:"rc"、path:"call[i].rc" 的已核實差異；combine 判 FAIL（未登記）。
    case_id = "n1b1a-timeout-vs-rc"
    a_dir, b_dir = _n1b_pair(
        tmp_path, case_id, a_calls=[_n1b_plain(), _n1b_timeout_row()], b_calls=[_n1b_plain(), _n1b_plain()],
    )

    result = _n1b_diff(a_dir, b_dir, {case_id})

    assert result["integrity_problems"]["a"] == []
    rc_rows = [row for row in result["differences"] if row["kind"] == "rc"]
    assert [(row["path"], row["verified"]) for row in rc_rows] == [("call[1].rc", True)]
    verdict, reason, notes = _n1b_combine(result)
    assert (verdict, reason) == ("FAIL", None)
    assert f"unregistered difference: {case_id} call[1].rc" in notes


@pytest.mark.parametrize(
    "malformed",
    [
        pytest.param({"rc": 0}, id="rc_not_null"),
        pytest.param({"stdout": "partial output"}, id="stdout_not_null"),
        pytest.param({"raw_extra": {"elapsed_s": 6.0}}, id="extra_key"),
    ],
)
def test_timeout_row_shape_strict(tmp_path: Path, malformed: dict):
    # T-4：不符 T-1 形狀的逾時列（rc 非 null、stdout 非 null、帶多餘鍵）照現行規則記 missing required observation。
    # 正向前提：形狀合法的逾時列不得記任何問題（現行比較器對 rc:null 一律記 missing，前提本身就會失敗）。
    legal = "n1b1a-timeout-legal"
    a_dir, b_dir = _n1b_pair(
        tmp_path / "legal", legal,
        a_calls=[_n1b_plain(), _n1b_timeout_row()], b_calls=[_n1b_plain(), _n1b_timeout_row()],
    )
    assert _n1b_diff(a_dir, b_dir, {legal})["integrity_problems"] == {"a": [], "b": []}

    case_id = "n1b1a-timeout-malformed"
    a_dir, b_dir = _n1b_pair(
        tmp_path / "malformed", case_id,
        a_calls=[_n1b_plain(), _n1b_timeout_row()], b_calls=[_n1b_plain(), _n1b_timeout_row(**malformed)],
    )
    result = _n1b_diff(a_dir, b_dir, {case_id})
    assert any(item.startswith("missing required observation") for item in result["integrity_problems"]["b"]), (
        result["integrity_problems"]
    )


def test_error_row_is_integrity(tmp_path: Path):
    # T-3：觀測列帶 "error": <型別名>（harness 沒能啟動 CLI，不是產品行為）→ 記 cli observation error: <type>，判 INFRA。
    case_id = "n1b1a-error-row"
    error_row = {"argv": list(_N1B_LIST), "error": "FileNotFoundError", "rc": None, "stdout": None}
    a_dir, b_dir = _n1b_pair(tmp_path, case_id, a_calls=[_n1b_plain(), _n1b_plain()], b_calls=[_n1b_plain(), error_row])

    result = _n1b_diff(a_dir, b_dir, {case_id})

    assert _has_problem(result, "b", "cli observation error: FileNotFoundError"), result["integrity_problems"]
    assert _n1b_combine(result)[:2] == _N1B_INFRA


# --- §4.4 NOT_APPLICABLE 的比較器各列（D、D＋V） -----------------------------------


def test_na_a_side_listed_case_ok(tmp_path: Path):
    # NA-1、NA-6、NA-9：a_side 清單案 A 為 NA 紀錄、B 已執行 PASS → 沒有問題；not_applicable 記 A 側；
    # NA 案不進 a_cases，b_cases 照常為 PASS；combine 為 PASS（NA-11：A 的 suite 狀態只由實際執行的案彙總）。
    table = _n1b_table(tmp_path)
    case_id = _N1B_A_SIDE_CASE
    a_dir, b_dir = tmp_path / "a", tmp_path / "b"
    _n1b_na2(a_dir, case_id, table, "a_side")
    _n1b_run(b_dir, case_id, "b", calls=[_n1b_plain()])

    result = _n1b_ddiff(a_dir, b_dir, {case_id}, table)

    assert result["integrity_problems"] == {"a": [], "b": []}
    assert result["not_applicable"] == {"a": {case_id: "NA_A"}, "b": {}}
    assert case_id not in result["a_cases"]
    assert result["b_cases"][case_id] == "PASS"
    assert result["differences"] == []
    assert _n1b_combine(result)[:2] == ("PASS", None)


def test_na_a_side_b_fail_is_product_fail(tmp_path: Path):
    # NA-6：a_side 清單案的 B 側照常判絕對結果；B FAIL 已核實 → product_failures 有該案，combine 為 FAIL。
    # 正向前提：A 側 NA 紀錄被接受（A 沒有完整性問題、not_applicable 記 A 側）；否則現行比較器本來就會把已核實的
    # B FAIL 收成產品失敗，本列會在沒有實作時通過。
    table = _n1b_table(tmp_path)
    case_id = _N1B_A_SIDE_CASE
    a_dir, b_dir = tmp_path / "a", tmp_path / "b"
    _n1b_na2(a_dir, case_id, table, "a_side")
    _n1b_run(b_dir, case_id, "b", calls=[_n1b_plain()], verdict="FAIL")

    result = _n1b_ddiff(a_dir, b_dir, {case_id}, table)

    assert result["integrity_problems"]["a"] == []
    assert result["not_applicable"] == {"a": {case_id: "NA_A"}, "b": {}}
    assert any(row["side"] == "b" and row["case"] == case_id for row in result["product_failures"])
    assert _n1b_combine(result, b_status="FAIL")[0] == "FAIL"


def test_na_a_side_executed_on_a_is_integrity(tmp_path: Path):
    # NA-3（D-PR1：DP-10 反向守門取代）：NA_A 案在應記 NA 的一側出現已執行結果 → A 記
    # disposition violated: a <case> executed（該結果不計入），判 INFRA。
    table = _n1b_table(tmp_path)
    case_id = _N1B_A_SIDE_CASE
    a_dir, b_dir = _n1b_pair(tmp_path, case_id, a_calls=[_n1b_plain()], b_calls=[_n1b_plain()])

    result = _n1b_ddiff(a_dir, b_dir, {case_id}, table)

    assert _has_problem(result, "a", f"disposition violated: a {case_id} executed"), result["integrity_problems"]
    assert _n1b_combine(result)[:2] == _N1B_INFRA


@pytest.mark.parametrize("side", ["a", "b"])
def test_na_unlisted_record_is_integrity(tmp_path: Path, side: str):
    # NA-4：非 NA 案（D-PR1：處置表的 FULL 列）任一側出現 NA 紀錄 → unlisted not-applicable: <side> <case>，判 INFRA。
    table = _n1b_table(tmp_path)
    case_id = _N1B_FULL_CASE
    dirs = {"a": tmp_path / "a", "b": tmp_path / "b"}
    other = "b" if side == "a" else "a"
    _n1b_na2(dirs[side], case_id, table, "a_side")
    _n1b_run(dirs[other], case_id, other, calls=[_n1b_plain()])

    result = _n1b_ddiff(dirs["a"], dirs["b"], {case_id}, table)

    assert _has_problem(result, side, f"unlisted not-applicable: {side} {case_id}"), result["integrity_problems"]
    assert _n1b_combine(result)[:2] == _N1B_INFRA


def test_na_a_side_record_on_b_is_integrity(tmp_path: Path):
    # NA-5：a_side 清單案的 B 側出現 NA 紀錄時適用 NA-4（B 側不在清單內）。
    table = _n1b_table(tmp_path)
    case_id = _N1B_A_SIDE_CASE
    a_dir, b_dir = tmp_path / "a", tmp_path / "b"
    _n1b_na2(a_dir, case_id, table, "a_side")
    _n1b_na2(b_dir, case_id, table, "a_side")

    result = _n1b_ddiff(a_dir, b_dir, {case_id}, table)

    assert _has_problem(result, "b", f"unlisted not-applicable: b {case_id}"), result["integrity_problems"]


def test_na_both_sides_ok(tmp_path: Path):
    # NA-7、NA-9：both_sides 清單案（U2 工具自測 #9）兩側都是 NA 紀錄 → 沒有問題；兩側 cases 都不含它；
    # 不產生任何判定輸入，combine 為 PASS。
    table = _n1b_table(tmp_path)
    case_id = _N1B_BOTH_CASE
    a_dir, b_dir = tmp_path / "a", tmp_path / "b"
    _n1b_na2(a_dir, case_id, table, "both_sides")
    _n1b_na2(b_dir, case_id, table, "both_sides")

    result = _n1b_ddiff(a_dir, b_dir, {case_id}, table)

    assert result["integrity_problems"] == {"a": [], "b": []}
    assert result["not_applicable"] == {"a": {case_id: "NA_BOTH"}, "b": {case_id: "NA_BOTH"}}
    assert case_id not in result["a_cases"]
    assert case_id not in result["b_cases"]
    assert result["differences"] == []
    assert _n1b_combine(result)[:2] == ("PASS", None)


@pytest.mark.parametrize("side", ["a", "b"])
def test_na_both_sides_executed_is_integrity(tmp_path: Path, side: str):
    # NA-7、NA-3（D-PR1：DP-10 反向守門取代）：NA_BOTH 案某一側執行了 →
    # disposition violated: <side> <case> executed（該結果不計入），判 INFRA。
    table = _n1b_table(tmp_path)
    case_id = _N1B_BOTH_CASE
    dirs = {"a": tmp_path / "a", "b": tmp_path / "b"}
    other = "b" if side == "a" else "a"
    _n1b_run(dirs[side], case_id, side, calls=[_n1b_plain()])
    _n1b_na2(dirs[other], case_id, table, "both_sides")

    result = _n1b_ddiff(dirs["a"], dirs["b"], {case_id}, table)

    assert _has_problem(result, side, f"disposition violated: {side} {case_id} executed"), (
        result["integrity_problems"]
    )
    assert _n1b_combine(result)[:2] == _N1B_INFRA


_N1B_NA_SHAPE_DEFECTS = {
    # D-PR1 遷移（v2 紀錄，DP-6）：參數 id 不變，各缺陷改為 v2 的對應形狀。
    "scope_sha256_wrong": {"not_applicable_overrides": {"disposition_sha256": "0" * 64}},
    "legacy_rules_sha256": {"not_applicable_overrides": {"rules_sha256": "f" * 64}},
    "list_name_wrong": {"not_applicable_overrides": {"disposition": "NA_B"}},
    "source_dir": {"extra_files": {"source/l1-results.json": b"{}\n"}},
    "cli_observations": {"record_overrides": {"cli_observations": []}},
    "run_index_2": {"record_overrides": {"run_index": 2}},
}


@pytest.mark.parametrize("defect", list(_N1B_NA_SHAPE_DEFECTS))
def test_na_record_shape_strict(tmp_path: Path, defect: str):
    # NA-1／NA-2（D-PR1：v2 紀錄，DP-6）：NA 紀錄恰為規定的鍵。disposition_sha256 不等於本次讀到的處置檔、帶舊鍵
    # rules_sha256、處置碼錯、多了 source/、多了 cli_observations、run_index 為 2，一律記 not-applicable record invalid: <case>。
    # 正向前提：形狀正確的紀錄被接受（現行比較器把 NA 紀錄當成缺檔的 run，前提本身就會失敗）。
    table = _n1b_table(tmp_path)
    case_id = _N1B_A_SIDE_CASE
    good_a, good_b = tmp_path / "good" / "a", tmp_path / "good" / "b"
    _n1b_na2(good_a, case_id, table, "a_side")
    _n1b_run(good_b, case_id, "b", calls=[_n1b_plain()])
    good = _n1b_ddiff(good_a, good_b, {case_id}, table)
    assert good["integrity_problems"]["a"] == []

    a_dir, b_dir = tmp_path / "bad" / "a", tmp_path / "bad" / "b"
    _n1b_na2(a_dir, case_id, table, "a_side", **_N1B_NA_SHAPE_DEFECTS[defect])
    _n1b_run(b_dir, case_id, "b", calls=[_n1b_plain()])
    result = _n1b_ddiff(a_dir, b_dir, {case_id}, table)

    assert _has_problem(result, "a", f"not-applicable record invalid: {case_id}"), result["integrity_problems"]
    assert _n1b_combine(result)[:2] == _N1B_INFRA


def test_na_record_survives_normalization_only_rule_change(tmp_path: Path):
    # NA-2（審查 M6）遷移（D-PR1 DP-6）：NA 紀錄綁的是處置檔的 SHA，不是正規化規則檔。NA 紀錄依處置表產生；
    # 比較時改用「repo 規則檔＋新增 mappings」的草稿檔、處置表一字不改 → 沒有 NA 相關問題。
    table = _n1b_table(tmp_path)
    case_id = _N1B_A_SIDE_CASE
    assert fd.code_of(table.rows[(fd.LINUX_L15, "linux", case_id)]) == fd.NA_A
    draft = _n1b_rules_file(tmp_path / "draft.yaml", mappings=[_n1b_mapping("rx_age_s", "non_null_number", "<AGE_S>")])
    assert yaml.safe_load(draft.read_bytes())["mappings"] != yaml.safe_load(RULES_PATH.read_bytes())["mappings"]
    a_dir, b_dir = tmp_path / "a", tmp_path / "b"
    _n1b_na2(a_dir, case_id, table, "a_side")
    _n1b_run(b_dir, case_id, "b", calls=[_n1b_plain()])

    result = _n1b_ddiff(a_dir, b_dir, {case_id}, table, rules_path=draft)

    assert not any("not-applicable" in item for item in _n1b_problems(result)), result["integrity_problems"]
    assert result["integrity_problems"]["a"] == []
    assert result["not_applicable"] == {"a": {case_id: "NA_A"}, "b": {}}


def test_na_record_invalid_after_scope_change(tmp_path: Path):
    # NA-2 遷移（D-PR1 DP-6）：處置檔一改（前進 approved_revision、多一列非 FULL，該案不在本次必要集合），
    # 處置檔 SHA 就變，舊 NA 紀錄一律失效：依原處置表產生的 NA 紀錄（A 的 NA_A 案、兩側的 NA_BOTH 案）
    # 全部記 not-applicable record invalid。
    table = _n1b_table(tmp_path / "old")
    lock = fd.load_lock()
    draft_rows = fd.replace_row(fd.rows_for(lock), fd.LINUX_L15, "linux", _N1B_FULL_CASE, **fd.na_a_fields())
    draft_path = tmp_path / "draft-disposition.yaml"
    fd.write(draft_path, fd.document(draft_rows, approved_revision=2))
    draft = _dpr1_module().load_disposition(draft_path, lock=lock, case_runners=fd.case_runners())
    assert draft.sha256 != table.sha256
    a_dir, b_dir = tmp_path / "a", tmp_path / "b"
    _n1b_na2(a_dir, _N1B_A_SIDE_CASE, table, "a_side")
    _n1b_run(b_dir, _N1B_A_SIDE_CASE, "b", calls=[_n1b_plain()])
    _n1b_na2(a_dir, _N1B_BOTH_CASE, table, "both_sides")
    _n1b_na2(b_dir, _N1B_BOTH_CASE, table, "both_sides")

    result = _n1b_ddiff(a_dir, b_dir, {_N1B_A_SIDE_CASE, _N1B_BOTH_CASE}, draft)

    for side, case_id in (("a", _N1B_A_SIDE_CASE), ("a", _N1B_BOTH_CASE), ("b", _N1B_BOTH_CASE)):
        assert _has_problem(result, side, f"not-applicable record invalid: {case_id}"), (side, result["integrity_problems"])


def test_bb_mode_requires_a_side_cases_executed(tmp_path: Path):
    # NA-13：mode="bb"（G1 的 B 對 B 量測）時兩側都依 B 側計畫（D-PR1）：兩側都執行 NA_A 案時沒有 NA 相關問題，
    # 且照常逐呼叫比較。
    table = _n1b_table(tmp_path)
    case_id = _N1B_A_SIDE_CASE
    a_dir, b_dir = _n1b_pair(
        tmp_path, case_id,
        a_calls=[_call(_N1B_LIST, {"ok": True, "state": "READY"})],
        b_calls=[_call(_N1B_LIST, {"ok": True, "state": "ATTACHED"})],
    )

    result = _n1b_ddiff(a_dir, b_dir, {case_id}, table, mode="bb")

    assert result["mode"] == "bb"
    assert result["integrity"] == {"a": True, "b": True}, result["integrity_problems"]
    assert not any("not-applicable" in item for item in _n1b_problems(result))
    assert result["not_applicable"] == {"a": {}, "b": {}}
    assert _n1b_paths(result) == ["call[0].state"]


def test_bb_mode_rejects_a_side_na_record(tmp_path: Path):
    # NA-13：bb 模式下任一側出現 NA_A 案的 NA 紀錄就適用 NA-4 → unlisted not-applicable: <side> <case>。
    table = _n1b_table(tmp_path)
    case_id = _N1B_A_SIDE_CASE
    a_dir, b_dir = tmp_path / "a", tmp_path / "b"
    _n1b_na2(a_dir, case_id, table, "a_side")
    _n1b_run(b_dir, case_id, "b", calls=[_n1b_plain()])

    result = _n1b_ddiff(a_dir, b_dir, {case_id}, table, mode="bb")

    assert _has_problem(result, "a", f"unlisted not-applicable: a {case_id}"), result["integrity_problems"]


def test_bb_mode_keeps_both_sides_and_verdict_only(tmp_path: Path):
    # NA-13：bb 模式下 NA_BOTH 與 VERDICT_ONLY 處置照常適用：#9 兩側為 NA、verdict-only 案零觀測 → 沒有問題。
    table = _n1b_table(tmp_path)
    a_dir, b_dir = tmp_path / "a", tmp_path / "b"
    for report_dir, side in ((a_dir, "a"), (b_dir, "b")):
        _n1b_na2(report_dir, _N1B_BOTH_CASE, table, "both_sides")
        _n1b_run(report_dir, _N1B_VO_CASE, side, calls=[])

    result = _n1b_ddiff(a_dir, b_dir, {_N1B_BOTH_CASE, _N1B_VO_CASE}, table, mode="bb")

    assert result["integrity_problems"] == {"a": [], "b": []}
    assert result["not_applicable"] == {"a": {_N1B_BOTH_CASE: "NA_BOTH"}, "b": {_N1B_BOTH_CASE: "NA_BOTH"}}
    assert result["verdict_only_cases"] == [_N1B_VO_CASE]
    assert result["differences"] == []


def test_bb_mode_rejects_field_scopes(tmp_path: Path):
    # NA-13：bb 模式下 registered 必須為空、case_changes 不得帶欄位範圍，否則 _harness（B/B 不套 BC 範圍）。
    # 兩半：(1) registered 非空；(2) registered 為空、case_changes 是帶 field_scopes 的 CaseChanges（N1b-1a 實作者 SPEC-GAP 2 的裁定）。
    # 正向前提：同樣的輸入、registered 為空且沒有欄位範圍時 bb 模式正常比較。
    case_id = _N1B_UNLISTED_CASE
    a_dir, b_dir = _n1b_pair(tmp_path, case_id, a_calls=[_n1b_plain()], b_calls=[_n1b_plain()])
    assert _n1b_diff(a_dir, b_dir, {case_id}, mode="bb")["mode"] == "bb"

    with pytest.raises(HarnessError) as excinfo:
        _n1b_diff(a_dir, b_dir, {case_id}, mode="bb", registered={"BC-06": "absolute_only"})
    assert excinfo.value.code == "HARNESS_COMPARATOR_ERROR"

    # (2) case_ids 留空，使 case_changes 的 case → BC 對映為空；bb 模式被拒收的唯一原因就是 field_scopes。
    from tools.stage3.ab_verdict import CaseChanges, case_changes

    scoped_path = _n1b1b_bc_file(tmp_path, _n1b1b_change(
        "BC-06", cases=[], ab_fields=[_n1b1b_scope([case_id], "any", "state")],
    ), name="scoped.yaml")
    scoped = case_changes(scoped_path)
    assert isinstance(scoped, CaseChanges) and scoped.field_scopes, "前提：帶 ab_fields 的 BC 檔必須解析出欄位範圍"
    with pytest.raises(HarnessError) as excinfo:
        diff_l15(a_dir, b_dir, registered={}, case_changes=scoped, required_case_ids={case_id},
                 rules_path=RULES_PATH, mode="bb")
    assert excinfo.value.code == "HARNESS_COMPARATOR_ERROR"

    # 對照：同樣的 BC 檔去掉 ab_fields，CaseChanges 沒有欄位範圍，bb 模式照常比較。
    plain_path = _n1b1b_bc_file(tmp_path, _n1b1b_change("BC-06", cases=[]), name="plain.yaml")
    unscoped = case_changes(plain_path)
    assert isinstance(unscoped, CaseChanges) and not unscoped.field_scopes
    result = diff_l15(a_dir, b_dir, registered={}, case_changes=unscoped, required_case_ids={case_id},
                      rules_path=RULES_PATH, mode="bb")
    assert result["mode"] == "bb"


def test_default_mode_is_ab_and_bb_diff_not_a_verdict(tmp_path: Path):
    # NA-13：不傳 mode 時為 "ab"（T6 的呼叫不變，正式驗收恆為 ab）；mode="bb" 的 diff 交給 combine 一律 INFRA_ERROR，
    # note 含 bb-mode diff is measurement only，量測結果不能當成驗收判定。reason code 設計未寫死，不斷言。
    case_id = _N1B_UNLISTED_CASE
    a_dir, b_dir = _n1b_pair(tmp_path, case_id, a_calls=[_n1b_plain()], b_calls=[_n1b_plain()])

    ab = _n1b_diff(a_dir, b_dir, {case_id})
    assert ab["mode"] == "ab"
    assert _n1b_combine(ab)[:2] == ("PASS", None)

    bb = _n1b_diff(a_dir, b_dir, {case_id}, mode="bb")
    assert bb["mode"] == "bb"
    verdict, _reason, notes = _n1b_combine(bb)
    assert verdict == "INFRA_ERROR"
    assert any("bb-mode diff is measurement only" in note for note in notes), notes


def test_na_missing_record(tmp_path: Path):
    # NA-8：NA_A 案在應記 NA 的一側沒有目錄 → missing required case: <case>（沿用既有字串）。
    # 正向前提：同一案 A 側有 NA 紀錄時 A 沒有任何問題（現行比較器把 NA 紀錄當成缺檔的 run，前提本身就會失敗）。
    table = _n1b_table(tmp_path)
    case_id = _N1B_A_SIDE_CASE
    present_a, present_b = tmp_path / "present" / "a", tmp_path / "present" / "b"
    _n1b_na2(present_a, case_id, table, "a_side")
    _n1b_run(present_b, case_id, "b", calls=[_n1b_plain()])
    assert _n1b_ddiff(present_a, present_b, {case_id}, table)["integrity_problems"]["a"] == []

    missing_a, missing_b = tmp_path / "missing" / "a", tmp_path / "missing" / "b"
    missing_a.mkdir(parents=True)
    _n1b_run(missing_b, case_id, "b", calls=[_n1b_plain()])
    result = _n1b_ddiff(missing_a, missing_b, {case_id}, table)
    assert _has_problem(result, "a", f"missing required case: {case_id}"), result["integrity_problems"]


# --- U-27 補充（編排者裁定 2026-12-12 第 2 項，採 (ii)） --------------------------


def _n1b_u27_records(first_mono, second_mono) -> list[dict]:
    first = wal_record(1, payload=b"uname -a\n")
    second = wal_record(2, payload=b"ls\n")
    first["mono_ts_ns"] = first_mono
    second["mono_ts_ns"] = second_mono
    return [first, second]


@pytest.mark.parametrize(
    "value",
    [
        pytest.param(-1, id="negative"),
        pytest.param(True, id="bool"),
        pytest.param(1.5, id="float"),
        pytest.param("1", id="string"),
        pytest.param(None, id="null"),
    ],
)
def test_u27_mono_ts_ns_format_violation_b_is_fail(tmp_path: Path, value):
    # U-27：比較 log tail-raw 的 WAL 記錄時，在套用既有 mono_ts_ns 映射（apply_to: non_null_int）之前，先檢查 mono_ts_ns
    # 是 ≥ 0 的整數且不是 bool。B 側違反判 FAIL，差異或原因字串為 wal record format: <case> call[i].records[j] mono_ts_ns。
    # 只斷言 FAIL 不夠：這些值與 A 的合法值本來就不同，現行比較器也判 FAIL；本列以字串釘住新規則。
    case_id = "n1b1a-u27-b-side"
    a_dir, b_dir = _n1b_pair(
        tmp_path, case_id,
        a_calls=[_n1b_tail_raw(_n1b_u27_records(1_000_000_000, 2_000_000_000))],
        b_calls=[_n1b_tail_raw(_n1b_u27_records(1_000_000_000, value))],
    )

    result = _n1b_diff(a_dir, b_dir, {case_id})
    verdict, _reason, notes = _n1b_combine(result)

    assert verdict == "FAIL"
    assert f"wal record format: {case_id} call[0].records[1] mono_ts_ns" in _n1b_text(result, notes)


def test_u27_mono_ts_ns_format_violation_a_is_infra(tmp_path: Path):
    # U-27：A 側違反時判 INFRA（比照 test_wal_integrity_a_side：A 側壞掉表示基準不可用），記 A 側完整性問題。
    case_id = "n1b1a-u27-a-side"
    a_dir, b_dir = _n1b_pair(
        tmp_path, case_id,
        a_calls=[_n1b_tail_raw(_n1b_u27_records(1_000_000_000, -1))],
        b_calls=[_n1b_tail_raw(_n1b_u27_records(1_000_000_000, 2_000_000_000))],
    )

    result = _n1b_diff(a_dir, b_dir, {case_id})

    assert _has_problem(result, "a", f"wal record format: {case_id} call[0].records[1] mono_ts_ns"), (
        result["integrity_problems"]
    )
    assert _n1b_combine(result)[:2] == _N1B_INFRA


def test_u27_mono_ts_ns_valid_int_masked(tmp_path: Path):
    # U-27：合格的值（含 0）照舊被既有 mono_ts_ns 映射遮罩；兩側為不同的非負整數時沒有差異（R-M1 實作後轉綠）。
    case_id = "n1b1a-u27-valid"
    a_dir, b_dir = _n1b_pair(
        tmp_path, case_id,
        a_calls=[_n1b_tail_raw(_n1b_u27_records(1_000_000_000, 2_000_000_000))],
        b_calls=[_n1b_tail_raw(_n1b_u27_records(0, 7_000_000_000))],
    )

    result = _n1b_diff(a_dir, b_dir, {case_id})

    assert result["integrity_problems"] == {"a": [], "b": []}
    assert result["differences"] == []


@pytest.mark.parametrize("layout", ["a_side_na", "unpaired_b_run"])
def test_u27_mono_ts_ns_violation_b_is_fail_outside_pairing(tmp_path: Path, layout: str):
    # 第 1 輪審查 STAGE3-0bdcffa-1 的回歸：U-27 的 B 側判定不得依賴 A/B 配對。
    # - a_side_na：a_side 清單案 A 為合法 NA 紀錄（不配對），B 已執行且 log tail-raw 有 mono_ts_ns=-1；
    # - unpaired_b_run：B 多出一個沒有 A 對應的 run，該 run 的 log tail-raw 有 mono_ts_ns=-1。
    # 兩者 B 側的格式違反都必須記為產品 FAIL（原因字串比照 U-27），combine 為 FAIL，不得因沒有配對而漏掉。
    bad = _n1b_tail_raw(_n1b_u27_records(1_000_000_000, -1))
    if layout == "a_side_na":
        # D-PR1：A 側 NA 由處置表（NA_A）與 v2 NA 紀錄表達。
        table = _n1b_table(tmp_path)
        case_id = _N1B_A_SIDE_CASE
        a_dir, b_dir = tmp_path / "a", tmp_path / "b"
        _n1b_na2(a_dir, case_id, table, "a_side")
        _n1b_run(b_dir, case_id, "b", calls=[bad])
        result = _n1b_ddiff(a_dir, b_dir, {case_id}, table)
    else:
        case_id = "n1b1a-u27-unpaired"
        good = _n1b_tail_raw(_n1b_u27_records(1_000_000_000, 2_000_000_000))
        a_dir, b_dir = _n1b_pair(tmp_path, case_id, a_calls=[good], b_calls=[good])
        _n1b_run(b_dir, case_id, "b", calls=[bad], run_index=2)
        result = _n1b_diff(a_dir, b_dir, {case_id}, rules_path=RULES_PATH)
    reason = f"wal record format: {case_id} call[0].records[1] mono_ts_ns"

    if layout == "a_side_na":
        # 正向前提：A 側 NA 紀錄被接受；否則 A 側完整性問題本身就會讓結果不是 PASS。
        assert result["integrity_problems"]["a"] == []
        assert result["not_applicable"] == {"a": {case_id: "NA_A"}, "b": {}}
    assert [
        row for row in result["product_failures"] if row["side"] == "b" and row["case"] == case_id and row["reason"] == reason
    ], result["product_failures"]
    verdict, _reason, notes = _n1b_combine(result)
    assert verdict == "FAIL"
    assert reason in _n1b_text(result, notes)


# ---------------------------------------------------------------------------
# Stage 3 N1b-1b 紅燈：欄位層級登記（design-newwork §3.1、§3.2 F-1～F-10／F-13、§3.6「欄位層級（F）」、§3.7）
#
# 取得 ``CaseChanges`` 一律走公開介面：寫 tmp 的 behavior_changes.yaml（只放 ``id``／``scope``／``ab_participation``／
# ``case_ids``／``ab_fields``），再以 ``ab_verdict.load_registered_changes``、``ab_verdict.case_changes`` 取得兩個參數餵給
# ``diff_l15``。不猜 ``CaseChanges(...)`` 的建構子；新符號（``CaseChanges``、``field_scopes``）只在函式內取用。
#
# 判別條件（避免「現況不寫實作也會綠」）：現況 absolute_only BC 的 ``case_ids`` 會整案吸收，所以
# - 測試案一律同時放進 absolute_only BC 的 ``case_ids`` 與 ``ab_fields[].cases``，「期望 FAIL／差異保留」的列現況才不成立；
# - 期望本來就會成立的列（範圍限制、命令前綴、萬用字元、結構類差異…）都先放「同一範圍對匹配的變體確實吸收」的正向前提。
# 「D＋V」列只寫一支測試，放在本檔，同時斷言 diff 輸出與 ``ab_verdict.combine``（比照 N1b-1a 的 N1b 區段）；
# V 檔的 §3.7 改寫另有專屬測試。
# note 字串（``unused field scope: …``、``field scope cannot waive WAL records: …``）設計沒指定是 diff 輸出的哪個鍵，
# 一律以 ``_n1b_text`` 搜尋 diff 全文加 combine notes（SPEC-GAP）。
# ---------------------------------------------------------------------------

_N1B1B_CASE = "n1b1b-transport-health-case"
_N1B1B_REASON = "BC-21：N1b-1b 紅燈測試用的欄位範圍（引用該 BC 的文字）"


def _n1b1b_change(change_id: str, *, cases=(), ab_fields=None, participation: str = "absolute_only") -> dict:
    """tmp BC 檔的一筆條目；只放比較器讀的鍵（不經 catalog 驗證，所以可以直接帶 WAL 路徑等 catalog 會拒收的範圍）。"""
    entry = {
        "id": change_id,
        "scope": "both" if participation == "diff" else "rust_only",
        "ab_participation": participation,
        "case_ids": list(cases),
    }
    if ab_fields is not None:
        entry["ab_fields"] = ab_fields
    return entry


def _n1b1b_scope(cases, match: str, path: str, *, commands=None) -> dict:
    scope = {"cases": list(cases), "match": match, "path": path, "reason": _N1B1B_REASON}
    if commands is not None:
        scope["commands"] = [list(command) for command in commands]
    return scope


def _n1b1b_bc_file(tmp_path: Path, *changes: dict, name: str = "behavior_changes.yaml") -> Path:
    path = tmp_path / name
    path.parent.mkdir(parents=True, exist_ok=True)
    document = {"schema_version": 1, "revision": 1, "changes": list(changes)}
    path.write_text(yaml.safe_dump(document, allow_unicode=True, sort_keys=False), encoding="utf-8")
    return path


def _n1b1b_load(bc_path: Path):
    """回傳 ``(registered, case_changes)``：與 T6 取得這兩個參數的公開介面相同。"""
    from tools.stage3 import ab_verdict

    return ab_verdict.load_registered_changes(bc_path), ab_verdict.case_changes(bc_path)


def _n1b1b_diff(a_dir: Path, b_dir: Path, required: set[str], bc_path: Path, **kwargs):
    """直接呼叫 ``diff_l15``：``_n1b_diff`` 的 ``case_changes or {}`` 會把空的 ``CaseChanges`` 換成 plain dict，丟掉型別。"""
    registered, loaded = _n1b1b_load(bc_path)
    kwargs.setdefault("case_changes", loaded)
    result = diff_l15(a_dir, b_dir, registered=registered, required_case_ids=required, rules_path=RULES_PATH, **kwargs)
    return result, registered


def _n1b1b_pair(base: Path, cases: dict) -> tuple[Path, Path]:
    """``cases``：case_id → ``(a_calls, b_calls)``；每案各寫 A、B 一筆 contract-blackbox run。"""
    a_dir, b_dir = base / "a", base / "b"
    for case_id, (a_calls, b_calls) in cases.items():
        _n1b_run(a_dir, case_id, "a", calls=a_calls)
        _n1b_run(b_dir, case_id, "b", calls=b_calls)
    return a_dir, b_dir


def _n1b1b_list_call(sessions) -> dict:
    return _call(_N1B_LIST, {"ok": True, "sessions": sessions})


def _n1b1b_waivers(result, case_id: str) -> list:
    return result["waivers_applied"].get(case_id, [])


def _n1b1b_waived_ids(result, case_id: str) -> list[tuple[str, int]]:
    """該案被記錄命中的 ``(change, scope)``（排序）；``matched`` 必須 ≥ 1。"""
    waivers = _n1b1b_waivers(result, case_id)
    assert all(item["matched"] >= 1 for item in waivers), waivers
    return sorted((item["change"], item["scope"]) for item in waivers)


def _n1b1b_case_paths(result, case_id: str) -> list[str]:
    return [item["path"] for item in result["differences"] if item["case"] == case_id]


def _n1b1b_unregistered(case_id: str, path: str) -> str:
    return f"unregistered difference: {case_id} {path}"


def test_field_scope_waives_only_registered_field(tmp_path: Path):
    # F-3、F-4：present_only_in_b 登記 sessions.*.transport_health；A 缺、B 有；state 兩側也不同；B PASS。
    # 只遮罩已登記的欄位，同一回應的其他欄位照常比較；整案吸收已移除（F-6），所以剩下的差異是未登記差異。
    case_id = _N1B1B_CASE
    guard_case = "n1b1b-masked-key-sorts-first"
    bc_path = _n1b1b_bc_file(tmp_path, _n1b1b_change("BC-21", cases=[case_id, guard_case], ab_fields=[
        _n1b1b_scope([case_id, guard_case], "present_only_in_b", "sessions.*.transport_health"),
    ]))
    a_dir, b_dir = _n1b1b_pair(tmp_path, {
        case_id: (
            [_n1b1b_list_call([{"state": "ATTACHED"}])],
            [_n1b1b_list_call([{"state": "READY", "transport_health": {"status": "ok"}}])],
        ),
        # F-3 的理由：_top_level_differences 每個頂層鍵只回報第一個差異。被遮罩的 transport_health 排序在未遮罩的
        # zone_state 之前；若「比較後才略過第一個差異」，zone_state 會被藏住。
        guard_case: (
            [_n1b1b_list_call([{"zone_state": "up"}])],
            [_n1b1b_list_call([{"transport_health": {"status": "ok"}, "zone_state": "down"}])],
        ),
    })

    result, registered = _n1b1b_diff(a_dir, b_dir, {case_id, guard_case}, bc_path)

    assert result["integrity"] == {"a": True, "b": True}, result["integrity_problems"]
    assert _n1b1b_case_paths(result, case_id) == ["call[0].sessions.0.state"]
    assert _n1b1b_case_paths(result, guard_case) == ["call[0].sessions.0.zone_state"]
    assert all(item["registered_change"] is None for item in result["differences"]), result["differences"]
    assert _n1b1b_waivers(result, case_id) == [{"change": "BC-21", "scope": 0, "matched": 1}]
    assert _n1b1b_waivers(result, guard_case) == [{"change": "BC-21", "scope": 0, "matched": 1}]
    verdict, _reason, notes = _n1b_combine(result, registered=registered)
    assert verdict == "FAIL"
    assert _n1b1b_unregistered(case_id, "call[0].sessions.0.state") in notes
    assert _n1b1b_unregistered(guard_case, "call[0].sessions.0.zone_state") in notes


def test_field_scope_all_registered_passes(tmp_path: Path):
    # 只有 transport_health 的差異（A 缺、B 有）：全部被遮罩，沒有差異；waivers_applied 記錄範圍；combine 為 PASS。
    case_id = _N1B1B_CASE
    bc_path = _n1b1b_bc_file(tmp_path, _n1b1b_change("BC-21", cases=[case_id], ab_fields=[
        _n1b1b_scope([case_id], "present_only_in_b", "sessions.*.transport_health"),
    ]))
    a_dir, b_dir = _n1b1b_pair(tmp_path, {case_id: (
        [_n1b1b_list_call([{"state": "READY"}])],
        [_n1b1b_list_call([{"state": "READY", "transport_health": {"status": "ok"}}])],
    )})

    result, registered = _n1b1b_diff(a_dir, b_dir, {case_id}, bc_path)

    assert result["differences"] == []
    assert result["ok"] is True
    assert result["waivers_applied"] == {case_id: [{"change": "BC-21", "scope": 0, "matched": 1}]}
    assert _n1b_combine(result, registered=registered)[:2] == ("PASS", None)


def test_present_only_in_b_keeps_value_change(tmp_path: Path):
    # F-4：兩側都有非 null 的 transport_health、status 不同 → 不是「只在 B 才有」，照常比較；差異保留，判 FAIL。
    # 正向前提：同一範圍對 A 缺、B 有的變體確實吸收（現況整案吸收，這個前提不成立）。
    keep_case, absorbed_case = "n1b1b-both-have-health", "n1b1b-only-b-has-health"
    bc_path = _n1b1b_bc_file(tmp_path, _n1b1b_change("BC-21", cases=[keep_case, absorbed_case], ab_fields=[
        _n1b1b_scope([keep_case, absorbed_case], "present_only_in_b", "sessions.*.transport_health"),
    ]))
    a_dir, b_dir = _n1b1b_pair(tmp_path, {
        keep_case: (
            [_n1b1b_list_call([{"transport_health": {"status": "ok"}}])],
            [_n1b1b_list_call([{"transport_health": {"status": "degraded"}}])],
        ),
        absorbed_case: (
            [_n1b1b_list_call([{"state": "READY"}])],
            [_n1b1b_list_call([{"state": "READY", "transport_health": {"status": "ok"}}])],
        ),
    })

    result, registered = _n1b1b_diff(a_dir, b_dir, {keep_case, absorbed_case}, bc_path)

    assert _n1b1b_case_paths(result, absorbed_case) == []
    assert _n1b1b_waivers(result, absorbed_case) == [{"change": "BC-21", "scope": 0, "matched": 1}]
    assert _n1b1b_case_paths(result, keep_case) == ["call[0].sessions.0.transport_health.status"]
    assert [item["registered_change"] for item in result["differences"]] == [None]
    assert _n1b1b_waivers(result, keep_case) == []
    verdict, _reason, notes = _n1b_combine(result, registered=registered)
    assert verdict == "FAIL"
    assert _n1b1b_unregistered(keep_case, "call[0].sessions.0.transport_health.status") in notes


def test_present_only_null_counts_as_absent(tmp_path: Path):
    # F-4：A 為 null、B 為物件 → 視同 A 缺該節點，吸收。方向對照：A 為物件、B 為 null → A 非 null，不是「只在 B 才有」，保留差異。
    absorbed_case, keep_case = "n1b1b-a-null-b-object", "n1b1b-a-object-b-null"
    bc_path = _n1b1b_bc_file(tmp_path, _n1b1b_change("BC-21", cases=[absorbed_case, keep_case], ab_fields=[
        _n1b1b_scope([absorbed_case, keep_case], "present_only_in_b", "sessions.*.transport_health"),
    ]))
    health = {"status": "ok"}
    a_dir, b_dir = _n1b1b_pair(tmp_path, {
        absorbed_case: (
            [_n1b1b_list_call([{"transport_health": None}])],
            [_n1b1b_list_call([{"transport_health": health}])],
        ),
        keep_case: (
            [_n1b1b_list_call([{"transport_health": health}])],
            [_n1b1b_list_call([{"transport_health": None}])],
        ),
    })

    result, registered = _n1b1b_diff(a_dir, b_dir, {absorbed_case, keep_case}, bc_path)

    assert _n1b1b_case_paths(result, absorbed_case) == []
    assert _n1b1b_waivers(result, absorbed_case) == [{"change": "BC-21", "scope": 0, "matched": 1}]
    assert _n1b1b_case_paths(result, keep_case) == ["call[0].sessions.0.transport_health"]
    assert [item["registered_change"] for item in result["differences"]] == [None]
    verdict, _reason, notes = _n1b_combine(result, registered=registered)
    assert verdict == "FAIL"
    assert _n1b1b_unregistered(keep_case, "call[0].sessions.0.transport_health") in notes


def test_present_only_in_a_symmetric(tmp_path: Path):
    # 編排者補充列（F-4 的 present_only_in_a 與 present_only_in_b 對稱）：
    # B 缺該節點或為 null、A 有且非 null → 吸收；兩側都有非 null 值且不同 → 差異保留；
    # 方向對照：A 缺、B 有（那是 present_only_in_b 的情形）→ present_only_in_a 不吸收。
    absorbed = {"b-missing": "n1b1b-pa-b-missing", "b-null": "n1b1b-pa-b-null"}
    keep_both, keep_reverse = "n1b1b-pa-both-values", "n1b1b-pa-a-missing"
    cases = [*absorbed.values(), keep_both, keep_reverse]
    bc_path = _n1b1b_bc_file(tmp_path, _n1b1b_change("BC-21", cases=cases, ab_fields=[
        _n1b1b_scope(cases, "present_only_in_a", "sessions.*.transport_health"),
    ]))
    health = {"status": "ok"}
    a_dir, b_dir = _n1b1b_pair(tmp_path, {
        absorbed["b-missing"]: (
            [_n1b1b_list_call([{"state": "READY", "transport_health": health}])],
            [_n1b1b_list_call([{"state": "READY"}])],
        ),
        absorbed["b-null"]: (
            [_n1b1b_list_call([{"state": "READY", "transport_health": health}])],
            [_n1b1b_list_call([{"state": "READY", "transport_health": None}])],
        ),
        keep_both: (
            [_n1b1b_list_call([{"transport_health": {"status": "ok"}}])],
            [_n1b1b_list_call([{"transport_health": {"status": "degraded"}}])],
        ),
        keep_reverse: (
            [_n1b1b_list_call([{"state": "READY"}])],
            [_n1b1b_list_call([{"state": "READY", "transport_health": health}])],
        ),
    })

    result, registered = _n1b1b_diff(a_dir, b_dir, set(cases), bc_path)

    for case_id in absorbed.values():
        assert _n1b1b_case_paths(result, case_id) == [], case_id
        assert _n1b1b_waivers(result, case_id) == [{"change": "BC-21", "scope": 0, "matched": 1}], case_id
    assert _n1b1b_case_paths(result, keep_both) == ["call[0].sessions.0.transport_health.status"]
    assert _n1b1b_case_paths(result, keep_reverse) == ["call[0].sessions.0.transport_health"]
    assert all(item["registered_change"] is None for item in result["differences"])
    verdict, _reason, notes = _n1b_combine(result, registered=registered)
    assert verdict == "FAIL"
    assert _n1b1b_unregistered(keep_both, "call[0].sessions.0.transport_health.status") in notes
    assert _n1b1b_unregistered(keep_reverse, "call[0].sessions.0.transport_health") in notes


@pytest.mark.parametrize("layer", ["runtime"], ids=["runtime"])
def test_field_scope_cannot_waive_wal_records(tmp_path: Path, layer: str):
    # F-13 執行期（C＋D 列的 runtime 半：static 半在 tests/test_contracts_catalog.py，同名、同為單一參數）：
    # ``any`` 遮罩路徑 history，其子樹含 WAL 記錄形狀（同時帶 payload_b64 與 crc32 鍵）的物件且兩側不同 → 這個遮罩對該子樹不生效，
    # 差異保留並記 note ``field scope cannot waive WAL records: <BC>[<i>]``。
    # 範圍以 loader 直接注入（繞過 catalog，catalog 的靜態檢查只擋路徑首段 records）。
    # 正向前提：同一範圍對不含 WAL 記錄形狀的 history 子樹確實吸收。
    wal_case, plain_case = "n1b1b-history-wal-records", "n1b1b-history-plain"
    bc_path = _n1b1b_bc_file(tmp_path, _n1b1b_change("BC-21", cases=[wal_case, plain_case], ab_fields=[
        _n1b1b_scope([wal_case, plain_case], "any", "history"),
    ]))
    a_dir, b_dir = _n1b1b_pair(tmp_path, {
        wal_case: (
            [_call(_N1B_LIST, {"ok": True, "history": [wal_record(1, payload=b"alpha")]})],
            [_call(_N1B_LIST, {"ok": True, "history": [wal_record(1, payload=b"bravo")]})],
        ),
        plain_case: (
            [_call(_N1B_LIST, {"ok": True, "history": [{"seq": 1, "note": "alpha"}]})],
            [_call(_N1B_LIST, {"ok": True, "history": [{"seq": 1, "note": "bravo"}]})],
        ),
    })

    result, registered = _n1b1b_diff(a_dir, b_dir, {wal_case, plain_case}, bc_path)

    assert _n1b1b_case_paths(result, plain_case) == []
    assert _n1b1b_waived_ids(result, plain_case) == [("BC-21", 0)]
    wal_paths = _n1b1b_case_paths(result, wal_case)
    assert wal_paths and all(path.startswith("call[0].history.0.") for path in wal_paths), wal_paths
    assert all(item["registered_change"] is None for item in result["differences"])
    assert _n1b1b_waivers(result, wal_case) == []
    verdict, _reason, notes = _n1b_combine(result, registered=registered)
    assert verdict == "FAIL"
    assert "field scope cannot waive WAL records: BC-21[0]" in _n1b_text(result, notes)
    assert any(note.startswith(f"unregistered difference: {wal_case} call[0].history.0.") for note in notes), notes


def test_scope_limited_to_listed_cases(tmp_path: Path):
    # F-5：範圍只對 ``cases`` 內的案生效。兩案都在 BC 的 case_ids 內、差異相同，但只有一案列在 ab_fields.cases
    # （證明決定是否吸收的是 ``cases``，不是 ``case_ids``）。不在 cases 內的案 → FAIL，未登記。
    listed_case, unlisted_case = "n1b1b-listed-case", "n1b1b-unlisted-case"
    bc_path = _n1b1b_bc_file(tmp_path, _n1b1b_change("BC-21", cases=[listed_case, unlisted_case], ab_fields=[
        _n1b1b_scope([listed_case], "present_only_in_b", "sessions.*.transport_health"),
    ]))
    pair = (
        [_n1b1b_list_call([{"state": "READY"}])],
        [_n1b1b_list_call([{"state": "READY", "transport_health": {"status": "ok"}}])],
    )
    a_dir, b_dir = _n1b1b_pair(tmp_path, {listed_case: pair, unlisted_case: pair})

    result, registered = _n1b1b_diff(a_dir, b_dir, {listed_case, unlisted_case}, bc_path)

    assert _n1b1b_case_paths(result, listed_case) == []
    assert _n1b1b_waivers(result, listed_case) == [{"change": "BC-21", "scope": 0, "matched": 1}]
    assert _n1b1b_case_paths(result, unlisted_case) == ["call[0].sessions.0.transport_health"]
    assert [item["registered_change"] for item in result["differences"]] == [None]
    assert _n1b1b_waivers(result, unlisted_case) == []
    verdict, _reason, notes = _n1b_combine(result, registered=registered)
    assert verdict == "FAIL"
    assert _n1b1b_unregistered(unlisted_case, "call[0].sessions.0.transport_health") in notes


def test_scope_limited_by_command_prefix(tmp_path: Path):
    # F-5：範圍帶 ``commands: [[log, tail-raw]]`` 時，只對邏輯 argv 以該前綴開頭的呼叫生效。
    # 同一案兩個呼叫都有同樣的 transport_health 差異：``log tail-raw`` 那筆吸收（正向前提），``session list`` 那筆 FAIL。
    case_id = _N1B1B_CASE
    bc_path = _n1b1b_bc_file(tmp_path, _n1b1b_change("BC-21", cases=[case_id], ab_fields=[
        _n1b1b_scope([case_id], "present_only_in_b", "transport_health", commands=[["log", "tail-raw"]]),
    ]))
    health = {"status": "ok"}
    list_a = _call(_N1B_LIST, {"ok": True})
    list_b = _call(_N1B_LIST, {"ok": True, "transport_health": health})
    tail_a = _call(_N1B_TAIL_RAW, {"ok": True, "records": [], "returned": 0})
    tail_b = _call(_N1B_TAIL_RAW, {"ok": True, "records": [], "returned": 0, "transport_health": health})
    a_dir, b_dir = _n1b1b_pair(tmp_path, {case_id: ([list_a, tail_a], [list_b, tail_b])})

    result, registered = _n1b1b_diff(a_dir, b_dir, {case_id}, bc_path)

    assert result["integrity"] == {"a": True, "b": True}, result["integrity_problems"]
    assert _n1b1b_case_paths(result, case_id) == ["call[0].transport_health"]
    assert [item["registered_change"] for item in result["differences"]] == [None]
    assert _n1b1b_waivers(result, case_id) == [{"change": "BC-21", "scope": 0, "matched": 1}]
    verdict, _reason, notes = _n1b_combine(result, registered=registered)
    assert verdict == "FAIL"
    assert _n1b1b_unregistered(case_id, "call[0].transport_health") in notes


def test_wildcard_matches_list_index_only(tmp_path: Path):
    # 路徑表示法：``*`` 只比對清單索引，不比對物件鍵。範圍 sessions.*.x 對 ``sessions`` 為清單的回應吸收（正向前提），
    # 對 ``sessions.foo.x``（物件鍵）不吸收。
    list_case, object_case = "n1b1b-sessions-list", "n1b1b-sessions-object"
    bc_path = _n1b1b_bc_file(tmp_path, _n1b1b_change("BC-21", cases=[list_case, object_case], ab_fields=[
        _n1b1b_scope([list_case, object_case], "any", "sessions.*.x"),
    ]))
    a_dir, b_dir = _n1b1b_pair(tmp_path, {
        list_case: (
            [_n1b1b_list_call([{"x": "a1"}])],
            [_n1b1b_list_call([{"x": "b1"}])],
        ),
        object_case: (
            [_n1b1b_list_call({"foo": {"x": "a1"}})],
            [_n1b1b_list_call({"foo": {"x": "b1"}})],
        ),
    })

    result, registered = _n1b1b_diff(a_dir, b_dir, {list_case, object_case}, bc_path)

    assert _n1b1b_case_paths(result, list_case) == []
    assert _n1b1b_waived_ids(result, list_case) == [("BC-21", 0)]
    assert _n1b1b_case_paths(result, object_case) == ["call[0].sessions.foo.x"]
    assert [item["registered_change"] for item in result["differences"]] == [None]
    assert _n1b1b_waivers(result, object_case) == []
    verdict, _reason, notes = _n1b_combine(result, registered=registered)
    assert verdict == "FAIL"
    assert _n1b1b_unregistered(object_case, "call[0].sessions.foo.x") in notes


def test_case_level_absolute_only_no_longer_absorbs(tmp_path: Path):
    # F-6（D＋V，一支測試同時驗兩層；取代既有 V 檔「整案吸收」的舊預期，見該檔的 §3.7 改寫）：
    # 案在 absolute_only BC 的 case_ids 內、沒有 ab_fields，有值差異，B PASS → 不再指派 registered_change，
    # diff 保留該差異，combine 判 FAIL，notes 為 ``unregistered difference``。
    case_id = "n1b1b-case-level-only"
    bc_path = _n1b1b_bc_file(tmp_path, _n1b1b_change("BC-06", cases=[case_id]))
    a_dir, b_dir = _n1b1b_pair(tmp_path, {case_id: (
        [_call(_N1B_LIST, {"ok": True, "state": "python"})],
        [_call(_N1B_LIST, {"ok": True, "state": "rust"})],
    )})

    result, registered = _n1b1b_diff(a_dir, b_dir, {case_id}, bc_path)

    assert registered == {"BC-06": "absolute_only"}
    assert [(item["path"], item["kind"], item["registered_change"]) for item in result["differences"]] == [
        ("call[0].state", "value", None),
    ]
    assert result.get("waivers_applied", {}) == {}
    verdict, _reason, notes = _n1b_combine(result, registered=registered)
    assert verdict == "FAIL"
    assert _n1b1b_unregistered(case_id, "call[0].state") in notes


def test_diff_participation_case_reason_kept(tmp_path: Path):
    # F-6（D＋V，行為不變）：案在 diff BC 的 case_ids 內、有值差異 → 沿用該 change（registered_change=BC-01），
    # combine 判 FAIL，notes 為 ``both-scope change differs: <BC> <case>``。
    # 本列在紅燈 commit 就是綠的：它釘住 F-6 移除整案吸收時不得動到 diff 參與方式（不為了變紅而加無關斷言）。
    case_id = "n1b1b-diff-participation"
    bc_path = _n1b1b_bc_file(tmp_path, _n1b1b_change("BC-01", cases=[case_id], participation="diff"))
    a_dir, b_dir = _n1b1b_pair(tmp_path, {case_id: (
        [_call(_N1B_LIST, {"ok": True, "state": "python"})],
        [_call(_N1B_LIST, {"ok": True, "state": "rust"})],
    )})

    result, registered = _n1b1b_diff(a_dir, b_dir, {case_id}, bc_path)

    assert registered == {"BC-01": "diff"}
    assert [(item["path"], item["kind"], item["registered_change"]) for item in result["differences"]] == [
        ("call[0].state", "value", "BC-01"),
    ]
    verdict, _reason, notes = _n1b_combine(result, registered=registered)
    assert verdict == "FAIL"
    assert f"both-scope change differs: BC-01 {case_id}" in notes


@pytest.mark.parametrize("kind", ["verdict", "call_count", "argv", "rc"])
def test_structural_kinds_not_waivable(tmp_path: Path, kind: str):
    # F-2：只有 kind == "value" 的差異能被欄位範圍吸收；verdict、call_count、argv、rc 不能。
    # 範圍 [0] ``any state`` 遮罩一處 value 差異（正向前提：範圍確實命中）。
    # 範圍 [1] 的路徑與結構類差異的路徑（去掉 ``call[i].`` 前綴）同名：回應內刻意帶同名的鍵（rc、argv、comparison.verdict）、
    # 兩側值不同，所以範圍 [1] 命中那個 value 節點；但同名的結構類差異（call[0].rc、call[0].argv、comparison.verdict）必須保留，
    # 且不得指派 registered_change（F-6）。若實作以差異路徑字串去比對範圍而不看 kind，這裡會被吸收。
    # call_count 的差異路徑 ``call[1]`` 去掉前綴後是空字串，沒有合法的範圍路徑可以同名，只驗範圍 [0]（SPEC-GAP）。
    case_id = f"n1b1b-structural-{kind.replace('_', '-')}"
    same_name_path = {"verdict": "comparison.verdict", "argv": "argv", "rc": "rc"}.get(kind)
    scopes = [_n1b1b_scope([case_id], "any", "state")]
    if same_name_path is not None:
        scopes.append(_n1b1b_scope([case_id], "any", same_name_path))
    bc_path = _n1b1b_bc_file(tmp_path, _n1b1b_change("BC-21", cases=[case_id], ab_fields=scopes))

    def response(value: str) -> dict:
        body: dict = {"ok": True, "state": value}
        if kind == "rc":
            body["rc"] = value
        elif kind == "argv":
            body["argv"] = value
        elif kind == "verdict":
            body["comparison"] = {"verdict": value}
        return body

    a_calls = [_call(_N1B_LIST, response("python"))]
    b_calls = [_call(_N1B_LIST, response("rust"))]
    b_kwargs: dict = {}
    if kind == "verdict":
        b_kwargs = {"verdict": "FAIL", "reason": "candidate command failed"}
    elif kind == "call_count":
        b_calls = [*b_calls, _n1b_plain()]
    elif kind == "argv":
        b_calls = [_call(["serialwrap", "session", "status"], response("rust"))]
    elif kind == "rc":
        b_calls = [_call(_N1B_LIST, response("rust"), rc=1)]
    a_dir, b_dir = tmp_path / "a", tmp_path / "b"
    _n1b_run(a_dir, case_id, "a", calls=a_calls)
    _n1b_run(b_dir, case_id, "b", calls=b_calls, **b_kwargs)

    result, registered = _n1b1b_diff(a_dir, b_dir, {case_id}, bc_path)

    assert [item for item in result["differences"] if item["case"] == case_id and item["kind"] == "value"] == []
    expected_scopes = [("BC-21", index) for index in range(len(scopes))]
    assert _n1b1b_waived_ids(result, case_id) == expected_scopes
    kept = [item for item in result["differences"] if item["case"] == case_id and item["kind"] == kind]
    assert len(kept) == 1, result["differences"]
    assert kept[0]["registered_change"] is None
    assert kept[0]["path"] == {
        "verdict": "comparison.verdict", "call_count": "call[1]", "argv": "call[0].argv", "rc": "call[0].rc",
    }[kind]
    verdict, _reason, _notes = _n1b_combine(result, registered=registered, b_status="FAIL" if kind == "verdict" else "PASS")
    assert verdict == "FAIL"


def test_multiple_bcs_scope_same_case(tmp_path: Path):
    # F-7：兩個 absolute_only 的替身 BC 各自登記同一案的不同欄位（alpha／beta），另有重疊路徑 shared（兩個 BC 都登記）。
    # 全部吸收；重疊處的 waivers_applied 列出兩個 change。案例只掛在 BC-A 的 case_ids（catalog 規定 case_ids 全檔唯一，
    # ab_fields.cases 與 case_ids 彼此獨立，可以跨 BC 重複）。
    case_id = "n1b1b-multi-bc-case"
    bc_path = _n1b1b_bc_file(
        tmp_path,
        _n1b1b_change("BC-21", cases=[case_id], ab_fields=[
            _n1b1b_scope([case_id], "any", "sessions.*.alpha"),
            _n1b1b_scope([case_id], "any", "sessions.*.shared"),
        ]),
        _n1b1b_change("BC-22", cases=[], ab_fields=[
            _n1b1b_scope([case_id], "any", "sessions.*.shared"),
            _n1b1b_scope([case_id], "any", "sessions.*.beta"),
        ]),
    )
    a_dir, b_dir = _n1b1b_pair(tmp_path, {case_id: (
        [_n1b1b_list_call([{"alpha": 1, "beta": 1, "shared": 1}])],
        [_n1b1b_list_call([{"alpha": 2, "beta": 2, "shared": 2}])],
    )})

    result, registered = _n1b1b_diff(a_dir, b_dir, {case_id}, bc_path)

    assert result["differences"] == []
    assert _n1b1b_waived_ids(result, case_id) == [("BC-21", 0), ("BC-21", 1), ("BC-22", 0), ("BC-22", 1)]
    assert _n1b_combine(result, registered=registered)[:2] == ("PASS", None)


def test_plain_mapping_case_changes_fail_closed(tmp_path: Path):
    # §3.1：``diff_l15`` 只在 ``isinstance(case_changes, CaseChanges)`` 時讀 field_scopes；其他 Mapping 一律視為沒有欄位範圍
    # （T6 替身回傳 plain dict 時 fail closed）。輸入同 ``test_field_scope_all_registered_passes``，但 case_changes 改傳 plain dict：
    # FAIL，未登記。正向前提：同樣的輸入傳 loader 的 ``CaseChanges`` 時全部吸收、PASS。
    case_id = _N1B1B_CASE
    bc_path = _n1b1b_bc_file(tmp_path, _n1b1b_change("BC-21", cases=[case_id], ab_fields=[
        _n1b1b_scope([case_id], "present_only_in_b", "sessions.*.transport_health"),
    ]))
    a_dir, b_dir = _n1b1b_pair(tmp_path, {case_id: (
        [_n1b1b_list_call([{"state": "READY"}])],
        [_n1b1b_list_call([{"state": "READY", "transport_health": {"status": "ok"}}])],
    )})

    scoped, registered = _n1b1b_diff(a_dir, b_dir, {case_id}, bc_path)
    assert scoped["differences"] == []
    assert _n1b_combine(scoped, registered=registered)[:2] == ("PASS", None)

    plain, _registered = _n1b1b_diff(a_dir, b_dir, {case_id}, bc_path, case_changes={case_id: "BC-21"})

    assert [(item["path"], item["registered_change"]) for item in plain["differences"]] == [
        ("call[0].sessions.0.transport_health", None),
    ]
    assert plain.get("waivers_applied", {}) == {}
    verdict, _reason, notes = _n1b_combine(plain, registered=registered)
    assert verdict == "FAIL"
    assert _n1b1b_unregistered(case_id, "call[0].sessions.0.transport_health") in notes


def test_unused_scope_is_note_only(tmp_path: Path):
    # F-8（D＋V，一支測試同時驗兩層）：從未命中的範圍記 note ``unused field scope: <BC>[<index>]``，不影響判定。
    # 範圍 [0] 命中（A 缺、B 有 transport_health）、範圍 [1] 的路徑從未出現：只有 [1] 記 note；沒有差異、combine 仍為 PASS。
    case_id = _N1B1B_CASE
    bc_path = _n1b1b_bc_file(tmp_path, _n1b1b_change("BC-21", cases=[case_id], ab_fields=[
        _n1b1b_scope([case_id], "present_only_in_b", "sessions.*.transport_health"),
        _n1b1b_scope([case_id], "any", "sessions.*.never_present"),
    ]))
    a_dir, b_dir = _n1b1b_pair(tmp_path, {case_id: (
        [_n1b1b_list_call([{"state": "READY"}])],
        [_n1b1b_list_call([{"state": "READY", "transport_health": {"status": "ok"}}])],
    )})

    result, registered = _n1b1b_diff(a_dir, b_dir, {case_id}, bc_path)

    assert result["differences"] == []
    assert result["waivers_applied"] == {case_id: [{"change": "BC-21", "scope": 0, "matched": 1}]}
    verdict, reason, notes = _n1b_combine(result, registered=registered)
    assert (verdict, reason) == ("PASS", None)
    text = _n1b_text(result, notes)
    assert "unused field scope: BC-21[1]" in text
    assert "unused field scope: BC-21[0]" not in text


def test_scope_applies_after_normalization(tmp_path: Path):
    # F-3：每個回應依序 R-M8 (a) → 正規化（根替換、mappings、volatile、具名轉換）→ 欄位範圍遮罩 → 比較。
    # 被遮罩的子樹 transport_health 內有 volatile 鍵（last_rx_at，正規化時刪除）與非 volatile 且兩側不同的 status；
    # 未遮罩的 interactive_id 要靠 mapping 才相等。結果沒有差異；範圍命中（正規化之後 transport_health 仍存在）。
    case_id = _N1B1B_CASE
    bc_path = _n1b1b_bc_file(tmp_path, _n1b1b_change("BC-21", cases=[case_id], ab_fields=[
        _n1b1b_scope([case_id], "any", "sessions.*.transport_health"),
    ]))
    a_dir, b_dir = _n1b1b_pair(tmp_path, {case_id: (
        [_n1b1b_list_call([{
            "interactive_id": "ia-a1",
            "transport_health": {"last_rx_at": "2026-12-01T00:00:00+00:00", "status": "ok"},
        }])],
        [_n1b1b_list_call([{
            "interactive_id": "ia-b7",
            "transport_health": {"last_rx_at": "2026-12-01T00:00:09+00:00", "status": "degraded"},
        }])],
    )})

    result, registered = _n1b1b_diff(a_dir, b_dir, {case_id}, bc_path)

    assert result["integrity"] == {"a": True, "b": True}, result["integrity_problems"]
    assert result["differences"] == []
    assert _n1b1b_waived_ids(result, case_id) == [("BC-21", 0)]
    assert _n1b_combine(result, registered=registered)[:2] == ("PASS", None)


# ---------------------------------------------------------------- Stage 3 D-PR1：比較器依處置表判定（機制設計 r4 §2.①、§3）
#
# 比較器以 ``diff_l15(..., disposition=<loader 讀出的表>, exit_id=..., platform=...)`` 取該（出口, 平台）的處置子集
# （DP-7）；規則檔不再帶 ``l15_case_scope``（以去掉該節的 repo 規則檔執行）。NA 紀錄為 v2（DP-6）。
# 被測的 loader 在函式內延遲 import，使紅燈為各測試自己的失敗。

_DPR1_BB = "p7-login-creds-fixed-then-attach-ready"      # FULL 的 contract-blackbox 案（不在 l15_case_scope）
_DPR1_BRIDGE = "co-01-line-buffering"                    # FULL 的 bridge 案（Linux 與 Windows L1.5 都有）
_DPR1_SHARED = "l15-half-prompt"                         # Linux 與 Windows L1.5 共同的 bridge 案
_DPR1_SC30 = "sc30-quiet-mid-login-aborts"               # 遷移的 NA_A 列（X-23 的形狀）


def _dpr1_module():
    return importlib.import_module("tools.stage3.disposition")


def _dpr1_table(tmp_path: Path, overrides=None):
    """依分母鎖寫合成處置檔（非 FULL 為 D-PR1 的 19 列，再套 ``{三元組: 欄位}``）並以唯一 loader 載入。"""
    mod = _dpr1_module()
    lock = fd.load_lock()
    rows = fd.rows_for(lock)
    for triple, fields in (overrides or {}).items():
        rows = fd.replace_row(rows, *triple, **fields)
    path = tmp_path / "disposition.yaml"
    fd.write(path, fd.document(rows))
    return mod.load_disposition(path, lock=lock, case_runners=fd.case_runners())


def _dpr1_rules(tmp_path: Path) -> Path:
    """repo 規則檔去掉 ``l15_case_scope``：處置改由處置表表達後，比較器不得再依賴這一節。"""
    rules = yaml.safe_load(RULES_PATH.read_bytes())
    rules.pop("l15_case_scope", None)
    path = tmp_path / "rules-without-case-scope.yaml"
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_bytes(yaml.safe_dump(rules, allow_unicode=True, sort_keys=False).encode("utf-8"))
    return path


def _dpr1_diff(a_dir: Path, b_dir: Path, required, table, tmp_path: Path, *, exit_id=fd.LINUX_L15,
               platform="linux"):
    return diff_l15(
        a_dir, b_dir, registered={}, case_changes={}, required_case_ids=set(required),
        rules_path=_dpr1_rules(tmp_path), disposition=table, exit_id=exit_id, platform=platform,
    )


def _dpr1_na(report_dir: Path, case_id: str, table, code: str, *, runner: str = "contract-blackbox") -> Path:
    return fd.write_na_run_v2(report_dir, case_id, runner=runner, disposition=code, disposition_sha256=table.sha256)


# ---- T-06：l15_case_scope 遷移等價（G1 形狀合成報告；舊機制輸出為 43fd958c 實算的 golden）

_T06_PLAIN = "p7-login-creds-fixed-then-attach-ready"     # FULL 控制案：兩側相同
_T06_DIFF = "p7-events-rule-crud-and-reload"              # FULL 控制案：state READY／ATTACHED 差異
_T06_B_FAIL = "sc28-console-backend-env"                  # a_side 案 B 側 FAIL（產品失敗）
_T06_GOLDEN = ROOT / "tests" / "fixtures" / "stage3_dpr1_l15_case_scope_old_output.json"
_T06_LIST_CODE = {"a_side": "NA_A", "both_sides": "NA_BOTH"}


def _t06_cases() -> list[str]:
    return sorted({*fd.MIGRATED_CODES, _T06_PLAIN, _T06_DIFF})


def _t06_list_call(state: str) -> dict:
    return _call(_N1B_LIST, {"ok": True, "sessions": [{"com": "COM0", "state": state}]})


def _t06_write_reports(base: Path, write_na) -> tuple[Path, Path]:
    """G1 形狀的合成報告：遷移的 16 案＋兩個 FULL 控制案；``write_na(report_dir, case_id, list_name)`` 寫 NA 紀錄。

    - verdict_only 7 案：兩側零觀測、PASS；
    - a_side 8 案：A 側 NA 紀錄；B 側 1 筆觀測（避開 DP-8 改變的零觀測形狀），sc28 為 FAIL、其餘 PASS；
    - both_sides 1 案：兩側 NA 紀錄；
    - FULL 控制案：一案兩側相同，一案 ``state`` 不同（未登記差異）。
    """
    a_dir, b_dir = base / "a", base / "b"
    for case_id in fd.MIGRATED_VERDICT_ONLY:
        _n1b_run(a_dir, case_id, "a", calls=[])
        _n1b_run(b_dir, case_id, "b", calls=[])
    for case_id in fd.MIGRATED_A_SIDE:
        write_na(a_dir, case_id, "a_side")
        _n1b_run(b_dir, case_id, "b", calls=[_n1b_plain()], verdict="FAIL" if case_id == _T06_B_FAIL else "PASS")
    for case_id in fd.MIGRATED_BOTH_SIDES:
        write_na(a_dir, case_id, "both_sides")
        write_na(b_dir, case_id, "both_sides")
    _n1b_run(a_dir, _T06_PLAIN, "a", calls=[_n1b_plain()])
    _n1b_run(b_dir, _T06_PLAIN, "b", calls=[_n1b_plain()])
    _n1b_run(a_dir, _T06_DIFF, "a", calls=[_t06_list_call("READY")])
    _n1b_run(b_dir, _T06_DIFF, "b", calls=[_t06_list_call("ATTACHED")])
    return a_dir, b_dir


def _t06_view(result: dict, keys, *, old: bool) -> dict:
    """逐欄比較的視圖：略過 ``*_sha256``（規則檔與處置檔本來就不同）與 ``schema_version``；
    舊輸出的 ``not_applicable`` 清單名換成處置碼（a_side → NA_A、both_sides → NA_BOTH）。"""
    data = json.loads(json.dumps(result, ensure_ascii=False, sort_keys=True))
    view = {}
    for key in sorted(keys):
        if key.endswith("_sha256") or key == "schema_version":
            continue
        value = copy.deepcopy(data[key])
        if key == "not_applicable" and old:
            value = {side: {case: _T06_LIST_CODE[name] for case, name in cases.items()} for side, cases in value.items()}
        view[key] = value
    return view


def test_l15_case_scope_migration_equivalent(tmp_path: Path):
    """T-06（§5 遷移）：現行 16 案改由處置表表達，G1 形狀合成報告的比較輸出與舊機制逐欄相等，combine 判定相同。

    舊機制輸出存於 golden（43fd958c 的 ``diff_l15``＋``ab_normalization.yaml`` approved_revision 5 的
    ``l15_case_scope``、v1 NA 紀錄實算）；新機制以 repo 處置檔、v2 NA 紀錄、去掉 ``l15_case_scope`` 的規則檔計算。
    另核對 repo 處置檔 16 案的處置碼即舊清單的對應。
    """
    golden = json.loads(_T06_GOLDEN.read_text(encoding="utf-8"))
    old = golden["diff"]
    assert golden["required_case_ids"] == _t06_cases()
    assert golden["l15_case_scope"]["verdict_only"] == list(fd.MIGRATED_VERDICT_ONLY)
    assert golden["l15_case_scope"]["not_applicable"] == {
        "a_side": list(fd.MIGRATED_A_SIDE), "both_sides": list(fd.MIGRATED_BOTH_SIDES)}
    # golden 不是空殼：有 NA、verdict-only、未登記差異與 B 側產品失敗。
    assert sorted(old["not_applicable"]["a"]) == sorted([*fd.MIGRATED_A_SIDE, *fd.MIGRATED_BOTH_SIDES])
    assert old["not_applicable"]["b"] == {fd.MIGRATED_BOTH_SIDES[0]: "both_sides"}
    assert old["verdict_only_cases"] == sorted(fd.MIGRATED_VERDICT_ONLY)
    assert old["differences"] and all(item["case"] == _T06_DIFF for item in old["differences"])
    assert [(row["side"], row["case"]) for row in old["product_failures"]] == [("b", _T06_B_FAIL)]
    assert golden["combine"]["verdict"] == "FAIL"

    mod = _dpr1_module()
    lock = fd.load_lock()
    table = mod.load_disposition(fd.CONTRACT_PATH, lock=lock, case_runners=fd.case_runners())
    for case_id, code in fd.MIGRATED_CODES.items():
        assert fd.code_of(table.rows[(fd.LINUX_L15, "linux", case_id)]) == code, case_id

    a_dir, b_dir = _t06_write_reports(
        tmp_path / "new", lambda report_dir, case_id, list_name: _dpr1_na(
            report_dir, case_id, table, _T06_LIST_CODE[list_name]))
    new = _dpr1_diff(a_dir, b_dir, golden["required_case_ids"], table, tmp_path)

    assert new["disposition_sha256"] == table.sha256
    assert _t06_view(new, old.keys(), old=False) == _t06_view(old, old.keys(), old=True)
    verdict, reason_code, notes = _n1b_combine(new, b_status="FAIL")
    assert [verdict, reason_code, notes] == [
        golden["combine"]["verdict"], golden["combine"]["reason_code"], golden["combine"]["notes"]]


def test_na_record_accepted_for_bridge_runner(tmp_path: Path):
    """T-07（DP-6）：bridge 案帶 v2 NA 紀錄 → 接受（現況 NA 紀錄限 runner=contract-blackbox，bridge 一律當 bridge run 載入）。

    處置表把 bridge 案 co-01 標 NA_A：A 側只有 v2 NA 紀錄，B 側照常執行；FULL 的 blackbox 控制案兩側都執行。
    """
    table = _dpr1_table(tmp_path, {(fd.LINUX_L15, "linux", _DPR1_BRIDGE): fd.na_a_fields()})
    a_dir, b_dir = tmp_path / "a", tmp_path / "b"
    _dpr1_na(a_dir, _DPR1_BRIDGE, table, fd.NA_A, runner="bridge")
    fakes.write_run(b_dir, _DPR1_BRIDGE, side="b", runner="bridge", calls=[_n1b_plain()])
    _n1b_run(a_dir, _DPR1_BB, "a", calls=[_n1b_plain()])
    _n1b_run(b_dir, _DPR1_BB, "b", calls=[_n1b_plain()])

    result = _dpr1_diff(a_dir, b_dir, {_DPR1_BRIDGE, _DPR1_BB}, table, tmp_path)

    assert result["integrity"] == {"a": True, "b": True}, result["integrity_problems"]
    assert result["not_applicable"] == {"a": {_DPR1_BRIDGE: fd.NA_A}, "b": {}}
    assert result["a_cases"] == {_DPR1_BB: "PASS"}
    assert result["b_cases"] == {_DPR1_BB: "PASS", _DPR1_BRIDGE: "PASS"}
    assert result["disposition_sha256"] == table.sha256
    assert _n1b_combine(result)[:2] == ("PASS", None)


def test_na_record_runner_must_match_suite(tmp_path: Path):
    """T-08（DP-6）：blackbox 案帶 runner=bridge 的 NA 紀錄 → 拒收。

    同一節點另核對 NA 紀錄的其他拒收條件：v1 紀錄（``stage3-runner-observation.v1`` 不再接受）、
    ``disposition_sha256`` 與本次處置檔不符、處置碼與處置表不符。各情況 A 側 integrity=false、NA 不被接受、判 INFRA。
    正向前提：runner=contract-blackbox 的 v2 紀錄被接受。
    """
    table = _dpr1_table(tmp_path)
    case_id = _DPR1_SC30

    def compare(label: str, write_a) -> dict:
        base = tmp_path / label
        write_a(base / "a")
        _n1b_run(base / "b", case_id, "b", calls=[_n1b_plain()])
        return _dpr1_diff(base / "a", base / "b", {case_id}, table, base)

    accepted = compare("accepted", lambda report_dir: _dpr1_na(report_dir, case_id, table, fd.NA_A))
    assert accepted["integrity"] == {"a": True, "b": True}, accepted["integrity_problems"]
    assert accepted["not_applicable"]["a"] == {case_id: fd.NA_A}

    defects = {
        "runner_bridge": lambda report_dir: _dpr1_na(report_dir, case_id, table, fd.NA_A, runner="bridge"),
        "schema_v1": lambda report_dir: fakes.write_not_applicable_run(
            report_dir, case_id, list_name="a_side", scope_sha256=fakes.l15_case_scope_sha256(_n1b_scope())),
        "sha_mismatch": lambda report_dir: fd.write_na_run_v2(
            report_dir, case_id, runner="contract-blackbox", disposition=fd.NA_A, disposition_sha256="0" * 64),
        "code_mismatch": lambda report_dir: _dpr1_na(report_dir, case_id, table, fd.NA_BOTH),
    }
    for label, writer in defects.items():
        result = compare(label, writer)
        assert result["integrity"]["a"] is False, label
        assert result["not_applicable"]["a"] == {}, label
        assert any(case_id in str(item) for item in result["integrity_problems"]["a"]), (label, result["integrity_problems"])
        assert _n1b_combine(result)[0] == "INFRA_ERROR", label


def test_disposition_platform_specific(tmp_path: Path):
    """T-09（DP-7）：同案 Linux FULL、Windows NA_BOTH → 只在 Windows 不配對。

    Windows：兩側 v2 NA 紀錄被接受、該案不進 ``a_cases``／``b_cases``；Linux：兩側照常執行、配對比較；
    Linux 若寫 NA 紀錄則不被接受（該列在 Linux 是 FULL）。
    """
    case_id = _DPR1_SHARED
    table = _dpr1_table(tmp_path, {(fd.WINDOWS_L15, "windows", case_id): fd.na_both_fields()})
    assert fd.code_of(table.rows[(fd.LINUX_L15, "linux", case_id)]) == fd.FULL
    assert fd.code_of(table.rows[(fd.WINDOWS_L15, "windows", case_id)]) == fd.NA_BOTH

    win = tmp_path / "windows"
    for side in ("a", "b"):
        _dpr1_na(win / side, case_id, table, fd.NA_BOTH, runner="bridge")
    windows = _dpr1_diff(win / "a", win / "b", {case_id}, table, win, exit_id=fd.WINDOWS_L15, platform="windows")
    assert windows["integrity"] == {"a": True, "b": True}, windows["integrity_problems"]
    assert windows["not_applicable"] == {"a": {case_id: fd.NA_BOTH}, "b": {case_id: fd.NA_BOTH}}
    assert windows["a_cases"] == {} and windows["b_cases"] == {}

    lin = tmp_path / "linux"
    for side in ("a", "b"):
        fakes.write_run(lin / side, case_id, side=side, runner="bridge", calls=[_n1b_plain()])
    linux = _dpr1_diff(lin / "a", lin / "b", {case_id}, table, lin)
    assert linux["integrity"] == {"a": True, "b": True}, linux["integrity_problems"]
    assert linux["not_applicable"] == {"a": {}, "b": {}}
    assert linux["a_cases"] == {case_id: "PASS"} and linux["b_cases"] == {case_id: "PASS"}

    lin_na = tmp_path / "linux-na"
    for side in ("a", "b"):
        _dpr1_na(lin_na / side, case_id, table, fd.NA_BOTH, runner="bridge")
    rejected = _dpr1_diff(lin_na / "a", lin_na / "b", {case_id}, table, lin_na)
    assert rejected["integrity"] == {"a": False, "b": False}
    assert rejected["not_applicable"] == {"a": {}, "b": {}}


def test_na_a_b_side_zero_observation_not_integrity(tmp_path: Path):
    """T-10（DP-8）：sc30 形狀（A 側 NA、B 側 PASS 且 0 觀測）→ 不記 ``cli_observations[0]``，integrity.b 為 true。

    對照：同樣 B 側零觀測的 FULL 案照舊記 ``missing required observation: cli_observations[0]``（DP-8 只放寬 NA_A）。
    """
    table = _dpr1_table(tmp_path)
    assert fd.code_of(table.rows[(fd.LINUX_L15, "linux", _DPR1_SC30)]) == fd.NA_A
    a_dir, b_dir = tmp_path / "na-a" / "a", tmp_path / "na-a" / "b"
    _dpr1_na(a_dir, _DPR1_SC30, table, fd.NA_A)
    _n1b_run(b_dir, _DPR1_SC30, "b", calls=[])

    result = _dpr1_diff(a_dir, b_dir, {_DPR1_SC30}, table, tmp_path / "na-a")

    assert not _has_problem(result, "b", "missing required observation: cli_observations[0]"), result["integrity_problems"]
    assert result["integrity"] == {"a": True, "b": True}, result["integrity_problems"]
    assert result["b_cases"] == {_DPR1_SC30: "PASS"}
    assert _n1b_combine(result)[:2] == ("PASS", None)

    ctrl = tmp_path / "full"
    _n1b_run(ctrl / "a", _DPR1_BB, "a", calls=[])
    _n1b_run(ctrl / "b", _DPR1_BB, "b", calls=[])
    control = _dpr1_diff(ctrl / "a", ctrl / "b", {_DPR1_BB}, table, ctrl)
    assert _has_problem(control, "b", "missing required observation: cli_observations[0]")


def test_na_a_b_side_fail_is_product_failure(tmp_path: Path):
    """T-11（DP-4）：NA_A 案 B 側 FAIL → 進 ``product_failures``，combine 為 FAIL。

    以不在 ``l15_case_scope`` 的 blackbox 案在處置表標 NA_A，證明判定來自處置表。正向前提：A 側 NA 被接受；
    同形狀 B 側 PASS 時沒有產品失敗、判 PASS。
    """
    table = _dpr1_table(tmp_path, {(fd.LINUX_L15, "linux", _DPR1_BB): fd.na_a_fields()})
    results = {}
    for verdict in ("PASS", "FAIL"):
        base = tmp_path / verdict
        _dpr1_na(base / "a", _DPR1_BB, table, fd.NA_A)
        _n1b_run(base / "b", _DPR1_BB, "b", calls=[_n1b_plain()], verdict=verdict)
        results[verdict] = _dpr1_diff(base / "a", base / "b", {_DPR1_BB}, table, base)
        assert results[verdict]["integrity_problems"]["a"] == [], verdict
        assert results[verdict]["not_applicable"] == {"a": {_DPR1_BB: fd.NA_A}, "b": {}}, verdict

    assert results["PASS"]["product_failures"] == []
    assert _n1b_combine(results["PASS"])[:2] == ("PASS", None)
    assert [(row["side"], row["case"]) for row in results["FAIL"]["product_failures"]] == [("b", _DPR1_BB)]
    assert _n1b_combine(results["FAIL"], b_status="FAIL")[0] == "FAIL"


@pytest.mark.parametrize("evidence", ["blackbox_result", "bridge_run", "daemon_identity_row"])
def test_na_side_with_execution_evidence_is_violation(tmp_path: Path, evidence: str):
    """T-16a（DP-10 反向守門）：NA_A 列的 A 側出現引擎結果／bridge run 目錄／daemon 身分列 → 不計入；
    記 ``disposition violated: a <case> executed``，該側 integrity=false，判 INFRA。

    正向前提：同一案 A 側只有 v2 NA 紀錄時沒有違規。``daemon_identity_row``（D-PR3）：NA 紀錄本身合法，但同一 run
    目錄有本側啟動 daemon 時寫下的身分列，表示引擎其實跑過這一案。
    """
    case_id, runner = (_DPR1_BRIDGE, "bridge") if evidence == "bridge_run" else (_DPR1_BB, "contract-blackbox")
    table = _dpr1_table(tmp_path, {(fd.LINUX_L15, "linux", case_id): fd.na_a_fields()})

    clean = tmp_path / "clean"
    _dpr1_na(clean / "a", case_id, table, fd.NA_A, runner=runner)
    fakes.write_run(clean / "b", case_id, side="b", runner=runner, calls=[_n1b_plain()])
    accepted = _dpr1_diff(clean / "a", clean / "b", {case_id}, table, clean)
    assert accepted["integrity"] == {"a": True, "b": True}, accepted["integrity_problems"]

    base = tmp_path / "violated"
    if evidence == "daemon_identity_row":
        run_dir = _dpr1_na(base / "a", case_id, table, fd.NA_A, runner=runner)
        identity = run_dir / "source" / "daemon-identity.ndjson"
        identity.parent.mkdir(parents=True)
        identity.write_text(json.dumps({
            "role": "under_test", "pid": 4242, "image_path": "/bundle/py/bin/python3", "image_sha256": "a" * 64,
            "argv": ["/bundle/py/bin/python3", "-I", "-B", "/bundle/py/serialwrapd.py"], "in_install": True,
            "error": None,
        }) + "\n", encoding="utf-8")
    else:
        fakes.write_run(base / "a", case_id, side="a", runner=runner, calls=[_n1b_plain()])
    fakes.write_run(base / "b", case_id, side="b", runner=runner, calls=[_n1b_plain()])
    result = _dpr1_diff(base / "a", base / "b", {case_id}, table, base)

    assert _has_problem(result, "a", f"disposition violated: a {case_id} executed"), result["integrity_problems"]
    assert result["integrity"]["a"] is False
    assert case_id not in result["a_cases"] and case_id not in result["not_applicable"]["a"]
    assert _n1b_combine(result)[0] == "INFRA_ERROR"


@pytest.mark.parametrize("variant", ["all_match", "one_mismatch", "duplicate_manifest_path"])
def test_source_build_multiple_bundles_per_component(tmp_path: Path, variant: str):
    """C-4（DP-12；編排者 2026-12-22 裁定第 2 點）：同一 ``component`` 可有多筆建置紀錄（``update_bundles`` 產生新舊兩個
    bundle），**每一筆**的 ``git_revision`` 都必須等於 B 的 revision；任一筆不符，或 ``manifest_path`` 重複 →
    ``source commit mismatch: <case>``、該側 integrity=false。

    形狀同 ``s24-upd-guards``（``cli=source_commit_build``，兩側都執行）。每個參數都先證明兩筆都相符時兩側通過，再只破壞
    B 側的紀錄，所以不符只可能來自那一處；A 側紀錄不變，不得被牽連。
    """
    artifact = {"artifact_under_test": {"daemon": "release", "cli": "source_commit_build"}}
    table = _dpr1_table(tmp_path, {(fd.LINUX_L15, "linux", _DPR1_BB): artifact})
    problem = f"source commit mismatch: {_DPR1_BB}"
    good = "0" * 40     # fakes 的 release manifest 預設 git_revision
    other = "f" * 40

    def bundle(name: str, revision: str = good, component: str = "cli") -> dict[str, Any]:
        return fd.source_build_bundle(revision, component=component, name=name)

    def compare(name: str, bundles: list[dict[str, Any]]) -> dict[str, Any]:
        base = tmp_path / name
        for side, rows in (("a", [bundle("old"), bundle("new")]), ("b", bundles)):
            run = fakes.write_run(base / side, _DPR1_BB, side=side, runner="contract-blackbox", calls=[_n1b_plain()])
            manifest = json.loads((run / "source" / "release-manifest.json").read_text(encoding="utf-8"))
            assert manifest["git_revision"] == good
            fd.write_source_build(run, good, bundles=rows)
        return _dpr1_diff(base / "a", base / "b", {_DPR1_BB}, table, base)

    accepted = compare("accepted", [bundle("old"), bundle("new")])
    assert accepted["integrity"] == {"a": True, "b": True}, accepted["integrity_problems"]
    assert _n1b_combine(accepted)[:2] == ("PASS", None)

    broken = {
        "all_match": [],
        "one_mismatch": [
            [bundle("old", other), bundle("new")],
            [bundle("old"), bundle("new", other)],
            # 每一筆都要相符，不只登記為 source_commit_build 的元件。
            [bundle("old"), bundle("new"), bundle("third", other, component="daemon")],
        ],
        "duplicate_manifest_path": [
            [bundle("old"), bundle("old")],
            [bundle("old"), bundle("new"), bundle("old", component="daemon")],
        ],
    }[variant]
    for index, bundles in enumerate(broken):
        result = compare(f"broken-{index}", bundles)
        assert _has_problem(result, "b", problem), (index, result["integrity_problems"])
        assert result["integrity"] == {"a": True, "b": False}, (index, result["integrity_problems"])
        assert _n1b_combine(result)[0] == "INFRA_ERROR", index


# ---- D-PR1 第 3 輪：比較器自行由 run manifest 讀凍結的處置檔（A/B runner 不直接呼叫 disposition 模組，
# 讀檔計入 round.diff_l15 依賴；比照 L1.5 adapter 在 side.suite 依賴內自行讀處置）


def _dpr1_cases(case_ids) -> dict[str, dict]:
    """repo ``cases.yaml`` 的 ``{case_id: 列}``（``ab_manifest.required_cases`` 回傳的形狀）。"""
    document = yaml.safe_load(fd.CASES_PATH.read_bytes())
    wanted = set(case_ids)
    return {row["case_id"]: row for row in document["cases"] if row.get("case_id") in wanted}


def _dpr1_manifest(tmp_path: Path, *, freeze: bool = True, data: bytes | None = None, execution_location=None):
    """假 run manifest：repo 根下寫 D-PR1 合成處置檔與分母鎖；``freeze`` 時 ``tools`` 以單檔項目凍結處置檔。

    ``data`` 給定時凍結的 SHA256 取自它（與磁碟上的處置檔不符時即「凍結值不符」）。
    """
    from types import SimpleNamespace

    from tools.stage3 import ab_manifest

    repo = tmp_path / "repo"
    lock_rel = "tests/acceptance/stage3_required_cases.lock.json"
    lock_bytes = fd.LOCK_PATH.read_bytes()
    (repo / lock_rel).parent.mkdir(parents=True, exist_ok=True)
    (repo / lock_rel).write_bytes(lock_bytes)
    written = fd.write(repo / fd.CONTRACT_REL, fd.document(fd.rows_for(fd.load_lock())))
    frozen = fd.sha256(written if data is None else data)
    return SimpleNamespace(
        repo_root=repo.resolve(),
        tools=(ab_manifest.FrozenFile(path=fd.CONTRACT_REL, sha256=frozen),) if freeze else (),
        required_cases_lock=ab_manifest.FrozenFile(path=lock_rel, sha256=fd.sha256(lock_bytes)),
        exit_item_id=fd.LINUX_L15,
        platform="linux",
        execution_location=execution_location,
    )


def _dpr1_reports(base: Path, table) -> tuple[Path, Path]:
    """NA_A（sc30：A 側 v2 NA 紀錄）、VERDICT_ONLY（兩側零觀測）與 FULL 控制案的兩側報告。"""
    a_dir, b_dir = base / "a", base / "b"
    _dpr1_na(a_dir, _DPR1_SC30, table, fd.NA_A)
    _n1b_run(b_dir, _DPR1_SC30, "b", calls=[_n1b_plain()])
    _n1b_run(a_dir, _N1B_VO_CASE, "a", calls=[])
    _n1b_run(b_dir, _N1B_VO_CASE, "b", calls=[])
    _n1b_run(a_dir, _DPR1_BB, "a", calls=[_n1b_plain()])
    _n1b_run(b_dir, _DPR1_BB, "b", calls=[_n1b_plain()])
    return a_dir, b_dir


_DPR1_MANIFEST_CASES = (_DPR1_SC30, _N1B_VO_CASE, _DPR1_BB)


def test_frozen_manifest_supplies_disposition(tmp_path: Path):
    """``frozen_manifest``：比較器經唯一 loader 讀 ``m.tools`` 凍結的處置檔，出口、平台、地點取自 manifest，
    NA 紀錄的 runner 依 ``frozen_cases``（凍結的 case 列）核對；輸出與明確傳入同一處置表時逐欄相等。"""
    m = _dpr1_manifest(tmp_path)
    table = _dpr1_module().load_disposition(m.repo_root / fd.CONTRACT_REL, lock=fd.load_lock(), case_runners=fd.case_runners())
    assert fd.code_of(table.rows[(fd.LINUX_L15, "linux", _DPR1_SC30)]) == fd.NA_A
    assert fd.code_of(table.rows[(fd.LINUX_L15, "linux", _N1B_VO_CASE)]) == fd.VERDICT_ONLY
    cases = _dpr1_cases(_DPR1_MANIFEST_CASES)
    assert set(cases) == set(_DPR1_MANIFEST_CASES)
    a_dir, b_dir = _dpr1_reports(tmp_path / "reports", table)
    rules = _dpr1_rules(tmp_path)

    via_manifest = diff_l15(a_dir, b_dir, registered={}, case_changes={}, required_case_ids=set(cases),
                            rules_path=rules, frozen_manifest=m, frozen_cases=cases)
    explicit = diff_l15(a_dir, b_dir, registered={}, case_changes={}, required_case_ids=set(cases),
                        rules_path=rules, disposition=table, exit_id=fd.LINUX_L15, platform="linux",
                        case_runners=_dpr1_module().runner_by_case(list(cases.values())))

    assert via_manifest == explicit
    assert via_manifest["disposition_sha256"] == table.sha256
    assert via_manifest["integrity"] == {"a": True, "b": True}, via_manifest["integrity_problems"]
    assert via_manifest["not_applicable"] == {"a": {_DPR1_SC30: fd.NA_A}, "b": {}}
    assert via_manifest["verdict_only_cases"] == [_N1B_VO_CASE]
    assert _n1b_combine(via_manifest)[:2] == ("PASS", None)


def test_unfrozen_manifest_grants_no_disposition_exceptions(tmp_path: Path):
    """fail closed（編排者 2026-12-21 第 3 點）：manifest 沒有凍結處置檔時，比較器不授予任何 NA／VERDICT_ONLY 例外。

    同一組報告：sc30 的 A 側 NA 紀錄不被接受（``unlisted not-applicable``）、VO 案零觀測記 ``missing required
    observation``，``combine`` 判 INFRA，不是 PASS；manifest 宣告的地點也不採用（沒有處置表就沒有分段）。
    處置表本身（凍結時）會接受同一組報告，見 ``test_frozen_manifest_supplies_disposition``。
    """
    m = _dpr1_manifest(tmp_path, freeze=False, execution_location="EL-2")
    table = _dpr1_module().load_disposition(m.repo_root / fd.CONTRACT_REL, lock=fd.load_lock(), case_runners=fd.case_runners())
    cases = _dpr1_cases(_DPR1_MANIFEST_CASES)
    a_dir, b_dir = _dpr1_reports(tmp_path / "reports", table)

    result = diff_l15(a_dir, b_dir, registered={}, case_changes={}, required_case_ids=set(cases),
                      rules_path=_dpr1_rules(tmp_path), frozen_manifest=m, frozen_cases=cases)

    assert result["disposition_sha256"] is None
    assert result["execution_location"] == fd.DEFAULT_LOCATION
    assert result["not_applicable"] == {"a": {}, "b": {}}
    assert result["verdict_only_cases"] == []
    assert _has_problem(result, "a", f"unlisted not-applicable: a {_DPR1_SC30}"), result["integrity_problems"]
    for side in ("a", "b"):
        assert _has_problem(result, side, "missing required observation: cli_observations[0]"), (
            side, result["integrity_problems"])
    assert _n1b_combine(result)[0] == "INFRA_ERROR"



def test_frozen_manifest_supplies_execution_location(tmp_path: Path):
    """``frozen_manifest`` 的 ``execution_location``（EL-6）：凍結時地點取自 manifest，交給引擎的列限於登記在本地點者。

    合成處置表把 #45（``s24-upd-rollback-cross-stage``）登記在 EL-2：manifest 宣告 EL-2 時，輸出的地點為 EL-2、
    本機（EL-1）的 FULL 控制案列在 ``not_in_segment``，且與明確傳入同一處置表與地點時逐欄相等。
    """
    m = _dpr1_manifest(tmp_path, execution_location="EL-2")
    table = _dpr1_module().load_disposition(m.repo_root / fd.CONTRACT_REL, lock=fd.load_lock(), case_runners=fd.case_runners())
    assert fd.row_location(table.rows[(fd.LINUX_L15, "linux", fd.ROLLBACK_CASE)]) == "EL-2"
    assert fd.row_location(table.rows[(fd.LINUX_L15, "linux", _DPR1_BB)]) == fd.DEFAULT_LOCATION
    cases = _dpr1_cases((_DPR1_BB, fd.ROLLBACK_CASE))
    assert set(cases) == {_DPR1_BB, fd.ROLLBACK_CASE}
    a_dir, b_dir = tmp_path / "a", tmp_path / "b"
    a_dir.mkdir()
    run = fakes.write_run(b_dir, fd.ROLLBACK_CASE, side="b", runner="contract-blackbox", calls=[_n1b_plain()])
    revision = json.loads((run / "source" / "release-manifest.json").read_text(encoding="utf-8"))["git_revision"]
    fd.write_source_build(run, revision)
    rules = _dpr1_rules(tmp_path)

    via_manifest = diff_l15(a_dir, b_dir, registered={}, case_changes={}, required_case_ids=set(cases),
                            rules_path=rules, frozen_manifest=m, frozen_cases=cases)
    explicit = diff_l15(a_dir, b_dir, registered={}, case_changes={}, required_case_ids=set(cases),
                        rules_path=rules, disposition=table, exit_id=fd.LINUX_L15, platform="linux",
                        execution_location="EL-2",
                        case_runners=_dpr1_module().runner_by_case(list(cases.values())))

    assert via_manifest == explicit
    assert via_manifest["execution_location"] == "EL-2"
    assert via_manifest["integrity"] == {"a": True, "b": True}, via_manifest["integrity_problems"]
    assert via_manifest["b_cases"] == {fd.ROLLBACK_CASE: "PASS"}
    assert _DPR1_BB in via_manifest["not_in_segment"]["a"] and _DPR1_BB in via_manifest["not_in_segment"]["b"]


@pytest.mark.parametrize("mode", ["frozen", "unfrozen"])
def test_diff_l15_reports_exit_and_platform(tmp_path: Path, mode: str):
    """編排者 2026-12-21 裁定第 7 點（DP-4／DP-7）：比較輸出帶 ``exit_item_id`` 與 ``platform``，取自比較器收到的
    參數（凍結時取自 run manifest，與明確傳入同一處置表時相同）；未凍結的嚴格模式（沒有處置表）兩者皆為 ``None``。
    ``assemble_exit`` 以這兩欄核對每段比較輸出屬於本出口。"""
    m = _dpr1_manifest(tmp_path, freeze=mode == "frozen")
    table = _dpr1_module().load_disposition(m.repo_root / fd.CONTRACT_REL, lock=fd.load_lock(), case_runners=fd.case_runners())
    cases = _dpr1_cases(_DPR1_MANIFEST_CASES)
    a_dir, b_dir = _dpr1_reports(tmp_path / "reports", table)
    rules = _dpr1_rules(tmp_path)

    via_manifest = diff_l15(a_dir, b_dir, registered={}, case_changes={}, required_case_ids=set(cases),
                            rules_path=rules, frozen_manifest=m, frozen_cases=cases)
    if mode == "frozen":
        assert via_manifest["disposition_sha256"] == table.sha256
        assert (via_manifest["exit_item_id"], via_manifest["platform"]) == (fd.LINUX_L15, "linux")
        explicit = diff_l15(a_dir, b_dir, registered={}, case_changes={}, required_case_ids=set(cases),
                            rules_path=rules, disposition=table, exit_id=fd.LINUX_L15, platform="linux",
                            case_runners=_dpr1_module().runner_by_case(list(cases.values())))
        assert (explicit["exit_item_id"], explicit["platform"]) == (fd.LINUX_L15, "linux")
    else:
        assert via_manifest["disposition_sha256"] is None
        assert (via_manifest["exit_item_id"], via_manifest["platform"]) == (None, None)
        strict = diff_l15(a_dir, b_dir, registered={}, case_changes={}, required_case_ids=set(cases),
                          rules_path=rules)
        assert (strict["exit_item_id"], strict["platform"]) == (None, None)

@pytest.mark.parametrize("defect", ["with_disposition", "with_exit_id", "with_location", "with_case_runners",
                                    "cases_without_manifest", "sha_mismatch"])
def test_frozen_manifest_rejects_mixed_or_invalid_input(tmp_path: Path, defect: str):
    """``frozen_manifest`` 與明確的處置參數互斥；``frozen_cases`` 只能與它一起使用；凍結值與處置檔不符時
    比較器錯誤（``HARNESS_COMPARATOR_ERROR``），不退回嚴格模式繼續比較。"""
    m = _dpr1_manifest(tmp_path, data=b"other" if defect == "sha_mismatch" else None)
    table = _dpr1_module().load_disposition(m.repo_root / fd.CONTRACT_REL, lock=fd.load_lock(), case_runners=fd.case_runners())
    cases = _dpr1_cases((_DPR1_BB,))
    a_dir, b_dir = tmp_path / "a", tmp_path / "b"
    _n1b_run(a_dir, _DPR1_BB, "a", calls=[_n1b_plain()])
    _n1b_run(b_dir, _DPR1_BB, "b", calls=[_n1b_plain()])
    extra = {
        "with_disposition": {"frozen_manifest": m, "disposition": table},
        "with_exit_id": {"frozen_manifest": m, "exit_id": fd.LINUX_L15},
        "with_location": {"frozen_manifest": m, "execution_location": fd.DEFAULT_LOCATION},
        "with_case_runners": {"frozen_manifest": m, "case_runners": {}},
        "cases_without_manifest": {"frozen_cases": cases},
        "sha_mismatch": {"frozen_manifest": m, "frozen_cases": cases},
    }[defect]

    with pytest.raises(HarnessError) as excinfo:
        diff_l15(a_dir, b_dir, registered={}, case_changes={}, required_case_ids={_DPR1_BB},
                 rules_path=_dpr1_rules(tmp_path), **extra)
    assert excinfo.value.code == "HARNESS_COMPARATOR_ERROR", defect


# ---------------------------------------------------------------------------
# Stage 3 D-PR2b：bridge（L1.5 func-test）比較端的紅燈契約
# （Stage 3 機制設計 r5 §2.① DP-9、§2.② BR-F2～F7、BR-R2、BR-I1、BR-A1／A2、BR-N1；§3 T-17～T-49 的 D 列）。
#
# 合成資料與產生端驅動在 ``fakes_bridge_compare``（``fb``）。讀法：
# - 設計明定的字串與路徑（``op[<op_id>].call_count``、``op[<op_id>].poll[<key>].presence``、
#   ``parallel[<parent>].outcome_multiset``、各個 integrity problem）直接比對；
# - 其他逐 op 差異的路徑格式設計沒有寫死，只斷言差異歸屬哪個 op（由 ``source_refs`` 指向的列回查 ``op_id``）；
# - 期望「無差異」的列，同一節點內都另有一個必須報差異的反例，避免把整批呼叫略過也能通過。
# T-48、T-48b、T-49 的 ``cli.ndjson`` 由真的 func-test runner 落盤，不是手寫紀錄。
# ---------------------------------------------------------------------------

import dataclasses

import fakes_bridge_compare as fb

_DPR2B_CASE = "co-01-line-buffering"
_DPR2B_CONTENTION = "l15-multi-source-contention-console"
_DPR2B_LINEAGE = "l15-delayed-reply"
_DPR2B_CLEAN = {"a": True, "b": True}
_DPR2B_INSUFFICIENT = "bridge verdict evidence insufficient"
_DPR2B_NO_COMPARISON = "missing source file: comparison.json"
_DPR2B_LIST = ["session", "list"]
_DPR2B_SEQ = ["wal", "current-seq"]


def _dpr2b_sessions(state: str) -> dict:
    return {"ok": True, "sessions": [{"com": "COM0", "state": state}]}


def _dpr2b_compare(base: Path, rows_a, rows_b, *, case_id: str = _DPR2B_CASE, packs=None, rules_path: Path = RULES_PATH,
                   a_kwargs=None, b_kwargs=None):
    """兩側各寫一個 run 後比較；回傳 ``(diff 輸出, A 報告目錄, B 報告目錄)``。"""
    packs = packs or fb.packs(base)
    a_dir, b_dir = base / "a", base / "b"
    fb.write_case(a_dir, case_id, packs["a"], rows_a, **(a_kwargs or {}))
    fb.write_case(b_dir, case_id, packs["b"], rows_b, **(b_kwargs or {}))
    return _n1b_diff(a_dir, b_dir, {case_id}, rules_path=rules_path), a_dir, b_dir


def _dpr2b_assert_same(compared) -> None:
    result, _a_dir, _b_dir = compared
    assert result["integrity"] == _DPR2B_CLEAN, result["integrity_problems"]
    assert result["differences"] == []


def _dpr2b_assert_only_ops(compared, ops: list[str]) -> None:
    """差異恰好歸屬 ``ops`` 這些 op，且兩側證據完整。"""
    result, a_dir, b_dir = compared
    assert result["integrity"] == _DPR2B_CLEAN, result["integrity_problems"]
    assert sorted(set(fb.difference_ops(result, a_dir, b_dir))) == sorted(ops), result["differences"]


def _dpr2b_plain_rows() -> list[dict]:
    return [fb.row("s000-cli", _DPR2B_LIST, _dpr2b_sessions("READY")), fb.row("s001-cli", _DPR2B_SEQ, {"ok": True, "seq": 7})]


# ---- T-17：DP-9 VERDICT_ONLY 的三條路徑


@pytest.mark.parametrize("case", [
    "pass_compare_none_no_comparison", "b_fail_verifiable", "a_fail_verifiable", "report_run_mismatch",
    "report_insufficient", "report_pass_comparison_fail", "pass_not_gate_eligible",
])
def test_bridge_verdict_only_paths(tmp_path: Path, case: str):
    """T-17（DP-9）：bridge VO 案不比呼叫，每側每 run 依報告走「可核對 PASS／可核對 FAIL／證據不足」其中一條。"""
    case_id = _DPR2B_CASE
    other_case = _DPR1_SHARED
    table = _dpr1_table(tmp_path, {(fd.LINUX_L15, "linux", case_id): fd.vo_fields()})
    packs = fb.packs(tmp_path)
    rows_a = _dpr2b_plain_rows()
    rows_b = [*_dpr2b_plain_rows(), fb.row("s002-cli", _DPR2B_LIST, _dpr2b_sessions("READY"))]

    def compare(name: str, **overrides):
        """情境 ``compare: none``：兩側呼叫數不同、都沒有 comparison.json；``overrides`` 只改指定側。"""
        base = tmp_path / name
        for side, rows in (("a", rows_a), ("b", rows_b)):
            kwargs = {"comparison": None, **overrides.get(side, {})}
            fb.write_case(base / side, case_id, packs[side], rows, **kwargs)
        return _dpr1_diff(base / "a", base / "b", {case_id}, table, base)

    if case == "pass_compare_none_no_comparison":
        result = compare(case)
        assert result["verdict_only_cases"] == [case_id]
        assert not any(_has_problem(result, side, _DPR2B_NO_COMPARISON) for side in ("a", "b"))
        assert result["integrity"] == _DPR2B_CLEAN, result["integrity_problems"]
        assert (result["a_cases"], result["b_cases"]) == ({case_id: "PASS"}, {case_id: "PASS"})
        assert result["differences"] == []
        assert _n1b_combine(result)[:2] == ("PASS", None)
        return

    if case in ("b_fail_verifiable", "a_fail_verifiable"):
        side = case[0]
        result = compare(case, **{side: {"verdict": "FAIL"}})
        expected, empty = ("product_failures", "baseline_failures") if side == "b" else (
            "baseline_failures", "product_failures")
        assert [(item["side"], item["case"]) for item in result[expected]] == [(side, case_id)]
        assert result[empty] == []
        assert not _has_problem(result, side, _DPR2B_NO_COMPARISON)
        assert result["integrity"] == _DPR2B_CLEAN, result["integrity_problems"]
        verdict = _n1b_combine(result, **{f"{side}_status": "FAIL"})[0]
        assert verdict == "FAIL" if side == "b" else verdict != "INFRA_ERROR", verdict
        return

    other_run = fb.write_case(tmp_path / "elsewhere", case_id, packs["b"], rows_b, comparison=None)
    variants = {
        # 「另一個 run」取同名（bridge/0）的目錄：只比目錄名稱看不出來
        "report_run_mismatch": [
            {"result": {"evidence_dir": str(other_run.resolve())}}, {"result": {"case_id": other_case}},
        ],
        "report_insufficient": [{"verdict": "INSUFFICIENT_EVIDENCE"}],
        "report_pass_comparison_fail": [{"comparison": "FAIL"}],
        "pass_not_gate_eligible": [{"result": {"gate_eligible": False}}],
    }[case]
    for index, change in enumerate(variants):
        for side, other in (("a", "b"), ("b", "a")):
            result = compare(f"{case}-{index}-{side}", **{side: change})
            assert _has_problem(result, side, _DPR2B_INSUFFICIENT), (side, change, result["integrity_problems"])
            assert result["integrity"] == {side: False, other: True}, result["integrity_problems"]
            assert result[f"{side}_cases"].get(case_id) != "PASS"
            assert _n1b_combine(result)[0] != "PASS"


# ---- T-17b：BR-A1 FULL 案的比較檔與報告方向


@pytest.mark.parametrize("case", ["cmp_pass_report_insufficient", "cmp_pass_report_fail_verifiable",
                                  "cmp_fail_report_fail"])
def test_bridge_full_comparison_and_report_direction(tmp_path: Path, case: str):
    """T-17b（BR-A1）：FULL 案的 PASS 須比較檔與報告都是 PASS；報告為可核對 FAIL 時一律依側歸類為 FAIL。"""
    comparison, verdict = {
        "cmp_pass_report_insufficient": ("PASS", "INSUFFICIENT_EVIDENCE"),
        "cmp_pass_report_fail_verifiable": ("PASS", "FAIL"),
        "cmp_fail_report_fail": ("FAIL", "FAIL"),
    }[case]
    for side, other in (("a", "b"), ("b", "a")):
        result, _a_dir, _b_dir = _dpr2b_compare(
            tmp_path / side, _dpr2b_plain_rows(), _dpr2b_plain_rows(),
            **{f"{side}_kwargs": {"comparison": comparison, "verdict": verdict}},
        )
        if verdict == "INSUFFICIENT_EVIDENCE":
            assert _has_problem(result, side, _DPR2B_INSUFFICIENT), result["integrity_problems"]
            assert result["integrity"] == {side: False, other: True}, result["integrity_problems"]
            assert result["product_failures"] == [] and result["baseline_failures"] == []
            assert _n1b_combine(result)[0] != "PASS"
            continue
        # 恰好一筆：比較檔與報告都說 FAIL 時不得重複計入
        expected, empty = ("product_failures", "baseline_failures") if side == "b" else (
            "baseline_failures", "product_failures")
        assert [(item["side"], item["case"]) for item in result[expected]] == [(side, _DPR2B_CASE)], side
        assert result[empty] == []
        assert not _has_problem(result, side, _DPR2B_INSUFFICIENT)
        assert result["integrity"] == _DPR2B_CLEAN, result["integrity_problems"]
        if side == "b":
            assert _n1b_combine(result, b_status="FAIL")[0] == "FAIL"


# ---- T-20～T-21：BR-F2 輪詢折疊


def _dpr2b_poll_rows(op_id: str, key: str, argv, responses, *, final: bool = True) -> list[dict]:
    """同一呼叫點的一串輪詢；``final`` 為真時最後一筆帶 ``poll.final``（逾時離開的迴圈沒有任何 final）。"""
    last = len(responses) - 1
    return [
        fb.row(op_id, argv, response, poll=(key, attempt, final and attempt == last))
        for attempt, response in enumerate(responses)
    ]


def test_bridge_fold_keeps_last_poll_attempt(tmp_path: Path):
    """T-20（BR-F2）：同一 ``(op_id, poll.key)`` 只留 ``final`` 那筆；沒有 ``final`` 時留 ``attempt`` 最大的那筆。"""
    def rows(states: list[str], *, final: bool = True) -> list[dict]:
        return [
            *_dpr2b_poll_rows("s000-wait_ready", "wait_ready", _DPR2B_LIST, [_dpr2b_sessions(s) for s in states],
                              final=final),
            fb.row("s001-cli", _DPR2B_SEQ, {"ok": True, "seq": 7}),
        ]

    # G1 brcm-01 的形狀：A 35 筆、B 31 筆，最後一筆都查到 READY
    a_rows, b_rows = rows(["ATTACHED"] * 34 + ["READY"]), rows(["ATTACHED"] * 30 + ["READY"])
    assert (len(a_rows), len(b_rows)) == (36, 32)
    _dpr2b_assert_same(_dpr2b_compare(tmp_path / "final", a_rows, b_rows))
    # 沒有 final（逾時離開）：留 attempt 最大的那筆，中途的不同不算差異
    _dpr2b_assert_same(_dpr2b_compare(
        tmp_path / "no-final", rows(["DETACHED", "ATTACHING", "ATTACHED"], final=False),
        rows(["ATTACHING", "ATTACHED"], final=False),
    ))
    # 反例：留下的那一筆不同時必須報差異，而且只歸屬該輪詢 op
    for name, final in (("final-differs", True), ("no-final-differs", False)):
        _dpr2b_assert_only_ops(
            _dpr2b_compare(tmp_path / name, rows(["ATTACHED", "READY"], final=final),
                           rows(["ATTACHED", "ATTACHED", "RECOVERING"], final=final)),
            ["s000-wait_ready"],
        )

    # 折疊鍵含 poll.key：同一 op 有兩個輪詢呼叫點時各留一筆，任一個的差異都不得被另一個蓋掉
    def two_keys(*states: str) -> list[dict]:
        return [
            item for key, state in zip(("first", "second"), states, strict=True)
            for item in _dpr2b_poll_rows("s000-wait_ready", key, _DPR2B_LIST, [_dpr2b_sessions(state)])
        ]

    both = two_keys("ATTACHED", "READY")
    _dpr2b_assert_same(_dpr2b_compare(tmp_path / "two-keys", both, both))
    for name, changed in (("first", two_keys("RECOVERING", "READY")), ("second", two_keys("ATTACHED", "RECOVERING"))):
        _dpr2b_assert_only_ops(_dpr2b_compare(tmp_path / f"two-keys-{name}", both, changed), ["s000-wait_ready"])


def test_bridge_fold_assert_command_resolved_polls(tmp_path: Path):
    """T-20a（BR-F2）：``assert_command_resolved`` 的輪詢次數不同不算差異，只比 ``final`` 那一筆。"""
    def rows(side: str, states: list[str]) -> list[dict]:
        cmd_id = f"{side}-cmd-1"
        return [
            fb.row("s000-cli", fb.submit_argv(1), {"ok": True, "cmd_id": cmd_id}),
            *[
                {**item, "argv_template": ["cmd", "status", "--cmd-id", "{sub.cmd_id}"]}
                for item in _dpr2b_poll_rows(
                    "s001-assert_command_resolved", "assert_command_resolved", fb.status_argv(cmd_id),
                    [fb.status_reply(cmd_id, state) for state in states],
                )
            ],
        ]

    _dpr2b_assert_same(_dpr2b_compare(
        tmp_path / "same", rows("a", ["accepted", "running", "done"]), rows("b", ["running", "done"]),
    ))
    _dpr2b_assert_only_ops(
        _dpr2b_compare(tmp_path / "final-differs", rows("a", ["accepted", "running", "done"]),
                       rows("b", ["running", "timeout"])),
        ["s001-assert_command_resolved"],
    )


@pytest.mark.parametrize("case", ["resolved_vs_rejected"])
def test_poll_presence_mismatch_reported(tmp_path: Path, case: str):
    """T-20b（BR-F2）：同一輪詢呼叫點一側有、另一側沒有時記 presence 差異，不是 call_count。"""
    op_id, key = "s001-assert_command_resolved", "assert_command_resolved"
    rejected = [fb.row("s000-cli", fb.submit_argv(1), {"ok": False, "error_code": "SESSION_NOT_READY"})]
    resolved = [
        fb.row("s000-cli", fb.submit_argv(1), {"ok": True, "cmd_id": "a-cmd-1"}),
        *_dpr2b_poll_rows(op_id, key, fb.status_argv("a-cmd-1"),
                          [fb.status_reply("a-cmd-1", state) for state in ("running", "done")]),
    ]

    # 兩側都被拒、都是 0 筆：無差異
    _dpr2b_assert_same(_dpr2b_compare(tmp_path / "both-rejected", rejected, rejected))

    result, a_dir, b_dir = _dpr2b_compare(tmp_path / case, resolved, rejected)
    assert result["integrity"] == _DPR2B_CLEAN, result["integrity_problems"]
    paths = _n1b_paths(result)
    assert paths.count(f"op[{op_id}].poll[{key}].presence") == 1, paths
    assert not any("call_count" in path or path.startswith("call[") for path in paths), paths
    assert not any(item["kind"] == "call_count" for item in result["differences"]), result["differences"]
    # submit 本身一側被接受、一側被拒，屬於它自己 op 的差異
    assert set(fb.difference_ops(result, a_dir, b_dir)) == {"s000-cli", op_id}, result["differences"]


def test_bridge_non_poll_count_mismatch_reported(tmp_path: Path):
    """T-21（BR-F2）：沒有宣告 ``poll`` 的呼叫不折疊；同一 op 兩側筆數不同記 ``op[<op_id>].call_count``。"""
    listed = fb.row("s000-cli", _DPR2B_LIST, _dpr2b_sessions("READY"))
    after = fb.row("s001-cli", _DPR2B_SEQ, {"ok": True, "seq": 7})
    for name, a_rows, b_rows in (
        ("a-more", [listed, listed, after], [listed, after]),
        ("b-more", [listed, after], [listed, listed, after]),
    ):
        result, _a_dir, _b_dir = _dpr2b_compare(tmp_path / name, a_rows, b_rows)
        assert result["integrity"] == _DPR2B_CLEAN, result["integrity_problems"]
        # 內容完全相同的重複呼叫也算筆數不同；下一個 op 仍各自配對，不受錯位影響
        assert [(item["kind"], item["path"]) for item in result["differences"]] == [
            ("call_count", "op[s000-cli].call_count")
        ], name


# ---- T-22、T-23：BR-F3 parallel 排序、BR-F4 缺標記


def _dpr2b_parallel_rows(*order: int, second_state: str = "READY") -> list[dict]:
    """parallel（``s001-parallel``）底下兩個不同命令的子步驟，依 ``order`` 的完成順序落盤。"""
    subs = [
        fb.row("s100-cli", _DPR2B_SEQ, {"ok": True, "seq": 7}, parent="s001-parallel"),
        fb.row("s101-cli", _DPR2B_LIST, _dpr2b_sessions(second_state), parent="s001-parallel"),
    ]
    return [fb.row("s000-cli", _DPR2B_LIST, _dpr2b_sessions("READY")), *(subs[index] for index in order)]


def test_bridge_parallel_compared_by_op_order(tmp_path: Path):
    """T-22（BR-F3）：parallel 子步驟依 ``op_id`` 配對，不看兩側的完成順序。"""
    _dpr2b_assert_same(_dpr2b_compare(tmp_path / "same", _dpr2b_parallel_rows(0, 1), _dpr2b_parallel_rows(1, 0)))
    # 反例：順序相反之外，其中一個子步驟的回應真的不同
    _dpr2b_assert_only_ops(
        _dpr2b_compare(tmp_path / "differs", _dpr2b_parallel_rows(0, 1),
                       _dpr2b_parallel_rows(1, 0, second_state="ATTACHED")),
        ["s101-cli"],
    )


def test_bridge_untagged_row_integrity_false(tmp_path: Path):
    """T-23（BR-F4）：缺 ``op_id``，或 parallel 子步驟缺 ``parent_op_id`` → 該側 integrity=false，不猜測歸屬。"""
    _dpr2b_assert_same(_dpr2b_compare(tmp_path / "tagged", _dpr2b_parallel_rows(0, 1), _dpr2b_parallel_rows(0, 1)))
    for index, key in ((0, "op_id"), (2, "op_id"), (2, "parent_op_id")):
        broken = _dpr2b_parallel_rows(0, 1)
        del broken[index][key]
        for side, other in (("a", "b"), ("b", "a")):
            pair = {side: broken, other: _dpr2b_parallel_rows(0, 1)}
            result, _a_dir, _b_dir = _dpr2b_compare(tmp_path / f"{key}-{index}-{side}", pair["a"], pair["b"])
            assert _has_problem(result, side, "bridge cli row untagged"), (key, side, result["integrity_problems"])
            assert result["integrity"] == {side: False, other: True}, result["integrity_problems"]


# ---- T-24：BR-N1 argv 模板


def test_bridge_argv_template_compared(tmp_path: Path):
    """T-24（BR-N1）：比代入前的 ``argv_template``；代入後只差綁定的 id 不算差異，模板不同才算。"""
    def rows(client_id: str, template_value: str) -> list[dict]:
        argv = ["session", "console-detach", "--selector", "COM0", "--client-id"]
        return [fb.row("s000-detach_console", [*argv, client_id], {"ok": True}, template=[*argv, template_value])]

    _dpr2b_assert_same(_dpr2b_compare(
        tmp_path / "bound-id", rows("con-a", "{hc.client_id}"), rows("con-b", "{hc.client_id}"),
    ))
    # 反例：代入後的 argv 恰好相同，但模板引用不同的變數
    _dpr2b_assert_only_ops(
        _dpr2b_compare(tmp_path / "template", rows("con-1", "{hc.client_id}"), rows("con-1", "{other.client_id}")),
        ["s000-detach_console"],
    )


# ---- T-25、T-26：BR-R2 release manifest


def test_bridge_release_manifest_enables_identity_values(tmp_path: Path):
    """T-25（BR-R2）：SHA 相符的 release manifest 副本讓 ``identity_values`` 對 bridge 生效，不再出現 R29 類差異。"""
    rules_path = _n1b_rules_file(
        tmp_path / "rules.yaml",
        identity_values=[{"field": "code_fingerprint", "source": "components.daemon.code_fingerprint"}],
    )
    fp_a, fp_b = "1a" * 32, "2b" * 32

    def rows(fingerprint: str) -> list[dict]:
        reply = {"ok": True, "code_fingerprint": fingerprint, "state": "READY"}
        return [fb.row("s000-cli", ["daemon", "status"], reply)]

    def compare(name: str, a_value: str):
        base = tmp_path / name
        return _dpr2b_compare(base, rows(a_value), rows(fp_b), packs=fb.packs(base, a=fp_a, b=fp_b),
                              rules_path=rules_path)

    _dpr2b_assert_same(compare("declared", fp_a))
    # 反例：A 回報的值不是自己宣告的值，照常報差異
    _dpr2b_assert_only_ops(compare("undeclared", "3c" * 32), ["s000-cli"])


def test_bridge_release_manifest_mismatch_integrity_false(tmp_path: Path):
    """T-26（BR-R2）：副本 SHA、``deployed_content`` 起訖的 SHA、內容可解析三項任一不符 → integrity=false。"""
    packs = fb.packs(tmp_path)
    unparsable = b"not a json document\n"
    variants = {
        "copy": lambda pack: (pack, {"manifest_copy": pack.with_manifest(
            lambda doc: doc.update(bundle_version="0.0.0")).manifest_bytes}),
        "deployed-start": lambda pack: (pack, {"deployed": {"start": {"release_manifest_sha256": "0" * 64}}}),
        "deployed-end": lambda pack: (pack, {"deployed": {"end": {"release_manifest_sha256": "0" * 64}}}),
        # 三處 SHA 都與實際位元組相符，只有內容不能解析
        "unparsable": lambda pack: (dataclasses.replace(pack, manifest_bytes=unparsable), {}),
    }
    _dpr2b_assert_same(_dpr2b_compare(tmp_path / "ok", _dpr2b_plain_rows(), _dpr2b_plain_rows(), packs=packs))
    for name, build in variants.items():
        for side, other in (("a", "b"), ("b", "a")):
            pack, kwargs = build(packs[side])
            result, _a_dir, _b_dir = _dpr2b_compare(
                tmp_path / f"{name}-{side}", _dpr2b_plain_rows(), _dpr2b_plain_rows(),
                packs={side: pack, other: packs[other]}, **{f"{side}_kwargs": kwargs},
            )
            assert _has_problem(result, side, "bridge release manifest mismatch"), (
                name, side, result["integrity_problems"])
            assert result["integrity"] == {side: False, other: True}, result["integrity_problems"]


# ---- T-28：BR-I1 身分交叉核對


@pytest.mark.parametrize("case", ["cli_sha", "start_end_tree", "impl", "daemon_foreign_script", "daemon_argv_missing"])
def test_bridge_identity_values_cross_checked(tmp_path: Path, case: str):
    """T-28（BR-I1）：逐值核對 CLI SHA、起訖的兩棵樹，以及 ``daemon_live`` 的分類（只呼叫共用分類器）。"""
    from tools.stage3 import daemon_identity

    packs = fb.packs(tmp_path)
    plain = _dpr2b_plain_rows()
    # 前提：合成的兩側身分本身是合格的，下面每個反例只改一處
    for side, implementation in fb.IMPLEMENTATION.items():
        assert daemon_identity.classify(fb.live(packs[side]), packs[side].manifest, packs[side].root) == (
            implementation, None)
    _dpr2b_assert_same(_dpr2b_compare(tmp_path / "ok", plain, plain, packs=packs))

    foreign = tmp_path / "foreign" / "serialwrapd.py"
    foreign.parent.mkdir()
    foreign.write_bytes(packs["a"].path(fb.SCRIPT_REL).read_bytes())
    script_argv = fb.live(packs["a"])["argv"]
    no_argv = {key: value for key, value in fb.live(packs["a"]).items() if key != "argv"}
    # (側, 分類器應回的 reason, 量測列)
    daemon_cases = {
        "impl": ("b", "image_not_entry", fb.live(packs["b"], image_rel=fb.RUNTIME_REL)),
        "daemon_foreign_script": ("a", "argv_not_entry",
                                  fb.live(packs["a"], argv=[*script_argv[:-1], str(foreign.resolve())])),
        "daemon_argv_missing": ("a", "argv_missing", no_argv),
    }
    variants: list[tuple[str, dict, dict, str]]  # (側, packs, write_case 參數, 欄位片段)
    if case in daemon_cases:
        side, reason, measured = daemon_cases[case]
        assert daemon_identity.classify(measured, packs[side].manifest, packs[side].root) == (None, reason)
        # daemon_live 是清單：不合格的那筆在哪個位置都要抓到，不能只核對第一筆或最後一筆
        good = fb.live(packs[side])
        variants = [(side, packs, {"live_rows": live_rows}, "daemon_live")
                    for live_rows in ([measured], [good, measured], [measured, good])]
    elif case == "cli_sha":
        # 只改 release manifest 宣告的值；artifacts.cli.sha256 兩側仍相同，不會先撞到既有的 CLI 配對檢查
        changed = {side: pack.with_manifest(lambda doc: doc["components"]["cli"].update(sha256="0" * 64))
                   for side, pack in packs.items()}
        variants = [(side, {**packs, side: changed[side]}, {}, "cli.sha256") for side in ("a", "b")]
    else:
        variants = [(side, packs, {"deployed": {"end": {field: "0" * 64}}}, field)
                    for side in ("a", "b") for field in fb.TREE_SHA]

    for index, (side, side_packs, kwargs, field) in enumerate(variants):
        other = "b" if side == "a" else "a"
        result, _a_dir, _b_dir = _dpr2b_compare(
            tmp_path / f"{case}-{index}", plain, plain, packs=side_packs, **{f"{side}_kwargs": kwargs},
        )
        prefix = "bridge identity mismatch: "
        fields = [item[len(prefix):] for item in result["integrity_problems"][side] if item.startswith(prefix)]
        assert len(fields) == 1, (side, field, result["integrity_problems"])
        assert fields[0] == field if field == "daemon_live" else field in fields[0], fields
        assert result["integrity"] == {side: False, other: True}, result["integrity_problems"]


# ---- T-29、T-29a、T-31：BR-A1／A2 可核對的單側 FAIL


def _dpr2b_single_fail(base: Path, side: str, *, result=None):
    """一側報告 FAIL、沒有 comparison.json（步驟中途失敗的形狀，呼叫比另一側少），另一側 PASS。"""
    rows = {"a": _dpr2b_plain_rows(), "b": _dpr2b_plain_rows()}
    rows[side] = rows[side][:1]
    return _dpr2b_compare(
        base, rows["a"], rows["b"],
        **{f"{side}_kwargs": {"verdict": "FAIL", "comparison": None, "result": result}},
    )[0]


def test_bridge_verifiable_fail_without_comparison_is_product_failure(tmp_path: Path):
    """T-29（BR-A1）：B 的可核對 FAIL 沒有比較檔時，仍是產品失敗，不是缺檔。"""
    result = _dpr2b_single_fail(tmp_path, "b")

    assert [(item["side"], item["case"]) for item in result["product_failures"]] == [("b", _DPR2B_CASE)]
    assert result["baseline_failures"] == []
    assert not _has_problem(result, "b", _DPR2B_NO_COMPARISON), result["integrity_problems"]
    assert result["integrity"] == _DPR2B_CLEAN, result["integrity_problems"]
    # 該案不做呼叫配對：中途失敗造成的呼叫數不同不得另外報差異
    assert result["differences"] == []


def test_bridge_verifiable_a_fail_is_baseline_failure(tmp_path: Path):
    """T-29a（BR-A1）：A 的可核對 FAIL 進 ``baseline_failures``，不進 ``product_failures``，也不記 INFRA。"""
    result = _dpr2b_single_fail(tmp_path, "a")

    assert [(item["side"], item["case"]) for item in result["baseline_failures"]] == [("a", _DPR2B_CASE)]
    assert result["product_failures"] == []
    assert not _has_problem(result, "a", _DPR2B_NO_COMPARISON), result["integrity_problems"]
    assert result["integrity"] == _DPR2B_CLEAN, result["integrity_problems"]
    assert result["differences"] == []
    assert _n1b_combine(result, a_status="FAIL")[0] != "INFRA_ERROR"


def test_bridge_unverifiable_fail_stays_integrity_false(tmp_path: Path):
    """T-31（BR-A2）：FAIL 的 evidence_dir 指向別的 run → 維持 integrity=false，不得成為產品失敗。"""
    # 正向前提：同一份資料在 evidence_dir 正確時是可核對的 FAIL（否則本列在沒有 BR-A1 時恆真）
    assert _dpr2b_single_fail(tmp_path / "verifiable", "b")["product_failures"]

    other_run = fb.write_case(tmp_path / "elsewhere", _DPR2B_CASE, fb.packs(tmp_path)["b"], _dpr2b_plain_rows()[:1],
                              verdict="FAIL", comparison=None)
    result = _dpr2b_single_fail(tmp_path / "other-run", "b", result={"evidence_dir": str(other_run.resolve())})

    assert result["integrity"] == {"a": True, "b": False}, result["integrity_problems"]
    assert result["product_failures"] == []
    assert _n1b_combine(result, b_status="FAIL")[0] == "INFRA_ERROR"


# ---- T-48：BR-F6／F7 產生端到比較端


def _dpr2b_outcomes(compared, case_id: str) -> dict[str, dict]:
    """兩側 run 的 multiset 內容（BR-F7 關聯函式的輸出）；各測試先斷言 ``diff_l15`` 的行為，最後才讀內容。"""
    _result, a_dir, b_dir = compared
    return {side: fb.outcome_multisets(root / case_id / "bridge" / "0") for side, root in (("a", a_dir), ("b", b_dir))}


_DPR2B_OUTCOME_PATH = f"parallel[{fb.PARALLEL_OP}].outcome_multiset"


@pytest.mark.parametrize("case", ["swapped_agents", "extra_timeout", "non_parallel_not_merged", "no_terminal_query"])
def test_bridge_parallel_terminal_lineage_e2e(tmp_path: Path, case: str):
    """T-48（BR-F6／F7）：runner 產生的 parallel submit 終態經 cmd_id 關聯後，以 parent 為單位比無序 multiset。"""
    a_kwargs, b_kwargs = {
        "swapped_agents": ({"timeouts": [2]}, {"timeouts": [3]}),
        "extra_timeout": ({}, {"timeouts": [3]}),
        "non_parallel_not_merged": (
            {"timeouts": [2], "outside_submit": {"ok": False, "error_code": "CMD_CONTAINS_NEWLINE"}},
            {"timeouts": [3], "outside_submit": {"ok": False, "error_code": "INVALID_ARGUMENT"}},
        ),
        "no_terminal_query": ({"wait": False}, {"wait": False}),
    }[case]
    # cli.ndjson 是 runner 落盤的原位元組，不是手寫紀錄
    compared = _dpr2b_compare(
        tmp_path, fb.contention_run(tmp_path / "run-a", "a", **a_kwargs),
        fb.contention_run(tmp_path / "run-b", "b", **b_kwargs), case_id=_DPR2B_CONTENTION,
    )
    result = compared[0]
    one_timeout = {fb.PARALLEL_OP: fb.multiset(fb.DONE, fb.DONE, fb.DONE, fb.TIMEOUT)}
    expected = {"a": one_timeout, "b": one_timeout}

    if case == "swapped_agents":
        _dpr2b_assert_same(compared)
    elif case == "extra_timeout":
        assert result["integrity"] == _DPR2B_CLEAN, result["integrity_problems"]
        # 逾時的那個 agent 不再逐 op 報終態差異：唯一的差異就是 multiset
        assert _n1b_paths(result) == [_DPR2B_OUTCOME_PATH]
        assert _n1b_combine(result)[0] == "FAIL"
        expected["a"] = {fb.PARALLEL_OP: fb.multiset(*[fb.DONE] * 4)}
    elif case == "non_parallel_not_merged":
        assert _DPR2B_OUTCOME_PATH not in _n1b_paths(result)
        _dpr2b_assert_only_ops(compared, ["s007-cli"])
    else:
        _dpr2b_assert_same(compared)
        expected = {side: {fb.PARALLEL_OP: fb.multiset(*[fb.UNOBSERVED] * 4)} for side in ("a", "b")}
    assert _dpr2b_outcomes(compared, _DPR2B_CONTENTION) == expected


# ---- T-48a：BR-F7 關聯失敗一律 fail-closed


def _dpr2b_lineage_rows() -> list[dict]:
    """parallel 內 1 個 submit，外面 wait、cancel，再加一個與命令無關的呼叫。

    兩側刻意用同一個 cmd_id：前提「未改動時兩側相同」不依賴 BR-N1，紅燈只會來自關聯失敗的診斷。
    """
    cmd_id = "cmd-1"
    return [
        fb.row("s100-cli", fb.submit_argv(1), {"ok": True, "cmd_id": cmd_id}, parent="s001-parallel"),
        fb.row("s002-wait_command_done", fb.status_argv(cmd_id), fb.status_reply(cmd_id, "done"),
               poll=("wait_command_done", 0, True), template=fb.status_argv("{c1.cmd_id}")),
        fb.row("s003-cli", fb.cancel_argv(cmd_id), {"ok": False, "cmd_id": cmd_id, "error_code": "CMD_NOT_CANCELABLE"},
               template=fb.cancel_argv("{c1.cmd_id}")),
        fb.row("s004-cli", _DPR2B_LIST, _dpr2b_sessions("READY")),
    ]


@pytest.mark.parametrize("case", [
    "orphan_query", "orphan_linked", "duplicate_origin", "untagged_submit", "untagged_query", "missing_op_kind",
    "linked_null_ref", "annotate_error",
])
def test_bridge_cmd_lineage_failures(tmp_path: Path, case: str):
    """T-48a（BR-F7）：來源找不到、重複、缺標記、``annotate`` 失敗，都讓該側 integrity=false 並指明哪一列。"""
    rows = _dpr2b_lineage_rows()
    submit, query, cancel, plain = rows
    ghost = "cmd-ghost"
    if case == "orphan_query":
        query.update(cmd_ref=ghost, argv=fb.status_argv(ghost))
        expected = "bridge command lineage orphan: s002-wait_command_done"
    elif case == "orphan_linked":
        cancel.update(cmd_ref=ghost, argv=fb.cancel_argv(ghost))
        expected = "bridge command lineage orphan: s003-cli"
    elif case == "duplicate_origin":
        rows.insert(1, fb.row("s101-cli", fb.submit_argv(2), {"ok": True, "cmd_id": "cmd-1"}, parent="s001-parallel"))
        expected = "bridge command lineage duplicate: cmd-1"
    elif case == "untagged_submit":
        del submit["cmd_origin"]
        expected = "bridge command lineage untagged: s100-cli"
    elif case == "untagged_query":
        assert "--cmd-id" in query["argv"]
        del query["cmd_ref"]
        expected = "bridge command lineage untagged: s002-wait_command_done"
    elif case == "missing_op_kind":
        del plain["op_kind"]
        expected = "bridge command lineage untagged: s004-cli"
    elif case == "linked_null_ref":
        cancel["cmd_ref"] = None
        expected = "bridge command lineage untagged: s003-cli"
    else:
        plain["annotate_error"] = "RuntimeError: 合成"
        expected = "bridge cli row annotate error: s004-cli"

    # 前提：未改動的兩側完整且相同（cancel 回應帶 cmd_id，不得被當成第二個來源）
    _dpr2b_assert_same(_dpr2b_compare(tmp_path / "ok", _dpr2b_lineage_rows(), _dpr2b_lineage_rows()))
    result, _a_dir, _b_dir = _dpr2b_compare(tmp_path / case, _dpr2b_lineage_rows(), rows)

    assert expected in result["integrity_problems"]["b"], result["integrity_problems"]
    assert result["integrity"] == {"a": True, "b": False}, result["integrity_problems"]
    assert _n1b_combine(result)[0] != "PASS"


def _dpr2b_two_submits() -> list[dict[str, Any]]:
    """兩個都被接受的命令，各有一筆查詢，再加一筆 cancel。"""
    rows = _dpr2b_lineage_rows()
    rows.insert(1, fb.row("s101-cli", fb.submit_argv(2), {"ok": True, "cmd_id": "cmd-2"}, parent="s001-parallel"))
    rows.insert(3, fb.row("s005-cli", fb.status_argv("cmd-2"), fb.status_reply("cmd-2", "done")))
    return rows


@pytest.mark.parametrize("case", [
    "origin_null_for_accepted", "origin_other_id", "origin_for_rejected", "origin_for_missing_cmd_id",
    "origin_for_timeout", "status_ref_other_command", "linked_ref_other_command", "status_tagged_linked",
    "linked_tagged_status", "submit_tagged_null", "plain_tagged_submit",
])
def test_bridge_lineage_tag_contradicting_row_is_untagged(tmp_path: Path, case: str):
    """BR-F7 完整性核對（PR 402 審查意見）：``op_kind``、``cmd_ref``、``cmd_origin`` 有填，但與同一列的 argv 或回應
    矛盾時，判為未標記、該側 integrity=false；不得當成已核實，也不得改用 argv 推得的值繼續比較。"""
    rows = _dpr2b_two_submits()
    submit, _other, query, _query2, cancel, plain = rows
    if case.startswith("origin_") or case == "submit_tagged_null":
        # 沒有任何查詢引用這個 submit：不能靠 orphan 檢查擋下
        rows = [submit, plain]
    base = json.loads(json.dumps(rows))
    broken = submit
    if case == "origin_null_for_accepted":
        submit["cmd_origin"] = None
    elif case == "origin_other_id":
        submit["cmd_origin"] = "cmd-9"
    elif case == "origin_for_rejected":
        submit.update(rc=1, stdout='{"cmd_id":"cmd-1","error_code":"SESSION_BUSY","ok":false}')
    elif case == "origin_for_missing_cmd_id":
        submit["stdout"] = '{"ok":true}'
    elif case == "origin_for_timeout":
        submit["rc"] = None
    elif case == "status_ref_other_command":
        broken = query
        query["cmd_ref"] = "cmd-2"
    elif case == "linked_ref_other_command":
        broken = cancel
        cancel["cmd_ref"] = "cmd-2"
    elif case == "status_tagged_linked":
        broken = query
        query["op_kind"] = "linked"
    elif case == "linked_tagged_status":
        broken = cancel
        cancel["op_kind"] = "status"
    elif case == "submit_tagged_null":
        submit["op_kind"] = None
        del submit["cmd_origin"]
    else:
        broken = plain
        plain.update(op_kind="submit", cmd_origin=None)

    # 前提：未改動的兩側完整且相同
    _dpr2b_assert_same(_dpr2b_compare(tmp_path / "ok", base, json.loads(json.dumps(base))))
    result, _a_dir, _b_dir = _dpr2b_compare(tmp_path / case, base, rows)

    expected = f"bridge command lineage untagged: {broken['op_id']}"
    assert expected in result["integrity_problems"]["b"], result["integrity_problems"]
    assert result["integrity"] == {"a": True, "b": False}, result["integrity_problems"]
    assert _n1b_combine(result)[0] != "PASS"


@pytest.mark.parametrize("case", ["rejected", "missing_cmd_id", "timeout_with_partial_output", "annotate_error"])
def test_bridge_lineage_null_origin_is_accepted_when_response_has_none(tmp_path: Path, case: str):
    """對照：回應沒有接受命令（被拒、缺 ``cmd_id``、逾時）時 ``cmd_origin`` 為 null 是正確標記，不得記成未標記。
    ``annotate_error`` 的列依 BR-F1 一律為 null，只記 ``annotate error``。"""
    submit, plain = (rows := _dpr2b_lineage_rows())[0], rows[3]
    submit["cmd_origin"] = None
    if case == "rejected":
        submit.update(rc=1, stdout='{"cmd_id":"cmd-1","error_code":"SESSION_BUSY","ok":false}')
    elif case == "missing_cmd_id":
        submit["stdout"] = '{"ok":true}'
    elif case == "timeout_with_partial_output":
        submit["rc"] = None
    else:
        submit["annotate_error"] = "RuntimeError: 合成"
    result, _a_dir, _b_dir = _dpr2b_compare(tmp_path / case, [submit, plain], json.loads(json.dumps([submit, plain])))
    for side in ("a", "b"):
        problems = result["integrity_problems"][side]
        assert not any("lineage" in problem for problem in problems), problems


@pytest.mark.parametrize("prefix", [
    ["--socket", "/sandbox/sw.sock"], ["--endpoint=tcp://127.0.0.1:1"], ["--endpoint", "tcp://127.0.0.1:1"],
    ["--timeout", "5"], ["--timeout=5"], ["-v"],
], ids=["socket", "endpoint_eq", "endpoint", "timeout", "timeout_eq", "verbose"])
def test_bridge_lineage_accepts_producer_tags_with_caller_root_options(tmp_path: Path, prefix: list[str]):
    """astra STAGE3-15a65ca-1：呼叫者自己在子命令前帶全域選項時，產生端依固定對照表把 submit 標成 null、status 標成
    ``linked``。比較端核對時只扣掉啟動器與測試台注入的路由參數，這些合法標記不得被判成未標記。"""
    rows = _dpr2b_lineage_rows()
    rows += [
        fb.row("s005-cli", [*prefix, *fb.submit_argv(3)], {"ok": True, "cmd_id": "cmd-3"}),
        fb.row("s006-cli", [*prefix, *fb.status_argv("cmd-1")], fb.status_reply("cmd-1", "done")),
        fb.row("s007-cli", [*prefix, *fb.cancel_argv("cmd-1")],
               {"ok": False, "cmd_id": "cmd-1", "error_code": "CMD_NOT_CANCELABLE"}),
    ]
    assert [item["op_kind"] for item in rows[-3:]] == [None, "linked", "linked"]
    _dpr2b_assert_same(_dpr2b_compare(tmp_path, rows, json.loads(json.dumps(rows))))


_DPR2B_CALLER_PREFIXES = (
    [], ["--socket", "/caller/sw.sock"], ["--socket=/caller/sw.sock"], ["--endpoint", "tcp://127.0.0.1:1"],
    ["--endpoint=tcp://127.0.0.1:1"], ["--timeout", "5"], ["--timeout=5"], ["-v"],
    ["--timeout", "5", "--socket", "/caller/sw.sock"],
)
_DPR2B_OUTCOMES = (
    "ok", "ok_nonzero_rc", "rejected", "timeout_empty", "timeout_partial", "empty", "bad_json", "non_object",
)


@pytest.mark.parametrize("launcher", [["/opt/sw/bin/serialwrap"], ["/usr/bin/python3", "/repo/serialwrap"]],
                         ids=["binary", "interpreter_script"])
def test_bridge_lineage_accepts_every_producer_row(tmp_path: Path, monkeypatch, launcher: list[str]):
    """astra STAGE3-15a65ca-1、STAGE3-54d285e-1：以真正的產生端（``cli_call_tags``＋``cli_run`` 落盤，只替換子行程）
    寫出「呼叫者全域選項 × 命令 × 結果分支」的每一種列，比較端都不得判成未標記。逾時列落盤的是沒有啟動器與
    注入路由參數的原 argv，其餘各分支落盤的是完整啟動命令。命令含 ``--cmd-id 值`` 與 ``--cmd-id=值`` 兩種寫法。"""
    client = fb._func_test_module("lib.cli_client")
    runner = fb._func_test_module("runner")
    log = tmp_path / "cli.ndjson"
    outcome: dict[str, str] = {}

    def fake_run(argv: list[str], **kwargs: Any) -> Any:
        kind, cmd_id = outcome["kind"], outcome["cmd_id"]
        accepted = json.dumps({"ok": True, "cmd_id": cmd_id})
        if kind.startswith("timeout"):
            raise subprocess.TimeoutExpired(argv, 1.0, output=accepted if kind == "timeout_partial" else None)
        stdout = {
            "ok": accepted, "ok_nonzero_rc": accepted, "empty": "", "bad_json": "{", "non_object": "[1]",
            "rejected": json.dumps({"ok": False, "cmd_id": cmd_id, "error_code": "SESSION_BUSY"}),
        }[kind]
        return subprocess.CompletedProcess(argv, 0 if kind == "ok" else 1, stdout=stdout, stderr="")

    monkeypatch.setattr(client.subprocess, "run", fake_run)
    monkeypatch.setattr(client, "resolve_cli_command", lambda: list(launcher))

    def call(argv: list[str], kind: str, cmd_id: str) -> None:
        index = len(log.read_text(encoding="utf-8").splitlines()) if log.exists() else 0
        tags = client.cli_call_tags(argv, op_id=f"s{index:03d}-cli", step_index=index, action="cli")
        outcome.update(kind=kind, cmd_id=cmd_id)
        annotate = (lambda result: {"cmd_origin": runner._submit_cmd_origin(result)}) \
            if tags["op_kind"] == "submit" else (lambda result: {})
        client.cli_run(argv, socket_path="/run/sw.sock", env={}, log_path=log, tags=tags, annotate=annotate)

    call(fb.submit_argv(0), "ok", "cmd-source")
    for prefix in _DPR2B_CALLER_PREFIXES:
        for kind in _DPR2B_OUTCOMES:
            serial = f"cmd-{len(log.read_text(encoding='utf-8').splitlines())}"
            call([*prefix, *fb.submit_argv(1)], kind, serial)
            call([*prefix, *fb.status_argv("cmd-source")], kind, serial)
            call([*prefix, *fb.cancel_argv("cmd-source")], kind, serial)
            call([*prefix, "cmd", "status", "--cmd-id=cmd-source"], kind, serial)
            call([*prefix, "cmd", "cancel", "--cmd-id=cmd-source"], kind, serial)
            call([*prefix, "session", "list"], kind, serial)

    ab_diff = importlib.import_module("tools.stage3.ab_diff")
    run = ab_diff._Run(case_id=_DPR2B_CASE, runner="bridge", path=tmp_path, report_root=tmp_path)
    ab_diff._parse_bridge_calls(run)

    rows = [json.loads(line) for line in log.read_text(encoding="utf-8").splitlines()]
    untagged = {problem.rsplit(" ", 1)[-1] for problem in run.problems if "lineage" in problem}
    assert not untagged, [(row["op_id"], row["op_kind"], row["argv"]) for row in rows if row["op_id"] in untagged][:6]
    assert len(rows) == 1 + 6 * len(_DPR2B_CALLER_PREFIXES) * len(_DPR2B_OUTCOMES)
    assert {row["op_kind"] for row in rows} == {"submit", "status", "linked", None}
    assert any(row["argv"][:1] != launcher[:1] for row in rows), "逾時列應落盤原 argv"
    assert run.lineage_verified is True


@pytest.mark.parametrize("case", [
    "status_argv_other_command", "linked_argv_other_command", "status_tagged_null",
    "empty_value_claims_ref", "empty_value_null_ref",
])
def test_bridge_lineage_equals_form_contradiction_is_untagged(tmp_path: Path, case: str):
    """``--cmd-id=值`` 的列依同一套規則核對：標記正確時接受；與 argv 矛盾、或沒有指名任何命令時判未標記。"""
    def equals_rows() -> list[dict[str, Any]]:
        rows = _dpr2b_two_submits()
        for item, verb in ((rows[2], "status"), (rows[4], "cancel")):
            item["argv"] = item["argv_template"] = ["cmd", verb, "--cmd-id=cmd-1"]
        return rows

    rows = equals_rows()
    query, cancel = rows[2], rows[4]
    assert [(item["op_kind"], item["cmd_ref"]) for item in (query, cancel)] == [
        ("status", "cmd-1"), ("linked", "cmd-1")]
    broken = query
    if case == "status_argv_other_command":
        query["argv"] = ["cmd", "status", "--cmd-id=cmd-2"]
    elif case == "linked_argv_other_command":
        broken = cancel
        cancel["argv"] = ["cmd", "cancel", "--cmd-id=cmd-2"]
    elif case == "status_tagged_null":
        query.update(op_kind=None, cmd_ref=None)
    elif case == "empty_value_claims_ref":
        query["argv"] = ["cmd", "status", "--cmd-id="]
    else:
        # 產生端對 ``--cmd-id=`` 寫出的列：有旗標、沒有值，和結尾只有 ``--cmd-id`` 一樣無法關聯
        query.update(argv=["cmd", "status", "--cmd-id="], cmd_ref=None)

    # 前提：標記正確的等號形式列，兩側完整且相同
    _dpr2b_assert_same(_dpr2b_compare(tmp_path / "ok", equals_rows(), equals_rows()))
    result, _a_dir, _b_dir = _dpr2b_compare(tmp_path / case, equals_rows(), rows)

    expected = f"bridge command lineage untagged: {broken['op_id']}"
    assert expected in result["integrity_problems"]["b"], result["integrity_problems"]
    assert result["integrity"] == {"a": True, "b": False}, result["integrity_problems"]
    assert _n1b_combine(result)[0] != "PASS"


# ---- T-48b：BR-F7 linked 列與查詢失敗都不得取代有效觀測


_DPR2B_QUERY_ERROR = "RPC_TIMEOUT"
_DPR2B_QUERY_FAILED = f"failed:{_DPR2B_QUERY_ERROR}"


@pytest.mark.parametrize("case", [
    "parallel_status_then_cancel", "cancel_differs", "cancel_only", "earlier_differs_then_both_query_fail",
    "same_then_both_query_fail", "only_query_failures", "later_query_fail_one_side",
])
def test_bridge_lineage_linked_rows_do_not_replace_status(tmp_path: Path, case: str):
    """T-48b（BR-F7）：終態取最後一筆**有效**觀測；cancel 與查詢失敗只在自己的 op 上比較。"""
    twice = {1: ["timeout", "timeout"], 2: ["timeout", "timeout"]}  # wait 一次查到終態，之後 cmd status 再查一次
    a_kwargs: dict = {"states": twice}
    b_kwargs: dict = {"states": twice}
    multisets = {side: fb.multiset(fb.TIMEOUT, fb.TIMEOUT) for side in ("a", "b")}
    differing: list[tuple[int, str]] = []
    if case == "cancel_differs":
        b_kwargs = {"states": twice, "cancel_errors": {1: "CMD_NOT_FOUND"}}
        differing = [(1, "cancel")]
    elif case == "cancel_only":
        a_kwargs = b_kwargs = {"states": {}, "plan": {1: ["cancel"], 2: ["cancel"]}}
        multisets = {side: fb.multiset(fb.UNOBSERVED, fb.UNOBSERVED) for side in ("a", "b")}
    elif case == "earlier_differs_then_both_query_fail":
        a_kwargs = {"states": {**twice, 1: ["done", _DPR2B_QUERY_FAILED]}}
        b_kwargs = {"states": {**twice, 1: ["timeout", _DPR2B_QUERY_FAILED]}}
        multisets["a"] = fb.multiset(fb.DONE, fb.TIMEOUT)
    elif case == "same_then_both_query_fail":
        a_kwargs = {"states": {**twice, 1: ["timeout", _DPR2B_QUERY_FAILED]}}
        # B 的 wait 輪詢 4 次：2 次 running、1 次查詢失敗，第 4 次才查到
        b_kwargs = {"states": {
            **twice, 1: ["running", "running", _DPR2B_QUERY_FAILED, "timeout", _DPR2B_QUERY_FAILED]}}
    elif case == "only_query_failures":
        a_kwargs = b_kwargs = {
            "states": {**twice, 1: [_DPR2B_QUERY_FAILED]}, "plan": {1: ["status", "cancel"]},
        }
        multisets = {side: fb.multiset(fb.query_failed(_DPR2B_QUERY_ERROR), fb.TIMEOUT) for side in ("a", "b")}
    elif case == "later_query_fail_one_side":
        a_kwargs = {"states": {**twice, 1: ["timeout", _DPR2B_QUERY_FAILED]}}
        differing = [(1, "status")]

    data_a, ops_a = fb.lineage_run(tmp_path / "run-a", "a", **a_kwargs)
    data_b, ops_b = fb.lineage_run(tmp_path / "run-b", "b", **b_kwargs)
    assert ops_a == ops_b
    compared = _dpr2b_compare(tmp_path, data_a, data_b, case_id=_DPR2B_LINEAGE)
    result = compared[0]

    # cancel 回應帶 cmd_id，也不算來源：沒有 orphan、沒有 duplicate
    assert result["integrity"] == _DPR2B_CLEAN, result["integrity_problems"]
    paths = _n1b_paths(result)
    if multisets["a"] != multisets["b"]:
        # 之後兩側同樣查詢失敗，先前已觀測到的差異不得消失；查詢失敗的 op 本身沒有差異
        assert paths == [_DPR2B_OUTCOME_PATH]
        assert _n1b_combine(result)[0] == "FAIL"
    elif differing:
        assert _DPR2B_OUTCOME_PATH not in paths
        _dpr2b_assert_only_ops(compared, [ops_a[item] for item in differing])
    else:
        assert result["differences"] == []
    assert _dpr2b_outcomes(compared, _DPR2B_LINEAGE) == {
        side: {fb.PARALLEL_OP: expected} for side, expected in multisets.items()}


# ---- T-48c：BR-F7 只看折疊後的 status 列


def test_bridge_lineage_uses_folded_status_rows(tmp_path: Path):
    """T-48c（BR-F7）：輪詢中途的嘗試既不算觀測也不算失敗；最後一次查詢失敗時，終態是 ``status_query_failed``。

    兩側的報告與比較檔都是 FAIL（該步驟失敗）、案為 FULL，所以仍要比較呼叫。
    """
    parent = "s000-parallel"
    op_id = "s001-assert_command_resolved"

    def rows(side: str, interim: str, error_code: str) -> list[dict]:
        cmd_id = f"{side}-cmd-1"
        return [
            fb.row("s000-cli", fb.submit_argv(1), {"ok": True, "cmd_id": cmd_id}, parent=parent),
            *[
                {**item, "argv_template": fb.status_argv("{c1.cmd_id}")}
                for item in _dpr2b_poll_rows(op_id, "assert_command_resolved", fb.status_argv(cmd_id),
                                             [fb.status_reply(cmd_id, state) for state in (interim, f"failed:{error_code}")])
            ],
        ]

    failed = {"verdict": "FAIL", "comparison": "FAIL"}

    def compare(name: str, b_error: str):
        compared = _dpr2b_compare(tmp_path / name, rows("a", "accepted", _DPR2B_QUERY_ERROR),
                                  rows("b", "running", b_error), a_kwargs=failed, b_kwargs=failed)
        assert compared[0]["integrity"] == _DPR2B_CLEAN, compared[0]["integrity_problems"]
        return compared

    same = compare("same", _DPR2B_QUERY_ERROR)
    assert same[0]["differences"] == []
    # 反例：最後一次查詢失敗的錯誤碼不同，差異要記在該 op（證明 FAIL 的案真的有比呼叫）
    differs = compare("differs", "DAEMON_UNREACHABLE")
    assert op_id in fb.difference_ops(*differs), differs[0]["differences"]

    expected = {parent: [fb.query_failed(_DPR2B_QUERY_ERROR)]}
    assert _dpr2b_outcomes(same, _DPR2B_CASE) == {"a": expected, "b": expected}
    assert _dpr2b_outcomes(differs, _DPR2B_CASE) == {
        "a": expected, "b": {parent: [fb.query_failed("DAEMON_UNREACHABLE")]}}

    # 取「最後一筆」有效觀測：較早的那筆還沒到終態，兩側不同也不算差異，更不得當成終態。
    # 同一 parent 內被拒的 submit 沒有 cmd_id 可關聯，終態就是 submit 回應本身，同樣貢獻一筆。
    def observed(side: str, earlier: str) -> list[dict]:
        cmd_id = f"{side}-cmd-1"
        return [
            fb.row("s000-cli", fb.submit_argv(1), {"ok": True, "cmd_id": cmd_id}, parent=parent),
            fb.row("s001-cli", fb.submit_argv(2), {"ok": False, "error_code": "SESSION_NOT_READY"}, parent=parent),
            *[fb.row(op, fb.status_argv(cmd_id), fb.status_reply(cmd_id, state), template=fb.status_argv("{c1.cmd_id}"))
              for op, state in (("s002-cli", earlier), ("s003-cli", "done"))],
        ]

    later = _dpr2b_compare(tmp_path / "later", observed("a", "accepted"), observed("b", "running"))
    _dpr2b_assert_same(later)
    rejected = {"submit_rejected": True, "error_code": "SESSION_NOT_READY", "rc": 1}
    outcome = {parent: fb.multiset(fb.DONE, rejected)}
    assert _dpr2b_outcomes(later, _DPR2B_CASE) == {"a": outcome, "b": outcome}


# ---- T-49：BR-F6 multiset 收的是 ab_fields 遮罩後的值


@pytest.mark.parametrize("case", ["masked", "unmasked"])
def test_bridge_outcome_multiset_after_ab_fields_mask(tmp_path: Path, case: str):
    """T-49（BR-F6）：absolute_only BC 的 ``ab_fields`` 遮罩終態欄位時，多一個逾時不算差異；沒遮罩時照報。"""
    packs = fb.packs(tmp_path)
    a_dir, b_dir = tmp_path / "a", tmp_path / "b"
    fb.write_case(a_dir, _DPR2B_CONTENTION, packs["a"], fb.contention_run(tmp_path / "run-a", "a"))
    fb.write_case(b_dir, _DPR2B_CONTENTION, packs["b"], fb.contention_run(tmp_path / "run-b", "b", timeouts=[3]))

    def compare(name: str, masked_paths):
        scopes = [
            _n1b1b_scope([_DPR2B_CONTENTION], "any", path, commands=[["cmd", "status"]]) for path in masked_paths
        ] or None
        bc_path = _n1b1b_bc_file(
            tmp_path, _n1b1b_change("BC-22", cases=[_DPR2B_CONTENTION], ab_fields=scopes), name=f"{name}.yaml")
        result, registered = _n1b1b_diff(a_dir, b_dir, {_DPR2B_CONTENTION}, bc_path)
        assert result["integrity"] == _DPR2B_CLEAN, result["integrity_problems"]
        return result, _n1b_combine(result, registered=registered)[0]

    if case == "masked":
        result, verdict = compare("all-five", fb.TIMEOUT)
        assert result["differences"] == []
        assert verdict == "PASS"
    else:
        # 只遮 ``command.status`` 時其餘四欄仍不同，差異照報。有效觀測以遮罩前的列判定（BR-F7 步驟 3）：
        # 遮罩後才判定的實作會把兩側每一筆都當成查詢失敗，multiset 變成相等而吃掉真差異。
        for name, paths in (("none", ()), ("status-only", ("command.status",))):
            result, verdict = compare(name, paths)
            assert _n1b_paths(result) == [_DPR2B_OUTCOME_PATH], name
            assert verdict == "FAIL", name
    # 遮罩前的 multiset 在兩種參數下都不同：masked 的「無差異」來自遮罩，不是兩側本來就一樣
    assert _dpr2b_outcomes((result, a_dir, b_dir), _DPR2B_CONTENTION) == {
        "a": {fb.PARALLEL_OP: fb.multiset(*[fb.DONE] * 4)},
        "b": {fb.PARALLEL_OP: fb.multiset(fb.DONE, fb.DONE, fb.DONE, fb.TIMEOUT)},
    }


# ---- 實作時補的反例：設計規則的邊界，紅燈表沒有列到


def test_bridge_conflicting_tags_integrity_false(tmp_path: Path):
    """BR-F2、BR-F4：同一輪詢呼叫點的標記互相矛盾（兩筆 ``final``、重複 ``attempt``、``final`` 之後還有嘗試），或同一
    ``op_id`` 有兩個 parent → 該側證據不完整，不挑一筆當真。"""
    op_id, key = "s000-wait_ready", "wait_ready"

    def polls(*marks: tuple[int, bool]) -> list[dict]:
        return [fb.row(op_id, _DPR2B_LIST, _dpr2b_sessions("READY"), poll=(key, attempt, final))
                for attempt, final in marks]

    def two_parents(second: str) -> list[dict]:
        return [fb.row(op_id, _DPR2B_LIST, _dpr2b_sessions("READY"), parent=parent) for parent in ("s001-parallel", second)]

    good = polls((0, False), (1, True))
    _dpr2b_assert_same(_dpr2b_compare(tmp_path / "ok", good, good))
    for name, reference, broken in (
        ("two-finals", good, polls((0, True), (1, True))),
        ("duplicate-attempt", good, polls((1, False), (1, True))),
        ("final-not-last", good, polls((0, True), (1, False))),
        ("two-parents", two_parents("s001-parallel"), two_parents("s002-parallel")),
    ):
        result, _a_dir, _b_dir = _dpr2b_compare(tmp_path / name, reference, broken)
        assert f"bridge cli row tag conflict: {op_id}" in result["integrity_problems"]["b"], name
        assert result["integrity"] == {"a": True, "b": False}, (name, result["integrity_problems"])


def _dpr2b_observed_twice(cmd_id: str, first, second) -> list[dict]:
    """parallel 內一個被接受的 submit，之後在兩個不同的 op 各查一次狀態（依序回 ``first``、``second``）。"""
    return [
        fb.row("s000-cli", fb.submit_argv(1), {"ok": True, "cmd_id": cmd_id}, parent="s000-parallel"),
        *[fb.row(op, fb.status_argv(cmd_id), reply, template=fb.status_argv("{c1.cmd_id}"))
          for op, reply in (("s001-cli", first), ("s002-cli", second))],
    ]


def test_bridge_status_reply_without_status_is_compared_in_its_own_op(tmp_path: Path):
    """BR-F7：回應缺 ``command.status`` 是查詢失敗，不是觀測。即使之後兩側都查到相同終態，差異仍要留在它自己的 op，
    不得因為終態五欄移出逐 op 比較而消失。"""
    done = fb.status_reply("cmd-1", "done")
    outcome_keys = {path.partition(".")[2] for path in fb.DONE}
    stripped = {**done, "command": {key: value for key, value in done["command"].items() if key not in outcome_keys}}
    assert set(done["command"]) - set(stripped["command"]) == outcome_keys

    _dpr2b_assert_same(_dpr2b_compare(
        tmp_path / "same", _dpr2b_observed_twice("cmd-1", done, done), _dpr2b_observed_twice("cmd-1", done, done)))
    _dpr2b_assert_only_ops(
        _dpr2b_compare(tmp_path / "stripped", _dpr2b_observed_twice("cmd-1", done, done),
                       _dpr2b_observed_twice("cmd-1", stripped, done)),
        ["s001-cli"],
    )


def test_bridge_last_observation_follows_mono_start_ns(tmp_path: Path):
    """BR-F7：「最後一筆」依 ``mono_start_ns``，不是檔案順序；有多筆可選卻缺這個值時不猜，該側證據不完整。"""
    done, timeout = fb.status_reply("cmd-1", "done"), fb.status_reply("cmd-1", "timeout")
    ordered = _dpr2b_observed_twice("cmd-1", timeout, done)
    swapped = _dpr2b_observed_twice("cmd-1", timeout, done)
    swapped[1]["mono_start_ns"], swapped[2]["mono_start_ns"] = 9_000_000, 8_000_000  # 先落盤的那筆其實較晚
    compared = _dpr2b_compare(tmp_path / "swapped", ordered, swapped)
    assert compared[0]["integrity"] == _DPR2B_CLEAN, compared[0]["integrity_problems"]
    assert _n1b_paths(compared[0]) == ["parallel[s000-parallel].outcome_multiset"]
    assert _dpr2b_outcomes(compared, _DPR2B_CASE) == {
        "a": {"s000-parallel": [fb.DONE]}, "b": {"s000-parallel": [fb.TIMEOUT]}}

    missing = _dpr2b_observed_twice("cmd-1", timeout, done)
    missing[2]["mono_start_ns"] = None
    result, _a_dir, _b_dir = _dpr2b_compare(tmp_path / "missing", ordered, missing)
    assert "bridge command lineage unordered: cmd-1" in result["integrity_problems"]["b"]
    assert result["integrity"] == {"a": True, "b": False}, result["integrity_problems"]


def test_bridge_unusable_terminal_reply_is_not_a_verified_difference(tmp_path: Path):
    """BR-F7：終態那次查詢沒有可用的 JSON 回應（空輸出）時，該側 integrity=false；由它推得的 multiset 差異不得核實，
    否則 A 側壞掉的證據會被算成 B 的產品失敗。"""
    done = fb.status_reply("cmd-1", "done")
    rows = _dpr2b_observed_twice("cmd-1", done, done)[:2]
    empty = [dict(item) for item in rows]
    empty[1].update(stdout="", response={"ok": False, "error_code": "EMPTY_STDOUT", "rc": 1})
    for side, other in (("a", "b"), ("b", "a")):
        pair = {side: empty, other: rows}
        result, _a_dir, _b_dir = _dpr2b_compare(tmp_path / side, pair["a"], pair["b"])
        assert result["integrity"] == {side: False, other: True}, result["integrity_problems"]
        multisets = [item for item in result["differences"] if item["path"].endswith(".outcome_multiset")]
        assert [item["verified"] for item in multisets] == [False], side
        assert _n1b_combine(result)[0] == "INFRA_ERROR", side


def test_bridge_broken_lineage_does_not_verify_terminal_fields(tmp_path: Path):
    """BR-F7：一側命令關聯不成立時，分不出終態五欄的差異是不是 parallel 競態：照報，但不得核實；其他欄位照常核實。"""
    def rows(state: str, stdout: str) -> list[dict]:
        reply = fb.status_reply("cmd-1", state)
        reply["command"]["stdout"] = stdout
        return _dpr2b_observed_twice("cmd-1", reply, reply)[:2]

    for name, stdout, verified in (("terminal-only", "probe\n", [False]), ("stdout", "other\n", [True])):
        broken = rows("timeout", stdout)
        broken[1].update(cmd_ref="cmd-ghost", argv=fb.status_argv("cmd-ghost"))
        result, _a_dir, _b_dir = _dpr2b_compare(tmp_path / name, rows("done", "probe\n"), broken)
        assert "bridge command lineage orphan: s001-cli" in result["integrity_problems"]["b"]
        values = [item for item in result["differences"] if item["kind"] == "value"]
        assert [item["verified"] for item in values] == verified, (name, values)


@pytest.mark.parametrize("damage", ["corrupt", "other_run"])
def test_bridge_verifiable_fail_not_overturned_by_comparison(tmp_path: Path, damage: str):
    """BR-A1、DP-9：報告是可核對的 FAIL 時，壞掉或屬於別的 run 的比較檔不得把它降成證據不足。"""
    packs = fb.packs(tmp_path)
    a_dir, b_dir = tmp_path / "a", tmp_path / "b"
    fb.write_case(a_dir, _DPR2B_CASE, packs["a"], _dpr2b_plain_rows())
    run_dir = fb.write_case(b_dir, _DPR2B_CASE, packs["b"], _dpr2b_plain_rows(), verdict="FAIL")
    if damage == "corrupt":
        (run_dir / "comparison.json").write_text("{", encoding="utf-8")
    else:
        comparison = fakes.read_json(run_dir / "comparison.json")
        comparison["run_id"] = "other-run"
        fakes.write_json(run_dir / "comparison.json", comparison)

    result = _n1b_diff(a_dir, b_dir, {_DPR2B_CASE})

    assert [(item["side"], item["case"]) for item in result["product_failures"]] == [("b", _DPR2B_CASE)]
    assert result["integrity"] == {"a": True, "b": False}, result["integrity_problems"]
    assert _n1b_combine(result, b_status="FAIL")[0] == "FAIL"


@pytest.mark.parametrize("field", ["run_id", "case_id"])
@pytest.mark.parametrize("side", ["a", "b"])
def test_bridge_verified_report_fail_survives_unverified_comparison_fail(tmp_path: Path, side: str, field: str):
    """BR-A1：FULL 案的報告與比較檔都是 FAIL 時，兩筆各自核對，只有比較檔那筆也已核實才去重。

    | 報告 FAIL | 比較檔 FAIL | 逐側失敗清單 | ``unverified_failures`` | 該側 integrity |
    |---|---|---|---|---|
    | 可核對 | 身分相符 | 比較檔一筆 | 無 | true |
    | 可核對 | 身分不符 | 報告一筆 | 比較檔一筆 | false |
    | 不可核對 | 身分不符 | 無 | 比較檔一筆 | false |
    """
    other = "b" if side == "a" else "a"
    expected, empty = ("product_failures", "baseline_failures") if side == "b" else (
        "baseline_failures", "product_failures")
    packs = fb.packs(tmp_path)
    comparison_ref = f"{_DPR2B_CASE}/bridge/0/comparison.json"
    report_ref = f"{_DPR2B_CASE}/func-test-report.json#/results/0"

    def compare(name: str, *, mismatch: bool, result=None):
        roots = {key: tmp_path / name / key for key in ("a", "b")}
        fb.write_case(roots[other], _DPR2B_CASE, packs[other], _dpr2b_plain_rows())
        run_dir = fb.write_case(roots[side], _DPR2B_CASE, packs[side], _dpr2b_plain_rows(),
                                verdict="FAIL", comparison="FAIL", result=result)
        if mismatch:
            comparison = fakes.read_json(run_dir / "comparison.json")
            comparison[field] = f"other-{field}"
            fakes.write_json(run_dir / "comparison.json", comparison)
        found = _n1b_diff(roots["a"], roots["b"], {_DPR2B_CASE})
        assert found[empty] == [], name
        return found

    def refs(rows) -> list[tuple[str, str, str]]:
        return [(row["side"], row["case"], row["source_ref"]) for row in rows]

    same = compare("same", mismatch=False)
    assert refs(same[expected]) == [(side, _DPR2B_CASE, comparison_ref)]
    assert same["unverified_failures"] == []
    assert same["integrity"] == _DPR2B_CLEAN, same["integrity_problems"]

    kept = compare("mismatch", mismatch=True)
    assert refs(kept[expected]) == [(side, _DPR2B_CASE, report_ref)]
    assert refs(kept["unverified_failures"]) == [(side, _DPR2B_CASE, comparison_ref)]
    assert _has_problem(kept, side, "bridge case/run identity mismatch"), kept["integrity_problems"]
    assert kept["integrity"] == {side: False, other: True}, kept["integrity_problems"]
    assert not any(row["verified"] for row in kept["differences"]), kept["differences"]
    # B 側的真 FAIL 不得降成 INFRA；A 側是基線失敗加證據不完整，不得成為 PASS，也不得算成產品失敗
    assert _n1b_combine(kept, **{f"{side}_status": "FAIL"})[0] == ("FAIL" if side == "b" else "INFRA_ERROR")

    unverifiable = compare("unverifiable", mismatch=True, result={"case_id": _DPR1_SHARED})
    assert unverifiable[expected] == []
    assert refs(unverifiable["unverified_failures"]) == [(side, _DPR2B_CASE, comparison_ref)]
    assert unverifiable["integrity"] == {side: False, other: True}, unverifiable["integrity_problems"]
    assert _n1b_combine(unverifiable, **{f"{side}_status": "FAIL"})[0] == "INFRA_ERROR"


@pytest.mark.parametrize("damage", ["missing_op_kind", "null_op_kind"])
def test_bridge_terminal_fields_unverified_when_both_sides_lose_lineage(tmp_path: Path, damage: str):
    """BR-F7：兩側用同一份產生端，漏標通常兩側一起漏。兩側的 status 列都不合格時，終態五欄差異同樣不得核實。"""
    def rows(state: str) -> list[dict]:
        reply = fb.status_reply("cmd-1", state)
        out = _dpr2b_observed_twice("cmd-1", reply, reply)[:2]
        if damage == "missing_op_kind":
            del out[1]["op_kind"]
        else:
            out[1]["op_kind"] = None
        return out

    result, _a_dir, _b_dir = _dpr2b_compare(tmp_path, rows("done"), rows("timeout"))

    assert result["integrity"] == {"a": False, "b": False}, result["integrity_problems"]
    values = [item for item in result["differences"] if item["kind"] == "value"]
    assert values and not any(item["verified"] for item in values), values
    assert _n1b_combine(result)[0] == "INFRA_ERROR"


@pytest.mark.parametrize("damage", ["untagged", "tag_conflict"])
@pytest.mark.parametrize("side", ["a", "b"])
def test_bridge_untagged_row_does_not_shift_verified_identity(tmp_path: Path, side: str, damage: str):
    """BR-F4：一側少了一列可用的標記時，後面各列的 ``cmd_id`` 編號會跟著位移；這種差異來自壞掉的證據，不得核實。"""
    def rows() -> list[dict]:
        # 兩個 submit 都在前面：少了第一個，``cmd-2`` 就變成最先出現的編號。
        return [
            *[fb.row(f"s00{number}-cli", fb.submit_argv(number), {"ok": True, "cmd_id": f"cmd-{number}"})
              for number in (1, 2)],
            *[fb.row(f"s01{number}-cli", fb.status_argv(f"cmd-{number}"), fb.status_reply(f"cmd-{number}", "done"),
                     template=fb.status_argv(f"{{c{number}.cmd_id}}")) for number in (1, 2)],
        ]

    _dpr2b_assert_same(_dpr2b_compare(tmp_path / "ok", rows(), rows()))
    broken = rows()
    if damage == "untagged":
        del broken[0]["op_id"]
    else:
        broken[0]["poll"] = {"key": "x", "attempt": 0, "final": True}
        broken.insert(0, json.loads(json.dumps({**broken[0], "cmd_origin": None, "stdout": '{"ok":false}',
                                                "response": {"ok": False}})))
    pair = {side: broken, ("b" if side == "a" else "a"): rows()}
    result, _a_dir, _b_dir = _dpr2b_compare(tmp_path / "broken", pair["a"], pair["b"])

    assert result["integrity"][side] is False, result["integrity_problems"]
    assert [item for item in result["differences"] if item["verified"]] == []
    assert _n1b_combine(result)[0] == "INFRA_ERROR"
