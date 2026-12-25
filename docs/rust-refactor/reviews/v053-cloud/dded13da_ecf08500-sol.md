> 審查者：claude-fable-5-2（pi API，擁有者 2026-12-25 指定）

## A 前輪 finding 核對

無（本輪為第 1 輪，沒有前輪報告）。

## B 新發現

### 審查清單逐點結果

1. **持有狀態會不會判反**：找到一個會判反的順序，見 V053-ecf0850-1（Medium，已用程式重現）。其餘情境沒有問題：
   - fork 繼承、dup、行程被殺：真 PTY 400 輪實跑與每次都掃的結果一致。
   - vtty 重建後的舊監看：`WatchGuard` 跟著 `KeepAlive`，先移除監看、後關 slave；自己移除後的 IN_IGNORED 會被忽略。
   - 同一 pts 編號被重用：`watch()` 當下標未穩定，下一次查詢一定重掃。只剩「註冊前取的快取、註冊後才送達」的微小窗口；RPC 判定前都會先送一次新掃描，最晚下一個 hub tick（3 秒）更正，不列 finding。
   - ttyMCU 的斷線偵測走 `probe_holders`，不經開關，不受影響。
   - 另有一個核心行為造成的限制，見 V053-ecf0850-3（Low）。
2. **Q3 第二次掃描**：能涵蓋核心延遲，不會餓死或無限重掃。
   - 第二次掃描要求開始時間不早於「讀出事件的時間＋100 ms」；IN_OPEN 到 fd 可見是微秒級，IN_CLOSE 發生在 fd 已移除之後。
   - 拉取式，每次查詢最多掃一次；事件不斷時退化成 0.5.2 的每次都掃。
   - 觀察：未穩定期間多個 hub 同時查詢會各掃一次（8 session 一個事件最多 8＋8 次），不比 0.5.2 差，但可以合併。
3. **Q4 退回與恢復**：邊界正確，溢位後一定補掃。
   - 溢位在讀出的同一次查詢內掃描並恢復，恢復後再標未穩定，下一次查詢再補掃。
   - 並行時由另一條執行緒完成恢復的情況也推演過，結果相同。
   - 重試失敗不會重複記 WARNING。
4. **Q6 共用結果**：沒有新的過期問題。
   - 快照取完立刻送給全部 actor，之後才逐一查狀態。
   - lease 判定（`interactive_open`、`console_attach` 等）仍各自先送一次 `send_console_scan`。
   - `ScanSource::Rpc` 只更新 `peer_present`，不做回收。
5. **量測**：大幅改善的項目（指令數、`session.list`、8 session 到 READY，10～100 倍）方向與量級可信；1.05 倍守門只能算暫定，見 V053-ecf0850-6。原始資料與回報數字相符，daemon 體積 6,078,728 − 6,064,208 = 14,520 B 核對無誤。

### 實際執行的命令與最後一行

全部經 light-slot，HEAD ecf08500，工作樹全程乾淨。

| 命令 | 最後一行結果 |
|---|---|
| `cargo test -p sw-pal --features test-fakes --test console_scan_gate --test proc_scan` | `21 passed; 0 failed; 2 ignored`；`30 passed; 0 failed; 0 ignored` |
| `cargo test -p sw-pal --features test-fakes --test console_scan_gate -- --ignored cap_posix_pty__ --nocapture` | `2 passed; 0 failed; 0 ignored; 0 measured; 21 filtered out; finished in 84.61s` |
| `cargo test -p sw-daemon --features test-fakes --test c1_console_scan_rpc --test c1_console_gate_rpc` | `6 passed; 0 failed`；`3 passed; 0 failed` |
| `cargo test -p sw-pal --features test-fakes --lib console_pty::inotify` | `1 passed; 0 failed` |
| `cargo check -p sw-pal -p sw-core -p sw-daemon --target x86_64-pc-windows-gnu` | `Finished`，本輪動到的檔案沒有警告 |

- Q1 那一輪印出：seed=0x5eedc153、400 輪、沿用快取 234 輪、fallbacks 0；同編號重建 reused=true。與實作者回報一致。
- 其他 gate：`check_cfg_boundary.py` rc=0、`check_dep_direction.py` rc=0、`gen_error_codes.py --check` OK、`tools.contracts check` 0 findings、`policy_check` 0 fail（R-19、R-22 兩個 warn）。
- 本次 diff 沒有新增或修改 Python 測試檔，沒有 pytest 要跑。
- 沒有實跑：三個 crate 整包、settle delay 變體、release 建置與體積、量測重跑。
- 重現程式放在審查者自己的暫存目錄 `/tmp/sw.LOJcAW/repro/`，在工作樹之外；裡面有一份套了修法的 `scan_gate.rs` 副本，只用來驗證修法。

### Finding

**V053-ecf0850-1 [Medium]** `crates/sw-pal/src/console_pty/scan_gate.rs:270、:275、:303-307` — 事件戳記在取鎖之前讀時鐘，進行中的舊掃描會把「未穩定」清掉，事件遺失。

- **來源**：022e3dc0 改成鎖外掃描後才出現。
- **失敗情境**（開關已因先前事件處於未穩定）：
  1. T1（hub 或 RPC 執行緒）在 :270 讀到時鐘 t1，取鎖之前被停住 100 ms 以上（排程延遲、major page fault）。
  2. T3 在 t1+120 ms 進來，鎖內沒有事件，開始掃描，已走過 minicom 的 pid。
  3. minicom 開啟 vtty，IN_OPEN 進佇列。
  4. T1 恢復，讀出事件，卻以舊的 t1 蓋 `unsettled_since`。
  5. T3 掃描結束，判斷 t3 ≥ t1+100 ms，把 `unsettled_since` 清成 `None`，並把沒有 minicom 的結果寫進快取。兩者誰先結束都一樣。
- **預期**：之後的查詢回報 vtty 有人持有。
- **實際**：之後每次查詢都回快取「沒有人持有」，直到下一個開關事件或 600 秒保底。
- **後果**：
  - hub 每 3 秒送出錯的快照，`peer_present=false`。
  - 非 owner 的 console 滿 2 秒被 `reap_stale_consoles` 關掉，minicom 被斷線。
  - owner 則失去 human 優先，agent 的 `interactive_open` 可以拆掉 human lease。
  - 方向相反時（關閉事件遺失），已關的 minicom 一直被當成還在。
- **機率**：觸發需要該處剛好停頓 100 ms 以上，機率很低。
- **重現**：`/tmp/sw.LOJcAW/repro/tests/stall.rs`，以時鐘閉包在 T1 讀完時鐘後停住。對 HEAD 實跑失敗：`第 0 次 hub 查詢：minicom 開著卻回報沒有人持有`。
- **修法**：戳記必須在鎖內取。`held_with` 取得鎖之後重新讀一次時鐘，交給 `ensure_source` 與 `drain`；:270 的值只當掃描開始時間用。`watch`（:211）與 `unwatch`（:242）一併改成鎖內讀，保持一致。
- **修法已驗證**：在副本上套用後，同一支重現轉綠，原 21 支替身測試全過。請把這支重現收進 `console_scan_gate.rs` 當回歸測試。若改成「整個時鐘讀取移到鎖內」，停頓點會落在鎖內，測試要另行設計。

**V053-ecf0850-2 [Low]** `scan_gate.rs:300-301、:455-475` — 保底掃描會誤報「可能漏了開關事件」。
- 情境：保底掃描進行的 30～50 ms 內剛好有人開關 vtty，掃描看到了，事件還在佇列。此時快取與結果不同，記 WARNING 並把 `backstop_mismatches` 加一，但事件其實沒漏。
- 修法：比對前再讀一次事件；這段期間有變動就不記。

**V053-ecf0850-3 [Low]** `crates/sw-pal/src/console_pty/inotify.rs:4-5` — 註解寫持有者集合「正好對上」開啟與最後一次關閉，不完全成立。
- 實測（本機核心，`/tmp/sw.LOJcAW/thr.py`）：一條執行緒卡在 `read()` 時，另一條 `close(fd)`。fd 立刻從 `/proc` 消失，IN_CLOSE 要等 `read` 返回才送出。
- 影響：這類多執行緒程式關埠而 UART 沒有資料時，0.5.2 在 3 秒內看到已關，本版要等到有 RX 或 600 秒保底。minicom、picocom、screen、tio 都是單執行緒，不受影響。
- 處理：修正註解，並把這個情況（連同 SCM_RIGHTS 傳遞 fd）寫進文件的已知限制。

**V053-ecf0850-4 [Low]** 兩處修正沒有對應的紅燈測試。
- `scan_gate.rs:314`（ecf08500，恢復後的穩定窗口起算點）。
- `crates/sw-core/src/session_manager.rs:2655`（沒有任何 actor 時不掃）。
- 兩者拿掉後現有測試都不會紅。建議各補一支：前者讓掃描閉包推進假時鐘；後者斷言開機中沒有 actor 時 `session.list` 的掃描次數為 0。

**V053-ecf0850-5 [Low]** `crates/sw-daemon/src/health.rs:45、:66-75` — `health.status` 每次請求仍有 serialwrapd 列舉一次，加上持有者掃描最多一次，最多走訪 `/proc` 兩次。照 Q6 字面（最多一次）未完全達成。實作者已在 SPEC-GAPS 第 1 點提出，待編排者裁決，不影響行為。

**V053-ecf0850-6 [Low]** `changelog.d/v053-c1-console-scan.md` — 量測證據不夠穩固。
- 保存：原始資料與驅動程式只在 `/tmp/sw.ZWfd03/`，開機即消失，不在 repo 也不在 b-log。
- 版本：受測執行檔是 022e3dc0，不是 HEAD；`meta.json` 有 sha256 但 `verified:false`。
- 輪數：多數項目有效輪少於 brief 要求的 5 輪，8 session 的 `session.list` 只有 1 輪。
- 負載：全程 load 5.8～9.7，超過 brief 的 4。`meta.json` 註記依「編排者 23:00 裁決：load ≤ 10」採計，我無法查證這項裁決。
- 守門：三項守門的單輪上限 1.104、1.055、1.097 都超過 1.05，只有中位數在內。
- 缺項：0 與 4 session 閒置、8 session 的 `health.status` p50。
- 處理：fragment 已如實寫明限制。請編排者把 `/tmp/sw.ZWfd03/bench`、`bench-out2`、`bench-out3` 搬到 b-log，發布前在安靜時段以 HEAD 重量。

**V053-ecf0850-7 [Low]** `crates/sw-pal/src/console_pty.rs:183-201` — `NativeConsoleFactory` 把事件開關帶進 CLI，剝符號後多 12,264 B，CLI 用不到。main 的 CLI 已超過上限 778 B，這次離目標更遠。可把開關改由 daemon 注入，或用 daemon 專用的建構路徑，讓 CLI 連結時去掉。實作者已在 SPEC-GAPS 第 2 點提出。

## 既有碼待辦（不計入結論）

- `crates/sw-core/src/session_core/console.rs:2023`：`console_scan` 不看 `taken_at`，較早取的快照晚到時會蓋掉較新的 `peer_present`。0.5.2 相同，最晚下一個 hub tick 更正。
- 實作者列的三項照舊：settle delay 的 13 支既有失敗、`collect_flash_candidates_and_mark` 逐 session 查詢、size-gate 在 main 已超限。

## 對裁決的異議（不計入結論）

無。

結論：需修正