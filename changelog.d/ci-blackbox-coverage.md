---
type: change
scope: ci
---

CI 對 Rust daemon 的黑箱契約測試補跑原本沒有執行的 89 支，並加上守門，測試不會再悄悄從 CI 消失。

- **補跑**：`rust-linux-blackbox` 原本只選 `core_portable` 或 `posix_only`，76 支 `cap_posix_pty`、10 支只標資源的 `test_state_file_compat.py` 與 3 支沒有標記的管理面測試因此從未執行。選取改成「排除 Windows 專用」，漏掛標記的測試預設會執行。
- **排除清單**：不執行的 40 支逐支列在 `scripts/ci/blackbox_excluded.json` 並附理由；匯總核對實際排除集合與清單完全相同，多一支少一支都失敗，執行時被 skip 也失敗。
- **ignored 清單**：被標成 `#[ignore]` 的 cargo 測試，`cargo test` 照樣回報成功。已登記在 L1 鎖的節點原本就由 `tests/test_l1_judge.py` 擋下；尚未登記的測試沒有任何檢查。現在 ignored 的 54 支逐支列在 `scripts/ci/cargo_ignored.json` 並附理由，`cargo_coverage.py` 核對實際結果與清單完全相同。
