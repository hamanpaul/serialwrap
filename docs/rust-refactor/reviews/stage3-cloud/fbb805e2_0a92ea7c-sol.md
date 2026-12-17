## A 前輪 finding 核對

| 編號 | 原嚴重度 | 狀態 | 累計未修輪數 | 說明 |
|---|---|---|---|---|
| STAGE3-4e6c805-1 | Medium | 已修 e67e2da2 | 0 | 平台分支斷言仍保留，未新增 SKIP 或更改 marker。 |
| STAGE3-fbb805e-1 | High | 未修 | 1 | `390d055e`、`0a92ea7c` 已修原始 `READY`／`DETACHED` 反例，但仍吸收根之外的獨立差異，見下方實測。 |
| STAGE3-fbb805e-2 | Medium | 已修 185a11ab | 0 | 子 session 分檔、外層合併並重新編號；跨行程回歸實跑通過，保留子根及 basetemp。 |

**STAGE3-fbb805e-1 殘留反例：**[tools/stage3/ab_diff.py:1926](tools/stage3/ab_diff.py:1926) 只要任一側 token 帶根槽，便允許整個 token 不同。

A 登記 `basetemp=/tmp/x-a` 及額外的 `iso-0`；B 只登記 `basetemp=/tmp/x-b`。同一呼叫的 `wal_path` 分別回傳 `/tmp/x-a/raw.wal.ndjson`、`/tmp/x-b/raw.mirror.log`。正規化後兩側根槽已同為 `<ROOT:basetemp>`，剩下的是獨立檔名差異；預期應保留產品 **FAIL**，實測卻為 `verified=false`、**INFRA_ERROR**。

確切修法：只忽略不可信的根段，保留尾段及其餘文字的比較；補上「共同 label、額外 label 不一致、尾段不同」的回歸。實作者列出的 SPEC-GAP 尚無裁決，不能視為豁免。

## B 新發現

1. **STAGE3-0a92ea7-1 [Medium]** [tools/stage3/ab_diff.py:80](tools/stage3/ab_diff.py:80) — **含空白的根被截斷，純根差異誤判產品 FAIL。**

   具體輸入：A roots 為 `("basetemp", "/tmp/x-a")`，B roots 為 `("BAD", "/tmp/x b")`；同一呼叫的 `wal_path` 分別為 `/tmp/x-a/log`、`/tmp/x b/log`。B 的 label 不合法，但完整根路徑仍已列入 `listed_root_paths`。

   正規式將 B 路徑截成 `/tmp/x`，把 ` b/log` 當成獨立文字差異。預期純根差異保持未核實、判 **INFRA_ERROR**；實測本輪為 `verified=true`、**FAIL**，相同輸入在 `fbb805e2` 為 **INFRA_ERROR**，確認屬本輪回歸。

   **確切修法：**優先以 roots 文件中完整的根字面值定位根段，支援空白並保留尾段比較；新增 response 與 argv 的含空白根回歸，不猜測未登記路徑。

逐一核對六個 commit。定向測試兩檔 **343 passed**，另完成上述修正前後反例比對。使用 `--noconftest`、停用快取及 bytecode 寫入；未實跑原生 Windows、pid namespace、完整 pytest、Docker 或 bundle。未修改版本庫檔案，工作樹乾淨。

## 既有碼待辦（不計入結論）

無。

## 對裁決的異議（不計入結論）

無。

結論：需修正