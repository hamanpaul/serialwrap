---
type: perf
scope: uart
---
RX reader 依可讀事件、停止通知與人工密碼觀察期限等待；capture 結算與遮罩變更主動喚醒在途讀取。Windows 無資料時先等待 COM 事件，保留既有讀取與取消收斂語意。
