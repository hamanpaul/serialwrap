# tests/test_functest_harness.py
"""func-test DaemonHarness 隔離、artifact 選定與外部 bridge 支援測試。"""
from __future__ import annotations

import ast
import io
import json
import os
import pathlib
import subprocess
import sys
import tempfile
import threading
import time
from typing import Any

import pytest

pytestmark = [pytest.mark.core_portable]

REPO_ROOT = pathlib.Path(__file__).resolve().parent.parent
FUNC_TEST_DIR = REPO_ROOT / "func-test"
if str(FUNC_TEST_DIR) not in sys.path:
    sys.path.insert(0, str(FUNC_TEST_DIR))


def _capture_popen(captured: dict[str, Any]):
    """攔截 subprocess.Popen 參數的測試 helper。"""
    class FakeProc:
        def __init__(self, *args: Any, **kwargs: Any) -> None:
            captured["args"] = args[0] if args else kwargs.get("args")
            captured["env"] = kwargs.get("env")
            captured["stdout"] = kwargs.get("stdout")
            captured["stderr"] = kwargs.get("stderr")
            self.pid = 12345

        def poll(self) -> int | None:
            return None

        def terminate(self) -> None:
            pass

        def wait(self, timeout: float | None = None) -> int:
            return 0

        def kill(self) -> None:
            pass

    return FakeProc


@pytest.mark.memory_only
def test_harness_isolates_nine_dirs_and_strips_all_serialwrap(monkeypatch, tmp_path):
    """驗證 harness 隔離 9 個目錄變數並清除外層所有 SERIALWRAP_ 變數。"""
    from lib import daemon_harness

    captured: dict[str, Any] = {}
    monkeypatch.setenv("SERIALWRAP_ENDPOINT", "unix:///live.sock")
    monkeypatch.setenv("SERIALWRAP_PROFILE_DIR", "/live/profiles")
    monkeypatch.setenv("SERIALWRAP_TEST_DEVICE_ALLOWLIST", "COM9")
    monkeypatch.setenv("SERIALWRAP_TCP_PORT", "1")
    h = daemon_harness.DaemonHarness(daemon_harness.HarnessConfig(mode="pty"))
    monkeypatch.setattr(daemon_harness.subprocess, "Popen", _capture_popen(captured))
    monkeypatch.setattr(h, "wait_endpoint", lambda *_a, **_k: None)
    monkeypatch.setattr(h, "_start_fake_target", lambda: None)
    h.start()
    try:
        env = captured["env"]
        for key, sub in daemon_harness.ISOLATED_DIR_ENV.items():
            assert env[key] == str(h.root / sub), key
            assert pathlib.Path(env[key]).is_dir()
        leaked = {k for k in env if k.startswith("SERIALWRAP_")} - set(daemon_harness.ISOLATED_DIR_ENV)
        assert leaked == set(), leaked
        assert env["XDG_CONFIG_HOME"].startswith(str(h.root)) and "XDG_RUNTIME_DIR" not in env
    finally:
        h.stop()


@pytest.mark.memory_only
def test_cli_exe_env_override(monkeypatch):
    """驗證 SERIALWRAP_CLI_EXE 環境變數可覆寫 CLI 執行檔路徑。"""
    from lib import daemon_harness

    monkeypatch.setenv("SERIALWRAP_CLI_EXE", "/x/serialwrap")
    assert daemon_harness.resolve_cli_exe() == ["/x/serialwrap"]
    monkeypatch.delenv("SERIALWRAP_CLI_EXE", raising=False)
    assert daemon_harness.resolve_cli_exe() == [str(daemon_harness.ROOT_DIR / "serialwrap")]


@pytest.mark.memory_only
def test_cli_command_uses_python_without_changing_executable_identity(monkeypatch):
    """Windows 命令以 Python 執行 CLI 腳本，CLI 身分仍是腳本路徑。"""
    from lib import daemon_harness

    monkeypatch.delenv("SERIALWRAP_CLI_EXE", raising=False)
    monkeypatch.delenv("PYTHON", raising=False)
    monkeypatch.setattr(daemon_harness.os, "name", "nt")
    monkeypatch.setattr(daemon_harness.sys, "executable", r"C:\Python\python.exe")

    script = str(daemon_harness.ROOT_DIR / "serialwrap")
    assert daemon_harness.resolve_cli_exe() == [script]
    resolve_command = getattr(daemon_harness, "resolve_cli_command", None)
    assert callable(resolve_command), "Windows 命令 argv 應由獨立 resolver 提供"
    assert resolve_command() == [r"C:\Python\python.exe", script]


@pytest.mark.memory_only
def test_daemon_exe_env_override(monkeypatch):
    """驗證 SERIALWRAP_DAEMON_EXE 環境變數可覆寫 daemon 執行檔路徑與 Popen argv。"""
    from lib import daemon_harness

    monkeypatch.setenv("SERIALWRAP_DAEMON_EXE", "/x/serialwrapd")
    assert daemon_harness.resolve_daemon_argv() == ["/x/serialwrapd"]
    captured: dict[str, Any] = {}
    h = daemon_harness.DaemonHarness(daemon_harness.HarnessConfig(mode="pty"))
    monkeypatch.setattr(daemon_harness.subprocess, "Popen", _capture_popen(captured))
    monkeypatch.setattr(h, "wait_endpoint", lambda *_a, **_k: None)
    monkeypatch.setattr(h, "_start_fake_target", lambda: None)
    h.start()
    try:
        argv = captured["args"]
        assert argv[0] == "/x/serialwrapd"
        assert "--profile-dir" in argv
        assert "--socket" in argv
        assert "--lock" in argv
    finally:
        h.stop()


@pytest.mark.memory_only
def test_daemon_log_not_devnull(monkeypatch, tmp_path):
    """驗證 daemon 程序 stdout/stderr 導向 evidence_dir/'daemon.log'，不再丟棄至 DEVNULL。"""
    from lib import daemon_harness

    captured: dict[str, Any] = {}
    evidence_dir = tmp_path / "evidence"
    h = daemon_harness.DaemonHarness(daemon_harness.HarnessConfig(mode="pty", evidence_dir=evidence_dir))
    monkeypatch.setattr(daemon_harness.subprocess, "Popen", _capture_popen(captured))
    monkeypatch.setattr(h, "wait_endpoint", lambda *_a, **_k: None)
    monkeypatch.setattr(h, "_start_fake_target", lambda: None)
    h.start()
    try:
        assert captured["stdout"] is not None
        assert captured["stdout"] != daemon_harness.subprocess.DEVNULL
        assert captured["stderr"] is not None
        assert captured["stderr"] != daemon_harness.subprocess.DEVNULL
        log_file = h.evidence_dir / "daemon.log"
        assert getattr(captured["stdout"], "name", "") == str(log_file)
        assert captured["stdout"] == captured["stderr"]
    finally:
        h.stop()


@pytest.mark.process_rpc
def test_artifact_identity_python_baseline():
    """驗證 Python 基線的 artifact identity 收集結果。"""
    from lib import artifact_identity, daemon_harness

    repo_root = daemon_harness.ROOT_DIR
    cli_argv = daemon_harness.resolve_cli_command()
    daemon_argv = daemon_harness.resolve_daemon_argv()
    artifacts = artifact_identity.collect_artifacts(cli_argv, daemon_argv, repo_root)
    assert artifacts["daemon"]["implementation"] == "python"
    pkg_sha = artifacts["daemon"]["package_tree_sha256"]
    repo_sha = artifacts["daemon"]["repo_tree_sha256"]
    assert len(pkg_sha) == 64 and all(c in "0123456789abcdef" for c in pkg_sha)
    assert len(repo_sha) == 64 and all(c in "0123456789abcdef" for c in repo_sha)
    assert pkg_sha != repo_sha
    assert pathlib.Path(artifacts["cli"]["path"]) == (repo_root / "serialwrap").resolve()
    cli_sha = artifacts["cli"]["sha256"]
    assert len(cli_sha) == 64 and all(c in "0123456789abcdef" for c in cli_sha)
    assert artifacts["cli"]["version_stdout"].startswith("serialwrap ")


@pytest.mark.memory_only
def test_artifact_identity_expands_cli_path_before_version_call(tmp_path, monkeypatch):
    """CLI 版本探測使用 expanduser/resolve 後的路徑，避免 ~ 路徑靜默失敗。"""
    from lib import artifact_identity

    home = tmp_path / "home"
    cli = home / "bin" / "serialwrap"
    cli.parent.mkdir(parents=True)
    cli.write_text("python cli fixture\n", encoding="utf-8")
    monkeypatch.setenv("HOME", str(home))
    monkeypatch.setenv("USERPROFILE", str(home))

    calls = []

    class VersionResult:
        stdout = "serialwrap 0.3.2\n"

    def _run(argv, **_kwargs):
        calls.append(argv)
        return VersionResult()

    monkeypatch.setattr(artifact_identity.subprocess, "run", _run)
    result = artifact_identity.collect_artifacts(
        ["~/bin/serialwrap"], ["/missing/serialwrapd.exe"], tmp_path
    )

    assert calls == [[str(cli.resolve()), "--version"]]
    assert result["cli"]["path"] == str(cli.resolve())
    assert result["cli"]["version_stdout"].startswith("serialwrap ")


@pytest.mark.process_rpc
def test_functest_manifest_records_deployed_bracket(monkeypatch, tmp_path):
    """驗證 runner 於 case 執行前後量測 deployed_content 並寫入 manifest.json。"""
    import realhw.deployed_content
    import runner
    from lib import daemon_harness
    from lib.yaml_loader import TestCase

    calls: list[tuple[str, str | None, Any]] = []
    fake_measures = [
        {"bundle_tree_sha256": "a" * 64, "runtime_tree_sha256": "1" * 64},
        {"bundle_tree_sha256": "b" * 64, "runtime_tree_sha256": "2" * 64},
    ]

    def fake_measure(cli_exe: Any, *, daemon_argv: Any = None, now: Any = None) -> dict[str, Any]:
        idx = len([c for c in calls if c[0] == "measure"])
        calls.append(("measure", str(cli_exe), daemon_argv))
        return fake_measures[min(idx, len(fake_measures) - 1)]

    monkeypatch.setattr(realhw.deployed_content, "measure", fake_measure)
    monkeypatch.setattr(
        realhw.deployed_content,
        "live_daemon",
        lambda pid, install: {"pid": pid, "image_path": "/fake/daemon", "in_install": False, "error": None},
    )

    orig_start = daemon_harness.DaemonHarness.start
    orig_stop = daemon_harness.DaemonHarness.stop

    def tracked_start(self: Any) -> None:
        calls.append(("start", None, None))
        self._tmpdir = tempfile.TemporaryDirectory(prefix="sw-func-")
        self._root = pathlib.Path(self._tmpdir.name)
        self._socket_path = str(self._root / "run" / "serialwrapd.sock")
        (self._root / "run").mkdir(parents=True, exist_ok=True)
        pathlib.Path(self._socket_path).touch()

    def tracked_stop(self: Any) -> None:
        calls.append(("stop", None, None))
        if hasattr(self, "_tmpdir") and self._tmpdir is not None:
            self._tmpdir.cleanup()

    monkeypatch.setattr(daemon_harness.DaemonHarness, "start", tracked_start)
    monkeypatch.setattr(daemon_harness.DaemonHarness, "stop", tracked_stop)
    monkeypatch.setattr(daemon_harness.DaemonHarness, "wait_endpoint", lambda self, timeout_s=5.0: None)
    monkeypatch.setattr(runner.TestRunner, "_cli", lambda self, argv, timeout=10.0: {"pid": 12345})

    report_dir = tmp_path / "reports"
    case = TestCase(
        name="dummy-case",
        category="state-machine",
        severity="critical",
        target={"platform": "shell"},
        profile={},
        env_files={},
        steps=[],
    )
    tr = runner.TestRunner(case, report_dir=report_dir)
    ok, msg = tr.run()
    assert ok is True, f"Runner failed: {msg}"

    manifest_file = report_dir / "dummy-case" / "pty" / "0" / "manifest.json"
    assert manifest_file.exists(), f"Manifest file missing: {manifest_file}"
    manifest = json.loads(manifest_file.read_text(encoding="utf-8"))
    assert manifest["artifacts"]["deployed_content"] == {
        "start": fake_measures[0],
        "end": fake_measures[1],
        "daemon_live": [
            {"pid": 12345, "image_path": "/fake/daemon", "in_install": False, "error": None}
        ],
    }
    assert manifest["tool"]["approved"] is False
    assert manifest["dut"]["seed"] == 0
    assert manifest["evidence"]["wire"] is None
    assert not (manifest_file.parent / "not-applicable" / "wire.ndjson").exists()
    assert manifest["artifacts"]["deployed_content"]["daemon_live"] == [
        {"pid": 12345, "image_path": "/fake/daemon", "in_install": False, "error": None}
    ]

    measure_calls = [i for i, c in enumerate(calls) if c[0] == "measure"]
    start_calls = [i for i, c in enumerate(calls) if c[0] == "start"]
    stop_calls = [i for i, c in enumerate(calls) if c[0] == "stop"]
    assert len(measure_calls) == 2
    assert len(start_calls) == 1
    assert len(stop_calls) == 1
    assert measure_calls[0] < start_calls[0]
    assert stop_calls[0] < measure_calls[1]

    cli_exe = daemon_harness.resolve_cli_exe()[0]
    assert calls[measure_calls[0]][1] == cli_exe
    assert calls[measure_calls[1]][1] == cli_exe


@pytest.mark.memory_only
def test_artifact_env_names_popped_by_repo_conftest():
    """驗證 tests/conftest.py 的 pop 清單包含 SERIALWRAP_CLI_EXE 與 SERIALWRAP_DAEMON_EXE。"""
    conftest_path = pathlib.Path(__file__).resolve().parent / "conftest.py"
    content = conftest_path.read_text(encoding="utf-8")
    assert '"SERIALWRAP_CLI_EXE"' in content or "'SERIALWRAP_CLI_EXE'" in content
    assert '"SERIALWRAP_DAEMON_EXE"' in content or "'SERIALWRAP_DAEMON_EXE'" in content


@pytest.mark.memory_only
def test_cli_subprocess_uses_explicit_utf8(monkeypatch: pytest.MonkeyPatch) -> None:
    """驗證 Windows CLI 輸出固定以 UTF-8 解碼並替換非法位元組。"""
    from lib import cli_client

    captured: dict[str, Any] = {}

    class FakeResult:
        returncode = 0
        stdout = '{"ok":true}'
        stderr = ""

    monkeypatch.setattr(cli_client, "resolve_cli_command", lambda: ["serialwrap"])
    monkeypatch.setattr(cli_client.subprocess, "run", lambda *args, **kwargs: captured.update(kwargs) or FakeResult())

    result = cli_client.cli_run([], socket_path="tcp://127.0.0.1:1", env={})

    assert result["ok"] is True
    assert captured["encoding"] == "utf-8"
    assert captured["errors"] == "replace"


@pytest.mark.memory_only
@pytest.mark.parametrize(("argv", "op_kind", "cmd_ref"), [
    pytest.param(["cmd", "status", "--cmd-id=c1"], "status", "c1", id="status"),
    pytest.param(["cmd", "cancel", "--cmd-id=c1"], "linked", "c1", id="cancel"),
    pytest.param(["cmd", "status", "--cmd-id="], "status", None, id="status_empty_value"),
    pytest.param(["cmd", "cancel", "--cmd-id="], "linked", None, id="cancel_empty_value"),
    pytest.param(["cmd", "status", "--cmd-id=a=b"], "status", "a=b", id="value_keeps_equals"),
    pytest.param(["cmd", "status", "--cmd-id=c1", "--cmd-id", "c2"], "status", "c1", id="first_is_equals_form"),
    pytest.param(["cmd", "status", "--cmd-id", "c1", "--cmd-id=c2"], "status", "c1", id="first_is_space_form"),
    pytest.param(["cmd", "submit", "--cmd-id=c1"], "submit", None, id="submit"),
])
def test_cli_tags_accept_equals_form(argv: list[str], op_kind: str, cmd_ref: str | None) -> None:
    """`--cmd-id=值` 與 `--cmd-id 值` 視為相同；`--cmd-id=` 是有旗標、沒有值。重複給旗標時取第一個，不分形式。"""
    from lib import cli_client

    tags = cli_client.cli_call_tags(argv, op_id="s000-cli")

    assert (tags["op_kind"], tags["cmd_ref"]) == (op_kind, cmd_ref)


@pytest.mark.memory_only
def test_bridge_mode_maps_device_event_to_link_ops(monkeypatch):
    """驗證 bridge 模式下 device_event、target_emit、pause_target 正確映射至 bridge 呼叫。"""
    from lib import daemon_harness

    monkeypatch.setattr(daemon_harness.os, "name", "posix")
    calls: list[tuple[str, Any]] = []

    class FakeBridgeSession:
        def call(self, action: str, params: dict[str, Any] | None = None) -> dict[str, Any]:
            calls.append((action, params))
            return {"status": "ok"}

    h = daemon_harness.DaemonHarness(daemon_harness.HarnessConfig(mode="bridge"))
    h.bridge = FakeBridgeSession()

    h.device_event("remove")
    assert calls[-1] == ("by_id_link_remove", None)

    h.target_emit(b"x")
    assert calls[-1] == ("dut_control", {"msg": {"action": "emit", "payload_b64": "eA=="}})

    h.pause_target(5)
    assert calls[-1] == ("dut_control", {"msg": {"action": "pause_responding", "duration_ms": 5000}})

    monkeypatch.setattr(daemon_harness.os, "name", "nt")
    with pytest.raises(daemon_harness.StepError, match="cap_missing:by_id_link"):
        h.device_event("remove")


@pytest.mark.memory_only
def test_settle_snapshot_retries_until_stable(monkeypatch):
    """驗證 BridgeSession.snapshot(settle=True) 在 offsets 穩定時回傳 settled:True，十輪不穩定則回傳 False。"""
    from lib import bridge_session

    call_count = 0
    barrier_params: list[dict[str, Any]] = []

    def fake_call(action: str, params: dict[str, Any] | None = None) -> dict[str, Any]:
        nonlocal call_count
        if action == "barrier":
            barrier_params.append(dict(params or {}))
            call_count += 1
            offsets = 30 if call_count >= 5 else (10 * ((call_count + 1) // 2) + (call_count % 2))
            return {"status": "ok", "offsets": {"serial_read": offsets}, "settled": True}
        return {"status": "ok"}

    bs = bridge_session.BridgeSession(
        run_id="r1",
        case_id="c1",
        port_id="p1",
        endpoint_spec={"kind": "posix-pty"},
        evidence_dir=pathlib.Path("/tmp"),
        target_json={},
        plan_json=None,
        dut_mode="local-process",
        env={},
        quiesce=False,
    )
    monkeypatch.setattr(bs, "call", fake_call)
    monkeypatch.setattr(bs, "_wal_current_seq", lambda: 42)

    res = bs.snapshot(settle=True)
    assert res["settled"] is True
    assert res["wal_seq"] == 42
    assert barrier_params
    assert all("quiet_ms" not in params or params["quiet_ms"] >= 500 for params in barrier_params)

    call_count = 0

    def fake_call_unstable(action: str, params: dict[str, Any] | None = None) -> dict[str, Any]:
        nonlocal call_count
        if action == "barrier":
            call_count += 1
            return {"status": "ok", "offsets": {"serial_read": call_count}, "settled": True}
        return {"status": "ok"}

    monkeypatch.setattr(bs, "call", fake_call_unstable)
    res_unstable = bs.snapshot(settle=True)
    assert res_unstable["settled"] is False


@pytest.mark.memory_only
def test_profile_login_defaults_and_uart_overrides_are_nested() -> None:
    """驗證 login_regex 的相容預設值保留，uart.* 覆寫合併到 uart 子區段。"""
    import yaml
    from lib import daemon_harness

    h = daemon_harness.DaemonHarness(daemon_harness.HarnessConfig(profile_overrides={
        "login_regex": "(?i)login",
        "uart.baud": 230400,
        "uart.flow_control": "none",
    }))
    profile = yaml.safe_load(h._build_profile_yaml("COM7"))["profiles"]["func-test-template"]

    assert profile["password_regex"] == "(?i)password"
    assert profile["user_env"] == "USER"
    assert profile["pass_env"] == "PASS"
    assert profile["uart"]["baud"] == 230400
    assert profile["uart"]["flow_control"] == "none"
    assert "uart.baud" not in profile


@pytest.mark.memory_only
def test_harness_preserves_bridge_shutdown_result() -> None:
    """驗證 harness 保存 bridge 的 exit code 與關閉 manifest 結果。"""
    from lib import daemon_harness

    expected = {"exit_code": 3, "closed_cleanly": False, "failure": "HARNESS_EVIDENCE_WRITE_FAILED"}

    class FakeBridgeSession:
        def stop(self) -> dict[str, Any]:
            return dict(expected)

    h = daemon_harness.DaemonHarness()
    h.bridge = FakeBridgeSession()
    h.stop()

    assert h.bridge_stop_result == expected


@pytest.mark.memory_only
def test_wire_tail_uses_stream_offsets_and_does_not_join_streams(tmp_path: pathlib.Path) -> None:
    """驗證 WireTail 只串接同一埠世代的連續 offset，並回傳 stream_offset。"""
    import base64
    from lib.bridge_session import WireTail

    wire = tmp_path / "wire.ndjson"
    records = [
        {"seq": 1, "port_id": "p1", "endpoint_generation": 1, "observation": "serial_read", "stream_offset": 0, "payload_b64": base64.b64encode(b"ab").decode()},
        {"seq": 2, "port_id": "p2", "endpoint_generation": 1, "observation": "serial_read", "stream_offset": 0, "payload_b64": base64.b64encode(b"CD").decode()},
        {"seq": 3, "port_id": "p1", "endpoint_generation": 1, "observation": "serial_read", "stream_offset": 2, "payload_b64": base64.b64encode(b"ef").decode()},
    ]
    wire.write_text("".join(json.dumps(row) + "\n" for row in records), encoding="utf-8")
    tail = WireTail(wire)

    assert tail.find(b"ef", observation="serial_read", timeout_s=0) == 2
    assert tail.find(b"bC", observation="serial_read", timeout_s=0) is None

    records[2]["endpoint_generation"] = 2
    wire.write_text("".join(json.dumps(row) + "\n" for row in (records[0], records[2])), encoding="utf-8")
    assert tail.find(b"bc", observation="serial_read", timeout_s=0) is None

    records[2]["endpoint_generation"] = 1
    records[2]["stream_offset"] = 3
    wire.write_text("".join(json.dumps(row) + "\n" for row in (records[0], records[2])), encoding="utf-8")
    assert tail.find(b"bc", observation="serial_read", timeout_s=0) is None


@pytest.mark.process_rpc
def test_lazy_fake_target_import():
    """驗證在無 pty/termios 環境下 import runner 與 daemon_harness 成功，且 fake_target 保持 lazy import。"""
    cmd = [
        sys.executable,
        "-c",
        (
            "import sys; "
            "sys.modules['pty'] = None; "
            "sys.modules['termios'] = None; "
            "import pathlib; "
            f"sys.path.insert(0, r'{FUNC_TEST_DIR}'); "
            "import runner; "
            "from lib import daemon_harness; "
            "assert 'lib.fake_target' not in sys.modules, 'fake_target was eagerly imported'; "
            "print('OK')"
        ),
    ]
    res = subprocess.run(cmd, capture_output=True, text=True, cwd=str(REPO_ROOT))
    assert res.returncode == 0, f"子程序執行失敗:\nstdout: {res.stdout}\nstderr: {res.stderr}"
    assert "OK" in res.stdout


@pytest.mark.memory_only
def test_tools_docker_reads_artifact_env(monkeypatch):
    """驗證 tools/docker 的 uart_harness 與 remote_lab 讀取 SERIALWRAP_CLI_EXE 且 AST 不再引用 fake_target。"""
    import ast
    import importlib.util

    uart_harness_path = REPO_ROOT / "tools" / "docker" / "uart_harness.py"
    remote_lab_path = REPO_ROOT / "tools" / "docker" / "remote_lab.py"

    for path in (uart_harness_path, remote_lab_path):
        tree = ast.parse(path.read_text(encoding="utf-8"))
        for node in ast.walk(tree):
            if isinstance(node, ast.ImportFrom) and node.module:
                assert "fake_target" not in node.module, f"{path.name} 仍自 {node.module} 引用 TargetConfig"

    monkeypatch.setenv("SERIALWRAP_CLI_EXE", "/x/sw")

    spec = importlib.util.spec_from_file_location("uart_harness", uart_harness_path)
    assert spec is not None and spec.loader is not None
    mod = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(mod)
    assert mod._serialwrap_bin() == "/x/sw"


@pytest.mark.memory_only
def test_unresolved_template_fails_closed_with_variable_context():
    """展開後仍殘留 {var.field} 樣板的 cli argv 必須 StepError，且附上對應變數的實際 CLI 回應（不得把字面樣板送進 CLI）。"""
    import runner
    from types import SimpleNamespace

    fake_runner = SimpleNamespace(variables={"delay_cmd": {"ok": False, "error_code": "SESSION_NOT_READY"}})
    with pytest.raises(runner.StepError, match="SESSION_NOT_READY"):
        runner.TestRunner._require_resolved(
            fake_runner, ["cmd", "status", "--cmd-id", "{delay_cmd.cmd_id}"], 7, "cli argv"
        )
    # 已完全解析者不得拋出例外
    runner.TestRunner._require_resolved(
        SimpleNamespace(variables={}), ["cmd", "status", "--cmd-id", "abc"], 7, "cli argv"
    )


@pytest.mark.memory_only
@pytest.mark.parametrize(
    "argv",
    [
        ["cmd", "submit", "--cmd", "echo ${HOME}"],
        ["cmd", "submit", "--cmd", "echo $HOME"],
        ["cmd", "submit", "--cmd", "echo ${A:-b}"],
    ],
)
def test_shell_dollar_brace_forms_are_not_unresolved_templates(argv):
    """DUT 端 shell 參數展開（${HOME}、$HOME、${A:-b}）是字面字串，不是未解析的 harness 樣板，不得被 _require_resolved 提前拒絕。"""
    import runner
    from types import SimpleNamespace

    runner.TestRunner._require_resolved(SimpleNamespace(variables={}), argv, 3, "cli argv")


@pytest.mark.memory_only
@pytest.mark.parametrize(
    "value",
    [
        ["cmd", "status", "--cmd-id", "{after_cmd.cmd_id}"],
        ["cmd", "status", "--cmd-id", "${after_cmd.cmd_id}"],
        ["cmd", "status", "--cmd-id", "{after_cmd}"],
        ["cmd", "submit", "--cmd", "echo ${HOME}", "--x", "{after_cmd.cmd_id}"],
        "{after_cmd.cmd_id}",
    ],
)
def test_unresolved_harness_template_still_fails_closed_next_to_shell_forms(value):
    """修正 ${HOME} 誤判後，未解析的 harness 樣板（含誤加 $ 前綴的點號形式）仍須 StepError；錯誤訊息不得把合法的 shell 形式列為樣板。"""
    import runner
    from types import SimpleNamespace

    with pytest.raises(runner.StepError, match="after_cmd") as excinfo:
        runner.TestRunner._require_resolved(SimpleNamespace(variables={}), value, 7, "cli argv")
    assert "${HOME}" not in str(excinfo.value)


@pytest.mark.memory_only
def test_shell_brace_name_matching_declared_save_as_stays_unresolved():
    """審查 sol 7：${NAME} 若 NAME 為本案例宣告的 save_as，仍是未解析樣板（fail-closed），不得當字面字串送出。"""
    import runner
    from types import SimpleNamespace

    fake = SimpleNamespace(
        variables={"after_cmd": {"ok": False, "error_code": "SESSION_NOT_READY"}},
        tc=SimpleNamespace(steps=[{"save_as": "after_cmd"}]),
    )
    with pytest.raises(runner.StepError, match="after_cmd"):
        runner.TestRunner._require_resolved(fake, ["cmd", "submit", "--cmd", "echo ${after_cmd}"], 3, "cli argv")
    # 未宣告為 save_as 的 ${NAME}（DUT 端 shell 展開）仍為字面字串
    runner.TestRunner._require_resolved(fake, ["cmd", "submit", "--cmd", "echo ${HOME}"], 3, "cli argv")


@pytest.mark.memory_only
def test_expand_does_not_consume_declared_shell_brace_name():
    """`${NAME}` 即使撞到既有 save_as 值，也要保留給 DUT shell 再由 fail-closed 檢查拒絕。"""
    import runner
    from types import SimpleNamespace

    fake = SimpleNamespace(
        variables={"after_cmd": {"ok": False, "error_code": "SESSION_NOT_READY"}},
        tc=SimpleNamespace(steps=[{"save_as": "after_cmd"}]),
    )
    expanded = runner.TestRunner._expand(fake, "echo ${after_cmd}")
    assert expanded == "echo ${after_cmd}"
    with pytest.raises(runner.StepError, match="after_cmd"):
        runner.TestRunner._require_resolved(fake, expanded, 4, "shell command")


# ---------------------------------------------------------------------------
# S1X-gate-accounting（計畫 03 §15.5／I10）：compare:none 的 gate_eligible 定義與 not_applicable 段。
# ---------------------------------------------------------------------------

def _eligibility(**overrides: Any) -> bool:
    import runner

    kwargs: dict[str, Any] = {
        "mode": "bridge", "bridge_eligible": True, "cases_frozen": True, "settle_failure": None,
        "shutdown_failure": None, "compare_mode": "none", "comparison_verdict": None,
        "assert_steps_passed": 2, "not_applicable_steps": [], "ok": True,
    }
    kwargs.update(overrides)
    return runner.compute_gate_eligible(**kwargs)


@pytest.mark.memory_only
def test_compare_none_eligible_only_when_all_asserts_pass_and_no_not_applicable():
    assert _eligibility() is True
    # 失敗的斷言（ok=False）不得成為資格
    assert _eligibility(ok=False) is False
    # 沒有任何斷言實際執行（無證據）不得成為資格
    assert _eligibility(assert_steps_passed=0) is False
    # not_applicable 段（POSIX 上的 segment (c)）永不計入資格
    assert _eligibility(not_applicable_steps=[{"step": 8, "action": "cli"}]) is False
    # 非 bridge、未自測、case 未凍結、settle／shutdown 失敗皆不得成為資格
    assert _eligibility(mode="pty") is False
    assert _eligibility(bridge_eligible=False) is False
    assert _eligibility(cases_frozen=False) is False
    assert _eligibility(settle_failure="x") is False
    assert _eligibility(shutdown_failure="x") is False


@pytest.mark.memory_only
def test_compare_full_still_requires_comparator_pass():
    assert _eligibility(compare_mode="full", comparison_verdict="PASS", assert_steps_passed=0) is True
    assert _eligibility(compare_mode="full", comparison_verdict="FAIL") is False
    assert _eligibility(compare_mode="full", comparison_verdict=None) is False
    assert _eligibility(compare_mode="full", comparison_verdict="PASS", not_applicable_steps=[{"step": 1}]) is False


def _run_bridge_case(tmp_path: pathlib.Path, monkeypatch: pytest.MonkeyPatch, steps: list[dict[str, Any]],
                     *, host: str = "linux", stop_error: BaseException | None = None) -> dict[str, Any]:
    """以假 harness 跑一個 bridge／compare:none 案例，回傳 runner.last_result（並附 run 的回傳值）。"""
    import realhw.deployed_content
    import runner
    from lib import daemon_harness
    from lib.yaml_loader import TestCase

    monkeypatch.setattr(realhw.deployed_content, "measure", lambda *a, **k: {"bundle_tree_sha256": "a" * 64})
    monkeypatch.setattr(realhw.deployed_content, "live_daemon", lambda pid, install: {"pid": pid})
    monkeypatch.setattr(runner, "host_platform", lambda: host)
    monkeypatch.setattr(runner.TestRunner, "_acceptance_cases_info", lambda self: ("d" * 64, True))
    monkeypatch.setattr(runner.TestRunner, "_bridge_snapshot", lambda self, *, settle: {"settled": True})
    monkeypatch.setattr(runner.TestRunner, "_capture_live_daemon", lambda self: None)
    monkeypatch.setattr(runner.TestRunner, "_tool_identity", lambda self: {})
    monkeypatch.setattr(runner.TestRunner, "_write_manifest", lambda self, *a, **k: None)
    monkeypatch.setattr(runner.TestRunner, "_cli",
                        lambda self, argv, timeout=10.0: {"sessions": [{"com": "COM0", "state": "DETACHED"}]})

    def fake_start(self: Any) -> None:
        self._tmpdir = tempfile.TemporaryDirectory(prefix="sw-func-")
        self._root = pathlib.Path(self._tmpdir.name)
        (self._root / "run").mkdir(parents=True, exist_ok=True)
        self._socket_path = str(self._root / "run" / "serialwrapd.sock")
        pathlib.Path(self._socket_path).touch()

    def fake_stop(self: Any) -> None:
        if getattr(self, "_tmpdir", None) is not None:
            self._tmpdir.cleanup()
        if stop_error is not None:
            raise stop_error

    monkeypatch.setattr(daemon_harness.DaemonHarness, "start", fake_start)
    monkeypatch.setattr(daemon_harness.DaemonHarness, "stop", fake_stop)
    monkeypatch.setattr(daemon_harness.DaemonHarness, "wait_endpoint", lambda self, timeout_s=5.0: None)

    case = TestCase(
        name="l15-probe",
        category="l15-scenario",
        severity="critical",
        target={"platform": "shell"},
        profile={},
        env_files={},
        steps=steps,
        bridge={"applicable": True, "only": True, "compare": "none"},
        scenario={"revision": "test"},
    )
    tr = runner.TestRunner(case, mode="bridge", report_dir=tmp_path / "reports")
    returned_ok, message = tr.run()
    return {**tr.last_result, "returned_ok": returned_ok, "message": message}


@pytest.mark.process_rpc
def test_runner_compare_none_failed_assert_is_fail_and_not_eligible(tmp_path, monkeypatch):
    res = _run_bridge_case(tmp_path, monkeypatch, [
        {"action": "assert_state", "selector": "COM0", "expect": {"state": "READY"}},
    ])
    assert res["verdict"] == "FAIL", res
    assert res["gate_eligible"] is False
    assert res["returned_ok"] is False


@pytest.mark.process_rpc
def test_runner_compare_none_passing_asserts_are_eligible(tmp_path, monkeypatch):
    res = _run_bridge_case(tmp_path, monkeypatch, [
        {"action": "assert_state", "selector": "COM0", "expect": {"state": "DETACHED"}},
    ])
    assert res["verdict"] == "PASS", res
    assert res["gate_eligible"] is True
    assert res["returned_ok"] is True


@pytest.mark.process_rpc
def test_runner_posix_not_applicable_segment_is_not_pass(tmp_path, monkeypatch):
    """POSIX 上 platforms:[windows] 的段記為 not_applicable：整體不得 PASS、不得 gate_eligible。"""
    res = _run_bridge_case(tmp_path, monkeypatch, [
        {"action": "assert_state", "selector": "COM0", "expect": {"state": "DETACHED"}},
        {"action": "assert_state", "selector": "COM0", "expect": {"state": "READY"}, "platforms": ["windows"]},
    ], host="linux")
    assert res["verdict"] == "INSUFFICIENT_EVIDENCE", res
    assert res["gate_eligible"] is False
    assert res["returned_ok"] is False
    assert "not_applicable" in res["message"]
    # 結構化欄位：gate 依 not_applicable_steps 與 na_only_gap 判定缺口是否僅為平台不適用。
    # step 為 0-based 步驟索引：第二個步驟（index 1）為 windows 專屬段。
    assert [step["step"] for step in res["not_applicable_steps"]] == [1], res
    assert res["na_only_gap"] is True, res


@pytest.mark.process_rpc
def test_runner_windows_host_runs_segment_and_can_be_eligible(tmp_path, monkeypatch):
    """同一段在 Windows 上實際執行（READY 不成立時 FAIL；成立時 PASS 且 eligible）。"""
    res = _run_bridge_case(tmp_path, monkeypatch, [
        {"action": "assert_state", "selector": "COM0", "expect": {"state": "DETACHED"}},
        {"action": "assert_state", "selector": "COM0", "expect": {"state": "DETACHED"}, "platforms": ["windows"]},
    ], host="windows")
    assert res["verdict"] == "PASS", res
    assert res["gate_eligible"] is True


def _harness_with_tmpdir(tmp_path: pathlib.Path):
    """建立已具 root／證據目錄的 DaemonHarness（不啟動任何行程），供 stop() 的關閉階段測試使用。"""
    from lib import daemon_harness

    h = daemon_harness.DaemonHarness()
    tmpdir = tempfile.TemporaryDirectory(prefix="sw-func-test-")
    h._tmpdir = tmpdir
    h._root = pathlib.Path(tmpdir.name)
    h._evidence_dir = tmp_path / "evidence"
    h._evidence_dir.mkdir(parents=True, exist_ok=True)
    (h._root / "wal").mkdir()
    return h, tmpdir


@pytest.mark.memory_only
def test_stop_retries_tmpdir_removal_without_failing_the_case(monkeypatch, tmp_path):
    """S1X G3 (a)：臨時目錄回收遇 WinError 32 時有界重試；重試成功即無診斷，stop() 不拋出。"""
    from lib import daemon_harness

    monkeypatch.setattr(daemon_harness, "_TMPDIR_REMOVE_DELAY_S", 0.0)
    h, tmpdir = _harness_with_tmpdir(tmp_path)
    real_cleanup = tmpdir.cleanup
    calls = {"n": 0}

    def flaky_cleanup() -> None:
        calls["n"] += 1
        if calls["n"] < 3:
            raise PermissionError(32, "程序無法存取檔案（模擬 WinError 32）")
        real_cleanup()

    monkeypatch.setattr(tmpdir, "cleanup", flaky_cleanup)
    h.stop()
    assert calls["n"] == 3
    assert h.cleanup_diagnostics == []
    assert not os.path.exists(tmpdir.name)
    assert (tmp_path / "evidence" / "wal").is_dir(), "WAL 複本仍須保存於證據目錄"


@pytest.mark.memory_only
def test_stop_records_diagnostic_when_tmpdir_stays_locked(monkeypatch, tmp_path):
    """重試用盡仍無法回收：只寫入 cleanup_diagnostics，不改變案例結果（stop() 不拋出）。"""
    import shutil

    from lib import daemon_harness

    monkeypatch.setattr(daemon_harness, "_TMPDIR_REMOVE_DELAY_S", 0.0)
    h, tmpdir = _harness_with_tmpdir(tmp_path)
    leftover = tmpdir.name

    def always_locked() -> None:
        raise PermissionError(32, "仍被占用（模擬）")

    monkeypatch.setattr(tmpdir, "cleanup", always_locked)
    try:
        h.stop()
        diagnostics = h.cleanup_diagnostics
        assert [item["kind"] for item in diagnostics] == ["tmpdir_remove_failed"], diagnostics
        assert diagnostics[0]["attempts"] == daemon_harness._TMPDIR_REMOVE_ATTEMPTS
        assert "PermissionError" in diagnostics[0]["error"]
        assert diagnostics[0]["path"] == leftover
    finally:
        shutil.rmtree(leftover, ignore_errors=True)


@pytest.mark.memory_only
def test_stop_waits_for_registered_handle_holder(tmp_path):
    """S1X G3 (a)：案例自建的 WAL 讀取 handle 持有者須於回收臨時目錄前結束。"""
    import shutil
    import threading

    h, tmpdir = _harness_with_tmpdir(tmp_path)
    leftover = tmpdir.name
    finished = threading.Event()

    def hold() -> None:
        time.sleep(0.3)
        finished.set()

    holder = threading.Thread(target=hold, name="test-wal-holder", daemon=True)
    holder.start()
    h.register_handle_holder(holder)
    try:
        h.stop()
        assert finished.is_set(), "stop() 必須等待持有者結束後才回收"
        assert h.cleanup_diagnostics == []
        assert not os.path.exists(leftover)
    finally:
        shutil.rmtree(leftover, ignore_errors=True)


@pytest.mark.memory_only
def test_stop_raises_when_daemon_exit_is_unconfirmed(tmp_path):
    """S1X G3 (a)：kill 後仍無法確認 daemon 行程結束 → 以 StepError 拋出（證據完整性不明）；臨時目錄仍嘗試回收。"""
    import shutil

    from lib import daemon_harness

    class StuckProc:
        pid = 4242

        def poll(self) -> None:
            return None

        def terminate(self) -> None:
            pass

        def kill(self) -> None:
            pass

        def wait(self, timeout: float | None = None) -> int:
            raise subprocess.TimeoutExpired(cmd="daemon", timeout=timeout or 0)

    h, tmpdir = _harness_with_tmpdir(tmp_path)
    leftover = tmpdir.name
    h._daemon = StuckProc()
    try:
        with pytest.raises(daemon_harness.StepError, match="未確認結束"):
            h.stop()
        assert h._daemon is None
        assert h._tmpdir is None
        assert not os.path.exists(leftover)
    finally:
        shutil.rmtree(leftover, ignore_errors=True)


@pytest.mark.process_rpc
def test_runner_harness_stop_failure_is_insufficient_and_not_eligible(tmp_path, monkeypatch):
    """關閉失敗的案例：原本 PASS 者判為 INSUFFICIENT_EVIDENCE、不得 gate_eligible，失敗原因寫入診斷。"""
    from lib import daemon_harness

    res = _run_bridge_case(tmp_path, monkeypatch, [
        {"action": "assert_state", "selector": "COM0", "expect": {"state": "DETACHED"}},
    ], stop_error=daemon_harness.StepError("daemon pid=1 未確認結束"))
    assert res["verdict"] == "INSUFFICIENT_EVIDENCE", res
    assert res["gate_eligible"] is False
    assert res["returned_ok"] is False
    assert [item["kind"] for item in res["harness_diagnostics"]] == ["harness_stop_failed"], res


@pytest.mark.process_rpc
def test_runner_harness_stop_failure_keeps_case_fail(tmp_path, monkeypatch):
    """關閉失敗不得覆寫既有 FAIL：案例判定與訊息保留，失敗原因僅記入診斷。"""
    from lib import daemon_harness

    res = _run_bridge_case(tmp_path, monkeypatch, [
        {"action": "assert_state", "selector": "COM0", "expect": {"state": "READY"}},
    ], stop_error=daemon_harness.StepError("daemon pid=1 未確認結束"))
    assert res["verdict"] == "FAIL", res
    assert res["gate_eligible"] is False
    assert "harness" not in res["message"]
    assert [item["kind"] for item in res["harness_diagnostics"]] == ["harness_stop_failed"], res


@pytest.mark.memory_only
def test_main_continues_after_runner_exception_and_writes_report(tmp_path, monkeypatch):
    """S1X G3 (a)：單一案例的 runner 例外不得中止整次執行；每案結束後都寫出報告。"""
    import json

    import runner
    from lib.yaml_loader import TestCase

    def make(name: str) -> TestCase:
        return TestCase(name=name, category="test", severity="low", target={}, profile={}, env_files={}, steps=[], bridge={"applicable": True})

    monkeypatch.setattr(runner, "discover_test_cases", lambda *a, **k: [make("boom-case"), make("ok-case")])
    monkeypatch.setattr(runner.TestRunner, "_write_manifest", lambda self, *a, **k: None)

    def fake_run(self: Any) -> tuple[bool, str]:
        if self.tc.name == "boom-case":
            raise RuntimeError("synthetic crash")
        self.last_result = self._result("PASS", "OK")
        return True, "OK"

    monkeypatch.setattr(runner.TestRunner, "run", fake_run)
    report_dir = tmp_path / "reports"
    # run 已被替身取代；用兩平台都可選取的 bridge 路徑測報告，不會開啟 COM。
    rc = runner.main(["--report-dir", str(report_dir), "--mode", "bridge", "--scenarios",
                      "--daemon-com", "COM20", "--bridge-com", "COM21",
                      "--transport-mode", "virtual_com0com"])
    report = json.loads((report_dir / "func-test-report.json").read_text(encoding="utf-8"))
    assert [row["verdict"] for row in report["results"]] == ["INSUFFICIENT_EVIDENCE", "PASS"], report
    assert "synthetic crash" in report["results"][0]["message"]
    assert rc == 1


@pytest.mark.memory_only
def test_bridge_stdout_is_decoded_explicitly_as_utf8():
    """S1X G3 (c)：bridge 的 stdout 明確以 UTF-8 解碼並 replace，不依系統 locale，且解碼錯誤不終止讀取執行緒。"""
    text = (FUNC_TEST_DIR / "lib" / "bridge_session.py").read_text(encoding="utf-8")
    start = text.index("self.process = subprocess.Popen(")
    call = text[start:text.index(")\n", start)]
    assert 'encoding="utf-8"' in call and 'errors="replace"' in call, call


@pytest.mark.memory_only
def test_func_report_complete_flag_false_midrun_true_only_at_end(tmp_path, monkeypatch):
    """F7：每案中途寫出的報告 complete=false，僅最後一次寫出為 complete=true；逾時或崩潰留下的部分報告不得與完整報告外觀相同。"""
    import json

    import runner
    from lib.yaml_loader import TestCase

    def make(name: str) -> TestCase:
        return TestCase(name=name, category="test", severity="low", target={}, profile={}, env_files={}, steps=[])

    monkeypatch.setattr(runner, "discover_test_cases", lambda *a, **k: [make("a-case"), make("b-case")])
    monkeypatch.setattr(runner.TestRunner, "_write_manifest", lambda self, *a, **k: None)

    def fake_run(self: Any) -> tuple[bool, str]:
        self.last_result = self._result("PASS", "OK")
        return True, "OK"

    monkeypatch.setattr(runner.TestRunner, "run", fake_run)
    seen: list[bool] = []
    real_write = runner._write_summary_report

    def spy(*args: Any, **kwargs: Any) -> Any:
        seen.append(bool(kwargs.get("complete", False)))
        return real_write(*args, **kwargs)

    monkeypatch.setattr(runner, "_write_summary_report", spy)
    report_dir = tmp_path / "reports"
    runner.main(["--report-dir", str(report_dir)])
    report = json.loads((report_dir / "func-test-report.json").read_text(encoding="utf-8"))
    assert seen == [False, False, True], seen
    assert report["complete"] is True
    assert runner.build_summary_report([])["complete"] is False


# ---------------------------------------------------------------------------
# Stage 3 D-PR2a（Stage 3 機制設計 r4 §2.② BR-F1／BR-F2、§3 T-18／T-19／T-19a／T-21a）：
# func-test 產生端在 cli.ndjson 每列寫下 op 脈絡、輪詢宣告與命令關聯。
# 替身 CLI 只換掉 lib.cli_client 的子行程層：runner 的 _cli、cli_run 的落盤與 harness 收尾都走真實程式碼，
# 不啟動任何 daemon；判定一律讀落盤的 cli.ndjson，不看 runner 的記憶體狀態。
# ---------------------------------------------------------------------------

_FAKE_CLI = "sw-fake-cli"
_CLI_TIMEOUT = object()  # 替身 CLI 回應此值時，模擬子行程逾時（cli_run 的 CLI_TIMEOUT 分支）


class _RawStdout(str):
    """替身 CLI 原樣輸出的 stdout（走 cli_run 的空輸出或非 JSON 分支）。"""
_DPR2A_ROW_KEYS = ("op_id", "step_index", "action", "op_kind", "parent_op_id", "poll", "argv_template")


class _ScriptedCli:
    """腳本化回應的替身 CLI：依 runner 層 argv 與該 argv 的呼叫序號（0 起算）回應，並依序記錄每次呼叫。"""

    def __init__(self, respond: Any) -> None:
        import threading

        self._respond = respond
        self._lock = threading.Lock()
        self._seen: dict[tuple[str, ...], int] = {}
        self.calls: list[list[str]] = []

    def run(self, full_argv: list[str], **kwargs: Any) -> Any:
        from types import SimpleNamespace

        assert list(full_argv[:1]) == [_FAKE_CLI] and full_argv[1] in ("--socket", "--endpoint"), full_argv
        argv = [str(item) for item in full_argv[3:]]
        with self._lock:
            self.calls.append(argv)
            nth = self._seen.get(tuple(argv), 0)
            self._seen[tuple(argv)] = nth + 1
        if argv == ["daemon", "status"]:
            reply: Any = {"ok": True, "pid": 4242}
        elif argv == ["daemon", "stop"]:
            reply = {"ok": True}
        else:
            reply = self._respond(argv, nth)
        if reply is _CLI_TIMEOUT:
            raise subprocess.TimeoutExpired(cmd=list(full_argv), timeout=kwargs.get("timeout"))
        if isinstance(reply, _RawStdout):
            return SimpleNamespace(returncode=1, stdout=str(reply), stderr="")
        assert isinstance(reply, dict), (argv, reply)
        return SimpleNamespace(
            returncode=0 if reply.get("ok") else 1,
            stdout=json.dumps(reply, ensure_ascii=False),
            stderr="",
        )


class _FakeDaemonProc:
    """替身 daemon 行程物件（不啟動任何行程）：讓真實的 harness.stop() 走送出 `daemon stop` 的收尾路徑。"""

    pid = 4242

    def __init__(self) -> None:
        self.returncode: int | None = None

    def poll(self) -> int | None:
        return self.returncode

    def terminate(self) -> None:
        self.returncode = 0

    def kill(self) -> None:
        self.returncode = -9

    def wait(self, timeout: float | None = None) -> int:
        if self.returncode is None:
            self.returncode = 0
        return self.returncode


def _row_cli_argv(row: dict[str, Any]) -> list[str]:
    """落盤列的 runner 層 argv（去掉替身執行檔與 endpoint 參數；逾時分支現行只寫 runner 層 argv）。"""
    argv = [str(item) for item in (row.get("argv") or [])]
    return argv[3:] if argv[:1] == [_FAKE_CLI] else argv


def _run_scripted_case(
    tmp_path: pathlib.Path,
    monkeypatch: pytest.MonkeyPatch,
    steps: list[dict[str, Any]],
    respond: Any,
    *,
    wrap_cli_run: Any = None,
) -> Any:
    """以替身 CLI 跑一個 bridge／compare:none 案例，回傳落盤的 cli.ndjson 列、替身 CLI 的呼叫紀錄與步驟結果。"""
    from types import SimpleNamespace

    import realhw.deployed_content
    import runner
    from lib import artifact_identity, cli_client, daemon_harness
    from lib.yaml_loader import TestCase

    fake = _ScriptedCli(respond)
    monkeypatch.setattr(cli_client, "resolve_cli_command", lambda: [_FAKE_CLI])
    monkeypatch.setattr(cli_client, "subprocess", SimpleNamespace(
        run=fake.run, PIPE=subprocess.PIPE, TimeoutExpired=subprocess.TimeoutExpired,
    ))
    if wrap_cli_run is not None:
        wrapped = wrap_cli_run(cli_client.cli_run)
        monkeypatch.setattr(cli_client, "cli_run", wrapped)
        monkeypatch.setattr(runner, "cli_run", wrapped)
    monkeypatch.setattr(realhw.deployed_content, "measure", lambda *a, **k: {"bundle_tree_sha256": "a" * 64})
    monkeypatch.setattr(realhw.deployed_content, "live_daemon", lambda pid, install: {"pid": pid})
    monkeypatch.setattr(artifact_identity, "collect_artifacts", lambda *a, **k: {})
    monkeypatch.setattr(runner.TestRunner, "_acceptance_cases_info", lambda self: ("d" * 64, True))
    monkeypatch.setattr(runner.TestRunner, "_bridge_snapshot", lambda self, *, settle: {"settled": True})
    monkeypatch.setattr(runner.TestRunner, "_tool_identity", lambda self: {})
    monkeypatch.setattr(runner.TestRunner, "_write_manifest", lambda self, *a, **k: None)
    monkeypatch.setattr(daemon_harness, "_REAL_POPEN", _FakeDaemonProc)

    def fake_start(self: Any, before_daemon: Any = None) -> None:
        self._tmpdir = tempfile.TemporaryDirectory(prefix="sw-dpr2a-")
        self._root = pathlib.Path(self._tmpdir.name)
        self._evidence_dir = pathlib.Path(self.config.evidence_dir)
        self._evidence_dir.mkdir(parents=True, exist_ok=True)
        self.endpoint = str(self._root / "sw.sock")
        self._daemon = _FakeDaemonProc()
        self._started = True

    monkeypatch.setattr(daemon_harness.DaemonHarness, "start", fake_start)

    case = TestCase(
        name="dpr2a-probe",
        category="l15-scenario",
        severity="critical",
        target={"platform": "shell"},
        profile={},
        env_files={},
        steps=steps,
        bridge={"applicable": True, "only": True, "compare": "none"},
        scenario={"revision": "test"},
    )
    tr = runner.TestRunner(case, mode="bridge", report_dir=tmp_path / "reports")
    returned_ok, message = tr.run()
    cli_path = tr.run_dir / "cli.ndjson"
    rows = [json.loads(line) for line in cli_path.read_text(encoding="utf-8").splitlines() if line.strip()] \
        if cli_path.exists() else []
    return SimpleNamespace(
        rows=rows,
        calls=list(fake.calls),
        verdict=tr.last_result.get("verdict"),
        message=message,
        returned_ok=returned_ok,
    )


def _assert_one_row_per_call(res: Any, *, ordered: bool = True) -> None:
    """每次呼叫恰好落盤一列：不寫補充列、不漏列。"""
    row_argvs = [_row_cli_argv(row) for row in res.rows]
    if ordered:
        assert row_argvs == res.calls, (row_argvs, res.calls)
    else:
        assert sorted(row_argvs) == sorted(res.calls), (row_argvs, res.calls)


def _assert_row_context_keys(row: dict[str, Any]) -> None:
    missing = [key for key in _DPR2A_ROW_KEYS if key not in row]
    assert missing == [], f"cli.ndjson 列缺少 op 脈絡欄位 {missing}：{row}"
    assert isinstance(row["op_id"], str) and row["op_id"], row


def _poll_rows(rows: list[dict[str, Any]], op_id: str) -> list[dict[str, Any]]:
    return [row for row in rows if row.get("op_id") == op_id]


_T18_SUBMIT = ["cmd", "submit", "--selector", "COM0", "--cmd", "echo probe"]


def _t18_scenario(name: str) -> dict[str, Any]:
    """T-18 的四種情境：輪詢 handler、其 op_id、預期的 final 位置與步驟結果。"""
    if name == "ready_on_third":
        def respond(argv: list[str], nth: int) -> Any:
            if argv == ["session", "list"]:
                # 前兩次查不到 READY：分別走 cli_run 的空輸出與非 JSON 分支，這兩個分支也要寫入 op 脈絡與 poll.final
                if nth == 0:
                    return _RawStdout("")
                if nth == 1:
                    return _RawStdout("not-json")
                return {"ok": True, "sessions": [{"com": "COM0", "state": "READY"}]}
            if argv == ["wal", "current-seq"]:
                return {"ok": True, "seq": 7}
            raise AssertionError(argv)

        return {
            "steps": [
                {"action": "wait_ready", "selector": "COM0", "timeout_s": 10.0},
                {"action": "cli", "argv": ["wal", "current-seq"]},
            ],
            "respond": respond,
            "poll_op": ("s000-wait_ready", 0, "wait_ready"),
            "finals": [False, False, True],
            "op_kind": None,
            "cmd_ref": None,
            "plain_ops": {"s001-cli": (1, "cli")},
            "verdict": "PASS",
            "message": None,
        }
    if name == "timeout_no_final":
        def respond(argv: list[str], nth: int) -> Any:
            if argv == ["session", "list"]:
                return {"ok": True, "sessions": [{"com": "COM0", "state": "ATTACHED"}]}
            raise AssertionError(argv)

        return {
            "steps": [{"action": "wait_ready", "selector": "COM0", "timeout_s": 0.4}],
            "respond": respond,
            "poll_op": ("s000-wait_ready", 0, "wait_ready"),
            "finals": None,  # 期限到而離開：至少一列，且沒有任何一列為 final
            "op_kind": None,
            "cmd_ref": None,
            "plain_ops": {},
            "verdict": "FAIL",
            "message": "wait_ready 逾時",
        }
    if name == "error_is_normal_terminal":
        def respond(argv: list[str], nth: int) -> Any:
            if argv == _T18_SUBMIT:
                return {"ok": True, "cmd_id": "c-err-1"}
            if argv == ["cmd", "status", "--cmd-id", "c-err-1"]:
                if nth == 0:
                    return {"ok": True, "command": {"cmd_id": "c-err-1", "status": "running"}}
                return {"ok": True, "command": {"cmd_id": "c-err-1", "status": "error", "error_code": "PROMPT_TIMEOUT"}}
            raise AssertionError(argv)

        return {
            "steps": [
                {"action": "cli", "argv": list(_T18_SUBMIT), "save_as": "sub"},
                {"action": "wait_command_done", "cmd_id": "{sub.cmd_id}", "timeout_s": 10.0},
            ],
            "respond": respond,
            "poll_op": ("s001-wait_command_done", 1, "wait_command_done"),
            "finals": [False, True],
            "op_kind": "status",
            "cmd_ref": "c-err-1",
            "plain_ops": {"s000-cli": (0, "cli")},
            "verdict": "PASS",
            "message": None,
        }
    if name == "response_failure_exit":
        def respond(argv: list[str], nth: int) -> Any:
            if argv == _T18_SUBMIT:
                return {"ok": True, "cmd_id": "c-res-1"}
            if argv == ["cmd", "status", "--cmd-id", "c-res-1"]:
                if nth == 0:
                    return {"ok": True, "command": {"cmd_id": "c-res-1", "status": "running"}}
                return {"ok": True, "command": {"cmd_id": "c-res-1"}}  # 缺 command.status
            raise AssertionError(argv)

        return {
            "steps": [
                {"action": "cli", "argv": list(_T18_SUBMIT), "save_as": "sub"},
                {"action": "assert_command_resolved", "from": "sub", "payload": "echo probe", "timeout_s": 10.0},
            ],
            "respond": respond,
            "poll_op": ("s001-assert_command_resolved", 1, "assert_command_resolved"),
            "finals": [False, True],
            "op_kind": "status",
            "cmd_ref": "c-res-1",
            "plain_ops": {"s000-cli": (0, "cli")},
            "verdict": "FAIL",
            "message": "缺少 command.status",
        }
    raise AssertionError(name)


@pytest.mark.memory_only
@pytest.mark.parametrize(
    "scenario",
    ["ready_on_third", "timeout_no_final", "error_is_normal_terminal", "response_failure_exit"],
)
def test_cli_rows_carry_op_context(tmp_path, monkeypatch, scenario):
    """T-18（BR-F1）：每列帶 op 脈絡；輪詢列的 poll.final 只標在依回應結束迴圈的那一筆，期限到而離開時沒有 final。"""
    spec = _t18_scenario(scenario)
    res = _run_scripted_case(tmp_path, monkeypatch, spec["steps"], spec["respond"])

    _assert_one_row_per_call(res)
    assert res.rows, "替身 CLI 沒有任何落盤列"
    for row in res.rows:
        _assert_row_context_keys(row)
        assert row["parent_op_id"] is None, row  # 本情境沒有 parallel
        if row.get("op_kind") != "submit":
            assert "cmd_origin" not in row, row  # cmd_origin 只出現在 op_kind=submit 的列
    # 前導 daemon status 與 harness 收尾 daemon stop
    assert _row_cli_argv(res.rows[0]) == ["daemon", "status"]
    assert res.rows[0]["op_id"] == "__preamble__", res.rows[0]
    assert res.rows[0]["poll"] is None and res.rows[0]["op_kind"] is None, res.rows[0]
    assert _row_cli_argv(res.rows[-1]) == ["daemon", "stop"]
    assert res.rows[-1]["op_id"] == "__teardown__", res.rows[-1]
    assert res.rows[-1]["poll"] is None and res.rows[-1]["op_kind"] is None, res.rows[-1]

    # 一般 cli 步驟：非輪詢，poll 為 null
    for op_id, (step_index, action) in spec["plain_ops"].items():
        plain = _poll_rows(res.rows, op_id)
        assert len(plain) == 1, (op_id, res.rows)
        assert plain[0]["step_index"] == step_index and plain[0]["action"] == action, plain[0]
        assert plain[0]["poll"] is None, plain[0]

    # 輪詢 handler 的列
    op_id, step_index, action = spec["poll_op"]
    polled = _poll_rows(res.rows, op_id)
    assert polled, f"找不到 {op_id} 的列：{res.rows}"
    for row in polled:
        assert row["step_index"] == step_index and row["action"] == action, row
        assert row["op_kind"] == spec["op_kind"], row
        assert row.get("cmd_ref") == spec["cmd_ref"], row
        poll = row["poll"]
        assert isinstance(poll, dict), row
        assert isinstance(poll.get("key"), str) and poll["key"], row
        assert isinstance(poll.get("final"), bool), row
    assert len({row["poll"]["key"] for row in polled}) == 1, polled
    assert [row["poll"]["attempt"] for row in polled] == list(range(len(polled))), polled
    finals = [row["poll"]["final"] for row in polled]
    if spec["finals"] is None:
        assert finals and not any(finals), finals
    else:
        assert finals == spec["finals"], finals

    assert res.verdict == spec["verdict"], (res.verdict, res.message)
    if spec["message"] is not None:
        assert spec["message"] in res.message, res.message


@pytest.mark.memory_only
def test_parallel_rows_tagged_per_substep_thread(tmp_path, monkeypatch):
    """T-19（BR-F1）：parallel 3 個子步驟以事件同步交錯執行；每列的 op_id 等於自己所屬的子步驟，
    parent_op_id 等於該 parallel 步驟；parallel 外的列 parent_op_id 為 null。

    交錯的製造：3 個子步驟各自的第 1 次查詢在替身 CLI 內以 Barrier 會合（3 個查詢同時在途），
    放行後各自再查 1 次。第 2 次查詢的標記在 3 個子步驟都已進入後才取得，所以 op 脈絡若不是執行緒區域就會標錯。
    """
    import threading

    lanes = ("lane-0", "lane-1", "lane-2")
    barrier = threading.Barrier(len(lanes), timeout=10.0)
    barrier_errors: list[str] = []

    def respond(argv: list[str], nth: int) -> Any:
        if argv in (["probe", "pre"], ["probe", "post"]):
            return {"ok": True}
        if argv[:1] == ["probe"] and argv[1] in lanes:
            if nth == 0:
                try:
                    barrier.wait()
                except threading.BrokenBarrierError as exc:
                    barrier_errors.append(f"{argv[1]}: {type(exc).__name__}")
                return {"ok": True, "state": "wait"}
            return {"ok": True, "state": "go"}
        raise AssertionError(argv)

    steps = [
        {"action": "cli", "argv": ["probe", "pre"]},
        {"action": "parallel", "steps": [
            {"action": "wait_cli_until", "argv": ["probe", lane], "json_path": "state", "equals": "go",
             "interval_s": 0, "timeout_s": 15.0}
            for lane in lanes
        ]},
        {"action": "cli", "argv": ["probe", "post"]},
    ]
    res = _run_scripted_case(tmp_path, monkeypatch, steps, respond)

    assert barrier_errors == [], barrier_errors
    # 交錯確實發生：3 個子步驟的第 1 次查詢都在任何第 2 次查詢之前進入替身 CLI
    lane_calls = [argv[1] for argv in res.calls if argv[:1] == ["probe"] and argv[1] in lanes]
    assert sorted(lane_calls[:3]) == sorted(lanes) and sorted(lane_calls[3:]) == sorted(lanes), lane_calls
    _assert_one_row_per_call(res, ordered=False)

    expected_outside = {
        ("daemon", "status"): "__preamble__",
        ("probe", "pre"): "s000-cli",
        ("probe", "post"): "s002-cli",
        ("daemon", "stop"): "__teardown__",
    }
    seen_lanes: dict[str, int] = {}
    for row in res.rows:
        _assert_row_context_keys(row)
        argv = tuple(_row_cli_argv(row))
        if argv in expected_outside:
            assert row["op_id"] == expected_outside[argv], row
            assert row["parent_op_id"] is None, row
            continue
        lane = argv[1]
        sub_idx = lanes.index(lane)
        seen_lanes[lane] = seen_lanes.get(lane, 0) + 1
        assert row["op_id"] == f"s{100 + sub_idx:03d}-wait_cli_until", row
        assert row["parent_op_id"] == "s001-parallel", row
        assert row["step_index"] == 100 + sub_idx and row["action"] == "wait_cli_until", row
    assert seen_lanes == {lane: 2 for lane in lanes}, seen_lanes
    assert res.verdict == "PASS", (res.verdict, res.message)


_T19A_SUBMIT = ["cmd", "submit", "--selector", "COM0", "--cmd", "echo lineage"]


def _only_row(rows: list[dict[str, Any]], argv: list[str]) -> dict[str, Any]:
    matched = [row for row in rows if _row_cli_argv(row) == argv]
    assert len(matched) == 1, (argv, rows)
    return matched[0]


def _assert_annotate_raises_rows(res: Any, sabotaged: list[list[str]]) -> None:
    """T-19a annotate_raises 的落盤判定。

    第 1 次 status 回應已是 `done`，但 annotate 拋例外，落盤為 `poll.final=False`；handler 依回傳的 final
    離開迴圈、不另算條件（BR-F1），所以必須再查一次，第 2 次才標 final 並正常完成。
    舊有「看 command.status 就離開」而忽略 final 的實作只會查 1 次，在此轉紅。
    """
    assert len(sabotaged) == 2, sabotaged
    submit_row = _only_row(res.rows, _T19A_SUBMIT)
    assert submit_row.get("annotate_error"), submit_row
    assert submit_row["op_kind"] == "submit", submit_row
    assert "cmd_origin" in submit_row and submit_row["cmd_origin"] is None, submit_row

    status_rows = [row for row in res.rows if _row_cli_argv(row)[:2] == ["cmd", "status"]]
    assert len(status_rows) == 2, f"annotate 失敗的那筆 final 為假，handler 應再查一次：{res.rows}"
    first, second = status_rows
    assert first.get("annotate_error"), first
    assert "annotate_error" not in second, second
    for row in status_rows:
        assert row["op_kind"] == "status" and row.get("cmd_ref") == "c-ann-1", row
        assert "cmd_origin" not in row, row
        assert isinstance(row.get("poll"), dict), row
    assert len({row["poll"].get("key") for row in status_rows}) == 1, status_rows
    assert [row["poll"].get("attempt") for row in status_rows] == [0, 1], status_rows
    assert [row["poll"].get("final") for row in status_rows] == [False, True], status_rows

    # 只有被注入的兩筆帶 annotate_error；其餘列（前導、收尾、第 2 次 status）沒有這個欄位
    flagged = [_row_cli_argv(row) for row in res.rows if "annotate_error" in row]
    assert flagged == [_T19A_SUBMIT, ["cmd", "status", "--cmd-id", "c-ann-1"]], flagged
    assert res.verdict == "PASS", (res.verdict, res.message)


@pytest.mark.memory_only
@pytest.mark.parametrize(
    "scenario",
    ["accepted_submit", "rejected_submit", "timeout_submit", "status_query", "cancel_linked",
     "nested_template", "annotate_raises"],
)
def test_cli_rows_carry_cmd_lineage(tmp_path, monkeypatch, scenario):
    """T-19a（BR-F1／BR-F7）：op_kind、cmd_ref、cmd_origin 由產生端寫入落盤列；一律讀 cli.ndjson 判定。"""
    wrap_cli_run = None
    if scenario == "accepted_submit":
        def respond(argv: list[str], nth: int) -> Any:
            assert argv == _T19A_SUBMIT, argv
            return {"ok": True, "cmd_id": "c-acc-1"}

        steps = [{"action": "cli", "argv": list(_T19A_SUBMIT)}]
    elif scenario == "rejected_submit":
        def respond(argv: list[str], nth: int) -> Any:
            assert argv == _T19A_SUBMIT, argv
            return {"ok": False, "error_code": "CMD_CONTAINS_NEWLINE"}

        steps = [{"action": "cli", "argv": list(_T19A_SUBMIT)}]
    elif scenario == "timeout_submit":
        def respond(argv: list[str], nth: int) -> Any:
            assert argv == _T19A_SUBMIT, argv
            return _CLI_TIMEOUT

        steps = [{"action": "cli", "argv": list(_T19A_SUBMIT)}]
    elif scenario in ("status_query", "cancel_linked"):
        sub = "status" if scenario == "status_query" else "cancel"
        cmd_id = "c-st-1" if scenario == "status_query" else "c-cn-1"

        def respond(argv: list[str], nth: int) -> Any:
            if argv == _T19A_SUBMIT:
                return {"ok": True, "cmd_id": cmd_id}
            if argv == ["cmd", "status", "--cmd-id", cmd_id]:
                return {"ok": True, "command": {"cmd_id": cmd_id, "status": "done"}}
            if argv == ["cmd", "cancel", "--cmd-id", cmd_id]:
                # cancel 的回應也帶 cmd_id，但沒有 command 物件（G1 l15-delayed-reply 的形狀）
                return {"ok": False, "error_code": "CMD_NOT_CANCELABLE", "cmd_id": cmd_id}
            raise AssertionError(argv)

        steps = [
            {"action": "cli", "argv": list(_T19A_SUBMIT), "save_as": "a"},
            {"action": "cli", "argv": ["cmd", sub, "--cmd-id", "{a.cmd_id}"]},
        ]
    elif scenario == "nested_template":
        def respond(argv: list[str], nth: int) -> Any:
            if argv == _T19A_SUBMIT:
                return {"ok": True, "cmd_id": f"c-w-{nth + 1}"}
            if argv[:3] == ["cmd", "status", "--cmd-id"]:
                return {"ok": True, "command": {"cmd_id": argv[3], "status": "done"}}
            raise AssertionError(argv)

        steps = [{"action": "repeat", "count": 2, "steps": [
            {"action": "cli", "argv": list(_T19A_SUBMIT), "save_as": "w_{repeat.index}"},
            {"action": "cli", "argv": ["cmd", "status", "--cmd-id", "{w_{repeat.index}.cmd_id}"]},
        ]}]
    elif scenario == "annotate_raises":
        def respond(argv: list[str], nth: int) -> Any:
            if argv == _T19A_SUBMIT:
                return {"ok": True, "cmd_id": "c-ann-1"}
            if argv == ["cmd", "status", "--cmd-id", "c-ann-1"]:
                return {"ok": True, "command": {"cmd_id": "c-ann-1", "status": "done"}}
            raise AssertionError(argv)

        sabotaged: list[list[str]] = []

        def wrap_cli_run(real: Any) -> Any:
            def boom(result: Any) -> dict[str, Any]:
                raise RuntimeError("annotate 注入失敗")

            def wrapper(argv: list[str], **kwargs: Any) -> Any:
                # 只對 submit 與第 1 次 status 查詢注入會拋例外的 annotate；其餘呼叫原樣交給 cli_run
                target = list(argv) == _T19A_SUBMIT or (
                    list(argv[:2]) == ["cmd", "status"]
                    and not any(prev[:2] == ["cmd", "status"] for prev in sabotaged)
                )
                if target:
                    sabotaged.append(list(argv))
                    kwargs["annotate"] = boom
                return real(argv, **kwargs)

            return wrapper

        steps = [
            {"action": "cli", "argv": list(_T19A_SUBMIT), "save_as": "a"},
            {"action": "wait_command_done", "cmd_id": "{a.cmd_id}", "timeout_s": 10.0},
        ]
    else:
        raise AssertionError(scenario)

    res = _run_scripted_case(tmp_path, monkeypatch, steps, respond, wrap_cli_run=wrap_cli_run)
    _assert_one_row_per_call(res)
    for row in res.rows:
        _assert_row_context_keys(row)  # 含逾時分支：呼叫前的欄位一律寫入

    if scenario == "accepted_submit":
        row = _only_row(res.rows, _T19A_SUBMIT)
        assert row["op_kind"] == "submit", row
        assert row.get("cmd_origin") == "c-acc-1", row
        assert row.get("cmd_ref") is None, row
    elif scenario in ("rejected_submit", "timeout_submit"):
        row = _only_row(res.rows, _T19A_SUBMIT)
        if scenario == "timeout_submit":
            assert row.get("error_code") == "CLI_TIMEOUT", row
        assert row["op_kind"] == "submit", row
        assert "cmd_origin" in row and row["cmd_origin"] is None, row
    elif scenario == "status_query":
        submit_row = _only_row(res.rows, _T19A_SUBMIT)
        assert submit_row["op_kind"] == "submit" and submit_row.get("cmd_origin") == "c-st-1", submit_row
        row = _only_row(res.rows, ["cmd", "status", "--cmd-id", "c-st-1"])
        assert row["op_kind"] == "status", row
        assert row.get("cmd_ref") == "c-st-1", row
        assert "cmd_origin" not in row, row
        assert row.get("argv_template") == ["cmd", "status", "--cmd-id", "{a.cmd_id}"], row
    elif scenario == "cancel_linked":
        submit_rows = [row for row in res.rows if row.get("op_kind") == "submit"]
        assert [row.get("cmd_origin") for row in submit_rows] == ["c-cn-1"], submit_rows
        row = _only_row(res.rows, ["cmd", "cancel", "--cmd-id", "c-cn-1"])
        assert row["op_kind"] == "linked", row
        assert row.get("cmd_ref") == "c-cn-1", row
        assert "cmd_origin" not in row, row  # 回應帶 cmd_id 也不是命令來源
    elif scenario == "nested_template":
        submit_rows = [row for row in res.rows if _row_cli_argv(row) == _T19A_SUBMIT]
        assert [row.get("op_kind") for row in submit_rows] == ["submit", "submit"], submit_rows
        assert [row.get("cmd_origin") for row in submit_rows] == ["c-w-1", "c-w-2"], submit_rows
        status_rows = [row for row in res.rows if _row_cli_argv(row)[:2] == ["cmd", "status"]]
        assert [_row_cli_argv(row)[3] for row in status_rows] == ["c-w-1", "c-w-2"], status_rows
        for row in status_rows:
            assert row["op_kind"] == "status", row
            assert row.get("argv_template") == ["cmd", "status", "--cmd-id", "{w_{repeat.index}.cmd_id}"], row
            assert "cmd_origin" not in row, row
        assert [row.get("cmd_ref") for row in status_rows] == ["c-w-1", "c-w-2"], status_rows
    elif scenario == "annotate_raises":
        _assert_annotate_raises_rows(res, sabotaged)


_P42_POLL_HANDLERS = (
    "_step_wait_ready",
    "_step_wait_command_done",
    "_step_wait_state",
    "_step_wait_cli_until",
    "_step_assert_command_resolved",
    "_step_attach_console",
)


def _collect_step_cli_calls(node: ast.AST, method: str, in_loop: bool, out: list[tuple[str, int, bool, ast.Call]]) -> None:
    """收集 `self._cli(...)` 呼叫與其是否位於迴圈本體內（for／while 本體、while 條件、comprehension）。

    巢狀 def／lambda 自成範圍，迴圈狀態重新起算；for 的 iter 與迴圈的 else 只執行一次，不算迴圈內。
    """
    if isinstance(node, ast.Call) and isinstance(node.func, ast.Attribute) and node.func.attr == "_cli":
        out.append((method, node.lineno, in_loop, node))
    if isinstance(node, (ast.For, ast.AsyncFor)):
        _collect_step_cli_calls(node.iter, method, in_loop, out)
        for child in node.body:
            _collect_step_cli_calls(child, method, True, out)
        for child in node.orelse:
            _collect_step_cli_calls(child, method, in_loop, out)
        return
    if isinstance(node, ast.While):
        _collect_step_cli_calls(node.test, method, True, out)
        for child in node.body:
            _collect_step_cli_calls(child, method, True, out)
        for child in node.orelse:
            _collect_step_cli_calls(child, method, in_loop, out)
        return
    if isinstance(node, (ast.ListComp, ast.SetComp, ast.DictComp, ast.GeneratorExp)):
        for child in ast.iter_child_nodes(node):
            _collect_step_cli_calls(child, method, True, out)
        return
    if isinstance(node, (ast.FunctionDef, ast.AsyncFunctionDef, ast.Lambda)):
        for child in ast.iter_child_nodes(node):
            _collect_step_cli_calls(child, method, False, out)
        return
    for child in ast.iter_child_nodes(node):
        _collect_step_cli_calls(child, method, in_loop, out)


def _is_poll_spec_with_until(value: ast.AST) -> bool:
    if not isinstance(value, ast.Call):
        return False
    func = value.func
    name = func.id if isinstance(func, ast.Name) else func.attr if isinstance(func, ast.Attribute) else None
    if name != "PollSpec":
        return False
    until = next((kw.value for kw in value.keywords if kw.arg == "until"), None)
    if until is None and len(value.args) >= 3:
        until = value.args[2]
    return until is not None and not (isinstance(until, ast.Constant) and until.value is None)


@pytest.mark.memory_only
def test_runner_loop_cli_calls_declare_poll():
    """T-21a（BR-F2）：AST 掃描 runner 的 `_step_*`；迴圈內的 `_cli` 必須帶 `poll=PollSpec(..., until)`，迴圈外的不得帶。"""
    import inspect

    import runner

    tree = ast.parse((FUNC_TEST_DIR / "runner.py").read_text(encoding="utf-8"))
    runner_cls = next(
        (node for node in tree.body if isinstance(node, ast.ClassDef) and node.name == "TestRunner"), None
    )
    assert runner_cls is not None
    calls: list[tuple[str, int, bool, ast.Call]] = []
    for fn in runner_cls.body:
        if isinstance(fn, (ast.FunctionDef, ast.AsyncFunctionDef)) and fn.name.startswith("_step_"):
            for stmt in fn.body:
                _collect_step_cli_calls(stmt, fn.name, False, calls)

    # 防止空轉：P-42 的 6 個輪詢 handler 都必須仍有迴圈內的 _cli 呼叫被掃到
    loop_handlers = {method for method, _line, in_loop, _call in calls if in_loop}
    assert set(_P42_POLL_HANDLERS) <= loop_handlers, sorted(set(_P42_POLL_HANDLERS) - loop_handlers)

    problems: list[str] = []
    for method, line, in_loop, call in calls:
        poll_kw = next((kw for kw in call.keywords if kw.arg == "poll"), None)
        if in_loop and poll_kw is None:
            problems.append(f"{method}:{line} 迴圈內的 _cli 未宣告 poll=")
        elif in_loop and not _is_poll_spec_with_until(poll_kw.value):
            problems.append(f"{method}:{line} poll= 不是帶 until 的 PollSpec")
        elif not in_loop and poll_kw is not None:
            problems.append(f"{method}:{line} 迴圈外的 _cli 不得帶 poll=")
    poll_spec = getattr(runner, "PollSpec", None)
    if poll_spec is None:
        problems.append("runner 沒有 PollSpec")
    else:
        params = list(inspect.signature(poll_spec).parameters)
        if params[:3] != ["key", "attempt", "until"]:
            problems.append(f"PollSpec 的欄位應為 (key, attempt, until)，實際為 {params}")
    assert problems == [], "\n".join(problems)


class _NonAtomicAppend:
    """模擬 Windows 的附加寫入：先取檔尾位置、再寫到該位置，兩步之間可被另一個執行緒插入。

    ``barrier`` 讓沒有互斥的兩個寫入者必定停在同一個檔尾位置，後寫的蓋掉先寫的；有互斥時第二個寫入者進不來，
    第一個等到上限後自行往下寫（只在這個正確情況下才會用到等待上限）。
    """

    def __init__(self, path: pathlib.Path, barrier: threading.Barrier) -> None:
        self._path, self._barrier = path, barrier

    def __enter__(self) -> "_NonAtomicAppend":
        return self

    def __exit__(self, *exc: Any) -> None:
        return None

    def flush(self) -> None:
        return None

    def write(self, text: str) -> int:
        end = self._path.stat().st_size
        try:
            # 判準：0.5 秒是受測輸入（保留不放長）。有互斥時第二個寫入端到不了 barrier，本來就要逾時；
            # 放長只會讓每次寫入白等。
            self._barrier.wait(timeout=0.5)
        except threading.BrokenBarrierError:
            pass
        with io.open(self._path, "r+b") as raw:
            raw.seek(end)
            raw.write(text.encode("utf-8"))
        return len(text)


@pytest.mark.memory_only
@pytest.mark.parametrize("writer", ["cli", "correlation", "external_control"])
def test_parallel_evidence_appends_never_lose_rows(tmp_path, monkeypatch, writer):
    """parallel 子步驟同時落盤時每次呼叫都要留下一列（PR 403 的 pytest-windows 紅燈：`cli.ndjson` 少一列）。

    Windows 的附加寫入不是原子的；三個由子執行緒共用的證據檔都必須在行程內互斥，correlation 的 `seq` 也不得重複。
    """
    from types import SimpleNamespace

    import runner
    from lib import cli_client

    name = {"cli": "cli.ndjson", "correlation": "correlation.ndjson",
            "external_control": "control.external.ndjson"}[writer]
    target = tmp_path / name
    target.touch()
    barrier = threading.Barrier(2)
    real_open, real_path_open = io.open, pathlib.Path.open

    def is_append(path: Any, mode: Any) -> bool:
        return str(mode).startswith("a") and isinstance(path, (str, os.PathLike)) and pathlib.Path(path) == target

    def fake_open(path: Any, mode: Any = "r", *args: Any, **kwargs: Any) -> Any:
        return _NonAtomicAppend(target, barrier) if is_append(path, mode) else real_open(path, mode, *args, **kwargs)

    def fake_path_open(self: pathlib.Path, mode: str = "r", *args: Any, **kwargs: Any) -> Any:
        return (_NonAtomicAppend(target, barrier) if is_append(self, mode)
                else real_path_open(self, mode, *args, **kwargs))

    monkeypatch.setattr("builtins.open", fake_open)
    monkeypatch.setattr(pathlib.Path, "open", fake_path_open)
    owner = SimpleNamespace(
        run_id="run-1", tc=SimpleNamespace(name="case-1"), correlation=None, _corr_records=[],
        _evidence_dir_path=lambda: tmp_path,
    )
    append = {
        "cli": lambda index: cli_client._append_log(target, ["sw", str(index)], {"rc": 0}, index),
        "correlation": lambda index: runner.TestRunner._record_correlation_op(owner, "op_start", f"s{index}", index, None),
        "external_control": lambda index: runner.TestRunner._append_external_control(owner, {"kind": f"k{index}"}),
    }[writer]
    errors: list[BaseException] = []

    def run(index: int) -> None:
        try:
            append(index)
        except BaseException as exc:  # noqa: BLE001 - 交回主執行緒判定
            errors.append(exc)

    threads = [threading.Thread(target=run, args=(index,)) for index in range(2)]
    for thread in threads:
        thread.start()
    for thread in threads:
        thread.join()

    assert errors == []
    rows = [json.loads(line) for line in target.read_text(encoding="utf-8").splitlines()]
    assert len(rows) == 2, rows
    if writer == "correlation":
        assert sorted(row["seq"] for row in rows) == [1, 2]


@pytest.mark.memory_only
def test_parallel_evidence_files_are_only_appended_through_the_shared_writer():
    """靜態守門：func-test 的 runner 與 lib 不得自行以附加文字模式開證據檔，一律經 `lib.evidence_log`。

    `bridge_session`、`correlation` 以單一常駐控制代碼加鎖寫入（`"ab"`、不緩衝），不在此限。
    """
    root = pathlib.Path(__file__).resolve().parents[1] / "func-test"
    offenders = []
    for path in [root / "runner.py", *sorted((root / "lib").glob("*.py"))]:
        if path.name == "evidence_log.py":
            continue
        for node in ast.walk(ast.parse(path.read_text(encoding="utf-8"))):
            if not isinstance(node, ast.Call):
                continue
            called = node.func.attr if isinstance(node.func, ast.Attribute) else getattr(node.func, "id", None)
            values = [*node.args, *(keyword.value for keyword in node.keywords if keyword.arg == "mode")]
            if called == "open" and any(isinstance(value, ast.Constant) and value.value == "a" for value in values):
                offenders.append(f"{path.name}:{node.lineno}")
    assert offenders == []


# ---------------------------------------------------------------------------
# `assert_wal` 的 `source: file`（rulings/s3.md 2026-12-22「N-01 差異的處置」第 4 點）
# ---------------------------------------------------------------------------


def _wal_row(seq: int, *, com: str = "COM0", direction: str = "TX", source: str = "agent:1",
             payload: bytes = b"ls\n") -> dict[str, Any]:
    import base64

    return {"seq": seq, "com": com, "dir": direction, "source": source,
            "payload_b64": base64.b64encode(payload).decode("ascii")}


def _wal_bytes(rows: list[dict[str, Any]]) -> bytes:
    return b"".join(json.dumps(row, ensure_ascii=False).encode("utf-8") + b"\n" for row in rows)


def _write_wal(wal_dir: pathlib.Path, data: bytes, name: str = "raw.wal.ndjson") -> None:
    wal_dir.mkdir(parents=True, exist_ok=True)
    (wal_dir / name).write_bytes(data)


def _wal_assert_runner(monkeypatch: pytest.MonkeyPatch, wal_dir: pathlib.Path, cli_records: list[dict[str, Any]]):
    """只跑 `assert_wal` 用的最小 runner：CLI 以替身回 `cli_records`，回傳 `(runner 模組, runner, CLI 呼叫紀錄)`。"""
    from types import SimpleNamespace

    import runner
    from lib.yaml_loader import TestCase

    calls: list[list[str]] = []

    def fake_cli_run(argv: list[str], **kwargs: Any) -> dict[str, Any]:
        calls.append(list(argv))
        return {"ok": True, "records": [dict(row) for row in cli_records]}

    monkeypatch.setattr(runner, "cli_run", fake_cli_run)
    tr = runner.TestRunner(TestCase(name="wal-probe", category="probe", severity="critical"))
    tr.harness = SimpleNamespace(endpoint="unused", env={}, wal_dir=lambda: wal_dir)
    return runner, tr, calls


def _assert_wal_outcome(runner: Any, tr: Any, step: dict[str, Any]) -> str | None:
    """執行一個 `assert_wal` 步驟：通過回 None，斷言失敗回錯誤訊息。"""
    try:
        tr._exec_step(step, 0)
    except runner.StepError as exc:
        return str(exc)
    return None


_WAL_PARITY_ROWS = [
    _wal_row(1, source="system", payload=b"\n"),
    _wal_row(2, direction="RX", source="target", payload=b"root@prplOS:/# "),
    _wal_row(3, source="agent:1", payload=b"echo de"),
    _wal_row(4, source="human:hk", payload=b"ferred\r"),
]


@pytest.mark.memory_only
@pytest.mark.parametrize(
    ("passing", "failing"),
    [
        ({"min_tx_count": {"gte": 3}}, {"min_tx_count": {"gte": 4}}),
        ({"has_source": ["agent:1", "human:hk"]}, {"has_source": ["agent:2"]}),
        (
            {"any_tx_contains_raw": ["echo deferred\r"]},
            {"any_tx_contains_raw": ["echo deferred\r"], "tx_source_prefix": "human:"},
        ),
    ],
    ids=["min_tx_count", "has_source", "any_tx_contains_raw"],
)
def test_assert_wal_file_source_applies_same_checks(tmp_path, monkeypatch, passing, failing):
    """W-1：同一份記錄經 `cli` 與 `file` 兩種來源，通過與失敗（含錯誤訊息）相同。"""
    wal_dir = tmp_path / "wal"
    _write_wal(wal_dir, _wal_bytes(_WAL_PARITY_ROWS))
    runner, tr, calls = _wal_assert_runner(monkeypatch, wal_dir, _WAL_PARITY_ROWS)

    for expect, should_pass in ((passing, True), (failing, False)):
        calls.clear()
        cli = _assert_wal_outcome(runner, tr, {"action": "assert_wal", "expect": expect})
        assert len(calls) == 1
        calls.clear()
        from_file = _assert_wal_outcome(
            runner, tr, {"action": "assert_wal", "source": "file", "timeout_s": 0, "expect": expect}
        )
        assert calls == [], "file 來源不得呼叫 CLI"
        assert (cli is None) is should_pass, cli
        assert from_file == cli


@pytest.mark.memory_only
def test_assert_wal_file_source_makes_no_cli_call(tmp_path, monkeypatch):
    """W-2：`file` 來源不呼叫 CLI，`cli.ndjson` 沒有任何屬於 `assert_wal` 的列。"""
    from lib import daemon_harness

    wal_dir = tmp_path / "wal"
    _write_wal(wal_dir, _wal_bytes([_wal_row(1)]))
    monkeypatch.setattr(daemon_harness.DaemonHarness, "wal_dir", lambda self: wal_dir)
    res = _run_scripted_case(
        tmp_path,
        monkeypatch,
        [{"action": "assert_wal", "source": "file", "expect": {"has_source": ["agent:1"]}}],
        lambda argv, nth: {"ok": True, "records": [_wal_row(1)]},
    )
    assert res.verdict == "PASS", res.message
    assert [argv for argv in res.calls if argv[:1] == ["log"]] == []
    assert [row for row in res.rows if row.get("action") == "assert_wal"] == []


@pytest.mark.memory_only
@pytest.mark.parametrize("broken", ["missing_dir", "corrupt_row", "other_com_only"])
def test_assert_wal_file_source_fails_closed(tmp_path, monkeypatch, broken):
    """W-3：目錄不存在、JSON 損壞、只有別的 COM 都讓步驟失敗並說明原因。

    CLI 替身回傳足以通過的記錄：`file` 來源若退回 CLI 就會轉為通過。
    """
    wal_dir = tmp_path / "wal"
    good = [_wal_row(1), _wal_row(2), _wal_row(3)]
    expect: dict[str, Any] = {"min_tx_count": {"gte": 3}}
    if broken == "corrupt_row":
        _write_wal(wal_dir, _wal_bytes(good[:2]) + b"{\"seq\": 9, \n" + _wal_bytes(good[2:]))
        reason = "JSON"
    elif broken == "other_com_only":
        _write_wal(wal_dir, _wal_bytes([{**row, "com": "COM1"} for row in good]))
        reason = "沒有 COM0 的紀錄"
    else:
        reason = "目錄不存在"
    runner, tr, calls = _wal_assert_runner(monkeypatch, wal_dir, good)

    step = {"action": "assert_wal", "source": "file", "timeout_s": 0, "expect": expect}
    message = _assert_wal_outcome(runner, tr, step)
    assert message is not None and reason in message, message
    assert calls == []

    if broken == "other_com_only":
        # 別的 COM 的紀錄不得湊數；也不得因為斷言為空就通過
        _write_wal(wal_dir, _wal_bytes([_wal_row(1), *[{**row, "com": "COM1", "seq": row["seq"] + 1} for row in good]]))
        message = _assert_wal_outcome(runner, tr, step)
        assert message is not None and "TX 記錄數 1 < 3" in message, message
        _write_wal(wal_dir, _wal_bytes([{**row, "com": "COM1"} for row in good]))
        assert _assert_wal_outcome(runner, tr, {**step, "expect": {}}) is not None


@pytest.mark.memory_only
def test_assert_wal_file_source_rejects_unknown_source_and_selector(tmp_path, monkeypatch):
    """`source` 只接受 cli／file；`file` 不呼叫 CLI、無法解析 alias，selector 只接受 COMn。"""
    wal_dir = tmp_path / "wal"
    _write_wal(wal_dir, _wal_bytes([_wal_row(1)]))
    runner, tr, calls = _wal_assert_runner(monkeypatch, wal_dir, [_wal_row(1)])

    message = _assert_wal_outcome(runner, tr, {"action": "assert_wal", "source": "fle", "expect": {}})
    assert message is not None and "source" in message, message
    message = _assert_wal_outcome(
        runner, tr, {"action": "assert_wal", "source": "file", "selector": "board-a", "timeout_s": 0, "expect": {}}
    )
    assert message is not None and "board-a" in message, message
    assert calls == []


@pytest.mark.memory_only
def test_assert_wal_file_source_waits_for_inflight_write(tmp_path, monkeypatch):
    """W3：寫到一半的最後一行不得當成通過；重試到期限內寫完即通過，到期仍不完整就失敗。"""
    from types import SimpleNamespace

    wal_dir = tmp_path / "wal"
    head = _wal_bytes([_wal_row(1)])
    last = _wal_bytes([_wal_row(2, source="agent:2")])
    _write_wal(wal_dir, head + last[:10])
    runner, tr, calls = _wal_assert_runner(monkeypatch, wal_dir, [])
    step = {"action": "assert_wal", "source": "file", "expect": {"has_source": ["agent:1"]}}

    message = _assert_wal_outcome(runner, tr, {**step, "timeout_s": 0})
    assert message is not None and "JSON" in message, message

    sleeps: list[float] = []

    def finish_write(seconds: float) -> None:
        sleeps.append(seconds)
        _write_wal(wal_dir, head + last)

    monkeypatch.setattr(runner, "time", SimpleNamespace(monotonic=time.monotonic, sleep=finish_write))
    tr._exec_step({**step, "expect": {"has_source": ["agent:1", "agent:2"]}}, 0)
    assert len(sleeps) == 1
    assert calls == []


@pytest.mark.memory_only
def test_assert_wal_file_source_reads_rotated_then_current(tmp_path, monkeypatch):
    """W1：含輪替檔，且依時間順序（輪替檔在前）組成，跨檔的 TX payload 串得起來。"""
    wal_dir = tmp_path / "wal"
    _write_wal(wal_dir, _wal_bytes([_wal_row(1, payload=b"echo def")]), "raw.wal.ndjson.20260101-000000")
    _write_wal(wal_dir, _wal_bytes([_wal_row(1, payload=b"erred\r")]))
    runner, tr, calls = _wal_assert_runner(monkeypatch, wal_dir, [])

    tr._exec_step(
        {"action": "assert_wal", "source": "file", "timeout_s": 0,
         "expect": {"any_tx_contains_raw": ["echo deferred\r"], "min_tx_count": {"gte": 2}}},
        0,
    )
    assert calls == []


@pytest.mark.memory_only
@pytest.mark.parametrize("effect", ["record_order", "tx_stream", "limit_keeps_oldest"])
def test_assert_wal_file_source_orders_collision_suffixes_numerically(tmp_path, monkeypatch, effect):
    """W1／W3：輪替檔依（時間戳, 碰撞後綴整數）排序，無後綴視為 0，現行檔最後。

    同一秒內多次輪替依序得到無後綴、`.1`…`.10`；字典序會把 `.10` 排到 `.2` 前面。
    """
    import base64

    wal_dir = tmp_path / "wal"
    stamp = "raw.wal.ndjson.20260101-000000"
    # 依建立順序排列
    names = [stamp, *[f"{stamp}.{n}" for n in range(1, 11)], "raw.wal.ndjson.20260101-000001", "raw.wal.ndjson"]
    payloads = [b"%d," % index for index in range(len(names) - 1)] + [b"end"]
    for index, (name, payload) in enumerate(zip(names, payloads)):
        # 第 7 個檔起 seq 重新起算（`wal reset`）：建立順序不能靠 seq 排回來
        seq = index + 1 if index < 6 else index - 5
        _write_wal(wal_dir, _wal_bytes([_wal_row(seq, payload=payload)]), name)
    runner, tr, calls = _wal_assert_runner(monkeypatch, wal_dir, [])

    def read(**kwargs: Any) -> list[bytes]:
        return [base64.b64decode(row["payload_b64"]) for row in runner.read_wal_records(wal_dir, "COM0", **kwargs)]

    if effect == "record_order":
        assert read() == payloads
    elif effect == "limit_keeps_oldest":
        assert read(limit=3) == [b"0,", b"1,", b"2,"]
    else:
        tr._exec_step(
            {"action": "assert_wal", "source": "file", "timeout_s": 0,
             "expect": {"any_tx_contains_raw": ["1,2,", "9,10,11,end"]}},
            0,
        )
    assert calls == []


@pytest.mark.memory_only
def test_assert_wal_file_source_ignores_non_archive_siblings(tmp_path, monkeypatch):
    """歸檔只認 `<時間戳>[.n]`（同 `realhw/wal_oracle.py`）：旁系檔案的內容不是證據，不得讓斷言通過。"""
    wal_dir = tmp_path / "wal"
    stale = _wal_bytes([_wal_row(1, source="agent:stale")])
    _write_wal(wal_dir, stale, "raw.wal.ndjson.bak")
    _write_wal(wal_dir, b"not json\n", "raw.wal.ndjson.lock")
    runner, tr, calls = _wal_assert_runner(monkeypatch, wal_dir, [])
    step = {"action": "assert_wal", "source": "file", "timeout_s": 0, "expect": {"has_source": ["agent:stale"]}}

    message = _assert_wal_outcome(runner, tr, step)
    assert message is not None and "沒有 raw.wal.ndjson 檔" in message, message

    _write_wal(wal_dir, _wal_bytes([_wal_row(2)]))
    assert [row["seq"] for row in runner.read_wal_records(wal_dir, "COM0")] == [2]
    message = _assert_wal_outcome(runner, tr, step)
    assert message is not None and "缺少 source 'agent:stale'" in message, message
    assert calls == []


@pytest.mark.memory_only
def test_assert_wal_file_source_range_matches_tail_raw(tmp_path, monkeypatch):
    """W3：單一現行檔時，取到的記錄與 `tail_raw(from_seq=0, com=..., limit=10000)` 相同。"""
    from sw_core.wal import WalWriter

    writer = WalWriter(str(tmp_path / "wal"))
    try:
        for index in range(3):
            writer.append(com="COM1", direction="TX", source="agent:9", payload=b"other\n")
            writer.append(com="COM0", direction="TX", source="agent:1", payload=b"ls %d\n" % index)
        expected = writer.tail_raw(from_seq=0, com="COM0", limit=10000)
    finally:
        writer.close()

    runner, tr, _ = _wal_assert_runner(monkeypatch, tmp_path / "wal", [])
    assert len(expected) == 3
    assert runner.read_wal_records(tmp_path / "wal", "COM0") == expected

    # seq 不大於 0 的列不在範圍內；超過上限時只取最舊的 10000 筆
    capped = tmp_path / "capped"
    rows = [_wal_row(0, source="agent:zero")]
    rows += [_wal_row(seq) for seq in range(1, 10001)]
    rows.append(_wal_row(10001, source="agent:late"))
    _write_wal(capped, _wal_bytes(rows))
    records = runner.read_wal_records(capped, "COM0")
    assert [records[0]["seq"], records[-1]["seq"], len(records)] == [1, 10000, 10000]


@pytest.mark.memory_only
@pytest.mark.parametrize("extra", [{}, {"source": "cli"}], ids=["omitted", "cli"])
def test_assert_wal_default_source_unchanged(tmp_path, monkeypatch, extra):
    """W-4：沒有 `source`（或明寫 `cli`）時，呼叫的 argv 與落盤列維持現狀。"""
    res = _run_scripted_case(
        tmp_path,
        monkeypatch,
        [{"action": "assert_wal", "expect": {"has_source": ["agent:1"]}, **extra}],
        lambda argv, nth: {"ok": True, "records": [_wal_row(1)]},
    )
    assert res.verdict == "PASS", res.message
    argv = ["log", "tail-raw", "--selector", "COM0", "--from-seq", "0", "--limit", "10000"]
    assert [call for call in res.calls if call[:1] == ["log"]] == [argv]
    rows = [row for row in res.rows if row.get("action") == "assert_wal"]
    assert len(rows) == 1
    row = rows[0]
    assert _row_cli_argv(row) == argv
    assert row["argv_template"] == argv
    assert [row[key] for key in ("step_index", "op_kind", "cmd_ref", "poll")] == [0, None, None, None]
    assert row["response"]["records"] == [_wal_row(1)]
