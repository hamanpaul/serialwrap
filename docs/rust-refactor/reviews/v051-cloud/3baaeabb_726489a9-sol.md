> 審查者：codex gpt-6.1-terra xhigh（擁有者 2026-11-23 指定）

## A 前輪 finding 核對

| 編號 | 原嚴重度 | 狀態 | 累計未修輪數 | 說明 |
|---|---|---|---:|---|
| V051-c9524fd-1 | High | 已修 `9d03b1e6` | 0 | 沿用前輪核對；本輪同步屏障仍有缺口，見 B。 |
| V051-c9524fd-2 | High | 已修 `bb1918ce` | 0 | 沿用前輪對 nonce FSM 與重試清理斷言的核對。 |
| V051-c9524fd-3 | High | 已修 `9d03b1e6` | 0 | 沿用前輪對修前紅燈及雜湊的核對。 |
| V051-bb1918c-1 | High | 已修 `9d03b1e6` | 0 | TCP 換人及 flash 入口案例已加入；本輪同步屏障仍有缺口，見 B。 |
| V051-bb1918c-2 | High | 已修 `9d03b1e6` | 0 | 沿用前輪對初次保留案例修前紅燈的核對。 |
| V051-bb1918c-3 | High | 已修 `9d03b1e6` | 0 | 沿用前輪對 D6 重試歷程與清理斷言的核對。 |
| V051-bb1918c-4 | High | 依裁決不處理 | 0 | 兩個注入式前置依裁決保留；`3baaeabb` 加入指定註解。 |
| V051-9d03b1e-1 | High | 未修 | 2 | actor 屏障已加入，但 pump 計數相等仍不保證 actor 的後續工作已結算；見 B。 |
| V051-9d03b1e-2 | High | 已修 `3baaeabb` | 0 | 前輪已核對可追溯日誌；本輪 `726489a9` 的完整 crate 日誌亦記有 HEAD、乾淨狀態及相符雜湊。 |
| V051-3baaeab-1 | High | 未修 | 1 | 新的 data-lane 屏障只涵蓋同步 effects，未涵蓋 `HumanTxCompleted` 觸發的後續工作；見 B。 |

## C 完整性核對

| 項目 | 狀態 | 證據 |
|---|---|---|
| 逐項處理 finding，提供紅燈或反例 | 部分完成 | [部分 byte 突變日誌](<~/.cache/serialwrap-cargo/v051-i227/evidence/i227-f2/delayed-partial-byte-leak-mutation-red-v2.log>)為 `0 passed / 1 failed`；但其未涵蓋 B 的完成回報交錯，回報未列此缺口為 SPEC-GAP。 |
| 保留既有斷言與 nodeid，不擴大範圍 | 完成 `726489a9` | 本輪單一 commit 的 diff 未見刪除既有測試、改名或削弱既有斷言。 |
| finding 對照及可追溯驗收回報 | 完成 `726489a9` | 實作者回報逐項列出處置與 SHA；完整 crate 日誌中的十個檔案雜湊與本次 checkout 相符。 |
| 兩個 B 類節點依裁決保留注入並註解 | 完成 `3baaeabb` | 該 commit 對兩節點只增加指定註解。 |
| TCP 換人期間逐段驗證零 human TX，提供部分洩漏紅燈 | 部分完成 | 已記錄邊界、確認輸入入列並提供突變紅燈；後續 actor 工作仍可能越過最後檢查，見 B。 |
| 最終 commit 上重跑兩個完整 crate，留下可追溯日誌 | 完成 `726489a9` | [日誌](<~/.cache/serialwrap-cargo/v051-i227/evidence/i227-f2/full-crates-configured-final-726489a9.log>)記錄兩個命令、HEAD、空工作樹狀態、雜湊及結果：`sw-core` 1,912 passed、1 ignored；`sw-daemon` 465 passed、8 ignored。實作者已揭露突變先於完整重跑的流程偏差，待編排者判定。 |
| 僅處理本項，`minicom_router.sh` 留給 i227-i2 | 完成 `726489a9` | 本輪 diff 未修改該檔。 |

本次自行定向重跑 TCP 換人節點：**1 passed**。未重跑完整 crate、pytest、Docker、bundle、Windows 原生或實體 UART；工作樹維持乾淨。

## B 新發現

**V051-726489a-1 [High]** [login_retention_rpc.rs:212](crates/sw-daemon/tests/login_retention_rpc.rs:212) — pump 計數相等不能證明本段輸入的所有後續 TX 已結算，零 human TX 驗收仍可能漏報。

具體交錯：B 的輸入被 TCP 拆成多個事件；假設回歸使第一筆被送入 pump，但被 writer 拒絕而沒有 TX，後續輸入則排入 actor 的 human backlog。pump 在送出 `HumanTxCompleted` **之前**先增加 `completed`（[human_tx.rs:260](crates/sw-core/src/human_console/human_tx.rs:260)）。此時 data-lane 屏障可以已返回，`submitted == completed` 也成立，但 actor 尚未處理完成事件；處理後才會呼叫 `pump_lane` 排出 backlog（[console.rs:452](crates/sw-core/src/session_core/console.rs:452)）。

如果後續工作的錯誤路徑在最後一次零 TX 斷言之後、nonce 完成之前洩漏部分 byte，並保留完整 B payload 供之後回放，現有後段只比較 B 與 nonce **命令送出**的先後，可能仍通過。這是根據程式順序提出的受控交錯反例；本次未實際重現。已提供的突變紅燈證明其測試排程能抓到部分洩漏，不能排除此交錯。此驗收缺口未列入 SPEC-GAPS，依完整性要求列為 High。

**確切修法：**讓屏障涵蓋 actor 對完成回報的處理，以及該回報衍生的 backlog／writer 工作，直到相關輸入確實結算；在釋放 nonce 回應前再次核對 TX 邊界。加入受控交錯，延後完成回報及其衍生的部分 byte 洩漏，證明測試必定轉紅。

## 既有碼待辦（不計入結論）

- `minicom_router.sh` 的等待失敗與最新診斷屬後續 i227-i2。
- 前輪 workspace 日誌曾有 `rpc_self_test_busy_has_zero_probe_tx` 一次失敗；本輪實作者的 workspace 日誌該節點通過，本次未獨立重現或確認根因。

## 對裁決的異議（不計入結論）

無。

結論：需修正