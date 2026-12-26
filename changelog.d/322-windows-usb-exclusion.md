---
type: feat
scope: windows
---
Windows daemon 新增 `windows.exclude_usb`，依 VID:PID、序號與位置排除自動接管，重插換 COM 後仍依 USB 識別處理。無效條件逐筆 WARNING，識別未知仍接管並由 doctor 說明；daemon 與 doctor 共用篩選，session list／doctor 帶出可用識別。補齊 Windows／WSL 交接文件與假登錄、零開埠回歸案例；原生 Windows 與硬體交接維持 BLOCKED-OWNER。
