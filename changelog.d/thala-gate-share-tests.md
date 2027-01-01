---
type: fix
scope: gate
---
Thala 的 `cargo-unit` gate 固定 `RUSTUP_TOOLCHAIN`，`sw-share` 的測試在 `TMPDIR` 太長時改用 `/tmp`；先前分享功能的兩組測試在 Thala 容器內一定失敗，擋住所有改動；另有一支覆蓋率工具測試會啟動 Python，使 `pytest-memory` gate 判失敗，也一併修正。產品行為不變。
