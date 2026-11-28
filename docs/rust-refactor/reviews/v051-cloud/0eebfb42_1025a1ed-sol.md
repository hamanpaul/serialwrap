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
| V051-24f99c0-3 | Medium | 已修 `95b32f65` | 0 | 原節點保留，不同 group 覆蓋改為能力測試。 |
| V051-230b138-1 | High | 已修 `f28c8e59` | 0 | 正式 gate 接線由 `23634574` 補上。 |
| V051-230b138-2 | Medium | 已修 `f28c8e59` | 0 | 本輪未改選埠斷言。 |
| V051-f28c8e5-1 | High | 已修 `95b32f65` | 0 | 能力不足時回報證據不足。 |
| V051-f28c8e5-2 | High | 已修 `23634574` | 0 | 正式 Slice 2.1 gate 已接入能力集合。 |
| V051-95b32f6-1 | High | 已修 `23634574` | 0 | gate、判定器與 schema 已接入。 |
| V051-2363457-1 | High | 已修 `131a0d15` | 0 | 前輪已核對交接及產出 commit。 |
| V051-131a0d1-1 | High | 已修 `1025a1ed` | 0 | 已加入連續升級及中間使用者編輯測試；本輪定向通過。 |
| V051-131a0d1-2 | High | 已修 `1025a1ed` | 0 | 依新裁決移除 PATH 交易狀態；重試提示另有 B-1。 |
| V051-131a0d1-3 | Medium | 已修 `0eebfb42` | 0 | 本輪未改環境變數別名接線。 |
| V051-131a0d1-4 | High | 已修 `0eebfb42` | 0 | 本輪未改 pyc 判定。 |
| V051-131a0d1-5 | Medium | 已修 `0eebfb42` | 0 | 廣播失敗後的程式內重試測試本輪通過；命令入口見 B-1。 |
| V051-131a0d1-6 | High | 依裁決不處理 | 0 | Windows 集合待原生收集。 |
| V051-131a0d1-7 | Medium | 已修 `0eebfb42` | 0 | 本輪未改 handle 測試；原生實跑待安排。 |
| V051-131a0d1-8 | High | 已修 `1025a1ed` | 0 | 補交記錄命令、HEAD 和 hash 的紅燈；舊 log 遺失已列 SPEC-GAPS。新 log 的測試來源追溯問題見 B-3。 |
| V051-0eebfb4-1 | High | 已修 `1025a1ed` | 0 | 依裁決移除 rollback 的 PATH 還原及其復原路徑；定向測試通過。 |
| V051-0eebfb4-2 | High | 已修 `1025a1ed` | 0 | rollback 不再處理 PATH；setup 失敗後的程式內重試通過，命令入口見 B-1。 |
| V051-0eebfb4-3 | High | 已修 `1025a1ed` | 0 | 補交含指定 hash 的紅燈並列出舊 log 遺失；新 log 的測試來源追溯問題見 B-3。 |

## C 完整性核對

| 項目 | 狀態 | 證據 |
|---|---|---|
| 六項未修 finding 的處置與回報 | 完成 `1025a1ed` | 實作者回報逐項列出；程式及定向測試見 A。紅燈來源限制見 B-3。 |
| 既有測試與斷言保留 | 部分完成 | nodeid 保留，但 [mgmt_update.rs](crates/sw-cli/tests/mgmt_update.rs:2703) 的既有提示斷言被移除；見 B-2。 |
| rollback 不修改 PATH，也不保留 PATH journal 狀態 | 完成 `1025a1ed` | [rollback.rs](crates/sw-cli/src/rollback.rs:2390) 僅在非 rollback 時調整 PATH；定向 rollback 測試通過。 |
| 每次依目前 PATH 重算、失敗後重試 | 部分完成 | 程式內重試測試通過；實際提示的命令可能找不到新版，見 B-1。 |
| 首次紀錄、輸出位置與手動還原文件 | 完成 `1025a1ed` | [user_path.rs](crates/sw-cli/src/user_path.rs:187)；README 中英段與 Windows SKILL 有還原步驟。 |
| 連續升級、寫入失敗重試及 rollback 不變測試 | 完成 `1025a1ed` | `inst4_` 定向測試 5 項及 `update_release_then_rollback_keeps_released` 均通過。 |
| 修前紅燈與 SPEC-GAPS | 完成 `1025a1ed` | log 記有命令、HEAD、產品與測試 hash；原始舊 log 遺失已在回報列入 SPEC-GAPS。新 log 的測試來源可追溯性見 B-3。 |
| BC-24、README、兩份 SKILL、changelog | 完成 `1025a1ed` | commit 更新上述文件及契約；rollback PATH 描述已改。 |
| 範圍外項目及凍結鎖 | 完成 `1025a1ed` | 本輪鎖檔差異只有新增節點；未改指定的 bytecode、選埠與 handle 實作。 |

本輪實跑 PATH 單元測試 **6 passed**、`mgmt_update inst4_` **5 passed**、rollback 定向測試 **1 passed**；`git diff --check` 通過。未跑完整 pytest、Docker、bundle 或 Windows 原生測試；審查結束時工作樹乾淨。

## B 新發現

**V051-1025a1e-1 [High] — [rollback.rs:2420](crates/sw-cli/src/rollback.rs:2420)、[setup_cmd.rs:2490](crates/sw-cli/src/setup_cmd.rs:2490)：PATH 失敗後提示的重試命令可能無法執行新版。**

例如使用者從解壓的 bundle 啟動安裝，原 User PATH 沒有 serialwrap，而寫入 PATH 失敗。bundle 已安裝，但提示的 `serialwrap setup` 在原終端找不到命令；若 PATH 前面有舊版，則可能執行舊版。廣播失敗時，既有終端也仍可能持有舊 PATH。現有測試透過測試 harness 直接呼叫 CLI，沒有驗證 shell 如何解析該命令。

**修法：**失敗訊息提供已安裝之 `<安裝根>\bin\serialwrap.exe` 的可直接執行、正確引用的絕對路徑重試命令，兩個失敗出口一致；補沒有 serialwrap 或有舊版在 PATH 前方的受控驗證。

**V051-1025a1e-2 [High] — [mgmt_update.rs:2703](crates/sw-cli/tests/mgmt_update.rs:2703)：既有測試的提示斷言被移除。**

`inst4_same_setup_retries_failed_path_broadcast` 原本要求成功重試的 stderr 說明更新並列出被排後的舊安裝路徑；本輪改成只檢查紀錄檔名稱。因此，即使重試後不再列出舊路徑，該節點仍會通過。另原本的 `inst4_rollback_preserves_user_path_edits_made_after_update` 節點已不再執行 rollback；其他新增測試雖有覆蓋 rollback，但不能使原節點被刪除的情境自動恢復。

**修法：**保留現有新斷言，恢復舊安裝路徑及重開終端的提示檢查；在原 rollback 節點保留使用者編輯後執行 rollback 的情境，依新裁決斷言 PATH 不變。

**V051-1025a1e-3 [Medium] — [修前紅燈 log](~/.cache/serialwrap-cargo/v051-inst4/evidence/inst4-f5-red-continuous-rollback.log)：記錄的測試檔 hash 無法追溯到提交中的測試內容。**

log 記錄的 `mgmt_update.rs` SHA-256 為 `8344928a…`；起點 `0eebfb42` 是 `7ad775d4…`，交付 commit `1025a1ed` 是 `2a5f2879…`。產品檔 hash 與起點相符，但目前提供的 log 沒有保存該測試版本內容或與交付版本的 diff，因此無法核對實際轉紅的斷言與提交測試之間的關係。

**修法：**提供符合 `8344928a…` 的測試檔或可重建的 patch，並連結到交付測試；若無法取得，將此新證據缺口列入 SPEC-GAPS，交編排者裁決。

## 既有碼待辦（不計入結論）

- Windows 原生 daemon handle、HKCU PATH／廣播及 Windows L1 集合仍待編排者安排驗證。
- 實作者回報的起點既有 R-21 evidence 失敗及 R-19／R-22 warnings 留待範圍外處理；本輪未重跑 policy gate。
- 此執行環境未提供核實或切換指定 `gpt-6.1-terra xhigh` 模型的方法。

## 對裁決的異議（不計入結論）

無。

結論：需修正