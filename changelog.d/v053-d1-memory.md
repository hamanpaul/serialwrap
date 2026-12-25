---
type: perf
scope: core
---

每個 session 的固定記憶體配置縮小（0.5.3 記憶體計畫 D1）。佇列容量、優先序、先後順序、滿載行為與所有 RPC 回應都不變。

- control、safety 與 TX 工作佇列的每一格只放一個指標，內容另外配置、取出即釋放（M1）。每格由完整的事件內容縮成 16 bytes：容量 256 的 control、safety 佇列各由 201,344 bytes 降為 4,736 bytes，TX 工作佇列由 23,680 bytes 降為 1,664 bytes（heap 追蹤）。
- `deferred_control` 與資料佇列改為用到才配置，上限照舊；一陣大量輸入過後，多出的容量在取完後還回去（M2）。修正前每個 session 建立時就先配置好容量 1024 的資料佇列與預留 256 格的 `deferred_control`；heap 追蹤中建立 session 的呼叫點由 308,464 bytes 降為 25,320 bytes（差額約 283 KB，未逐筆拆分）。
- 事件處理執行緒改為有事件時才建立，上限仍為 8；沒有事件規則時一條也不建，閒置 60 秒的執行緒會收回（M4）。60 秒遠長於事件之間的一般間隔，連續事件會沿用同一條執行緒；量到的第一個事件額外延遲約 50 µs。建立執行緒失敗時，該事件記為 `fire_failed`，原因為 `can't start new thread`，並釋放名額，daemon 不會中止。
- 命令紀錄改用固定欄位的結構保存，只在回應時組成字典（M3）。1,000 筆命令後，保留的每筆紀錄由約 4,068 bytes 降為約 579 bytes；`command.get` 等回應與修正前逐位元組相同。

1 個 READY session 相對 0 個 session 多出的存活配置（heap 追蹤，release；兩邊各 3 次，其中 2 次完全相同、另 1 次少 96 bytes，下列取相同的 2 次；2026-12-25 21:09～21:11 量，當時 load 7.7～9.1；配置筆數與 bytes 不受負載影響）：由 879,634 bytes 降為 184,018 bytes。其中 100,185 bytes 是已編譯的 regex 與其比對快取，179 bytes 是 RX 視窗內容；扣除兩者後還剩 83,654 bytes，未達 60 KB 的目標。剩下的主要是建立 session 呼叫點的 30 筆配置（25,320 bytes，未拆細）、TX writer 的 settle 佇列（約 4.7 KB）、control／safety／TX 工作佇列（約 11 KB）與 human console hub 的緩衝（約 7.7 KB）。

daemon 剝除符號後增加 2,456 bytes。

量測台（`python3 -m scripts.rust.bench_v053`，release、剝符號，與 main dded13da 逐輪交錯、逐輪對調先後，各 6 輪，2026-12-25 22:07～23:27）。全程主機 load 都在 4 以上（4.9～35.6），依計畫條件全部作廢；下列依編排者同日的量測條件（load ≤10 的輪次可用；記憶體列直接採用）列出，正式數字待安靜時段重量：

| 項目 | main dded13da | 本版 | 說明 |
|---|---:|---:|---|
| 匿名記憶體，0 session | 1,148 KB | 988 KB | 6 輪中位數；各輪 984～988 KB |
| 匿名記憶體，1 READY | 2,642 KB | 2,100 KB | 6 輪中位數，6 輪 load 皆 ≤10 |
| RSS，0 session | 7,154 KB | 7,090 KB | 6 輪中位數 |
| RSS，1 READY | 9,738 KB | 9,104 KB | 6 輪中位數 |
| 守門：全速 RX CPU | — | 候選／基準 1.028 | load ≤10 的 4 輪配對比值中位數，範圍 1.006～1.061 |
| 守門：大輸出命令 CPU | — | 候選／基準 0.983 | load ≤10 的 4 輪，範圍 0.935～1.072 |
| 守門：16 KB 命令 CPU | — | 候選／基準 0.968 | load ≤10 的只有 2 輪，範圍 0.957～0.978 |

匿名記憶體的 1 READY − 0 session 由約 1,494 KB 降為約 1,112 KB；heap 存活配置省下的約 700 KB 只有約 380 KB 反映在匿名記憶體，差距的來源這次沒有拆分（可能是執行緒的 glibc arena 與堆疊，未量證）。調查報告第 2 節的 0.5.2 數字（量法不同，只作對照）：0 session 匿名 956 KB、RSS 8,252 KB；1 READY 匿名 2,580 KB、RSS 11,472 KB。4／8 READY、1,000 筆命令後、RX 100 MB 後、RPC ping、console 回顯與啟動時間這次沒有量到。
