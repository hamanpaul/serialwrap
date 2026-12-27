---
type: fix
scope: bench
---

量測台以獨立固定摘要拒收等長錯誤負載，依 BC-22 核對大輸出的 partial 與已裁掉字面 prompt 的視窗尾段，並允許 RX 先於 TX 確認紀錄落入 WAL，保留 capture 起點水位、精確終點與內容檢查。
