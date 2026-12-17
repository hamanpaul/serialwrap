## A 前輪 finding 核對

| 編號 | 原嚴重度 | 狀態 | 累計未修輪數 | 說明 |
|---|---|---|---|---|
| STAGE3-4e6c805-1 | Medium | 已修 e67e2da2 | 0 | 平台分支斷言仍保留；POSIX 核對三個短根，Windows 核對實際建立的根，未增加 SKIP 或修改 marker。 |

## B 新發現

1. **STAGE3-fbb805e-1 [High]** [tools/stage3/ab_diff.py:2259](tools/stage3/ab_diff.py:2259) — **roots 異常會遮蔽無關的產品差異。**  
   `6a238001` 對所有 `argv`／`value` 差異一律設定 `verified=False`，未判斷是否涉及路徑替換。實測同一個 `session list` 呼叫，A 回傳 `COM0.state="READY"`、B 回傳 `"DETACHED"`：labels 相同時判 `FAIL`；只將 B 的 root label 從 `basetemp` 改成 `iso-0`，相同狀態差異便改判 `INFRA_ERROR`。這不是根路徑差異，應保留產品 FAIL。  
   **確切修法：**只取消確實受不可信根替換影響的差異之核實狀態；保留無關欄位及命令差異的原判，補上「roots 異常與獨立產品差異並存」的回歸測試。

2. **STAGE3-fbb805e-2 [Medium]** [tests/resource_report_plugin.py:297](tests/resource_report_plugin.py:297) — **外層 session 覆寫 roots 檔，遺失子 pytest 的登記。**  
   `27a5a7db` 只讀本行程登記表，再以 `"wb"` 覆寫共用檔。既有 `bb_l15.run_nodeid_in_pidns()` 會把 roots 環境變數傳入子 pytest。最小巢狀 pytest 實測：子 session 寫出 `iso-0`、`iso-1`，外層結束後只剩外層 `basetemp`。因此實際執行測試的子行程根無法替換；兩側僅有子暫存路徑不同的觀測，實測會在完整性皆為真時誤判產品 `FAIL`。  
   **確切修法：**讓子 session 寫獨立 roots 檔，由外層按穩定順序合併、去重並處理 label 碰撞，同時保留子 session 的 basetemp；新增跨行程回歸測試，確認外層結束後根仍完整且相同觀測可比較。

已逐一核對四個 commit。定向測試三檔 **444 passed，160.13 秒**；使用 `--noconftest` 避開 production live guard，另有上述最小反例實測。未實跑原生 Windows 或 pid namespace。未修改版本庫檔案，工作樹乾淨。

## 既有碼待辦（不計入結論）

無。

## 對裁決的異議（不計入結論）

無。

結論：需修正