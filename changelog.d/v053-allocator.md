---
type: perf
scope: daemon
---

安裝包附上第三方授權清單。daemon 評估過單一 heap 的記憶體配置器，因 CPU 超過停損線，仍使用系統配置器。

- Linux 與 Windows 安裝包新增 `THIRD-PARTY-LICENSES.txt`，列出執行檔連結的 Rust 套件、版本、授權與授權全文。清單由 `scripts/rust/third_party_licenses.py generate` 依 `Cargo.lock` 產生；相依套件有增減而清單沒更新時，建包會失敗。
- 單一 heap 配置器（全行程一個 heap，256 位元組以下的小區塊由每條執行緒各自快取，上限 4 KiB）已放進程式碼，但沒有啟用。與改動前同一份產品碼交錯量測 10 輪：8 個 session 的匿名記憶體可降為 0.71 倍，但 8 路同時全速接收的 CPU 是 1.16 倍，超過 1.1 倍的停損線。放寬快取級距與加大補貨量也都沒有低於停損線。
- daemon、CLI 的行為、輸出與設定都不變。
