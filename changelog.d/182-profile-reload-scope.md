---
type: fix
scope: daemon
---

- 重讀新增 target 限板子尚未插上，整批拒絕裝置、COM 或 alias 占用（含離線持久化指派）。在線板改用 session pin＋session clear 或重啟 daemon；世代重試保留 holder 預查與 force，fallback 同名命中也重物化。daemon help 改用 Rust-only golden，C04 驗證 Rust-only 錯誤碼的來源引用（issue 182）。
