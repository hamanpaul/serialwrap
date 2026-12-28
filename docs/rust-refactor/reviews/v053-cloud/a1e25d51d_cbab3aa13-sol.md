> 審查者：gpt-6.2-astra（pi API，擁有者 2026-12-25 指定）

（pi API 額度用完，本次實際由 gpt-6.2-astra 執行）

## A 前輪 finding 核對

| 編號 | 原嚴重度 | 狀態 | 累計未修輪數 | 說明 |
|---|---|---|---:|---|
| V053-75d904b-1 | High | 已修 `78099c3be` | 1（已結清） | 刪除來源前仍會重驗匯出檔。匯出檔遺失、變更及中斷後續做的定向測試通過。 |
| V053-75d904b-2 | Medium | 已修 `7d57584ef` | 0 | 匯出目的位於分享工作目錄時，在開埠前拒絕的行程測試通過。 |
| V053-1e4bead-1 | High | 已修 `6f8804a79` | 0 | 本輪未改下載檔名產生器或 Windows 打包腳本。依範圍未重跑 bundle。 |
| V053-1e4bead-2 | Medium | 已修 `bf9eedaab` | 0 | Windows 補清仍以建立時間及系統行程清單判定。清單判定測試通過，原生路徑完成交叉編譯。 |
| V053-1e4bead-3 | Low | 已修 `73da22894` | 0 | 匯入檢查只比對檔名的斷言未受本輪變更影響。 |
| V053-1e4bead-4 | Low | 已修 `bf9eedaab` | 0 | 已經匯出、另指定目的地時，回報實際保留位置的行程測試通過。 |
| V053-a862677-1 | Low | 已修 `f3247afbe` | 0 | 下載檔名取自 URL 最後一段的說明仍在。 |
| V053-d6f4bba-1 | Low | 已修 `692a95aaa` | 0 | 核准 A 後、daemon 開埠前換成 B 的端到端測試通過。同板重建亦通過。 |
| V053-d6f4bba-2 | Low | 已修 `79e846312` | 0 | 文件仍記載相同 PnP instance 與前後皆讀不到 USB 身分的限制。 |
| V053-09ba994-1 | Medium | 已修 `0aba65d8a` | 0 | daemon 快速退出及無身分埠被占用的測試通過，後者仍斷言恰好查詢一次占用者。 |
| V053-09ba994-2 | Medium | 已修 `a1e25d51d` | 0 | SID 不同仍不具名。Linux 的占用者判定測試通過。 |
| V053-a1e25d5-1 | Medium | 已修 `1ac01eafd` | 0 | 即使 SID 相同，`holder.service == true` 也無法取得程式名稱。雙服務反例通過，CLI 契約已同步。 |
| V053-a1e25d5-2 | Medium | 已修 `dc8df29a2` | 0 | 原 `NUL` 測試依目前 SID 選出不同的對照 SID，查詢前斷言帳戶不同，正向預期也依服務身分分開。Windows 交叉編譯通過，未原生實跑。 |

## B 新發現

1. **藍牙埠排除。** `bthmodem` 與標準 `Device Parameters\PortName` 兩條辨識路徑仍能拒絕藍牙 COM。未發現已讀到的藍牙埠名被放行。但「任一必要層讀不到就拒絕」有一個可重現的缺口，見第 1 項。
2. **停止、斷線與最後輸出。** Linux 上，任一端先結束的 300,000 bytes 尾端輸出、停止前已塞滿緩衝區的輸出，以及板子持續輸出時的停止測試均通過。已進入轉送迴圈的連線有停止期限 2 秒、單邊斷線期限 5 秒，另有 0.5 秒收尾。停止期間仍會把新輸入送到板子，見第 2 項。上游查詢另有既有期限問題，詳見待辦。Windows 僅交叉編譯，尚無本版原生停止時間或尾端輸出證據。
3. **拒絕說明與私有資訊。** 本輪七種分類的使用者訊息皆由固定文字與正規化後的 COM 名稱組成。未知分類走固定說明。隔離 daemon 的 stderr 測試與 supervisor 行程測試均通過，未發現這條新路徑帶出私有路徑、帳密或 token。USB 登錄讀取失敗有一種會顯示錯誤原因，見第 3 項。
4. **主執行檔體積。** `cbab3aa13` 的 Linux release 成品分開建置並以 `strip --strip-all` 實測。相對 `dc47fdc57`，CLI 從 3,547,624 增至 **3,562,272 bytes**，daemon 從 4,974,024 增至 **5,019,776 bytes**。合計增加 **60,400 bytes**，低於審查清單的 65,536，也低於 Z3 的 61,440，距較嚴上限尚餘 **1,040 bytes**。兩支均符合單檔上限。基準值取自具名提交的既有量測。[基準量測](~/b-log/rust-refactor/exec/v053/chain-docs/s414-7/review-final.md:54)

### 本輪 finding

**V053-cbab3aa-1 [Medium] `crates/sw-pal/src/share_device.rs:155` — 未確認藍牙實例機碼本身可讀。** 程式從裝置鍵列出實例名稱後，直接查完整子路徑 `實例\Device Parameters`。我用本版 `ShareDevice::new` 實跑：實例本身列舉回 `PermissionDenied`，子鍵可讀且 `PortName=COM7`，選擇普通的 COM5。依 brief 應回 `SHARE_DEVICE_EXCLUDED: registry`，實際為 `allowed`。現有替身會把父鍵的拒絕無條件套到所有子鍵，因此測不到這組輸入。這個反例證明必要層檢查被略過，沒有觀察到 COM7 被誤開。修法是確認實例鍵可列舉，再讀 `Device Parameters`，不開啟 `Properties`。回歸案例應能分別設定父、子鍵的讀取結果。[正式路徑](crates/sw-pal/src/share_device.rs#L151) · [替身的拒絕規則](crates/sw-pal/tests/share_device.rs#L83)

**V053-cbab3aa-2 [Medium] `crates/sw-share/src/host/relay.rs:191` — 停止後新輸入的按鍵仍可抵達板子。** 我用本版 `Relay` 與兩端 loopback socket 實跑。板端持續輸出，既有終端保持連線；呼叫 `stop()`，等到固定 listener 已關閉，再由終端寫入 `AFTER_STOP\r`。板端實際收到完整的 `AFTER_STOP\r`。起點版本會關閉既有連線的兩個方向。本輪為了送完尾端 RX，在停止期間也繼續讀取終端並往板端寫入，因此使用者此時按 Enter 仍可能提交一行命令。修法是在觀察到停止時先結束終端到板端的新輸入，只排空板端到終端的輸出。回歸測試可用 listener 已關閉作同步點，同時斷言後送按鍵零抵達、原有 RX 完整。[停止與喚醒](crates/sw-share/src/host/relay.rs#L57) · [雙向轉送及停止判定](crates/sw-share/src/host/relay.rs#L191)

**V053-cbab3aa-3 [Medium] `crates/sw-pal/src/share_device.rs:131` — USB 登錄讀取失敗被說成裝置沒有 USB 身分。** 我的定向測試讓 COM5 的 `SERIALCOMM` 可讀、PnP 清單有 USB 裝置，但 `Enum\USB` 列舉回 `PermissionDenied`，並設定 `exclude_usb`。實際得到 `SHARE_DEVICE_EXCLUDED: identity`。依本輪分類應回 `registry`，讓使用者檢查登錄權限；現行文字卻建議改選 COM 或調整排除規則。拒絕開埠本身正確。修法是讓分享路徑區別「查詢成功且沒有身分」與「查詢失敗」，保留其他呼叫端既有的寬鬆掃描行為，並分別斷言兩種分類。[分類位置](crates/sw-pal/src/share_device.rs#L131) · [讀取錯誤轉為空清單的位置](crates/sw-pal/src/device_source/windows_usb.rs#L61) · [分類契約](docs/share-uart.md#L80)

**V053-cbab3aa-4 [Medium] `crates/sw-share/src/host/native.rs:808` — 選單可能列出一塊從未被選單身分快照記下的板。** 具體順序是第一次身分掃描時 COM5 尚未插入，之後插入有可辨識序號的 A，`candidates()` 重新掃描並列出 COM5。使用者選 COM5，A 始終在場，預期正常分享；程式從較早的 `seen` 取出 `None`，在 `chosen()` 與當下的 `Some(A)` 比較後，回 `SHARE_DEVICE_EXCLUDED`。這是靜態追蹤的反例。現有行程測試只在選單**已印出**後換板。修法是讓候選列同時攜帶該次檢查取得的身分，選取時保留整列，再做既有的開埠前核對。[兩次取樣](crates/sw-share/src/host/native.rs#L805) · [核對位置](crates/sw-share/src/host/native.rs#L324) · [現有測試的同步點](crates/sw-share/tests/host_process.rs#L1034)

**V053-cbab3aa-5 [Medium] `crates/sw-share/tests/host_process.rs:957` — 新的 com0com 驗收不分帳戶，一律要求指名占用者。** 若已配置指定 COM 對的 Windows runner 以帶 `WinServiceSid` 的服務帳戶執行，占用 COM20 的子行程沿用相同服務權杖。依 `1ac01eafd`，正確結果是「持有者未知」，新測試卻要求名稱與 PID；`NUL` 原生測試已處理的矛盾在這裡仍存在。這是斷言與產品判定的直接衝突，未在 Windows 原生執行。修法是依測試占用者的實際權杖分別斷言未知或精確名稱與 PID。兩種情況都保留「原分享結束、占用者仍存活、放開後重開成功」的斷言。[新原生案例](crates/sw-share/tests/host_process.rs#L950) · [產品判定](crates/sw-pal/src/share_host/holders.rs#L96) · [已修正的原生對照案例](crates/sw-pal/src/share_host/windows.rs#L558)

### 執行紀錄

逐一核對 `dc8df29a2`、`d0a7a17d7`、`1ac01eafd`、`879b9bc41`、`393d39542`、`49d7c60a7`、`a54475885`、`cbab3aa13`，區間無 merge commit。結束時仍為 detached `cbab3aa13`，工作樹乾淨。執行紀錄顯示 pi API 額度用完，本輪由 Codex `gpt-6.2-astra` 接手，沒有 pi API 簽核。[本輪執行紀錄](~/b-log/rust-refactor/exec/v053/chain-docs/s414-9/sol-a1e25d51d_cbab3aa13.log:1)

Cargo 使用指定的 `CARGO_TARGET_DIR`。下表的 pytest、Cargo 測試與交叉檢查均經指定 `light-slot` 依序執行。兩個修改的 Python 測試檔均已實跑。

| 命令 | 最後結果 |
|---|---|
| `python3 -m pytest -p no:cacheprovider -q tests/test_share_host_contract.py tests/test_share_startup_contract.py` | `8 passed in 0.48s` |
| `cargo test --locked -p sw-pal --features test-fakes --test share_device` | `test result: ok. 34 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 3.65s` |
| `cargo test --locked -p sw-pal --features test-fakes --lib share_host::` | `test result: ok. 19 passed; 0 failed; 0 ignored; 0 measured; 183 filtered out; finished in 0.60s` |
| `cargo test --locked -p sw-share --features test-fakes --test host_parts --test host_process --test end_to_end` | `end_to_end` 12 passed，`host_parts` 25 passed。最後一組為 `test result: ok. 31 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 8.07s` |
| `cargo test --locked -p sw-daemon --features test-fakes --test share_startup` | `test result: ok. 11 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.03s` |
| `cargo check --locked --target x86_64-pc-windows-gnu -p sw-pal -p sw-share -p sw-daemon --tests --features test-fakes` | `Finished dev profile [unoptimized + debuginfo] target(s) in 13.22s` |

兩支 release 執行檔分別經 `heavy-slot serialwrap-v053 nice -n 10 cargo build --locked --release`，以 `-p sw-cli --bin serialwrap`、`-p sw-daemon --bin serialwrapd` 建置。額外兩個定向程式也經 heavy-slot，以 `rustc --edition=2021` 連結本版 crate。登錄測試的兩行結果依序為 `allowed`、`SHARE_DEVICE_EXCLUDED: identity`；relay 測試最後一行為 `listener=closed, board_received="AFTER_STOP\r"`。本輪未執行 Windows 程式、完整 pytest 或 bundle 測試。Z2 的三項實機發布門檻仍待編排者驗收。

## 既有碼待辦（不計入結論）

- **上游查詢沒有 15 秒的整體截止時間。** 本機 relay 在登記停止喚醒器前會先查 `session.list`。RPC 的 5 秒套在每次 socket 讀寫，`read_until` 可以多次讀取才湊成一行。因此不能把 `3＋5＋5＋2` 當整條路徑的硬上限。`wire.rs` 的握手讀寫也是單次 5 秒，已認證讀取以 50 ms 檢查停止，`Server::stop()` 在 300 ms 通知窗口後仍會 `join`。本機狀態查詢呼叫端另有 5 秒等待，provider 與占用查詢的子行程回收各有 5 秒與 1 秒；daemon 的 10 秒有序退出等待則在停止 RPC 之後才開始。這些路徑在起點已存在。[查詢後才登記喚醒器](crates/sw-share/src/host/relay.rs#L103) · [RPC 讀取](crates/sw-share/src/link.rs#L44) · [閘道收尾](crates/sw-share/src/wire.rs#L374) · [daemon 收尾](crates/sw-share/src/host/native.rs#L269)
- **一般 daemon 異常退出的文字仍可能含私有路徑。** 若沒有收到分類拒絕行，`NativeDaemon::reason()` 會把最後一行 stderr 的最多 200 字併入本機訊息。此行為在區間起點已存在。[一般退出訊息](crates/sw-share/src/host/native.rs#L257)

## 對裁決的異議（不計入結論）

無。

結論：需修正