---
type: fix
scope: share
---
- 分享用的 daemon 中途結束後要接回時，同一顆多通道 FTDI 轉接器的另一個通道不再被當成原本那一條 UART：序號與型號相同、但 Windows 把同一個 COM 名稱改配給另一個通道時，停止分享並要求重新分享（issue 414）。
