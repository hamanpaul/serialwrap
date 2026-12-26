---
type: feat
scope: daemon
---

- Rust daemon 支援 `daemon.reload`／`serialwrap daemon reload`，以不可變 catalog 整批重讀 profile YAML（不含 config.yaml），失敗保留舊設定；status 回報世代、來源 mtime 與 SHA-256 摘要。重讀不動既有 UART、lease、console、capture 或背景命令，下一次指定 session 的 clear／無連線 attach 才套用新設定（issue 182）。
- 新增 target 限板子尚未插上，裝置（含已知別名、實體路徑）、COM 或 alias 被占用（含離線持久化指派）時整批拒絕。在線板可用 session pin＋session clear 套用 template，或重啟 daemon 讓新增 target 生效；重讀與 alias 指派共用操作鎖，保留既有指派及有效自動 alias。
- fallback 偵測重物化至 bridge 提交／attach 失敗之間，重讀回 `PROFILE_RELOAD_CONFLICT` 並列出 COM，完成後可重試；移除跨世代撤回路徑，避免與 pin／alias 指派交錯而用錯鮑率或覆寫指派。提交、失敗、取消、session 移除與 actor 結束均關閉窗口；重物化之前的世代改變仍依新設定重偵測。
- 修正離線手動 attach 的 UART 套用、動態 COM 預配衝突、具名 profile 清單、新 target YAML alias、status 告警與 fallback self-test 世代同步；世代重試保留 holder 預查及 force，同名命中也重物化。daemon help 使用 Rust-only golden，C04 核對 Rust-only 錯誤碼來源；並行 alias 回歸以實際取鎖阻擋事件交握。
