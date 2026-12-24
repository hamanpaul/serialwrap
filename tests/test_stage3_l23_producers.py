"""P9-T5B 子 PR 5B-3：L2／L3 產生端（regression plugin、realhw）的紅燈測試。

依據 design-5b3-t16a §3.4（P-1～P-6）、§5.2 情況表 PD 列，以及 §12.2 的 P-8（``EndpointDaemon``，擁有者
12-19 裁決 D1 (a)＋編排者更正：有 endpoint 時改用本側 daemon 的 on-demand ``daemon restart``）。
- 比照 ``tests/test_realhw_main.py``：preflight 的 I/O、bench lock、能力探測一律 monkeypatch；``subprocess.run``
  換成依 argv 回應的 ``ProcTable``（記錄 argv／env，不執行任何東西），``Popen`` 等一律丟 ``AssertionError``。
  因此不會真的執行 serialwrap、git（含 fetch）、sudo、systemctl、tmux 或 testpilot。
- regression plugin 需要 ``testpilot.api``：以 ``sys.modules`` 放最小替身，測試結束即移除 plugin 模組。
- HOME／USERPROFILE 指到暫存 home；PATH 只含空的暫存目錄。
- 「未設 env」的對照列（P-1～P-6 受 plan:1785-1786 約束）在現行碼上即為綠燈，用來釘住行為不變。

本檔為 core_portable：Linux 與 Windows CI 都會執行（安裝版型依 ``os.name`` 建 POSIX 或 Windows 形狀）。

T6-2 L2／L3 接線（檔尾最後一節）：情況表 A-3（EN-3 plugin 來源）與 A-5（EN-5 profile 來源、RS-2 報告目錄標記），
以真正的 regression plugin 與 reporter 在 TestPilot 替身呼叫當下產生報告，再交給真正的 L2 adapter。
"""
from __future__ import annotations

import contextlib
import datetime
import hashlib
import importlib
import json
import os
import re
import shutil
import subprocess
import sys
import types
from dataclasses import dataclass, field
from pathlib import Path
from types import SimpleNamespace
from typing import Any, Callable, Iterator
from unittest import mock

import pytest
import yaml

import fakes_suites_l23 as f23
from realhw import __main__ as realhw_main
from realhw import deployed_content, drivers, frontends, harness
from realhw import preflight as realhw_preflight
from tools.stage3 import candidate_context
from tools.stage3.proc import CmdResult

# 平台與資源 marker 放在各函式（T6-2 L2／L3 接線 PR A2 在本檔加入 posix_only＋process_rpc 節點；稽核禁止模組層與函式層混用）。
# testbed／realhw 設定的 human_frontend 與替身 argv 比對含 tmux 字串；子程序全由 ProcTable 攔截、PATH 為空目錄，從不啟動 tmux。
RESOURCE_AUDIT_WAIVERS = {"interactive_desktop": "只把 tmux 當設定字串與替身 argv 比對；子程序全由替身攔截，從不啟動 tmux"}

REPO_ROOT = Path(__file__).resolve().parents[1]
CONTEXT_ENV = "SW_STAGE3_RUN_CONTEXT"
TESTBED_ENV = "SW_STAGE3_TESTBED"
START_PID = 4202
END_PID = 5303
DAEMON_VERSION = "0.5.1"
VALID_CONTEXT = {
    "candidate_round_id": "0123456789abcdef0123456789abcdef",
    "rc_tag": "v1.0.0-rc.1",
    "platform": "linux",
    "archive_sha256": "a" * 64,
    "artifact_id": "b" * 64,
    "required_cases_sha256": "c" * 64,
    "run_id": "pd-producers-run",
}
MISSING_CAPS = {"human_frontend": "cap_missing:human_frontend", "supervisor_runtime": "cap_missing:supervisor_runtime"}
# regression 替身案例：非破壞性 PASS／FAIL、需 human_frontend（N2 於 prepare_run 排除為環境不支援）。
# N1：--case 點名未解鎖破壞性案例時會直接拒跑（不進執行佇列），另由專門測試覆蓋。
REG_CASES = ("f1-limits-queryable", "f1-newline-rejected", "f5-deferred-bytes-flushed")
REG_RESULTS = {"f1-newline-rejected": {"verdict": "FAIL", "category": "test", "reason_code": "fake_fail",
                                       "reason": "替身 FAIL"}}


def _sha256(path: Path) -> str:
    return hashlib.sha256(Path(path).read_bytes()).hexdigest()


# ---------------------------------------------------------------- 子程序替身


class ProcTable:
    """``subprocess.run`` 的替身：依 argv 回應 serialwrap CLI、git、systemctl／sudo，記錄每次呼叫。"""

    def __init__(self) -> None:
        self.calls: list[dict[str, Any]] = []
        self.pid = START_PID
        self.status_ok = True
        self.status_queue: list[tuple[int, dict[str, Any]]] = []
        self.restart_rc = 0
        self.version = DAEMON_VERSION

    @staticmethod
    def cli_words(argv: list[str]) -> list[str]:
        words: list[str] = []
        skip = False
        for token in argv[1:]:
            if skip:
                skip = False
                continue
            if token in {"--endpoint", "--socket"}:
                skip = True
                continue
            if token.startswith(("--endpoint=", "--socket=")) or token == "--force-spawn":
                continue
            words.append(token)
        return words

    def _status(self) -> tuple[int, dict[str, Any]]:
        if self.status_queue:
            return self.status_queue.pop(0) if len(self.status_queue) > 1 else self.status_queue[0]
        if not self.status_ok:
            return 1, {"ok": False, "error_code": "DAEMON_NOT_RUNNING"}
        return 0, {"ok": True, "running": True, "pid": self.pid, "version": self.version, "wal": {"healthy": True}}

    def answer(self, argv: list[str]) -> tuple[int, str]:
        program = argv[0].replace("\\", "/").rsplit("/", 1)[-1].lower().removesuffix(".exe") if argv else ""
        if program == "git":
            return 0, "abc1234\n"
        if program == "systemctl":
            return 0, "MainPID=0\n"
        if program in {"sudo", "tmux", "nohup"}:
            return 0, ""
        words = self.cli_words(argv)
        if words[:1] == ["--version"]:
            return 0, f"serialwrap {self.version}\n"
        if words[:2] == ["daemon", "status"]:
            rc, doc = self._status()
            return rc, json.dumps(doc)
        if words[:2] == ["daemon", "restart"]:
            return self.restart_rc, json.dumps({"ok": self.restart_rc == 0})
        if words[:1] == ["doctor"]:
            return 0, json.dumps({"ok": True, "checks": [{"name": "stub", "ok": True}]})
        if words[:2] == ["session", "list"]:
            return 0, json.dumps({"ok": True, "sessions": [{"com": "TEST0", "state": "READY"}]})
        if words[:2] == ["remote", "status"]:
            return 0, json.dumps({"ok": True})
        return 0, "{}"

    def __call__(self, argv: Any, *args: Any, **kwargs: Any) -> subprocess.CompletedProcess:
        call_argv = [os.fspath(token) for token in argv]
        env = kwargs.get("env")
        self.calls.append({"argv": call_argv, "env": None if env is None else dict(env)})
        rc, stdout = self.answer(call_argv)
        text = bool(kwargs.get("text") or kwargs.get("encoding") or kwargs.get("universal_newlines"))
        out: Any = stdout if text else stdout.encode("utf-8")
        err: Any = "" if text else b""
        return subprocess.CompletedProcess(call_argv, rc, stdout=out, stderr=err)

    def matching(self, *words: str) -> list[dict[str, Any]]:
        return [call for call in self.calls if self.cli_words(call["argv"])[:len(words)] == list(words)]


def _refuse(*args: Any, **kwargs: Any) -> Any:
    raise AssertionError(f"產生端測試不得啟動真實子程序：{args[:1]!r}")


# ---------------------------------------------------------------- 替身安裝與 bench


def _make_install(root: Path) -> tuple[Path, Path, Path]:
    """建立宣告 cli 與 daemon launcher 的最小安裝（依平台版型）；回傳 (bundle, CLI, launcher)。"""
    cli_bytes, daemon_bytes = b"pd-cli\n", b"pd-daemon\n"
    if os.name == "nt":
        bundle = root / "versions" / "v1"
        bindir = root / "bin"
        (bundle / "bin").mkdir(parents=True)
        bindir.mkdir(parents=True)
        for directory in (bindir, bundle / "bin"):
            (directory / "serialwrap.exe").write_bytes(cli_bytes)
            (directory / "serialwrapd.exe").write_bytes(daemon_bytes)
        (bindir / "current-release.json").write_text(json.dumps({"dir": "versions/v1"}), encoding="utf-8")
        cli, launcher, cli_rel, launcher_rel = (bindir / "serialwrap.exe", bundle / "bin" / "serialwrapd.exe",
                                                "bin/serialwrap.exe", "bin/serialwrapd.exe")
    else:
        bundle = root
        bindir = root / "bin"
        bindir.mkdir(parents=True)
        cli, launcher = bindir / "serialwrap", bindir / "serialwrapd"
        cli.write_bytes(cli_bytes)
        launcher.write_bytes(daemon_bytes)
        cli.chmod(0o755)
        launcher.chmod(0o755)
        cli_rel, launcher_rel = "bin/serialwrap", "bin/serialwrapd"
    manifest = {
        "schema_version": 1,
        "components": {
            "cli": {"path": cli_rel, "sha256": hashlib.sha256(cli_bytes).hexdigest()},
            "daemon": {"implementation": "rust",
                       "launcher": {"path": launcher_rel, "sha256": hashlib.sha256(daemon_bytes).hexdigest()}},
        },
    }
    (bundle / "release-manifest.json").write_text(json.dumps(manifest), encoding="utf-8")
    return bundle, cli, launcher


@dataclass
class Bench:
    root: Path
    home: Path
    bundle: Path
    cli: Path
    launcher: Path
    plugin_dir: Path
    procs: ProcTable
    measures: list[tuple[str, Any]] = field(default_factory=list)
    lives: list[tuple[Any, Any]] = field(default_factory=list)
    unavailable_pids: set[int] = field(default_factory=set)
    bench_fds: list[int] = field(default_factory=list)


def _install_bench(tmp_path: Path, monkeypatch: Any, *, real_bench_lock: bool = False) -> Bench:
    """裝上假安裝與全部外部呼叫的替身。``real_bench_lock`` 保留真正的 ``bench_lock_path``／``acquire_benchlock``
    （A-8 的子行程用）。"""
    home = tmp_path / "home"
    home.mkdir()
    empty_bin = tmp_path / "empty-bin"
    empty_bin.mkdir()
    bundle, cli, launcher = _make_install(tmp_path / "inst")
    plugin_dir = tmp_path / "plugin"
    plugin_dir.mkdir()
    procs = ProcTable()
    state = Bench(root=tmp_path, home=home, bundle=bundle, cli=cli, launcher=launcher, plugin_dir=plugin_dir,
                  procs=procs)

    monkeypatch.setenv("HOME", str(home))
    monkeypatch.setenv("USERPROFILE", str(home))
    monkeypatch.setenv("PATH", str(empty_bin))
    for key in (CONTEXT_ENV, TESTBED_ENV, "SERIALWRAP_ENDPOINT"):
        monkeypatch.delenv(key, raising=False)
    monkeypatch.setattr(subprocess, "run", procs)
    for name in ("Popen", "call", "check_call", "check_output"):
        monkeypatch.setattr(subprocess, name, _refuse)
    monkeypatch.setattr(os, "system", _refuse)

    monkeypatch.setattr(realhw_preflight, "_git_behind", lambda repo_root: 0)
    monkeypatch.setattr(realhw_preflight, "_tools_missing", lambda *a, **k: [])
    monkeypatch.setattr(realhw_preflight, "_leaked_daemons", lambda: [])
    monkeypatch.setattr(realhw_preflight, "_other_pytest", lambda: False)
    monkeypatch.setattr(realhw_preflight, "_state_polluted", lambda *a, **k: False)
    monkeypatch.setattr(realhw_preflight, "_external_testpilot", lambda: [])

    def acquire(path: Path) -> int:
        fd = os.open(os.devnull, os.O_RDONLY)
        state.bench_fds.append(fd)
        return fd

    if not real_bench_lock:
        monkeypatch.setattr(realhw_preflight, "bench_lock_path", lambda *a, **k: tmp_path / "bench.lock")
        monkeypatch.setattr(realhw_preflight, "acquire_benchlock", acquire)
    monkeypatch.setattr(realhw_preflight, "platform_missing_caps", lambda *a, **k: dict(MISSING_CAPS))
    monkeypatch.setattr(frontends, "frontend_capability", lambda *a, **k: (True, "stub"))

    original_measure = deployed_content.measure

    def measure(cli_exe: Any, *, daemon_argv: Any = None, now: Any = None) -> dict[str, Any]:
        state.measures.append((os.fspath(cli_exe), None if daemon_argv is None else list(daemon_argv)))
        return original_measure(cli_exe, daemon_argv=daemon_argv, now=now)

    def live_daemon(pid: Any, install: Any) -> dict[str, Any]:
        state.lives.append((pid, install))
        if int(pid) in state.unavailable_pids:
            return {"pid": int(pid), "image_path": None, "image_sha256": None, "in_install": False,
                    "error": "image_unavailable"}
        return {"pid": int(pid), "image_path": str(launcher.resolve()), "image_sha256": _sha256(launcher),
                "in_install": True, "error": None}

    monkeypatch.setattr(deployed_content, "measure", measure)
    monkeypatch.setattr(deployed_content, "live_daemon", live_daemon)
    return state


@pytest.fixture
def bench(tmp_path, monkeypatch) -> Bench:
    return _install_bench(tmp_path, monkeypatch)


def _context_file(bench: Bench, doc: dict[str, Any] | None = None, *, name: str = "run-context.json") -> Path:
    path = bench.root / name
    path.write_text(json.dumps(VALID_CONTEXT if doc is None else doc, sort_keys=True), encoding="utf-8")
    return path


def _expected_context(path: Path) -> dict[str, Any]:
    raw = path.read_bytes()
    return {"sha256": hashlib.sha256(raw).hexdigest(), "context": dict(candidate_context.load_run_context_bytes(raw))}


# ---------------------------------------------------------------- regression plugin 驅動


_PLUGIN_MODULE = "serialwrap_regression.plugin"
_MISSING = object()


def _stub_testpilot_api(monkeypatch: Any) -> None:
    """``sys.modules`` 放最小的 ``testpilot.api``（``PluginBase``、``PreparedRun``）；monkeypatch 會還原。"""
    api = types.ModuleType("testpilot.api")

    class PluginBase:  # noqa: D401 - 替身
        """testpilot PluginBase 替身。"""

    @dataclass
    class PreparedRun:
        cases: list
        artifacts: dict = field(default_factory=dict)

    _type_category = {
        "FailTest": "test",
        "FailEnv": "environment",
        "FailConfig": "configuration",
        "Inconclusive": "unclear",
    }

    def fail(case: dict, result_type: str, comment: str, *,
             reason_code: str = "", abort_run: bool = False, skip_teardown: bool = False) -> bool:
        case["_last_failure"] = {
            "case_id": case.get("id", ""),
            "attempt_index": case.get("_attempt_index", 1),
            "category": _type_category[result_type],
            "comment": comment,
            "reason_code": reason_code,
            "abort_run": abort_run,
            "skip_teardown": skip_teardown,
        }
        return False

    api.PluginBase = PluginBase
    api.PreparedRun = PreparedRun
    api.fail = fail
    package = types.ModuleType("testpilot")
    package.__path__ = []  # type: ignore[attr-defined]
    package.api = api  # type: ignore[attr-defined]
    monkeypatch.setitem(sys.modules, "testpilot", package)
    monkeypatch.setitem(sys.modules, "testpilot.api", api)


@pytest.fixture
def plugin_mod(monkeypatch, bench) -> Any:
    """以最小 ``testpilot.api`` 替身 import regression plugin。

    結束時把 ``sys.modules["serialwrap_regression.plugin"]`` 與套件屬性 ``serialwrap_regression.plugin``
    還原成進入前的狀態（原本沒有就移除），避免同一行程後續測試拿到綁著替身 ``testpilot.api`` 的模組。
    """
    _stub_testpilot_api(monkeypatch)
    monkeypatch.syspath_prepend(str(REPO_ROOT / "regression"))
    package_mod = importlib.import_module("serialwrap_regression")
    prev_module = sys.modules.pop(_PLUGIN_MODULE, _MISSING)
    prev_attr = package_mod.__dict__.pop("plugin", _MISSING)
    try:
        module = importlib.import_module(_PLUGIN_MODULE)
        yield _wire_plugin(module, monkeypatch)
    finally:
        sys.modules.pop(_PLUGIN_MODULE, None)
        package_mod.__dict__.pop("plugin", None)
        if prev_module is not _MISSING:
            sys.modules[_PLUGIN_MODULE] = prev_module
        if prev_attr is not _MISSING:
            package_mod.plugin = prev_attr


def _wire_plugin(module: Any, monkeypatch: Any) -> Any:
    """把 regression preflight 的工具檢查與案例本體換成替身（monkeypatch 會還原）。"""
    from serialwrap_regression import core, preflight as reg_preflight
    from realhw.harness import CaseResult

    monkeypatch.setattr(reg_preflight, "_tools_missing", lambda *a, **k: [])

    def run_case(case_id: str, ctx: Any) -> Any:
        values = dict(REG_RESULTS.get(case_id, {"verdict": "PASS"}))
        return CaseResult(**values)

    monkeypatch.setattr(core, "run_case_blackbox", run_case)
    return module


def _testbed_doc(bench: Bench, **overrides: Any) -> dict[str, Any]:
    doc = {
        "serialwrap_exe": str(bench.cli),
        "bench_lock_path": str(bench.root / "bench.lock"),
        "human_frontend": "tmux",
        "cross_os_probe_argv": [],
        "allow_destructive": False,
        "tmux_prefix": "swreg-pd",
        "boards": [{"com": "TEST0", "alias": "pd-dut", "serial": "pd-0", "platform": "shell"}],
        "timeouts": {"ready_wait_s": 1, "boot_wait_s": 1, "cmd_timeout_s": 1},
    }
    doc.update(overrides)
    return doc


def _write_yaml(path: Path, doc: dict[str, Any]) -> Path:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(yaml.safe_dump(doc, sort_keys=False, allow_unicode=True), encoding="utf-8")
    return path


def _drive_plugin(mod: Any, bench: Bench, case_ids: tuple[str, ...] = REG_CASES, *,
                  before_end: Callable[[], None] | None = None) -> dict[str, Any]:
    """依 TestPilot run_loop 的順序驅動 plugin：prepare_run → 逐案 setup/execute/evaluate/teardown → reporter。"""
    if not (bench.plugin_dir / "testbed.yaml.example").exists():
        _write_yaml(bench.plugin_dir / "testbed.yaml.example", _testbed_doc(bench))
    plugin = mod.Plugin()
    plugin.plugin_root = bench.plugin_dir
    try:
        prepared = plugin.prepare_run(list(case_ids))
        for case in prepared.cases:
            plugin.setup_env(case, None)
            step = plugin.execute_step(case, case["steps"][0], None)
            plugin.evaluate(case, {"steps": {"exec": step}})
            plugin.teardown(case, None)
        if before_end is not None:
            before_end()
        artifact_dir = bench.root / "artifacts"
        plugin.create_reporter().build_reports(SimpleNamespace(
            artifacts=prepared.artifacts, artifact_dir=artifact_dir, fw_ver="", run_id="pd-run", cases=[]))
        report_dir = Path(plugin.ctx.report_dir) if plugin.ctx is not None else artifact_dir
        return json.loads((report_dir / "report.json").read_text(encoding="utf-8"))
    finally:
        fd = getattr(plugin, "_benchlock_fd", None)
        if fd is not None:
            os.close(fd)
            plugin._benchlock_fd = None


def _reports_under(root: Path) -> list[Path]:
    return sorted(root.rglob("report.json"))


# ---------------------------------------------------------------- realhw 驅動


def _realhw_cfg(bench: Bench, **overrides: Any) -> Path:
    cfg = {
        "boards": [{"com": "TEST0", "serial": "pd-0"}],
        "tmux_prefix": "realhw-pd",
        "usbipd_exe": "",
        "win_serialwrap_exe": "",
        "serialwrap_exe": str(bench.cli),
        "human_frontend": "tmux",
        "bench_lock_path": str(bench.root / "bench.lock"),
    }
    cfg.update(overrides)
    path = bench.root / "realhw-config.json"
    path.write_text(json.dumps(cfg), encoding="utf-8")
    return path


@dataclass
class RealhwRun:
    rc: int
    report_dir: Path
    ctx: Any
    run_cases_calls: int

    def report(self) -> dict[str, Any]:
        return json.loads((self.report_dir / "report.json").read_text(encoding="utf-8"))


def _run_realhw(bench: Bench, monkeypatch: Any, selection: list[str], *, cfg: dict[str, Any] | None = None,
                during: Callable[[], None] | None = None, real_cases: bool = False) -> RealhwRun:
    """以替身跑 ``realhw.__main__.main``；預設以替身取代 ``harness.run_cases`` 並攔下 ctx。"""
    config = _realhw_cfg(bench, **(cfg or {}))
    report_dir = bench.root / "realhw-report"
    captured: dict[str, Any] = {"ctx": None, "calls": 0}
    original = harness.run_cases

    def run_cases(cases: Any, ctx: Any, **kwargs: Any) -> Any:
        captured["ctx"] = ctx
        captured["calls"] += 1
        results = original(cases, ctx, **kwargs) if real_cases else []
        if during is not None:
            during()
        return results

    monkeypatch.setattr(harness, "run_cases", run_cases)
    rc = realhw_main.main(["--config", str(config), *selection, "--report-dir", str(report_dir)])
    return RealhwRun(rc, report_dir, captured["ctx"], captured["calls"])


def _to_end_pid(bench: Bench) -> Callable[[], None]:
    def switch() -> None:
        bench.procs.pid = END_PID
    return switch


def _status_gone(bench: Bench) -> Callable[[], None]:
    def switch() -> None:
        bench.procs.status_ok = False
    return switch


def _image_gone(bench: Bench) -> Callable[[], None]:
    """終點 ``daemon status`` 回新 pid，但該行程映像量不到（live_daemon 回 image_unavailable）。"""
    def switch() -> None:
        bench.procs.pid = END_PID
        bench.unavailable_pids.add(END_PID)
    return switch


def _norm(path: Any) -> str:
    return os.path.normcase(os.path.realpath(os.fspath(path)))


# ---------------------------------------------------------------- P-1 凍結 context


@pytest.mark.core_portable
@pytest.mark.memory_only
@pytest.mark.parametrize("variant", ["valid", "invalid", "unset"])
def test_plugin_stage3_context(bench, plugin_mod, monkeypatch, variant):
    """PT-01（P-1）：plugin 在選案前驗證 context；合法 → meta.stage3_context；不合法 → PreflightRefused（不 preflight、不寫報告）。"""
    if variant == "valid":
        path = _context_file(bench)
        monkeypatch.setenv(CONTEXT_ENV, str(path))
        monkeypatch.setenv(TESTBED_ENV, str(_write_yaml(bench.root / "side" / "testbed.yaml", _testbed_doc(bench))))
        report = _drive_plugin(plugin_mod, bench)
        assert report["meta"]["stage3_context"] == _expected_context(path)
        return

    if variant == "invalid":
        broken = dict(VALID_CONTEXT)
        broken.pop("run_id")
        path = _context_file(bench, broken)
        with pytest.raises(ValueError) as reason:
            candidate_context.load_run_context_bytes(path.read_bytes())
        monkeypatch.setenv(CONTEXT_ENV, str(path))
        monkeypatch.setenv(TESTBED_ENV, str(_write_yaml(bench.root / "side" / "testbed.yaml", _testbed_doc(bench))))
        from serialwrap_regression import preflight as reg_preflight

        calls: list[Any] = []
        original = reg_preflight.run_preflight
        monkeypatch.setattr(reg_preflight, "run_preflight", lambda cfg: calls.append(cfg) or original(cfg))
        with pytest.raises(plugin_mod.PreflightRefused) as refused:
            _drive_plugin(plugin_mod, bench)
        message = str(refused.value)
        assert type(reason.value).__name__ in message
        assert str(reason.value) not in message
        assert str(path) not in message
        assert calls == []
        assert _reports_under(bench.home) == []
        return

    report = _drive_plugin(plugin_mod, bench)
    assert "stage3_context" not in report["meta"]
    assert [(row["id"], row["verdict"], row["reason_code"]) for row in report["results"]] == _REG_BASELINE_RESULTS


@pytest.mark.core_portable
@pytest.mark.memory_only
def test_realhw_stage3_context_invalid_exits_2(bench, monkeypatch):
    """PT-02（P-1）：realhw 的 context 不合法 → rc 2，案例未執行，不寫 report.json。"""
    broken = dict(VALID_CONTEXT)
    broken["rc_tag"] = "not-a-tag"
    path = _context_file(bench, broken)
    monkeypatch.setenv(CONTEXT_ENV, str(path))

    run = _run_realhw(bench, monkeypatch, ["--only", "p0-doctor"])

    assert run.rc == 2
    assert run.run_cases_calls == 0
    assert not (run.report_dir / "report.json").exists()


# ---------------------------------------------------------------- P-2 testbed 路徑


@pytest.mark.core_portable
@pytest.mark.memory_only
@pytest.mark.parametrize("variant", ["env_only", "context_without_testbed", "neither"])
def test_plugin_testbed_env(bench, plugin_mod, monkeypatch, variant):
    """PT-03（P-2）：設了 SW_STAGE3_TESTBED 就只讀該檔；設 context 卻沒設 testbed → PreflightRefused；都沒設照舊。

    以報告 ``meta.boards`` 的 alias 判斷實際讀到哪一份 testbed（三份檔的 alias 各不相同）。
    """
    def board(alias: str) -> list[dict[str, str]]:
        return [{"com": "TEST0", "alias": alias, "serial": "pd-0", "platform": "shell"}]

    _write_yaml(bench.plugin_dir / "testbed.yaml.example", _testbed_doc(bench, boards=board("from-example")))
    _write_yaml(bench.plugin_dir / "testbed.yaml", _testbed_doc(bench, boards=board("from-plugin-dir")))

    if variant == "context_without_testbed":
        monkeypatch.setenv(CONTEXT_ENV, str(_context_file(bench)))
        with pytest.raises(plugin_mod.PreflightRefused):
            _drive_plugin(plugin_mod, bench, ("f1-limits-queryable",))
        assert _reports_under(bench.home) == []
        return

    expected = "from-plugin-dir"
    if variant == "env_only":
        side = _write_yaml(bench.root / "side" / "testbed.yaml", _testbed_doc(bench, boards=board("from-env")))
        monkeypatch.setenv(TESTBED_ENV, str(side))
        expected = "from-env"
    report = _drive_plugin(plugin_mod, bench, ("f1-limits-queryable",))
    assert [item["alias"] for item in report["meta"]["boards"]] == [expected]


# ---------------------------------------------------------------- P-3 身分欄位


@pytest.mark.core_portable
@pytest.mark.memory_only
def test_plugin_meta_identity_fields(bench, plugin_mod, monkeypatch):
    """PT-04（P-3）：plugin 保留 resolve 的 cli_identity，補 started_at_utc 與 daemon_identity（version 取 preflight 查到的值）。"""
    resolved = os.path.realpath(bench.cli)
    identity = {"configured": str(bench.cli), "resolved": resolved, "sha256": _sha256(bench.cli), "pinned": True}
    monkeypatch.setattr(realhw_preflight, "resolve_serialwrap_exe", lambda cfg: (resolved, dict(identity)))

    report = _drive_plugin(plugin_mod, bench)

    meta = report["meta"]
    assert meta["cli_identity"] == identity
    started = datetime.datetime.fromisoformat(meta["started_at_utc"])
    assert started.utcoffset() == datetime.timedelta(0)
    daemon = meta["daemon_identity"]
    assert set(daemon) == {"pid", "version", "image_path", "image_sha256"}
    assert daemon["version"] == DAEMON_VERSION
    assert daemon["pid"] == START_PID


# ---------------------------------------------------------------- P-4 daemon 量測


@pytest.mark.core_portable
@pytest.mark.memory_only
@pytest.mark.parametrize("producer", ["regression", "realhw"])
def test_producers_measure_daemon_launcher(bench, plugin_mod, monkeypatch, producer):
    """PT-05（P-4）：兩次 measure 都收到 ``daemon_argv=[<install>/<launcher>]``，且以同一個解析後的 CLI 路徑為對象。"""
    configured = bench.cli.parent / ".." / bench.cli.parent.name / bench.cli.name
    if producer == "regression":
        _write_yaml(bench.plugin_dir / "testbed.yaml.example", _testbed_doc(bench, serialwrap_exe=str(configured)))
        _drive_plugin(plugin_mod, bench)
    else:
        run = _run_realhw(bench, monkeypatch, ["--only", "p0-doctor"], cfg={"serialwrap_exe": str(configured)})
        assert run.rc == 0

    assert len(bench.measures) == 2
    expected_cli = os.path.realpath(configured)
    for cli_arg, daemon_argv in bench.measures:
        assert cli_arg == expected_cli
        assert daemon_argv is not None and len(daemon_argv) == 1
        assert _norm(daemon_argv[0]) == _norm(bench.launcher)


@pytest.mark.core_portable
@pytest.mark.memory_only
@pytest.mark.parametrize("variant", ["ok", "end_unavailable"])
def test_producers_daemon_live_start_end(bench, plugin_mod, monkeypatch, variant):
    """PT-06（P-4）：daemon_live 起點、終點各一筆；終點 pid 取當下 daemon status；量不到時終點記 image_unavailable。

    ``end_unavailable`` 涵蓋兩種量不到：終點 ``daemon status`` 取不到 pid，以及取到新 pid 但映像量不到。
    """
    scenarios = {"ok": [_to_end_pid(bench)], "end_unavailable": [_status_gone(bench), _image_gone(bench)]}[variant]

    for during in scenarios:
        metas = []
        for producer in ("regression", "realhw"):
            bench.procs.pid, bench.procs.status_ok = START_PID, True
            bench.unavailable_pids.clear()
            if producer == "regression":
                metas.append((producer, _drive_plugin(plugin_mod, bench, before_end=during)["meta"]))
            else:
                realhw_run = _run_realhw(bench, monkeypatch, ["--only", "p0-doctor"], during=during)
                assert realhw_run.rc == 0
                metas.append((producer, realhw_run.report()["meta"]))

        for producer, meta in metas:
            live = meta["deployed_content"]["daemon_live"]
            assert len(live) == 2, (producer, during.__qualname__)
            assert live[0]["pid"] == START_PID and live[0]["error"] is None
            if variant == "ok":
                assert live[1]["pid"] == END_PID
                assert live[1]["error"] is None and live[1]["in_install"] is True
            else:
                assert live[1]["error"] == "image_unavailable", (producer, during.__qualname__)


# ---------------------------------------------------------------- P-5 explicit endpoint


@pytest.mark.core_portable
@pytest.mark.memory_only
@pytest.mark.parametrize("variant", ["set", "unset"])
def test_swcli_endpoint_prefix(bench, variant):
    """PT-07（P-5）：``SwCli(exe, endpoint=E)`` 每次呼叫 argv 為 ``[exe, "--endpoint", E, *args]``；未給時與現行相同。"""
    exe = str(bench.cli)
    if variant == "set":
        drivers.SwCli(exe, endpoint="tcp://127.0.0.1:1").run("session", "list")
        assert bench.procs.calls[-1]["argv"] == [exe, "--endpoint", "tcp://127.0.0.1:1", "session", "list"]
    else:
        drivers.SwCli(exe).run("session", "list")
        assert bench.procs.calls[-1]["argv"] == [exe, "session", "list"]


@pytest.mark.core_portable
@pytest.mark.memory_only
def test_throwaway_never_gets_side_endpoint(bench, plugin_mod, monkeypatch):
    """PT-08（P-5 已知危險）：設定檔有 endpoint 時 throwaway daemon 的呼叫不帶 ``--endpoint``、env 無 SERIALWRAP_ENDPOINT；只有 ctx.sw 帶。"""
    from serialwrap_regression import core, guards

    endpoint = "/run/sw-b.sock"
    monkeypatch.setenv("SERIALWRAP_ENDPOINT", endpoint)
    cfg = core.load_testbed(_write_yaml(bench.root / "side" / "testbed.yaml", _testbed_doc(bench, endpoint=endpoint)))
    assert cfg["endpoint"] == endpoint
    exe = str(bench.cli)

    # 正例：本側 ctx.sw 帶 explicit endpoint（P-5）。
    ctx = core.build_ctx(cfg, bench.root / "ctx-report")
    ctx.sw.run("daemon", "status")
    assert bench.procs.calls[-1]["argv"] == [exe, "--endpoint", endpoint, "daemon", "status"]

    # 正例：plugin preflight 對本側 daemon 的呼叫也帶 explicit endpoint（P-5「build_ctx／preflight」）。
    from serialwrap_regression import preflight as reg_preflight

    before = len(bench.procs.calls)
    result = reg_preflight.run_preflight(cfg)
    if result.get("benchlock_fd") is not None:
        os.close(result["benchlock_fd"])
    resolved = os.path.realpath(bench.cli)
    preflight_calls = [call["argv"] for call in bench.procs.calls[before:] if call["argv"][0] == resolved]
    assert preflight_calls
    assert all(argv[1:3] == ["--endpoint", endpoint] for argv in preflight_calls), preflight_calls

    # 反例：案例以 ``ctx.cfg["serialwrap_exe"]`` 建 throwaway（比照 f10_device_handoff）；不呼叫 __enter__
    # （會 Popen），直接套用 __enter__ 使用的同一個 throwaway_env。
    workdir = bench.root / "ta"
    throwaway = guards.ThrowawayDaemon(exe=str(ctx.cfg["serialwrap_exe"]), workdir=workdir,
                                       by_id_dir=workdir / "by-id", profile_yaml="profiles: {}\n")
    throwaway._env = guards.throwaway_env(workdir, workdir / "by-id", bench.root / "ta-run")
    throwaway.run("daemon", "status")
    call = bench.procs.calls[-1]
    assert call["argv"] == [exe, "daemon", "status"]
    assert "--endpoint" not in call["argv"]
    assert call["env"] is not None and "SERIALWRAP_ENDPOINT" not in call["env"]


# ---------------------------------------------------------------- 未設 env 的回歸對照


# 改動前（5c5f3056）以本檔替身實跑取得的基準：results 的 (id, verdict, reason_code)、meta 鍵集合，
# 以及與暫存路徑、時間、cases.yaml 內容無關的 meta 值。P-4 依設計改變 deployed_content，故不比其值。
_VOLATILE_META = frozenset({"started_at", "started_at_utc", "deployed_content", "cases_yaml_sha256", "cli_identity"})
_REG_BASELINE_RESULTS = [
    ('f1-limits-queryable', 'PASS', ''),
    ('f1-newline-rejected', 'FAIL', 'fake_fail'),
]
_REG_BASELINE_EXCLUDED = [
    {
        "id": "f5-deferred-bytes-flushed",
        "kind": "env_unsupported",
        "reason": "環境不支援：human_frontend",
        "reason_code": "cap_missing:human_frontend",
    },
]
_REG_BASELINE_KEYS = frozenset({
    'allow_destructive',
    'boards',
    'cross_os_detail',
    'cross_os_guard',
    'daemon_pid',
    'deployed_content',
    'git',
    'issues_map',
    'pending_issue_cases',
    'preflight_notes',
    'run_id',
    'started_at',
    'tiers',
    'version',
})
_REG_BASELINE_STABLE: dict[str, Any] = {
    "allow_destructive": False,
    "boards": [
        {
            "alias": "pd-dut",
            "com": "TEST0",
            "platform": "shell",
            "serial": "pd-0"
        }
    ],
    "cross_os_detail": None,
    "cross_os_guard": "unconfigured",
    "daemon_pid": 4202,
    "git": "abc1234",
    "issues_map": {
        "f1-limits-queryable": [
            "#129",
            "#27"
        ],
        "f1-newline-rejected": [
            "#27"
        ]
    },
    "pending_issue_cases": [],
    "preflight_notes": [
        "跨 OS bench 守衛 unconfigured：未設定 probe"
    ],
    "run_id": "pd-run",
    "tiers": "regression",
    "version": "serialwrap 0.5.1"
}
_RH_BASELINE_RESULTS = [
    ('fake-p0-pass', 'PASS', ''),
    ('fake-p0-fail', 'FAIL', 'fake_fail'),
    ('fake-p1-needs-docker', 'SKIP', 'docker_unavailable'),
    ('fake-p1-destructive', 'PASS', ''),
]
_RH_BASELINE_KEYS = frozenset({
    'capabilities_missing',
    'cases_yaml_sha256',
    'cli_identity',
    'contract_revision',
    'cross_os_detail',
    'cross_os_guard',
    'daemon_identity',
    'deployed_content',
    'git',
    'preflight_notes',
    'started_at',
    'started_at_utc',
    'tiers',
    'uart_kind',
    'version',
    'win_daemon_holds',
    'win_daemon_present',
})
_RH_BASELINE_STABLE: dict[str, Any] = {
    "capabilities_missing": {
        "docker": "docker_unavailable",
        "human_frontend": "cap_missing:human_frontend",
        "supervisor_runtime": "cap_missing:supervisor_runtime"
    },
    "contract_revision": None,
    "cross_os_detail": None,
    "cross_os_guard": "unconfigured",
    "daemon_identity": {
        "image_sha256": "8cadd70d71a215a65058489b5cd9944091d09658f200ce2f1fc2adeb7c8d2b46",
        "pid": 4202,
        "version": "0.5.1"
    },
    "git": "abc1234",
    "preflight_notes": [],
    "tiers": "p0,p1",
    "uart_kind": "native",
    "version": "serialwrap 0.5.1",
    "win_daemon_holds": [],
    "win_daemon_present": False
}


def _stable_meta(meta: dict[str, Any]) -> dict[str, Any]:
    stable = {key: value for key, value in meta.items() if key not in _VOLATILE_META}
    if isinstance(stable.get("daemon_identity"), dict):
        stable["daemon_identity"] = {key: value for key, value in stable["daemon_identity"].items()
                                     if key != "image_path"}
    return stable


def _fake_realhw_registry() -> list[Any]:
    def result(**values: Any) -> Callable[[Any], Any]:
        return lambda ctx: harness.CaseResult(**values)

    return [
        harness.Case("fake-p0-pass", "p0", "替身 PASS", result(verdict="PASS")),
        harness.Case("fake-p0-fail", "p0", "替身 FAIL", result(verdict="FAIL", category="test",
                                                                reason_code="fake_fail", reason="替身 FAIL")),
        harness.Case("fake-p1-needs-docker", "p1", "替身能力缺項", result(verdict="PASS"), requires=("docker",)),
        harness.Case("fake-p1-destructive", "p1", "替身破壞性", result(verdict="PASS"), destructive=True),
        harness.Case("fake-remote", "remote", "替身 remote（tier 未選）", result(verdict="PASS")),
    ]


@pytest.mark.core_portable
@pytest.mark.memory_only
def test_producers_unset_env_regression_control(bench, plugin_mod, monkeypatch):
    """PT-09（plan:1785-1786）：不設任何 SW_STAGE3_* 時，選案與判定與改動前的基準相同；meta 只多不少。"""
    report = _drive_plugin(plugin_mod, bench)
    monkeypatch.setattr(harness, "REGISTRY", _fake_realhw_registry())
    realhw_run = _run_realhw(bench, monkeypatch, ["--tier", "p0,p1"], real_cases=True)
    assert realhw_run.rc == 1

    for current, results, keys, stable in (
        (report, _REG_BASELINE_RESULTS, _REG_BASELINE_KEYS, _REG_BASELINE_STABLE),
        (realhw_run.report(), _RH_BASELINE_RESULTS, _RH_BASELINE_KEYS, _RH_BASELINE_STABLE),
    ):
        assert [(row["id"], row["verdict"], row["reason_code"]) for row in current["results"]] == results
        assert keys <= set(current["meta"])
        meta = _stable_meta(current["meta"])
        for key, value in stable.items():
            assert meta[key] == value, key
    assert "fw_ver" not in report["meta"]
    assert report["excluded"] == _REG_BASELINE_EXCLUDED
    assert report["summary"] == {
        "total": 3,
        "passed": 1,
        "failed": 1,
        "env_unsupported": 1,
        "destructive_locked": 0,
        "runtime_skipped": 0,
    }


# ---------------------------------------------------------------- P-6 安全欄位


@pytest.mark.core_portable
@pytest.mark.memory_only
def test_producers_safety_marker(bench, plugin_mod, monkeypatch):
    """PT-10（P-6、D7 (a)）：兩個產生端都在 meta.safety 寫 ``{"checked": false, "source": null}``。"""
    report = _drive_plugin(plugin_mod, bench)
    realhw_run = _run_realhw(bench, monkeypatch, ["--only", "p0-doctor"])

    assert report["meta"]["safety"] == {"checked": False, "source": None}
    assert realhw_run.report()["meta"]["safety"] == {"checked": False, "source": None}


# ---------------------------------------------------------------- P-8 本側 daemon 重啟驅動


@pytest.mark.core_portable
@pytest.mark.memory_only
@pytest.mark.parametrize("variant", ["endpoint_set", "endpoint_unset"])
def test_realhw_restart_driver_selected(bench, monkeypatch, variant):
    """PT-11（P-8）：設定檔有 endpoint → ctx.systemd 是 EndpointDaemon；沒有 → 照舊 drivers.Systemd（argv 不變）。"""
    cfg = {"endpoint": "/run/sw-b.sock"} if variant == "endpoint_set" else {}

    run = _run_realhw(bench, monkeypatch, ["--only", "p0-doctor"], cfg=cfg)

    assert run.rc == 0
    assert run.ctx is not None
    exe = os.path.realpath(bench.cli)
    if variant == "endpoint_set":
        assert isinstance(run.ctx.systemd, getattr(drivers, "EndpointDaemon"))
        # P-5 接線：realhw main 發出的每一筆 CLI 呼叫都帶 --endpoint（不只 SwCli 類別本身）。
        side_calls = [call["argv"] for call in bench.procs.calls if call["argv"][0] == exe]
        assert side_calls
        assert all(argv[1:3] == ["--endpoint", "/run/sw-b.sock"] for argv in side_calls), side_calls
        # P-8 的驅動拿到同一個 exe 與 endpoint。
        before = len(bench.procs.calls)
        assert run.ctx.systemd.main_pid() == START_PID
        assert [call["argv"] for call in bench.procs.calls[before:]] == [
            [exe, "--endpoint", "/run/sw-b.sock", "daemon", "status"]]
        return
    assert all("--endpoint" not in call["argv"] for call in bench.procs.calls if call["argv"][0] == exe)
    assert isinstance(run.ctx.systemd, drivers.Systemd)
    before = len(bench.procs.calls)
    run.ctx.systemd.restart()
    assert [call["argv"] for call in bench.procs.calls[before:]] == [["sudo", "-n", "systemctl", "restart", "serialwrap"]]


def _endpoint_daemon(exe: str, endpoint: str) -> Any:
    return drivers.EndpointDaemon(exe=exe, endpoint=endpoint)


def _status(pid: Any = None, *, ok: bool = True, rc: int = 0) -> tuple[int, dict[str, Any]]:
    doc: dict[str, Any] = {"ok": ok, "running": ok, "version": DAEMON_VERSION}
    if pid is not None:
        doc["pid"] = pid
    if not ok:
        doc["error_code"] = "DAEMON_NOT_RUNNING"
    return rc, doc


def _no_supervisor_calls(procs: ProcTable) -> None:
    for call in procs.calls:
        program = call["argv"][0].replace("\\", "/").rsplit("/", 1)[-1]
        assert program not in {"sudo", "systemctl"}, call["argv"]
        assert "systemctl" not in call["argv"], call["argv"]


@pytest.mark.core_portable
@pytest.mark.memory_only
@pytest.mark.parametrize("endpoint", ["/run/sw-b.sock", "unix:///run/sw-b.sock"], ids=["unix_path", "unix_url"])
def test_endpoint_daemon_restart_argv(bench, endpoint):
    """PT-12（P-8）：重啟 argv 為 ``[exe, "--socket", <path>, "daemon", "restart"]``；status 帶 ``--endpoint E``；不碰 sudo／systemctl。"""
    exe = str(bench.cli)
    bench.procs.status_queue = [_status(100), _status(200)]

    rc = _endpoint_daemon(exe, endpoint).restart()

    assert rc == 0
    restarts = bench.procs.matching("daemon", "restart")
    assert [call["argv"] for call in restarts] == [[exe, "--socket", "/run/sw-b.sock", "daemon", "restart"]]
    assert "--endpoint" not in restarts[0]["argv"] and "--force-spawn" not in restarts[0]["argv"]
    statuses = bench.procs.matching("daemon", "status")
    assert len(statuses) == 2
    for call in statuses:
        assert call["argv"] == [exe, "--endpoint", endpoint, "daemon", "status"]
    _no_supervisor_calls(bench.procs)


@pytest.mark.core_portable
@pytest.mark.memory_only
@pytest.mark.parametrize("variant", ["tcp_on_posix", "pid_before_missing", "restart_fail", "pid_unchanged",
                                     "pid_after_missing"])
def test_endpoint_daemon_restart_failures(bench, variant):
    """PT-13（P-8）：每種失敗都回非 0；tcp endpoint 與起點 pid 取不到時不呼叫 restart。"""
    exe = str(bench.cli)
    endpoint = "/run/sw-b.sock"
    if variant == "tcp_on_posix":
        endpoint = "tcp://127.0.0.1:1"
    elif variant == "pid_before_missing":
        bench.procs.status_queue = [_status(ok=False, rc=1)]
    elif variant == "restart_fail":
        bench.procs.status_queue = [_status(100), _status(200)]
        bench.procs.restart_rc = 1
    elif variant == "pid_unchanged":
        bench.procs.status_queue = [_status(100), _status(100)]
    else:
        bench.procs.status_queue = [_status(100), _status(ok=False, rc=1)]

    rc = _endpoint_daemon(exe, endpoint).restart()

    assert rc != 0
    restarts = bench.procs.matching("daemon", "restart")
    if variant == "tcp_on_posix":
        assert bench.procs.calls == []
    elif variant == "pid_before_missing":
        assert restarts == []
    else:
        assert len(restarts) == 1
    _no_supervisor_calls(bench.procs)


@pytest.mark.core_portable
@pytest.mark.memory_only
@pytest.mark.parametrize(("variant", "status", "expected"), [
    ("ok", _status(321), 321),
    ("status_fail", _status(ok=False, rc=1), 0),
    ("no_pid", _status(None), 0),
    ("bool_pid", _status(True), 0),
    ("zero_pid", _status(0), 0),
], ids=["ok", "status_fail", "no_pid", "bool_pid", "zero_pid"])
def test_endpoint_daemon_main_pid(bench, variant, status, expected):
    """PT-14（P-8）：``main_pid()`` 只在 ``ok`` 為真且 pid 是大於 0 的 int（bool 不算）時回傳，否則 0。"""
    exe = str(bench.cli)
    bench.procs.status_queue = [status]

    pid = _endpoint_daemon(exe, "/run/sw-b.sock").main_pid()

    assert pid == expected
    assert type(pid) is int
    statuses = bench.procs.matching("daemon", "status")
    assert [call["argv"] for call in statuses] == [[exe, "--endpoint", "/run/sw-b.sock", "daemon", "status"]]


# ---------------------------------------------------------------- T6-2 L2／L3 接線 PR A1：真 plugin 接真 adapter


L2_CASE = "f1-limits-queryable"
NOT_FROZEN_NOTE = "testpilot plugin is not the frozen tree"
PROFILE_DIR_ENV = "SERIALWRAP_PROFILE_DIR"
TAG_ENV = "SW_STAGE3_RESOURCE_TAG"
RESOURCE_TAG = "0123456789abcdef"
ETC_PROFILES = "/etc/serialwrap/"


class _TwoBoardProcs(ProcTable):
    """L2 模板有兩塊板：``session list`` 兩塊都回 READY，其餘照 ``ProcTable``。"""

    def answer(self, argv: list[str]) -> tuple[int, str]:
        if self.cli_words(argv)[:2] == ["session", "list"]:
            sessions = [{"com": board["com"], "state": "READY"} for board in f23.BOARDS]
            return 0, json.dumps({"ok": True, "sessions": sessions})
        return super().answer(argv)


@contextlib.contextmanager
def _plugin_tree(monkeypatch: Any, regression_dir: Path) -> Iterator[Any]:
    """從指定的 ``regression/`` 目錄載入一份 ``serialwrap_regression.plugin``；離開時還原 ``sys.modules`` 與
    ``sys.path``。``realhw`` 仍是本行程已載入的模組，``bench`` 的替身照常有效。"""

    def ours() -> list[str]:
        return [name for name in sys.modules
                if name == "serialwrap_regression" or name.startswith("serialwrap_regression.")]

    _stub_testpilot_api(monkeypatch)
    monkeypatch.setattr(sys, "dont_write_bytecode", True)
    saved_path = list(sys.path)
    saved = {name: sys.modules.pop(name) for name in ours()}
    try:
        sys.path.insert(0, str(regression_dir))
        module = importlib.import_module(_PLUGIN_MODULE)
        assert Path(module.__file__).parent == regression_dir / "serialwrap_regression"
        yield _wire_plugin(module, monkeypatch)
    finally:
        for name in ours():
            sys.modules.pop(name)
        sys.modules.update(saved)
        sys.path[:] = saved_path


def _run_plugin(module: Any, case_ids: list[str], artifact_dir: Path) -> None:
    """依 TestPilot run_loop 的順序驅動 plugin。``plugin_root`` 留給 plugin 自己決定，不由測試指定。"""
    plugin = module.Plugin()
    try:
        prepared = plugin.prepare_run(case_ids)
        for case in prepared.cases:
            plugin.setup_env(case, None)
            step = plugin.execute_step(case, case["steps"][0], None)
            plugin.evaluate(case, {"steps": {"exec": step}})
            plugin.teardown(case, None)
        plugin.create_reporter().build_reports(SimpleNamespace(
            artifacts=prepared.artifacts, artifact_dir=artifact_dir, fw_ver="", run_id="pd-run", cases=[]))
    finally:
        fd = getattr(plugin, "_benchlock_fd", None)
        if fd is not None:
            os.close(fd)


@dataclass
class PluginRun:
    run: Any
    tp_names: list[str]
    metas: list[dict[str, Any]]


def _run_l2_with_real_plugin(env: Any, monkeypatch: Any, module: Any,
                             rewrite: Callable[[dict[str, Any]], None] | None = None) -> PluginRun:
    """經真正的 L2 adapter 執行本側：TestPilot 替身在被呼叫的當下，以 adapter 傳來的子程序 env 驅動真 plugin。

    ``metas`` 是 plugin 寫出的原始 ``meta``；``rewrite`` 在 adapter 複製報告之前改寫它。
    """
    procs = _TwoBoardProcs()
    errors: list[BaseException] = []
    tp_names: list[str] = []
    metas: list[dict[str, Any]] = []

    def testpilot(argv: list[str], child_env: Any, *, bytes_output: bool) -> CmdResult:
        try:
            case_ids = [argv[index + 1] for index, token in enumerate(argv) if token == "--case"]
            root = env.tp_root()
            before = set(os.listdir(root)) if root.is_dir() else set()
            # ``env.run`` 內禁止真實子程序的替身蓋掉了 ``bench`` 的 ProcTable，這裡重新裝上。
            with mock.patch.dict(os.environ, dict(child_env)), mock.patch.object(subprocess, "run", procs):
                _run_plugin(module, case_ids, env.root / "artifacts")
            for name in sorted(set(os.listdir(root)) - before):
                tp_names.append(name)
                path = root / name / "report.json"
                document = json.loads(path.read_text(encoding="utf-8"))
                metas.append(dict(document["meta"]))
                if rewrite is not None:
                    rewrite(document["meta"])
                    path.write_text(json.dumps(document, ensure_ascii=False, indent=1), encoding="utf-8")
        except BaseException as exc:
            # adapter 會把引擎呼叫的例外當成啟動失敗（INFRA）；另外收起來，避免替身壞掉被當成拒收。
            errors.append(exc)
            raise
        return CmdResult(rc=0, stdout=b"", stderr=b"", elapsed_s=1.0, timed_out=False)

    monkeypatch.setattr(env.engine, "testpilot", testpilot)
    run = env.run("B")
    assert errors == [], errors
    return PluginRun(run=run, tp_names=tp_names, metas=metas)


def _has_note(run: Any, text: str) -> bool:
    return any(text in note for note in run.notes)


@pytest.mark.core_portable
@pytest.mark.memory_only
@pytest.mark.parametrize("variant", ["frozen", "other_dir", "missing", "same_via_link"])
def test_l2_real_plugin_report_reaches_adapter(tmp_path, bench, monkeypatch, variant):
    """A-3（EN-3，T6-2 L2／L3 接線設計 §2.8、§3.1）：plugin 在 ``meta.plugin_root`` 記自己所在目錄，L2 adapter
    要求它解析後等於 ``<凍結 repo>/regression/serialwrap_regression``；``frozen``、``same_via_link`` 通過，
    ``other_dir``、``missing`` 判 INFRA ``testpilot plugin is not the frozen tree``。"""
    env = f23.build_env(tmp_path / "ab", layer="l2", case_ids=[L2_CASE])
    frozen = env.repo / "regression"
    loaded_from = frozen
    rewrite: Callable[[dict[str, Any]], None] | None = None
    if variant == "other_dir":
        loaded_from = tmp_path / "other" / "regression"
        for name in ("regression", "realhw"):
            shutil.copytree(env.repo / name, tmp_path / "other" / name)
    elif variant == "same_via_link":
        os.symlink(env.repo, tmp_path / "linked-repo", target_is_directory=True)
        loaded_from = tmp_path / "linked-repo" / "regression"
        link_value = str(loaded_from / "serialwrap_regression")
        rewrite = lambda meta: meta.update(plugin_root=link_value)  # noqa: E731
    elif variant == "missing":
        rewrite = lambda meta: meta.pop("plugin_root", None)  # noqa: E731

    with _plugin_tree(monkeypatch, loaded_from) as module:
        result = _run_l2_with_real_plugin(env, monkeypatch, module, rewrite)

    run = result.run
    assert len(result.metas) == 1, run.notes
    recorded = result.metas[0].get("plugin_root")
    accepted = variant in ("frozen", "same_via_link")
    observed = {
        "recorded": os.path.realpath(recorded) if isinstance(recorded, str) else recorded,
        "status": run.status,
        "refused": _has_note(run, NOT_FROZEN_NOTE),
    }
    assert observed == {
        "recorded": os.path.realpath(loaded_from / "serialwrap_regression"),
        "status": "PASS" if accepted else "INFRA_ERROR",
        "refused": not accepted,
    }, run.notes


@contextlib.contextmanager
def _profile_access_log() -> Iterator[list[str]]:
    """記錄對任何 ``default.yaml`` 的存在查詢與開檔；``/etc/serialwrap`` 底下一律回不存在、拒絕開檔，
    測試因此不會讀到本機的正式設定。"""
    seen: list[str] = []
    real_is_file, real_exists, real_path_open, real_open = Path.is_file, Path.exists, Path.open, open
    real_isfile, real_os_exists = os.path.isfile, os.path.exists

    def note(value: Any) -> str:
        if not isinstance(value, (str, os.PathLike)):
            return ""
        text = os.fspath(value).replace("\\", "/")
        if text.endswith("/default.yaml"):
            seen.append(text)
        return text

    def is_file(self: Path, *args: Any, **kwargs: Any) -> bool:
        return False if note(self).startswith(ETC_PROFILES) else real_is_file(self, *args, **kwargs)

    def exists(self: Path, *args: Any, **kwargs: Any) -> bool:
        return False if note(self).startswith(ETC_PROFILES) else real_exists(self, *args, **kwargs)

    def isfile(path: Any) -> bool:
        return False if note(path).startswith(ETC_PROFILES) else real_isfile(path)

    def os_exists(path: Any) -> bool:
        return False if note(path).startswith(ETC_PROFILES) else real_os_exists(path)

    def path_open(self: Path, *args: Any, **kwargs: Any) -> Any:
        if note(self).startswith(ETC_PROFILES):
            raise AssertionError("測試不得開啟 /etc/serialwrap 底下的檔")
        return real_path_open(self, *args, **kwargs)

    def builtin_open(file: Any, *args: Any, **kwargs: Any) -> Any:
        if note(file).startswith(ETC_PROFILES):
            raise AssertionError("測試不得開啟 /etc/serialwrap 底下的檔")
        return real_open(file, *args, **kwargs)

    with mock.patch.object(Path, "is_file", is_file), mock.patch.object(Path, "exists", exists), \
            mock.patch.object(Path, "open", path_open), mock.patch("builtins.open", builtin_open), \
            mock.patch.object(os.path, "isfile", isfile), mock.patch.object(os.path, "exists", os_exists):
        yield seen


def _bcm_profile(path: Path, origin: str, *, platform: str = "bcm") -> None:
    _write_yaml(path, {"profiles": {f"{platform}-{origin}": {"platform": platform, "origin": origin}}})


def _profile_lookups() -> dict[str, tuple[Any, list[str]]]:
    """f10 兩個檔各查一次 bcm template：回傳 ``{名稱: (取到的 origin 或 None, 依序碰過的 default.yaml)}``。"""
    from serialwrap_regression.cases import f10_device_handoff, f10_login_creds

    out: dict[str, tuple[Any, list[str]]] = {}
    with _profile_access_log() as seen:
        found = f10_login_creds._find_prod_bcm_template()
        out["login"] = (None if found is None else found[1]["origin"], list(dict.fromkeys(seen)))
    with _profile_access_log() as seen:
        template = f10_device_handoff._prod_template_for("bcm")
        out["handoff"] = (None if template is None else template["origin"], list(dict.fromkeys(seen)))
    return out


@pytest.mark.core_portable
@pytest.mark.memory_only
@pytest.mark.parametrize("variant", ["side", "standalone"])
def test_side_inputs_and_report_dir(tmp_path, bench, monkeypatch, variant):
    """A-5（EN-5、RS-2，T6-2 L2／L3 接線設計 §2.8、§2.10、§3.1）。

    - ``side``（設了 ``SERIALWRAP_PROFILE_DIR`` 與本側標記）：f10 兩個檔只看該目錄的 ``default.yaml``，該目錄
      沒有 bcm template 時也不退回 ``/etc`` 或家目錄；plugin 的報告目錄叫 ``tp-<時間>-<標記>``，adapter 拒收
      不帶標記的新目錄。
    - ``standalone``（兩者都沒設）：候選清單、報告目錄名與 adapter 行為和現在相同。
    """
    side = variant == "side"
    for key in (PROFILE_DIR_ENV, TAG_ENV):
        monkeypatch.delenv(key, raising=False)
    home_profile = bench.home / ".config" / "serialwrap" / "profiles" / "default.yaml"
    _bcm_profile(home_profile, "home")
    side_dir = tmp_path / "side-profiles"
    side_profile = side_dir / "default.yaml"
    _bcm_profile(side_profile, "side")
    instance_env: dict[str, str] = {}
    if side:
        instance_env = {PROFILE_DIR_ENV: str(side_dir), TAG_ENV: RESOURCE_TAG}
        for key, value in instance_env.items():
            monkeypatch.setenv(key, value)
    monkeypatch.syspath_prepend(str(REPO_ROOT / "regression"))

    # profile 來源
    lookups = _profile_lookups()
    # 本側目錄沒有 bcm template：不得退回家目錄的那一份。
    _bcm_profile(side_profile, "side", platform="shell")
    without_bcm = _profile_lookups()

    # 真 plugin 的報告目錄名，經真正的 adapter
    env = f23.build_env(tmp_path / "ab", layer="l2", case_ids=[L2_CASE])
    env.add_instance_env("B", instance_env)
    with _plugin_tree(monkeypatch, env.repo / "regression") as module:
        real = _run_l2_with_real_plugin(env, monkeypatch, module)

    # adapter 面對一個不帶標記的新目錄（引擎替身照舊命名 ``tp-261219-<序號>``）
    other = f23.build_env(tmp_path / "untagged", layer="l2", case_ids=[L2_CASE])
    other.add_instance_env("B", instance_env)
    untagged = other.run("B")

    etc_profile = f"{ETC_PROFILES}profiles/default.yaml"
    standalone_order = [etc_profile, home_profile.as_posix()]
    expected_lookup = ("side", [side_profile.as_posix()]) if side else ("home", standalone_order)
    expected_without_bcm = (None, [side_profile.as_posix()]) if side else ("home", standalone_order)
    name_pattern = rf"tp-\d{{6}}-\d{{6}}-{RESOURCE_TAG}" if side else r"tp-\d{6}-\d{6}"
    observed = {
        "login": lookups["login"],
        "handoff": lookups["handoff"],
        "login_without_bcm": without_bcm["login"],
        "handoff_without_bcm": without_bcm["handoff"],
        "report_dirs": len(real.tp_names),
        "report_dir_name_ok": [bool(re.fullmatch(name_pattern, name)) for name in real.tp_names],
        "real_plugin_status": real.run.status,
        "untagged_status": untagged.status,
        "untagged_engine_calls": len(other.engine.invocations),
        "untagged_copied": (Path(untagged.report_dir) / "testpilot").exists(),
    }
    assert observed == {
        "login": expected_lookup,
        "handoff": expected_lookup,
        "login_without_bcm": expected_without_bcm,
        "handoff_without_bcm": expected_without_bcm,
        "report_dirs": 1,
        "report_dir_name_ok": [True],
        "real_plugin_status": "PASS",
        "untagged_status": "INFRA_ERROR" if side else "PASS",
        "untagged_engine_calls": 1,
        "untagged_copied": not side,
    }, (real.tp_names, real.run.notes, untagged.notes)


# ---------------------------------------------------------------- T6-2 L2／L3 接線 PR A2：引擎沿用 bench 鎖


BENCH_FD_ENV = "SW_STAGE3_BENCH_LOCK_FD"
# 子行程進入點：以一般的 python（不是巢狀 pytest）import 本檔，呼叫 ``_engine_child``。
_ENGINE_CHILD = """
import sys
sys.path[:0] = sys.argv[1:3]
import test_stage3_l23_producers as producers
producers._engine_child(sys.argv[3], sys.argv[4])
"""


def _run_l2_engine(bench: Bench, patch: Any) -> dict[str, Any]:
    """L2：經真正的 regression plugin（``prepare_run`` → ``run_preflight``）跑一次。"""
    _stub_testpilot_api(patch)
    patch.syspath_prepend(str(REPO_ROOT / "regression"))
    module = _wire_plugin(importlib.import_module(_PLUGIN_MODULE), patch)
    from serialwrap_regression import core

    executed: list[str] = []
    stub = core.run_case_blackbox
    patch.setattr(core, "run_case_blackbox", lambda case_id, ctx: executed.append(case_id) or stub(case_id, ctx))
    try:
        _drive_plugin(module, bench)
    except module.PreflightRefused as exc:
        return {"refused": True, "lock_refusal": "benchlock" in str(exc), "ran": bool(executed)}
    return {"refused": False, "lock_refusal": False, "ran": bool(executed)}


def _run_l3_engine(bench: Bench, patch: Any) -> dict[str, Any]:
    """L3：經真正的 ``realhw.__main__.main`` 跑一次。"""
    run = _run_realhw(bench, patch, ["--tier", "p0"])
    notes = run.report()["meta"]["preflight_notes"]
    return {"refused": run.rc == 2, "lock_refusal": any("benchlock" in note for note in notes),
            "ran": run.run_cases_calls > 0}


def _engine_child(layer: str, root: str) -> None:
    """子行程內執行：除了 bench 鎖，外部呼叫全部用 ``_install_bench`` 的替身；最後一行印出結果 JSON。"""
    patch = pytest.MonkeyPatch()
    try:
        bench = _install_bench(Path(root), patch, real_bench_lock=True)
        outcome = _run_l2_engine(bench, patch) if layer == "l2" else _run_l3_engine(bench, patch)
    finally:
        patch.undo()
    print(json.dumps(outcome, sort_keys=True))


def _engine_in_child(layer: str, root: Path, value: str | None, pass_fds: tuple[int, ...]) -> dict[str, Any]:
    env = {key: item for key, item in os.environ.items() if not key.startswith("SW_STAGE3_")}
    if value is not None:
        env[BENCH_FD_ENV] = value
    env["PYTHONDONTWRITEBYTECODE"] = "1"
    done = subprocess.run(
        [sys.executable, "-c", _ENGINE_CHILD, str(REPO_ROOT / "tests"), str(REPO_ROOT), layer, str(root)],
        env=env, cwd=root, pass_fds=pass_fds, capture_output=True, text=True, timeout=300)
    assert done.returncode == 0, done.stderr
    return json.loads(done.stdout.splitlines()[-1])


@pytest.mark.posix_only
@pytest.mark.process_rpc
@pytest.mark.parametrize("layer", ["l2", "l3"])
def test_engines_accept_only_real_lock(tmp_path, layer):
    """A-8（LK-3、LK-4，T6-2 L2／L3 接線設計 §2.3、§3.1）：父行程持 bench 鎖時，引擎（子行程）只有拿到繼承的描述子
    才通過；只設變數、或兩者都不設，一律拒跑。引擎結束後父行程仍持鎖。``free_unset``（沒人持鎖、不設變數）是
    替身接線的對照：它通過，才表示其他案的拒跑來自 bench 鎖。"""
    import fcntl

    observed: dict[str, Any] = {}
    for name in ("passed", "env_only", "unset", "free_unset"):
        root = tmp_path / name
        root.mkdir()
        lock = root / "bench.lock"  # testbed 與 realhw 設定的 bench_lock_path
        holder = os.open(lock, os.O_RDWR | os.O_CREAT, 0o600)
        inherited = fcntl.fcntl(holder, fcntl.F_DUPFD_CLOEXEC, 200)
        try:
            if name != "free_unset":
                fcntl.flock(inherited, fcntl.LOCK_EX | fcntl.LOCK_NB)
            value = str(inherited) if name in ("passed", "env_only") else None
            outcome = _engine_in_child(layer, root, value, (inherited,) if name == "passed" else ())
            if name != "free_unset":
                probe = os.open(lock, os.O_RDWR)
                try:
                    fcntl.flock(probe, fcntl.LOCK_EX | fcntl.LOCK_NB)
                    outcome["parent_still_holds"] = False
                except BlockingIOError:
                    outcome["parent_still_holds"] = True
                finally:
                    os.close(probe)
            observed[name] = outcome
        finally:
            os.close(inherited)
            os.close(holder)

    accepted = {"refused": False, "lock_refusal": False, "ran": True}
    refused = {"refused": True, "lock_refusal": True, "ran": False}
    assert observed == {
        "passed": {**accepted, "parent_still_holds": True},
        "env_only": {**refused, "parent_still_holds": True},
        "unset": {**refused, "parent_still_holds": True},
        "free_unset": accepted,
    }
