"""真的載入 testpilot-core 與兩個 plugin 的端對端測試（不用 testpilot.api 替身；缺 testpilot 即失敗，不得略過）。"""
from __future__ import annotations

import hashlib
import json
import os
import shutil
import subprocess
import sys
from pathlib import Path
from types import SimpleNamespace
from typing import Any

import pytest
import yaml

from click.testing import CliRunner

# 硬依賴真的 testpilot-core：沒有安裝就立即失敗，絕不 importorskip。
import testpilot
from testpilot import cli as tp_cli
from testpilot.core.orchestrator import Orchestrator

REPO_ROOT = Path(__file__).resolve().parents[1]
if str(REPO_ROOT) not in sys.path:
    sys.path.insert(0, str(REPO_ROOT))
if str(REPO_ROOT / "reliability") not in sys.path:
    sys.path.insert(0, str(REPO_ROOT / "reliability"))
if str(REPO_ROOT / "regression") not in sys.path:
    sys.path.insert(0, str(REPO_ROOT / "regression"))


def _make_fake_bundle(root: Path) -> tuple[Path, Path, Path, str]:
    """建一個假的 serialwrap 安裝包（含 release-manifest.json），供 subject/deployed_content 量測。"""
    bundle = root / "bundle"
    bindir = bundle / "bin"
    bindir.mkdir(parents=True, exist_ok=True)
    cli = bindir / "serialwrap"
    daemon = bindir / "serialwrapd"
    cli.write_bytes(b"#!/bin/sh\necho serialwrap 0.5.3\n")
    daemon.write_bytes(b"fake-daemon-bin\n")
    cli.chmod(0o755)
    daemon.chmod(0o755)
    daemon_sha = hashlib.sha256(daemon.read_bytes()).hexdigest()
    fp = daemon_sha[:12]
    manifest = {
        "schema_version": 1,
        "stage": "3",
        "bundle_version": "0.5.3",
        "retirement": {"python_daemon": "removed"},
        "components": {
            "cli": {"path": "bin/serialwrap", "sha256": hashlib.sha256(cli.read_bytes()).hexdigest()},
            "daemon": {
                "implementation": "rust",
                "version": "0.5.3",
                "code_fingerprint": fp,
                "launcher": {"path": "bin/serialwrapd", "sha256": daemon_sha},
            },
        },
    }
    (bundle / "release-manifest.json").write_text(json.dumps(manifest), encoding="utf-8")
    return bundle, cli, daemon, fp


def _mkdir(path: Path) -> Path:
    path.mkdir(parents=True, exist_ok=True)
    return path


def _install_fake_bench(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> SimpleNamespace:
    """攔截所有外部程式與實機檢查，只保留真的 testpilot core 與 plugin 邏輯。"""
    from realhw import deployed_content, frontends, preflight as realhw_preflight
    from serialwrap_regression import preflight as reg_preflight
    from serialwrap_reliability import core as rel_core

    # 先載入真實 registry，確保之後 monkeypatch 替換 harness.REGISTRY 時還原的是完整 37 案。
    rel_core.load_registry()

    bundle, cli, daemon, fp = _make_fake_bundle(tmp_path)
    daemon_sha = hashlib.sha256(daemon.read_bytes()).hexdigest()
    bench_fds: list[int] = []

    def fake_subprocess_run(argv: Any, *args: Any, **kwargs: Any) -> subprocess.CompletedProcess:
        cmd = [os.fspath(t) for t in argv]
        prog = Path(cmd[0]).name if cmd else ""
        text = bool(kwargs.get("text") or kwargs.get("encoding") or kwargs.get("universal_newlines"))

        def make_cp(rc: int, out: str) -> subprocess.CompletedProcess:
            return subprocess.CompletedProcess(
                cmd, rc, stdout=out if text else out.encode("utf-8"), stderr="" if text else b""
            )

        if prog == "git":
            return make_cp(0, "abc1234\n")
        if prog in {"tmux", "systemctl", "sudo"}:
            return make_cp(0, "")
        words = [t for t in cmd[1:] if not t.startswith("--")]
        if "--version" in cmd[1:]:
            return make_cp(0, "serialwrap 0.5.3\n")
        if words[:2] == ["daemon", "status"]:
            return make_cp(
                0,
                json.dumps(
                    {
                        "ok": True,
                        "running": True,
                        "pid": 4242,
                        "version": "0.5.3",
                        "code_fingerprint": fp,
                        "wal": {"healthy": True},
                    }
                ),
            )
        if words[:1] == ["doctor"]:
            return make_cp(0, json.dumps({"ok": True, "checks": [{"name": "ok", "ok": True}]}))
        if words[:2] == ["session", "list"]:
            return make_cp(0, json.dumps({"ok": True, "sessions": [{"com": "TEST0", "state": "READY"}]}))
        if words[:2] == ["remote", "status"]:
            return make_cp(0, json.dumps({"ok": True}))
        return make_cp(0, "{}")

    def refuse_popen(*args: Any, **kwargs: Any) -> Any:
        raise AssertionError(f"測試不得啟動真實子程序：{args[:1]!r}")

    monkeypatch.setattr(subprocess, "run", fake_subprocess_run)
    monkeypatch.setattr(subprocess, "Popen", refuse_popen)
    monkeypatch.setattr(realhw_preflight, "_git_behind", lambda _root: 0)
    monkeypatch.setattr(realhw_preflight, "_tools_missing", lambda *a, **k: [])
    monkeypatch.setattr(realhw_preflight, "_leaked_daemons", lambda: [])
    monkeypatch.setattr(realhw_preflight, "_other_pytest", lambda: False)
    monkeypatch.setattr(realhw_preflight, "_state_polluted", lambda *a, **k: False)
    monkeypatch.setattr(realhw_preflight, "_external_testpilot", lambda: [])
    monkeypatch.setattr(reg_preflight, "_tools_missing", lambda *a, **k: [])

    def fake_acquire(path: Path) -> int:
        fd = os.open(os.devnull, os.O_RDONLY)
        bench_fds.append(fd)
        return fd

    monkeypatch.setattr(realhw_preflight, "acquire_benchlock", fake_acquire)
    monkeypatch.setattr(realhw_preflight, "platform_missing_caps", lambda *a, **k: {})
    monkeypatch.setattr(frontends, "frontend_capability", lambda *a, **k: (True, "stub"))
    monkeypatch.setattr(
        deployed_content,
        "live_daemon",
        lambda pid, _install: {
            "pid": int(pid),
            "image_path": str(daemon.resolve()),
            "image_sha256": daemon_sha,
            "in_install": True,
            "error": None,
        },
    )

    return SimpleNamespace(bundle=bundle, cli=cli, daemon=daemon, fp=fp, bench_fds=bench_fds)


def _write_reliability_testbed(tmp_path: Path, cli: Path, **extra: Any) -> Path:
    doc = {
        "testbed": {
            "name": "test-reliability",
            "devices": {
                "DUT": {"selector": "TEST0", "alias": "dut", "serial": "S0", "platform": "shell"},
            },
            "serialwrap_reliability": {
                "serialwrap_exe": str(cli),
                "bench_lock_path": str(tmp_path / "bench.lock"),
                "human_frontend": "tmux",
                "usbipd_exe": "",
                "win_serialwrap_exe": "",
                "tmux_prefix": "swrel-test",
                "timeouts": {"ready_wait_s": 1, "reboot_wait_s": 1},
                **extra,
            },
        }
    }
    path = tmp_path / "reliability-testbed.yaml"
    path.write_text(yaml.safe_dump(doc, sort_keys=False, allow_unicode=True), encoding="utf-8")
    return path


def _write_regression_testbed(tmp_path: Path, cli: Path, **extra: Any) -> Path:
    doc = {
        "serialwrap_exe": str(cli),
        "bench_lock_path": str(tmp_path / "bench.lock"),
        "human_frontend": "tmux",
        "cross_os_probe_argv": [],
        "allow_destructive": False,
        "tmux_prefix": "swreg-test",
        "boards": [{"com": "TEST0", "alias": "dut", "serial": "S0", "platform": "shell"}],
        "timeouts": {"ready_wait_s": 1, "boot_wait_s": 1, "cmd_timeout_s": 1},
        **extra,
    }
    path = tmp_path / "regression-testbed.yaml"
    path.write_text(yaml.safe_dump(doc, sort_keys=False, allow_unicode=True), encoding="utf-8")
    return path


def _artifact_dir(plugins_dir: Path, plugin_name: str, payload: dict[str, Any]) -> Path:
    if payload.get("artifact_dir"):
        return Path(payload["artifact_dir"])
    return plugins_dir / plugin_name / "reports" / str(payload["run_id"])


def _read_case_traces(artifact_dir: Path) -> dict[str, dict[str, Any]]:
    """讀 testpilot 寫出的每案 agent_trace JSON（0.4.0 與 1.0.0 通用）。"""
    trace_dir = artifact_dir / "agent_trace"
    out: dict[str, dict[str, Any]] = {}
    if not trace_dir.is_dir():
        return out
    for path in sorted(trace_dir.glob("*.json")):
        out[path.stem] = json.loads(path.read_text(encoding="utf-8"))
    return out


def _close_fds(fds: list[int]) -> None:
    for fd in fds:
        try:
            os.close(fd)
        except OSError:
            pass


# ---------------------------------------------------------------- Step 1：_last_failure 與 teardown 例外


def test_reliability_classification_and_reason_code_real_testpilot(tmp_path: Path, monkeypatch: pytest.MonkeyPatch):
    """真的用 testpilot Orchestrator 載入 serialwrap_reliability：三種 FAIL、SKIP、未捕捉例外都保留分類與 reason_code。"""
    from realhw import harness

    bench = _install_fake_bench(tmp_path, monkeypatch)
    testbed = _write_reliability_testbed(tmp_path, bench.cli)
    monkeypatch.setenv("SW_STAGE3_TESTBED", str(testbed))

    def boom(_ctx: Any) -> Any:
        raise RuntimeError("synthetic boom")

    fake_cases = [
        harness.Case("c-pass", "p0", "pass", lambda _c: harness.CaseResult("PASS")),
        harness.Case(
            "c-fail-test", "p0", "fail test",
            lambda _c: harness.CaseResult("FAIL", reason="斷言失敗", category="test", reason_code="marker_missing"),
        ),
        harness.Case(
            "c-fail-env", "p0", "fail env",
            lambda _c: harness.CaseResult("FAIL", reason="板子無回應", category="environment", reason_code="board_offline"),
        ),
        harness.Case(
            "c-fail-cfg", "p0", "fail cfg",
            lambda _c: harness.CaseResult("FAIL", reason="設定錯誤", category="configuration", reason_code="bad_profile"),
        ),
        harness.Case(
            "c-skip", "p0", "skip",
            lambda _c: harness.CaseResult("SKIP", reason="缺 base64", category="environment", reason_code="base64_missing"),
        ),
        harness.Case("c-uncaught", "p0", "uncaught", boom),
    ]
    monkeypatch.setattr(harness, "REGISTRY", fake_cases)

    try:
        plugins_dir = tmp_path / "tp-plugins"
        orch = Orchestrator(project_root=tmp_path, plugins_dir=plugins_dir)
        payload = orch.run("serialwrap_reliability", case_ids=[c.id for c in fake_cases])
        traces = _read_case_traces(_artifact_dir(plugins_dir, "serialwrap_reliability", payload))
    finally:
        _close_fds(bench.bench_fds)

    assert traces["c-pass"]["diagnostic_status"] == "Pass"
    assert traces["c-fail-test"]["diagnostic_status"] == "FailTest"
    assert traces["c-fail-test"]["failure_snapshot"]["reason_code"] == "marker_missing"
    assert traces["c-fail-env"]["diagnostic_status"] == "FailEnv"
    assert traces["c-fail-env"]["failure_snapshot"]["reason_code"] == "board_offline"
    assert traces["c-fail-cfg"]["diagnostic_status"] == "FailConfig"
    assert traces["c-fail-cfg"]["failure_snapshot"]["reason_code"] == "bad_profile"
    assert traces["c-skip"]["diagnostic_status"] == "FailEnv"
    assert traces["c-skip"]["failure_snapshot"]["reason_code"] == "base64_missing"
    assert traces["c-uncaught"]["diagnostic_status"] == "Inconclusive"
    assert traces["c-uncaught"]["failure_snapshot"]["reason_code"] == "uncaught_exception"


def test_reliability_adapter_no_result_preserves_reason_code(tmp_path: Path, monkeypatch: pytest.MonkeyPatch):
    """execute_step 未回傳 realhw 結果時，_last_failure 也要帶 case_id/attempt_index 讓 reason_code 保留。"""
    from realhw import harness
    from serialwrap_reliability.plugin import Plugin

    bench = _install_fake_bench(tmp_path, monkeypatch)
    testbed = _write_reliability_testbed(tmp_path, bench.cli)
    monkeypatch.setenv("SW_STAGE3_TESTBED", str(testbed))
    fake_cases = [harness.Case("c-empty", "p0", "empty", lambda _c: harness.CaseResult("PASS"))]
    monkeypatch.setattr(harness, "REGISTRY", fake_cases)
    monkeypatch.setattr(Plugin, "execute_step", lambda self, case, step, topology=None: {"success": True, "captured": {}})

    try:
        plugins_dir = tmp_path / "tp-plugins"
        orch = Orchestrator(project_root=tmp_path, plugins_dir=plugins_dir)
        payload = orch.run("serialwrap_reliability", case_ids=["c-empty"])
        traces = _read_case_traces(_artifact_dir(plugins_dir, "serialwrap_reliability", payload))
    finally:
        _close_fds(bench.bench_fds)

    assert traces["c-empty"]["diagnostic_status"] == "Inconclusive"
    assert traces["c-empty"]["failure_snapshot"] is not None
    assert traces["c-empty"]["failure_snapshot"]["reason_code"] == "adapter_no_result"


def test_regression_classification_and_reason_code_real_testpilot(tmp_path: Path, monkeypatch: pytest.MonkeyPatch):
    """真的用 testpilot Orchestrator 載入 serialwrap_regression：PASS、三種 FAIL 與 SKIP 都保留分類與 reason_code。"""
    from realhw import harness
    from serialwrap_regression import core as reg_core

    bench = _install_fake_bench(tmp_path, monkeypatch)
    testbed = _write_regression_testbed(tmp_path, bench.cli)
    monkeypatch.setenv("SW_STAGE3_TESTBED", str(testbed))

    fixed = {
        "f1-limits-queryable": harness.CaseResult("PASS"),
        "f1-newline-rejected": harness.CaseResult("FAIL", reason="測試斷言失敗", category="test", reason_code="fake_test"),
        "f1-too-long-rejected": harness.CaseResult("FAIL", reason="環境異常", category="environment", reason_code="fake_env"),
        "f1-near-limit-no-logout": harness.CaseResult("FAIL", reason="設定錯誤", category="configuration", reason_code="fake_cfg"),
        "f1-cmdid-survives-timeout": harness.CaseResult("SKIP", reason="執行中略過", category="environment", reason_code="fake_skip"),
    }
    monkeypatch.setattr(reg_core, "run_case_blackbox", lambda cid, _ctx: fixed[cid])

    try:
        plugins_dir = tmp_path / "tp-plugins"
        orch = Orchestrator(project_root=tmp_path, plugins_dir=plugins_dir)
        payload = orch.run("serialwrap_regression", case_ids=list(fixed))
        traces = _read_case_traces(_artifact_dir(plugins_dir, "serialwrap_regression", payload))
    finally:
        _close_fds(bench.bench_fds)

    assert traces["f1-limits-queryable"]["diagnostic_status"] == "Pass"
    assert traces["f1-newline-rejected"]["diagnostic_status"] == "FailTest"
    assert traces["f1-newline-rejected"]["failure_snapshot"]["reason_code"] == "fake_test"
    assert traces["f1-too-long-rejected"]["diagnostic_status"] == "FailEnv"
    assert traces["f1-too-long-rejected"]["failure_snapshot"]["reason_code"] == "fake_env"
    assert traces["f1-near-limit-no-logout"]["diagnostic_status"] == "FailConfig"
    assert traces["f1-near-limit-no-logout"]["failure_snapshot"]["reason_code"] == "fake_cfg"
    assert traces["f1-cmdid-survives-timeout"]["diagnostic_status"] == "FailEnv"
    assert traces["f1-cmdid-survives-timeout"]["failure_snapshot"]["reason_code"] == "fake_skip"


def test_regression_adapter_no_result_preserves_reason_code(tmp_path: Path, monkeypatch: pytest.MonkeyPatch):
    """regression 的 adapter_no_result 分支同樣保留 reason_code。"""
    from serialwrap_regression.plugin import Plugin

    bench = _install_fake_bench(tmp_path, monkeypatch)
    testbed = _write_regression_testbed(tmp_path, bench.cli)
    monkeypatch.setenv("SW_STAGE3_TESTBED", str(testbed))
    monkeypatch.setattr(Plugin, "execute_step", lambda self, case, step, topology=None: {"success": True, "captured": {}})

    try:
        plugins_dir = tmp_path / "tp-plugins"
        orch = Orchestrator(project_root=tmp_path, plugins_dir=plugins_dir)
        payload = orch.run("serialwrap_regression", case_ids=["f1-limits-queryable"])
        traces = _read_case_traces(_artifact_dir(plugins_dir, "serialwrap_regression", payload))
    finally:
        _close_fds(bench.bench_fds)

    assert traces["f1-limits-queryable"]["failure_snapshot"] is not None
    assert traces["f1-limits-queryable"]["failure_snapshot"]["reason_code"] == "adapter_no_result"


def test_reliability_teardown_recover_error_sets_broken_by_without_abort(tmp_path: Path, monkeypatch: pytest.MonkeyPatch):
    """reliability teardown 的 recover_boards 拋逾時／例外時不中斷整場，改設 _broken_by 讓後續相依 case SKIP。"""
    from realhw import harness
    from serialwrap_reliability import core as rel_core

    bench = _install_fake_bench(tmp_path, monkeypatch)
    testbed = _write_reliability_testbed(tmp_path, bench.cli)
    monkeypatch.setenv("SW_STAGE3_TESTBED", str(testbed))

    ran: list[str] = []
    fake_cases = [
        harness.Case("c-first", "p0", "first", lambda _c: ran.append("c-first") or harness.CaseResult("PASS")),
        harness.Case("c-indep", "p0", "indep", lambda _c: ran.append("c-indep") or harness.CaseResult("PASS")),
        harness.Case(
            "c-dep", "p1", "dep",
            lambda _c: ran.append("c-dep") or harness.CaseResult("PASS"),
            requires=("two_boards",),
        ),
    ]
    monkeypatch.setattr(harness, "REGISTRY", fake_cases)

    recover_calls = {"n": 0}

    def flaky_recover(_ctx: Any, _boards: list[str], **_kw: Any) -> list[str]:
        recover_calls["n"] += 1
        if recover_calls["n"] == 1:
            raise subprocess.TimeoutExpired(cmd=["serialwrap", "session", "recover"], timeout=60)
        return []

    monkeypatch.setattr(rel_core, "recover_boards", flaky_recover)

    try:
        plugins_dir = tmp_path / "tp-plugins"
        orch = Orchestrator(project_root=tmp_path, plugins_dir=plugins_dir)
        payload = orch.run("serialwrap_reliability", case_ids=[c.id for c in fake_cases])
        traces = _read_case_traces(_artifact_dir(plugins_dir, "serialwrap_reliability", payload))
    finally:
        _close_fds(bench.bench_fds)

    assert ran == ["c-first", "c-indep"], f"後續獨立案例應照常執行、相依案例應 SKIP：{ran}"
    assert set(traces) == {"c-first", "c-indep", "c-dep"}
    assert traces["c-first"]["diagnostic_status"] == "Pass"
    assert traces["c-indep"]["diagnostic_status"] == "Pass"
    assert traces["c-dep"]["diagnostic_status"] == "FailEnv"
    assert traces["c-dep"]["failure_snapshot"]["reason_code"] == "broken_by:c-first"


def test_reliability_teardown_missing_tmux_does_not_abort(tmp_path: Path, monkeypatch: pytest.MonkeyPatch):
    """缺少 tmux（FileNotFoundError）時 reliability teardown 略過清理，不中斷整場執行。"""
    from realhw import harness
    from serialwrap_reliability import core as rel_core

    bench = _install_fake_bench(tmp_path, monkeypatch)
    testbed = _write_reliability_testbed(tmp_path, bench.cli)
    monkeypatch.setenv("SW_STAGE3_TESTBED", str(testbed))

    fake_cases = [
        harness.Case("c-one", "p0", "one", lambda _c: harness.CaseResult("PASS")),
        harness.Case("c-two", "p0", "two", lambda _c: harness.CaseResult("PASS")),
    ]
    monkeypatch.setattr(harness, "REGISTRY", fake_cases)

    orig_run = subprocess.run

    def no_tmux_run(argv: Any, *args: Any, **kwargs: Any) -> Any:
        if argv and os.fspath(argv[0]) == "tmux":
            raise FileNotFoundError(2, "No such file or directory", "tmux")
        return orig_run(argv, *args, **kwargs)

    monkeypatch.setattr(rel_core.subprocess, "run", no_tmux_run)
    monkeypatch.setattr(shutil, "which", lambda name, *a, **k: None if name == "tmux" else f"/usr/bin/{name}")

    try:
        plugins_dir = tmp_path / "tp-plugins"
        orch = Orchestrator(project_root=tmp_path, plugins_dir=plugins_dir)
        payload = orch.run("serialwrap_reliability", case_ids=[c.id for c in fake_cases])
        traces = _read_case_traces(_artifact_dir(plugins_dir, "serialwrap_reliability", payload))
    finally:
        _close_fds(bench.bench_fds)

    assert set(traces) == {"c-one", "c-two"}
    assert traces["c-one"]["diagnostic_status"] == "Pass"
    assert traces["c-two"]["diagnostic_status"] == "Pass"


# ---------------------------------------------------------------- Issue 431：reliability SDK 2.0（testpilot 1.0.0）


def _find_plugin_report(home: Path, subdir: str) -> tuple[dict[str, Any], str]:
    reports = sorted((home / "b-log" / subdir).glob("tp-*/report.json"))
    assert len(reports) == 1, f"預期恰好一份報告，實際：{reports}"
    rep_dir = reports[0].parent
    return (
        json.loads((rep_dir / "report.json").read_text(encoding="utf-8")),
        (rep_dir / "report.md").read_text(encoding="utf-8"),
    )


def test_reliability_cli_list_plugins_and_cases_zero_warnings(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, caplog: pytest.LogCaptureFixture
):
    """431 AC#1：在 core 1.0.0 上，testpilot list-plugins 零警告，list-cases 列出全部 37 個 case。"""
    from serialwrap_reliability import core as rel_core

    monkeypatch.setenv("SW_RELIABILITY_TESTBED", str(REPO_ROOT / "reliability" / "serialwrap_reliability" / "testbed.yaml.example"))
    runner = CliRunner()
    with caplog.at_level("WARNING", logger="testpilot"):
        res_plugins = runner.invoke(tp_cli.main, ["--root", str(tmp_path), "list-plugins"])
    assert res_plugins.exit_code == 0, res_plugins.output
    assert "serialwrap_reliability" in res_plugins.output
    tp_warnings = [r for r in caplog.records if r.name.startswith("testpilot") and r.levelno >= 30]
    assert tp_warnings == [], [r.getMessage() for r in tp_warnings]

    res_cases = runner.invoke(tp_cli.main, ["--root", str(tmp_path), "list-cases", "serialwrap_reliability"])
    assert res_cases.exit_code == 0, res_cases.output
    all_ids = [case.id for case in rel_core.load_registry()]
    assert len(all_ids) == 37
    for cid in all_ids:
        assert cid in res_cases.output, cid


def test_reliability_cli_n2_partial_exclusion_and_runtime_skip_exit_codes(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
):
    """N2/N3/N5：部分排除且實際執行全過 → exit 0；執行中 SKIP → exit 1；五類總結精確加總。"""
    from realhw import harness, preflight as realhw_preflight

    bench = _install_fake_bench(tmp_path, monkeypatch)
    testbed = _write_reliability_testbed(tmp_path, bench.cli)
    monkeypatch.setenv("SW_RELIABILITY_TESTBED", str(testbed))
    monkeypatch.setattr(realhw_preflight, "platform_missing_caps", lambda *a, **k: {"docker": "docker_unavailable"})

    # 情境 1：部分排除（1 破壞性未解鎖 + 1 環境不支援）＋1 執行 PASS → exit 0
    monkeypatch.setattr(
        harness,
        "REGISTRY",
        [
            harness.Case("c-ok", "p0", "ok", lambda _c: harness.CaseResult("PASS")),
            harness.Case("c-dest", "p1", "dest", lambda _c: harness.CaseResult("PASS"), destructive=True),
            harness.Case("c-docker", "remote", "docker", lambda _c: harness.CaseResult("PASS"), requires=("docker",)),
        ],
    )
    runner = CliRunner()
    try:
        res_ok = runner.invoke(tp_cli.main, ["--root", str(_mkdir(tmp_path / "r1")), "run", "serialwrap_reliability"])
    finally:
        _close_fds(bench.bench_fds)
        bench.bench_fds.clear()
    assert res_ok.exit_code == 0, res_ok.output
    rep_json, rep_md = _find_plugin_report(Path(os.environ["HOME"]), "realhw-reports")
    assert rep_json["overall"] == "PASS"
    assert "fw_ver" not in rep_json["meta"]
    assert rep_json["summary"] == {
        "total": 3,
        "passed": 1,
        "failed": 0,
        "env_unsupported": 1,
        "destructive_locked": 1,
        "runtime_skipped": 0,
    }
    assert "環境不支援：docker" in rep_md
    assert "未執行：破壞性未解鎖" in rep_md

    # 情境 2：執行中才 SKIP → exit 1，整體 FAIL（不可誤以為通過）
    home2 = tmp_path / "home2"
    home2.mkdir()
    monkeypatch.setenv("HOME", str(home2))
    monkeypatch.setattr(
        harness,
        "REGISTRY",
        [
            harness.Case(
                "c-rskip",
                "p1",
                "runtime skip",
                lambda _c: harness.CaseResult("SKIP", reason="缺 base64", category="environment", reason_code="base64_missing"),
            ),
            harness.Case("c-docker", "remote", "docker", lambda _c: harness.CaseResult("PASS"), requires=("docker",)),
        ],
    )
    try:
        res_skip = runner.invoke(tp_cli.main, ["--root", str(_mkdir(tmp_path / "r2")), "run", "serialwrap_reliability"])
    finally:
        _close_fds(bench.bench_fds)
        bench.bench_fds.clear()
    assert res_skip.exit_code == 1, res_skip.output
    rep2_json, rep2_md = _find_plugin_report(home2, "realhw-reports")
    assert rep2_json["overall"] == "FAIL"
    assert rep2_json["summary"]["runtime_skipped"] == 1
    assert "整體結果：FAIL" in rep2_md


def test_reliability_cli_n5_all_excluded_exits_nonzero_and_reports_fail(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
):
    """N5：全部案例被排除時，exit code 非 0（3）且報告明確為 FAIL。"""
    from realhw import harness, preflight as realhw_preflight

    bench = _install_fake_bench(tmp_path, monkeypatch)
    testbed = _write_reliability_testbed(tmp_path, bench.cli)
    monkeypatch.setenv("SW_RELIABILITY_TESTBED", str(testbed))
    monkeypatch.setattr(realhw_preflight, "platform_missing_caps", lambda *a, **k: {"docker": "docker_unavailable"})
    monkeypatch.setattr(
        harness,
        "REGISTRY",
        [harness.Case("c-docker", "remote", "docker", lambda _c: harness.CaseResult("PASS"), requires=("docker",))],
    )

    try:
        res = CliRunner().invoke(
            tp_cli.main, ["--root", str(_mkdir(tmp_path / "r")), "run", "serialwrap_reliability", "--case", "c-docker"]
        )
    finally:
        _close_fds(bench.bench_fds)

    assert res.exit_code != 0, res.output
    assert res.exit_code == 3, res.output
    rep_json, rep_md = _find_plugin_report(Path(os.environ["HOME"]), "realhw-reports")
    assert rep_json["overall"] == "FAIL"
    assert rep_json["summary"] == {
        "total": 1,
        "passed": 0,
        "failed": 0,
        "env_unsupported": 1,
        "destructive_locked": 0,
        "runtime_skipped": 0,
    }
    assert "整體結果：FAIL" in rep_md
    assert "環境不支援：docker" in rep_md


def test_reliability_cli_n3_summary_mismatch_aborts_run_and_exits_nonzero(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
):
    """N3：五類加總不等於案例總數時，runner 中止整場、exit code 非 0，不得回 PASS。"""
    from realhw import harness
    from serialwrap_reliability.plugin import Plugin

    bench = _install_fake_bench(tmp_path, monkeypatch)
    testbed = _write_reliability_testbed(tmp_path, bench.cli)
    monkeypatch.setenv("SW_RELIABILITY_TESTBED", str(testbed))
    monkeypatch.setattr(
        harness,
        "REGISTRY",
        [harness.Case("c-ok", "p0", "ok", lambda _c: harness.CaseResult("PASS"))],
    )
    orig_prepare = Plugin.prepare_run

    def tampered_prepare(self: Any, case_ids: Any) -> Any:
        prepared = orig_prepare(self, case_ids)
        # 故意製造漏計（案例總數多 1）：必須被 runner 與 reporter 攔下。
        self.expected_total += 1
        prepared.artifacts["expected_total"] = self.expected_total
        return prepared

    monkeypatch.setattr(Plugin, "prepare_run", tampered_prepare)
    try:
        res = CliRunner().invoke(
            tp_cli.main, ["--root", str(_mkdir(tmp_path / "r")), "run", "serialwrap_reliability", "--case", "c-ok"]
        )
    finally:
        _close_fds(bench.bench_fds)

    assert res.exit_code == 3, res.output
    run_jsons = sorted((tmp_path / "r").rglob("run.json"))
    assert run_jsons
    run_doc = json.loads(run_jsons[0].read_text(encoding="utf-8"))
    assert run_doc["status"] == "aborted"
    assert run_doc["overall"] == "FAIL"
    assert run_doc["reason"] == "summary_count_mismatch"


def test_reliability_cli_n4_intentional_timeout_does_not_become_outcome_unknown(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
):
    """N4：realhw 案例刻意製造的逾時不得轉成 OutcomeUnknown，也不得中斷後續案例。"""
    from realhw import harness

    bench = _install_fake_bench(tmp_path, monkeypatch)
    testbed = _write_reliability_testbed(tmp_path, bench.cli)
    monkeypatch.setenv("SW_RELIABILITY_TESTBED", str(testbed))
    ran: list[str] = []
    monkeypatch.setattr(
        harness,
        "REGISTRY",
        [
            harness.Case(
                "c-timeout-pass",
                "p1",
                "intentional timeout passes",
                lambda _c: ran.append("c-timeout-pass") or harness.CaseResult("PASS", reason="recover TIMEOUT 複檢通過"),
            ),
            harness.Case(
                "c-timeout-fail",
                "p1",
                "intentional timeout fails as test",
                lambda _c: ran.append("c-timeout-fail")
                or harness.CaseResult("FAIL", reason="命令逾時", category="test", reason_code="cmd_timeout"),
            ),
            harness.Case(
                "c-after",
                "p0",
                "runs after timeout",
                lambda _c: ran.append("c-after") or harness.CaseResult("PASS"),
            ),
        ],
    )
    try:
        res = CliRunner().invoke(
            tp_cli.main,
            [
                "--root",
                str(_mkdir(tmp_path / "r")),
                "run",
                "serialwrap_reliability",
                "--case",
                "c-timeout-pass",
                "--case",
                "c-timeout-fail",
                "--case",
                "c-after",
            ],
        )
    finally:
        _close_fds(bench.bench_fds)

    assert ran == ["c-timeout-pass", "c-timeout-fail", "c-after"]
    assert res.exit_code == 1, res.output  # 有 FailTest → exit 1，絕非 OutcomeUnknown 的 exit 3
    run_jsons = sorted((tmp_path / "r").rglob("run.json"))
    run_doc = json.loads(run_jsons[0].read_text(encoding="utf-8"))
    assert run_doc["status"] == "ok"
    traces = _read_case_traces(run_jsons[0].parent)
    assert traces["c-timeout-pass"]["diagnostic_status"] == "Pass"
    assert traces["c-timeout-fail"]["diagnostic_status"] == "FailTest"
    assert traces["c-timeout-fail"]["failure_snapshot"]["reason_code"] == "cmd_timeout"
    assert traces["c-after"]["diagnostic_status"] == "Pass"


def test_reliability_cli_preflight_refused_and_bad_testbed_refused_before_daemon(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
):
    """431 AC#3＋5b177e9-2：preflight 拒跑與誤給 regression testbed 都零案例執行、exit 非 0。"""
    from realhw import harness
    from serialwrap_reliability import core as rel_core

    bench = _install_fake_bench(tmp_path, monkeypatch)
    entered: list[str] = []
    monkeypatch.setattr(
        harness,
        "REGISTRY",
        [harness.Case("c-ok", "p0", "ok", lambda _c: entered.append("c-ok") or harness.CaseResult("PASS"))],
    )

    # 1) 5b177e9-2：誤把 regression testbed 交給 reliability → 不得碰 daemon 直接拒跑
    reg_tb = _write_regression_testbed(tmp_path, bench.cli)
    monkeypatch.setenv("SW_STAGE3_TESTBED", str(reg_tb))
    preflight_called = {"n": 0}
    orig_pf = rel_core.run_preflight
    monkeypatch.setattr(rel_core, "run_preflight", lambda cfg: preflight_called.__setitem__("n", preflight_called["n"] + 1) or orig_pf(cfg))

    res_bad_tb = CliRunner().invoke(
        tp_cli.main, ["--root", str(_mkdir(tmp_path / "r-bad")), "run", "serialwrap_reliability", "--case", "c-ok"]
    )
    assert res_bad_tb.exit_code == 3, res_bad_tb.output
    assert preflight_called["n"] == 0
    assert entered == []

    # 2) preflight 拒跑 → 不執行任何案例、exit 3、benchlock 釋放
    rel_tb = _write_reliability_testbed(tmp_path, bench.cli)
    monkeypatch.setenv("SW_RELIABILITY_TESTBED", str(rel_tb))
    fd = os.open(os.devnull, os.O_RDONLY)
    monkeypatch.setattr(
        rel_core,
        "run_preflight",
        lambda _cfg: {"ok": False, "problems": ["benchlock 已被持有"], "notes": [], "missing_caps": {}, "deployed_version": "", "benchlock_fd": fd},
    )
    res_pf = CliRunner().invoke(
        tp_cli.main, ["--root", str(_mkdir(tmp_path / "r-pf")), "run", "serialwrap_reliability", "--case", "c-ok"]
    )
    assert res_pf.exit_code == 3, res_pf.output
    assert entered == []
    with pytest.raises(OSError):
        os.fstat(fd)


def test_reliability_cli_unhandled_teardown_exception_exits_nonzero_and_reports_fail(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
):
    """審查第 1 項：teardown 拋出未處理例外時，exit code 非 0（3），且 testpilot 與 plugin 報告都不會顯示通過。"""
    from realhw import harness
    from serialwrap_reliability.plugin import Plugin

    bench = _install_fake_bench(tmp_path, monkeypatch)
    testbed = _write_reliability_testbed(tmp_path, bench.cli)
    monkeypatch.setenv("SW_RELIABILITY_TESTBED", str(testbed))
    ran: list[str] = []
    monkeypatch.setattr(
        harness,
        "REGISTRY",
        [
            harness.Case("c-first", "p0", "first", lambda _c: ran.append("c-first") or harness.CaseResult("PASS")),
            harness.Case("c-second", "p0", "second", lambda _c: ran.append("c-second") or harness.CaseResult("PASS")),
        ],
    )

    def crashing_teardown(self: Any, case: Any, topology: Any = None) -> None:
        raise RuntimeError("injected teardown crash")

    monkeypatch.setattr(Plugin, "teardown", crashing_teardown)
    try:
        res = CliRunner().invoke(
            tp_cli.main,
            ["--root", str(_mkdir(tmp_path / "r")), "run", "serialwrap_reliability", "--case", "c-first", "--case", "c-second"],
        )
    finally:
        _close_fds(bench.bench_fds)

    assert res.exit_code == 3, res.output
    assert ran == ["c-first"]
    run_jsons = sorted((tmp_path / "r").rglob("run.json"))
    run_doc = json.loads(run_jsons[0].read_text(encoding="utf-8"))
    assert run_doc["status"] == "aborted"
    assert run_doc["overall"] == "FAIL"

    rep_json, rep_md = _find_plugin_report(Path(os.environ["HOME"]), "realhw-reports")
    assert rep_json["overall"] == "FAIL"
    assert rep_json["results"][0]["verdict"] == "FAIL"
    assert "整體結果：FAIL" in rep_md
    assert "## 執行中斷" in rep_md

