> 審查者：gpt-6.2-astra（pi API，擁有者 2026-12-25 指定）

（pi API 額度用完，本次實際由 codex 訂閱的 gpt-6.2-astra 執行）

## A 前輪 finding 核對

無。

## B 新發現

| 審查項目 | 核對結果 |
|---|---|
| 1. E12 穩定性與重複鍵 | 通過。逐一核對 `897152817` 的排序呼叫點，原比較欄位、升降冪與次要鍵均保留。共用排序在比較相等時依原索引定序，因此同完成時間的命令、同 `act_no` 的裝置列、同平台優先序的 YAML template 都維持輸入順序。`8666d7b8b`、`7fb5fedd9` 的有序表按原迭代順序插入，重複 rule ID、COM、裝置 ID、服務屬性與轉大寫後的環境鍵均由最後一筆值覆寫。裝置差異仍先列新增／移除，再列變更。[排序實作](./crates/sw-proto/src/sort.rs#L25) · [裝置差異](./crates/sw-pal/src/device_watcher.rs#L222) |
| 2. 無小上限資料的複雜度 | 通過。索引排序為 O(n log n)。沿排列環每交換一次，至少有一個元素抵達最終位置，故套用排列合計 O(n)。逐筆建立 `BTreeMap` 為 O(n log n)。16,384 元素的定向測試同時核對完整輸出與比較次數上限。[排列套用](./crates/sw-proto/src/sort.rs#L29) · [測試](./crates/sw-proto/tests/v053_sort.rs#L29) |
| 3. E10 正式體積 | 通過。Stage 2 release manifest 的 CLI、daemon 均指向 `7fb5fedd9`。實讀 bundle 執行檔，daemon **4,971,776 B**、CLI **3,544,992 B**，雜湊與量測輸入一致。daemon 低於 E10 目標 **8,224 B**。最後一筆 `ab3fc0645` 只改文件與 fragment。[正式 manifest](/tmp/sw.VpK25Z/bundle/versions/0.5.2/release-manifest.json) · [size-gate 紀錄](/tmp/sw.VpK25Z/size-gate.log) |
| 4. E6 原始資料與熱路徑 | 八個已刊比值均可由原始資料重算，六個情境、兩版共十二個 worker 的 `errors` 均為空。16 KB 命令 **1.180283**、console 回顯 **1.126583** 均是相對 `e68189dcd` 的單次值。E6 指定基準及三個情境的缺口見下方 finding。此外，命令延遲情境為 5 次暖機加 100 次取樣，未涵蓋超過 512 筆後才啟用的命令歷史淘汰排序；現有數字無法判定該路徑快慢。[原始資料](/tmp/sw.VpK25Z/e6/raw.json) · [命令取樣](./scripts/rust/bench_v053/scenarios.py#L315) · [歷史淘汰](./crates/sw-core/src/arbiter.rs#L1010) |
| 5. E8 輸出與診斷 | 未發現本輪改動造成對外差異。最終 diff 保留 JSON 鍵排序及 YAML 非全序比較器原路徑。服務屬性仍只切第一個 `=` 並對鍵值做 `trim`。help、錯誤文字、WAL 格式、凍結鎖與 gate 判準均無變更。此項依逐筆 diff 與定向測試核對。[JSON 鍵排序](./crates/sw-proto/src/pyjson.rs#L617) · [屬性解析](./crates/sw-pal/src/service_ctl.rs#L546) |
| 6. E8 可重現建置 | 通過。直接比較留存的正式與強制重建產物，兩支執行檔、兩份 `.debug` 與 `SYMBOLS.json` **5/5 逐位元組相同**。證據範圍為相同提交、環境與建置路徑。[重建比較紀錄](/tmp/sw.VpK25Z/repro-comparison.json) |

**V053-ab3fc06-1 [Medium] `docs/rust-link-size.md:137` — E14 要求的單次 E6 參考缺少指定基準與三個情境。** 例如查詢「候選 `7fb5fedd9` 相對 `bench-bins/v052`，套用 160 條 regex 規則持續收資料的 CPU ms/MB」，預期可取得兩側樣本及單次比值。實際上量測腳本固定使用 `bundle-e68189dcd`，情境清單也沒有 160 條規則、長行遮罩或 131,072 字元視窗。原始資料無法回答這三項，文件所稱「每個既有情境」因而超出證據範圍。確切修法是保留現有分支前後對照，另以 `v052` 為 E6 指定列補齊單次參考，納入上述三項；115200 RX 與開機靜默沿用本段起點。更新原始資料、執行檔雜湊與第 5 節，維持 `INSUFFICIENT`，正式多輪量測依 E14 由編排者執行。[本輪文件](./docs/rust-link-size.md#L137) · [量測腳本](/tmp/sw.VpK25Z/e6-reference.py:10) · [既有情境與單位](./docs/rust-link-size.md#L475)

**本輪實跑。** 下表的 `light-slot` 為 `~/b-log/rust-refactor/exec/v053/bin/light-slot`，依序執行。Cargo 使用指定的 `CARGO_TARGET_DIR`。本輪 diff 沒有新增或修改 Python 測試檔。

| 實際命令 | 最後一行結果 |
|---|---|
| `light-slot cargo test --locked -p sw-proto --features test-fakes --test v053_sort` | `test result: ok. 4 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.01s` |
| `light-slot python3 -m pytest -q -p no:cacheprovider tests/test_release_link_profile.py tests/test_changelog_fragments.py` | `18 passed in 0.28s` |
| `light-slot cargo test --locked -p sw-pal --features test-fakes --lib snapshot_index_keeps_sorted_ids_and_last_duplicate` | `test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 177 filtered out; finished in 0.00s` |
| `light-slot cargo test --locked -p sw-pal --features test-fakes --lib key_values_keep_last_duplicate_and_split_only_first_equals` | `test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 177 filtered out; finished in 0.00s` |

本次逐筆審查範圍為 `e68189dcd..ab3fc0645`，共四筆提交，無 merge；結束時工作樹乾淨。兩個指定的 pi API 均因額度不足未產出報告，本報告由工作線 fallback 的 Codex `gpt-6.2-astra` 完成。實作者整包 daemon 紀錄中的兩支 `handoff_stop` 仍為 FAIL，錯誤分別符合 brief 列出的特製 CLI 與 manifest 缺件例外。[daemon 測試紀錄](/tmp/sw.VpK25Z/daemon-tests.log)

## 既有碼待辦（不計入結論）

無。

## 對裁決的異議（不計入結論）

無。

結論：需修正