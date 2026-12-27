---
type: fix
scope: share
---
分享閘道正式停止時先撤權，再向已認證連線傳送結束通知；等待有界，網路中斷與行程被殺仍維持不可達。跨執行檔測試明確建置 CLI 與 helper，另覆蓋缺少 helper 的失敗情境（issue 414）。
