> 審查者：codex gpt-6.1-terra xhigh（擁有者 2026-11-23 指定）

## A 前輪 finding 核對

| 編號 | 原嚴重度 | 狀態 | 累計未修輪數 | 說明 |
|---|---|---|---:|---|
| V051-1ec1992-1 | High | 未修 | 1 | `914fe072` 的修正被本次聯集合併破壞；三個 Python 必要集合重新納入已排除節點。見 B-1。 |
| V051-1ec1992-2 | High | 已修 `914fe072` | 0 | 20 次受限條件驗收紀錄及測試來源保留。 |
| V051-1ec1992-3 | Low | 已修 `914fe072` | 0 | 未重新加入撤回的描述。 |
| V051-914fe07-1 | Medium | 已修 `f06eb10b` | 0 | JUnit 缺漏判斷保留。 |
| V051-854e1bb-1 | High | 已修 `833c8fc7` | 0 | 掃描觀測器保留。 |
| V051-854e1bb-2 | High | 已修 `853153af` | 0 | 未重新引入該測試 hook。 |
| V051-854e1bb-3 | Medium | 已修 `833c8fc7` | 0 | 修正保留。 |
| V051-854e1bb-4 | Medium | 已修 `833c8fc7` | 0 | console 診斷路徑保留。 |
| V051-fb0f1c2-1 | High | 已修 `a289fc19` | 0 | 來源隔離修正保留。 |
| V051-d7096a5-1 | High | 已修 `c9ec63be` | 0 | 裁決指定的收集矩陣與入口保留。 |
| V051-d7096a5-2 | High | 已修 `03fd8f49` | 0 | 版本核對保留。 |
| V051-d7096a5-3 | High | 已修 `03fd8f49` | 0 | pair 報告與壓測證據保留。 |
| V051-03fd8f4-1 | High | 已修 `5ea2daf1` | 0 | 壓測紀錄保留。 |
| V051-03fd8f4-2 | Medium | 已修 `c9ec63be` | 0 | 完全 deselect 回歸保留。 |
| V051-03fd8f4-3 | Medium | 已修 `3cfb33e1` | 0 | pair 清理邏輯保留。 |
| V051-67bfec7-1 | High | 已修 `a289fc19` | 0 | 來源隔離修正保留。 |
| V051-67bfec7-2 | High | 已修 `a289fc19` | 0 | 根目錄選取修正保留。 |
| V051-67bfec7-3 | Medium | 已修 `c9ec63be` | 0 | marker 回歸保留。 |
| V051-67bfec7-4 | High | 已修 `5ea2daf1` | 0 | 壓測紀錄保留。 |
| V051-5ea2daf-1 | High | 已修 `c9ec63be` | 0 | 正、反向 marker 回歸保留。 |
| V051-c9ec63b-1 | High | 已修 `0b602dbf` | 0 | 根目錄及 `env --chdir` 修正保留。 |
| V051-c9ec63b-2 | High | 已修 `251442d9` | 0 | ini 日誌與 coverage 報告隔離修正保留。 |
| V051-9aee2b1-1 | High | 已修 `9e623d15` | 0 | 精確收尾狀態判準保留。 |
| V051-9aee2b1-2 | High | 依裁決不處理 | 0 | 原證據缺口依 `a1621950` 結案。 |
| V051-82e3aed-1 | High | 已修 `9e623d15` | 0 | 收尾後精確狀態判準保留。 |
| V051-82e3aed-2 | High | 依裁決不處理 | 0 | 原證據缺口依 `a1621950` 結案。 |
| V051-72942da-1 | High | 已修 `9e623d15` | 0 | `RECOVERING` 與零重開斷言保留。 |
| V051-72942da-2 | High | 依裁決不處理 | 0 | 原證據缺口依 `a1621950` 結案。 |
| V051-9e623d1-1 | Medium | 已修 `51fcbf02` | 0 | 兩個 guard 仍位於 scoped closure 內。 |

## C 完整性核對

| 項目 | 狀態 | 證據 |
|---|---|---|
| Fetch 並以 no-ff 合併 main | 完成 `cf44a76d` | 執行紀錄有 `git fetch origin`；提交的兩個 parent 為 `51fcbf02`、`f8f9ad81`，後者是本次核對的 `origin/main`。 |
| BC 衝突 | 完成 `cf44a76d` | 相對 main 僅有 revision `25→26` 與 DF-23 的 OD-115 修訂；契約檢查通過。 |
| L1 聯集與結構檢查 | 完成 `cf44a76d` | 獨立逐集合比較：63 個集合、73 個 set/platform，nodeid 均等於兩 parent 聯集；`regen_lock --check` 通過。這個聯集造成的 selector 衝突另見 B-1，實作者已列 SPEC-GAPS。 |
| 其他衝突及既有斷言 | 部分完成 | 重建合併僅出現上述兩個衝突檔；但 L1 聯集破壞既有 gate 行為，已列 SPEC-GAPS，見 B-1。 |
| 衝突標記掃描與 commit 訊息 | 完成 `cf44a76d` | 244 個變更路徑未找到指定行首衝突標記；commit 訊息列出兩檔處理方式。 |
| 指定驗收 | 部分完成 | 紀錄有四檔 pytest、Cargo 與其他檢查的通過結果，但這些是在 merge commit **之前**執行；回報也未包含本包改過的 pytest 檔驗收。見 B-2、B-3。 |
| 不處理 self-test 偶發 | 完成 `cf44a76d` | 本次手動衝突解法限於 BC 與鎖檔；`self_test_safety` 已由 main 合入。 |
| 衝突處理表、驗收與 SHA 回報 | 完成 `cf44a76d` | 實作者回報依序列出處理表、結果、SPEC-GAPS 與完整 SHA。 |

本次審查獨立執行契約、鎖檔結構、錯誤碼生成及 cfg boundary 檢查，均通過；並以 L1 判定器及 P7 A/B 判定函式做定向輸入驗證。未跑完整 pytest、Docker、bundle、Windows 原生或硬體測試。

**檔案限制紀錄：**我執行契約檢查時未先設定 `PYTHONDONTWRITEBYTECODE=1`；檢查後發現 `tools/` 下八個 `.pyc` 的修改時間在本次審查期間，可能由該命令建立或更新。這不符合「不得修改任何檔案」的要求；我沒有再刪除或改動它們。Git 追蹤工作樹狀態為乾淨。

## B 新發現

**V051-cf44a76-1 [High]** [L1 鎖檔](tests/acceptance/l1_required.lock.json:3860) — 合併把 DF-23 節點加入三個 Python 必要集合，但其 selector 仍明確 `--deselect` 該節點。實際以判定函式輸入該節點為 deselected 時，三個集合皆回 `INSUFFICIENT`；P7 A/B 對同一節點在 `51fcbf02` 回 `SKIP`，在 `cf44a76d` 回 `INCOMPLETE`。因此重新發生 V051-1ec1992-1，且正常的 Python gate 無法取得 PASS。

確切修法：交編排者裁決本次「兩 parent 聯集」與 OD-115 的衝突；依核准結果讓三個 Python 必要集合和 selector 一致，保留 Rust 必跑節點與既有判定強度，並以 L1 與 P7 A/B 的定向回歸驗證。不得為通過而放寬 judge。

**V051-cf44a76-2 [High]** [實作者執行紀錄](~/b-log/rust-refactor/exec/v051/ci-thin/ci-thin-m1/round-1.log:5960) — brief 要求驗收在合併後的 HEAD 執行，但紀錄中的四檔 pytest、Cargo 檢查和測試均早於 [merge commit](~/b-log/rust-refactor/exec/v051/ci-thin/ci-thin-m1/round-1.log:6388)。因此目前結果不能作為要求的 `cf44a76d` 提交後驗收證據；此缺口未列入 SPEC-GAPS。

確切修法：在完成修正後的 merge HEAD 重跑 brief 指定驗收，於同一紀錄保存 HEAD SHA、各命令與結果，再如實回報。

**V051-cf44a76-3 [High]** [實作者執行紀錄](~/b-log/rust-refactor/exec/v051/ci-thin/ci-thin-m1/round-1.log:5960) — brief 除指定四檔 pytest，還要求執行本包改過的 pytest 檔，例如 `tests/contract_blackbox/test_blackbox_sandbox_pair.py`。紀錄與回報中的 250 passed 僅涵蓋四檔，沒有該項及其他本包測試的驗收結果；此缺口未列入 SPEC-GAPS。

確切修法：在合併後 HEAD 依 brief 執行本包改過的 pytest 檔並回報結果；無法執行或既有替身失敗時，列入 SPEC-GAPS、附原因與實際結果，不得以四檔結果替代。

## 既有碼待辦（不計入結論）

- 正式命令使用 `env -i` 時會清除入口 export 的 bundle pair。
- `test_blackbox_sandbox_pair.py` 的既有測試替身缺少預收集 plugin 與 pair fixture。
- self-test 偶發與 Docker、systemd、Windows 原生驗收屬後續項。

## 對裁決的異議（不計入結論）

無。

結論：需修正