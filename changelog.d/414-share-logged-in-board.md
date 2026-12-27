---
type: fix
scope: share
---
- 分享時指定需要帳密的 profile（例如 `op3-template`、`brcm-template`），而目前環境變數沒有帳密時，不再停在「帳密未解析」：先在自己的終端登入好的板子會正常變成 `READY`，受邀者可以下命令（issue 414）。
