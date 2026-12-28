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
from acceptance import regen_lock

pytestmark = [pytest.mark.core_portable]
ROOT = Path(__file__).resolve().parents[1]
RULES = ROOT / "contracts/ab_normalization.yaml"
SCHEMA = ROOT / "contracts/ab_expected_differences.schema.json"


def _session(**values):
    # 正例必須是契約完整快照，不能用只有識別欄位的物件替代。
    schema = json.loads((ROOT / "contracts/rpc_schema.json").read_text())["$defs"]["SessionPublic"]
    session = {}
    for key in schema["required"]:
        spec = schema["properties"][key]
        types = spec["type"] if isinstance(spec["type"], list) else [spec["type"]]
        session[key] = (None if "null" in types else spec["enum"][0] if "enum" in spec
                        else {"string": "fixture", "integer": 0, "number": 0.0, "boolean": False}[types[0]])
    return {**session, "session_id": "fixture-session", "com": "COM0", "state": "ATTACHING", **values}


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
    """保護既有處置列與 L1 必要節點，同時接受後續合法新增。"""
    import subprocess

    relative = "contracts/stage3_case_disposition.yaml"
    before = yaml.safe_load(subprocess.check_output(["git", "show", f"9ef1a8c47:{relative}"], cwd=ROOT))
    after = yaml.safe_load((ROOT / relative).read_text())
    for row in before["rows"]:
        assert row in after["rows"], row
    path = ROOT / "tests/acceptance/l1_required.lock.json"
    original = json.loads(subprocess.check_output(["git", "show", f"9ef1a8c47:{path.relative_to(ROOT)}"], cwd=ROOT))
    assert regen_lock._report_base_diff(original, json.loads(path.read_text()), set()) == 0


@pytest.mark.process_rpc
def test_first_round_preserved_fixed_baseline_rows_and_lock_bytes():
    """第一輪的未動基準證據固定在兩個提交間，不綁住以後的 add-only 登記。"""
    import subprocess

    def show(rev, relative):
        return subprocess.check_output(["git", "show", f"{rev}:{relative}"], cwd=ROOT)

    relative = "contracts/stage3_case_disposition.yaml"
    assert yaml.safe_load(show("9ef1a8c47", relative))["rows"] == yaml.safe_load(show("0f165455f", relative))["rows"]
    for path in (ROOT / "tests/acceptance").glob("*.lock.json"):
        relative = path.relative_to(ROOT)
        assert show("9ef1a8c47", relative) == show("0f165455f", relative), path.name


@pytest.mark.memory_only
@pytest.mark.parametrize("field", json.loads((ROOT / "contracts/rpc_schema.json").read_text())["$defs"]["SessionPublic"]["required"])
def test_rejected_session_keeps_each_missing_required_field(tmp_path, field):
    argv, left, right = _responses("reject")
    right["session"].pop(field)
    assert _compare(tmp_path, CASES["reject"], argv, left, right, rc=2)["differences"]


@pytest.mark.memory_only
@pytest.mark.parametrize("field,value", [("device_by_id", 42), ("state", "UNKNOWN"),
    ("console_count", True), ("last_probe_at", "not-a-timestamp"),
    ("capture", {"capture_id": "fixture"})])
def test_rejected_session_keeps_invalid_snapshot_fields(tmp_path, field, value):
    argv, left, right = _responses("reject")
    right["session"][field] = value
    assert _compare(tmp_path, CASES["reject"], argv, left, right, rc=2)["differences"]


@pytest.mark.memory_only
@pytest.mark.parametrize("field", ["last_tx_at", "last_probe_at"])
@pytest.mark.parametrize("value", ["not-a-timestamp", "2026-02-30T00:00:00Z", "2026-12-22T00:00:00",
    "2026-12-22", "2026-12-22T24:00:00Z", "2026-12-22T00:00:00+24:00"])
def test_activity_timestamp_keeps_invalid_date_time(tmp_path, field, value):
    left = {"ok": True, "sessions": [_session(**{field: None})]}
    right = {"ok": True, "sessions": [_session(**{field: value})]}
    assert _compare(tmp_path, CASES["activity"], ["session", "list"], left, right)["differences"]


@pytest.mark.memory_only
@pytest.mark.parametrize("case", yaml.safe_load(RULES.read_text())["expected_differences"][2]["cases"])
@pytest.mark.parametrize("variant", ["approved", "reverse", "missing", "selector", "fixed-argument", "other-case", "other-template"])
def test_console_detach_matches_template_with_distinct_client_ids(tmp_path, monkeypatch, case, variant):
    original = fakes.bridge_op_tags
    def tags(index, argv, stdout):
        result = original(index, argv, stdout)
        template = list(argv)
        template[template.index("--client-id") + 1] = "{con.client_id}"
        if variant == "other-template" and "client-b" in argv:
            template[template.index("--client-id") + 1] = "{other.client_id}"
        # 相同模板不能遮住實際 selector 或固定參數變動。
        if variant in {"selector", "fixed-argument"}:
            template = ["session", "console-detach", "--selector", "COM0", "--client-id", "{con.client_id}"]
        result["argv_template"] = template
        return result
    monkeypatch.setattr(fakes, "bridge_op_tags", tags)
    argv = ["session", "console-detach", "--selector", "COM0", "--client-id", "client-a"]
    argv_b = [*argv[:-1], "client-b"]
    left = {"ok": True, "session": _session(last_tx_age_s=None, last_probe_at=None)}
    right = {"ok": True, "session": _session(last_tx_age_s=0.5, last_probe_at="2026-12-22T00:00:00Z")}
    if variant == "reverse":
        left, right = right, left
    elif variant == "missing":
        left["session"].pop("last_probe_at")
    elif variant == "selector":
        argv_b[3] = "COM1"
    elif variant == "fixed-argument":
        argv_b.append("--unexpected")
    elif variant == "other-case":
        case = "unregistered-case"
    result = _compare(tmp_path, case, argv, left, right, argv_b=argv_b)
    assert bool(result["differences"]) is (variant != "approved")


@pytest.mark.process_rpc
@pytest.mark.parametrize("mutation", ["add-node", "remove-node", "change-selector", "add-row", "change-row", "remove-row"])
def test_baseline_guard_allows_additions_and_rejects_old_entry_changes(tmp_path, monkeypatch, mutation):
    # 僅在替身樹上重放永久保護測試，不改真正的處置表或凍結鎖。
    import subprocess
    import sys
    before = {"rows": [{"exit": "fixture-exit", "platform": "linux", "case_id": "old", "disposition": "FULL"}]}
    selector = {"argv": ["-q", "tests/fixture.py"], "paths": ["tests/fixture.py"], "markexpr": ""}
    lock = {"schema_version": 1, "sets": {"fixture": {"linux": {"selector": selector, "nodeids": ["old"]}}}}
    after, updated = copy.deepcopy(before), copy.deepcopy(lock)
    spec = updated["sets"]["fixture"]["linux"]
    if mutation == "add-node":
        spec["nodeids"].append("new")
    elif mutation == "remove-node":
        spec["nodeids"].clear()
    elif mutation == "change-selector":
        spec["selector"]["markexpr"] = "narrower"
    elif mutation == "add-row":
        after["rows"].append({**before["rows"][0], "case_id": "new"})
    elif mutation == "change-row":
        after["rows"][0]["disposition"] = "NA_A"
    else:
        after["rows"].clear()
    (tmp_path / "contracts").mkdir()
    (tmp_path / "tests/acceptance").mkdir(parents=True)
    (tmp_path / "contracts/stage3_case_disposition.yaml").write_text(yaml.safe_dump(after))
    (tmp_path / "tests/acceptance/l1_required.lock.json").write_text(json.dumps(updated))
    def show(argv, **kwargs):
        return json.dumps(lock if argv[-1].endswith(".lock.json") else before).encode()
    monkeypatch.setattr(subprocess, "check_output", show)
    monkeypatch.setattr(sys.modules[__name__], "ROOT", tmp_path)
    if mutation in {"add-node", "add-row"}:
        test_existing_disposition_rows_and_lock_bytes_are_unchanged()
    else:
        with pytest.raises(AssertionError):
            test_existing_disposition_rows_and_lock_bytes_are_unchanged()


@pytest.mark.memory_only
def test_snapshot_guard_projection_matches_authoritative_contract():
    from tools.stage3.session_snapshot import SESSION_PUBLIC_SHAPE

    contract = json.loads((ROOT / "contracts/rpc_schema.json").read_text())
    def project(spec):
        if "$ref" in spec:
            return project(contract["$defs"][spec["$ref"].split("/")[-1]])
        result = {}
        for key, value in spec.items():
            if key.startswith("x-") or key in {"description", "title", "default"}:
                continue
            if key == "properties":
                result[key] = {k: project(v) for k, v in value.items()}
            elif key == "items":
                result[key] = project(value)
            else:
                # 新增驗證語意時不能在投影中無聲略過，必須同步更新封閉檢查器。
                assert key in {"type", "required", "additionalProperties", "format", "enum", "const",
                               "minimum", "maximum", "pattern", "dependentRequired", "minItems", "uniqueItems"}
                result[key] = value
        return result
    assert SESSION_PUBLIC_SHAPE == project(contract["$defs"]["SessionPublic"])


@pytest.mark.memory_only
@pytest.mark.parametrize("value", ["2026-12-22T00:00:00Z", "2026-12-22t00:00:00z",
    "2026-12-22T08:00:00.123456789+08:00", "2026-12-21T16:00:00-08:00"])
def test_activity_timestamp_accepts_contract_date_time_formats(tmp_path, value):
    left = {"ok": True, "sessions": [_session(last_probe_at=None)]}
    right = {"ok": True, "sessions": [_session(last_probe_at=value)]}
    assert not _compare(tmp_path, CASES["activity"], ["session", "list"], left, right)["differences"]
