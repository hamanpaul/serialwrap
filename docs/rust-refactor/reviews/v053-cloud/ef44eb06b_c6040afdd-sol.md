> 審查者：gpt-6.2-astra（pi API，擁有者 2026-12-25 指定）

（pi API 額度用完，本次實際由 codex 訂閱的 gpt-6.2-astra 執行）

## A 前輪 finding 核對

| 編號 | 原嚴重度 | 狀態 | 累計未修輪數 | 說明 |
|---|---|---|---:|---|
| V053-ef44eb0-1 | Medium | 已修 `b0830a7fb` | 0 | `compact_slots` 已恢復 N7 的雙門檻。容量 2,048、保留 1,074 槽的案例只省 31,168 bytes，實跑確認未呼叫配置函式，容量、起始位址與元素順序均維持原值。[門檻與回歸測試](crates/sw-pal/src/spool.rs:1060) |
| V053-ef44eb0-2 | Medium | 已修 `abc2f5fd5` | 0 | `serve` 在 `TURN` 鎖內逐頁核對內容，解析出的內容段也在鎖內釋放。新回歸刻意保留第一次呼叫的結果，再執行第二次讀回，釋放通知仍為 `[(3, 0)]`。整檔 5 項實跑通過。[摘要與釋放斷言](crates/sw-daemon/tests/v053_read_back.rs:101) |
| V053-ef44eb0-3 | Medium | 已修 `b7d10c8f9` | 0 | 提交已將四組量測標籤分別綁定完整 revision、daemon 與 CLI 的 SHA-256，並區分分支起點、前輪審查 HEAD 與第二輪量測版。本次另對 `v052`、`base` 的 manifest 和兩支實際執行檔重算雜湊，均一致。`cand`、`cand2` 核到提交內的建置紀錄，未獨立重算這兩組執行檔。[建置身分](docs/rust-memory-v053-d6-counts.json:3) |
| V053-ef44eb0-4 | Low | 依裁決不處理 | 0 | 編排者將 Low 收入 backlog。原文仍將 4.42 MB 淨差全歸給位置表，並將每張表對應到一次映射。`6680087f7` 修的是背景擷取匿名頁的歸因，未修此項。[配置與映射的原文](docs/rust-memory-v053.md:150) |

## B 新發現

1. **G6／G3 資料隔離與讀回。** 本輪唯一的產品變更是索引收縮門檻，未引入跨命令或跨 session 共用的內容緩衝。實際 capture 經 `command.result_tail` 讀回後，`chunks`、`next_chunk`、`dropped_chunks`、狀態與首末序號均與讀回前一致，再查一次也得到相同結果。未發現本輪造成資料外洩、錯置或遺失。[RPC 逐欄比對](crates/sw-daemon/tests/v053_spool_rpc.rs:199)
2. **並行。** 結案整理在索引鎖內判斷是否搬移，離開該鎖才請求 writer 整理。查詢在同一把索引鎖內取得內容或落地檔的 `Arc`，淘汰在鎖外釋放檔案參考。本輪只縮小會搬移的範圍，未增加巢狀取鎖，也未改動 reader 所持資料的生命週期。[整理與入列](crates/sw-pal/src/spool.rs:921) · [淘汰與讀取](crates/sw-pal/src/spool.rs:957)
3. **計數與記憶體。** 第二輪同時段的起點與候選分別為 4,060、2,680 KiB，候選距 2,970 KiB 門檻有 290 KiB，餘裕 9.76%。另一次掛探針的候選快照為 1,179,098 bytes 存活配置，高於起點的 1,110,779 bytes。16 KiB 命令、配置直方圖與 READY 等舊樣本在前後兩版 JSON 中一致，仍屬第一輪候選；第二輪只補量五份背景擷取。正式 G5 回顯與延遲仍待編排者量測。匿名頁差值的歸因有一項 Low，詳見下方。[第二輪原始樣本](docs/rust-memory-v053-d6-counts.json:2963) · [量測版本對照](docs/rust-memory-v053.md:135)

逐一核對了 `ef44eb06b..c6040afdd` 的五個提交，範圍內無 merge commit，無新增或修改的 Python 測試檔。工作樹在驗證後乾淨。依本輪執行紀錄，pi API 額度用完，編排器改由 Codex 訂閱的 `gpt-6.2-astra` 執行。[本輪執行紀錄](~/b-log/rust-refactor/exec/v053/chain-mem/d6-tradeoff/sol-ef44eb06b_c6040afdd.log:2)

下列命令均使用指定的 `CARGO_TARGET_DIR`，經 `~/b-log/rust-refactor/exec/v053/bin/light-slot` 依序執行。前三組共 9 項通過，末列專門驗證舊測試名稱。

| 實際命令 | 最後一行結果 |
|---|---|
| `light-slot cargo test -p sw-pal --lib compact_index_tests` | `test result: ok. 3 passed; 0 failed; 0 ignored; 0 measured; 136 filtered out; finished in 0.00s` |
| `light-slot cargo test -p sw-daemon --features test-fakes --test v053_read_back` | `test result: ok. 5 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.04s` |
| `light-slot cargo test -p sw-daemon --features test-fakes --test v053_spool_rpc d6_read_back_releases_heap_without_changing_the_capture` | `test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 2 filtered out; finished in 0.13s` |
| `light-slot cargo test -p sw-pal --lib finished_ten_megabyte_capture_returns_its_unused_index` | `test result: ok. 0 passed; 0 failed; 0 ignored; 0 measured; 139 filtered out; finished in 0.00s` |

**V053-c6040af-1 [Low] — 舊測試名稱現在會成功執行零項。** `b0830a7fb` 更改了前輪新增的測試名稱。沿用原名定向重跑，預期執行一次 N7 回歸，實際得到 `0 passed` 且退出成功。該節點尚未進 L1 鎖，新名稱下的斷言已實跑通過。依 brief 保留測試名稱的要求，修法是恢復原函式名，保留本輪驗證不配置、不搬移與順序不變的斷言，以註解說明歷史名稱。[spool.rs:1087](crates/sw-pal/src/spool.rs:1087)

**V053-c6040af-2 [Low] — 文件將存活配置差額直接歸入匿名頁差額。** 兩輪未掛探針的匿名頁相差 `2,680 − 2,496 = 184 KiB`。另兩次掛探針的索引配置相差 `327,680 − 166,080 = 161,600 bytes`，約 158 KiB。兩個差值都算得對，但分開執行的快照無法證明 184 KiB 匿名頁差額中有 158 KiB 來自索引。將兩個差值分句陳述，並將索引對匿名頁差額的貢獻標為未分離量測，即可保留數字與門檻結論。[rust-memory-v053.md:224](docs/rust-memory-v053.md:224)

## 既有碼待辦（不計入結論）

無。

## 對裁決的異議（不計入結論）

無。

結論：可放行