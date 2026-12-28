---
type: fix
scope: share
---
Tera Term 還連著時 `serialwrap share stop` 不再卡住；停止與任一邊先斷線都在幾秒內結束，已經到達的輸出會先送完（issue 414）。
