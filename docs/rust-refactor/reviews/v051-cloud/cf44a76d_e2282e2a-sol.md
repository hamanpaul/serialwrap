> 審查者：codex gpt-6.1-terra xhigh（擁有者 2026-11-23 指定）

## A 前輪 finding 核對

本輪確認 `cf44a76d..e2282e2a` 只有 L1 鎖檔三處刪除；其餘前輪修正未被本輪差異改動。

| 編號 | 原嚴重度 | 狀態 | 累計未修輪數 | 說明 |
|---|---|---|---:|---|
| V051-1ec1992-1 | High | 已修 `e2282e2a` | 0 | 三個 Python 必要集合已移除 DF-23 節點；selector 仍明確排除，Rust B 保留。 |
| V051-1ec1992-2 | High | 已修 `914fe072` | 0 | 20 次受限條件驗收紀錄及測試來源保留。 |
| V051-1ec1992-3 | Low | 已修 `914fe072` | 0 | 未重新加入撤回的描述。 |
| V051-914fe07-1 | Medium | 已修 `f06eb10b` | 0 | JUnit 缺漏判斷保留。 |
| V051-854e1bb-1 | High | 已修 `833c8fc7` | 0 | 掃描觀測器保留。 |
| V051-854e1bb-2 | High | 已修 `853153af` | 0 | 未重新引入該測試 hook。 |
| V051-854e1bb-3 | Medium | 已修 `833c8fc7` | 0 | 修正保留。 |
| V051-854e1bb-4 | Medium | 已修 `833c8fc7` | 0 | console 診斷路徑保留。 |
| V051-fb0f1c2-1 | High | 已修 `a289fc19` | 0 | 來源隔離修正保留。 |
| V051-d7096a5-1 | High | 已修 `c9ec63be` | 0 | 收集矩陣與入口保留；本輪驗收紅燈另見 C、B。 |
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
| V051-9aee2b1-2 | High | 依裁決不處理 | 0 | 原證據缺口依編排者裁決結案。 |
| V051-82e3aed-1 | High | 已修 `9e623d15` | 0 | 收尾後精確狀態判準保留。 |
| V051-82e3aed-2 | High | 依裁決不處理 | 0 | 原證據缺口依編排者裁決結案。 |
| V051-72942da-1 | High | 已修 `9e623d15` | 0 | `RECOVERING` 與零重開斷言保留。 |
| V051-72942da-2 | High | 依裁決不處理 | 0 | 原證據缺口依編排者裁決結案。 |
| V051-9e623d1-1 | Medium | 已修 `51fcbf02` | 0 | 兩個 guard 仍位於 scoped closure 內。 |
| V051-cf44a76-1 | High | 已修 `e2282e2a` | 0 | 三個 Python 集合與 selector 已一致；Rust B 與 Stage 3 節點保留。L1／P7 測試有執行，但完整收集回歸仍因 Stage 3 owner 斷言失敗，已列 SPEC-GAPS。 |
| V051-cf44a76-2 | High | 已修 `e2282e2a` | 0 | 指定命令已於修正後 HEAD 執行並回報；pytest 有失敗，不能稱全綠。 |
| V051-cf44a76-3 | High | 未修 | 1 | 已執行多數本包相關 pytest，但漏掉本包修改過的 UART bridge 測試；20 個 sandbox 替身失敗也未列入要求的 SPEC-GAPS。見 B。 |

## C 完整性核對

| 項目 | 狀態 | 證據 |
|---|---|---|
| Fetch 並以 no-ff 合併 main | 完成 `cf44a76d` | 前輪執行紀錄有 fetch；merge parents 為 `51fcbf02`、`f8f9ad81`。 |
| BC 衝突 | 完成 `cf44a76d` | revision 為 26；合併訊息記錄以 main 為底並保留 DF-23 修訂；契約檢查紀錄通過。 |
| L1 聯集與結構檢查 | 完成 `cf44a76d`、`e2282e2a` | 前輪核對 merge 為兩 parent 聯集；本輪依 OD-115 後續裁決，僅從三個 Python 集合移除指定節點。`regen_lock --check` 紀錄通過。 |
| 其他衝突與既有斷言 | 部分完成 | 前輪重建僅有 BC 與 L1 衝突；兩個 P7 owner／集合斷言仍失敗，已在實作者 SPEC-GAPS 附原因。 |
| 衝突標記與 merge 訊息 | 完成 `cf44a76d` | 前輪已掃描合併變更路徑；merge 訊息列出兩檔處理方式。本輪差異檢查通過。 |
| 合併後驗收 | 部分完成 | policy、契約、鎖檔、生成器、cfg 與指定 Cargo 檢查有通過紀錄；pytest 為 **599 passed、22 failed、13 skipped、2 deselected**。兩個 P7 失敗已列 SPEC-GAPS；另有本包測試漏跑與 20 個 sandbox 失敗未列 SPEC-GAPS，見 B。 |
| 不處理 self-test 偶發 | 完成 `cf44a76d` | 合併帶入測試檔；後續修正僅改 L1 鎖。合併後可列出 8 個 self-test 節點。 |
| 衝突表、驗收與 SHA 回報 | 完成 `e2282e2a` | 實作者回報列出衝突表、命令結果、SPEC-GAPS 與完整 SHA；驗收缺項另列 B。 |

## B 新發現

**V051-e2282e2-1 [High]** [驗收紀錄](~/.cache/serialwrap-cargo/v051-ci-thin/ci-thin-m1-round2/pytest-changed-and-required.log:1) — brief 要求在合併後 HEAD 執行本包修改過的 pytest 檔，但 `22685ed9` 修改的 [UART bridge 測試](tools/uart_stdio_bridge/tests/test_writer.py:748) 未出現在該命令；我也未在本輪執行紀錄找到它的合併後實跑結果。實作者回報的 SPEC-GAPS 沒有列此缺項，因此目前無法用現有紀錄確認該檔在合併後通過。

**確切修法：**在最終 HEAD 執行該測試檔，記錄 HEAD、命令與結果；若受限制無法執行，列入 SPEC-GAPS 並說明原因。

**V051-e2282e2-2 [High]** [pytest 失敗摘要](~/.cache/serialwrap-cargo/v051-ci-thin/ci-thin-m1-round2/pytest-changed-and-required.log:1160) — 本包相關的 `test_blackbox_sandbox_pair.py` 有 20 個失敗。實作者已說明替身缺少預收集 plugin／pair fixture，但把它放在「既有碼待辦」，沒有依前輪 finding 明確要求列入 SPEC-GAPS。這些失敗並非證明由本輪三處鎖檔刪除引入；問題是要求的驗收缺口尚未依指定方式交付。

**確切修法：**將 20 個失敗、實際結果與替身原因列入 SPEC-GAPS；若要在本包內排除缺口，須先取得相應範圍裁決，再修正並重跑，不得把失敗當成通過。

## 既有碼待辦（不計入結論）

- `env -i` 會清除入口 export 的 bundle pair。
- sandbox pair 測試替身缺少可用的預收集 plugin／pair fixture。其驗收紀錄的交付缺口另列 B。
- P7 owner 與 Stage 3 節點歸屬、OD-105 節點在 Python 全套集合中的差異，實作者已列 SPEC-GAPS，待編排者裁決。
- self-test 偶發與 Docker、systemd、Windows 原生驗收屬後續項。

## 對裁決的異議（不計入結論）

無。

本次審查未修改檔案，也未執行 pytest、Cargo、Docker 或 bundle；以上測試結果來自核對的實作者紀錄與 commit。

結論：需修正