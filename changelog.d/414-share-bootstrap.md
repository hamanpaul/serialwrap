---
type: feat
scope: share
---
新增 Windows 免安裝分享的一行 PowerShell（issue 414）。一行命令釘住腳本的 SHA-256，腳本再釘住安裝包、三支執行檔與 cloudflared 的固定版本位址和 SHA-256；全部在記憶體核對相符才寫入目前使用者專屬的暫存目錄，執行期間由核對過的 handle 持有。摘要不符或下載中斷時不執行任何下載物，也不留半成品。結束後自動清掉執行檔；RX 紀錄還沒處置時先保留，以同一行的 `-Stop` 續做。腳本隨 0.5.3 起的 Release 以 `serialwrap-share-<版本>.ps1` 發布，Release 頁面附上可直接複製的命令。
