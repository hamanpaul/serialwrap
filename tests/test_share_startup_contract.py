"""issue 414 W2 私有程序契約；開埠行為另由 Rust 替身測試驗證。"""
import json
import re
from pathlib import Path

import jsonschema
import pytest
import yaml

pytestmark = [pytest.mark.core_portable, pytest.mark.memory_only]
ROOT = Path(__file__).resolve().parents[1]


def test_excluded_target_is_private_rust_process_error():
    catalog = yaml.safe_load((ROOT / "contracts/error_codes.yaml").read_text(encoding="utf-8"))
    code = next(entry for entry in catalog["codes"] if entry["code"] == "SHARE_DEVICE_EXCLUDED")
    rpc = json.loads((ROOT / "contracts/rpc_schema.json").read_text(encoding="utf-8"))
    assert code["rust_only"] is True
    assert code["scope"]["interfaces"] == ["proc"]
    assert code["scope"]["methods"] == ["serialwrapd"]
    assert code["uart_tx"] == "none"
    assert code["code"] in rpc["x-rust-private-share-daemon"]["startup_errors"]
    assert all(code["code"] not in method.get("errors", []) for method in rpc["x-methods"].values())


def test_refusal_reasons_match_the_daemon_and_the_guide():
    """daemon 印的分類字、契約與文件只有同一組。"""
    source = (ROOT / "crates/sw-pal/src/share_device.rs").read_text(encoding="utf-8")
    printed = re.findall(r'pub const [A-Z]+: &str = "SHARE_DEVICE_EXCLUDED: ([a-z]+)";', source)
    rpc = json.loads((ROOT / "contracts/rpc_schema.json").read_text(encoding="utf-8"))
    reasons = rpc["x-rust-private-share-daemon"]["startup_refusal"]["reasons"]
    assert printed and sorted(printed) == sorted(reasons)
    guide = (ROOT / "docs/share-uart.md").read_text(encoding="utf-8")
    table = guide.split("### 拒絕原因", 1)[1].split("\n### ", 1)[0]
    assert sorted(re.findall(r"^\| `([a-z]+)` \|", table, re.M)) == sorted(reasons)


def test_private_pipe_report_requires_bound_endpoint_and_generation():
    rpc = json.loads((ROOT / "contracts/rpc_schema.json").read_text(encoding="utf-8"))
    schema = rpc["x-rust-private-share-daemon"]["endpoint_report"]["schema"]
    valid = {"endpoint": "tcp://127.0.0.1:47005", "generation": "a" * 32}
    jsonschema.validate(valid, schema)
    jsonschema.validate({**valid, "endpoint": "tcp://127.0.0.1:65535"}, schema)
    for invalid in [
        {"endpoint": valid["endpoint"]},
        {"generation": valid["generation"]},
        {**valid, "endpoint": "tcp://127.0.0.1:0"},
        {**valid, "endpoint": "tcp://127.0.0.1:65536"},
        {**valid, "endpoint": "tcp://0.0.0.0:47005"},
        {**valid, "generation": "前一代"},
        {**valid, "secret": "不得出現在此回報"},
    ]:
        with pytest.raises(jsonschema.ValidationError):
            jsonschema.validate(invalid, schema)
