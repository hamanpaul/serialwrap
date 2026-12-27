---
type: fix
scope: console
---
設定 `windows.serial_console` 後持續持有 console 埠；peer 未開或關閉造成的寫入逾時只丟棄有界顯示佇列，不中斷 UART、WAL 或其他 console。真正 I/O 錯誤以遞增間隔重開，主動關閉取消重開；session／console 清單提供 com0com、peer 與失敗原因。

`sw-com0com-helper` 保留 setupc 的 stdout 錯誤原因，並支援 `install --physical-port` 設定兩端 FriendlyName；需要管理員權限，名稱更新失敗只警告。
