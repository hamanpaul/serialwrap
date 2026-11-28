> 審查者：codex gpt-6.1-terra xhigh（擁有者 2026-11-23 指定）

## A 前輪 finding 核對

| 編號 | 原嚴重度 | 狀態 | 累計未修輪數 | 說明 |
|---|---|---|---:|---|
| V051-a03a0a2-1 | High | 未修 | 1 | 新增的 doctor 斷言使用手寫的絕對路徑與模擬 `health.status` 回應，沒有接到三個實際 daemon 重啟、config 編輯或不同工作目錄的情境。原本的 daemon→doctor 整合判準仍未恢復。應在允許依賴 CLI 的測試目標中，讓隔離 doctor 讀取實際 config、連到實際 daemon，並檢查三個情境的 `wal_dir.ok`。 |
| V051-a03a0a2-2 | High | 已修 `dc4ba690` | 0 | symlink 情境改用檔案系統標記作為獨立 oracle，已不再與 doctor 共用 `realpath` 計算預期值。複本分支的新問題見 B。 |

## B 新發現

**V051-dc4ba69-1 [Medium]** [mgmt_doctor.rs:782](crates/sw-cli/tests/mgmt_doctor.rs:782) — 新增的 `assert_ne!` 在合法的目錄複本 fallback 下必然失敗。例如 Windows 未取得建立 symlink 權限時，`linked-config` 是實體複本，`linked-config/../wal/wal-path-oracle` 與 daemon 的 `root/wal/wal-path-oracle` 指向同一個標記，兩者都是 `doctor-cwd`；測試因此在呼叫 doctor 前失敗，無法驗證原本要求的複本情境。**修法：**對兩個候選目錄的標記內容各自確認可區分，再以 `config_path_marker == daemon_path_marker` 作為預期結果；依 `link_kind` 保留 symlink 不一致、複本一致的判準，並以受控 fallback 測試複本路徑。

定向驗證：`cargo test -p sw-cli --features test-fakes --test mgmt_doctor wal_dir_` 在目前 Linux 環境為 **4 passed**；此結果未涵蓋 Windows 複本 fallback。未執行完整 pytest、Docker、bundle 或 Windows 原生測試；工作樹檢查為乾淨。

## 既有碼待辦（不計入結論）

無。

## 對裁決的異議（不計入結論）

無。

結論：需修正