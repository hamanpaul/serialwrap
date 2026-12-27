> 審查者：gpt-6.2-astra（pi API，擁有者 2026-12-25 指定）

（pi API 額度用完，本次實際由 Claude Opus（訂閱，獨立審查 session） 執行）

## A 前輪 finding 核對

無

## B 新發現

**審查清單逐點結果**

1. **「仍存在」的判斷有證據。**
   - 我把起點 `c4ecf72a5` 的產品碼另外匯出，只加上 `f5d240b3e` 的測試鉤子，再跑本輪測試。`v053_final_bugs` 為 6 passed／22 failed，`v053_convergence` 為 2 passed／1 failed。
   - F1～F5 都有測試轉紅，失敗原因符合各自的缺陷：
     - F1：alias 存檔後 `state.json` 遺失釋出紀錄。
     - F2：回 `released:true`，附帶的 session 卻是 READY。
     - F3：`ok:true` 加上無人讀寫的 PTY 或空端點。
     - F4：裝置在線卻回 `DEVICE_NOT_FOUND`。
     - F5：回顯停在 `2>` 時誤報 `TARGET_DECODER_MISSING`。
   - 仍通過的 6 支中，5 支是對照案例。另一支 `f2_clear_overtaken_by_release_and_attach_clears_live_session` 在舊碼就通過，用來防止 clear 過度早退，不是紅燈證據。F2 另有兩支會紅。

2. **F1～F4 沒有找到 High／Medium 等級的不一致順序，也沒有鎖序反轉。**
   - **F1**：`released_hold` 只在 `RELEASED → RECOVERING` 時設定，轉入其他狀態即清除。recover、clear、拔除、清單判定消失、改指都走同一個 `release_protected()`。重試 bind 會把狀態與釋出欄位一起清掉。落盤失敗時，一般路徑與停止途中的路徑都會補回紀錄。
   - **F2**：`released:true` 由 actor 判定並附當下欄位。別的 session 的紀錄只在本 session 沒有持有裝置時才回 released。
   - **F3**：
     - hub 先標記結束再清空佇列，`adopt_pty` 則先入列再確認，交接時不會漏掉 console。
     - 換綁到別塊板時，不設接手的 hub，舊板 RX 不會外流（P11）。
     - 沒有 hub 時，console 世代仍會前進。
   - **F4**：`DevicePresent` 由 actor 以 manager 的目前路徑重新驗證，遲到的通知不會誤標在線。受 RELEASED 保護的裝置不送。
   - **鎖序**：`released_by_ids()` 都在取得 `inner` 之前完成。`name_device_as_bound` 的鎖序與 `switch_to_declared` 相同。`adopt_console` 在取得 pending 鎖之前就重建 hub。

3. **F5 的逾時與確定缺少各有測試**，push 與 pull 都涵蓋。
   - 逾時測試有 4 種情形，並斷言總期限不會重新起算。
   - 確定缺少有 7 種情形，並斷言不必等到期限。
   - 另有一支經過真實 actor 與 `RxShared` 的測試。

4. **沒有新增錯誤碼或 RPC 欄位。** 行為差異都寫在 changelog 與文件裡。
   - F2 的「已用 `device.attach` 接上者照一般 clear」與 Python 一致：`attach_device` 會把 by_id 移出 `_released_by_ids`。
   - `64bbb5b72` 更正 panic 後的 lease 期望是合理的。新測試仍確認 lease 最後會關閉，在未修正的程式上也是紅燈。

**實際執行的測試**

測試都經 `light-slot`；`tools.contracts` 與邊界檢查器直接執行。

| 命令 | 最後結果 |
|---|---|
| `cargo test -p sw-core --features test-fakes --test v053_final_bugs --test v053_convergence` | `28 passed; 0 failed`、`3 passed; 0 failed`，rc=0 |
| `cargo test -p sw-core --features test-fakes --lib` | `330 passed; 0 failed; 0 ignored`，rc=0 |
| 同第一列，改用起點產品碼（紅燈驗證，加 `--no-fail-fast`） | `6 passed; 22 failed`、`2 passed; 1 failed`，rc=101（符合預期） |
| `python3 -m pytest -q tests/test_changelog_fragments.py` | `1 passed in 0.20s` |
| `python3 -m tools.contracts check` | `"ok":true`，findings 為空 |
| `check_cfg_boundary.py` | rc=0 |

本輪 diff 沒有新增或修改 Python 測試檔。以下項目沒有重跑，僅見於實作者回報：

- sw-core 與 sw-daemon 整包測試
- Windows 交叉檢查
- `regen_lock.py --check`
- `policy_check`
- 收斂窮舉深度 4

**Finding**

- **V053-283725b-1 [Low]** `crates/sw-core/src/session_core.rs:4001`（`restore_released_row`）— 補寫釋出紀錄若也失敗，不會留下任何告警；註解「若又失敗，磁碟上仍是原本的內容」也不是在所有順序下都成立。
  - **情境**（由程式推得，未實測）：
    1. `device.attach` 落盤失敗，此時記憶體 model 已拿掉釋出紀錄。
    2. 補寫之前，另一個 session 的存檔成功，`state.json` 因此沒有這筆紀錄。
    3. 接著補寫失敗。`state_committed` 不認得這個 `commit_id`，直接丟掉錯誤。
    4. 若 daemon 在下一次成功存檔之前異常結束，重啟後該裝置不再是 RELEASED。
  - **影響**：需要連續多個條件同時成立，而且下一次存檔就會自行補回，所以列 Low。
  - **修法**：記下補寫的 `commit_id`，失敗時發一筆 `Effect::Warn`，並更正註解。

## 既有碼待辦（不計入結論）

- TCP console 的 hub 結束後，`console_binding` 要到下次開埠重建 hub 時才清掉。這段期間 `session list` 仍可能顯示已關閉的 console port，但 `console-attach` 已正確回 `SESSION_NOT_READY`。這是讀碼推得，未實測。
- 工具探測送出之後，若前一筆命令的 prompt 才遲到，而且排在回顯之前，`prompt_hit` 會把它當成 `AfterEcho`，仍可能提早回報工具缺少。修正前的行為相同，不是本輪引入。
- 實作者自列的「檔案傳輸 chunk、md5、mv 階段可能被回顯片段提早命中」與程式相符：這些階段仍走 `run()`，沒有套用 `prompt_hit`。

## 對裁決的異議（不計入結論）

無

結論：可放行
