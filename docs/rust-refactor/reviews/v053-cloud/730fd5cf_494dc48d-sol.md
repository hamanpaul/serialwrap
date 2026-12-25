> 審查者：gpt-6.2-astra（pi API，擁有者 2026-12-25 指定）

## A 前輪 finding 核對

無

## B 新發現

依序核對 `730fd5cf..494dc48d` 的兩個提交：`669ef253`（實作與測試）、`494dc48d`（文件）。本段沒有 merge commit，也沒有新增或修改 Python 測試檔。

| 審查點 | 結果 |
|---|---|
| **1. W3：收緊失敗是否仍持續記錄** | **部分通過。** POSIX 注入收緊失敗後，同一個 fd 仍可追加；writer 的 WAL 與 mirror 共用一次性告警。Windows 的備援開檔卻比舊版多要求一項權限，原本可追加的 mirror 仍可能漏記。另有檔案系統回報 `chmod` 成功、實際權限未改，卻不告警的情況。 |
| **2. W1、W4：建檔空窗與非一般檔案** | **正常支援權限的平台，寫入建檔路徑未見先寬後緊的空窗。** POSIX 建檔時即傳入 `0600`；Windows 在 `CreateFileW` 即傳入受保護 DACL，後者為靜態核對。W4 未完整接到讀取路徑：啟動掃描與 `wal export` 仍跟隨檔案本身的符號連結；目錄錯誤也未包含路徑。 |
| **3. W5：輪替與外部刪檔重建** | **新檔寫入入口通過。** 正常輪替與外部刪檔後的重開都走 `open_handle_locked`。POSIX 原生 writer 測試確認新檔為 `0600`；常駐 handle 的正常寫入沒有新增權限查詢。另有升級後先 `wal reset`、舊現行檔未被收緊就歸檔的缺口。 |

**實跑紀錄。** 下列 `$L` 為 `~/b-log/rust-refactor/exec/v053/bin/light-slot`；依序執行，`CARGO_TARGET_DIR` 為指定的 `solrev-v053-v053-fr-io-target`。沒有執行完整 pytest、bundle 或 Windows 程式。

| 命令 | 最後一行／結果 |
|---|---|
| `$L cargo test --locked -p sw-pal --test wal_fs_private -- --nocapture` | `test result: ok. 11 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.00s`；本次未出現 ACL 略過訊息。 |
| `$L cargo test --locked -p sw-core --features test-fakes --test wal_private --test wal_writer` | `wal_private`：`test result: ok. 7 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.01s`；`wal_writer`：`test result: ok. 61 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.03s` |
| `$L cargo test --locked -p sw-pal --lib w3_tighten_failure_keeps_handle_writable_for_wal` | `test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 65 filtered out; finished in 0.00s` |
| `$L cargo check --locked -p sw-pal --tests --target x86_64-pc-windows-gnu` | `Command exited with code 101`。未啟用 `test-fakes`，既有 `tests/sysenv.rs` 無法匯入 `sw_pal::fakes`。 |
| `$L cargo check --locked -p sw-pal --features test-fakes --tests --target x86_64-pc-windows-gnu` | `Finished `dev` profile [unoptimized + debuginfo] target(s) in 2.45s`。**僅為交叉編譯通過，不是 Windows 原生測試通過。** |

**V053-494dc48-1 [High] `crates/sw-pal/src/fs_ops/windows.rs:628` — 備援開檔會拒絕舊版可追加的檔案。**  
具體情境：既有 `raw.mirror.log` 的有效權限允許 daemon `FILE_APPEND_DATA | SYNCHRONIZE`，但不允許 `WRITE_DAC` 與 `FILE_READ_ATTRIBUTES`。`730fd5cf` 用前兩項就能追加；本版第一次開檔遭拒後，第二次仍要求 `FILE_READ_ATTRIBUTES`，結果是開檔失敗、該筆 mirror 遺失，而不是 W3 的「照寫並告警一次」。`windows.rs:1305` 的測試是在**已取得 handle 之後**才注入失敗，沒有走到此分支。**修法：**既有檔的備援路徑恢復原最低追加權限，保留不跟隨 reparse point 及對同一物件的型別驗證；用上述有效權限讓第一次 `CreateFileW` 真正失敗，驗證第二次能追加、內容不缺且只告警一次。

**V053-494dc48-2 [High] `crates/sw-pal/src/wal_fs/posix.rs:211`、`crates/sw-pal/src/wal_fs/windows.rs:264` — W4 只擋住追加，沒有擋住啟動掃描與匯出。**  
若 `raw.wal.ndjson` 是指向另一份有效 WAL 的符號連結，POSIX `open_read` 只有 `O_NONBLOCK`、沒有 `O_NOFOLLOW`，開檔後的 `metadata.is_file()` 檢查的是**目標**；Windows 則用一般 `File::open`。結果是 daemon 可採用另一份 WAL 的 `seq`，`wal export` 也可回傳其中的列，即使寫入端會拒絕同一路徑。新增測試以 `keep` 當目標並確認未被寫入，無法區分「完全拒絕」和「讀過但沒寫」。**修法：**兩平台的 WAL 讀取入口都對最後一個路徑元件採不跟隨開檔並驗證 handle；保留父目錄可為符號連結。以含已知 `seq` 的有效 WAL 驗證啟動不採用其序號、匯出不回其資料。

**V053-494dc48-3 [High] `crates/sw-pal/src/wal_fs/posix.rs:157`、`crates/sw-pal/src/fs_ops/posix.rs:415–431` — 檔案系統忽略 `chmod` 時，可能留著可供其他帳號讀取的 WAL，且完全沒有告警。**  
例如不使用 Unix extensions、以固定 `file_mode=0644` 呈現檔案的 CIFS 掛載，`chmod` 可成功返回而不改變模式。現行程式只看 `set_permissions` 的返回值，移除 POSIX ACL 得到 `EOPNOTSUPP` 也視為成功；最後 `tighten_error=None`，實際模式仍是 `0644`。W3 允許這時繼續寫，**沒有**允許靜默宣告已收緊。**修法：**在開檔收緊結束時，用同一 fd 核對實際模式；不符即透過既有 `tighten_error` 回報，保留可寫 handle。這項驗證不必放進每筆寫入的熱路徑。

**V053-494dc48-4 [High] `crates/sw-core/src/wal.rs:406、810、1558` — 升級後先 `wal reset`，會產生仍可公開讀取的新歸檔。**  
前置為舊版留下非空 `0644` 的 WAL／mirror，升級後尚未追加就執行 `wal reset`。啟動只讀掃描，兩個寫入 handle 都還沒開；`reset` 直接 `rename_noreplace_or_suffix`，完全不經本次新增的收緊入口。結果是**本版剛歸檔**的檔案仍為 `0644`，之後也不會再收緊。這不是文件排除的「升級前已輪替出去的歸檔」。**修法：**對 reset 即將歸檔、但尚未開過寫入 handle 的非空現行檔，走「只開既有檔」的同一套私有化與型別檢查，再關閉並改名；不建立缺席檔，不改 reset 的內容與命名，收緊失敗依 W3 處理。

**V053-494dc48-5 [Medium] `crates/sw-pal/src/wal_fs/posix.rs:223`、`crates/sw-core/tests/wal_private.rs:196` — 目錄情境的測試明確放過 W4 要求的路徑。**  
把 `raw.wal.ndjson` 建成目錄，啟動掃描及下一次 append 都先得到 `[Errno 21] Is a directory`，到不了含完整路徑的寫入端診斷。原生測試之所以通過，是此列明確傳 `path_in_message=false`；另查 `health.wal_path` 不等於錯誤已寫明路徑。實作者已回報 SPEC-GAP，但沒有裁決豁免。**修法：**保留底層 errno 與既有錯誤對映，在 WAL 層針對非一般檔案補上帶路徑的診斷；移除該列的斷言例外。Windows 啟動讀取遇目錄也應驗同一對外要求。

**V053-494dc48-6 [Medium] `crates/sw-pal/tests/wal_fs_private.rs:34–42`、`crates/sw-pal/src/fs_ops/windows.rs:1266–1273` — W1 測試只量到收緊後，不能證明建檔當下沒有空窗。**  
若 POSIX 建檔模式退回 `0666`、保留隨後的 `fchmod(0600)`，umask 000 案仍綠；Windows 若移除建檔用的私有安全描述元、保留後續成功的 `SetSecurityInfo`，最終 DACL 斷言也仍綠。這是測試缺口，不是宣稱目前一般檔案系統的建檔實作有空窗。**修法：**利用現有可注入的 `tighten` 回呼，在執行收緊前檢查剛建立的 fd／handle；保留現有的最終狀態斷言。兩種「先寬後緊」的變更都應使測試轉紅。

**V053-494dc48-7 [High] `crates/sw-pal/tests/wal_fs_private.rs:82–85`、`crates/sw-pal/src/fs_ops/windows.rs:1341–1344` — 必要測試情境未執行，測試程序卻回 PASS。**  
Linux 設定預設 ACL 只要 `setxattr` 出錯就直接 `return`，連非「不支援」的錯誤也算通過；Windows 無法建立符號連結時同樣直接返回，整支「目錄與符號連結皆拒絕」仍顯示 `ok`。stderr 的「證據不足」不會改變 CI 結果。**修法：**把不同能力拆成獨立案例；正式驗收環境缺必要能力時，讓 gate 回報非成功或機器可辨的證據不足，其他 setup 錯誤直接失敗。不能用目錄案例的成功替代符號連結案例。

**V053-494dc48-8 [Medium] `crates/sw-core/tests/wal_writer.rs:2860–2862` — W3 的「記錄一筆不少」斷言只確認現行檔含有 `seq`。**  
具體反例：重建 META 正常寫入，但 `y` 那筆 RX 被略過且寫入端誤回成功；健康狀態、告警次數與 `current.contains("\"seq\":")` 都可照樣通過。**修法：**用可區分的 payload，逐筆核對歸檔與現行檔的 `(seq, dir, payload)`；刻意 unlink 的那份在刪除前核對。重建後須分別看見 META 與 `y`，不能以任一筆含 `seq` 的列代替。

## 既有碼待辦（不計入結論）

無。

## 對裁決的異議（不計入結論）

無。

結論：需修正