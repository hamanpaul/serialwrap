"""issue 244：拆分規格時保留原子區段與新增情境的適用前提。"""
from __future__ import annotations

from pathlib import Path
import re

import pytest

pytestmark = [pytest.mark.core_portable, pytest.mark.memory_only]

REPO = Path(__file__).resolve().parents[1]
INTERACTIVE = REPO / "openspec/specs/session-interactive/spec.md"
LIFECYCLE = REPO / "openspec/changes/minicom-console-lifecycle-robustness/specs/session-interactive/spec.md"


def _requirements(path: Path) -> list[str]:
    return re.split(r"(?m)^### Requirement: ", path.read_text(encoding="utf-8"))[1:]


def _scenario(path: Path, title: str) -> str:
    text = path.read_text(encoding="utf-8")
    return re.split(r"(?m)^#{2,4} ", text.split(f"#### Scenario: {title}\n", 1)[1])[0]


def test_recovery_stash_and_agent_grant_share_one_atomic_requirement():
    """V053-732dca7-1：清空 human ID 與登記 agent 不得分成兩次鎖。"""
    requirement = next(r for r in _requirements(INTERACTIVE) if "1. 將該 human lease" in r)
    for step in (
        "1. 將該 human lease",
        "2. 將 `session.interactive_session_id` 設為 None。",
        "3. 呼叫 `bridge.suspend_interactive()`",
        "4. 開出新的 agent recovery lease",
    ):
        assert step in requirement
    assert "具體步驟（在 `_lock` 內以原子方式執行）：" in requirement
    assert "ATTACHED + bootloader" in requirement
    assert '`_refresh_interactive_locked(session)` 回非 None 且 owner 以 `"human:"` 開頭' in requirement
    scenario = _scenario(INTERACTIVE, "human stash 後建立 recovery agent lease")
    assert "在 `_lock` 內以原子方式執行" in scenario
    assert all(step in scenario for step in ("1. 將該 human lease", "4. 開出新的 agent recovery lease"))


def test_recovery_close_none_result_requires_no_previous_human_lease():
    """V053-732dca7-2：有效 human stash 的 close 結果應恢復 human ID。"""
    scenario = _scenario(INTERACTIVE, "close path 移除 recovery lease")
    before_then, result = scenario.split("- **THEN**", 1)
    assert "`_refresh_interactive_locked` 回 None（無既有 lease）" in before_then
    assert "開 recovery lease 當下" in before_then
    assert "`session.interactive_session_id` 設為 None" in result
    restored = _scenario(INTERACTIVE, "close recovery flushes deferred buffer and restores human lease")
    assert "stashed human lease 仍未 expire、human 仍 console-attached" in restored
    assert "`session.interactive_session_id` 指向 human lease" in restored


def test_missing_session_scenario_does_not_add_recovering_rejection():
    """V053-732dca7-4：歷史狀態清單保留，但不製成相反的新驗收。"""
    scenario = _scenario(INTERACTIVE, "opt-in 拒絕缺失 bridge 與其他 state")
    before_then, result = scenario.split("- **THEN**", 1)
    assert "`allow_attached == True`" in before_then
    assert "`session is None`" in before_then
    assert "或" not in before_then
    assert "RECOVERING" not in scenario
    assert "SESSION_NOT_READY" in result

def test_peer_scan_scope_is_periodic_self_heal_and_reaper():
    """V053-732dca7-3：鎖外掃描規則不擴張到 recovery close。"""
    requirement = next(r for r in _requirements(LIFECYCLE) if r.startswith("peer-liveness SHALL"))
    body = requirement.split("#### Scenario:", 1)[0]
    scenario = _scenario(LIFECYCLE, "peer 掃描在兩鎖外共用")
    for scope in (body, scenario.split("- **THEN**", 1)[0]):
        assert "週期 self-heal 與 reaper" in scope
        assert "週期 readiness tick" in scope
        assert "ownership" in scope
    assert "在**兩個鎖之外**單獨計算" in body
    assert "與 reaper 共用同一次 `/proc` 掃描" in scenario
