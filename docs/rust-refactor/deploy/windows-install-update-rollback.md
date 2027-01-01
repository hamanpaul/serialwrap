# Windows 安裝、更新與回滾作業指南（§12.1）

本文件詳細說明 `serialwrap` 在 Windows 平台上之安裝佈局、監管模式設定、原子更新流程、回滾（`setup --rollback`）與故障復原程序。

---

## 1. 目錄佈局與資產結構

在 Windows 平台中，`serialwrap` 採版本化目錄佈局，安裝根目錄預設位於使用者的 `%LOCALAPPDATA%\Programs\serialwrap\`：

```text
%LOCALAPPDATA%\Programs\serialwrap\
  ├── bin\                          # 執行檔入口目錄（EntryStyle::Copy，含 .new 與 .old.<ts>）
  │   ├── serialwrap.exe
  │   ├── serialwrapd.exe
  │   └── current-release.json      # 當前生效版本指標（記有 bundle_version 與目錄）
  ├── versions\
  │   ├── 1.0.0\                    # 具體版本二進位檔、資產與清單（自 1.0.0 起不含 Python）
  │   │   ├── bin\
  │   │   │   ├── serialwrap.exe
  │   │   │   └── serialwrapd.exe
  │   │   ├── optional\com0com\      # Windows zip 內的選用 com0com 3.0.0.0 元件
  │   │   │   ├── LICENSE-GPLv2.txt
  │   │   │   ├── SOURCE.md
  │   │   │   └── PROVENANCE.json
  │   │   ├── assets\               # 隨版本發布的 profiles、skill 等資產
  │   │   ├── release-manifest.json # 版本配對清單
  │   │   └── SHA256SUMS            # 元件雜湊校驗檔
  │   └── 0.5.4\                    # 前一版本（0.5.x 另有 py\，內含 Python runtime）
  ├── backups\                      # 更新切換前完整備份（含二進位、設定與監管快照）
  ├── supervisor\                   # 排程工作 XML 模板與設定檔
  ├── install-journal.json          # 更新／回滾事務日誌（供中斷復原）
  └── .install.lock                 # 跨行程安裝與更新互斥鎖
```

> [!NOTE]
> Windows 上的 `bin\` 入口採用檔案複製（`EntryStyle::Copy`），切換時依序透過 `*.new` → `*.old.<ts>` → 正式檔名完成原子置換，而非使用符號連結或指標。

0.5.1 起，正式 Windows zip 將 com0com 3.0.0.0 放在 `versions\<版本>\optional\com0com\`，並附 `LICENSE-GPLv2.txt`、`SOURCE.md` 與 `PROVENANCE.json`。元件預設不安裝；執行 `serialwrap setup --with-com0com` 時，只有 helper 需要 UAC 提權，元件仍屬實驗性。

---

## 2. 首次安裝

首次安裝由維護者或使用者執行：

```powershell
# 1. 預設使用 Windows Task 排程監管安裝（無須管理員特權）
serialwrap setup --windows-task

# 2. 選用安裝 com0com 虛擬序列埠驅動（只有 helper 需要 UAC 提權，SC-36，OD-15）
serialwrap setup --with-com0com
```

### 監管模式說明
- **`windows-task`（預設，推薦）**：以使用者排程工作（`schtasks`）常駐執行 `serialwrapd.exe`，設定 `ExecutionTimeLimit=PT0S`（永不逾時），使用者登入時自動啟動，崩潰時自動重啟（`RestartOnFailure`）。
- **`windows-service`（選用）**：註冊為 Windows 服務（`sc.exe`）。依架構決策 OD-12，多人共用機器（含 `windows-service` bench）在完成多使用者認證／授權（RPC token＋ACL，且 Telnet console 一併納管）前不得部署；`serialwrap setup --windows-service` 僅輸出 `pending_sudo` 指令由管理員手動執行，不自動代為提權安裝。

### 移除舊的 pip／pipx 套件與獨立 exe

1.0.0 起不再發布 Python wheel 與獨立的 `serialwrap.exe`、`serialwrapd.exe`。曾經這樣安裝過的主機，`setup` 會停止執行中的舊 daemon，並把新版的 `bin` 放到使用者 PATH 最前面，但**不會刪除**舊的 exe、pip／pipx 套件或舊的 PATH 項目。確認新版正常後，請手動移除：

1. 確認目前執行的是新版。`doctor` 的 `other_serialwrap_installs` 會列出 PATH 上版本不同的其他安裝：

   ```powershell
   serialwrap --version
   serialwrap daemon status
   serialwrap doctor
   ```

2. 找出所有副本。位於 `%LOCALAPPDATA%\Programs\serialwrap\bin\` 的是新版，**不要刪除**：

   ```powershell
   Get-Command serialwrap, serialwrapd -All -ErrorAction SilentlyContinue | Select-Object Source
   ```

3. 移除 pip 或 pipx 套件（只執行當初使用的那一種）：

   ```powershell
   pipx uninstall serialwrap
   py -m pip uninstall serialwrap
   ```

4. 刪除步驟 2 列出、安裝根以外的舊 `serialwrap.exe`、`serialwrapd.exe`。沒放在 PATH 的下載檔不會被列出，請到當初存放的資料夾刪除。刪除失敗通常表示檔案仍在執行，請先結束該行程。
5. 若舊 exe 有專用的資料夾，到「編輯您的帳戶的環境變數」把它從使用者 PATH 移除，再開新的終端機重做步驟 1。
6. 自己建立過啟動舊 exe 的排程工作或捷徑時，也請一併移除；setup 不會處理使用者自建的項目。

設定、profiles、狀態與 WAL 由新版沿用，不要刪除。

### com0com 選用元件：用途與設定（實驗性）

**serialwrap 用它做什麼。** Windows 沒有 PTY，每個 session 的 human console 預設是本機的 Telnet listener（`session list` 的 `console_endpoint`），以 TeraTerm 或 PuTTY 連入。com0com 提供另一種接法，稱為 Serial console：daemon 把某個 DUT 的 human console 開在虛擬序列埠對的一端，終端機以 Serial 模式開另一端。只能開 COM 埠的工具可以用這種方式接上 console。**沒有設定時，serialwrap 不會使用 com0com**；只安裝驅動不會改變 console 的行為。

**`serialwrap setup --with-com0com` 做的事。** 安裝驅動，並建立一組虛擬埠對 `COM20`↔`COM21`。它不會修改 `config.yaml`，要使用 Serial console 需自行加上下面的設定。移除用 `serialwrap setup --remove-com0com`。

**設定。** 在 `config.yaml`（預設位於 `%USERPROFILE%\.config\serialwrap\`，或 `SERIALWRAP_CONFIG_DIR` 指定的目錄）加入：

```yaml
windows:
  serial_console:
    COM5:                   # DUT 的實體序列埠（該 session 的 by_id）
      console_port: COM20   # daemon 開啟的一端
      peer_port: COM21      # 終端機開啟的一端
```

修改後重新啟動 daemon。該 session 的連線建立後，daemon 會開啟 `console_port`；終端機以 Serial 模式開啟 `peer_port` 即可操作，`session console-list` 會列出 `serial:<console_port>`。

**行為。**

- `console_port` 與 `peer_port` 會自動從裝置清單排除，不會被當成 DUT。
- 終端機那一端的鮑率、DTR、RTS 設定不會轉送到 DUT 的實體序列埠。
- 與 agent 命令的仲裁規則和 Telnet console 相同。
- `console_port` 開啟失敗時 daemon 只寫 WARNING，session 照常運作；看不到 `serial:<console_port>` 時請查 daemon log。
- 一組埠對對應一個 DUT。`setup` 只建立一組；需要更多時，以 com0com 自帶的 `setupc` 另行建立（需要系統管理員權限），並使用不與其他裝置衝突的 COM 編號。

**注意。**

- 安裝了驅動但沒有設定 `windows.serial_console` 時，`COM20`、`COM21` 對 daemon 而言是一般的序列埠，會出現在 `device list` 並依動態偵測規則被當成受管序列埠。不使用時，請把它們加進 `windows.exclude_coms`。
- 這個元件仍屬實驗性（OD-15）：在開啟 HVCI 的機器上，Spike 1 的剩餘項目完成前不保證可用。

---

## 3. 安全更新流程（§12.1）

更新至新版本時，CLI 會執行原子交接與更新切換，嚴格防範 two-reader 競態與未完成操作中斷：

1. **暫存階段（Staging）**：將新版本解包至 `versions\<new_version>\`，並校驗 `release-manifest.json` 與各元件 sha256 雜湊值（`phase: update_verify`）。
2. **安裝鎖與事務日誌（Journaling）**：取得 `.install.lock`（`phase: install_lock`），將原始入口、監管定義、當前版本快照寫入 `install-journal.json`。
3. **備份階段（Backup）**：依序執行 `backup_started` → 建立完整 Previous 備份 → `backup_complete`（將 manifest sha256 記入 journal）。完整備份提交前絕不切換任何入口。
4. **安全檢查（Safety Check）**：檢查當前 daemon 狀態（`phase: update_safety_check`），若正處於 Flash 燒錄、檔案傳輸（FileTransfer）、活躍寫入或 recovering 狀態，**一律拒絕更新**。此項交接保護**不受 `--force` 影響**（fail-closed）。
5. **抑制自動拉起（Autostart Hold）**：在停止舊 daemon 前，先停用監管自動重啟（`phase: update_autostart_hold`），避免舊 daemon 退出時被排程器搶先拉起。
6. **交接停止（Handoff Stop）與確認釋放（Confirm Released）**：向舊 daemon 送出 `daemon.handoff_stop`，舊 daemon 在原子臨界區內凍結所有新操作並關閉。隨後執行 `confirm_released`（`phase: update_confirm_released`），於 10 秒內確認舊 daemon ping 不通且行程樹完全退出；逾時或裝置仍被持有則拒絕切換。
7. **切換入口（Entries Switching）**：在確認舊版釋放後，切換 `bin\` 下之執行檔與 `bin\current-release.json`（`phase: entries_switching`）。
8. **啟動新版並驗收（Start & Verify）**：解除自動拉起抑制（`phase: update_autostart_release`），啟動新版 daemon，並執行健康檢查與 smoke 測試（`phase: update_start_and_verify`）。
9. **驗收失敗回退（Revert）**：若驗收失敗，停止目前 daemon 僅經 `daemon.handoff_stop{reason:"revert"}`；若 daemon 忙碌或交接不明，則保留 journal 標記為 `revert_pending`，於下次 `setup` 閒置時完成回退。

---

## 4. 版本回滾（setup --rollback）

當新版本運行異常或需要退回上一版本時，使用回滾命令：

```powershell
# 回滾至上一有效版本
serialwrap setup --rollback
```

### 回滾行為原則
- **CLI 與 Daemon 成對切換**：`setup --rollback` 會切換 Rust CLI、Daemon 執行程式與監管排程定義，不會留下 CLI 與 Daemon 版本不符的狀態。
- **agent skill 說明與 minicom 包裝腳本（Linux）**：換回升級前的內容；升級後你改過的檔案保留不動，並在 stderr 列出。只有升級到 1.0.0 之後的版本時建立的備份才含這些檔，較舊的備份會維持目前內容。
- **不會退回的內容**：profile 留在目前的內容。需要舊內容時，請重新安裝該舊版。
- **交接保護**：同樣必須通過安全檢查（無進行中 flash 與傳輸），舊版確認關閉後始切回 Previous 版本。

---

## 5. 異常復原與日誌

若更新程序因系統斷電或中斷，下一次執行 `serialwrap setup` 時會自動偵測 `install-journal.json` 並依日誌進行交易復原（`recover_journal`）：

- **尚未到達切換點（`backup_started` / `backup_complete`）**：復原程序將完整清除暫存檔並確保舊版監管正常。
- **到達或超過切換點（`entries_switching` / `start_and_verify`）**：復原程序**一律回退至原始版本**（Revert to original），絕無自動 roll-forward。
- **交接被拒或復原失敗**：若停止當前 daemon 時交接被拒（例如正處於活躍 flash 或傳輸）或結果不明，journal 檔保持**位元組不變保留**（保留 `revert_pending` 狀態），`setup` 立即以 exit code 2 終止，絕不在未完成復原前執行新的安裝操作。

---

## 6. 錯誤處置對照表

首次安裝與更新常見錯誤碼、發生階段與處置方式：

| 錯誤碼 (`error_code`) | 階段 (`phase`) | 原因說明 | 操作者處置指南 |
|---|---|---|---|
| `SESSION_BUSY` / `FLASHING_BUSY` | `update_safety_check` | Target 正處於 flash 燒錄、檔案傳輸或活躍命令執行中 | 等待當前燒錄或傳輸作業完成後重試；`--force` 不會亦不得覆寫此安全防線 |
| `TIMEOUT` / `DEVICE_STILL_HELD` | `update_confirm_released` | 舊 daemon 未能在 10 秒內完全終止，或裝置控制代碼仍未釋放 | 檢查是否有外部行程持有 COM 埠；確認舊行程退出後重試，切換未發生 |
| `TIMEOUT` | `install_lock` | 無法取得 `.install.lock` 跨行程互斥鎖 | 確認是否有另一 `setup` 實例正在執行；若無請檢查鎖檔殘留狀態 |
| `CHECKSUM_VERIFY_FAILED` | `update_verify` / `rollback_verify` | 安裝包 sha256 雜湊或 release-manifest 校驗失敗 | 重新下載或建立安裝 bundle，確認 bundle 檔案未受損 |
| `DAEMON_EXITED` / `DAEMON_NOT_READY` | `update_start_and_verify` | 新版 daemon 啟動後異常退出或 health.ping 逾時 | 系統已自動觸發回退；檢查新版日誌與設定檔相容性 |
| `INTERNAL_ERROR` / `NEEDS_SUDO` | `update_autostart_hold` | 抑制排程工作或服務自動重啟失敗 | 確認目前使用者具備排程管理權限（若為 service 需提權） |
| `SESSION_BUSY` / `TIMEOUT` | `revert_pending` / `install_recover` | 回退或日誌復原時停止目前 daemon 被拒 | 等待目前 daemon 閒置後再次執行 `serialwrap setup` 完成復原 |

---

## 7. 信任邊界與安全須知（OD-12）

- **本機信任邊界**：Windows 上之通訊（JSON-RPC 預設 `tcp://127.0.0.1:48700` 及 Telnet console）信任範圍為**整機所有本機使用者**。在多人共用主機上不得宣稱同使用者隔離。
- **多人共用機器限制**：依架構決策 OD-12，多人共用機器（含 `windows-service` bench）在完成多使用者認證／授權（RPC token＋ACL，且 Telnet console 一併納管）前不得部署；僅允許部署於單人使用之工作站（`windows-task`）。
- **遠端連線信任邊界**：當使用 `serialwrap remote` 經由 SSH 連線對外暴露或連入時，信任範圍延伸至通過該 SSH 認證之使用者。
