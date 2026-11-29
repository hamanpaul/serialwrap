> 審查者：codex gpt-6.1-terra xhigh（擁有者 2026-11-23 指定）

## A 前輪 finding 核對

| 編號 | 原嚴重度 | 狀態 | 累計未修輪數 | 說明 |
|---|---|---|---:|---|
| V051-0114db9-1 | High | 已修 `5a1ccd16` | 0 | 本輪未改動相關測試。 |
| V051-0114db9-2 | High | 已修 `ffb161ef` | 0 | 本輪未改動相關實作。 |
| V051-0114db9-3 | High | 依裁決不處理 | 3 | 修訂裁決接受附前提的 PASS，並明定此項結案。 |
| V051-0114db9-4 | Medium | 已修 `35a14e79` | 0 | 本輪未改動身分解析。 |
| V051-0114db9-5 | Medium | 已修 `35a14e79` | 0 | 原取樣條件修正保留；恢復來源依修訂裁決處理。 |
| V051-0114db9-6 | Medium | 已修 `35a14e79` | 0 | 本輪未改動相關產品碼。 |
| V051-0114db9-7 | Medium | 已修 `35a14e79` | 0 | 本輪保留 reconnect 清理路徑。 |
| V051-35a14e7-1 | High | 已修 `5a1ccd16` | 0 | 本輪未改動 bind 結算及其測試。 |
| V051-35a14e7-2 | Medium | 已修 `5a1ccd16` | 0 | 本輪保留快照時間計算及受控測試。 |
| V051-35a14e7-3 | High | 已修 `5a1ccd16` | 0 | 本輪未改動指定錯誤、shutdown 與 RPC 測試。 |
| V051-35a14e7-4 | High | 依裁決不處理 | 2 | 修訂裁決取消人工 attach 必須判非 PASS 的要求，此項結案。 |
| V051-5a1ccd1-1 | High | 依裁決不處理 | 0 | 修訂裁決接受無法驗證恢復來源的限制；`4d3e7e1b` 加入指定標註。 |

依裁決結案的項目保留截至本輪的累計未修輪數，不再計入放行結論。

## C 完整性核對

| 項目 | 狀態 | 證據 |
|---|---|---|
| 不新增 WAL 事件、不修改契約與產品碼 | 完成 `4d3e7e1b` | 起點至 HEAD 只改 F4 case、其測試及文件三個檔案。 |
| 觀察到重試後 READY 時附前提 PASS；未觀察到重試時拒絕 PASS | 完成 `4d3e7e1b` | [F4 case](regression/serialwrap_regression/cases/f04_usb_reattach.py:302)；PASS 的 `reason` 會進入 TestPilot 輸出及報表。 |
| case 與文件說明測試台、lease、無人工介入及 WAL 限制 | 完成 `4d3e7e1b` | [case 說明](regression/serialwrap_regression/cases/f04_usb_reattach.py:380)與 [文件](docs/regression-plugin.md:80)均有記載；文件有下列 Low 措辭問題。 |
| 兩種受控情形及回歸能力 | 完成 `4d3e7e1b` | [測試](tests/test_regression_usb_reattach.py:172)涵蓋標註與未觀察到重試；以 `5a1ccd16` 的 case 程式在記憶體中執行目前測試，標註斷言如預期轉紅。取消的兩項測試未新增。 |
| 定向測試、policy、鎖檢查與新增節點登記 | 完成 `4d3e7e1b` | F4 與 regression 相關測試 **100 passed**；policy **25 pass、0 fail、2 warn**；`regen_lock.py --check` 通過。本輪未新增測試節點。 |
| 保留已完成的 bind、拔除、錯誤、shutdown、RPC 與快照時間工作 | 完成 `4d3e7e1b` | 本輪 diff 未修改這些產品碼或 Rust 測試；快照時間測試保留。 |
| 問題對照、驗收與 commit 回報 | 完成 `4d3e7e1b` | 實作者回報包含對照表、驗收結果及 commit SHA；本輪自行核對 commit 並重跑上述定向驗證。 |

## B 新發現

1. **V051-4d3e7e1-1 [Low]** [regression-plugin.md](docs/regression-plugin.md:80) — 兩處 inline code 把引號寫成 `\"`；Markdown code span 會保留反斜線，因此文件顯示的標註與實際結果不同。將反斜線移除，使文件顯示 `recovery_source: "unverified-exclusive-bench"`。

## 既有碼待辦（不計入結論）

前輪提及 sw-daemon 全量測試的三項失敗；本輪未重跑全量測試，無法確認目前狀態或歸因。

## 對裁決的異議（不計入結論）

無。

未執行完整 pytest、Docker、bundle、Windows 原生或實機測試。F4 實機驗證仍為 BLOCKED-OWNER。工作樹保持乾淨。

結論：可放行