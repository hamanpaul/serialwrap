---
type: change
scope: tests
---

CI 的 re2 測試由單一 job 改成 2 批平行，避免較慢的 runner 碰到 60 分鐘上限。

- `pytest-re2-shard` 沿用 `scripts/ci/shard_tests.py` 的分批，每批各自安裝 google-re2 並收集整套測試，再從可能受 re2 影響的檔案中只跑自己那批；`pytest-re2` 沿用原名，改為匯總，核對兩批合起來恰好各執行一次。缺批、漏跑、重複、範圍不同、有一批失敗或被取消都判失敗。
- `release.yml` 的 `publish-pytest-re2-shard`、`publish-pytest-re2` 使用相同結構，`publish` 仍等匯總通過才發布。
- 分批改用 re2 專用權重（`linux-re2`），每批預估 34 分鐘；「每批不超過 35 分鐘」的測試一併檢查這個 job。
