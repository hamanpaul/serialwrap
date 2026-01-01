---
type: fix
scope: console
---

Rust daemon 的 PTY console 在 ConsoleHub 收養前就被 detach 或 close-all 時，關閉請求不再落空（issue 354，0.5.2 起）：hub 記下「收養前已關閉」的 client（標記數有固定上限，命中即移除），並以 close-all 世代快照核對收養命令，命中者丟棄未收養的 PTY（master 與 slave keepalive 一併釋放），不再持續收到 session 全部 RX 或佔住 PTY；行為與 Python 基線一致。TCP Telnet 與 com0com 由 hub 自己建立，不受影響。新增 `crates/sw-core/tests/hub_close_before_adopt.rs` 與 `crates/sw-daemon/tests/i354_console_close_before_adopt.rs`。
