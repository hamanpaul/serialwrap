> 審查者：codex gpt-6.1-terra xhigh（擁有者 2026-11-23 指定）

本次審查的 HEAD 為 `c8b1284f`。執行環境未提供可核實的模型子型號與推理強度，因此無法確認本次是否使用指定的 `gpt-6.1-terra xhigh`。

## A 前輪 finding 核對

前輪已結案項目沿用原狀；本輪增量未改回其相關實作或測試。累計未修輪數對已修項目歸零，依裁決不處理的項目保留前輪紀錄。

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
| V051-c36002c-1 | High | 已修 e0a680c9 | 0 | 單一 job 修正保留；斷線反例來源證據已補。 |
| V051-c36002c-2 | High | 已修 e0a680c9 | 0 | 世代先發布；交錯測試同步缺口已於本輪補強。 |
| V051-e0a680c-1 | High | 已修 e1cd736c | 0 | 第一個行終止符確認位置與完整行尾的 META 範圍分開。 |
| V051-e0a680c-2 | High | 已修 c8b1284f | 0 | actor 分類完成、drain 未返回且未逾時的同步點已補。 |
| V051-e0a680c-3 | High | 已修 c8b1284f | 0 | 斷線紅燈已補同份 log 的命令、HEAD、產品碼與測試碼雜湊。 |
| V051-e1cd736-1 | High | 已修 c8b1284f | 0 | 同步點及受控突變紅燈已核對。 |
| V051-e1cd736-2 | High | 已修 c8b1284f | 0 | `c36002cf` 紅燈證據已核對；證據位於 commit 外的 log。 |

## C 完整性核對

| 項目 | 狀態 | 證據 |
|---|---|---|
| 1. 每項 finding 處理並提供紅燈或反例 | 完成 c8b1284f | 分類交錯的[突變紅燈](~/.cache/serialwrap-cargo/v051-i311/evidence/i311-f12-drain-mutant-red-final.log)在 `secret_len` 斷言失敗；[斷線紅燈](~/.cache/serialwrap-cargo/v051-i311/evidence/i311-f12-disconnect-c360-red-final.log)在等待尾段時逾時。 |
| 2. 保留既有斷言與測試名稱、不擴大範圍 | 完成 c8b1284f | 增量只有三個檔案；未刪除或改名測試，原普通 TX payload 與 secret META 斷言仍在。 |
| 3. finding 對照及可追溯驗收結果 | 完成 c8b1284f | 實作者回報逐項列出處置與 commit；log 雜湊可對上提交的檔案。 |
| 4. 只補測試與證據；分類同步、突變及斷線反例 | 完成 c8b1284f | [分類探針](crates/sw-core/src/session_core/console.rs:22)只在 `test-fakes` 編譯；[測試](crates/sw-daemon/tests/issue311_window_regression.rs:3013)在放行 reader 前確認分類及期限。暫存突變只交換世代發布與 drain 順序。`c36002cf` 複本的產品檔未修改，測試檔僅加入相容編譯的 shim。 |
| 5. 紅燈與綠燈 log 的命令、HEAD 和雜湊 | 完成 c8b1284f | 四份定向紅／綠燈 log 均有上述欄位；綠燈執行時 HEAD 為 `e1cd736c`，所列修改檔雜湊與 `c8b1284f` 內容相符。 |

本次獨立定向實跑排空分類及斷線測試，各 **1 passed**；`git diff --check` 通過，工作樹乾淨。依要求未執行完整 pytest、Docker／bundle、Windows 原生或實機測試。

## B 新發現

NO FINDINGS

## 既有碼待辦（不計入結論）

- OS 已接受部分 TX、`write_gated` 尚未返回時若程序異常終止，既有 TX WAL 可能缺少已送出的前綴；依裁決由其他工作包處理。
- `ATTACHED` 下 line-buffer 命令仍受既有 READY 出列條件限制。
- 前輪記錄的 `sw-core::echo_paced::wait_regex_full_window_when_trimmed` 失敗，本輪未重跑。

## 對裁決的異議（不計入結論）

無。

結論：可放行