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
    return mod.load_disposition(path, lock=fd.load_lock() if lock is None else lock, case_runners=fd.case_runners())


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
    assert table.approved_revision == 4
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
# T-05 釘住的 repo 處置檔全部非 FULL 列（DP-3）：D-PR1 的 19 列，加上 D-PR4 依裁決改寫的列與 D-PR3 翻轉的 s24-upd-guards。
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
    (*_LINUX_L15_GROUP, "s24-upd-guards"): fd.VERDICT_ONLY,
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
        fd.FULL: 216, fd.NA_BOTH: 34, fd.NA_A: 18, fd.VERDICT_ONLY: 10, fd.EXTERNAL: 2}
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
        "s24-upd-guards": (fd.VERDICT_ONLY, "EL-2"),
        fd.ROLLBACK_CASE: (fd.NA_A, "EL-2"),
        "p7-latency-noise-control-latency-under-flood-with-events": (fd.FULL, "EL-4"),
    }
    guards = table.rows[(*_LINUX_L15_GROUP, "s24-upd-guards")]
    assert dict(guards.artifact_under_test) == {"daemon": "release", "cli": "source_commit_build"}
    assert dict(table.rows[(*_LINUX_L15_GROUP, fd.ROLLBACK_CASE)].artifact_under_test) == {
        "daemon": "source_commit_build", "cli": "release"}
    # #44 的前提 ID-6 已由 D-PR3 交付，不再是暫記；另一筆暫記是 wal 案的 Windows 列，等研究性執行定案。
    assert "暫記" not in guards.reason and "ID-6" in guards.reason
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
    - 登記 EL-2 的 ``s24-upd-guards``（VERDICT_ONLY）只在 EL-2 交給兩側引擎；``s24-upd-rollback-cross-stage``（NA_A）
      只在 EL-2 交給 B 側引擎，A 側 NA 紀錄在 EL-1；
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
                    if (exit_id, platform, location) == (fd.LINUX_L15, "linux", "EL-2"):
                        assert run_ids == {"s24-upd-guards"} | ({fd.ROLLBACK_CASE} if side == "b" else set())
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


# ---------------------------------------------------------------- Stage 3 D-PR3（Stage 3 機制設計 r4 §2.③ ID-6、ID-7）


def test_disposition_upd_guards_flipped_to_verdict_only():
    """C-3（OD-124）：ID-6 交付後 ``s24-upd-guards``（Linux L1.5）由暫記的 NA_A 翻成 VERDICT_ONLY。

    ``approved_revision`` 前進為 3；受測物不變（cli 仍為 source_commit_build）；整表分布同步；A、B 兩側都在 EL-2
    交給引擎，A 側不再有 NA 紀錄。``s24-upd-rollback-cross-stage`` 不受影響（仍為 NA_A）。
    """
    mod = _disposition()
    table = _load_table(mod, fd.CONTRACT_PATH)
    row = table.rows[(*_LINUX_L15_GROUP, "s24-upd-guards")]
    assert fd.code_of(row) == fd.VERDICT_ONLY
    assert row.location == "EL-2"
    assert dict(row.artifact_under_test) == {"daemon": "release", "cli": "source_commit_build"}
    assert "OD-124" in row.decision_ref and "暫記" not in row.reason
    assert table.approved_revision == 4
    assert dict(collections.Counter(fd.code_of(item) for item in table.rows.values())) == {
        fd.FULL: 216, fd.NA_BOTH: 34, fd.NA_A: 18, fd.VERDICT_ONLY: 10, fd.EXTERNAL: 2}

    plans = {
        (side, location): mod.execution_plan(table, *_LINUX_L15_GROUP, side, location)
        for side in fd.SIDES for location in ("EL-1", "EL-2")
    }
    assert set(plans[("a", "EL-2")].run_ids) == {"s24-upd-guards"}
    assert set(plans[("b", "EL-2")].run_ids) == {"s24-upd-guards", fd.ROLLBACK_CASE}
    for side in fd.SIDES:
        assert "s24-upd-guards" not in plans[(side, "EL-1")].na_rows
    assert plans[("a", "EL-1")].na_rows[fd.ROLLBACK_CASE] == fd.NA_A


# ---- T-43b：role="auxiliary" 的宣告點白名單

# 手寫自設計 ID-6：目前唯一可宣告輔助 daemon 的呼叫點（經 bb_l15.update_bundles）。
_AUXILIARY_CALL_SITES = {"tests/contract_blackbox/prepare_v051_ci_thin_bundles.py::verify_bundle"}
_AUXILIARY = "auxiliary"
_TREE_CACHE: dict[str, tuple[str, ast.Module]] = {}


def _parsed(rel: str, text: str) -> ast.Module:
    cached = _TREE_CACHE.get(rel)
    if cached is None or cached[0] != text:
        cached = (text, ast.parse(text))
        _TREE_CACHE[rel] = cached
    return cached[1]


def _python_sources(*roots: str) -> dict[str, str]:
    """repo 內各根目錄的全部 .py：相對路徑 → 原始碼。違規注入一律改這份記憶體內的複本，不寫檔。"""
    return {
        path.relative_to(ROOT).as_posix(): path.read_text(encoding="utf-8")
        for root in roots for path in sorted((ROOT / root).rglob("*.py"))
    }


def _is_aux_constant(node: ast.AST) -> bool:
    return isinstance(node, ast.Constant) and node.value == _AUXILIARY


def _auxiliary_names(trees: Mapping[str, ast.Module]) -> set[str]:
    """各模組層以字面 ``"auxiliary"`` 定義的常數名稱；引用它們與直接寫字面同樣算宣告。"""
    return {
        target.id
        for tree in trees.values() for stmt in tree.body
        if isinstance(stmt, (ast.Assign, ast.AnnAssign)) and stmt.value is not None and _is_aux_constant(stmt.value)
        for target in (stmt.targets if isinstance(stmt, ast.Assign) else [stmt.target]) if isinstance(target, ast.Name)
    }


def _auxiliary_declarations(sources: Mapping[str, str]) -> set[str]:
    """宣告輔助 daemon 的呼叫點 ``<檔>::<函式>``（模組層為 ``<module>``）。

    不綁定 role 的傳遞方式（keyword、環境變數、dict 都算）：函式內出現字面 ``"auxiliary"`` 或引用同值常數即為宣告；
    只有兩處不算：比較運算式中被比較的 role 值本身（harness 判斷 role 用；運算元內的呼叫、keyword 等照常掃描），以及
    型別註記。模組層的字面在測試檔與 conftest 算宣告，在其他模組視為常數定義；但綁到 keyword、dict 的鍵或下標的值
    （``role="auxiliary"``、``{"SW_…": "auxiliary"}``）不論層級都算宣告。``role=`` 帶入既非字面、也不是轉傳 ``role``
    的值同樣算宣告，不能藉間接取值繞過。
    """
    trees = {rel: _parsed(rel, text) for rel, text in sources.items()}
    names = _auxiliary_names(trees)
    found: set[str] = set()

    def is_aux_value(node: ast.AST) -> bool:
        return (_is_aux_constant(node) or (isinstance(node, ast.Name) and node.id in names)
                or (isinstance(node, ast.Attribute) and node.attr in names))

    def visit_operand(node: ast.AST, rel: str, owner: str | None) -> None:
        """比較的運算元：只略過 role 值本身（含列舉的元素），其餘子節點照常掃描。"""
        if isinstance(node, (ast.Tuple, ast.List, ast.Set)):
            for item in node.elts:
                visit_operand(item, rel, owner)
        elif not is_aux_value(node):
            visit(node, rel, owner)
        elif isinstance(node, ast.Attribute):
            visit(node.value, rel, owner)

    def visit(node: ast.AST, rel: str, owner: str | None) -> None:
        if isinstance(node, ast.Compare):
            for operand in (node.left, *node.comparators):
                visit_operand(operand, rel, owner)
            return
        here = f"{rel}::{owner or '<module>'}"
        entry = Path(rel).name.startswith("test_") or Path(rel).name == "conftest.py"
        if _is_aux_constant(node) and (owner is not None or entry):
            found.add(here)
        bound: list[ast.AST] = []
        if isinstance(node, ast.Dict):
            bound = node.values
        elif isinstance(node, ast.keyword) or (
                isinstance(node, ast.Assign) and any(isinstance(target, ast.Subscript) for target in node.targets)):
            bound = [node.value]
        if any(is_aux_value(value) for value in bound):
            found.add(here)
        if owner is not None and (
                (isinstance(node, ast.Name) and isinstance(node.ctx, ast.Load) and node.id in names)
                or (isinstance(node, ast.Attribute) and node.attr in names)):
            found.add(here)
        if isinstance(node, ast.keyword) and node.arg == "role":
            value = node.value
            forwarded = (isinstance(value, ast.Name) and value.id == "role") or (
                isinstance(value, ast.Attribute) and value.attr == "role")
            if not isinstance(value, ast.Constant) and not forwarded:
                found.add(here)
        for name, child in ast.iter_fields(node):
            if name in {"annotation", "returns"}:
                continue
            for item in child if isinstance(child, list) else [child]:
                if isinstance(item, ast.AST):
                    inner = item.name if owner is None and isinstance(
                        item, (ast.FunctionDef, ast.AsyncFunctionDef)) else owner
                    visit(item, rel, inner)

    for rel, tree in trees.items():
        visit(tree, rel, None)
    return found


def test_auxiliary_role_call_sites_whitelisted():
    """T-43b（ID-6）：宣告 ``role="auxiliary"`` 的呼叫點恰為白名單；白名單外的宣告一律拒收。

    先在真實原始碼的記憶體複本注入白名單外的宣告（keyword、環境變數、測試檔模組層常數），確認都抓得到。
    """
    sources = _python_sources("tests/contract_blackbox", "scripts/rust")
    rollback = "tests/contract_blackbox/test_s24_update_rollback.py"
    fixtures = "tests/contract_blackbox/p8_fixtures.py"
    injected = {
        (rollback, "_d3_keyword"): "\n\ndef _d3_keyword(root):\n    return start_daemon(root, role=\"auxiliary\")\n",
        (fixtures, "_d3_environment"): "\n\ndef _d3_environment(env):\n    env[\"SW_D3_ROLE\"] = \"auxiliary\"\n",
        (rollback, "_d3_constant"): ("\n\n_D3_ROLE = \"auxiliary\"\n\n\ndef _d3_constant(root):\n"
                                     "    return start_daemon(root, role=_D3_ROLE)\n"),
        (rollback, "_d3_indirect"): "\n\ndef _d3_indirect(root, kind):\n    return start_daemon(root, role=kind)\n",
        # 宣告包在比較運算式裡：左側、右側、容器元素與屬性的來源都要掃到。
        (rollback, "_d3_compared_keyword"): (
            "\n\ndef _d3_compared_keyword(root):\n    assert start_daemon(root, role=\"auxiliary\") is not None\n"),
        (rollback, "_d3_compared_right"): (
            "\n\ndef _d3_compared_right(root):\n    assert None is not start_daemon(root, role=\"auxiliary\")\n"),
        (rollback, "_d3_compared_element"): (
            "\n\ndef _d3_compared_element(root, seen):\n"
            "    assert seen not in (None, start_daemon(root, role=\"auxiliary\"))\n"),
        (rollback, "_d3_compared_attribute"): (
            "\n\n_D3_ROLE = \"auxiliary\"\n\n\ndef _d3_compared_attribute(root):\n"
            "    assert start_daemon(root, role=\"auxiliary\")._D3_ROLE != 0\n"),
        (fixtures, "_d3_compared_environment"): (
            "\n\ndef _d3_compared_environment(cmd, env):\n"
            "    assert subprocess.run(cmd, env={**env, \"SW_D3_ROLE\": \"auxiliary\"}).returncode == 0\n"),
        (rollback, "_d3_compared_constant"): (
            "\n\n_D3_ROLE = \"auxiliary\"\n\n\ndef _d3_compared_constant(cmd, env):\n"
            "    assert subprocess.run(cmd, env={**env, \"SW_D3_ROLE\": _D3_ROLE}).returncode == 0\n"),
        (rollback, "_d3_compared_indirect"): (
            "\n\ndef _d3_compared_indirect(root, kind):\n    assert start_daemon(root, role=kind) is not None\n"),
        # 非測試模組的模組層：宣告不能藉「模組層是常數定義」略過。
        (fixtures, "<module>"): "\n\n_D3_ENV = {\"SW_D3_ROLE\": \"auxiliary\"}\n",
        ("tests/contract_blackbox/bb_daemon.py", "<module>"): (
            "\n\n_D3_DAEMON = start_daemon(None, role=\"auxiliary\")\n"),
        ("tests/contract_blackbox/bb_l15.py", "<module>"): "\n\nos.environ[\"SW_D3_ROLE\"] = \"auxiliary\"\n",
    }
    baseline = _auxiliary_declarations(sources)
    for (rel, function), text in injected.items():
        declared = _auxiliary_declarations({**sources, rel: sources[rel] + text})
        assert f"{rel}::{function}" in declared - _AUXILIARY_CALL_SITES, function
        assert baseline <= declared
    # harness 判斷 role 的寫法不是宣告：與字面、同值常數或列舉比較，以及模組層的常數與列舉定義。
    harmless = ("\n\n_D3_AUX = \"auxiliary\"\n_D3_ROLES = (\"under_test\", \"auxiliary\")\n"
                "\n\ndef _d3_compare(role, row):\n"
                "    if role not in (\"under_test\", \"auxiliary\") or role not in _D3_ROLES:\n"
                "        raise ValueError(role)\n"
                "    return role == \"auxiliary\" or role == _D3_AUX or row[\"role\"] in {_D3_AUX}\n")
    assert _auxiliary_declarations({**sources, fixtures: sources[fixtures] + harmless}) == baseline

    assert baseline - _AUXILIARY_CALL_SITES == set(), "白名單外宣告了輔助 daemon"
    assert baseline == _AUXILIARY_CALL_SITES, "verify_bundle 啟動版本 probe 的 daemon 必須宣告為輔助 daemon"


# ---- T-46：以 CLI label 分支的受測節點白名單

# 白名單資料檔（紅燈段假設的位置與格式，列入 SPEC-GAPS）：``{schema_version: 1, branches: [{case_id, via, sites,
# branches_on, reason}]}``；檔案不存在視為空白名單。
BRANCH_WHITELIST_PATH = CONTRACT_BLACKBOX_DIR / "stage3_label_branches.yaml"
_BRANCH_WHITELIST_KEYS = {"case_id", "via", "sites", "branches_on", "reason"}
# 手寫自設計 ID-7：A 側會執行、且分支的確實是 CLI 行為（rc）的三案。以 daemon 行為分支的案必須改用
# ``daemon_is_rust()``，不能靠登記放行，所以不在此列。
_CLI_BRANCH_CASES = {
    "p7-quiet-reconfirm-attach-during-quiet-zero-tx": 1,
    "p7-quiet-reconfirm-attached-bootloader-probe-sets-stuck": 1,
    "sc34-attach-recover-last-error-field": 2,
}
_LABEL_CALLS = {"is_rust", "ab_label"}
_FUNCTIONS = (ast.FunctionDef, ast.AsyncFunctionDef)


def _label_sites(node: ast.AST) -> int:
    """``is_rust()``／``ab_label()`` 呼叫與字面 ``SERIALWRAP_AB_LABEL`` 的出現次數。"""
    count = 0
    for item in ast.walk(node):
        if isinstance(item, ast.Call):
            func = item.func
            name = func.id if isinstance(func, ast.Name) else getattr(func, "attr", None)
            count += name in _LABEL_CALLS
        elif isinstance(item, ast.Constant):
            count += item.value == "SERIALWRAP_AB_LABEL"
    return count


def _helper_sites(functions: Mapping[str, ast.AST], start: ast.AST, seen: set[str]) -> int:
    """同模組 helper（遞移）內的分支數；跨模組 helper 不在範圍內（設計寫明的已知限制）。"""
    called = {item.func.id for item in ast.walk(start)
              if isinstance(item, ast.Call) and isinstance(item.func, ast.Name)}
    count = 0
    for name in sorted((called & set(functions)) - seen):
        if name in seen:
            continue
        seen.add(name)
        count += _label_sites(functions[name]) + _helper_sites(functions, functions[name], seen)
    return count


def _fixture_requests(node: Any) -> list[str]:
    """函式參數與 ``usefixtures("…")`` decorator 要求的 fixture 名稱。"""
    names = [arg.arg for arg in node.args.args]
    for decorator in node.decorator_list:
        if isinstance(decorator, ast.Call) and getattr(decorator.func, "attr", None) == "usefixtures":
            names += [arg.value for arg in decorator.args if isinstance(arg, ast.Constant)]
    return names


class _LabelBranchScan:
    """與處置表產生器 ``ab_branch_scan`` 相同的掃描：受測函式本體、同模組 helper（遞移）、同樹 fixture（遞迴）、rust_only。"""

    def __init__(self, sources: Mapping[str, str]) -> None:
        self.trees = {rel: _parsed(rel, text) for rel, text in sources.items()}
        self.functions = {
            rel: {stmt.name: stmt for stmt in tree.body if isinstance(stmt, _FUNCTIONS)}
            for rel, tree in self.trees.items()
        }
        self.fixtures: dict[str, list[tuple[str, Any]]] = collections.defaultdict(list)
        for rel, tree in self.trees.items():
            for node in ast.walk(tree):
                if isinstance(node, _FUNCTIONS) and any("fixture" in ast.unparse(dec) for dec in node.decorator_list):
                    self.fixtures[node.name].append((rel, node))

    def hits(self, source_ref: str) -> dict[str, int]:
        """``{via: 分支數}``；via 為 body、helper、fixture、marker。"""
        rel, *scopes = source_ref.split("[", 1)[0].split("::")
        tree = self.trees[rel]
        body: list[ast.stmt] = tree.body
        marked = _block_marks_rust_only(tree.body)
        target: Any = None
        for name in scopes:
            target = next(stmt for stmt in body
                          if isinstance(stmt, (*_FUNCTIONS, ast.ClassDef)) and stmt.name == name)
            body = target.body
            marked = marked or any(_mentions_rust_only(dec) for dec in target.decorator_list) or (
                isinstance(target, ast.ClassDef) and _block_marks_rust_only(target.body))
        found = {
            "body": _label_sites(target),
            "helper": _helper_sites(self.functions[rel], target, {target.name}),
            "fixture": 0,
            "marker": int(marked),
        }
        pending, seen = _fixture_requests(target), set()
        while pending:
            name = pending.pop()
            if name in seen:
                continue
            seen.add(name)
            for owner, node in self.fixtures.get(name, []):
                found["fixture"] += _label_sites(node) + _helper_sites(self.functions[owner], node, {node.name})
                pending.extend(_fixture_requests(node))
        return {via: count for via, count in found.items() if count}


def _branch_whitelist() -> list[dict[str, Any]]:
    if not BRANCH_WHITELIST_PATH.is_file():
        return []
    document = yaml.safe_load(BRANCH_WHITELIST_PATH.read_bytes())
    assert set(document) == {"schema_version", "branches"} and document["schema_version"] == 1
    for entry in document["branches"]:
        assert set(entry) == _BRANCH_WHITELIST_KEYS, entry
        assert isinstance(entry["reason"], str) and entry["reason"].strip(), entry
    return document["branches"]


def _label_branch_violations(refs: Mapping[str, str], codes: Mapping[str, set[str]], scan: _LabelBranchScan,
                             whitelist: list[dict[str, Any]]) -> list[str]:
    """A 側會執行（任一 L1.5 出口為 FULL 或 VERDICT_ONLY）的案，其 label 分支須逐項登記為 cli，且數目相符。"""
    executed = {case_id for case_id in refs if codes[case_id] & {fd.FULL, fd.VERDICT_ONLY}}
    actual = {(case_id, via): count for case_id in executed for via, count in scan.hits(refs[case_id]).items()}
    registered = {(entry["case_id"], entry["via"]): entry for entry in whitelist}
    problems = [f"whitelist entry duplicated: {len(whitelist) - len(registered)}"] if (
        len(registered) != len(whitelist)) else []
    for key, count in sorted(actual.items()):
        entry = registered.get(key)
        if entry is None:
            problems.append(f"unregistered label branch: {' '.join(key)}")
        elif entry["branches_on"] != "cli":
            problems.append(f"daemon branch must use daemon_is_rust(): {' '.join(key)}")
        elif entry["sites"] != count:
            problems.append(f"label branch count differs: {' '.join(key)}")
    problems.extend(f"stale whitelist entry: {' '.join(key)}" for key in sorted(set(registered) - set(actual)))
    return problems


def _insert_in_function(text: str, function: str, line: str, *, before_def: bool = False) -> str:
    """在模組層函式 ``function`` 的本體開頭（或 def 之前）插入一行原始碼。"""
    node = next(stmt for stmt in ast.parse(text).body if isinstance(stmt, _FUNCTIONS) and stmt.name == function)
    at = min([node.lineno, *(dec.lineno for dec in node.decorator_list)]) if before_def else node.body[0].lineno
    lines = text.split("\n")
    indent = "" if before_def else " " * node.body[0].col_offset
    return "\n".join([*lines[:at - 1], indent + line, *lines[at - 1:]])


def _injected_branch(via: str, rel: str, function: str, sources: Mapping[str, str]) -> list[dict[str, str]]:
    """在真實原始碼的記憶體複本注入一種未登記的分支；每種寫法各一份覆寫。"""
    text = sources[rel]
    conftest = "tests/contract_blackbox/conftest.py"
    if via == "body":
        return [{rel: _insert_in_function(text, function, line)}
                for line in ("is_rust()", "bb_harness.ab_label()", 'os.environ.get("SERIALWRAP_AB_LABEL")')]
    if via == "helper":
        helpers = ("\n\ndef _d3_inner():\n    return is_rust()\n\n\ndef _d3_outer():\n    return _d3_inner()\n")
        return [{rel: _insert_in_function(text, function, "_d3_outer()") + helpers}]
    if via == "fixture":
        chain = ("\n\n@pytest.fixture\ndef _d3_base():\n    return is_rust()\n\n\n"
                 "@pytest.fixture\ndef _d3_top(_d3_base):\n    return _d3_base\n")
        requested = _insert_in_function(text, function, '@pytest.mark.usefixtures("_d3_top")', before_def=True)
        return [{rel: requested + chain},
                {conftest: _insert_in_function(sources[conftest], "p7", "is_rust()")}]
    assert via == "marker"
    return [{rel: _insert_in_function(text, function, "@pytest.mark.rust_only", before_def=True)},
            {rel: text + "\n\nif True:\n    pytestmark.append(pytest.mark.rust_only)\n"}]


@pytest.mark.parametrize("via", ["body", "helper", "fixture", "marker"])
def test_stage3_scope_is_rust_branches_registered(via):
    """T-46（ID-7）：A 側會執行（FULL 或 VERDICT_ONLY）的 blackbox 受測節點以 CLI label 分支，必須登記在白名單。

    1. 對真實原始碼的記憶體複本注入各種寫法的 ``via`` 類分支：未登記 → 拒收；登記為 cli → 接受；登記為 daemon →
       拒收（daemon 行為的分支要改用 ``daemon_is_rust()``）；該案改為 NA_A → 不在範圍。
    2. 真實原始碼：沒有未登記、過時或數目不符的項目，登記的恰為三個 CLI rc 案。
    """
    sources = _python_sources("tests/contract_blackbox")
    table = _load_table(_disposition(), fd.CONTRACT_PATH)
    refs = {str(case["case_id"]): str(case["source_ref"])
            for case in yaml.safe_load(CASES_PATH.read_bytes())["cases"] if case.get("suite") == "contract-blackbox"}
    codes: dict[str, set[str]] = collections.defaultdict(set)
    for (exit_id, _platform, case_id), row in table.rows.items():
        if exit_id.startswith(_EXIT_PREFIX) and case_id in refs:
            codes[case_id].add(fd.code_of(row))
    refs = {case_id: refs[case_id] for case_id in codes}
    scan = _LabelBranchScan(sources)

    target = "p7-login-creds-fixed-then-attach-ready"
    rel, function = refs[target].split("::")
    assert codes[target] == {fd.FULL} and scan.hits(refs[target]) == {}
    only, full, not_run = {target: refs[target]}, {target: {fd.FULL}}, {target: {fd.NA_A}}
    for overrides in _injected_branch(via, rel, function, sources):
        injected = _LabelBranchScan({**sources, **overrides})
        assert set(injected.hits(refs[target])) == {via}
        entry = {"case_id": target, "via": via, "sites": 1, "branches_on": "cli", "reason": "替身"}
        assert _label_branch_violations(only, full, injected, []) == [f"unregistered label branch: {target} {via}"]
        assert _label_branch_violations(only, full, injected, [entry]) == []
        assert _label_branch_violations(only, full, injected, [{**entry, "branches_on": "daemon"}]) == [
            f"daemon branch must use daemon_is_rust(): {target} {via}"]
        assert _label_branch_violations(only, not_run, injected, []) == []
        assert _label_branch_violations(only, full, scan, [entry]) == [f"stale whitelist entry: {target} {via}"]
    # 掃描器抓得到 repo 現有、因 NA_A 而不在範圍內的分支（s24-upd-rollback-cross-stage 的同模組 helper、rust_only 案）。
    assert "helper" in scan.hits(refs[fd.ROLLBACK_CASE])
    assert all("marker" in scan.hits(refs[case_id]) for case_id in fd.RUST_ONLY_CASES)

    whitelist = _branch_whitelist()
    assert _label_branch_violations(refs, codes, scan, whitelist) == []
    assert {entry["case_id"]: entry["sites"] for entry in whitelist} == _CLI_BRANCH_CASES


# ---------------------------------------------------------------- Stage 3 N-03：處置列 ``daemonless``（案例處置設計 §ID-4）
#
# 設計 ID-4：已執行的案若沒有任何 daemon 身分列就記 ``daemon identity missing``；例外只有處置表標 ``daemonless: true``
# 的案。欄位只收布林 true、必須同時有 reason 與 decision_ref，只限會執行的處置（FULL／VERDICT_ONLY）與 contract-blackbox
# 產生端的案。本段只驗載入器；哪些案登記由擁有者裁決，不屬本段，所以一律用合成處置檔。
#
# 新屬性（``row.daemonless``、``case_runners`` 參數）一律在測試函式內才存取，這樣實作前只有各測試各自紅燈。

_DAEMONLESS_BB = (fd.LINUX_L15, "linux", "p7-login-creds-fixed-then-attach-ready")        # contract-blackbox、FULL
_DAEMONLESS_VO = (fd.LINUX_L15, "linux", "s24-flash-baud-mirror")                         # contract-blackbox、VERDICT_ONLY
_DAEMONLESS_BRIDGE = (fd.LINUX_L15, "linux", "co-01-line-buffering")                      # func-test（bridge）
_DAEMONLESS_FIELDS = {"daemonless": True, "reason": "測試不啟動 daemon（合成列）", "decision_ref": "合成裁決（紅燈測試）"}


def _runners() -> dict[str, str]:
    return _disposition().runner_by_case(CASES_PATH)


def _daemonless_rows(*changes: tuple[tuple[str, str, str], Mapping[str, Any]]) -> list[dict[str, Any]]:
    rows = fd.rows_for(fd.load_lock())
    for triple, fields in changes:
        rows = fd.replace_row(rows, *triple, **fields)
    return rows


def _parse_daemonless(rows: list[dict[str, Any]], *, runners: Mapping[str, str] | None = None) -> Any:
    mod = _disposition()
    return mod.parse_disposition(fd.dump(fd.document(rows)), lock=fd.load_lock(), case_runners=runners)


def test_daemonless_accepted_on_executed_blackbox_rows():
    """N-03：FULL 與 VERDICT_ONLY 的 contract-blackbox 列可標 ``daemonless: true``；讀出為 ``row.daemonless``。

    其餘列（含沒有這個欄位的 FULL 列）一律為 False；標記不改變處置碼。
    """
    vo = {**fd.vo_fields(), **_DAEMONLESS_FIELDS}
    table = _parse_daemonless(
        _daemonless_rows((_DAEMONLESS_BB, _DAEMONLESS_FIELDS), (_DAEMONLESS_VO, vo)), runners=_runners())
    flagged = {key for key, row in table.rows.items() if row.daemonless is True}
    assert flagged == {_DAEMONLESS_BB, _DAEMONLESS_VO}
    assert fd.code_of(table.rows[_DAEMONLESS_BB]) == fd.FULL
    assert fd.code_of(table.rows[_DAEMONLESS_VO]) == fd.VERDICT_ONLY
    assert all(row.daemonless is False for key, row in table.rows.items() if key not in flagged)


@pytest.mark.parametrize("value", [False, "true", "yes", "", 1, 0, 1.0, None, [], {}, [True]],
                         ids=["false", "str-true", "str-yes", "empty", "int-1", "int-0", "float", "null", "list",
                              "dict", "list-true"])
def test_daemonless_rejects_anything_but_boolean_true(value):
    """N-03：``daemonless`` 只收布林 ``true``；``false``、字串、``1``、空值與容器一律拒收整個檔，訊息點名欄位與案。"""
    mod = _disposition()
    rows = _daemonless_rows((_DAEMONLESS_BB, _DAEMONLESS_FIELDS))
    # replace_row 會把值為 None 的鍵刪掉，所以直接寫入（null 要真的出現在檔裡）。
    rows[fd.find(rows, *_DAEMONLESS_BB)]["daemonless"] = value
    with pytest.raises(mod.DispositionError) as excinfo:
        _parse_daemonless(rows, runners=_runners())
    message = str(excinfo.value)
    assert "daemonless" in message and _DAEMONLESS_BB[2] in message, message


@pytest.mark.parametrize("missing", [("reason",), ("decision_ref",), ("reason", "decision_ref")],
                         ids=["no-reason", "no-decision-ref", "neither"])
@pytest.mark.parametrize("blank", [False, True], ids=["absent", "blank"])
def test_daemonless_requires_reason_and_decision_ref(missing, blank):
    """N-03：``daemonless`` 必須同時有非空的 ``reason`` 與 ``decision_ref``；缺一或空白都拒收。

    FULL 列平常不必填這兩欄，所以守門不能只靠既有的「非 FULL 列必填」。
    """
    mod = _disposition()
    fields = dict(_DAEMONLESS_FIELDS)
    for name in missing:
        if blank:
            fields[name] = "  "
        else:
            fields.pop(name)
    rows = _daemonless_rows((_DAEMONLESS_BB, fields))
    assert rows[fd.find(rows, *_DAEMONLESS_BB)]["disposition"] == fd.FULL
    with pytest.raises(mod.DispositionError) as excinfo:
        _parse_daemonless(rows, runners=_runners())
    message = str(excinfo.value)
    assert _DAEMONLESS_BB[2] in message and any(name in message for name in missing), message


@pytest.mark.parametrize("code", [fd.NA_A, fd.NA_BOTH, fd.EXTERNAL])
def test_daemonless_rejected_on_dispositions_that_do_not_run(code):
    """N-03：只允許會執行的處置（FULL＝完整比較、VERDICT_ONLY＝只比通過與否）；NA_A、NA_BOTH、EXTERNAL 拒收。

    同一列不帶 ``daemonless`` 時處置本身合法（正向前提），所以拒收只能來自 ``daemonless``。
    """
    mod = _disposition()
    triple = _DAEMONLESS_VO
    fields = (fd.external_fields(mode="post_release") if code == fd.EXTERNAL else fd.FIELDS_BY_CODE[code]())
    _parse_daemonless(_daemonless_rows((triple, fields)), runners=_runners())
    with pytest.raises(mod.DispositionError) as excinfo:
        _parse_daemonless(_daemonless_rows((triple, {**fields, **_DAEMONLESS_FIELDS})), runners=_runners())
    message = str(excinfo.value)
    assert "daemonless" in message and triple[2] in message, message


def test_daemonless_rejected_outside_contract_blackbox():
    """N-03：只限 contract-blackbox 產生端的案。bridge 案、查不到 runner 的案、沒有提供 runner 對應時一律拒收。"""
    mod = _disposition()
    rows = _daemonless_rows((_DAEMONLESS_BRIDGE, _DAEMONLESS_FIELDS))
    runners = _runners()
    assert runners[_DAEMONLESS_BRIDGE[2]] == "bridge" and runners[_DAEMONLESS_BB[2]] == "contract-blackbox"
    unknown = {key: value for key, value in runners.items() if key != _DAEMONLESS_BB[2]}
    variants = (
        ("bridge", rows, runners),
        ("unknown-case", _daemonless_rows((_DAEMONLESS_BB, _DAEMONLESS_FIELDS)), unknown),
        ("no-runner-map", _daemonless_rows((_DAEMONLESS_BB, _DAEMONLESS_FIELDS)), None),
        ("regression", _daemonless_rows((_DAEMONLESS_BB, _DAEMONLESS_FIELDS)),
         {**runners, _DAEMONLESS_BB[2]: "regression"}),
    )
    for label, variant_rows, variant_runners in variants:
        with pytest.raises(mod.DispositionError) as excinfo:
            _parse_daemonless(variant_rows, runners=variant_runners)
        message = str(excinfo.value)
        assert "daemonless" in message and "contract-blackbox" in message, (label, message)
    # 正向前提：同一份處置檔、contract-blackbox 案 + 完整 runner 對應 → 接受。
    assert _parse_daemonless(_daemonless_rows((_DAEMONLESS_BB, _DAEMONLESS_FIELDS)), runners=runners)


# 擁有者 2026-12-23 裁決登記的 daemonless 列；手寫，不由契約檔推導。
_OFFICIAL_DAEMONLESS = {
    ("S3-L15-RELEASE-AB-LINUX", "linux", "s24-xfer-no-retry-side-effect"),
    ("S3-L15-RELEASE-AB-WINDOWS", "windows", "s24-xfer-no-retry-side-effect"),
}


def test_official_disposition_registers_only_ruled_daemonless_rows():
    """N-03 守門：正式處置表的 ``daemonless`` 列恰為擁有者裁決的兩列，處置仍是完整比較。

    - 多登記或少登記任何一列都失敗：這個標記會免除「必須有身分列」，不得隨案自行增加；
    - 沒有帶 runner 對應（``case_runners``）時拒收整個檔（fail closed）；
    - 各列處置碼與原始 YAML 逐列相等。
    """
    mod = _disposition()
    lock = fd.load_lock()
    raw = DISPOSITION_PATH.read_bytes()
    document = yaml.safe_load(raw)
    with pytest.raises(mod.DispositionError) as excinfo:
        mod.load_disposition(DISPOSITION_PATH, lock=lock)
    assert "case_runners" in str(excinfo.value)
    table = mod.load_disposition(DISPOSITION_PATH, lock=lock, case_runners=_runners())
    assert table.approved_revision == document["approved_revision"] == 4
    assert {key for key, row in table.rows.items() if row.daemonless} == _OFFICIAL_DAEMONLESS
    assert {(row["exit"], row["platform"], row["case_id"]) for row in document["rows"] if "daemonless" in row} == (
        _OFFICIAL_DAEMONLESS)
    for key in _OFFICIAL_DAEMONLESS:
        row = table.rows[key]
        assert fd.code_of(row) == fd.FULL and row.reason and "2026-12-23" in row.decision_ref
    assert {key: row.disposition for key, row in table.rows.items()} == {
        (row["exit"], row["platform"], row["case_id"]): row["disposition"] for row in document["rows"]}
    with_runners = mod.parse_disposition(raw, lock=lock, case_runners=_runners())
    assert dict(with_runners.rows) == dict(table.rows) and with_runners.sha256 == table.sha256


SYSTEMD_TEST = ROOT / "tests" / "contract_blackbox" / "test_s24_supervision_systemd.py"


def _called_names(node: ast.AST) -> list[str]:
    names = []
    for item in ast.walk(node):
        if isinstance(item, ast.Call):
            func = item.func
            names.append(func.id if isinstance(func, ast.Name) else getattr(func, "attr", ""))
    return names


def test_systemd_supervision_case_records_daemon_identity():
    """N-03：``s24-sup-systemd-runtime`` 以 ``systemd-run`` 起真的 daemon，必須像其他啟動入口一樣記一列身分。

    靜態核對（此測試本身不得實跑，只讀原始碼）：fixture ``transient_unit`` 的 ``start()`` 在
    ``wait_until(... health.ping ...)`` 之後呼叫 ``record_daemon_identity(_main_pid(name))``，且該函式取自 ``bb_harness``。
    不標 ``daemonless``：這一案確實有 daemon，缺的是身分列。
    """
    tree = ast.parse(SYSTEMD_TEST.read_text(encoding="utf-8"))
    imported = {alias.name for node in ast.walk(tree) if isinstance(node, ast.ImportFrom) and node.module == "bb_harness"
                for alias in node.names}
    assert "record_daemon_identity" in imported
    fixture = next(node for node in ast.walk(tree) if isinstance(node, ast.FunctionDef) and node.name == "transient_unit")
    start = next(node for node in ast.walk(fixture) if isinstance(node, ast.FunctionDef) and node.name == "start")
    order = [name for stmt in start.body for name in _called_names(stmt)]
    assert "wait_until" in order and "record_daemon_identity" in order, order
    assert order.index("record_daemon_identity") > order.index("wait_until"), "身分列要在 health.ping 通過之後才記"
    calls = [node for node in ast.walk(start) if isinstance(node, ast.Call)
             and getattr(node.func, "id", None) == "record_daemon_identity"]
    assert len(calls) == 1
    (argument,) = calls[0].args
    assert isinstance(argument, ast.Call) and getattr(argument.func, "id", None) == "_main_pid"
    assert [getattr(item, "id", None) for item in argument.args] == ["name"]
