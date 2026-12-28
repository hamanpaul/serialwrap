# Stage 2 0.5.3 正式版安裝說明

本文件適用於 Stage 2 `0.5.3` 正式版。下載後先依平台核對 `SHA256SUMS`，雜湊不符時不要解壓或安裝。

## Linux：安裝或由既有 bundle 升級

1. 取得 `serialwrap-0.5.3-linux-x86_64.tar.gz`、`SHA256SUMS` 與本說明，並在同一目錄執行：

   ```bash
   sha256sum -c --ignore-missing SHA256SUMS
   ```

   必須看到 Linux bundle 的 `OK`；雜湊不符時停止安裝。

   自 0.5.3 起，Linux 另提供內容相同的 `serialwrap-<版本>-linux-x86_64.tar.xz`，也列在 `SHA256SUMS`；主機有 `xz` 時可改取 `.tar.xz`，`install.sh --bundle` 兩種格式都接受。0.5.2 只有 `.tar.gz`。

2. `install.sh` 不在 bundle 資產內；請從正式版 tag 取得同版安裝器，再由 bundle 安裝或升級。以下以 systemd-user 為例：

   ```bash
   TAG=v0.5.3
   curl -fsSL "https://raw.githubusercontent.com/hamanpaul/serialwrap/${TAG}/install.sh" -o ./install.sh
   chmod +x ./install.sh
   ./install.sh --bundle ./serialwrap-0.5.3-linux-x86_64.tar.gz -- --user
   ```

   沒有 systemd 時可改用 `--on-demand`；systemd-system 請依既有管理流程使用 `--system --with-sudo`。`install.sh` 會執行 bundle 的 `serialwrap setup`，不需要先手動停止 daemon。完成後檢查 `serialwrap --version`、`serialwrap doctor` 與 `serialwrap daemon status`（systemd 模式亦可用 `serialwrap service status`）。

3. 本版沒有 `serialwrap update --from` 子命令；從下載的 bundle 更新請使用上述 `install.sh --bundle` 流程。直接解開 bundle 時，也可執行該版本目錄中的 `versions/0.5.3/bin/serialwrap setup --user`（依實際監管模式調整）。

## Windows：安裝或升級

1. 下載 `serialwrap-0.5.3-windows-x86_64.zip`、`SHA256SUMS` 與本說明。PowerShell 中核對 zip 雜湊：

   ```powershell
   $name = 'serialwrap-0.5.3-windows-x86_64.zip'
   $row = Get-Content .\SHA256SUMS | Where-Object { $_ -match "  $([regex]::Escape($name))$" }
   if (@($row).Count -ne 1) { throw 'SHA256SUMS 缺少唯一的 Windows bundle 列' }
   $expected = $row.Substring(0, 64).ToLowerInvariant()
   $actual = (Get-FileHash -Algorithm SHA256 $name).Hash.ToLowerInvariant()
   if ($actual -ne $expected) { throw 'Windows bundle SHA-256 不符；停止安裝' }
   ```

2. 解壓縮後，使用 bundle 版本目錄內的 CLI 執行 setup，並明確選擇監管模式：

   ```powershell
   Expand-Archive .\serialwrap-0.5.3-windows-x86_64.zip .\serialwrap-0.5.3
   & .\serialwrap-0.5.3\serialwrap-0.5.3-windows-x86_64\versions\0.5.3\bin\serialwrap.exe setup --windows-task
   ```

   若使用 on-demand，將 `--windows-task` 改為 `--on-demand`。安裝或升級後，以安裝根目錄的 `bin\serialwrap.exe --version`、`doctor` 及 `daemon status` 確認版本與 daemon 狀態。Windows bundle 未簽署；請以 SHA-256 核對來源，不要因 SmartScreen 警告而略過雜湊驗證。

## 回滾到上一個 bundle

- 以本版升級後，若要回到升級前的版本（例如 0.5.2 或 0.5.1），使用目前安裝的 CLI 執行完整組合回滾：
  - Linux：`serialwrap setup --rollback`
  - Windows PowerShell：`& "$env:LOCALAPPDATA\Programs\serialwrap\bin\serialwrap.exe" setup --rollback`
- 回滾後以 `--version`、`doctor` 與 `daemon status` 確認版本回到升級前的那一版，且 CLI／daemon 配對正常。
- 若 0.5.3 是新機首次安裝、沒有上一個 bundle，`setup --rollback` 沒有可回復的版本。Linux 可用 `./install.sh --version 0.5.2 -- --user` 安裝正式版 0.5.2（將 `--user` 換成原監管模式）；Windows 請取得官方 0.5.2 zip，以其中 `versions\0.5.2\bin\serialwrap.exe setup --windows-task`（或 `--on-demand`）安裝。
- 不要手動刪除安裝目錄或直接覆蓋 daemon 執行檔；完整 bundle 回滾會一起切換 CLI、daemon、資產與監管設定。

## 已知問題

第 1～6 項是 0.5.0 已確認的問題，各項標註 0.5.1 的狀態；第 7 項起是 0.5.1 的已知問題，其中第 7、8、9 項已在 0.5.2 改善或加入，各項標註 0.5.2 的狀態（括號內為 GitHub issue 編號）。0.5.3 的變更、升級注意與已知限制見[完整發布說明](../release-0.5.3.md)。

1. **檔案推送進行中停止或重啟 daemon**（#282、#296；0.5.1 已修）
   - 0.5.1：停機時，進行中的傳輸會先完成行尾或清除半行再結束；進行中的 `file push`／`file pull` 回 `COMMAND_ABORTED_IN_FLIGHT`（已寫出資料時附 `chunks_sent`／`chunks_total`）或 `FLUSHED_BY_RECOVERY`。以下為 0.5.0 的行為：
   - DUT 的輸入列可能殘留沒送完的半行。重啟後 session 可能停在 `ATTACHED`／`PROMPT_UNAVAILABLE`，需要手動送 Ctrl-C 清除。
   - 進行中的 `file push`／`file pull` 偶爾回 `EXCEPTION`（`session actor stopped`），而不是 `COMMAND_ABORTED_IN_FLIGHT`／`FLUSHED_BY_RECOVERY`。
   - 避免方式：推送進行中不要停止或重啟 daemon。
2. **停機時進行中的 `session self-test`、`session recover`、interactive 操作會回 `EXCEPTION`**（#297；0.5.1 已修）。0.5.1 改回 `FLUSHED_BY_SHUTDOWN`；bytes 可能已送出，重試前請先確認副作用。0.5.0 的呼叫端請視為已中止，daemon 重新啟動後再重試。
3. **human／agent 完成判定（#294，0.5.1 已修，含 #262、#271）**
   - 0.5.0 可能讓 human 的舊 prompt 或 `Path => ` 命令輸出提前完成 agent 命令，也可能從 regex match 起點裁掉 `printf abc` 與 NUL 尾端檔案的同行 stdout。
   - 0.5.1 的 Rust 一般 agent 命令將完成、stdout 裁切與 evidence 學習分開：新 prompt 符合 regex 時，即使與舊 echo 前綴不同仍可啟發式完成；只匹配結尾符號則保留尾行並回 `done`／partial。human 在途保護、真實行首互證與 stale／deadline 防線維持。詳細優先序見[完成規則](../command-completion.md)。
   - TX 邊界 echo 假設可能誤剝不回顯裝置的首行同名輸出，或 TX 後同名非同步資料；新 prompt 不符合 regex 時仍可能逾時。用 cmd_id 查 raw WAL 的 `command_prompt_decision` 與其記錄的 RX 序號區間；寫入失敗及秘密遮罩下不能保證資料完整。
   - 靜置觀察期：0.5.1 產品不啟用（Q = 0；擁有者決定，2026-12-08）；**0.5.2 起恢復公式 Q，並加上飢餓上限 C（BC-30，issue 363）**。console 持續印 log、靜置一直被重置時，第一個合格候選出現後 C（500 ms，且不小於 2Q）之後的第一個可採用快照照 Q = 0 的分類採用，decision META 的 `reasons` 帶 `quiet_starved`。代價：平時每筆命令多等 Q；持續 log 下約多 C，且結果多為 `partial=true` 並夾帶 log。以下說明適用 0.5.2 起：一般 profile-prompt `line` 命令的 prompt 只是候選，須在命令 TX 送完或最後一次非空 RX／資料發布（取較晚者）之後靜置 Q 才完成；`background`、`--completion-regex`、login／ready probe、self-test、recover、檔案傳輸、passthrough、interactive 與 reboot 不等待。期限先到而未滿 Q、合格候選還在時（包括期限當下停在半行 log）回 `PROMPT_TIMEOUT`／`partial=true`／`recovery_action=NONE` 且不送救援鍵；沒有候選、或候選已被後續輸出推翻時，仍走原 recovery。無 human 訊號時，prompt 後只有完整行的中間候選可完成為 `done`／`partial=true`。`line` 命令的 decision META 另記 Q、起算與決策時間、候選位置（`tail`／`middle`）與結算點（`completed`／`deadline`）。
   - Q 的公式以 50 ms 加 64 個字元時間計算（0.5.1 產品值為 0，0.5.2 起為公式值），詳細公式見[完成規則](../command-completion.md)；在每個連線世代依 session 的 UART profile 計算一次。50 ms 依主機晚讀、64 依 USB 最大封包大小選定，兩者是擁有者同意試行的常數，不可設定。已知限制：命令輸出中途出現符合 prompt 的內容時，可能提早完成（與 0.4.x、rc.1 相同；`partial` 視候選種類；0.5.2 起須在該內容之後停頓滿 Q，或輸出持續超過 C）；現有 profile 無法表示 1.5 stop bits（YAML 載入時截斷，Q 使用整數 stop bits）；常數僅依據一台 Windows 主機高負載下約 17.6 分鐘的連續輸出（CP210x 115200、CH340 38400），CH340 115200、FTDI、Linux／WSL usbip 未量測，Windows 原生 COM 與實體 UART 時序待驗證。
   - Windows 原生 peer 不回顯命令；Linux ActorRig 或等價測試只能提供實作對照，不能證明 Windows 原生 COM、實體 UART 或 Windows L1 驗收。原生與實機證據維持 BLOCKED-OWNER，待編排者／擁有者安排。

4. **USB 序列埠短暫斷線又回來後，不會自動接回**（#300；0.5.1 已改善）
   - 0.5.1：裝置仍在清單中、錯誤為 `ATTACH_FAILED:FileNotFoundError` 時，最多自動重試 10 次；其他 attach 錯誤不自動重試，重試耗盡後仍需人工 attach。以下為 0.5.0 的行為：
   - 裝置在 1 秒內斷線又回來（例如 USB 重新列舉）時，session 停在 `DETACHED`，`last_error` 為 `ATTACH_FAILED:FileNotFoundError`，之後不會自動接回。0.4.x 也有同樣的限制。
   - 恢復方式：`serialwrap session attach --selector <COM>`。
5. **升級安裝**（0.5.1 已改善）
   - 0.5.1：`SESSION_BUSY` 會列出所有忙碌 session、各自的原因與建議處置；Windows 的本機管理動作統一解析 endpoint（含 `config.yaml` 的 `socket_path`），並區分「daemon 未回應」與「daemon 未執行」；bundle 內未列入 manifest、直接位於 `__pycache__` 的 `.pyc` 改列驗證警告。升級前仍請先關閉互動 console。以下為 0.5.0 的行為：
   - Linux：有互動 console（例如 minicom）連著時，`setup` 會回 `SESSION_BUSY`，而且只列出第一個 session。請先關閉 console 再升級。
   - Windows：daemon 沒有在執行時，`setup` 可能回 `TIMEOUT`。
   - Windows：`setup` 的安全檢查不會讀取 `config.yaml` 的 `socket_path`。使用非預設埠時，請以環境變數 `SERIALWRAP_TCP_PORT` 指定。
   - 若曾在解壓後的 bundle 目錄裡直接執行 `doctor`，產生的 `__pycache__` 會讓 checksum 驗證失敗。刪除該目錄後再安裝。
6. **Windows 發佈 zip 自 0.5.1 起內含 com0com 3.0.0.0 選用元件**；預設不安裝，可用 `serialwrap setup --with-com0com` 安裝。只有 helper 需要 UAC 提權，元件仍屬實驗性，並附 GPLv2 授權與原始碼提供說明。
7. **持續印 log 的 console 上，登入偶爾會停在 `ATTACHED`**（0.5.2 已改善：BC-31～BC-33，issue 361；以下為 0.5.1 的行為與處理方式，0.5.2 仍存在的限制見本項末）
   - 使用以行尾錨定的 prompt 設定（如 `brcm-template`、`op3-template`）時，登入流程某一步的 prompt 若在數毫秒內就被板子的 log 接上，該步會等滿 `timeout_s` 後回報 `*_PROMPT_TIMEOUT`／`POST_LOGIN_CMD_TIMEOUT`／`READY_PROMPT_TIMEOUT`，session 停在 `ATTACHED`（human console 仍可接手）；log 持續時不會自動重探（0.5.1）。rc.1 即有此行為（0.5.0 未驗證）。
   - 處理方式：`serialwrap session recover --selector COMx`，以回傳的 `recovered:true` 與 `session list` 的 `state=READY` 確認；若回 `recovered:false`／`SESSION_NOT_READY`，表示這次重探又被 log 蓋掉、session 仍在 `ATTACHED`，此時結束碼在 0.5.1 仍為 0，0.5.2 起回 2，請再執行一次。或讓 console 安靜 3 秒以上，之後會自動重探並在數秒內回到 `READY`。`session self-test` 只做診斷，不會恢復。
   - 與「0.5.1 不啟用 line 命令靜置觀察期」（0.5.2 已恢復並加上限，見第 3 項）同屬非同步 log 的處理，排入 0.5.2。
   - 0.5.2 已改善：登入等待逐一評估每次 RX 發布結束時的視窗狀態（BC-31）；預設 `ready_probe` 的 READY 步以 nonce 輸出行為錨（BC-32）；log 不停時，session 停在 `ATTACHED` 且失敗碼屬 prompt／login 類逾時或 `PROMPT_UNAVAILABLE`，滿 `max(30 秒, timeout_s)` 就自動重探，同一段連續失敗最多 3 次（BC-33）。0.5.2 仍存在的限制：`prompt_regex` 有行尾錨點的範本（出貨 brcm、op3 與自訂 `…$`），prompt 與 log 在同一次收到、同一行時，READY 以外的步驟仍會逾時，靠自動重探恢復；寬鬆的 `prompt_regex` 可能在 log 行中段提早命中。詳見規格書第 13.3 節。
8. **人機仲裁閘門**（0.5.2 已加入，BC-27，issue 364）：0.5.1 沒有這項規則，human 正在輸入時 agent 命令不會排隊等待；0.5.2 起 human 行或半行在途時，agent 命令留在佇列等待，到期回 `SESSION_BUSY`（`detail.reason=human_line_in_flight`）。已知限制：閘門結案維持 RX 發布當下，不套用 Q 與 C（見[完成規則](../command-completion.md)）。
9. **console 離線時延後的 human 輸入**（#355；0.5.2 已改善，BC-28）：agent 命令執行期間 human 打的完整行（到最後一個 CR 或 LF 為止），console 斷線或 detach 後仍會在命令結束後送出；殘片、30 秒內送不出去或已失效的輸入會丟棄，並留下 WARNING 與 `console_input_rejected` WAL 紀錄（不含內容）。0.5.1 會無聲丟棄。
10. **console 在被接管前就關閉時的競態**（#354）。
    - **0.5.2 已修正**：PTY console 在 ConsoleHub 收養前就被 detach 或 close-all（例如 `device release` 緊接在 attach 之後）時，hub 現在會丟棄該 console 並釋放 PTY，不再事後收養；行為與 Python 基線一致。
11. **YAML 設定的 alias**：YAML target 上用 `alias.set` 改名後，改成動態再釘選會失去名稱。
12. **命令相等的輸出可能被當成回顯剝除**：裝置不回顯、而輸出第一行恰好等於命令時，那一行會被剝除；raw log 可查。
13. **Windows Task Scheduler 在 daemon 以非零結束時不會依 `RestartOnFailure` 自動重啟**（OD-83）。
14. **實機回歸案例 `f1-prompt-cwd-change-completes` 尚未在實體 UART 上執行。**
