"""SC-43：RPC schema、錯誤目錄與 session_event 格式的契約驗證。"""
import json
from pathlib import Path
import unittest
import pytest
import yaml
from jsonschema import Draft202012Validator, ValidationError

pytestmark = [pytest.mark.core_portable, pytest.mark.memory_only]
ROOT = Path(__file__).resolve().parents[1]


def test_usb_reset_error_catalog():
    """新錯誤必須由 CLI 表達，且 catalog 宣告其可達與不可自動重試。"""
    codes = {
        "USB_RESET_UNAVAILABLE", "USB_RESET_PERMISSION_DENIED", "USB_RESET_SHARED",
        "USB_RESET_BUSY", "USB_RESET_FAILED", "USB_RESET_NOT_RECOVERED",
    }
    catalog = yaml.safe_load((ROOT / "contracts/error_codes.yaml").read_text())
    methods = json.loads((ROOT / "contracts/rpc_schema.json").read_text())["x-methods"]
    assert "device.usb_reset" not in methods
    cli = json.loads((ROOT / "contracts/cli_schema.json").read_text())
    def entries(value):
        if isinstance(value, dict):
            yield value
            for v in value.values():
                yield from entries(v)
        elif isinstance(value, list):
            for v in value:
                yield from entries(v)
    command = next(e for e in entries(cli) if e.get("name") == "usb-reset")
    assert command["rpc"] is None
    assert codes == set(command["x-errors"])
    for code in codes:
        entry = next(e for e in catalog["codes"] if e["code"] == code)
        assert entry["reachable"] is True
        assert entry["status"] == "IMPLEMENTED"
        assert entry["retryable"] == "no"
        assert entry["scope"]["interfaces"] == ["cli_local"]
        assert entry["scope"]["methods"] == ["device usb-reset"]


def test_session_event_schema_rejects_unknown_events():
    schema = json.loads((ROOT / "contracts/rpc_schema.json").read_text())["$defs"]["SessionEventRule"]
    validator = Draft202012Validator(schema)
    rule = json.loads((ROOT / "tests/fixtures/i233-session-event-rule.json").read_text())
    validator.validate(rule)
    rule["pattern"]["value"] = "transport_recovered"
    validator.validate(rule)
    for invalid in ["transport_stall_suspected", "transport.*", "unknown"]:
        rule["pattern"]["value"] = invalid
        with unittest.TestCase().assertRaises(ValidationError):
            validator.validate(rule)


def test_t3_session_event_required_fields_match_rpc():
    """T3：schema 與正式規則驗證器共用完整有效案例及必要欄位。"""
    schema = json.loads((ROOT / "contracts/rpc_schema.json").read_text())["$defs"]["SessionEventRule"]
    validator = Draft202012Validator(schema)
    rule = json.loads((ROOT / "tests/fixtures/i233-session-event-rule.json").read_text())
    validator.validate(rule)
    for field in rule:
        incomplete = {k: v for k, v in rule.items() if k != field}
        with pytest.raises(ValidationError, match="required"):
            validator.validate(incomplete)


def test_u7_time_coercion_shared_schema_cases():
    """U7：與 Rust 正式 rule_set 共用數字字串、布林及數值邊界。"""
    schema = json.loads((ROOT / "contracts/rpc_schema.json").read_text())["$defs"]["SessionEventRule"]
    rule = json.loads((ROOT / "tests/fixtures/i233-session-event-rule.json").read_text())
    for case in json.loads((ROOT / "tests/fixtures/i233-time-coercion.json").read_text()):
        for field, accepted in [("timeout_ms", "accepted"), ("cooldown_ms", "cooldown_accepted")]:
            candidate = dict(rule, **{field: case["value"]})
            assert Draft202012Validator(schema).is_valid(candidate) == case[accepted], (field, case)
