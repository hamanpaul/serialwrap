---
type: fix
scope: rpc
---
修正 RPC 通知描述元耗盡時丟棄已接受請求及啟動 panic 留下 socket 的問題；裸 Windows TCP 串流恢復有界相容讀取，並補上原生 UDS／TCP 等待入口與固定退避期限回歸。
