"""issue 269：Linux 上可驗證的 Windows 測試接線防線；原生行為仍須 Windows CI。"""
from pathlib import Path

import pytest

pytestmark = [pytest.mark.core_portable, pytest.mark.memory_only]
ROOT = Path(__file__).resolve().parents[1]


def source(path):
    return (ROOT / path).read_text(encoding="utf-8")


def test_com_update_uses_native_scope_and_explicit_endpoint():
    text = source("crates/sw-daemon/tests/cap_windows_com_p7.rs")
    assert 'cli_vars.remove("SERIALWRAP_TEST_UPDATE_SOCKET")' in text
    assert 'spawn_with(&env, &vars, &["--socket", &endpoint])' in text


def test_successor_requires_exact_stable_image():
    text = source("crates/sw-pal/src/test_support/mod.rs")
    assert "image == expected" in text
    text = source("crates/sw-daemon/tests/support/windows_native.rs")
    assert 'install.join("bin").join("serialwrapd.exe")' in text
    assert "&self.expected_image" in text


def test_control_stop_checks_nonempty_queue_flush_ids():
    text = source("crates/sw-daemon/tests/windows_lifecycle.rs")
    assert "TraceEvent::SessionsDrained { flushed" in text
    assert '"FLUSHED_BY_SHUTDOWN"' in text
    assert '"accepted"' in text
    assert '"foreground-started"' in text


def test_control_stop_includes_formal_executable():
    text = source("crates/sw-daemon/tests/support/windows_native.rs")
    assert 'env!("CARGO_BIN_EXE_serialwrapd")' in text
    text = source("crates/sw-daemon/tests/windows_lifecycle.rs")
    assert 'env!("CARGO_BIN_EXE_serialwrapd")' in text
    assert "cap_interactive_desktop__formal_console_close_keeps_daemon" in text


def test_formal_start_closes_private_console_and_preserves_pid():
    text = source("crates/sw-daemon/tests/windows_lifecycle.rs")
    assert 'cmd.args(["daemon", "start", "--force-spawn"])' in text
    assert "sw_pal::test_support::close_test_console()" in text
    body = text.split("fn formal_console_case(", 1)[1].split("#[cfg(", 1)[0]
    assert body.index("host.exited()") < body.index('env.call("health.ping"') < body.index("running.stop()")
    assert body.count('Some(i64::from(pid))') == 2


def test_gui_daemon_never_attaches_starter_console():
    for base in (ROOT / "crates").glob("*/src"):
        for path in base.rglob("*.rs"):
            if "test_support" not in path.parts:
                assert "AttachConsole" not in path.read_text(encoding="utf-8"), str(path)
    assert '#![windows_subsystem = "windows"]' in source("crates/sw-daemon/src/main.rs")
    text = source("crates/sw-pal/src/process/windows.rs")
    assert "DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP" in text


def test_console_pid_uses_atomic_publisher_and_shared_reader():
    text = source("crates/sw-daemon/tests/windows_lifecycle.rs")
    assert "publish_console_pid(&root" in text
    assert text.count('read_console_pid(&env.path("console-child-pid"))') == 3
    support = source("crates/sw-daemon/tests/support/windows_native.rs")
    assert "fs::rename" in support
    assert "pid != 0" in support


def test_recover_stop_preserves_twenty_five_second_budget():
    text = source("crates/sw-daemon/tests/windows_lifecycle.rs")
    body = text.split("fn stop_from_second_connection_during_force_recover()", 1)[1]
    assert "stopped.elapsed() <= Duration::from_secs(25)" in body


def test_pause_marker_waits_for_complete_pid():
    text = source("crates/sw-daemon/tests/windows_lifecycle.rs")
    assert 'wait_text(&pause.join("arrived"), &format!("pid={}\\n", d.child.id()))' in text


def test_background_stimuli_precede_stop_accept_request():
    text = source("crates/sw-daemon/src/service.rs")
    body = text.split("fn request_stop_after", 1)[1].split("#[cfg(test)]", 1)[0]
    assert body.index("before_handoff_stop_accept") < body.index("stop_accept.request()")
    text = source("crates/sw-daemon/tests/windows_lifecycle.rs")
    assert "before_handoff_stop_accept: hooks_window.then" in text
    assert '"handoff-baseline-opens"' in text
    assert "after_handoff_grant: hooks_window.then" in text


def test_acl_guard_arms_after_backup_and_drop_does_not_assert():
    text = source("crates/sw-daemon/tests/support/windows_native.rs")
    body = text.split("impl DenyWrite {", 1)[1]
    assert body.index('assert!(status.success(), "備份') < body.index("let mut guard = Self")
    drop = text.split("impl Drop for DenyWrite", 1)[1].split("///", 1)[0]
    assert "try_restore" in drop
    assert "assert!" not in drop


def test_formal_close_requires_confirmed_control_event_and_rejects_api_error():
    text = source("crates/sw-daemon/tests/windows_lifecycle.rs")
    assert "install_console_close_exit_handler()" in text
    assert "require_console_close_code(host.exited().code())" in text
    # 正案與負案共用父案例的回傳值；父案例不得自行分流。
    case = text.split("fn formal_console_case(", 1)[1].split("\n}\n", 1)[0]
    assert "if close_failure { env.vars.insert" in case and case.count("close_failure") == 2
    assert case.rstrip().endswith("closed")
    assert "daemon.stop" not in case.split("另一個 daemon 不受影響", 1)[1]
    workflow = source(".github/workflows/rust.yml")
    # 正式執行檔必須分開建（功能旗標不得聯集），而且都在帶 test-fakes 的測試之前。
    step = workflow.split("issue 269", 1)[1]
    lifecycle = step.index("--test windows_lifecycle")
    assert step.index("cargo build --locked -p sw-daemon\n") < lifecycle
    assert step.index("cargo build --locked -p sw-cli\n") < lifecycle
    assert "$env:SW_TEST_SERIALWRAP =" in workflow and "$env:SW_TEST_SERIALWRAPD =" in workflow
    assert "formal_console_close_api_error_is_rejected" in text
    support = source("crates/sw-pal/src/test_support/mod.rs")
    assert "CTRL_CLOSE_EVENT" in support and "ExitProcess" in support


def test_delayed_parent_has_order_checks_and_separate_deadline_oracle():
    text = source("crates/sw-daemon/tests/windows_lifecycle.rs")
    body = text.split("fn handoff_window_case(", 1)[1]
    assert "replied.elapsed()" not in body
    assert '"window-verified"' in body
    deadline = source("crates/sw-daemon/tests/handoff_stop.rs")
    assert "fn handoff_ok_then_sc11_stop_order()" in deadline
    assert "took + Duration::from_millis(500) >= HANDOFF_DRAIN_GRACE" in deadline
