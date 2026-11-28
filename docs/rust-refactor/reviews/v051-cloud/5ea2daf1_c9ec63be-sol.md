> 審查者：codex gpt-6.1-terra xhigh（擁有者 2026-11-23 指定）

## A 前輪 finding 核對

| 編號 | 原嚴重度 | 狀態 | 累計未修輪數 | 說明 |
|---|---|---|---:|---|
| V051-1ec1992-1 | High | 已修 `914fe072` | 0 | 本輪未改必要集合或 selector。 |
| V051-1ec1992-2 | High | 已修 `914fe072` | 0 | 本輪未撤銷修正。 |
| V051-1ec1992-3 | Low | 已修 `914fe072` | 0 | 未重新加入撤回的描述。 |
| V051-914fe07-1 | Medium | 已修 `f06eb10b` | 0 | 本輪未改 JUnit 缺漏判斷。 |
| V051-854e1bb-1 | High | 已修 `833c8fc7` | 0 | 本輪未改掃描觀測器。 |
| V051-854e1bb-2 | High | 已修 `853153af` | 0 | 本輪未修改 `crates/`。 |
| V051-854e1bb-3 | Medium | 已修 `833c8fc7` | 0 | 前輪修正保留。 |
| V051-854e1bb-4 | Medium | 已修 `833c8fc7` | 0 | 本輪未改 console 診斷路徑。 |
| V051-fb0f1c2-1 | High | 已修 `a289fc19` | 0 | 隔離來源快照的修正保留。 |
| V051-d7096a5-1 | High | 已修 `c9ec63be` | 0 | 依本次裁決指定的目錄與 `parametrize` 回歸判準核對；另有執行目錄問題，見 B-1。 |
| V051-d7096a5-2 | High | 已修 `03fd8f49` | 0 | 版本核對保留。 |
| V051-d7096a5-3 | High | 已修 `03fd8f49` | 0 | pair 報告及既有壓測證據保留。 |
| V051-03fd8f4-1 | High | 已修 `5ea2daf1` | 0 | 既有壓測紀錄未改。 |
| V051-03fd8f4-2 | Medium | 已修 `c9ec63be` | 0 | 指定的完全 deselect 回歸通過。 |
| V051-03fd8f4-3 | Medium | 已修 `3cfb33e1` | 0 | pair 清理邏輯保留。 |
| V051-67bfec7-1 | High | 已修 `a289fc19` | 0 | 來源隔離修正保留。 |
| V051-67bfec7-2 | High | 已修 `a289fc19` | 0 | 根目錄選取修正保留；本輪的新執行目錄問題見 B-1。 |
| V051-67bfec7-3 | Medium | 已修 `c9ec63be` | 0 | 指定的 `not parametrize` 回歸通過。 |
| V051-67bfec7-4 | High | 已修 `5ea2daf1` | 0 | 既有壓測紀錄未改。 |
| V051-5ea2daf-1 | High | 已修 `c9ec63be` | 0 | 指定的正、反向 marker 回歸通過；本輪另發現 B-1。 |

## C 完整性核對

| 項目 | 狀態 | 證據 |
|---|---|---|
| 逐項處理 finding，先提供紅燈或反例 | 完成 `c9ec63be` | [紅燈紀錄](~/.cache/serialwrap-cargo/v051-ci-thin/v051-ci-thin/evidence/ci-thin-f8-red.log:1)記錄起點、命令及測試 hash；其中可辨識正向漏建與反向誤建。部分案例因舊入口沒有 `prepare=` 輸出而先失敗，不能將 8 個紅燈全數解讀為選取錯誤。 |
| 不放寬既有斷言、不刪除或改名測試、不擴大範圍 | 完成 `c9ec63be` | diff 未刪改既有測試斷言；兩個鎖集合各只新增八個節點。 |
| finding 對照與驗收結果可追溯 | 完成 `c9ec63be` | 實作者回報逐項列出 commit；提交後驗收記錄綁定 `c9ec63be`。 |
| 依 pytest 收集結果判斷，涵蓋裁決指定情境 | 部分完成 | 指定八情境的定向測試為 **8 passed**；從 repo 外啟動時預收集目錄與正式執行不同，未滿足同一收集條件，見 B-1。實作者回報 `SPEC-GAPS: none`。 |
| 已完成的來源隔離、版本核對、pair 報告、壓測及清理不動 | 完成 `c9ec63be` | 建置器與清理函式本體未變；沿用前輪證據。 |
| sticky retarget、self-test flaky 留待後續項 | 完成 `c9ec63be` | 本輪 diff 未涉及兩項。 |

本輪只跑入口矩陣及隔離替身反例；未跑完整 pytest、Docker、bundle 或真實 UART 測試。工作樹維持乾淨。

## B 新發現

1. **V051-c9ec63b-1 [High]** [blackbox_sandbox.sh:169](scripts/rust/blackbox_sandbox.sh:169) — 預收集沿用呼叫者目前目錄，正式命令卻在 [第 276 行](scripts/rust/blackbox_sandbox.sh:276)切到 repo 根目錄。從 repo 外以絕對路徑呼叫入口、再傳入 `python3 -m pytest tests/contract_blackbox/...` 時，預收集找不到相對路徑而輸出 `prepare=no`；正式 pytest 卻能找到並執行需要 pair 的測試。隔離替身實測重現 `prepare=no`，隨後 fixture 因 pair 缺失失敗；實際外部 Cargo target 唯讀掛載時會落回沙箱內建置並失敗。  
   **修法：**讓預收集與正式 pytest 以相同的工作目錄執行，保留明確的 `env --chdir` 語意；補從 repo 外呼叫入口、確認實際 pair 傳遞的回歸。

2. **V051-c9ec63b-2 [High]** [blackbox_sandbox.sh:101](scripts/rust/blackbox_sandbox.sh:101) — 預收集原樣使用會產生輸出的 pytest 參數及報告環境，因此在正式測試和預建之前就會覆寫呼叫者的驗收檔。隔離測試中，傳入 `--junitxml=report.xml` 並完全 deselect，原本內容被預收集的零測試 JUnit XML 取代；此時正式 pytest 尚未執行。若之後預建失敗或行程中斷，留下的是沒有執行測試的報告。`SW_RESOURCE_REPORT` 與 coverage plugin 也會在 session hooks 寫入正式輸出位置。  
   **修法：**隔離預收集的報告與其他輸出副作用，同時維持相同的測試選取；正式 pytest 才使用呼叫者指定的輸出位置。補上預建失敗或正式命令未啟動時，原報告不被預收集覆寫的測試。

## 既有碼待辦（不計入結論）

- `env -i` 在正式命令啟動時會清掉入口 export 的 `SW_G5_BUNDLE_OLD/NEW`。隔離替身實測為 `prepare=yes` 後正式測試看不到 pair；本輪新增測試的 bwrap 替身直接成功，沒有驗證此交界。正式命令傳遞方式在起點已存在，列為既有碼待辦。
- console 原始 `aaaa` 根因、DF-20 鎖集合、sticky retarget 與 self-test flaky 維持後續項。
- Docker／systemd 與 Windows 原生驗收未於本輪執行。

## 對裁決的異議（不計入結論）

無。

結論：需修正