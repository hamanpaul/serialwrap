> 審查者：codex gpt-6.1-terra xhigh（擁有者 2026-11-23 指定）

## A 前輪 finding 核對

| 編號 | 原嚴重度 | 狀態 | 累計未修輪數 | 說明 |
|---|---|---|---:|---|
| V051-ecaec38-1 | High | 依裁決不處理 | 0 | 中午裁決排除 ctime／mtime 作為授權指紋；同內容重寫不得再僅因時間戳改變而拒絕。 |
| V051-ecaec38-2 | High | 已修 `f8bb312b` | 0 | Rust daemon 同路徑、相同 endpoint 時略過 YAML 重寫；本輪沒有撤銷該修正。 |
| V051-ecaec38-3 | High | 已修 `290a3fb0` | 0 | 依裁決改為啟動前驗證；監管模式寫回測試通過，但見 B 的證據限制。 |
| V051-f8bb312-1 | High | 已修 `290a3fb0` | 0 | 移除交易 config 快照覆蓋，沿用 daemon 環境檔載入後的環境；定向測試核對升級與回滾的 config 路徑。 |
| V051-f8bb312-2 | High | 已修 `290a3fb0` | 0 | journal 記錄存在狀態；原 config 不存在的失敗回滾及外部新建 config 測試通過。 |
| V051-f8bb312-3 | High | 已修 `290a3fb0` | 0 | 監管模式啟動前驗證，啟動後不再比對 config 指紋；等價寫回測試通過。 |

## C 完整性核對

| 項目 | 狀態 | 證據 |
|---|---|---|
| 四項 finding 的修正及修前紅燈 | 部分完成 | `290a3fb0` 有對應實作和測試；修前 log 的產品碼版本與其中一項交錯紅燈仍有追溯缺口，見 B。 |
| 不刪除、改名既有測試；既有斷言 | 完成 `290a3fb0` | diff 未見既有 nodeid 刪除或改名；ctime 相關期望的改變有中午裁決依據。 |
| 撤回隔離快照、沿用 daemon 有效環境 | 完成 `290a3fb0` | [rollback.rs](crates/sw-cli/src/rollback.rs:4305)；環境檔定向測試通過。 |
| 還原後、啟動前驗證內容、權限與存在狀態 | 完成 `290a3fb0` | [rollback.rs](crates/sw-cli/src/rollback.rs:1037)；不存在及外部新建情境通過。 |
| daemon 啟動後不再驗 config 指紋 | 完成 `290a3fb0` | [rollback.rs](crates/sw-cli/src/rollback.rs:4362)；監管模式等價寫回測試通過。 |
| 指定 L1.5 黑箱 | 部分完成 | 實作者 log 記錄 **1 passed**，但不足以追溯實際執行的產品碼至 `290a3fb0`；見 B。 |
| Windows 鎖檔補登及指定驗收 | 完成 `290a3fb0` | 鎖檔為 add-only；實作者的 Python gate log 記錄 **376 passed、1 warning**。Windows 原生未執行。 |
| A/B 與 Docker remote 交編排者 | 完成 `290a3fb0` | 實作者已說明與本次 config 修正無關並交編排者處理。 |

本次獨立執行 `cargo test -p sw-cli --features test-fakes --test mgmt_update inst4_f9_ -- --test-threads=1`，結果 **4 passed**。未執行完整 pytest、Docker、bundle 或 Windows 原生測試；工作樹維持乾淨。

## B 新發現

**V051-290a3fb-1 [High]** [L1.5 驗收 log](~/.cache/serialwrap-cargo/v051-inst4/inst4-f9-evidence/green-blackbox-l15.log:1) — 指定黑箱的通過結果無法追溯至本次交付的產品碼。log 的 HEAD 是 `f8bb312b`，只列兩個測試檔 hash，沒有產品檔、bundle 執行檔 hash 或產品碼 diff；而 [bundle fixture](tests/contract_blackbox/bb_l15.py:84) 也允許使用外部 bundle。因而無法確認紀錄中的 **1 passed** 執行的是 `290a3fb0` 的實作。這項指定驗收未能完成可追溯核對，實作者的 SPEC-GAPS 未列出。

確切修法：由編排者在允許的 host 環境，以 `290a3fb0` 重新執行指定黑箱；同份紀錄保存 HEAD、產品與測試檔 hash，以及實際使用的 bundle／執行檔識別與 hash。

**V051-290a3fb-2 [Medium]** [修前紅燈 log](~/.cache/serialwrap-cargo/v051-inst4/inst4-f9-evidence/red-inst4-f9.log:38) — 外部新建 config 的修前紅燈發生在**交錯尚未注入**：`config_rewrite_target` 為 `None`。`f8bb312b` 沒有新測試使用的 `restore_config:before_start` hook，因此此紅燈本身不能證明舊實作在外部修改已發生時會違反預期。此外，兩份紅燈 log 沒有產品檔 hash 或產品碼 diff，測試檔 hash 也與最終提交不同，無法完整重建當時執行的產品與測試組合。

確切修法：補可追溯的受控反例：確認外部修改已注入，再記錄修前產品行為；同份 log 保存 HEAD、產品檔及測試檔 hash。若無法重建，應如實列入 SPEC-GAPS 並交編排者裁決。

## 既有碼待辦（不計入結論）

A/B suite 根因、Docker remote 拓樸及起點已有的 install lock timeout，留交編排者處理。

## 對裁決的異議（不計入結論）

無。

結論：需修正