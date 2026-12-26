---
type: feat
scope: daemon
---

- Rust daemon 支援 `daemon.reload`／`serialwrap daemon reload`，以不可變 catalog 原子重讀 profile YAML（不含 config.yaml），失敗保留舊設定；status 回報世代、來源 mtime 與 SHA-256 摘要。reload 保留既有 UART、lease、console 與 capture；下一次指定 session 的 clear／無連線 attach 才套用新設定。
