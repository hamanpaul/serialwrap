---
type: change
scope: tests
---

0.5.3 覆蓋率補測（sw-cli 一與二）：補齊 `setup` 更新／回滾、journal 復原、安裝版面、graceful stop、舊 daemon 交接、profile 遷移，以及其餘命令（`setup_cmd`、`wslconf`、`user_path`、`pairing`、`daemon_cmd`、`service_cmd`、`supervision_cmd`、`supervisor_defs`、`remote_tunnel`、`benches_cmd`、`connect_cmd`、`bench_state`、`doctor_cmd`、`endpoint_resolve`、`delegate`、`event_cmd`、`profile_cmd`、`rpc_cmds`、`skill_cmd`、`argparse`、`lib`、`cli_trace`、`client`、`tree_digest`、`state_migrate`、`argv`、`ctx`）各失敗與邊界路徑的測試，逐案斷言結果碼、回報內容與磁碟／替身狀態；不改產品碼行為。

- 新增 `crates/sw-cli/tests/cov_*.rs`：Part 1 涵蓋更新流程、journal 損壞與復原、`rollback` 公開函式、安裝版面、profile 遷移、graceful stop、舊 daemon 交接、systemd-system 安裝、supervision switch；Part 2 新增 `cov_setup_misc.rs`、`cov_setup_cmd.rs`、`cov_service_supervision.rs`、`cov_daemon_cmd.rs`、`cov_remote_benches.rs`、`cov_delegate_endpoint.rs`、`cov_doctor_cmd.rs`、`cov_event_profile_rpc.rs`、`cov_argparse_misc.rs`、`cov_gap_closure.rs`。
- 測試替身：`FakeServiceCtl` 新增 `fail_records`（`install`／`uninstall`／`set_enabled` 回傳失敗的命令紀錄）；`FaultFs` 統一路徑分隔符比對，新增 `fail_mkdirs_when_path_ends_with`、`fail_lock_with`、`fail_writes_to_suffix_after`、`write_fault_hits`、`fail_remove_when_path_ends_with`、`on_after_read_suffix`、`override_read`，並新增平台中立的 `VirtualSymlinkFs`（僅 `test-fakes`）；測試支援新增對應的 `with_fs_*`、`with_fs_wrapper`、`with_cli_ctx_io`、`with_instance_lock`、`with_virtual_symlinks`、`with_current_exe_path`、`with_hook_at`。
- 累計登記 32 行 K3 `unreachable_defensive` 豁免（Part 1 21 行＋Part 2 11 行，`scripts/rust/coverage_v053/data/exemptions.json`），每行附具體不可達理由。
