"""issue 182：reload 對外 schema；產品行為另由 Rust profile_reload.rs 驗證。"""
import json
from pathlib import Path

import jsonschema
import pytest

pytestmark = [pytest.mark.core_portable, pytest.mark.memory_only]
ROOT = Path(__file__).resolve().parents[1]


def test_l7_reload_status_requires_auditable_profile_refs():
    schema = json.loads((ROOT / "contracts/rpc_schema.json").read_text())
    result = schema["x-methods"]["daemon.reload"]["result"]
    reply = {
        "ok": True,
        "profile_generation": 1,
        "profile_loaded_at": "2026-12-26T00:00:00Z",
        "profile_refs": [{"path": "/isolated/profiles/a.yaml", "mtime_ns": 42, "digest": "a" * 64}],
    }
    jsonschema.validate(reply, result)
    for field in ("profile_generation", "profile_loaded_at", "profile_refs"):
        invalid = dict(reply)
        del invalid[field]
        with pytest.raises(jsonschema.ValidationError):
            jsonschema.validate(invalid, result)
    reply["profile_refs"][0]["digest"] = "非摘要"
    with pytest.raises(jsonschema.ValidationError):
        jsonschema.validate(reply, result)


def test_l1_l6_reload_errors_are_declared_and_leave_catalog_unchanged():
    import yaml

    rpc = json.loads((ROOT / "contracts/rpc_schema.json").read_text())
    codes = yaml.safe_load((ROOT / "contracts/error_codes.yaml").read_text())["codes"]
    declared = {entry["code"]: entry for entry in codes}
    for code in ("PROFILE_RELOAD_INVALID", "PROFILE_RELOAD_CONFLICT"):
        assert code in rpc["x-methods"]["daemon.reload"]["errors"]
        assert declared[code]["scope"]["methods"] == ["daemon.reload"]
        assert declared[code]["uart_tx"] == "none"
        assert "catalog 保持不變" in declared[code]["side_effect"]
