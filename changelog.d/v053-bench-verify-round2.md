---
type: fix
scope: bench
---
量測台逐項核對 Linux doctor、COM 與裝置配對、WAL 尾端快照、假板分塊輸出及開機靜默期限；背景 capture 依完整送端與 WAL 證據核對正常淘汰後的尾段與游標。console 使用私有 devpts 並核對 daemon 持有的 master，拒絕開啟其他工作的 PTY。
