"""Stage 3 T16-a1：release manifest schema 的 Python daemon 退役形狀（T-09）。

依 design-5b3-t16a §4 T16A-4、§5.3 T-09 與 plan Task 16（`test_schema_stage3_requires_marker` 等三列）：

- 新增頂層 ``retirement``：object、``additionalProperties: false``，只有 ``python_daemon``（const ``"removed"``）；
- ``stage == "3"``：必須帶 ``retirement``，daemon ``implementation`` 為 ``"rust"``，不得有
  ``components.python_cli_delegate``，daemon 不得有 ``entry``／``runtime``／``package``；
- 其他 stage：``python_cli_delegate`` 維持必填（T-10 另驗）；
- 有 ``retirement`` 時 ``stage`` 必須是 ``"3"``。

本檔只驗 schema 契約本身，不執行任何 CLI／daemon。
"""

from __future__ import annotations

import copy
import json
from pathlib import Path
from typing import Any

import jsonschema
import pytest

import stage3_fakes as fakes

pytestmark = [pytest.mark.core_portable, pytest.mark.memory_only]

REPO_ROOT = Path(__file__).resolve().parents[1]
SCHEMA_PATH = REPO_ROOT / "contracts" / "release_manifest.schema.json"


def _schema() -> dict[str, Any]:
    return json.loads(SCHEMA_PATH.read_text(encoding="utf-8"))


def _validator() -> jsonschema.Draft202012Validator:
    schema = _schema()
    jsonschema.Draft202012Validator.check_schema(schema)
    return jsonschema.Draft202012Validator(schema)


def _errors(doc: dict[str, Any]) -> list[str]:
    return sorted(error.message for error in _validator().iter_errors(doc))


def _manifest(tmp_path: Path, name: str, **kwargs: Any) -> dict[str, Any]:
    bundle = fakes.make_bundle(tmp_path / name, **kwargs)
    return json.loads((bundle / "release-manifest.json").read_text(encoding="utf-8"))


def test_schema_stage3_requires_marker(tmp_path):
    # 正向：Stage 3 退役形狀（帶標記、只有 Rust launcher、沒有 delegate）必須通過 schema。
    retired = _manifest(tmp_path, "retired", stage="3", retirement_marker=True)
    assert retired["retirement"] == {"python_daemon": "removed"}
    assert "python_cli_delegate" not in retired["components"]
    assert _errors(retired) == [], "Stage 3 退役 manifest 必須通過 release manifest schema"

    # Stage 3 卻沒有退役標記 → 拒收（plan：retirement_marker=False → ValidationError）。
    unmarked = _manifest(tmp_path, "unmarked", stage="3", retirement_marker=False)
    assert "retirement" not in unmarked
    assert _errors(unmarked) != [], "Stage 3 缺退役標記時 schema 必須拒收"
    # 只拿掉標記、其餘維持退役形狀，同樣拒收：不能靠「沒有 delegate」推定已退役。
    stripped = copy.deepcopy(retired)
    del stripped["retirement"]
    assert _errors(stripped) != [], "Stage 3 退役形狀缺標記時 schema 必須拒收"

    # 帶標記但 stage 不是 "3" → 拒收（plan：stage="2.4", retirement_marker=True → ValidationError）。
    wrong_stage = _manifest(tmp_path, "wrong-stage", stage="2.4", retirement_marker=True)
    assert wrong_stage["retirement"] == {"python_daemon": "removed"}
    assert _errors(wrong_stage) != [], "非 Stage 3 manifest 帶退役標記時 schema 必須拒收"
    # 未退役的 2.4 形狀（含 delegate、runtime）只要加上標記，同樣拒收。
    unretired = _manifest(tmp_path, "unretired", stage="2.4", retirement_marker=False)
    assert _errors(unretired) == [], "未退役 2.4 manifest 為合法對照"
    marked = copy.deepcopy(unretired)
    marked["retirement"] = {"python_daemon": "removed"}
    assert _errors(marked) != [], "有退役標記時 stage 必須是 \"3\""


def test_schema_marker_forbids_python_delegate(tmp_path):
    retired = _manifest(tmp_path, "retired", stage="3", retirement_marker=True)
    assert _errors(retired) == [], "正向對照：退役 manifest 必須合法"
    unretired = _manifest(tmp_path, "unretired", stage="2.4", retirement_marker=False)

    # 帶標記的 manifest 加 python_cli_delegate → 拒收（plan）。
    with_delegate = copy.deepcopy(retired)
    with_delegate["components"]["python_cli_delegate"] = copy.deepcopy(
        unretired["components"]["python_cli_delegate"]
    )
    assert _errors(with_delegate) != [], "退役 manifest 不得帶 python_cli_delegate"

    # Stage 3 的 daemon implementation 必須是 rust（T16A-4）。
    python_daemon = copy.deepcopy(retired)
    python_daemon["components"]["daemon"]["implementation"] = "python"
    assert _errors(python_daemon) != [], "退役 manifest 的 daemon implementation 必須是 rust"

    # Stage 3 的 daemon 不得有 entry／runtime／package（T16A-4）。
    for key in ("entry", "runtime", "package"):
        injected = copy.deepcopy(retired)
        injected["components"]["daemon"][key] = copy.deepcopy(unretired["components"]["daemon"][key])
        assert _errors(injected) != [], f"退役 manifest 的 daemon 不得有 {key}"


def test_manifest_has_no_approval_fields(tmp_path):
    # 結構：retirement 只允許 python_daemon 一鍵，值固定為 "removed"，不得夾帶核准欄位。
    schema = _schema()
    retirement = schema["properties"].get("retirement")
    assert isinstance(retirement, dict), "schema 必須定義頂層 retirement"
    assert retirement.get("type") == "object"
    assert retirement.get("additionalProperties") is False
    assert set(retirement.get("properties", {})) == {"python_daemon"}
    assert retirement["properties"]["python_daemon"].get("const") == "removed"

    # 語意：多一鍵、少一鍵或值不是 "removed" 都拒收。
    retired = _manifest(tmp_path, "retired", stage="3", retirement_marker=True)
    assert _errors(retired) == [], "正向對照：退役 manifest 必須合法"
    for bad in (
        {},
        {"python_daemon": "removed", "approved_by": "owner"},
        {"python_daemon": "removed", "approved": True},
        {"python_daemon": "kept"},
    ):
        doc = copy.deepcopy(retired)
        doc["retirement"] = bad
        assert _errors(doc) != [], f"retirement={bad!r} 必須被 schema 拒收"
