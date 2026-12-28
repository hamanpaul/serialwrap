---
type: fix
scope: daemon
---
Linux 的 daemon 在建立執行緒之前就讓核心把 fd 表撐到 256 格。實測同時開 8 個 session 時會超過初始的 64 格，等核心換表約多花 30 ms。
