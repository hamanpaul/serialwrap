---
type: change
scope: tests
---

CI 的整套 pytest 改成分批平行執行，單次測試的牆鐘時間由約 4 小時降到約 35 分鐘；每支收集到的測試仍在每種環境恰好執行一次，由同名匯總 job 逐支核對。

- **分批**：`pytest-shard`（無 re2，9 批）與 `pytest-windows-shard`（7 批）各自收集整套 `tests/`，依 `scripts/ci/test_weights.json` 算出同一份分批後只跑自己那批。同一檔案原則上不拆；單檔超過一批的平均負載時，只在類別或函式之間拆。不在權重檔內的新測試用預設權重照樣分到；權重檔過期只影響平衡，`scripts/ci/shard_tests.py weights` 可由 CI 的實測耗時重產。每批先建置 Rust CLI／daemon，不再依賴同一輪較早的測試順便建好執行檔。
- **匯總**：`pytest`、`pytest-windows` 沿用原名。缺報告、空批、收集錯誤、各批收集結果不同、漏跑、重複、失敗、取消、提交不同，或 pytest 的 junit 與執行紀錄對不上，都判失敗。Windows 的 `l1-windows` artifact（`junit-windows.xml`、`resource-report-windows.json`）由各批合併，名稱與格式不變。
- **re2 輪**：`pytest-re2` 只跑可能受 google-re2 影響的測試檔。產品碼只有 `_re2_compile` 一個接縫，且只有載入事件規則時會走到；範圍由原始碼計算，無 re2 的整套另在 pytest 行程內實測誰走到接縫，範圍外的測試碰到就失敗。
- **發布流程**：`release.yml` 的 `publish-pytest`、`publish-pytest-re2` 改用相同結構，任何一批失敗都不會發布。
