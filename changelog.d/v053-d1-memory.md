---
type: perf
scope: core
---

每個 session 的固定記憶體配置縮小（0.5.3 記憶體計畫 D1）。佇列容量、優先序、先後順序、滿載行為與所有 RPC 回應都不變。

- control、safety 與 TX 工作佇列的每一格只放一個指標，內容另外配置、取出即釋放（M1）。每格由完整的事件內容縮成 16 bytes：容量 256 的 control、safety 佇列各由 201,344 bytes 降為 4,736 bytes，TX 工作佇列由 23,680 bytes 降為 1,664 bytes（heap 追蹤）。
- `deferred_control` 與資料佇列改為用到才配置，上限照舊；一陣大量輸入過後，多出的容量在取完後還回去（M2）。修正前每個 session 建立時就為這兩者預先配置約 283 KB（heap 追蹤中同一呼叫點 308,464 → 25,320 bytes 的差額）。
- 事件處理執行緒改為有事件時才建立，上限仍為 8；沒有事件規則時一條也不建，閒置 60 秒的執行緒會收回（M4）。60 秒遠長於事件之間的一般間隔，連續事件會沿用同一條執行緒；量到的第一個事件額外延遲約 50 µs。建立執行緒失敗時，該事件記為 `fire_failed`，原因為 `can't start new thread`，並釋放名額，daemon 不會中止。
- 命令紀錄改用固定欄位的結構保存，只在回應時組成字典（M3）。1,000 筆命令後，保留的每筆紀錄由約 4,068 bytes 降為約 579 bytes；`command.get` 等回應與修正前逐位元組相同。

1 個 READY session 相對 0 個 session 多出的存活配置（heap 追蹤，release；兩邊各 3 次，其中 2 次完全相同、另 1 次少 96 bytes，下列取相同的 2 次）：由 879,634 bytes 降為 184,018 bytes。其中 100,185 bytes 是已編譯的 regex 與其比對快取，179 bytes 是 RX 視窗內容；扣除兩者後還剩 83,654 bytes，未達 60 KB 的目標。剩下的主要是 session 本體與 template 複本（約 25 KB）、TX writer 的 settle 佇列（約 4.7 KB）、control／safety／TX 工作佇列（約 11 KB）與 human console hub 的緩衝（約 7.7 KB）。

daemon 剝除符號後增加 2,456 bytes。
