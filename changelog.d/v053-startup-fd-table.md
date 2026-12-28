---
type: fix
scope: daemon
---
Linux 的 daemon 在建立執行緒之前就讓核心把 fd 表撐到 256 格。先前同時開約 8 個 session 會超過初始的 64 格，核心換表時整個 daemon 約停 30 ms。
