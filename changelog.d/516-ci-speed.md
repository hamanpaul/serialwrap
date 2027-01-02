---
type: change
scope: ci
---
縮短 CI 時間（issue 516，不影響產品）：反覆解析同一份大 YAML 的 Stage 3 測試改用既有的內容快取；`rust-linux-cargo` 拆出 `rust-linux-extra` 平行執行。測試項目不變，`rust-linux` 仍代表全部通過。
