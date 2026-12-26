---
type: fix
scope: rpc
---
修正 RPC 通知描述元耗盡時丟棄已接受請求及啟動 panic 留下 socket 的問題；裸 Windows TCP 串流恢復有界相容讀取，並補上原生 UDS／TCP 等待入口與固定退避期限回歸。

RPC 改成 listener 可讀後才配置連線通知，正式 endpoint 先於停止通知綁定，避免閒置耗盡描述元與動態埠競態。actor 信箱取消固定 50 ms 切片，沿用真正期限及每秒 Tick。Linux 裝置監看改用 inotify，支援目錄逐層建立、刪除重建與改指，保留 30 秒保底及失敗時每秒輪詢；名稱穩定、名稱重判、同板 override 重試與 WAL 延後輪替改由待辦期限驅動。Windows 裝置監看維持每秒掃描。

補齊 inotify 逐層掛載競態與連結目標變動監看；掃描 panic 正常結算失敗並保留一秒退避。手動開埠失敗恢復名稱等待時通知 watcher，維護期限改經可停止的 manager 查詢取得。RX 排空屏障到期直接喚醒信箱，RPC 停止測試則固定走有限時等待分支。
