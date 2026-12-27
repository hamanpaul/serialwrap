# 0.5.3 daemon 匿名記憶體來源

本輪起點為 `8af0f4fc3`，分支 `feature/v053-mem-3`。本文件記錄量測方法與結論；目前沒有產品修改。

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

## 原始資料

本 worktree 的 `target/v053-mem-round1/` 保留 `before-bin/`、`before-sha256.txt`、建置紀錄、`profile-<session數>-False.{smaps,maps,status,rollup.json}`、`profile-<session數>-True.heap`、`heap-symbols.json`、`sources-smaps.json`、`sources-heap.json`。量測輔助原始碼同放此目錄：`heap_probe.c`、`profile.py`、`classify_heap.py`。每份 heap dump 的 `missed=0`；此追蹤僅涵蓋攔截的配置 API，並非完整的 allocator 內部帳本。
