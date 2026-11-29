"""P4-T12 `setup` 更新與 `setup --rollback` 黑箱契約（SC-23）。

規格來源：`docs/rust-refactor/plans/05-stage1b-rust-cli-mgmt.md` Task 12；所有 tty 互動經隔離 P2 bridge。
"""
from __future__ import annotations

import hashlib
import json
import os
import shutil
import subprocess
import sys
import time
from pathlib import Path

import pytest

from bb_harness import isolated_env, repo_root
from bb_l15 import (
    OLD_BUNDLE_VERSION,
    NEW_BUNDLE_VERSION,
    bundle_manifest_path,
    BridgeTarget,
    RaisingThread,
    assert_no_tx_after,
    current_release_path,
    daemon_pid,
    finish_test_rig,
    installed_version,
    json_stdout,
    make_push_file,
    prepare_profile,
    resume_pause,
    rpc,
    run_cli,
    select_bundle,
    start_file_push,
    start_python_daemon,
    stop_current_daemon,
    stop_owned_python_daemon,
    make_install_root as setup_install_root,
    tx_bytes,
    update_bundles,
    wait_pause,
    wait_rx_contains,
    wait_session,
    wait_wire_contains,
    wal_rows,
)

pytestmark = [pytest.mark.posix_only]

# busy 案例的 push 大小（依 ACK-gated 路徑實測吞吐決定，見該案例 docstring）。
BUSY_PUSH_BYTES = 16 * 1024
# 首個 chunk 的 ACK 延遲（毫秒）：須大於 setup 被拒所需時間。量測（WSL2 bridge）：in-flight push 期間
# `setup --on-demand` 被拒約 7.2 s；取 20 s（餘裕約 13 s）。
# 單一 chunk 等待逾時須大於此延遲，否則 CLI 在 ACK 到來前已逾時並送出清理指令（`SW_XFER_CLEANUP_`），
# 該 TX 會落在拒絕視窗內、破壞零 TX 斷言；故另以 `chunk_timeout_s` 放寬（見 BUSY_CHUNK_TIMEOUT_S）。
BUSY_FIRST_ACK_DELAY_MS = 20000
BUSY_CHUNK_TIMEOUT_S = BUSY_FIRST_ACK_DELAY_MS / 1000 + 40
# 交接排空窗口長度（sw_core/daemon.py `HANDOFF_DRAIN_GRACE_S`）；黑箱不得 import sw_core，故於此重述。
HANDOFF_DRAIN_GRACE_S = 3.0
# DeviceWatcher 預設輪詢間隔 1.0 s（sw_core/device_watcher.py）。每次連結變動後等待略大於一個週期，
# 確保至少一次重探已看見該變動（連結移除與復原皆然）。
DEVICE_RESCAN_WAIT_S = 1.1


def _file_access_metadata_fingerprint(path: Path) -> str:
    """讀取 journal 授權的 POSIX config owner/group/mode，不含時間戳。"""
    metadata = path.stat()
    return (
        f"uid={metadata.st_uid};gid={metadata.st_gid};mode={metadata.st_mode & 0o7777:04o}"
    )


def _install_old(tmp_path: Path, env: dict[str, str], bundle: Path) -> tuple[Path, Path]:
    cli = select_bundle(env, bundle)
    setup_install_root(tmp_path, env)
    prepare_profile(env)
    result = run_cli(cli, ["setup", "--on-demand"], env)
    assert result.returncode == 0, result.stdout + result.stderr
    return cli, Path(env["SERIALWRAP_INSTALL_ROOT"])


def _start_rig(tmp_path: Path, env: dict[str, str], *, delay_ms: int = 1):
    profile_dir = prepare_profile(env)
    bridge = BridgeTarget.start(tmp_path / "bridge", env, delay_ms=delay_ms)
    try:
        daemon = start_python_daemon(env, profile_dir, bridge=bridge)
    except BaseException:
        bridge.stop()
        raise
    return bridge, daemon


def _stop_rig(bridge: BridgeTarget, daemon, cli: Path, env: dict[str, str]) -> None:
    finish_test_rig(bridge, daemon, cli, env)


def _record_inst4_l15_bundle_evidence(old: Path, new: Path) -> None:
    """需要時記錄本次 L1.5 實際使用的 bundle 與執行檔雜湊。"""
    evidence_file = os.environ.get("SW_INST4_L15_EVIDENCE_FILE")
    cargo_target = os.environ.get("CARGO_TARGET_DIR")
    if not evidence_file:
        return
    if not cargo_target:
        raise AssertionError("記錄 inst4 L1.5 bundle 證據時必須指定 CARGO_TARGET_DIR")

    target_root = Path(cargo_target).resolve()
    evidence_path = Path(evidence_file).resolve()
    try:
        evidence_path.relative_to(target_root)
    except ValueError as exc:
        raise AssertionError(f"inst4 L1.5 證據檔必須位於 CARGO_TARGET_DIR：{evidence_path}") from exc

    rows = []
    for version, bundle in zip((OLD_BUNDLE_VERSION, NEW_BUNDLE_VERSION), (old, new), strict=True):
        bundle = bundle.resolve()
        try:
            bundle.relative_to(target_root)
        except ValueError as exc:
            raise AssertionError(f"inst4 L1.5 bundle 必須位於 CARGO_TARGET_DIR：{bundle}") from exc
        manifest = bundle_manifest_path(bundle, version)
        executables = {}
        for name in ("serialwrap", "serialwrapd"):
            executable = bundle / "bin" / name
            if not executable.is_file() or not os.access(executable, os.X_OK):
                raise AssertionError(f"inst4 L1.5 bundle 缺少可執行檔：{executable}")
            executables[name] = {
                "path": str(executable.resolve()),
                "sha256": hashlib.sha256(executable.read_bytes()).hexdigest(),
            }
        rows.append({
            "version": version,
            "bundle_root": str(bundle),
            "manifest_path": str(manifest.resolve()),
            "manifest_sha256": hashlib.sha256(manifest.read_bytes()).hexdigest(),
            "executables": executables,
        })
    evidence_path.parent.mkdir(parents=True, exist_ok=True)
    evidence_path.write_text(
        json.dumps(rows, ensure_ascii=False, sort_keys=True, indent=2) + "\n",
        encoding="utf-8",
    )


@pytest.mark.rust_only
@pytest.mark.case("sc23-setup-rollback")
@pytest.mark.process_rpc
@pytest.mark.pidns_rig
def test_fresh_install_blackbox(tmp_path: Path) -> None:
    """隔離 HOME＋空 install root＋stub PATH：setup --on-demand → daemon start → session list；profiles／config 存在。"""
    env = isolated_env(tmp_path)
    # 預設讀本測試專用的 mkbundle 產物 target/mkbundle-pytest（非共享的 target/mkbundle-dev，後者可能是舊版無標記目錄）。
    sw_bundle = os.environ.get("SW_BUNDLE", str(repo_root() / "target" / "mkbundle-pytest"))
    cli_bin = Path(sw_bundle) / "bin" / "serialwrap"
    assert cli_bin.is_file(), f"缺少 bundle CLI：{cli_bin}（請先 scripts/rust/mkbundle.sh --dev --out {sw_bundle}，或設 SW_BUNDLE）"
    daemon_started = False
    start_attempted = False
    try:
        res = subprocess.run([str(cli_bin), "setup", "--on-demand"], env=env, capture_output=True, text=True, timeout=30)
        assert res.returncode == 0, res.stdout + res.stderr
        assert (Path(env["SERIALWRAP_CONFIG_DIR"]) / "config.yaml").exists()
        assert (Path(env["SERIALWRAP_CONFIG_DIR"]) / "profiles" / "default.yaml").exists()
        start_attempted = True
        res_start = subprocess.run([str(cli_bin), "daemon", "start"], env=env, capture_output=True, text=True, timeout=30)
        daemon_started = res_start.returncode == 0
        assert res_start.returncode == 0, res_start.stdout + res_start.stderr
        res_list = subprocess.run([str(cli_bin), "session", "list"], env=env, capture_output=True, text=True, timeout=30)
        assert res_list.returncode == 0, res_list.stdout + res_list.stderr
    finally:
        active_error = sys.exc_info()[1]
        if start_attempted:
            try:
                status = subprocess.run(
                    [str(cli_bin), "daemon", "status"], env=env, capture_output=True, text=True,
                    timeout=30, check=False,
                )
                payload = json.loads(status.stdout) if status.stdout else {}
                if daemon_started or payload.get("ok") is True:
                    stopped = subprocess.run(
                        [str(cli_bin), "daemon", "stop"], env=env, capture_output=True, text=True,
                        timeout=30, check=False,
                    )
                    if stopped.returncode != 0:
                        raise RuntimeError(stopped.stdout + stopped.stderr)
            except BaseException as cleanup_error:
                if active_error is None:
                    raise
                active_error.add_note(
                    f"隔離 fresh-install daemon 清理失敗：{type(cleanup_error).__name__}: {cleanup_error}"
                )


@pytest.mark.rust_only
@pytest.mark.posix_pty
@pytest.mark.pidns_rig
def test_update_rollback_ab_isolated(tmp_path: Path, env: dict[str, str]) -> None:
    """透過 bridge 以 0.4.1 安裝、更新至目前版本，再以真正 rollback 還原 0.4.1。"""
    old, new = update_bundles()
    old_cli, _root = _install_old(tmp_path, env, old)
    bridge, daemon = _start_rig(tmp_path, env)
    new_cli = select_bundle(env, new)
    try:
        before_pid = daemon_pid(env)
        update = run_cli(new_cli, ["setup", "--on-demand"], env, timeout_s=180.0)
        assert update.returncode == 0, update.stdout + update.stderr
        assert installed_version(env) == NEW_BUNDLE_VERSION
        after_update_pid = daemon_pid(env)
        assert after_update_pid != before_pid
        assert wait_session(env)["state"] == "READY"

        rollback = run_cli(new_cli, ["setup", "--rollback"], env, timeout_s=180.0)
        assert rollback.returncode == 0, rollback.stdout + rollback.stderr
        assert installed_version(env) == OLD_BUNDLE_VERSION
        status = rpc(env, "health.status")
        assert status.get("ok") is True and status.get("version") == OLD_BUNDLE_VERSION, status
        assert daemon_pid(env) != after_update_pid
    finally:
        _stop_rig(bridge, daemon, old_cli, env)


@pytest.mark.rust_only
@pytest.mark.posix_pty
@pytest.mark.pidns_rig
def test_update_busy_l15_zero_tx(tmp_path: Path, env: dict[str, str]) -> None:
    """file push 正在 target 上處理 chunk 時更新回 SESSION_BUSY，更新期間 bridge DUT TX 無新增。

    時序設計（量測依據）：push 採 ACK-gated（`ack_mode=auto`，每個 chunk 等板端 `SW_XFER_CHUNK_42`），
    DUT 於首個 chunk 延遲 `BUSY_FIRST_ACK_DELAY_MS` 才回 ACK。CLI 在 ACK 到來前不送下一個 chunk，故首個 chunk TX 之後、
    ACK 之前的視窗內 TX 靜止；更新必須在該視窗內被拒，TX 差值為零。`wait_wire_contains` 對 TX 比對的是
    chunk 指令文字（`SW_XFER_CHUNK_` 前綴，數值由目標端 `$((6*7))` 展開），而非 ACK 字串 `SW_XFER_CHUNK_42`。

    檔案大小依量測：ACK-gated 路徑於 WSL2 bridge 實測約 2.2 KiB/s（64 KiB 約 30 s），因此本案例改用 16 KiB
    （4 個 chunk，約 8 s 完成＋首個 ACK 延遲 `BUSY_FIRST_ACK_DELAY_MS`），仍為多 chunk 且 push 全程在 join 逾時內結束。
    """
    old, new = update_bundles()
    old_cli, _root = _install_old(tmp_path, env, old)
    bridge, daemon = _start_rig(tmp_path, env, delay_ms=BUSY_FIRST_ACK_DELAY_MS)
    new_cli = select_bundle(env, new)
    source = tmp_path / "busy-push.bin"
    expected_md5, remote = make_push_file(source, size=BUSY_PUSH_BYTES)
    push_thread = None
    try:
        push_thread, push_rows = start_file_push(new_cli, env, source, remote, ack_mode="auto", chunk_timeout_s=BUSY_CHUNK_TIMEOUT_S)
        # 等整行 chunk 指令（含行尾換行）都已寫入 TX，避免快照落在半行上；此後 CLI 等待首個 ACK，TX 靜止。
        wait_wire_contains(bridge.evidence_dir, b"SW_XFER_CHUNK_'$((6*7))\n", timeout_s=30.0)
        tx_before = tx_bytes(bridge.evidence_dir)
        result = run_cli(new_cli, ["setup", "--on-demand"], env, timeout_s=30.0)
        data = json_stdout(result)
        assert result.returncode == 2, result.stdout + result.stderr
        assert data.get("error_code") == "SESSION_BUSY", data
        assert tx_bytes(bridge.evidence_dir) == tx_before
        assert daemon_pid(env) == daemon.proc.pid
        push_thread.join(180.0)
        assert not push_thread.is_alive(), f"{BUSY_PUSH_BYTES} B file push 未結束"
        assert len(push_rows) == 1
        push = json_stdout(push_rows[0])
        assert push_rows[0].returncode == 0, push_rows[0].stdout + push_rows[0].stderr
        assert push.get("bytes") == BUSY_PUSH_BYTES and push.get("md5") == expected_md5
        assert (bridge.remote_root / Path(remote).name).read_bytes() == source.read_bytes()
    finally:
        if push_thread is not None and push_thread.is_alive():
            push_thread.join(180.0)
        _stop_rig(bridge, daemon, old_cli, env)


@pytest.mark.rust_only
@pytest.mark.posix_pty
@pytest.mark.pidns_rig
def test_update_file_push_after_last_probe_l15(tmp_path: Path, env: dict[str, str]) -> None:
    """最後預檢後再開始 1 MiB push，交接拒絕且 Current／PID 不變；push 完成並驗 MD5。"""
    old, new = update_bundles()
    old_cli, root = _install_old(tmp_path, env, old)
    bridge, daemon = _start_rig(tmp_path, env, delay_ms=500)
    new_cli = select_bundle(env, new)
    source = tmp_path / "last-probe.bin"
    expected_md5, remote = make_push_file(source)
    pause_dir = tmp_path / "pause-safety-check"
    env.update({"SW_TEST_UPDATE_PAUSE_AFTER": "safety_check", "SW_TEST_UPDATE_PAUSE_DIR": str(pause_dir)})
    update_rows = []
    update_thread = RaisingThread(
        lambda: update_rows.append(run_cli(new_cli, ["setup", "--on-demand"], env, timeout_s=240.0)),
    )
    push_thread = None
    old_pid = daemon_pid(env)
    current_bytes = current_release_path(root).read_bytes()
    try:
        update_thread.start()
        wait_pause(pause_dir, "safety_check")
        push_thread, push_rows = start_file_push(new_cli, env, source, remote)
        wait_rx_contains(bridge.evidence_dir, b"SW_XFER_CHUNK_42", timeout_s=30.0)
        assert push_thread.is_alive()
        resume_pause(pause_dir, "safety_check")
        update_thread.join(120.0)
        assert not update_thread.is_alive(), "setup update 未在 120 秒內結束"
        update = update_rows[0]
        data = json_stdout(update)
        assert update.returncode == 2, update.stdout + update.stderr
        assert data.get("error_code") == "SESSION_BUSY", data
        assert data.get("handoff") == "refused", data
        assert daemon_pid(env) == old_pid
        assert installed_version(env) == OLD_BUNDLE_VERSION
        assert current_release_path(root).read_bytes() == current_bytes
        assert not any("shutdown" in json.dumps(row, ensure_ascii=False).lower() for row in wal_rows(env))
        push_thread.join(180.0)
        assert not push_thread.is_alive(), "1 MiB file push 未結束"
        assert len(push_rows) == 1
        push = json_stdout(push_rows[0])
        assert push_rows[0].returncode == 0, push_rows[0].stdout + push_rows[0].stderr
        assert push.get("bytes") == 1024 * 1024 and push.get("md5") == expected_md5
        assert (bridge.remote_root / Path(remote).name).read_bytes() == source.read_bytes()
    finally:
        if update_thread.is_alive():
            resume_pause(pause_dir, "safety_check")
            update_thread.join(15.0)
        if push_thread is not None and push_thread.is_alive():
            push_thread.join(180.0)
        env.pop("SW_TEST_UPDATE_PAUSE_AFTER", None)
        env.pop("SW_TEST_UPDATE_PAUSE_DIR", None)
        _stop_rig(bridge, daemon, old_cli, env)


@pytest.mark.rust_only
@pytest.mark.posix_pty
@pytest.mark.pidns_rig
def test_revert_new_daemon_push_not_aborted_l15(tmp_path: Path, env: dict[str, str]) -> None:
    """新版 daemon 已啟動後 push 持續阻止回滾 handoff；回滾待復原，push 完成後由舊 bundle 恢復。"""
    old, new = update_bundles()
    _record_inst4_l15_bundle_evidence(old, new)
    evidence_file = os.environ.get("SW_INST4_L15_EVIDENCE_FILE")
    if evidence_file:
        evidence = json.loads(Path(evidence_file).read_text(encoding="utf-8"))
        assert [row["version"] for row in evidence] == [OLD_BUNDLE_VERSION, NEW_BUNDLE_VERSION]
        for row in evidence:
            for name, record in row["executables"].items():
                executable = Path(record["path"])
                assert executable.is_file() and os.access(executable, os.X_OK), row
                assert hashlib.sha256(executable.read_bytes()).hexdigest() == record["sha256"], row
            manifest = Path(row["manifest_path"])
            assert hashlib.sha256(manifest.read_bytes()).hexdigest() == row["manifest_sha256"], row
    old_cli, root = _install_old(tmp_path, env, old)
    bridge, daemon = _start_rig(tmp_path, env, delay_ms=500)
    new_cli = select_bundle(env, new)
    pause_dir = tmp_path / "pause-new-daemon"
    env.update({
        "SW_TEST_UPDATE_PAUSE_AFTER": "start_and_verify:started",
        "SW_TEST_UPDATE_PAUSE_DIR": str(pause_dir),
        "SW_TEST_UPDATE_FORCE_VERIFY_FAIL": "smoke_failed",
    })
    update_rows = []
    update_thread = RaisingThread(
        lambda: update_rows.append(run_cli(new_cli, ["setup", "--on-demand"], env, timeout_s=240.0)),
    )
    push_thread = None
    old_pid = daemon_pid(env)
    source = tmp_path / "revert-push.bin"
    expected_md5, remote = make_push_file(source)
    try:
        update_thread.start()
        # 這個暫停點在 handoff、停舊 daemon、啟動新 bundle 之後，hosted runner 要超過預設 20 秒
        wait_pause(pause_dir, "start_and_verify:started", timeout_s=90.0)
        new_pid = daemon_pid(env)
        assert new_pid != old_pid
        assert wait_session(env)["state"] == "READY"
        push_thread, push_rows = start_file_push(new_cli, env, source, remote)
        wait_rx_contains(bridge.evidence_dir, b"SW_XFER_CHUNK_42", timeout_s=30.0)
        assert push_thread.is_alive()
        resume_pause(pause_dir, "start_and_verify:started")
        update_thread.join(120.0)
        assert not update_thread.is_alive(), "setup 驗證失敗後未結束"
        update = update_rows[0]
        data = json_stdout(update)
        report = data.get("update", {})
        assert update.returncode == 2, update.stdout + update.stderr
        assert report.get("revert_pending") is True, data
        assert report.get("revert_error", {}).get("error_code") == "SESSION_BUSY", data
        assert daemon_pid(env) == new_pid
        assert installed_version(env) == NEW_BUNDLE_VERSION
        assert not any("shutdown" in json.dumps(row, ensure_ascii=False).lower() for row in wal_rows(env))
        push_thread.join(180.0)
        assert not push_thread.is_alive(), "1 MiB file push 未結束"
        assert len(push_rows) == 1
        push = json_stdout(push_rows[0])
        assert push_rows[0].returncode == 0, push_rows[0].stdout + push_rows[0].stderr
        assert push.get("bytes") == 1024 * 1024 and push.get("md5") == expected_md5
        assert (bridge.remote_root / Path(remote).name).read_bytes() == source.read_bytes()

        # daemon 啟動會回寫有效 endpoint；中斷交易的 journal 必須已記錄這次合法寫入後的 config 指紋。
        config_path = Path(env["SERIALWRAP_CONFIG_DIR"]) / "config.yaml"
        journal_path = Path(env["SERIALWRAP_INSTALL_ROOT"]) / "install-journal.json"
        journal_original = json.loads(journal_path.read_text(encoding="utf-8"))["original"]
        current_config_sha256 = hashlib.sha256(config_path.read_bytes()).hexdigest()
        current_config_metadata = _file_access_metadata_fingerprint(config_path)
        assert current_config_sha256 == journal_original["config_written_sha256"], (
            "daemon 啟動不得把非預期內容寫入交易 config："
            f"current={current_config_sha256} journal={journal_original['config_written_sha256']}"
        )
        assert current_config_metadata == journal_original["config_written_metadata"], (
            "daemon 啟動後 journal 必須保留授權 config owner/group/mode："
            f"current={current_config_metadata} journal={journal_original['config_written_metadata']}"
        )

        env.pop("SW_TEST_UPDATE_PAUSE_AFTER", None)
        env.pop("SW_TEST_UPDATE_PAUSE_DIR", None)
        env.pop("SW_TEST_UPDATE_FORCE_VERIFY_FAIL", None)
        select_bundle(env, old)
        recovery = run_cli(old_cli, ["setup", "--on-demand"], env, timeout_s=180.0)
        assert recovery.returncode == 0, recovery.stdout + recovery.stderr
        assert installed_version(env) == OLD_BUNDLE_VERSION
        assert rpc(env, "health.status").get("version") == OLD_BUNDLE_VERSION
    finally:
        if update_thread.is_alive():
            resume_pause(pause_dir, "start_and_verify:started")
            update_thread.join(15.0)
        if push_thread is not None and push_thread.is_alive():
            push_thread.join(180.0)
        env.pop("SW_TEST_UPDATE_PAUSE_AFTER", None)
        env.pop("SW_TEST_UPDATE_PAUSE_DIR", None)
        env.pop("SW_TEST_UPDATE_FORCE_VERIFY_FAIL", None)
        _stop_rig(bridge, daemon, old_cli, env)


@pytest.mark.rust_only
@pytest.mark.posix_pty
@pytest.mark.pidns_rig
def test_update_push_after_freeze_zero_tx_l15(tmp_path: Path, env: dict[str, str]) -> None:
    """handoff_stop 回 ok 後 file.push 回 FLUSHED_BY_SHUTDOWN；凍結期間 DUT TX 為零且無部分檔案。"""
    old, new = update_bundles()
    old_cli, _root = _install_old(tmp_path, env, old)
    bridge, daemon = _start_rig(tmp_path, env)
    new_cli = select_bundle(env, new)
    source = tmp_path / "frozen-push.bin"
    make_push_file(source)
    pause_dir = tmp_path / "pause-handoff"
    env.update({"SW_TEST_UPDATE_PAUSE_AFTER": "handoff_stop:replied", "SW_TEST_UPDATE_PAUSE_DIR": str(pause_dir)})
    update_rows = []
    update_thread = RaisingThread(
        lambda: update_rows.append(run_cli(new_cli, ["setup", "--on-demand"], env, timeout_s=240.0)),
    )
    try:
        update_thread.start()
        wait_pause(pause_dir, "handoff_stop:replied")
        bridge.mark("handoff-frozen", os.getpid())
        tx_at_freeze = tx_bytes(bridge.evidence_dir)
        push = run_cli(new_cli, ["file", "push", "--selector", "COM0", "--local", str(source), "--remote", "/tmp/frozen-push.bin", "--ack-mode", "echo"], env, timeout_s=30.0)
        data = json_stdout(push)
        assert push.returncode == 2, push.stdout + push.stderr
        assert data.get("error_code") == "FLUSHED_BY_SHUTDOWN", data
        assert data.get("reason") == "handoff_frozen", data
        assert tx_bytes(bridge.evidence_dir) == tx_at_freeze
        assert not list(bridge.remote_root.glob("*"))
        resume_pause(pause_dir, "handoff_stop:replied")
        update_thread.join(120.0)
        assert not update_thread.is_alive(), "setup update 未在 120 秒內結束"
        update = update_rows[0]
        assert update.returncode == 0, update.stdout + update.stderr
        assert installed_version(env) == NEW_BUNDLE_VERSION
        assert wait_session(env)["state"] == "READY"
    finally:
        if update_thread.is_alive():
            resume_pause(pause_dir, "handoff_stop:replied")
            update_thread.join(15.0)
        env.pop("SW_TEST_UPDATE_PAUSE_AFTER", None)
        env.pop("SW_TEST_UPDATE_PAUSE_DIR", None)
        _stop_rig(bridge, daemon, new_cli, env)


@pytest.mark.rust_only
@pytest.mark.posix_pty
@pytest.mark.process_rpc
@pytest.mark.pidns_rig
def test_update_background_triggers_zero_tx_in_drain_window_l15(tmp_path: Path, env: dict[str, str]) -> None:
    """handoff_stop 回 ok 後的排空窗口內，背景來源不得產生 DUT TX（OD-16 (3) 所需之 L1.5 證據）。

    與 `test_update_push_after_freeze_zero_tx_l15`（只驗 file.push 路徑）不同：本案例窗口內不送任何 RPC，
    觸發全部來自背景引擎，依序為既有 console 輸入一行、DeviceWatcher 重探（by-id 連結移除後等待一次重探、
    復原後再等待一次重探）。

    時序與窗口邊界：窗口自 daemon 寫出 `handoff_stop` 回覆起算，長度為 HANDOFF_DRAIN_GRACE_S；CLI 於收到回覆後
    才寫出暫停點，故暫停點觀察到的時刻不早於窗口起點。斷言分兩段：
    1) 窗口仍開啟的證明：觸發後舊 daemon 尚未停止、`health.ping` 成功，且此時 TX 仍與凍結時一致；
    2) 整段零 TX：舊 daemon 停止（即窗口結束）後，以 bridge mark 作為擷取排空的屏障，TX 須與凍結時一致，
       且 console marker 不得出現於 TX（`assert_no_tx_after`）。

    console 前提：update 的 `update_safety_check` 階段會拒絕持有 interactive lease 的 console（`SESSION_BUSY`）；
    daemon 的 lease 自癒則會在外部程序持有 vtty 時授予 human lease（`_HUMAN_PEER_GRACE_S`）。因此本案例只讀取
    `primary["vtty"]` 路徑，於 `handoff_stop:replied` 暫停點之後才 `os.open`（凍結期間 lease 自癒 tick 停用），
    不得於 update 啟動前開啟。human console（`session.console_attach`）同樣會開啟 interactive lease，
    使 handoff 回 `SESSION_BUSY`，故不作為觸發來源。
    """
    old, new = update_bundles()
    old_cli, _root = _install_old(tmp_path, env, old)
    bridge, daemon = _start_rig(tmp_path, env)
    new_cli = select_bundle(env, new)
    pause_dir = tmp_path / "pause-drain-window"
    env.update({"SW_TEST_UPDATE_PAUSE_AFTER": "handoff_stop:replied", "SW_TEST_UPDATE_PAUSE_DIR": str(pause_dir)})
    update_rows = []
    update_thread = RaisingThread(
        lambda: update_rows.append(run_cli(new_cli, ["setup", "--on-demand"], env, timeout_s=240.0)),
    )
    console_fd: int | None = None
    try:
        consoles = rpc(env, "session.console_list", {"selector": "COM0"}).get("consoles") or []
        primary = next((row for row in consoles if row.get("label") == "primary"), None)
        assert primary is not None and primary.get("vtty"), consoles
        vtty = primary["vtty"]
        update_thread.start()
        wait_pause(pause_dir, "handoff_stop:replied")
        bridge.mark("handoff-frozen", os.getpid())
        tx_at_freeze = tx_bytes(bridge.evidence_dir)
        frozen_pid = daemon.proc.pid
        console_fd = os.open(vtty, os.O_RDWR | os.O_NOCTTY | os.O_NONBLOCK)
        # 1) 既有 console 輸入一行（不經 RPC）。
        marker = f"DRAIN_WINDOW_{time.time_ns()}"
        os.write(console_fd, f"echo {marker}\n".encode())
        # 2) by-id 連結移除後等待一次重探，復原後再等待一次重探。
        bridge.control.call("by_id_link_remove", {})
        time.sleep(DEVICE_RESCAN_WAIT_S)
        bridge.control.call("by_id_link_add", {})
        time.sleep(DEVICE_RESCAN_WAIT_S)
        # 3) 窗口仍開啟的證明：舊 daemon 尚未停止且仍回應 health.ping（不經 service lock）。
        assert daemon.proc.pid == frozen_pid and daemon.proc.poll() is None, (
            f"{HANDOFF_DRAIN_GRACE_S:g} s 排空窗口已結束，背景觸發未位於窗口內，須調整時序"
        )
        ping = rpc(env, "health.ping")
        assert ping.get("ok") is True and ping.get("pong") is True, ping
        assert tx_bytes(bridge.evidence_dir) == tx_at_freeze, "排空窗口內背景觸發產生 DUT TX"
        # 4) 整段窗口：舊 daemon 停止即窗口結束；以 bridge mark 作為擷取排空屏障後，全段 TX 須零增量。
        deadline = time.monotonic() + HANDOFF_DRAIN_GRACE_S + 10.0
        while daemon.proc.poll() is None and time.monotonic() < deadline:
            time.sleep(0.05)
        assert daemon.proc.poll() is not None, "舊 daemon 未於排空窗口結束後停止"
        bridge.mark("handoff-window-end", os.getpid())
        assert_no_tx_after(bridge.evidence_dir, tx_at_freeze, marker.encode())
        resume_pause(pause_dir, "handoff_stop:replied")
        update_thread.join(120.0)
        assert not update_thread.is_alive(), "setup update 未在 120 秒內結束"
        update = update_rows[0]
        assert update.returncode == 0, update.stdout + update.stderr
        assert installed_version(env) == NEW_BUNDLE_VERSION
        assert wait_session(env)["state"] == "READY"
    finally:
        if console_fd is not None:
            os.close(console_fd)
        if update_thread.is_alive():
            resume_pause(pause_dir, "handoff_stop:replied")
            update_thread.join(15.0)
        env.pop("SW_TEST_UPDATE_PAUSE_AFTER", None)
        env.pop("SW_TEST_UPDATE_PAUSE_DIR", None)
        _stop_rig(bridge, daemon, new_cli, env)


@pytest.mark.rust_only
@pytest.mark.posix_pty
@pytest.mark.supervisor_runtime
def test_update_systemd_exit1_not_relaunched_l15(tmp_path: Path, env: dict[str, str]) -> None:
    """經 run-systemd.sh 實跑兩版 bundle：舊 daemon exit 1 時 NRestarts 為零、holder 不重疊且新版本就緒。"""
    old, new = update_bundles()
    # 比照 release／run-upgrade：容器只有系統 Python，不能使用綁定 hosted toolcache 的 venv。
    for bundle, version in ((old, OLD_BUNDLE_VERSION), (new, NEW_BUNDLE_VERSION)):
        cfg = bundle / "versions" / version / "py" / "pyvenv.cfg"
        assert cfg.is_file(), f"Docker bundle 缺少 runtime 設定：{cfg}"
        runtime: dict[str, str] = {}
        for line in cfg.read_text(encoding="utf-8").splitlines():
            key, separator, value = line.partition("=")
            if separator:
                runtime[key.strip()] = value.strip()
        assert runtime.get("home") == "/usr/bin", f"Docker bundle 必須 home = /usr/bin：{cfg}\n{runtime}"
        assert runtime.get("include-system-site-packages") == "false", (
            f"Docker bundle 必須 include-system-site-packages = false：{cfg}\n{runtime}"
        )
    run_id = f"g5-rust-refactor-{os.getpid()}-{time.time_ns()}"
    out = repo_root() / "target" / "g5-tmp" / f"systemd-evidence-{run_id}"
    script = repo_root() / "scripts" / "docker" / "run-systemd.sh"
    run_env = dict(os.environ)
    run_env["SW_DOCKER_RUN_ID"] = run_id
    try:
        result = subprocess.run(
            ["bash", str(script), "--mode", "systemd-user", "--scenario", "update-exit1",
             "--bundle-old", str(old), "--bundle-new", str(new), "--out", str(out)],
            cwd=repo_root(), env=run_env, capture_output=True, text=True, timeout=2400, check=False,
        )
        report_path = out / "l15-docker-report.json"
        assert report_path.is_file(), result.stdout + result.stderr
        report = json.loads(report_path.read_text(encoding="utf-8"))
        # 字典的 pytest repr 會省略 runner_error／reason；保留完整 JSON 與 runner 輸出以追查 CI 環境差異。
        diagnostic = (
            json.dumps(report, ensure_ascii=False, indent=2, sort_keys=True)
            + f"\nrunner rc={result.returncode}\nstdout:\n{result.stdout}\nstderr:\n{result.stderr}"
        )
        assert report.get("evidence_layer") == "L1.5-docker", diagnostic
        assert report.get("producer") == "run-systemd.sh", diagnostic
        assert report.get("results", [{}])[0].get("case_id") == "update-exit1", diagnostic
        assert report.get("results", [{}])[0].get("verdict") == "PASS", diagnostic
        assert result.returncode == 0, diagnostic
    finally:
        # 報告與 journal 先複製到 worktree 的穩定位置再刪暫存目錄；刪除失敗直接拋出，不靜默吞錯。
        if out.is_dir():
            keep = repo_root() / "target" / "systemd-evidence-kept"
            keep.mkdir(parents=True, exist_ok=True)
            for src in out.iterdir():
                if src.is_file():
                    shutil.copy2(src, keep / f"{out.name}-{src.name}")
            shutil.rmtree(out)
