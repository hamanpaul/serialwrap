> 審查者：gpt-6.2-astra（pi API，擁有者 2026-12-25 指定）

（pi API 額度用完，本次實際由 gpt-6.2-astra 執行）

## A 前輪 finding 核對

工作樹位於 detached HEAD `09ba99441`，審查區間有 6 筆 commit，沒有 merge commit。結束時工作樹乾淨。

**審查者限制：指定模型未簽核。** 我實際透過 pi API 呼叫 `gpt-6.2-astra` 與 `claude-fable-5-2`，兩者分別回覆 `no credits remaining` 與 `credit balance is too low`。以下是目前 Codex 在唯讀工作樹取得的程式證據、實跑結果與判定。

| 編號 | 原嚴重度 | 狀態 | 累計未修輪數 | 說明 |
|---|---|---|---:|---|
| V053-75d904b-1 | High | 已修 `78099c3be` | 1（已結清） | 本輪未改刪除來源前重新確認 RX 匯出檔的路徑。 |
| V053-75d904b-2 | Medium | 已修 `7d57584ef` | 0 | 匯出目的地與清理範圍的檢查保留。 |
| V053-1e4bead-1 | High | 已修 `6f8804a79` | 0 | 本輪未改下載檔名產生器或 Windows 打包程式。 |
| V053-1e4bead-2 | Medium | 已修 `bf9eedaab` | 0 | `9408aceb6` 抽出系統清單讀取函式後，仍先用自己的 PID 與建立時間校驗清單，再判斷目標 PID。本輪無 Windows 原生實跑。 |
| V053-1e4bead-3 | Low | 已修 `73da22894` | 0 | 本輪未改只比對檔名的匯入檢查。 |
| V053-1e4bead-4 | Low | 已修 `bf9eedaab` | 0 | 原修正仍在，本輪沒有撤回。 |
| V053-a862677-1 | Low | 已修 `f3247afbe` | 0 | 文件仍明載下載檔名取自 URL 最後一段。 |
| V053-d6f4bba-1 | Low | 已修 `692a95aaa` | 0 | 前輪的確切順序已結清。supervisor 核准 A 後，daemon 建立守衛時看到 B 或看不到 COM，會在底層開埠前拒絕。含開埠計數的端到端測試通過。 |
| V053-d6f4bba-2 | Low | 已修 `79e846312` | 0 | 文件已分列「兩塊板得到相同 PnP instance」及「換板前後都讀不到 USB 身分」。[docs/share-uart.md:437](docs/share-uart.md:437) |

## B 新發現

1. **占用者查詢。** 查詢行程有期限，逐筆查詢的執行緒有上限，無法確認行程結束後會停止啟動下一次查詢。Linux 的期限、停止與回收測試通過。仍有兩個可由正式路徑判定的缺陷：daemon 快速退出會漏報占用者，可查詢的其他帳戶行程會被具名。Windows A5 仍未驗。
2. **換板。** 已核准身分傳到 daemon 後，A → B、A → 缺席、同板正常啟動與重建的定向測試通過。仍有一段更早的既有空檔，位於使用者選取 COM 與第一次保存身分之間，詳見既有碼待辦。底層開埠進行中才換板時，既有保證是關閉 handle、撤銷分享。
3. **閘道錯誤碼。** 未發現新錯誤碼讓未授權者得知 daemon 狀態。一般請求先通過 peer 與撤權檢查才會查 daemon。代理實跑確認，合法受邀者在提交前的 READY 查詢失聯時收到 `SESSION_RECOVERING`，daemon 沒有收到 `command.submit`。未授權、撤銷與逾期的定向測試通過。[gateway.rs:379](crates/sw-share/src/gateway.rs:379)
4. **體積。** 依發布腳本分別建置兩支主程式，重新 `strip` 後，整個 issue 累計 **60,736 bytes**，低於 **61,440 bytes**，餘 **704 bytes**。候選值是本輪實測，`dc47fdc57` 基準值沿用前輪量測。同一條 Cargo 命令合建兩個 package 時，CLI 為 3,885,480 bytes；下表採發布腳本使用的分開建置方式。[mkbundle.sh:275](scripts/rust/mkbundle.sh:275) · [前輪基準](~/b-log/rust-refactor/exec/v053/chain-docs/s414-7/review-final.md:54)

| 執行檔 | `dc47fdc57` 基準 | `09ba99441` 實測 | issue 增量 | 單檔上限 |
|---|---:|---:|---:|---:|
| `serialwrap` | 3,547,624 | 3,562,272 | 14,648 | 3,610,910 |
| `serialwrapd` | 4,974,024 | 5,020,112 | 46,088 | 5,067,526 |

**實跑記錄。** 下列測試均經指定的 `light-slot` 依序執行。Cargo 使用指定的 `CARGO_TARGET_DIR`。兩支正式執行檔經 `heavy-slot serialwrap-v053 nice -n 10`，分別執行 `cargo build --locked --release -p sw-cli --bin serialwrap` 與 `cargo build --locked --release -p sw-daemon --bin serialwrapd`。

| 測試命令 | 最後結果 |
|---|---|
| `python3 -m pytest -p no:cacheprovider -q tests/test_share_gateway_contract.py tests/test_share_host_contract.py` | `11 passed in 0.69s` |
| `cargo test -p sw-pal --features test-fakes --test share_device` | `31 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 3.65s` |
| `cargo test -p sw-pal --lib --features test-fakes share_host::holders` | `7 passed; 0 failed; 0 ignored; 0 measured; 193 filtered out; finished in 0.60s` |
| `cargo test -p sw-share --features test-fakes --test host --test gateway --test client_bench` | `client_bench` 15 passed；`gateway` 23 passed；最後一組 `host` 為 `27 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.42s` |
| `cargo test -p sw-share --test host_process --features test-fakes holder` | `4 passed; 0 failed; 0 ignored; 0 measured; 24 filtered out; finished in 7.08s` |
| `cargo test -p sw-share --features test-fakes --test end_to_end` | 首次把 `TMPDIR` 設為 target 下的長路徑，出現「無法建立停止通道」，`0 passed; 11 failed`。只將測試暫存路徑改為 `/tmp` 後重跑，`11 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 14.11s`。建置產物仍在指定 target。 |

### V053-09ba994-1 [Medium] daemon 在兩次輪詢之間退出，會漏掉整次占用者查詢

**情境。** 沒有 USB 身分的 COM 已被占用。daemon 第一次開埠失敗，寫出占用通知，100 ms 後重試時因無法證明仍是同一裝置而撤銷。supervisor 的輪詢間隔是 200 ms。若下一次輪詢先看到 `Exited`，即使占用通知已經送達，`asked` 仍是 `None`。程式直接回傳結束原因，只有 `Up` 分支才會讀取 `child.busy()` 並啟動查詢。預期是先顯示可證明的名稱與 PID，或在查不到時顯示未知，再回報分享結束；實際上連查詢都沒啟動。這是靜態控制流反例。既有綠測試把退出排在第 1 秒，已讓 supervisor 先啟動查詢。[supervisor.rs:283](crates/sw-share/src/host/supervisor.rs:283) · [share_device.rs:148](crates/sw-pal/src/share_device.rs:148) · [host.rs:614](crates/sw-share/tests/host.rs:614)

**修法。** 讓 supervisor 在判定退出前取得該世代的最終占用通知，並涵蓋 stderr 讀取執行緒晚於行程退出交付通知的順序。若已記錄占用且尚未查詢，就走既有的一次性限時查詢，再回傳原退出原因。回歸測試應固定「占用通知與退出都在下一次輪詢之前」，斷言查詢恰好一次。

### V053-09ba994-2 [Medium] 可查詢的其他帳戶行程會被顯示名稱與 PID

**情境。** 帳戶 B 的行程持有 COM，且其行程 ACL 允許執行分享的帳戶 A 查詢映像與複製 handle。依本輪 brief 與占用者情況表，其他使用者持有時應顯示「持有者未知」。正式 `holder()` 只檢查行程能否開啟、複製的 handle 是否指向同一裝置、映像名稱能否取得。這些條件成立即回傳 B 的名稱與 PID，路徑中沒有核對帳戶。原生測試建立的是自己的兩個子行程，再拒絕其中一個的存取權，沒有覆蓋「不同帳戶但可讀」。此項為靜態判定，未在 Windows 重現。[windows.rs:234](crates/sw-pal/src/share_host/windows.rs:234) · [windows.rs:502](crates/sw-pal/src/share_host/windows.rs:502) · [docs/share-uart.md:80](docs/share-uart.md:80)

**修法。** 使用同一個已開啟的行程 handle 核對其 token 使用者 SID。只有確認與分享者相同且符合服務排除規則，才可回傳名稱與 PID。無法取證時沿用「持有者未知」。加入「裝置與名稱均吻合、查詢權限足夠、SID 不同」的案例。

## 既有碼待辦（不計入結論）

互動選單保存的候選只有 COM 字串。若列出 COM5 時是 A，使用者看著選單時換成可識別的 B，再選 COM5，`choose()` 仍回傳相同字串；後續第一次保存的 USB 身分會是 B。這個順序早於前輪 finding 所指的 `chosen()` 核准點，起點程式已有相同行為。本輪把取樣移早，但選單仍沒有保存列舉當時的身分。可在產生候選時保存身分，選定後重新核對。[native.rs:727](crates/sw-share/src/host/native.rs:727) · [native.rs:798](crates/sw-share/src/host/native.rs:798)

## 對裁決的異議（不計入結論）

無。

結論：需修正