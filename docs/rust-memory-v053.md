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
