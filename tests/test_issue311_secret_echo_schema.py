from __future__ import annotations

import copy
import json
from pathlib import Path

import pytest
from jsonschema import Draft202012Validator, RefResolver, ValidationError

pytestmark = [pytest.mark.core_portable, pytest.mark.memory_only]

ROOT = Path(__file__).resolve().parents[1]
SCHEMA_PATH = ROOT / "contracts" / "wal_meta_events.schema.json"
RECORDS = [
    {"dir": "META", "source": "system:secret", "cmd_id": None, "payload_b64": ""},
    {
        "dir": "META",
        "source": "human:fixture-client",
        "cmd_id": "fixture-command",
        "payload_b64": "",
    },
]


def test_actual_secret_tx_records_match_complete_outer_schema() -> None:
    """Rust node 驗證實際 WAL；此節點獨立驗證 Python schema 與 sibling 關鍵字。"""
    schema = json.loads(SCHEMA_PATH.read_text(encoding="utf-8"))
    branch = next(item for item in schema["oneOf"] if item.get("title") == "secret_tx")
    outer = branch["x-outer-record"]
    validator = Draft202012Validator(outer, resolver=RefResolver.from_schema(schema))
    for record in RECORDS:
        validator.validate(record)

    mutated_outer = copy.deepcopy(outer)
    mutated_outer["properties"] = {"dir": {"const": "TX"}}
    mutated_validator = Draft202012Validator(
        mutated_outer, resolver=RefResolver.from_schema(schema)
    )
    for record in RECORDS:
        with pytest.raises(ValidationError):
            mutated_validator.validate(record)
