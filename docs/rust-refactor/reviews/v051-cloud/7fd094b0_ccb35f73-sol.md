> 審查者：codex gpt-6.1-terra xhigh（擁有者 2026-11-23 指定）

## A 前輪 finding 核對

| 編號 | 原嚴重度 | 狀態 | 累計未修輪數 | 說明 |
|---|---|---|---:|---|
| V051-f603610-1 | High | 已修 `f3932f2b` | 0 | 本輪未改相關測試。 |
| V051-f603610-2 | High | 已修 `f3932f2b` | 0 | 本輪未改相關路徑。 |
| V051-f603610-3 | High | 已修 `646c0456` | 0 | 本輪未改 endpoint 接線。 |
| V051-f603610-4 | High | 已修 `f3932f2b` | 0 | 本輪未改巢狀 mapping 處理。 |
| V051-f603610-5 | High | 已修 `646c0456` | 0 | Windows 原生驗證仍待安排。 |
| V051-f603610-6 | Medium | 已修 `f3932f2b` | 0 | 本輪未改原紅燈證據。 |
| V051-646c045-1 | High | 已修 `f3932f2b` | 0 | 本輪未改 YAML 根結構判定。 |
| V051-646c045-2 | High | 已修 `a0b00f28` | 0 | 本輪未改原列回復情境。 |
| V051-646c045-3 | High | 已修 `f3932f2b` | 0 | 本輪未改選埠接線。 |
| V051-646c045-4 | High | 已修 `f3932f2b` | 0 | 本輪未改持鎖及健康檢查測試。 |
| V051-646c045-5 | Medium | 已修 `f3932f2b` | 0 | 本輪未改原紅燈證據。 |
| V051-f3932f2-1 | High | 已修 `a0b00f28` | 0 | 本輪未改無 config 情境。 |
| V051-a0b00f2-1 | High | 已修 `230b138b` | 0 | 本輪未改 ctime 復原判定。 |
| V051-a0b00f2-2 | High | 依裁決不處理 | 0 | ACL 保存排除於 inst4。 |
| V051-774ad4a-1 | High | 已修 `230b138b` | 0 | 本輪未改 ctime 不符的 fail-closed 處理。 |
| V051-774ad4a-2 | High | 依裁決不處理 | 0 | ACL 部分依裁決結案。 |
| V051-24f99c0-1 | High | 已修 `230b138b` | 0 | 本輪未改 ctime 測試。 |
| V051-24f99c0-2 | High | 依裁決不處理 | 0 | ACL／xattr 依裁決列為已知限制。 |
| V051-24f99c0-3 | Medium | 已修 `95b32f65` | 0 | 本輪未改原節點及能力測試。 |
| V051-230b138-1 | High | 已修 `f28c8e59` | 0 | 正式 gate 接線由 `23634574` 補上。 |
| V051-230b138-2 | Medium | 已修 `f28c8e59` | 0 | 本輪未改選埠斷言。 |
| V051-f28c8e5-1 | High | 已修 `95b32f65` | 0 | 能力不足時回報證據不足。 |
| V051-f28c8e5-2 | High | 已修 `23634574` | 0 | 正式 Slice 2.1 gate 已接入能力集合。 |
| V051-95b32f6-1 | High | 已修 `23634574` | 0 | 本輪未改 gate、判定器與 schema。 |
| V051-2363457-1 | High | 已修 `131a0d15` | 0 | 前輪已核對交接及產出 commit。 |
| V051-131a0d1-1 | High | 已修 `1025a1ed` | 0 | `3108aac0` 補回實際 rollback。 |
| V051-131a0d1-2 | High | 已修 `1025a1ed` | 0 | 依裁決移除 PATH 交易狀態；提示問題另列下方。 |
| V051-131a0d1-3 | Medium | 已修 `0eebfb42` | 0 | 本輪未改環境變數別名接線。 |
| V051-131a0d1-4 | High | 已修 `0eebfb42` | 0 | 本輪未改 pyc 判定。 |
| V051-131a0d1-5 | Medium | 已修 `0eebfb42` | 0 | 廣播後重試測試保留。 |
| V051-131a0d1-6 | High | 依裁決不處理 | 0 | Windows 集合待原生收集。 |
| V051-131a0d1-7 | Medium | 已修 `0eebfb42` | 0 | 原生 handle 實跑待安排。 |
| V051-131a0d1-8 | High | 已修 `1025a1ed` | 0 | 原始紅燈來源缺口依後續裁決結案。 |
| V051-0eebfb4-1 | High | 已修 `1025a1ed` | 0 | rollback 不再還原 PATH。 |
| V051-0eebfb4-2 | High | 已修 `1025a1ed` | 0 | rollback 不再處理 PATH；直接重試情境已恢復。 |
| V051-0eebfb4-3 | High | 已修 `1025a1ed` | 0 | 原始紅燈來源缺口依後續裁決結案。 |
| V051-1025a1e-1 | High | **未修** | **3** | `ccb35f73` 處理了 U+2018／U+2019，但 U+201A／U+201B 仍使合法路徑解析失敗，見 B。 |
| V051-1025a1e-2 | High | 已修 `3108aac0` | 0 | 原 rollback 節點及斷言已恢復。 |
| V051-1025a1e-3 | Medium | 依裁決不處理 | 0 | `c56ca228` 接受替代修前證據並結案。 |
| V051-c906408-1 | High | **未修** | **2** | PowerShell 提示仍無法保護所有合法路徑，見 B。 |
| V051-c906408-2 | High | 已修 `7fd094b0` | 0 | 原直接重試情境及斷言已恢復；重試專屬突變紅燈已補。 |
| V051-7fd094b-1 | High | **未修** | **1** | 要求處理所有會終止單引號字面值的字元；仍漏 U+201A／U+201B，見 B。 |
| V051-7fd094b-2 | High | 已修 `7fd094b0` | 0 | 補充突變僅在重試略過重排，於受管目錄須排最前的斷言轉紅。 |
| V051-7fd094b-3 | Medium | 已修 `ccb35f73` | 0 | 補充紅燈記錄命令、HEAD 及產品／測試 hash；產品 hash 與 `7fd094b0` 相符，測試 hash 與 `ccb35f73` 相符。 |

## C 完整性核對

| 項目 | 狀態 | 證據 |
|---|---|---|
| 逐項處理 finding，先提供紅燈或反例 | 部分完成 | 補充紅燈可追溯，重試突變也在指定斷言失敗；但合法 PowerShell 引號路徑仍有未修反例，且實作者回報 SPEC-GAPS 無。見 B。 |
| 不放寬既有斷言、不刪除或改名測試；不擴大範圍 | 完成 `ccb35f73` | 本輪 diff 僅改 formatter、既有解析測試及 changelog；未刪除或改名測試。 |
| 回報 finding 對照及可追溯的驗收 SHA | 完成 `ccb35f73` | 實作者回報列有對照、commit 與證據；補充紅燈 hash 已核對。 |
| PowerShell 字面值、原樣路徑及 setup／update 失敗出口 | 部分完成 | 兩個出口共用 formatter 並有斷言；但 formatter 與受控解析器均漏掉 U+201A／U+201B，見 B。此缺口未列入 SPEC-GAPS。 |
| 恢復舊安裝加 `C:\Tools` 後直接重試；另測廣播失敗及無舊版 PATH | 完成 `7fd094b0` | [重試測試](crates/sw-cli/tests/mgmt_update.rs:2813) 保留原情境；重試專屬突變在排序斷言轉紅。 |
| 原測試來源缺口 | 完成 `c56ca228` | 編排者接受替代證據。 |
| rollback 不動 PATH、setup 冪等重算、原值紀錄 | 完成 `7fd094b0` | 本輪未改相關產品邏輯；相關定向測試通過。 |

## B 新發現

**V051-ccb35f7-1 [High] — [user_path.rs:172](crates/sw-cli/src/user_path.rs:172)：前輪要求的合法路徑處理尚未完成。** 這與 A 中三項未修 finding 是同一缺口；依完整性核對要求在此列出，不另計成三個新缺陷。

程式只將 ASCII 單引號、U+2018 `‘`、U+2019 `’` 成對跳脫，漏掉 PowerShell 也視為單引號的 U+201A `‚` 與 U+201B `‛`。例如安裝路徑為 `C:\Users\alice‚team\bin\serialwrap.exe` 時，提示會輸出：

```powershell
& 'C:\Users\alice‚team\bin\serialwrap.exe' setup
```

本輪以 **Windows PowerShell 5.1.26100.9711 實際 parser** 解析，U+201A 與 U+201B 各產生 **1 個解析錯誤**，第一個字面值均截斷為 `C:\Users\alice`；U+2018／U+2019 對照則正確。使用者無法照提示重試。Microsoft 的 [PowerShell 語法](https://learn.microsoft.com/en-us/powershell/scripting/lang-spec/chapter-15) 也將這兩個字元列為單引號字元。[受控測試解析器](crates/sw-cli/tests/mgmt_update.rs:41) 同樣漏掉它們，因而目前測試會漏報。

**確切修法：**將所有五種 PowerShell 單引號字元納入 formatter 與受控解析器；新增 U+201A、U+201B 及相鄰引號的回歸，確認兩個失敗出口的提示能還原完整路徑，並保留可追溯紅燈與綠燈。

本輪在 `ccb35f73745722f9f39689f19e873ba39bd79df9` 執行指定 target 目錄的 `inst4_` 定向測試：**8 passed、0 failed**。`git diff --check` 通過，審查後工作樹乾淨；未跑完整 pytest、Docker 或 bundle 測試。

## 既有碼待辦（不計入結論）

- Windows 原生 User PATH／廣播、daemon handle 與 Windows L1 集合仍待編排者安排。本輪實跑 PowerShell parser，不代表已驗證這些項目。
- 實作者回報的既有 R-21 evidence 失敗及 R-19／R-22 warnings 留待範圍外處理；本輪未重跑 policy gate。
- 本執行環境未提供核實或切換至指定 `gpt-6.1-terra xhigh` 的方法。

## 對裁決的異議（不計入結論）

無。

結論：需修正