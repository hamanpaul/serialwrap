> 審查者：gpt-6.2-astra（pi API，擁有者 2026-12-25 指定）

（pi API 額度用完，本次實際由 codex 訂閱的 gpt-6.2-astra 執行）

## A 前輪 finding 核對

無。

## B 新發現

1. **G6／G3 資料隔離與讀回內容。** 本輪沒有新增跨命令或跨 session 的重用緩衝。RPC 回應取得內容的所有權，寫出後才釋放。實際 capture 經 `command.result_tail` 讀回後，內容、`next_chunk`、`dropped_chunks` 與序號均與讀回前相同，再次查詢也得到相同結果。未發現資料外洩、錯置或遺失。[回應寫出與釋放](crates/sw-daemon/src/framing.rs:374) · [實際 capture 的比對](crates/sw-daemon/tests/v053_spool_rpc.rs:205)
2. **並行。** `compact_index` 在同一把索引鎖內依序搬移槽位，解鎖後才取得 writer 佇列鎖。直接整理 heap 時也已放開佇列鎖。追查結案、查詢、淘汰與 reader 路徑，未發現新增的鎖順序反轉或內容遺失。查到兩個具體問題：產品會在 N7 禁止的範圍內持鎖搬移，而新增測試的全域配置計數可受到另一支測試干擾，詳見第 1、2 項 finding。[索引與佇列的取鎖順序](crates/sw-pal/src/spool.rs:921)
3. **計數與記憶體。** 原始 JSON 支持每命令 `mmap` 由 37.12 降至 1.23 次、全部配置由 5,956,453 降至 1,539,383 bytes。兩次候選 daemon CPU 為 6.20／5.85 ms，對應的 0.5.2 為 6.89／6.72 ms。五份 capture 的匿名記憶體為 4,056 → 2,496 KiB，候選另一次為 2,480 KiB。0／1／4／8 READY 的 712／1,264／2,344／3,928 KiB 也可逐筆核對。這些是參考樣本；console 回顯兩組比較一慢一快，尚不能據此判定 G5 正式通過。提交內的建置身分與因果歸屬另見第 3、4 項 finding。[原始計數](docs/rust-memory-v053-d6-counts.json:3)

已逐一核對 `2a73ec221..ef44eb06b` 六個提交，範圍內沒有 merge commit，也沒有新增或修改 Python 測試檔。以下測試均在 `ef44eb06b` 使用指定的 `CARGO_TARGET_DIR`，經 `light-slot` 依序實跑。工作樹乾淨。兩個指定模型的 pi API 均回報額度不足，本次執行紀錄顯示由編排器轉至 Codex 訂閱的 `gpt-6.2-astra`。[執行紀錄](~/b-log/rust-refactor/exec/v053/chain-mem/d6-tradeoff/sol-2a73ec221_ef44eb06b.log:2)

| 實際測試命令 | 最後一行結果 |
|---|---|
| `light-slot cargo test -p sw-daemon --features test-fakes --test v053_read_back` | `test result: ok. 4 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.02s` |
| `light-slot cargo test -p sw-daemon --features test-fakes --test v053_spool_rpc d6_read_back_releases_heap_without_changing_the_capture` | `test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 2 filtered out; finished in 0.13s` |
| `light-slot cargo test -p sw-pal --lib compact_index_tests` | `test result: ok. 3 passed; 0 failed; 0 ignored; 0 measured; 136 filtered out; finished in 0.00s` |
| `light-slot cargo test -p sw-core --lib command_completion` | `test result: ok. 46 passed; 0 failed; 0 ignored; 0 measured; 116 filtered out; finished in 6.20s` |

**V053-ef44eb0-1 [Medium] — 索引收縮違反 N7 的 64 KiB 下限。** `b1f0c89b7` 將門檻改成 24 KiB。新增且實跑通過的案例恰好證實差異：容量 2,048、保留 1,074 個 32-byte 槽位，可省 31,168 bytes。依 N7 應保留容量 2,048，實際卻持鎖搬移 1,074 槽，容量變成 1,074。修法是恢復「至少四分之一且至少 64 KiB」兩個條件，將此案例改為驗證不配置、不搬移且順序不變，並同步修正文檔的 D6 敘述。[門檻 `spool.rs:1055`](crates/sw-pal/src/spool.rs:1055) · [案例 `spool.rs:1089`](crates/sw-pal/src/spool.rs:1089)

**V053-ef44eb0-2 [Medium] — 配置計數的鎖比被計數的回應先釋放，可使正確實作測紅。** `serve` 在 `TURN` 鎖內解析回應，卻把含 4,093-byte 字串的 `Vec<PyValue>` 帶出鎖外。具體交錯是 `response_assembly_moves_the_content` 取得含 100 段的回應，隨即在丟棄前被暫停；此時 `finished_read_back_is_released_after_the_last_page_is_written` 可以取得鎖。後者釋放自己的內容後，全行程 `LIVE_CHUNKS` 仍包含前一支的 100 段，預期 `[(3, 0)]` 可讀到 `[(3, 100)]`。本次四項皆綠，此交錯由鎖與物件生命週期確認。修法是讓 `serve` 在鎖內完成回應檢查並丟棄所有已解析內容，只帶出行數、鍵順序及計數等摘要。[鎖與回傳值 `v053_read_back.rs:89`](crates/sw-daemon/tests/v053_read_back.rs:89) · [全域計數斷言 `v053_read_back.rs:117`](crates/sw-daemon/tests/v053_read_back.rs:117)

**V053-ef44eb0-3 [Medium] — 提交內的量測證據不足以從候選執行檔追溯到來源 commit。** JSON 只把 `cand` 對應到執行檔 SHA-256 `1a5eeda5…`。實作者回報量的是 `b1f0c89b7`，但提交內沒有把該雜湊與 revision 綁在一起的建置紀錄。`base` 也顯示兩種身分有區分的必要：文件寫分支起點 `2a73ec221`，指定且實測雜湊相符的 baseline bundle，其 manifest 記的是 `9373c8529`。這是 brief 指定的比較執行檔，數值可沿用。修法是從既有 bundle manifest 保存三組 `git_revision` 與 daemon SHA-256，並分欄標示分支起點、實測 revision 與審查 HEAD；不必重跑量測。[計數檔 `rust-memory-v053-d6-counts.json:3`](docs/rust-memory-v053-d6-counts.json:3) · [baseline manifest 的 revision 與雜湊](~/b-log/rust-refactor/exec/v053/bench-bins/bundle-9373c8529/versions/0.5.2/release-manifest.json:21)

**V053-ef44eb0-4 [Low] — 文件把總量的差值寫成逐筆配置與 `mmap` 的對應。** 兩版全部配置相減確為約 4.42 MB，但來源直方圖最多保留 40 項，系統呼叫則另以 40 個命令彙總。這兩份資料可支持位置表是主要來源，無法逐張判定「每張都是一次映射」或把全部 4.42 MB 都歸給表列來源。修法是分別寫出全部配置的淨差、可直接辨識的來源與 `mmap` 淨差，將逐筆映射關係標為推論。[`rust-memory-v053.md:135`](docs/rust-memory-v053.md:135) · [直方圖截斷說明 `rust-memory-v053.md:146`](docs/rust-memory-v053.md:146)

## 既有碼待辦（不計入結論）

無。

## 對裁決的異議（不計入結論）

無。

結論：需修正