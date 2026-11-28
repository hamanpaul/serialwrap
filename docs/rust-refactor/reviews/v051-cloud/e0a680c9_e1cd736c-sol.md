> 審查者：codex gpt-6.1-terra xhigh（擁有者 2026-11-23 指定）

## A 前輪 finding 核對

本輪核對範圍為 `e0a680c9..e1cd736c`，只有 `e1cd736c` 一個 commit。前輪已結案項目維持原狀；本輪未改回其相關實作或測試。

| 編號 | 原嚴重度 | 狀態 | 累計未修輪數 | 說明 |
|---|---|---|---:|---|
| V051-e066458-1 | High | 依裁決不處理 | 0 | 登入結束停用遮罩。 |
| V051-e066458-2 | High | 依裁決不處理 | 0 | 無回顯重疊允許 fail-safe 逾時。 |
| V051-e066458-3 | High | 已修 a59eeb9c | 0 | reader 結束的 evidence gap。 |
| V051-e066458-4 | High | 已修 06264e25 | 0 | 原斷言保留。 |
| V051-e066458-5 | High | 已修 06264e25 | 0 | 逐 byte reader 測試保留。 |
| V051-a59eeb9-1 | High | 已修 b319c0e6 | 0 | 有回顯的前綴分段測試保留。 |
| V051-a59eeb9-2 | High | 依裁決不處理 | 0 | 無回顯重疊依裁決逾時。 |
| V051-b319c0e-1 | High | 已修 48b8308d | 0 | 自動登入依內容遮罩。 |
| V051-b319c0e-2 | Medium | 依裁決不處理 | 3 | 證據型 finding 已結案。 |
| V051-114b4e4-1 | High | 已修 48b8308d | 0 | 原持 fence 等 reader 的設計已移除。 |
| V051-114b4e4-2 | High | 依裁決不處理 | 3 | 證據型 finding 已結案。 |
| V051-48b8308-1 | High | 已修 271cb965 | 0 | 部分／未知 TX reader 案例保留。 |
| V051-48b8308-2 | High | 依裁決不處理 | 1 | 證據型 finding 已結案。 |
| V051-7034d52-1 | High | 已修 271cb965 | 0 | 自動登入部分／未知 TX reader 案例保留。 |
| V051-7034d52-2 | High | 依裁決不處理 | 1 | 證據型 finding 已結案。 |
| V051-8972413-1 | High | 已修 271cb965 | 0 | 自動登入未知 TX 案例保留。 |
| V051-0047421-1 | High | 依裁決不處理 | 4 | 編排者接受替代證據。 |
| V051-0047421-2 | High | 已修 7c243056 | 0 | 依裁決改為 actor 接收時判定。 |
| V051-0047421-3 | High | 已修 dd4b6f01 | 0 | actor 不再重放 RX 至 tracker。 |
| V051-0047421-4 | High | 已修 dd4b6f01 | 0 | 獨立 CR 定向測試保留。 |
| V051-0047421-5 | High | 已修 7f47a5b4 | 0 | 原前綴處理由窗口遮罩取代。 |
| V051-0047421-6 | High | 已修 46cf8ac4 | 0 | 完成的 TX 不依賴 console record 結算。 |
| V051-0047421-7 | High | 已修 dfe159bd | 0 | profile 更新 matcher 與等待新 profile 的測試保留。 |
| V051-0047421-8 | High | 已修 46cf8ac4 | 0 | 完成的 secret TX 由 writer 記含 source 的 META。 |
| V051-dfe159b-1 | High | 依裁決不處理 | 3 | 部分寫入缺口移至既有碼待辦。 |
| V051-dfe159b-2 | High | 已修 dd4b6f01 | 0 | tracker 維持 reader 單一 RX 寫入者。 |
| V051-dfe159b-3 | High | 已修 dd4b6f01 | 0 | 依裁決不再按 console lifetime 結算。 |
| V051-dfe159b-4 | High | 已修 dd4b6f01 | 0 | 無效 UTF-8 後的有效提示測試保留。 |
| V051-dfe159b-5 | Medium | 已修 2ac7dc6d | 0 | profile 測試等待新 profile 與 `ATTACHED`。 |
| V051-37fe9ae-1 | High | 依裁決不處理 | 2 | 部分寫入缺口移至既有碼待辦。 |
| V051-37fe9ae-2 | High | 已修 7f47a5b4 | 0 | 原前綴處理由窗口遮罩取代。 |
| V051-37fe9ae-3 | Medium | 已修 7f47a5b4 | 0 | line-buffer 依行分段測試保留。 |
| V051-37fe9ae-4 | High | 已修 7f47a5b4 | 0 | sink 解碼與洩漏偵測保留。 |
| V051-7f47a5b-1 | High | 已修 46cf8ac4 | 0 | 提示後逐鍵回顯案例保留。 |
| V051-7f47a5b-2 | High | 已修 46cf8ac4 | 0 | 完成的 job 可寫 META。 |
| V051-7f47a5b-3 | High | 依裁決不處理 | 1 | 部分寫入缺口移至既有碼待辦。 |
| V051-7f47a5b-4 | High | 已修 6a4cdaaa | 0 | 已移除手動 `interactive_close`。 |
| V051-7f47a5b-5 | High | 已修 46cf8ac4 | 0 | 原無界 console 緩衝已移除；證據依裁決結案。 |
| V051-46cf8ac-1 | High | 已修 7c243056 | 0 | actor 判定沿 lease 與 writer 傳遞。 |
| V051-46cf8ac-2 | High | 已修 cce325b7 | 0 | tracker 鎖未跨阻塞寫入。 |
| V051-46cf8ac-3 | High | 依裁決不處理 | 0 | 部分寫入缺口移至既有碼待辦。 |
| V051-46cf8ac-4 | High | 依裁決不處理 | 2 | 編排者接受替代證據。 |
| V051-6a4cdaa-1 | High | 已修 7c243056 | 0 | writer 不再依提交時窗口重判。 |
| V051-6a4cdaa-2 | High | 已修 cce325b7 | 0 | 原指定交錯測試保留。 |
| V051-6a4cdaa-3 | High | 依裁決不處理 | 1 | 舊 console 緩衝的修前紅燈依裁決結案。 |
| V051-6a4cdaa-4 | High | 已修 cce325b7 | 0 | shutdown 結果先於手動放行。 |
| V051-cce325b-1 | High | 已修 7c243056 | 0 | 判定點依裁決改為 actor 接收時。 |
| V051-cce325b-2 | High | 已修 7c243056 | 0 | 原前綴比對機制由窗口遮罩取代。 |
| V051-cce325b-3 | High | 依裁決不處理 | 0 | 舊 console 緩衝的修前紅燈依裁決結案。 |
| V051-7c24305-1 | High | 已修 ff2ae20d | 0 | deferred 與撤銷後 restore 保留分類邊界。 |
| V051-ff2ae20-1 | High | 已修 8f4f9a12 | 0 | 原超限及後續 secret 案例已處理。 |
| V051-ff2ae20-2 | High | 已修 dce94a57 | 0 | 多筆 matcher 已依裁決移除。 |
| V051-8a65323-1 | High | 已修 8f4f9a12 | 0 | 原超限重繪反例已有測試。 |
| V051-8a65323-2 | High | 已修 dce94a57 | 0 | 多筆 matcher 已依裁決移除。 |
| V051-8a65323-3 | High | 已修 8f4f9a12 | 0 | 原超限保護由窗口設計取代。 |
| V051-8f4f9a1-1 | High | 已修 dce94a57 | 0 | 造成前綴提早消耗的多筆 matcher 已移除。 |
| V051-8f4f9a1-2 | High | 已修 dce94a57 | 0 | 原持續啟用的超限 fallback 已移除。 |
| V051-8f4f9a1-3 | High | 依裁決不處理 | 0 | 證據型 finding 已依裁決結案。 |
| V051-dce94a5-1 | High | 依裁決不處理 | 0 | 接受嘗試寫出前開窗。 |
| V051-dce94a5-2 | High | 依裁決不處理 | 0 | 接受最多多遮一行。 |
| V051-dce94a5-3 | High | 已修 55106a4c | 0 | 逐步直接檢查 `event.tail` 的斷言保留。 |
| V051-d114317-1 | High | 已修 55106a4c | 0 | 部分寫入、RX 前進及 shutdown 測試保留。 |
| V051-d114317-2 | High | 已修 55106a4c | 0 | 每個 byte 的同步點均直接檢查 `event.tail`。 |
| V051-55106a4-1 | High | 已修 53d94e13 | 0 | LFCR／CRLF 與跨 chunk 定向測試保留。 |
| V051-55106a4-2 | High | 已修 53d94e13 | 0 | raw／deferred 首行後清除分類。 |
| V051-53d94e1-1 | High | 已修 c36002cf | 0 | 第二筆 secret 的 META、出口遮罩及明文禁止斷言保留。 |
| V051-c36002c-1 | High | 已修 e0a680c9 | 0 | raw 輸入恢復單一 job；斷線及 WAL 定向測試通過。修前證據的追溯缺口見 B-2。 |
| V051-c36002c-2 | High | 已修 e0a680c9 | 0 | 程式已將世代發布移到排空前；交錯測試缺口見 B-1。 |
| V051-e0a680c-1 | High | 已修 e1cd736c | 0 | 第一個行終止符確認位置與完整行尾的 META 範圍分開；四個部分寫入測試通過。 |
| V051-e0a680c-2 | High | 未修 | 1 | 測試尚未確保 actor 在 drain 返回前完成普通輸入的分類；見 B-1。 |
| V051-e0a680c-3 | High | 未修 | 1 | 排空紅燈已補產品碼與測試 hash；斷線紅燈仍缺同份 log 的命令、HEAD 與 hash，見 B-2。 |

## C 完整性核對

| 項目 | 狀態 | 證據 |
|---|---|---|
| 1. 每項先有紅燈或反例，再修正 | 部分完成 | 排空與部分寫入紅燈已有命令、HEAD 和 hash；斷線紅燈仍無法由同份 log 追溯版本。見 B-2。 |
| 2. 不放寬既有斷言、不刪除或改名測試、不擴大範圍 | 完成 e1cd736c | 本輪 diff 只新增測試及同步輔助，未刪除或改名測試；鎖檔僅新增節點。 |
| 3. finding 對照與可追溯驗收結果 | 完成 e1cd736c | 實作者回報逐項列出處置與 commit；修前紅燈本身的追溯缺口另見 B-2。 |
| 4. 單一 job、writer 分段、先發布世代與指定測試 | 部分完成 | 實作與其他指定測試存在；排空測試未保證 actor 在 drain 返回前完成分類，見 B-1。 |
| 5. 維持窗口設計、判定時點、自動登入內容遮罩與 BC-16 已知限制 | 完成 e1cd736c | 本輪 diff 未修改契約、自動登入內容遮罩或 actor 判定時點。 |

本輪在指定 `CARGO_TARGET_DIR` 實跑：部分寫入 **4 passed**、raw 相關 **7 passed**、deferred 同 chunk **1 passed**。`git diff --check` 通過，工作樹乾淨。未跑完整 pytest、Docker／bundle、Windows 原生或實機測試。

## B 新發現

### V051-e1cd736-1 [High] — 排空交錯測試未等 actor 完成分類

[issue311_window_regression.rs:3013](crates/sw-daemon/tests/issue311_window_regression.rs:3013) 注入 `status\r` 後，只等 `console.input_pending() == 0` 就放行 reader。這只證明 fake console 的輸入佇列已被 hub 讀取；[hub.rs:991](crates/sw-core/src/human_console/hub.rs:991) 之後還須排入 mailbox，而窗口快照要到 actor 執行 [console.rs:635](crates/sw-core/src/session_core/console.rs:635) 才取得。

具體反例：若 hub 已讀走 `status\r`，但 actor 尚未出列，測試便放行 reader；若產品碼退回「先 drain、後發布世代」，writer 可以先完成 drain 並發布世代，actor 隨後才把 `status\r` 判成普通輸入。此時測試仍可能通過，卻沒有覆蓋要求的交錯。writer 的 drain 等待也有兩秒逾時，單憑 zero-timeout read 計數不能保證後續整段等待期間 writer 尚未返回。

**修法：**加入可觀察 actor 已接收並完成該筆輸入分類的同步點；在確認 drain 尚未回覆且未逾時時等待此同步點，再放行 reader。保留普通 TX payload 與 secret META 斷言，並證明只把世代發布移回 drain 後時測試轉紅。

### V051-e1cd736-2 [High] — 斷線修前紅燈仍無法追溯到產品碼

[斷線紅燈 log](~/.cache/serialwrap-cargo/v051-i311/i311-f11-red-disconnect.log) 顯示等待 chunk 尾段時逾時，但同份 log 沒有執行命令、`git rev-parse HEAD`、產品檔與測試檔 SHA-256；另一份同名節點紅燈也缺少這些資料。因此無法核實該紅燈執行時載入的是 `c36002cf` 產品碼與哪一版測試。

排空紅燈已補上述資訊，且其產品檔 hash 與 `c36002cf` 相符；但它不能替代斷線反例的來源證據。實作者回報未把這個剩餘缺口列入 SPEC-GAPS。

**修法：**在 `c36002cf` 產品碼上重跑斷線反例，同份 log 記錄命令、HEAD、相關產品檔與測試檔 SHA-256，以及針對尾段遺失的紅燈。若無法重建，記錄實際嘗試並列入 SPEC-GAPS，交編排者裁決。

## 既有碼待辦（不計入結論）

- OS 已接受部分 TX、`write_gated` 尚未返回時若程序異常終止，既有 TX WAL 可能缺少已送出的前綴；依裁決由其他工作包處理。
- `ATTACHED` 下 line-buffer 命令仍受既有 READY 出列條件限制。
- 前輪記錄的 `sw-core::echo_paced::wait_regex_full_window_when_trimmed` 失敗，本輪未重跑。

## 對裁決的異議（不計入結論）

無。

結論：需修正