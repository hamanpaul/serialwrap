"""0.5.3 比較提案：只放過具名命令、欄位、案例與核可方向。"""

from __future__ import annotations

import copy
import gzip
import hashlib
import json
import subprocess
from pathlib import Path

import jsonschema
import pytest
import yaml

import fakes_ab_diff as fakes
from tools.stage3.ab_diff import diff_l15, load_rules
from tools.stage3.reason_codes import HarnessError
from tools.stage3 import required_cases
from acceptance import regen_lock
from scripts.rust import check_p4_cases

pytestmark = [pytest.mark.core_portable]
ROOT = Path(__file__).resolve().parents[1]
RULES = ROOT / "contracts/ab_normalization.yaml"
SCHEMA = ROOT / "contracts/ab_expected_differences.schema.json"
BASELINE = ROOT / "tests/fixtures/stage3_rules_053_baseline.json.gz"


def _saved_baseline():
    # 固定兩個提交各以 ls-tree 列舉後逐 blob 核對，內容相同才共用快照。
    # gzip 僅壓縮測試資料，mtime=0；不重算、不改寫任何凍結鎖。
    raw = gzip.decompress(BASELINE.read_bytes())
    assert hashlib.sha256(raw).hexdigest() == "a7493b814ca52b19b51aaff3f2a116a63e16d56b9b09359670d2874528bf6b1d"
    return json.loads(raw)


def _historical_paths(rev):
    """只在有效淺層 checkout 明確缺少提交時讀凍結測試資料。"""
    shallow = subprocess.check_output(
        ["git", "rev-parse", "--is-shallow-repository"], cwd=ROOT, stderr=subprocess.PIPE,
    ).strip()
    assert shallow in (b"true", b"false"), shallow
    try:
        subprocess.check_output(["git", "rev-parse", "--verify", "--quiet", f"{rev}^{{commit}}"],
                                cwd=ROOT, stderr=subprocess.PIPE)
    except subprocess.CalledProcessError as exc:
        # --quiet 的 1 明確表示找不到提交；128 等 Git 錯誤不得以快照掩蓋。
        if shallow != b"true" or exc.returncode != 1:
            raise
        saved = _saved_baseline()
        assert rev in saved["revisions"], rev
        return sorted(saved["locks"]), False
    paths = subprocess.check_output(
        ["git", "ls-tree", "-r", "--name-only", rev, "--", "tests/acceptance"], cwd=ROOT,
    ).decode().splitlines()
    return sorted(path for path in paths if path.endswith(".lock.json")), True


def _historical_raw(rev, relative, available):
    if available:
        return subprocess.check_output(["git", "show", f"{rev}:{relative}"], cwd=ROOT)
    return _saved_baseline()["locks"][relative].encode()


def _historical_rows(rev, available):
    if available:
        raw = subprocess.check_output(
            ["git", "show", f"{rev}:contracts/stage3_case_disposition.yaml"], cwd=ROOT,
        )
        return yaml.safe_load(raw)["rows"]
    return _saved_baseline()["rows"]


def _assert_add_only_lock(relative, before, after):
    """沿用既有專用檢查器，補齊 cases／P4 的舊成員與屬性保護。"""
    assert before["schema_version"] == after["schema_version"], relative
    name = Path(relative).name
    if name == "stage3_required_cases.lock.json":
        raw = json.dumps(before).encode()
        assert required_cases._base_errors(
            after, {}, base="9ef1a8c47", repo_root=ROOT,
            source_reader=lambda rev, path: raw if path == relative else None,
        ) == []
    elif name == "l1_required.lock.json":
        assert regen_lock._report_base_diff(before, after, set()) == 0
        for set_id, platforms in before["sets"].items():
            for platform, spec in platforms.items():
                assert spec["selector"] == after["sets"][set_id][platform]["selector"]
    elif name == "cases.lock.json":
        for set_id, members in before["sets"].items():
            assert set(members) <= set(after["sets"][set_id]), set_id
        for case_id, attrs in before["case_attrs"].items():
            assert json.dumps(attrs, sort_keys=True) == json.dumps(
                after["case_attrs"][case_id], sort_keys=True,
            ), case_id
    elif name == "p4_required.lock.json":
        assert after.get("case_set_sha256") == check_p4_cases._set_digest(after["cases"]), relative
        for row in before["cases"]:
            assert row in after["cases"], row["case_id"]
        assert set(before["error_codes_at_freeze"]) <= set(after["error_codes_at_freeze"])
        assert before["frozen_commit"] == after["frozen_commit"]
        assert set(before["amended_commits"]) <= set(after["amended_commits"])
    else:
        pytest.fail(f"尚未定義鎖的 add-only 契約：{relative}")


def _replay_baseline(tmp_path, monkeypatch, *, snapshots=None, missing_history=False):
    """只在替身樹改動鎖；模擬 git 的提交內容與清單。"""
    import sys

    saved = _saved_baseline()
    for relative, raw in saved["locks"].items():
        path = tmp_path / relative
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(raw)
    path = tmp_path / "contracts/stage3_case_disposition.yaml"
    path.parent.mkdir()
    path.write_text(yaml.safe_dump({"rows": saved["rows"]}))
    snapshots = snapshots or {rev: copy.deepcopy(saved) for rev in saved["revisions"]}

    def git(argv, **kwargs):
        if argv[1] == "ls-tree":
            return ("\n".join(sorted(snapshots[argv[4]]["locks"])) + "\n").encode()
        if argv[1] == "rev-parse":
            if "--is-shallow-repository" in argv:
                return b"true\n" if missing_history else b"false\n"
            if missing_history:
                raise subprocess.CalledProcessError(1, argv)
            return b"fixture-commit\n"
        assert argv[1] == "show", argv
        rev, relative = argv[-1].split(":", 1)
        if relative == "contracts/stage3_case_disposition.yaml":
            return yaml.safe_dump({"rows": snapshots[rev]["rows"]}).encode()
        return snapshots[rev]["locks"][relative].encode()

    monkeypatch.setattr(subprocess, "check_output", git)
    monkeypatch.setattr(sys.modules[__name__], "ROOT", tmp_path)
    return saved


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
    """逐一保護四把現行鎖的舊成員與屬性，同時接受合法追加。"""
    paths, available = _historical_paths("9ef1a8c47")
    relative = "contracts/stage3_case_disposition.yaml"
    after = yaml.safe_load((ROOT / relative).read_text())
    for row in _historical_rows("9ef1a8c47", available):
        assert row in after["rows"], row
    for relative in paths:
        original = json.loads(_historical_raw("9ef1a8c47", relative, available))
        _assert_add_only_lock(relative, original, json.loads((ROOT / relative).read_text()))


@pytest.mark.process_rpc
def test_first_round_preserved_fixed_baseline_rows_and_lock_bytes():
    """第一輪的未動基準證據固定在兩個提交間，不綁住以後的 add-only 登記。"""
    before_paths, before_available = _historical_paths("9ef1a8c47")
    after_paths, after_available = _historical_paths("0f165455f")
    assert before_paths == after_paths
    assert _historical_rows("9ef1a8c47", before_available) == _historical_rows("0f165455f", after_available)
    for relative in before_paths:
        assert _historical_raw("9ef1a8c47", relative, before_available) == _historical_raw(
            "0f165455f", relative, after_available,
        ), relative


@pytest.mark.memory_only
@pytest.mark.parametrize("lock_name", ["stage3_required_cases", "cases", "p4_required", "l1_required"])
@pytest.mark.parametrize("mutation", ["remove", "attribute", "add"])
def test_current_guard_protects_every_lock(tmp_path, monkeypatch, lock_name, mutation):
    _replay_baseline(tmp_path, monkeypatch)
    path = tmp_path / f"tests/acceptance/{lock_name}.lock.json"
    lock = json.loads(path.read_text())
    if lock_name == "stage3_required_cases":
        spec = lock["exits"]["S3-L15-RELEASE-AB-LINUX"]["linux"]
        if mutation == "remove":
            spec["case_ids"].remove("l15-reject-zero-tx")
        elif mutation == "attribute":
            spec["layer"] = "L3"
        else:
            spec["case_ids"].append("fixture-new-case")
    elif lock_name == "cases":
        spec = next(iter(lock["case_attrs"].values()))
        if mutation == "remove":
            next(iter(lock["sets"].values())).pop()
        elif mutation == "attribute":
            spec["expected"] = "INSUFFICIENT"
        else:
            next(iter(lock["sets"].values())).append("fixture-new-case")
            lock["case_attrs"]["fixture-new-case"] = copy.deepcopy(spec)
    elif lock_name == "p4_required":
        if mutation == "remove":
            lock["cases"].pop()
        elif mutation == "attribute":
            lock["cases"][0]["sha256"] = "changed"
        else:
            lock["cases"].append({"case_id": "fixture-new-case", "sha256": "fixture", "tests": ["new"]})
            lock["case_set_sha256"] = check_p4_cases._set_digest(lock["cases"])
    else:
        spec = next(iter(next(iter(lock["sets"].values())).values()))
        if mutation == "remove":
            spec["nodeids"].pop()
        elif mutation == "attribute":
            spec["selector"]["markexpr"] = "narrower"
        else:
            spec["nodeids"].append("fixture-new-node")
    path.write_text(json.dumps(lock))
    if mutation == "add":
        test_existing_disposition_rows_and_lock_bytes_are_unchanged()
    else:
        with pytest.raises(AssertionError):
            test_existing_disposition_rows_and_lock_bytes_are_unchanged()


@pytest.mark.memory_only
@pytest.mark.parametrize("missing_history", [False, True])
@pytest.mark.parametrize("mutation", ["missing", "stale-after-add", "valid-after-add"])
def test_p4_guard_requires_current_case_set_digest(tmp_path, monkeypatch, missing_history, mutation):
    _replay_baseline(tmp_path, monkeypatch, missing_history=missing_history)
    path = tmp_path / "tests/acceptance/p4_required.lock.json"
    lock = json.loads(path.read_text())
    if mutation == "missing":
        lock.pop("case_set_sha256")
    else:
        lock["cases"].append({"case_id": "fixture-new-case", "sha256": "fixture", "tests": ["new"]})
        if mutation == "valid-after-add":
            lock["case_set_sha256"] = check_p4_cases._set_digest(lock["cases"])
    path.write_text(json.dumps(lock))
    if mutation == "valid-after-add":
        test_existing_disposition_rows_and_lock_bytes_are_unchanged()
    else:
        with pytest.raises(AssertionError):
            test_existing_disposition_rows_and_lock_bytes_are_unchanged()


@pytest.mark.memory_only
@pytest.mark.parametrize("missing_history", [False, True])
@pytest.mark.parametrize("replacement", [0, 0.0])
def test_case_attrs_guard_rejects_boolean_replaced_by_number(tmp_path, monkeypatch, missing_history, replacement):
    _replay_baseline(tmp_path, monkeypatch, missing_history=missing_history)
    path = tmp_path / "tests/acceptance/cases.lock.json"
    lock = json.loads(path.read_text())
    attrs = lock["case_attrs"]["bb-alias-assign-persists-device-binding"]
    assert attrs["stage0_required"] is False
    attrs["stage0_required"] = replacement
    path.write_text(json.dumps(lock))
    with pytest.raises(AssertionError):
        test_existing_disposition_rows_and_lock_bytes_are_unchanged()


@pytest.mark.process_rpc
@pytest.mark.parametrize("guard", [
    "test_existing_disposition_rows_and_lock_bytes_are_unchanged",
    "test_first_round_preserved_fixed_baseline_rows_and_lock_bytes",
    "test_saved_baseline_matches_each_available_commit",
])
def test_invalid_git_repository_cannot_use_saved_baseline(tmp_path, monkeypatch, guard):
    invalid_git_dir = tmp_path / "invalid-git-dir"
    invalid_git_dir.write_text("不是 Git repository")
    monkeypatch.setenv("GIT_DIR", str(invalid_git_dir))
    with pytest.raises(subprocess.CalledProcessError):
        globals()[guard]()


@pytest.mark.memory_only
@pytest.mark.parametrize("shallow,returncode", [(False, 1), (False, 128), (True, 128)])
def test_git_query_error_cannot_use_saved_baseline(monkeypatch, shallow, returncode):
    def git(argv, **kwargs):
        assert argv[1] == "rev-parse", argv
        if "--is-shallow-repository" in argv:
            return b"true\n" if shallow else b"false\n"
        raise subprocess.CalledProcessError(returncode, argv)

    monkeypatch.setattr(subprocess, "check_output", git)
    with pytest.raises(subprocess.CalledProcessError):
        _historical_paths("9ef1a8c47")


@pytest.mark.memory_only
def test_historical_guard_ignores_new_worktree_lock(tmp_path, monkeypatch):
    _replay_baseline(tmp_path, monkeypatch)
    (tmp_path / "tests/acceptance/future.lock.json").write_text("{}")
    test_first_round_preserved_fixed_baseline_rows_and_lock_bytes()


@pytest.mark.memory_only
@pytest.mark.parametrize("mutation", ["added", "removed", "content"])
def test_historical_guard_rejects_commit_lock_changes(tmp_path, monkeypatch, mutation):
    saved = _saved_baseline()
    snapshots = {rev: copy.deepcopy(saved) for rev in saved["revisions"]}
    locks = snapshots["0f165455f"]["locks"]
    if mutation == "added":
        locks["tests/acceptance/future.lock.json"] = "{}"
    elif mutation == "removed":
        locks.pop("tests/acceptance/p4_required.lock.json")
    else:
        locks["tests/acceptance/p4_required.lock.json"] += "\n"
    _replay_baseline(tmp_path, monkeypatch, snapshots=snapshots)
    with pytest.raises(AssertionError):
        test_first_round_preserved_fixed_baseline_rows_and_lock_bytes()


@pytest.mark.memory_only
@pytest.mark.parametrize("remove", [False, True])
def test_shallow_checkout_uses_saved_members(tmp_path, monkeypatch, remove):
    _replay_baseline(tmp_path, monkeypatch, missing_history=True)
    if remove:
        path = tmp_path / "tests/acceptance/stage3_required_cases.lock.json"
        lock = json.loads(path.read_text())
        lock["exits"]["S3-L15-RELEASE-AB-LINUX"]["linux"]["case_ids"].remove("l15-reject-zero-tx")
        path.write_text(json.dumps(lock))
        with pytest.raises(AssertionError):
            test_existing_disposition_rows_and_lock_bytes_are_unchanged()
    else:
        test_existing_disposition_rows_and_lock_bytes_are_unchanged()
        test_first_round_preserved_fixed_baseline_rows_and_lock_bytes()


@pytest.mark.process_rpc
def test_saved_baseline_matches_each_available_commit():
    saved = _saved_baseline()
    for rev in saved["revisions"]:
        paths, available = _historical_paths(rev)
        assert paths == sorted(saved["locks"])
        assert _historical_rows(rev, available) == saved["rows"]
        for relative in paths:
            assert _historical_raw(rev, relative, available).decode() == saved["locks"][relative]


@pytest.mark.memory_only
@pytest.mark.parametrize("operation", ["ls-tree", "show"])
def test_available_commit_read_failure_is_not_replaced_by_fixture(monkeypatch, operation):
    def git(argv, **kwargs):
        if argv[1] == operation:
            raise subprocess.CalledProcessError(128, argv)
        if "--is-shallow-repository" in argv:
            return b"false\n"
        return b"fixture-commit\n"

    monkeypatch.setattr(subprocess, "check_output", git)
    with pytest.raises(subprocess.CalledProcessError):
        if operation == "ls-tree":
            _historical_paths("9ef1a8c47")
        else:
            _historical_raw("9ef1a8c47", "tests/acceptance/cases.lock.json", True)


@pytest.mark.memory_only
def test_shallow_checkout_cannot_skip_missing_fixture(tmp_path, monkeypatch):
    import sys

    _replay_baseline(tmp_path, monkeypatch, missing_history=True)
    monkeypatch.setattr(sys.modules[__name__], "BASELINE", tmp_path / "missing.json.gz")
    with pytest.raises(FileNotFoundError):
        test_existing_disposition_rows_and_lock_bytes_are_unchanged()


@pytest.mark.memory_only
@pytest.mark.parametrize("fraction", ["", ".1", ".123", ".123456", ".123456789"])
@pytest.mark.parametrize("zone", ["Z", "+08:00"])
@pytest.mark.parametrize("date_time,valid", [
    ("2026-12-22T08:00:00", True), ("2026-02-30T08:00:00", False),
    ("2026-12-22T25:00:00", False),
])
def test_date_time_fraction_is_independent_of_python_parser(monkeypatch, fraction, zone, date_time, valid):
    from datetime import datetime
    from tools.stage3 import session_snapshot

    class Python310DateTime:
        @staticmethod
        def fromisoformat(value):
            # 3.10 只接受 3 或 6 位小數；合法任意精度不得交給它解析。
            import re
            match = re.search(r"\.([0-9]+)", value)
            if match and len(match[1]) not in (3, 6):
                raise ValueError("Python 3.10 小數秒限制")
            return datetime.fromisoformat(value)

    value = date_time + fraction + zone
    assert session_snapshot.valid_date_time(value) is valid
    monkeypatch.setattr(session_snapshot, "datetime", Python310DateTime)
    assert session_snapshot.valid_date_time(value) is valid


@pytest.mark.memory_only
@pytest.mark.parametrize("value", [
    "2026-12-22T08:00:00", "2026-12-22T08:00:00.123456789",
    "2026-12-22T08:00:00+24:00", "2026-12-22T08:00:00-08:60",
    "2026-12-22T08:00:00.Z", "2026-12-22T08:60:00Z", "2026-12-22T08:00:60Z",
])
def test_date_time_still_rejects_invalid_format_and_ranges(value):
    from tools.stage3.session_snapshot import valid_date_time

    assert not valid_date_time(value)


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
    saved = _replay_baseline(tmp_path, monkeypatch)
    before = {"rows": saved["rows"]}
    lock = json.loads(saved["locks"]["tests/acceptance/l1_required.lock.json"])
    after, updated = copy.deepcopy(before), copy.deepcopy(lock)
    spec = next(iter(next(iter(updated["sets"].values())).values()))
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
    (tmp_path / "contracts/stage3_case_disposition.yaml").write_text(yaml.safe_dump(after))
    (tmp_path / "tests/acceptance/l1_required.lock.json").write_text(json.dumps(updated))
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
