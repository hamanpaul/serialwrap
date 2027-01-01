# 使用指南

日常操作的重點。逐欄位的行為與例外以[規格書](serialwrap-spec.md)為準，所有命令的 `--help` 見 [CLI help](cli-help.md)。

## 綁定裝置與 session

一條 UART 對應一個 session，用 `COM0`、別名或 session ID 指定（`--selector`）。

| 狀態 | 意思 |
|---|---|
| `DETACHED` | 沒有連上裝置 |
| `ATTACHING` | 正在開埠、登入與確認 prompt |
| `ATTACHED` | 已連上，人可以接 console；還不能下 agent 命令 |
| `READY` | 已確認 prompt，可以下命令 |
| `RECOVERING` | 重開機、交接或恢復途中 |
| `RELEASED` | 裝置已交給外部工具，不會自動搶回 |
| `FLASHING` | 正在經 `/dev/ttyMCU` 燒錄，結束後回到原本的狀態 |

- 用 `/dev/serial/by-id/` 綁定。多塊板用同款 USB 晶片時 by-id 會相同，改用 `/dev/serial/by-path/`。不要綁 `/dev/ttyUSB*`，編號會變。
- 命名：`serialwrap alias set --session-id <id> --alias <名稱>` 給 session，`serialwrap alias assign --by-id <by-id> --alias <名稱>` 給裝置。裝置別名優先於 session 別名，再優先於自動產生的 `<template>+<n>`。名稱在 daemon 重啟後保留；`COM<n>` 形式的名稱保留不用。
- profile 選用順序：`session pin` 指定的、上次成功的、自動偵測的、最後才是 `others-template`。每次 attach 都會重新套用。欄位說明見[規格第 13 節](serialwrap-spec.md#13-profile-規格)。
- 帳密檔：profile 內相對路徑的 `env_file` 以 daemon 的 profile 目錄為準，不是你自己的設定目錄。
- 改了 profile 後執行 `serialwrap daemon reload`，不會斷線；新內容在該 session 下次 `clear` 或重新 attach 時套用。它不重讀 `config.yaml`。有衝突就整批拒絕，保留舊設定，見[規格](serialwrap-spec.md#136-不斷線重讀-profilerust-053issue-182)。
- `session list` 的某列帶 `stale: true` 時，代表它暫時沒有回應。整列都當作未知，不能據此判斷它閒置或可以燒錄。

### 沒有 prompt 的裝置（passthrough）

`platform=passthrough` 不登入也不探測，連續 30 秒沒有輸出就轉為 `READY`。它可能永遠不印 prompt，所以每次 `cmd submit` 都要帶 `--completion-regex`。

## 下命令

| 模式 | 用在 | 怎麼用 |
|---|---|---|
| `line` | 執行完會回到 prompt 的命令 | `cmd submit`，再用 `cmd status` 取結果 |
| `background` | 很快回 prompt、但持續輸出的命令 | `cmd submit --mode background`，用 `cmd result-tail` 分段讀 |
| `interactive` | 全螢幕或靠按鍵操作的程式 | `session interactive-open`、`interactive-send`、`interactive-close` |

- `--source agent:<名稱>` 標明是誰下的命令，也決定逾時的處理方式；`system` 保留給 daemon。
- 會讓板子重開的命令加 `--expect-reboot`，例如 `firstboot -y && reboot`、`sysupgrade`，見[明示 reboot](expect-reboot.md)。
- console 一直印 log 或 prompt 不可靠時，用 `--completion-regex` 等你指定的標記。
- 一般命令以「看到 prompt 後安靜一小段時間」判定完成，屬推斷而非證明。輸出中出現像 prompt 的行可能提早回 `done`；`partial=true` 表示輸出可能不完整或夾帶其他內容。重要結果請自行印出標記或結束碼。判定規則、已知限制與查證方式見[命令完成條件](command-completion.md)。
- 背景命令的擷取在命令結束或最後一次輸出之後，再安靜一段時間才關閉；讀取不影響這個時間。

## 人和 agent 一起用

- 第一個接上的 human console 取得即時操作權，方向鍵、Tab 都能用；後來的 console 以整行送出。所有 console 看到相同輸出。
- agent 執行命令時，人的按鍵先暫存，結束後補送，minicom 不必關。
- 人已送出命令但還沒回到 prompt、或只打了半行時，agent 的命令會排隊；等太久回 `SESSION_BUSY`。
- 人停手至少 10 秒而那一行仍沒結束（例如開著 `vi`），新的 agent 命令回 `pending_human`，不會執行也不排隊，CLI 結束碼是 2。解法三選一，之後重新提交：
  1. 人回到 console 離開該程式。
  2. `session interactive-open` 後送 Ctrl-Z、`:q` 或 Ctrl-U，看到 prompt 再 `interactive-close`。
  3. `serialwrap session recover`。
- 沒有未結束的人類輸入時，人在最近 60 秒內打過字，`interactive-open` 會回 `SESSION_INTERACTIVE_BUSY`。daemon 正在確認 READY（例如板子剛重開）時也會回這個錯誤，過幾秒重試即可。

完整規則與限制見[命令完成條件](command-completion.md#human-行在途時的-agent-命令)與[規格 5.2](serialwrap-spec.md#52-console-模型)。

## 把裝置交給外部工具

`serialwrap device release --selector COM0` 讓出裝置，用完以 `serialwrap device attach --selector COM0` 收回。daemon 重啟也不會自動搶回。

- 回 `DRAIN_STALLED` 表示 3 秒內沒有排空。不要重試，等 `session list` 顯示 `RELEASED` 再讓工具開啟裝置。
- 開著的 minicom 會保留連線並顯示是誰讓出的；讓出期間打的字全部丟棄，收回後沿用原本的連線。Windows 的 TCP console 會關閉。
- daemon 重啟後 `serialwrap-minicom` 會自動重連，等待上限預設 60 秒（`SERIALWRAP_MINICOM_RECONNECT_TIMEOUT_S`）。

### 燒錄 MCU

Linux／WSL 可讓燒錄工具直接開 `<run-dir>/dev/ttyMCU`：daemon 用工具自己的同步位元組找到 MCU 那條線、代為轉送，結束後恢復 session。用 `serialwrap mcu patterns` 查支援的家族，`serialwrap mcu status` 查狀態；不要對這個端點寫查詢字串。Windows 改用 `device release`／`device attach`。

## 診斷與恢復

1. `serialwrap session self-test --selector COM0` 回報分類與 `recommended_action`，見 [self-test](self-test.md)。
2. `serialwrap session recover --selector COM0` 重新探測、送控制鍵或重新連接。沒有回到 `READY` 時 CLI 結束碼是 2（passthrough 除外）。
3. 仍不是 `READY` 就讀 `session list` 的 `last_error` 與 `last_error_detail`。`CREDENTIALS_UNRESOLVED`、`BOOTLOADER_STUCK` 這類需要人處理，不要一直重試。

| 情況 | 說明 |
|---|---|
| 自動登入失敗 | session 停在 `ATTACHED`，接 console 手動登入，再執行不帶 `--force` 的 `session recover`。見[登入失敗後的恢復](login-failure-console-recovery.md) |
| console 一直印 log、登入逾時 | daemon 會自動重試，最多連續 3 次；`last_error` 為 `RX_FLOOD` 時不會，等 console 安靜或執行 `session recover` |
| `PROMPT_UNAVAILABLE` 且完全沒有輸出 | 先查接線、供電與 baud，`last_error_detail` 附檢查清單 |
| `AUTOBOOT_QUIET` | 剛重開機。daemon 最多 180 秒不送自動探測，避免打斷 U-Boot；稍後再試 |
| `TRANSPORT_STALL` | 送出後一直沒有輸出，只是疑似異常，不代表已證實故障 |
| USB 短暫斷線 | 裝置仍在清單上時自動重試，最多 10 次 |
| 同機有第二個 daemon | `serialwrap doctor` 與 `daemon status` 的 `multi_open` 會列出 |

- Linux 可用 `serialwrap device usb-reset --selector COM0` 重置 USB 序列埠。會影響使用中的 session 或同一裝置的其他埠時，必須加 `--force`；只能在 daemon 所在主機執行。見[規格](serialwrap-spec.md#87-stall-通知與明確-usb-重置sc-43issue-233)。
- daemon 停不下來時，`service stop` 會附 `stop_diagnostics`。WSL 的 USB/IP 異常可能讓行程連 SIGKILL 都無法結束，處理方式見[停止診斷與復原](serialwrap-spec.md#停止診斷與復原issue-228)。

## 日誌與記錄

- 完整流量記在 `raw.wal.ndjson`（權威）與 `raw.mirror.log`（給人看），預設在 `~/.local/state/serialwrap/wal/`。用 `serialwrap log tail-text` 查看、`serialwrap wal export` 匯出。
- 要換目錄，在 `config.yaml` 設頂層的 `wal_dir`；`serialwrap daemon status` 會顯示實際路徑。
- WAL 只有擁有者可讀寫，因為它記錄 console 上的每個位元組。自動登入的密碼，以及在密碼提示下輸入的那一行，只記長度；遮罩有極限，分享記錄前仍應檢查。
- `session log-start`／`log-stop` 把單一 session 的輸出另存到 `~/b-log/<COM>_<日期>-<時間>.log`。
- 背景命令與較大的命令輸出暫存在 state 目錄的 `spool/`，用完自動清除。

細節見[規格第 10 節](serialwrap-spec.md#10-logging-與輸出層)。

## 傳檔與事件

- `serialwrap file push`／`file pull` 經 UART 傳檔並核對內容。`--chunk-timeout` 是多久沒有進展就放棄，不是總時間；115200 baud 下約 5 MiB 以上不適合用它。見[檔案傳輸](design-file-transfer.md)。
- `serialwrap event add --file rule.json` 在輸出符合規則時執行你的程式，規則是 JSON 檔。`transport_stall`、`transport_recovered` 兩種事件可通知連線異常與恢復，用 `event test` 預覽會符合哪些規則。見[事件觸發](design-event-trigger.md)。

## Windows

每個 session 的 console 是本機 Telnet 埠，看 `session list` 的 `console_endpoint`，用 Tera Term 或 PuTTY 連線。以下設定都寫在 `config.yaml`，改完要重啟 daemon。

### 固定 console 的 TCP 埠

```yaml
windows:
  console_ports:
    COM20: 5020
```

鍵是實體 COM 名稱，埠號為 1024～65535。指定的埠被占用時會改用隨機埠並記一筆 WARNING；`doctor` 與 `session list` 的 `console_port_error` 說明原因。只綁 `127.0.0.1`。見[規格](serialwrap-spec.md#sc-40依裝置固定-tcp-console-埠rust-053issue-280)。

### 用 com0com 以 Serial 模式接 console

給只能開 COM 埠的終端機使用。先安裝選用驅動，再用系統管理員 PowerShell 建一組 console 專用的虛擬埠：

```powershell
serialwrap setup --with-com0com
& '<安裝包>\bin\sw-com0com-helper.exe' install --pair CNCA0=COM22,CNCB0=COM23 --physical-port COM3
```

```yaml
windows:
  serial_console:
    COM3: {console_port: COM22, peer_port: COM23}
```

daemon 占用 `COM22`，終端機以 Serial 模式開 `COM23`；不要直接開 `COM22` 或板子的 COM。setupc 說 COM 編號已保留時，換一個沒用過的編號，不要強制指定。只裝驅動而沒有設定時，行為不變。詳見[規格 5.4](serialwrap-spec.md#54-com0com-序列-consolerust-053issue-393)。

### Windows 與 WSL 共用 USB adapter

用 `windows.exclude_usb` 讓 Windows 的 daemon 不要接管某個 adapter，COM 換號也有效：

```yaml
windows:
  exclude_usb:
    - vid_pid: "10c4:ea60"
      serial: "ADAPTER_SERIAL"
    - location: "Port_#0002.Hub_#0001"
```

同一筆的欄位要全部符合，多筆符合任一即可。只填 `vid_pid` 會排除所有同型 adapter。讀不出身分的 adapter 仍會被接管，`doctor` 會列出。

1. 交給 WSL：在 Windows 執行 `serialwrap device release --selector <Windows-session>`，加上排除設定並重啟 Windows daemon，再執行 `usbipd attach --wsl --busid <BUSID>`。
2. 還給 Windows：執行 `usbipd detach --busid <BUSID>`，移除排除設定並重啟 Windows daemon，再執行 `serialwrap device attach --selector <Windows-session>`。

原生 Windows 登錄、實體拔插與 usbipd 交接尚未在實機驗證。比對規則見[規格](serialwrap-spec.md#windows-usb-排除與-wsl-交接sc-41issue-322)。

### Sharing USB adapters between Windows and WSL

Set `windows.exclude_usb` (example above) so the Windows daemon leaves an adapter alone even when its COM number changes. All fields in one entry must match; any entry may match.

1. Give it to WSL: on Windows run `serialwrap device release --selector <Windows-session>`, add the exclusion, restart the Windows daemon, then run `usbipd attach --wsl --busid <BUSID>`.
2. Return it to Windows: run `usbipd detach --busid <BUSID>`, remove the exclusion, restart the Windows daemon, then run `serialwrap device attach --selector <Windows-session>`.

### 在 Windows 分享一條 UART

`serialwrap share COM5` 只分享這一個埠，操作方式與安全須知見[分享一條 UART](share.md)。

## 測試與開發

- 全部測試：`python3 -m pytest -q tests/`。這是開發用，安裝後的 serialwrap 不需要 Python。
- 實機穩定性：`python3 -m realhw --tier p0,p1`，見[檢查清單](func-test/realhw-stability-checklist.md)。
- TestPilot 回歸測試：`testpilot run serialwrap_regression`，收錄只有實機才重現的問題；安裝、會動到板子的案例與新增方式見[回歸測試](regression-plugin.md)。
- BDD 試點見[撰寫說明](regression-plugin.md#pytest-bdd-試點issue-270)。
- Release 頁面怎麼產生見[發布內容程序](rust-refactor/procedures/release-notes.md)。
