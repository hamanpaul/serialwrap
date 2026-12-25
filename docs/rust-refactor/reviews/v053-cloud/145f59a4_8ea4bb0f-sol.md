> 審查者：claude-fable-5-2（pi API，擁有者 2026-12-25 指定）

> 審查者：claude-fable-5-2（pi API，擁有者 2026-12-25 指定）；增量補審 145f59a4..8ea4bb0f（b875cbf0、8ea4bb0f）；工作樹未修改，沒有殘留的 throwaway daemon。

## A 前輪 finding 核對

| 編號 | 原嚴重度 | 狀態 | 累計未修輪數 | 說明 |
|---|---|---|---|---|
| V053-fbf0baa-1 | Medium | 已修 1aa9778c（本輪 8ea4bb0f 改採裁決 (a)） | 0 | 主流程不再另建哨兵。原哨兵跟著保留者一起保留，READY 的 session 不會沒有 vtty。 |
| V053-145f59a-1 | Medium | 已修 8ea4bb0f（邊界由 b875cbf0 補） | 0 | 沒採前輪建議的 `!c.internal` 過濾，改成讓 internal 哨兵恆為 primary，`console_list_request` 本來就排除 primary（`lease_p6.rs:1259`）。internal 只在 `register_sentinel` 建立，而且一定同時設成 primary（`console.rs:2235`）；release 時只要有保留者就留下哨兵（`console.rs:2267-2269`）。真 daemon 實測：收回後等 2.5 秒再 `console_list`，`primary` 仍在、路徑不變。 |
| V053-145f59a-2 | Medium | 已修 8ea4bb0f（邊界由 b875cbf0 補） | 0 | primary 是 internal 哨兵，hub 回收不會動它（`console.rs:2073`），保留者被關掉後 vtty 仍指向存在的 PTY。真 daemon 的 e2e `i329_daemon_retained_console_killed_after_reclaim_leaves_live_vtty` 通過；邊界流程另以實驗確認。 |
| V053-fbf0baa-2～5 | Low | 未修 | 2 | 本輪沒有動 `minicom_router.sh` 與 `lease_p6.rs` 的 RELEASED 分支；已列低優先待辦，不重列。 |

## B 新發現

### 補審四點

1. **V053-145f59a-1、-2 已消失。** 見上表；兩種情形（過 2 秒 grace 的 `console-list`、保留者被關掉）在主流程與邊界流程都實測過。
2. **全部沒人開著時與今天相同，沒有殘留 fd。**
   - release 當下沒人開：`release_retain_set` 回空集合（`console.rs:2264-2266`），走原本的 `ConsoleCloseAll`。實測 release 回應的鍵是 `ok, session, closed_consoles, aborted_cmd`，RELEASED 時 vtty 為 null、`console_count` 為 0，attach 回應的鍵是 `ok, session`；daemon 的 PTY fd 由 5 降到 2，收回後回到 5。
   - RELEASED 期間全部離開再 attach：B 關掉 0.8 秒後被回收；attach 時舊哨兵關閉、建新哨兵，`console_list` 只有 `primary`，PTY fd 回到 5。core 測試 `l6_all_leave_while_released_then_attach_same_as_today` 另外斷言回應與基線逐位元組相同。
   - 一個觀察（不列 finding）：B 離開後到 attach 之前，`session list` 仍顯示哨兵的路徑、`console_count` 為 1；每個 RELEASED session 最多留一個 PTY，attach 或停止 daemon 時關閉。這是裁決 (a) 的直接結果，文件寫的「照一般回收規則」也相符。
3. **哨兵先被 `console-detach` 的邊界與 clear／recover 都正確。**
   - 邊界實測：release 保留 1 個；收回時另建 internal 哨兵並接手 primary 與 vtty；2.5 秒後 `console_list` 兩列都在；B 被關掉後 vtty 仍有效，fd 回到 5。
   - clear／recover：`register_sentinel` 在 `release_reclaim` 為假時照舊丟棄新哨兵（`console.rs:2216`）。`l8_clear_with_preserved_non_internal_console_still_discards_sentinel` 通過，實驗裡收回後再 `session clear` 也正常。
4. **文件與主流程一致，邊界情況有三份沒寫到**，見 V053-8ea4bb0-1（Low）。

### 審查清單（只看本輪修正的影響）

1. **L3：未發現。** 本輪沒動閘門、屏障與 lane。哨兵多保留一個也在同一道閘門後（`console.rs:1559`）；收回時若全部關閉，舊哨兵已從紀錄移除，在途輸入因 client 不存在而丟棄。
2. **L2：未發現。** `close_all_except` 仍只寫旗標不等待（`hub.rs:270-281`）；`l2_release_completes_while_console_hub_stalled` 在保留 2 個的情況下通過。
3. **L1、L6：未發現。** 新規則只會多保留 internal 哨兵，不會多關任何 console。掃描過期時多留的哨兵在 attach 依最新判定關閉（`console.rs:2334-2348`）。
4. **L5：未發現。** 操作權仍只交還原 owner 的 console（`lease_p6.rs:1124-1134`）；`self_heal` 只給有人開著的 primary（`lease_p6.rs:616`），與一般 session 相同。
5. **L10：本輪沒改 router。** router 只監看自己 attach 的路徑，不受 primary 換手影響。

### 實跑的命令與最後一行

全部經 `light-slot`，PATH 去掉 `/mnt/*`，TMPDIR 為 `mktemp -d /tmp/sw.XXXXXX`（已刪除）。

| 命令 | 結果 |
|---|---|
| `cargo test -p sw-core --features test-fakes --test i329_release_keeps_pty --test i329_hub_keep --test session_core_console` | 27、8、37 passed，0 failed |
| `cargo test -p sw-daemon --features test-fakes --test i329_release_keeps_pty_daemon --test i329_release_keeps_pty_rig --test i354_console_close_before_adopt` | 3、4、2 passed，0 failed |
| `cargo test -p sw-core --features test-fakes --test drain_release --test handoff --test session_manager` | 221、6、152 passed，0 failed |
| `cargo test -p sw-core --features test-fakes --test custody --test i355_orphan_input --test drain_release_e2e` | 76、50、15 passed，0 failed |
| `cargo test -p sw-daemon --features test-fakes --test dispatch --test rpc_console --test c1_console_scan_rpc` | 250（1 ignored）、55、4 passed，0 failed |
| `python3 -B -m pytest -p no:cacheprovider -q tests/contract_blackbox/slice22/test_console_pty.py tests/contract_blackbox/test_s24_device_handoff.py` | `38 passed in 82.10s (0:01:22)` |
| `python3 -B -m pytest -p no:cacheprovider -q tests/test_contracts_skill_section.py tests/test_p1oc_docs.py` | `15 passed in 2.24s` |
| `python3 -B -m pytest -p no:cacheprovider -q tests/test_skill_cmd.py tests/test_rust_readme_trust_scope.py` | `5 passed, 1 xfailed in 0.70s` |
| `python3 -B -m tools.contracts check` | `ok: true`、`findings: []` |
| `openspec validate --all --strict` | `Totals: 27 passed, 0 failed (27 items)` |

- **本輪修改的兩支 Python 黑箱測試已實跑**，結果是上表的 38 passed。daemon 用上述 `cargo test` 在 HEAD 8ea4bb0f 建出的 debug 執行檔（帶 `test-fakes`）；CLI 用同目錄 05:06 建的 debug 執行檔，早於本輪兩個 commit。本輪沒有改 CLI 的程式，但這不是同一個 commit 的建置。
- **臨時實驗**：腳本放在工作樹外的 TMPDIR，借用 `p8_fixtures.SwEnv` 與 `ShellTarget` 起隔離的 throwaway daemon，共三次（沒人開的基線、RELEASED 期間全部離開、哨兵先被 detach），結果寫在上面。
- **紅燈沒有實跑**，只以讀碼確認：在 145f59a4，release 會關掉沒人開的哨兵，新測試的 `closed_consoles == 0` 與「哨兵沿用」斷言必紅；邊界測試的 `console_list` 會清掉非 primary 的新哨兵，「不得被清掉」必紅。
- **沒有跑**：sw-core、sw-daemon 整包；`SERIALWRAP_TEST_SETTLE_DELAY_MS` 各設定；Windows 交叉編譯；`policy_check`；`regen_lock.py --check`；router 的 pytest（本輪沒改）。

### Finding

**V053-8ea4bb0-1 [Low]** `changelog.d/329-release-keeps-pty.md:11`、`README.md:177`／`:417`、`sw_core/assets/skill/SKILL.md:82`、`openspec/specs/device-handoff/spec.md:102-106` — 這幾處把「收回後 vtty 與 release 前相同、不建新的 console」寫成無條件，哨兵在 release 前已被 `console-detach` 的情況不成立。
- **實測**：release 前 vtty 是 B 的 `/dev/pts/18`，收回後變成新哨兵的 `/dev/pts/17`，`console_list` 多一列 `primary`。B 的路徑仍有效，功能不受影響。
- `docs/serialwrap-spec.md:216` 與 openspec 的 Requirement 本文已寫明這個例外。
- **修法**：changelog「收回」條、README 兩種語言、SKILL 第 3 步各補一句「release 前 primary 已被 `console-detach` 移除時，收回另建 primary console 並由它接手 vtty」；openspec 的 Scenario「attach 沿用保留的 console」在 WHEN 補上「其中包含 internal primary console」。

## 既有碼待辦（不計入結論）

- 「已釋出」「已收回」兩行說明也會寫進沒人開的哨兵 PTY，之後開它的人會讀到過期的說明。只影響顯示，前輪已列。
- clear／recover 時哨兵先前已被 `console-detach`，READY 的 session 仍沒有 internal 哨兵（依 L8 不改，有測試鎖住）。
- 「RELEASED 期間全部離開後 attach，舊哨兵的 fd 確實關閉」目前只有 core 層斷言 `ConsoleClose`，沒有 rig 或 daemon 層的測試；本次以實驗確認 fd 回到基線。
- 前輪列的四項沒有變動：黑箱測試靠時序、登入探測期間打的字、`console_scan` 不比較 `taken_at`、router 以 1 秒輪詢。
- BC-39 的契約登記與 L1 鎖仍照前幾輪的安排留到整合時處理。

## 對裁決的異議（不計入結論）

無。

結論：可放行