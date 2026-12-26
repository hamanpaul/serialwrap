---
type: fix
scope: rx
---

修正混合 TX／RX 把 WAL 身分比對期限推遲而寫入舊 inode 的情況；受 WAL 健康狀態保護的 TX 在出列與每次 OS 提交前同步刷新健康判定，避免沿用 RX 延後通知的狀態。

ConsoleHub 依控制成功入列時的 RX 界線交付，保留雙向入列順序及新 console 應收到的資料；peer scan 前先非阻塞送出累積尾段，寫不進的 Display 仍依既有規則清空。
