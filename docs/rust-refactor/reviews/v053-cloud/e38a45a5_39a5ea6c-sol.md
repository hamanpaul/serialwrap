> 審查者：claude-fable-5-2（pi API，擁有者 2026-12-25 指定）

## A 前輪 finding 核對

| 編號 | 原嚴重度 | 狀態 | 累計未修輪數 | 說明 |
|---|---|---|---|---|
| V053-bbf36f6-1 | Medium | 已修 fb09041f | 0 | 本輪沒有動到相關程式，結論沿用。 |
| V053-bbf36f6-2 | Medium | 已修 1f13f4e1 | 0 | 本輪沒有動 `sw-pal`，結論沿用。 |
| V053-bbf36f6-3 | Low | 已修 a11c97a1 | 0 | 沿用。 |
| V053-bbf36f6-4 | Low | 已修 192bce96 | 0 | 沿用。 |
| V053-bbf36f6-5 | Low | 已修 1dc26670 | 0 | 沿用。 |
| V053-cad432f-1 | Low | 未修（已在 low-backlog） | 2 | `e38a45a5..39a5ea6c` 沒有碰 `crates/sw-pal`，測試 handle 仍同時缺 `READ_CONTROL` 與 `WRITE_DAC`。不擋放行。 |

## B 新發現

### 審查清單逐點結果

**1. P2 的判斷會被像 base64 的 log 行騙過，而且沒有最終上限。**
- 範圍：只限開始、結束標記之間，去掉空白後全為英數或 `+`、`/`，且長度是 4 的倍數的整行（例如 `done`、`deadbeef`）。開始標記之前、結束標記之後的行不算（`bc46_p2b` 的第二種洪流有測到）。
- 影響一：這種行會混進內容，之後解碼或 md5 比對失敗，不會靜默成功。這點屬實。
- 影響二：pull 停住而這種行每 N 秒內至少出現一次時，接收階段永遠不結束。見 V053-39a5ea6-1。

**2. 有效內容持續進來時永遠不結束；合法的慢速傳輸這樣合理，不會結束的來源則不合理。**
- 合法的大檔慢慢傳是 P1 的本意。
- 來源不會結束（`/dev/zero`、`/dev/urandom`）時，本地緩衝無上限成長，前景槽與交接 admission ticket 一直被占住。修正前這種情況在 N 秒（預設 30）就以 `TRANSFER_TIMEOUT` 結束。
- 這直接違反 brief 的 P7 規則文字，實作者也列為 SPEC-GAP 1，目前沒有裁決。見 V053-39a5ea6-1。

**3. P5 的中止時間不變。**
- `collect_until_prompt` 仍在每個 250 ms 片段呼叫 `wait_for_regex_cancellable`，取消時立即回 `Cancelled` 並直接上拋；新加的 `PullProgress::feed` 只是線性掃描，不阻塞。
- 引擎測試在第 141 次等待（超過舊總時限之後）被取消時立即返回，修正前為紅。
- session 層 release、shutdown 在時鐘沒有推進的情況下拿到 `COMMAND_ABORTED_IN_FLIGHT`；READY 的 recover 照舊靠 Ctrl-C 後 shell 回到 prompt 結束。
- 沒有測到的：`session clear`。changelog 寫它可以中止，從程式看它與 release 走同一個 `begin_stop`，但沒有測試。

**4. CLI 不會無限期卡住。**
- 沒有 `--timeout` 時 socket 逾時是 630 秒，仍是有限值。
- daemon 已停：Unix socket 與 loopback TCP 的連線立即被拒。連線被關閉：立即回 `EMPTY_RESPONSE`（真實執行檔測試通過）。
- 自動啟動重送只在「連線階段失敗且未送出」時發生，不會重送 `file.pull`。
- 一個變慢的地方：630 秒同時套用在 TCP connect。見 V053-39a5ea6-5（Low）。

### 實跑命令與最後一行

全部經 `light-slot`，PATH 去掉 `/mnt/*`，`CARGO_TARGET_DIR` 為指定目錄。

| 命令 | 結果 |
|---|---|
| `cargo test -p sw-core --features test-fakes --test file_transfer_engine --test file_pull_idle_mem --test file_transfer_session -- --nocapture` | 三個執行檔都通過（1 passed／65 passed／26 passed）；最後一行 `test result: ok. 26 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.49s`。P7 印出 `timeout600=12322892 timeout30=12322332` |
| `cargo test -p sw-cli --features test-fakes --test file_pull_wait` | `test result: ok. 6 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 6.00s` |
| `python3 -m tools.contracts check` | `ok:true`、`findings:[]` |
| `python3 scripts/rust/check_cfg_boundary.py` | rc=0 |
| `python3 -m pytest -q tests/test_contracts_catalog.py tests/test_rust_contract_coverage.py` | `2 failed, 231 passed, 2 warnings in 132.70s (0:02:12)`；失敗的就是實作者 SPEC-GAP 4 那兩支，訊息為 `缺少 Python 節點或裁決例外：['bc:BC-46']` |

突變實驗在 `git archive HEAD` 匯出到 `/tmp` 的副本上做（另用子目錄當 target），沒有改工作樹，做完已刪除：

| 突變 | 結果 |
|---|---|
| `file_transfer.rs` 還原成 e38a45a5 | 引擎 6 紅（P1 兩支、P2c、P3、新 P4、P5 取消），記憶體測試 1 紅。實作者的先紅主張屬實。 |
| `PullProgress` 多留兩份收到的全文 | 記憶體測試照樣通過，峰值逐位元組相同（12322892／12322332）。 |
| 再加一次 20 MiB 預留 | 峰值變成 25587431／25586871，測試仍通過。 |
| 本體內任何行都算進展；或不看標記 | 引擎測試不轉紅而是卡住，第一個跑滿 `light-slot` 的 10 分鐘上限，第二個我在約 5 分鐘時手動終止。 |

- 本次 diff 沒有新增或修改 Python 測試檔。
- 沒有實跑：sw-core、sw-daemon、sw-cli 整包；`cargo check --target x86_64-pc-windows-gnu`；`policy_check`；實作者說的 26 個 Python 檔其餘部分；`event_lifecycle::shutdown_aborts_long_handler_within_budget` 的負載重現。
- 測試時間超出 15 分鐘上限：正常執行約 4 分鐘，另外約 15 分鐘耗在上面那兩次卡住的突變。
- 審查結束時工作樹乾淨，仍在 39a5ea6c。

### Findings

**V053-39a5ea6-1 [Medium] `crates/sw-core/src/file_transfer.rs:480-513`（`collect_until_prompt`）— 接收階段沒有任何總上限。**
- 失敗情境 (a)：115200 鮑率下執行 `serialwrap file pull --selector COM0 --remote /dev/zero`。
  - 預期（修正前，也是 P7「記憶體上限不因傳輸時間變長而增加」）：30 秒回 `TRANSFER_TIMEOUT`，緩衝至多約 N × 11,520 字元。
  - 實際：每 250 ms 都有進展，`idle_left` 一直被重設，迴圈沒有出口。`acc` 以約 11.5 KB/s 成長（約 40 MB/小時，鮑率越高越快）。
  - CLI 在 600 秒收到 internal timeout 後離開，但傳輸仍占著前景槽：該 session 之後的命令一律 `SESSION_BUSY`，交接的 admission ticket 不釋放，daemon 更新被擋，直到有人 `device release` 或 recover。
- 失敗情境 (b)：pull 停在兩個標記之間，板端有背景程式每 N 秒內印一行 `deadbeef`。結果同樣永不逾時；修正前 30 秒結束。
- 修法：請編排者二選一。
  1. 接收階段加總上限：以同一套片段累計，累計達 `FILE_TRANSFER_REPLY_TIMEOUT_S`（600 秒，此時呼叫端已收到 internal timeout）就回 `Ok(None)`，也就是 `TRANSFER_TIMEOUT`。緩衝上限回到「固定秒數 × 鮑率」的形式。代價是超過 600 秒的 pull 不再「在背景做完」，BC-46 與文件要同步改。
  2. 明文裁決為已知限制，並把 P7 的規則文字改成只適用有限來源。
- 選 1 時要補兩支假時鐘測試：不會結束的 base64 來源、停住後週期性出現形如 base64 的行。

**V053-39a5ea6-2 [Medium] `crates/sw-core/tests/file_pull_idle_mem.rs:126-142` — P7 這一列的測試擋不住 P7 被破壞。**
- 測試只比較 timeout 30 與 600 兩次的峰值（`idle_peak <= long_peak`），兩次跑的是同一份程式，沒有對照修正前的數字。
- 量到的峰值由替身自己產生 pull 輸出時的配置決定（`fake_shell.rs:413` 的 `Vec<char>`）。修正前在 30 秒就中止、只收到約 345 KB 的那次，峰值一樣是 12,322,332。
- 失敗情境：引擎多留兩份全文，或多配置 20 MiB，預期這支轉紅，實際通過（見上表）。
- 產品碼本身沒有問題：`feed` 與 `looks_like_base64` 確實不配置記憶體。
- 修法：
  1. 把替身產生輸出的配置移到量測區間之外（先準備好再進 `measure_peak`）。
  2. 對一個釘住的絕對上限斷言，數字取自在 e38a45a5 以 timeout 600 量到的引擎峰值，註明來源 commit。
  3. 用「`PullProgress` 多留一份」的突變確認會轉紅。

**V053-39a5ea6-3 [Low] `crates/sw-core/tests/support/fake_shell.rs:550` — 替身沒有等待次數的安全網。** 讓進展判定變寬的回歸不會轉紅而是卡住（上表最後一列）。修法：`wait_calls` 超過合理上限時 panic，並印出目前的虛擬時間與最後一筆 cmd_id。

**V053-39a5ea6-4 [Low] 判定規則的細節沒有測試。** 以閱讀判定，沒有跑突變：`bc46_*` 沒有任何一支餵「本體內全英數但長度不是 4 的倍數」「`=` 在中間或超過 2 個」「結束標記之後形如 base64 的行」「強制搬走的無換行片段」。修法：給 `looks_like_base64` 與 `PullProgress::feed` 補表格式單元測試。

**V053-39a5ea6-5 [Low] `crates/sw-cli/src/commands/rpc_cmds.rs:242` 與 `client.rs:376` — 630 秒也套用在 TCP connect。** `--socket tcp://<不回應的非 loopback 主機>:48700 file pull` 原本 5 秒回 `TIMEOUT`，現在要等到作業系統放棄連線（有限，但遠超過 5 秒）。修法：connect 沿用 `DEFAULT_RPC_TIMEOUT_S`，630 秒只給送出之後的等待。

**V053-39a5ea6-6 [Low] `crates/sw-cli/tests/file_pull_wait.rs:145,156` — 以實時上限 `elapsed < 5 s` 當判定。** `TIMEOUT` 與 `EMPTY_RESPONSE` 兩個錯誤碼已足以證明行為；主機飽和時這兩行可能假紅。修法：上限改成安全網等級（例如 30 秒）。

**V053-39a5ea6-7 [Low] `changelog.d/441-file-pull-idle-timeout.md:11` — 文件不一致。** changelog 寫可用 `device release` 或 `session clear` 中止；BC-46 與設計文件只寫 `device release`，`session clear` 沒有測試。修法：補一支 clear 的 session 測試，或把 changelog 改成與 BC-46 一致。

## 既有碼待辦（不計入結論）

- V053-cad432f-1（Low）仍在，見 A。
- 待編排者於整合時登記：
  - BC-46 進 `tests/test_contracts_catalog.py` 的 BC 清單與 `contracts/coverage_map.yaml`；在那之前上表兩支 Python 測試在 HEAD 是紅的。
  - 新增的 Rust 節點登記 L1。
  - `contracts/cli_schema.json` 的 `x-timeouts.known_gap_methods` 仍記 `file.pull` 為 5 秒，與 Rust CLI 的 630 秒不同，需決定是否加註。
- 實作者回報 `event_lifecycle::shutdown_aborts_long_handler_within_budget` 在高負載下 HEAD 紅過 2 次、base 沒有重現。本輪 diff 沒有碰 event 引擎或停機路徑；我沒有重跑，請在 host 基線確認。
- a5598724、c15b1a9c 兩個中間 commit 的 `check_cfg_boundary` 是紅的（實作者自述，eeb285c9 修好）；HEAD 為 rc=0。

## 對裁決的異議（不計入結論）

無。

結論：需修正