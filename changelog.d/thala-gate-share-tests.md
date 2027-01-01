---
type: fix
scope: gate
---
Thala 的 `cargo-unit` gate 固定 `RUSTUP_TOOLCHAIN`，`sw-share` 的測試在 `TMPDIR` 太長時改用 `/tmp`；先前分享功能的兩組測試在 Thala 容器內一定失敗，擋住所有改動；另有一支覆蓋率工具測試會啟動 Python，使 `pytest-memory` gate 判失敗；`sw-core` 的窮舉測試沒有停掉未採用連線的讀取執行緒，超過每個 job 的 640 上限；force recover 的一支測試在高負載時會提早判失敗。以上一併修正。產品行為不變。
