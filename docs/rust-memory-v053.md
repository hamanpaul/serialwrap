# 0.5.3 daemon 記憶體收尾

第 2 輪從 `feature/v053-mem-3` 的 `5b8135a5d` 接續，只補強配置器測試缺口。第 1 輪由 `0aaec9db7` 接續中斷前工作，產品配置提交為 `5ff002e32`；下方保留其定案、單次參考與驗證。舊候選四輪表全部移至附錄，其未完成狀態只描述當時情況。

## 執行命令後記憶體小幅增加的原因與上限（issue 463）

結論：不是洩漏。daemon 長時間執行 `line` 命令時，記憶體還會小幅增加，來源有兩個，都有上限：

| 來源 | 何時停止 | 上限 |
|---|---|---|
| 每個 session 的 RX 視窗還沒填滿 | 該 session 收滿 131,072 字元（`RX_WINDOW_MAX_CHARS`） | 每個 session 131,072 字元 |
| glibc 每條執行緒的 tcache（保留已釋放小區塊的快取）慢慢填滿 | 越來越慢；量了 25 分鐘、約 18 萬筆命令還沒完全停 | 每條執行緒約 235 KB（64 個級距，每級最多 7 塊） |

release 版 daemon 接 8 塊模擬板、連續送 `line` 命令的量測（2027-01-01，Linux glibc）：

| 命令筆數 | 匿名記憶體 | 程式實際持有 | tcache |
|---:|---:|---:|---:|
| 10,014 | 8,064 KB | 3,294 KB | 2,883 KB |
| 30,013 | 8,944 KB | 3,906 KB | 3,057 KB |
| 100,010 | 9,476 KB | 3,877 KB | 3,556 KB |
| 180,015 | 9,856 KB | 3,866 KB | 3,921 KB |

- tcache 以「glibc 認為使用中」減去「程式實際持有」計算；另一輪直接讀出每條執行緒的 tcache 核對，相差不到 0.1%。
- 約 3 萬筆之後，程式實際持有的記憶體不再增加，只剩 tcache 在長。issue 原本的量測只到 2.9 萬筆，所以看不到趨平。
- 因果驗證：關掉 tcache 後，匿名記憶體從 5 萬筆到 17 萬筆都是 8,180 KB。
- `line`、`background`、`interactive` 混合負載約 10.4 萬筆，程式實際持有的量在 4,381～4,438 KB 之間，沒有隨筆數增加。
- 8 個 session（78 條執行緒）的 tcache 理論上限約 18 MB；只算實際用到的級距，填滿約 6.4 MB（推估）。

不改設定的理由：`GLIBC_TUNABLES=glibc.malloc.tcache_count=0` 約可再省 3 MB，但只能用環境變數設定，會傳給子行程，CPU 代價也還沒正式量過。沒有量測的情況：有人開著主控台、命令逾時、Windows。24 小時長跑的增加量與此相符，但長跑當時沒有記錄 tcache，屬推論。

## 第 2 輪：獨立守住 arena 歸還與 mmap 分界

起點為 `5b8135a5d`，工作樹乾淨；本輪只補強配置器回歸與交付文件，產品配置仍為 mmap 16 KiB／trim 32 KiB／pad 4 KiB。以下為測試自身的配置器統計，不是 memory／command 效能量測；未追加任何效能樣本，17 列 INSUFFICIENT 與 N12 未證實的結論維持原樣。

- **V053-5b8135a-1（Medium）**：fixed `d2cb54fcd`。頂端歸還回歸改成 128 份 8 KiB，總量仍為 1 MiB，逆序釋放，保留原本至少 960 KiB 的實際峰值與至多 64 KiB 殘留斷言。另以 `mallinfo2` 確認 `hblks`／`hblkhd` 不變、arena 的 `uordblks` 至少增加 1 MiB，避免靠 `munmap` 通過。故障注入僅把 trim 提高至 2 MiB，保留正式 mmap 分界時，匿名頁為 332→1,360→1,360 KiB，回歸於殘留上限轉紅（Cargo rc=101）；恢復正式設定後為 332→1,360→344 KiB，通過。
- **V053-5b8135a-2（Medium）**：fixed `d2cb54fcd`。新增全新子程序回歸，先設定 2 MiB 分界，再呼叫正式 `native_daemon()`。依 `mallinfo2().fordblks` 決定足以用完啟動空洞的 32 KiB 暫存數量，同時持有全部配置，以 mmap 筆數與 bytes 核對至少 32 份、1 MiB 確實走 mmap，並確認釋放後映射統計回到原值。單獨略過產品 `M_MMAP_THRESHOLD` 設定時，70 份暫存的 mmap 筆數仍為 0，新增回歸轉紅（Cargo rc=101）；恢復後為 0→67 筆、0→2,469,888 bytes，通過。

兩次故障注入均先確認紅燈，再還原產品原始碼並執行完整配置器回歸：6 passed、0 failed。產品檔與起點逐位元組相同；未新增產品測試開關或改動正式歸還事件。

不成立主張：無。SPEC-GAPS：無新增；擁有者／硬體項目維持 BLOCKED-OWNER。

### 第 2 輪驗證

| 驗證 | 實際結果 |
|---|---|
| 配置器 focused 回歸 | 6 passed、0 failed；兩項故障注入各 0 passed、1 failed，rc=101 |
| sw-pal，test-fakes | 713 passed、0 failed、45 ignored |
| sw-core，test-fakes | 3,677 passed、0 failed、1 ignored |
| sw-daemon，test-fakes | 953 passed、3 failed、10 ignored |
| 三 crate 合計 | 5,343 passed、3 failed、56 ignored |
| workspace，test-fakes、no-fail-fast | 6,915 passed、3 failed、60 ignored，Cargo rc=101 |
| Windows workspace（含 tests），無／有 test-fakes | 兩者 rc=0 |
| cfg boundary／contracts／regen_lock --check | 全部 rc=0；contracts findings=[]，未修改凍結鎖 |
| policy_check | 25 pass、0 fail、2 warn（R-19、R-22），rc=0 |
| 觸及的 Python 測試 | 未改動 Python；fragment 回歸 1 passed，rc=0 |

整包失敗 ID 為：

- `default_cli_update_scope_cannot_bypass_foreign_daemon`：缺 `SW_TEST_SERIALWRAP_NO_FAKES` 特製 CLI。
- `handoff_then_successor_never_double_held`：缺 feature CLI 的 release manifest。
- `issue312_parallel_attach_uses_actor_accepted_password_profile`：`session.log_start` 回 `SESSION_NOT_FOUND`，位於 `issue311_window_regression.rs:3823`。

前兩項是 brief 明列的 fixture 例外，已在所有 Rust 建置輸入與 `5b8135a5d` 完全相同時逐支重現。issue 312 單檔基準先跑一次、再連跑 20 次，均為 44 passed；沒有以隔離重跑通過抵銷整包 FAIL，也不歸因為環境或把「已知 flaky」當成放行理由。

完整起點 workspace 另跑一次，為 6,915 passed、2 failed、60 ignored（rc=101），兩個失敗仍是上述 handoff fixture，issue 312 通過。起點執行前以 `git diff --exit-code 5b8135a5d -- crates vendor Cargo.toml Cargo.lock .cargo` 確認全部 Rust 建置輸入相同；出錯工作版與起點建置的 issue 312 測試執行檔 SHA-256 均為 `775efec72dd80683285dac68947831ee7d05fc220476c7331ec871431aaceedc`。因此能證實該失敗所執行的是起點既有碼；本輪未在起點重現同一失敗，不宣稱已定位競態或完成修復。原始整包結果維持 3 failed。

既有碼待辦：兩個 handoff fixture 缺項，以及同一基準執行檔出現的 issue 312 偶發 `SESSION_NOT_FOUND`（根因待查）；本輪不改動相關程式。正式低負載量測由編排者處理，不列本線待辦。本輪 REMAINING: none。

命令、紅綠原始記錄、逐 crate 數字與基準身分收於 [第 2 輪證據](rust-refactor/reviews/evidence/v053-memory-r2.json)（本機路徑已換成 `<worktree>`、`<cargo-target>`、`<home>`，其餘照原始輸出），完整 log 留在 `target/d5-close-r2/`。本輪最後指令明確要求 workspace 整包，因此執行 `cargo test --locked --workspace --features test-fakes --no-fail-fast`；未執行全套 pytest、量測、slice gate、Docker、Windows 程式或出口證據 driver。

## 配置器定案與歸還時機

Linux glibc daemon 在建立工作執行緒前設定 `M_ARENA_MAX=2`、`M_MMAP_THRESHOLD=16*1024`、`M_TRIM_THRESHOLD=32*1024`、`M_TOP_PAD=4*1024`。CLI、Windows 與其他 libc 不套用。沿用 glibc，不改 stack、佇列容量、期限或對外行為。

理由是原本 trim／pad＝0 會使短命令反覆縮放主 heap；提高 trim threshold 並保留 4 KiB pad，讓小配置在命令間重用頂端頁。16 KiB mmap 分界減少中型暫存卡在 arena 中段；分界只影響配置器選擇，有適合的既有 arena 空洞時仍可重用，不保證所有大配置都使用 mmap。前次隔離單輪篩選的匿名五項為 696／1,412／2,864／4,676／2,744 KiB，全部低於門檻，依接續裁決直接採用，不再篩選其他組合。

顯式 `malloc_trim` 保留原有 spool writer 佇列清空整理點與 capture 結案請求，整理間隔仍為一秒，不新增執行緒或週期性閒置喚醒。D6 另加一個整理點：大量讀回擷取內容並寫出、釋放之後；寫入執行緒已收工時由連線執行緒直接整理，不受一秒間隔限制（見下方 D6）。正常 `free` 仍可能自動整理頂端頁或釋放 mmap，不能宣稱尖峰期間絕不向 OS 歸還頁面。

N11 的紅燈已在 `0aaec9db7` 提交：主執行緒 helper 完成 32 輪小配置後保留 0 bytes 而失敗；本次相同回歸保留 4,096 bytes，維持至少一頁、至多 64 KiB 斷言。碎片回歸保持 1 MiB 暫存與 16 份 4 KiB 釘住頁，將每份 64 KiB 拆成八份 8 KiB，均小於新 mmap 分界；新增釋放後仍須留下至少 960 KiB 的斷言，以免改成直接 munmap 而漏測 writer。實測匿名頁 356→1,444→1,444→484 KiB（配置前／峰值／釋放後／結案後）；五支配置器回歸全數通過。

## 審查意見與 N7～N13

| 項目 | 處理與證據 |
|---|---|
| V053-38c965c-1（High） | already fixed `f1472dcb5`：成功封口後先同步本批全域終態，再移動索引；`e3f6020e1` 屏障回歸在舊產品淘汰錯的 C，修正後淘汰 A |
| V053-38c965c-2（Medium） | already fixed `f1472dcb5`：reader 尚未靜止或 RX 水位未追平時立即保留 pending 返回；舊產品被其他 session 的全域鎖卡住，修正後回歸通過 |
| V053-38c965c-3（Medium） | already fixed `e3f6020e1`：測試登錄正式 RX 清單，先確認 active-marker 收到，再驗終態 late 不改內容、cursor、淘汰數與 last_seq；刪除產品終態防線時轉紅 |
| V053-38c965c-4（Medium） | already fixed `e3f6020e1`：假 daemon 執行正式 profile.main，發布前不能 stop、成品出現後才 stop；永不發布時 TimeoutError 並回收程序；移除等待時兩支回歸轉紅 |
| N7 | 固定屏障驗證搬移期間下一筆 RX 可發布、既有 cursor 可讀；ChunkStore 鎖保護搬移，少於四分之一或 64 KiB 的空槽不搬移 |
| N8 | writer 回鎖同時檢查 jobs、closed、heap_release_pending；屏障讓結案落在整理完成與回鎖之間，確認原 writer 完成兩次整理後退出 |
| N9 | 兩次整理時刻由 writer 記錄，間隔斷言至少一秒；不依觀測執行緒的喚醒時間 |
| N10 | 本次專屬暫存檔關檔後改名；profile.main 等成品再停 daemon，逾時明確失敗 |
| N11 | `5ff002e32` 採固定 16／32／4 KiB 配置，沿用既有歸還事件；主 heap 重用與碎片回歸通過 |
| N12 | 本次單輪 memory／command 及大輸出片段的數字見下節；原 judge 判定原樣保留，正式數字由編排者在安靜主機統一量測 |
| N13 | 1 READY 的 16 KiB 容差照實比較；RSS 超額交由瘦身線，正式低負載量測與 RSS 不列本線未完成項目 |

不成立主張：無。SPEC-GAPS：無新增；本線未處理其他分支的 graceful_stop 等項目。實機與擁有者驗收維持 BLOCKED-OWNER，未以假板結果替代。

## 第 1 輪單次參考值

每個情境每側一次，完整參數，沒有多輪、額外整輪暖機或 rx／rpc 組量測；大輸出只重用既有 rx_full 的命令片段與全部工作量／WAL／完成驗證。23 個 worker 與三筆大輸出輔助樣本皆無執行或 cleanup 錯誤、無殘留程序。原 judge 保留 memory 13 列、command 4 列 INSUFFICIENT（每側僅一輪）；以下只是參考數字，不是正式 PASS。

| 匿名記憶體（KiB） | v052 本次單筆 | 定案版本本次單筆 | 門檻 | 單筆對門檻 |
|---|---:|---:|---:|---|
| 0 READY | 992 | 684 | 830 | 低於 |
| 1 READY | 2,596 | 1,312 | 1,560（N13 容差 16） | 低於 |
| 4 READY | 7,612 | 2,576 | 3,150 | 低於 |
| 8 READY | 14,204 | 4,132 | 4,950 | 低於 |
| capture5 | 31,592 | 4,172 | 2,970 | 超出 1,202 |

另有 cmd1000 匿名 2,624 KiB、restart RSS peak 9,116 KiB。RSS 的 0／1／4／8 READY、capture5 分別為 7,456／8,852／10,176／11,732／11,904 KiB；依 N13 由瘦身線處理，不列本線未完成項目。

| CPU 指標 | 同程式 unset | 定案版本 | v052 | 定案／unset | 定案／v052 |
|---|---:|---:|---:|---:|---:|
| 大輸出 ms／MB | 84.340005 | 88.494031 | 131.713777 | 1.0493 | 0.6719 |
| 16 KiB 命令 ms | 9.041012 | 14.726096 | 7.777455 | 1.6288 | 1.8934 |

命令總時間 p50 為 56.893610 ms（unset 56.894300、v052 57.402656），console echo 為 0.648805 ms（unset 0.637281、v052 0.673878）。大輸出本次 load1 約 9.1～10.4，保留主機負載與逐筆數據，不將單筆或噪音結果當成穩定效能結論。

**本次未證實 N12。** capture5 與 16 KiB 命令的單筆參考均超出規則中的界線，與前次含 preload 的單輪篩選不能視為同一份驗收。沒有宣稱匿名五項或 CPU 全部通過；依接續指令直接採定案值、不再篩選或追加量測，這些差異交由編排者正式低負載量測核對，該量測不列本線 REMAINING。

本次候選入口是 `target/d5-close-resume/bins/`，v052 是指定 `bench-bins/v052`；同程式 unset 沿用中斷前保留的 `target/v053-mem-round4/mmap16/bins/unset/`，與本次產品同樣保留 arena＝2、mmap＝16 KiB，僅不設 trim／pad，沒有用舊 mmap 分界比較 N12。前次審查起點的修正前執行檔仍保留於 `target/v053-mem-round4/bins/start/`（38c965c4b），不覆蓋為本次候選。

| 入口 | daemon SHA-256 | CLI SHA-256 |
|---|---|---|
| 定案產品 `5ff002e32` | `b30a8ebfa83726c390294503c8acb27240cd3360f5949e84a5b48461a1c147f4` | `fd045b462c43784cf10cdb45b0e011f4dbfe69041e0b947a433bc12f477af095` |
| 同程式 unset trim／pad | `cf89869a50dcde539578768428fbed9f4ecb1bf74c18abd87aad6b8eae036977` | 同上 |
| v052 | `aec89de8f9761565721e3e4479a340e99a01de8278a05b866bc1a214b2e7f798` | `f10bce552272b64212b83b22f1d245e8f56e2754d56c17d05f891b44c9ce04c0` |

可隨提交取得的原始數據、原 judge 判定、重用腳本、前次紅燈與本次測試摘要收在 [收尾證據](rust-refactor/reviews/evidence/v053-memory-close.json)。完整本次 log 留在 `target/d5-close-resume/`；不依賴重開機前的 `/tmp` 內容。

## 第 1 輪驗證與交付

| 驗證 | 實際結果 |
|---|---|
| sw-pal 整包，test-fakes | 712 passed、0 failed、45 ignored |
| sw-core 整包，test-fakes | 3,677 passed、0 failed、1 ignored |
| sw-daemon 整包，test-fakes | 954 passed、2 failed、10 ignored |
| 三 crate 合計 | 5,343 passed、2 failed、56 ignored，cargo rc=101 |
| Windows workspace（含 tests），無／有 test-fakes | 兩者 rc=0 |
| cfg boundary | rc=0 |
| tools.contracts check | ok=true，findings=[]，rc=0 |
| regen_lock --check | 兩項 OK，rc=0；沒有修改鎖檔 |
| policy_check | 25 pass、0 fail、2 warn（R-19、R-22），rc=0 |
| Python 探針與 changelog fragments | 6 passed，rc=0；保留 conftest 隔離與 live guard |
| 配置器 focused 回歸 | 5 passed，rc=0 |
| Release build | rc=0 |

兩個失敗 ID 為 `default_cli_update_scope_cannot_bypass_foreign_daemon`（缺 `SW_TEST_SERIALWRAP_NO_FAKES` 特製 CLI）與 `handoff_then_successor_never_double_held`（缺 feature CLI 的 release manifest），均在 `handoff_stop`，屬 brief 明列例外，原始 FAIL 與 rc=101 保留。前次 `baseline-handoff.log` 已在 38c965c4b 重現同樣的 24 passed／2 failed；38c965c4b 到本次起點 0aaec9db7 的兩份 fixture 原始碼完全無差異，且本次同樣未提供這兩份 fixture。前次 issue 312 的單次失敗本輪未出現，`issue311_window_regression` 整檔通過；不將它當成忽略新失敗的理由。

既有碼待辦：上述兩個 handoff fixture 例外；前次 issue 312 的 SESSION_NOT_FOUND 競態證據保留於附錄與收尾證據，本線未改動。SPEC-GAPS：無新增；擁有者／硬體驗收仍是 BLOCKED-OWNER。

依執行環境的明文限制，本次不執行 cargo test --workspace、全套 pytest、contract_blackbox、slice gate、Docker、Windows 程式或出口證據 driver。全部測試在前景等待結束，slot wrapper 取得名額後才套用沙箱；HOME、XDG、SERIALWRAP 目錄與服務管理工具皆隔離，僅使用自建 PTY 假板。

## D6：16 KB 命令的 CPU 與背景擷取的常駐頁

起點為第二十二批（`2a73ec221`）。安靜主機四輪的正式結果由編排者量測：16 KB 輸出命令 9.01 ms，0.5.2 為 7.12 ms（1.27 倍）；5 份背景擷取後匿名 3,928 KiB，門檻 2,970 KiB。本節的計數是原因證據；毫秒與 KiB 只跑一、兩次，只作參考值，不取代正式結果。原始資料在[本輪計數](rust-memory-v053-d6-counts.json)。

量測用的執行檔與來源 commit 如下；完整雜湊（含 CLI）在原始資料的 `binaries`，取自各 bundle 的發行 manifest，並與執行檔的實際雜湊核對：

| 標籤 | 建置來源 commit | daemon SHA-256（前 16 碼） | 用途 |
|---|---|---|---|
| `v052` | `bc1044d69` | `aec89de8f9761565` | 0.5.2 正式版 |
| `base`（起點） | `9373c8529` | `6f09d221b1f89d20` | 起點正式版 |
| `cand`（候選） | `b1f0c89b7` | `1a5eeda5a27d0d77` | 第 1 輪候選；本節標「候選」的數據都取自這一版 |
| `cand2`（第 2 輪候選） | `abc2f5fd5` | `d9a87017ee228a1d` | 恢復索引搬移下限之後；只量 5 份背景擷取 |

建置來源與審查用的 commit 不同，兩者之間的產品差異如下：

- 分支起點是 `2a73ec221`，`base` 建自較早的 `9373c8529`。兩者之間 `crates/` 只改了一個測試檔（`crates/sw-pal/src/device_watcher/idle_tests.rs`），產品程式相同。
- 第 1 輪受審的 HEAD 是 `ef44eb06b`。`cand` 之後到這裡，產品只少一個 `Copy` 型別的 `.clone()`。
- `cand2` 比第 1 輪受審的 HEAD 只多一項產品差異：索引搬移的下限恢復為 64 KiB。這只在擷取結案時生效，所以 16 KB 命令、READY 記憶體、輸出、延遲與回顯沒有重量。

### 原因：每個命令約 4.4 MB 的逐字元位置表

原本推測 16 KB 的暫存剛好落在 mmap 分界上反覆映射，計數顯示不是。輸出本身的複製只佔少數；真正的來源是命令完成判定為**每個輸出字元**建立的位置表。每個命令全部約配置 6.0 MB，改完剩 1.5 MB，消掉的約 4.4 MB 都在這裡；判定在一個命令內做兩次（資料到達時篩選一次、靜置期滿採用一次），每次約 2.2 MB：

| 來源（每命令，配置 bytes） | 起點 | 候選 |
|---|---:|---:|
| 回顯比對的最長共同前綴表 | 1,272,000 | 0 |
| 逐字元來源範圍表（`clean_text_with_source_ranges`） | 1,028,096 | 0 |
| 逐字元 `Vec<char>`（尾行 prompt、多重折行） | 632,720 | 0 |
| 回顯搜尋的反轉字元與行首表 | 508,624 | 0 |
| 折行證據（起點為逐字元前綴表；候選為清理後文字與少量標記） | 507,424 | 64,256 |
| 全部配置 | 5,956,453 | 1,539,383 |

直方圖只記錄單筆 4 KiB 以上的配置，並保留 bytes 最多的 40 個來源。起點剛好用滿 40 個，所以起點各列是下限；候選只有 26 個，沒有截斷。這些表每張 63～257 KB，都超過 16 KiB 的 mmap 分界，所以每張都是一次映射、逐頁缺頁、一次解除：

| 每命令 | 0.5.2 | 起點 | 候選 |
|---|---:|---:|---:|
| `mmap`／`munmap` | 0／0 | 37.12／37.12 | 1.23／1.23 |
| `brk` | 0 | 14.40 | 0.20 |
| `madvise` | 2.00 | 0 | 1.77 |
| 缺頁（未追蹤，兩次） | 369.3／337.9 | 1,088.6／1,105.1 | 36.2／42.5 |
| 命令執行緒 CPU ms（兩次） | 2.05／1.96 | 3.93／3.93 | 1.51／1.41 |
| 整個 daemon CPU ms（兩次） | 6.89／6.72 | 8.50／8.56 | 6.20／5.85 |

所以起點比 0.5.2 多出的時間都在命令執行緒：3.93 對約 2.0 ms，多約 1.9 ms；整個 daemon 多約 1.7 ms（其他執行緒略少）。同一條執行緒每命令多了約 37 組映射與解除、約 750 次缺頁。0.5.2 沒有這些映射，推論是同樣的暫存留在 heap 內重用；0.5.2 沒有做配置直方圖，這一點未經證實。

系統呼叫取自 40 個命令的 ptrace 計數，其餘取自 60 個命令。三個版本在同一段時間內交錯執行，負載約 1。同一組程式在負載 33～37 時的缺頁數相近，毫秒較高，也保留在原始資料。

改法是讓這些表不必存在，沒有重用緩衝，也沒有改動配置器參數：

- 折行標記只記出現的位置，查詢改用二分搜尋。
- 第一行就是完整命令回顯時（含前面帶 prompt）直接比對字串；沒有折行時逐行檢查行尾。只有回顯被折行，或命令本身含換行，才建立原本的索引。
- 尾行 prompt 的各項判斷只取最後一行；判定各步驟共用同一份清理後文字，以借用取代複製。
- `RxSnapshot::as_published_at` 不再先複製整份文字再丟掉。

因為沒有跨命令保留的緩衝，帳密或人工輸入不會經由重用的記憶體出現在別的命令、session 或日誌。

舊的逐字元實作原樣留在測試中作為對照：以 8 種片段組成長度 0～4 的全部 4,681 種輸入，配合 5 種 prompt、5 種命令與 6 種字面逐一比較；折行標記另以 13 種片段的全部 30,941 種輸入，與逐字元來源範圍比較。`prompt_prefixed_echo_evaluation_allocates_a_small_multiple_of_the_output` 在起點程式上的單筆配置為 256,048 bytes（輸入 15,988 bytes）而轉紅；現在單筆不超過輸入的 2 倍、合計不超過 8 倍。

### 5 份背景擷取：存活配置與空頁

起點在 5 份 10 MB 擷取全部讀回之後，存活配置共 1,110,779 bytes（2,119 筆）：

| 來源 | 起點 bytes | 候選 bytes | 第 2 輪候選 bytes | 仍存活的原因 |
|---|---:|---:|---:|---|
| 5 份擷取的段索引 | 327,680 | 166,080 | 327,680 | 容量 2,048 格、實際約 1,040 段；空槽約 32 KiB，低於 64 KiB 的搬移下限（N7），留在原處 |
| RX 視窗 | 199,424 | 267,776 | 267,776 | 工作中的視窗，固定上限；各次停在不同容量 |
| reader 待處理佇列 | 65,536 | 65,536 | 65,536 | 工作中的佇列保留容量 |
| RPC 連線讀取緩衝 | 65,536 | 65,536 | 65,536 | 連線仍開著 |
| console 溢位紀錄 256 筆 | 42,496 | 42,496 | 42,496 | 工作中的紀錄，固定上限 |
| state 存檔佇列 | 25,088 | 25,088 | 25,088 | 固定容量的通道 |
| 其餘（regex 快取、通道區塊、行緩衝等） | 385,019 | 391,799 | 384,986 | 單項都不超過 32 KiB |
| 合計 | 1,110,779 | 1,024,311 | 1,179,098 | |

第 1 輪曾把索引搬移的下限降為 24 KiB，候選的索引因此較小。這違反 N7：每份擷取結案時要在索引鎖內搬移約 1,050 格。第 2 輪恢復 64 KiB，索引容量與起點相同，存活配置也沒有比起點少，所以匿名頁的下降不是來自存活配置。推論主要來自下述的空頁歸還與少複製一次；第 2 輪候選也含命令完成判定的改動，各項的貢獻沒有分開量測。

存活配置只有約 1.1 MB，但匿名頁有 3.8 MB。分段取樣顯示，差額主要在**讀回**時產生：第 5 份結案後 2,868 KiB，全部讀回後 3,812 KiB，再等 5 秒不變；此時主 heap 內有約 880 KiB 整頁空著。每頁讀回 200 段、每段約 4 KB 的字串，組裝回應時又整份複製一次；釋放後空頁卡在 heap 中段，而擷取已結案、寫入執行緒沒有工作，沒有人會再整理。

改法：

- 組裝 RPC 回應改為搬移內容（`PyDict::merge`），鍵順序與輸出 bytes 不變。
- 一條連線累積讀回 256 KiB 以上時，在「已結案的擷取讀到空頁」或連線結束的時刻歸還空頁。歸還在回應寫出、內容釋放**之後**進行，不延後該筆回應。落地檔寫入執行緒還在就交給它（沿用 1 秒間隔），不在就由該連線的執行緒整理一次。不新增執行緒、定時工作或閒置喚醒。

由連線執行緒直接整理時沒有 1 秒間隔，次數的上界是「每次整理前，該連線至少已讀回 256 KiB」。擷取仍在進行並持續落地時，寫入執行緒通常還在，走的是有間隔的那條。這裡不能改成「間隔內就略過」：寫入執行緒收工後連續讀回多份，最後幾份的空頁就又沒人歸還。

歸還路徑只取工作佇列鎖，不持有任何擷取的索引鎖；停止後不做事。保留份數、內容、游標與丟棄計數的程式沒有改動。

同一段時間內先後各跑一次（負載約 2～5）的匿名頁：

| 匿名 KiB | 主 heap | 次 arena | 其他映射 | 堆疊與檔案私有頁 | 合計 |
|---|---:|---:|---:|---:|---:|
| 起點 | 440 | 2,248 | 684 | 684 | 4,056 |
| 候選 | 484 | 780 | 524 | 708 | 2,496 |
| 起點（第 2 輪同時段） | 484 | 2,200 | 684 | 692 | 4,060 |
| 第 2 輪候選 | 476 | 832 | 684 | 688 | 2,680 |

候選另有一次安靜時的取樣為 2,480 KiB；起點在高負載時的一次為 4,356 KiB。第 2 輪候選的匿名頁比候選多 184 KiB。另兩次掛探針的執行中，恢復原容量的索引多 161,600 bytes（約 158 KiB）存活配置。兩者取自不同次執行，索引對匿名頁差額的貢獻未分離量測。2,680 KiB 低於門檻 2,970 KiB，餘裕約 9.8%。

後續（D7）發現這個情境的結果有兩種落點，2,680 KiB 屬於較低的一種；同一支執行檔也量到 2,992～3,056 KiB，超過門檻。見[擷取門檻的兩種落點](bench-v053.md#擷取門檻的兩種落點)。

存活配置取自掛有計數探針的另一次執行。第 2 輪那次在停止時回報 `rc=-15`：探針在 daemon 封鎖 SIGTERM 之前就建立自己的執行緒，停止訊號因此以預設動作結束行程。快照在停止之前已取得；同輪未掛探針的兩次執行停止時都正常。

### 其他情境的單次參考值

| 情境 | 0.5.2 | 起點 | 候選 | 門檻 |
|---|---:|---:|---:|---:|
| 匿名 KiB：0 READY | — | 712 | 712 | 830 |
| 匿名 KiB：1 READY | — | 1,296 | 1,264 | 1,560 |
| 匿名 KiB：4 READY | — | 2,340 | 2,344 | 3,150 |
| 匿名 KiB：8 READY | — | 3,700 | 3,928 | 4,950 |
| 大輸出命令 CPU ms／MB | 105.15 | 101.40 | 100.42 | 0.5.2 的 1.1 倍 |
| 全速 RX CPU ms／MB | 60.50 | 54.10 | 52.13 | — |
| 命令額外延遲 ms | — | 0.718 | 0.701 | 不變慢 |
| console 回顯 ms（兩次） | — | 0.652／0.767 | 0.762／0.738 | 不變慢 |

候選在四檔的餘裕為 14%、19%、26%、21%，都高於 5%。第 2 輪候選的正式 bundle 通過 size-gate：daemon 剝除符號後 4,974,568 bytes，上限 5,067,526。

限制：回顯被折行，或裝置不回顯而輸出又含行尾空白時，仍會建立逐字元索引；這兩種情況的行為與起點相同。只讀一頁就停、連線又一直開著的客戶端，其空頁要到連線結束才歸還。

## 附錄：歷史候選與中斷前證據

以下完整保留早期來源分析及候選四輪表，供比較取樣入口。各節的候選、未完成狀態與未採用方案均屬歷史，不是目前產品配置或本次待辦；`/tmp` 路徑若未還原則沒有證據，不據文字重建。

本輪起點為 `8af0f4fc3`，分支 `feature/v053-mem-3`。本文件記錄量測方法與結論。

### 方法

- 正式候選使用 release profile、glibc、預設 unwind，各自建置 daemon 與 CLI，避免 CLI 因 Cargo feature 合併而帶入 daemon 的 regex 引擎。保留修正前執行檔與 SHA-256。
- `python3 -m scripts.rust.bench_v053 memory` 比較指定的 0.5.2 執行檔與候選；四輪 ABBA，參數維持完整設定。主機負載超限仍保留 INVALID，以 `bench-ref.py` 重算中位數作參考，不改 judge。
- 全部 daemon 使用量測台建立的 `/tmp/sw.*` 環境與自建 PTY 假板，明定 profile、socket、lock 與 by-id/by-path 目錄。不存取 production daemon、設定、狀態或實體 tty。
- 來源取樣分成兩組：未插樁 release 以 `/proc/<本次子行程 pid>/smaps` 計算常駐匿名頁；另一個相同候選由獨立 `LD_PRELOAD` 探針追蹤 malloc/calloc/realloc/free 的存活配置與呼叫堆疊。後者只用於歸因，其額外記憶體與執行緒不納入正式記憶體比較。
- 呼叫點以 ELF 的載入基址換算虛擬位址，再由保留符號的執行檔批次 `addr2line -aifCe` 解析。不得直接以映射的檔案位移作程式位址。
- 2 MiB 匿名可讀寫映射另列為 pthread stack 映射常駐頁，包含仍存活與 glibc 快取的 stack；不是宣稱最深使用量。沒有調整執行緒 stack 大小，亦沒有以虛擬預留量推算節省量。

### 初次來源結論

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

### 四輪起點參考值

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

### glibc 歸還頁試驗

隔離 release 子行程另加一條探針執行緒；只在自己建立的 pid 收到 SIGUSR2 後呼叫一次 `malloc_trim(0)`。不是產品配置，也不計為正式四輪數字。保留相同行程的歸還前後 smaps、malloc_info 與呼叫執行緒 CPU 時間：

| session 數 | 歸還前匿名 KiB | 歸還後匿名 KiB | 減少 KiB | trim CPU µs |
|---|---:|---:|---:|---:|
| 0 | 1,120 | 816 | 304 | 69 |
| 1 | 2,404 | 1,548 | 856 | 137 |
| 4 | 4,252 | 3,352 | 900 | 175 |
| 8 | 6,912 | 5,908 | 1,004 | 519 |

單靠歸還空頁仍未達到 4／8 READY 的匿名門檻。8 READY 試驗的 glibc `uordblks` 為 2,781,552 bytes、`fordblks` 為 7,544,464 bytes；配置器統計含 tcache 等配置器帳目，不能把 `fordblks` 直接當作可歸還的常駐頁。優先檢驗 arena 的分散配置，而非新增高頻 trim。

### arena 上限候選與驗證限制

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

### 原始資料

本 worktree 的 `target/v053-mem-round1/` 保留 `before-bin/`、`before-sha256.txt`、建置紀錄、`profile-<session數>-False.{smaps,maps,status,rollup.json}`、`profile-<session數>-True.heap`、`heap-symbols.json`、`sources-smaps.json`、`sources-heap.json`。量測輔助原始碼同放此目錄：`heap_probe.c`、`profile.py`、`classify_heap.py`。每份 heap dump 的 `missed=0`；此追蹤僅涵蓋攔截的配置 API，並非完整的 allocator 內部帳本。

### 第 2 輪：探針位址重用修正

前輪 heap 表撤回作為定量結論的依據：舊 `realloc` 在 glibc 返回後才分別刪舊、登記新位址，另一條執行緒能先重用並登記舊位址，隨後被錯刪；`missed=0` 不能排除此情況。smaps 與未插樁 benchmark 不依賴探針，原始數字仍保留。

探針原始碼與分類程式現保存在 `scripts/rust/memory_probe/`。`malloc`、`calloc`、`realloc`、`free` 的配置器呼叫與追蹤表更新，以及 dump 的表格讀取，都在同一 mutex 下；回呼的內部配置以 thread-local `inside` 排除，避免 backtrace／stdio 遞迴。`realloc` 失敗保留舊紀錄；零長度依限定的 Linux glibc 語意移除。探針只用於來源歸因，不連入 daemon、不參與正式 memory／CPU 數字。

`tests/test_v053_heap_probe.py::test_realloc_address_reuse_is_atomic` 以假配置器固定安排 A 搬移後、B 重用舊位址的順序。舊探針穩定得到「重用配置 0 bytes、搬移配置 44 bytes、missed=0」而轉紅；修正後為 22／44 bytes，另驗證失敗、原址與零長度 `realloc`，1 passed。與 fragment 測試合跑為 2 passed。紅綠紀錄保存在 `target/v053-mem-round2/probe-{red,green}.log`。既有前輪探針與 dump 原樣保留，不覆寫基準。

### 第 2 輪：arena 頂端空頁候選

arena 上限候選的單次 `malloc_trim(0)` 診斷，0／1／4／8 session 匿名頁由 1,076／1,896／3,392／5,012 降至 776／1,368／2,808／4,480 KiB，呼叫執行緒 CPU 為 65～171 µs。這是獨立插樁子行程，並非產品增加 trim。另以 glibc 啟動參數 `trim_threshold=0:top_pad=0` 驗證自動歸還策略，未插樁單次匿名頁為 712／1,560／2,928／4,764 KiB；capture5 仍為 3,776 KiB。原始資料分別在 `target/v053-mem-round2/trim-*` 與 `auto-trim-profile/`，不能拿這些單次試驗當四輪驗收。

因此新增候選：僅在原有 daemon 的 Linux glibc 組裝點設定 `M_TRIM_THRESHOLD=0` 與 `M_TOP_PAD=0`，沿用既有 free／arena 頂端回收，不加執行緒、不在 RX／RPC／命令路徑插入 trim。配置容量、佇列上限與期限未改，未縮小 stack。這同時停用 glibc 的動態 mmap／trim 門檻調整；是否增加尖峰 CPU 成本必須由後續量測判定。

新增 `daemon_releases_top_pages_after_temporary_allocations`：全新子行程先建立平台能力包，以固定容量的索引保留 16 份各 64 KiB 暫存配置、逐位元組驗證，確認至少觸及 960 KiB 匿名頁，再逆序釋放。smaps 統計使用 stack buffer，避免統計自己的小配置卡住頂端；斷言釋放後最多比配置前多 64 KiB。原產品為 312 → 1,336 → 440 KiB，留下 128 KiB 而轉紅；候選為 312 → 1,336 → 312 KiB，留下 0 KiB 而轉綠，與 arena 容量測試合計 2 passed。紀錄為 `trim-red.log`、`trim-green.log`。這是空頁回歸證據，不代替整包測試與四組 benchmark。

### 第 2 輪：capture 結案索引

修正探針的 capture5 呼叫堆疊顯示，`ChunkStore::push` 的五份索引配置合計 327,680 bytes；不是尚未落地的 50 MB 輸出內容。環形淘汰先加入再移除最舊段，因此成長後的 `VecDeque` 會保留空槽。

新回歸在原程式上形成 2,048 個實體槽、保留 1,024 個 chunk，結案後仍是 2,048 槽而轉紅。候選只在既有 active → done/error 轉換點，把實體索引收成 1,024 槽；有磁碟與純記憶體、強制與 quiet window 結案都檢查保留的 Unicode chunk、cursor、丟棄計數及字元總量不變，期限前維持原容量。`v053_spool` 25 passed、逐位元組 parity 9 passed。

收縮先以 `try_reserve_exact` 取得完整的新索引；失敗立即保留舊索引，不搬移資料，也不讓命令／RX 走配置失敗路徑。額外單元測試注入預留失敗，確認跨越環形尾端的槽位、內容與容量原樣保留，1 passed。寫入執行緒與收縮共用原有索引 mutex，搬移不丟失檔案參考。未更改邏輯容量、段邊界或丟棄規則；匿名頁實際改善量仍須由後續 release 量測判定。原始紀錄為 `index-red.log`、`index-focused-final.log`、`index-oom-lib.log`。

### 第 2 輪：結案後歸還碎片空頁

9eec96f2d 的 capture5 單行程診斷中，在 capture 結案後再呼叫一次 `malloc_trim(0)`，匿名頁由 3,728 降至 2,732 KiB，呼叫執行緒 CPU 為 244 µs。這 996 KiB 可歸還空頁不能列成受保護 UART／console 檔案的不可縮減存活配置。原始資料為 `target/v053-mem-round2/capture-trim-final/`；不是正式量測。

回歸測試保留 16 份交錯的 4 KiB 配置，釋放其間的 64 KiB 暫存，驗證不是只能回收 arena 頂端。原程式匿名頁 344 → 1,432 → 1,432 → 1,432 KiB（配置前／峰值／暫存釋放／結案後），超過配置前加 256 KiB 而轉紅；候選為 344 → 1,432 → 1,432 → 472 KiB，歸還 960 KiB，所有小配置與 capture 保留內容仍完整。測試位於 Linux/glibc 的 PAL 測試檔；紅綠紀錄為 `late-trim-pal-red.log`、`late-trim-green.log`。

產品在原有 capture 結案收縮索引之後，解除索引鎖，再以原有佇列鎖設一個請求旗標。只喚醒已有的 spool writer，不新增工作、不占資料佇列、不建立執行緒。writer 先處理原有工作，佇列清空後沿用一秒最短間隔整理；整理前先清旗標，期間抵達的新請求留到下次。writer 已停止時不做此 best-effort 回收。沒有調整期限、stack、落地檔格式或失敗／丟棄規則。

### 第 2 輪：最終候選比較與驗證結論

本節更新前文第 1 輪「未派工／未量測」及中間候選的狀態，歷史資料原樣保留。產品候選為 `ca4778a92`，修正前為 `8af0f4fc3`。arena 上限單獨候選 `a752d4c45` 的四組資料在 `comparison/`，頂端空頁候選 `9eec96f2d` 在 `final-comparison/`；最終四組資料為 `compact-comparison/`，以下相對路徑均位於 `target/v053-mem-round2/`。沒有修改 judge 或把 INVALID／INSUFFICIENT 改成 PASS。

#### 執行檔與取樣

| 角色 | commit | daemon SHA-256 | CLI SHA-256 |
|---|---|---|---|
| 修正前 | 8af0f4fc3 | `d3a8d4410a84490e63a4b872d54db213e1a5c168790f62437b4e6880ab08e52d` | `ebc09fff31d45dada716658dd8297a976f0c721642d8ba28c02eb18ece74803f` |
| arena 上限 | a752d4c45 | `65031665f83befe30891bcedeb530983c31f270396ee726be116b22d02b0009e` | `05418f1ab880a68a85ad7820166f747a03503c4c40555c84ec411fb3c466b165` |
| 頂端空頁 | 9eec96f2d | `3f399337110037e8a2352173614f4087e78cbec04de1b9e4219362a235943957` | `05418f1ab880a68a85ad7820166f747a03503c4c40555c84ec411fb3c466b165` |
| 最終候選 | ca4778a92 | `2ec75107376d83968bdd8dff5f05d6e7033f07ad4035cb580b0e8eaced891656` | `495986e02c3033debd7b8ad50072fb5be58fb0c56c9b657255ad99f01a2255bc` |

每側四輪 ABBA，完整量測參數，使用相同隔離環境與 PTY 假板，release 建置與正式量測均經指定 heavy-slot。`compact-comparison/<group>/<group>.json` 保留四輪原始值、二進位雜湊、時間及負載。工具預設 `base_label=0.5.2`，但此組以 `--base-sha256` 指定的是實際起點 `8af0f4fc3`；真正的 0.5.2 比較是前文與 `target/v053-mem-round1/before-memory/`。

#### memory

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

#### rx

| metric | 修正前 | 最終候選 | 候選／修正前 | 原始判定 |
|---|---:|---:|---:|---|
| `rx.cpu_ms_per_mb.baud115200` | 4,756.662 | 4,844.374 | 1.0184 | INVALID |
| `rx.cpu_ms_per_mb.bootquiet` | 5,080.342 | 4,655.253 | 0.9163 | INVALID |
| `guard.rx_fullspeed_cpu_ms_per_mb` | 82.429 | 80.828 | 0.9806 | INVALID |
| `guard.cmd_bigout_cpu_ms_per_mb` | 107.191 | 117.768 | 1.0987 | INVALID |

#### command

| metric | 修正前 | 最終候選 | 候選／修正前 | 原始判定 |
|---|---:|---:|---:|---|
| `command.extra_latency_ms` | 0.771 | 0.772 | 1.0013 | INVALID |
| `command.total_p50_ms` | 57.004 | 56.995 | 0.9999 | INVALID |
| `guard.cmd16k_cpu_ms` | 7.108 | 8.983 | 1.2638 | INVALID |
| `guard.console_echo_ms` | 0.661 | 0.663 | 1.0031 | INVALID |

#### rpc

| metric | 修正前 | 最終候選 | 候選／修正前 | 原始判定 |
|---|---:|---:|---:|---|
| `rpc.session_list_p50_ms.s1` | 0.263 | 0.250 | 0.9516 | INVALID |
| `cli.daemon_status_p50_ms.s1` | 11.271 | 10.644 | 0.9443 | INVALID |
| `guard.rpc_ping_p50_us` | 118.263 | 115.901 | 0.9800 | INVALID |
| `rpc.session_list_p50_ms.s8` | 0.781 | 0.823 | 1.0539 | INVALID |
| `rpc.health_status_p50_ms.s8` | 13.564 | 14.010 | 1.0329 | INVALID |
| `cli.daemon_status_p50_ms.s8` | 15.230 | 16.350 | 1.0736 | INVALID |

原始判定計數：{"INVALID": 27}。RSS／匿名頁為 KiB；RX CPU 為 ms/MB；命令與 RPC 為 ms，ping 為 µs。以下以 brief 允許的四輪中位數作參考，不另行宣告正式 PASS。

#### 匿名與 RSS 門檻

| 情境 | 候選匿名 KiB | 匿名門檻 | 候選減門檻 KiB | 候選 RSS KiB | RSS 門檻 |
|---|---:|---:|---:|---:|---:|
| 0 session | 702 | 830 | -128 | 6,970 | 7300 |
| 1 READY | 1,562 | 1,560 | +2 | 8,842 | 8350 |
| 4 READY | 2,850 | 3,150 | -300 | 10,154 | 10050 |
| 8 READY | 4,728 | 4,950 | -222 | 11,992 | 11800 |
| capture5 | 2,624 | 2,970 | -346 | 10,138 | 僅公布 |
| 重啟峰值 | — | — | — | 8,882 | 9,000 |

N4 四項參考比值：全速 RX 0.9806、大輸出 CPU 1.0987、console 回顯 1.0031、命令總時間 0.9999；各項門檻為 1.05。工具額外的 16 KiB 命令 CPU 比值為 1.2638（工具門檻 1.1）。原始 INVALID 與數值超標須分開記錄。

#### 修正探針重新取得的起點來源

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

#### 最終候選來源表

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

#### 驗證

`sw-pal`、`sw-core`、`sw-daemon` 整包以 `--features test-fakes --no-fail-fast` 執行，合計 {"passed": 5257, "failed": 2, "ignored": 54}；實際失敗 id 為 `default_cli_update_scope_cannot_bypass_foreign_daemon`、`handoff_then_successor_never_double_held`。原始紀錄 `crates-compact.log`，摘要 `crates-compact-summary.json`。

Windows workspace `--tests` 交叉編譯與整包 gate 的原始結果為 `gates-compact.json`：`{   "cli_build": 0,   "crates": 101,   "windows_plain": 0,   "windows_fakes": 0 }`。


#### 未採用的配置器試驗

原始結果位於 `mmap-trial-1048576/`、`mmap-trial-4194304/` 及 `mmap-trial.log`。試驗只在獨立子行程以 LD_PRELOAD 包裝 `mallopt`，實際底層執行檔為保留的 `9eec96f2d`，沒有改動產品或替換 glibc；wrapper 與底層二進位雜湊分開保留。

固定 mmap 門檻為 1 MiB／4 MiB 時，16 KiB 命令 CPU 四輪參考比值為 1.1583／1.1317，仍超過工具 1.1 守門。單次 1 READY 匿名頁分別為 1,552／1,772 KiB；4 MiB 試驗超過 1,560 KiB。另一個保留 16 KiB top pad 的試驗，CPU 比值 1.2712，1 READY 匿名頁 1,612 KiB。這些試驗都未提供同時滿足 CPU 與記憶體的證據，因此未採用，沒有放寬 judge 或重新解讀 INVALID。

最終 cfg 邊界、`tools.contracts check`、凍結鎖 `regen_lock.py --check`、policy 均 rc=0，原始紀錄為 `final-{cfg,contracts,lock,policy}.log`。Python 探針及 resource marker 10 passed，fragment 1 passed，分別為 `final-python-probe-markers.log`、`final-python-fragment.log`。初次把三檔一起交給 light-slot 被以 rc=125 拒絕，未啟動 pytest；拆成兩次允許的小測試後均完成。此拒絕不是測試失敗。

本輪程式與測試提交範圍為 `a752d4c45..ca4778a92`；性能基準保留分支起點 `8af0f4fc3`，兩者用途不同。N3 的容量、背壓、丟棄、chunk／cursor 與 quiet deadline 斷言未放寬；索引預留失敗仍保留全部舊槽。N6 未觸發 stack 尺寸調整。未修改 N5 三檔、契約／比較器／judge、驗收案例或凍結鎖。

#### 剩餘來源、限制與未採用試驗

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

#### 審查處理與驗證邊界

- `V053-a752d4c-2`：fixed `e2c2b2baf`。探針的配置器呼叫、表格更新與 dump 在同一鎖內，固定順序位址重用回歸已確認紅轉綠；以修正探針重新取得起點及候選來源。
- `V053-a752d4c-1`：本次文件提交補齊候選 release、兩側雜湊、四組完整原始資料、四輪表與整包結果；「缺少數據」已處理，數據顯示整體驗收仍未達成。不得將補齊證據寫成效能已通過。
- 不成立主張：無。
- SPEC-GAPS：無新增契約缺口；N5 來源與建議只作交接，未擴權實作。擁有者／硬體 BLOCKED-OWNER 項目未變動。

整包兩個最終失敗均為 brief 明列的特製 CLI fixture 例外，尚未進入交接行為斷言：`default_cli_update_scope_cannot_bypass_foreign_daemon` 缺 `SW_TEST_SERIALWRAP_NO_FAKES`；`handoff_then_successor_never_double_held` 缺對應的 `release-manifest.json`。未改案例或斷言。

既有碼待辦另有中間候選 `9eec96f2d` 整包的 `issue312_parallel_attach_uses_actor_accepted_password_profile`：在本輪起點 `a752d4c45` 的 repo 內隔離 archive 重跑完整 `issue311_window_regression`，第六輪同一行重現 `SESSION_NOT_FOUND` 與預期 `ok=true` 不符（43 passed、1 failed）；前五輪各 44 passed。原始紀錄為 `issue311-baseline-{1..6}.log`、`issue311-baseline-repeats.json`。這是同一起點反例證據，不以「已知 flaky」放行；最終 `ca4778a92` 整包未重現。中間整包為 5,253 passed、3 failed、54 ignored；不能混為最終的 5,257／2／54。

配置器三支測試、capture／parity 34 支、索引配置失敗保留原資料的單元測試、spool 覆蓋與 Python 探針／marker／fragment 均有各自原始紀錄。Rust 記憶體回歸使用自己子行程及暫存 spool，不需實機；未新增實機 regression case。Windows 證據僅為交叉編譯，沒有執行 Windows 程式、實體 UART、Docker、全套 pytest、workspace cargo test 或出口 driver。

當時未完成項目（已由本文定案狀態取代）：

- 1 READY 匿名參考中位數仍高 2 KiB；保留來源表，須再提出同時滿足 CPU 守門的方案。
- N4 大輸出 CPU 參考比值 1.0987 高於 1.05；額外 16 KiB 命令 CPU 工具守門也超標。
- 1／4／8 READY 的 RSS 仍超標 492／104／192 KiB。
- 四組 27 列仍為 INVALID，未取得正式 PASS；不能以主機負載替代通過證據。

### 第 3 輪：D5 封口、退出與取樣競態（N7～N10）

本輪起點為 `b0e4c276a`，保留的 release 執行檔在 `target/v053-mem-round3/bins/start/`；不以舊輪的候選代替本輪起點。以下證據根目錄為 `target/v053-mem-round3/`。紅燈測試先提交於 `c6512f4c1`，產品修正為 `b5e9ea462`。

| 規則 | 原程式的固定反例 | 修正與證據 |
|---|---|---|
| N7 | 整理停在固定屏障時，下一筆 RX 無法取得 reader 閘門；`n7-red.log`，1 failed | 封口閉包只發布終態，解除閘門後才整理；`n7-final.log`，1 passed。屏障中驗證 RX 可發布、既有 cursor 可讀；終態後 RX 不再改內容或淘汰計數。搬移仍在索引 mutex 內，讀取者不會看到半搬移的索引 |
| N7 空槽門檻 | 只少一個槽或不足 64 KiB 仍配置第二份索引 | 同時至少省四分之一、64 KiB 才搬移；測試包含少一槽、低於四分之一、小於 64 KiB、大量空槽，以及預留失敗保留原環形內容；`index-green.log` |
| N8 | 結案固定發生在閒置整理完成與回鎖之間，原 writer 只整理一次便退出；`n8-red.log`，1 failed | 回鎖後同查工作、關閉、待整理旗標，新請求回主迴圈；最後一次整理更新一秒間隔。原 writer 處理第二次整理後退出，保留內容與 spawn 次數不變；`n8n9-green.log` |
| N9 | 延遲觀測端 80 ms，舊式計時斷言誤判；`n9-observer-red.log`，1 failed | test-fakes 在 writer 記錄完成時刻，以兩次 writer 時刻差驗證一秒；觀測端延遲不參與判準 |
| N10 | 標頭剛寫出即停住 dump，最終檔名已存在；`n10-red.log`，1 failed、1 passed | 探針每次以 `mkstemp` 建立專屬暫存檔，檢查寫入及關檔成功才 rename；取樣器使用本次 UUID 的成品路徑，等成品出現才停止自己的 daemon，30 秒逾時拋錯。另有只有半份暫存檔時必須逾時的測試；`python-green.log` |

收縮門檻增加後，原來 1,024 空槽的 fixture 不足 64 KiB，因此擴成 4,096 空槽；原有內容、Unicode、cursor、容量及淘汰數斷言全數保留。`spool-green.log` 為 25 passed 與逐位元組 parity 9 passed。未修改受保護的 `uart_bridge.rs`、`wal_writer.rs`、`human_console/hub.rs`，也未調整執行緒堆疊、期限、邏輯容量或丟棄規則。

本輪 Windows 只做 `x86_64-pc-windows-gnu` workspace 交叉編譯，未執行 Windows 程式；不帶與帶 `--features test-fakes` 皆成功，分別記在 `windows.log`、`windows-fakes.log`。Python 探針與 fragment 選測以 `--noconftest` 執行，避免載入一般 pytest 的 production live guard；`python-final.log` 為 4 passed。這些測試只操作自己的子行程、暫存檔與 fake RX／PTY，不需要實機回歸 case。


### 第 3 輪：配置器候選交錯量測（N11～N13）

四個候選的 `M_TRIM_THRESHOLD`、`M_TOP_PAD` 同設 0／32／64／128 KiB；對照 `unset` 使用同一份 N7～N10 修後程式，只移除這兩個 `mallopt` 呼叫，`M_ARENA_MAX=2` 不變。`start` 則是修改前 `b0e4c276a` 另建並保留的 release，`v052` 是 brief 指定的正式版。以下皆為 daemon 的 SHA-256；CLI 雜湊與全部組態另保存在 `target/v053-mem-round3/binaries.json`。

| 執行檔組態 | daemon SHA-256 |
|---|---|
| `unset` | `8f12216a5d783d4fccffffcd8b892ca36abd552f57033ebb1c2222f4b9ae45d4` |
| `k0` | `732328995632dd954b1ada8ae6fc470dc6165b27c484d0b5bbf27e3f7d256214` |
| `k32` | `04a5b77c8c540c60a9a51d04c4128203549f85dec235940207c05bd0b2b383d2` |
| `k64` | `abadd20ba8d1c8255107cd9dcc473a22a5a7bc8dde84beb1dc8d3ecbb4607a40` |
| `k128` | `428b5d0014321f1aaab3653d25d7e4cad924754fc884d5f435ecb4433b59a14f` |
| `start` | `69cd063215731aad236ab1a513ab3b5475725c1d7444a80694ee72356d5e809d` |
| `v052` | `aec89de8f9761565721e3e4479a340e99a01de8278a05b866bc1a214b2e7f798` |

候選建置皆經 `heavy-slot serialwrap-v053 nice -n 10`、release profile；原始建置紀錄為 `baseline-build.log` 與 `build-{unset,k0,k32,k64,k128}.log`。完整保留的執行檔位於本輪證據目錄 `bins/`；正式版使用 brief 指定的 `bench-bins/v052`，未修改該目錄。

只執行原工具的 `command` 與 `memory` 兩組，各四輪；每個情境依序跑 unset、0、32、64、128 KiB、start，奇數輪反轉，四個候選共用相同的 unset 四輪。每個 worker 啟動自己的隔離 daemon，沿用原情境的暖機及 5 秒 settle，不另跑整輪暖機。採完整參數，包括 16 KiB 命令 30 筆、一般命令 100 筆、1,000 筆命令後記憶體、五份各 10 MB capture 的完整重讀與 WAL 比對。全部樣本與錯誤存於 `measure-records.json`；候選各自的原 judge 報告存於 `comparison/<組態>/{command,memory}/`。未改原 judge、門檻、驗證或工作量。

N12 的大輸出另外重用既有 `rx_full` 函式的大輸出命令段，完整保留發送量、板端完成紀錄、WAL 與結果驗證，只省略其全速 RX 段；沒有執行 rx、rpc 組。原參數為 4 MB，每個候選、unset、start 與 v052 也是四輪反轉交錯，原始資料為 `bigout.json`、抽出的函式為 `bigout-extracted.py`。v052 另補原 `command_16k` 的四輪完整參數資料，以備 N12 的正式版退路比較；其餘側的 16 KiB 資料直接使用 command 組，不重跑。


本輪 `sw-core`、`sw-daemon` 整包以 `--features test-fakes --no-fail-fast` 完成 184 個測試 binary／doc-test 的結果：4,629 passed、2 failed、11 ignored，cargo rc=101。兩個失敗均為 brief 明列的 `handoff_stop` 特製 CLI fixture 例外：

- `default_cli_update_scope_cannot_bypass_foreign_daemon`：缺少 `SW_TEST_SERIALWRAP_NO_FAKES`，停止於 `tests/support/handoff_cli.rs:52`。
- `handoff_then_successor_never_double_held`：缺少 feature CLI 的 `release-manifest.json`，停止於同檔第 102 行。

原始紀錄為 `core-daemon.log`。未改案例、斷言、judge 或跳過條件，沒有其他失敗。測試父行程另建立自己的 HOME、XDG 與 SERIALWRAP 沙箱，PATH 不含 production CLI／daemon 的安裝目錄；不探測或管理 production daemon。


#### 同設 trim threshold／top pad 的四輪結果

240 個 command／memory worker 全部完成，資料與工作量驗證錯誤為 0；大輸出及 v052 的 16 KiB 補測共 32 份，也無錯誤或 cleanup 錯誤。主組記錄的 load 範圍為 5.17～43.69，原 judge 的每組 17 列、共五組 85 列均保留 **INVALID**；下列為四輪中位數參考值，並非正式 PASS。`ref-{k0,k32,k64,k128,start}.txt` 是 brief 指定的 `bench-ref.py` 對各組原始報告的輸出。

| 組態（trim／pad KiB） | 0 READY 匿名 KiB | 1 READY | 4 READY | 8 READY | capture5 |
|---|---:|---:|---:|---:|---:|
| 門檻 | 830 | 1,560 | 3,150 | 4,950 | 2,970 |
| unset | 1,044 | 1,812 | 3,242 | 5,380 | 5,864 |
| 0／0 | 702 | 1,612 | 3,218 | 5,288 | 3,484 |
| 32／32 | 752 | 1,622 | 3,290 | 5,258 | 3,572 |
| 64／64 | 784 | 1,680 | 3,256 | 5,360 | 3,776 |
| 128／128 | 790 | 1,762 | 3,274 | 5,318 | 4,008 |
| 起點 b0e4c276a | 686 | 1,630 | 3,180 | 5,264 | 3,530 |

| 組態 | 大輸出 ms／MB | 比 unset | 16 KiB ms／命令 | 比 unset | 比 v052（大／小） |
|---|---:|---:|---:|---:|---:|
| unset | 92.014504 | 1.0000 | 6.852399 | 1.0000 | 0.6105／0.5793 |
| k0 | 92.801069 | 1.0085 | 8.987370 | 1.3116 | 0.6158／0.7598 |
| k32 | 93.092267 | 1.0117 | 9.066587 | 1.3231 | 0.6177／0.7665 |
| k64 | 92.957881 | 1.0103 | 9.021182 | 1.3165 | 0.6168／0.7627 |
| k128 | 97.430143 | 1.0589 | 8.316104 | 1.2136 | 0.6465／0.7031 |
| start | 99.597577 | 1.0824 | 9.215190 | 1.3448 | 0.6609／0.7791 |
| v052 | 150.707703 | 1.6379 | 11.827859 | 1.7261 | 1.0000／1.0000 |

四個候選的大輸出 CPU 皆低於 v052；0／32／64 KiB 的大輸出與 unset 比值在 1.05 以內，128 KiB 為 1.0589。16 KiB 命令四個候選皆超過 unset 的 1.05 倍，但仍低於 v052。這符合 N12 的 CPU 退路比較條件；匿名門檻仍須另外達成，不能把 CPU 退路當成記憶體通過。

本輪起點本身的 1／4／8 READY、capture5 匿名參考值已分別超出門檻 70／30／314／560 KiB，與背景舊批 1,562／2,850／4,728／2,624 KiB 的入口與結果不同；不以舊批數字代替本輪起點，也不據此略過未達門檻。此組 0／0 的 1 READY 高 52 KiB，超過 N13 的 16 KiB 容差；其他正值候選沒有同時滿足五項匿名門檻。RSS 仍由瘦身線處理，依 N13 不列本線 REMAINING。


#### 固定 top pad＝0 的四輪補測

`k32-pad0` 僅把 `M_TRIM_THRESHOLD` 改為 32 KiB，保留兩個 arena 與 `M_TOP_PAD=0`；daemon SHA-256 為 `dd5f60a1b0423b1d73afdfbaaa484b321b54d750e18f8a6bcc50914b7b7756bc`。基準重新取相同兩 arena、unset trim/pad 的四輪，不與前組數值混合。此組 80 個 worker 與 16 份大輸出／v052 補測全部完成，資料及 cleanup 錯誤為 0；證據在 `target/v053-mem-round3/pad0/`。

| 組態 | 0 READY 匿名 KiB | 1 READY | 4 READY | 8 READY | capture5 |
|---|---:|---:|---:|---:|---:|
| unset | 1,052 | 1,884 | 3,308 | 5,328 | 5,532 |
| k32-pad0 | 696 | 1,592 | 3,194 | 5,210 | 3,918 |

大輸出 CPU 為 94.706877 ms／MB，比同組 unset 為 1.0734、比 v052 為 0.8212；16 KiB 命令為 8.965614 ms，比 unset 為 1.2222、比 v052 為 0.9498。兩項均符合 v052 CPU 退路，但五項匿名門檻仍未同時達成；1 READY 高 32 KiB，仍超過 N13 容差。此組資料保持原 judge 的 INVALID。


#### 單 arena 的四輪補測與未採用決定

單 arena 試驗只將 `M_ARENA_MAX` 改為 1，其餘程式與兩 arena 的 `k32-pad0` 相同；對照也重新建置為一個 arena、不設 trim／pad。`a1-unset`、`a1-k32-pad0` 的 daemon SHA-256 分別為 `76ab6142dc05da756db3ae460ffdd4768c01118f925dfa2119f16c3b37ee4f57`、`32dc7b01a7f96bfec65f5cbcf80bfd738ff8e70f5523acd7f60639fd25ae34b4`。仍只跑 command／memory，各四輪反轉交錯，完整參數及驗證不變，80 個 worker、16 份輔助資料均無錯誤；未增加 rx／rpc 組。原始資料位於 `target/v053-mem-round3/arena1/`。

| 組態 | 0 READY 匿名 KiB | 1 READY | 4 READY | 8 READY | capture5 |
|---|---:|---:|---:|---:|---:|
| arena 1、unset | 958 | 1,698 | 3,160 | 5,026 | 6,456 |
| arena 1、trim 32／pad 0 KiB | 698 | 1,614 | 3,090 | 4,988 | 4,536 |

候選大輸出 CPU 為 99.271043 ms／MB，比同組 unset 為 1.1187、比同組 v052 為 0.9198；16 KiB 命令為 9.197807 ms，比 unset 為 1.2823、比 v052 為 0.9936。4 READY 降到門檻以下，但其他三個非 idle 情境仍未同時達成，capture5 也高於兩 arena 的 0／0 參考值，因此未採用單 arena。

三個階段合計 400 個 command／memory worker、64 份大輸出／v052 16 KiB 輔助資料，錯誤與 cleanup 錯誤均為 0。後兩階段的 load 範圍分別為 5.69～27.79、4.67～29.76；各 17 列仍為原 judge 的 INVALID，三階段合計 119 INVALID。不同階段各自使用重新交錯取得的 unset，不合併成較有利的 CPU 基準。

**配置器決定：保留原有兩 arena、trim＝0、pad＝0；未把任何試驗組態寫入產品。** 四個指定值及兩個補測都沒有提供五項匿名門檻與 CPU 同時達成的證據，不能挑一個正值後宣告 N11／N12 完成。現行 0／0 的五項匿名參考值為 702／1,612／3,218／5,288／3,484 KiB，只有 0 READY 達標；1 READY 高 52 KiB，超過 N13 的 16 KiB 容差。其兩項 CPU 低於 v052，但 16 KiB 命令仍為 unset 的 1.3116 倍。N11 所要求的執行中保留少量頁及 N12 的完整數字驗收仍未完成。沒有新增歸還點、執行緒或閒置喚醒，沒有用未測的配置取代候選。

#### 可隨提交取得的原始證據

[第 3 輪原始資料](rust-refactor/reviews/evidence/v053-memory-round3.json) 隨本次提交保留三階段全部逐輪數字、load、錯誤、工作量驗證 extras、輔助 CPU 資料、兩側 binary 雜湊、完整參數、原 metrics 身分及 judge 結果計數，亦包含實際建置／收集腳本與抽出的原大輸出函式。依 policy R-21，檔內收集腳本的本機 home 路徑前綴以 `${HOME}` 代換，數字、雜湊、參數與判定不變；原始腳本仍保留在本工作樹證據目錄。此檔與前述各 `target/` 紀錄互補；`target/` 不會跟隨 Git 提交，不能單靠它作送審的原始數據入口。起點執行檔與全部候選保留在本工作樹的證據目錄，未刪除或覆寫正式版。

N7～N10 的四項 Medium 均 fixed `b5e9ea462`，其紅燈回歸先於產品提交於 `c6512f4c1`。A 段兩項為 already fixed：`V053-a752d4c-2` 的配置器位址重用修正為 `e2c2b2baf`，本輪保留並通過其回歸；`V053-a752d4c-1` 的證據補齊為 `09fc21704`，本輪另交付以上新資料，不把舊批數字當成本輪驗收。B 段依序為 `V053-09fc217-1`（N7）、`-2`（N8）、`-3`（N9）、`-4`（N10）。

不成立主張：無。SPEC-GAPS：無新增契約缺口或範圍外實作；擁有者／硬體項目維持 BLOCKED-OWNER。既有碼待辦只有本輪整包實際遇到的兩個 `handoff_stop` 特製 CLI fixture 缺項，依 brief 明列例外保留失敗；舊輪記錄的 issue 312 本輪未重現，未擴成修復工作。


#### 本輪最終驗證與交付邊界

整包均使用 `--features test-fakes --no-fail-fast`、指定的 CARGO_TARGET_DIR、heavy-slot 與 nice，沒有執行 workspace 全測。最終產品與先前 core／daemon 整包時相同，配置器試驗後已還原。

| 驗證 | 實際結果 | 原始紀錄 |
|---|---|---|
| sw-pal 整包 | 711 passed、0 failed、45 ignored，rc=0 | `pal-final.log` |
| sw-core／sw-daemon 整包 | 4,629 passed、2 failed、11 ignored，rc=101；僅上述兩個 brief 例外 | `core-daemon.log` |
| 三個 crate 合計 | 5,340 passed、2 failed、56 ignored；未把 ignored 計為通過 | `final-crate-summary.json` |
| Windows workspace，無 test-fakes | `cargo check --workspace --target x86_64-pc-windows-gnu`，rc=0 | `windows-final.log` |
| Windows workspace，有 test-fakes | 同命令加 `--features test-fakes`，rc=0 | `windows-fakes-final.log` |
| cfg 邊界 | rc=0 | `final-cfg.log` |
| 契約檢查 | rc=0、findings=[] | `final-contracts.log` |
| 凍結鎖 check | rc=0，鎖／案例快照／統計與 L1 必要集合結構均一致 | `final-lock.log` |
| policy | 25 pass、0 fail、2 warn（R-19、R-22），rc=0 | `final-policy.log` |
| Python 探針及 fragment | 3＋1 passed，無失敗；停用 conftest 所以另有 4 個 marker 註冊警告 | `python-final.log` |
| 提交前 fragment | 1 passed、rc=0 | `fragment-before-doc-commit.log` |

最終 staged policy 初次因原始收集腳本含本機 home 路徑而在 R-21 失敗；只在交付資料中正規化該前綴後重跑，未改 policy、白名單或 judge。原失敗紀錄為 `policy-before-path-normalization.log`。

沒有修改 acceptance、coverage_map 或凍結鎖；沒有刪案例、改 FAIL／INSUFFICIENT、放寬 judge、容量或內容斷言。未操作 production daemon、設定、狀態、實體序列埠、Windows 程式、Docker、其他 checkout，也未 push 或執行出口 driver。所有量測及測試的 daemon 都由本工作樹的指定 binary 啟動，使用自己的 `/tmp/sw.*` 沙箱。

本輪 N7～N10 已完成；N11～N12 的實測沒有支持可採用的配置器變更，因此產品仍保留原設定。依 N13，RSS 及編排者之後的正式低負載量測不列為本線未完成項。

當時未完成項目（已由本文定案狀態取代）：

- N11：尚未取得可採用的正值配置，使執行中保留少量頁、安靜時歸還，同時維持所需匿名門檻；指定四值與兩個補測的完整數據已交付，沒有以未測組態替代成品。
- N12：現行配置的 1／4／8 READY、capture5 匿名參考中位數仍分別高 52／68／338／514 KiB。16 KiB 命令 CPU 為同程式 unset 的 1.3116 倍；兩項 CPU 雖均低於 v052，匿名門檻尚未同時達成，不能宣告整體完成。

### 第 4 輪：增量審查回歸（起點 38c965c4b）

本輪保留前輪全部數據與 INVALID 判定；只處理本工作線的四個 High／Medium finding。`e3f6020e1` 先提交回歸測試，原始紀錄在 `target/v053-mem-round4/`。

| finding | 回歸與修正 |
|---|---|
| V053-38c965c-1（N7） | 用固定屏障停住 B 的索引搬移，再由另一個 session 登錄第 65 份 capture。修正前錯淘汰 C，應淘汰 A；`n7-red.log`。成功封口後，現在先同步這一批的全域終態，再搬移索引 |
| V053-38c965c-2（N7） | 固定其他 session 持有全域索引鎖，令 RX 水位尚未派送完。修正前封口重試卡住全域鎖；現在 reader 未靜止或水位未追平時立即保留 pending 返回，不掃描全域索引。紅燈合計 2 failed、1 passed；修正後 3 passed（`n7-green.log`） |
| V053-38c965c-3 | 受測 capture 正式加入 `background_cmd_ids`，先以 `active-marker` 確認活動期 RX 可到達，再封口並送 `late`，同時核對內容、淘汰數與 `last_seq`。移除終態防線時 1 failed（`rx-mutation-red.log`）；保留防線時通過 |
| V053-38c965c-4（N10） | 使用假 daemon 與假板執行正式 `profile.main()`。成品發布屏障前不得停止插樁 daemon，發布後檢查成品已就位才 stop；成品永不出現須拋 TimeoutError 且回收 daemon／板。移除等待時兩支流程測試轉紅（`sampler-mutation-red.log`）；正常流程與既有探針、fragment 測試共 6 passed（`python-before.log`） |

產品未增加 reader、配置器或閒置執行緒。N8／N9 的 writer 回鎖、退出及由 writer 記錄時刻的間隔斷言原樣保留。N5 三個受保護檔案、契約、judge、案例分母與凍結鎖未修改。這些回歸可用純記憶體與假程序驗證，不需要新增實機 regression case；擁有者／硬體項目維持 BLOCKED-OWNER。

產品修正為 `f1472dcb5`。`V053-38c965c-1`、`-2` fixed；`-3` 的測試缺口 fixed `e3f6020e1`，產品已有終態 RX 防線；`-4` 的流程回歸 fixed `e3f6020e1`，產品等待成品的順序已由 `b5e9ea462` 修正。不成立主張：無。

#### 第 4 輪第一階段整包驗證與既有失敗

依本輪最後指令執行 workspace 全測，使用 heavy-slot、nice、指定 CARGO_TARGET_DIR、`--features test-fakes --no-fail-fast`。所有命令均在前景等待結束，測試的 HOME、XDG、SERIALWRAP 目錄與服務管理命令都隔離至本次沙箱。未執行全套 pytest、Windows 程式或出口 driver。

| 驗證 | 結果 | 本輪原始紀錄 |
|---|---|---|
| sw-pal 整包 | 711 passed、0 failed、45 ignored | `workspace.log` |
| sw-core 整包 | 3,677 passed、0 failed、1 ignored | 同上 |
| sw-daemon 整包 | 953 passed、3 failed、10 ignored | 同上 |
| 受影響三個 crate 合計 | 5,341 passed、3 failed、56 ignored | `crate-totals.json` |
| workspace 全測 | 6,913 passed、3 failed、60 ignored，rc=101 | `workspace.log`、`validation.json` |
| Windows workspace（含 tests），無／有 test-fakes | 兩者 rc=0 | `windows.log`、`windows-fakes.log` |
| cfg／contracts／凍結鎖 check | 全部 rc=0 | `cfg.log`、`contracts.log`、`lock.log` |
| policy | 25 pass、0 fail、2 warn（R-19、R-22），rc=0 | `policy.log` |
| Python 探針與 fragment | 6 passed，rc=0；保留 conftest 的隔離與 live guard | `python-final.log` |

三個失敗都保留原始 FAIL，並在起點 `38c965c4b` 重現：

- `default_cli_update_scope_cannot_bypass_foreign_daemon`：缺 `SW_TEST_SERIALWRAP_NO_FAKES` 特製 CLI，起點 `handoff_stop` 為 24 passed、2 failed（`baseline-handoff.log`）。
- `handoff_then_successor_never_double_held`：缺 release manifest，同一起點整檔重現；兩者屬 brief 明列 fixture 例外。
- `issue312_parallel_attach_uses_actor_accepted_password_profile`：`issue311_window_regression.rs:3823` 的 `session.log_start` 收到 `SESSION_NOT_FOUND`／`COM0`。起點相同整檔第 19 次重跑為 43 passed、1 failed，前 18 次各 44 passed；本輪產品隨後同檔為 44 passed。`issue312-reproduction.json` 保留每次結果，`issue312-start-19.log` 保留相同失敗斷言。這是已證明存在於本輪起點的既有失敗，沒有將後續通過改寫成整包通過，也沒有修改此項程式或測試。

SPEC-GAPS：無新增契約缺口或範圍外修改需求。既有碼待辦為上述三項；issue 312 的重現只用於建立起點證據，不納入本線修復。

#### 第 4 輪配置器第一階段比較

起點 release 執行檔由 `38c965c4b` 的原始碼重建並保留；daemon SHA-256 為 `732328995632dd954b1ada8ae6fc470dc6165b27c484d0b5bbf27e3f7d256214`。本輪 N7 修正後的現行組為 `5334497d4a372e875553c80596345206410d0a771c2ddafa5db18564d6baa245`。同程式 unset 組只移除 `M_TRIM_THRESHOLD`／`M_TOP_PAD`，arena 仍為 2，SHA-256 為 `0ad39e7e42624724df8e510fa750302cd33888d205f9c268ac0a5d27ba07977f`。新增候選只設 trim＝32 KiB、pad＝4 KiB，SHA-256 為 `e99d73d3745e770f5cc3fde83dc72fa679e185131a8a55c2ee07b431b8c5ca62`。四側 CLI 相同，SHA-256 為 `fd045b462c43784cf10cdb45b0e011f4dbfe69041e0b947a433bc12f477af095`。

前輪指定的 0／32／64／128 KiB 四值與兩個補測仍保留在第 3 輪證據；本輪沿用其有效結果，補測較小 top pad，沒有重跑 rx／rpc。command 與 memory 兩組各四輪，以輪次反轉候選順序，共用同輪 unset。共 120 個 worker、20 份大輸出／v052 輔助樣本，錯誤與 cleanup 錯誤全部為 0。原 judge 的 34 列 INVALID 完整保留；以下均為中位數參考值，另用指定的 `bench-ref.py` 產生 `reference-current.log`／`reference-k32-pad4.log`，沒有將 INVALID 轉成 PASS。

| 組態 | 0 READY 匿名 KiB | 1 READY | 4 READY | 8 READY | capture5 |
|---|---:|---:|---:|---:|---:|
| 匿名門檻 | 830 | 1,560（N13 容差 16） | 3,150 | 4,950 | 2,970 |
| 同程式 unset trim／pad | 1,068 | 2,074 | 3,344 | 5,316 | 5,736 |
| 現行 trim 0／pad 0 | 714 | 1,586 | 3,304 | 5,288 | 3,794 |
| trim 32／pad 4 KiB | 710 | 1,638 | 3,236 | 5,098 | 3,512 |

| 組態 | 大輸出 CPU ms／MB | ／unset | ／v052 | 16 KiB 命令 CPU ms | ／unset | ／v052 |
|---|---:|---:|---:|---:|---:|---:|
| 同程式 unset | 100.001861 | 1.0000 | 0.8593 | 7.138263 | 1.0000 | 0.7625 |
| 現行 0／0 | 91.783207 | 0.9178 | 0.7887 | 8.885490 | 1.2448 | 0.9492 |
| 32／4 KiB | 92.022508 | 0.9202 | 0.7908 | 9.060579 | 1.2693 | 0.9679 |
| v052 正式版 | 116.371995 | — | 1.0000 | 9.361261 | — | 1.0000 |

現行與 32／4 KiB 的兩項 CPU 皆低於本輪 v052，但 16 KiB 命令超過同程式 unset 的 1.05 倍，五項匿名門檻也未同時達成，因此尚不足以完成 N11／N12。1 READY 現行高 26 KiB，仍超出 N13 的 16 KiB 容差；RSS 與正式低負載量測不列為本線待辦。

#### 第 4 輪空頁來源診斷

額外插樁行程只在自己的 SIGUSR2 後執行一次 trim；探針有一條額外執行緒，因此只用來辨識空頁，不混入上述四輪或 CPU 驗收。成品依 N10 先寫專屬暫存檔、關檔後改名，取樣器等成品再停 daemon。`diagnostic.json`、`diagnose.py`、`trim_probe.c` 保留原始數據與方法。

| 組態 | 0 READY 匿名 KiB（前→後） | 1 READY | 4 READY | 8 READY | capture5 |
|---|---:|---:|---:|---:|---:|
| 現行 0／0 | 816→740 | 1,544→1,400 | 3,320→2,992 | 5,308→4,848 | 4,256→2,772 |
| 32／4 KiB | 816→744 | 1,620→1,412 | 3,344→3,048 | 5,444→4,960 | 3,452→2,920 |

現行 8 READY 的互斥 smaps 來源為主 heap 2,484 KiB、次 arena 1,112 KiB、2 MiB pthread stack 映射實際觸及 1,428 KiB、主 stack 68 KiB、檔案私有匿名頁 164 KiB、其他 52 KiB，共 5,308 KiB；其中本次 trim 可歸還 460 KiB。capture5 的 4,256 KiB 則包含主 heap 648 KiB、次 arena 2,568 KiB、pthread stack 480 KiB、主 stack 72 KiB、檔案私有匿名頁 164 KiB、其他 324 KiB，trim 可歸還 1,484 KiB。heap／arena 含存活配置與配置器空頁，不能全部宣稱為不可縮減的存活資料。N5 受保護緩衝與先前配置呼叫鏈表原樣保留；本輪沒有縮小堆疊或佇列，也沒有加入定時 trim。

#### 中型暫存的 mmap 分界篩選

依上述 arena 中段空頁再做隔離單輪篩選：只攔截 daemon 原有的 mallopt 設定，固定 trim＝32 KiB、pad＝4 KiB，另試較小 mmap 分界與 arena 數。`mmap_screen.c` 沒有新增執行緒，`mmap-screen.json`／`mmap-low-screen.json` 保留六組、共 36 個情境的完整工作量驗證、負載及 cleanup 結果，錯誤均為 0。這些是含 preload 映射的單輪來源證據，不充當四輪或 CPU 門檻驗收。

| arena／mmap 分界 KiB | 0 READY 匿名 KiB | 1 READY | 4 READY | 8 READY | capture5 | 16 KiB 命令 CPU ms |
|---|---:|---:|---:|---:|---:|---:|
| 2／32 | 720 | 1,408 | 2,840 | 4,804 | 3,408 | 10.020763 |
| 2／64 | 732 | 1,548 | 3,424 | 4,960 | 4,220 | 9.171634 |
| 1／32 | 696 | 1,408 | 2,800 | 4,564 | 4,004 | 10.187068 |
| 2／16 | 696 | 1,412 | 2,864 | 4,676 | 2,744 | 9.701424 |
| 1／16 | 688 | 1,396 | 2,872 | 4,476 | 4,240 | 10.056137 |
| 2／8 | 716 | 1,444 | 2,852 | 4,876 | 2,956 | 10.255670 |

重開機前曾規劃第二階段四值交錯比較，但未完成；接續指令已取消這項計畫，直接採兩 arena、mmap 分界 16 KiB、trim＝32 KiB、pad＝4 KiB，不再篩選或量測多輪。同一份程式的 unset 也保留相同 mmap 分界，僅移除 trim／pad，避免用不同配置的基準計算 N12。glibc 仍可在正常 free 時回收 mmap 配置；沒有宣稱所有 free 都只在安靜時發生。產品顯式的 `malloc_trim` 呼叫位置維持原 spool writer 的佇列清空整理與 capture 結案請求，沒有新增尖峰路徑的 trim 呼叫、執行緒或週期性喚醒。

`0aaec9db7` 先提交 N11 回歸：由主執行緒 helper 固定中段錨點，32 輪各 16 份 8 KiB 小配置完成並驗證內容後，須保留至少一頁、至多 64 KiB 供下一輪重用。每份小於 mmap 分界，避免靠 mmap 代替 heap 重用。原配置保留 0 bytes 轉紅（`reuse-red-main-bursts.log`）；同設定的隔離攔截試驗保留 4,096 bytes 轉綠（`reuse-screen-green-cargo.log`），正式產品的結果另由最終整包驗證確認。最初試驗發現 test harness 的 worker 使用 secondary arena，會掩蓋主 heap 伸縮，因此正式回歸使用 test-fakes 專屬主執行緒 helper，不改產品程序入口。

依接續指令，本線配置定案、單次參考取樣、審查回歸與指定驗證已交付；正式低負載效能量測由編排者統一進行，不列本線待辦。本次 N12 參考數據未達界線的事實保留於本文，沒有轉為 PASS。

REMAINING: none
