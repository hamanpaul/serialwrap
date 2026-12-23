# Stage 2 0.5.2 RC 試裝說明

本 RC 是 0.5.2（0.5.1 的修正版）供其他機器試裝的預發布版，不能視為 0.5.2 正式版或長跑通過證據。各項修正記錄在本 tag 的 `changelog.d/`，正式版會收斂進 `CHANGELOG.md`。下載後請先依平台核對 `SHA256SUMS`，再安裝。

升級前請先關閉所有透過 serialwrap 附加的互動 console（例如 minicom）。有 session 忙碌時，`setup` 會以 `SESSION_BUSY` 拒絕，並列出每個忙碌 session 的原因與建議處置。

## Linux：安裝或由既有 bundle 升級

1. 取得 `serialwrap-0.5.2-linux-x86_64.tar.gz`、`SHA256SUMS` 與本說明，並在同一目錄執行：

   ```bash
   sha256sum -c --ignore-missing SHA256SUMS
   ```

   必須看到 Linux bundle 的 `OK`；雜湊不符時不要解壓或安裝。

   自 0.5.3 起，Linux 另提供內容相同的 `serialwrap-<版本>-linux-x86_64.tar.xz`，也列在 `SHA256SUMS`；主機有 `xz` 時可改取 `.tar.xz`，`install.sh --bundle` 兩種格式都接受。0.5.2 只有 `.tar.gz`。

2. `install.sh` 不在 RC 資產內；請從本 RC tag 取得同版安裝器，再由 bundle 安裝／升級。將 tag 換成實際版本，例如 `v0.5.2-rc.1`；以下以 systemd-user 為例：

   ```bash
   TAG=v0.5.2-rc.1
   curl -fsSL "https://raw.githubusercontent.com/hamanpaul/serialwrap/${TAG}/install.sh" -o ./install.sh
   chmod +x ./install.sh
   ./install.sh --bundle ./serialwrap-0.5.2-linux-x86_64.tar.gz -- --user
   ```

   沒有 systemd 時可改用 `--on-demand`；systemd-system 請依既有管理流程使用 `--system --with-sudo`。`install.sh` 會執行 bundle 的 `serialwrap setup`，不需要先手動停 daemon。完成後檢查 `serialwrap --version`、`serialwrap doctor` 與 `serialwrap daemon status`（systemd 模式亦可用 `serialwrap service status`）。

3. 本分支沒有 `serialwrap update --from` 子命令；從下載的 bundle 更新請使用上面的 `install.sh --bundle` 流程。直接解開 bundle 時，也可執行該版本目錄中的 `versions/0.5.2/bin/serialwrap setup --user`（依實際監管模式調整）。

## Windows：安裝或升級

1. 下載 `serialwrap-0.5.2-windows-x86_64.zip`、`SHA256SUMS` 與本說明。PowerShell 中核對 zip 雜湊：

   ```powershell
   $name = 'serialwrap-0.5.2-windows-x86_64.zip'
   $row = Get-Content .\SHA256SUMS | Where-Object { $_ -match "  $([regex]::Escape($name))$" }
   if (@($row).Count -ne 1) { throw 'SHA256SUMS 缺少唯一的 Windows bundle 列' }
   $expected = $row.Substring(0, 64).ToLowerInvariant()
   $actual = (Get-FileHash -Algorithm SHA256 $name).Hash.ToLowerInvariant()
   if ($actual -ne $expected) { throw 'Windows bundle SHA-256 不符；停止安裝' }
   ```

2. 解壓縮後，使用 bundle 版本目錄內的 CLI 執行 setup，並明確選擇監管模式：

   ```powershell
   Expand-Archive .\serialwrap-0.5.2-windows-x86_64.zip .\serialwrap-rc
   & .\serialwrap-rc\serialwrap-0.5.2-windows-x86_64\versions\0.5.2\bin\serialwrap.exe setup --windows-task
   ```

   若使用 on-demand，將 `--windows-task` 改為 `--on-demand`。安裝／升級後以安裝根目錄的 `bin\serialwrap.exe --version`、`doctor` 及 `daemon status` 確認版本與 daemon 狀態。Windows bundle 未簽署；請以 SHA-256 核對來源，不要因 SmartScreen 警告而略過雜湊驗證。

3. （選用）com0com 虛擬序列埠驅動：Windows zip 內含已簽署的 com0com 3.0.0.0 選用元件，放在 `versions\0.5.2\optional\com0com\`，setup 預設不安裝。需要時以安裝後的 CLI 執行：

   ```powershell
   & "$env:LOCALAPPDATA\Programs\serialwrap\bin\serialwrap.exe" setup --with-com0com
   ```

   只有 helper 會要求 UAC 提權，預設建立 COM20／COM21 pair；要移除時改用 `--remove-com0com`。`setup --rollback` 不會移除驅動。HVCI 開啟的機台尚未全部驗證（Spike 1），所以這個元件仍屬實驗性。授權為 GPLv2，原始碼取得方式與書面提供聲明見元件目錄的 `SOURCE.md`。

## 回滾到上一個 bundle

- 以本 RC 升級後，若要回到升級前的版本（例如 0.5.1 或 0.5.0），使用目前安裝的 CLI 執行完整組合回滾：
  - Linux：`serialwrap setup --rollback`
  - Windows PowerShell：`& "$env:LOCALAPPDATA\Programs\serialwrap\bin\serialwrap.exe" setup --rollback`
- 回滾後以 `--version`、`doctor` 與 `daemon status` 確認版本回到升級前的那一版，且 CLI／daemon 配對正常。
- 若 0.5.2 是新機首次安裝、沒有上一個 bundle，`setup --rollback` 沒有可回復的版本。Linux 可用 `./install.sh --version 0.5.1 -- --user` 安裝正式版 0.5.1（將 `--user` 換成原監管模式）；Windows 請取得官方 0.5.1 zip，以其中 `versions\0.5.1\bin\serialwrap.exe setup --windows-task`（或 `--on-demand`）安裝。
- 不要手動刪除安裝目錄或直接覆蓋 daemon 執行檔；完整 bundle 回滾會一起切換 CLI、daemon、資產與監管設定。

## 已知限制與試裝回報

- 依 OD-96，COM6 Orange Pi 3 smoke 已知有 `session list` 欄位差異：ATTACHING 時 `attached_real_path`、`console_endpoint`、`last_tx_at`、`last_tx_age_s`、`rx_bytes_last_10s`、`rx_rate_bps`；READY 時 `last_probe_at`、`last_tx_at`、`last_tx_age_s`；dev build 的 Rust `daemon status.code_fingerprint` 為 null。這些只限 OD-96 指定 smoke 的欄位差異，並非其他平台或契約的豁免。
- Windows Task Scheduler 在 daemon action 以非零結束時不會依 `RestartOnFailure` 自動重啟（OD-83）。需要自動重啟能力時，這仍是待改善限制；試裝時請記錄監管模式與恢復步驟。
- 試裝／短測結果不可標示為長跑 PASS。
- com0com 選用元件預設不安裝；serialwrap 不會自動開啟序列埠。若回報問題，請附作業系統、tag、bundle SHA-256、監管模式、重現步驟及脫敏後的錯誤輸出；不得附密碼或 token。
