> 審查者：claude-fable-5-2（pi API，擁有者 2026-12-25 指定）

> 審查者：claude-fable-5-2（pi API，擁有者 2026-12-25 指定）；增量審查 ecf08500..8afdb820（11 個 commit，無 merge）。工作樹全程乾淨。

## A 前輪 finding 核對

| 編號 | 原嚴重度 | 狀態 | 累計未修輪數 | 說明 |
|---|---|---|---|---|
| V053-ecf0850-1 | Medium | 已修 3f31141d（測試 54d53aad） | 0 | 時間戳全部改在鎖內讀，未穩定戳記只往後不往前。兩支停頓測試在修正前的 54d53aad 實跑為紅，HEAD 為綠，連跑 30 次全過。逐一推演「停在鎖前、鎖內、掃描前後」各順序，沒有找到會清錯的情況。 |
| V053-ecf0850-2 | Low | 已修 3f31141d | 0 | 保底比對前再讀一次事件。回歸測試在 54d53aad 為紅、HEAD 為綠。 |
| V053-ecf0850-3 | Low | 已修 6e723b1c、ff19ef75 | 0 | 註解改正，spec §5.2 與 changelog 寫入兩項已知限制；限制 (1) 另以 60 秒保底縮短。註解殘留一處，見 V053-8afdb82-2。 |
| V053-ecf0850-4 | Low | 已修 d49de48d | 0 | 恢復窗口那支我自己做了突變（改回用掃描開始時間）：轉紅。「沒有 session 不掃」那支只做靜態核對。 |
| V053-ecf0850-5 | Low | 依裁決不處理 | 0 | 實作者稱 12-26 裁決接受「最多兩次」。d49de48d 鎖住 1、4、8 session 次數相同，changelog 已照實寫。 |
| V053-ecf0850-6 | Low | 已修 4e85546c（文件）；重量依裁決延後 | 0 | 各列標有效輪數與「初步」，守門單輪超限與 load 已寫明。原始資料已在 `b-log/…/v053/bench-raw/c1/`。時間類數字仍是 022e3dc0 的，未以 HEAD 重量。 |
| V053-ecf0850-7 | Low | 已修 40fa7b77 | 0 | 開關改由 `native_daemon()` 注入。`/tmp/sw.cXYy5i/bins` 的檔案大小與回報相符（daemon 6,081,120、CLI 3,611,480；main 6,064,208、3,611,688）。我沒有重建 release。 |

## B 新發現

### 審查清單逐點結果

1. **持有狀態會不會判反**：本輪修正後沒有找到會判反的順序。
   - 鎖內讀時鐘後，事件戳記一定晚於任何「已開始」掃描的開始時間，較早開始的掃描清不掉它。
   - 包裝層沒有改變 fork、dup、被殺、vtty 重建、pts 重用的處理：真 PTY 400 輪與同編號重建都改用 `GatedConsoleFactory` 實跑通過。
   - 60 秒保底只增加掃描，不改判定。它的結果是單次採信，見 V053-8afdb82-4（Low）。
2. **Q3 第二次掃描**：邏輯未變，只改讀時鐘的位置。掃描開始時間在鎖內讀、不晚於實際開始，偏保守。每次查詢仍最多掃一次；事件不斷時退化為每次都掃，不會無限重掃。
3. **Q4 退回與恢復**：溢位後仍一定補掃（讀出時標未穩定並退回，掃描後重新監看再標一次）。恢復窗口從重新監看起算，已有紅燈測試。同一批事件同時有「監看被移除」與「溢位」時，WARNING 的原因由第一筆變成最後一筆，只影響文字。
4. **Q6 共用結果**：本輪沒有動產品碼，只補測試，結論同前輪。
5. **量測**：體積數字與現存執行檔相符。時間類數字未重量；有持有者時每 60 秒一次全機掃描的閒置成本沒有量過，實作者已列在「未量到」。

**我無法查證的裁決**：BC-48（60 秒保底）、health「最多兩次」、Low 本輪照修，三者都出自實作者引用的「編排者 12-26 裁決」。這份裁決不在提供的節錄裡，`origin/docs/parity-amendments` 的 `rulings/v053.md` 也查不到。`q2_idle_ten_minutes…` 有持有者時由「掃 0 次」改成「每 60～63 秒一次」，只有在該裁決成立時才不算削弱斷言；我以它成立為前提審查。

### 實際執行的命令與最後一行

HEAD 8afdb820。本次 diff 沒有新增或修改 Python 測試檔，沒有 pytest 要跑。

| 命令 | 最後一行結果 |
|---|---|
| `light-slot cargo test -p sw-pal --features test-fakes --test console_scan_gate` | `test result: ok. 29 passed; 0 failed; 3 ignored; 0 measured; 0 filtered out; finished in 0.31s` |
| 同上加 `-- --ignored cap_posix_pty__ --nocapture` | `test result: ok. 3 passed; 0 failed; 0 ignored; 0 measured; 29 filtered out; finished in 93.20s`（seed=0x5eedc153、400 輪、沿用快取 234 輪、fallbacks 0；reused=true） |
| `light-slot cargo test -p sw-daemon --features test-fakes --test c1_console_scan_rpc --test c1_console_gate_rpc` | `6 passed; 0 failed`（gate）；`4 passed; 0 failed`（scan） |
| `light-slot cargo check -p sw-pal -p sw-core -p sw-daemon --target x86_64-pc-windows-gnu` | `Finished`，rc=0 |
| 54d53aad 的樹，同一支 sw-pal 測試 | `test result: FAILED. 22 passed; 3 failed; 2 ignored`（兩支停頓、一支保底誤報） |
| 16bc9053 的 sw-pal，同一支測試 | `test result: FAILED. 27 passed; 2 failed; 3 ignored`（兩支 60 秒保底） |
| HEAD 加突變（恢復戳記改回掃描開始時間） | `test result: FAILED. 28 passed; 1 failed; 3 ignored`（`q4_recovery_settle_window_starts_after_rewatch`） |
| 直接重複執行已建好的測試檔各 30 次（load 14～18） | `gate_rpc fail=0/30`；`pal stalled/q5 fail=0/30` |

- 後三列的舊版與突變都在工作樹外的匯出副本跑，用獨立的 target 目錄，跑完已刪除。
- 重複 30 次那一列是直接執行測試檔，沒有經 light-slot。
- 其他 gate：`check_cfg_boundary.py` rc=0、`check_dep_direction.py` rc=0、`tools.contracts check` 0 findings、`regen_lock.py --check` OK、`policy_check` 尾段全 pass。
- 沒有實跑：三個 crate 整包、settle delay 變體、release 建置與 `nm`、量測重跑、Windows `--workspace` 檢查。

### Finding

**V053-8afdb82-1 [Low]** `contracts/behavior_changes.yaml`、`crates/sw-pal/src/console_pty/scan_gate.rs:9、:28` — BC-48 尚未登記，依據的裁決也沒有落檔。
- 程式註解、測試與 commit 訊息都引用 BC-48，但 contracts 沒有這一項。spec §5.2 與 changelog 寫了差異內容，沒有寫編號。
- 實作者已明講沒有動 contracts、請編排者登記；目前沒有具體失敗情境。
- 修法：整合時把 BC-48（含 contract_tests）登記進 contracts，並把 12-26 裁決補進 `rulings/v053.md`。若合併時重排編號，註解要同步。

**V053-8afdb82-2 [Low]** 註解三處與程式不符。
- `crates/sw-pal/src/console_pty/inotify.rs:6` 仍寫「由 600 s 保底掃描補上」，有持有者時已是 60 秒。
- `scan_gate.rs:273` 屬於 `mark_unsettled` 的文件註解，因 ff19ef75 插入函式而掛到 `backstop_interval` 上，`mark_unsettled` 變成沒有註解。
- `scan_gate.rs:414` 寫「與逐筆進入相同」；不在退回中時，WARNING 的原因其實是同批最後一筆。
- 修法：改正這三處註解。

**V053-8afdb82-3 [Low]** `crates/sw-daemon/src/main.rs:16` — 整個 C1 只靠這一行接上正式路徑，沒有測試守住。
- 把 `native_daemon()` 改回 `native_client()`，現有測試全綠：rig 用替身，in-process daemon 測試用 `sw_pal::native()`，sw-pal 的測試只驗函式本身。
- 目前接線正確，所以沒有失敗情境。
- 修法：補一支守門測試。可以起真的 `serialwrapd` 並 attach 一個 PTY session，檢查行程有 inotify fd；或做原始碼層的檢查。

**V053-8afdb82-4 [Low]** `scan_gate.rs:326-340` — 保底掃描的結果單次採信，沒有第二次確認（防禦性建議，沒有可重現的情境）。
- 事件觸發的掃描有 100 ms 後的第二次確認，保底掃描沒有。
- 保底若剛好掃到沒有事件的持有者轉移（已知限制 (2) 的 SCM_RIGHTS，或 pid 回繞時的 fork 後父行程關閉），會記成沒有人持有，且保底退回 600 秒。
- BC-48 把這種單次掃描從每 600 秒一次提高到每 60 秒一次。
- 修法：保底比對不一致時標為未穩定，讓下一次查詢再掃一次確認。成本只在不一致時多一次掃描。

**V053-8afdb82-5 [Low]** `crates/sw-pal/tests/console_scan_gate.rs:856、:899` — 兩支停頓測試用實時 300 ms 判斷「另一次掃描是否先開始」。
- 在修好的程式上結果固定為綠，但每支固定多等 300 ms。
- 在未修的程式上，若 T3 執行緒 300 ms 內沒起跑，會走另一條分支而變成綠。我在 load 14 下驗證仍為紅。
- 修法：改成明確交握（例如由替身事件來源或掃描閉包回報進度），不靠實時判斷分支。

## 既有碼待辦（不計入結論）

無新增。前輪列的三項照舊：`console_scan` 不看 `taken_at`、`collect_flash_candidates_and_mark` 逐 session 查詢、size-gate 在 main 已超限。

## 對裁決的異議（不計入結論）

無。

結論：可放行