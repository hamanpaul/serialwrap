"""issue 311 secret_tx WAL 紀錄的 schema 回歸測試。

範圍（rulings v051.md 2026-11-29「i311 secret_tx WAL schema 驗證的歸屬」，19b1b5a2）：
- 本檔以固定樣本（RECORDS）驗證 `contracts/wal_meta_events.schema.json` 的完整外層 schema，
  並以外層 sibling 關鍵字突變證明驗證會轉紅；守的是 schema 本身。
- 「daemon 實際產生的 secret_tx WAL 紀錄符合完整外層 schema」由 Cargo 節點
  `crates/sw-daemon/tests/issue311_secret_echo.rs` 的實際 WAL schema 測試負責（cargo 必要集合）。
"""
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
