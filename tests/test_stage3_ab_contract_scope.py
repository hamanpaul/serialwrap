"""Stage 3 N1b-1a：repo 規則檔 ``l15_case_scope`` 與 T1 必要案例鎖的一致性（design-newwork §3.4 V-6c、§3.6、§3.8）。

Stage 3 D-PR1 起 ``l15_case_scope`` 遷移到 ``contracts/stage3_case_disposition.yaml``（Stage 3 機制設計 r4 DP-1），
V-6c 改核對處置表 L1.5 出口的非 FULL 列。
"""

from __future__ import annotations

import ast
import collections
import copy
import importlib
import json
from pathlib import Path
from typing import Any, Mapping

import pytest

pytestmark = [pytest.mark.core_portable, pytest.mark.memory_only]

import yaml

import fakes_disposition as fd
from tools.stage3.required_cases import required_for_exit


ROOT = Path(__file__).resolve().parents[1]
RULES_PATH = ROOT / "contracts" / "ab_normalization.yaml"
REQUIRED_LOCK_PATH = ROOT / "tests" / "acceptance" / "stage3_required_cases.lock.json"
DISPOSITION_PATH = ROOT / "contracts" / "stage3_case_disposition.yaml"
_EXIT_PREFIX = "S3-L15-RELEASE-AB-"


def _approved_l15_cases(lock: dict) -> set[str]:
    """所有 ``S3-L15-RELEASE-AB-*`` 出口、所有平台的必要案例聯集（以公開的 ``required_for_exit`` 讀鎖）。"""
    approved: set[str] = set()
    for exit_id, platforms in lock["exits"].items():
        if exit_id.startswith(_EXIT_PREFIX):
            for platform in platforms:
                approved |= required_for_exit(lock, exit_id, platform)
    return approved


def test_case_scope_lists_within_approved_exit_sets():
    # V-6c（D-PR1 遷移）：l15_case_scope 的三份清單（verdict_only、not_applicable.a_side、not_applicable.both_sides）
    # 已遷移為處置表 L1.5 出口的 VERDICT_ONLY、NA_A、NA_BOTH 列；規則檔不得再帶這一節（ab_diff 以未知鍵拒收）。
    # 每一案都必須屬於至少一個 S3-L15-RELEASE-AB-* 的必要集合；處置是擁有者具名裁決，不得有鎖外的案名。
    rules = yaml.safe_load(RULES_PATH.read_bytes())
    assert "l15_case_scope" not in rules, "l15_case_scope 已遷移到 contracts/stage3_case_disposition.yaml（D-PR1）"
    rows = yaml.safe_load(DISPOSITION_PATH.read_bytes())["rows"]
    lists = {
        code: [row["case_id"] for row in rows
               if str(row["exit"]).startswith(_EXIT_PREFIX) and row["disposition"] == code]
        for code in ("VERDICT_ONLY", "NA_A", "NA_BOTH")
    }
    for name, cases in lists.items():
        assert isinstance(cases, list) and cases, f"{name} 必須是非空清單"
        assert all(isinstance(case, str) for case in cases), name

    lock = json.loads(REQUIRED_LOCK_PATH.read_bytes())
    approved = _approved_l15_cases(lock)
    assert approved, "T1 鎖必須有 S3-L15-RELEASE-AB-* 出口"
    # 檢查本身不是空轉：鎖外的案名確實不在核准集合內。
    assert "n1b1a-not-a-required-case" not in approved

    outside = {name: sorted(set(cases) - approved) for name, cases in lists.items() if set(cases) - approved}
    assert outside == {}


# ---------------------------------------------------------------------------
# Stage 3 N1b-1b：BC ``ab_fields[].cases`` 與 T1 必要案例鎖的一致性（design-newwork §3.2 F-10、§3.6 K 列）
# ---------------------------------------------------------------------------

BEHAVIOR_CHANGES_PATH = ROOT / "contracts" / "behavior_changes.yaml"
_STAND_IN_OFF_LOCK_CASE = "n1b1b-not-a-required-case"


def _ab_field_cases(changes: list) -> list[tuple[str, int, str]]:
    """原始 yaml 的 ``changes`` 內每一筆 ``ab_fields[].cases``：``(change_id, ab_fields 索引, case_id)``。"""
    found: list[tuple[str, int, str]] = []
    for change in changes:
        for index, scope in enumerate(change.get("ab_fields") or []):
            found.extend((change["id"], index, case_id) for case_id in scope["cases"])
    return found


def _outside_required(changes: list, approved: set[str]) -> list[tuple[str, int, str]]:
    """不在 T1 鎖 L1.5 必要集合內的 ``ab_fields[].cases``。"""
    return [item for item in _ab_field_cases(changes) if item[2] not in approved]


def _parsed_ab_field_cases(path: Path) -> list[tuple[str, int, str]]:
    """經 production 解析器（``ab_verdict.case_changes().field_scopes``，§3.1）看到的同一份資料。"""
    from tools.stage3 import ab_verdict

    found: list[tuple[str, int, str]] = []
    for change_id, scopes in ab_verdict.case_changes(path).field_scopes.items():
        for index, scope in enumerate(scopes):
            cases = scope["cases"] if isinstance(scope, dict) else scope.cases
            found.extend((change_id, index, case_id) for case_id in cases)
    return found


def test_bc_ab_fields_cases_in_stage3_required_set(tmp_path: Path):
    # F-10：repo 的 ``behavior_changes.yaml`` 內每一筆 ``ab_fields[].cases`` 都必須屬於 T1 鎖中至少一個
    # ``S3-L15-RELEASE-AB-*`` 出口的必要集合（在 CI 擋住打錯字或過時的案名）。
    #
    # 不恆真的做法：N1b-3 之前 repo 沒有任何 ``ab_fields``，只掃 repo 檔會恆真，所以分三層：
    # (1) 檢查邏輯本身以替身 BC 資料驗證：替身的 ``ab_fields[].cases`` 含一個不在鎖內的案時，必須被抓出來，且只抓它；
    # (2) 檢查看到的資料是 production 解析器真的讀得到的資料：替身檔經 ``ab_verdict.case_changes().field_scopes`` 解析出的
    #     ``(change, 索引, case)`` 必須與原始 yaml 逐筆相同（解析器若漏讀 ``ab_fields``，repo 檢查會永遠看到空集合）；
    # (3) 對 repo 檔套用同一個檢查（原始 yaml 與解析器兩條路徑），目前沒有 ``ab_fields`` 時為空集合，N1b-3 加入後才開始有約束力。
    lock = json.loads(REQUIRED_LOCK_PATH.read_bytes())
    approved = _approved_l15_cases(lock)
    assert approved, "T1 鎖必須有 S3-L15-RELEASE-AB-* 出口"
    locked_case = sorted(approved)[0]
    assert _STAND_IN_OFF_LOCK_CASE not in approved

    stand_in = [
        {"id": "BC-90", "scope": "rust_only", "ab_participation": "absolute_only", "case_ids": [locked_case], "ab_fields": [
            {"cases": [locked_case, _STAND_IN_OFF_LOCK_CASE], "match": "any", "path": "state", "reason": "替身：含鎖外案"},
            {"cases": [locked_case], "match": "present_only_in_b", "path": "sessions.*.transport_health", "reason": "替身：全在鎖內"},
        ]},
        {"id": "BC-91", "scope": "both", "ab_participation": "diff", "case_ids": ["n1b1b-diff-case"]},
    ]
    # (1) 抓得到鎖外案、而且只抓它；全在鎖內的替身沒有違規。
    assert _outside_required(stand_in, approved) == [("BC-90", 0, _STAND_IN_OFF_LOCK_CASE)]
    assert _outside_required(stand_in[:1], approved | {_STAND_IN_OFF_LOCK_CASE}) == []

    # (2) production 解析器讀得到替身的每一筆 ab_fields[].cases。
    stand_in_path = tmp_path / "stand-in" / "behavior_changes.yaml"
    stand_in_path.parent.mkdir(parents=True)
    stand_in_path.write_text(
        yaml.safe_dump({"schema_version": 1, "revision": 1, "changes": stand_in}, allow_unicode=True, sort_keys=False),
        encoding="utf-8",
    )
    assert sorted(_parsed_ab_field_cases(stand_in_path)) == sorted(_ab_field_cases(stand_in))
    assert [item[2] for item in _parsed_ab_field_cases(stand_in_path)].count(_STAND_IN_OFF_LOCK_CASE) == 1

    # (3) repo 檔：原始 yaml 與解析器兩條路徑看到同一份資料，且全部在鎖內。
    repo_changes = yaml.safe_load(BEHAVIOR_CHANGES_PATH.read_bytes())["changes"]
    assert sorted(_parsed_ab_field_cases(BEHAVIOR_CHANGES_PATH)) == sorted(_ab_field_cases(repo_changes))
    assert _outside_required(repo_changes, approved) == []


# ---------------------------------------------------------------- Stage 3 D-PR1：案例處置表（機制設計 r4 §2.①、§3）
#
# 被測的唯一 loader ``tools.stage3.disposition``（D-PR1 新增）一律在函式內延遲 import，
# 使紅燈為各測試自己的失敗，不影響本檔既有節點的收集與執行。
# 合成處置檔由 ``fakes_disposition`` 依分母鎖產生：每個三元組恰一列，非 FULL 只有 D-PR1 的 19 列。

CASES_PATH = ROOT / "tests" / "acceptance" / "cases.yaml"
CONTRACT_BLACKBOX_DIR = ROOT / "tests" / "contract_blackbox"
_PLAIN_FULL = (fd.LINUX_L15, "linux", "co-01-line-buffering")


def _disposition() -> Any:
    return importlib.import_module("tools.stage3.disposition")


def _load_table(mod: Any, path: Path, lock: Mapping[str, Any] | None = None) -> Any:
    return mod.load_disposition(path, lock=fd.load_lock() if lock is None else lock)


def _write_doc(tmp_path: Path, doc: Mapping[str, Any], name: str) -> Path:
    path = tmp_path / name
    fd.write(path, doc)
    return path


def _assert_rejected(mod: Any, path: Path, *fragments: str, lock: Mapping[str, Any] | None = None) -> str:
    """loader 拒收整個檔（不做部分載入）；錯誤訊息須點名造成拒收的欄位或三元組。"""
    with pytest.raises(mod.DispositionError) as excinfo:
        _load_table(mod, path, lock)
    message = str(excinfo.value)
    for fragment in fragments:
        assert fragment in message, message
    return message


def _baseline_table(mod: Any, tmp_path: Path, lock: Mapping[str, Any]) -> Any:
    """正向前提：與分母鎖逐列相等的合成處置檔被接受，鍵集合恰為鎖的三元組集合。"""
    table = _load_table(mod, _write_doc(tmp_path, fd.document(lock=lock), "baseline.yaml"), lock)
    assert set(table.rows) == set(fd.lock_triples(lock))
    assert len(table.rows) == len(fd.lock_triples(lock))
    return table


def test_disposition_rows_subset_of_lock(tmp_path):
    """T-01（DP-2）：處置檔多一列鎖外三元組 → 拒收整個檔。

    三種鎖外：鎖內沒有的案名；鎖內有、但不屬該（出口, 平台）的案（sc30 只在 Linux L1.5）；鎖內沒有的出口。
    """
    mod = _disposition()
    lock = fd.load_lock()
    _baseline_table(mod, tmp_path, lock)
    extras = {
        "unknown-case": fd.full_row(fd.LINUX_L15, "linux", "dpr1-not-in-lock-case"),
        "other-platform": fd.full_row(fd.WINDOWS_L15, "windows", "sc30-quiet-mid-login-aborts"),
        "unknown-exit": fd.full_row("S3-L15-RELEASE-AB-DPR1", "linux", "co-01-line-buffering"),
    }
    for label, extra in extras.items():
        path = _write_doc(tmp_path, fd.document([*fd.rows_for(lock), extra]), f"extra-{label}.yaml")
        message = _assert_rejected(mod, path, extra["case_id"], lock=lock)
        assert extra["exit"] in message, (label, message)


@pytest.mark.parametrize("defect", ["missing_row", "duplicate_same_value", "duplicate_conflicting_value"])
def test_disposition_keys_equal_lock(tmp_path, defect):
    """T-01a（DP-2）：缺列、原樣重複一列、重複且處置衝突 → 三種都拒收整個檔，不補 FULL、不取其一。

    缺列刻意刪 FULL 列（loader 若補 FULL 就會誤收）與 NA_A 列；衝突列前後兩種順序都要拒收。
    """
    mod = _disposition()
    lock = fd.load_lock()
    _baseline_table(mod, tmp_path, lock)
    rows = fd.rows_for(lock)
    variants: list[tuple[str, list[dict[str, Any]]]] = []
    if defect == "missing_row":
        for triple in (_PLAIN_FULL, (fd.LINUX_L15, "linux", "sc30-quiet-mid-login-aborts")):
            index = fd.find(rows, *triple)
            variants.append((triple[2], rows[:index] + rows[index + 1:]))
    elif defect == "duplicate_same_value":
        for triple in (_PLAIN_FULL, (fd.LINUX_L15, "linux", "sc30-quiet-mid-login-aborts")):
            variants.append((triple[2], [*rows, copy.deepcopy(rows[fd.find(rows, *triple)])]))
    else:
        index = fd.find(rows, *_PLAIN_FULL)
        conflicting = {**copy.deepcopy(rows[index]), **fd.na_a_fields()}
        variants.append((_PLAIN_FULL[2], [*rows, conflicting]))
        variants.append((_PLAIN_FULL[2], [*rows[:index], conflicting, *rows[index:]]))
    for number, (case_id, mutated) in enumerate(variants):
        path = _write_doc(tmp_path, fd.document(mutated), f"{defect}-{number}.yaml")
        _assert_rejected(mod, path, case_id, lock=lock)


_NON_FULL_TARGETS = {
    "na_a": ((fd.LINUX_L15, "linux", "sc30-quiet-mid-login-aborts"), fd.NA_A),
    "na_both": ((fd.LINUX_L15, "linux", fd.WAL_CASE), fd.NA_BOTH),
    "vo": ((fd.LINUX_L15, "linux", "s24-flash-baud-mirror"), fd.VERDICT_ONLY),
    "external": ((fd.WINDOWS_L15, "windows", "sm-04-device-unplug"), fd.EXTERNAL),
}


@pytest.mark.parametrize("code", ["na_a", "na_both", "vo", "external"])
def test_disposition_non_full_requires_decision_ref(tmp_path, code):
    """T-03（DP-3）：非 FULL 列缺 ``decision_ref`` → 拒收。

    同一節點另核對 DP-3 的其他必填欄：``reason``、``alt_coverage``；EXTERNAL 另須 ``execution_location``
    與 ``scoring.external_mode``（缺整個 ``scoring``、缺 ``external_mode``、值不合法都拒收）。空字串不算有值。
    正向前提：欄位齊全的同一列被接受，處置碼與 ``decision_ref`` 原樣讀出。
    """
    mod = _disposition()
    lock = fd.load_lock()
    triple, expected = _NON_FULL_TARGETS[code]
    rows = fd.rows_for(lock)
    if expected == fd.EXTERNAL:
        rows = fd.replace_row(rows, *triple, **fd.external_fields(mode="post_release"))
    row = rows[fd.find(rows, *triple)]
    assert row["disposition"] == expected

    table = _load_table(mod, _write_doc(tmp_path, fd.document(rows), "accepted.yaml"), lock)
    assert fd.code_of(table.rows[triple]) == expected
    assert fd.field(table.rows[triple], "decision_ref") == row["decision_ref"]

    required = ["decision_ref", "reason", "alt_coverage"]
    if expected == fd.EXTERNAL:
        required += ["execution_location", "scoring"]
    mutations: list[tuple[str, dict[str, Any]]] = [(name, {name: None}) for name in required]
    mutations.append(("decision_ref", {"decision_ref": ""}))
    if expected == fd.EXTERNAL:
        mutations.append(("external_mode", {"scoring": {}}))
        mutations.append(("external_mode", {"scoring": {"external_mode": "sometime"}}))
    for number, (fragment, change) in enumerate(mutations):
        path = _write_doc(tmp_path, fd.document(fd.replace_row(rows, *triple, **change)), f"missing-{number}.yaml")
        _assert_rejected(mod, path, fragment, triple[2], lock=lock)


def test_disposition_none_alt_only_with_special_approval(tmp_path):
    """T-04（DP-3、DP-5）：``alt_coverage.kind: none`` 沒有特批標記 → 拒收；win-task-72h 形式（OD-113 特批）接受。

    特批標記為 ``alt_coverage.special_approval``（非空，點名擁有者裁決）；空字串不算特批。
    """
    mod = _disposition()
    lock = fd.load_lock()
    win_task = (fd.WINDOWS_L3, "windows", fd.WIN_TASK_CASE)
    approved_alt = {
        "kind": "none",
        "ref": "無（延後；1.0.0 後另案）",
        "special_approval": "OD-113；plan:1808 擁有者特批",
    }
    rows = fd.replace_row(
        fd.rows_for(lock), *win_task,
        **{**fd.na_both_fields(), "reason": "OD-113 長跑延到 1.0.0 之後", "alt_coverage": approved_alt,
           "decision_ref": "OD-113；plan:1808 擁有者特批"},
    )
    table = _load_table(mod, _write_doc(tmp_path, fd.document(rows), "win-task.yaml"), lock)
    assert fd.code_of(table.rows[win_task]) == fd.NA_BOTH
    assert fd.field(table.rows[win_task], "alt_coverage")["kind"] == "none"

    plain_none = {"kind": "none", "ref": "無"}
    for number, alt in enumerate((plain_none, {**approved_alt, "special_approval": ""})):
        mutated = fd.replace_row(rows, *win_task, alt_coverage=alt)
        _assert_rejected(mod, _write_doc(tmp_path, fd.document(mutated), f"win-task-{number}.yaml"),
                         fd.WIN_TASK_CASE, lock=lock)
    other = fd.replace_row(fd.rows_for(lock), *_PLAIN_FULL, **{**fd.na_both_fields(), "alt_coverage": plain_none})
    _assert_rejected(mod, _write_doc(tmp_path, fd.document(other), "other-none.yaml"), _PLAIN_FULL[2], lock=lock)


def test_disposition_change_requires_revision_advance(tmp_path):
    """T-05（DP-3）：內容改了、``approved_revision`` 沒前進 → 拒收；後退也拒收；前進則接受。

    檢查函式比較前後兩版位元組（``check_revision_advance(previous, current)``）。另把 repo 契約檔的
    ``approved_revision`` 與非 FULL 列釘在本測試：DP-3 規定處置檔改動須前進 revision 並同步更新本檔。
    """
    mod = _disposition()
    lock = fd.load_lock()
    base_rows = fd.rows_for(lock)
    previous = fd.dump(fd.document(base_rows, approved_revision=1))
    mod.check_revision_advance(previous, previous)

    changed = fd.replace_row(base_rows, *_PLAIN_FULL, **fd.na_a_fields())
    reworded = fd.replace_row(base_rows, fd.LINUX_L15, "linux", "sc30-quiet-mid-login-aborts", reason="改寫過的理由")
    for number, rows in enumerate((changed, reworded)):
        with pytest.raises(mod.DispositionError) as excinfo:
            mod.check_revision_advance(previous, fd.dump(fd.document(rows, approved_revision=1)))
        assert "approved_revision" in str(excinfo.value), number
    with pytest.raises(mod.DispositionError) as excinfo:
        mod.check_revision_advance(fd.dump(fd.document(changed, approved_revision=2)), previous)
    assert "approved_revision" in str(excinfo.value)
    mod.check_revision_advance(previous, fd.dump(fd.document(changed, approved_revision=2)))

    table = _load_table(mod, fd.CONTRACT_PATH, lock)
    assert table.approved_revision == 2
    actual = {key: fd.code_of(row) for key, row in table.rows.items() if fd.code_of(row) != fd.FULL}
    assert actual == _PINNED_NON_FULL


# ---------------------------------------------------------------- Stage 3 D-PR4：處置資料守門（擁有者裁決）
#
# 下列常數手寫自裁決（OD-123～OD-125 與 2026-12-19 第二批各項），不由契約檔推導：契約檔有任何一列偏離就失敗。
# 列鍵為（出口, 平台, 案）。

_LINUX_L15_GROUP = (fd.LINUX_L15, "linux")
_WINDOWS_L15_GROUP = (fd.WINDOWS_L15, "windows")
_WINDOWS_L2_GROUP = ("S3-L2-AB-WINDOWS", "windows")
_WINDOWS_L3_GROUP = (fd.WINDOWS_L3, "windows")


def _keys(group: tuple[str, str], *case_ids: str) -> set[tuple[str, str, str]]:
    return {(*group, case_id) for case_id in case_ids}


# OD-123：Windows gap 批次 24 列（L3 14、L2 8、L1.5 2），一律 NA_BOTH。
_OD123_BATCH = (
    _keys(_WINDOWS_L15_GROUP, "l15-exclusive-open", "l15-release-inflight")
    | _keys(
        _WINDOWS_L2_GROUP,
        "f10-creds-fixed-then-ready", "f10-release-aborts-inflight-command", "f10-release-drain-receipt",
        "f10-unresolved-creds-terminal", "f5-console-peer-gone-recycled", "f5-deferred-dropped-after-reboot",
        "f8-second-daemon-detected", "pt-quiet-ready",
    )
    | _keys(
        _WINDOWS_L3_GROUP,
        "p0-blog-clean", "p1-con-liveness", "p1-con-orphan", "p1-ho-cycle", "p1-ho-persist", "p1-hp-cycle",
        "p1-hp-reorder", "rm-live-cycle", "rm-live-orphan", "rm-topo-agent-pull", "rm-topo-direct",
        "rm-topo-dual-nat", "rm-topo-gwports", "rm-topo-nat-host",
    )
)
# OD-123：逐案 10 列暫記（3 列 NA_A、7 列 NA_BOTH），Windows 第一次實跑後逐列定案。
_OD123_TEMPORARY = {
    **dict.fromkeys(
        _keys(_WINDOWS_L2_GROUP, "f8-tty-holders-reported")
        | _keys(_WINDOWS_L3_GROUP, "p0-multiopen", "rm-live-e2e"),
        fd.NA_A,
    ),
    **dict.fromkeys(
        _keys(_WINDOWS_L3_GROUP, "p1-con-busy", "p1-con-softpreempt", "p1-rst-daemon")
        | _keys(
            _WINDOWS_L15_GROUP,
            "bc02-deferred-context-switch-clear", "bc02-normal-replay-53", "sc16-console-line-reject-log",
            "s24-mcu-rpc-shapes",
        ),
        fd.NA_BOTH,
    ),
}
# T-05 釘住的 repo 處置檔全部非 FULL 列（DP-3）：D-PR1 的 19 列，加上 D-PR4 依裁決改寫的列。
_PINNED_NON_FULL = {
    **{(row["exit"], row["platform"], row["case_id"]): row["disposition"] for row in fd.non_full_rows()},
    **dict.fromkeys(_OD123_BATCH, fd.NA_BOTH),
    **_OD123_TEMPORARY,
    # cargo 類 5 案與 ev-01（OD-31）：A 側不適用。
    **dict.fromkeys(
        _keys(
            _WINDOWS_L15_GROUP,
            "cap-windows-com--p7-event-fire", "cap-windows-com--p7-login-ready",
            "cap-windows-com--p7-quiet-banner-zero-tx", "s24-sup-wintask-runtime", "sc29-com0com-serial-console",
            "ev-01-spawn-handler",
        ),
        fd.NA_A,
    ),
    **dict.fromkeys(_keys(_WINDOWS_L15_GROUP, "l15-transport-disconnect", "sm-04-device-unplug"), fd.EXTERNAL),
    (*_WINDOWS_L3_GROUP, fd.WIN_TASK_CASE): fd.NA_BOTH,
    (*_LINUX_L15_GROUP, "s24-sup-systemd-runtime"): fd.VERDICT_ONLY,
    (*_LINUX_L15_GROUP, "s24-upd-guards"): fd.NA_A,
}


def test_disposition_data_matches_rulings():
    """D-PR4：repo 處置檔的資料逐項等於擁有者裁決。

    五種處置的列數；OD-123 批次 24 列與暫記 10 列的集合與處置碼（暫記列的 ``reason`` 須寫明「暫記」）；兩列
    EXTERNAL 的 ``external_mode``（OD-125）；OD-124 四案的處置、執行地點與受測物。
    """
    mod = _disposition()
    table = _load_table(mod, fd.CONTRACT_PATH)
    codes = {key: fd.code_of(row) for key, row in table.rows.items()}
    assert dict(collections.Counter(codes.values())) == {
        fd.FULL: 216, fd.NA_BOTH: 34, fd.NA_A: 19, fd.VERDICT_ONLY: 9, fd.EXTERNAL: 2}
    assert len(codes) == 280

    assert len(_OD123_BATCH) == 24 and len(_OD123_TEMPORARY) == 10
    od123 = {key: row for key, row in table.rows.items() if "OD-123" in (fd.field(row, "decision_ref") or "")}
    temporary = {key for key, row in od123.items() if "暫記" in (fd.field(row, "reason") or "")}
    assert temporary == set(_OD123_TEMPORARY)
    assert set(od123) - temporary == _OD123_BATCH
    assert {key: codes[key] for key in _OD123_BATCH} == dict.fromkeys(_OD123_BATCH, fd.NA_BOTH)
    assert {key: codes[key] for key in _OD123_TEMPORARY} == _OD123_TEMPORARY

    external = {key: fd.field(row, "external_mode") for key, row in table.rows.items() if codes[key] == fd.EXTERNAL}
    assert external == dict.fromkeys(
        _keys(_WINDOWS_L15_GROUP, "l15-transport-disconnect", "sm-04-device-unplug"), "post_release")

    od124 = {
        case_id: (codes[(*_LINUX_L15_GROUP, case_id)], table.rows[(*_LINUX_L15_GROUP, case_id)].location)
        for case_id in (
            "s24-sup-systemd-runtime", "s24-upd-guards", fd.ROLLBACK_CASE,
            "p7-latency-noise-control-latency-under-flood-with-events",
        )
    }
    assert od124 == {
        "s24-sup-systemd-runtime": (fd.VERDICT_ONLY, "EL-3"),
        "s24-upd-guards": (fd.NA_A, "EL-2"),
        fd.ROLLBACK_CASE: (fd.NA_A, "EL-2"),
        "p7-latency-noise-control-latency-under-flood-with-events": (fd.FULL, "EL-4"),
    }
    guards = table.rows[(*_LINUX_L15_GROUP, "s24-upd-guards")]
    assert dict(guards.artifact_under_test) == {"daemon": "release", "cli": "source_commit_build"}
    assert dict(table.rows[(*_LINUX_L15_GROUP, fd.ROLLBACK_CASE)].artifact_under_test) == {
        "daemon": "source_commit_build", "cli": "release"}
    # 另兩筆暫記：#44 等 ID-6 合併後改為 VERDICT_ONLY；wal 案 Windows 列等研究性執行定案。
    assert "暫記" in guards.reason and "ID-6" in guards.reason
    wal_windows = table.rows[(*_WINDOWS_L15_GROUP, fd.WAL_CASE)]
    assert "暫記" in wal_windows.reason and "NA_BOTH" in wal_windows.reason


# ---- D-PR4：coverage_map 多登記的節點須登記在處置列（DP-11；擁有者 12-19 第二批 Q6）

COVERAGE_MAP_PATH = ROOT / "contracts" / "coverage_map.yaml"
L1_LOCK_PATH = ROOT / "tests" / "acceptance" / "l1_required.lock.json"

# 手寫常數：Linux L1.5 出口中登記節點多於 ``source_ref`` 的 blackbox 案。防止下面的推導算錯時兩邊一起錯。
_A02_CASES = {
    "s24-flash-holder-gone", "s24-mcu-rpc-shapes", "s24-sup-systemd-runtime", "s24-upd-guards",
    "s24-upd-rollback-cross-stage",
}


def _a02_extra_from_coverage_map() -> dict[str, set[str]]:
    """Linux L1.5 出口的 blackbox 案中，coverage_map 多登記的節點：案 → L1 鎖 Linux 集合裡實際的 nodeid。

    判定器以 L1 結果的 ``nodes`` 鍵逐字比對，因此有參數化的節點要展開成各參數的 nodeid。
    """
    required = json.loads(REQUIRED_LOCK_PATH.read_bytes())["exits"][fd.LINUX_L15]["linux"]["case_ids"]
    cases = {case["case_id"]: case for case in yaml.safe_load(CASES_PATH.read_bytes())["cases"]}
    entries = yaml.safe_load(COVERAGE_MAP_PATH.read_bytes())["entries"]
    locked = {
        node
        for platforms in json.loads(L1_LOCK_PATH.read_bytes())["sets"].values()
        for node in platforms.get("linux", {}).get("nodeids", [])
    }
    result: dict[str, set[str]] = {}
    for case_id in required:
        case = cases[case_id]
        if case["suite"] != "contract-blackbox":
            continue
        for node in entries.get(f"case:{case_id}", {}).get("nodeids", []):
            if node == case["source_ref"]:
                continue
            # 處置表 schema 只收 pytest nodeid；出現其他形式的多出節點不得默默略過。
            assert not node.startswith("cargo:"), (case_id, node)
            expanded = {item for item in locked if item == node or item.startswith(f"{node}[")}
            assert expanded, f"L1 鎖的 Linux 集合沒有這個節點：{case_id} {node}"
            result.setdefault(case_id, set()).update(expanded)
    return result


def test_disposition_a02_extra_nodes_match_coverage_map():
    """D-PR4（DP-11）：處置表的 ``a02_extra_nodes`` 與 coverage_map 多登記的節點完全相等。

    漏列時判定器不要求該節點的同候選 PASS 證據，出口可能誤判 PASS；多列則要求 coverage_map 沒有登記的證據。
    比對涵蓋處置表的全部列：Linux L1.5 出口以外的列不得帶 ``a02_extra_nodes``。
    """
    expected = _a02_extra_from_coverage_map()
    assert set(expected) == _A02_CASES

    table = _load_table(_disposition(), fd.CONTRACT_PATH)
    actual = {
        key: set(fd.field(row, "a02_extra_nodes"))
        for key, row in table.rows.items() if fd.field(row, "a02_extra_nodes")
    }
    assert actual == {(*_LINUX_L15_GROUP, case_id): nodes for case_id, nodes in expected.items()}


# ---- T-17a：compare: none 情境的靜態守門（同時讀情境檔與處置檔；執行期 loader 不讀情境檔）


def _bridge_scenarios() -> dict[str, dict[str, Any]]:
    """cases.yaml 中以 func-test YAML 為 ``source_ref`` 的案：``{case_id: {"scenario", "invariants"}}``。"""
    out: dict[str, dict[str, Any]] = {}
    for case in yaml.safe_load(CASES_PATH.read_bytes())["cases"]:
        ref = str(case.get("source_ref") or "")
        if ref.startswith("func-test/") and ref.endswith(".yaml"):
            out[str(case["case_id"])] = {
                "scenario": yaml.safe_load((ROOT / ref).read_bytes()),
                "invariants": list(case.get("invariants") or []),
            }
    return out


def _compare_mode(scenario: Any) -> Any:
    bridge = scenario.get("bridge") if isinstance(scenario, dict) else None
    return bridge.get("compare") if isinstance(bridge, dict) else None


def _declared_invariants(entry: Mapping[str, Any]) -> set[str]:
    meta = (entry["scenario"].get("meta") or {}).get("scenario") or {}
    return set(meta.get("invariants") or []) | set(entry["invariants"])


def _compare_none_violations(rows: Mapping[tuple[str, str, str], Any], scenarios: Mapping[str, Any]) -> list[str]:
    """DP-9：``compare: none`` 情境只能是 VERDICT_ONLY 或 NA；宣告的 invariant 只准 ``insufficient_evidence_not_pass``。"""
    violations: list[str] = []
    for (exit_id, platform, case_id), row in sorted(rows.items()):
        entry = scenarios.get(case_id)
        if entry is None or _compare_mode(entry["scenario"]) != "none":
            continue
        code = fd.code_of(row)
        if code not in {fd.VERDICT_ONLY, fd.NA_A, fd.NA_BOTH}:
            violations.append(f"compare none scenario registered {code}: {exit_id} {platform} {case_id}")
        extra = sorted(_declared_invariants(entry) - {"insufficient_evidence_not_pass"})
        if extra:
            violations.append(f"compare none scenario declares other invariants: {exit_id} {platform} {case_id} {extra}")
    return violations


@pytest.mark.parametrize("variant", ["full_rejected", "vo_accepted", "extra_invariant_rejected"])
def test_compare_none_scenario_disposition_guard(variant):
    """T-17a（DP-9）：``compare: none`` 情境處置為 FULL → 拒收；VO 接受；VO 但另宣告其他 invariant → 拒收。

    以 repo 契約檔與 repo 情境檔執行：現況兩者合規（wal 在 Linux 為 NA_BOTH、Windows 為 VO），再各自注入違規。
    """
    mod = _disposition()
    table = _load_table(mod, fd.CONTRACT_PATH)
    rows = dict(table.rows)
    scenarios = _bridge_scenarios()
    assert sorted(case for case, entry in scenarios.items() if _compare_mode(entry["scenario"]) == "none") == [
        fd.WAL_CASE]
    wal_linux = (fd.LINUX_L15, "linux", fd.WAL_CASE)
    wal_windows = (fd.WINDOWS_L15, "windows", fd.WAL_CASE)
    assert _compare_none_violations(rows, scenarios) == []
    if variant == "full_rejected":
        for target in (wal_windows, wal_linux):
            violations = _compare_none_violations({**rows, target: {"disposition": fd.FULL}}, scenarios)
            assert violations == [f"compare none scenario registered FULL: {' '.join(target)}"]
    elif variant == "vo_accepted":
        assert fd.code_of(rows[wal_windows]) == fd.VERDICT_ONLY
        assert fd.code_of(rows[wal_linux]) == fd.NA_BOTH
        assert _compare_none_violations({**rows, wal_linux: {"disposition": fd.VERDICT_ONLY}}, scenarios) == []
    else:
        mutated = copy.deepcopy(scenarios)
        mutated[fd.WAL_CASE]["scenario"]["meta"]["scenario"]["invariants"].append("no_auto_resend")
        violations = _compare_none_violations(rows, mutated)
        assert f"compare none scenario declares other invariants: {' '.join(wal_windows)} ['no_auto_resend']" in (
            violations)


def test_source_built_daemon_forbids_full_or_vo(tmp_path):
    """T-41a（DP-12）：``artifact_under_test.daemon=source_commit_build`` 的列處置為 FULL 或 VO → 拒收（只允許 NA_A）。

    正向前提：#45 依 OD-124 為 NA_A 並登記 ``daemon=source_commit_build``、``EL-2``（合成檔與 repo 契約檔都是）。
    另一列登記 ``daemon=source_commit_build`` 卻為 FULL 也拒收（規則不限 #45）。
    """
    mod = _disposition()
    lock = fd.load_lock()
    rollback = (fd.LINUX_L15, "linux", fd.ROLLBACK_CASE)
    rows = fd.rows_for(lock)
    table = _load_table(mod, _write_doc(tmp_path, fd.document(rows), "accepted.yaml"), lock)
    assert fd.code_of(table.rows[rollback]) == fd.NA_A
    for code in (fd.FULL, fd.VERDICT_ONLY):
        mutated = fd.replace_row(rows, *rollback, disposition=code)
        _assert_rejected(mod, _write_doc(tmp_path, fd.document(mutated), f"rollback-{code}.yaml"),
                         "source_commit_build", fd.ROLLBACK_CASE, lock=lock)
    other = fd.replace_row(rows, *_PLAIN_FULL, artifact_under_test={"daemon": "source_commit_build", "cli": "release"})
    _assert_rejected(mod, _write_doc(tmp_path, fd.document(other), "other.yaml"),
                     "source_commit_build", _PLAIN_FULL[2], lock=lock)

    repo_row = _load_table(mod, fd.CONTRACT_PATH, lock).rows[rollback]
    assert fd.code_of(repo_row) == fd.NA_A
    assert fd.field(repo_row, "artifact_under_test")["daemon"] == "source_commit_build"
    assert fd.field(repo_row, "execution_location") == "EL-2"


# ---- T-50：rust_only marker 的處置守門（掃描方法比照 T-46：模組層 pytestmark、class 與函式 decorator）


def _mentions_rust_only(node: ast.AST) -> bool:
    return any(isinstance(item, ast.Attribute) and item.attr == "rust_only" for item in ast.walk(node))


def _block_marks_rust_only(body: list[ast.stmt]) -> bool:
    """區塊層（含 if／try／with 內）對 ``pytestmark`` 的指派、``+=`` 或 ``append``／``extend`` 帶 rust_only。"""
    for stmt in body:
        if isinstance(stmt, (ast.FunctionDef, ast.AsyncFunctionDef, ast.ClassDef)):
            continue
        targets: list[ast.expr] = []
        if isinstance(stmt, ast.Assign):
            targets = list(stmt.targets)
        elif isinstance(stmt, (ast.AugAssign, ast.AnnAssign)):
            targets = [stmt.target]
        if any(isinstance(target, ast.Name) and target.id == "pytestmark" for target in targets) and (
                _mentions_rust_only(stmt)):
            return True
        if isinstance(stmt, ast.Expr) and isinstance(stmt.value, ast.Call):
            func = stmt.value.func
            if (isinstance(func, ast.Attribute) and isinstance(func.value, ast.Name)
                    and func.value.id == "pytestmark" and _mentions_rust_only(stmt)):
                return True
        nested: list[ast.stmt] = []
        for name in ("body", "orelse", "finalbody"):
            nested.extend(item for item in getattr(stmt, name, []) or [] if isinstance(item, ast.stmt))
        for handler in getattr(stmt, "handlers", []) or []:
            nested.extend(handler.body)
        if nested and _block_marks_rust_only(nested):
            return True
    return False


def _rust_only_nodes(root: Path = CONTRACT_BLACKBOX_DIR) -> set[str]:
    nodes: set[str] = set()
    for path in sorted(root.rglob("test_*.py")):
        tree = ast.parse(path.read_text(encoding="utf-8"))
        rel = path.relative_to(ROOT).as_posix()
        module_marked = _block_marks_rust_only(tree.body)
        for stmt in tree.body:
            if isinstance(stmt, (ast.FunctionDef, ast.AsyncFunctionDef)) and stmt.name.startswith("test"):
                if module_marked or any(_mentions_rust_only(item) for item in stmt.decorator_list):
                    nodes.add(f"{rel}::{stmt.name}")
            elif isinstance(stmt, ast.ClassDef):
                class_marked = (module_marked or any(_mentions_rust_only(item) for item in stmt.decorator_list)
                                or _block_marks_rust_only(stmt.body))
                for item in stmt.body:
                    if isinstance(item, (ast.FunctionDef, ast.AsyncFunctionDef)) and item.name.startswith("test"):
                        if class_marked or any(_mentions_rust_only(dec) for dec in item.decorator_list):
                            nodes.add(f"{rel}::{stmt.name}::{item.name}")
    return nodes


def _rust_only_cases() -> set[str]:
    nodes = _rust_only_nodes()
    return {
        str(case["case_id"])
        for case in yaml.safe_load(CASES_PATH.read_bytes())["cases"]
        if str(case.get("source_ref") or "") in nodes
    }


def _rust_only_violations(rows: Mapping[tuple[str, str, str], Any], rust_only: set[str]) -> list[str]:
    return [
        f"rust_only case must be NA_A or NA_BOTH: {exit_id} {platform} {case_id} {fd.code_of(row)}"
        for (exit_id, platform, case_id), row in sorted(rows.items())
        if case_id in rust_only and fd.code_of(row) not in {fd.NA_A, fd.NA_BOTH}
    ]


def test_rust_only_marker_requires_na_disposition():
    """T-50（§2.③）：帶 ``rust_only`` marker 的案處置為 FULL 或 VO → 拒收；NA_A／NA_BOTH 接受。

    掃描須涵蓋已知三種寫法：函式 decorator、模組層 ``if`` 區塊內 ``pytestmark.append``（sc28）。
    以 repo 契約檔執行：現況合規，再逐案注入 FULL 與 VO。
    """
    mod = _disposition()
    rust_only = _rust_only_cases()
    assert set(fd.RUST_ONLY_CASES) <= rust_only
    rows = dict(_load_table(mod, fd.CONTRACT_PATH).rows)
    assert _rust_only_violations(rows, rust_only) == []
    for triple in sorted(key for key in rows if key[2] in rust_only):
        for code in (fd.FULL, fd.VERDICT_ONLY):
            assert _rust_only_violations({**rows, triple: {"disposition": code}}, rust_only) == [
                f"rust_only case must be NA_A or NA_BOTH: {' '.join(triple)} {code}"]
        assert _rust_only_violations({**rows, triple: {"disposition": fd.NA_BOTH}}, rust_only) == []


def test_execution_plan_partitions_by_side_and_location():
    """T-52（DP-10、EL-6）：對每個（出口, 平台, 側）逐一帶入各地點呼叫 ``execution_plan``。

    - 各地點交給引擎的集合互不相交；聯集等於該側應執行的列（A：FULL＋VO；B：FULL＋VO＋NA_A）；
    - NA 紀錄（``na_rows``：案 → 處置碼）只出現在預設地點 EL-1，恰為該側不交給引擎的列；
    - 登記 EL-2 的 ``s24-upd-guards``、``s24-upd-rollback-cross-stage`` 只在 EL-2 交給 B 側引擎，A 側 NA 紀錄在 EL-1；
    - 每份 plan 帶整檔 ``disposition_sha256``。
    與 §7.1 筆數的比對屬 D-PR4，本測試只驗上列性質。
    """
    mod = _disposition()
    lock = fd.load_lock()
    table = _load_table(mod, fd.CONTRACT_PATH, lock)
    assert table.sha256 == fd.sha256(fd.CONTRACT_PATH.read_bytes())
    seen_el2 = False
    for exit_id, platforms in sorted(lock["exits"].items()):
        for platform in sorted(platforms):
            codes = {case_id: fd.code_of(table.rows[(exit_id, platform, case_id)])
                     for case_id in platforms[platform]["case_ids"]}
            for side in fd.SIDES:
                expected_run = {case_id for case_id, code in codes.items() if code in fd.ENGINE_CODES[side]}
                expected_na = {case_id: code for case_id, code in codes.items() if code not in fd.ENGINE_CODES[side]}
                union: set[str] = set()
                for location in fd.LOCATIONS:
                    plan = mod.execution_plan(table, exit_id, platform, side, location)
                    run_ids = set(plan.run_ids)
                    assert plan.disposition_sha256 == table.sha256
                    assert not (run_ids & union), (exit_id, platform, side, location, sorted(run_ids & union))
                    union |= run_ids
                    if location == fd.DEFAULT_LOCATION:
                        assert dict(plan.na_rows) == expected_na, (exit_id, platform, side)
                    else:
                        assert dict(plan.na_rows) == {}, (exit_id, platform, side, location)
                    if (exit_id, platform, side, location) == (fd.LINUX_L15, "linux", "b", "EL-2"):
                        assert run_ids == {fd.ROLLBACK_CASE, "s24-upd-guards"}
                        seen_el2 = True
                    if (exit_id, platform, location) == (fd.LINUX_L15, "linux", fd.DEFAULT_LOCATION):
                        assert fd.ROLLBACK_CASE not in run_ids
                        if side == "a":
                            assert dict(plan.na_rows)[fd.ROLLBACK_CASE] == fd.NA_A
                assert union == expected_run, (exit_id, platform, side)
    assert seen_el2


_MALFORMED_FIELDS = (
    ("exit",), ("platform",), ("case_id",), ("disposition",), ("reason",), ("decision_ref",), ("provider",),
    ("execution_location",), ("alt_coverage", "kind"), ("alt_coverage", "ref"), ("alt_coverage", "special_approval"),
    ("scoring", "external_mode"), ("artifact_under_test", "daemon"), ("artifact_under_test", "cli"),
    ("a02_extra_nodes",),
)


@pytest.mark.parametrize("value", [[], {}, [[]], 1, True, None], ids=["list", "dict", "nested", "int", "bool", "null"])
@pytest.mark.parametrize("path", _MALFORMED_FIELDS, ids=[".".join(path) for path in _MALFORMED_FIELDS])
def test_disposition_malformed_field_is_controlled_rejection(path, value):
    """DP-2／DP-3（D-PR1 補審 STAGE3-96bf7d7-2）：任何欄位的型別不合（含 list／dict 這類不可雜湊的值）都以
    ``DispositionError`` 拒收整個檔，不得洩漏 ``TypeError`` 等未處理例外。"""
    disposition = importlib.import_module("tools.stage3.disposition")
    lock = fd.load_lock()
    rows = copy.deepcopy(fd.rows_for(lock))
    index = next(i for i, row in enumerate(rows) if row["disposition"] == "NA_BOTH")
    row = rows[index]
    row.setdefault("artifact_under_test", {"daemon": "release", "cli": "release"})
    if path[0] == "scoring":
        row.update(disposition="EXTERNAL", execution_location="bench-linux", scoring={"external_mode": "post_release"})
    target = row
    for name in path[:-1]:
        target = target[name]
    target[path[-1]] = copy.deepcopy(value)
    data = fd.dump(fd.document(rows))
    with pytest.raises(disposition.DispositionError):
        disposition.parse_disposition(data, lock=lock)
