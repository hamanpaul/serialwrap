"""0.5.3 比較提案：只放過具名命令、欄位、案例與核可方向。"""

from __future__ import annotations

import copy
import json
from pathlib import Path

import jsonschema
import pytest
import yaml

import fakes_ab_diff as fakes
from tools.stage3.ab_diff import diff_l15, load_rules
from tools.stage3.reason_codes import HarnessError

pytestmark = [pytest.mark.core_portable]
ROOT = Path(__file__).resolve().parents[1]
RULES = ROOT / "contracts/ab_normalization.yaml"
SCHEMA = ROOT / "contracts/ab_expected_differences.schema.json"


def _session(**values):
    return {"session_id": "fixture-session", "com": "COM0", "state": "ATTACHING", **values}


def _responses(kind):
    if kind == "activity":
        return ["session", "list"], {"ok": True, "sessions": [_session(last_tx_age_s=None)]}, {
            "ok": True, "sessions": [_session(last_tx_age_s=0.1)],
        }
    if kind == "attaching":
        return ["device", "attach", "--selector", "COM0"], {
            "ok": True, "session": _session(attached_real_path=None, vtty=None,
                                             rx_bytes_last_10s=None, rx_rate_bps=None),
        }, {"ok": True, "session": _session(attached_real_path="/dev/fixture", vtty="/dev/pts/99",
                                            rx_bytes_last_10s=0, rx_rate_bps=0.0)}
    if kind == "console":
        return ["device", "attach", "--selector", "COM0"], {
            "ok": True, "session": _session(console_count=0),
        }, {"ok": True, "session": _session(console_count=1)}
    return ["cmd", "submit", "--selector", "COM0", "--command", "bad\ncommand"], {
        "ok": False, "error_code": "CMD_CONTAINS_NEWLINE",
    }, {"ok": False, "error_code": "CMD_CONTAINS_NEWLINE", "session": _session()}


CASES = {"activity": "hk-01-special-keys-raw", "attaching": "l15-exclusive-open",
         "console": "l15-exclusive-open", "reject": "l15-reject-zero-tx"}


def _compare(tmp_path, case, argv, left, right, *, rc=0, mode="ab", argv_b=None, runner="bridge"):
    for side, response, args in (("a", left, argv), ("b", right, argv_b or argv)):
        fakes.write_run(tmp_path / side, case, side=side, runner=runner,
                        calls=[{"argv": args, "rc": rc, "response": response}])
    result = diff_l15(tmp_path / "a", tmp_path / "b", registered={}, case_changes={},
                      required_case_ids={case}, rules_path=RULES, mode=mode)
    assert result["integrity"] == {"a": True, "b": True}, result["integrity_problems"]
    return result


@pytest.mark.memory_only
@pytest.mark.parametrize("kind", CASES)
@pytest.mark.parametrize("variant", ["approved", "reverse", "other-case", "other-command", "missing", "bb"])
def test_expected_difference_has_exact_direction_and_scope(tmp_path, kind, variant):
    argv, left, right = _responses(kind)
    case = CASES[kind]
    if variant == "reverse":
        left, right = right, left
    elif variant == "other-case":
        case = "unregistered-case"
    elif variant == "other-command":
        argv = ["device", "release", "--selector", "COM0"]
    elif variant == "missing":
        if kind == "reject":
            right["session"].pop("session_id")
        else:
            container = left["sessions"][0] if kind == "activity" else left["session"]
            container.pop({"activity": "last_tx_age_s", "attaching": "vtty", "console": "console_count"}[kind])
    result = _compare(tmp_path, case, argv, left, right, rc=2 if kind == "reject" else 0,
                      mode="bb" if variant == "bb" else "ab")
    assert bool(result["differences"]) is (variant != "approved"), result["differences"]


@pytest.mark.memory_only
@pytest.mark.parametrize("field,value", [("last_tx_at", "2026-12-22T00:00:00Z"),
                                         ("last_probe_at", "2026-12-22T00:00:00Z")])
@pytest.mark.parametrize("variant", ["approved", "reverse", "missing", "other-command"])
def test_activity_timestamp_preserves_null_and_presence(tmp_path, field, value, variant):
    left = {"ok": True, "session": _session(**{field: None})}
    right = {"ok": True, "session": _session(**{field: value})}
    argv = ["session", "activity", "--selector", "COM0"]
    if variant == "reverse":
        left, right = right, left
    elif variant == "missing":
        left["session"].pop(field)
    elif variant == "other-command":
        argv = ["device", "attach", "--selector", "COM0"]
    result = _compare(tmp_path, "l15-dut-silent", argv, left, right)
    assert bool(result["differences"]) is (variant != "approved")


@pytest.mark.memory_only
@pytest.mark.parametrize("command,case", [
    (["session", "console-attach"], "hk-01-special-keys-raw"),
    (["session", "console-detach"], "hk-01-special-keys-raw"),
    (["session", "console-list"], "hk-01-special-keys-raw"),
    (["session", "interactive-open"], "l15-context-switch-deferred-input"),
    (["session", "recover"], "l15-context-switch-deferred-input"),
    (["session", "activity"], "l15-dut-silent"),
    (["device", "attach"], "l15-exclusive-open"),
    (["device", "release"], "l15-exclusive-open"),
    (["cmd", "submit"], "l15-reboot-min-guard"),
])
@pytest.mark.parametrize("variant", ["approved", "reverse", "other-listed-case", "missing"])
def test_activity_scopes_include_observed_commands_only(tmp_path, command, case, variant):
    left = {"ok": True, "session": _session(last_tx_age_s=None)}
    right = {"ok": True, "session": _session(last_tx_age_s=0.1)}
    rc = 0
    if command == ["cmd", "submit"]:
        rc = 2
        for response in [left, right]:
            response.update(ok=False, error_code="AUTOBOOT_QUIET")
    if variant == "reverse":
        left, right = right, left
    elif variant == "other-listed-case":
        case = "sm-01-attach-to-ready"
    elif variant == "missing":
        left["session"].pop("last_tx_age_s")
    result = _compare(tmp_path, case, [*command, "--selector", "COM0"], left, right, rc=rc)
    assert bool(result["differences"]) is (variant != "approved")


@pytest.mark.memory_only
@pytest.mark.parametrize("rc,error_code", [(0, None), (2, "SESSION_NOT_READY")])
def test_submit_activity_waiver_requires_observed_quiet_rejection(tmp_path, rc, error_code):
    left = {"ok": rc == 0, "session": _session(last_tx_age_s=None)}
    right = {"ok": rc == 0, "session": _session(last_tx_age_s=0.1)}
    if error_code is not None:
        left["error_code"] = right["error_code"] = error_code
    result = _compare(tmp_path, "l15-reboot-min-guard", ["cmd", "submit", "--selector", "COM0"],
                      left, right, rc=rc)
    assert result["differences"]


@pytest.mark.memory_only
@pytest.mark.parametrize("kind", CASES)
@pytest.mark.parametrize("mutation", ["identity", "type", "different-value", "rc", "argv"])
def test_expected_difference_keeps_unapproved_shape(tmp_path, kind, mutation):
    argv, left, right = _responses(kind)
    rc = 2 if kind == "reject" else 0
    argv_b = None
    session = right["sessions"][0] if kind == "activity" else right["session"]
    if mutation == "identity":
        session["com"] = "COM1"
    elif mutation == "type":
        if kind == "reject":
            right["session"] = "not-a-snapshot"
        else:
            session[{"activity": "last_tx_age_s", "attaching": "rx_bytes_last_10s", "console": "console_count"}[kind]] = True
    elif mutation == "different-value":
        if kind == "reject":
            right["error_code"] = left["error_code"] = "SESSION_QUEUE_FULL"
        elif kind == "activity":
            left["sessions"][0]["last_tx_age_s"] = 2.0
        elif kind == "attaching":
            left["session"]["vtty"] = "/dev/pts/1"
            right["session"]["vtty"] = None
        else:
            session["console_count"] = 2
    elif mutation == "rc":
        rc = 0 if kind == "reject" else 2
    else:
        argv_b = [*argv, "--unexpected"]
    result = _compare(tmp_path, CASES[kind], argv, left, right, rc=rc, argv_b=argv_b)
    assert result["differences"]


@pytest.mark.memory_only
@pytest.mark.parametrize("variant", ["both-self", "foreign", "missing", "unknown", "failed", "other-command"])
def test_b11_requires_both_safe_snapshots(tmp_path, variant):
    left = {"ok": True, "pid": 101, "foreign_holders": {"/dev/fixture-a": {
        "device": "/dev/fixture-a", "holder_unknown": True, "pids": [101],
    }}}
    right = {"ok": True, "pid": 202, "foreign_holders": {}}
    argv = ["daemon", "status"]
    rc = 0
    if variant == "foreign":
        left["foreign_holders"]["/dev/fixture-a"]["pids"].append(303)
    elif variant == "missing":
        left["foreign_holders"] = {}
        right.pop("foreign_holders")
    elif variant == "unknown":
        left["foreign_holders"]["/dev/fixture-a"].pop("pids")
    elif variant == "failed":
        rc = 2
    elif variant == "other-command":
        argv = ["session", "list"]
    result = _compare(tmp_path, "b11-pair", argv, left, right, rc=rc)
    assert bool(result["differences"]) is (variant != "both-self")


@pytest.mark.memory_only
def test_new_rule_kinds_have_closed_schema_and_runtime_validation(tmp_path):
    rules = yaml.safe_load(RULES.read_text())
    entries = rules["expected_differences"]
    schema = json.loads(SCHEMA.read_text())
    jsonschema.Draft202012Validator.check_schema(schema)
    jsonschema.validate(entries, schema)
    for field, value in (("kind", "ignore_anything"), ("unknown", True),
                         ("fields", ["last_error"]), ("change_id", "BC-01"),
                         ("commands", [["daemon", "status"]])):
        invalid = copy.deepcopy(entries)
        invalid[0][field] = value
        with pytest.raises(jsonschema.ValidationError):
            jsonschema.validate(invalid, schema)
        broken = {**rules, "expected_differences": invalid}
        path = tmp_path / "bad-rules.yaml"
        path.write_text(yaml.safe_dump(broken))
        with pytest.raises(HarnessError):
            load_rules(path)


@pytest.mark.process_rpc
def test_existing_disposition_rows_and_lock_bytes_are_unchanged():
    """新案是鎖外提案；不得藉改舊列／分母取得通過。"""
    import subprocess

    relative = "contracts/stage3_case_disposition.yaml"
    before = yaml.safe_load(subprocess.check_output(["git", "show", f"9ef1a8c47:{relative}"], cwd=ROOT))
    after = yaml.safe_load((ROOT / relative).read_text())
    assert after["rows"] == before["rows"]
    for path in (ROOT / "tests/acceptance").glob("*.lock.json"):
        original = subprocess.check_output(["git", "show", f"9ef1a8c47:{path.relative_to(ROOT)}"], cwd=ROOT)
        assert path.read_bytes() == original, path.name
