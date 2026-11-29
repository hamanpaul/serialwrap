> 審查者：codex gpt-6.1-terra xhigh（擁有者 2026-11-23 指定）

## A 前輪 finding 核對

兩份前輪材料都使用 `V051-4d3e7e1-1`，但分別指文件措辭與 passthrough 重試預算；下表分開標示。

| 編號 | 原嚴重度 | 狀態 | 累計未修輪數 | 說明 |
|---|---|---|---:|---|
| V051-0114db9-1 | High | 已修 `5a1ccd16` | 0 | 本輪未改動相關測試。 |
| V051-0114db9-2 | High | 已修 `ffb161ef` | 0 | 本輪未改動相關實作。 |
| V051-0114db9-3 | High | 依裁決不處理 | 3 | 附前提 PASS 依修訂裁決結案。 |
| V051-0114db9-4 | Medium | 已修 `35a14e79` | 0 | 本輪未改動身分解析。 |
| V051-0114db9-5 | Medium | 已修 `35a14e79` | 0 | 取樣條件修正保留；恢復來源依修訂裁決處理。 |
| V051-0114db9-6 | Medium | 已修 `35a14e79` | 0 | 本輪未改動相關產品碼。 |
| V051-0114db9-7 | Medium | 已修 `35a14e79` | 0 | reconnect 清理路徑保留。 |
| V051-35a14e7-1 | High | 已修 `5a1ccd16` | 0 | 本輪未改動 bind 結算及其既有測試。 |
| V051-35a14e7-2 | Medium | 已修 `5a1ccd16` | 0 | 快照時間計算及受控測試保留。 |
| V051-35a14e7-3 | High | 已修 `5a1ccd16` | 0 | 本輪未改動指定錯誤、shutdown 與 RPC 測試。 |
| V051-35a14e7-4 | High | 依裁決不處理 | 2 | 人工 attach 判非 PASS 的要求已由修訂裁決取消。 |
| V051-5a1ccd1-1 | High | 依裁決不處理 | 0 | 修訂裁決接受無法驗證恢復來源的限制，標註保留。 |
| V051-4d3e7e1-1（文件） | Low | 未修 | 1 | 本輪未修改文件；但經核對 `4d3e7e1b` 原始檔與目前檔案，[兩處標註](docs/regression-plugin.md:80)均**沒有**反斜線，前輪描述與實際檔案不符。 |
| V051-4d3e7e1-1（passthrough） | High | 已修 `d291fd6f` | 0 | 靜默轉 READY 時呼叫共用重置函式，新增測試涵蓋再次斷線後重試。修前證據的追溯缺口另列 B。 |

## C 完整性核對

| 項目 | 狀態 | 證據 |
|---|---|---|
| passthrough READY 使用共用 reprobe 重置 | 完成 `d291fd6f` | [session_core.rs](crates/sw-core/src/session_core.rs:6680) 呼叫 `reset_reprobe_progress()`。 |
| 第十次重試成功、靜默 READY 後再次斷線的回歸測試 | 完成 `d291fd6f` | [測試](crates/sw-core/tests/reattach_retry_i300.rs:194)涵蓋九次失敗、第十次成功、再次讀取錯誤與 NotFound，並斷言再次排出開埠。自行定向執行整個測試檔：**14 passed**。 |
| 先紅後綠，且修前 log 同時記錄命令、HEAD、產品與測試檔 SHA-256 | **部分完成** | 紅燈與綠燈均有，但[修前紅燈 log](~/.cache/serialwrap-cargo/v051-i300/evidence/i300-f4-red.log:1)缺產品檔 SHA-256。實作者回報未將此缺口列入 SPEC-GAPS。 |
| 不放寬既有斷言、不刪除或改名既有測試 | 完成 `d291fd6f` | diff 只新增測試；鎖檔新增三筆、無刪除。 |
| 不動 F4、bind、拔除交錯及其他已完成範圍 | 完成 `d291fd6f` | 本輪只改產品碼一行、新增測試、鎖節點及 changelog fragment。 |
| finding 對照與可追溯的驗收回報 | 完成 `d291fd6f` | 實作者回報列出 finding 與 commit；綠燈 log 的產品及測試檔雜湊與該 commit 一致。修前證據缺口見 B。 |

## B 新發現

1. **V051-d291fd6-1 [High]** [修前紅燈 log](~/.cache/serialwrap-cargo/v051-i300/evidence/i300-f4-red.log:1) — 修前紅燈沒有在同一份 log 記錄產品檔 SHA-256。log 雖記錄 `HEAD=4d3e7e1b`、測試檔雜湊及預期失敗，但測試是在另一工作樹的未提交修改狀態下執行，僅有 HEAD 無法證明當時編譯的產品檔與該 commit 相同。實作者回報宣稱紅綠 log 均記錄兩個雜湊，與實際紅燈 log 不符，也未列 SPEC-GAP。  
   **修法：**以 `4d3e7e1b` 的產品碼及本次新增測試重新取得紅燈，在同一份 log 記錄執行命令、HEAD、產品檔與測試檔 SHA-256，並確認修後測試轉綠；若無法重建，明列 SPEC-GAP 及原因交編排者裁決。

## 既有碼待辦（不計入結論）

前輪提及的 sw-daemon 全量測試失敗，本輪未重跑，無法確認目前狀態。F4 實機驗證仍為 **BLOCKED-OWNER**；新增節點的 Windows 原生收集尚未執行。

## 對裁決的異議（不計入結論）

無。

本輪未執行完整 pytest、Docker、bundle、Windows 原生或實機測試。工作樹保持乾淨。

結論：需修正