---
type: fix
scope: console
---
console 斷線或 detach 時，保留已接受且排在 human TX lane backlog 的輸入；在途工作結算後依序送出，再移除 client。若 session 在送出前失效，寫 WARNING 與 WAL 記錄拒絕原因。
