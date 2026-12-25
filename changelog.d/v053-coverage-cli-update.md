---
type: change
scope: tests
---

0.5.3 覆蓋率補測（sw-cli 一）：補 `setup` 更新／回滾、journal 復原、安裝版面、graceful stop、legacy 交接與 profile 遷移各失敗路徑的測試，逐案斷言結果碼、回報內容與磁碟殘留；不改產品碼行為。

- 測試替身 `FakeServiceCtl` 新增 `fail_records`，可腳本化讓 `install`／`uninstall`／`set_enabled` 回傳失敗的命令紀錄（僅 `test-fakes`）；測試支援新增 `with_fs_fault_copy_tree`。
