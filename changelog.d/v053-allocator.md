---
type: perf
scope: daemon
---

Linux 的 `serialwrapd` 改用單一 heap 的記憶體配置器，session 多時占用的記憶體變少；安裝包附上第三方授權清單。

- 原本 glibc 替每條執行緒各開一塊 heap，session 越多、閒置的空間越多。現在全行程共用一個 heap，256 位元組以下的小區塊由每條執行緒各自快取（上限 4 KiB，執行緒結束時歸還）。與改動前同一份產品碼交錯量測的匿名記憶體中位數：8 個 session 由 12.9 MB 降為 9.9 MB（0.76 倍），4 個 session 0.77 倍，執行 1,000 筆命令後 0.79 倍；0 或 1 個 session 差異不到 5%。
- 代價：8 路同時全速接收的 CPU 用量增加約 13%，8 路 16 KB 命令增加約 9%；8 路 921600 baud 接收沒有可量測的差異。daemon 執行檔增加約 66 KB。
- 沒有新增設定、環境變數或輸出；佇列、擷取與接收緩衝的上限不變。CLI 與 Windows 版不受影響。
- Linux 與 Windows 安裝包新增 `THIRD-PARTY-LICENSES.txt`，列出執行檔連結的 Rust 套件、版本、授權與授權全文。清單由 `scripts/rust/third_party_licenses.py generate` 依 `Cargo.lock` 產生；相依套件有增減而清單沒更新時，建包會失敗。
