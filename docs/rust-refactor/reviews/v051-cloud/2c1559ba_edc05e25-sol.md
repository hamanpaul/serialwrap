> 審查者：codex gpt-6.1-terra xhigh（擁有者 2026-11-23 指定）

## A 前輪 finding 核對

| 編號 | 原嚴重度 | 狀態 | 累計未修輪數 | 說明 |
|---|---|---|---:|---|
| V051-93a61b8-1 | High | 已修 `edc05e25` | 0 | 先依原始 CR／LF 切出目前行，再清理控制字元；初次取樣與 idle 期間的回歸均已涵蓋。 |
| V051-93a61b8-2 | High | 已修 `2c1559ba` | 0 | 前輪已結案；本輪修正未改動該接線與測試。 |
| V051-93a61b8-3 | Medium | 已修 `edc05e25`，證據另附 | 0 | 原始 `2dc56e8c` 的[紅燈紀錄](<~/.cache/serialwrap-cargo/v051-i268/i268-evidence/red-visible-prompt-baseline-confirmed.log>)含命令、HEAD、產品與測試 SHA256；產品 SHA 與該 commit 相符，測試內容與最終版可見 prompt 測試相同。 |
| V051-2c1559b-1 | High | 已修 `edc05e25` | 0 | [初次取樣](<~/.cache/serialwrap-cargo/v051-i268/i268-evidence/red-control-initial-final-tests.log>)與 [idle 等待](<~/.cache/serialwrap-cargo/v051-i268/i268-evidence/red-control-idle-final-tests.log>)紅燈均可追溯到 `2c1559ba` 產品碼與最終測試檔；最終版定向測試通過。 |
| V051-2c1559b-2 | High | 已修 `edc05e25`，證據另附 | 0 | 同 V051-93a61b8-3；原始產品檔及測試檔雜湊已核對，失敗輸出為 `CREDENTIALS_UNRESOLVED` 對預期 `Ready`。 |

## C 完整性核對

| 項目 | 狀態 | 證據 |
|---|---|---|
| 1. 逐項處理 finding，先有紅燈再修 | 完成 `edc05e25` | 上表列出四項處置；控制字元兩條紅燈和原始可見 prompt 紅燈均有可核對雜湊。 |
| 2. 保留既有測試與斷言、不擴大範圍 | 完成 `edc05e25` | diff 僅改一個產品 helper、既有測試的案例與等價彙總斷言，以及 changelog；未刪除或改名測試。 |
| 3. finding 對照及可追溯驗收回報 | 完成 `edc05e25` | 實作者回報逐項列出處置、commit 與證據；最終測試紀錄記載 HEAD 和產品、測試 SHA256。 |
| 4. 行界修正、初次及 idle 三類案例；原始起點紅燈 | 完成 `edc05e25` | [產品碼](crates/sw-core/src/login_fsm.rs:805)依原始行界切分；[初次案例](crates/sw-core/tests/login_fsm_full.rs:666)與 [idle 案例](crates/sw-core/tests/login_fsm_full.rs:790)涵蓋 backspace、delete 和 ANSI。原始紅燈見 A。 |
| 5. 不動既有計畫選擇、接線與 BC-19 登錄 | 完成 `edc05e25` | `2c1559ba..edc05e25` 僅有一個 commit，未改動上述範圍。 |

本次獨立執行 `login_fsm_full` 的 `bc19_missing_unlock` 定向測試：**5 passed**。未執行完整 pytest、Docker／bundle、Windows 原生或實機測試；工作樹保持乾淨。

## B 新發現

NO FINDINGS

## 既有碼待辦（不計入結論）

無。

## 對裁決的異議（不計入結論）

無。

結論：可放行