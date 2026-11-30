---
type: fix
scope: login
---

Rust 0.5.1 的 console-unlock profile 缺少 secret 時，若目前 shell prompt 已可見，允許透過既有 post-login 與 nonce READY 驗證恢復；無合格 prompt 時維持 `CREDENTIALS_UNRESOLVED` 並保證零 TX，不主動送空行。若設備需 Enter 喚出 prompt，操作者先由 human console 送 Enter，再手動 attach/recover。Python 基線與有 secret 的既有 unlock 順序不變。

被動辨識目前 prompt 時，先按原始 RX 行界切分，再清理目前行的 ANSI 與編輯控制字元；backspace/delete 不會跨越已結束的行。
