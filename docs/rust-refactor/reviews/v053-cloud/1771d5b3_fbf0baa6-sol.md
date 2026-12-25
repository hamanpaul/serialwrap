> 審查者：claude-fable-5-2（pi API，擁有者 2026-12-25 指定）

## A 前輪 finding 核對

無（本項沒有前輪報告）。

## B 新發現

### 審查清單逐點結果

1. **L3（RELEASED 期間打的字會不會在收回後送進板子）：未發現缺口。**
   - core 的閘門在 `console_input` 最前段丟棄輸入，位置早於 deferred、line editor 與 lane（`console.rs:1559`）。
   - release 的 Phase 1 清空 deferred、lane、回放 hold 與孤兒整行；保留者 line editor 裡的半行另外清掉並記錄。
   - 收回後閘門停在 `AwaitBarrier(token)`，要等 hub 讀完 PTY 內殘留輸入、經同一條 data lane 送回屏障才解除。
   - hub 的 `pending` 是單一 FIFO，屏障之前讀到的輸入一定排在屏障之前；多個 token 合併取最大值，舊 token 不會解除閘門。
   - 實測：真 daemon 連續三輪 release／attach，每輪在 RELEASED 期間打半行與整行，板端只收到登入探測與收回後打的字。
2. **L2（保留 console 是否延後或阻擋 UART fd 釋放）：未發現。**
   - `close_all_except` 與 `input_barrier` 都只寫 critical 加喚醒，不等 hub。
   - 釋放前的持有者掃描在 RPC 執行緒同步執行，期限在掃描之前已取，所以期限沒有往後推，只是掃描時間從 3 秒預算扣。
   - hub 停住時 release 照樣完成，由 `l2_release_completes_while_console_hub_stalled` 覆蓋。
3. **L1、L6（掃描過期或失敗）：未發現「關掉有人用的」。**
   - 真 `/proc` 掃描下實測三種時序都判對：
     - 開啟哨兵後立刻 release：保留。
     - 關閉後重開再立刻 release：保留。
     - 關閉後立刻 release：關閉。
   - 掃描失敗、未知或 safety lane 滿時一律保留。
   - 留下沒人用的 PTY 只有兩種情況，上限都是該 session 既有的 console 數：
     - 掃描失敗而保留的；
     - 被保留的哨兵在 RELEASED 期間沒人開了，要等到收回才關。
   - 但「哨兵沒人開、另一個 console 有人開」的組合會讓 session 失去哨兵，見 V053-fbf0baa-1。
4. **L5（舊 lease id 與操作權）：未發現。**
   - 實測舊 `interactive_id` 回 `INTERACTIVE_NOT_FOUND`，收回後 `interactive_session_id` 是新值。
   - 讀碼確認：owner 的 console 沒被保留、或在 RELEASED 期間離開時，`retained_human` 會清掉，操作權不會轉給別的 console。
5. **L10（router 腳本）：不會結束別人的行程，也不會無限重接。**
   - 只對 PID 檔記下、且 `/proc/<pid>/stat` 的 ppid 等於 router 自己的行程送 SIGTERM。
   - 重接次數上限 20，每次等待上限 60 秒；Ctrl-C、正常退出、一開始就不存在的路徑都不重接。
   - 三項 Low 見下。

### 實跑的命令與最後一行

輕量測試都經 `light-slot`，PATH 去掉 `/mnt/*`，TMPDIR 為 `mktemp -d /tmp/sw.XXXXXX`。

| 命令 | 結果 |
|---|---|
| `python3 -m pytest -q tests/test_minicom_router_reconnect.py tests/test_minicom_router.py` | `15 passed, 2 subtests passed in 4.23s` |
| `python3 -B -m pytest -p no:cacheprovider -q tests/test_resource_markers.py` | `9 passed in 149.57s (0:02:29)` |
| 兩支黑箱節點（見下方說明） | `2 passed in 1.11s` |
| `cargo test -p sw-core --features test-fakes --test i329_release_keeps_pty --test i329_hub_keep --test session_core_console` | 23、8、37 passed，0 failed |
| `cargo test -p sw-daemon --features test-fakes --test i329_release_keeps_pty_daemon --test i329_release_keeps_pty_rig --test i354_console_close_before_adopt` | 1、4、2 passed，0 failed |
| `cargo test -p sw-core --features test-fakes --test handoff --test bc43_session_activity` | 6、17 passed |
| `cargo test -p sw-daemon --features test-fakes --test dispatch -- wp510r_r6_rpc_late_release_uses_snapshot_when_first_stall_reply_pending` | `1 passed; 0 failed; 0 ignored; 0 measured; 250 filtered out` |
| `cargo check -p sw-core -p sw-daemon -p sw-cli`（不帶 feature） | Finished |
| 同上加 `--target x86_64-pc-windows-gnu` | Finished |
| `python3 -B -m tools.contracts check` | `"findings":[],"ok":true` |

- **黑箱節點**：`tests/contract_blackbox/slice22/test_console_pty.py::test_release_closes_consoles_before_reply` 與 `tests/contract_blackbox/test_s24_device_handoff.py::test_release_closes_consoles_count`。
  - 以 `SERIALWRAP_CLI_EXE`、`SERIALWRAP_DAEMON_EXE` 指向本次 debug 建置，`SERIALWRAP_AB_LABEL=rust-review329`。
  - daemon 執行檔是 cargo test 帶 `test-fakes` 建出來的，不是發布包，只能當作「在 Rust 上會綠」的證據。
- **臨時實驗**：腳本放在工作樹外的 TMPDIR，借用黑箱 harness 起隔離的 throwaway daemon，共三支，跑完已刪除。結果寫在各項 finding 與上面的清單。
- **沒有跑**：sw-core、sw-daemon 整包；`SERIALWRAP_TEST_SETTLE_DELAY_MS` 兩種設定；`openspec validate`；`policy_check`；`check_cfg_boundary.py`；`regen_lock.py --check`。

### Finding

**V053-fbf0baa-1 [Medium]** `crates/sw-core/src/session_core/console.rs:2242-2255`（`release_retain_set`）、`:2208-2211`（`register_sentinel`）— 哨兵沒人開、另一個 console 有人開時，收回後 session 失去哨兵，`session list` 的 vtty 與 release 前不同，之後變成 null。

- **觸發條件**：這正是 `serialwrap-minicom` 的預設流程。router 用 `console-attach` 另開 console B，哨兵沒有人開。
- **實測（真 daemon、真 `/proc` 掃描）**：

  | 步驟 | `session list` 的 vtty | console_count |
  |---|---|---|
  | release 前 | `/dev/pts/19`（哨兵） | 2 |
  | `device release`（`closed_consoles:1, retained_consoles:1`） | `/dev/pts/20` | 1 |
  | `device attach` 後 READY | `/dev/pts/20` | 1 |
  | B `console-detach` 後（仍 READY，4 秒後相同） | `null` | 0 |

  收回後 `console_list` 只剩 `minicom:1`，沒有 `primary`；B 離開後 `console_list` 為空。
- **預期**：
  - brief L4 寫明「`session list` 的 vtty 與 release 前相同」。
  - 0.5.2 與 Python 在 bridge 存活期間一定有 primary console，vtty 不會是 null。
- **原因**：release 把沒人開的哨兵關掉；收回時因為還有保留的 console，`register_sentinel` 把新建的哨兵丟棄。這個狀態會持續到下一次重新開埠。
- **文件與實際不符**：以下位置都寫「vtty 不變／與 release 前相同」。
  - `README.md:177`、`README.md:417`
  - `sw_core/assets/skill/SKILL.md:82`
  - `docs/serialwrap-spec.md:216`
  - `openspec/specs/device-handoff/spec.md:33`、`:105`
  - `changelog.d/329-release-keeps-pty.md:11`
- **測試沒蓋到**：既有測試只驗「哨兵本身有人開」（`l4_held_sentinel_keeps_vtty_and_discards_new_sentinel`，以及 e2e 的 A 直接開 `session list` 的 vtty）。
- **與實作者回報的關係**：實作者列為 SPEC-GAP 3，目前沒有裁決。
- **修法（需編排者擇一）**：
  - (a) 有任何 console 被保留時，一併保留 internal primary。這樣 primary 與 vtty 都不變，符合 L4 字面；代價是 RELEASED 期間多留一個沒人開的 PTY，與 L1「沒人開著的照舊關閉」衝突，計數歸 `retained` 還是另計也要定。
  - (b) 維持現行關閉規則，但收回時若保留者裡沒有 internal console，就登記新建的哨兵而不是丟棄。這樣 READY 時 vtty 不會是 null；同時把上列文件改成「保留的 console 路徑不變；哨兵沒人開時 `session list` 的 vtty 會改變」。
  - 兩者都要補一支測試：哨兵沒人開加一個有人開的 console，斷言收回後的 vtty，以及該 console 離開後的 vtty 與 `console_list`。

**V053-fbf0baa-2 [Low]** `sw_core/assets/tools/minicom_router.sh:594` — 正常退出 minicom 時，若 vtty 剛好已消失而監看還沒發現（輪詢間隔 1 秒內），會走重接流程，最多等 60 秒後以 3 結束。修法：以 minicom 的結束方式區分；只有監看寫了旗標並由它送出 SIGTERM（rc=143）才重接。

**V053-fbf0baa-3 [Low]** `sw_core/assets/tools/minicom_router.sh:597-604` — `reconnects` 是累計值，從不歸零，訊息卻寫「連續消失 N 次」。長時間開著的 router 累計遇到 21 次 daemon 重啟就會以 3 結束。修法：minicom 存活超過一段時間就歸零，或把訊息改成「累計」。

**V053-fbf0baa-4 [Low]** `sw_core/assets/tools/minicom_router.sh:506` — `SERIALWRAP_MINICOM_RECONNECT_TIMEOUT_S` 給非整數（例如 `0.5`）時，vtty 一消失就在 `$((SECONDS + …))` 出現 bash 語法錯誤，router 以 rc=1 結束，沒有印說明。`SERIALWRAP_MINICOM_WATCH_INTERVAL_S` 則接受小數，兩者不一致。已用同型的最小腳本重現。修法：啟動時驗證為正整數，否則退回 60 並提示。

**V053-fbf0baa-5 [Low]** `crates/sw-core/src/session_core/lease_p6.rs:1220-1223`、`:1250-1253` — RELEASED 期間 `session list` 顯示保留 console 的 vtty 與 `console_count`，但 `console-detach` 與 `console-list` 因為沒有 bridge 而回 `SESSION_NOT_READY`。router 正常退出時的 detach 因此無聲失敗，console 要等 hub 掃描（約 3 秒）才回收。沒有實害，建議在文件註明。

## 既有碼待辦（不計入結論）

- release 的回覆不等 hub 處理 critical close（實作者已列）。黑箱 `test_release_closes_consoles_before_reply` 在回覆後立刻斷言 `not os.path.exists(primary)`，靠的是時序；本輪 e2e 已改成等待，黑箱沒有改。
- 收回後、raw 操作權重建之前（登入探測期間）打的字，實測只在 console 出現回顯，板端沒收到。這段走的是 clear／recover 共用的 retained human 路徑，不是本輪引入。之後這半行會不會併進下一行，我沒有驗證。
- `console_scan` 不比較 `taken_at`。較舊的 hub 快照若排在 release 前的 RPC 快照之後才處理，會蓋掉較新的判定。窗口是毫秒級，沒有重現。
- router 以 1 秒輪詢 `-e vtty`。minicom 自己關掉 fd 之後，同一個 pts 編號若在 1 秒內被別的 PTY 重用，監看看不出曾經消失。

## 對裁決的異議（不計入結論）

無。實作者 SPEC-GAP 2（release 前同步掃描）我認為現行做法可接受：期限沒有往後推，本機實測保留時 release 約 50 ms。SPEC-GAP 1（兩支黑箱改 `rust_only` 後的 L1 鎖登記）屬整合時處理，這裡不列 finding。

結論：需修正