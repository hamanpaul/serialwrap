> 審查者：codex gpt-6.1-terra xhigh（擁有者 2026-11-23 指定）

## A 前輪 finding 核對

| 編號 | 原嚴重度 | 狀態 | 累計未修輪數 | 說明 |
|---|---|---|---:|---|
| V051-1ec1992-1 | High | 已修 `914fe072` | 0 | 本輪未撤銷修正。 |
| V051-1ec1992-2 | High | 已修 `914fe072` | 0 | 本輪未撤銷修正。 |
| V051-1ec1992-3 | Low | 已修 `914fe072` | 0 | 本輪未重新加入撤回的描述。 |
| V051-914fe07-1 | Medium | 已修 `f06eb10b` | 0 | JUnit 缺漏判斷未改。 |
| V051-854e1bb-1 | High | 已修 `833c8fc7` | 0 | 掃描觀測器未改。 |
| V051-854e1bb-2 | High | 已修 `853153af` | 0 | 本輪未修改 `crates/`。 |
| V051-854e1bb-3 | Medium | 已修 `833c8fc7` | 0 | 修正保留。 |
| V051-854e1bb-4 | Medium | 已修 `833c8fc7` | 0 | console 診斷路徑未改。 |
| V051-fb0f1c2-1 | High | 已修 `a289fc19` | 0 | 來源隔離修正保留。 |
| V051-d7096a5-1 | High | 已修 `c9ec63be` | 0 | 裁決指定的目錄與 marker 回歸保留；執行目錄另見 V051-c9ec63b-1。 |
| V051-d7096a5-2 | High | 已修 `03fd8f49` | 0 | 版本核對保留。 |
| V051-d7096a5-3 | High | 已修 `03fd8f49` | 0 | pair 報告與既有壓測證據保留。 |
| V051-03fd8f4-1 | High | 已修 `5ea2daf1` | 0 | 壓測紀錄未改。 |
| V051-03fd8f4-2 | Medium | 已修 `c9ec63be` | 0 | 完全 deselect 的回歸保留。 |
| V051-03fd8f4-3 | Medium | 已修 `3cfb33e1` | 0 | pair 清理邏輯未改。 |
| V051-67bfec7-1 | High | 已修 `a289fc19` | 0 | 來源隔離修正保留。 |
| V051-67bfec7-2 | High | 已修 `a289fc19` | 0 | 根目錄選取修正保留。 |
| V051-67bfec7-3 | Medium | 已修 `c9ec63be` | 0 | `not parametrize` 回歸保留。 |
| V051-67bfec7-4 | High | 已修 `5ea2daf1` | 0 | 壓測紀錄未改。 |
| V051-5ea2daf-1 | High | 已修 `c9ec63be` | 0 | 裁決指定的正、反向 marker 回歸保留。 |
| V051-c9ec63b-1 | High | 已修 `0b602dbf` | 0 | 預收集改從 repo 根目錄啟動，新增測試也檢查 `env --chdir` 的實際收集目錄。 |
| V051-c9ec63b-2 | High | **未修** | **1** | 報告隔離仍有可重現缺口，詳見下方。 |

**V051-c9ec63b-2 的剩餘失敗情境：**

- [ci_thin_bundle_pair_plugin.py:27](scripts/rust/ci_thin_bundle_pair_plugin.py:27) 只檢查命令列 option。若 `pytest.ini` 設定 `log_file`，pytest 會讀取 ini 值，預收集便會以寫入模式清空呼叫者的日誌。隔離替身實測：pair 預建以 exit 23 失敗、正式 pytest 尚未啟動，原有日誌已變成空字串。
- [同檔第 38 行](scripts/rust/ci_thin_bundle_pair_plugin.py:38) 對 `pytest-cov` 的重導向太晚：實測 pytest-cov 7.1.0 已持有原本的報告設定。以 `--cov=tests --cov-report=xml:<原報告>` 執行時，即使預建隨後以 exit 23 失敗，原報告仍被預收集的 coverage XML 取代。新增測試使用替身模擬 coverage 環境變數，未測到實際 pytest-cov 的初始化順序。

**修法：**在各輸出外掛開啟或保存目的地之前隔離有效設定，包含 ini 的 `log_file` 與實際 pytest-cov 的報告目的地；保留正式 pytest 的原設定。補上上述兩個「預建失敗、正式命令未啟動、原檔保持原內容」的入口回歸。

## C 完整性核對

| 項目 | 狀態 | 證據 |
|---|---|---|
| 四項 f8 finding 逐項處理，先提供紅燈再修 | 完成 `c9ec63be` | 紅燈紀錄綁定起點與測試 hash，包含正向漏建及反向誤建；提交後保留對應測試。 |
| 不放寬既有斷言、不刪除或改名測試、不擴大範圍 | 完成 `0b602dbf` | 本輪 diff 未刪改既有測試斷言；兩個 Linux 鎖集合各只新增兩個節點。 |
| finding 對照與驗收結果可追溯 | 完成 `0b602dbf` | 實作者回報逐項列出 commit；提交後 Python 驗收紀錄載明 HEAD 與測試檔 hash。 |
| 依 pytest 收集結果判斷，涵蓋裁決指定情境 | 完成 `c9ec63be` | 八情境矩陣保留；實作者紀錄為 8 passed，本輪提交後受影響測試與凍結分母紀錄為 116 passed。 |
| 保留來源隔離、版本核對、pair 報告、壓測與清理 | 完成 `0b602dbf` | 本輪未修改建置器及 pair 清理函式本體。 |
| sticky retarget、self-test flaky 留待後續項 | 完成 `0b602dbf` | 本輪 diff 未涉及。 |

本次審查自行執行了上述兩個隔離替身反例，均只使用小型暫存資料；未跑完整 pytest、Docker、bundle 或真實 UART。工作樹維持乾淨。

## B 新發現

NO FINDINGS

## 既有碼待辦（不計入結論）

- 正式命令使用 `env -i` 時會清除入口 export 的 bundle pair；此問題在本輪起點已存在。
- 未改動的 `test_blackbox_sandbox_pair.py` 測試替身缺少預收集 plugin 與 pair 測試檔；實作者在起點重現其 `prepare=no`。本輪未重新執行整檔。
- sticky retarget、self-test flaky、Docker／systemd 與 Windows 原生驗收維持後續項。

## 對裁決的異議（不計入結論）

無。

結論：需修正