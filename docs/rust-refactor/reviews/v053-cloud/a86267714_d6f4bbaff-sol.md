> 審查者：gpt-6.2-astra（pi API，擁有者 2026-12-25 指定）

（pi API 額度用完，本次實際由 Claude Opus（訂閱，獨立審查 session） 執行）

> 審查者：本報告由 Claude Opus 5.6（`claude-opus-5-6`）執行，不是指定的 gpt-6.2-astra 或 claude-fable-5-2。測試對象為 `d6f4bbaff`，突變與體積量測都在另外匯出的副本進行。副本已刪除，工作樹乾淨，沒有殘留行程。

## A 前輪 finding 核對

| 編號 | 原嚴重度 | 狀態 | 累計未修輪數 | 說明 |
|---|---|---|---:|---|
| V053-75d904b-1 | High | 已修 `78099c3be` | 1（已結清） | 本輪沒有改 `record.rs`，`host_process` 24 支全過，沒有退回。 |
| V053-75d904b-2 | Medium | 已修 `7d57584ef` | 0 | 前輪已結清，本輪未再動到。 |
| V053-1e4bead-1 | High | 已修 `6f8804a79` | 0 | 本輪沒有改產生器，`test_share_packaging.py` 通過。 |
| V053-1e4bead-2 | Medium | 已修 `bf9eedaab` | 0 | 本輪沒有改 `share_host`；Windows 路徑仍無原生實跑證據。 |
| V053-1e4bead-3 | Low | 已修 `73da22894` | 0 | 沒有退回。 |
| V053-1e4bead-4 | Low | 已修 `bf9eedaab` | 0 | 沒有退回。 |
| V053-a862677-1 | Low | 已修 `f3247afbe` | 0 | 說明已改成下載檔名取自 `url` 最後一段，與程式一致。 |

## B 新發現

### 審查清單逐點結論

**1. 換板守衛：還有一種先後順序會短暫開到另一塊板，但不會公布連線碼。**
- 情況表的 13 列都有對應測試，且全部通過。
- 剩下的順序是：supervisor 核對過 A，在隔離 daemon 建立守衛之前 A 被拔掉，之後才插上同號的 B。詳見 V053-d6f4bba-1。
- 登錄比來源晚一步出現的正常啟動，不會被誤擋。
- 來源整輪都認不出、之後才出現身分的情況會停止分享。它與換板的觀察完全相同，`docs/share.md` 已說明並要求重新執行。

**2. Z2 證據：取自 daemon 端，守衛拿掉後會轉紅。**
- `opens.txt` 在進入底層開埠前記錄，`rpc.txt` 記錄 daemon 收到的每筆請求。
- 我自己做的突變結果如下：

| 拿掉的守衛 | 結果 |
|---|---|
| 認證檢查 | 紅，daemon 多收到 `command.submit` |
| 邀請單次使用 | 紅，daemon 多收到 `command.submit` |
| 五分鐘期限 | 紅，daemon 多收到 `session.list` |
| 八小時期限 | 紅，daemon 多收到 `command.submit` |
| 其他 COM 的兩層過濾 | 紅 |
| 只拿掉列舉過濾 | 仍綠，與文件所述相符 |
| 換板的身分比對 | 紅 |
| 選定核對（`chosen`） | `host`、`host_process` 各一支紅 |
| 換回 `a86267714` 的 `share_device.rs` | 28 支中 8 支紅，與回報相符 |

- 我沒有做「只拿掉停止時的撤權」這個突變，只確認 `stop_revokes_*` 單元測試存在。

**3. 對照表：沒有發現把未實跑寫成已驗證的項目。**
- 引用的測試名稱都找得到。
- 「只交叉編譯」與「BLOCKED-OWNER」都明寫為未驗，替身清單與程式相符。
- A5 占用者名稱明列為尚未實作。
- 五支 `f10-share-*` 沒有對應環境時歸「環境不支援」，不會變成通過。

**4. 體積：整個 issue 累計 59,408 bytes，沒有超過 60,000，只剩 592。**
- 我用正式版設定重新建置並剝除後量測，基準是不含分享功能的整合分支 `dc47fdc57`。

| 執行檔 | 目前（bytes） | 不含分享（bytes） | 增量（bytes） | 上限（bytes） |
|---|---:|---:|---:|---:|
| `serialwrap` | 3,562,272 | 3,547,624 | 14,648 | 3,610,910 |
| `serialwrapd` | 5,018,784 | 4,974,024 | 44,760 | 5,067,526 |

### 新 finding

**V053-d6f4bba-1 [Low] `crates/sw-share/src/host/supervisor.rs:186`、`crates/sw-daemon/src/daemon_main.rs:1537` — 核對與 daemon 建立守衛之間有空檔，隔離 daemon 會開啟後來插上的 B。**
- **情境**：選定 A，第一次 `chosen()` 通過。daemon 行程建立守衛之前 A 被拔掉，之後 300 秒內插上同號的 B。
- **實測**：我在副本中把這個空檔停住重現：
  - B 被開啟一次，收到 `\necho __READY__bb4bbcb4\n`。
  - 分享回 `SHARE_DEVICE_EXCLUDED`，沒有公布連線碼。
- **推論（未實測）**：如果 B 停在登入提示，環境變數裡的帳密也可能送給 B。
- **列 Low 的理由**：
  - A 必須剛好在 daemon 行程啟動的短暫空檔內拔掉。
  - 只開使用者選定的 COM 號，沒有遠端授權，最後會停止。
  - 文件只承諾這種情況「不公布」，沒有承諾零開埠。
- **修法**：supervisor 把選定時的 USB instance 寫進私有根，daemon 以它作為守衛的初始身分。選定時有身分而啟動時 COM 不在，就直接拒絕。

**V053-d6f4bba-2 [Low] `docs/share-uart.md:402` — 「仍無法區分的只有一種」不完整。**
- 換板前後都讀不出 USB 身分的埠，在開埠前直接換掉也分不出來。守衛記住的是「未知」，之後仍是「未知」就視為相同，`chosen()` 也一樣。
- 修法：在該段補上這一種，並補上 V053-d6f4bba-1 的空檔。

### 實跑結果

| 測試 | 最後一行結果 |
|---|---|
| `cargo test -p sw-pal --features test-fakes --test share_device` | `28 passed; 0 failed` |
| `cargo test -p sw-share --features test-fakes --test end_to_end` | `9 passed; 0 failed` |
| 同上，`--test host`／`host_parts`／`host_process` | 21／20／24 passed，0 failed |
| `pytest tests/test_regression_share.py tests/test_docker_testpilot.py` | `155 passed` |
| `pytest tests/test_resource_markers.py tests/test_changelog_fragments.py` | `10 passed` |
| `pytest tests/test_rust_mkbundle.py tests/test_share_packaging.py` | `80 passed` |
| `pytest tests/test_acceptance_cases.py` | `1 failed, 42 passed`（見下節） |
| `cargo check`，三個 crate `--tests` 帶 `test-fakes`，Windows 目標 | `Finished` |
| `check_cfg_boundary.py`、`tools.contracts check` | rc=0；輸出未見錯誤 |

**沒有驗證的部分：**
- `cap_windows_com__*` 只通過交叉編譯，沒有原生實跑。
- 實作者回報的 sw-pal、sw-cli、sw-daemon 整包測試與端到端重複執行，我沒有重做。
- 不帶 `test-fakes` 的交叉編譯與 `policy_check` 也沒有重做。

## 既有碼待辦（不計入結論）

- **整合時必須處理**：`test_regression_cases_match_registry` 因五支 `f10-share-*` 尚未登記進 `cases.yaml` 而失敗。這是本輪造成的，但規格禁止實作者改 `tests/acceptance/**`，並指定整合時一次登記，所以不列 finding。合併前要登記並重跑。
- **後續修正空間很小**：體積只剩 592 bytes，修 V053-d6f4bba-1 時要重新量。

## 對裁決的異議（不計入結論）

無。

結論：可放行
