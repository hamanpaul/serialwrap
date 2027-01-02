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

from fakes_yaml import cached_yaml  # noqa: F401 - 匯入即啟用 YAML 解析快取（issue 516）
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


def _validator(name: str) -> jsonschema.Draft202012Validator:
    return jsonschema.Draft202012Validator(_load(ACC / name))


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


def _date_time_format_checker() -> jsonschema.FormatChecker:
    """補上此 venv 未安裝的 optional RFC3339 checker，供測試明確啟用 format assertion。"""
    checker = jsonschema.FormatChecker()

    @checker.checks("date-time", raises=(TypeError, ValueError))
    def _valid_date_time(value: Any) -> bool:
        if not isinstance(value, str):
            return True
        evidence_index.parse_iso(value)
        return True

    return checker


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


@pytest.mark.parametrize("schema_version", [True, False], ids=["true", "false"])
def test_g3_scope_schema_rejects_boolean_schema_version(schema_version):
    _assert_schema_rejects_mutation(
        SCOPE_SCHEMA,
        _scope_doc(),
        lambda doc: doc.update(schema_version=schema_version),
    )


def test_g3_scope_schema_accepts_numerically_equal_float_schema_version():
    doc = _scope_doc()
    doc["schema_version"] = 2.0
    assert not list(_validator(SCOPE_SCHEMA).iter_errors(doc))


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


@pytest.mark.parametrize("schema_version", [True, False], ids=["true", "false"])
def test_g3_validate_rejects_boolean_schema_version(tmp_path, schema_version):
    _baseline_must_be_clean(tmp_path)

    def mutate(scope: dict) -> None:
        scope["schema_version"] = schema_version

    idx, evidence_root = _install_scope(tmp_path / "case", scope_mutation=mutate)
    errors = _validate(idx, evidence_root)
    assert _mentions(errors, "schema_version")


def test_g3_validate_accepts_numerically_equal_float_schema_version(tmp_path):
    _baseline_must_be_clean(tmp_path)
    idx, evidence_root = _install_scope(
        tmp_path / "case",
        scope_mutation=lambda scope: scope.update(schema_version=2.0),
    )
    assert _validate(idx, evidence_root) == []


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
    assert _mentions(errors, key, "item_id", item_id)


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
    assert "date-time format assertion" in description and "jsonio.parse_iso" in description


@pytest.mark.parametrize("name", [SCOPE_SCHEMA, RECORD_SCHEMA])
def test_timestamp_patterns_match_the_handwritten_validator(name):
    timestamp = _load(ACC / name)["$defs"]["Timestamp"]
    assert timestamp["pattern"] == evidence_index._RFC3339_TIMESTAMP_PATTERN
    assert timestamp["format"] == "date-time"


@pytest.mark.parametrize(
    "name,document_factory,mutate",
    [
        (
            SCOPE_SCHEMA,
            _scope_doc,
            lambda doc, value: doc["review"].update(approved_at=value),
        ),
        (
            RECORD_SCHEMA,
            _record_doc,
            lambda doc, value: doc.update(approved_at=value),
        ),
    ],
    ids=["scope-review", "review-record"],
)
@pytest.mark.parametrize("line_ending", ["\n", "\r\n"], ids=["lf", "crlf"])
def test_timestamp_schema_rejects_trailing_line_ending_without_format_assertion(
    name, document_factory, mutate, line_ending,
):
    timestamp = "2026-11-02T00:00:00+00:00" + line_ending
    _assert_schema_rejects_mutation(
        name,
        document_factory(),
        lambda doc: mutate(doc, timestamp),
    )


@pytest.mark.parametrize(
    "name,document_factory,mutate",
    [
        (
            SCOPE_SCHEMA,
            _scope_doc,
            lambda doc: doc["review"].update(approved_at="2026-02-30T00:00:00+00:00"),
        ),
        (
            RECORD_SCHEMA,
            _record_doc,
            lambda doc: doc.update(approved_at="2026-02-30T00:00:00+00:00"),
        ),
    ],
    ids=["scope-review", "review-record"],
)
def test_timestamp_schema_calendar_validity_requires_format_assertion(name, document_factory, mutate):
    """標準 schema 未啟用 format assertion 時只檢查字形；日曆檢查另由 assertion 負責。"""
    schema = _load(ACC / name)
    baseline = document_factory()
    assert not list(jsonschema.Draft202012Validator(schema).iter_errors(baseline))
    mutated = copy.deepcopy(baseline)
    mutate(mutated)
    assert not list(jsonschema.Draft202012Validator(schema).iter_errors(mutated))
    format_validator = jsonschema.Draft202012Validator(
        schema,
        format_checker=_date_time_format_checker(),
    )
    assert list(format_validator.iter_errors(mutated))


@pytest.mark.parametrize(
    "name,document_factory,mutate",
    [
        (
            SCOPE_SCHEMA,
            _scope_doc,
            lambda doc: doc["review"].update(approved_at="2026-99-99T99:99:99+88:88"),
        ),
        (
            RECORD_SCHEMA,
            _record_doc,
            lambda doc: doc.update(approved_at="2026-99-99T99:99:99+88:88"),
        ),
    ],
    ids=["scope-review", "review-record"],
)
def test_timestamp_schema_rejects_out_of_range_components(name, document_factory, mutate):
    _assert_schema_rejects_mutation(name, document_factory(), mutate)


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


@pytest.mark.parametrize("schema_version", [True, False], ids=["true", "false"])
def test_g4_record_schema_rejects_boolean_schema_version(schema_version):
    _assert_schema_rejects_mutation(
        RECORD_SCHEMA,
        _record_doc(),
        lambda doc: doc.update(schema_version=schema_version),
    )


def test_g4_record_schema_accepts_numerically_equal_float_schema_version():
    doc = _record_doc()
    doc["schema_version"] = 1.0
    assert not list(_validator(RECORD_SCHEMA).iter_errors(doc))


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


@pytest.mark.parametrize("schema_version", [True, False], ids=["true", "false"])
def test_g4_validate_rejects_boolean_record_schema_version(tmp_path, schema_version):
    _baseline_must_be_clean(tmp_path)
    idx, evidence_root = _install_scope(
        tmp_path / "case",
        review_mutation=lambda record, _outer: record.update(schema_version=schema_version),
    )
    errors = _validate(idx, evidence_root)
    assert _mentions(errors, "review", "schema_version")


def test_g4_validate_accepts_numerically_equal_float_schema_version(tmp_path):
    _baseline_must_be_clean(tmp_path)
    idx, evidence_root = _install_scope(
        tmp_path / "case",
        review_mutation=lambda record, _outer: record.update(schema_version=1.0),
    )
    assert _validate(idx, evidence_root) == []


@pytest.mark.parametrize("location", ["outer-review", "review-record"])
def test_g4_validate_rejects_out_of_range_timestamp_components(tmp_path, location):
    _baseline_must_be_clean(tmp_path)
    invalid_timestamp = "2026-99-99T99:99:99+88:88"
    if location == "outer-review":
        idx, evidence_root = _install_scope(
            tmp_path / "case",
            scope_mutation=lambda scope: scope["review"].update(approved_at=invalid_timestamp),
        )
    else:
        idx, evidence_root = _install_scope(
            tmp_path / "case",
            review_mutation=lambda record, _outer: record.update(approved_at=invalid_timestamp),
        )
    errors = _validate(idx, evidence_root)
    assert _mentions(errors, "review", "approved_at")


@pytest.mark.parametrize("location", ["outer-review", "review-record"])
def test_g4_validate_rejects_calendar_invalid_timestamp(tmp_path, location):
    _baseline_must_be_clean(tmp_path)
    invalid_timestamp = "2026-02-30T00:00:00+00:00"
    if location == "outer-review":
        idx, evidence_root = _install_scope(
            tmp_path / "case",
            scope_mutation=lambda scope: scope["review"].update(approved_at=invalid_timestamp),
        )
    else:
        idx, evidence_root = _install_scope(
            tmp_path / "case",
            review_mutation=lambda record, _outer: record.update(approved_at=invalid_timestamp),
        )
    errors = _validate(idx, evidence_root)
    assert _mentions(errors, "review", "approved_at")


# ---------------------------------------------------------------- R3-02 時間 pattern 必須嚴格到字串結尾


@pytest.mark.parametrize("location", ["outer-review", "review-record"])
@pytest.mark.parametrize("line_ending", ["\n", "\r\n"], ids=["lf", "crlf"])
def test_g4_validate_rejects_trailing_line_ending_timestamp(tmp_path, location, line_ending):
    _baseline_must_be_clean(tmp_path)
    invalid_timestamp = "2026-11-02T00:00:00+00:00" + line_ending
    if location == "outer-review":
        idx, evidence_root = _install_scope(
            tmp_path / "case",
            scope_mutation=lambda scope: scope["review"].update(approved_at=invalid_timestamp),
        )
    else:
        idx, evidence_root = _install_scope(
            tmp_path / "case",
            review_mutation=lambda record, _outer: record.update(approved_at=invalid_timestamp),
        )
    errors = _validate(idx, evidence_root)
    assert _mentions(errors, "review", "approved_at")


# ---------------------------------------------------------------- R2-02／R3-01 畸形欄位不得中斷或遮蔽拒收原因


_MALFORMED_VALUES = (None, True, 1, 1.5, "x", [], ["x"], {}, {"x": 1})
_OBLIGATION_FIELDS = (
    "key", "stage", "platform", "item_id", "source_refs", "required_scope",
    "required_scope_sha256", "safety_invariant", "allowed_evidence",
    "required_scope.case_ids", "allowed_evidence.kinds", "allowed_evidence.case_ids",
)
_MALFORMED_TARGETS = [
    (group, field)
    for group in ("legacy_obligation", "catalog_obligation")
    for field in _OBLIGATION_FIELDS
] + [
    ("source", field) for field in ("source_id", "version", "snapshot")
] + [
    ("outer_review", field) for field in ("reviewer_id", "approved_at", "decision_ref", "record")
] + [
    ("review_record", field)
    for field in (
        "schema_version", "scope_sha256", "source_hashes", "reviewer_id",
        "approved_at", "decision", "decision_ref",
    )
] + [("source_hashes", "element")]

# obligation 欄位以原列 key 對應；source 欄位以 source 錯誤對應；review 欄位
# 同時要求 review 與欄位／規則字樣，避免讓其他欄位的錯誤替目標欄位背書。
_MALFORMED_OBLIGATION_ERROR_RULES = {
    (group, field): "original_row_key"
    for group in ("legacy_obligation", "catalog_obligation")
    for field in _OBLIGATION_FIELDS
}
_MALFORMED_REVIEW_ERROR_RULES = {
    ("source", "source_id"): (("source",),),
    ("source", "version"): (("source",),),
    ("source", "snapshot"): (("source", "snapshot"),),
    ("outer_review", "reviewer_id"): (("review", "reviewer_id"),),
    ("outer_review", "approved_at"): (("review", "approved_at"),),
    ("outer_review", "decision_ref"): (("review", "decision_ref"),),
    ("outer_review", "record"): (("review", "FrozenFile"),),
    ("review_record", "schema_version"): (("review", "schema_version"),),
    ("review_record", "scope_sha256"): (("review", "scope_sha256"),),
    ("review_record", "source_hashes"): (("review", "source_hashes"),),
    ("review_record", "reviewer_id"): (("review", "reviewer_id"),),
    ("review_record", "approved_at"): (("review", "approved_at"),),
    ("review_record", "decision"): (("review", "decision"), ("review", "rejected")),
    ("review_record", "decision_ref"): (("review", "decision_ref"),),
    ("source_hashes", "element"): (("review", "source_hashes"),),
}

# 只允許下列「目標欄位本身」引起的雜湊／綁定連鎖：required_scope_sha256 與
# scope_sha256 正是該組合測試的目標；source_hashes 變異會同時違反它與快照的比對。
_MALFORMED_ALLOWED_BINDING_ERRORS = {
    ("legacy_obligation", "required_scope_sha256"): ("required_scope_sha256 mismatch",),
    ("catalog_obligation", "required_scope_sha256"): ("required_scope_sha256 mismatch",),
    ("review_record", "scope_sha256"): ("legacy review scope_sha256 mismatch",),
    ("review_record", "source_hashes"): ("legacy review source_hashes do not match the source snapshots",),
    ("source_hashes", "element"): ("legacy review source_hashes do not match the source snapshots",),
    # snapshot 是該組合的目標時，快照自身的 SHA 不匹配屬於預期的綁定錯誤。
    ("source", "snapshot"): ("legacy source ", "snapshot hash mismatch"),
}


@pytest.fixture(scope="module")
def malformed_field_template(tmp_path_factory):
    root = tmp_path_factory.mktemp("malformed-legacy-scope")
    index_path, evidence_root = _install_scope(root)
    # 此 fixture 在建立時即驗證全綠基準，單獨選跑任一矩陣案例也有正向對照。
    assert _validate(index_path, evidence_root) == []
    index = json.loads(index_path.read_bytes())
    pointer = index["legacy_obligations"]["scope"]
    scope_path = evidence_root / pointer["path"]
    scope = json.loads(scope_path.read_bytes())
    record_path = evidence_root / scope["review"]["record"]["path"]
    record = json.loads(record_path.read_bytes())
    return {
        "index_path": index_path,
        "evidence_root": evidence_root,
        "index": index,
        "scope_path": scope_path,
        "scope": scope,
        "record_path": record_path,
        "record": record,
    }


def _mutate_malformed_target(scope: dict, record: dict, group: str, field: str, value: Any) -> dict | None:
    value = copy.deepcopy(value)
    if group in {"legacy_obligation", "catalog_obligation"}:
        row = _legacy_rows(scope)[0] if group == "legacy_obligation" else _catalog_row(scope)
        if "." in field:
            parent, child = field.split(".", 1)
            row[parent][child] = value
        else:
            row[field] = value
        return row
    elif group == "source":
        scope["sources"][0][field] = value
    elif group == "outer_review":
        scope["review"][field] = value
    elif group == "review_record":
        record[field] = value
    elif group == "source_hashes":
        record["source_hashes"][0] = value
    else:
        raise AssertionError(f"unknown malformed-field target: {group}.{field}")
    return None


def _source_hashes_after_mutation(scope: dict, evidence_root: Path) -> list[dict[str, str]]:
    """鏡像來源列可加入 validator source_hashes 的規則，隔離其他 source 變異。"""
    sources = scope.get("sources")
    if not isinstance(sources, list):
        return []
    hashes: list[dict[str, str]] = []
    seen_ids: set[str] = set()
    for source in sources:
        if not isinstance(source, dict) or set(source) != {"source_id", "version", "snapshot"}:
            continue
        source_id = source.get("source_id")
        version = source.get("version")
        snapshot = source.get("snapshot")
        if (
            not isinstance(source_id, str)
            or not source_id
            or source_id in seen_ids
            or not isinstance(version, str)
            or not version
            or not isinstance(snapshot, dict)
            or set(snapshot) != {"path", "sha256"}
        ):
            continue
        snapshot_path = snapshot.get("path")
        snapshot_sha256 = snapshot.get("sha256")
        if (
            not isinstance(snapshot_path, str)
            or not evidence_index._relative_public_path(snapshot_path)
            or not isinstance(snapshot_sha256, str)
            or not evidence_index._SHA256.fullmatch(snapshot_sha256)
        ):
            continue
        snapshot_bytes, snapshot_error = evidence_index._read_evidence_file(evidence_root, snapshot_path)
        if snapshot_error or snapshot_bytes is None:
            continue
        seen_ids.add(source_id)
        hashes.append({"source_id": source_id, "sha256": snapshot_sha256})
    return sorted(hashes, key=lambda row: row["source_id"])


def _refresh_malformed_bindings(
    template: dict,
    scope: dict,
    record: dict,
    group: str,
    field: str,
    target_row: dict | None,
) -> None:
    """重算所有未被本組合刻意變異的雜湊與重複核定欄位。"""
    if (group, field) not in {
        ("review_record", "source_hashes"),
        ("source_hashes", "element"),
    }:
        record["source_hashes"] = _source_hashes_after_mutation(scope, template["evidence_root"])
    if target_row is not None and field in {"required_scope", "required_scope.case_ids"}:
        target_row["required_scope_sha256"] = _json_sha256(target_row.get("required_scope"))
    if group == "outer_review" and field in {"reviewer_id", "approved_at", "decision_ref"}:
        record[field] = copy.deepcopy(scope["review"].get(field))
    # required_scope_sha256 本身是 scope body 的一部分，須先更新它再算核定摘要。
    if (group, field) != ("review_record", "scope_sha256"):
        record["scope_sha256"] = _json_sha256(
            {key: value for key, value in scope.items() if key != "review"}
        )


def _assert_malformed_target_error(
    errors: list[str],
    group: str,
    field: str,
    row_key: str | None,
) -> None:
    if (group, field) in _MALFORMED_OBLIGATION_ERROR_RULES:
        assert row_key is not None
        if field == "key":
            # key 本身被覆寫時，無效列被略過，缺列診斷會以原 key 定位該目標列。
            assert any(row_key in error for error in errors)
        else:
            assert any(row_key in error for error in errors)
        return

    rule_options = _MALFORMED_REVIEW_ERROR_RULES[(group, field)]
    assert any(
        all(token.casefold() in error.casefold() for token in rule)
        for error in errors
        for rule in rule_options
    ), f"{group}.{field} 未命中對應錯誤：{errors!r}"


def _assert_no_unintended_hash_binding_error(errors: list[str], group: str, field: str) -> None:
    allowed = _MALFORMED_ALLOWED_BINDING_ERRORS.get((group, field), ())
    hash_binding_errors = (
        "legacy scope file hash mismatch",
        "legacy scope review attachment hash mismatch",
        "legacy review scope_sha256 mismatch",
        "legacy review source_hashes do not match the source snapshots",
        "required_scope_sha256 mismatch",
        "snapshot hash mismatch",
    )
    for error in errors:
        for fragment in hash_binding_errors:
            if fragment in error:
                assert any(allowed_fragment in error for allowed_fragment in allowed), (
                    f"{group}.{field} 出現非目標雜湊／綁定錯誤：{error}"
                )


def _write_malformed_candidate(template: dict, scope: dict, record: dict) -> None:
    index = copy.deepcopy(template["index"])
    scope_pointer = index["legacy_obligations"]["scope"]
    review = scope.get("review")
    if isinstance(review, dict):
        record_pointer = review.get("record")
        if isinstance(record_pointer, dict) and set(record_pointer) == {"path", "sha256"}:
            _write_json(template["record_path"], record)
            record_pointer["sha256"] = _file_sha256(template["record_path"])
        else:
            _write_json(template["record_path"], record)
    else:
        _write_json(template["record_path"], record)
    _write_json(template["scope_path"], scope)
    scope_pointer["sha256"] = _file_sha256(template["scope_path"])
    _write_json(template["index_path"], index)


def _is_intentionally_skipped_malformed_pair(group: str, field: str, value: Any) -> bool:
    """略過欄位定義本身接受的值；註記列在此函式的分支中。"""
    if field == "safety_invariant" and value is True:
        return True  # safety_invariant 的 true 是合法布林。
    if group == "legacy_obligation" and field == "item_id" and value is None:
        return True  # G3 明定 legacy 列的 item_id 必須是 null。
    if group == "source" and field == "version" and value == "x":
        return True  # version 只要求非空字串。
    if group == "outer_review" and field in {"reviewer_id", "decision_ref"} and value == "x":
        return True  # 這兩欄只要求非空字串。
    if group == "review_record" and field in {"reviewer_id", "decision_ref"} and value == "x":
        return True  # 這兩欄只要求非空字串。
    if group == "review_record" and field == "schema_version" and not isinstance(value, bool) and value in (1, 1.0):
        return True  # Draft 2020-12 數值語意接受 1 與 1.0。
    return False


def test_malformed_field_types_fixture_baseline_is_clean(malformed_field_template):
    assert _validate(
        malformed_field_template["index_path"],
        malformed_field_template["evidence_root"],
    ) == []


@pytest.mark.parametrize(
    "group,field",
    _MALFORMED_TARGETS,
    ids=[f"{group}.{field}" for group, field in _MALFORMED_TARGETS],
)
def test_malformed_field_types_never_raise(malformed_field_template, group, field):
    template = malformed_field_template
    for value in _MALFORMED_VALUES:
        if _is_intentionally_skipped_malformed_pair(group, field, value):
            continue
        scope = copy.deepcopy(template["scope"])
        record = copy.deepcopy(template["record"])
        if group == "legacy_obligation":
            row_key = _legacy_rows(scope)[0]["key"]
        elif group == "catalog_obligation":
            row_key = _catalog_row(scope)["key"]
        else:
            row_key = None
        target_row = _mutate_malformed_target(scope, record, group, field, value)
        _refresh_malformed_bindings(template, scope, record, group, field, target_row)
        _write_malformed_candidate(template, scope, record)
        try:
            errors = _validate(template["index_path"], template["evidence_root"])
        except Exception as exc:
            pytest.fail(f"{group}.{field}={value!r} made validate_legacy_scope raise {type(exc).__name__}: {exc}")
        assert errors, f"{group}.{field}={value!r} must return a non-empty error list"
        _assert_malformed_target_error(errors, group, field, row_key)
        _assert_no_unintended_hash_binding_error(errors, group, field)
