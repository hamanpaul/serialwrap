---
type: change
scope: ci
---

`rust-linux` 由單一 job（約 85 分鐘）拆成平行的 job，每個約 25 分鐘；`rust-linux` 沿用原名作匯總，任何一個 job 失敗、取消或涵蓋不齊都判失敗。

- `rust-linux-cargo`：架構邊界、`cargo check`、`cargo test`、Rust 相關 pytest、Stage 1A 委派回歸與 L1.5 smoke。`cargo test` 命令不變、不拆；跑完後由 `scripts/ci/cargo_coverage.py` 以各執行檔的 `--list` 核對每支測試恰好執行一次。
- `rust-linux-blackbox`：黑箱契約 harness（原本約 61 分鐘）分 3 批，沿用 `scripts/ci/shard_tests.py` 的分批與核對。診斷 artifact 改為每批一個（`rust-linux-blackbox-diagnostics-<批號>`）與 `rust-linux-stage1a-diagnostics`。
- `pytest-shard` 由 9 批改為 8 批，讓一張 PR 的長 job 總數維持在 20 個並行名額內。
- 同一 PR 的新推送會取消較舊的一輪 CI（`tests.yml`、`rust.yml` 逐 job，`architecture-html.yml`、`package.yml`、`policy-check.yml` 在 workflow 層級），不再占用並行名額；push、tag、手動觸發、排程與 `release.yml` 都不會被取消，自架 COM 測試也不受影響。
