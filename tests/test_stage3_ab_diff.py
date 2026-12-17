"""T7B：L1.5 A/B 報告差分的紅燈契約。"""

from __future__ import annotations

import hashlib
import json
from pathlib import Path

import pytest
pytestmark = [pytest.mark.core_portable, pytest.mark.memory_only]

import yaml

import fakes_ab_diff as fakes
from tools.stage3.ab_diff import DIFF_SCHEMA, diff_l15, normalize_response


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
def test_rust_only_uses_absolute_acceptance_and_keeps_b_failure(tmp_path: Path, b_verdict: str):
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

    # T7B 不過濾 absolute_only 差異：照實列出並標註 registered_change，
    # 由 T7 combine 依 registered 的 absolute_only 略過差異並以 B 側絕對 verdict 判定。
    case_differences = [item for item in result["differences"] if item["case"] == case_id]
    assert case_differences
    assert all(item["registered_change"] == change_id for item in case_differences)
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
    b_run = fakes.write_run(b_dir, case_id, side="b", verdict="FAIL")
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
    assert difference["path"] == "call[0].argv"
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
    assert [item["path"] for item in count_differences] == ["call[1]", "call[2]"]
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
    assert rules["approved_revision"] == 4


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
