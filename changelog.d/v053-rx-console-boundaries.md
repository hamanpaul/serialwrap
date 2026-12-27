---
type: fix
scope: console
---
跨輪接收配額保留 Telnet accept 與受阻 PTY 清空時的入列界線，避免新連線收到舊輸出、清空後舊顯示重回 ring；關窗回歸以不額外喚醒的交握驗證兩種入列順序。

同步調整接收路徑的函式展開，控制 release daemon 體積增幅。
