---
type: fix
scope: daemon
---
Windows 的 on-demand 背景 daemon 不再占住呼叫端的輸出管線與工作目錄（issue 487）。以前在 PowerShell 腳本裡用管線接 `serialwrap` 的輸出時，命令已結束腳本仍會卡住，執行時所在的目錄也刪不掉，都要等 daemon 停止。Linux 與 Windows 的背景 daemon 現在都在使用者家目錄執行；路徑設定用了相對路徑（含 `~` 開頭）時才沿用呼叫端的目錄。
