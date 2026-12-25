"""issue 432（serialwrap_regression 遷移 testpilot-core 1.0 / SDK 2.0）與 N1/N2/N3/N5 單測。

不直接 import testpilot；真實載入 testpilot 1.0.0 與 Stage 3 L2 CLI 對照見 ``tests_testpilot/test_testpilot_plugins.py``。
"""
from __future__ import annotations

import json
import sys
from pathlib import Path
from types import SimpleNamespace

import pytest

REPO_ROOT = Path(__file__).resolve().parents[1]
if str(REPO_ROOT / "regression") not in sys.path:
    sys.path.insert(0, str(REPO_ROOT / "regression"))

from realhw import harness as rh  # noqa: E402
from serialwrap_regression import core, harness as reg_harness  # noqa: E402
from serialwrap_regression.reporter import RegressionReporter  # noqa: E402

pytestmark = [pytest.mark.core_portable, pytest.mark.memory_only]

CFG = {
    "boards": [{"com": "COM0", "alias": "dut", "serial": "S0", "platform": "prpl"}],
    "serialwrap_exe": "/opt/bin/serialwrap",
    "allow_destructive": False,
    "tmux_prefix": "swreg",
    "timeouts": {"ready_wait_s": 1, "boot_wait_s": 1, "cmd_timeout_s": 1},
}


def _case(cid: str, *, family: str = "F1", destructive: bool = False, requires: tuple[str, ...] = ()) -> reg_harness.Case:
    return reg_harness.Case(
        id=cid,
        family=family,
        title=f"title-{cid}",
        run=lambda _ctx: rh.CaseResult("PASS"),
        issues=("#155",),
        destructive=destructive,
        requires=requires,
    )


def test_n1_partition_default_excludes_unlocked_destructive_and_explicit_raises():
    """N1：預設執行排除未解鎖破壞性案例（未執行：破壞性未解鎖）；--case 點名未解鎖破壞性案例必須丟出例外。"""
    cases = core.build_case_dicts(
        [
            _case("f1-ok", family="F1"),
            _case("f9-reboot", family="F9", destructive=True),
            _case("f5-fe", family="F5", requires=("human_frontend",)),
        ],
        CFG,
    )
    missing = {"human_frontend": "cap_missing:human_frontend"}

    # 預設執行（allow_destructive=False）
    selected, excluded = core.partition_for_run(cases, set(), allow_destructive=False, missing_caps=missing)
    assert [c["id"] for c in selected] == ["f1-ok"]
    by_id = {row["id"]: row for row in excluded}
    assert by_id["f9-reboot"]["kind"] == "destructive_locked"
    assert "未執行：破壞性未解鎖" in by_id["f9-reboot"]["reason"]
    assert by_id["f9-reboot"]["reason_code"] == "destructive_gated"
    assert by_id["f5-fe"]["kind"] == "env_unsupported"
    assert by_id["f5-fe"]["reason"] == "環境不支援：human_frontend"
    assert by_id["f5-fe"]["reason_code"] == "cap_missing:human_frontend"

    # --case 顯式點名未解鎖破壞性案例 → 必須丟出 DestructiveLockedError，絕不回傳 PASS
    with pytest.raises(core.DestructiveLockedError, match="f9-reboot"):
        core.partition_for_run(cases, {"f1-ok", "f9-reboot"}, allow_destructive=False, missing_caps=missing)

    # allow_destructive=True 時 --case 點名破壞性案例允許執行
    sel_unlocked, exc_unlocked = core.partition_for_run(
        cases, {"f1-ok", "f9-reboot"}, allow_destructive=True, missing_caps=missing
    )
    assert [c["id"] for c in sel_unlocked] == ["f1-ok", "f9-reboot"]
    assert exc_unlocked == []


def test_regression_failure_spec_maps_all_categories():
    """432：PASS→None，三種 category→FailTest/FailEnv/FailConfig，SKIP→FailEnv。"""
    assert core.failure_spec({"verdict": "PASS"}) is None
    assert core.failure_spec({"verdict": "FAIL", "category": "test", "reason_code": "t", "reason": "r"}) == ("FailTest", "r", "t")
    assert core.failure_spec({"verdict": "FAIL", "category": "environment", "reason_code": "e", "reason": "r"}) == ("FailEnv", "r", "e")
    assert core.failure_spec({"verdict": "FAIL", "category": "configuration", "reason_code": "c", "reason": "r"}) == ("FailConfig", "r", "c")
    assert core.failure_spec({"verdict": "FAIL", "category": "", "reason_code": "u", "reason": "r"}) == ("FailTest", "r", "u")
    assert core.failure_spec({"verdict": "SKIP", "category": "", "reason_code": "s", "reason": "r"}) == ("FailEnv", "r", "s")


def test_regression_reporter_n3_summary_and_no_fw_ver(tmp_path: Path):
    """432＋N3：regression reporter 不含 fw_ver、輸出五類總結，五類加總不符即拋 SummaryCountMismatchError。"""
    report_dir = tmp_path / "rep"
    artifact_dir = tmp_path / "art"
    plugin = SimpleNamespace(
        run_results=[("f1-limits-queryable", rh.CaseResult("PASS"))],
        excluded_cases=[
            {"id": "f9-reboot-autoboot-unmolested", "kind": "destructive_locked", "reason": "未執行：破壞性未解鎖", "reason_code": "destructive_gated"},
            {"id": "f5-deferred-bytes-flushed", "kind": "env_unsupported", "reason": "環境不支援：human_frontend", "reason_code": "cap_missing:human_frontend"},
        ],
        expected_total=3,
        run_meta={"version": "serialwrap 0.5.3", "git": "abc1234", "tiers": "regression", "started_at": "261224-000000"},
        ctx=SimpleNamespace(report_dir=report_dir),
        resolved_exe="/nonexistent/serialwrap",
        _load_cfg=lambda: dict(CFG),
    )
    run_result = SimpleNamespace(
        run_id="r1",
        status="ok",
        artifact_dir=artifact_dir,
        artifacts={"regression_meta": dict(plugin.run_meta), "excluded": list(plugin.excluded_cases), "expected_total": 3},
        cases=[],
    )
    RegressionReporter(plugin=plugin).build_reports(run_result)
    data = json.loads((report_dir / "report.json").read_text(encoding="utf-8"))
    md = (report_dir / "report.md").read_text(encoding="utf-8")
    assert "fw_ver" not in data["meta"]
    assert data["summary"] == {
        "total": 3,
        "passed": 1,
        "failed": 0,
        "env_unsupported": 1,
        "destructive_locked": 1,
        "runtime_skipped": 0,
    }
    assert "## 未執行：破壞性未解鎖" in md
    assert "## 未執行：環境不支援" in md

    bad_result = SimpleNamespace(
        run_id="r2",
        status="ok",
        artifact_dir=tmp_path / "art-bad",
        artifacts={"regression_meta": dict(plugin.run_meta), "excluded": list(plugin.excluded_cases), "expected_total": 10},
        cases=[],
    )
    with pytest.raises(rh.SummaryCountMismatchError):
        RegressionReporter(plugin=plugin).build_reports(bad_result)


def test_e6a6562_7_write_all_excluded_report_does_not_swallow_unexpected_errors(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
):
    """V053-e6a6562-7：_write_all_excluded_report 只捕捉 SummaryCountMismatchError，不得用 except Exception 吞掉其他錯誤。"""
    import types

    fake_api = types.ModuleType("testpilot.api")
    fake_api.PluginBase = object
    fake_api.PreparedRun = SimpleNamespace
    fake_api.fail = lambda *a, **k: False
    fake_tp = types.ModuleType("testpilot")
    fake_tp.api = fake_api
    monkeypatch.setitem(sys.modules, "testpilot", fake_tp)
    monkeypatch.setitem(sys.modules, "testpilot.api", fake_api)
    sys.modules.pop("serialwrap_regression.plugin", None)

    from serialwrap_regression.plugin import Plugin  # noqa: PLC0415

    plugin = Plugin()
    plugin.run_meta = {"started_at": "261224-000000"}
    plugin.excluded_cases = []
    plugin.expected_total = 0
    plugin.ctx = SimpleNamespace(report_dir=tmp_path / "rep")
    ctx_stub = SimpleNamespace(run_id="r-exc", artifact_dir=tmp_path / "art")

    # 1) 非預期錯誤（例如磁碟寫入失敗 OSError）不得被靜默吞掉
    monkeypatch.setattr(
        plugin,
        "create_reporter",
        lambda: SimpleNamespace(build_reports=lambda _run: (_ for _ in ()).throw(OSError("disk full"))),
    )
    with pytest.raises(OSError, match="disk full"):
        plugin._write_all_excluded_report(ctx_stub)

    # 2) SummaryCountMismatchError 仍交由 _check_summary_counts() 處理
    monkeypatch.setattr(
        plugin,
        "create_reporter",
        lambda: SimpleNamespace(
            build_reports=lambda _run: (_ for _ in ()).throw(rh.SummaryCountMismatchError("mismatch"))
        ),
    )
    plugin._write_all_excluded_report(ctx_stub)

