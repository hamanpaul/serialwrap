"""issue 431（serialwrap_reliability 遷移 testpilot-core 1.0 / SDK 2.0）與 N2/N3/N4/N5、5b177e9-2/-3 單測。

不直接 import testpilot（可在無 testpilot 的標準 pytest 環境執行）；真實載入 testpilot 1.0.0 的端對端測試
見 ``tests_testpilot/test_testpilot_plugins.py``。
"""
from __future__ import annotations

import json
import sys
from pathlib import Path
from types import SimpleNamespace
from typing import Any

import pytest
import yaml

REPO_ROOT = Path(__file__).resolve().parents[1]
if str(REPO_ROOT / "reliability") not in sys.path:
    sys.path.insert(0, str(REPO_ROOT / "reliability"))

from realhw import harness  # noqa: E402
from serialwrap_reliability import core, testbed_loader  # noqa: E402
from serialwrap_reliability.reporter import ReliabilityReporter  # noqa: E402

pytestmark = [pytest.mark.core_portable, pytest.mark.memory_only]


CFG = {
    "boards": [
        {"com": "COM0", "alias": "dut", "serial": "S0", "busid": "8-1", "platform": "prpl"},
    ],
    "tmux_prefix": "realhw",
    "usbipd_exe": "",
    "timeouts": {"ready_wait_s": 1, "reboot_wait_s": 1},
    "longrun": {"snapshot_interval_s": 300, "agent_workers": 4},
    "duration_s": 300,
}


def _case(cid: str, *, tier: str = "p0", destructive: bool = False, requires: tuple[str, ...] = ()) -> harness.Case:
    return harness.Case(
        id=cid,
        tier=tier,
        title=f"title-{cid}",
        run=lambda _ctx: harness.CaseResult("PASS"),
        destructive=destructive,
        requires=requires,
    )


def test_5b177e9_3_run_cases_reason_and_code_pick_same_capability(tmp_path: Path):
    """5b177e9-3：同時缺其他能力與 second_board 時，reason 與 reason_code 必須取同一個能力。"""
    case = _case("two-board-and-fe", tier="p1", requires=("human_frontend", "second_board"))
    ctx = harness.Ctx(cfg={}, report_dir=tmp_path, case_dir=tmp_path, sw=None, tmux=None, usbipd=None, systemd=None)
    missing = {
        "human_frontend": "cap_missing:human_frontend",
        "second_board": "env_unsupported:second_board",
    }
    (_cid, result), = harness.run_cases([case], ctx, boards=[], missing_caps=missing)
    assert result.verdict == "SKIP"
    assert "環境不支援：需要兩塊板" in result.reason
    assert result.reason_code == "env_unsupported:second_board"


def test_5b177e9_2_testbed_to_cfg_rejects_missing_reliability_section():
    """5b177e9-2：把 regression 格式（缺 serialwrap_reliability 區段）交給 reliability 必須明確拒絕。"""
    regression_flat_yaml = {
        "serialwrap_exe": "/opt/sw/bin/serialwrap",
        "endpoint": "/tmp/side.sock",
        "allow_destructive": False,
        "boards": [{"com": "COM0", "alias": "dut"}],
    }
    with pytest.raises(ValueError, match="serialwrap_reliability"):
        testbed_loader.testbed_to_cfg(regression_flat_yaml)


def test_n2_partition_for_run_excludes_missing_caps_and_default_destructive():
    """N2：prepare_run 事先排除缺能力案例（環境不支援：<能力>）與預設未解鎖破壞性案例（未執行：破壞性未解鎖）。"""
    cases = core.build_case_dicts(
        [
            _case("p0-ok"),
            _case("p1-dest", tier="p1", destructive=True),
            _case("rm-docker", tier="remote", requires=("docker",)),
            _case("p1-two", tier="p1", requires=("human_frontend", "second_board")),
        ],
        CFG,
    )
    missing = {
        "docker": "docker_unavailable",
        "human_frontend": "cap_missing:human_frontend",
        "second_board": "env_unsupported:second_board",
    }
    selected, excluded = core.partition_for_run(cases, set(), missing_caps=missing)
    assert [c["id"] for c in selected] == ["p0-ok"]
    by_id = {row["id"]: row for row in excluded}
    assert by_id["p1-dest"]["kind"] == "destructive_locked"
    assert "破壞性未解鎖" in by_id["p1-dest"]["reason"]
    assert by_id["rm-docker"]["kind"] == "env_unsupported"
    assert by_id["rm-docker"]["reason"] == "環境不支援：docker"
    assert by_id["rm-docker"]["reason_code"] == "docker_unavailable"
    assert by_id["p1-two"]["kind"] == "env_unsupported"
    assert by_id["p1-two"]["reason"] == "環境不支援：需要兩塊板"
    assert by_id["p1-two"]["reason_code"] == "env_unsupported:second_board"

    # 顯式 --case 點名破壞性案例（未缺能力）時允許執行
    sel_explicit, exc_explicit = core.partition_for_run(cases, {"p1-dest", "rm-docker"}, missing_caps=missing)
    assert [c["id"] for c in sel_explicit] == ["p1-dest"]
    assert [row["id"] for row in exc_explicit] == ["rm-docker"]


def test_n3_build_run_summary_counts_five_buckets_and_rejects_mismatch():
    """N3：五類分開計數；加總不等於案例總數時必須拋出 SummaryCountMismatchError。"""
    results = [
        ("c-pass", harness.CaseResult("PASS")),
        ("c-fail", harness.CaseResult("FAIL", reason="boom", category="test", reason_code="x")),
        ("c-rskip", harness.CaseResult("SKIP", reason="缺 base64", category="environment", reason_code="base64_missing")),
    ]
    excluded = [
        {"id": "c-env", "kind": "env_unsupported", "reason": "環境不支援：docker", "reason_code": "docker_unavailable"},
        {"id": "c-dest", "kind": "destructive_locked", "reason": "未執行：破壞性未解鎖", "reason_code": "destructive_gated"},
    ]
    summary = harness.build_run_summary(results, excluded, total_cases=5)
    assert summary == {
        "total": 5,
        "passed": 1,
        "failed": 1,
        "env_unsupported": 1,
        "destructive_locked": 1,
        "runtime_skipped": 1,
    }

    with pytest.raises(harness.SummaryCountMismatchError):
        harness.build_run_summary(results, excluded, total_cases=6)

    with pytest.raises(harness.SummaryCountMismatchError):
        harness.build_run_summary(results, excluded + [{"id": "c-pass", "kind": "env_unsupported", "reason": "x", "reason_code": "y"}], total_cases=6)


def test_n3_reporter_fails_on_summary_mismatch_and_drops_fw_ver(tmp_path: Path):
    """N3＋431：reporter 寫出五類總結、不含 fw_ver；五類加總與 expected_total 不符時失敗。"""
    report_dir = tmp_path / "rep"
    artifact_dir = tmp_path / "art"
    plugin = SimpleNamespace(
        run_results=[
            ("p0-doctor", harness.CaseResult("PASS")),
            ("p1-cmd-file", harness.CaseResult("SKIP", reason="缺 base64", category="environment", reason_code="base64_missing")),
        ],
        excluded_cases=[
            {"id": "rm-topo-direct", "kind": "env_unsupported", "reason": "環境不支援：docker", "reason_code": "docker_unavailable"},
            {"id": "p1-rst-daemon", "kind": "destructive_locked", "reason": "未執行：破壞性未解鎖", "reason_code": "destructive_gated"},
        ],
        expected_total=4,
        run_meta={"version": "serialwrap 0.5.3", "git": "abc1234", "tiers": "plugin", "started_at": "261224-000000"},
        ctx=SimpleNamespace(report_dir=report_dir),
    )
    run_result = SimpleNamespace(
        run_id="20261224T000000000000",
        status="ok",
        artifact_dir=artifact_dir,
        artifacts={"realhw_meta": dict(plugin.run_meta), "excluded": list(plugin.excluded_cases), "expected_total": 4},
        cases=[],
    )
    ReliabilityReporter(plugin=plugin).build_reports(run_result)
    data = json.loads((report_dir / "report.json").read_text(encoding="utf-8"))
    md = (report_dir / "report.md").read_text(encoding="utf-8")
    assert "fw_ver" not in data["meta"]
    assert data["summary"] == {
        "total": 4,
        "passed": 1,
        "failed": 0,
        "env_unsupported": 1,
        "destructive_locked": 1,
        "runtime_skipped": 1,
    }
    for phrase in ("通過 1", "失敗 0", "環境不支援 1", "破壞性未解鎖 1", "執行中略過 1", "環境不支援：docker", "未執行：破壞性未解鎖"):
        assert phrase in md

    # 加總不符 → 拋 SummaryCountMismatchError
    bad_result = SimpleNamespace(
        run_id="bad",
        status="ok",
        artifact_dir=tmp_path / "art-bad",
        artifacts={"realhw_meta": dict(plugin.run_meta), "excluded": list(plugin.excluded_cases), "expected_total": 99},
        cases=[],
    )
    with pytest.raises(harness.SummaryCountMismatchError):
        ReliabilityReporter(plugin=plugin).build_reports(bad_result)


def test_failure_spec_maps_empty_category_to_inconclusive():
    """431：沒有 category 的 FAIL 必須明確對應 Inconclusive，不得落成 FailTest。"""
    assert core.failure_spec({"verdict": "PASS"}) is None
    assert core.failure_spec({"verdict": "FAIL", "category": "test", "reason_code": "m", "reason": "r"}) == ("FailTest", "r", "m")
    assert core.failure_spec({"verdict": "FAIL", "category": "environment", "reason_code": "e", "reason": "r"}) == ("FailEnv", "r", "e")
    assert core.failure_spec({"verdict": "FAIL", "category": "configuration", "reason_code": "c", "reason": "r"}) == ("FailConfig", "r", "c")
    assert core.failure_spec({"verdict": "FAIL", "category": "", "reason_code": "uncaught_exception", "reason": "boom"}) == (
        "Inconclusive",
        "boom",
        "uncaught_exception",
    )
    assert core.failure_spec({"verdict": "SKIP", "category": "", "reason_code": "base64_missing", "reason": "缺"}) == (
        "FailEnv",
        "缺",
        "base64_missing",
    )


def test_e6a6562_3_reconcile_appends_core_failed_case_missing_from_plugin_results():
    """V053-e6a6562-3：core 判失敗但 plugin.run_results 沒有該案列時，reconcile 必須補回 FAIL 列。"""
    run_result = SimpleNamespace(
        cases=[
            SimpleNamespace(
                case_id="c-pass",
                retry=SimpleNamespace(verdict=True, abort_run=False, diagnostic_status="Pass", comment="", failure_snapshot=None),
            ),
            SimpleNamespace(
                case_id="c-missing-fail",
                retry=SimpleNamespace(
                    verdict=False,
                    abort_run=False,
                    diagnostic_status="Inconclusive",
                    comment="execute_step 未產出 realhw 結果",
                    failure_snapshot={"reason_code": "adapter_no_result"},
                ),
            ),
        ]
    )
    reconciled = harness.reconcile_results_with_run(
        [("c-pass", harness.CaseResult("PASS"))],
        run_result,
    )
    by_id = dict(reconciled)
    assert list(by_id) == ["c-pass", "c-missing-fail"]
    assert by_id["c-pass"].verdict == "PASS"
    assert by_id["c-missing-fail"].verdict == "FAIL"
    assert by_id["c-missing-fail"].reason_code == "adapter_no_result"
    assert by_id["c-missing-fail"].category == ""


def test_e6a6562_4_reliability_discover_cases_tolerates_regression_stage3_testbed(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
):
    """V053-e6a6562-4：只設 SW_STAGE3_TESTBED=<regression 格式> 時，discover_cases 不噴 traceback；_load_cfg 仍拒收。"""
    import types

    reg_tb = tmp_path / "reg-testbed.yaml"
    reg_tb.write_text(
        yaml.safe_dump(
            {
                "serialwrap_exe": "/opt/sw/bin/serialwrap",
                "allow_destructive": False,
                "boards": [{"com": "COM0", "alias": "dut", "serial": "S0", "platform": "prpl"}],
            },
            sort_keys=False,
        ),
        encoding="utf-8",
    )
    monkeypatch.delenv("SW_RELIABILITY_TESTBED", raising=False)
    monkeypatch.setenv("SW_STAGE3_TESTBED", str(reg_tb))

    # 以極簡假 testpilot.api 載入 plugin.py（本單測不要求安裝 testpilot-core）。
    fake_api = types.ModuleType("testpilot.api")
    fake_api.PluginBase = object
    fake_api.PreparedRun = SimpleNamespace
    fake_api.fail = lambda *a, **k: False
    fake_tp = types.ModuleType("testpilot")
    fake_tp.api = fake_api
    monkeypatch.setitem(sys.modules, "testpilot", fake_tp)
    monkeypatch.setitem(sys.modules, "testpilot.api", fake_api)
    sys.modules.pop("serialwrap_reliability.plugin", None)

    from serialwrap_reliability.plugin import Plugin  # noqa: PLC0415

    plugin = Plugin()
    cases = plugin.discover_cases()
    assert len(cases) == 37
    # prepare_run 使用的 _load_cfg 仍必須拒絕 regression 格式 testbed（維持 5b177e9-2）。
    with pytest.raises(ValueError, match="serialwrap_reliability"):
        plugin._load_cfg()

