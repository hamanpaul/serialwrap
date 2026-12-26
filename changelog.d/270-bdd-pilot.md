---
type: change
scope: tests
---

新增 issue 270 的 pytest-bdd Linux 試點：由既有 YAML 產生三個 feature，沿用原 runner、harness 與 wire/WAL 判定，加入同步檢查、能力 tags、固定測試相依與 CI 安裝；既有測試留待 1.0.0 之後評估轉換。試點在 Python 最佳化模式（`-O`）下仍保有判定，子行程不汙染外層證據檔，Python 3.10 另裝 `tomli`。
