# 0.5.3 daemon 匿名記憶體來源

本輪起點為 `8af0f4fc3`，分支 `feature/v053-mem-3`。本文件記錄量測方法與結論。

## 方法

- 正式候選使用 release profile、glibc、預設 unwind，各自建置 daemon 與 CLI，避免 CLI 因 Cargo feature 合併而帶入 daemon 的 regex 引擎。保留修正前執行檔與 SHA-256。
- `python3 -m scripts.rust.bench_v053 memory` 比較指定的 0.5.2 執行檔與候選；四輪 ABBA，參數維持完整設定。主機負載超限仍保留 INVALID，以 `bench-ref.py` 重算中位數作參考，不改 judge。
- 全部 daemon 使用量測台建立的 `/tmp/sw.*` 環境與自建 PTY 假板，明定 profile、socket、lock 與 by-id/by-path 目錄。不存取 production daemon、設定、狀態或實體 tty。
- 來源取樣分成兩組：未插樁 release 以 `/proc/<本次子行程 pid>/smaps` 計算常駐匿名頁；另一個相同候選由獨立 `LD_PRELOAD` 探針追蹤 malloc/calloc/realloc/free 的存活配置與呼叫堆疊。後者只用於歸因，其額外記憶體與執行緒不納入正式記憶體比較。
- 呼叫點以 ELF 的載入基址換算虛擬位址，再由保留符號的執行檔批次 `addr2line -aifCe` 解析。不得直接以映射的檔案位移作程式位址。
- 2 MiB 匿名可讀寫映射另列為 pthread stack 映射常駐頁，包含仍存活與 glibc 快取的 stack；不是宣稱最深使用量。沒有調整執行緒 stack 大小，亦沒有以虛擬預留量推算節省量。

## 初次來源結論

未插樁單次快照，單位 KiB，列總和等於 smaps 的 Anonymous：

| 來源 | 0 session | 1 READY | 4 READY | 8 READY |
|---|---:|---:|---:|---:|
| 主 heap 映射 | 536 | 544 | 560 | 628 |
| 64 MiB 對齊的 glibc arena 映射 | 136 | 1,188 | 2,500 | 4,344 |
| 2 MiB pthread stack 映射中的常駐頁 | 168 | 384 | 912 | 1,592 |
| 主 stack | 52 | 64 | 68 | 64 |
| 檔案映射的私有匿名頁 | 156 | 156 | 156 | 156 |
| 其他匿名映射 | 40 | 40 | 40 | 40 |
| 合計 | 1,088 | 2,376 | 4,236 | 6,824 |

1 至 8 session 平均每增加一個 session 約增加 635 KiB，其中 arena 映射約 451 KiB、pthread stack 映射約 173 KiB。arena 常駐頁同時包括存活配置、配置器 metadata 與未歸還頁，不能全部視為可回收。

另一組插樁行程的存活配置如下，單位 bytes；與上表取樣不同，不可相加或直接相減求 glibc 碎片量。分類依配置的呼叫堆疊，regex 優先、其次有界及成長佇列，再分視窗與 console：

| 存活配置來源 | 0 session | 1 READY | 4 READY | 8 READY |
|---|---:|---:|---:|---:|
| regex 編譯、搜尋快取與池 | 76,916 | 139,728 | 224,064 | 336,512 |
| 有界佇列 | 25,216 | 55,344 | 145,728 | 266,240 |
| 按需成長佇列 | 5,792 | 12,280 | 22,144 | 35,264 |
| RX／登入共用視窗 | 0 | 1,469 | 5,876 | 11,752 |
| console 其餘存活配置 | 0 | 11,089 | 41,401 | 82,760 |
| 其他存活配置 | 36,018 | 77,144 | 152,663 | 257,411 |
| 合計 | 143,942 | 297,054 | 591,876 | 989,939 |

1 至 8 session 平均存活配置僅增加約 97 KiB/session；現階段不能用縮小邏輯佇列上限解釋或解決約 635 KiB/session 的匿名頁成長。優先驗證 glibc 可歸還頁，再決定是否有具數據支持且不影響 N3 的修改。

## 四輪起點參考值

正式 release、完整 memory 設定、每側四輪 ABBA，中位數如下，單位 KiB。13 列均為 INVALID，負載超過既有 4.0 上限；以下依指定的 `bench-ref.py` 計算，僅供參考，不是正式 PASS。0.5.2 與起點使用相同量測台及假板。

| 情境 | 0.5.2 匿名 | 起點匿名 | 匿名門檻 | 起點 RSS | RSS 門檻 |
|---|---:|---:|---:|---:|---:|
| 0 session | 908 | 1,086 | 830 | 7,364 | 7,300 |
| 1 READY | 2,924 | 2,362 | 1,560 | 9,658 | 8,350 |
| 4 READY | 8,428 | 4,296 | 3,150 | 11,550 | 10,050 |
| 8 READY | 14,490 | 6,946 | 4,950 | 14,238 | 11,800 |
| 1,000 筆命令 | 7,874 | 3,640 | 5,230 | 11,188 | 12,060 |
| capture5 | 29,352 | 6,452 | 2,970 | 13,918 | 僅公布 |
| 重啟峰值 | — | — | — | 9,708 | 9,000 |

原始輸出為 `/tmp/sw.2s_vmpwq/before/memory/before.{json,md}`，另原樣保存在 `target/v053-mem-round1/before-memory/`；參考中位數為 `ref-before.txt`。這組樣本與夜間第十九批及前節單次來源快照不同，不能把差額全部視為程式變化。

## glibc 歸還頁試驗

隔離 release 子行程另加一條探針執行緒；只在自己建立的 pid 收到 SIGUSR2 後呼叫一次 `malloc_trim(0)`。不是產品配置，也不計為正式四輪數字。保留相同行程的歸還前後 smaps、malloc_info 與呼叫執行緒 CPU 時間：

| session 數 | 歸還前匿名 KiB | 歸還後匿名 KiB | 減少 KiB | trim CPU µs |
|---|---:|---:|---:|---:|
| 0 | 1,120 | 816 | 304 | 69 |
| 1 | 2,404 | 1,548 | 856 | 137 |
| 4 | 4,252 | 3,352 | 900 | 175 |
| 8 | 6,912 | 5,908 | 1,004 | 519 |

單靠歸還空頁仍未達到 4／8 READY 的匿名門檻。8 READY 試驗的 glibc `uordblks` 為 2,781,552 bytes、`fordblks` 為 7,544,464 bytes；配置器統計含 tcache 等配置器帳目，不能把 `fordblks` 直接當作可歸還的常駐頁。優先檢驗 arena 的分散配置，而非新增高頻 trim。

## arena 上限候選與驗證限制

依 arena 映射的實測增量，候選只在 `sw_pal::native_daemon()` 建立平台能力包時設定 glibc `M_ARENA_MAX=2`；CLI 不套用，Windows 與其他 libc 平台不呼叫。配置器仍為 glibc，沒有調整 stack、佇列容量、資料格式、期限，也沒有加入執行期間的 trim。此設定限制 arena 數量，不限制可配置的總 bytes；配置仍由既有 glibc／Rust 路徑負責。

回歸測試在全新子行程中移除外部 arena 環境覆寫，16 條執行緒同時保留各 1,024 個 1,024～2,047 bytes 配置，於全部存活時用 `malloc_info` 計數，最後驗證每份資料。未修改產品時實測 18 個 arena，超過測試上限而轉紅；候選通過同一上限測試（不超過 2 個）。原始紀錄為 `arena-red.log` 與 `arena-green.log`。這是配置器容量證據，不能代替匿名頁或 CPU 改善數字。

修正後 `sw-pal`、`sw-core`、`sw-daemon` 的 Windows `--tests` 交叉編譯，帶與不帶 `test-fakes` 均通過；cfg 邊界、契約、凍結鎖 `--check`、policy 與 fragment 檢查亦通過。起點整包測試已記錄 4,150 passed、2 failed、6 ignored（執行至第一個失敗的測試 target），兩個失敗均為缺少特製 CLI：`default_cli_update_scope_cannot_bypass_foreign_daemon`、`handoff_then_successor_never_double_held`；不能把這份起點執行結果當成修改後整包通過。

本輪後續工作受 heavy-slot 派工阻擋：診斷時三格顯示空閒、沒有 serialwrap hold，但已排隊的 arena 試驗、候選 release 建置及整包測試持續未開始。已向編排者要求恢復派工或指定 workaround，未變更工具、配額或繞過排程；本輪結束前逐一確認自己的 wrapper 身分及其子行程只有 sleep，再取消這三個候補並等待結束（各 rc=143，並非測試失敗或通過）。因此候選的 memory／rx／command／rpc 對照、N4 的 1.05 倍守門、修改後整包測試及 workspace Windows check 尚未完成，匿名門檻尚未驗收。

| 最終比較項目 | 修正前 | 修正後 | 結論 |
|---|---|---|---|
| memory | 前節四輪原始資料 | 未量測 | 尚無節省量與剩餘來源的修正後數字 |
| rx（全速 RX／大輸出 CPU） | 未量測 | 未量測 | N4 未驗證 |
| command（命令時間／console 回顯） | 未量測 | 未量測 | N4 未驗證 |
| rpc | 未量測 | 未量測 | 未驗證 |

目前可確認的剩餘來源只有起點快照：8 READY 的 arena 4,344 KiB、pthread stack 常駐頁 1,592 KiB、其餘來源合計 888 KiB；不能據此宣稱候選已達標或已無法再減。原有有界佇列容量保持不變；受保護的 UART／WAL／console hub 檔案沒有修改。是否需要後續縮減，須先補候選量測。stack 常駐頁不是最深 stack 使用量，未據此縮小 stack。

## 原始資料

本 worktree 的 `target/v053-mem-round1/` 保留 `before-bin/`、`before-sha256.txt`、建置紀錄、`profile-<session數>-False.{smaps,maps,status,rollup.json}`、`profile-<session數>-True.heap`、`heap-symbols.json`、`sources-smaps.json`、`sources-heap.json`。量測輔助原始碼同放此目錄：`heap_probe.c`、`profile.py`、`classify_heap.py`。每份 heap dump 的 `missed=0`；此追蹤僅涵蓋攔截的配置 API，並非完整的 allocator 內部帳本。

## 第 2 輪：探針位址重用修正

前輪 heap 表撤回作為定量結論的依據：舊 `realloc` 在 glibc 返回後才分別刪舊、登記新位址，另一條執行緒能先重用並登記舊位址，隨後被錯刪；`missed=0` 不能排除此情況。smaps 與未插樁 benchmark 不依賴探針，原始數字仍保留。

探針原始碼與分類程式現保存在 `scripts/rust/memory_probe/`。`malloc`、`calloc`、`realloc`、`free` 的配置器呼叫與追蹤表更新，以及 dump 的表格讀取，都在同一 mutex 下；回呼的內部配置以 thread-local `inside` 排除，避免 backtrace／stdio 遞迴。`realloc` 失敗保留舊紀錄；零長度依限定的 Linux glibc 語意移除。探針只用於來源歸因，不連入 daemon、不參與正式 memory／CPU 數字。

`tests/test_v053_heap_probe.py::test_realloc_address_reuse_is_atomic` 以假配置器固定安排 A 搬移後、B 重用舊位址的順序。舊探針穩定得到「重用配置 0 bytes、搬移配置 44 bytes、missed=0」而轉紅；修正後為 22／44 bytes，另驗證失敗、原址與零長度 `realloc`，1 passed。與 fragment 測試合跑為 2 passed。紅綠紀錄保存在 `target/v053-mem-round2/probe-{red,green}.log`。既有前輪探針與 dump 原樣保留，不覆寫基準。

## 第 2 輪：arena 頂端空頁候選

arena 上限候選的單次 `malloc_trim(0)` 診斷，0／1／4／8 session 匿名頁由 1,076／1,896／3,392／5,012 降至 776／1,368／2,808／4,480 KiB，呼叫執行緒 CPU 為 65～171 µs。這是獨立插樁子行程，並非產品增加 trim。另以 glibc 啟動參數 `trim_threshold=0:top_pad=0` 驗證自動歸還策略，未插樁單次匿名頁為 712／1,560／2,928／4,764 KiB；capture5 仍為 3,776 KiB。原始資料分別在 `target/v053-mem-round2/trim-*` 與 `auto-trim-profile/`，不能拿這些單次試驗當四輪驗收。

因此新增候選：僅在原有 daemon 的 Linux glibc 組裝點設定 `M_TRIM_THRESHOLD=0` 與 `M_TOP_PAD=0`，沿用既有 free／arena 頂端回收，不加執行緒、不在 RX／RPC／命令路徑插入 trim。配置容量、佇列上限與期限未改，未縮小 stack。這同時停用 glibc 的動態 mmap／trim 門檻調整；是否增加尖峰 CPU 成本必須由後續量測判定。

新增 `daemon_releases_top_pages_after_temporary_allocations`：全新子行程先建立平台能力包，以固定容量的索引保留 16 份各 64 KiB 暫存配置、逐位元組驗證，確認至少觸及 960 KiB 匿名頁，再逆序釋放。smaps 統計使用 stack buffer，避免統計自己的小配置卡住頂端；斷言釋放後最多比配置前多 64 KiB。原產品為 312 → 1,336 → 440 KiB，留下 128 KiB 而轉紅；候選為 312 → 1,336 → 312 KiB，留下 0 KiB 而轉綠，與 arena 容量測試合計 2 passed。紀錄為 `trim-red.log`、`trim-green.log`。這是空頁回歸證據，不代替整包測試與四組 benchmark。

## 第 2 輪：capture 結案索引

修正探針的 capture5 呼叫堆疊顯示，`ChunkStore::push` 的五份索引配置合計 327,680 bytes；不是尚未落地的 50 MB 輸出內容。環形淘汰先加入再移除最舊段，因此成長後的 `VecDeque` 會保留空槽。

新回歸在原程式上形成 2,048 個實體槽、保留 1,024 個 chunk，結案後仍是 2,048 槽而轉紅。候選只在既有 active → done/error 轉換點，把實體索引收成 1,024 槽；有磁碟與純記憶體、強制與 quiet window 結案都檢查保留的 Unicode chunk、cursor、丟棄計數及字元總量不變，期限前維持原容量。`v053_spool` 25 passed、逐位元組 parity 9 passed。

收縮先以 `try_reserve_exact` 取得完整的新索引；失敗立即保留舊索引，不搬移資料，也不讓命令／RX 走配置失敗路徑。額外單元測試注入預留失敗，確認跨越環形尾端的槽位、內容與容量原樣保留，1 passed。寫入執行緒與收縮共用原有索引 mutex，搬移不丟失檔案參考。未更改邏輯容量、段邊界或丟棄規則；匿名頁實際改善量仍須由後續 release 量測判定。原始紀錄為 `index-red.log`、`index-focused-final.log`、`index-oom-lib.log`。

## 第 2 輪：結案後歸還碎片空頁

9eec96f2d 的 capture5 單行程診斷中，在 capture 結案後再呼叫一次 `malloc_trim(0)`，匿名頁由 3,728 降至 2,732 KiB，呼叫執行緒 CPU 為 244 µs。這 996 KiB 可歸還空頁不能列成受保護 UART／console 檔案的不可縮減存活配置。原始資料為 `target/v053-mem-round2/capture-trim-final/`；不是正式量測。

回歸測試保留 16 份交錯的 4 KiB 配置，釋放其間的 64 KiB 暫存，驗證不是只能回收 arena 頂端。原程式匿名頁 344 → 1,432 → 1,432 → 1,432 KiB（配置前／峰值／暫存釋放／結案後），超過配置前加 256 KiB 而轉紅；候選為 344 → 1,432 → 1,432 → 472 KiB，歸還 960 KiB，所有小配置與 capture 保留內容仍完整。測試位於 Linux/glibc 的 PAL 測試檔；紅綠紀錄為 `late-trim-pal-red.log`、`late-trim-green.log`。

產品在原有 capture 結案收縮索引之後，解除索引鎖，再以原有佇列鎖設一個請求旗標。只喚醒已有的 spool writer，不新增工作、不占資料佇列、不建立執行緒。writer 先處理原有工作，佇列清空後沿用一秒最短間隔整理；整理前先清旗標，期間抵達的新請求留到下次。writer 已停止時不做此 best-effort 回收。沒有調整期限、stack、落地檔格式或失敗／丟棄規則。

## 第 2 輪：最終候選比較與驗證結論

本節更新前文第 1 輪「未派工／未量測」及中間候選的狀態，歷史資料原樣保留。產品候選為 `ca4778a92`，修正前為 `8af0f4fc3`。arena 上限單獨候選 `a752d4c45` 的四組資料在 `comparison/`，頂端空頁候選 `9eec96f2d` 在 `final-comparison/`；最終四組資料為 `compact-comparison/`，以下相對路徑均位於 `target/v053-mem-round2/`。沒有修改 judge 或把 INVALID／INSUFFICIENT 改成 PASS。

### 執行檔與取樣

| 角色 | commit | daemon SHA-256 | CLI SHA-256 |
|---|---|---|---|
| 修正前 | 8af0f4fc3 | `d3a8d4410a84490e63a4b872d54db213e1a5c168790f62437b4e6880ab08e52d` | `ebc09fff31d45dada716658dd8297a976f0c721642d8ba28c02eb18ece74803f` |
| arena 上限 | a752d4c45 | `65031665f83befe30891bcedeb530983c31f270396ee726be116b22d02b0009e` | `05418f1ab880a68a85ad7820166f747a03503c4c40555c84ec411fb3c466b165` |
| 頂端空頁 | 9eec96f2d | `3f399337110037e8a2352173614f4087e78cbec04de1b9e4219362a235943957` | `05418f1ab880a68a85ad7820166f747a03503c4c40555c84ec411fb3c466b165` |
| 最終候選 | ca4778a92 | `2ec75107376d83968bdd8dff5f05d6e7033f07ad4035cb580b0e8eaced891656` | `495986e02c3033debd7b8ad50072fb5be58fb0c56c9b657255ad99f01a2255bc` |

每側四輪 ABBA，完整量測參數，使用相同隔離環境與 PTY 假板，release 建置與正式量測均經指定 heavy-slot。`compact-comparison/<group>/<group>.json` 保留四輪原始值、二進位雜湊、時間及負載。工具預設 `base_label=0.5.2`，但此組以 `--base-sha256` 指定的是實際起點 `8af0f4fc3`；真正的 0.5.2 比較是前文與 `target/v053-mem-round1/before-memory/`。

### memory

| metric | 修正前 | 最終候選 | 候選／修正前 | 原始判定 |
|---|---:|---:|---:|---|
| `memory.rss_kb.idle0` | 7,274.000 | 6,970.000 | 0.9582 | INVALID |
| `memory.anon_kb.idle0` | 1,084.000 | 702.000 | 0.6476 | INVALID |
| `memory.rss_kb.ready1` | 9,870.000 | 8,842.000 | 0.8958 | INVALID |
| `memory.anon_kb.ready1` | 2,542.000 | 1,562.000 | 0.6145 | INVALID |
| `memory.rss_kb.ready4` | 11,530.000 | 10,154.000 | 0.8807 | INVALID |
| `memory.anon_kb.ready4` | 4,158.000 | 2,850.000 | 0.6854 | INVALID |
| `memory.rss_kb.ready8` | 14,116.000 | 11,992.000 | 0.8495 | INVALID |
| `memory.anon_kb.ready8` | 6,732.000 | 4,728.000 | 0.7023 | INVALID |
| `memory.rss_kb.cmd1000` | 11,000.000 | 10,272.000 | 0.9338 | INVALID |
| `memory.anon_kb.cmd1000` | 3,508.000 | 2,786.000 | 0.7942 | INVALID |
| `memory.rss_kb.capture5` | 14,090.000 | 10,138.000 | 0.7195 | INVALID |
| `memory.anon_kb.capture5` | 6,622.000 | 2,624.000 | 0.3963 | INVALID |
| `memory.rss_kb.restart_peak` | 9,828.000 | 8,882.000 | 0.9037 | INVALID |

### rx

| metric | 修正前 | 最終候選 | 候選／修正前 | 原始判定 |
|---|---:|---:|---:|---|
| `rx.cpu_ms_per_mb.baud115200` | 4,756.662 | 4,844.374 | 1.0184 | INVALID |
| `rx.cpu_ms_per_mb.bootquiet` | 5,080.342 | 4,655.253 | 0.9163 | INVALID |
| `guard.rx_fullspeed_cpu_ms_per_mb` | 82.429 | 80.828 | 0.9806 | INVALID |
| `guard.cmd_bigout_cpu_ms_per_mb` | 107.191 | 117.768 | 1.0987 | INVALID |

### command

| metric | 修正前 | 最終候選 | 候選／修正前 | 原始判定 |
|---|---:|---:|---:|---|
| `command.extra_latency_ms` | 0.771 | 0.772 | 1.0013 | INVALID |
| `command.total_p50_ms` | 57.004 | 56.995 | 0.9999 | INVALID |
| `guard.cmd16k_cpu_ms` | 7.108 | 8.983 | 1.2638 | INVALID |
| `guard.console_echo_ms` | 0.661 | 0.663 | 1.0031 | INVALID |

### rpc

| metric | 修正前 | 最終候選 | 候選／修正前 | 原始判定 |
|---|---:|---:|---:|---|
| `rpc.session_list_p50_ms.s1` | 0.263 | 0.250 | 0.9516 | INVALID |
| `cli.daemon_status_p50_ms.s1` | 11.271 | 10.644 | 0.9443 | INVALID |
| `guard.rpc_ping_p50_us` | 118.263 | 115.901 | 0.9800 | INVALID |
| `rpc.session_list_p50_ms.s8` | 0.781 | 0.823 | 1.0539 | INVALID |
| `rpc.health_status_p50_ms.s8` | 13.564 | 14.010 | 1.0329 | INVALID |
| `cli.daemon_status_p50_ms.s8` | 15.230 | 16.350 | 1.0736 | INVALID |

原始判定計數：{"INVALID": 27}。RSS／匿名頁為 KiB；RX CPU 為 ms/MB；命令與 RPC 為 ms，ping 為 µs。以下以 brief 允許的四輪中位數作參考，不另行宣告正式 PASS。

### 匿名與 RSS 門檻

| 情境 | 候選匿名 KiB | 匿名門檻 | 候選減門檻 KiB | 候選 RSS KiB | RSS 門檻 |
|---|---:|---:|---:|---:|---:|
| 0 session | 702 | 830 | -128 | 6,970 | 7300 |
| 1 READY | 1,562 | 1,560 | +2 | 8,842 | 8350 |
| 4 READY | 2,850 | 3,150 | -300 | 10,154 | 10050 |
| 8 READY | 4,728 | 4,950 | -222 | 11,992 | 11800 |
| capture5 | 2,624 | 2,970 | -346 | 10,138 | 僅公布 |
| 重啟峰值 | — | — | — | 8,882 | 9,000 |

N4 四項參考比值：全速 RX 0.9806、大輸出 CPU 1.0987、console 回顯 1.0031、命令總時間 0.9999；各項門檻為 1.05。工具額外的 16 KiB 命令 CPU 比值為 1.2638（工具門檻 1.1）。原始 INVALID 與數值超標須分開記錄。

### 修正探針重新取得的起點來源

以下為修正過位址重用競態的探針與另行未插樁 smaps；取代初次 heap 表作為定量依據。起點仍使用保留的 `8af0f4fc3` release 執行檔，沒有重建或覆寫。兩組獨立行程不能以差值推估碎片。

| 起點匿名頁 KiB | 0 session | 1 READY | 4 READY | 8 READY |
|---|---:|---:|---:|---:|
| 主 heap | 540 | 544 | 556 | 628 |
| glibc 其他 arena | 136 | 1,168 | 2,520 | 4,288 |
| pthread stack 常駐頁 | 168 | 384 | 888 | 1,584 |
| 主 stack | 48 | 64 | 64 | 64 |
| 檔案映射私有匿名頁 | 156 | 156 | 156 | 156 |
| 其他匿名映射 | 40 | 40 | 40 | 40 |
| 合計 | 1,088 | 2,356 | 4,224 | 6,760 |

| 起點存活配置 bytes | 0 session | 1 READY | 4 READY | 8 READY |
|---|---:|---:|---:|---:|
| regex 編譯／搜尋快取 | 76,916 | 139,728 | 224,064 | 336,512 |
| 有界佇列 | 25,216 | 55,344 | 145,728 | 266,240 |
| 按需成長佇列 | 5,792 | 12,376 | 22,048 | 35,360 |
| RX／登入視窗 | 0 | 1,469 | 5,876 | 11,752 |
| console 其餘 | 0 | 11,089 | 41,401 | 81,828 |
| 其他存活配置 | 36,741 | 77,951 | 153,722 | 260,086 |
| 合計 | 144,665 | 297,957 | 592,839 | 991,778 |

這組 1 至 8 READY 的 smaps 增量約 629 KiB/session，其中其他 arena 約 446 KiB、stack 常駐頁約 171 KiB、主 heap 約 12 KiB。存活配置約增加 97 KiB/session；arena 剩餘包含 metadata、tcache、混用頁與空頁，未以不同取樣相減硬分攤。原始檔在 `target/v053-mem-round2/before-profile/`。

### 最終候選來源表

未插樁單次 smaps，單位 KiB，同列可加總。這是獨立來源取樣，不取代四輪 benchmark。2 MiB pthread 映射常駐頁包含仍存活與 glibc 快取的 stack，不是最深 stack 使用量；本輪未縮 stack。

| 來源 | 0 session | 1 READY | 4 READY | 8 READY | capture5 |
|---|---:|---:|---:|---:|---:|
| 主 heap | 252 | 672 | 1,236 | 1,824 | 1,336 |
| 其他 glibc arena | 16 | 188 | 444 | 1,152 | 604 |
| pthread stack 常駐頁 | 168 | 384 | 848 | 1,456 | 452 |
| 主 stack | 52 | 64 | 68 | 64 | 64 |
| 檔案映射私有匿名頁 | 156 | 156 | 156 | 156 | 156 |
| 其他匿名映射 | 40 | 40 | 40 | 40 | 312 |
| 合計 | 684 | 1,504 | 2,792 | 4,692 | 2,924 |

修正後探針在獨立行程追蹤的存活配置，單位 bytes；regex 優先於佇列及 RX／console 分類，同一配置只計一次。不得與未插樁 smaps 相減估計碎片，也不能把其他呼叫 frame 的 bytes 再加進總額。

| 存活配置 | 0 session | 1 READY | 4 READY | 8 READY | capture5 |
|---|---:|---:|---:|---:|---:|
| regex 編譯／搜尋快取 | 76,916 | 139,728 | 224,064 | 336,512 | 174,279 |
| 有界佇列 | 25,216 | 55,344 | 145,728 | 266,240 | 55,328 |
| 按需成長佇列 | 5,792 | 12,280 | 22,048 | 35,072 | 26,120 |
| RX／登入視窗 | 0 | 1,469 | 5,876 | 11,752 | 411,483 |
| 結案 capture 索引 | 0 | 0 | 0 | 0 | 166,080 |
| console 其餘配置 | 0 | 11,089 | 42,333 | 81,850 | 63,856 |
| 其他存活配置 | 37,636 | 78,954 | 155,689 | 261,845 | 180,914 |
| 合計 | 145,560 | 298,864 | 595,738 | 993,271 | 1,078,060 |

capture 的原粗分類 `rx_window` 包含經 RX 終態路徑呼叫的索引配置；本表由完整符號抽出 166,080 bytes 列於 capture 索引，原 RX 桶 577,563 減為 411,483 bytes。原始粗分類不覆寫，排他明細及符號保存在 `compact-profile/capture-detailed-sources.json`、`capture-all-symbols.json`。這不是另加一份配置。

所有 heap dump 的 `missed=0` 僅表示追蹤表未溢位，不代表涵蓋 pthread stack、libc 私有 API 等未攔截配置。

### 驗證

`sw-pal`、`sw-core`、`sw-daemon` 整包以 `--features test-fakes --no-fail-fast` 執行，合計 {"passed": 5257, "failed": 2, "ignored": 54}；實際失敗 id 為 `default_cli_update_scope_cannot_bypass_foreign_daemon`、`handoff_then_successor_never_double_held`。原始紀錄 `crates-compact.log`，摘要 `crates-compact-summary.json`。

Windows workspace `--tests` 交叉編譯與整包 gate 的原始結果為 `gates-compact.json`：`{   "cli_build": 0,   "crates": 101,   "windows_plain": 0,   "windows_fakes": 0 }`。


### 未採用的配置器試驗

原始結果位於 `mmap-trial-1048576/`、`mmap-trial-4194304/` 及 `mmap-trial.log`。試驗只在獨立子行程以 LD_PRELOAD 包裝 `mallopt`，實際底層執行檔為保留的 `9eec96f2d`，沒有改動產品或替換 glibc；wrapper 與底層二進位雜湊分開保留。

固定 mmap 門檻為 1 MiB／4 MiB 時，16 KiB 命令 CPU 四輪參考比值為 1.1583／1.1317，仍超過工具 1.1 守門。單次 1 READY 匿名頁分別為 1,552／1,772 KiB；4 MiB 試驗超過 1,560 KiB。另一個保留 16 KiB top pad 的試驗，CPU 比值 1.2712，1 READY 匿名頁 1,612 KiB。這些試驗都未提供同時滿足 CPU 與記憶體的證據，因此未採用，沒有放寬 judge 或重新解讀 INVALID。

最終 cfg 邊界、`tools.contracts check`、凍結鎖 `regen_lock.py --check`、policy 均 rc=0，原始紀錄為 `final-{cfg,contracts,lock,policy}.log`。Python 探針及 resource marker 10 passed，fragment 1 passed，分別為 `final-python-probe-markers.log`、`final-python-fragment.log`。初次把三檔一起交給 light-slot 被以 rc=125 拒絕，未啟動 pytest；拆成兩次允許的小測試後均完成。此拒絕不是測試失敗。

本輪程式與測試提交範圍為 `a752d4c45..ca4778a92`；性能基準保留分支起點 `8af0f4fc3`，兩者用途不同。N3 的容量、背壓、丟棄、chunk／cursor 與 quiet deadline 斷言未放寬；索引預留失敗仍保留全部舊槽。N6 未觸發 stack 尺寸調整。未修改 N5 三檔、契約／比較器／judge、驗收案例或凍結鎖。

### 剩餘來源、限制與未採用試驗

最終四輪匿名參考值只有 1 READY 未達：1,562 − 1,560 = 2 KiB。0／4／8 READY 與 capture5 分別為 702／2,850／4,728／2,624 KiB，低於 830／3,150／4,950／2,970 KiB。N4 大輸出 CPU 仍為 1.0987 > 1.05；16 KiB 命令 CPU 的工具額外守門也為 1.2638 > 1.1。以上保留原始 INVALID，並不改成 PASS。

1／4／8 READY 的 RSS 參考值超出門檻 492／104／192 KiB。1 READY 獨立來源快照的非匿名 RSS 為 7,384 KiB，其中本候選 executable 5,276、libc 1,792、loader 216、libgcc 96、vdso 4 KiB；數字來自同一份 `profile-1-False.smaps` 的逐映射 `Rss − Anonymous`，不能與四輪不同樣本的 RSS 差額直接相減。此項尚未完成縮減。

| 剩餘來源 | 已量到的大小 | 本輪停止於此的理由 |
|---|---:|---|
| 1 READY 的主 heap／其他 arena | 672／188 KiB 匿名頁 | 包含存活配置、metadata、tcache、混用及空頁；不同取樣的 live bytes 不能從 smaps 直接扣掉。單一 arena 可再降記憶體，但試驗的 CPU 守門未同時達成，未採用 |
| 1／8 READY 的 pthread stack 常駐頁 | 384／1,456 KiB | 尚未量最深 stack 使用量，不能把常駐頁當作 N6 的尺寸依據；未縮 stack |
| 1／8 READY 的 regex 編譯／搜尋快取 | 139,728／336,512 bytes 存活配置 | 未證明哪部分可在不重編譯／增加 CPU 下移除，依 N1 不做無數據的生命週期改動 |
| 1 READY 的有界／按需成長佇列 | 55,344／12,280 bytes 存活配置 | N3 不允許縮邏輯容量、改背壓或丟棄規則；尚無進一步延遲配置在尖峰保證不失敗的證據 |
| capture5 的受保護 UART／hub 呼叫鏈 | 466,995／80,240 bytes 存活配置 | 排他分類，已先抽出結案索引，不再重複計算；N5 禁止修改這兩檔，僅列來源與建議 |

這不是「已證明無法再減」的結論；剩餘項需要下一輪來源定位與符合 N3／N4／N6 的方案。不能用這些理由將未達標數字視為完成。

受保護來源的具體大配置為 human gate 暫存 264,544 bytes、RX activity 段索引 131,072 bytes、hub 主配置 42,496 bytes（各為前述呼叫鏈中的一部分，不能再加總到總數）。交另一條線的建議：在 gate 真正封口、沒有 deferred bytes／讀取者引用後歸還閒置容量；RX activity 索引可評估以相同邏輯上限保留實際使用槽。必須先證明按鍵、RX 段、cursor、期限與尖峰配置失敗行為不變；本輪沒有修改 N5 檔案。

以 `ca4778a92` 不變執行檔測試下列 glibc 參數，皆使用完整參數、每側四輪 ABBA；僅選所需情境，原始狀態保持 INVALID，未執行情境不補成 PASS。LD_PRELOAD wrapper 與底層執行檔的身分分別記在各 `identity.json`。試驗沒有進入產品。

| 試驗 | 1 READY 四輪匿名 KiB | 全速 RX 比值 | 大輸出 CPU 比值 | 16 KiB 命令 CPU 比值 | capture5 單次匿名 KiB |
|---|---:|---:|---:|---:|---:|
| arena=1，其餘維持候選 | 1,408 | 0.9623 | 1.1151 | 1.3223 | 未取樣 |
| arena=1、trim=64 KiB、mmap=1 MiB | 1,534 | 0.9919 | 1.0591 | 1.1841 | 3,036 |
| arena=1、trim=64 KiB、mmap=4 MiB | 1,418 | 1.0510 | 1.1021 | 1.1730 | 3,096 |

原始資料分別為 `arena-one-trial/`、`reuse-trial-1048576/`、`reuse-trial-4194304/`；capture 單次來源快照不是四輪驗收。三種配置均未提供同時滿足匿名與 CPU 門檻的證據，因此不採用。

### 審查處理與驗證邊界

- `V053-a752d4c-2`：fixed `e2c2b2baf`。探針的配置器呼叫、表格更新與 dump 在同一鎖內，固定順序位址重用回歸已確認紅轉綠；以修正探針重新取得起點及候選來源。
- `V053-a752d4c-1`：本次文件提交補齊候選 release、兩側雜湊、四組完整原始資料、四輪表與整包結果；「缺少數據」已處理，數據顯示整體驗收仍未達成。不得將補齊證據寫成效能已通過。
- 不成立主張：無。
- SPEC-GAPS：無新增契約缺口；N5 來源與建議只作交接，未擴權實作。擁有者／硬體 BLOCKED-OWNER 項目未變動。

整包兩個最終失敗均為 brief 明列的特製 CLI fixture 例外，尚未進入交接行為斷言：`default_cli_update_scope_cannot_bypass_foreign_daemon` 缺 `SW_TEST_SERIALWRAP_NO_FAKES`；`handoff_then_successor_never_double_held` 缺對應的 `release-manifest.json`。未改案例或斷言。

既有碼待辦另有中間候選 `9eec96f2d` 整包的 `issue312_parallel_attach_uses_actor_accepted_password_profile`：在本輪起點 `a752d4c45` 的 repo 內隔離 archive 重跑完整 `issue311_window_regression`，第六輪同一行重現 `SESSION_NOT_FOUND` 與預期 `ok=true` 不符（43 passed、1 failed）；前五輪各 44 passed。原始紀錄為 `issue311-baseline-{1..6}.log`、`issue311-baseline-repeats.json`。這是同一起點反例證據，不以「已知 flaky」放行；最終 `ca4778a92` 整包未重現。中間整包為 5,253 passed、3 failed、54 ignored；不能混為最終的 5,257／2／54。

配置器三支測試、capture／parity 34 支、索引配置失敗保留原資料的單元測試、spool 覆蓋與 Python 探針／marker／fragment 均有各自原始紀錄。Rust 記憶體回歸使用自己子行程及暫存 spool，不需實機；未新增實機 regression case。Windows 證據僅為交叉編譯，沒有執行 Windows 程式、實體 UART、Docker、全套 pytest、workspace cargo test 或出口 driver。

REMAINING:

- 1 READY 匿名參考中位數仍高 2 KiB；保留來源表，須再提出同時滿足 CPU 守門的方案。
- N4 大輸出 CPU 參考比值 1.0987 高於 1.05；額外 16 KiB 命令 CPU 工具守門也超標。
- 1／4／8 READY 的 RSS 仍超標 492／104／192 KiB。
- 四組 27 列仍為 INVALID，未取得正式 PASS；不能以主機負載替代通過證據。
