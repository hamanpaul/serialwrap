"""Stage 3 N1b-1a：repo 規則檔 ``l15_case_scope`` 與 T1 必要案例鎖的一致性（design-newwork §3.4 V-6c、§3.6、§3.8）。"""

from __future__ import annotations

import json
from pathlib import Path

import pytest

pytestmark = [pytest.mark.core_portable, pytest.mark.memory_only]

import yaml

from tools.stage3.required_cases import required_for_exit


ROOT = Path(__file__).resolve().parents[1]
RULES_PATH = ROOT / "contracts" / "ab_normalization.yaml"
REQUIRED_LOCK_PATH = ROOT / "tests" / "acceptance" / "stage3_required_cases.lock.json"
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
    # V-6c：l15_case_scope 的每一份清單（verdict_only、not_applicable.a_side、not_applicable.both_sides；
    # verdict_only_observed 依編排者裁定 2026-12-12 第 1 項延到 N1b-2，存在時一併檢查）的每一案，都必須屬於至少一個
    # S3-L15-RELEASE-AB-* 的必要集合；清單是擁有者具名裁決，不得有鎖外的案名。
    rules = yaml.safe_load(RULES_PATH.read_bytes())
    scope = rules.get("l15_case_scope")
    assert isinstance(scope, dict), "contracts/ab_normalization.yaml 必須帶 l15_case_scope（N1b-1a）"
    lists = {
        "verdict_only": scope.get("verdict_only"),
        "not_applicable.a_side": (scope.get("not_applicable") or {}).get("a_side"),
        "not_applicable.both_sides": (scope.get("not_applicable") or {}).get("both_sides"),
    }
    for name, cases in lists.items():
        assert isinstance(cases, list) and cases, f"{name} 必須是非空清單"
        assert all(isinstance(case, str) for case in cases), name
    if "verdict_only_observed" in scope:
        # 設計 §3.4.1、§6.4：初始可為空，內容由擁有者逐案裁決加入（N1b-2）；存在時同樣只能列鎖內案名。
        observed = scope["verdict_only_observed"]
        assert isinstance(observed, list) and all(isinstance(case, str) for case in observed)
        lists["verdict_only_observed"] = observed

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
