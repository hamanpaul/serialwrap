---
type: fix
scope: session
---

修正 YAML target 改 profile 名稱後，舊 RELEASED 列因同板別名不同而無法改歸目前 target（issue 435，僅 Rust 0.5.3）。

- E1：只在啟動時判定一次，沿用啟動本來就要做的那次掃描。舊列 by_id 與 YAML 原始宣告字串相同，或掃描唯一證明兩名屬於同一非空實體路徑時，才依既有規則搬移；涵蓋 by-id、by-path、實體路徑任意組合。不以名稱交集作傳遞合併。已知同名多板、符合多個 target 或 target 原始 override 指向別板時不搬移。
- E2：搬移後維持 RELEASED、不自動 attach；舊列名稱與 target 目前使用的名稱都受釋出保護。保留 released 欄位、既有 WARNING 與 WAL META `released_row_migrated`，連續重啟結果相同。裝置表依 released 列的 sid 找擁有者。不改 state.json 格式、不增加掃描。
- E3：離線、掃描失敗或無法證明時不新增判斷，與 0.5.2 相同，不在 spawn_attach 重查身分。之後上線不重試搬移；同輪出現兩名由 Y12 的掃描別名維持釋出保護。未知名稱先到時沿用 BC-34 H1 的名稱穩定等待；宣告名先到、舊名尚未出現時，照既有行為接上 target，不能保證零自動開埠。
- E4：明確 `device attach` 開啟 target 目前宣告的裝置，與未搬移的列相同；不要求舊名與宣告名仍屬同板，成功後整個釋出狀態結束。

初掃在 RELEASED 實體化前執行，rank、update 與 watcher baseline 共用結果；console 診斷仍在原成功啟動階段輸出。沒有新 RPC、CLI、錯誤碼、設定鍵或相依，Python 0.4.x 基線不變。Windows 沒有 DeviceInfo.aliases 的一般 COM 名稱沿用字串相等規則。以記憶體 UART、真 state.json 及正式 watcher 覆蓋回歸，無須實機 case。

正式 watcher 的逐輪回歸先確認 manager 接受 Delta 並已列出該輪裝置，再等待 actor 與背景開埠工作結算才取樣；消費端拒收不得推進測試 baseline。另以可控制的開埠暫停與拒收 ack 驗證測試本身，避免把尚未完成開埠或尚未收到上線快照誤認為既有行為。
