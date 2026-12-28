> 審查者：gpt-6.2-astra（pi API，擁有者 2026-12-25 指定）

（pi API 額度用完，本次實際由 gpt-6.2-astra 執行）

## A 前輪 finding 核對

| 編號 | 原嚴重度 | 狀態 | 累計未修輪數 | 說明 |
|---|---|---|---:|---|
| V053-75d904b-1 | High | 已修 `78099c3be` | 1（已結清） | 刪除來源前重驗匯出檔的路徑仍在。匯出、保留來源與續做的行程測試通過。 |
| V053-75d904b-2 | Medium | 已修 `7d57584ef` | 0 | 匯出目的位於分享工作目錄時，仍在開埠前拒絕。 |
| V053-1e4bead-1 | High | 已修 `6f8804a79` | 0 | 本輪未變更下載檔名產生器或 Windows 打包腳本。依範圍未重跑 bundle。 |
| V053-1e4bead-2 | Medium | 已修 `bf9eedaab` | 0 | Windows 補清仍以行程清單及建立時間判定。可攜測試與 Windows 交叉檢查通過。 |
| V053-1e4bead-3 | Low | 已修 `73da22894` | 0 | 匯入檢查只比對檔名的斷言未受本輪影響。 |
| V053-1e4bead-4 | Low | 已修 `bf9eedaab` | 0 | 已匯出後另指定目的地，仍回報實際保留位置。行程測試通過。 |
| V053-a862677-1 | Low | 已修 `f3247afbe` | 0 | 下載檔名取自 URL 最後一段的說明未受本輪影響。 |
| V053-d6f4bba-1 | Low | 已修 `692a95aaa` | 0 | 本輪改動選單後，列出 A、選取前換成 B 的拒絕案例仍通過。 |
| V053-d6f4bba-2 | Low | 已修 `79e846312` | 0 | 文件仍保留相同 PnP instance，以及前後都讀不到 USB 身分的已知限制。 |
| V053-09ba994-1 | Medium | 已修 `0aba65d8a` | 0 | daemon 快速退出及無身分埠被占用的案例通過，查詢次數的斷言仍在。 |
| V053-09ba994-2 | Medium | 已修 `a1e25d51d` | 0 | 不同 SID 的占用者仍不具名。`share_host::` 測試通過。 |
| V053-a1e25d5-1 | Medium | 已修 `1ac01eafd` | 0 | 相同 SID 的服務占用者仍回未知，雙方皆為服務的反例通過。 |
| V053-a1e25d5-2 | Medium | 已修 `dc8df29a2` | 0 | `NUL` 案例仍先確認對照 SID 不同，再依服務身分決定正向預期。Windows 交叉檢查通過。 |
| V053-cbab3aa-1 | Medium | 已修 `3cb51d27b` | 0 | 已逐層列舉到藍牙實例。父鍵被拒、子鍵仍可讀時，普通 COM 回 `registry`，未進入開埠。 |
| V053-cbab3aa-2 | Medium | 已修 `81612564d` | 0 | Linux loopback 實跑中，停止前的 `ls\r` 抵達板端，停止後的 `AFTER_STOP\r` 零抵達，停止前塞入的板端輸出逐位元組相符。 |
| V053-cbab3aa-3 | Medium | 已修 `3cb51d27b`、`12dc66a87` | 0 | 原反例已修。設有 `exclude_usb` 且 `Enum\USB` 讀取失敗時回 `registry`，成功查詢但沒有 USB 身分時回 `identity`。新判定對無關裝置的誤拒另列 B。 |
| V053-cbab3aa-4 | Medium | 已修 `8dbfa56c9` | 0 | 清單列同時保存 COM 與該次查核所得身分。列出前才插板的互動選單及直接指定 COM 兩條行程測試均通過。 |
| V053-cbab3aa-5 | Medium | 已修 `8ac9c6e86` | 0 | 兩支 com0com 案例都依繼承權杖的服務 SID 決定預期文字，保留占用者存活及釋放後續作的斷言。已交叉編譯，未原生實跑。 |

## B 新發現

1. **藍牙排除沒有放寬。** `SERIALCOMM` 的 `bthmodem` 與 `BTHENUM` 的 `Device Parameters\PortName` 兩條路徑都保留。新增的實例列舉會傳回讀取錯誤，也不開啟 `Properties`。定向測試涵蓋 COM7、COM9 被排除，以及只有 `Properties` 不可讀時普通 COM5 仍可分享。[正式查核](crates/sw-pal/src/share_device.rs:124)
2. **Windows 並非每條停止路徑都有整體上限。** 已進入 relay 轉送迴圈後，停止期限為 2 秒，單邊斷線為 5 秒，另有最多 0.5 秒收尾。Linux 實跑中，任一端先結束的 300,000 bytes 尾端、停止前已塞滿的輸出及停止後的新按鍵均符合預期。Windows 依 brief 僅交叉編譯，沒有本版原生尾端或停止時間的實測證據。上游 RPC 與閘道 `join` 的既有限制列於待辦。[轉送與收尾](crates/sw-share/src/host/relay.rs:198)
3. **新增拒絕路徑未見私有資訊外流。** 登錄錯誤經固定分類映射為正規化 COM 名稱與固定說明，未知分類同樣使用固定文字。行程與契約測試通過。下列新 finding 會對使用者顯示錯誤的拒絕原因，訊息本身沒有帶出登錄路徑或憑證。[分類輸出](crates/sw-share/src/host/target.rs:61)
4. **主執行檔體積合格。** 本輪重建 `11592c7c5` Linux release 並以 `strip --strip-all` 量測。CLI 為 **3,562,096 bytes**，daemon 為 **5,020,464 bytes**。相較 `cbab3aa13`，兩支分別減少 176、增加 688 bytes，本輪合計增加 **512 bytes**。相較 issue 起點 `dc47fdc57` 的具名量測，合計增加 **60,912 bytes**，低於 65,536，也低於 Z3 的 61,440，後者餘 **528 bytes**。兩支均符合單檔上限。[issue 起點量測](~/b-log/rust-refactor/exec/v053/chain-docs/s414-7/review-final.md:54) · [本輪起點量測](~/b-log/rust-refactor/exec/v053/chain-docs/s414-9/sol-a1e25d51d_cbab3aa13.md:28)

**V053-11592c7-1 [Medium] `crates/sw-pal/src/share_device.rs:137` — 無關印表機的登錄錯誤會擋下原本可分享的 COM。**

我用本版 `UsbPorts` 替身及正式 `ShareDevice::new` 做了兩次查核。兩次都選 CH340 的 COM8，只設一條 `location=Port_#0002.Hub_#0001` 排除規則。COM8 的身分可讀，其本身的 `LocationInformation` 查詢成功且沒有值。第二次只讓另一台印表機的實例鍵回 `PermissionDenied`，COM8 的查詢結果完全相同。

```text
printer_unread=false allowed
printer_unread=true SHARE_DEVICE_EXCLUDED: registry
```

兩次都應允許分享。`3cb51d27b` 把整棵樹任一讀取失敗合併成一個 `unread`，`12dc66a87` 排除了 USB 節點本來沒有序號的情況，但位置欄位仍把「已查明沒有值」視為「可能讀不到」。因此無關印表機的錯誤會讓 `share COM8` 被拒，選單也會少列 COM8。區間起點對這個已辨識且未命中規則的 COM 會放行。[錯誤彙總](crates/sw-pal/src/device_source/windows_usb.rs:66) · [位置比對](crates/sw-pal/src/device_source/windows_usb.rs:35) · [拒絕位置](crates/sw-pal/src/share_device.rs:137)

**修法**：分享路徑應保留所選裝置各比對欄位的三種結果：「有值」「成功查明沒有值」「讀取失敗」。只有與該 COM 及該條規則相關的查詢失敗，才用 `registry` 拒絕。回歸測試可直接沿用上述兩列，再加一列「COM8 自己的位置查詢被拒」，預期依序為允許、允許、`registry`。

**實際驗證。** 逐一 `git show` 核對 `00e8606f9`、`3cb51d27b`、`8dbfa56c9`、`81612564d`、`8ac9c6e86`、`12dc66a87`、`11592c7c5`。區間無 merge，未修改 Python 測試檔。以下使用指定的 `CARGO_TARGET_DIR`；定向測試依序經 `light-slot`，release 建置與額外對照程式經 `heavy-slot serialwrap-v053 nice -n 10`。

| 命令 | 最後結果 |
|---|---|
| `cargo test --locked -p sw-pal --features test-fakes --test share_device` | `test result: ok. 36 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 3.64s` |
| `cargo test --locked -p sw-share --features test-fakes --test host_parts --test host_process` | `host_parts` 27 passed。`host_process` 最後一行為 `test result: ok. 33 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 8.67s` |
| `python3 -m pytest -q -p no:cacheprovider tests/test_share_host_contract.py tests/test_share_startup_contract.py` | `8 passed in 0.51s` |
| `cargo test --locked -p sw-pal --features test-fakes --lib share_host::` | `test result: ok. 19 passed; 0 failed; 0 ignored; 0 measured; 183 filtered out; finished in 0.60s` |
| `cargo check --locked --target x86_64-pc-windows-gnu -p sw-pal -p sw-share --features test-fakes --tests` | `Finished dev profile [unoptimized + debuginfo] target(s) in 2.75s` |
| `cargo build --locked --release -p sw-cli --bin serialwrap`、`cargo build --locked --release -p sw-daemon --bin serialwrapd`，各自 `strip --strip-all` | `serialwrap 3562096`、`serialwrapd 5020464` |
| `rustc --edition=2021` 連結本版 `sw_pal`，以本版 `UsbPorts` 執行 COM8 的兩列對照 | `printer_unread=true SHARE_DEVICE_EXCLUDED: registry` |

結束時 HEAD 仍為 detached `11592c7c5`，工作樹乾淨。Z2 三項實機發布門檻仍待編排者驗收。本輪執行紀錄顯示 pi API 額度用完，改由 Codex `gpt-6.2-astra` 執行，沒有 pi API 簽核。[執行紀錄](~/b-log/rust-refactor/exec/v053/chain-docs/s414-9/sol-cbab3aa13_11592c7c5.log:1)

## 既有碼待辦（不計入結論）

- relay 在登記停止喚醒器前先查上游。RPC 連線期限為 3 秒，讀寫期限為每次 5 秒；`read_until` 可跨多次讀取才完成，整筆查詢沒有固定截止時間。閘道的 300 ms 是停止通知窗口，之後仍會 `join`。隔離 daemon 的 10 秒回收等待也在停止 RPC 返回後才開始。[上游查詢](crates/sw-share/src/host/relay.rs:103) · [RPC 讀取](crates/sw-share/src/link.rs:48) · [閘道收尾](crates/sw-share/src/wire.rs:372)
- 一般 daemon 異常退出且沒有分類拒絕行時，分享者本機畫面仍可能附上含私有路徑的最後一行 stderr。[退出原因](crates/sw-share/src/host/native.rs:261)
- 分享進行中的 supervisor 仍用寬鬆 USB 查詢核對裝置。暫時讀取失敗可顯示成裝置失去身分或不在場。[執行中查核](crates/sw-share/src/host/native.rs:336)

## 對裁決的異議（不計入結論）

無。

結論：需修正