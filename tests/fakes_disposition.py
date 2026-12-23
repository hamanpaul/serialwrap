"""Stage 3 D-PR1（案例處置表）紅燈測試用的合成資料。

依據 Stage 3 機制設計 r4 §2.①（DP-1～DP-12）、§2.④（EL-5、EL-6）、§4 與 §5：

- ``document()``：依分母鎖逐列列出全部（出口, 平台, 案）三元組，FULL 列也明列（DP-1：沒有預設值）。
  非 FULL 列只有 D-PR1 契約檔會寫的 19 列（§5 第一個 Create 列）：
  ``l15_case_scope`` 遷移的 16 列（Linux L1.5：verdict_only 7、a_side 8、both_sides 1），
  ``l15-wal-interference`` 的 Linux NA_BOTH（OD-40，``alt_coverage.kind: l1_set``）與 Windows VERDICT_ONLY，
  ``s24-upd-rollback-cross-stage`` 的 NA_A（``artifact_under_test.daemon=source_commit_build``、``EL-2``）。
- ``small_lock()``：判定器測試用的小型分母（只留指定出口的指定案），結構與分母鎖相同。
- v2 NA 紀錄（``stage3-runner-observation.v2``）的內容與寫入（DP-6）。

被測的新模組（``tools.stage3.disposition`` 等）一律由測試函式延遲 import；本模組不 import 它們，
所以模組不存在時只會讓各測試各自失敗，不會讓整個測試檔收集失敗。
"""
from __future__ import annotations

import copy
import functools
import hashlib
import json
from pathlib import Path
from typing import Any, Iterable, Mapping, Sequence

import yaml

REPO_ROOT = Path(__file__).resolve().parents[1]
LOCK_PATH = REPO_ROOT / "tests" / "acceptance" / "stage3_required_cases.lock.json"
CASES_PATH = REPO_ROOT / "tests" / "acceptance" / "cases.yaml"
CONTRACT_REL = "contracts/stage3_case_disposition.yaml"
CONTRACT_PATH = REPO_ROOT / CONTRACT_REL

NA_SCHEMA_V2 = "stage3-runner-observation.v2"
NA_SCHEMA_V1 = "stage3-runner-observation.v1"
NA_VERDICT = "NOT_APPLICABLE"

LINUX_L15 = "S3-L15-RELEASE-AB-LINUX"
WINDOWS_L15 = "S3-L15-RELEASE-AB-WINDOWS"
WINDOWS_L3 = "S3-L3-P0P1-REMOTE-WINDOWS"

FULL = "FULL"
VERDICT_ONLY = "VERDICT_ONLY"
NA_A = "NA_A"
NA_BOTH = "NA_BOTH"
EXTERNAL = "EXTERNAL"
CODES = (FULL, VERDICT_ONLY, NA_A, NA_BOTH, EXTERNAL)

DEFAULT_LOCATION = "EL-1"
LOCATIONS = ("EL-1", "EL-2", "EL-3", "EL-4")
SIDES = ("a", "b")
# DP-10：各側交給引擎的處置碼。
ENGINE_CODES = {"a": frozenset({FULL, VERDICT_ONLY}), "b": frozenset({FULL, VERDICT_ONLY, NA_A})}

# 現行 contracts/ab_normalization.yaml 的 l15_case_scope（approved_revision 5）；遷移來源。
MIGRATED_VERDICT_ONLY = (
    "p7-latency-noise-login-with-delay-and-noise",
    "s24-flash-baud-mirror",
    "s24-flash-holder-gone",
    "s24-flash-silent-unbridged",
    "s24-flash-sync-replay",
    "s24-xfer-abort-on-release",
    "s24-xfer-session-gates",
)
MIGRATED_A_SIDE = (
    "p7-invariants-login-bytes-not-interleaved-with-agent-or-human",
    "p7-invariants-release-during-login-waits-for-handle-close",
    "p7-selftest-recover-recover-force-on-ready-runs-keys-first",
    "p7-selftest-recover-recover-force-timeout-attached",
    "p7-selftest-recover-selftest-classifications",
    "sc30-quiet-mid-login-aborts",
    "sc28-console-backend-env",
    "sc31-console-stale-context-rust",
)
MIGRATED_BOTH_SIDES = ("p7-invariants-evidence-insufficient-is-not-pass",)
MIGRATED_CODES = {
    **{case_id: VERDICT_ONLY for case_id in MIGRATED_VERDICT_ONLY},
    **{case_id: NA_A for case_id in MIGRATED_A_SIDE},
    **{case_id: NA_BOTH for case_id in MIGRATED_BOTH_SIDES},
}

WAL_CASE = "l15-wal-interference"
ROLLBACK_CASE = "s24-upd-rollback-cross-stage"
WIN_TASK_CASE = "win-task-72h"
ROLLBACK_EXTRA_NODE = (
    "tests/contract_blackbox/test_s24_update_rollback.py::test_rollback_cross_stage_ready_never_double_held"
)
WAL_L1_REF = "p7_gate:python3-m-pytest-q-tests@linux"

# 帶 rust_only marker 的 Linux L1.5 案（AST 掃描結果，三案皆在遷移的 a_side 清單）。
RUST_ONLY_CASES = (
    "p7-invariants-release-during-login-waits-for-handle-close",
    "sc28-console-backend-env",
    "sc31-console-stale-context-rust",
)


# ---------------------------------------------------------------- 分母鎖


def load_lock(path: Path = LOCK_PATH) -> dict[str, Any]:
    return json.loads(Path(path).read_text(encoding="utf-8"))


@functools.lru_cache(maxsize=1)
def case_runners() -> Mapping[str, str]:
    """``cases.yaml`` 的 ``{case_id: runner}``。正式表有 ``daemonless`` 列，直接呼叫 loader 時必須帶上（ID-4）。"""
    from tools.stage3 import disposition

    return disposition.runner_by_case(CASES_PATH)


def lock_triples(lock: Mapping[str, Any]) -> list[tuple[str, str, str]]:
    """分母鎖的全部（出口, 平台, 案）三元組，依字典序。"""
    return sorted(
        (exit_id, platform, case_id)
        for exit_id, platforms in lock["exits"].items()
        for platform, entry in platforms.items()
        for case_id in entry["case_ids"]
    )


def small_lock(selection: Mapping[tuple[str, str], Iterable[str]], *, lock: Mapping[str, Any] | None = None
               ) -> dict[str, Any]:
    """以真實分母鎖為底，只留 ``{(出口, 平台): 案}`` 指定的部分；指定的案必須都在真實鎖內。"""
    base = copy.deepcopy(dict(load_lock() if lock is None else lock))
    exits: dict[str, Any] = {}
    for (exit_id, platform), case_ids in selection.items():
        entry = copy.deepcopy(base["exits"][exit_id][platform])
        wanted = sorted(set(case_ids))
        missing = [case_id for case_id in wanted if case_id not in entry["case_ids"]]
        if missing:
            raise ValueError(f"案不在分母鎖 {exit_id}/{platform}：{missing}")
        entry["case_ids"] = wanted
        exits.setdefault(exit_id, {})[platform] = entry
    base["exits"] = exits
    return base


# ---------------------------------------------------------------- 處置列


def full_row(exit_id: str, platform: str, case_id: str) -> dict[str, Any]:
    return {"exit": exit_id, "platform": platform, "case_id": case_id, "disposition": FULL}


def _migrated_row(case_id: str) -> dict[str, Any]:
    code = MIGRATED_CODES[case_id]
    row = full_row(LINUX_L15, "linux", case_id)
    if code == VERDICT_ONLY:
        row.update(
            disposition=VERDICT_ONLY,
            reason="l15_case_scope.verdict_only 遷移：本案沒有 CLI 觀測，只比兩側 verdict",
            alt_coverage={"kind": "same_row_b_side", "ref": "同列兩側 verdict（V-2）"},
            provider="同出口兩側",
            decision_ref="s3 12-11 第 3 項；ab_normalization approved_revision 5",
        )
    elif code == NA_A:
        row.update(
            disposition=NA_A,
            reason="l15_case_scope.not_applicable.a_side 遷移：Python 基線不具此行為",
            alt_coverage={"kind": "same_row_b_side", "ref": "同列 B 側絕對判定"},
            provider="同出口 B 側",
            decision_ref="s3 12-11 第 3 項／12-12 第 2 項；ab_normalization approved_revision 5",
        )
    else:
        row.update(
            disposition=NA_BOTH,
            reason="l15_case_scope.not_applicable.both_sides 遷移：工具自測",
            alt_coverage={"kind": "l1_set", "ref": "p7_gate:python3-m-pytest-q-tests@linux"},
            provider="L1 閘門",
            decision_ref="s3 12-11 第 4 項；ab_normalization approved_revision 5",
        )
    return row


def non_full_rows() -> list[dict[str, Any]]:
    """D-PR1 契約檔的 19 列非 FULL 列（設計 §5 第一個 Create 列）。"""
    rows = [_migrated_row(case_id) for case_id in sorted(MIGRATED_CODES)]
    rows.append({
        **full_row(LINUX_L15, "linux", WAL_CASE),
        "disposition": NA_BOTH,
        "reason": "本平台有被排除的平台限定步驟，runner 必判 INSUFFICIENT，兩側都不可能 PASS",
        "alt_coverage": {"kind": "l1_set", "ref": WAL_L1_REF},
        "provider": "L1 閘門",
        "decision_ref": "OD-40（s3 12-19 第二批 wal 項：Linux 沿用）",
    })
    rows.append({
        **full_row(WINDOWS_L15, "windows", WAL_CASE),
        "disposition": VERDICT_ONLY,
        "reason": "compare: none（runner 不產 comparison.json）；本平台步驟全可執行",
        "alt_coverage": {"kind": "same_row_b_side", "ref": "同列兩側 verdict"},
        "provider": "同出口兩側",
        "decision_ref": "s3 12-19 第二批 wal 項：Windows VERDICT_ONLY",
    })
    rows.append({
        **full_row(LINUX_L15, "linux", ROLLBACK_CASE),
        "disposition": NA_A,
        "reason": "A 側也換成測試自建的 Rust daemon，不是 Python 基線",
        "alt_coverage": {"kind": "same_row_b_side", "ref": "同列 B 側絕對判定（daemon=source_commit_build）"},
        "provider": "同出口 B 側（隔離容器）",
        "execution_location": "EL-2",
        "artifact_under_test": {"daemon": "source_commit_build", "cli": "release"},
        "decision_ref": "OD-124：NA_A；B 側絕對判定，daemon=source_commit_build",
    })
    return rows


def rows_for(lock: Mapping[str, Any] | None = None, *, overrides: Iterable[Mapping[str, Any]] | None = None
             ) -> list[dict[str, Any]]:
    """分母鎖的每個三元組恰一列，依字典序；``overrides`` 預設為 ``non_full_rows()``，只套在鎖內的三元組。"""
    lock = load_lock() if lock is None else lock
    special = {
        (row["exit"], row["platform"], row["case_id"]): copy.deepcopy(dict(row))
        for row in (non_full_rows() if overrides is None else overrides)
    }
    rows = [special.get(triple) or full_row(*triple) for triple in lock_triples(lock)]
    keys = [(row["exit"], row["platform"], row["case_id"]) for row in rows]
    assert keys == lock_triples(lock) and len(set(keys)) == len(keys), "合成處置檔必須與分母鎖逐列相等"
    return rows


def document(rows: Sequence[Mapping[str, Any]] | None = None, *, approved_revision: int = 1,
             lock: Mapping[str, Any] | None = None) -> dict[str, Any]:
    return {
        "approved_revision": approved_revision,
        "rows": [copy.deepcopy(dict(row)) for row in (rows_for(lock) if rows is None else rows)],
    }


def dump(doc: Mapping[str, Any]) -> bytes:
    return yaml.safe_dump(dict(doc), allow_unicode=True, sort_keys=False).encode("utf-8")


def write(path: Path, doc: Mapping[str, Any]) -> bytes:
    data = dump(doc)
    path = Path(path)
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_bytes(data)
    return data


def sha256(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


def find(rows: Sequence[Mapping[str, Any]], exit_id: str, platform: str, case_id: str) -> int:
    for index, row in enumerate(rows):
        if (row["exit"], row["platform"], row["case_id"]) == (exit_id, platform, case_id):
            return index
    raise KeyError((exit_id, platform, case_id))


def replace_row(rows: Sequence[Mapping[str, Any]], exit_id: str, platform: str, case_id: str,
                **fields: Any) -> list[dict[str, Any]]:
    """回傳複本；指定列合併 ``fields``，值為 ``None`` 的鍵刪除。"""
    out = [copy.deepcopy(dict(row)) for row in rows]
    row = out[find(out, exit_id, platform, case_id)]
    for key, value in fields.items():
        if value is None:
            row.pop(key, None)
        else:
            row[key] = copy.deepcopy(value)
    return out


def external_fields(*, mode: str = "pre_release", location: str = "bench-windows") -> dict[str, Any]:
    return {
        "disposition": EXTERNAL,
        "reason": "需要實機或長跑環境，由外部證據提供",
        "alt_coverage": {"kind": "external", "ref": "外部證據紀錄"},
        "provider": "擁有者 bench",
        "execution_location": location,
        "decision_ref": "OD-125：EXTERNAL（紅燈測試合成列）",
        "scoring": {"external_mode": mode},
    }


def na_both_fields(*, ref: str = WAL_L1_REF) -> dict[str, Any]:
    return {
        "disposition": NA_BOTH,
        "reason": "兩側都不執行，以 L1 集合承擔（紅燈測試合成列）",
        "alt_coverage": {"kind": "l1_set", "ref": ref},
        "provider": "L1 閘門",
        "decision_ref": "OD-40（紅燈測試合成列）",
    }


def na_a_fields() -> dict[str, Any]:
    return {
        "disposition": NA_A,
        "reason": "Python 基線不具此行為（紅燈測試合成列）",
        "alt_coverage": {"kind": "same_row_b_side", "ref": "同列 B 側絕對判定"},
        "provider": "同出口 B 側",
        "decision_ref": "s3 12-11 第 3 項（紅燈測試合成列）",
    }


def vo_fields() -> dict[str, Any]:
    return {
        "disposition": VERDICT_ONLY,
        "reason": "只比兩側 verdict（紅燈測試合成列）",
        "alt_coverage": {"kind": "same_row_b_side", "ref": "同列兩側 verdict"},
        "provider": "同出口兩側",
        "decision_ref": "s3 12-11 第 3 項（紅燈測試合成列）",
    }


FIELDS_BY_CODE = {
    VERDICT_ONLY: vo_fields,
    NA_A: na_a_fields,
    NA_BOTH: na_both_fields,
    EXTERNAL: external_fields,
}


# ---------------------------------------------------------------- 讀表結果（不依賴實作的資料型別）


def field(row: Any, name: str, default: Any = None) -> Any:
    """處置列可能是映射或具名物件；兩種都接受。"""
    if isinstance(row, Mapping):
        return row.get(name, default)
    return getattr(row, name, default)


def code_of(row: Any) -> str:
    return str(field(row, "disposition"))


# ---------------------------------------------------------------- 分段（EL-6）的合成比較輸出與身分

CANDIDATE_REVISION = "1" * 40
OTHER_REVISION = "2" * 40
B_MANIFEST_SHA256 = "b" * 64
A_PAIR_MANIFEST_SHA256 = "a" * 64
TOOLS_SHA256 = "7" * 64


def row_location(row: Any) -> str:
    """處置列登記的執行地點；未登記即預設地點 EL-1（EL-1：處置表只登記例外）。"""
    return str(field(row, "execution_location") or DEFAULT_LOCATION)


def exit_rows(table: Any, exit_id: str, platform: str) -> dict[str, Any]:
    return {case_id: row for (row_exit, row_platform, case_id), row in table.rows.items()
            if (row_exit, row_platform) == (exit_id, platform)}


def segment_diff(table: Any, exit_id: str, platform: str, location: str,
                 overrides: Mapping[tuple[str, str], str | None] | None = None) -> dict[str, Any]:
    """依處置表產生某地點那一段的合成比較輸出（``diff_l15`` 的形狀）。

    交給引擎且登記在本地點的（側, 案）記 PASS；不交給引擎的（側, 案）在預設地點記 NA（處置碼）；
    其餘記在 ``not_in_segment``（不屬本段）。``overrides``：``{(側, 案): verdict}`` 覆寫或以 ``None`` 移除逐案結果。
    """
    cases: dict[str, dict[str, str]] = {"a": {}, "b": {}}
    na: dict[str, dict[str, str]] = {"a": {}, "b": {}}
    elsewhere: dict[str, list[str]] = {"a": [], "b": []}
    vo: set[str] = set()
    for case_id, row in sorted(exit_rows(table, exit_id, platform).items()):
        code = code_of(row)
        for side in SIDES:
            if code in ENGINE_CODES[side]:
                if row_location(row) == location:
                    cases[side][case_id] = "PASS"
                    if code == VERDICT_ONLY:
                        vo.add(case_id)
                else:
                    elsewhere[side].append(case_id)
            elif location == DEFAULT_LOCATION:
                na[side][case_id] = code
            else:
                elsewhere[side].append(case_id)
    for (side, case_id), verdict in (overrides or {}).items():
        if verdict is None:
            cases[side].pop(case_id, None)
        else:
            cases[side][case_id] = verdict
    return {
        "ok": True,
        "mode": "ab",
        "integrity": {"a": True, "b": True},
        "integrity_problems": {"a": [], "b": []},
        "safety_violations": [],
        "differences": [],
        "a_cases": dict(sorted(cases["a"].items())),
        "b_cases": dict(sorted(cases["b"].items())),
        "verdict_only_cases": sorted(vo),
        "not_applicable": {side: dict(sorted(na[side].items())) for side in SIDES},
        "not_in_segment": {side: sorted(elsewhere[side]) for side in SIDES},
        "baseline_failures": [],
        "unverified_failures": [],
        "product_failures": [],
        "case_maps": [],
        "disposition_sha256": table.sha256,
        # DP-4／DP-7／EL-6：比較器自帶本段的地點、出口與平台，組合時核對與外層宣告相同。
        "execution_location": location,
        "exit_item_id": exit_id,
        "platform": platform,
    }


def segment(table: Any, exit_id: str, platform: str, location: str,
            overrides: Mapping[tuple[str, str], str | None] | None = None, **identity: Any) -> dict[str, Any]:
    """一段 A/B 執行的組合輸入：地點、各段須一致的身分（EL-6）、B 候選 commit、suite 狀態與比較輸出。"""
    value = {
        "execution_location": location,
        "b_release_manifest_sha256": B_MANIFEST_SHA256,
        "a_pair_manifest_sha256": A_PAIR_MANIFEST_SHA256,
        "tools_sha256": TOOLS_SHA256,
        "disposition_sha256": table.sha256,
        "b_git_revision": CANDIDATE_REVISION,
        "a_status": "PASS",
        "b_status": "PASS",
        "diff": segment_diff(table, exit_id, platform, location, overrides),
    }
    value.update(identity)
    return value


def segment_locations(table: Any, exit_id: str, platform: str) -> list[str]:
    """預設地點一定有一段（NA 紀錄寫在這裡）；另加交給引擎的列登記的其他地點。"""
    locations = {DEFAULT_LOCATION}
    for row in exit_rows(table, exit_id, platform).values():
        if code_of(row) in ENGINE_CODES["b"]:
            locations.add(row_location(row))
    return sorted(locations)


def segments_for(table: Any, exit_id: str, platform: str) -> list[dict[str, Any]]:
    return [segment(table, exit_id, platform, location) for location in segment_locations(table, exit_id, platform)]


def l1_results(*, revision: str = CANDIDATE_REVISION, sets: Mapping[str, str] | None = None,
               nodes: Mapping[str, str] | None = None, platform: str = "linux") -> dict[str, Any]:
    """一次 L1 執行的結果摘要：``git_revision`` 為該次 L1 的 commit；``platform`` 為該次 L1 的平台；
    ``sets``（集合 → verdict）、``nodes``（節點 → verdict）。

    判定器收這種摘要的清單（可含不同 commit、不同平台的多次執行），只採 ``git_revision`` 等於 B 候選 commit、
    且 ``platform`` 等於本出口平台的那幾筆（DP-7／S-K）。
    """
    return {
        "git_revision": revision,
        "platform": platform,
        "source": "l1-results.json",
        "sets": dict(sets or {}),
        "nodes": dict(nodes or {}),
    }


def l1_ok(nodes: Mapping[str, str] | None = None, *, revision: str = CANDIDATE_REVISION,
          platform: str = "linux") -> dict[str, Any]:
    """預設資料中 NA_BOTH（``l1_set``）列的 L1 集合在同一候選上 PASS。"""
    return l1_results(revision=revision, sets={WAL_L1_REF: "PASS"}, nodes=nodes, platform=platform)


# ---------------------------------------------------------------- source/source-build.json（S-G；生產端屬 D-PR3）

SOURCE_BUILD_REL = "source/source-build.json"


def source_build_bundle(revision: str, *, component: str = "daemon", name: str = "dev-bundle") -> dict[str, Any]:
    """``source/source-build.json`` 的一筆 dev bundle 建置紀錄；``name`` 決定 ``manifest_path``。"""
    return {
        "component": component,
        "manifest_path": f"{name}/release-manifest.json",
        "bundle_manifest_sha256": "c" * 64,
        "git_revision": revision,
    }


def write_source_build(run: Path, revision: str, *, component: str = "daemon",
                       bundles: Sequence[Mapping[str, Any]] | None = None) -> Path:
    """在 contract-blackbox run 目錄寫合成的 ``source/source-build.json``，並列入 envelope 的 ``source_files``（含 SHA）。

    ``component``：dev bundle 所屬的受測元件（``daemon`` 或 ``cli``）。``bundles`` 指定時原樣寫入，取代預設的一筆。
    """
    import fakes_ab_diff

    run = Path(run)
    document = {
        "schema_version": "stage3-source-build.v1",
        "bundles": ([source_build_bundle(revision, component=component)] if bundles is None
                    else [dict(bundle) for bundle in bundles]),
    }
    path = run / SOURCE_BUILD_REL
    fakes_ab_diff.write_json(path, document)
    envelope_path = run / "runner-observation.json"
    envelope = fakes_ab_diff.read_json(envelope_path)
    envelope["source_files"] = [*envelope["source_files"],
                                {"path": SOURCE_BUILD_REL, "sha256": fakes_ab_diff.source_sha256(path)}]
    fakes_ab_diff.write_json(envelope_path, envelope)
    return path


# ---------------------------------------------------------------- v2 NA 紀錄（DP-6）


def na_record_v2(case_id: str, *, runner: str, disposition: str, disposition_sha256: str,
                 run_index: int = 1) -> dict[str, Any]:
    return {
        "schema_version": NA_SCHEMA_V2,
        "case_id": case_id,
        "runner": runner,
        "run_index": run_index,
        "verdict": NA_VERDICT,
        "not_applicable": {"disposition": disposition, "disposition_sha256": disposition_sha256},
    }


def write_na_run_v2(report_dir: Path, case_id: str, *, runner: str, disposition: str, disposition_sha256: str,
                    run_index: int = 1, record_overrides: Mapping[str, Any] | None = None) -> Path:
    """在 ``<report-dir>/<case>/<runner>/<run_index>/runner-observation.json`` 寫一筆 v2 NA 紀錄（任何 runner）。"""
    run_dir = Path(report_dir) / case_id / runner / str(run_index)
    record = na_record_v2(case_id, runner=runner, disposition=disposition,
                          disposition_sha256=disposition_sha256, run_index=run_index)
    if record_overrides:
        record.update(record_overrides)
    run_dir.mkdir(parents=True, exist_ok=True)
    (run_dir / "runner-observation.json").write_bytes(
        (json.dumps(record, ensure_ascii=False, sort_keys=True, separators=(",", ":")) + "\n").encode("utf-8"))
    return run_dir

