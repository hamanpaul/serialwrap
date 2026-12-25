> 審查者：claude-fable-5-2（pi API，擁有者 2026-12-25 指定）

> 審查者：claude-fable-5-2（pi API，擁有者 2026-12-25 指定）；增量審查 fbf0baa6..145f59a4；工作樹未修改。

## A 前輪 finding 核對

| 編號 | 原嚴重度 | 狀態 | 累計未修輪數 | 說明 |
|---|---|---|---|---|
| V053-fbf0baa-1 | Medium | 已修 1aa9778c（紅燈 015b97e0） | 0 | 採修法 (b)。原重現步驟實測通過：收回後 `console_count` 為 2；B `console-detach` 後 vtty 指向新哨兵，`console_list` 有 `primary`。但修正後仍有兩條路徑讓 READY 的 session 沒有可用的 vtty，另列 V053-145f59a-1、-2。 |
| V053-fbf0baa-2 | Low | 未修 | 1 | 本輪沒有動 `minicom_router.sh`，交 low-backlog。 |
| V053-fbf0baa-3 | Low | 未修 | 1 | 同上。 |
| V053-fbf0baa-4 | Low | 未修 | 1 | 同上。 |
| V053-fbf0baa-5 | Low | 未修 | 1 | 本輪沒有動 `lease_p6.rs` 的 RELEASED 分支，文件也沒有補註。 |

`serialwrap-minicom` 流程下，L4 字面（vtty 與 release 前相同、不建新的 console）仍不成立。這是 L1 與 L4 在「哨兵沒人開」時的規則衝突，實作者已列為 SPEC-GAP 1 待裁決，不列 finding。

## B 新發現

### 審查清單逐點結果（只看本輪修正的影響）

1. **L3：未發現缺口。**
   - 新哨兵在 `ConsoleInputBarrier` 之後才交給 hub。
   - 屏障到達前 core 的閘門仍是 `AwaitBarrier`，任何 console（含新哨兵）的輸入都丟棄並記錄。
   - 本輪沒有動 deferred、lane 與回放。
2. **L2：未發現。**
   - 本輪只改 adopt 之後的哨兵登記，release 路徑沒有變。
3. **L1、L6：發現兩項 Medium，見下。**
   - 新哨兵是「internal 但不是 primary」，這是本輪才有的狀態。
   - hub 的回收有排除 internal，`console_list` 的清理沒有（V053-145f59a-1）。
   - 保留者不經 `console-detach` 離開時，vtty 停在已消失的路徑（V053-145f59a-2）。
4. **L5：未發現。**
   - 收回後 lease 的 owner 仍是原本的 console，由本輪新增的斷言與 daemon 實測（`interactive_session_id` 仍在）確認。
   - `restore_retained_human` 只認原 owner 的 client id。
   - `self_heal` 只給 primary，也就是保留者；新哨兵的按鍵不產生 HumanTx。
5. **L10：本輪沒有改 router 腳本，前輪結論不變。**

### 實跑的命令與最後一行

輕量測試都經 `light-slot`，PATH 去掉 `/mnt/*`，TMPDIR 為 `mktemp -d /tmp/sw.XXXXXX`（結束時已刪除）。

| 命令 | 結果 |
|---|---|
| `cargo test -p sw-core --features test-fakes --test i329_release_keeps_pty --test i329_hub_keep --test session_core_console` | 25、8、37 passed，0 failed |
| `cargo test -p sw-daemon --features test-fakes --test i329_release_keeps_pty_daemon --test i329_release_keeps_pty_rig --test i354_console_close_before_adopt` | 2、4、2 passed，0 failed |
| `python3 -B -m pytest -p no:cacheprovider -q tests/test_contracts_skill_section.py tests/test_p1oc_docs.py` | `15 passed in 2.17s` |
| `python3 -B -m pytest -p no:cacheprovider -q tests/test_skill_cmd.py tests/test_rust_readme_trust_scope.py` | `5 passed, 1 xfailed in 0.36s` |
| `openspec validate --all --strict` | `Totals: 27 passed, 0 failed (27 items)` |
| `python3 -B -m tools.contracts check` | `ok: true`、`findings: []` |

- **本輪沒有新增或修改 Python 測試檔。**
- **臨時實驗**：腳本放在工作樹外的 TMPDIR，借用黑箱 harness（`p8_fixtures.SwEnv`、`ShellTarget`）起隔離的 throwaway daemon。daemon 是上表 `cargo test` 在 HEAD 145f59a4 建出的 debug 執行檔（帶 `test-fakes`），掃描走真 `/proc`。共四次執行，結果寫在各 finding。
- **沒有跑**：sw-core、sw-daemon 整包；`SERIALWRAP_TEST_SETTLE_DELAY_MS` 兩種設定；Windows 交叉編譯；`policy_check`；`check_cfg_boundary.py`；`regen_lock.py --check`；router 的 pytest（本輪沒改）。015b97e0 的紅燈沒有實跑，只以讀碼確認：修正前 `register_sentinel` 在有保留者時一律回 `ConsoleDiscard`，新測試的「不得丟棄」斷言必紅。

### Finding

**V053-145f59a-1 [Medium]** `crates/sw-core/src/session_core/lease_p6.rs:1255-1264`（`console_list_request` 的清理條件）— 收回約 2 秒後下一次 `session console-list`，會把本輪新登記的哨兵當成過期 console 關掉；之後保留者離開，READY 的 session 又沒有 vtty。

- **原因**：清理條件是「不是 primary、已過 2 秒 grace、沒有外部持有者」，沒有排除 internal。修正前 internal 哨兵一定是 primary，所以不會被清；本輪讓它排在保留者之後，就符合清理條件了。`reap_stale_consoles`（`console.rs:2073`）有 `!c.internal`，這裡沒有。
- **實測（真 daemon）**：哨兵沒人開、B 由 `console_attach` 開著。

  | 步驟 | state、vtty、console_count | `console_list` |
  |---|---|---|
  | release 前 | READY、`/dev/pts/17`、2 | `minicom:1`、`primary` |
  | `device attach` 後 READY | READY、`/dev/pts/18`、2 | （未查） |
  | READY 後等 2.2 秒，`console_list` | READY、`/dev/pts/18`、1 | 只剩 `minicom:1` |
  | B `console-detach` | READY、`null`、0 | 空 |

  等 6 秒的結果相同。對照組不呼叫 `console_list`：B 離開後 vtty 是新哨兵、`console_count` 為 1。
- **預期**：依本輪寫進 README、`docs/serialwrap-spec.md:216`、openspec 新 Scenario 與 changelog 的敘述，保留的 console 離開後 vtty 指向新的 primary console，READY 的 session 不會沒有 vtty。
- **測試沒蓋到**：
  - core 測試沒有推進時間，也沒有餵「新哨兵沒人開」的掃描就呼叫 `console_list`。
  - daemon e2e 在 `wait_ready` 之後立刻呼叫 `console_list`，落在 2 秒 grace 內才通過。主機慢到登入超過 2 秒時，這支會在「收回後應登記新的哨兵」紅。
- **修法**：
  - `console_list_request` 的清理條件加上 `!c.internal`，與 `reap_stale_consoles` 一致。
  - 補一支 core 測試：收回後推進超過 `STALE_CONSOLE_GRACE_S`，餵一次只含保留者 vtty 的掃描，呼叫 `ConsoleList`，斷言回應仍有 `primary`、沒有 `ConsoleClose`，保留者 detach 後 vtty 是新哨兵。
  - daemon e2e 在第一次 `console_list` 前等超過 2 秒。

**V053-145f59a-2 [Medium]** `crates/sw-core/src/session_core/console.rs:2051-2054`、`:2063-2099`（`reap_stale_consoles`）— 保留者不經 `console-detach` 離開時（minicom 被關掉或被殺），primary 已轉給新哨兵，但 `session list` 的 vtty 一直停在已消失的路徑。

- **原因**：hub 回收後只有在 RELEASED 閘門未解除時才重算 vtty 快取。收回且屏障到達後閘門是 `Off`，回收掉 primary 不會重算。
- **實測（真 daemon）**：同上流程，收回後直接關掉 B 的 fd，不呼叫 `console-detach`。

  | 時間 | state、vtty、console_count | 路徑是否存在 |
  |---|---|---|
  | 收回後 | READY、`/dev/pts/18`、2 | 存在 |
  | 關 fd 後 10～16 秒 | READY、`/dev/pts/18`、1 | 不存在 |
  | 再呼叫 `console_list` | 只列 `primary`（`/dev/pts/17`），`session list` 的 vtty 仍是 `/dev/pts/18` | 不存在 |

- **預期**：同上，vtty 應指向新的 primary console。照 `session list` 的 vtty 去開 minicom 會得到「找不到檔案」。
- **與 Python 的關係**：Python 的 `session.vtty_path` 也是快取，非 internal 的 primary 被回收後同樣不更新。但那個狀態在 Python 要先手動 detach 哨兵才會出現。本輪的修法讓它成為 `serialwrap-minicom` 加 release／attach 的常態，而且文件寫了相反的行為。
- **測試沒蓋到**：本輪兩支新測試都只走 `console-detach`。
- **修法（擇一，需編排者確認）**：
  - (a) hub 回收或斷線移除的 console 是 primary 時重算 vtty 快取。這會連帶改到 Python 也有的罕見情況，要登記在 BC-39 的說明。
  - (b) 收回時若保留者沒有 internal，讓新哨兵當 primary。這樣 -1、-2 都不會發生，但收回當下 vtty 就換成新哨兵的路徑，文件與 `l4_unheld_sentinel…` 的斷言要跟著改。
  - 兩者都要補測試：保留者的持有者消失、經 hub 掃描回收後，斷言 `session list` 的 vtty 是存在的路徑。

## 既有碼待辦（不計入結論）

- self-test 的 `attached_vtty` 與 `vtty_alive` 看的是 internal 哨兵（`session_core.rs:10486`），不是 `session list` 的 vtty。收回後兩者是不同的路徑；V053-145f59a-2 的情況下 self-test 不會回 `VTTY_STALE`。
- 「已收回」那行說明也會送進新哨兵的 PTY，之後開它的人會讀到一行過時的說明（實作者已列）。
- clear／recover 時哨兵先前已被 `console-detach` 的話，READY 的 session 同樣沒有 internal 哨兵。依 L8 不改，本輪以 `l8_clear_with_preserved_non_internal_console_still_discards_sentinel` 鎖住現況。
- 前輪列的四項沒有變動：黑箱 `test_release_closes_consoles_before_reply` 靠時序、登入探測期間打的字、`console_scan` 不比較 `taken_at`、router 以 1 秒輪詢。

## 對裁決的異議（不計入結論）

無。補充一點供 SPEC-GAP 1 裁決參考：若維持現行 (b)（保留者當 primary），-1、-2 的修補都要做；若改成新哨兵當 primary，兩項一起消失，代價是收回當下 vtty 再換一次。

結論：需修正