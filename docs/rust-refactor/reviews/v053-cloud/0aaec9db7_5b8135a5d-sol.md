> 審查者：gpt-6.2-astra（pi API，擁有者 2026-12-25 指定）

（pi API 額度用完，本次實際由 codex 訂閱的 gpt-6.2-astra 執行）

## A 前輪 finding 核對

無。

## B 新發現

1. **N7：未發現讀取者能看到半搬移的索引，也未發現結案後內容改變。** 正式路徑先在 reader 閘門內發布終態，解除閘門後同步全域索引，再收縮各 capture 的索引。搬移與讀取使用同一把鎖，搬移保留原順序。定向測試也確認下一筆 RX 能發布，既有 cursor、淘汰數及 `last_seq` 均維持原值。[封口順序](crates/sw-core/src/session_core.rs#L10447)、[索引搬移](crates/sw-pal/src/spool.rs#L913)、[讀取路徑](crates/sw-pal/src/spool.rs#L965)
2. **N8：未發現已受理的整理請求遺失，或請求處理完後 writer 無法退出。** 閒置整理完成後，writer 回鎖檢查 jobs、closed 與 `heap_release_pending`。屏障測試把結案請求放在整理完成與回鎖之間，確認原 writer 完成第二次整理、兩次至少相隔一秒，隨後退出。該測試本次實跑通過。[退出判定](crates/sw-pal/src/spool.rs#L444)、[屏障測試](crates/sw-pal/tests/v053_allocator.rs#L207)
3. **N11：本輪未增加顯式歸還點或閒置喚醒。** `5ff002e32` 在 Linux glibc daemon 採用 mmap 16 KiB、trim 32 KiB、pad 4 KiB。顯式整理仍由既有 spool writer 在佇列清空後處理；其他 session 同時繁忙、或尖峰期間 glibc 因 `free` 歸還頁面，仍有可能。配置器測試有下列兩個可重現的缺口。[配置入口](crates/sw-pal/src/daemon_allocator.rs#L10)、[writer 整理點](crates/sw-pal/src/spool.rs#L418)

**V053-5b8135a-1 [Medium] `crates/sw-pal/tests/v053_allocator.rs:120` — 頂端頁未歸還時，原回歸仍可通過。** 測試沿用 16 份 64 KiB 暫存，每份都高於新的 16 KiB mmap 分界。我在隔離測試程序把 trim 門檻提高到 2 MiB，使這筆 1 MiB 工作量不足以觸發 heap 頂端整理。維持產品 mmap 分界時，匿名頁為 `340 → 1424 → 404 KiB`，測試通過；同樣失效的 trim 設定，僅將 mmap 分界提高到 2 MiB，匿名頁就成為 `340 → 1364 → 1364 KiB`，原斷言如預期失敗。建議將此測試改為 128 份 8 KiB，維持 1 MiB 總量、逆序釋放及原有峰值與殘留上限，並確認配置來自 arena。這樣才能獨立守住頂端頁歸還。[測試與斷言](crates/sw-pal/tests/v053_allocator.rs#L116)

**V053-5b8135a-2 [Medium] `crates/sw-pal/src/daemon_allocator.rs:16` — 取消本輪定案的 mmap 分界，配置器五支回歸仍全綠。** 我在隔離測試程序只略過 `M_MMAP_THRESHOLD` 的設定，arena、trim、pad 維持產品值，實際仍是 5 passed。建議另在全新子程序驗證正式 `native_daemon()` 對中型配置的效果，例如控制既有空洞後，同時持有一批 32 KiB 配置，以 `mallinfo2().hblks` 核對 mmap 配置數有增加；以同一支測試確認略過該設定時轉紅。這與上一項分別保護 mmap 分界及 arena 歸還。[配置呼叫](crates/sw-pal/src/daemon_allocator.rs#L16)

**實跑紀錄。** 已逐一檢查 `0aaec9db7..5b8135a5d` 的兩個提交，無 merge commit，無新增或修改的 Python 測試檔。下表的 `light-slot` 均為 `~/b-log/rust-refactor/exec/v053/bin/light-slot`，`CARGO_TARGET_DIR` 均為 `~/.cache/serialwrap-cargo/solrev-v053-v053-mem-3-target`。故障注入只作用於測試程序。

| 條件 | 實際命令 | 最後結果 |
|---|---|---|
| 原版，配置器與 N8 | `light-slot cargo test --locked -p sw-pal --features test-fakes --test v053_allocator` | `test result: ok. 5 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 1.10s` |
| 原版，N7 | `light-slot cargo test --locked -p sw-core --features test-fakes --lib capture_compaction_releases_reader_gate_before_moving_slots` | `test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 280 filtered out; finished in 0.01s` |
| trim 2 MiB、mmap 16 KiB | `light-slot cargo test --locked -p sw-pal --features test-fakes --test v053_allocator daemon_releases_top_pages_after_temporary_allocations -- --exact --nocapture` | `test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 4 filtered out; finished in 0.00s` |
| trim、mmap 均為 2 MiB | 同上一命令 | `test result: FAILED. 0 passed; 1 failed; 0 ignored; 0 measured; 4 filtered out; finished in 0.00s`，Cargo rc=101 |
| 僅略過 mmap 分界設定 | `light-slot cargo test --locked -p sw-pal --features test-fakes --test v053_allocator` | `test result: ok. 5 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 1.10s` |

`5b8135a5d` 保留了 17 列 `INSUFFICIENT`。單次參考的 capture5 為 4,172 KiB，門檻為 2,970 KiB；16 KiB 命令 CPU 為 unset 的 1.6288 倍、v052 的 1.8934 倍。N12 尚未證實，正式低負載量測依裁決由編排者執行。[單次參考結果](docs/rust-memory-v053.md#L35)

兩個指定的 pi API 均回覆額度不足；本次由工作線回退的 Codex `gpt-6.2-astra` 執行。審查結束時工作樹乾淨。

## 既有碼待辦（不計入結論）

無。

## 對裁決的異議（不計入結論）

無。

結論：需修正