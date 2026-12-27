"""issue 414 W3 私有 helper 契約；不改 Python RPC 與 help golden。"""
import json
from pathlib import Path

import jsonschema
import pytest
import yaml

pytestmark = [pytest.mark.core_portable, pytest.mark.memory_only]
ROOT = Path(__file__).resolve().parents[1]


def test_gateway_errors_are_private_rust_only():
    rpc = json.loads((ROOT / "contracts/rpc_schema.json").read_text())
    cli = json.loads((ROOT / "contracts/cli_schema.json").read_text())
    codes = yaml.safe_load((ROOT / "contracts/error_codes.yaml").read_text())["codes"]
    helper = rpc["x-rust-share-gateway"]
    assert set(helper["errors"]) == {"SHARE_INVITE_INVALID", "SHARE_FORBIDDEN", "SHARE_DAEMON_DOWN", "SHARE_OUTCOME_UNKNOWN"}
    assert helper["errors"] == cli["x-rust-share-helper"]["errors"]
    for name in helper["errors"]:
        entry = next(c for c in codes if c["code"] == name)
        assert entry["rust_only"] is True
        assert entry["scope"]["interfaces"] == ["proc"]
        assert entry["scope"]["methods"] == ["serialwrap-share"]
        assert all(name not in method.get("errors", []) for method in rpc["x-methods"].values())


def test_share_wire_schema_rejects_extra_fields():
    wire = json.loads((ROOT / "contracts/share_wire.schema.json").read_text())
    valid = {"method": "command.submit", "params": {"selector": "COM20", "cmd": "echo x", "source": "agent:diag"}}
    jsonschema.validate(valid, wire)
    for invalid in [
        {**valid, "secret": "x"},
        {"method": "Command.submit", "params": valid["params"]},
        {"method": "command.submit", "params": {**valid["params"], "com": "COM21"}},
        {"method": "command.submit", "params": {**valid["params"], "cmd": "a\nb"}},
        {"method": "command.submit", "params": {**valid["params"], "priority": 11}},
        {"method": "command.submit", "params": {**valid["params"], "timeout_s": 61}},
        {"method": "file.push", "params": {}},
    ]:
        with pytest.raises(jsonschema.ValidationError):
            jsonschema.validate(invalid, wire)


def test_helper_does_not_join_main_binary_dependency_graph():
    import tomllib
    for crate in ["sw-cli", "sw-daemon", "sw-proto", "sw-core", "sw-pal"]:
        manifest = tomllib.loads((ROOT / "crates" / crate / "Cargo.toml").read_text())
        assert not {"rustls", "rcgen", "tungstenite", "sw-share"}.intersection(manifest.get("dependencies", {}))
