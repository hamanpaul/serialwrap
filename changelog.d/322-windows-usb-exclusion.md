---
type: feat
scope: windows
---
Windows daemon 可以依 USB 識別排除裝置（`config.yaml` 的 `windows.exclude_usb`：VID:PID、序號、位置），被排除的裝置完全不開埠、不建立 session，重插或換 COM 號後仍然有效；同一個 COM 號換成另一塊板時，下一次掃描就會重新辨識。`session list` 與 `doctor` 會顯示裝置的 USB 識別，方便和 `usbipd list` 對照；README 補上 Windows 與 WSL 之間交接裝置的步驟（issue 322）。沒有設定時行為不變。
