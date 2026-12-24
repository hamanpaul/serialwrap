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

# 硬依賴真的 testpilot-core：沒有安裝就立即失敗，絕不 importorskip。
import testpilot
from testpilot.core.execution_engine import ExecutionEngine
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


def _install_fake_bench(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> SimpleNamespace:
    """攔截所有外部程式與實機檢查，只保留真的 testpilot core 與 plugin 邏輯。"""
    from realhw import deployed_content, frontends, preflight as realhw_preflight
    from serialwrap_regression import preflight as reg_preflight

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
