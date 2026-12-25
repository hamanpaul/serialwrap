> 審查者：gpt-6.2-astra（pi API，擁有者 2026-12-25 指定）

## A 前輪 finding 核對

| 編號 | 原嚴重度 | 狀態 | 累計未修輪數 | 說明 |
|---|---|---|---:|---|
| V053-494dc48-1 | High | 未修 | 1 | `12756dcd` 恢復了 Windows 最低追加權限，但最後一階改查**路徑**，不是驗證已開啟的 handle。名稱改變時，仍可能拒絕原本可寫的一般檔，或放過未驗明的物件。見 B-1。 |
| V053-494dc48-2 | High | 已修 `12756dcd` | 0 | POSIX `open_read` 使用 `O_NOFOLLOW`；Windows 以 `FILE_FLAG_OPEN_REPARSE_POINT` 開檔後檢查屬性。已追到正式路徑：啟動掃描與 `wal export → wal.range → tail_range_report` 都使用 `open_read`。POSIX 已實跑，Windows 僅交叉編譯。新增測試對 export 的涵蓋另見 B-5。 |
| V053-494dc48-3 | High | 已修 `12756dcd` | 0 | POSIX 收緊後在同一 fd 讀回模式。注入「`chmod` 回成功、實際仍是 `0644`」時，測試確認 `tighten_error` 包含實際與預期模式，原 handle 仍可追加，內容不缺。 |
| V053-494dc48-4 | High | 未修 | 1 | 一般 `0644` 升級案例已通過；但 `crates/sw-core/src/wal.rs:794` 丟棄開檔錯誤。例如非 root daemon 擁有非空 `0444` 舊檔、且可寫父目錄：不能以追加模式開檔，卻有權收緊及改名。現行程式不收緊、不告警，仍成功產生 `0444` 歸檔。應以只開既有檔、不要求追加權的方式收緊；真正無法收緊時走 W3 告警。 |
| V053-494dc48-5 | Medium | 已修 `12756dcd` | 0 | 目錄錯誤已帶完整路徑，POSIX 測試也不再豁免路徑斷言。Windows 為補診斷而另改 errno，是本輪引入的相容性問題，見 B-4。 |
| V053-494dc48-6 | Medium | 未修 | 1 | 兩平台都加了收緊前觀察；但 POSIX 的 `crates/sw-pal/src/wal_fs/posix.rs:665–677` 沿用呼叫者的 umask。若 CI 的 umask 是 `077`，建檔退回 `0666` 的突變仍會被遮成 `0600`；另一支明設 umask `000` 的測試只查收緊後。應在隔離子行程以 `000` 執行收緊前斷言。 |
| V053-494dc48-7 | High | 未修 | 1 | 預設已改為失敗，Windows 案例也已拆開。但設 `SW_TEST_ALLOW_MISSING_CAPS=1` 後，Linux 的任何 `setxattr` 錯誤、Windows 的任何建連結錯誤都會讓測試正常返回。例如 ACL fixture 出錯回 `EINVAL` 也會顯示 `ok`；沒有 gate 消費該 stderr 標記，普通 `cargo test` 還會擷取成功案例的輸出。應區分缺能力與 setup 錯誤，且不得把未執行案例計為通過。 |
| V053-494dc48-8 | Medium | 未修 | 1 | 新測試能抓到原報告所舉的「只有 META、完全沒寫 `y`」，但重建後仍只在全部歸檔與現行檔的聯集查 `contains`，沒核對重建檔本身；而原有的現行檔斷言已刪除。見 B-6。 |

## B 新發現

審查者：`gpt-6.2-astra`（pi API）。已逐一核對 `494dc48d..cde6cdd6` 的 `12756dcd`（實作與測試）及 `cde6cdd6`（文件）；無 merge commit，無新增或修改 Python 測試檔。

| 指定審查點 | 結果 |
|---|---|
| **1. W3：收緊失敗時是否持續記錄** | POSIX 注入收緊失敗及 `chmod` 無效的路徑通過，writer 的一次性告警也通過。Windows 最低權限退階仍可能因檢查到另一個物件而漏記 mirror，不能判定 W3 全過。 |
| **2. W1、W4：建檔空窗與型別拒絕** | 未見新檔先寬後緊的產品路徑：POSIX 在建檔時指定 `0600`，Windows 在 `CreateFileW` 傳入受保護 DACL。POSIX 的符號連結、FIFO、目錄及父目錄連結案例通過。Windows 最低權限寫入路徑的型別驗證仍不可靠；Windows 結果不是原生實跑證據。 |
| **3. W5：輪替與外部刪檔重建** | POSIX 原生 writer 測試確認輪替及刪檔重建的新檔為 `0600`；本輪沒有在正常常駐 handle 的逐筆寫入路徑增加權限查詢。缺口在 `reset`：它可能重建已刪的空檔，或因一個原本不需要同步的 handle 而失敗。 |

**實跑紀錄。** `$L` 為 `~/b-log/rust-refactor/exec/v053/bin/light-slot`；`CARGO_TARGET_DIR` 為指定的 `~/.cache/serialwrap-cargo/solrev-v053-v053-fr-io-target`。以下依序執行：

| 命令 | 最後一行結果 |
|---|---|
| `$L cargo test --locked -p sw-pal --test wal_fs_private -- --nocapture` | `test result: ok. 13 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.00s`；ACL 案例未輸出略過標記。 |
| `$L cargo test --locked -p sw-core --features test-fakes --test wal_private --test wal_writer` | `wal_private`：`test result: ok. 9 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.06s`；`wal_writer`：`test result: ok. 61 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.03s` |
| `$L cargo test --locked -p sw-pal --lib wal_fs::posix::tests` | `test result: ok. 8 passed; 0 failed; 0 ignored; 0 measured; 60 filtered out; finished in 0.01s` |
| `$L cargo check --locked -p sw-pal --features test-fakes --tests --target x86_64-pc-windows-gnu` | ``Finished `dev` profile [unoptimized + debuginfo] target(s) in 1.22s``；僅交叉編譯，Windows 原生 DACL、最低追加權限與 reparse point 行為仍待 PR CI。 |

**V053-cde6cdd-1 [High] `crates/sw-pal/src/fs_ops/windows.rs:654–662` — 最低權限退階用路徑屬性判定另一個 handle 是否安全。**  
第三次開檔允許 `FILE_SHARE_DELETE`。若它已取得可追加的一般 mirror handle，但查屬性前該名稱換成 reparse point，程式會拒絕原本可寫的 handle；反過來，屬性查詢失敗又會被改成 `0`，當作已排除 reparse point。`GetFileType == FILE_TYPE_DISK` 不足以作此區分。**修法：**在同一 handle 上做最低權限可用的 reparse 檢查，區分「確認不是」與「查詢失敗」，不以重新解析路徑代替；用 Windows 原生測試分別驗證普通 append-only 檔可寫、名稱變動不改變判定。

**V053-cde6cdd-2 [High] `crates/sw-core/src/wal.rs:785–795` — `reset` 的「只處理既有檔」不是原子操作。**  
若第一次 `size()` 看見非空 WAL，外部隨即刪檔，`open_handle_locked` 會以 POSIX `O_CREAT`／Windows `OPEN_ALWAYS` 重建空檔。後面的 `size == 0` 跳過歸檔，`reset` 回成功，磁碟卻多了空的 `raw.wal.ndjson`。Python 基線不會為 reset 建立現行檔。**修法：**用不帶 `O_CREAT`／採 `OPEN_EXISTING` 的專用開檔操作，在已開啟物件上檢查型別與長度；物件已消失時不重建。用有交握的刪檔案例驗證 reset 後名稱仍不存在。

**V053-cde6cdd-3 [High] `crates/sw-core/src/wal.rs:794–804` — 為收緊而開的暫時 handle 被當成有待同步資料的 writer handle。**  
輸入為「啟動時有非空舊 WAL、尚未 append、改名與目錄同步均可成功」。若檔案 handle 的 `sync` 回錯，本版會在改名前回 `Err`，錯誤復原迴圈還會嘗試開啟原本不存在的 mirror。`494dc48d` 與 `sw_core/wal.py:reset` 在此情境沒有待關閉的寫入 handle，不會發起這次檔案同步。**修法：**權限整理使用局部 handle，不登記進 `inner.file`；原本已開的 writer handle 才沿用既有同步與復原流程。可用現有 `fail_next_handle_syncs` 驗證兩種情況。

**V053-cde6cdd-4 [High] `crates/sw-pal/src/wal_fs/windows.rs:389–401` — 補目錄名稱時改寫了對外錯誤類別。**  
Windows 讀取位置是目錄時，原本的 `ERROR_ACCESS_DENIED` 映射為 errno 13／`PermissionError`；新程式只要路徑屬性是目錄就硬改為 errno 21，經 `py_exc_name()` 成為 `OSError`。因此不只是多印路徑，連 `last_write_error` 的類別與錯誤碼都變了。**修法：**保留 `file_error(error)` 的 kind 與 errno，只補路徑及「是目錄」的原因；Windows 測試應同時釘住原錯誤碼與新診斷，不應要求 POSIX 的 `EISDIR`。

**V053-cde6cdd-5 [Medium] `crates/sw-core/tests/wal_private.rs:234` — 標為 `wal export` 的斷言沒有走 export 的範圍查詢。**  
`tail_raw_with_meta(None, …)` 走 latest 分支；正式 CLI 在 `crates/sw-cli/src/commands/rpc_cmds.rs:217` 發出 `wal.range`，daemon 在 `crates/sw-daemon/src/service.rs:1384` 呼叫 `tail_range_report`。目前兩者都使用安全的 `open_read`，但若只有 range 路徑回歸、重新跟隨連結，這支測試仍綠，export 卻可交出另一份 WAL 的 `seq=41`。**修法：**保留啟動序號斷言，另直接對 `tail_range_report` 或 `wal.range` 驗證拒絕該連結。

**V053-cde6cdd-6 [High] `crates/sw-core/tests/wal_writer.rs:2892–2902` — 新斷言不再要求重建記錄位於現行檔。**  
若重建後的 META 與 `y-after-recreate` 都誤寫進歸檔，現行 WAL 存在但為空，合併所有檔案後的兩個 `contains` 仍會通過；舊版對 `current.contains("\"seq\":")` 的斷言反而會紅。此時 `wal export` 只讀現行檔，兩列都不可見。**修法：**刪檔前保留跨歸檔的逐筆核對；重建後單獨解析 `p(WAL)`，依序精確比對重建 META 與後續 RX 的序號、方向及 payload，並驗證沒有重複。

## 既有碼待辦（不計入結論）

兩平台的 `WalFs::read_all` 仍直接使用 `fs::read`，會跟隨檔案本身的符號連結；POSIX 讀無寫端的 FIFO 也可能阻塞。這不是本輪引入，且本次追到的正式啟動掃描及 `wal export` 均走 `open_read`，不據此阻擋放行。

## 對裁決的異議（不計入結論）

無。

結論：需修正