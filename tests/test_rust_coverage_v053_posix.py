"""0.5.3 A4 覆蓋率工具中需要真的啟動子行程的測試（POSIX `#!/bin/sh` 替身）。

`test_rust_coverage_v053.py` 是 `core_portable`＋`memory_only`；平台與資源分類不同的測試放在本檔。
"""

from __future__ import annotations

import importlib
import importlib.util
import sys
from pathlib import Path

import pytest

pytestmark = [pytest.mark.posix_only, pytest.mark.process_rpc]

PKG_DIR = Path(__file__).resolve().parents[1] / "scripts" / "rust" / "coverage_v053"


def _sub(name: str):
    package = "coverage_v053_under_test"
    if package not in sys.modules:
        spec = importlib.util.spec_from_file_location(package, PKG_DIR / "__init__.py", submodule_search_locations=[str(PKG_DIR)])
        assert spec is not None and spec.loader is not None, "scripts/rust/coverage_v053 尚未存在"
        module = importlib.util.module_from_spec(spec)
        sys.modules[package] = module
        spec.loader.exec_module(module)
    return importlib.import_module(f"{package}.{name}")


def _run_stub(env, name, *args):
    import subprocess

    return subprocess.run([name, *args], env=env, capture_output=True, text=True, timeout=20)


def test_k6_isolated_systemctl_stub_reports_an_inactive_unit_for_read_only_show_and_fails_mutations(tmp_path):
    """handoff_stop 會在 CLI 前後以 `systemctl --user show` 比對監管項狀態；拋棄式環境須像「單元未啟動」而不是失敗。

    變更類子命令（start／stop／enable…）仍一律失敗並記錄，確保量測不會動到主機的監管項。
    """
    runner = _sub("runner")
    env = runner.isolated_env({"PATH": "/usr/bin:/bin"}, tmp_path / "iso")
    shown = _run_stub(env, "systemctl", "--user", "show", "serialwrap.service", "-p", "MainPID", "-p", "ActiveEnterTimestamp")
    assert shown.returncode == 0, shown.stderr
    assert "MainPID=0" in shown.stdout.splitlines()
    assert "ActiveEnterTimestamp=" in shown.stdout.splitlines()
    assert shown.stdout == _run_stub(env, "systemctl", "--user", "show", "serialwrap.service").stdout, "前後兩次查詢必須相同"
    for args in (("--user", "stop", "serialwrap.service"), ("--user", "restart", "serialwrap.service"), ("--user", "enable", "serialwrap.service")):
        assert _run_stub(env, "systemctl", *args).returncode != 0, args
    for other in ("loginctl", "sudo", "systemd-run", "docker"):
        assert _run_stub(env, other, "show", "x").returncode != 0, other
    calls = (tmp_path / "iso" / "stub-calls.log").read_text(encoding="utf-8")
    assert "systemctl --user stop serialwrap.service" in calls, "替身呼叫要記錄，供量測後稽核"


def test_k6_workspace_wrapper_instruments_workspace_crates_and_skips_probes_and_build_scripts(tmp_path):
    """RUSTC_WORKSPACE_WRAPPER 原生包裝程式只對工作區編譯加插樁，略過 rustc 探測、build script 與 proc-macro。"""
    import json
    import subprocess

    runner = _sub("runner")
    exe = runner.build_workspace_wrapper(tmp_path / "wrap", "linux")
    echo_script = tmp_path / "fake_rustc.py"
    echo_script.write_text("import json, sys; print(json.dumps(sys.argv[1:]))\n", encoding="utf-8")
    shim = tmp_path / "fake_rustc.sh"
    shim.write_text(f'#!/bin/sh\nexec "{sys.executable}" "{echo_script}" "$@"\n', encoding="utf-8")
    shim.chmod(0o755)

    def invoke(*args: str) -> list[str]:
        res = subprocess.run([str(exe), str(shim), *args], capture_output=True, text=True, check=True)
        return json.loads(res.stdout)

    assert invoke("-vV") == ["-vV"]
    assert invoke("--crate-name", "___", "--print=file-names") == ["--crate-name", "___", "--print=file-names"]
    assert invoke("--crate-name", "build_script_build", "build.rs") == ["--crate-name", "build_script_build", "build.rs"]
    assert invoke("--crate-name", "pm", "--crate-type", "proc-macro") == ["--crate-name", "pm", "--crate-type", "proc-macro"]
    ws_args = invoke("--crate-name", "sw_core", "--crate-type", "lib", "crates/sw-core/src/lib.rs")
    assert ws_args[-4:] == ["-C", "instrument-coverage", "-C", "llvm-args=-runtime-counter-relocation"]
    rsp_args = invoke("@args.rsp")
    assert rsp_args[-4:] == ["-C", "instrument-coverage", "-C", "llvm-args=-runtime-counter-relocation"]
