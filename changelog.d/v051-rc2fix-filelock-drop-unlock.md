---
type: fix
scope: sw-pal
---
POSIX `FileLockGuard` 在 drop 時先明確 `flock(LOCK_UN)` 再關閉 fd，符合型別文件「drop 時明確解鎖，再關閉 handle」（與 `InstanceLockGuard::release` 一致）。

根因：flock 綁在「開啟檔案描述」而非單一 fd，原本 drop 只 close；同一行程在別的執行緒 fork 子行程時，子行程在 exec 前持有 fd 複本，鎖要到子行程 exec（close-on-exec 關閉複本）才放開，期間重取鎖回 `EWOULDBLOCK`。rc.2 Linux gate 探路中 `sw-pal` `fs_lock::file_lock_nonblocking_contention_wouldblock` 整支 binary 約 5.4% 因此偶發紅。rc.1 卡關點第 10 項（`sw-cli` `rollback_twice_rolls_forward` 安裝鎖逾時）走同一條鎖取得與釋放路徑（`install_layout::install_lock` → `FileLockGuard`），經讀碼確認機制相同；該測試端的 fork 已於 f36759e8 移除，本修正讓產品鎖本身不再受 fork 窗口影響。

新增單元測試 `fs_ops::lock_guard_tests::drop_unlocks_even_when_fd_duplicate_remains_open`：以 `try_clone` 複製鎖檔 fd 模擬 fork 窗口，drop guard 後新開檔必須能非阻塞取鎖（只 close 的實作必然失敗）。`crates/sw-pal/tests/fs_lock.rs` 的重取鎖斷言失敗時改印出 Err 內容，節點名稱不變。
