---
type: docs
scope: windows
---

README（中英）與 Windows 安裝指南補上 com0com 選用元件的用途與設定方式：serialwrap 只在 `config.yaml` 設定 `windows.serial_console` 時使用它（Serial console：daemon 開虛擬序列埠對的一端，終端機以 Serial 模式開另一端）；`setup --with-com0com` 只安裝驅動並建立 `COM20`↔`COM21`，不修改設定；安裝後未設定時，這兩個埠會被當成一般序列埠列舉，可用 `windows.exclude_coms` 排除。
