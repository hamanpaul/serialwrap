> **Fact:** `serialwrap` 是 UART / device-session raw physical evidence 的唯一 authority，負責 real-device ownership、single-writer arbitration、WAL 與 recovery semantics。

# serialwrap

> **[English](#english)** ｜ **[繁體中文](#繁體中文)**

![serialwrap — many AI agents and a human console share one UART, arbitrated and collision-free](brag-output/brag.gif)

**One UART. Many masters. Zero collisions.** · [▶ full clip with sound／含聲音完整版](brag-output/brag.mp4) · [single-agent pilot report／單 agent 實測報告](docs/images/pilot-report.png)

---

## English

`serialwrap` lets several AI agents and several people share one serial console (UART) safely.

Opening `/dev/ttyUSB0` from two programs mixes up commands, loses output, and leaves no record of who sent what. With serialwrap, only the `serialwrapd` daemon opens the port. Everyone else connects to the daemon.

![Agents, scripts and people connect to serialwrapd, which arbitrates access to one UART and the target board](docs/images/serialwrap-en.png)

- **One writer at a time.** Agent commands are queued and never interleave with what a person types.
- **Everyone sees the same output.** You can keep minicom open while agents work.
- **Clear results and states.** Each command returns its own output, and self-test tells you what is wrong and what to do next.
- **Everything is recorded.** All traffic is logged, and nothing extra is added to your commands.

Runs on Linux, WSL and Windows. In a small pilot (one run each, directional only), an agent using the raw port took about 2.1× the time and 2.3× the tokens; see the [pilot report](docs/images/pilot-report.png).

## Install

The daemon and CLI are Rust binaries. From 1.0.0 on, no Python is included or needed.

**Linux / WSL** needs x86_64 and glibc >= 2.39 (Ubuntu 24.04 or later), plus `jq` and `minicom` for human consoles.

```bash
git clone https://github.com/hamanpaul/serialwrap && cd serialwrap
./install.sh                      # download the latest release, check SHA256SUMS, set up
sudo usermod -aG dialout "$USER"  # serial port access; log in again afterwards
serialwrap doctor                 # check the environment
```

Use `--version <version>` for a specific release, or `--bundle <file>` to install offline.

**Windows**: download the zip from [Releases](https://github.com/hamanpaul/serialwrap/releases), compare its SHA-256 with `SHA256SUMS`, unzip it, and run this in PowerShell from the `serialwrap-<version>-windows-x86_64` folder:

```powershell
& .\versions\<version>\bin\serialwrap.exe setup --windows-task
```

This starts the daemon at logon and needs no administrator rights. The com0com virtual serial port driver (GPLv2) is optional: `serialwrap setup --with-com0com`.

### Upgrading

Run the new `./install.sh` with your current supervision mode (`--user`, `--system --with-sudo` or `--on-demand`). The daemon may keep running; your settings are kept.

- If you ran `serialwrap daemon stop` first, setup does not start the daemon again. Run `serialwrap service start` (systemd) or `serialwrap daemon start` (on-demand), then `serialwrap doctor`.
- From 0.3.x (pipx): the old pipx package is removed automatically once the new version is in place. If that is not safe, it is kept and the reason is printed.
- On Windows, setup stops the old daemon, but you must delete old standalone executables yourself.
- To go back, run `serialwrap setup --rollback`.

More: [installation guide](docs/install.md).

## Usage

```bash
serialwrap session list                          # find your board, for example COM0
serialwrap cmd submit --selector COM0 --source agent:me --cmd "uname -a"
serialwrap cmd status --cmd-id <cmd_id>          # read the result
serialwrap-minicom COM0                          # open a human console
```

If the board is not listed, bind it once with a stable path, then attach:

```bash
serialwrap session bind --selector COM0 --device-by-id /dev/serial/by-id/<your-adapter>
serialwrap session attach --selector COM0
```

A session must be `READY` before agents can send commands. While it is `ATTACHED`, a person can still open a console, watch the boot log and log in.

> **Do not open the tty directly** while the daemon holds it. To use an external tool such as a flasher, run `serialwrap device release --selector COM0`, then `serialwrap device attach --selector COM0` when it is done.

**Teach your agent**: `serialwrap skill` prints the agent guide.

**Manage the daemon**: `serialwrap daemon status`, `serialwrap daemon restart`, and `serialwrap supervision-mode set <MODE>` to change how it starts.

### Remote access

- Share one Windows COM port with someone for a while: `serialwrap share COM5`. See [Share one UART](docs/share.md).
- Reach a daemon over SSH: `serialwrap remote user@host:7777`; end it with `serialwrap remote stop`. See [remote access](docs/remote-support.md).

> **Remote access gives full control of the board** to whoever gets in. Use it only with people and hosts you trust.

### When something is wrong

Start with `serialwrap session self-test --selector COM0`, then `serialwrap session recover --selector COM0`.

| Symptom | What to do |
|---|---|
| Not `READY` | Read `last_error` and `last_error_detail` in `session list`. If login failed, log in from a console, then recover |
| No prompt on the device (`passthrough` profile) | It becomes `READY` after 30 seconds of silence. Add `--completion-regex` to every command |
| `device release` returns `DRAIN_STALLED` | Do not retry. Wait until `session list` shows `RELEASED` |
| Permission denied on the daemon socket | The socket mode is `0660`. Set its group with `SERIALWRAP_SOCKET_GROUP` |
| The daemon will not stop | Read `stop_diagnostics`. As a last resort on WSL, save your work and run `wsl --shutdown`, which closes every distribution |

## Performance

1.0.0 (all Rust) against 0.3.2 (all Python):

| Item | 0.3.2 | 1.0.0 | |
|---|---:|---:|---:|
| Read the latest 50 records of a 64 MiB log | 424 ms | 0.8 ms | 525× faster |
| `serialwrap daemon status` | 58 ms | 2.7 ms | 22× faster |
| Start the daemon until `READY` (1 board) | 186 ms | 19 ms | 9.9× faster |
| CPU, mixed load (2 boards, 1 console) | 450 ms/min | 104 ms/min | 4.3× less |
| CPU, receiving at 115200 baud | 4.4 s/MB | 1.3 s/MB | 3.3× less |
| Daemon memory (RSS), 8 boards | 28.7 MiB | 9.6 MiB | 3.0× less |

Single commands did not get faster (51 ms before, 57 ms now): 1.0.0 waits for about 56 ms of silence to be sure the output has ended. Medians of three rounds on one WSL2 machine with simulated boards, measured with 0.5.4, whose daemon and command code is the same as 1.0.0. [How it is measured](docs/bench-v053.md) (Traditional Chinese).

## Documentation

Most documents are in Traditional Chinese.

| Topic | Document |
|---|---|
| Install, upgrade, roll back | [Installation](docs/install.md), [Windows details](docs/rust-refactor/deploy/windows-install-update-rollback.md) |
| Daily use, Windows consoles, sharing USB with WSL | [User guide](docs/usage.md), [CLI help](docs/cli-help.md) |
| When a command counts as finished | [Command completion](docs/command-completion.md), [reboot commands](docs/expect-reboot.md) |
| Diagnosis | [Self-test](docs/self-test.md), [login failures](docs/login-failure-console-recovery.md), [Stop diagnostics (issue 228)](docs/serialwrap-spec.md#停止診斷與復原issue-228) |
| File transfer, event triggers | [File transfer](docs/design-file-transfer.md), [events](docs/design-event-trigger.md) |
| Architecture | [Interactive site](https://hamanpaul.github.io/serialwrap/architecture/architecture.html), [HTML source](docs/architecture/architecture.html), [notes](docs/architecture/README.md) |
| Full behavior and API | [Specification](docs/serialwrap-spec.md) |
| Permissions on shared machines | [Agent permission model](docs/rust-refactor/deploy/agent-permission-model.md) |
| Development and testing | [Tests](docs/usage.md#測試與開發), [TestPilot regression](docs/regression-plugin.md), [contracts](docs/contracts-governance.md) |

## Version

The current version is in [`VERSION`](VERSION); changes are in [`CHANGELOG.md`](CHANGELOG.md).

---

## 繁體中文

`serialwrap` 讓多個 AI agent 和多個人安全地共用同一條序列 console（UART）。

兩支程式同時開 `/dev/ttyUSB0`，命令會混在一起、輸出會遺失，也查不出是誰送的。用了 serialwrap，只有 `serialwrapd` daemon 會開啟序列埠，其他人都連到這個 daemon。

![agent、腳本與人都連到 serialwrapd，由它仲裁，再接到一條 UART 與目標板](docs/images/serialwrap-tw.png)

- **一次只有一個寫入者。** agent 的命令會排隊，不會和人打的字交錯。
- **大家看到同樣的輸出。** agent 工作時，minicom 可以一直開著。
- **結果與狀態清楚。** 每個命令拿回自己的輸出；self-test 會告訴你哪裡有問題、下一步做什麼。
- **全程有紀錄。** 所有流量都會記錄，也不會在你的命令裡多加東西。

支援 Linux、WSL 與 Windows。在一次小型實測中（各跑一次，僅供方向參考），直接操作序列埠的 agent 花了約 2.1 倍時間與 2.3 倍 token，見[實測報告](docs/images/pilot-report.png)。

## 安裝

daemon 與 CLI 都是 Rust 執行檔。1.0.0 起不含也不需要 Python。

**Linux／WSL** 需要 x86_64、glibc >= 2.39（Ubuntu 24.04 以上）；human console 另需 `jq` 與 `minicom`。

```bash
git clone https://github.com/hamanpaul/serialwrap && cd serialwrap
./install.sh                      # 下載最新版、核對 SHA256SUMS、完成設定
sudo usermod -aG dialout "$USER"  # 取得序列埠權限；之後重新登入
serialwrap doctor                 # 檢查環境
```

指定版本用 `--version <版本>`，離線安裝用 `--bundle <檔案>`。

**Windows**：從 [Releases](https://github.com/hamanpaul/serialwrap/releases) 下載 zip，與 `SHA256SUMS` 比對 SHA-256 後解壓縮，在 `serialwrap-<版本>-windows-x86_64` 資料夾用 PowerShell 執行：

```powershell
& .\versions\<版本>\bin\serialwrap.exe setup --windows-task
```

daemon 會在登入時啟動，不需要管理員權限。com0com 虛擬序列埠驅動（GPLv2）可選裝：`serialwrap setup --with-com0com`。

### 升級

執行新版的 `./install.sh`，並帶上目前的監管模式（`--user`、`--system --with-sudo` 或 `--on-demand`）。daemon 可以繼續執行，設定會保留。

- 若先執行了 `serialwrap daemon stop`，setup 不會代為啟動 daemon。請執行 `serialwrap service start`（systemd）或 `serialwrap daemon start`（on-demand），再跑 `serialwrap doctor`。
- 從 0.3.x（pipx）升級：新版就位後會自動移除舊的 pipx 套件；不能安全移除時會保留並說明原因。
- Windows 的 setup 會停掉舊 daemon，但舊的獨立執行檔要自己刪除。
- 要退回上一版，執行 `serialwrap setup --rollback`。

更多說明見[安裝指南](docs/install.md)。

## 使用方式

```bash
serialwrap session list                          # 找到你的板子，例如 COM0
serialwrap cmd submit --selector COM0 --source agent:me --cmd "uname -a"
serialwrap cmd status --cmd-id <cmd_id>          # 讀取結果
serialwrap-minicom COM0                          # 開 human console
```

清單裡沒有你的板子時，用固定路徑綁定一次再連接：

```bash
serialwrap session bind --selector COM0 --device-by-id /dev/serial/by-id/<你的轉接器>
serialwrap session attach --selector COM0
```

session 要到 `READY`，agent 才能下命令。在 `ATTACHED` 時，人仍可開 console 看開機訊息、手動登入。

> **daemon 使用中不要直接開 tty。** 要用燒錄等外部工具，先執行 `serialwrap device release --selector COM0`，用完再執行 `serialwrap device attach --selector COM0`。

**教 agent 使用**：`serialwrap skill` 會印出 agent 操作指南。

**管理 daemon**：`serialwrap daemon status`、`serialwrap daemon restart`；用 `serialwrap supervision-mode set <MODE>` 改變啟動方式。

### 遠端使用

- 暫時把 Windows 上的一個 COM 分享給別人：`serialwrap share COM5`，見[分享一條 UART](docs/share.md)。
- 經 SSH 連到 daemon：`serialwrap remote user@host:7777`，用 `serialwrap remote stop` 結束，見[遠端操作](docs/remote-support.md)。

> **遠端連入的人可以完全控制板子。** 只開給你信任的人與主機。

### 出問題時

先執行 `serialwrap session self-test --selector COM0`，再執行 `serialwrap session recover --selector COM0`。

| 狀況 | 怎麼做 |
|---|---|
| 不是 `READY` | 看 `session list` 的 `last_error` 與 `last_error_detail`。登入失敗就從 console 手動登入，再 recover |
| 裝置沒有 prompt（`passthrough` profile） | 安靜 30 秒後轉為 `READY`。每個命令都加上 `--completion-regex` |
| `device release` 回 `DRAIN_STALLED` | 不要重試，等 `session list` 顯示 `RELEASED` |
| 沒有權限連 daemon 的 socket | socket 權限是 `0660`，用 `SERIALWRAP_SOCKET_GROUP` 指定群組 |
| daemon 停不下來 | 看 `stop_diagnostics`。WSL 的最後手段是存檔後執行 `wsl --shutdown`，它會關閉所有發行版 |

## 效能

1.0.0（全 Rust）與 0.3.2（全 Python）的比較：

| 項目 | 0.3.2 | 1.0.0 | |
|---|---:|---:|---:|
| 讀取 64 MiB 日誌的最新 50 筆 | 424 ms | 0.8 ms | 快 525 倍 |
| `serialwrap daemon status` | 58 ms | 2.7 ms | 快 22 倍 |
| 啟動 daemon 到 `READY`（1 塊板） | 186 ms | 19 ms | 快 9.9 倍 |
| 混合負載的 CPU（2 塊板、1 個 console） | 450 ms／分 | 104 ms／分 | 省 4.3 倍 |
| 以 115200 baud 接收的 CPU | 4.4 s／MB | 1.3 s／MB | 省 3.3 倍 |
| daemon 記憶體（RSS，8 塊板） | 28.7 MiB | 9.6 MiB | 省 3.0 倍 |

單一命令沒有變快（原本 51 ms，現在 57 ms）：1.0.0 會靜置約 56 ms，確認輸出真的結束。數字是同一台 WSL2 機器接模擬板跑三輪的中位數，以 0.5.4 量測；1.0.0 的 daemon 與命令處理程式碼和它相同。[量測方式](docs/bench-v053.md)。

## 文件

| 主題 | 文件 |
|---|---|
| 安裝、升級、回滾 | [安裝指南](docs/install.md)、[Windows 細節](docs/rust-refactor/deploy/windows-install-update-rollback.md) |
| 日常使用、Windows console、與 WSL 共用 USB | [使用指南](docs/usage.md)、[CLI help](docs/cli-help.md) |
| 命令何時算完成 | [命令完成條件](docs/command-completion.md)、[重開機命令](docs/expect-reboot.md) |
| 診斷 | [Self-test](docs/self-test.md)、[登入失敗](docs/login-failure-console-recovery.md)、[停止診斷（issue 228）](docs/serialwrap-spec.md#停止診斷與復原issue-228) |
| 檔案傳輸、事件觸發 | [檔案傳輸](docs/design-file-transfer.md)、[事件觸發](docs/design-event-trigger.md) |
| 架構 | [互動式網站](https://hamanpaul.github.io/serialwrap/architecture/architecture.html)、[HTML 原始檔](docs/architecture/architecture.html)、[說明](docs/architecture/README.md) |
| 完整行為與 API | [規格書](docs/serialwrap-spec.md) |
| 共用機器的權限 | [Agent 權限模型](docs/rust-refactor/deploy/agent-permission-model.md) |
| 開發與測試 | [測試](docs/usage.md#測試與開發)、[TestPilot 回歸測試](docs/regression-plugin.md)、[契約](docs/contracts-governance.md) |

## 版本

目前版本見 [`VERSION`](VERSION)，變更見 [`CHANGELOG.md`](CHANGELOG.md)。
