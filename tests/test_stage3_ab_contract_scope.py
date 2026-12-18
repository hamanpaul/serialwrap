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
