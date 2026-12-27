> 審查者：gpt-6.2-astra（pi API，擁有者 2026-12-25 指定）

（pi API 額度用完，本次實際由 codex 訂閱的 gpt-6.2-astra 執行）

## A 前輪 finding 核對

無。

## B 新發現

1. **N3｜未發現資料遺失、阻塞或回應改變的具體反例。** 已逐一核對 `a16e225a0`、`a752d4c45`，範圍內沒有 merge commit。唯一的產品行為變更，是 Linux glibc 的 `serialwrapd` 在建立平台能力與工作執行緒前呼叫 `mallopt(M_ARENA_MAX, 2)`。定向測試驗過 16 條執行緒同時保留的配置內容；尖峰 RX、命令和 console 回顯仍缺候選實測。[daemon 正式入口](crates/sw-daemon/src/main.rs:16) · [arena 設定](crates/sw-pal/src/daemon_allocator.rs:12)
2. **N6｜本輪沒有調整 stack 大小。** 1 至 8 READY 的 stack 常駐頁由 384 增至 1,592 KiB，平均增加約 173 KiB/session；這項觀測不能用來推定最深 stack 用量。產品只限制後續建立的 arena 數量，頁面仍由 glibc 決定何時歸還。8 READY 的 6,912 → 5,908 KiB 來自**起點探針**收到訊號後執行 `malloc_trim(0)`，產品路徑沒有這個呼叫。[來源表](docs/rust-memory-v053.md:24) · [trim 探針](~/prj_pri/serialwrap-worktrees/v053-mem/target/v053-mem-round1/trim_probe.c:17)
3. **數字｜起點匿名頁可重算，候選改善量無法判定。** 從四份原始 smaps 加總得到 1,088／2,376／4,236／6,824 KiB；1 至 8 READY 每增加一個 session 約增加 635 KiB，其中 arena 映射約 451 KiB。四輪 benchmark 的 0／1／4／8 session 匿名頁中位數為 1,086／2,362／4,296／6,946 KiB，13 列均為 `INVALID`。已核對兩支起點執行檔的 SHA-256。量測期間 checkout 從 `8af0f4fc3` 變為 `a16e225a0` 且結束時為 dirty，報告保留了這項紀錄。heap dump 可重算出文件所列約 97 KiB/session，但探針有下述漏記時序。[四輪原始報告](~/prj_pri/serialwrap-worktrees/v053-mem/target/v053-mem-round1/before-memory/before.json) · [原始快照與探針](~/prj_pri/serialwrap-worktrees/v053-mem/target/v053-mem-round1/)

**實跑命令與最後一行**

```bash
CARGO_TARGET_DIR=~/.cache/serialwrap-cargo/solrev-v053-v053-mem-3-target ~/b-log/rust-refactor/exec/v053/bin/light-slot cargo test -p sw-pal --test v053_allocator
# test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.05s

PYTHONDONTWRITEBYTECODE=1 ~/b-log/rust-refactor/exec/v053/bin/light-slot python3 -m pytest -q -p no:cacheprovider tests/test_changelog_fragments.py
# 1 passed in 0.19s
```

起點紅燈紀錄明列 18 個 arena；本次在 `a752d4c45` 重跑候選，通過 `1..=2` 斷言。本輪沒有新增或修改 Python 測試檔。指定的 pi API 模型 `gpt-6.2-astra` 與 `claude-fable-5-2` 均因額度不足未產出報告，以下為本次 Codex 唯讀核對結果。工作樹乾淨。[起點紅燈紀錄](~/prj_pri/serialwrap-worktrees/v053-mem/target/v053-mem-round1/arena-red.log)

**V053-a752d4c-1 [Medium]** [docs/rust-memory-v053.md:85](docs/rust-memory-v053.md:85) — **候選缺少 D5 驗收所需的前後數據。** 以 8 READY 為例，預期能從候選 release 原始資料判定匿名頁是否 ≤4,950 KiB；目前只有起點中位數 6,946 KiB，`after-bin/` 為空。全速 RX、大輸出命令、console 回顯及命令總時間也都算不出候選／起點比值。這是驗收證據缺口，尚無實測顯示候選超標。修法是保留兩側 commit 與執行檔雜湊，完成 `memory`、`rx`、`command`、`rpc` 四組交錯量測，逐列列出匿名門檻及 N4 的 1.05 倍判定；匿名頁未達的情境再補候選來源與大小。候選 `sw-core`、`sw-daemon` 整包測試亦待完成。[派工取消紀錄](~/prj_pri/serialwrap-worktrees/v053-mem/target/v053-mem-round1/dispatch-blocked.json)

**V053-a752d4c-2 [Medium]** [docs/rust-memory-v053.md:42](docs/rust-memory-v053.md:42) — **存活配置探針在跨執行緒重用位址時會漏記。** A 執行 `realloc(p, n)` 並搬到 `q` 後，glibc 已可重用 `p`。若 B 在 A 更新追蹤表前取得 `p` 並登記新配置，A 隨後呼叫 `record(p, 0, 1)`，便可能刪掉 B 的紀錄。兩份配置仍存活，dump 卻只列 `q`，而 `missed` 仍可為 0。無法從既有 dump 判定這四次取樣是否命中該時序。修法是讓 `realloc` 與新舊位址的追蹤表更新，對其他登記及 dump 成為同一個不可分割的操作，並保留 `realloc` 失敗時的舊紀錄；以固定順序的位址重用案例驗證後重取 heap 表。smaps 的匿名頁統計獨立於此探針。[探針的 realloc 與登記順序](~/prj_pri/serialwrap-worktrees/v053-mem/target/v053-mem-round1/heap_probe.c:45)

## 既有碼待辦（不計入結論）

起點的 `default_cli_update_scope_cannot_bypass_foreign_daemon` 與 `handoff_then_successor_never_double_held` 均停在尋找帶 `test-fakes` 的 CLI，未進入交接行為斷言。[起點測試紀錄](~/prj_pri/serialwrap-worktrees/v053-mem/target/v053-mem-round1/crates-before.log)

## 對裁決的異議（不計入結論）

無。

結論：需修正