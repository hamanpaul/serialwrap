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
    assert "formal_console_control_stops_and_releases_lock" in text


def test_gui_daemon_attaches_parent_console_before_handler():
    text = source("crates/sw-pal/src/signal/windows.rs")
    assert text.index("AttachConsole(ATTACH_PARENT_PROCESS)") < text.index("SetConsoleCtrlHandler(Some(handle_console_control)")


def test_recover_stop_preserves_twenty_five_second_budget():
    text = source("crates/sw-daemon/tests/windows_lifecycle.rs")
    body = text.split("fn stop_from_second_connection_during_force_recover()", 1)[1]
    assert "stopped.elapsed() <= Duration::from_secs(25)" in body


def test_pause_marker_waits_for_complete_pid():
    text = source("crates/sw-daemon/tests/windows_lifecycle.rs")
    assert 'wait_text(&pause.join("arrived"), &format!("pid={}\\n", d.child.id()))' in text


def test_background_stimuli_precede_shutdown_freeze():
    text = source("crates/sw-daemon/src/daemon_main.rs")
    start = text.index('dlog!(Level::Info, "daemon_stopping")')
    assert text.index("hooks.before_shutdown_freeze", start) < text.index("svc.shutdown_freeze()", start)
    text = source("crates/sw-daemon/tests/windows_lifecycle.rs")
    assert "before_shutdown_freeze: hooks_window.then" in text
    assert '"handoff-baseline-opens"' in text
    assert "after_handoff_grant: hooks_window.then" in text


def test_acl_guard_arms_after_backup_and_drop_does_not_assert():
    text = source("crates/sw-daemon/tests/support/windows_native.rs")
    body = text.split("impl DenyWrite {", 1)[1]
    assert body.index('assert!(status.success(), "備份') < body.index("let mut guard = Self")
    drop = text.split("impl Drop for DenyWrite", 1)[1].split("///", 1)[0]
    assert "try_restore" in drop
    assert "assert!" not in drop
