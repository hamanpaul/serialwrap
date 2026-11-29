from __future__ import annotations

import copy
import json
import os
import shutil
import subprocess
from pathlib import Path

import pytest
from jsonschema import Draft202012Validator, RefResolver, ValidationError

pytestmark = [pytest.mark.core_portable, pytest.mark.process_rpc]

ROOT = Path(__file__).resolve().parents[1]
SCHEMA_PATH = ROOT / "contracts" / "wal_meta_events.schema.json"
FIXTURE_ENV = "SERIALWRAP_ISSUE311_SCHEMA_FIXTURE"
RUST_TEST = "issue311_secret_tx_auto_and_manual_records_match_contract_outer_shapes"


def test_actual_secret_tx_records_match_complete_outer_schema(tmp_path: Path) -> None:
    cargo = shutil.which("cargo")
    assert cargo is not None, "Rust 測試環境必須提供 cargo，不能略過實際 WAL fixture 產生"

    fixture_path = tmp_path / "issue311-secret-tx-records.json"
    env = os.environ.copy()
    env[FIXTURE_ENV] = str(fixture_path)
    env.setdefault("CARGO_TARGET_DIR", str(ROOT / "target"))
    env.setdefault("CARGO_INCREMENTAL", "0")
    env.setdefault("CARGO_BUILD_JOBS", "6")
    command = [
        cargo,
        "test",
        "-p",
        "sw-daemon",
        "--features",
        "test-fakes",
        "--test",
        "issue311_secret_echo",
        RUST_TEST,
        "--",
        "--exact",
    ]
    result = subprocess.run(
        command, cwd=ROOT, env=env, text=True, capture_output=True, check=False
    )
    assert result.returncode == 0, (
        f"Rust 測試未產生實際 WAL fixture：{command!r}\n"
        f"stdout:\n{result.stdout}\nstderr:\n{result.stderr}"
    )

    records = json.loads(fixture_path.read_text(encoding="utf-8"))
    assert isinstance(records, list)
    assert len(records) == 2
    sources = {record.get("source") for record in records}
    assert "system:secret" in sources
    assert any(isinstance(source, str) and source.startswith("human:") for source in sources)

    schema = json.loads(SCHEMA_PATH.read_text(encoding="utf-8"))
    branch = next(item for item in schema["oneOf"] if item.get("title") == "secret_tx")
    outer = branch["x-outer-record"]
    validator = Draft202012Validator(outer, resolver=RefResolver.from_schema(schema))
    for record in records:
        validator.validate(record)

    mutated_outer = copy.deepcopy(outer)
    mutated_outer["properties"] = {"dir": {"const": "TX"}}
    mutated_validator = Draft202012Validator(
        mutated_outer, resolver=RefResolver.from_schema(schema)
    )
    for record in records:
        with pytest.raises(ValidationError):
            mutated_validator.validate(record)
