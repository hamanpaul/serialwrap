---
type: change
scope: ci
---
縮短 CI 時間（issue 516，不影響產品）：反覆解析同一份大 YAML 的 Stage 3 測試改用既有的內容快取；`rust-linux-cargo` 拆出 `rust-linux-extra` 平行執行；依新的實測時間重排分批，Linux 由 8 批減為 6 批、Windows 由 7 批減為 5 批，避免排隊。測試項目不變，`rust-linux` 仍代表全部通過。
