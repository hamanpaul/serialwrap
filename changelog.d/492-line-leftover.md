---
type: fix
scope: console
---
在 console 打到一半才取得直接輸入權時，前半段不再遺失（issue 492）。以前 agent 命令執行中或 agent lease 期間打的半行會留在 broker 裡：板子只收到後半段，留下的半行之後又黏到另一行前面（實測板子收到 `rm xuptime`）。現在接在下一次輸入前面一起送出；使用者沒有繼續打字之前不主動送出。
