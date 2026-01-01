# 安裝、升級與回滾

daemon 與 CLI 都是 Rust 執行檔，安裝包自帶一切；1.0.0 起不含也不需要 Python。安裝包只有兩種：Linux 的 `.tar.xz`／`.tar.gz` 與 Windows 的 `.zip`，不提供 wheel 或獨立 exe。

## Linux／WSL

### 需求

- x86_64、glibc >= 2.39（Ubuntu 24.04 以上）。
- 下載需要 `curl` 或 `wget`；human console 需要 `jq` 與 `minicom`；解 `.tar.xz` 需要 `xz`。
- 使用者要在 `dialout` 群組：`sudo usermod -aG dialout "$USER"`，之後重新登入。
- WSL 若要用 systemd 監管，先在 `/etc/wsl.conf` 啟用 systemd，再執行 `wsl --shutdown`（會關閉所有 WSL 發行版，先存檔）。

只有安裝 1.0.0 以前的版本才需要 `/usr/bin/python3.12`，`install.sh` 會先檢查並在缺少時停止。

### 安裝

```bash
git clone https://github.com/hamanpaul/serialwrap && cd serialwrap
./install.sh                      # 最新版：下載、核對 SHA256SUMS、執行 setup
./install.sh --version <版本>     # 指定版本
serialwrap doctor                 # 檢查環境
```

- 有 `xz` 時下載 `.tar.xz`，沒有時下載內容相同的 `.tar.gz`。
- `--` 之後的參數與 `--user`、`--on-demand` 等選項會轉給 `serialwrap setup`。不指定時，有 systemd 就用 systemd-user，否則用 on-demand。
- 離線安裝：`./install.sh --bundle <安裝包或已解開的目錄>`。這條路不核對 `SHA256SUMS`，請先自行執行 `sha256sum -c --ignore-missing SHA256SUMS`。
- 第三方授權全文在安裝包版本目錄的 `THIRD-PARTY-LICENSES.txt`。

### 從原始碼安裝

單純 `./install.sh` 裝的是已發布的版本，不是目前的 checkout。要裝 checkout：

```bash
scripts/rust/mkbundle.sh --release-bundle --stage 3 --profile release --out /tmp/sw-bundle
./install.sh --bundle /tmp/sw-bundle
```

## 升級

直接再跑一次 `./install.sh`，daemon 執行中也可以，但要帶上目前的監管模式：`--user`、`--system --with-sudo` 或 `--on-demand`。設定、profile 與狀態都會保留。

- 升級前先關閉所有經 serialwrap 開啟的互動 console。session 忙碌時 setup 會回 `SESSION_BUSY`，並列出每個忙碌 session 的原因與建議動作。
- 先用 `serialwrap daemon stop` 停止再升級也可以，但 setup 不會代為啟動原本已停止的 daemon。升級後自行執行 `serialwrap service start`（systemd）或 `serialwrap daemon start`（on-demand），再跑 `serialwrap doctor`。
- 確認換到新版：`serialwrap --version` 的指紋要與 `serialwrap daemon status` 的 `code_fingerprint` 相同；不同時 `serialwrap doctor` 的 `daemon_code_current` 會警告。細節見[規格](serialwrap-spec.md#87-程式碼指紋與升級後-daemon-換新碼build-fingerprint)。
- 用 on-demand 搭配既有 TCP endpoint 的客戶端，請明確帶 `--on-demand` 以保留設定，見 [setup 與既有 TCP endpoint](setup-tcp-endpoint.md)。

### 升級中斷後 setup 一直失敗

升級或退回中斷後，安裝根會留下 `install-journal.json`，下一次 `serialwrap setup` 會依它自動復原。

判斷方式：`setup`、`setup --rollback` 或重裝失敗，訊息含 `phase=install_recover`（JSON 的 `phase` 為 `install_recover`，並附 `journal_path` 與 `hint`，stderr 也會印出 `hint`），或 `serialwrap doctor` 的 `install_journal` 項目沒過。

- journal 正常時，直接重跑 `serialwrap setup` 就會自動復原，**不要改名**。復原失敗但原因是 daemon 還在執行、逾時或權限不足時，排除後重跑同一個命令，journal 保留。
- journal 損壞（例如斷電後內容變成全 0）、備份或快照對不上時，重跑也不會好，依序處理：
  1. 把 `install-journal.json` 改名保留，例如 `install-journal.json.bad`。
  2. 執行 `serialwrap setup`。
  3. 啟動 daemon：監管模式用 `serialwrap service start`，on-demand 用 `serialwrap daemon start`。
  4. 執行 `serialwrap doctor` 確認 `version_pairing` 正常；要繼續原本的升級，再用完整的安裝包執行一次 `setup`。
- 監管模式是 systemd-system 時，復原也要加 `--with-sudo`（撤銷暫停設定、停止與啟動服務都需要 root）；沒加時復原失敗的 `hint` 會提醒。
- 已切換到新版才中斷時，先執行已安裝的 `serialwrap setup`（不是安裝包裡的），可以保留退回舊版的能力。
- journal 被移走後若 systemd 的暫停設定（`90-serialwrap-update-hold.conf`）還在，`setup` 會自動移除並恢復開機啟動，輸出 `recovered_autostart_hold`（`action` 為 `orphan_released`），但不代為啟動服務；systemd-system 需加 `--with-sudo`。

### 從 0.3.x（pipx）升級

步驟同上，不需要先動 pipx。setup 會接手 `~/.local/bin` 的 `serialwrap` 與 `serialwrapd` 入口。

setup 成功後，`install.sh` 會自動移除舊的 pipx `serialwrap`，而且只移除這一個套件。下列情況會保留並印出原因，排除後可自行執行 `pipx uninstall serialwrap`：

- 入口還沒指向新版本。
- 還有行程在使用舊安裝。
- 無法確認那個目錄是 pipx 裝的 serialwrap。

設定、狀態、WAL、其他 pipx 套件與上一版安裝包都不會動。安裝 1.0.0 以前的版本時只提示，不移除。

## Windows

安裝包未簽署，請以 SHA-256 核對來源。在 PowerShell 執行：

```powershell
(Get-FileHash .\serialwrap-<版本>-windows-x86_64.zip -Algorithm SHA256).Hash.ToLower()   # 與 SHA256SUMS 比對
Expand-Archive .\serialwrap-<版本>-windows-x86_64.zip -DestinationPath $env:TEMP\swinst
& $env:TEMP\swinst\serialwrap-<版本>-windows-x86_64\versions\<版本>\bin\serialwrap.exe setup --windows-task
serialwrap.exe doctor
```

- `--windows-task` 用工作排程器在登入時啟動，不需要管理員權限；要自己啟動就改用 `--on-demand`。
- 安裝根目錄是 `%LOCALAPPDATA%\Programs\serialwrap`。setup 會把它的 `bin` 放到使用者 PATH 最前面，原值存在安裝根的 `user-path-original.json`；`setup --rollback` 不還原 PATH。
- daemon 預設聽 `tcp://127.0.0.1:48700`。這個預設埠綁不到時，setup 會在 `48701`～`49151` 找一個可用的並寫入 `socket_path`；你自己指定的埠不會被改。
- 舊版的獨立執行檔：setup 會停掉舊 daemon，但不刪除舊的 `serialwrap.exe`、`serialwrapd.exe`，請確認新版正常後手動移除。
- 選用的 com0com 虛擬序列埠（GPLv2，實驗性）用 `serialwrap setup --with-com0com` 安裝，見[使用指南](usage.md#用-com0com-以-serial-模式接-console)。

完整程序與錯誤處置見 [Windows 安裝、更新與回滾](rust-refactor/deploy/windows-install-update-rollback.md)。`serialwrap.exe skill --platform windows` 會印出 Windows 操作指南。

## 日常管理

| 要做的事 | 命令 |
|---|---|
| 重啟 daemon，不會同時出現兩個 reader | `serialwrap daemon restart` |
| 切換監管模式 | `serialwrap supervision-mode set <MODE>` |
| 回到上一版安裝包 | `serialwrap setup --rollback` |

退回段落：`setup --rollback` 會一併還原 minicom wrapper（`serialwrap-minicom`、`serialwrap-minicom-broker`、`serialwrap-minicom-raw`）與 agent skill，內容回到升級前；profile 則保留目前內容（已遷移的欄位不會退回）。升級後你改過的檔案保留不動（內容與權限都不變），並在 stderr 列出；升級前不存在、也沒被改過的 wrapper 會被移除。`~/.agents/skills/serialwrap` 若原本是你自己的目錄或連結，升級會把它換掉，退回時換回來；換不回去（例如原本連結的目標已不在）時保留目前內容並在 stderr 說明，版本照常退回。沒有完整備份（目錄內有連結、讀不到的檔案、檔名不是 UTF-8，或備份失敗）時，升級與重跑 `serialwrap setup` 都會保留原樣、不換成新版 skill，並在 stderr 說明；要改用新版時，把該目錄移走後再執行一次 `serialwrap setup`。重跑同版本的 `serialwrap setup` 時，你自己的連結（目標不是 data 目錄的 skill）會換成新版 skill，並在 stderr 說明原本連到哪裡；連結目標的內容不會更動，要換回去請自行重建連結。只有升級到 1.0.0 之後的版本時建立的備份才含這些檔；較舊的備份沒有，wrapper 與 skill 維持目前內容，並在 stderr 印一行說明。升級失敗的自動還原也會把這些檔換回動手前的樣子；有檔案換不回去時只在 stderr 說明，daemon 照常還原。切換版本之前失敗時會把原本的 daemon 啟動回來。

`<MODE>` 為 `on-demand`、`systemd-user`、`systemd-system`、`windows-task` 或 `windows-service`。多人共用的機器請先讀 [Agent 權限模型](rust-refactor/deploy/agent-permission-model.md)。

## 設定檔與 socket 權限

- 設定依序讀 `SERIALWRAP_CONFIG`、`~/.config/serialwrap/config.yaml`、`/etc/serialwrap/config.yaml`。
- Unix socket 權限是 `0660`；用環境變數 `SERIALWRAP_SOCKET_GROUP` 指定 socket 的群組。
- profile 目錄：systemd-system 安裝為 `/etc/serialwrap/profiles/`，其餘為 `~/.config/serialwrap/profiles/`。
