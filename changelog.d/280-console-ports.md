---
type: feat
scope: console
---
Windows 的 TCP console 可以依裝置固定 port（`config.yaml` 的 `windows.console_ports`，以實體 COM 為鍵），Tera Term 的連線設定不必每次重改（issue 280）。同一塊板重新 attach、clear、換 template 時 port 與連線都不變；改綁到另一塊板時照舊斷線，而且舊連線不會收到新板的任何輸出。指定的 port 綁不到時退回隨機 port，並在 `session list` 與 `doctor` 說明原因；設定有誤的那一筆不採用。沒有設定時行為不變。
