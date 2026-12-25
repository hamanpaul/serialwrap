> 審查者：gpt-6.2-astra（pi API，擁有者 2026-12-25 指定）

## A 前輪 finding 核對

| 編號 | 原嚴重度 | 狀態 | 累計未修輪數 | 說明 |
|---|---|---|---:|---|
| V053-494dc48-1 | High | 依裁決不處理 | 0 | V4 指定 Windows 第二級使用 0.5.2 的開檔參數，不要求以最低追加權限驗證 reparse point。原本有競態的路徑屬性查詢已移除。 |
| V053-494dc48-2 | High | 依裁決不處理 | 0 | V5 指定啟動掃描及 export 的讀取行為不變，不再要求讀取端拒絕符號連結。 |
| V053-494dc48-3 | High | 依裁決不處理 | 0 | 收緊後再讀回模式的增補已撤銷；V2 仍要求實際收到收緊錯誤時繼續寫入並告警。 |
| V053-494dc48-4 | High | 依裁決不處理 | 0 | 尚未追加就 `reset` 時以原權限歸檔，是 V5 明定的限制；已記入 `changelog.d/444-wal-private.md`。 |
| V053-494dc48-5 | Medium | 依裁決不處理 | 0 | 不再要求錯誤訊息附完整路徑。這與保留原有 errno 是兩件事；後者見 B-1。 |
| V053-494dc48-6 | Medium | 已修 `bc7e0f5c` | 0 | POSIX 測試明設 umask `000` 並注入收緊失敗；建檔模式若退回 `0666`，不會再被呼叫者的 `077` 遮住。測試行程隔離另見 B-3。 |
| V053-494dc48-7 | High | 已修 `bc7e0f5c` | 0 | `SW_TEST_ALLOW_MISSING_CAPS` 已移除；Linux `setxattr` 只有裁決明許的 `EOPNOTSUPP` 可提早結束，`EINVAL` 等錯誤會使測試失敗。本機 ACL 案例實際執行，未走提早返回。 |
| V053-494dc48-8 | Medium | 已修 `bc7e0f5c` | 0 | 原反例「現行檔只有 META、沒有重建後的 `y`」現在會紅。修正位置斷言時另刪掉了刪檔前的資料核對，見 B-2。 |
| V053-cde6cdd-1 | High | 已修 `bc7e0f5c` | 0 | 已移除用另一個路徑查詢結果判定手上 handle 的程式；第二級不查路徑屬性。 |
| V053-cde6cdd-2 | High | 已修 `bc7e0f5c` | 0 | `reset` 不再先查大小再以可建檔模式開檔。原反例不會因這個步驟留下空 WAL。 |
| V053-cde6cdd-3 | High | 已修 `bc7e0f5c` | 0 | `reset` 不再為收緊而登記暫時 handle，因此不會對它多做一次同步，也不會由這次同步觸發錯誤復原。 |
| V053-cde6cdd-4 | High | 已修 `bc7e0f5c` | 0 | Windows 的 `open_read`／`read_all` 已回到 `file_error(error)`，不再將目錄的 `ERROR_ACCESS_DENIED` 改寫成 errno 21。 |
| V053-cde6cdd-5 | Medium | 依裁決不處理 | 0 | V5 撤銷「export 須拒絕 WAL 符號連結」的要求；不要求為已撤銷的行為新增 range 斷言。 |
| V053-cde6cdd-6 | High | 已修 `bc7e0f5c` | 0 | 重建後改讀 `p(WAL)`；若 META 與後續 RX 都誤入歸檔、現行檔為空，本測試會失敗。其餘被削弱的斷言見 B-2。 |

## B 新發現

| 指定審查點 | 結果 |
|---|---|
| 1. WAL 是否停止記錄或遺失資料 | **未發現本輪新增的產品漏寫路徑。** POSIX 收緊失敗後原 handle 仍可追加；writer 的一次性 WARNING 測試通過。但該測試已不能證明輪替前後每筆 RX 都有落盤，見 B-2。Windows 第二級的原生執行仍待 CI。 |
| 2. 新檔是否先寬後緊 | POSIX 正式開檔以 `0600` 建立；umask `000` 且收緊失敗的定向測試通過。Windows 第一級在 `CreateFileW` 傳入受保護的安全描述元，不依賴事後收緊。**第二級按 V4 保留 0.5.2 參數，不能據此宣稱所有競態下建立的新檔都具受保護 DACL**；此點不計為 finding。 |
| 3. V5 是否真的還原 | **未完全還原。** `git diff 730fd5cf HEAD -- crates/sw-core/src/wal.rs` 確認只剩私有開檔與一次性告警；`reset`、讀取端與已有 handle 的寫入熱路徑已還原。但 POSIX writer 對目錄的開檔錯誤仍遺失 errno 21，已用實際 `WalWriter` 驗出，見 B-1。 |

已逐一檢查 `bc7e0f5c`（產品、測試與 changelog）及 `2759c41d`（文件）；範圍內無 merge commit，**無新增或修改 Python 測試檔**。以下定向測試依序執行，`$L` 為指定的 `light-slot`，使用指定的 `CARGO_TARGET_DIR`；未跑完整 pytest、Docker 或 bundle。

| 實際命令 | 最後一行結果 |
|---|---|
| `$L cargo test --locked -p sw-pal --test wal_fs_private -- --nocapture` | `test result: ok. 10 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.00s` |
| `$L cargo test --locked -p sw-pal --lib wal_fs::posix::tests` | `test result: ok. 7 passed; 0 failed; 0 ignored; 0 measured; 60 filtered out; finished in 0.01s` |
| `$L cargo test --locked -p sw-core --features test-fakes --test wal_private --test wal_writer` | `wal_private`：`test result: ok. 8 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.02s`；`wal_writer`：`test result: ok. 61 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.03s` |
| `$L cargo check --locked -p sw-pal --features test-fakes --tests --target x86_64-pc-windows-gnu` | ``Finished `dev` profile [unoptimized + debuginfo] target(s) in 1.46s``；僅交叉編譯。 |
| `heavy-slot serialwrap-v053 nice -n 10 bash -c '… rustc … -o "$OUT/observe" - && "$OUT/observe"'`（從 stdin 編譯，連結本輪 `sw_core`、`sw_pal`，在空暫存目錄測 mirror 為目錄） | 結果列：`baseline_open_errno=Some(21) append.ok=false last_write_error=Some("OSError: 不是一般檔案")`；最後一行：`WAL append 寫入失敗（best-effort 略過）：不是一般檔案`。其中 `baseline_open_errno` 是同一路徑以基線等價旗標開檔的 OS 結果，並非另跑舊版 daemon。 |

**V053-2759c41-1 [High] `crates/sw-pal/src/fs_ops/posix.rs:345–349` — POSIX mirror 是目錄時，V5 要保留的 errno 21 被丟棄。**  
在新 WAL 目錄中預先建立名為 `raw.mirror.log` 的子目錄，再追加非空 RX。`730fd5cf` 的 WAL 開檔把 OS 錯誤交給 `posix_io_error`，保留 `[Errno 21] Is a directory`；本輪共用開檔函式卻先把 `EISDIR` 換成沒有 `os_code` 的 `InvalidInput`。實測 `health().last_write_error` 為 `OSError: 不是一般檔案`。目錄確實被拒絕，**錯在診斷不相容，不在 V3 的拒絕本身**。新增的 mirror 目錄測試只查「寫入失敗」，因此仍綠。  
**修法：**讓 WAL 呼叫端對 `EISDIR` 保留 `posix_io_error(e)`；不更動 log 檔自己的錯誤映射，也不用新增路徑查詢。PAL 測試釘住 `os_code == Some(21)`，writer 的 mirror 目錄案例釘住基線 `last_write_error`。不要只測啟動時 WAL 本身是目錄，那會先走讀取端。

**V053-2759c41-2 [High] `crates/sw-core/tests/wal_writer.rs:2840–2854` — 修正重建檔的位置斷言時，也刪除了已能抓到漏列的斷言。**  
輸入是 WAL 與 mirror 每次收緊都失敗，依序追加 `r1`、`r2`、`r3` 觸發輪替，再刪除現行檔並追加 `y-after-recreate`。若輪替漏了 `r2`、但 append 回 `ok`，`cde6cdd6` 會在刪檔前比對 `(seq, payload)` 時失敗；本輪只查三次 `ok`，該漏列不再使測試失敗。重建後雖已查對檔案，但兩個字串 `contains` 也不會抓到 RX 重複或序號錯誤。這是測試判準退化，**不是宣稱現行產品已漏寫 `r2`**。  
**修法：**刪檔前恢復逐筆比對三個預期 `(seq, RX, payload)`；刪檔後只解析現行 `p(WAL)`，精確比對依序一筆重建 META、一筆後續 RX，含序號與 payload，且沒有多列。兩個時間點分開驗，不會重新引入前輪的跨檔誤判。

**V053-2759c41-3 [Low] `crates/sw-pal/src/wal_fs/posix.rs:569–591` — 測試私有 mutex 沒有隔離行程全域的 umask。**  
在 `cargo test -p sw-pal --lib` 平行執行時，只有改 umask 的這支測試持鎖；若另一支測試恰在窗口內用預設模式建檔，它會採用 `000` 而非啟動測試時的 umask。這不推翻本次 `0600` 斷言，也不是 daemon 產品缺陷。  
**修法：**將改 umask 和注入失敗的斷言放到只執行該案例的子行程，父程序只核對子行程結果。

## 既有碼待辦（不計入結論）

無新增。讀取端對符號連結及 FIFO 的 0.5.2 行為屬 V5 明定範圍，不另立項。

## 對裁決的異議（不計入結論）

V1 的「新檔建立當下即有受保護 DACL」與 V4 的第二級有一個交界：若第一級因既有檔的 ACL 被拒，而該檔在第二級前被外部刪除，第二級的 `OPEN_ALWAYS` 加空安全描述元會**建立**檔案，而非開啟既有檔；新檔的 DACL 可繼承自父目錄。本輪遵守 V4，不要求改第二級，也不以此擋放行。建議將這個例外明列在 V1 的保證範圍，避免將第一級的測試證據套到第二級。

結論：需修正