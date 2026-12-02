---
type: fix
scope: console
---
console 斷線或 detach 時，保留已接受且排在 human TX lane backlog 的輸入（包含已轉成 Replay 的項目）；在途工作結算後依序送出，再移除 client。若 session 在送出前失效，依 writer 的提交結果記錄未送出的輸入，寫 WARNING 與 WAL 拒絕原因，避免將已送出的輸入誤記為拒絕。
