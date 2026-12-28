"""issue 414 W3 私有 helper 契約；不改 Python RPC 與 help golden。"""
import json
from pathlib import Path

import jsonschema
import pytest
import yaml

pytestmark = [pytest.mark.core_portable, pytest.mark.memory_only]
ROOT = Path(__file__).resolve().parents[1]


def test_gateway_errors_are_private_rust_only():
    rpc = json.loads((ROOT / "contracts/rpc_schema.json").read_text(encoding="utf-8"))
    cli = json.loads((ROOT / "contracts/cli_schema.json").read_text(encoding="utf-8"))
    codes = yaml.safe_load((ROOT / "contracts/error_codes.yaml").read_text(encoding="utf-8"))["codes"]
    helper = rpc["x-rust-share-gateway"]
    assert set(helper["errors"]) == {"SHARE_INVITE_INVALID", "SHARE_FORBIDDEN", "SHARE_DAEMON_DOWN", "SHARE_OUTCOME_UNKNOWN", "SHARE_ENDED", "SESSION_RECOVERING"}
    assert helper["errors"] == cli["x-rust-share-helper"]["errors"]
    # daemon 暫時沒有回應時沿用既有的錯誤碼，不是分享專用；它必須仍代表可重試而且沒有送出。
    busy = next(c for c in codes if c["code"] == "SESSION_RECOVERING")
    assert (busy["retryable"], busy["uart_tx"], busy.get("rust_only", False)) == ("yes", "none", False)
    assert "SESSION_RECOVERING" in helper["failure_evidence"]
    for name in set(helper["errors"]) - {"SESSION_RECOVERING"}:
        entry = next(c for c in codes if c["code"] == name)
        assert entry["rust_only"] is True
        assert entry["scope"]["interfaces"] == ["proc"]
        assert entry["scope"]["methods"] == (["serialwrap-share", "serialwrap-share-client"] if name == "SHARE_ENDED" else ["serialwrap-share"])
        assert all(name not in method.get("errors", []) for method in rpc["x-methods"].values())


def test_share_wire_schema_rejects_extra_fields():
    wire = json.loads((ROOT / "contracts/share_wire.schema.json").read_text(encoding="utf-8"))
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
        manifest = tomllib.loads((ROOT / "crates" / crate / "Cargo.toml").read_text(encoding="utf-8"))
        assert not {"rustls", "rcgen", "tungstenite", "sw-share"}.intersection(manifest.get("dependencies", {}))


def test_gateway_files_use_explicit_utf8():
    """模擬 Windows 非 UTF-8 預設編碼，保留真正的 JSON／YAML／TOML 解析。"""
    import runpy
    from unittest.mock import patch
    read_text = Path.read_text

    def windows_read(path, *args, **kwargs):
        if not args and "encoding" not in kwargs:
            kwargs["encoding"] = "cp950"
        return read_text(path, *args, **kwargs)

    with patch.object(Path, "read_text", windows_read):
        module = runpy.run_path(str(Path(__file__)))
        module["test_gateway_errors_are_private_rust_only"]()
        module["test_share_wire_schema_rejects_extra_fields"]()
        module["test_helper_does_not_join_main_binary_dependency_graph"]()


def test_wire_shapes_match_runtime_rejections():
    rpc = json.loads((ROOT / "contracts/rpc_schema.json").read_text(encoding="utf-8"))
    assert "SHARE_FORBIDDEN" in rpc["x-rust-share-gateway"]["errors"]
    wire = json.loads((ROOT / "contracts/share_wire.schema.json").read_text(encoding="utf-8"))
    for raw in (ROOT / "crates/sw-share/tests/data/invalid-shapes.jsonl").read_text(encoding="utf-8").splitlines():
        with pytest.raises(jsonschema.ValidationError):
            jsonschema.validate(json.loads(raw), wire)


def test_wire_accepts_default_cli_agent_source():
    wire = json.loads((ROOT / "contracts/share_wire.schema.json").read_text(encoding="utf-8"))
    payload = json.loads((ROOT / "crates/sw-share/tests/data/default-cli-submit.json").read_text(encoding="utf-8"))
    assert payload["params"]["source"] == "agent"
    jsonschema.validate(payload, wire)
