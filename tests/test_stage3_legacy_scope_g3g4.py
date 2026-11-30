"""G3／G4：遺留義務範圍的 item_id 規則與核定紀錄內層結構（紅燈測試）。

G3：``legacy_obligations_scope`` 升為 schema_version 2；只有 ``stage == "legacy"`` 的
非目錄義務允許 ``item_id`` 為 null，合成 ID 一律拒收；Stage 0～2 的義務必須對應
目錄中同 stage 的必要項目。

G4：``review.record`` 指向的核定紀錄須符合 ``legacy_review_record`` schema，欄位集合
精確相符，``approved_at`` 帶時區，且 ``reviewer_id``／``approved_at``／``decision_ref``
與外層 review 逐一相等；只有 ``decision == "accepted"`` 才算核定。
"""

from __future__ import annotations

import copy
import hashlib
import json
from pathlib import Path
from typing import Any, Callable

import jsonschema
import pytest

import fakes_evidence
from tools.stage3 import evidence_index

pytestmark = [pytest.mark.core_portable, pytest.mark.memory_only]

ROOT = Path(__file__).resolve().parents[1]
ACC = ROOT / "tests" / "acceptance"
SCOPE_SCHEMA = "legacy_obligations_scope.schema.json"
RECORD_SCHEMA = "legacy_review_record.schema.json"
RECORD_FIELDS = {
    "schema_version", "scope_sha256", "source_hashes", "reviewer_id",
    "approved_at", "decision", "decision_ref",
}


@pytest.fixture(autouse=True)
def _use_seed_revision_reader(monkeypatch):
    """本檔屬 memory_only，僅在測試期間注入固定 revision bytes 替身。"""
    monkeypatch.setattr(evidence_index, "DEFAULT_SOURCE_READER", fakes_evidence.read_seed_revision)


# ---------------------------------------------------------------- 共用工具


def _load(path: Path) -> Any:
    return json.loads(path.read_text(encoding="utf-8"))


def _is_json_integer(_checker: Any, value: Any) -> bool:
    """本專案要求版本欄位使用整數 token，不接受布林或 1.0 這類浮點 token。"""
    return type(value) is int


_STRICT_INTEGER_CHECKER = jsonschema.Draft202012Validator.TYPE_CHECKER.redefine("integer", _is_json_integer)
_StrictDraft202012Validator = jsonschema.validators.extend(
    jsonschema.Draft202012Validator,
    type_checker=_STRICT_INTEGER_CHECKER,
)


def _validator(name: str) -> jsonschema.Draft202012Validator:
    return _StrictDraft202012Validator(_load(ACC / name))


def _assert_schema_rejects_mutation(name: str, baseline: dict, mutation: Callable[[dict], None]) -> None:
    """先證明基準通過同一 schema，再確認單一變異被拒收。"""
    validator = _validator(name)
    assert not list(validator.iter_errors(baseline)), f"{name} 的反例基準文件必須有效"
    mutated = copy.deepcopy(baseline)
    mutation(mutated)
    assert list(validator.iter_errors(mutated))


def _json_sha256(value: Any) -> str:
    text = json.dumps(value, ensure_ascii=False, sort_keys=True, separators=(",", ":"))
    return hashlib.sha256(text.encode("utf-8")).hexdigest()


def _file_sha256(path: Path) -> str:
    return hashlib.sha256(path.read_bytes()).hexdigest()


def _write_json(path: Path, value: object) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_bytes(
        (json.dumps(value, ensure_ascii=False, sort_keys=True, separators=(",", ":")) + "\n").encode("utf-8")
    )


def _evidence_root(root: Path) -> Path:
    return Path(root) / "docs" / "rust-refactor" / "evidence"


ScopeMutation = Callable[[dict], None]
ReviewMutation = Callable[[dict, dict], None]


def _install_scope(
    root: Path,
    *,
    scope_mutation: ScopeMutation | None = None,
    review_mutation: ReviewMutation | None = None,
) -> tuple[Path, Path]:
    """建立索引，並把清冊改寫成 G3／G4 格式後重算所有 hash。

    不依賴 fixture 目前的版本：無論 fixture 仍是 v1 或已升級，這裡都會正規化成
    schema_version 2、legacy 列 item_id 為 null、核定紀錄為精確七欄位。
    ``review_mutation(record, outer_review)`` 可同時改寫內層紀錄與外層 review。
    """
    idx = fakes_evidence.evidence_index(root, stage="3", contract="c" * 40)
    evidence_root = _evidence_root(root)
    index = json.loads(idx.read_bytes())
    pointer = index["legacy_obligations"]["scope"]
    scope_path = evidence_root / pointer["path"]
    scope = json.loads(scope_path.read_bytes())

    scope["schema_version"] = 2
    for row in scope["obligations"]:
        if row["stage"] == "legacy":
            row["item_id"] = None
    if scope_mutation is not None:
        scope_mutation(scope)

    scope_body = {key: value for key, value in scope.items() if key != "review"}
    source_hashes = sorted(
        (
            {"source_id": source["source_id"], "sha256": _file_sha256(evidence_root / source["snapshot"]["path"])}
            for source in scope["sources"]
        ),
        key=lambda row: row["source_id"],
    )
    outer = scope["review"]
    record = {
        "schema_version": 1,
        "scope_sha256": _json_sha256(scope_body),
        "source_hashes": source_hashes,
        "reviewer_id": outer["reviewer_id"],
        "approved_at": outer["approved_at"],
        "decision": "accepted",
        "decision_ref": outer["decision_ref"],
    }
    if review_mutation is not None:
        review_mutation(record, outer)
    record_path = evidence_root / outer["record"]["path"]
    _write_json(record_path, record)
    outer["record"]["sha256"] = _file_sha256(record_path)
    _write_json(scope_path, scope)
    pointer["sha256"] = _file_sha256(scope_path)
    _write_json(idx, index)
    return idx, evidence_root


def _validate(idx: Path, evidence_root: Path) -> list[str]:
    return evidence_index.validate_legacy_scope(
        evidence_index.load_index(idx),
        catalog=evidence_index.load_exit_catalog(),
        evidence_root=evidence_root,
    )


def _baseline_must_be_clean(tmp_path: Path) -> None:
    """每個反例先確認正規化後的基準清冊完全通過，避免反例因別的錯誤而「通過」。"""
    idx, evidence_root = _install_scope(tmp_path / "baseline")
    assert _validate(idx, evidence_root) == []


def _legacy_rows(scope: dict) -> list[dict]:
    rows = [row for row in scope["obligations"] if row["stage"] == "legacy"]
    assert rows, "fixture 必須含 legacy 非目錄義務"
    return rows


def _catalog_row(scope: dict, item_id: str = "S0-L1-BC", platform: str = "linux") -> dict:
    return next(
        row for row in scope["obligations"]
        if row["stage"] != "legacy" and row["item_id"] == item_id and row["platform"] == platform
    )


def _mentions(errors: list[str], *tokens: str) -> bool:
    return any(all(token in error for token in tokens) for error in errors)


# ---------------------------------------------------------------- G3 schema


def _scope_doc() -> dict:
    h = "a" * 64
    return {
        "schema_version": 2,
        "exit_catalog_sha256": h,
        "sources": [{
            "source_id": "serialwrap-rust-spec-final",
            "version": "1.0",
            "snapshot": {"path": "legacy/spec-snapshot.json", "sha256": h},
        }],
        "obligations": [
            {
                "key": "0:S0-L1-BC:linux",
                "stage": "0",
                "platform": "linux",
                "item_id": "S0-L1-BC",
                "source_refs": ["serialwrap-rust-spec-final"],
                "required_scope": {"case_ids": ["bc-01"]},
                "required_scope_sha256": h,
                "safety_invariant": False,
                "allowed_evidence": {"kinds": ["junit"], "case_ids": ["bc-01"]},
            },
            {
                "key": "legacy:source-obligation",
                "stage": "legacy",
                "platform": "windows",
                "item_id": None,
                "source_refs": ["serialwrap-rust-spec-final"],
                "required_scope": {"case_ids": ["legacy-01"]},
                "required_scope_sha256": h,
                "safety_invariant": False,
                "allowed_evidence": {"kinds": ["manual-procedure"], "case_ids": ["legacy-01"]},
            },
        ],
        "review": {
            "reviewer_id": "reviewer-id",
            "approved_at": "2026-11-02T00:00:00+00:00",
            "decision_ref": "OD-113",
            "record": {"path": "legacy/scope-review.json", "sha256": h},
        },
    }


def test_g3_scope_schema_v2_accepts_null_item_id_only_for_legacy_rows():
    assert not list(_validator(SCOPE_SCHEMA).iter_errors(_scope_doc()))


def test_g3_scope_schema_rejects_schema_version_1():
    _assert_schema_rejects_mutation(SCOPE_SCHEMA, _scope_doc(), lambda doc: doc.update(schema_version=1))


@pytest.mark.parametrize("schema_version", [True, 2.0], ids=["true", "float-two"])
def test_g3_scope_schema_rejects_boolean_or_float_schema_version(schema_version):
    _assert_schema_rejects_mutation(
        SCOPE_SCHEMA,
        _scope_doc(),
        lambda doc: doc.update(schema_version=schema_version),
    )


@pytest.mark.parametrize("stage", ["0", "1A", "2.4", "3"])
def test_g3_scope_schema_rejects_null_item_id_outside_legacy(stage):
    def mutate(doc: dict) -> None:
        doc["obligations"][0]["stage"] = stage
        doc["obligations"][0]["item_id"] = None

    _assert_schema_rejects_mutation(SCOPE_SCHEMA, _scope_doc(), mutate)


@pytest.mark.parametrize("item_id", ["LEGACY-FIXTURE-SOURCE-OBLIGATION", "S0-L1-BC", ""])
def test_g3_scope_schema_rejects_any_string_item_id_on_legacy_rows(item_id):
    _assert_schema_rejects_mutation(
        SCOPE_SCHEMA,
        _scope_doc(),
        lambda doc: doc["obligations"][1].update(item_id=item_id),
    )


@pytest.mark.parametrize("item_id", ["", 7])
def test_g3_scope_schema_rejects_empty_or_non_string_catalog_item_id(item_id):
    _assert_schema_rejects_mutation(
        SCOPE_SCHEMA,
        _scope_doc(),
        lambda doc: doc["obligations"][0].update(item_id=item_id),
    )


def test_g3_scope_schema_rejects_naive_review_timestamp():
    _assert_schema_rejects_mutation(
        SCOPE_SCHEMA,
        _scope_doc(),
        lambda doc: doc["review"].update(approved_at="2026-11-02T00:00:00"),
    )


# ---------------------------------------------------------------- G3 validate_legacy_scope


def test_g3_validate_accepts_v2_scope_with_null_legacy_item_ids(tmp_path):
    idx, evidence_root = _install_scope(tmp_path)
    assert _validate(idx, evidence_root) == []


def test_g3_validate_rejects_schema_version_1(tmp_path):
    _baseline_must_be_clean(tmp_path)

    def mutate(scope: dict) -> None:
        scope["schema_version"] = 1

    idx, evidence_root = _install_scope(tmp_path / "case", scope_mutation=mutate)
    errors = _validate(idx, evidence_root)
    assert _mentions(errors, "schema_version")


@pytest.mark.parametrize("schema_version", [True, 2.0], ids=["true", "float-two"])
def test_g3_validate_rejects_boolean_or_float_schema_version(tmp_path, schema_version):
    _baseline_must_be_clean(tmp_path)

    def mutate(scope: dict) -> None:
        scope["schema_version"] = schema_version

    idx, evidence_root = _install_scope(tmp_path / "case", scope_mutation=mutate)
    errors = _validate(idx, evidence_root)
    assert _mentions(errors, "schema_version")


@pytest.mark.parametrize(
    "item_id",
    [
        "LEGACY-FIXTURE-SOURCE-OBLIGATION", "S0-L1-BC", "", 7,
        [], ["S0-L1-BC"], {}, {"id": "S0-L1-BC"}, True, 1.5,
    ],
    ids=[
        "synthetic", "catalog-id", "empty", "non-string", "empty-array", "array-with-id",
        "empty-object", "object-with-id", "true", "float",
    ],
)
def test_g3_validate_rejects_non_null_item_id_on_legacy_row(tmp_path, item_id):
    _baseline_must_be_clean(tmp_path)
    captured: dict[str, str] = {}

    def mutate(scope: dict) -> None:
        row = _legacy_rows(scope)[0]
        row["item_id"] = item_id
        captured["key"] = row["key"]

    idx, evidence_root = _install_scope(tmp_path / "case", scope_mutation=mutate)
    errors = _validate(idx, evidence_root)
    assert _mentions(errors, captured["key"], "item_id")


@pytest.mark.parametrize(
    "item_id",
    [None, "", 7, "S0-L1-BC-SYNTHETIC", [], ["S0-L1-BC"], {}, {"id": "S0-L1-BC"}, True, 1.5],
    ids=["null", "empty", "non-string", "synthetic", "empty-array", "array-with-id", "empty-object", "object-with-id", "true", "float"],
)
def test_g3_validate_rejects_bad_item_id_on_catalog_row(tmp_path, item_id):
    _baseline_must_be_clean(tmp_path)
    captured: dict[str, str] = {}

    def mutate(scope: dict) -> None:
        row = _catalog_row(scope)
        row["item_id"] = item_id
        captured["key"] = row["key"]

    idx, evidence_root = _install_scope(tmp_path / "case", scope_mutation=mutate)
    errors = _validate(idx, evidence_root)
    assert _mentions(errors, captured["key"], "item_id")


@pytest.mark.parametrize(
    "field, element",
    [("source_refs", []), ("required_scope.case_ids", {}), ("allowed_evidence.kinds", [])],
    ids=["source-ref-array", "case-id-object", "evidence-kind-array"],
)
def test_g3_validate_rejects_unhashable_array_members_without_raising(tmp_path, field, element):
    _baseline_must_be_clean(tmp_path)
    captured: dict[str, str] = {}

    def mutate(scope: dict) -> None:
        row = _catalog_row(scope)
        captured["key"] = row["key"]
        if field == "source_refs":
            row["source_refs"].append(element)
        elif field == "required_scope.case_ids":
            row["required_scope"]["case_ids"].append(element)
        else:
            row["allowed_evidence"]["kinds"].append(element)

    idx, evidence_root = _install_scope(tmp_path / "case", scope_mutation=mutate)
    errors = _validate(idx, evidence_root)
    assert errors
    assert any(captured["key"] in error for error in errors)


@pytest.mark.parametrize(
    "stage,item_id",
    [
        ("2.1", "S2-NOT-IN-CATALOG"),
        ("3", "S3-L1-RELEASE-CONTRACT-LINUX"),
        ("1A", "S0-L1-BC"),
    ],
    ids=["unknown-item", "stage3-item", "stage-mismatch"],
)
def test_g3_validate_rejects_extra_non_legacy_row_outside_required_catalog_set(tmp_path, stage, item_id):
    """非 legacy 列只能是目錄中 Stage 0～2 必要項目的逐平台義務；其他一律拒收，不可靜默略過。"""
    _baseline_must_be_clean(tmp_path)
    key = f"{stage}:{item_id}:linux"

    def mutate(scope: dict) -> None:
        template = _catalog_row(scope)
        row = json.loads(json.dumps(template))
        row.update({"key": key, "stage": stage, "item_id": item_id})
        scope["obligations"].append(row)

    idx, evidence_root = _install_scope(tmp_path / "case", scope_mutation=mutate)
    errors = _validate(idx, evidence_root)
    assert _mentions(errors, key)


def test_g3_validate_rejects_unknown_root_stage_value(tmp_path):
    _baseline_must_be_clean(tmp_path)
    captured: dict[str, str] = {}

    def mutate(scope: dict) -> None:
        row = _legacy_rows(scope)[0]
        row["stage"] = "Legacy"
        captured["key"] = row["key"]

    idx, evidence_root = _install_scope(tmp_path / "case", scope_mutation=mutate)
    errors = _validate(idx, evidence_root)
    assert _mentions(errors, captured["key"])


# ---------------------------------------------------------------- G4 schema


def _record_doc() -> dict:
    return {
        "schema_version": 1,
        "scope_sha256": "b" * 64,
        "source_hashes": [
            {"source_id": "a-source", "sha256": "c" * 64},
            {"source_id": "b-source", "sha256": "d" * 64},
        ],
        "reviewer_id": "reviewer-id",
        "approved_at": "2026-11-02T00:00:00+00:00",
        "decision": "accepted",
        "decision_ref": "OD-113",
    }


def test_g4_record_schema_has_schema_and_id():
    doc = _load(ACC / RECORD_SCHEMA)
    assert doc["$schema"] == "https://json-schema.org/draft/2020-12/schema"
    assert doc["$id"] == "https://serialwrap.local/schemas/legacy_review_record"
    assert set(doc["required"]) == RECORD_FIELDS
    assert doc["additionalProperties"] is False


@pytest.mark.parametrize("name", [SCOPE_SCHEMA, RECORD_SCHEMA])
def test_g4_schemas_document_canonical_timestamp_format(name):
    """裁決附帶條件：逐字比對下，產生工具須固定輸出同一種 RFC 3339 格式，並寫在 schema 說明。"""
    description = _load(ACC / name)["$defs"]["Timestamp"]["description"]
    assert "utc_now_iso" in description and "+00:00" in description and "逐字" in description


@pytest.mark.parametrize("decision", ["accepted", "rejected"])
def test_g4_record_schema_accepts_exact_record(decision):
    doc = _record_doc()
    doc["decision"] = decision
    assert not list(_validator(RECORD_SCHEMA).iter_errors(doc))


@pytest.mark.parametrize("field", sorted(RECORD_FIELDS))
def test_g4_record_schema_rejects_missing_field(field):
    _assert_schema_rejects_mutation(RECORD_SCHEMA, _record_doc(), lambda doc: doc.pop(field))


@pytest.mark.parametrize(
    "mutation",
    [
        lambda doc: doc.update(fixture="owner-review-record"),
        lambda doc: doc.update(schema_version=2),
        lambda doc: doc.update(approved_at="2026-11-02T00:00:00"),
        lambda doc: doc.update(approved_at="2026-11-02"),
        lambda doc: doc.update(decision="pass"),
        lambda doc: doc.update(scope_sha256="B" * 64),
        lambda doc: doc.update(source_hashes=[]),
        lambda doc: doc["source_hashes"][0].update(extra="x"),
        lambda doc: doc.update(reviewer_id=""),
        lambda doc: doc.update(decision_ref=""),
    ],
    ids=[
        "extra-field", "schema-version", "naive-timestamp", "date-only", "unknown-decision",
        "upper-sha", "empty-source-hashes", "source-hash-extra-field", "empty-reviewer", "empty-decision-ref",
    ],
)
def test_g4_record_schema_rejects_malformed_record(mutation):
    _assert_schema_rejects_mutation(RECORD_SCHEMA, _record_doc(), mutation)


@pytest.mark.parametrize("schema_version", [True, False, 1.0], ids=["true", "false", "float-one"])
def test_g4_record_schema_rejects_boolean_or_float_schema_version(schema_version):
    _assert_schema_rejects_mutation(
        RECORD_SCHEMA,
        _record_doc(),
        lambda doc: doc.update(schema_version=schema_version),
    )


# ---------------------------------------------------------------- G4 validate_legacy_scope


def test_g4_validate_accepts_exact_accepted_record(tmp_path):
    idx, evidence_root = _install_scope(tmp_path)
    assert _validate(idx, evidence_root) == []


def _swap_first_two(rows: list) -> None:
    assert len(rows) >= 2, "fixture 至少要有兩個來源才能驗排序"
    rows[0], rows[1] = rows[1], rows[0]


@pytest.mark.parametrize(
    "mutation,reason",
    [
        (lambda record, outer: record.update(fixture="owner-review-record"), "fields"),
        (lambda record, outer: record.pop("decision"), "fields"),
        (lambda record, outer: record.pop("reviewer_id"), "fields"),
        (lambda record, outer: record.update(schema_version=2), "schema_version"),
        (lambda record, outer: record.update(reviewer_id="someone-else"), "reviewer_id"),
        (lambda record, outer: record.update(decision_ref="OD-OTHER"), "decision_ref"),
        (lambda record, outer: record.update(approved_at=record["approved_at"].replace("+00:00", "Z")), "approved_at"),
        (lambda record, outer: record.update(approved_at="2026-10-31T00:00:00+08:00"), "approved_at"),
        ((lambda record, outer: (
            record.update(approved_at="2026-10-31T00:00:00"),
            outer.update(approved_at="2026-10-31T00:00:00"),
        )), "approved_at"),
        (lambda record, outer: record.update(decision="rejected"), "rejected"),
        (lambda record, outer: record.update(decision="pass"), "decision"),
        (lambda record, outer: _swap_first_two(record["source_hashes"]), "sorted"),
        (lambda record, outer: record["source_hashes"].append(dict(record["source_hashes"][0])), "unique"),
        (lambda record, outer: record.update(scope_sha256="0" * 64), "scope_sha256"),
    ],
    ids=[
        "extra-field", "missing-decision", "missing-reviewer", "schema-version",
        "reviewer-mismatch", "decision-ref-mismatch", "timestamp-spelling-mismatch",
        "timestamp-instant-mismatch", "naive-both", "rejected", "unknown-decision",
        "unsorted-source-hashes", "duplicate-source-hash", "scope-sha-mismatch",
    ],
)
def test_g4_validate_rejects_record_that_is_not_an_exact_accepted_match(tmp_path, mutation, reason):
    _baseline_must_be_clean(tmp_path)
    idx, evidence_root = _install_scope(tmp_path / "case", review_mutation=mutation)
    errors = _validate(idx, evidence_root)
    assert _mentions(errors, "review")
    assert _mentions(errors, reason)


@pytest.mark.parametrize("schema_version", [True, False, 1.0], ids=["true", "false", "float-one"])
def test_g4_validate_rejects_boolean_or_float_record_schema_version(tmp_path, schema_version):
    _baseline_must_be_clean(tmp_path)
    idx, evidence_root = _install_scope(
        tmp_path / "case",
        review_mutation=lambda record, _outer: record.update(schema_version=schema_version),
    )
    errors = _validate(idx, evidence_root)
    assert _mentions(errors, "review", "schema_version")
