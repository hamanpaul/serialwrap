### Added

- 新增 issue 270 的 pytest-bdd Linux 試點：由既有 YAML 產生三個 feature，沿用原 runner、harness 與 wire/WAL 判定，加入同步檢查、能力 tags、固定測試相依與 CI 安裝；既有測試留待 1.0.0 之後評估轉換。

### Fixed

- 修正 issue 270 試點在 Python 最佳化模式下遺失判定、L1.5 image 漏裝收集相依、子 pytest 汙染外層證據檔與 Python 3.10 缺少 TOML 解析相依；新增對應回歸防線。
