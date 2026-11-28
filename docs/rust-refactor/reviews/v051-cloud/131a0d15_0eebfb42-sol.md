> 審查者：codex gpt-6.1-terra xhigh（擁有者 2026-11-23 指定）

## A 前輪 finding 核對

| 編號 | 原嚴重度 | 狀態 | 累計未修輪數 | 說明 |
|---|---|---|---:|---|
| V051-f603610-1 | High | 已修 `f3932f2b` | 0 | 本輪未改相關測試。 |
| V051-f603610-2 | High | 已修 `f3932f2b` | 0 | 本輪未改相關路徑。 |
| V051-f603610-3 | High | 已修 `646c0456` | 0 | 本輪未改 endpoint 接線。 |
| V051-f603610-4 | High | 已修 `f3932f2b` | 0 | 本輪未改巢狀 mapping 處理。 |
| V051-f603610-5 | High | 已修 `646c0456` | 0 | Windows 原生驗證仍待編排者安排。 |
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
| V051-2363457-1 | High | 已修 `131a0d15` | 0 | 前輪已核對實際交接與產出 commit。 |
| V051-131a0d1-1 | High | 未修 | 1 | 快照已按版本更新，但未補前輪要求的連續升級回歸；中斷回復另有丟失後續編輯的情境，見 B-1。 |
| V051-131a0d1-2 | High | 未修 | 1 | PATH 寫入已移入安裝鎖，但失敗後 journal 仍被清除，無法完成同一交易的可靠回復，見 B-2。 |
| V051-131a0d1-3 | Medium | 已修 `0eebfb42` | 0 | 已符合順序及環境變數別名均有定向測試。 |
| V051-131a0d1-4 | High | 已修 `0eebfb42` | 0 | 限定直接父目錄為 `__pycache__`；巢狀反例測試通過。 |
| V051-131a0d1-5 | Medium | 已修 `0eebfb42` | 0 | 一般 setup 廣播失敗後的重試測試通過；回滾失敗的交易問題另見 B-2。 |
| V051-131a0d1-6 | High | 依裁決不處理 | 0 | 原始 `rulings/v051.md` 明定 Windows 集合待原生收集。 |
| V051-131a0d1-7 | Medium | 已修 `0eebfb42` | 0 | 測試改為 daemon 存活時等待 caller 管線 EOF；尚未原生執行。 |
| V051-131a0d1-8 | High | 未修 | 1 | 有新的修前失敗 log，但未綁定執行當下產品檔 hash，且缺連續升級的回歸證據；見 B-3。 |

## C 完整性核對

| 項目 | 狀態 | 證據 |
|---|---|---|
| 忙碌 session 清單、原因、建議及 CLI 接線 | 完成 `131a0d15` | [mgmt_update.rs](crates/sw-cli/tests/mgmt_update.rs:233) 保留 CLI 測試。 |
| bundle Python 禁寫 bytecode、doctor／delegate 測試 | 完成 `131a0d15` | 測試節點列於 `contracts/coverage_map.yaml`。 |
| update_verify pyc 警告、三種反例及 CLI 接線 | 完成 `0eebfb42` | [install_layout.rs](crates/sw-cli/src/install_layout.rs:822)；定向測試本輪 1 passed。 |
| PATH 排序、備份、rollback 與修前紅燈 | 部分完成 | 新增的四項 PATH 定向測試本輪 4 passed；中斷回復與失敗處理見 B-1、B-2，修前證據見 B-3。 |
| Windows daemon 標準 handle 隔離 | 完成 `0eebfb42` | [process_ctl.rs](crates/sw-pal/tests/process_ctl.rs:8) 有受控存活與 EOF 測試；原生實跑待編排者。 |
| BC-24、golden、L1 登錄及 Windows 節點回報 | 完成 `0eebfb42` | BC-24 已更新；Linux 鎖本輪為 add-only，Windows 集合依裁決待原生收集。golden 未變。 |
| README 中英段、兩平台 SKILL、changelog fragment | 完成 `0eebfb42` | 四處文件均有對應內容。 |
| 不改 Python 基線、不新增錯誤碼、不改 System PATH | 完成 `0eebfb42` | 本輪 diff 未改 Python 程式或錯誤碼；PATH 操作使用 User PATH。 |

本輪實跑 `mgmt_update inst4_` **4 passed**、`mgmt_layout verify_bundle_checks_declared_and_undeclared_python_bytecode` **1 passed**；`git diff --check` 通過。未跑完整 pytest、bundle、Docker 或 Windows 原生測試。工作樹仍乾淨。

## B 新發現

**V051-0eebfb4-1 [High] — [user_path.rs:771](crates/sw-cli/src/user_path.rs:771)：回滾中斷後的復原會丟失使用者加入的 PATH。**  
例：升級後 PATH 為 `A;bundle`，使用者加入 `C:\Tools`；rollback 把它改成 `A;C:\Tools` 後、清 journal 前中斷。復原時目前值等於 `restore_to`，程式卻寫回升級剛完成時的 `receipt.applied`，即 `A;bundle`，把 `C:\Tools` 刪掉。這是依程式狀態轉換推導的結果，現有測試只涵蓋不中斷的 rollback。修法：在回滾寫入前持久化**回滾當下的完整 PATH 與登錄型別**，中斷復原只在目前值仍屬該交易時還原此快照；補含使用者編輯及受控中斷的測試。

**V051-0eebfb4-2 [High] — [rollback.rs:2425](crates/sw-cli/src/rollback.rs:2425)：PATH 處理失敗仍清除安裝 journal。**  
例如 rollback 已切換至舊版，PATH 寫入或廣播失敗，CLI 回失敗但仍清除 journal。再次執行 `setup --rollback` 時，[current_release](crates/sw-cli/src/rollback.rs:3400) 已把剛離開的新版記成 previous，因此重試可能切回新版，而非完成原 rollback。修法：把 PATH 的寫入、廣播及 receipt 結算納入可重試的 journal 階段；失敗時保留足夠狀態，重試只完成或安全撤銷原交易。補 rollback 寫入及廣播故障的受控重試測試。

**V051-0eebfb4-3 [High] — [mgmt_update.rs:2549](crates/sw-cli/tests/mgmt_update.rs:2549)：PATH 備份與還原的修前證據仍不完整。**  
新增的回歸測試在修前 log 中確實因 `C:\Tools` 遺失而失敗，但該 log 只有 HEAD、測試與 fixture hash，沒有執行當下產品檔 hash 或可證明產品碼未修改的紀錄；也沒有前輪要求的連續升級測試。實作者回報的 SPEC-GAPS 未列此缺口。修法：補可追溯的修前產品碼與測試 hash、命令及紅燈輸出，並補連續升級／使用者編輯回歸；若無法取得原始證據，列入 SPEC-GAPS 並說明原因，交編排者裁決。

## 既有碼待辦（不計入結論）

- 原生 Windows 的 daemon handle、HKCU PATH 與廣播驗證待編排者安排；Windows L1 集合待原生收集。
- 起點既有的 R-21 evidence findings、R-19／R-22 warnings 待範圍外處理。
- 執行環境未提供切換或核實指定 `gpt-6.1-terra xhigh` 模型的方法。

## 對裁決的異議（不計入結論）

無。

結論：需修正