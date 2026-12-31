# serialwrap 1.0.0 正式版安裝說明

本文件適用於 `1.0.0` 正式版。下載後先依平台核對 `SHA256SUMS`，雜湊不符時不要解壓或安裝。

安裝包**不含 Python，主機也不需要安裝 Python**。自這一版起不再提供 Python wheel 與獨立的 `serialwrap.exe`、`serialwrapd.exe`，請改用下列安裝包。

## Linux：安裝或由既有版本升級

系統需求：x86_64、glibc 2.39 以上（Ubuntu 24.04 以上）。

1. 取得 `serialwrap-1.0.0-linux-x86_64.tar.gz`、`SHA256SUMS` 與本說明，並在同一目錄執行：

   ```bash
   sha256sum -c --ignore-missing SHA256SUMS
   ```

   必須看到 Linux bundle 的 `OK`；雜湊不符時停止安裝。主機有 `xz` 時可改取內容相同的 `serialwrap-1.0.0-linux-x86_64.tar.xz`，`install.sh --bundle` 兩種格式都接受。

2. `install.sh` 不在安裝包資產內；請從正式版 tag 取得同版安裝器，再由安裝包安裝或升級。以下以 systemd-user 為例：

   ```bash
   TAG=v1.0.0
   curl -fsSL "https://raw.githubusercontent.com/hamanpaul/serialwrap/${TAG}/install.sh" -o ./install.sh
   chmod +x ./install.sh
   ./install.sh --bundle ./serialwrap-1.0.0-linux-x86_64.tar.gz -- --user
   ```

   沒有 systemd 時可改用 `--on-demand`；systemd-system 請依既有管理流程使用 `--system --with-sudo`。升級前先關閉互動 console（例如 minicom）；不需要先停止 daemon。完成後檢查 `serialwrap --version`、`serialwrap doctor` 與 `serialwrap daemon status`（systemd 模式亦可用 `serialwrap service status`）。

3. 直接解開安裝包時，也可執行其中的 `versions/1.0.0/bin/serialwrap setup --user`（依實際監管模式調整）。這種方式不會處理舊的 pipx 安裝。

舊的 pipx 安裝（0.3.x）：`install.sh` 安裝成功後會自動移除 pipx 的 `serialwrap`，其他 pipx 套件與設定不受影響。仍在使用中或無法確認身分時會保留並印出原因，請依訊息處理。

## Windows：安裝或升級

1. 下載 `serialwrap-1.0.0-windows-x86_64.zip`、`SHA256SUMS` 與本說明。PowerShell 中核對 zip 雜湊：

   ```powershell
   $name = 'serialwrap-1.0.0-windows-x86_64.zip'
   $row = Get-Content .\SHA256SUMS | Where-Object { $_ -match "  $([regex]::Escape($name))$" }
   if (@($row).Count -ne 1) { throw 'SHA256SUMS 缺少唯一的 Windows bundle 列' }
   $expected = $row.Substring(0, 64).ToLowerInvariant()
   $actual = (Get-FileHash -Algorithm SHA256 $name).Hash.ToLowerInvariant()
   if ($actual -ne $expected) { throw 'Windows bundle SHA-256 不符；停止安裝' }
   ```

2. 解壓縮後，使用安裝包版本目錄內的 CLI 執行 setup，並明確選擇監管模式：

   ```powershell
   Expand-Archive .\serialwrap-1.0.0-windows-x86_64.zip .\serialwrap-1.0.0
   & .\serialwrap-1.0.0\serialwrap-1.0.0-windows-x86_64\versions\1.0.0\bin\serialwrap.exe setup --windows-task
   ```

   若使用 on-demand，將 `--windows-task` 改為 `--on-demand`。安裝或升級後，以安裝根目錄的 `bin\serialwrap.exe --version`、`doctor` 及 `daemon status` 確認版本與 daemon 狀態。Windows 安裝包未簽署；請以 SHA-256 核對來源，不要因 SmartScreen 警告而略過雜湊驗證。

3. 曾用 pip、pipx 或獨立 exe 安裝過舊版時，setup 會停止執行中的舊 daemon，但**不會刪除舊檔案**。請依 [Windows 指南的「移除舊的 pip／pipx 套件與獨立 exe」](https://github.com/hamanpaul/serialwrap/blob/v1.0.0/docs/rust-refactor/deploy/windows-install-update-rollback.md#移除舊的-pippipx-套件與獨立-exe)手動清理。

## 退回上一個版本

- 升級後要回到升級前的版本，使用目前安裝的 CLI：
  - Linux：`serialwrap setup --rollback`
  - Windows PowerShell：`& "$env:LOCALAPPDATA\Programs\serialwrap\bin\serialwrap.exe" setup --rollback`
- 退回後以 `--version`、`doctor` 與 `daemon status` 確認版本。
- 會退回的是 CLI、daemon 與監管設定。**minicom 包裝腳本、agent skill 說明與預設 profile 會留在 1.0.0 的內容**，不會跟著退回；需要舊內容時，請重新安裝該舊版。
- Linux 退回 0.5.x 後需要主機的 `/usr/bin/python3.12`，0.5.x 的安裝包仍會用到它；請先不要移除。
- 新機首次安裝，或由 0.3.x 直接升級到 1.0.0 時，`setup --rollback` 沒有可回復的版本，會拒絕執行且不改動任何東西。要改裝舊版，Linux 用 `./install.sh --version 0.5.4 -- --user`（將 `--user` 換成原監管模式）；Windows 請取得該舊版的官方 zip，依該版的安裝說明安裝。
- 不要手動刪除安裝目錄或直接覆蓋 daemon 執行檔。

## 1.0.0 的已知問題

括號內為 GitHub issue 編號。

- **console 一直有輸出時，background 擷取不會結束**（issue 462）：同時 64 份擷取的上限因此失效。這種情況請改用 `line` 命令。
- **執行 `line` 命令後，daemon 記憶體會小幅持續增加**（issue 463）：24 小時容器長跑約每天 0.5 MB。
- **`bcm` 板子開機途中可能提早判為 `READY`**（issue 467）：核心訊息被誤認為提示符；此時送出的命令逾時後會送 Ctrl-C。請等板子開機完成再送命令。
- **重開板子時若有命令在執行，恢復 `READY` 較慢**（issue 468）：要等該命令逾時才會再確認；實測約 103 秒，沒有在途命令時約 35 秒。
- **`serialwrap skill --platform windows` 的安裝段落還是舊的**：它要你下載獨立 exe 或用 pipx，這兩種都不再提供。請照本文件安裝。

沿用 0.5.x、尚未解決的限制：

- 命令輸出中途出現像提示符的內容時，命令可能提早完成（見[完成規則](https://github.com/hamanpaul/serialwrap/blob/v1.0.0/docs/command-completion.md)）。
- console 一直印 log 時，登入可能暫停在 `ATTACHED`，之後會自動重探；也可執行 `serialwrap session recover --selector COMx`。
- YAML target 以 `alias.set` 改名後，改成動態再釘選會失去名稱。
- 裝置不回顯命令、而輸出第一行恰好等於命令時，那一行會被剝除；原文仍在 raw log。
- Windows Task Scheduler 在 daemon 以非零結束時，不會自動重啟（OD-83）。

各舊版的處理紀錄見 [0.5.4 的安裝說明](https://github.com/hamanpaul/serialwrap/blob/v0.5.4/docs/rust-refactor/stage2-release-install.md)。
