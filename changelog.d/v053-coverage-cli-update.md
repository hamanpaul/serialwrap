---
type: change
scope: tests
---

0.5.3 覆蓋率補測（sw-cli 一）：補 `setup` 更新／回滾、journal 復原、安裝版面、graceful stop、舊 daemon 交接與 profile 遷移各失敗路徑的測試，逐案斷言結果碼、回報內容與磁碟殘留；不改產品碼行為。

- 新增 `crates/sw-cli/tests/cov_*.rs`（更新流程、journal 損壞與復原、`rollback` 公開函式、安裝版面、profile 遷移、graceful stop、舊 daemon 交接、systemd-system 安裝、supervision switch）。
- 測試替身：`FakeServiceCtl` 新增 `fail_records`（`install`／`uninstall`／`set_enabled` 回傳失敗的命令紀錄）、`FaultFs` 新增 `fail_mkdirs_when_path_ends_with` 與 `fail_lock_with`（僅 `test-fakes`）；測試支援新增 `with_fs_fault_copy_tree`、`with_fs_fault_mkdirs_suffix`、`with_fs_fault_lock`、`with_current_exe_path`、`with_hook_at`。
- 登記 31 行 K3 `unreachable_defensive` 豁免（`scripts/rust/coverage_v053/data/exemptions.json`），每行附具體不可達的理由。
