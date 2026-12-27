> 審查者：gpt-6.2-astra（pi API，擁有者 2026-12-25 指定）

（pi API 額度用完，本次實際由 codex 訂閱的 gpt-6.2-astra 執行）

## A 前輪 finding 核對

| 編號 | 原嚴重度 | 狀態 | 累計未修輪數 | 說明 |
|---|---|---|---:|---|
| V053-ab3fc06-1 | Medium | 未修 | 1 | `4b35ce9b7` 已補上 `v052` 基準、160 條 regex 與長行遮罩，115200／bootquiet 也沿用正確的分支起點。仍缺獨立的 **131,072 字元視窗 CPU ms／命令**。既有 E6 對同一條 `cat 131072` 執行 30 次，逐次核對 stdout 與 `partial`，另列 4 MB 大輸出的 CPU ms／MB。本輪把後者填入 `window131072`，因此 `1.034710` 只回答大輸出這一列。應保留該數字，另以 `v052` 與候選各跑一次既有視窗情境，並更新目前將兩列綁在一起的測試。[既有 E6 兩列定義](./docs/rust-link-size.md#L500) · [既有量測腳本](/tmp/sw.9fOR9q/e6-reference.py:21) · [本輪對應](./scripts/rust/bench_v053/reference.py#L25) · [回歸斷言](./tests/test_bench_v053_reference.py#L22) |

## B 新發現

本輪逐筆核對 `ab3fc0645..4b35ce9b7`，共一筆提交，無 merge。實際審查者為工作線 pi 包裝器回退後的 Codex 訂閱 `gpt-6.2-astra`。結束時工作樹乾淨。

| 指定審查項目 | 核對結果 |
|---|---|
| 1. E12 穩定性與重複鍵 | 本輪沒有改動產品排序呼叫點、比較器或有序表插入順序。前輪對相同鍵維持輸入順序、重複鍵由最後一筆覆寫的結論仍適用。 |
| 2. 無小上限資料的複雜度 | 本輪沒有改動 WAL 索引、輸出視窗或命令歷史的演算法，未引入產品路徑的平方時間處理。 |
| 3. E10 正式體積 | 已核對正式 Stage 2 manifest、實體檔案大小與 SHA-256。兩支執行檔均來自 `7fb5fedd9`。daemon 為 **4,971,776 B**，低於 E10 目標 **8,224 B**；CLI 為 **3,544,992 B**。本輪沿用該 bundle。[正式 manifest](/tmp/sw.VpK25Z/bundle/versions/0.5.2/release-manifest.json) · [size-gate 紀錄](/tmp/sw.nCtq3r/size-gate.log) |
| 4. E6 原始數字與熱路徑 | 已從 raw 重算全部十列比值，並核對三組執行檔與沿用原始檔的 SHA-256。新增的 12 個 worker 均無回報錯誤。console 回顯 **1.177910** 高於 1.10，文件維持 `INSUFFICIENT`，符合 E14 單次參考的用途。獨立視窗情境仍缺，詳 A。超過 512 筆命令才走的歷史淘汰排序也未取樣，文件已明列此限制。事件列的排空證據另見 B-1。[本輪 raw](/tmp/sw.nCtq3r/e6-complete/raw.json) · [摘要](/tmp/sw.nCtq3r/e6-complete/summary.json) · [適用範圍](./docs/rust-link-size.md#L167) |
| 5. E8 輸出與診斷 | 本輪只改量測工具、測試、文件與 fragment。既有 `WorkerRunner` 呼叫仍預設啟動原 worker 模組。產品 help、錯誤訊息、JSON、WAL、正式 judge 與門檻均無 diff。[runner 預設值](./scripts/rust/bench_v053/runner.py#L64) |
| 6. 可重現建置 | 直接比較留存的正式與強制重建產物，兩支執行檔、兩份 `.debug` 與 `SYMBOLS.json` 共 **5/5 逐位元組相同**。證據適用於 `7fb5fedd9` 同一環境與建置路徑；本輪未重建。[重建紀錄](/tmp/sw.VpK25Z/repro-comparison.json) |

本輪實跑如下。`light-slot` 為 `~/b-log/rust-refactor/exec/v053/bin/light-slot`，兩次依序執行，均載入專案 `conftest.py`。

| 實際命令 | 最後一行 |
|---|---|
| `light-slot python3 -m pytest -q -p no:cacheprovider tests/test_bench_v053_reference.py` | `9 passed in 0.19s` |
| `light-slot python3 -m pytest -q -p no:cacheprovider tests/test_release_link_profile.py tests/test_changelog_fragments.py` | `18 passed in 0.27s` |

**V053-4b35ce9-1 [Medium] `scripts/rust/bench_v053/reference.py:91` — matcher 尚有工作時，事件量測可以提早結束。** 現行 canary 匹配一般負載的第一批資料，候選留存紀錄顯示它在 `wal_seq=5` 就已完成。若 matcher 在尾段尚有待處理行時阻塞 0.9 秒，且 daemon 在連續兩個 0.4 秒區間各使用不到 3 ms CPU，量測迴圈就會結束。此時規則均已載入、早期 canary 已完成，也可以沒有任何丟行或失敗紀錄，`event_report` 因此接受樣本，尾段恢復後的 CPU 卻未計入。這會影響 `0.932671` 可以支持的結論；現有資料無法判定本次樣本是否真的少算。修法是在負載末尾追加唯一標記，讓 canary 只匹配該標記，等它完成後才取 CPU 終值，並保留丟行與失敗檢查。既有 E6 腳本已有這條等待路徑。[量測終止條件](./scripts/rust/bench_v053/reference.py#L84) · [候選 canary 紀錄](/tmp/sw.phipw224/ev/run/events.ndjson:164) · [既有尾端標記做法](/tmp/sw.9fOR9q/e6-reference.py:80)

**V053-4b35ce9-2 [Medium] `scripts/rust/bench_v053/reference.py:168` — 必填樣本缺值時，入口仍以成功結束。** 我在記憶體中讀入本輪 raw，只移除沿用樣本的 `rx_bootquiet.base.values["rx.cpu_ms_per_mb.bootquiet"]`。實際得到 `base=None`、`ratio=None`、`errors={}`，入口依此計算的退出碼為 `0`。呼叫端無法從退出碼分辨完整的單次參考與漏收一列的結果。應在彙整時逐列檢查兩側必填數值，缺值時將情境、側別與 metric 寫入 `errors`，保留 raw 和 `INSUFFICIENT`，以非零結束。補一支只刪除一側必填鍵的測試即可固定此行為。[彙整邏輯](./scripts/rust/bench_v053/reference.py#L168) · [退出碼](./scripts/rust/bench_v053/reference.py#L208)

## 既有碼待辦（不計入結論）

`test_idle_conn4_records_raw_counters_without_weakening_missing_thread_guard[False/True]` 在起點及本輪留存紀錄均因 `ping 缺少 pong` 失敗。本輪未修改該測試或其檢查邏輯，也未將兩支計為通過。[起點紀錄](/tmp/sw.nCtq3r/runner-baseline.log) · [本輪紀錄](/tmp/sw.nCtq3r/runner-tests.log)

## 對裁決的異議（不計入結論）

無。

結論：需修正