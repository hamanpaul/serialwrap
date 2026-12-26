---
type: fix
scope: usb
---

修正 issue 233 CLI USB 重置的裝置身分與使用中檢查：拒絕無法確認共用本機裝置空間的 RPC 端點，核對 attached tty，以 inode／裝置號辨識 holder，並阻擋未帶 force 的 FLASHING。每筆 STALL／恢復通知在 actor 首次排入時固定啟停決定，避免保存失敗後的佇列漏報。實體 USB、sudo 與真實重新列舉仍為 BLOCKED-OWNER；最後核對至寫入之間的換板競態維持已知限制。
