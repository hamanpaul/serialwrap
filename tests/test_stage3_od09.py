"""OD-09 凍結結果的 Stage 3 唯讀消費契約測試。"""

from __future__ import annotations

import ast
import copy
import hashlib
import json
import os
from datetime import datetime
from pathlib import Path

import pytest


ROOT = Path(__file__).resolve().parents[1]
pytestmark = [pytest.mark.core_portable, pytest.mark.memory_only]

_EXPECTED_CANDIDATE_LONGRUN_ITEMS = {
    "S1B-L3-MIXED-48H-WINDOWS": "windows",
    "S24-L3-LRMIXED-48H-LINUX": "linux",
    "S24-L3-LRMIXED-48H-WINDOWS": "windows",
}
_LEGACY_CANDIDATE_HISTORY_SHA256 = "f178b18eb6be3deb69e473fa4aa9887451ad6eefbd3d9835eaf7da22011e5fc5"
_LEGACY_EARLIEST_START = "2026-11-21T10:46:00+00:00"
_FROZEN_TEMPLATE_ROOT = None
_FROZEN_TEMPLATE_ENV = None
_FROZEN_TEMPLATE_REPORT_DOC = None


def _consumer():
    from tools.stage3 import od09_consume

    return od09_consume


def _empty_index() -> dict:
    return {"entries": []}


def _index_with_entry(item_id: str, *, platform: str, started_at: str) -> dict:
    return {
        "entries": [
            {
                "entry_id": "e" * 20,
                "item_id": item_id,
                "platform": platform,
                "started_at": started_at,
            }
        ]
    }


def _json_bytes(value: object) -> bytes:
    return json.dumps(value, ensure_ascii=False, sort_keys=True).encode("utf-8")


def _checkpoint_bytes(ledger: Path, raw: bytes) -> bytes:
    return (
        json.dumps(
            {
                "format_version": 1,
                "ledger_path": str(ledger.resolve()),
                "sha256": hashlib.sha256(raw).hexdigest(),
                "records": len([line for line in raw.split(b"\n") if line.strip()]),
            },
            sort_keys=True,
            separators=(",", ":"),
        ).encode("utf-8")
        + b"\n"
    )


def _directory_bytes(directory: Path) -> dict[str, bytes]:
    return {path.name: path.read_bytes() for path in directory.iterdir() if path.is_file()}


def _write_ledger(path: Path, rows: list[dict]) -> Path:
    path.write_bytes(b"".join(_json_bytes(row) + b"\n" for row in rows))
    return path


def _legacy_history_anchor_kwargs() -> dict[str, object]:
    """提供 BO-P9-12 已驗證的 OD-109 歷史錨點。"""
    path = ROOT / "realhw" / "acceptance" / "candidate_longrun_starts.ndjson"
    raw = path.read_bytes()
    assert hashlib.sha256(raw).hexdigest() == _LEGACY_CANDIDATE_HISTORY_SHA256
    records = len([line for line in raw.split(b"\n") if line.strip()])
    return {"history_sha256": _LEGACY_CANDIDATE_HISTORY_SHA256, "history_records": records}


def _ledger_anchor_kwargs(path: Path) -> dict[str, object]:
    """為隔離帳本提供測試呼叫端明確攜帶的前綴錨點。"""
    raw = path.read_bytes()
    records = len([line for line in raw.split(b"\n") if line.strip()])
    return {"history_sha256": hashlib.sha256(raw).hexdigest(), "history_records": records}


def _candidate_row(*, run_id: str, started_at: str, item_id: str = "S1B-L3-MIXED-48H-WINDOWS") -> dict:
    return {
        "acceptance_revision": "2026-11-21.1",
        "acceptance_sha256": "e647d9080b8d19c66e78d9aff3e9d4379a2db6aaa3a2f278704d28389be5efe7",
        "item_id": item_id,
        "platform": "windows" if item_id.endswith("WINDOWS") else "linux",
        "run_id": run_id,
        "started_at": started_at,
    }


def _prepare_frozen_p2_fixture(env):
    """只透過 P2 freeze 建立凍結模板，正式 repo 檔案不作寫入。"""
    import fakes_od09
    import yaml
    from realhw.acceptance import od09_freeze

    proposal = od09_freeze.propose(
        env.linux_stats,
        env.windows_stats,
        baseline_gates=env.baseline_gates,
        generated_at=fakes_od09.ts(20, 8),
    )
    report_doc = od09_freeze.freeze(
        env.acceptance,
        proposal,
        decision_id="OD-09-F1",
        approved_by="owner",
        overrides={},
        stage0_index=env.stage0_index,
        evidence_root=env.evidence_root,
        ledger_path=env.ledger,
        addenda_path=env.addenda,
        now=fakes_od09.ts(20, 9),
    )
    report = env.repo / "evidence" / "stage0" / "od09" / "od09-freeze.json"
    report.parent.mkdir(parents=True, exist_ok=True)
    report.write_bytes(_json_bytes(report_doc))
    index_doc = yaml.safe_load(env.stage0_index.read_bytes().decode("utf-8"))
    freeze_entry = next(item for item in index_doc["items"] if item["id"] == "S0-OD09-DEFERRED-FROZEN")
    freeze_entry["artifact_path"] = "evidence/stage0/od09/od09-freeze.json"
    freeze_entry["sha256"] = hashlib.sha256(report.read_bytes()).hexdigest()
    env.stage0_index.write_bytes(yaml.safe_dump(index_doc, sort_keys=False, allow_unicode=True).encode("utf-8"))
    return report, report_doc


@pytest.fixture(scope="module", autouse=True)
def _prepare_frozen_p2_template(tmp_path_factory):
    """以共用凍結模板作來源；每支測試都複製成獨立 repo。"""
    global _FROZEN_TEMPLATE_ROOT, _FROZEN_TEMPLATE_ENV, _FROZEN_TEMPLATE_REPORT_DOC

    import fakes_od09

    base_root, base_env = fakes_od09.od09_env_template(tmp_path_factory)
    _FROZEN_TEMPLATE_ROOT = tmp_path_factory.mktemp("od09-frozen-template")
    _FROZEN_TEMPLATE_ENV = fakes_od09.clone_od09_env(base_root, base_env, _FROZEN_TEMPLATE_ROOT)
    _, _FROZEN_TEMPLATE_REPORT_DOC = _prepare_frozen_p2_fixture(_FROZEN_TEMPLATE_ENV)


def _freeze_p2_fixture(tmp_path: Path, monkeypatch: pytest.MonkeyPatch):
    """複製凍結後的唯讀模板，回傳此測試專屬的 Stage 0 repo。"""
    import fakes_od09
    from realhw.acceptance import od09_freeze

    env = fakes_od09.clone_od09_env(_FROZEN_TEMPLATE_ROOT, _FROZEN_TEMPLATE_ENV, tmp_path)
    report = env.repo / "evidence" / "stage0" / "od09" / "od09-freeze.json"
    consumer = _consumer()
    monkeypatch.setattr(consumer, "STAGE0_INDEX_PATH", env.stage0_index)
    monkeypatch.setattr(consumer, "STAGE0_EVIDENCE_ROOT", env.repo)
    return od09_freeze, fakes_od09, env, report, copy.deepcopy(_FROZEN_TEMPLATE_REPORT_DOC)


def _patch_report_trust(monkeypatch: pytest.MonkeyPatch, index_path: Path, evidence_root: Path) -> None:
    consumer = _consumer()
    monkeypatch.setattr(consumer, "STAGE0_INDEX_PATH", index_path)
    monkeypatch.setattr(consumer, "STAGE0_EVIDENCE_ROOT", evidence_root)


def _refresh_fixture_report_sha(env, report: Path) -> None:
    import yaml

    index_doc = yaml.safe_load(env.stage0_index.read_bytes().decode("utf-8"))
    freeze_entry = next(item for item in index_doc["items"] if item["id"] == "S0-OD09-DEFERRED-FROZEN")
    freeze_entry["sha256"] = hashlib.sha256(report.read_bytes()).hexdigest()
    env.stage0_index.write_bytes(yaml.safe_dump(index_doc, sort_keys=False, allow_unicode=True).encode("utf-8"))


def _copy_trusted_freeze_report(tmp_path: Path):
    import yaml

    original = ROOT / "evidence" / "stage0" / "od09" / "od09-freeze.json"
    report = tmp_path / "evidence" / "stage0" / "od09" / "od09-freeze.json"
    report.parent.mkdir(parents=True, exist_ok=True)
    report.write_bytes(original.read_bytes())
    index_path = tmp_path / "tests" / "acceptance" / "stage0_evidence_index.yaml"
    index_path.parent.mkdir(parents=True, exist_ok=True)
    index_doc = yaml.safe_load((ROOT / "tests" / "acceptance" / "stage0_evidence_index.yaml").read_bytes())
    entry = next(item for item in index_doc["items"] if item["id"] == "S0-OD09-DEFERRED-FROZEN")
    entry["artifact_path"] = "evidence/stage0/od09/od09-freeze.json"
    entry["sha256"] = hashlib.sha256(report.read_bytes()).hexdigest()
    index_path.write_bytes(yaml.safe_dump(index_doc, sort_keys=False, allow_unicode=True).encode("utf-8"))
    return report, index_path, tmp_path


def test_p9_has_no_od09_writer():
    """R4-F2：Stage 3 不另建 OD-09 freeze／propose／registration 寫入端。"""
    stage3_root = ROOT / "tools" / "stage3"
    assert not (stage3_root / "od09_freeze.py").exists()
    for path in stage3_root.rglob("*.py"):
        source = path.read_bytes().decode("utf-8")
        assert not (
            "longrun_acceptance" in source
            and any(token in source for token in ("safe_dump", "atomic_write_text", "write_text"))
        ), path
        assert "def freeze(" not in source
        assert "def propose(" not in source
        assert "def register_candidate_start(" not in source
        tree = ast.parse(source)
        for node in ast.walk(tree):
            if isinstance(node, ast.ImportFrom) and node.module == "realhw.acceptance.od09_freeze":
                assert not {alias.name for alias in node.names} & {
                    "freeze", "propose", "register_candidate_start"
                }, path
            if isinstance(node, ast.Call) and isinstance(node.func, ast.Attribute):
                assert node.func.attr not in {"freeze", "propose", "register_candidate_start"}, path


def test_p2_od09_api_consumed():
    from realhw.acceptance import od09_freeze

    catalog = json.loads((ROOT / "tests" / "acceptance" / "stage_exits.json").read_bytes())
    by_id = {item["item_id"]: item for item in catalog["items"]}
    candidate_items = {
        item_id: item["platform"]
        for item_id, item in by_id.items()
        if item["candidate_longrun"]
    }
    assert dict(od09_freeze.CANDIDATE_LONGRUN_ITEMS) == _EXPECTED_CANDIDATE_LONGRUN_ITEMS
    assert candidate_items == _EXPECTED_CANDIDATE_LONGRUN_ITEMS
    for item_id in (*od09_freeze.BASELINE_ITEMS.values(), od09_freeze.FREEZE_ITEM):
        assert by_id[item_id]["stage"] == "0"
    assert by_id[od09_freeze.FREEZE_ITEM]["evidence_kind"] == "od09-freeze"
    codes = json.loads((ROOT / "tools" / "stage3" / "stage3_reason_codes.json").read_bytes())["codes"]
    assert set(od09_freeze.OD09_CODES) <= set(codes)


def test_od09_freeze_exit_ids_keep_t14_interface():
    """T14 的 S0／S3 凍結出口 ID 與 kind 保持相容，S3 不成為候選長跑。"""
    catalog = json.loads((ROOT / "tests" / "acceptance" / "stage_exits.json").read_bytes())
    by_id = {item["item_id"]: item for item in catalog["items"]}
    for item_id, stage in (("S0-OD09-DEFERRED-FROZEN", "0"), ("S3-OD09-ALL-FROZEN", "3")):
        item = by_id[item_id]
        assert item["stage"] == stage
        assert item["evidence_kind"] == "od09-freeze"
        assert item["candidate_longrun"] is False
        assert item["release_requirement"] == "required"
    assert by_id["S3-OD09-ALL-FROZEN"]["platform"] == "both"


def test_stage3_non_longrun_exit_catalog_has_zero_candidate_registration_scope():
    """T15 範圍：所有 Stage 3 出口均非候選長跑，舊 S3 長跑 ID 不在新登記分母。"""
    catalog = json.loads((ROOT / "tests" / "acceptance" / "stage_exits.json").read_bytes())
    stage3 = [item for item in catalog["items"] if item["stage"] == "3"]
    assert stage3
    assert not [item["item_id"] for item in stage3 if item["candidate_longrun"]]
    assert "S3-L3-AB-48H-LINUX" not in _EXPECTED_CANDIDATE_LONGRUN_ITEMS
    assert "S3-L3-AB-48H-WINDOWS" not in _EXPECTED_CANDIDATE_LONGRUN_ITEMS


def test_derive_pass_after_stage0_freeze(tmp_path, monkeypatch):
    od09_freeze, fakes_od09, env, report, _ = _freeze_p2_fixture(tmp_path, monkeypatch)
    history_path = ROOT / "realhw" / "acceptance" / "candidate_longrun_starts.ndjson"
    history = history_path.read_bytes()
    assert hashlib.sha256(history).hexdigest() == _LEGACY_CANDIDATE_HISTORY_SHA256
    env.ledger.write_bytes(history)
    registration = od09_freeze.register_candidate_start(
        env.acceptance,
        item_id="S1B-L3-MIXED-48H-WINDOWS",
        platform="windows",
        run_id="s1b-after-legacy-history",
        started_at=fakes_od09.ts(21, 11),
        ledger_path=env.ledger,
        **_legacy_history_anchor_kwargs(),
    )
    registration_anchor = {
        "history_sha256": registration["ledger_checkpoint"]["sha256"],
        "history_records": registration["ledger_checkpoint"]["records"],
    }

    consumer = _consumer()
    derived = consumer.derive_freeze_report(
        report,
        acceptance_path=env.acceptance,
        index=_empty_index(),
        ledger_path=env.ledger,
        **registration_anchor,
    )
    assert derived.result == "PASS"
    assert consumer.earliest_candidate_start(
        _empty_index(), ledger_path=env.ledger, **registration_anchor
    ) == _LEGACY_EARLIEST_START
    assert derived.started_at == fakes_od09.ts(20, 9)


def test_derive_fail_when_candidate_entry_predates_freeze(tmp_path, monkeypatch):
    od09_freeze, fakes_od09, env, report, _ = _freeze_p2_fixture(tmp_path, monkeypatch)
    consumer = _consumer()
    index = _index_with_entry(
        "S1B-L3-MIXED-48H-WINDOWS",
        platform="windows",
        started_at=fakes_od09.ts(20, 8),
    )
    derived = consumer.derive_freeze_report(
        report,
        acceptance_path=env.acceptance,
        index=index,
        ledger_path=env.ledger,
        **_ledger_anchor_kwargs(env.ledger),
    )
    assert derived.result == "FAIL"
    assert sorted(derived.detail) == sorted(
        f"{key} frozen after run start" for key in od09_freeze.DEFERRED_KEYS
    )


def test_derive_invalid_when_acceptance_changed_after_report(tmp_path, monkeypatch):
    import yaml

    from tools.stage3.reason_codes import HarnessError

    _, _, env, report, _ = _freeze_p2_fixture(tmp_path, monkeypatch)
    acceptance = yaml.safe_load(env.acceptance.read_bytes().decode("utf-8"))
    acceptance["thresholds"]["resources"]["per_platform"]["windows"]["rss_peak_kb"] += 1
    env.acceptance.write_bytes(yaml.safe_dump(acceptance, sort_keys=False, allow_unicode=True).encode("utf-8"))
    with pytest.raises(HarnessError) as exc_info:
        _consumer().derive_freeze_report(
            report,
            acceptance_path=env.acceptance,
            index=_empty_index(),
            ledger_path=env.ledger,
            **_ledger_anchor_kwargs(env.ledger),
        )
    assert exc_info.value.code == "HARNESS_EVIDENCE_INGEST_INVALID"


def test_derive_pass_without_candidates_uses_no_candidate_sentinel(tmp_path, monkeypatch):
    from realhw.acceptance import od09_freeze

    _, _, env, report, report_doc = _freeze_p2_fixture(tmp_path, monkeypatch)
    observed = []
    monkeypatch.setattr(
        od09_freeze,
        "check_frozen_before",
        lambda acceptance_path, started_at: observed.append((acceptance_path, started_at)) or [],
    )
    derived = _consumer().derive_freeze_report(
        report,
        acceptance_path=env.acceptance,
        index=_empty_index(),
        ledger_path=env.ledger,
        **_ledger_anchor_kwargs(env.ledger),
    )
    assert derived.result == "PASS"
    assert observed == [(env.acceptance, "9999-12-31T00:00:00+00:00")]
    assert derived.started_at == report_doc["frozen_at"]
    assert derived.files == (report,)


def test_derive_and_timeline_use_the_same_candidate_source(tmp_path, monkeypatch):
    from realhw.acceptance import od09_freeze

    _, fakes_od09, env, report, _ = _freeze_p2_fixture(tmp_path, monkeypatch)
    history = (ROOT / "realhw" / "acceptance" / "candidate_longrun_starts.ndjson").read_bytes()
    env.ledger.write_bytes(history)
    registration = od09_freeze.register_candidate_start(
        env.acceptance,
        item_id="S1B-L3-MIXED-48H-WINDOWS",
        platform="windows",
        run_id="same-source-check",
        started_at=fakes_od09.ts(21, 11),
        ledger_path=env.ledger,
        **_legacy_history_anchor_kwargs(),
    )
    registration_anchor = {
        "history_sha256": registration["ledger_checkpoint"]["sha256"],
        "history_records": registration["ledger_checkpoint"]["records"],
    }
    consumer = _consumer()
    index = _empty_index()
    expected_start = consumer.earliest_candidate_start(
        index, ledger_path=env.ledger, **registration_anchor
    )
    observed = []
    original_check = od09_freeze.check_frozen_before

    def check_frozen_before(acceptance_path, started_at):
        observed.append((acceptance_path, started_at))
        return original_check(acceptance_path, started_at)

    monkeypatch.setattr(od09_freeze, "check_frozen_before", check_frozen_before)
    derived = consumer.derive_freeze_report(
        report,
        acceptance_path=env.acceptance,
        index=index,
        ledger_path=env.ledger,
        **registration_anchor,
    )
    assert derived.result == "PASS"
    assert observed == [(env.acceptance, expected_start)]


def test_derive_fail_when_report_claims_frozen_but_values_null(tmp_path, monkeypatch):
    import yaml

    _, _, env, report, report_doc = _freeze_p2_fixture(tmp_path, monkeypatch)
    acceptance = yaml.safe_load(env.acceptance.read_bytes().decode("utf-8"))
    acceptance["thresholds"]["comparison_uncertainty"]["per_platform"]["windows"]["max_reruns"] = None
    acceptance_bytes = yaml.safe_dump(acceptance, sort_keys=False, allow_unicode=True).encode("utf-8")
    env.acceptance.write_bytes(acceptance_bytes)
    report_doc["acceptance_sha256"] = hashlib.sha256(acceptance_bytes).hexdigest()
    report.write_bytes(_json_bytes(report_doc))
    _refresh_fixture_report_sha(env, report)

    derived = _consumer().derive_freeze_report(
        report,
        acceptance_path=env.acceptance,
        index=_empty_index(),
        ledger_path=env.ledger,
        **_ledger_anchor_kwargs(env.ledger),
    )
    assert derived.result == "FAIL"
    assert "comparison_uncertainty.per_platform.windows.max_reruns missing" in derived.detail


def test_earliest_candidate_start_rejects_malformed_ledger(tmp_path):
    from tools.stage3.reason_codes import HarnessError

    ledger = tmp_path / "candidate_longrun_starts.ndjson"
    ledger.write_bytes(b"{bad\n")
    with pytest.raises(HarnessError) as exc_info:
        _consumer().earliest_candidate_start(
            _empty_index(), ledger_path=ledger, **_ledger_anchor_kwargs(ledger)
        )
    assert exc_info.value.code == "HARNESS_EVIDENCE_INGEST_INVALID"


def test_earliest_candidate_start_rejects_missing_ledger_and_index_entries(tmp_path):
    from tools.stage3.reason_codes import HarnessError

    consumer = _consumer()
    with pytest.raises(HarnessError) as missing:
        consumer.earliest_candidate_start(
            _empty_index(), ledger_path=tmp_path / "missing-candidate-ledger.ndjson"
        )
    assert missing.value.code == "HARNESS_EVIDENCE_INGEST_INVALID"

    empty_ledger = tmp_path / "empty.ndjson"
    empty_ledger.write_bytes(b"")
    with pytest.raises(HarnessError) as index_error:
        consumer.earliest_candidate_start({}, ledger_path=empty_ledger)
    assert index_error.value.code == "HARNESS_EVIDENCE_INGEST_INVALID"


@pytest.mark.parametrize("collision", ["ledger", "lock", "temporary"])
def test_consumer_checkpoint_path_collisions_fail_without_file_changes(tmp_path, collision):
    """consumer 的檢查點必須與帳本、sidecar 鎖及暫存檔名稱隔離。"""
    from tools.stage3.reason_codes import HarnessError

    directory = tmp_path / collision
    directory.mkdir()
    ledger = directory / "candidate_longrun_starts.ndjson"
    history = (ROOT / "realhw" / "acceptance" / "candidate_longrun_starts.ndjson").read_bytes()
    ledger.write_bytes(history)
    lock = ledger.with_name(ledger.name + ".lock")
    if collision == "ledger":
        checkpoint = ledger
    elif collision == "lock":
        checkpoint = lock
        checkpoint.write_bytes(_checkpoint_bytes(ledger, history))
    else:
        checkpoint = directory / ".candidate_longrun_starts.od09-checkpoint.json.r4.tmp"
        checkpoint.write_bytes(_checkpoint_bytes(ledger, history))
    before = _directory_bytes(directory)

    with pytest.raises(HarnessError) as exc_info:
        _consumer().earliest_candidate_start(
            _empty_index(), ledger_path=ledger, checkpoint_file=checkpoint
        )

    assert exc_info.value.code == "HARNESS_EVIDENCE_INGEST_INVALID"
    assert ledger.read_bytes() == history
    assert _directory_bytes(directory) == before


def test_consumer_checkpoint_hardlink_to_lock_fails_without_file_changes(tmp_path):
    """檢查點與 sidecar 鎖互為硬連結時，consumer 在讀取前拒收。"""
    directory = tmp_path / "hardlink"
    directory.mkdir()
    ledger = directory / "candidate_longrun_starts.ndjson"
    history = (ROOT / "realhw" / "acceptance" / "candidate_longrun_starts.ndjson").read_bytes()
    ledger.write_bytes(history)
    lock = ledger.with_name(ledger.name + ".lock")
    lock.write_bytes(_checkpoint_bytes(ledger, history))
    checkpoint = directory / "checkpoint-hardlink.od09-checkpoint.json"
    os.link(lock, checkpoint)
    before = _directory_bytes(directory)

    from tools.stage3.reason_codes import HarnessError

    with pytest.raises(HarnessError) as exc_info:
        _consumer().earliest_candidate_start(
            _empty_index(), ledger_path=ledger, checkpoint_file=checkpoint
        )

    assert exc_info.value.code == "HARNESS_EVIDENCE_INGEST_INVALID"
    assert ledger.read_bytes() == history
    assert _directory_bytes(directory) == before


def test_consumer_checkpoint_symlink_to_lock_fails_without_file_changes(tmp_path):
    """指向 sidecar 鎖的檢查點符號連結依能力建立，成功建立後必須拒收。"""
    directory = tmp_path / "symlink"
    directory.mkdir()
    ledger = directory / "candidate_longrun_starts.ndjson"
    history = (ROOT / "realhw" / "acceptance" / "candidate_longrun_starts.ndjson").read_bytes()
    ledger.write_bytes(history)
    lock = ledger.with_name(ledger.name + ".lock")
    lock.write_bytes(_checkpoint_bytes(ledger, history))
    checkpoint = directory / "checkpoint-symlink.od09-checkpoint.json"
    try:
        checkpoint.symlink_to(lock)
    except OSError as exc:
        pytest.skip(f"執行環境不允許建立符號連結：{exc}")
    before = _directory_bytes(directory)

    from tools.stage3.reason_codes import HarnessError

    with pytest.raises(HarnessError) as exc_info:
        _consumer().earliest_candidate_start(
            _empty_index(), ledger_path=ledger, checkpoint_file=checkpoint
        )

    assert exc_info.value.code == "HARNESS_EVIDENCE_INGEST_INVALID"
    assert ledger.read_bytes() == history
    assert _directory_bytes(directory) == before


@pytest.mark.parametrize("bad_suffix", [".lock", ".ndjson", ".LOCK", ".json"])
def test_consumer_rejects_checkpoint_outside_suffix_namespace(tmp_path, bad_suffix):
    """consumer 載入檢查點前也必須驗證其專用檔名後綴。"""
    from tools.stage3.reason_codes import HarnessError

    directory = tmp_path / bad_suffix.removeprefix(".")
    directory.mkdir()
    ledger = directory / "candidate.ndjson"
    history = (ROOT / "realhw" / "acceptance" / "candidate_longrun_starts.ndjson").read_bytes()
    ledger.write_bytes(history)
    if bad_suffix == ".lock":
        checkpoint = ledger.with_name(ledger.name + bad_suffix)
    else:
        checkpoint = directory / f"checkpoint{bad_suffix}"
    checkpoint.write_bytes(_checkpoint_bytes(ledger, history))
    before = _directory_bytes(directory)

    with pytest.raises(HarnessError) as exc_info:
        _consumer().earliest_candidate_start(
            _empty_index(), ledger_path=ledger, checkpoint_file=checkpoint
        )

    assert exc_info.value.code == "HARNESS_EVIDENCE_INGEST_INVALID"
    assert ledger.read_bytes() == history
    assert _directory_bytes(directory) == before


def test_consumer_rejects_non_ndjson_ledger_before_reading_checkpoint(tmp_path):
    """consumer 不接受非 `.ndjson` 帳本路徑，即使檢查點內容有效。"""
    from tools.stage3.reason_codes import HarnessError

    history = (ROOT / "realhw" / "acceptance" / "candidate_longrun_starts.ndjson").read_bytes()
    ledger = tmp_path / "candidate.json"
    ledger.write_bytes(history)
    checkpoint = tmp_path / "candidate.od09-checkpoint.json"
    checkpoint.write_bytes(_checkpoint_bytes(ledger, history))
    before = _directory_bytes(tmp_path)

    with pytest.raises(HarnessError) as exc_info:
        _consumer().earliest_candidate_start(
            _empty_index(), ledger_path=ledger, checkpoint_file=checkpoint
        )

    assert exc_info.value.code == "HARNESS_EVIDENCE_INGEST_INVALID"
    assert ledger.read_bytes() == history
    assert _directory_bytes(tmp_path) == before


def test_consumer_rejects_ndjson_ledger_symlink_to_checkpoint_namespace(tmp_path):
    """帳本符號連結解析後若落入檢查點命名空間，consumer 必須拒收。"""
    from tools.stage3.reason_codes import HarnessError

    history = (ROOT / "realhw" / "acceptance" / "candidate_longrun_starts.ndjson").read_bytes()
    target = tmp_path / "target.od09-checkpoint.json"
    target.write_bytes(_checkpoint_bytes(target, history))
    ledger = tmp_path / "candidate.ndjson"
    try:
        ledger.symlink_to(target)
    except OSError as exc:
        pytest.skip(f"執行環境不允許建立符號連結：{exc}")
    checkpoint = tmp_path / "other.od09-checkpoint.json"
    checkpoint.write_bytes(_checkpoint_bytes(ledger, history))
    before = _directory_bytes(tmp_path)

    with pytest.raises(HarnessError) as exc_info:
        _consumer().earliest_candidate_start(
            _empty_index(), ledger_path=ledger, checkpoint_file=checkpoint
        )

    assert exc_info.value.code == "HARNESS_EVIDENCE_INGEST_INVALID"
    assert "ledger resolve 後的路徑" in exc_info.value.detail
    assert ledger.is_symlink()
    assert target.read_bytes() == _checkpoint_bytes(target, history)
    assert checkpoint.read_bytes() == _checkpoint_bytes(ledger, history)
    assert _directory_bytes(tmp_path) == before


def test_consumer_rejects_checkpoint_alias_with_invalid_input_suffix(tmp_path):
    """檢查點輸入名稱不合法時，即使 resolve 後是合法檔名也要拒收。"""
    from tools.stage3.reason_codes import HarnessError

    history = (ROOT / "realhw" / "acceptance" / "candidate_longrun_starts.ndjson").read_bytes()
    ledger = tmp_path / "candidate.ndjson"
    ledger.write_bytes(history)
    checkpoint_target = tmp_path / "target.od09-checkpoint.json"
    checkpoint_target.write_bytes(_checkpoint_bytes(ledger, history))
    checkpoint_alias = tmp_path / "alias.json"
    try:
        checkpoint_alias.symlink_to(checkpoint_target)
    except OSError as exc:
        pytest.skip(f"執行環境不允許建立符號連結：{exc}")
    before = _directory_bytes(tmp_path)

    with pytest.raises(HarnessError) as exc_info:
        _consumer().earliest_candidate_start(
            _empty_index(), ledger_path=ledger, checkpoint_file=checkpoint_alias
        )

    assert exc_info.value.code == "HARNESS_EVIDENCE_INGEST_INVALID"
    assert ledger.read_bytes() == history
    assert checkpoint_target.read_bytes() == _checkpoint_bytes(ledger, history)
    assert checkpoint_alias.is_symlink()
    assert _directory_bytes(tmp_path) == before


def test_consumer_checkpoint_case_alias_of_lock_matches_filesystem_capability(tmp_path):
    """大小寫別名只在檔案系統不分大小寫時視為 sidecar 鎖碰撞。"""
    directory = tmp_path / "case-alias"
    directory.mkdir()
    probe = directory / "CaseProbe"
    probe.write_bytes(b"probe")
    insensitive = probe.with_name("caseprobe").exists() and os.path.samefile(
        probe, probe.with_name("caseprobe")
    )
    probe.unlink()

    ledger = directory / "candidate_longrun_starts.ndjson"
    history = (ROOT / "realhw" / "acceptance" / "candidate_longrun_starts.ndjson").read_bytes()
    ledger.write_bytes(history)
    lock = ledger.with_name(ledger.name + ".lock")
    checkpoint = (
        lock.with_name(lock.name.swapcase())
        if insensitive
        else directory / "candidate.OD09-CHECKPOINT.JSON"
    )
    checkpoint_bytes = _checkpoint_bytes(ledger, history)
    checkpoint.write_bytes(checkpoint_bytes)
    if not insensitive:
        lock.write_bytes(b"separate case-sensitive lock path")
    before = _directory_bytes(directory)

    if insensitive:
        from tools.stage3.reason_codes import HarnessError

        with pytest.raises(HarnessError) as exc_info:
            _consumer().earliest_candidate_start(
                _empty_index(), ledger_path=ledger, checkpoint_file=checkpoint
            )
        assert exc_info.value.code == "HARNESS_EVIDENCE_INGEST_INVALID"
        assert ledger.read_bytes() == history
        assert _directory_bytes(directory) == before
    else:
        assert not os.path.samefile(checkpoint, lock)
        assert _consumer().earliest_candidate_start(
            _empty_index(), ledger_path=ledger, checkpoint_file=checkpoint
        ) == "2026-11-21T10:46:00+00:00"
        assert ledger.read_bytes() == history
        assert _directory_bytes(directory) == before


def test_consumer_rejects_checkpoint_symlink_even_when_target_is_valid(tmp_path):
    """唯讀 consumer 也拒收指向合法檢查點的符號連結。"""
    history = (ROOT / "realhw" / "acceptance" / "candidate_longrun_starts.ndjson").read_bytes()
    ledger = tmp_path / "candidate.ndjson"
    ledger.write_bytes(history)
    checkpoint = tmp_path / "target.od09-checkpoint.json"
    checkpoint.write_bytes(_checkpoint_bytes(ledger, history))
    alias = tmp_path / "alias.od09-checkpoint.json"
    try:
        alias.symlink_to(checkpoint)
    except OSError as exc:
        pytest.skip(f"執行環境不允許建立符號連結：{exc}")
    before = _directory_bytes(tmp_path)
    checkpoint_inode = checkpoint.stat().st_ino
    ledger_inode = ledger.stat().st_ino

    from tools.stage3.reason_codes import HarnessError

    with pytest.raises(HarnessError) as exc_info:
        _consumer().earliest_candidate_start(
            _empty_index(), ledger_path=ledger, checkpoint_file=alias
        )

    assert exc_info.value.code == "HARNESS_EVIDENCE_INGEST_INVALID"
    assert alias.is_symlink()
    assert checkpoint.stat().st_ino == checkpoint_inode
    assert ledger.stat().st_ino == ledger_inode
    assert _directory_bytes(tmp_path) == before


def test_consumer_rejects_checkpoint_hardlink_alias_without_changes(tmp_path):
    """唯讀 consumer 拒收有硬連結別名的檢查點。"""
    os_link = __import__("os").link
    history = (ROOT / "realhw" / "acceptance" / "candidate_longrun_starts.ndjson").read_bytes()
    ledger = tmp_path / "candidate.ndjson"
    ledger.write_bytes(history)
    checkpoint = tmp_path / "candidate.od09-checkpoint.json"
    checkpoint.write_bytes(_checkpoint_bytes(ledger, history))
    alias = tmp_path / "checkpoint-hardlink.od09-checkpoint.json"
    os_link(checkpoint, alias)
    before = _directory_bytes(tmp_path)
    checkpoint_inode = checkpoint.stat().st_ino

    from tools.stage3.reason_codes import HarnessError

    with pytest.raises(HarnessError) as exc_info:
        _consumer().earliest_candidate_start(
            _empty_index(), ledger_path=ledger, checkpoint_file=checkpoint
        )

    assert exc_info.value.code == "HARNESS_EVIDENCE_INGEST_INVALID"
    assert checkpoint.stat().st_ino == checkpoint_inode
    assert _directory_bytes(tmp_path) == before


def test_consumer_rejects_lock_symlink_to_checkpoint_without_changes(tmp_path):
    """consumer 的唯讀路徑檢查也拒收 sidecar lock 指向檢查點的符號連結。"""
    history = (ROOT / "realhw" / "acceptance" / "candidate_longrun_starts.ndjson").read_bytes()
    ledger = tmp_path / "candidate.ndjson"
    ledger.write_bytes(history)
    checkpoint = tmp_path / "candidate.od09-checkpoint.json"
    checkpoint.write_bytes(_checkpoint_bytes(ledger, history))
    lock = ledger.with_name(ledger.name + ".lock")
    try:
        lock.symlink_to(checkpoint)
    except OSError as exc:
        pytest.skip(f"執行環境不允許建立符號連結：{exc}")
    before = _directory_bytes(tmp_path)
    checkpoint_inode = checkpoint.stat().st_ino
    ledger_inode = ledger.stat().st_ino

    from tools.stage3.reason_codes import HarnessError

    with pytest.raises(HarnessError) as exc_info:
        _consumer().earliest_candidate_start(
            _empty_index(), ledger_path=ledger, checkpoint_file=checkpoint
        )

    assert exc_info.value.code == "HARNESS_EVIDENCE_INGEST_INVALID"
    assert lock.is_symlink()
    assert checkpoint.stat().st_ino == checkpoint_inode
    assert ledger.stat().st_ino == ledger_inode
    assert _directory_bytes(tmp_path) == before


def test_consumer_rejects_ledger_inode_replaced_after_identity_snapshot(tmp_path, monkeypatch):
    """consumer 先取得檔案身分後，ledger 被換成相同 bytes 的新 inode 時拒收。"""
    import os

    from realhw.acceptance import od09_freeze
    from tools.stage3.reason_codes import HarnessError

    history = (ROOT / "realhw" / "acceptance" / "candidate_longrun_starts.ndjson").read_bytes()
    ledger = tmp_path / "candidate.ndjson"
    ledger.write_bytes(history)
    checkpoint = tmp_path / "candidate.od09-checkpoint.json"
    checkpoint.write_bytes(_checkpoint_bytes(ledger, history))
    ledger_inode = ledger.stat().st_ino
    checkpoint_before = checkpoint.read_bytes()
    original_read = od09_freeze.read_candidate_checkpoint

    def replace_ledger_before_checkpoint_read(*args, **kwargs):
        replacement = tmp_path / "replacement.ndjson"
        replacement.write_bytes(history)
        os.replace(replacement, ledger)
        return original_read(*args, **kwargs)

    monkeypatch.setattr(od09_freeze, "read_candidate_checkpoint", replace_ledger_before_checkpoint_read)
    with pytest.raises(HarnessError) as exc_info:
        _consumer().earliest_candidate_start(
            _empty_index(), ledger_path=ledger, checkpoint_file=checkpoint
        )

    assert exc_info.value.code == "HARNESS_EVIDENCE_INGEST_INVALID"
    assert ledger.read_bytes() == history
    assert ledger.stat().st_ino != ledger_inode
    assert checkpoint.read_bytes() == checkpoint_before


def test_earliest_candidate_start_reads_legacy_id_but_does_not_reclassify_it(tmp_path):
    """舊 S3 ID 的歷史列仍計入 earliest start；候選清單的退役規則只限制新登記。"""
    consumer = _consumer()
    ledger = _write_ledger(
        tmp_path / "candidate_longrun_starts.ndjson",
        [
            _candidate_row(
                item_id="S3-L3-AB-48H-LINUX",
                run_id="legacy-s3-linux",
                started_at="2026-11-21T09:00:00+00:00",
            ),
            _candidate_row(
                item_id="S24-L3-LRMIXED-48H-WINDOWS",
                run_id="legacy-s24-windows",
                started_at=_LEGACY_EARLIEST_START,
            ),
        ],
    )
    assert consumer.earliest_candidate_start(
        _empty_index(), ledger_path=ledger, **_ledger_anchor_kwargs(ledger)
    ) == "2026-11-21T09:00:00+00:00"


def test_earliest_candidate_start_rejects_uncheckpointed_appended_tail(tmp_path):
    """舊檢查點不能默認涵蓋其後新增的完整列。"""
    from tools.stage3.reason_codes import HarnessError

    ledger = tmp_path / "candidate_longrun_starts.ndjson"
    history = (ROOT / "realhw" / "acceptance" / "candidate_longrun_starts.ndjson").read_bytes()
    ledger.write_bytes(
        history + _json_bytes(_candidate_row(run_id="uncheckpointed-earlier", started_at="2026-11-20T00:00:00+00:00")) + b"\n"
    )
    with pytest.raises(HarnessError) as exc_info:
        _consumer().earliest_candidate_start(
            _empty_index(), ledger_path=ledger, **_legacy_history_anchor_kwargs()
        )
    assert exc_info.value.code == "HARNESS_EVIDENCE_INGEST_INVALID"


def test_earliest_candidate_start_rejects_truncated_earlier_record_from_timeline(tmp_path, monkeypatch):
    """最早開跑列被整行刪除後，consumer 不得改用剩餘歷史翻轉凍結時序結果。"""
    from tools.stage3.reason_codes import HarnessError

    _, fakes_od09, env, report, _ = _freeze_p2_fixture(tmp_path, monkeypatch)
    history = (ROOT / "realhw" / "acceptance" / "candidate_longrun_starts.ndjson").read_bytes()
    earlier = _candidate_row(run_id="earlier-than-freeze", started_at=fakes_od09.ts(20, 8))
    env.ledger.write_bytes(history + _json_bytes(earlier) + b"\n")
    complete_checkpoint = _ledger_anchor_kwargs(env.ledger)
    consumer = _consumer()
    before_truncation = consumer.derive_freeze_report(
        report,
        acceptance_path=env.acceptance,
        index=_empty_index(),
        ledger_path=env.ledger,
        **complete_checkpoint,
    )
    assert before_truncation.result == "FAIL"

    env.ledger.write_bytes(history)
    with pytest.raises(HarnessError) as exc_info:
        consumer.derive_freeze_report(
            report,
            acceptance_path=env.acceptance,
            index=_empty_index(),
            ledger_path=env.ledger,
            **complete_checkpoint,
        )
    assert exc_info.value.code == "HARNESS_EVIDENCE_INGEST_INVALID"


def test_earliest_candidate_start_rejects_replaced_appended_record(tmp_path):
    """已確認 checkpoint 中的追加列遭替換時，consumer 必須拒收。"""
    from tools.stage3.reason_codes import HarnessError

    ledger = tmp_path / "candidate_longrun_starts.ndjson"
    history = (ROOT / "realhw" / "acceptance" / "candidate_longrun_starts.ndjson").read_bytes()
    appended = _candidate_row(run_id="confirmed-appended-run", started_at="2026-11-22T00:00:00+00:00")
    ledger.write_bytes(history + _json_bytes(appended) + b"\n")
    confirmed_checkpoint = _ledger_anchor_kwargs(ledger)
    appended["started_at"] = "2026-11-20T00:00:00+00:00"
    ledger.write_bytes(history + _json_bytes(appended) + b"\n")
    with pytest.raises(HarnessError) as exc_info:
        _consumer().earliest_candidate_start(
            _empty_index(), ledger_path=ledger, **confirmed_checkpoint
        )
    assert exc_info.value.code == "HARNESS_EVIDENCE_INGEST_INVALID"


@pytest.mark.parametrize("duplicate_scope", ["historical-and-appended", "two-appended"])
def test_earliest_candidate_start_rejects_duplicate_run_ids_in_ledger(tmp_path, duplicate_scope):
    """consumer 與 P2 共用解析器，歷史及追加區域內的 run_id 均不得重複。"""
    from tools.stage3.reason_codes import HarnessError

    history = (ROOT / "realhw" / "acceptance" / "candidate_longrun_starts.ndjson").read_bytes()
    rows = [json.loads(line) for line in history.decode("utf-8").splitlines() if line]
    if duplicate_scope == "historical-and-appended":
        appended_rows = [rows[0]]
    else:
        first = _candidate_row(run_id="duplicate-appended-run", started_at="2026-11-22T00:00:00+00:00")
        second = _candidate_row(run_id="duplicate-appended-run", started_at="2026-11-22T01:00:00+00:00")
        appended_rows = [first, second]
    ledger = tmp_path / "candidate_longrun_starts.ndjson"
    ledger.write_bytes(history + b"".join(_json_bytes(row) + b"\n" for row in appended_rows))
    checkpoint = _ledger_anchor_kwargs(ledger)
    with pytest.raises(HarnessError) as exc_info:
        _consumer().earliest_candidate_start(
            _empty_index(), ledger_path=ledger, **checkpoint
        )
    assert exc_info.value.code == "HARNESS_EVIDENCE_INGEST_INVALID"


@pytest.mark.parametrize(
    "platform",
    ["linux", "both", "", None],
    ids=["wrong-platform", "both", "empty", "missing"],
)
def test_candidate_index_entry_platform_must_match_candidate_item(tmp_path, platform):
    """PR 343 review：候選 item 的索引 entry，平台必須等於 P2 `CANDIDATE_LONGRUN_ITEMS` 的值，否則拒收。"""
    from tools.stage3.reason_codes import HarnessError

    consumer = _consumer()
    ledger = tmp_path / "candidate_longrun_starts.ndjson"
    ledger.write_bytes(b"")
    index = _index_with_entry(
        "S1B-L3-MIXED-48H-WINDOWS",
        platform="windows",
        started_at="2026-11-19T00:00:00+00:00",
    )
    if platform is None:
        del index["entries"][0]["platform"]
    else:
        index["entries"][0]["platform"] = platform
    with pytest.raises(HarnessError) as exc_info:
        consumer.earliest_candidate_start(index, ledger_path=ledger, **_ledger_anchor_kwargs(ledger))
    assert exc_info.value.code == "HARNESS_EVIDENCE_INGEST_INVALID"
    assert "platform" in str(exc_info.value)

    # 對照組：平台正確時，這筆 entry 照常納入最早開跑時刻。
    good = _index_with_entry(
        "S1B-L3-MIXED-48H-WINDOWS",
        platform="windows",
        started_at="2026-11-19T00:00:00+00:00",
    )
    earliest = consumer.earliest_candidate_start(good, ledger_path=ledger, **_ledger_anchor_kwargs(ledger))
    assert earliest is not None and earliest.startswith("2026-11-19T00:00:00")


def test_non_candidate_s3_index_entry_is_ignored_by_timeline(tmp_path):
    consumer = _consumer()
    ledger = tmp_path / "candidate_longrun_starts.ndjson"
    ledger.write_bytes(b"")
    index = _index_with_entry(
        "S3-L3-AB-48H-LINUX",
        platform="linux",
        started_at="2026-11-19T00:00:00+00:00",
    )
    assert consumer.earliest_candidate_start(index, ledger_path=ledger, **_ledger_anchor_kwargs(ledger)) is None


def test_earliest_candidate_start_returns_earliest_instant_across_sources(tmp_path):
    consumer = _consumer()
    ledger = _write_ledger(
        tmp_path / "candidate_longrun_starts.ndjson",
        [
            _candidate_row(run_id="later", started_at="2026-11-22T01:00:00+00:00"),
            _candidate_row(run_id="earliest", started_at="2026-11-21T08:00:00+08:00"),
        ],
    )
    index = _index_with_entry(
        "S24-L3-LRMIXED-48H-LINUX",
        platform="linux",
        started_at="2026-11-21T01:00:00+00:00",
    )
    assert consumer.earliest_candidate_start(
        index, ledger_path=ledger, **_ledger_anchor_kwargs(ledger)
    ) == "2026-11-21T08:00:00+08:00"


def test_earliest_candidate_start_rejects_naive_timestamp(tmp_path):
    """保留既有測試 nodeid；舊版已錨定的 naive 時間依 P2 語意解讀為 UTC。"""
    ledger = _write_ledger(
        tmp_path / "candidate_longrun_starts.ndjson",
        [_candidate_row(run_id="naive", started_at="2026-11-21T00:00:00")],
    )
    assert _consumer().earliest_candidate_start(
        _empty_index(), ledger_path=ledger, **_ledger_anchor_kwargs(ledger)
    ) == "2026-11-21T00:00:00+00:00"


def test_legacy_naive_ledger_registration_and_consumer_share_utc_interpretation(tmp_path, monkeypatch):
    """既有 naive 歷史可續登記；P2 與 consumer 保留原 bytes 並一致按 UTC 解讀。"""
    od09, fakes_od09, env, _, _ = _freeze_p2_fixture(tmp_path, monkeypatch)
    history_row = _candidate_row(
        run_id="legacy-naive-history",
        started_at="2026-11-21T10:46:00",
    )
    history = _json_bytes(history_row) + b"\n"
    ledger = tmp_path / "candidate_longrun_starts.ndjson"
    ledger.write_bytes(history)
    initial_checkpoint = _ledger_anchor_kwargs(ledger)

    registration = od09.register_candidate_start(
        env.acceptance,
        item_id="S1B-L3-MIXED-48H-WINDOWS",
        platform="windows",
        run_id="new-aware-registration",
        started_at=fakes_od09.ts(21, 11),
        ledger_path=ledger,
        **initial_checkpoint,
    )

    appended_ledger = ledger.read_bytes()
    assert appended_ledger.startswith(history)
    assert hashlib.sha256(appended_ledger[:len(history)]).hexdigest() == initial_checkpoint["history_sha256"]
    assert json.loads(appended_ledger.splitlines()[0]) == history_row
    assert registration["ledger_checkpoint"] == {
        "sha256": hashlib.sha256(appended_ledger).hexdigest(),
        "records": 2,
    }
    assert _consumer().earliest_candidate_start(
        _empty_index(),
        ledger_path=ledger,
        history_sha256=registration["ledger_checkpoint"]["sha256"],
        history_records=registration["ledger_checkpoint"]["records"],
    ) == "2026-11-21T10:46:00+00:00"


@pytest.mark.parametrize("separator", ["\u2028", "\u2029"])
def test_ledger_unicode_line_separator_is_not_a_record_boundary(tmp_path, separator):
    consumer = _consumer()
    ledger = tmp_path / "candidate_longrun_starts.ndjson"
    row = _candidate_row(run_id=f"line{separator}separator", started_at=_LEGACY_EARLIEST_START)
    ledger.write_bytes(_json_bytes(row) + b"\n")
    assert consumer.earliest_candidate_start(
        _empty_index(), ledger_path=ledger, **_ledger_anchor_kwargs(ledger)
    ) == _LEGACY_EARLIEST_START


@pytest.mark.parametrize(
    "report_bytes",
    [
        b"{bad",
        b"[]",
        b"{}",
        b'{"acceptance_sha256": 7, "frozen_at": "2026-11-20T09:00:00+00:00"}',
        b'{"acceptance_sha256": "' + b"a" * 64 + b'"}',
        b'{"acceptance_sha256": "' + b"a" * 64 + b'", "frozen_at": "2026-11-20T09:00:00"}',
    ],
)
def test_derive_rejects_malformed_freeze_report(tmp_path, report_bytes, monkeypatch):
    from tools.stage3.reason_codes import HarnessError

    _, _, env, report, _ = _freeze_p2_fixture(tmp_path, monkeypatch)
    report.write_bytes(report_bytes)
    _refresh_fixture_report_sha(env, report)
    with pytest.raises(HarnessError) as exc_info:
        _consumer().derive_freeze_report(
            report,
            acceptance_path=env.acceptance,
            index=_empty_index(),
            ledger_path=env.ledger,
            **_ledger_anchor_kwargs(env.ledger),
        )
    assert exc_info.value.code == "HARNESS_EVIDENCE_INGEST_INVALID"


@pytest.mark.parametrize(
    "mutation",
    ["revision", "thresholds", "frozen_at"],
)
def test_derive_rejects_report_not_bound_to_live_acceptance(tmp_path, mutation, monkeypatch):
    from tools.stage3.reason_codes import HarnessError

    _, _, env, report, report_doc = _freeze_p2_fixture(tmp_path, monkeypatch)
    if mutation == "revision":
        report_doc["revision"] = "forged-revision"
    elif mutation == "thresholds":
        report_doc["thresholds"] = {"resources": {"status": "frozen"}}
    else:
        report_doc["frozen_at"] = "2026-11-20T09:01:00+00:00"
    report.write_bytes(_json_bytes(report_doc))
    _refresh_fixture_report_sha(env, report)
    with pytest.raises(HarnessError) as exc_info:
        _consumer().derive_freeze_report(
            report,
            acceptance_path=env.acceptance,
            index=_empty_index(),
            ledger_path=env.ledger,
            **_ledger_anchor_kwargs(env.ledger),
        )
    assert exc_info.value.code == "HARNESS_EVIDENCE_INGEST_INVALID"


def test_od09_check_delegates_to_p2(monkeypatch, tmp_path, capsys):
    from realhw.acceptance import od09_freeze

    acceptance = tmp_path / "longrun_acceptance.yaml"
    run_started_at = "2026-11-21T00:00:00+00:00"
    calls = []

    def check_frozen_before(path, started_at):
        calls.append((path, started_at))
        return [] if len(calls) == 1 else ["violation"]

    monkeypatch.setattr(od09_freeze, "check_frozen_before", check_frozen_before)
    consumer = _consumer()
    argv = ["--acceptance", str(acceptance), "--run-started-at", run_started_at]
    assert consumer.check_main(argv) == 0
    assert json.loads(capsys.readouterr().out) == {"result": "PASS", "violations": []}
    assert consumer.check_main(argv) == 1
    assert json.loads(capsys.readouterr().out) == {"result": "FAIL", "violations": ["violation"]}
    assert calls == [(acceptance, run_started_at), (acceptance, run_started_at)]


def test_od09_check_missing_acceptance_fails_closed(capsys, tmp_path):
    rc = _consumer().check_main(
        [
            "--acceptance",
            str(tmp_path / "missing-longrun-acceptance.yaml"),
            "--run-started-at",
            "2026-11-21T00:00:00+00:00",
        ]
    )
    assert rc == 1
    output = json.loads(capsys.readouterr().out)
    assert output["result"] == "FAIL"
    assert output["violations"] and "acceptance unreadable" in output["violations"][0]


def test_od09_check_rejects_malformed_timestamp(tmp_path):
    consumer = _consumer()
    with pytest.raises(ValueError, match="含時區的 ISO 8601"):
        consumer.check_main(
            ["--acceptance", str(tmp_path / "acceptance.yaml"), "--run-started-at", "2026-11-21T00:00:00"]
        )


def test_existing_od109_freeze_report_sha_and_history_are_verified(tmp_path):
    import yaml

    report = ROOT / "evidence" / "stage0" / "od09" / "od09-freeze.json"
    acceptance_path = ROOT / "realhw" / "acceptance" / "longrun_acceptance.yaml"
    ledger_path = ROOT / "realhw" / "acceptance" / "candidate_longrun_starts.ndjson"
    stage0_index = yaml.safe_load(
        (ROOT / "tests" / "acceptance" / "stage0_evidence_index.yaml").read_bytes().decode("utf-8")
    )
    indexed = next(item for item in stage0_index["items"] if item["id"] == "S0-OD09-DEFERRED-FROZEN")
    report_bytes = report.read_bytes()
    report_doc = json.loads(report_bytes)
    acceptance_bytes = acceptance_path.read_bytes()
    ledger_bytes = ledger_path.read_bytes()
    acceptance = yaml.safe_load(acceptance_bytes.decode("utf-8"))
    history = [json.loads(line) for line in ledger_bytes.decode("utf-8").split("\n") if line]
    frozen_at = report_doc["frozen_at"]

    assert hashlib.sha256(report_bytes).hexdigest() == indexed["sha256"]
    assert report_doc["acceptance_sha256"] == hashlib.sha256(acceptance_bytes).hexdigest()
    assert report_doc["revision"] == acceptance["revision"]
    assert all(acceptance["thresholds"][key]["frozen_at"] == frozen_at for key in (
        "resources", "min_effective_load", "comparison_uncertainty"
    ))
    assert hashlib.sha256(ledger_bytes).hexdigest() == _LEGACY_CANDIDATE_HISTORY_SHA256
    assert min(datetime.fromisoformat(row["started_at"]) for row in history).isoformat() == _LEGACY_EARLIEST_START
    assert all(datetime.fromisoformat(row["started_at"]) > datetime.fromisoformat(frozen_at) for row in history)

    derived = _consumer().derive_freeze_report(
        report,
        acceptance_path=acceptance_path,
        index=_empty_index(),
        ledger_path=ledger_path,
        expected_report_sha256=indexed["sha256"],
        **_legacy_history_anchor_kwargs(),
    )
    assert derived.result == "PASS"
    assert derived.files == (report,)
    assert derived.started_at == frozen_at
    assert _consumer().earliest_candidate_start(
        _empty_index(), ledger_path=ledger_path, **_legacy_history_anchor_kwargs()
    ) == _LEGACY_EARLIEST_START


@pytest.mark.parametrize("mutation", ["thresholds", "baseline_evidence", "whitespace"])
def test_derive_rejects_freeze_report_bytes_changed_after_stage0_index(tmp_path, mutation, monkeypatch):
    """Stage 0 登錄的是原報告 bytes；內容或空白遭改動都不得導出 PASS。"""
    from tools.stage3.reason_codes import HarnessError

    report, index_path, evidence_root = _copy_trusted_freeze_report(tmp_path)
    original_doc = json.loads(report.read_bytes())
    acceptance_sha = original_doc["acceptance_sha256"]
    if mutation == "thresholds":
        original_doc["thresholds"]["resources"]["per_platform"]["windows"]["rss_peak_kb"] += 1
        report.write_bytes(_json_bytes(original_doc))
    elif mutation == "baseline_evidence":
        original_doc["baseline_evidence"] = {}
        report.write_bytes(_json_bytes(original_doc))
    else:
        report.write_bytes(report.read_bytes() + b" ")
    assert json.loads(report.read_bytes())["acceptance_sha256"] == acceptance_sha

    _patch_report_trust(monkeypatch, index_path, evidence_root)
    ledger_path = ROOT / "realhw" / "acceptance" / "candidate_longrun_starts.ndjson"
    try:
        derived = _consumer().derive_freeze_report(
            report,
            acceptance_path=ROOT / "realhw" / "acceptance" / "longrun_acceptance.yaml",
            index=_empty_index(),
            ledger_path=ledger_path,
            **_legacy_history_anchor_kwargs(),
        )
    except HarnessError as exc:
        assert exc.code == "HARNESS_EVIDENCE_INGEST_INVALID"
    else:
        assert derived.result != "PASS"


def test_derive_rejects_wrong_expected_freeze_report_sha(tmp_path):
    from tools.stage3.reason_codes import HarnessError

    report = ROOT / "evidence" / "stage0" / "od09" / "od09-freeze.json"
    ledger_path = ROOT / "realhw" / "acceptance" / "candidate_longrun_starts.ndjson"
    with pytest.raises(HarnessError) as exc_info:
        _consumer().derive_freeze_report(
            report,
            acceptance_path=ROOT / "realhw" / "acceptance" / "longrun_acceptance.yaml",
            index=_empty_index(),
            ledger_path=ledger_path,
            expected_report_sha256="0" * 64,
            **_legacy_history_anchor_kwargs(),
        )
    assert exc_info.value.code == "HARNESS_EVIDENCE_INGEST_INVALID"


def test_derive_rejects_stage0_artifact_path_mismatch(tmp_path, monkeypatch):
    import yaml

    from tools.stage3.reason_codes import HarnessError

    report, index_path, evidence_root = _copy_trusted_freeze_report(tmp_path)
    index_doc = yaml.safe_load(index_path.read_bytes())
    entry = next(item for item in index_doc["items"] if item["id"] == "S0-OD09-DEFERRED-FROZEN")
    entry["artifact_path"] = "evidence/stage0/od09/another-report.json"
    index_path.write_bytes(yaml.safe_dump(index_doc, sort_keys=False, allow_unicode=True).encode("utf-8"))
    _patch_report_trust(monkeypatch, index_path, evidence_root)
    ledger_path = ROOT / "realhw" / "acceptance" / "candidate_longrun_starts.ndjson"
    with pytest.raises(HarnessError) as exc_info:
        _consumer().derive_freeze_report(
            report,
            acceptance_path=ROOT / "realhw" / "acceptance" / "longrun_acceptance.yaml",
            index=_empty_index(),
            ledger_path=ledger_path,
            **_legacy_history_anchor_kwargs(),
        )
    assert exc_info.value.code == "HARNESS_EVIDENCE_INGEST_INVALID"
