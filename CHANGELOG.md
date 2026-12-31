# Changelog

本檔案依照 [Keep a Changelog 1.1.0](https://keepachangelog.com/zh-TW/1.1.0/) 格式維護，版本依照 [Semantic Versioning](https://semver.org/lang/zh-TW/) 編號。

## [Unreleased]

## [1.0.0] - 2026-12-31

### 重點

1.0.0 完成改用 Rust：daemon 與 CLI 全部是 Rust，安裝包不再包含 Python。產品程式碼除了一行 Windows `doctor` 修正外與 0.5.4 相同，主要改變的是安裝包內容與安裝方式。

**改變**

- 主機不再需要安裝 Python（Linux 安裝或退回 0.5.x 以前的版本除外）。
- 不再提供 Python wheel，也不再提供獨立的 `serialwrap.exe` 與 `serialwrapd.exe`。請改用 Linux 安裝包或 Windows zip。

**效能：與全 Python 的 0.3.2 比較**

| 項目 | 0.3.2 | 1.0.0 | |
|---|---:|---:|---:|
| 讀取 64 MiB 日誌的最新 50 筆 | 424 ms | 0.8 ms | 快 525 倍 |
| `serialwrap daemon status` | 58 ms | 2.7 ms | 快 22 倍 |
| 啟動 daemon 到 `READY`（1 塊板） | 186 ms | 19 ms | 快 9.9 倍 |
| 混合負載的 CPU（2 塊板、1 個 console） | 450 ms／分 | 104 ms／分 | 省 4.3 倍 |
| 以 115200 baud 接收的 CPU | 4.4 s／MB | 1.3 s／MB | 省 3.3 倍 |
| daemon 記憶體（RSS，8 塊板） | 28.7 MiB | 9.6 MiB | 省 3.0 倍 |

單一命令沒有變快（51 ms → 57 ms），因為新版會多等一下，確認輸出真的結束；console 回顯、session 清單與健康狀態查詢也慢了不到 1 ms。數字是同一台 WSL2 機器接模擬板跑三輪的中位數，以 0.5.4 量測。

**從舊版升級**

- Linux：執行新版 `install.sh`。舊的 pipx `serialwrap` 會在安裝成功後自動移除；仍在使用中或無法確認時會保留並說明原因。
- Windows：解開 zip 後執行其中的 `serialwrap.exe setup`。setup 會停止舊 daemon，但不會刪除舊的 pip／pipx 套件與獨立 exe，請依 [Windows 指南](https://github.com/hamanpaul/serialwrap/blob/v1.0.0/docs/rust-refactor/deploy/windows-install-update-rollback.md)手動移除。
- 升級前先關閉互動 console。設定、profiles、狀態與 WAL 都會保留。

**退回舊版**

- 執行 `serialwrap setup --rollback`，會退回 CLI、daemon 與監管設定。由 0.3.x 直接升級時沒有可退回的版本。
- minicom 包裝腳本、agent skill 說明與預設 profile 會留在 1.0.0 的內容。
- Linux 退回 0.5.x 需要主機的 `/usr/bin/python3.12`。

**已知問題**

- console 一直有輸出時，`background` 擷取不會結束，64 份上限因此失效；這種情況請改用 `line`（issue 462）。
- 執行 `line` 命令後，daemon 記憶體會小幅持續增加，24 小時容器長跑約每天 0.5 MB（issue 463）。
- `bcm` 板子開機途中可能提早判為 `READY`，此時送出的命令逾時後會送 Ctrl-C；請等開機完成再送命令（issue 467）。
- 重開板子時若有命令在執行，要等它逾時才會再確認 `READY`；實測約 103 秒，沒有在途命令時約 35 秒（issue 468）。
- 提示符後面緊接著其他輸出時，已結束的命令要等到逾時才結束，並多送一次 Ctrl-C；背景程式請把輸出導到檔案（issue 474）。
- `serialwrap skill --platform windows` 的安裝段落仍教人用獨立 exe 或 pipx，請改照安裝說明。

**尚未驗證**

- Windows 沒有做 Python 版與 Rust 版的逐案實機對照。
- 沒有做 72 小時監管測試。
- Linux 的實板對照沒有做自動的安全違規檢查。
- Linux 的實板對照在兩塊板子上各跑一輪，用的是 0.5.4 產品程式碼的自建安裝包，不是這次發布的檔案。

---

### Highlights

1.0.0 completes the move to Rust: the daemon and the CLI are both Rust, and the packages no longer contain Python. Apart from a one-line fix to `doctor` on Windows, the product code is the same as 0.5.4; what changes is mainly the package contents and how you install.

**Changes**

- The host no longer needs Python, except to install or roll back to 0.5.x or earlier on Linux.
- Releases no longer include a Python wheel or the standalone `serialwrap.exe` and `serialwrapd.exe`. Use the Linux package or the Windows zip.

**Performance compared with the all-Python 0.3.2**

| Item | 0.3.2 | 1.0.0 | |
|---|---:|---:|---:|
| Read the latest 50 records of a 64 MiB log | 424 ms | 0.8 ms | 525× faster |
| `serialwrap daemon status` | 58 ms | 2.7 ms | 22× faster |
| Daemon start to `READY` (1 board) | 186 ms | 19 ms | 9.9× faster |
| CPU under a mixed load (2 boards, 1 console) | 450 ms/min | 104 ms/min | 4.3× less |
| CPU to receive at 115200 baud | 4.4 s/MB | 1.3 s/MB | 3.3× less |
| Daemon memory (RSS, 8 boards) | 28.7 MiB | 9.6 MiB | 3.0× less |

Single commands did not get faster (51 ms → 57 ms), because the new version waits a little longer to be sure the output has ended. Console echo, the session list and the health query are also slower, by less than 1 ms. Figures are medians of three rounds on one WSL2 machine with simulated boards, measured with 0.5.4.

**Upgrading**

- Linux: run the new `install.sh`. It removes an old pipx `serialwrap` after a successful install, and keeps it with an explanation if it is still in use or cannot be identified.
- Windows: unpack the zip and run its `serialwrap.exe setup`. Setup stops the old daemon but does not delete old pip or pipx packages or standalone executables; remove them by following the [Windows guide](https://github.com/hamanpaul/serialwrap/blob/v1.0.0/docs/rust-refactor/deploy/windows-install-update-rollback.md) (Traditional Chinese).
- Close interactive consoles first. Your configuration, profiles, state and WAL are kept.

**Rolling back**

- Run `serialwrap setup --rollback`. It restores the CLI, the daemon and the supervision settings. There is no version to roll back to after upgrading directly from 0.3.x.
- The minicom wrapper scripts, the agent skill text and the default profiles stay at 1.0.0.
- On Linux, rolling back to 0.5.x needs `/usr/bin/python3.12` on the host.

**Known issues**

- While a console keeps printing, `background` captures never finish, so the limit of 64 has no effect. Use `line` in that case (issue 462).
- Daemon memory grows slightly after `line` commands, about 0.5 MB per day in a 24-hour container run (issue 463).
- A `bcm` board may be reported `READY` too early while it boots, and a command that then times out sends Ctrl-C. Wait until the board has booted (issue 467).
- If a command is running when a board reboots, `READY` is checked again only after that command times out: about 103 seconds, compared with 35 seconds without one (issue 468).
- If other output follows the prompt on the same line, a finished command ends only when it times out, and an extra Ctrl-C is sent. Redirect the output of background programs to a file (issue 474).
- The install section of `serialwrap skill --platform windows` still describes the standalone executables and pipx. Follow the installation guide instead.

**Not verified**

- No case-by-case comparison of the Python and Rust versions on real Windows hardware.
- No 72-hour supervision test.
- The Linux comparison on real boards did not include the automated safety checks.
- The Linux comparison ran once on each of two physical boards, using our own build of the 0.5.4 product code, not the released files.

<!-- release-page-end -->

### Added
- Stage 3 測試工具新增 `python3 -m tools.stage3 bench-dut reset|fingerprint`：重開實機測試板並以板端 boot ID（或 uptime）證明已重開，以及讀取板子的核心與發行版本，供 A/B 比對使用。每塊板都必須指定板號，重開前先向板子核對，不符就一塊都不重開；拒絕正式 daemon 的 socket，每塊板最多送一次重開。不影響產品程式。
- 發布流程依 `packaging/python_daemon_retirement.json` 的 `retired` 選擇安裝包形狀：`false` 為 Stage 2；`true` 時 Linux 與 Windows 都建出不含 Python daemon 與 Python runtime 的 Stage 3 包，資產驗證只接受與該開關相符的一種。`mkbundle-windows.ps1` 新增 `-Stage 3`，並在退役後拒絕建出舊形狀的正式包。
  `mkbundle.sh --stage 3` 的 manifest 補上 `components.daemon.state_schema`，由 0.5.x 升級不再被 `state_schema_incompatible` 拒絕。
  `install.sh` 改依實際取得的包決定是否需要 `/usr/bin/python3.12`：0.5.x 以前仍在下載前檢查；之後的版本只有明確標記不含 Python daemon 的包可免，其餘一律在執行 setup 前停止且不改動任何東西。
  `install.sh` 安裝不含 Python daemon 的版本成功後，會自動移除舊的 pipx `serialwrap` 安裝：先確認那個目錄是 pipx 安裝的 serialwrap 且沒有行程使用，改名後再查一次才刪除，只刪這一個目錄。入口未指向新版本、仍在使用中或無法確認時保留並說明原因。安裝 0.5.x 以前的版本維持只提示。
  `retired: true` 時正式版發布流程不再建置 Python wheel 與 `serialwrap.exe`／`serialwrapd.exe` 兩個 PyInstaller 執行檔，且驗證通過後停在草稿，由擁有者核准後手動公開；`false` 時照舊。

### Changed
- README 重寫為中英對照的入門說明，由 870 行縮為 235 行；細節移到 `docs/install.md`、`docs/usage.md`、`docs/remote-support.md` 與 `docs/cli-help.md`（CLI help 的 R-16 同步區塊一併移入）。總覽圖與三張說明圖重畫，並附 SVG 原始檔（`docs/images/src/`）。
- 架構文件改為 1.0.0 現況：`CLAUDE.md`、`docs/serialwrap-spec.md`、架構總覽與 13 個功能頁都依 Rust 原始碼重新核對。
  規格書依程式更正：掃描來源包含 by-path、動態 session 不套用 `defaults.log_dir`、WAL 不記錄哪些密碼與仍會記錄哪些輸入、檔案傳輸的預設 chunk（512 bytes）與所需工具、自動偵測沿用同一個 handle；「程式碼指紋」一節改為 8.8。

### Removed
- 安裝包不再包含 Python daemon、Python CLI 與 Python runtime，主機也不需要安裝 Python（安裝或退回 0.5.x 以前的 Linux 版本除外）。`packaging/python_daemon_retirement.json` 改為 `retired: true`，自 1.0.0 起生效。
  不再發布 Python wheel，也不再發布獨立的 `serialwrap.exe` 與 `serialwrapd.exe`。

### Fixed
- Windows 上不含 Python 的安裝包執行 `serialwrap doctor` 時，不再檢查 Python 的序列埠套件 pyserial；原本每次都會誤報找不到 Python runtime 並判定失敗。Linux 不受影響。
- 回歸案例 `f11-flood-probe-classified` 的洪水改為佔住前景 shell、忽略 Ctrl-C，並在 90 秒後自己結束。原本放在背景時 shell 仍會回應，輸出較慢的板子每次探測都擠得過去，只能記為 SKIP。洪水中沒有觀察到 `RX_FLOOD` 分類時不再記為 PASS。
  `f5-deferred-dropped-after-reboot` 在在途命令結束後再掃一次 WAL，沒有取得命令終態時不記為 PASS。
- 回歸案例 `f5-deferred-dropped-after-reboot` 的在途命令改為撐過板子真正重開的時刻。有些板子的 `reboot` 會先印提示符、數秒後才重開，關機時的 SIGTERM 也會先結束一般命令，原本的命令因此提早結束，按鍵正常送給舊 shell 卻被誤判成重開後回放。判定標準不變。
- 實機案例 `p1-cmd-file` 的板端工具探測改為 `base64` 或 `openssl` 其一可用即可，與產品行為一致；原本只認 `base64`，在只有 `openssl` 的板子上一律 SKIP。檔案由 256 KiB 改為 64 KiB，Python daemon 的 RX 視窗才放得下；分段改為 192 bytes，避開 prplOS console 約 505 字元的單行上限；時限改為 300 秒。另外檢查 `file pull` 的結果，以及傳檔期間每次狀態查詢都有回答。
  `rm-live-*` 的對端容器在設有 `SERIALWRAP_CLI_BUNDLE_DIR` 時掛入受測安裝包並使用它的 CLI，與 `rm-topo-*` 一致，不再要求映像內建 `serialwrap`。

## [0.5.4] - 2026-12-30

### Fixed
- console 一直印 log 時，`background` 命令的 prompt 若和下一行 log 黏在同一行，命令逾時且輸出停在完整行時不再送 Ctrl-C，session 維持 `READY`，可以繼續送命令。先前 session 會停在 `ATTACHED`，直到 console 安靜 3 秒或手動執行 `session recover`。
- 容器長跑可直接測正式安裝包：`scripts/docker/run-longrun.sh` 新增 `--bundle DIR`；測試 image 內建與主機 UID 相同的帳號、`/usr/bin/python3.12` 與 `serialwrap-minicom`，minicom 不再因缺帳號或缺包裝程式而反覆退出。長跑用假板的 log 間隔改為 5 秒，避免一次命令逾時就讓長跑失去負載。
- console 一直印 log 時的自動重探，若在送出前一刻才出現 bootloader 提示（例如 `=> `），不再送出 Enter，session 直接回報 `BOOTLOADER_STUCK`。先前這個 Enter 可能讓 bootloader 重複執行上一個命令。

## [0.5.3] - 2026-12-29

### 重點

0.5.3 讓 daemon 更小、更省，並新增 Windows COM 分享。

| 相對 0.5.2 | 0.5.2 | 0.5.3 | 改善 |
|---|---:|---:|---:|
| Linux daemon／CLI 執行檔 | 50.7／36.1 MB | 5.0／3.5 MB | 10.1×／10.2× |
| Windows daemon／CLI 執行檔 | 50.7／36.2 MB | 4.7／3.3 MB | 10.8×／10.9× |
| Linux 下載檔（`tar.gz`；新增 `tar.xz`） | 38.7 MB | 7.4 MB；4.5 MB | 5.2×；8.5× |
| Windows 安裝包 zip | 57.1 MB | 21.8 MB | 2.6× |
| daemon 私有記憶體（8 個 session） | 13.1 MB | 3.9 MB | 3.3× |
| 閒置 CPU（8 個 session，60 秒） | 743 ms | 23 ms | 31× |
| 接收 CPU（115200 baud，每 MB） | 4.86 s | 1.37 s | 3.5× |
| `session list`（8 個 session） | 12.7 ms | 0.74 ms | 17× |
| 查最新 50 筆 WAL（約 64 MiB） | 475 ms | 0.79 ms | 600× |
| 命令總時間 | 57.3 ms | 56.9 ms | 幾乎不變 |

原訂目標是體積、記憶體 10 倍，效率 100 倍；只有部分項目達到。全部數據、量測條件與未達項目見[完整說明](https://github.com/hamanpaul/serialwrap/blob/v0.5.3/docs/release-0.5.3.md)。

**新增**

- 用一行命令把 Windows 上的一個 COM 暫時分享給 WSL／Linux 使用者，結束即撤銷（`docs/share.md`）。
- 改 profile 不必重啟 daemon；`device release` 後，開著的 minicom 不會失效。
- 板子停在 bootloader 時不再誤判為 `READY`。

**升級前請注意**

- **帳密**：曾在 YAML 設帳密、又在該板離線時插過別塊板，帳密可能已送到那塊板上，請評估更換密碼。
- **WAL** 改為只有擁有者可讀；升級前的歸檔檔不會自動收緊。
- YAML 指定的板子離線時，不再由新板接手；換板請用 `session bind`。
- session 離開 `READY` 時，還沒開始的命令會以 `FLUSHED_BY_RECOVERY` 結束，請自行重送。
- Linux 需要主機的 `/usr/bin/python3.12`。

**尚未驗證**：分享功能經公開網路的實際連線，以及接上實體板子的分享。24 小時長跑在發布後進行。

---

### Highlights

0.5.3 makes the daemon smaller and lighter, and adds Windows COM port sharing. The table above compares it with 0.5.2: binaries about 10x smaller, private memory 3.3x lower with 8 sessions, idle CPU 31x lower, and recent WAL queries 600x faster. Total command time is almost unchanged. The original goals were 10x for size and memory and 100x for efficiency, and only some items reached them. See the [full notes](https://github.com/hamanpaul/serialwrap/blob/v0.5.3/docs/release-0.5.3.md) for all numbers, conditions, and misses.

**New**

- Share one Windows COM port with a WSL/Linux user using a single command; access is revoked when you stop (`docs/share.md`).
- Profile changes no longer need a daemon restart, and an open minicom survives `device release`.
- A board sitting in its bootloader is no longer reported as `READY`.

**Before you upgrade**

- **Credentials**: if you set credentials in YAML and ever plugged in a different board while the configured one was offline, they may have been sent to that board. Consider changing them.
- **The WAL** is now readable only by its owner. Archives from before the upgrade keep their old permissions.
- When a board named in YAML is offline, a new board no longer takes its place. Use `session bind` to swap boards.
- Commands that have not started when a session leaves `READY` end with `FLUSHED_BY_RECOVERY`; resend them.
- Linux needs `/usr/bin/python3.12` on the host.

**Not yet verified**: sharing over the public internet, and sharing with a physical board attached. The 24-hour soak test runs after the release.

<!-- release-page-end -->

### Added
- daemon 新增控制平面記錄（issue 171）：啟停、endpoint、取鎖、監管模式、session 狀態轉移與原因、quiet／reconfirm／bootloader 閘門進出、裝置出現與消失寫到 stderr 與 `<STATE_DIR>/serialwrapd.log`；DEBUG 另記每個 RPC 的 method、耗時、結果與 error_code、連線開關與 reprobe 排程。
  
  - **等級**：`SERIALWRAP_LOG_LEVEL`＝`ERROR`／`WARNING`（預設）／`INFO`／`DEBUG`，不分大小寫；無效值退回 `WARNING` 並只記一筆警告、不轉述原值。`serialwrap -v daemon start`（`-vv`）以 `INFO`（`DEBUG`）啟動 on-demand daemon；`-v` 對其他命令（含其觸發的自動啟動）與 `daemon restart` 仍只影響 CLI。
  - **記錄檔**：權限 0600，超過 4 MiB 改名為 `serialwrapd.log.1`、只留一代，取得實例鎖之前不輪替。寫檔由獨立執行緒處理，磁碟停住時 RPC、RX 與 session 事件不等待；寫入失敗或佇列滿不影響服務，stderr 只提示一次，約 5 秒後再試。on-demand 背景 daemon 的 stderr 丟棄，WARNING 以上改由記錄檔保留；systemd 模式的 stderr 仍進 journal。
  - **相容**：預設等級下 stderr 與改版前逐位元組相同，CLI 的 JSON 輸出不變。停用的等級不格式化也不配置；預設等級下 RX 熱路徑不多讀等級，RPC 每條連線只讀一次。
  - **隱私**：記錄不含帳密、命令內容、completion_regex、UART 資料與環境變數值（執行期路徑與生效的 endpoint 除外）；會轉述原值的後端、endpoint 與 YAML 解析錯誤，stderr 照舊，記錄檔只留變數或來源名稱與錯誤類別。
  - **啟動前失敗**：`serialwrap -v daemon start` 啟動的 daemon 若在就緒前結束（參數錯誤、allowlist 拒絕、狀態目錄建不出來），在錯誤行之後多印一行結束碼，並提示加上 `--foreground` 查看原因；預設輸出不變。
  - **CLI 連線失敗**：`-v` 時在錯誤行之後多印一行 endpoint（家目錄以 `~` 表示，TCP 為 `host:port`）、來源與 errno。
  - 契約 `contracts/daemon_logging.yaml` 前進到 revision 2，新增 `rust_records` 區段列出全部記錄。
- 新增 `serialwrap daemon reload`（RPC `daemon.reload`，issue 182）：改完 profile YAML 不必再重啟 daemon。
  
  - 整批讀取並驗證後一次套用；任何一個檔有誤或與現有裝置衝突時，全部保留舊設定並說明是哪個 COM、要改哪個檔（只列有關的檔）。
  - 重讀本身不送任何資料到板子，既有連線、lease、console、擷取與背景命令都不受影響。各 session 在下一次 `session clear` 或沒有連線時的 attach 才套用新設定。
  - 新增 target 只在板子還沒插上，而且裝置、COM 與 alias 都沒有被占用時接受。板子已經在線時，請用 session pin 加 `session clear` 套用，或重啟 daemon。
  - 有 session 正在自動偵測 profile 時會請你稍後重試，並列出是哪個 COM。
  - `daemon status` 多了設定的世代、載入時間與來源檔摘要。`config.yaml` 不在重讀範圍。
- 序列埠卡死（`TRANSPORT_STALL`）時可以主動通知，並新增明確的 USB 重置命令（issue 233）。
  
  - **通知**：Event Engine 多一種規則 `session_event`，可在 `transport_stall`、`transport_recovered` 時執行 handler。同一次卡死只通知一次，重探或重啟 daemon 不會重複，板子恢復送資料後才會再次通知。輸出量很大、規則比對來不及時，會丟棄較舊的輸出行，但不會丟掉這類通知。`serialwrap event test` 可以先預覽規則會不會命中，不會真的執行。
  - **重置**：`serialwrap device usb-reset --selector <COM> [--force]`（只支援 Linux）由 CLI 在同一次執行內核對裝置、寫入並等待重新出現，再分別回報裝置與 session 是否恢復。daemon 不會自行重置 USB。
  - **保護**：session 忙碌、有人正在使用、同一個 USB 裝置上還有其他序列埠，或另有程式開著該埠時，需要明確加 `--force`。無法確認裝置身分，或回應的不是本機的 `serialwrapd`（例如經隧道連到別台主機）時一律拒絕，`--force` 也不能略過。
  - **權限**：沒有寫入權限時不會嘗試提權，會印出完整的 `sudo` 命令供你執行。
  
  已知限制：最後一次核對到寫入之間（毫秒級）換板無法偵測。真實 USB 裝置的重新列舉尚未在實機驗證。
- WAL 查詢與 daemon 啟動不再把整個 WAL 讀進記憶體（issue 272）。對外結果與 0.5.2 相同，只多了下面第一項的兩個欄位。
  
  - **範圍模式的輪替欄位（BC-36，只適用 Rust）**：`log.tail_raw`、`log.tail_text` 帶 `from_seq` 時，回應在 `wal_file_exists` 之後多 `available_from_seq` 與 `rotated_out`，語意同 `wal.range`。`rotated_out:true` 表示 `from_seq` 之後有記錄已輪替到歸檔檔、這次沒有回傳。latest 模式不加這兩欄。
  - **最新 N 筆**：由檔尾往前分塊讀，湊滿 N 筆就停，讀取量不隨檔案大小成長。
  - **範圍查詢**：寫入端維護稀疏位移索引（上限 64 KiB），查詢由索引定位後循序讀，`limit` 滿就停。
  - **`available_from_seq`**：寫入端記住現行檔第一列；查詢時只讀第一列比對，不符才由檔頭掃描。
  - **daemon 啟動**：以固定大小緩衝串流掃描取得 seq 範圍，不建 JSON 物件；損壞列、seq 溢位、結尾半列的判斷與 0.5.2 相同。
  - **外部變動**：採用索引的範圍查詢會驗證檔案身分、長度、第一列、索引指到的那一列與尾端 64 bytes；檔案被外部刪除、改名、替換、截斷，或截斷後又長回時，放棄索引、從檔頭掃描，結果仍與 0.5.2 相同（下列兩種情形除外）。寫入端只沿用既有的路徑 `stat` 比對長度，每筆寫入的系統呼叫次數與 0.5.2 相同。
  - **不保證察覺的外部變動**：(1) 以同一個 inode 原地改寫中間的列，而長度、第一列、索引指到的列與尾端都不變；(2) 截斷後長回到恰好原長度、第一列與索引指到的列也相同，且下一次採用索引的範圍查詢之前又寫入了新記錄。這時範圍查詢可能漏掉被改寫的列，見 `docs/serialwrap-spec.md` 10.1。
  - **查詢期間持續寫入**：查詢開始時取得一次檔案長度，之後（含退回整檔掃描）都只讀到這個長度；讀檔期間不持有 WAL 寫入鎖，不延遲寫入。
  - `WalFs` 新增帶位移讀取的 `open_read`（POSIX 用 `pread`；Windows 用 `seek_read`，以讀、寫、刪除共用模式開檔）。
  - WAL 寫入格式、fsync 時機、輪替與自我修復（BC-01）不變。
- Windows 的 TCP console 可以依裝置固定 port（`config.yaml` 的 `windows.console_ports`，以實體 COM 為鍵），Tera Term 的連線設定不必每次重改（issue 280）。同一塊板重新 attach、clear、換 template 時 port 與連線都不變；改綁到另一塊板時照舊斷線，而且舊連線不會收到新板的任何輸出。指定的 port 綁不到時退回隨機 port，並在 `session list` 與 `doctor` 說明原因；設定有誤的那一筆不採用。沒有設定時行為不變。
- Windows daemon 可以依 USB 識別排除裝置（`config.yaml` 的 `windows.exclude_usb`：VID:PID、序號、位置），被排除的裝置完全不開埠、不建立 session，重插或換 COM 號後仍然有效；同一個 COM 號換成另一塊板時，下一次掃描就會重新辨識。`session list` 與 `doctor` 會顯示裝置的 USB 識別，方便和 `usbipd list` 對照；README 補上 Windows 與 WSL 之間交接裝置的步驟（issue 322）。沒有設定時行為不變。
- 新增 Windows 免安裝分享的一行 PowerShell（issue 414）。一行命令釘住腳本的 SHA-256，腳本再釘住安裝包、三支執行檔與 cloudflared 的固定版本位址和 SHA-256；全部在記憶體核對相符才寫入目前使用者專屬的工作目錄，執行期間由核對過的 handle 持有。摘要不符或下載中斷時不執行任何下載物，也不留半成品。結束後自動清掉執行檔；RX 紀錄還沒處置時先保留，以同一行的 `-Stop` 續做。腳本隨 0.5.3 起的 Release 以 `serialwrap-share-<版本>.ps1` 發布，Release 頁面附上可直接複製的命令。
- 發行 bundle 納入分享用執行檔（issue 414）：Windows 為 `serialwrap-share.exe`、Linux 為 `serialwrap-share-client`，放在 `versions/<版本>/bin/`，不連進兩支主執行檔。`release-manifest.json` 新增選用的 `components.share`，Windows 另記錄隧道程式 cloudflared 的固定版本、下載位址與 SHA-256；bundle 本身不含 cloudflared。授權清單涵蓋分享用執行檔的相依，發行檔沒附授權全文的套件改用已核對版本與摘要的補充檔。分享用執行檔另列體積，不計入主執行檔上限。
- 新增 WSL／Linux 的臨時分享 bench：以私有 pipe 啟動獨立連線 helper，支援 stdin 隱藏輸入、Unix socket 代理、benches 狀態、明確中斷、同一分享續連及 submit 結果未知保護。TLS／WebSocket 維持在 helper，固定 bench 的連線流程維持原狀。
- - `serialwrap share` 公布連線碼時多印一行替代用法：對方的主機有其他使用者時，請改執行 `serialwrap connect --code-stdin` 再貼上連線碼，連線碼就不會出現在行程參數。原本可直接貼上的一行不變（issue 414）。
  - `share --json` 新增 `connect_stdin_command` 與 `connection_code`，把指令與連線碼分開提供；既有欄位不變（issue 414）。
- 新增 Windows 分享端 `serialwrap share [COMx]`、`share stop` 與 `share status`（issue 414）。隔離 daemon 只開所選 COM；公開入口連回驗證通過後才印出一次性連線碼；本機 console 在整場分享中固定為同一個 `telnet://127.0.0.1` 入口。Ctrl+C、`share stop` 與到期都先撤銷授權再釋放 COM，RX 紀錄可用 `--keep-log` 保留或 `--discard-log` 丟棄。匯出位置不可在分享的工作目錄內，被拒絕時來源仍保留。supervisor 放在獨立的 `serialwrap-share`，主 CLI 只轉交參數；非 Windows 平台回 `SHARE_UNSUPPORTED`。
- 分享用的 daemon 只能看到並開啟所選的那一個 COM，其他 COM 一律不碰（issue 414）。
- 分享時選定的 COM 正被別的程式使用，會指出程式名稱與 pid（例如「持有者是 ttermpro.exe（pid 4242）」），放開後自動接手。只有作業系統的 handle 資訊證明該程式持有這個 COM 的裝置物件時才指名；權限不足、屬於別的使用者或系統服務、或五秒內查不完時仍顯示「持有者未知」。查詢以目前使用者的權限在用完即丟的行程進行，不影響對方，也不會卡住分享（issue 414）。
- 分享的視窗被強制關閉、檔案被其他程式占住或電腦重開機之後，再執行一次 `serialwrap share stop` 即可把殘留清乾淨（issue 414）。分享時會記下自己啟動的行程；補清只終止建立時間與映像路徑都相同的那一個，無法證明時不終止也不刪除，並指出是哪個行程或檔案。
- 沒有實機時，也能用容器假板對任一 0.5.2 以上的候選安裝包跑完全部 TestPilot 案例（目前 88 支）（issue 431、432；`serialwrap_regression`、`serialwrap_reliability` 皆在 testpilot-core 1.0 上執行）。
  
  - **入口**：`scripts/docker/run-testpilot.sh --bundle <安裝包>`，逐支列出通過、失敗、略過與環境不支援。映像以 digest 固定、不預裝 `serialwrap`；兩塊 PTY 假板跑真的 `busybox ash`，節流到 115200。容器沒有網路，資源名稱隨機並在結束後清理。
  - **不會把不完整的執行當成通過**：案例放錯分片、漏跑、重複、子步驟失敗、跑到別的版本、設定檔或安裝包缺少核對用的雜湊，一律整體失敗。防的是意外，不防刻意竄改子報告。
  - **案例修正**：假板改回真實的命令回顯；`p1-con-busy` 由 daemon 對 `interactive-open` 的回覆判定，不再自行解析 WAL 與提示字；`p1-ho-cycle` 先確認本次的 minicom 真的開著裝置才開始交接。
  - **輸出目錄**：只開放給擁有者與容器帳號。
  - 用法見 `docs/regression-plugin.md`「沒有實機時怎麼跑」。20 支需要實體設備的案例會標為環境不支援，不算通過。
- 將 `serialwrap_reliability` TestPilot plugin 遷移至 `testpilot-core` 1.0（SDK 2.0，issue 431，v0.5.3 裁決 N2～N5）。
  
  - 升級 `api_version` 與 `PLUGIN_API_VERSION` 至 `"2.0"`，相依改為 `testpilot-core>=1.0,<2.0`、`requires-python = ">=3.11"`。
  - 失敗分類改用 `testpilot.api.fail()`，空 category（含未捕捉例外）明確指定 `Inconclusive`；`execute_step()` 明確標示 `outcome="completed"`，確保實機案例刻意製造的逾時不轉成 `OutcomeUnknown`（N4）。
  - 移除 SDK 2.0 已廢止的 `report_formats()`、`capture_dut_firmware_version()`、報告 `meta.fw_ver`，以及 `testbed.yaml.example` 的 `run_backend`／`transport`。
  - 於 `prepare_run()` 事先排除缺能力案例（「環境不支援：<能力>」）與預設未解鎖破壞性案例（「未執行：破壞性未解鎖」），執行中 SKIP 維持非 0 結束碼（N2）；結束碼反映實際執行案例、全部被排除時回非 0（N5）；報告與 runner 強制檢查五類加總等於案例總數（N3）。
  - 同時修正 `5b177e9-2`（reliability 支援 `SW_RELIABILITY_TESTBED`，缺 `serialwrap_reliability` 區段時於碰觸 daemon 前拒跑）與 `5b177e9-3`（同時缺 `second_board` 與其他能力時，理由與 `reason_code` 取同一能力）。
- 將 `serialwrap_regression` TestPilot plugin 遷移至 `testpilot-core` 1.0（SDK 2.0，issue 432，v0.5.3 裁決 N1～N3、N5）。
  
  - 升級 `api_version` 至 `"2.0"`，相依改為 `testpilot-core>=1.0,<2.0`、`requires-python = ">=3.11"`。
  - 失敗分類改用 `testpilot.api.fail()`，`execute_step()` 明確標示 `outcome="completed"`；移除 SDK 2.0 已廢止的 `report_formats()`、`capture_dut_firmware_version()` 與報告 `meta.fw_ver`。
  - 實作 N1：預設全套執行於 `prepare_run()` 排除未解鎖破壞性案例並逐支列於「未執行：破壞性未解鎖」；以 `--case` 顯式點名未解鎖破壞性案例時拋出例外並放開 benchlock，絕不顯示通過。
  - 實作 N2／N3／N5：事先可判定缺能力案例於 `prepare_run()` 排除（「環境不支援：<能力>」），執行中 SKIP 維持非 0 結束碼；結束碼反映實際執行案例、全部被排除時回非 0；runner 與 reporter 強制核對五類加總等於案例總數並同步處理 teardown 中斷狀態。
  - 更新 `docs/regression-plugin.md` 的 1.0.0 升級與 `uv pip install` 安裝步驟、openspec 規格及單測基準。
- 案例處置表新增選填欄位 `daemonless: true`，標示該案本身不啟動任何 daemon，不再誤報缺少 daemon 身分。
- T6-2 前置：新增 L2／L3 的逐案比較、NA 紀錄判定與單側 FAIL 收集（T6-2 L2／L3 接線設計 §2.11，CP-1～CP-8）。
  
  - **新模組 `tools/stage3/l23_compare.py`**：`compare_cases` 讀兩側的 `testpilot/report.json`（L2）或 `realhw/report.json`（L3），沿用既有的 L2 逐案計分，輸出可直接交給合併判定。報告讀不到、不是 JSON 物件時該側判不完整，不拋例外。
  - **NA 紀錄**：比較器現在也讀 `regression`、`realhw` 的 run 目錄。缺紀錄、紀錄不合、處置規定不跑卻有結果、該跑的案出現紀錄，都讓該側判不完整；沒有凍結處置表時不接受任何 NA。讀不懂的紀錄檔不會被無聲略過。
  - **單側收集**：`collect_side_findings` 在本側中止時保住引擎報告中的 FAIL；只有 suite 狀態是 FAIL 的必要案例列為已核實，其餘列為未核實。`source_ref` 與比較器相同，執行器的去重鍵可合併。
  - `ab_verdict.compare_l2_reports` 新增選填參數 `not_applicable`；不傳時輸出與原本相同。L1.5 的差分輸出不變。
  - L2／L3 正式比較遇到報告裡有不在必要集合的案例時，該側判不完整；B 側這些案例的 FAIL 只列為未核實，不成為產品 FAIL。通用的 `compare_l2_reports` 預設行為不變。
- Stage 3 T6-2 前置：Linux L2／L3 的 A/B 實例改為完全隔離，並收緊 manifest 規則與板子就緒檢查。L1.5 與 Windows 的行為不變。
- Stage 3 L2／L3 接線：新增命令列、引擎收尾、殘留清點、執行前守門與本側 daemon 起停模組（T6-2）。
- A/B 執行器（`python3 -m tools.stage3 ab-run`）接上 Linux 的 L2 與 L3 硬體層，不再一律回「尚未交付」。
- 新增 0.5.3 量測台 `scripts/rust/bench_v053/`：可重跑的體積、效率與記憶體量測，並把「這個倍數能不能算數」一併判定。使用說明見 `docs/bench-v053.md`。
- 容器 TestPilot 驗證台新增 `--frontend plugin|standalone|both`（issue 431 最後一項驗收條件）：
  
  - 預設 `plugin`，既有命令列、容器行為與報告格式不變；`both` 與 `standalone` 只適用 `--suite realhw`，在同一個容器、同一組假板與設定下，先後以 plugin 與 `python3 -m realhw` 各跑一次 P0＋P1 非破壞性案例。
  - 兩次之間整組換新假板與 daemon、清空狀態並核對指紋與基準相同，做不到就不比對、整體 `FAIL`；彙整逐案 `verdict`／`category`／`reason_code`，不一致、少一案、多一案、重複列或受測 daemon 身分不同一律整體 `FAIL`，兩邊都是環境不支援算一致並列出數量；總報表新增「雙前端一致性」段。
  - 審查修正：standalone 結束碼須與逐列結果相符（JSON 全 PASS 但行程非零或被訊號終止不再放行）；起點重置以 plugin 同一個 `TMUX_TMPDIR` 掃 tmux 並再列舉確認、假板家目錄刪不乾淨即視為未恢復；`fcntl` 改為延遲匯入，Windows 可載入執行器的純邏輯。
- 安裝包附第三方授權清單：版本根的 `THIRD-PARTY-LICENSES.txt` 逐一列出執行檔靜態連結的 Rust 套件、版本、來源、校驗碼與授權全文（Linux 與 Windows 各一份）。清單由 `scripts/rust/third_party_licenses.py` 依 `Cargo.lock` 產生，建包時核對，與相依不符就中止。

### Changed
- 補充 OpenSpec 版本驗證方式、規格目的與既有互動 console scenario（issue 244）。
- 新增 issue 270 的 pytest-bdd Linux 試點：由既有 YAML 產生三個 feature，沿用原 runner、harness 與 wire/WAL 判定，加入同步檢查、能力 tags、固定測試相依與 CI 安裝；既有測試留待 1.0.0 之後評估轉換。試點在 Python 最佳化模式（`-O`）下仍保有判定，子行程不汙染外層證據檔，Python 3.10 另裝 `tomli`。
- 補齊背景工作在沒有 setsid 時的替代方式、WAL 輪替判讀及 stdout 混入 prompt 的排查，並同步 Windows 操作指南（issue 273）。
- issue 326 登入等待調查：以逐實例交握固定 RX 副本、判定、清空喚醒與進入時鐘等待之間的順序，檢查登入、regex、shutdown 等待及 FakeClock 的通知保留；另以原始 Recover 情境固定 raw RX 與文字發布分開喚醒兩次的順序。鉤子僅存在於 `test-fakes`，未變更登入判定或產品等待行為；原始偶發卡住尚未重現，不能視為已修復。
- - `docs/share-uart.md` 新增 A1～A9 驗收對照：分開列出 Linux 已執行、原生 Windows 已執行，以及仍未驗、需要實機環境的項目。
  - `regression/` 登記五支需要實機的分享案例（`f10-share-*`），以 testbed 的 `share_bench` 啟用；沒有對應環境時歸「環境不支援」，不算通過。
- 新增一頁式的[分享一條 UART](docs/share.md)（issue 414）：怎麼分享、連線、停止與補清，受邀者能做什麼，以及連線碼、公網加密、本機 telnet 入口與 RX 紀錄的安全須知。
- CI 對 Rust daemon 的黑箱契約測試補跑原本沒有執行的 89 支，並加上守門，測試不會再悄悄從 CI 消失。
  
  - **補跑**：`rust-linux-blackbox` 原本只選 `core_portable` 或 `posix_only`，76 支 `cap_posix_pty`、10 支只標資源的 `test_state_file_compat.py` 與 3 支沒有標記的管理面測試因此從未執行。選取改成「排除 Windows 專用」，漏掛標記的測試預設會執行。
  - **排除清單**：不執行的 40 支逐支列在 `scripts/ci/blackbox_excluded.json` 並附理由；匯總核對實際排除集合與清單完全相同，多一支少一支都失敗，執行時被 skip 也失敗。
  - **ignored 清單**：被標成 `#[ignore]` 的 cargo 測試，`cargo test` 照樣回報成功。已登記在 L1 鎖的節點原本就由 `tests/test_l1_judge.py` 擋下；尚未登記的測試沒有任何檢查。現在 ignored 的 54 支逐支列在 `scripts/ci/cargo_ignored.json` 並附理由，`cargo_coverage.py` 核對實際結果與清單完全相同。
- `rust-linux` 由單一 job（約 85 分鐘）拆成平行的 job，每個約 25 分鐘；`rust-linux` 沿用原名作匯總，任何一個 job 失敗、取消或涵蓋不齊都判失敗。
  
  - `rust-linux-cargo`：架構邊界、`cargo check`、`cargo test`、Rust 相關 pytest、Stage 1A 委派回歸與 L1.5 smoke。`cargo test` 命令不變、不拆；跑完後由 `scripts/ci/cargo_coverage.py` 以各執行檔的 `--list` 核對每支測試恰好執行一次。
  - `rust-linux-blackbox`：黑箱契約 harness（原本約 61 分鐘）分 3 批，沿用 `scripts/ci/shard_tests.py` 的分批與核對。診斷 artifact 改為每批一個（`rust-linux-blackbox-diagnostics-<批號>`）與 `rust-linux-stage1a-diagnostics`。
  - `pytest-shard` 由 9 批改為 8 批，讓一張 PR 的長 job 總數維持在 20 個並行名額內。
  - 同一 PR 的新推送會取消較舊的一輪 CI（`tests.yml`、`rust.yml` 逐 job，`architecture-html.yml`、`package.yml`、`policy-check.yml` 在 workflow 層級），不再占用並行名額；push、tag、手動觸發、排程與 `release.yml` 都不會被取消，自架 COM 測試也不受影響。
- CI 的整套 pytest 改成分批平行執行，單次測試的牆鐘時間由約 4 小時降到約 35 分鐘；每支收集到的測試仍在每種環境恰好執行一次，由同名匯總 job 逐支核對。
- 登記兩項只適用 Rust（0.5.0 起）的行為差異，產品行為不變。來源是 Stage 3 N-01 比對與擁有者 2026-12-22 的裁決。
  
  - **BC-43**：session 狀態欄位比 Python 0.4.x 多給資訊。`last_tx_at`／`last_tx_age_s` 在任何送出都更新（含登入探測、human 打字、救援鍵），`last_probe_at` 在 attach 收尾、登入與重探結果、reboot 恢復與 self-test 實際探測時更新；`ATTACHING` 期間開埠後就公開 `attached_real_path`、`vtty`、`console_count`、`console_endpoint`、`rx_*`，但 `console-attach` 仍拒絕。
  - **BC-44**：`command.submit` 在入列前被拒（太長、含換行、佇列滿）時，回應另附 `session`；`error_code`、提示與 CLI 結束碼不變。
  - spec 與兩份 SKILL 補上「怎麼判斷板子沒反應」：看 `last_rx_age_s`，不要看 `idle_for_ms`。
- 0.5.3 執行檔體積第一段（v053 裁決「執行檔體積」S1～S4）：縮小名稱表、移除 regex 的 Unicode 屬性表，發布執行檔改為剝除符號並另行上傳符號檔。
  
  - **S1 名稱表**：`\N{名稱}` 仍然支援，解析結果與現行名稱表逐筆相同。CJK 統一表意文字與韓文音節改用規則計算；其餘 35,296 個名稱改為逐塊壓縮的精確資料（約 169 KB），不存在的名稱一律拒絕（見 regex 修正條目）。`unicode_names.tsv` 只作產生來源與測試對照，不再嵌入執行檔；產生器為 `scripts/rust/goldens/gen_pyre_names.py`。
  - **S2 regex 特徵**：`fancy-regex`、`regex-automata` 不再帶 Unicode 屬性表。Python 的 `\w \d \s \b` 與 IGNORECASE 照舊由 pyre 展開成明確範圍，相容性語料結果不變。YAML `!!timestamp` 的內部樣式改用 `[0-9]`，與 PyYAML 一致：含非 ASCII 數字的時間戳現在回報格式錯誤，而不是年份錯誤。
  - **S3 符號另存**：`mkbundle.sh --release-bundle` 與 `mkbundle-windows.ps1` 在計算程式碼指紋之前用 `objcopy` 拆出符號檔並剝除執行檔。Linux 以 GNU build-id 配對，並寫入 `.gnu_debuglink`；Windows（PE 無 build-id）在剝除後的執行檔寫入 `.gnu_debuglink`（`.debug` 的檔名與 CRC32），驗證時以它確認同一次建置，`SYMBOLS.json` 另記 SHA-256。執行檔與符號檔必須是該平台的格式，跨平台或另一次建置的符號檔一律拒收。符號檔不放進安裝包，另以 `serialwrap-<版本>-linux-x86_64-debug.tar.gz`、`serialwrap-<版本>-windows-x86_64-debug.zip` 上傳，並寫進外層 `SHA256SUMS`。tag 建置、RC（`publish_rc_assets.sh`）、RC 轉正式版（promote）與 Windows `workflow_dispatch` 補傳都會產生並上傳符號資產；RC 與 promote 共用 `release_assets.py` 的同一份資產白名單，新增 `verify-symbols` 檢查配對。
  - **S4**：`panic` 維持 `unwind`，`[profile.release]` 的 `opt-level`、`lto`、`panic` 都沒有改。
- 判斷 console 有沒有外部程式（minicom 等）開著，改成有事件才掃描（0.5.3 效率計畫 C1）。0.5.0～0.5.2 的 Rust daemon 每次判斷都走訪全機 `/proc/*/fd`（約 600 個行程時一次約 30 ms）：閒置時每個 session 每 3 秒一次，`session.list` 與 `health.status` 又對每個 session 各掃一次。
  
  - **判定不變**：誰持有、有幾個，仍由原本的掃描決定。Linux 以 inotify 監看 daemon 自己建立的 vtty，事件只回答「上次掃描之後有沒有人開過或關過」。沒有事件就沿用上次結果；有事件就當下掃一次，100 ms 後再掃一次才算穩定。掃描期間不持鎖，建立 PTY、移除監看與其他查詢不必等這次掃描。
  - **事件不可靠時退回每次都掃**：inotify 建立失敗、佇列溢位、監看被非預期移除、讀取失敗，以及沒有 inotify 的平台。退回與恢復各記一行 WARNING。沒有事件時仍保底掃描：上次結果中有 daemon 監看的 vtty 有人開著時每 60 秒一次，否則每 600 秒一次（全 daemon 共用一個開關，合計不隨 session 數增加；有持有者時等於每 60 秒多一次約 30～50 ms 的全機掃描，0.5.2 是每個 session 每 3 秒一次）。保底結果與事件推得的狀態不同時記一行 WARNING，同一次差異只記一次，持有者沒有變化時不記。
  - **一次請求最多走訪 `/proc` 兩次，不隨 session 數增加**：`session.list` 每次請求的 console 持有者掃描最多一次，所有 session 共用同一份結果。`health.status`（`daemon status`）每次請求的持有者掃描最多一次（穩態命中快取）、serialwrapd 行程列舉最多一次，合計最多兩次；1、4、8 個 session 的次數相同。0.5.2 在 8 個 session 時約 17 次（持有者掃描 8 次、列舉 1 次、每個 tty 的 multi-open 檢查各再列舉一次）。
  - **只有 daemon 掛事件開關**：開關由 `serialwrapd` 的組裝點注入，`serialwrap` CLI 不連結這段程式，CLI 的持有者查詢照舊每次都掃。
  - **已知限制**：IN_CLOSE 在核心放掉最後一個 file 參照時才送出。(1) 多執行緒程式在另一條執行緒卡在 `read()` 時關閉 vtty，fd 立刻從 `/proc` 消失，關閉事件要等那個 `read` 返回（UART 有資料進來）才送出，這段期間仍算有人開著；0.5.2 在 3 秒內看到已關閉，本版要等到有 RX，或最長約 60 秒的保底（再加最多一個 3 秒的 hub 週期）；這是與 0.5.2 仍有的差異。minicom、picocom、screen、tio 是單執行緒，不受影響。(2) 以 SCM_RIGHTS 把 vtty 的 fd 傳給別的行程時，傳遞途中沒有行程持有、接收端取得時也沒有開啟事件；途中剛好有別的事件觸發掃描時，會記成沒有人持有，直到下一個事件或保底掃描（此時已記成沒有持有者，保底為 600 秒）。
  - 錯誤碼、JSON 欄位、WAL 不變。Windows（TCP console、com0com）不受影響。
  - **體積**（ff19ef75，release、`strip` 後，對 main dded13da 同法建置）：daemon 6,081,120 bytes，多 16,912 bytes；CLI 3,611,480 bytes，少 208 bytes（`nm` 查無 ScanGate、inotify 符號，只有 trait 預設方法 `scan_gate_stats`，回 `None`）。
  
  **量測**（2026-12-25 23:01～23:51；release、剝符號；本分支 022e3dc0、main dded13da、0.5.2 三方交錯，逐輪對調先後；依編排者裁決，load ≤ 10 的輪次採計，量測期間 load 5～10、行程數 588～619。倍數為逐輪配對比值的中位數。有效輪少於 5 輪的列標為**初步**，正式數字由編排者在發布前的安靜時段以最終版本統一重量。之後的修正只動鎖內的時間戳讀取、保底比對前多讀一次事件、daemon 端的組裝與有持有者時的 60 秒保底，未重量時間類數字。表中閒置情境沒有 console 也沒有持有者，60 秒保底不會觸發）：
  
  | 項目 | 有效輪 | 本分支 | main dded13da | 0.5.2 | 本分支／main |
  |---|---|---|---|---|---|
  | 閒置 1 session：CPU（ms／60 s） | 3（初步） | 426 | 1,076 | 1,064 | 0.394 |
  | 閒置 1 session：user-space 指令數（／60 s） | 3（初步） | 2,891 萬 | 4.72 億 | 4.21 億 | 0.061 |
  | 閒置 8 session：CPU（ms／60 s） | 2（初步） | 856 | 7,445 | 6,169 | 0.115 |
  | 閒置 8 session：user-space 指令數（／60 s） | 2（初步） | 6,919 萬 | 37.4 億 | 33.6 億 | 0.019 |
  | 閒置喚醒（次／s，1／8 session） | 3／2（初步） | 184.6／396.8 | 184.6／399.6 | 184.6／397.1 | 1.000／0.993 |
  | `session.list` p50（ms，1 session） | 4（初步） | 0.256 | 29.9 | 30.3 | 0.009 |
  | `session.list` p50／p99（ms，8 session） | 1（初步） | 1.32／1.84 | 249／322 | 238／263 | 0.005／0.006 |
  | `session.list` 每次指令數（8 session） | 1（初步） | 191 萬 | 1.86 億 | 1.66 億 | 0.010 |
  | 開關 vtty 後第一筆 `session.list`（ms，8 session） | 1（初步） | 31.5 | 244 | 232 | 0.129 |
  | `daemon status` p50（ms，1／8 session） | 4／1（初步） | 8.6／10.8 | 48.2／305 | 47.3／323 | 0.180／0.035 |
  | 8 session 到 READY（ms） | 4（初步） | 119 | 505 | 497 | 0.237 |
  | 守門：1 session 到 READY（ms） | 5 | 80.2 | 84.1 | 76.9 | 0.933（0.874～1.104） |
  | 守門：RPC ping p50（µs） | 4（初步） | 134.0 | 134.9 | 132.7 | 0.999（0.944～1.055） |
  | 守門：console 回顯 p50（ms） | 4（初步） | 0.656 | 0.653 | 0.672 | 0.998（0.953～1.097） |
  
  - 4 session 的 `session.list` 是在前一版 bdf4a17c 量的（2 輪，初步；穩態查詢路徑與 022e3dc0 相同）：p50／p99 為 0.769／0.977 ms，main 為 123／135 ms，0.5.2 為 119／131 ms。
  - 守門三列的中位數在 1.05 倍內，但單輪上限分別為 1.104、1.055、1.097，超過 1.05；量測時 load 5～10，超過 brief 的 4。
  - 閒置 0、4 session 與 8 session 的 `health.status` p50 本次沒有量。時間類數字在負載下分散，正式數字待發布前的安靜時段重量。
  - 量測期間各方 daemon.err 都沒有出現事件開關退回或保底不一致的 WARNING。
- - 命令輸出及 WAL mirror 的文字清理改為位元組區段處理；不需轉換時可借用原文，維持既有 UTF-8、ANSI、CR、退格及控制字元語意。新增 100,000 組逐批隨機對打、配置次數及 Python golden 防線（計畫 C3）。
- - prompt 候選分類器沿用區塊清理的借用結果，避免對無須清理的命令輸出配置整段副本；新增直接監測正式分類器的 T2 配置回歸，維持既有分類與秘密遮罩判定（計畫 C3）。
- 降低背景擷取結案並讀回之後常駐的記憶體：
  
  - 讀回大量擷取內容（一條連線累積 256 KiB 以上）後，在讀完或連線結束、回應已寫出並釋放時，把配置器留著的空頁還給系統。沿用既有的落地檔寫入執行緒；它不在時由該連線的執行緒整理，不新增執行緒或定時工作。
  - 組裝 RPC 回應時搬移內容，不再把整份回應多複製一次。
  
  保留份數、內容、分頁位置與丟棄計數不變。
- - sw-cli 清空子行程環境的測試只在量測時傳遞 `LLVM_PROFILE_FILE`，讓既有六次 CLI 呼叫的覆蓋率計數進入指定池；產品啟動行為與環境隔離斷言不變。
- 命令完成判定不再依輸出長度建立逐字元位置表。先前 16 KB 的輸出，每個命令要為折行表、回顯比對表與多份字元陣列配置約 4.4 MB 暫存，每張都超過配置器的 mmap 分界，於是反覆映射、缺頁再解除。現在：
  
  - 折行標記只記出現的位置；第一行就是完整命令回顯時直接比對，不為其餘輸出建立索引。
  - 尾行 prompt 的判斷只取最後一行，判定過程共用同一份清理後文字，只在交出結果時複製一次。
  - 取較早一批發布的內容時，只複製到該批為止的文字。
  
  命令輸出、判定方法與 prompt 學習結果不變。
- 補上 sw-core 約 600 行未測路徑（保管權交接、停止回收、別名與綁定、登入結果收尾、持久化失敗回覆），並移除已被前置條件涵蓋、不可能執行到的分支；正式版行為不變。
- 補齊 CLI 的 `setup` 更新與回滾、交接、profile 遷移及其餘命令的測試。不改產品碼。
- 補齊 Rust 測試覆蓋率，並讓 CI 在 Windows 量測覆蓋率；規則與結果見 `docs/rust-coverage-v053.md`。不改產品碼。
- 新增覆蓋率量測工具、豁免檢查器與 CI（`scripts/rust/coverage_v053/`、`docs/rust-coverage-v053.md`）。不改產品碼。
- 每個 session 的固定記憶體配置縮小（0.5.3 記憶體計畫 D1）。佇列容量、優先序、先後順序、滿載行為與所有 RPC 回應都不變。
  
  - control、safety 與 TX 工作佇列的每一格只放一個指標，內容另外配置、取出即釋放（M1）。每格由完整的事件內容縮成 16 bytes：容量 256 的 control、safety 佇列各由 201,344 bytes 降為 4,736 bytes，TX 工作佇列由 23,680 bytes 降為 1,664 bytes（heap 追蹤）。
  - `deferred_control` 與資料佇列改為用到才配置，上限照舊；一陣大量輸入過後，多出的容量在取完後還回去（M2）。修正前每個 session 建立時就先配置好容量 1024 的資料佇列與預留 256 格的 `deferred_control`；heap 追蹤中建立 session 的呼叫點由 308,464 bytes 降為 25,320 bytes（差額約 283 KB，未逐筆拆分）。
  - 事件處理執行緒改為有事件時才建立，上限仍為 8；沒有事件規則時一條也不建，閒置 60 秒的執行緒會收回（M4）。60 秒遠長於事件之間的一般間隔，連續事件會沿用同一條執行緒；第一個事件額外延遲約 50 µs（單元測試 20 次的中位數）。建立執行緒失敗時，該事件記為 `fire_failed`，原因為 `can't start new thread`，並釋放名額，daemon 不會中止。
  - 命令紀錄改用固定欄位的結構保存，只在回應時組成字典（M3）。1,000 筆命令後，保留的每筆紀錄由約 4,068 bytes 降為約 579 bytes（單元測試以計數配置器量測，daemon 層的 1,000 筆命令列這次沒量到）；`command.get` 等回應與修正前逐位元組相同。
  
  1 個 READY session 相對 0 個 session 多出的存活配置（heap 追蹤，release；兩邊各 3 次，其中 2 次完全相同、另 1 次少 96 bytes，下列取相同的 2 次；2026-12-25 21:09～21:11 量，當時 load 7.7～9.1；配置筆數與 bytes 不受負載影響）：由 879,634 bytes 降為 184,018 bytes。其中 100,185 bytes 是已編譯的 regex 與其比對快取，179 bytes 是 RX 視窗內容；扣除兩者後還剩 83,654 bytes，未達 60 KB 的目標。剩下的主要是建立 session 呼叫點的 30 筆配置（25,320 bytes，未拆細）、TX writer 的 settle 佇列（約 4.7 KB）、control／safety／TX 工作佇列（約 11 KB）與 human console hub 的緩衝（約 7.7 KB）。
  
  daemon 剝除符號後增加 2,456 bytes。
  
  量測台（`python3 -m scripts.rust.bench_v053`，release、剝符號，與 main dded13da 逐輪交錯、逐輪對調先後，各 6 輪，2026-12-25 22:07～23:27）。全程主機 load 都在 4 以上（4.9～35.6），依計畫條件全部作廢；下列依編排者同日的量測條件（load ≤10 的輪次可用；記憶體列直接採用）列出，正式數字待安靜時段重量：
  
  | 項目 | main dded13da | 本版 | 說明 |
  |---|---:|---:|---|
  | 匿名記憶體，0 session | 1,148 KB | 988 KB | 6 輪中位數；各輪 984～988 KB |
  | 匿名記憶體，1 READY | 2,642 KB | 2,100 KB | 6 輪中位數，6 輪 load 皆 ≤10 |
  | RSS，0 session | 7,154 KB | 7,090 KB | 6 輪中位數 |
  | RSS，1 READY | 9,738 KB | 9,104 KB | 6 輪中位數 |
  | 守門：全速 RX CPU | — | 候選／基準 1.028 | load ≤10 的 4 輪配對比值中位數，範圍 1.006～1.061 |
  | 守門：大輸出命令 CPU | — | 候選／基準 0.983 | load ≤10 的 4 輪，範圍 0.935～1.072 |
  | 守門：16 KB 命令 CPU | — | 候選／基準 0.968 | load ≤10 的只有 2 輪，範圍 0.957～0.978 |
  
  匿名記憶體的 1 READY − 0 session 由約 1,494 KB 降為約 1,112 KB；heap 存活配置省下的約 700 KB 只有約 380 KB 反映在匿名記憶體，差距的來源這次沒有拆分（可能是執行緒的 glibc arena 與堆疊，未量證）。調查報告第 2 節的 0.5.2 數字（量法不同，只作對照）：0 session 匿名 956 KB、RSS 8,252 KB；1 READY 匿名 2,580 KB、RSS 11,472 KB。4／8 READY、1,000 筆命令後、RX 100 MB 後、RPC ping、console 回顯與啟動時間這次沒有量到。
- background 命令的擷取內容與完成命令的大輸出改放磁碟（0.5.3 記憶體計畫 D2）。`command.result_tail`、`command.get` 的回應與修正前逐位元組相同：cursor、`dropped_chunks`、`lost`、上限、截斷、多位元組字元與換行全部不變，只換存放位置。
  
  - 落地檔放在 `<state_dir>/spool/`（預設 `~/.local/state/serialwrap/spool/`，不放 `/run`、`/tmp`；WAL 目錄改放別處時跟著放在 `<wal_dir>/spool/`），目錄 0700、檔案 0600（Windows 的落地檔建立當下即只有擁有者可讀，不繼承父目錄的 ACL），檔名 `swsp-<實例>-<c|o><序號>.spool`。目錄已存在而權限較寬時收緊為 0700。目錄本身是符號連結、不是目錄或不屬於本人時拒用，全部留在記憶體。所有操作都相對於開啟後的目錄 handle，不跟隨符號連結，建檔一律 `O_EXCL`。
  - capture 的每段 RX 依約 1 MiB 一個檔寫出，記憶體只留每段的檔案、位置、bytes 與字元數（每段 32 bytes）、計數與尚未寫出的段。完成命令的 `stdout` 超過 1024 bytes（UTF-8）才落地，小輸出照舊放記憶體。
  - 門檻依據：落地紀錄每筆固定留 146 bytes，與輸出大小無關（`v053_spool_mem` 以計數配置器量測 1,025～100,000 bytes 各 512 筆）。1024 bytes 時記憶體省 86%。門檻再低，省下的不到 1 KB，每筆命令卻要多一次建檔、寫入與刪檔。
  - 寫入只在一條寫入執行緒上做，有工作才建立，閒置 10 秒收回。RX 與 session actor 只把內容放進記憶體並排工作。慢磁碟時來不及寫的內容留在記憶體，仍受原本的上限約束（注入每次寫入停 1 秒：RX 不漏，另一個 session 不受影響）。
  - 寫不進磁碟（磁碟滿、目錄不可寫、寫到一半失敗）時，該份擷取之後全留記憶體，上限不變，已寫出的部分照舊從檔案讀，每份擷取只記一次 WARNING。讀取失敗時 `command.result_tail`／`command.get` 回 RPC 例外（`EXCEPTION`），不回空內容。
  - 擷取或命令紀錄被淘汰、session 結束時刪除對應的檔；daemon 停止時全部刪除；被強制終止留下的檔由下次啟動清掉。`wal reset` 與 `session clear` 不刪，和修正前一樣，擷取照舊讀得到。清理只刪專用目錄內名稱完全符合、屬於本人的一般檔案。共用同一個 state 目錄的第二個 daemon 拿不到目錄鎖，全部留在記憶體，也不碰目錄內的檔。daemon 停止時清完落地檔即交出目錄鎖（不等行程結束），交出後不再建立、刪除或列出目錄內的檔。下一次啟動的是不含落地檔的舊版（0.5.2 以前或 Python）或改用別的 state 目錄時，被強制終止留下的檔不會自動清掉。
  - 內容搬到檔案後釋放的記憶體，glibc 通常留在 arena 內。寫入執行緒在兩個時點以 `malloc_trim(0)` 還給系統：佇列清空且搬出至少 1 MiB 時（兩次至少隔 1 秒），以及閒置收回前。A/B 各 3 輪中位數：1 份擷取 6,716 → 5,396 KB，5 份 8,488 → 7,016 KB，512 筆 4 KB 輸出 4,276 → 3,540 KB。
  - 儲存機制（寫入執行緒、段索引、命令輸出）放在 `sw_pal::spool`，sw-core 重新匯出。原因：sw-core 的 release 為熱路徑調成 opt-level 2，這段不是熱路徑，在 sw-pal（opt-level z）編譯，daemon 增量由 49,888 bytes 降到 37,000 bytes。
  
  daemon 剝符號後增加 37,000 bytes，**超過 25 KB 的守門**，經編排者裁決接受；CLI 增加 40 bytes（以上為 4c47bd59 的建置）。測試專用的方法與分支改為只在 test-fakes 下編譯之後的體積尚未重量（由整合時的 release 建置量測）。
  
  CPU 守門（`bench_v053 rx --only rx_full`；0602d2b8 與本版各 5 輪交錯，2026-12-26 04:05～04:28；受測本版為 4c47bd59 的 release 建置，之後的 commit 只動測試用計數、孤兒行判斷與停止時交出目錄鎖，不在 RX 與大輸出的路徑上）。CPU ms／MB，5 輪中位數（範圍）：
  
  | 項目 | 0602d2b8 | 本版 | 本版／0602d2b8（中位數） | 逐輪比 |
  |---|---:|---:|---:|---:|
  | 全速 RX（20 MB） | 78.98（75.19～81.31） | 76.86（75.45～79.72） | 0.973 | 0.933～1.018 |
  | 大輸出命令（前景 `cat`，4 MB） | 123.71（111.10～126.56） | 115.15（108.18～119.93） | 0.931 | 0.874～1.037 |
  
  - 兩項都在 1.05 倍以內，每一輪也都在 1.05 倍以內。
  - load 5.2～10.4，超過 10 的只有基準第 2 輪（10.4）；量測期間同機另有編譯。量測台自己的 load 上限是 4，報告因此判 INVALID（大輸出命令另因基準各輪差距 12.5% 超過 10%），這裡依「load ≤10 可用」照實列出原始輪次。
  
  量測（release、剝符號；0.5.2、0602d2b8 與本版逐輪交錯、逐輪輪轉並交替反轉先後，各 5 輪；PTY 假板，`cat 10000000` 以 background 模式執行，等擷取結束；最後一筆工作後 15 秒取樣，此時寫入執行緒已閒置收回；2026-12-26 02:30～03:14。load 4.9～33.9，超過 10 的只有最後一輪 rx50 的 3 格；記憶體列依 D1 的前例照用）。匿名記憶體，5 輪中位數（範圍）：
  
  | 項目 | 0.5.2 | 0602d2b8 | 本版 |
  |---|---:|---:|---:|
  | 1 份滿載擷取（10 MB RX） | 12,104 KB | 10,976 KB | 5,936 KB（5,200～6,072） |
  | 5 份滿載擷取（50 MB RX） | 29,440 KB | 29,296 KB | 7,096 KB（6,876～7,232） |
  | 512 筆 4 KB 輸出 | 9,580 KB | 6,300 KB | 3,520 KB（3,492～3,600） |
  | 512 筆 100 KB 輸出 | 58,500 KB | 55,296 KB | 5,068 KB（4,628～5,216） |
  | 對照：50 MB RX、沒有擷取 | 4,880 KB | 4,292 KB | 4,376 KB（4,144～4,948） |
  
  RSS（同一取樣，中位數）：1 份擷取 20,796／18,168／13,200 KB，5 份 38,144／36,388／14,308 KB，512 筆 4 KB 18,220／13,392／10,764 KB，512 筆 100 KB 67,072／62,432／12,296 KB（0.5.2／0602d2b8／本版）。
  
  - 512 筆 4 KB 輸出：比 0.5.2 少 63%，達「至少少一半」的目標。
  - 5 份滿載擷取：**未達 ≤2,970 KB（0.5.2 的十分之一）的目標**，為 0.5.2 的 24%。
    - 同樣灌 50 MB RX、但沒有擷取時，三個版本都留下 4.3～4.9 MB，已超過目標。這部分是 RX 路徑在灌入期間的暫存（峰值 RSS 約 11 MB）事後沒有還給系統，不屬於擷取內容，本項沒有處理。
    - 本版 5 份擷取比對照多 2.7 MB，修正前多 25.0 MB；多出的部分推測是灌入期間擷取的段暫存在記憶體造成的碎片（峰值 RSS 約 20 MB），未量證。
- 加快診斷與狀態查詢：
  
  - `doctor` 約由 85 ms 降到 33 ms（參考值）：Python 與 PyYAML 只啟動一次直譯器檢查，並和其他檢查同時進行；輸出順序、內容與逾時不變，其中一項失敗、中斷或逾時不影響其他結果。
  - 安裝包附上 PyYAML 的編譯檔，內容可重現並列入 `SHA256SUMS`。
  - `health.status` 與 `daemon status` 每次查詢只掃描一次行程，8 個 session 時約快一倍；每次仍重新掃描，不沿用舊結果。
- 閒置時不再定時輪詢：session 管理、回收、事件比對、裝置送達與 ttyMCU 端點改成有事件、停止通知或真正到期才醒。沒有板子時每秒喚醒由約 100 次降到 22 次，一塊板子時由約 175 次降到 53 次（參考值）。各項期限、重試間隔與停止時限不變。
  
  正式版另留 30 秒一次的保底檢查：醒來發現有工作就照常處理，只記一行 DEBUG；`health.status` 沒有新增欄位。RPC 連線、session 執行緒、裝置監看、接收執行緒與 console 的輪詢由後續變更處理。
- daemon 閒置時不再定時醒來輪詢：RPC 接受連線與保持開啟的連線改為有資料或停止通知才醒，Linux 的裝置偵測改用 inotify，插拔時立即掃描（50 ms 內的連續變動合併成一次），沒有變動時每 30 秒保底掃描一次；監看失敗時自動退回每秒掃描並記一次 WARNING。連線數或檔案描述元用盡時保留等待中的連線，不再丟棄已接受的請求。
- 板子接著但沒有動靜時，daemon 幾乎不再醒來：
  
  - 每多接一塊板子，每秒喚醒由約 12 次降到 1 次以下（參考值）。接收資料、console、登入重探、背景擷取與命令等待都改成有資料、有人操作或真正到期才醒，另留 30 秒一次的保底檢查。
  - 沒有開著 console 時不再每 3 秒掃描。minicom、picocom、screen、tio 關閉後的偵測時間不變；多執行緒的終端程式最長可能約 60 秒才被發現（BC-48）。
  - Linux 只在序列裝置的路徑變動時重掃，`/tmp` 之類的其他檔案變動不再觸發。
  - 首次自動重新探測不會再多等近一秒；交接取消後，被暫停的期限會立即恢復。
  - 命令期限、靜置判定、密碼遮罩與擷取內容的規則不變。
- 發布執行檔改用 fat LTO、分 crate 最佳化等級、ICF 與 RELR 連結，並讓同一 commit 的正式建置逐位元組可重現；`panic` 維持 `unwind`。設定與量測見 `docs/rust-link-size.md`。
- 降低 daemon 的常駐記憶體（Linux）：
  
  - 私有記憶體明顯減少，正式量測見 `docs/release-0.5.3.md`。
  - 做法：執行緒共用較少的記憶體區、背景擷取結束後歸還索引與空頁，命令執行期間保留少量頁面重複使用。沒有新增執行緒或定時工作。
  - 大型擷取結束時的整理移到放行接收之後，不會擋住下一筆 UART 讀取。
  - 命令輸出、游標與保留數量的規則不變。
- 補上 Windows 平台層約 400 行未測路徑（序列讀寫與取消、登錄讀寫、子行程終止、RPC 連線、檔案操作、console 多工），每項都核對結果。兩個平台合計覆蓋率 95.39%，每個模組都在 90% 以上，達成 0.5.3 的目標；之後低於 95%／90% 會被擋下。產品行為不變。
- 補強 sw-proto 的 YAML、Python 相容語意、設定轉型、release manifest 安全檢查與 session 錯誤字串測試，保留 Python 3.12／PyYAML 6.0.3 產生的輸入與期望值。
- 0.5.3 測試決定性：Python 測試不再用短的實時上限等另一條執行緒。只改測試與測試替身，產品行為不變。
  
  - 新增 `tests/wait_limits.py`：`EVENT_WAIT_S`（30 秒，外層安全網）、`GATE_HOLD_S`（300 秒，內層閘門）、`join_or_fail`、`join_reprobe_or_fail`、`wait_until`。機器忙時另一條執行緒一兩秒內排不到，不再被誤判成產品錯誤。
  - 內層閘門（替身扣住、等主測試放行）一律長於外層等待，避免內層先逾時讓流程改走另一條路。
  - 被外層等待包住的產品期限（drain、reboot recovery）在相關案例中一併拉長，只留直接路徑能讓斷言成立。
  - `join` 之後補上存活檢查，卡住的執行緒不再悄悄放過。
  - 上限本身是判準的地方保留短值並註明理由，能改成直接證明的（不等 nonce、不持鎖排空）改用呼叫紀錄斷言。
  - 新增守門測試 `tests/test_wait_limits_guard.py`：`tests/` 內解析得到 3 秒以下的等待（含產品的 `wait_for_regex`／`wait_for_regex_from`、`subprocess` 的 `timeout=`、`range(a, b)` 次數輪詢）必須登記理由；`tests/contract_blackbox/` 在 Stage 3 凍結清單內，本次不修改，只逐檔記筆數。
- CI 的 re2 測試由單一 job 改成 2 批平行，避免較慢的 runner 碰到 60 分鐘上限。
  
  - `pytest-re2-shard` 沿用 `scripts/ci/shard_tests.py` 的分批，每批各自安裝 google-re2 並收集整套測試，再從可能受 re2 影響的檔案中只跑自己那批；`pytest-re2` 沿用原名，改為匯總，核對兩批合起來恰好各執行一次。缺批、漏跑、重複、範圍不同、有一批失敗或被取消都判失敗。
  - `release.yml` 的 `publish-pytest-re2-shard`、`publish-pytest-re2` 使用相同結構，`publish` 仍等匯總通過才發布。
  - 分批改用 re2 專用權重（`linux-re2`），每批預估 34 分鐘；「每批不超過 35 分鐘」的測試一併檢查這個 job。
- daemon 的正規表示式只編譯一次（0.5.3 效率計畫 C2）。0.5.0～0.5.2 的 Rust daemon 每筆命令會重編 5 次正規表示式（profile 的 prompt 2 次、`echo b > /proc/sysrq-trigger` 判定 3 次），帶 `--completion-regex` 時該樣式再重編 5 次；登入一次會重編 prompt 與 bootloader prompt 十多次；開機靜默期每收到一塊 RX 都重編 login、prompt、`boot_done_regex` 與 bootloader prompt，靜默期的 CPU 用量因此大幅上升。
  
  - profile 的 `prompt_regex`、`login_regex`、`password_regex`、`boot_done_regex` 與 `bootloader_prompts` 在 template 建立或更換時編好，session、命令執行、登入流程與檔案傳輸共用同一份。內容相同的 template 共用；template 換掉後改用新樣式，舊樣式在不再被使用後釋放。
  - `--completion-regex` 每筆命令只編一次：RPC 檢查、排入佇列、執行前檢查與完成判定共用同一份結果。
  - 固定樣式（`echo b > /proc/sysrq-trigger` 判定、U-Boot 預設 bootloader prompt、檔案傳輸的固定樣式、永不命中的 `(?!)`）在行程內只編一次。
  - 比對結果、錯誤碼與錯誤訊息、ReDoS 拒絕條件都不變；不合法的樣式也只編一次，各處照舊略過、回錯或改用永不命中的樣式。
  - 仍會在執行期編譯的只有每次產生的樣式：READY probe 的 nonce、self-test 的標記，以及 event 規則註冊時的樣式。
- regex 引擎只留需要的，daemon 與 CLI 分開建置（0.5.3 執行檔瘦身 E2 第二項，裁決 R1～R6、R8）。`fancy-regex` 0.16.2 固定開啟 `dfa`、`hybrid`、`nfa-backtrack`，兩支執行檔都帶了用不到的引擎；現在 daemon 只帶 lazy DFA 與字面前置過濾（PikeVM 後備），CLI 只帶 PikeVM。
  
  - **副本**：`vendor/fancy-regex` 是 crates.io 0.16.2 的逐檔副本（`[patch.crates-io]`），只改 `Cargo.toml` 的特徵清單；`vendor/fancy-regex.upstream.json` 登記上游 `.crate` 與每個檔案的 SHA-256，`tests/test_vendor_fancy_regex.py` 核對。第三方授權清單註明它是副本。
  - **特徵**：`sw-proto` 新增 `regex-lazy-dfa`、`regex-perf`，`sw-core` 轉送，只有 `sw-daemon` 開。lazy DFA 放棄或反覆清快取時自動退回 PikeVM，結果不變（`regex_engine_fallback` 以 CPython 的結果驗證起點版本、PikeVM、lazy DFA 三者一致）。
  - **分開建置**：cargo 會合併同一次建置的特徵，所以 `mkbundle.sh`、`mkbundle-windows.ps1`、`release.yml`、`tests.yml` 都改成 daemon、CLI 各自呼叫 cargo；執行檔內嵌 `SW-REGEX-ENGINE=` 標記，建包時由 `scripts/rust/check_regex_engine.py` 核對標記與引擎程式碼，不符就中止。合併建置的 CLI（帶著 lazy DFA）會被擋下。
  - **R6 停損**：只留 lazy DFA 時，大量事件規則一列的 CPU 為起點的 1.18 倍，超過 1.1 倍，所以 daemon 加回字面前置過濾（`perf`）；加回後七列（131,072 字元視窗兩種、事件規則、16 KB 命令、持續 1 MB/s、全速接收、Unicode 最壞情況）中位數比值 0.98～1.03。
  - **體積**（剝符號後）：Linux daemon 7,800,048 → 7,600,720，CLI 5,564,912 → 4,881,528；Windows（交叉編譯）daemon 7,339,008 → 7,149,056，CLI 5,322,752 → 4,672,000。離目標（daemon 約 5.07 MB、CLI 約 3.61 MB）還有缺口，其餘由下一項建置設定處理。
  - **測試與 CI**：`cargo test -p sw-proto` 在 PikeVM 與 daemon 引擎兩種組合下各跑一次，CI 多一步 PikeVM 的 sw-proto 測試（約 1 分鐘）。分開建置讓乾淨的 release 建置多約 20～45 秒。同一 commit 在兩個全新 target 目錄建出的剝除執行檔、符號檔與 `SYMBOLS.json` 逐位元組相同。
  - 說明見 `docs/rust-regex-engines.md`。Windows 只做過交叉編譯驗證。
- GitHub Release 頁面可以只放摘要：`CHANGELOG.md` 的版本段落有 `<!-- release-page-end -->` 標記時，頁面只取標記之前的內容，逐項變更以連結提供。另修正 Windows 安裝包在發布流程中因輸出位置落在原始碼目錄內而建不起來。
- 降低 Linux 上每筆 RPC 的固定成本：
  
  - 連線自己記住讀取期限，不再於每次讀取前向核心查詢（`getsockopt`），每筆請求少 1 次系統呼叫。
  - 接受已就緒的連線時不再多查詢一次可讀狀態（`poll`），每條新連線少 1 次系統呼叫。
  
  等待下一筆請求仍是每次 1 次 `poll`。改為直接阻塞在讀取上可以省掉它，但 Unix socket 會因此每筆多一次喚醒、往返變慢，所以不採用。逾時、停止、對端關閉、半關閉與錯誤碼不變；Windows 不變。
- 接收板子輸出的 CPU 成本降低：WAL 一行直接組成、不再逐筆重建健康資訊；WAL 與 mirror 檔在連續接收時只各查一次路徑，每 50 ms 或一有異常就做完整檢查，外部刪檔照樣偵測得到；沒有人開 console 時，console 不再因為每一小段資料醒來，有人看時第一段立即顯示、後續 50 ms 內合併。WAL 與 mirror 的內容逐位元組不變。
- 降低 115200 等低速接收的 CPU：沒有人在看、沒有工作在等板子輸出時，16 ms 內連續到達的小段合併成一筆寫入 WAL 並處理一次；隔了一段時間才到的第一段仍立即處理。有 console 連線、命令執行、登入、背景擷取、log 擷取、lease、停止或 release，以及有啟用中的事件規則時，維持逐段即時處理。WAL 的內容與先後不變（包含不同 COM 之間）；行程被強制終止時，最多比以前多遺失 20 ms 內的輸出。只在 Linux 生效，Windows 不變。
- 合併重複的排序、JSON 與文字處理程式碼，Linux 正式版 CLI 與 daemon 剝除符號後都降到 0.5.2 的十分之一以下；建置時體積超限會失敗。既有命令、Unicode 處理與錯誤診斷不變。
- Linux 安裝包瘦身：`py/` 不再內附直譯器複本與 pip，Linux release 另發 `.tar.xz`。
  
  - **啟動檔**：`py/bin/python3` 改為內容固定的 bash 啟動檔（`#!/bin/bash -p`），以 `exec -a` 執行主機的 `/usr/bin/python3.12`，與 0.5.2 venv 綁定的直譯器相同。`sys.prefix`、`sys.executable`、`-I -B`、PyYAML（含 C 擴充）、結束碼與 SIGTERM／SIGINT 行為與 0.5.2 相同。主機沒有 `/usr/bin/python3.12` 時，stderr 印一行說明（`sudo apt install python3.12`）並以 127 結束。可觀察差異：daemon 等 Python 行程的 `/proc/<pid>/exe` 變成 `/usr/bin/python3.12`，argv[0] 仍是 bundle 內的 `py/bin/python3`。
  - **`py/` 內容**：不含 pip、`python`／`python3.12` 複本、`activate` 腳本、`include/`、`lib64` 與 `__pycache__`；兩份 `sw_core` 保留。`py/` 改由 `scripts/rust/bundle_python_runtime.py` 組出，`pyvenv.cfg` 固定五個鍵且不含建置路徑。
  - **身分核對**：Stage 3 的 daemon 身分核對、`release_check` 的殘留行程掃描與部署檢查認得啟動檔：argv[0] 須解析到本安裝的啟動檔，且行程 image 為主機直譯器，才判為本安裝的 daemon；主機上其他 `python3.12` 行程不再被當成本安裝的 daemon。0.5.2 複本的核對規則不變。
  - **xz 發布**：Linux 同時發布內容逐檔相同的 `.tar.xz` 與 `.tar.gz`，兩者都列入 `SHA256SUMS`；tag、RC、升級正式版與補傳四條發布路徑都帶上 xz。`install.sh` 主機有 `xz` 時取 `.tar.xz`，沒有時取 `.tar.gz`，兩者都核對 `SHA256SUMS`；雜湊不符時直接失敗，不退回 gzip。0.5.2 以前的 `install.sh` 照舊取 `.tar.gz`。`install.sh --bundle` 接受 `.tar.xz`。
  - **可重現**：Linux 壓縮檔由 `release_assets.py package-linux-bundle` 產生（PAX、條目排序、uid／gid 0、mtime 取 manifest `created_at`）；manifest 的 `created_at` 改為 HEAD 提交時間，同一組執行檔組兩次包內容與雜湊相同。Windows manifest 同樣改用提交時間；Windows zip（tag 路徑的 `mkbundle_windows.py zip` 與 RC 路徑的重新封裝）的條目時間改取 manifest `created_at`，不受檔案時間影響。
  - Windows zip 根 `bin\` 的 exe 複本仍保留：`p7_gate_report`、`smoke-windows-bundle.ps1`、`release_assets.py` 與 `mkbundle-windows.ps1` 都會讀取它。
- 0.5.3 整包放慢掃描（`SERIALWRAP_TEST_SETTLE_DELAY_MS`）的後續處理：只改測試與 `test-fakes` 下的測試替身，正式產物不變。
- `daemon start`、`doctor`、`setup` 更快：
  
  - 啟動後立刻詢問 daemon 是否就緒，間隔由 5 ms 逐步拉長到 50 ms；之前固定每 200 ms 問一次。
  - 同一次命令內，同一個檔案只讀取計算一次雜湊；安裝後的重新驗證照樣保留。
  - daemon 剛回應就結束時，會正確回報啟動失敗，不再誤報成功。
  - `doctor` 查詢 daemon 的期限由 0.5 秒改為 2 秒，session 多時不再誤報連不上。
- 主機行程多時，daemon 啟動到 `session.list` 看見全部 session 為 READY 的時間縮短：約 130 個行程時，4 個 session 由 39.4 降為 24.5 ms（0.5.2 為 38.4），8 個由 88.1 降為 59.3 ms（0.5.2 為 91.6），1 個由 24.1 降為 20.7 ms（0.5.2 為 20.3）。
  
  - 原因：0.5.3 為了省記憶體，把 daemon 的 glibc mmap 分界降為 16 KiB。每次開埠後要掃描 `/proc` 確認沒有別的程式持有同一個 UART，而 `opendir` 每列一個行程的 fd 目錄都要 32 KiB 緩衝，於是每個行程都做一次映射、缺頁與解除；多條開埠執行緒同時掃描時互相等待。行程與 session 越多越明顯；約 130 個行程的主機上，daemon 讓全部 session 進入 READY 的時間，4 個 session 多約 11 ms，1 個 session 多約 3 ms。
  - 修正：Linux 的掃描改用 stack 上的固定緩衝列目錄，不再為每個行程映射記憶體。記憶體設定不變；持有者的判定規則、掃描次數與時機、錯誤處理都不變，也沒有縮短任何等待。
  - console 持有者掃描（`session.list` 與 console 監看）用同一個方法，一併受惠。
  - 量測台：`startup` 在每次計時前先落盤，而且在量測端的檔案都建好之後才做。先前剛建沙箱、刪除上一輪目錄的寫回，會讓 daemon 第一個 fsync 多等約 10 ms，而且取決於上一輪留下多少檔案。
- 0.5.3 測試決定性（二）：測試台改以「靜止」推進假時鐘，根治高負載下假時間跑在處理之前的偶發失敗。只改測試、測試替身與 `test-fakes` 下的觀察點，正式產物不變。
- 補測 Windows 平台層不需要開序列埠的部分：環境查詢、子行程、唯讀登錄、行程掃描、WAL 與歸檔碰撞、TCP console、序列 I/O 的狀態轉換與取消、等待時間換算與字碼頁解碼。需要 POSIX 終端的測試在 Windows 上自動略過。Unicode 窮舉只在量測覆蓋率時改為抽樣，一般執行照舊全部跑。產品行為沒有變更。

### Fixed
- daemon 停不下來時會說明原因（issue 228）：`daemon stop`、`service stop` 等不到行程結束時，附上行程狀態、卡在核心的哪裡，以及復原步驟。卡在核心等待（狀態 D）時會明講再送 SIGKILL 沒有用。`doctor` 也把這種殘留和「開了多個 daemon」分開說明。
  
  停止的步驟、等待時間與結束碼都不變。這類卡死多半來自 WSL2 的 USB/IP 異常，使用者空間無法根治；文件寫明 `usbipd` 重新連接與 `wsl --shutdown` 的影響，以及哪些還沒有實測。
- 保留 OpenSpec 租約拆分前的共同原子區段，收回 recovery close 與缺失 session 情境的適用範圍，將鎖外 peer 掃描規則限定於週期 self-heal／reaper 的 ownership 判斷，並以定向回歸檢查守住原有前提（issue 244）。
- 補齊先前只在 Linux 執行的 17 項 daemon 生命週期測試（issue 269）：
  
  - 14 項改寫成一般 Windows 測試，由 CI 的 Windows 機器每次實跑，涵蓋目錄不可寫、停止事件、行程終止與重啟、recover 中斷、交接期間不得送出資料等情況。
  - 2 項需要真實序列埠，寫成 com0com 能力測試，由 Windows 實機驗證。
  - 1 項測的是 Linux 專有的權限機制，在 Windows 不適用；另驗證 Windows 明確回報「不支援」。
  
  另外新增一項：關閉啟動用的終端後，背景 daemon 必須繼續服務（需要真正的桌面視窗，由 Windows 實機驗證）。產品行為不變。
- reboot 之後可以取得並保有中斷 autoboot 用的 lease（issue 325，BC-38）。原本 agent 送出 `reboot` 之後，session 名義上仍是 `READY`（非同步 reboot）或是 `RECOVERING`（同步 reboot），`interactive-open --allow-attached` 只拿到一般 lease 或回 `SESSION_RECOVERING`；一般 lease 又在 U-Boot banner 出現時被撤銷，按鍵送不進 autoboot 倒數窗。
  
  - **開機週期內授予救援 lease**：`READY` 而 quiet armed、`ready_reconfirm_pending` 或開機證據等待中，或 `RECOVERING` 而在 reboot 恢復的被動等待段（還沒有起登入）時，帶 `--allow-attached` 開 lease 回 `recovery_mode: true`、`boot_interrupt: true`，期限上限 120 秒，不看 RX 尾行，不必等 banner 或倒數行出現。
  - **不撤銷**：之後的 U-Boot banner、autoboot 倒數行、又一次重開機的 banner，以及 bootloader 自己的輸出都不撤銷救援 lease，已送出的按鍵不失效；`ATTACHED` 以 `--allow-attached` 開的救援 lease 也一樣。這個豁免只到開機週期結束：session 已確認回到 `READY` 之後才出現的 banner 是下一次開機，lease 照 DF-20 失效。
  - **lease 期間 daemon 零 TX**：READY 再確認、自動重探與 reboot 恢復都不起跑，也不判逾時；lease 開得比 READY 再確認的 300 秒期限還久時，`cmd submit` 仍回可重試的 `AUTOBOOT_QUIET`，不會在 lease 期間變成 `READY_UNCONFIRMED`。
  - **lease 結束**：`interactive-close` 或到期的當下就判斷（不等下一個 tick；結束時還有 `interactive-send` 或命令在途就等它結束）。板子仍停在 U-Boot prompt → 立即收斂為 `ATTACHED`、`last_error=BOOTLOADER_STUCK` 並鎖定（BC-37），不送空 Enter；板子已開到 Linux → 照常再確認回 `READY`，READY 再確認的期限與同步 reboot 的恢復期限都自 lease 結束重新起算。lease 結束時 BC-37 鎖定仍在則維持鎖定、零 TX。lease 開著時下 `session recover`：lease 照 DF-20 失效，板子停在 U-Boot 時不帶 `--force` 回 `BOOTLOADER_STUCK`、零 TX，不把救援鍵送進 U-Boot。
  - **重開機恢復先看尾行**：同步 reboot 的恢復在送出第一個空 Enter 之前，板子已停在 U-Boot prompt 就直接收斂為 `BOOTLOADER_STUCK`、零 TX（不論有沒有開過 lease）；U-Boot 收到空 Enter 會重跑上一個命令，例如 `sf erase`。console 解鎖 profile 與 passthrough 不變。
  - **排隊的命令**：板子停在 U-Boot 而收斂為 `BOOTLOADER_STUCK` 時，還在佇列的命令以 `FLUSHED_BY_RECOVERY` 結束，不會送進 U-Boot。
  - **不變**：開機前就開著的一般 lease 在 banner 出現時照舊失效（DF-20），舊 `interactive_id` 回 `INTERACTIVE_NOT_FOUND`、零 TX；沒有開機週期狀態的 `READY` 仍開一般 lease；reboot 恢復的登入已在跑時仍回 `SESSION_RECOVERING`，READY 再確認的登入在跑時回 `SESSION_INTERACTIVE_BUSY`；human console 正在使用時 human 優先（閒置時 stash human lease，回應帶 `soft_preempted: true`；同步 reboot 的恢復期間 Windows TeraTerm／PuTTY console 也一樣，close 後還原其 raw ownership）；沒帶 `--allow-attached`，或 `--owner human` 時行為不變。
  - 實機回歸：`regression/` 新增 `f9-reboot-boot-interrupt-lease`（需要可重開的板子）。
  - 契約：`contracts/behavior_changes.yaml` revision 75 新增 BC-38，DF-20 記明豁免範圍；`contracts/rpc_schema.json` 的 `allow_attached` 與 `boot_interrupt` 補說明，欄位不變。
- 板子停在 bootloader 時不再判為 READY（issue 326，BC-37）：RX 視窗最後一個非空行符合 profile 的 `bootloader_prompts`（未設定時用內建 `^=> $`、`^U-Boot> $`、`^CFE> $`）即為 bootloader 尾行，登入流程任何一步看到它都不採用 prompt 命中。
  
  - **立即收斂**：首次 attach、`session recover`、自動重探、READY 再確認與 reboot 恢復都停在 `ATTACHED`、`last_error=BOOTLOADER_STUCK`（`last_error_detail=matched_prompt=<pattern>`），不等滿逾時、不再自動重探。READY 再確認以期限結束時也一樣；`U-Boot> ` 的回應本身含開機 banner 字樣而撤銷 probe 時，也不再記成 `PROMPT_UNAVAILABLE` 或等到恢復逾時。
  - **不打字進 bootloader**：第一個 probe 就看到 bootloader 尾行時，帳號、`post_login_cmd` 與 ready probe 都不送；每個登入步驟（含密碼）送出前也再看一次尾行；U-Boot 自己的 `echo` 印出 nonce 也不算 READY。brcm 的寬鬆 prompt 遇到只到一半的 `=>` 也照此判斷。
  - **動態偵測**：尾行是 bootloader 尾行時不選 template、不寫 sticky，fallback 的 passthrough session 記 `BOOTLOADER_STUCK`。
  - **停在 bootloader 時鎖定（U7 改版）**：收斂為 `BOOTLOADER_STUCK` 時鎖定本連線，鎖定期間 daemon 不主動送出任何位元組（自動重探、READY 再確認、quiet 期滿後的動作、`post_login_cmd`、ready probe 都不送），`last_error` 一直是 `BOOTLOADER_STUCK`。第一版收到開機 banner 或像 prompt 的尾行就重新確認，U-Boot 重畫 prompt、命令回顯、`Loading: ###` 進度與 `printenv` 輸出都會解除，之後送出的空 Enter 會執行 human 打到一半的命令或重複上一個命令；改版後這些都不解除。
  - **只認正面證據解除**：kernel 開機訊息（行首的 `Starting kernel`、`Linux version <數字>`、`Booting Linux on`，或以 kernel 時間戳開頭的行）、尾行是 login 或 `boot_done` 樣式、尾行是含 `名稱@名稱` 的 prompt；三者都要求尾行不是 bootloader 尾行或 bootloader 命令的回顯（kernel 訊息之後板子又回到 `=> `，例如 U-Boot 的 `echo Starting kernel`，同一塊 RX 內不解除、`last_error` 不來回）。解除後改回 `PROMPT_UNAVAILABLE` 重新確認，板子已在 shell 時自動回到 READY。一行被切成多塊 RX 也能判斷。
  - **再鎖定**：`ATTACHED` 且 `last_error` 可自動重探時（含剛解除、也含從未鎖定），任何一塊 RX（含退格回顯這種單獨清理後為空的一塊）處理完尾行是 bootloader 尾行就立即收斂並鎖定，不等到送出前才看、不先送空行；自動重探送出前以同一個尾行判斷再看一次。
  - **手動確認**：鎖定中 `session recover`（不帶 `--force`）與 `session attach` 只在尾行像 prompt 時送出確認，否則回 `BOOTLOADER_STUCK`、零 TX；`self-test` 在 `ATTACHED` 不送出；`recover --force` 不變。human 與 lease 的輸入照常送出、不解除鎖定。shutdown 或有停止待決時不改判為 `BOOTLOADER_STUCK`。
  - **出貨 profile**：可執行命令的出貨 profile 的 `bootloader_prompts` 補齊內建三式（`prpl-template` 補 `^CFE> $`、`brcm-template` 補 `^U-Boot> $`、`smart4R-profile` 補三式；`op3-template` 未設、用內建三式）。Python 基線讀同一份 profile，以清單判斷的地方（自動重探耗盡時的 `BOOTLOADER_STUCK`、recovery lease 的 bootloader 比對、smart4R 的 `CONSOLE_UNLOCK_BOOTLOADER`）因此多認這幾種 prompt。`contracts/golden/p7` 的 `login_fsm_scenarios`、`quiet_rx` 重新擷取，只有內嵌 profile 的清單改變。
  - **效能**：未鎖定且 `READY` 時每塊 RX 不多做任何正規化或比對；鎖定與再鎖定的判斷只在 `ATTACHED` 計算。
  - **已知限制**：鎖定不跨連線，daemon 重開或重新開埠後的第一個 probe 仍送一個空行；沒有 kernel 訊息、沒有登入提示、prompt 只有 `# ` 的板子開機後停在 `BOOTLOADER_STUCK`，要以 `session recover` 手動確認。在 U-Boot 內自行 `echo` 出行首的 `Starting kernel`（與真的開機在文字上無法區分），且之後超過 3 秒才回到 prompt 時，會先解除鎖定並可能送一個空行；prompt 一出現就再鎖定。非 passthrough 的 profile 若以 `=> `、`U-Boot> `、`CFE> ` 當命令 prompt 且未設 `bootloader_prompts`，內建清單會把它判為 bootloader 尾行，session 永遠停在 `ATTACHED`＋`BOOTLOADER_STUCK`；要操作 bootloader 請用 passthrough 的 `uboot-template`，或明確設定不含該 prompt 的 `bootloader_prompts`。
  - **不變**：shell 輸出中間出現 `=> `、尾行是正常 prompt 時照舊 READY；passthrough 與 console unlock profile 的判斷規則不變；沒有 bootloader 輸出時結果不變。
  - 實機回歸：`regression/` 新增 `f9-uboot-interrupt-not-ready`（中斷 autoboot 後不得 READY，需要可重開的板子）。
  - 契約：`contracts/behavior_changes.yaml` revision 74（BC-37 補 U7 改版、SC-30 補 bootloader 尾行例外）；`contracts/session_last_errors.yaml` revision 6，`BOOTLOADER_STUCK` 為非終態、鎖定期間維持不變。
- 修正 issue 326 帳密 Recover 測試的前置競態：先以帳密未解析終態保留 bridge，設定板端回覆並補齊帳密後再手動 Recover，避免同時刻 Tick 對舊登入提示啟動自動重探，使測試停在不再推進的假時鐘。新增固定交握案例，核對原始等待計數與已分派的舊回覆。
- `device release`／`device attach` 之後，人開著的 minicom 不再失效（issue 329，BC-39，只適用 Rust 的 POSIX PTY console）。以前 release 會關掉所有 console 的 PTY，收回後拿到新的編號；minicom 還開著，但連的路徑已經消失。Python 0.4.x 不變。
  
  - **release 保留開著的 console**：外部程式仍開著的 PTY console 保留，fd、路徑、client id、label、順序都不變。只要有任一個 console 保留，`session list` 的 vtty 所指的 primary console 即使沒人開著也一起保留，所以只開 `serialwrap-minicom` 時 vtty 同樣不變；剛 attach、仍在 2 秒 grace 內的，或持有者掃描失敗、不知道有沒有人開著的，都視為有人開著。沒人開著的照舊關閉。UART fd 的釋放順序、期限與 `released` 的時點不變，console 讀寫塞住也不會延後交出 UART。Windows 的 TCP console 照舊關閉。
  - **回應**：有保留時多一個選填欄位 `retained_consoles`（保留數），`closed_consoles` 只算真的關掉的；沒有保留時不出現該欄位，release 與 attach 的回應與修正前逐位元組相同。
  - **RELEASED 期間**：保留的 console 顯示一行說明（誰、原因、收回前輸入不會送出；source 與 reason 清掉控制字元、各以 64 字元為上限）。人打的字（半行、整行、連打，包括 release 前 line editor 裡的半行）一律丟棄，每段記一筆 WARNING 與 `console_input_rejected`（reason=release，BC-28），收回後不補送。
  - **收回**：`device attach` 沿用保留的 PTY、不為它們另建 console；`session list` 的 vtty 與 release 前相同，保留的 console 之後不論怎麼離開都有效（release 前 primary 已被 `console-detach` 移除時，收回另建 primary console 並由它接手 vtty）。收回時依最新持有者判定關閉已沒人開著的。hub 先讀完收回前還在 PTY 內的輸入（同樣丟棄並記錄）才開放輸入，並顯示一行已收回。release 前的 `interactive_id` 失效（DF-20 不變），收回後以新 id 把 human 的 raw 操作權交還原本的 console。attach 失敗（外部仍占用、裝置不在）期間仍是 `RELEASED`，console 照樣保留。
  - **其他路徑不變**：`RELEASED` 期間人離開 minicom 照一般規則回收，全部離開後再 attach 與以前相同（新建 primary console）；`clear`、`recover`、拔除、停止 daemon、`FLASHING` 的 console 處理不變，`RELEASED` 期間的 `session clear`、拔插不動保留的 console，停止 daemon 時隨行程關閉。
  - **`serialwrap-minicom`**：daemon 重啟後 PTY 必然換號。router 發現自己開的 vtty 消失時，只結束自己啟動的 minicom、印出原因，session 可用時自動接上新的 vtty 並印出新路徑；`SERIALWRAP_MINICOM_RECONNECT_TIMEOUT_S`（預設 60 秒）內等不到即以 3 結束並說明。正常退出 minicom、Ctrl-C 與一開始就不存在的路徑不重接，別人的 minicom 不受影響。
  - 契約：`contracts/rpc_schema.json` 的 `device.release` 回應新增選填欄位 `retained_consoles`。
- 修正 bc19 重新探測測試的偶發失敗：測試在提示字元真正發布前就開始重探。現在等到發布完成才繼續，其他相同寫法的測試一併修正；產品行為不變。
- 修正開埠交接被取消之後 session 卡在 `RECOVERING`、所有操作回 `SESSION_RECOVERING` 的問題（issue 384），並補上 READY recover 期間的重探抑制（issue 353 第 1 項）與 self-test 期限補判。只影響 Rust daemon；Python 0.4.x 不變。
  
  - **開埠交接（BC-40）**：開埠工作發現保管紀錄已被改指關閉時，0.5.0～0.5.2 讓 session 停在 `ATTACHING` 而沒有任何在途工作，隨後改指的事件建立一個永遠等不到結果的停止，session 停在 `RECOVERING`、期限到後 `drain_stalled`，`session.clear`、`session.recover --force`、`session.attach`、`device.release` 都無法結束（sticky 改指的取走前窗口實際重現）。停止流程改以明確的在途標記判斷「開埠在途」，不再由 `ATTACHING` 推定。被取消的開埠立即收斂為 `DETACHED`，等待中的 `session.attach`／`device.attach` 照 0.5.2 回覆；改指與取消不論先後，都收斂為契約規定的 `DETACHED`＋`DEVICE_REBOUND_REQUIRED`，同一次改指的新路徑不自動開埠。之後 `session.attach` 開新路徑一次；原路徑回來時以原路徑接回，拔除後重插照常接回。`DETACHED` 上的 attach RPC 等開埠結果時遇到改指，照一般停止等開埠結果、回 `SESSION_RECOVERING`，不在舊開埠在途時另開新路徑。開埠仍在途時照 0.5.2 等開埠結果。
  - **recover 與重探（BC-41）**：READY 的 `session.recover` 等救援鍵之後的 prompt 時，自動重探不再起跑（不送換行、不清 RX 視窗），recover 不會再因為重探清掉 prompt 而誤判失敗。recover 結束後下一個 tick 照原本的條件重新評估重探。
  - **self-test 補判（BC-42）**：`session.self_test` 的 marker 與 prompt 等待在期限到時，先以當下 RX 視窗內容再判一次，回應已在期限前進入視窗就判通過；真的沒有回應照舊逾時。開始時期限已過者照舊立即逾時。
  - `docs/serialwrap-spec.md` 的狀態機與 recover／self-test 章節補上上述規則；`contracts/behavior_changes.yaml` revision 64→65。
- Windows 的 com0com console（`windows.serial_console`）不再因為對端沒人開而消失：
  
  - session 有連線期間一直持有 console 埠；對端沒開或中途關閉時只丟棄那段畫面，之後再開就會繼續顯示，UART、WAL 與其他 console 不受影響。
  - 埠真的出錯才關閉，並以 1～30 秒遞增的間隔自動重開；同樣的錯誤只記一次。
  - 拔掉板子（包括清除 session 途中拔掉）會放開埠，重新接上後再開。
  - `session list` 與 `console-list` 會顯示 com0com console、對端埠名與開不成的原因；設定有歧義時不開啟並警告。
  - `sw-com0com-helper` 失敗時會帶出 setupc 的原因，`install --physical-port` 可替兩端設定容易辨認的名稱（需要系統管理員權限）。
- 有藍牙裝置的 Windows 電腦可以分享 COM 了：確認選定的不是藍牙埠時，只讀登錄中實際記載埠名的那一層，不再因為只有系統帳戶可讀的 `Properties` 而拒絕所有 COM。記載埠名的各層只要有一層讀不到就仍然拒絕（issue 414）。
- - 分享期間同號 COM 直接換成另一塊板子、中間沒有任何空檔時，不會再把後來的板子當成原本那一塊：無法證明是同一塊就停止分享。使用者選定 COM 之後、隔離 daemon 接上之前換板，也不會公布連線碼（issue 414）。
- 選定 COM 之後、隔離 daemon 啟動之前換板，不再會開啟換上的那一塊：supervisor 把核准的裝置交給 daemon，daemon 建立守衛時就核對；不在場、換成別的板或讀不到核准內容都回 `SHARE_DEVICE_EXCLUDED`，不開埠也不公布連線碼（issue 414）。
- - 修正 `serialwrap connect <代號> --close` 在 bench 記憶（`benches.state.json`）寫不進去時，已先刪掉辨識代號的目錄，之後無法補清：現在先確認記憶已清除才刪除；失敗時立即回 `SHARE_CLEANUP_PENDING` 並說明哪裡寫不進去，恢復後再執行同一個命令即可。清到一半的代號也能用同一個命令清完（issue 414）。
  - 重貼同一個連線碼而原本的代理剛好結束時，不再回報那個已不能用的代號，也不留下指向它的 bench 記憶（issue 414）。
  - `serialwrap connect <代號> --close` 遇到目錄內的記錄讀不到，或寫的是別的代號時，不停止也不刪除任何東西，回 `SHARE_CLEANUP_PENDING` 並指出是哪個檔案（issue 414）。
- Tera Term 還連著時 `serialwrap share stop` 不再卡住；停止與任一邊先斷線都在幾秒內結束，已經到達的輸出會先送完；停止一開始就不再把按鍵送到板子（issue 414）。
- 授權仍有效但分享端的 daemon 暫時沒有回應（例如正在重建）時，遠端命令改回既有的 `SESSION_RECOVERING`，表示稍後可重試、命令沒有送出，不再誤報為 `SHARE_FORBIDDEN`。已確認退出仍回 `SHARE_DAEMON_DOWN`；未授權、已撤銷或逾期的連線不論 daemon 狀況都只會得到 `SHARE_INVITE_INVALID`（issue 414）。
- - 修正兩個 PowerShell 視窗的 `TEMP` 不同時，`serialwrap share stop` 與免安裝腳本的 `-Stop` 看不到對方的分享，卻回報已停止：分享的工作目錄改放每位使用者固定的位置（設定檔目錄下的 `AppData\Local\serialwrap-share-<使用者 SID>`），不再隨環境變數改變，同一使用者的提權與一般視窗也相同（issue 414）。
  - `share stop` 與 `share status` 只有確定沒有分享時才回報成功；位置或記錄讀不到時改回 `SHARE_CLEANUP_PENDING` 並指出是哪一處（issue 414）。
- 指出占用 COM 的程式之前，另外核對它的帳戶：使用者與登入方式都和執行分享的相同才指名。屬於別的使用者或系統服務時，即使作業系統允許查看，也只顯示「持有者未知」（issue 414）。
- 認不出 USB 身分的 COM 被占用時，隔離 daemon 很快就會結束；分享端現在會先讀完它最後的輸出並查詢占用者，再回報分享結束，不會因為它結束得太快而漏掉占用者（issue 414）。
- 修正分享停止時可能遺失 RX 紀錄的問題（issue 414）。刪除來源之前，一律重新確認匯出檔在分享工作目錄之外、讀得回來，而且內容與匯出時相同；確認不了就保留來源並說明原因。清理中途被中止、匯出檔遺失或被改動時，再執行一次 `share stop` 會從中斷的步驟續做，不會把剩下的部分當成完整紀錄。
- - 分享時指定需要帳密的 profile（例如 `op3-template`、`brcm-template`），而目前環境變數沒有帳密時，不再停在「帳密未解析」：先在自己的終端登入好的板子會正常變成 `READY`，受邀者可以下命令（issue 414）。
- 在 COM 清單前考慮時換了板子，不再會分享換上的那一塊：核准的是列出清單時的裝置，不同就回 `SHARE_DEVICE_EXCLUDED`，不開埠；剛插上就選定的板子也能正常分享（issue 414）。
- Windows 測試執行腳本不再受外層殘留的 `WSLENV` 影響：分享測試的配對路徑一律轉成 Windows 路徑後送達，沒有配對時不轉送，其他轉送項目維持不變（issue 414）。
- `SHARE_DEVICE_EXCLUDED` 會說明是哪一種情況：命中排除規則、藍牙埠、讀不到登錄、沒有 USB 身分可比對、裝置已更換或拔除、排除設定無法驗證、profile 不符合分享限制。說明不含路徑、帳密或系統訊息；登錄讀取失敗不再說成「沒有可分享的 COM」（issue 414）。
- 修正 issue 414 免安裝分享腳本無法由正式的 Windows 安裝包產生：產生器原本讀取 manifest 沒有的下載檔名，會讓 RC、正式版與補傳都中止。檔名改由固定版本位址的最後一段取得，並維持原有的字元檢查。發布測試的假安裝包改用正式建包程式寫出的 manifest。
- 補強 issue 414 同號替換板回歸測試：核對 B 同時出現在裝置來源與登錄且身分可辨識，避免登錄缺席掩蓋世代撤銷失效。
- 修正 issue 414 重開機後的補清可能一直被擋住：分享留下的 pid 若已由沒有權限查看的系統行程使用，`serialwrap share stop` 現在改由系統的行程清單比對建立時間，證明原本的行程已結束後照常清理；仍無法判斷時才保留並說明。另外，RX 紀錄先前已保留而又指定另一個 `--keep-log` 位置時，會說明檔案在哪裡、沒有另存。
- 修正 issue 414 私有 daemon 的排除 COM 別名與設定型別驗證、未知身分及移除後世代撤銷、Windows 回報 pipe 寫入權限、忙碌開埠作業取消、help 輸出相容性與 endpoint port 契約；補上記錄所有底層開埠路徑的 RPC 回歸。
- - 分享用的 daemon 中途結束後要接回時，同一顆多通道 FTDI 轉接器的另一個通道不再被當成原本那一條 UART：序號與型號相同、但 Windows 把同一個 COM 名稱改配給另一個通道時，停止分享並要求重新分享（issue 414）。
- 占用 COM 的是系統服務時一律顯示「持有者未知」，即使分享端自己也是同一個帳戶的服務（issue 414）。
- 分享 daemon 的裝置來源快照只要曾見過指定板子，後續空快照即撤銷本次世代，禁止同號替換板開埠。啟動模式依正式參數解析順序判定，先遇到 help 時保留一般 daemon 的環境解析與輸出。補強回報 pipe 讀端的合法 target 對照，以及取消忙碌開埠的固定時鐘回歸測試（issue 414）。
- 分享正式停止與請求同時發生時，停止先關閉受理的連線一律得到已停止的證據，不再被報成撤權；該請求不派送，停止前已完成的請求保留原結果。跨執行檔測試只在執行腳本明確提供路徑時採用預先備妥的配對，原生 Windows 改由 Cargo 建置；操作說明同步更正停止通知的描述（issue 414）。
- 分享閘道正式停止時先撤權，再向已認證連線傳送結束通知；等待有界，網路中斷與行程被殺仍維持不可達。跨執行檔測試明確建置 CLI 與 helper，另覆蓋缺少 helper 的失敗情境（issue 414）。
- - 修正 `serialwrap share stop` 等待上一場分享結束時，可能把之後才開始的另一場當成要停的那一場：丟棄會刪掉下一場的 RX 紀錄，`--keep-log` 會把它當成這一場匯出。停止命令現在只處置它一開始看到的那一場；等到鎖時已經換了一場，就不動新的那一場並說明（issue 414）。
  - 分享剛啟動、還認不出是哪一場時執行 `share stop`，不再採認之後才出現的分享：不停止、不處置任何紀錄，回可重試的 `SHARE_CLEANUP_PENDING`。等待期間換成另一場而且它仍在執行時，也不再回報成功（issue 414）。
  - 另一個視窗的 `share stop` 正在問 RX 紀錄去留時，`share status` 不再說成正在啟動的分享：能證明那一場已經結束就回 `log_pending` 與 COM，並說明另一個命令正在處置；證明不了是誰在處理時回 `SHARE_CLEANUP_PENDING`，不猜測；查詢期間那個命令已經放開時，改以當下的記錄回答（issue 414）。
- 分享正式停止時保留已派送請求的結果，僅收到結束通知的在途命令回報結果未知；授權到期的連線不再收到停止通知。跨執行檔測試依 Cargo 產物位置提供配對入口，並在公布邀請前完成建置。
- - `serialwrap share` 不指定 COM 而停在清單等待選擇時，另一個視窗的 `serialwrap share stop` 現在會立即取消它；之前會空等 60 秒後失敗。`share status` 以 `phase` 為 `choosing`、`com` 為 `null` 表示這個階段（issue 414）。
  - 在清單按 Ctrl+C 與直接按 Enter 相同：不開啟任何 COM，以結束碼 130 結束（issue 414）。
  - 停止舊版啟動的分享時，不再把已開啟的 COM 說成還在等候選擇（issue 414）。
- - 分享進行中 Windows 登錄暫時讀不到時，不再說成插著的是另一個裝置：讀不到裝置身分與讀不到序列埠清單各有自己的說明。沒有證明是同一塊板就不沿用授權的規則不變；清單讀不到時會等到期限，期間恢復就照常接回（issue 414）。
- - 設有 `exclude_usb` 時，只有所選 COM 自己的身分、序號或位置讀不到，而且排除規則需要它，才會拒絕分享；別的 USB 裝置（例如印表機）讀不到不再影響已查明身分的 COM（issue 414）。
- 設定了 `exclude_usb` 而讀不到 USB 登錄時，`serialwrap share` 會說明是登錄讀不到，不再說成這個 COM 沒有 USB 身分；規則要比對的序號或位置讀不到時改為拒絕分享，不再當成沒有命中規則。只有部分裝置讀不到時，其他可以分享的 COM 照樣列出（issue 414）。
- 依 issue 415 後續 C1～C5 裁決，human 行與 pending 共用 RX 連續性記帳。同批 prompt＋未完成文字視同已足夠，C 從該批發布起算；候選反覆不足但相鄰 RX 間隔小於 Q 時不重設 C，避免持續 log 造成飢餓。候選不足期間曾靜置滿 Q，下一個足夠候選才重新起算 C 並等滿 Q；晚按 Ctrl-U 的清行回顯與停頓後補完輸出皆適用。Ctrl-C 恢復半行規則 3 的邊界登記，後續 prompt＋Q 開閘。相鄰批次間隔小於 Q 的任意切分結果一致；間隔達 Q 後已送命令無法撤回，不在一致保證內。
- 修正 issue 415 同批候選與分塊邊界：中間 prompt 後的持續 log 即使每批都停在未完成行，也在首批＋C 放行；不足期間先靜置滿 Q 則等待新候選。同批新 prompt 隨後接半行仍以該批重新起算 C，重掃舊 prompt 的普通文字不重新起算。Ctrl-U 回顯後接完整 log 時，human 行與 BC-22 pending 同時在 Q 結清；未完成 log 共用同一套 Q／C 判定。
- 人機仲裁閘門不再因 human 輸出中的 prompt 樣式行提早打開（issue 415，BC-27 擴充）：例如 `cat` 一份含 `root@t:/# ls` 的 log 時，0.5.2 在該批 RX 發布當下就結案、放行排隊中的 agent 命令；0.5.3 起最後一條在途 human 行的 prompt 候選改為結案觀察，自最近一批 RX 起靜置滿 Q，或自首個足夠的候選起滿飢餓上限 C，才結案（Q、C 與 agent `line` 命令的 BC-30 同一組，依 session 的 UART 設定；115200 bps 時 Q 約 56 ms，C 為 max(500 ms, 2Q)）。
  
  - **重新分類**：觀察期間每批 RX 都重算靜置起點並以同一個分類器重新分類；`cat` 持續輸出、短於 C 時，閘門等到真正的 prompt 靜置滿 Q 才開。同批 prompt＋未完成文字視同已足夠，C 從該批發布起算；相鄰 RX 間隔小於 Q 時不重設 C，候選不足期間曾靜置滿 Q 時由下一個足夠候選的發布時刻重新起算 C，並重新等滿 Q。
  - **多行**：一次送多行時，最後一條以外的行仍在候選當下關閉，只有最後一條要觀察。
  - **pending_human**：BC-22 `pending_human` 以同一時機結清，`PromptSettled` 的事件時間是到期時刻，處理延遲不改變它與 agent 命令完成判定的先後。
  - **半行**：issue 264 的 200 ms 判定仍從採用的 prompt 發布時刻起算，開閘取兩者較晚者（低鮑率 Q 長於 200 ms 時在 prompt＋Q）。
  - **期限**：觀察期間閘門維持關閉、不算卡住、不判到期；原期限落在觀察期內的命令延到結案或重新分類的時刻處理。沿用既有的 `HumanGateExpiry` 計時器（清單至多一筆），沒有在途 human 行也沒有 `pending_human` 時 RX 路徑不多做事。
  - **收斂**：連線結束或換連線時觀察一起作廢；recover、clear、release、拔除、開機 banner 都清掉 human 行的觀察。
  - **刻意的代價**：human 命令結束後，排隊中的 agent 命令多等 Q；human 的輸出持續時多等到 C。
  - **仍做不到**：樣式行之後停頓超過 Q，或輸出連續超過 C，閘門仍可能提早打開。prompt 與重新顯示的半行或未完成 log 同批、或相鄰 RX 間隔小於 Q 時，human 行保持在途；Enter 以本筆 TX 位置開新行，回顯不算新行候選。Ctrl-U 清行回顯還原 prompt 後觀察 Q；若不足期間早已靜置滿 Q，即使 Ctrl-U 晚於原 C 也重新等滿 Q。Ctrl-C 依半行規則 3，邊界後的 prompt 結束半行，prompt 靜置 Q 開閘。退格、方向鍵、`q` 等其他按鍵維持半行，等 Enter、Ctrl-U、Ctrl-C 後 prompt 或 W。任意切分後相鄰 RX 間隔小於 Q 時結果一致；間隔 ≥ Q 時閘門可能已開，已送命令無法撤回，不在切分一致保證內。
- 修正 issue 415 prompt 身分的跨重畫拼接：human 行、pending 與半行字面只採用相鄰行首／CR／CSI G／1G 起點之間的獨立範圍，避免兩次清行各印出部分文字時拼成不存在的新 prompt、丟掉既定半行保護。真正重畫出完整 prompt 時仍重新等滿 200 ms。
- 修正 issue 415 RX 仲裁：human 行與 pending_human 依換行逐段附加與重判，每段只看至該段末端並沿用原批次時刻，補完舊 log 後立即開始下一行也能正確重啟 C。prompt 身分與 Q／C 採用資格分開保存，less 按 q 後資格切換不再重設半行的 200 ms；W 後重判失去期限時，done_at 記錄實際結束觀察的時刻。沒有 human 行與 pending 時保留不切段的路徑。
- 修正 issue 415 prompt 身分與結清歷史：同一行 CR 清除後的新 prompt 依原始 RX 位置重新起算半行 200 ms，避免沿用舊判定提早送出 agent 命令；同一 prompt 從暫不可採用恢復時，human 行與 pending_human 結清不得早於恢復當批 RX，保留原發布時刻與半行判定，避免 PromptSettled 與歷史快照倒填。
- 修正 issue 415 prompt 身分：human 行與 pending 共用原始 RX 中實際含 prompt 的最後重畫起點（行首、CR、CSI G／1G），避免 log 的 CR 丟棄已定下的半行保護，並讓真正重畫的新 prompt 重新等滿 200 ms。批次中途結清後一次附加與修剪剩餘 RX；依 E3 更正 G36 為最後 prompt 靜置滿 Q 放行，保留 G37；200 組切分性質測試維持組數並移除牆鐘 10 秒斷言。其他罕見 CSI 定位重畫列為已知限制。
- 修正 prompt 與先打好的半行、或換行後未完成的 log 在同一批 RX 出現時，human 按 Enter 的回顯讓仲裁閘門提早打開（issue 415 後續）。同批與分批共用重新分類狀態：Enter 以本筆 TX 位置開新行，回顯整行不算新行候選，等新命令之後的 prompt 靜置滿 Q；Ctrl-U 的清行回顯恢復 prompt 後重新觀察。Ctrl-C 恢復登記 TX 邊界，邊界後出現 prompt 即結束半行、prompt 靜置 Q 開閘；其他不含 Enter／Ctrl-U 的按鍵（退格、方向鍵、`q`）維持半行，等待 Enter、Ctrl-U、Ctrl-C 後 prompt 或 W。
  
  BC-22 pending 與閘門採用相同的分類記帳；快照等待同時納入 pending 的結清期限，避免多等一次輪詢。沒有 human 在途時不增加候選掃描；一般 `cat` 完整樣式行、`less` 單鍵退出與 issue 415 的 Q／C 機制維持既有行為。任意切分後的相鄰 RX 間隔小於 Q 時保證結果一致，間隔 ≥ Q 時閘門可能已開、已送命令無法撤回，不在保證內。
- console 由清理程序移除時，佇列中已收下的按鍵不再無記錄消失（issue 416，BC-28 擴充，只適用 Rust）。0.5.1、0.5.2 的 Rust daemon 在 `session.console_list` 順便清理失聯的 console（prune）或 hub 掃描回收沒有外部持有者的 console（reap）時，直接刪掉該 client 在 human TX lane 中還沒處理的佇列項目：不送出，也沒有 WARNING 或 WAL 紀錄。Python 基線不變。
  
  - 改與正常斷線相同：佇列有項目時先結算再移除 client。仍是 raw owner 的照 raw 送出；已失去 ownership 的改走 line 路由，完整行交給命令佇列執行。每段只送出一次。
  - 送不出去的（結算前遇到 BC-02 失效、裝置移除、release 或關機）記一筆 WARNING 與一筆 `console_input_rejected` WAL META，同一 client 的多筆合併為一筆。佇列結算後仍留在 line editor 的半行，移除時記一筆 `client_gone_fragment`；正常斷線與 `session.console_detach` 的延後移除同樣適用。
  - 清理當下照常送出關閉 console 的指令；結算期間該 console 不出現在 `session.console_list`、不計入 `console_count`，`session.console_detach` 回 `CONSOLE_NOT_FOUND`（不因此關閉該 client 的 human lease，由結算完成後的 lease 刷新收尾）。再次清理不會重複送出或重複記錄。
  - 佇列沒有項目時照原本立即移除，輸出與時序不變。
- 取消執行中的命令後，命令期限到時照常送逾時救援鍵（issue 418）。0.5.0～0.5.2 的 Rust daemon 在 `command.cancel` 已送出、仍在執行的命令後，期限到不送 Ctrl-C、session 留在 `READY`，佇列中的下一筆命令會被直接送進板子上還在跑的程式（例如寫進 `cat > /etc/x` 的檔案）。Python 0.4.x 沒有這個問題。
  
  - 救援鍵改用自己的 TX 授權，不再沿用已被取消撤銷的命令授權。取消後的結果與沒有取消時相同：救回則留 `READY` 並沖刷佇列，救不回則轉 `ATTACHED`，之後的命令回 `SESSION_NOT_READY`；第一個救援鍵之後才取消，後續的鍵照送；開機靜默窗期間到期仍不送鍵、轉 `ATTACHED`。
  - 命令本身尚未送出的部分照舊不送，命令紀錄維持 `canceled`。救援鍵照舊受連線世代、凍結、交接、開機靜默與 WAL 健康狀態的檢查。
  - 修正前，取消與救援開始的時間點若交錯，`timeout_recovery_keys: []` 的命令也可能留在 `READY` 並送出下一筆；一併修正。
  - `docs/command-completion.md` 新增「取消執行中的命令」一節，列出各取消時點的效果。
- `command.submit` 的 `mode=interactive` 命令不再搶走既有的 interactive lease（issue 419，BC-35，只適用 Rust）。修正前（Python 0.4.x 與 Rust 0.5.2 相同）命令出列時直接以新 lease 取代既有 lease：agent 會把正在打字的 human 或另一個 agent 的 lease 換掉，被換掉的 human 不會還原，Rust 端舊 lease 的索引也留著。Python 基線維持原行為。
  
  - 出列時改與 `session.interactive_open` 共用同一套判斷：既有 agent lease（含同一 owner）或 60 秒內有鍵入的 human lease，命令以 `error`／`SESSION_INTERACTIVE_BUSY` 結束，附 `interactive_session_id`，不送任何 bytes，human 之後打的字照常送到 UART；閒置的 human lease 走 soft preempt，命令結束後還原 human 並回放延後的鍵入；human 行在途時命令留在佇列。可信 human 遇 agent lease 也回 `SESSION_INTERACTIVE_BUSY`，與 line mode 一致。
  - 以新 lease 取代舊 lease 時（例如可信 human 換新 id），一併移除舊 id 的索引。
  - 併修：命令被取消後，不論以 clear、detach、release、daemon 停止或正常結束收尾，命令登錄表的在途指標都會結算；修正前 `pending` 會多算，最終讓下一批命令提早撞到佇列上限。
  - 併修：op 執行緒 panic 時，前景槽釋放、命令以 `error`／`EXCEPTION` 結束（interactive 命令一併關閉自己的 lease）、session 轉 `ATTACHED`，daemon 與其他 session 不受影響；修正前前景槽卡住，之後的命令全部排隊不動。
  - op 執行緒 panic 時的警告照實寫結果：停止流程進行中、`FLASHING`、`RELEASED` 時寫「狀態維持」，其他情況才寫轉 `ATTACHED`。
- YAML `targets` 的裝置宣告改為 COM 的權威（Rust daemon，BC-34；issue 412、420）。
  
  - **帳密不再送到別塊板**：0.5.2 以前（含 Python 0.4.x），YAML 明列的板子離線時（拔掉，或 daemon 啟動時沒插），插入另一塊板會占走該 target 的 COM，並**用該 target 的帳號與密碼登入新板**；占用寫進 `state.json`，重啟後仍然有效，原板插回只拿到別的 COM，之後對該 COM 或 alias 下的命令都打到新板。**如果你曾在 YAML target 的板子離線時插過別塊板，該 target 的帳密可能已經送到那塊板上，請評估是否需要更換密碼。**
  - 現在 YAML target 的 `device_by_id`（Windows 為 COM 名稱）是真實裝置宣告時——位於 by-id／by-path 目錄之下（`SERIALWRAP_BY_ID_DIR`／`SERIALWRAP_BY_PATH_DIR`）、以 `/dev/` 開頭，或形如 `COM<數字>`——該 target 離線也不會被占用：新板只繼承動態 session 的空槽，沒有就走動態偵測取下一個空 COM；動態 session 已達 `max_sessions` 時忽略新板並警告。原板插回仍是 YAML 指定的 COM。判斷用 YAML 原始宣告值。
  - 寫佔位值（例如 `placeholder`）的 target 照舊由第一塊插入的板子自動綁定；之後該 target 已有 binding override（自動綁定或 `session bind` 寫入，兩者無法區分），離線時同樣不會被別塊板占用，要換板請用 `serialwrap session bind`。曾以 `session bind` 改綁的 target 離線時也不會被占用。
  - **舊占用紀錄的還原**：`state.json` 的 `bindings` 留著與 YAML 宣告不同的 override 時，daemon 無法分辨那是 0.5.2 的占用還是你自己 `session bind` 的結果，所以沿用，並在每次啟動記一筆 WARNING，寫明 COM、宣告值與現值。要改回 YAML 宣告，執行 WARNING 裡的 `serialwrap session bind --selector <COM> --device-by-id <宣告值>`。原板插回後若已拿到另一個 COM（動態 session），這個命令會回 `DEVICE_ALREADY_BOUND`；這時停 daemon、備份 `state.json` 後刪除 `bindings` 中該 YAML target 的項目（鍵為 `<profile>:<COM>`）再啟動，原板就回到 YAML 指定的 COM。YAML 宣告的是 by-path 或 `/dev/` 路徑時，override 可能正是同一塊板的 by-id 路徑（0.5.2 改綁時寫下的）：daemon 啟動時這塊板在線、裝置掃描確認兩者是同一塊板，就不記上面那筆 WARNING，直接照宣告值接上並清掉這筆 override（另記一筆清除通知），不必手動還原；板子不在線時照記 WARNING 並寫明可能是同一塊板，之後上線確認時同樣自動清掉。
  - **YAML target 改 profile 名稱後的 RELEASED 列（issue 412）**：`device_by_id` 不變、只改 profile 名稱時，`state.json` 裡舊 session id 的 RELEASED 列原本會重建成另一個同 COM 名稱的 session、占住同一裝置，新 target 永遠停在 DETACHED。現在啟動時該列改歸現在宣告同一裝置的 target，維持 RELEASED（之後 `device attach` 用 YAML 的 profile，passthrough 零 TX），移除舊 id 的 released、binding 與自動 alias（`profile_pins` 不動），記一筆 WARNING 與 WAL META `released_row_migrated`。target 已有自己的 RELEASED 列時保留目標的、丟棄舊列。target 的 override 指到別的裝置，或同一裝置被兩個 target 宣告時不搬移，照舊由舊列重建。連續重啟結果相同。
  - **同一塊板的其他路徑**：Linux 的裝置掃描先掃 by-id、再掃 by-path，以實體路徑去重，同一塊板只以一個路徑出現（通常是 by-id）；現在掃描會把被略過的連結一起帶出，YAML 宣告這塊板的 by-path、另一個 by-id 連結或 `/dev/…` 實體路徑時，daemon 認得是宣告的板，接回宣告它的 target（用該 target 的 profile），不另建動態 session、不寫 binding override、不記占用 WARNING。只認同一次掃描中解析到同一個實體裝置的路徑，別塊板（包括插在同一集線器其他埠的板子）不會被當成宣告的板；by-path 宣告的是插孔，換插孔後就不是同一個宣告。兩個 target 分別宣告同一塊板的不同路徑時只有一個取得（與同一裝置被兩個 target 宣告相同）。`device.list` 照舊列出掃描保留的路徑。自訂 udev 規則建立、不在 by-id／by-path 目錄下的 `/dev` 連結不在比對範圍內。
  - **等待裝置名稱穩定**：udev 常先建 by-id、稍後才建 by-path 連結。有 YAML target 以真實裝置宣告、而它的板子不在線時，新插入的板子會先等名稱連續兩次掃描相同（約多等 1 秒；名稱一直變時最多 3 秒）才走動態偵測，期間宣告的名稱一出現就直接接回宣告的 target，不會先被動態 session 接走；等待中拔掉的板子不留任何紀錄。等待期間手動接上（`device attach`、`session attach`、`session recover`、`session clear`、`session bind`）的板子就歸那個 session，不會在宣告的名稱出現時被轉走；`device attach`、`session attach`、`session recover` 開埠失敗則繼續等待。沒有這種 target 時不延遲；daemon 啟動時板子已插著、連結已齊全也不會多等。
  - **已知限制**：板子已由動態 session 接上之後才出現宣告的名稱時（by-path 連結晚於上述等待才出現），daemon 不在線上換手、不中斷該 session，只記一筆 WARNING，寫明板子目前的 COM、宣告它的 COM 與宣告值；拔插或重啟 daemon 後才會回到宣告的 COM。宣告的 target 自己以舊的同板 override 在線時，同樣不重新開埠，下次 attach（含 `session clear`、`session recover --force`）或重啟時才照宣告值接上並清掉 override；`device release` 之後的 `device attach` 仍照 override 接上，override 留到之後的一般 attach 或重啟才清掉。
  - **沒有人接上的板子**：動態 session 認領了板子、但開埠失敗而停在 DETACHED 時，之後出現宣告的名稱就直接回宣告的 COM，不必拔插；該 session 留在 DETACHED，原本的錯誤訊息不變。
  - **修正接上後又立刻斷開**：daemon 自動把板子改綁到某個 COM 並重新接上時（YAML target 清掉舊 override，或新板接手動態 session 的空槽），背景作業收尾可能誤刪該 session 剛登記的開埠紀錄，結果埠開成功後又被關掉，session 停在 `DETACHED`（`ATTACH_FAILED:OSError`）而且不會自動重試。現在背景作業只清理自己的紀錄。
  - `serialwrap session bind` 指定的名稱若是線上某塊板的別名（例如 by-path），而該板由另一個 session 持有，與指定正式名稱相同，回 `DEVICE_ALREADY_BOUND`，不會中斷那個 session；同一 session 改用自己所持板子的別名照常允許。
  - `state.json` 格式不變，0.5.2 可讀回；Python 0.4.x 行為不變。
- 修正 YAML target 改 profile 名稱後，舊 RELEASED 列因同板別名不同而無法改歸目前 target（issue 435，僅 Rust 0.5.3）。
  
  - E1：只在啟動時判定一次，沿用啟動本來就要做的那次掃描。舊列 by_id 與 YAML 原始宣告字串相同，或掃描唯一證明兩名屬於同一非空實體路徑時，才依既有規則搬移；涵蓋 by-id、by-path、實體路徑任意組合。不以名稱交集作傳遞合併。已知同名多板、符合多個 target 或 target 原始 override 指向別板時不搬移。
  - E2：搬移後維持 RELEASED、不自動 attach；舊列名稱與 target 目前使用的名稱都受釋出保護。保留 released 欄位、既有 WARNING 與 WAL META `released_row_migrated`，連續重啟結果相同。裝置表依 released 列的 sid 找擁有者。不改 state.json 格式、不增加掃描。
  - E3：離線、掃描失敗或無法證明時不新增判斷，與 0.5.2 相同，不在 spawn_attach 重查身分。之後上線不重試搬移；同輪出現兩名由 Y12 的掃描別名維持釋出保護。未知名稱先到時沿用 BC-34 H1 的名稱穩定等待；宣告名先到、舊名尚未出現時，照既有行為接上 target，不能保證零自動開埠。
  - E4：明確 `device attach` 開啟 target 目前宣告的裝置，與未搬移的列相同；不要求舊名與宣告名仍屬同板，成功後整個釋出狀態結束。
  
  初掃在 RELEASED 實體化前執行，rank、update 與 watcher baseline 共用結果；console 診斷仍在原成功啟動階段輸出。沒有新 RPC、CLI、錯誤碼、設定鍵或相依，Python 0.4.x 基線不變。Windows 沒有 DeviceInfo.aliases 的一般 COM 名稱沿用字串相等規則。以記憶體 UART、真 state.json 及正式 watcher 覆蓋回歸，無須實機 case。
  
  正式 watcher 的逐輪回歸先確認 manager 接受 Delta 並已列出該輪裝置，再等待 actor 與背景開埠工作結算才取樣；消費端拒收不得推進測試 baseline。另以可控制的開埠暫停與拒收 ack 驗證測試本身，避免把尚未完成開埠或尚未收到上線快照誤認為既有行為。
- `file pull` 的接收時限改為「距上次有效進展多久」（issue 441，BC-46，只適用 Rust）。原本在總時間到期就放棄：115200 鮑率拉 256 KiB 純傳輸約需 31 秒，沒有 `--chunk-timeout` 時預設 `max(profile timeout_s, 30)` 秒，必定回 `TRANSFER_TIMEOUT`。
  
  - **時限**：秒數來源不變（`--chunk-timeout`，否則 `max(profile timeout_s, 30)`）；只要持續收到這次 pull 的 base64 內容行，或開始、結束標記，就繼續等。開始標記之前、結束標記之後的輸出，以及內容中夾雜的 kernel log、prompt 重畫等其他輸出不算進展；完全沒有輸出、只有 log、傳到一半停住之後只有 log，都在最後一次進展後 N 秒回 `TRANSFER_TIMEOUT`。
  - **CLI**：`file pull` 沒有指定 `--timeout` 時等到 daemon 回覆（最多 630 秒：daemon 端回覆上限 600 秒加 30 秒餘裕），不再 5 秒就回 `TIMEOUT`；有指定時照使用者的值。daemon 停止或連線中斷時照舊立即返回。
  - **不變**：encoder 探測與 md5 等前後步驟仍是一次的總時限；release、recover、shutdown 照舊立即中止；內容夾雜 log 時的成功或失敗判定、錯誤碼、JSON 欄位、`file push` 與 Python 0.4.x 都不變；1 MiB 的配置峰值與修正前相同。
  - **總上限**：接收階段另有總上限，自送出 pull 命令起 `max(N, 600 秒)`（600 秒＝daemon 端 file.* 回覆上限），到達即回 `TRANSFER_TIMEOUT`、不寫本地檔；來源不會結束、停住後週期性出現形如 base64 的行時也一定結束，本地緩衝至多是總上限內收到的內容。
  - **限制**：接收階段需要超過 600 秒的 pull（預設 N 下 115200 鮑率約 5 MiB 以上）會先在 600 秒收到 daemon 的 internal timeout，N ≤ 600 秒時傳輸隨後以 `TRANSFER_TIMEOUT` 結束；總上限之前要停止可用 `device release` 中止。
- WAL 與 mirror 檔改成只有擁有者可讀（issue 444，BC-49）：`raw.wal.ndjson`、`raw.mirror.log` 與輪替、外部刪檔後重建的新檔，POSIX 以 `0600` 建立（不受 umask 與目錄預設 ACL 影響，建檔與收緊之間沒有空窗），Windows 為只含目前使用者、`SYSTEM`、`Administrators` 的受保護 DACL。WAL 會記錄人在登入提示輸入的密碼，之前同機其他帳號可直接讀取。
  
  - **既有檔案**：daemon 開檔時就地收緊（內容與 inode 不變）；收緊失敗（例如擁有者不同、檔案系統不支援）照常寫入，整個 daemon 生命週期只記一筆 WARNING，WAL 不因此停止記錄。
  - **非一般檔案（POSIX）**：檔案本身是符號連結、FIFO、目錄時拒絕，走既有的 WAL 開檔失敗處理；WAL 目錄是符號連結照常可用。
  - **Windows 只有兩級**：先以能收緊權限的存取權開檔；被拒絕時改用 0.5.2 原本的開檔參數照常寫入，並記為收緊失敗。
  - **已知限制**：升級後尚未追加就執行 `wal reset`，尚未開過的非空現行檔以原權限歸檔；讀取端、`wal reset`、錯誤類別與寫入熱路徑維持 0.5.2 行為。
  - **共用實作**：與 daemon 記錄檔（`serialwrapd.log`）共用同一套私有開檔（`FsOps::open_append_private`）。
  - **行為變更**：其他帳號不能再直接讀 WAL，需要時用 `serialwrap wal export`。WAL 格式、輪替、讀取、`wal export`、`wal reset` 不變；Python 0.4.x 不改。
- `serialwrap session list` 不再無聲少列：某個 session 的執行緒卡住時，仍會列出它並標示 `stale: true`，不再像是板子不見了。等待沒回應的 session 合計最多 3 秒（之前是逐一累加 5 秒），所以 CLI 與 minicom 連線腳本在預設期限內都收得到清單。沒回應的 session 不會被當成可以送命令、可燒錄或可安全更新。
- Windows bundle 的發布 smoke 改依 `release-manifest.json` 記載的 daemon 實作核對 `doctor`：Python daemon 才要求 `pyserial`，Rust daemon 要求不列出，實作不明就失敗。原本一律要求 `pyserial`，使 Rust daemon 的 bundle 在上傳前被擋下（v0.5.2 首次遇到）。
- Stage 3 的殘留掃描排除執行中的 setuid 程式。
- 日期時間以整秒驗證日曆與時區，統一 Python 3.10 與 3.12 對小數秒的判定；補正差異對照表，不增加比較豁免。
- BC-44 僅吸收符合完整 session 單列契約的原始快照，BC-43 時間欄位須符合有時區的日期時間格式。console-detach 依已核對模板允許動態 client ID 不同，固定參數、selector、session、案例及差異方向仍受原規則限制。
- 補齊零點五點三行為差異對照；以封閉種類與 schema 限定 BC-43、BC-44 的案例、命令、欄位及方向，B11 改為雙側安全快照才忽略。保留活動時間的 null、缺鍵與逆向差異。七個條件式實機案不入 Stage 3 分母，處置列與凍結鎖不變。
- 修正 Stage 3 L2／L3 接線用的案例引擎與轉接層（T6-2 前置）。
- 關機時，事件 handler 逾時被終止後，等待行程回收的寬限由 100 毫秒改為最多 3 秒，回收完就立即返回。主機忙碌時回收常超過 100 毫秒，原本 handler 已經終止，daemon 仍回報未收斂並以 1 結束（systemd 會記為失敗）。超過 3 秒仍未回收時照舊回報。
- 效能量測台可以量 `doctor` 了：管理類情境跑在隔離的 user namespace，對應不到主機的 `dialout` 群組，先前因此整筆作廢。現在只在這個隔離環境容許 `dialout` 一項不過，其他檢查照舊必須通過。
- 量測工具：閒置量測保留每條執行緒的原始計數，可重新核算喚醒次數；記憶體來源探針改為寫完才發布樣本，並修正位址重用時的漏記。只影響開發量測，不進產品。
- 效能量測台現在會確認工作真的做完才產生數字：先前 `doctor` 與 `setup` 用沒有安裝包的裸執行檔量，指令提早結束卻被當成很快。每個情境都核對結果內容（安裝紀錄、查詢筆數、命令輸出、實際收到的資料量、背景擷取），不符就判失敗並附摘要；`mgmt` 必須提供兩側完整的安裝包。
- console 控制佇列滿時，com0com 開啟要求與 PTY console 的收養不再遺失。
  
  - **com0com 開啟要求**：以前在 bridge 接上裝置時用控制佇列送出，佇列滿（64 筆）就只留警告，之後沒有任何路徑重試，該 session 的 com0com console 一直開不起來。改放在 hub 的關鍵狀態，只保留最新一筆，由 hub 迴圈取用；actor 不等待 hub。裝置移除、全部關閉、釋放、改綁異板或重建 hub 之前提出的要求仍不會生效；沒有設定 com0com 的 session 不多出任何動作或喚醒。
  - **PTY console**：佇列滿時收養要求以前會被丟掉，內建的 console 要等下一次接上裝置才恢復，而 `session console-attach` 仍回成功、給出的 PTY 卻已關閉。改由同一個關鍵狀態交付；交付前就被關閉的，直接移除並關閉 PTY。
  - 兩者都只顯示提出要求之後收到的資料，與排入佇列時相同。同一個埠在開啟前重複要求時以第一次為準，兩次要求之間收到的資料照常顯示。
- Windows 插樁量測改用 job 共同截止時刻扣除前置耗時，預留收尾與上傳時間。洪流只計入負載仍持續時送抵 UART 的資料；release 於 actor 產生成功回覆處核對舊 handle 已關閉，並補固定順序的負對照。
- `\N{名稱}` 改為精確比對（v053 裁決「名稱表改為精確比對」）：0.5.3 體積第一段（S1）的 44 位元雜湊表只比名稱鍵，與表內名稱鍵碰撞的不存在名稱會被接受（例如 `\N{ZQAATAGFQB}` 被當成 U+1D698），與 Python 不同；現在不存在的名稱一律拒絕。
  
  - CJK 統一漢字與韓文音節照舊以規則計算。其餘 35,296 個名稱（含別名）依名稱排序，每 256 筆一塊、各自以 raw deflate 壓縮，內嵌資料約 169 KB（原雜湊表 282 KB）。
  - 查詢只解壓名稱所在的一塊（解壓後不超過 32 KiB，配置於查詢期間、查完即釋放，不做快取），核對長度與 CRC-32 後比對完整名稱；只有樣式含 `\N{` 時才會執行。
  - 解壓器為 sw-proto 內建的最小實作，只支援產生程式實際輸出的固定與動態 Huffman 區塊；資料損壞、截斷或格式不符時回錯誤，不會 panic。產生程式 `scripts/rust/goldens/gen_pyre_names.py` 改為輸出此格式並記錄所用的 zlib 版本。
- 修正 0.5.3 候選凍結前記下的既有缺陷。只影響 Rust daemon；錯誤碼與 RPC 欄位不變。
  
  - **改綁存檔失敗後可以馬上手動接上**：`session bind` 寫 `state.json` 失敗（例如磁碟滿）時，session 停在 DETACHED；裝置明明在線，接著下 `session attach` 卻回 `DEVICE_NOT_FOUND`、`session recover` 回 `SESSION_NOT_READY`，要拔插才接得回來。現在以裝置清單判斷是否在線，照目前路徑開一次。改綁的目標是同一塊板的另一個路徑時也一樣，`device attach` 不再回 `DEVICE_NOT_PRESENT`。裝置真的不在線時照舊回 `DEVICE_NOT_FOUND`；沒有下任何指令時照舊不自動接回。
  - **`session clear` 遇到剛完成的釋出時，回應前後一致**：查詢途中 `device release` 剛好完成時，clear 會回 `released:true`，附帶的 session 卻還是釋出之前的 READY。現在附帶的是當下的欄位（RELEASED、釋出者與時間）。板子在 `state.json` 裡另有別的 session 的釋出紀錄、而這個 session 已用 `device attach` 接上時，clear 也不再回 `released:true` 而什麼都不做，會照一般 clear 斷開再接回。
  - **已釋出的裝置，不會因為一次失敗的 `device attach` 就變成半釋出**：對已釋出的 session 下 `device attach`，若寫 `state.json` 失敗（例如磁碟滿），接著又遇到 `session bind` 逾時，這段期間下 `session recover`（含 `--force`）、`session clear` 或拔插裝置，session 會離開 RELEASED，釋出者與時間卻還留著，甚至自己重新開埠。現在維持釋出：recover 與 clear 回 `released:true` 並立即回到 RELEASED，拔插不改狀態。
  - **釋出紀錄不會被之後的存檔弄丟**：上述寫入失敗後，畫面上仍是 RELEASED，但下一次成功的存檔（例如改 alias）會把這筆紀錄從 `state.json` 拿掉，重啟 daemon 後就會自動接管裝置。現在失敗後會補寫這筆紀錄。
  - **`file push`／`file pull` 不再把「還沒有結果」說成目標缺工具**：在 `brcm-template` 這類 prompt 樣式會命中 `>` 的板子上，探測命令的回顯剛好停在 `2>` 時，會立即回 `TARGET_DECODER_MISSING`（pull 是 `TARGET_ENCODER_MISSING`），重試又正常。現在會等到這筆命令自己印出結果才下結論；一直沒有結果時在原本的期限回 `TRANSFER_TIMEOUT`。確定沒有工具時照舊立即回報。
  - **`session console-attach` 不再給出打不進也看不到輸出的 console**：daemon 內負責轉送 console 的執行緒建不起來（例如 fd 用盡）或意外結束時，`console-attach` 會回成功並給一個沒有人讀寫的 PTY，minicom 開得起來卻完全沒反應，要重新開埠才好。現在會先重建，不必重新開埠就能使用；仍建不起來時回 `SESSION_NOT_READY`，稍後可以重試。這條執行緒不可用時，Windows 的 TCP console 也改回 `SESSION_NOT_READY`，不再回空的或已關閉的端點；要等下次開埠（例如 `session clear`）才恢復。該執行緒意外結束時，原本的 console 會當成斷線處理，不再留在 `console-list` 裡。
- 修正 0.5.3 候選凍結前同類的殘留缺陷。只影響 Rust daemon；錯誤碼與 RPC 欄位不變。
  
  - **`file push`／`file pull` 每一步都等到命令真的做完**：在 `brcm-template` 這類 prompt 樣式會命中 `>`、`#` 的板子上，命令的回顯剛好停在這些字元，或前一筆命令的 prompt 晚到時，傳資料、驗證 md5、改名各步可能提早送下一筆，或把還沒做完說成失敗。現在一律以這筆命令自己印出的結果判定。1 MB 推送的送出次數與往返次數不變。
  - **Windows 的 TCP console 沒有開成時，`session console-attach` 不再回成功**：指定的 port 與退而使用的隨機 port 都綁不到時（例如 port 用盡），原本回 `ok:true` 加空的 `endpoint`。現在回 `SESSION_NOT_READY`；排除原因後重新開埠（例如 `session clear`）即可使用。只有指定的 port 被占用時照舊改用隨機 port，不受影響。
  - **`device attach` 收回之後，console 不會一直打不進字**：`device release` 時開著的 minicom 會保留，收回時先丟棄釋出期間打的字才恢復輸入。若負責轉送 console 的執行緒剛好在這時意外結束，或還沒恢復就改綁到另一塊板，之後連新接的 console 打的字也一直被丟棄。現在會照常恢復輸入。
  - **釋出紀錄補寫失敗時會告警**：已釋出的裝置 `device attach` 時若寫 `state.json` 失敗，會再補寫一次釋出紀錄。補寫也失敗時原本沒有任何訊息，現在記一筆 WARNING，附 session 與原因。
- 修正 0.5.3 候選凍結前補審找到的缺陷。只影響 Rust daemon；不新增錯誤碼，RPC 欄位不變。
  
  - **同一個 console 打的字不會前後顛倒**：板子大量輸出、daemon 正在合併處理 RX 時，先打的一段字可能排到後打的那一段之後才送到板子。現在照打字的順序送出；開關 console 與輸入的先後也不會對調。
  - **大量輸出時，查詢看得到剛收到的內容**：daemon 忙不過來時，板子剛印出的重開機訊息可能還沒處理，`session list` 等查詢就先用舊狀態回覆。現在查詢之前收到的內容會先處理。`last_rx_at` 也改為最後一段 RX 實際到達的時間，不再是處理它的時間，與 `last_rx_age_s` 一致。
  - **`file push`／`file pull` 已經做完就不會再回失敗**：檔案已搬到目的路徑，但 prompt 剛好被 kernel log 蓋住，`file push` 會等到期限回 `MOVE_TIMEOUT`；`file pull` 內容收齊也可能回 `TRANSFER_TIMEOUT`；不回顯而且回應較慢的板子會被說成 `TARGET_DECODER_MISSING`。現在每一步的命令不論成敗都會印出自己的結果，daemon 只看這個結果，不再從 prompt 或回顯猜測；板子的 shell 開了 `set -e` 也不會因為傳檔命令失敗而退出。`max_console_line_chars` 的門檻與往返次數不變。
  - **正確的檔案不會因為 log 而驗證失敗**：板子印出的 checksum 接在一段沒換行的 kernel log 後面時，原本回 `CHECKSUM_VERIFY_FAILED`，現在讀得到。
  - **傳檔命令沒有印出結果時，改為等到期限才回報**：命令被板子截短、shell 不支援該語法，或執行途中被 Ctrl-C 中斷時，原本看到 prompt 就回失敗碼，現在等到該步驟的期限，回 `TRANSFER_TIMEOUT` 或 `MOVE_TIMEOUT`（工具探測看得到 shell 錯誤時仍是 `TRANSFER_PROBE_FAILED`）。`file pull` 收到一半被 `session recover` 中斷時照舊立即回 `PULL_PARSE_FAILED`；`file push` 與驗證 md5 途中被中斷時，則等到該步驟的期限，這段期間這個 session 仍是忙碌。
  - **已釋出的板子，重啟並拔插之後仍然受保護**：重啟 daemon 後，已釋出的 session 下 `device attach` 時若寫 `state.json` 失敗，補寫的釋出紀錄會換成另一個裝置路徑；接著把板子拔插，daemon 就可能自己打開還在燒錄中的板子。現在補寫的是原本那筆紀錄。
  - **釋出紀錄沒寫成功時，再下一次 `device release` 會真的重寫**：原本直接回成功，`state.json` 裡卻沒有這筆紀錄，重啟後 daemon 會自動接管裝置。現在會重新存檔，仍寫不進去時回報錯誤。
  - **資源不足之後，console 輸入會自己恢復**：板子大量輸出、系統又剛好建不起執行緒時，console 之後打的字會一直被丟棄，要重新開埠才好。現在會自動再試。
- 修正 0.5.3 候選凍結前傳檔判讀與 console 輸入的殘留缺陷。只影響 Rust daemon；錯誤碼與 RPC 欄位不變。
  
  - **log 裡的 checksum 不會被當成這次傳輸的**：板子上別的程式剛好印出同一個檔案路徑的 md5（例如背景的檢查程式），或 log 沒換行就接上 checksum 時，正確的檔案會被說成 `CHECKSUM_MISMATCH` 或 `CHECKSUM_VERIFY_FAILED`。現在 `file push` 與 `file pull` 都讓板子把 checksum 印在這次傳輸專屬的標記後面，只讀那一段；標記或 checksum 本身被 log 從中間切斷時，照舊回 `CHECKSUM_VERIFY_FAILED`。檔名含有引號、空白、反斜線或換行時也讀得到。
  - **工具探測的 shell 錯誤不會被說成逾時**：板子的 shell 回報語法錯誤、訊息裡又引用了送出的命令時，原本回 `TRANSFER_TIMEOUT`，現在照實回 `TRANSFER_PROBE_FAILED`。
  - **兩個 console 接連連上時，第二個打的第一筆字不會不見**：daemon 正在合併處理 RX 時，若兩個 console 幾乎同時連上、第二個馬上送字，那一筆會被丟棄並記一行 `unknown_client` 警告。現在先登記完接連連上的 console，才處理它們的輸入。
- 收尾 0.5.3 傳檔 checksum 與工具探測錯誤的判讀。只影響 Rust daemon；錯誤碼與 RPC 欄位不變。
  
  - **不猜 checksum**：`file push`／`file pull` 校驗時，md5sum 的輸出裡出現兩個不同的 checksum（板子的 log 剛好插進來）時，0.5.2 會取第一個，可能把正確的檔案說成 `CHECKSUM_MISMATCH`。現在回 `CHECKSUM_VERIFY_FAILED`，不任選一個比對。
  - **只認 md5sum 結果該有的格式**：與 0.5.2 相同，只看每行的第一欄。md5sum 印出的版本或建置資訊裡剛好有 32 位十六進位字元時不會被當成 checksum，讀不到就回 `CHECKSUM_VERIFY_FAILED`，不會說成功。
  - **與板子 shell 的設定無關**：操作者開了 `set -e`、`set -x`，或把 `IFS` 設成唯讀的自訂值，都不影響校驗，也不會因為校驗失敗而退出 shell。
  - **工具探測的 shell 錯誤照實回報**：錯誤訊息引用了送出的命令，不論前面剛好以 `>`、`#` 或 `$` 結尾，或命令另起一行，都與 0.5.2 相同回 `TRANSFER_PROBE_FAILED`，不會說成 `TRANSFER_TIMEOUT`。
- `file push`／`file pull` 校驗時，板子印出的文字剛好像 serialwrap 的結束標記，也不會誤判。只影響 Rust daemon；錯誤碼與 RPC 欄位不變。
  
  - **標記每次傳輸都不同**：0.5.2 以固定的一行 `SW_XFER_MD5_42` 判斷校驗做完了。md5sum 的包裝程式若在 checksum 之前印出同樣的一行，正確的檔案會回 `CHECKSUM_VERIFY_FAILED`。現在標記帶有這次傳輸的隨機值，工具的說明、板子的 log 與檔名都不會剛好相同；板子回顯命令時被 log 打斷，也不會誤判。`max_console_line_chars` 的門檻與往返次數不變。
- 修正 0.5.3 整包審查（session 狀態機）找到的問題。只影響 Rust daemon；Python 0.4.x 不變。
  
  - **登入 run 的等待者恰好回覆一次（BC-47）**：ATTACHED 的自動重探進行中下 `session recover`（不帶 `--force`）或 `session attach`，自動重探以 READY 結束時，0.5.2 會在 READY 上另起一次 probe 並丟棄其結果，兩個 RPC 永遠收不到回覆、`login_run` 一直殘留；之後 `self-test` 一直回 `SESSION_BUSY`、命令逾時後不再自動重探、停在 bootloader 時不再鎖定、`--allow-attached` 救援 lease 回 `SESSION_INTERACTIVE_BUSY`，要 clear、`recover --force` 或拔插才會恢復。現在直接以目前狀態回覆，不再送 probe。登入結束時 session 已離開 ATTACHED／ATTACHING 的其他情況同樣取走 run、回覆等待者。
  - **佇列只在 READY 註冊（BC-47）**：session 離開 READY 時，佇列中尚未開始的命令一律以 `FLUSHED_BY_RECOVERY` 結束，重新 READY 才再收命令；正在執行的命令不受影響。0.5.2 在 READY 再確認失敗（NotReady、Failed、例外、帳密失效）轉 ATTACHED、bind 的 attach 作業逾時或遇到未確認關閉的舊 bridge 而轉 RECOVERING 時沒有沖刷：佇列中的命令停在 `accepted`，human console 打的整行照樣被收下卻不執行，之後回到 READY 才突然送出，或一直留在 `accepted`。現在這些整行立即以 `SESSION_NOT_READY` 被拒並記 WARNING，與一般 ATTACHED 相同。原本就會沖刷的情況（命令逾時、reboot、停止流程等）結束碼不變。進入 FLASHING 時佇列中的命令以 `FLASHING_BUSY` 結束（0.5.2 會保留到燒錄結束後才送出），與 Python 在燒錄期間出列時的結果相同。
  - **舊連線的 op panic 不再改 session 狀態**：`session self-test` 的 op 在裝置拔除、排空完成之後才回報 panic 時，0.5.2 會把 DETACHED 改成沒有 bridge 的 ATTACHED，插回後不再自動開埠，要手動 `session attach` 或 `clear`；panic 若在新連線已 READY 之後才到，則會把健康的 READY 打成 ATTACHED 並沖刷佇列。現在 op 不屬於目前連線時只回覆該 RPC 並記 WARNING（寫明 op 屬於已結束的連線），狀態與佇列不變；同一連線內的 op panic 照舊轉 ATTACHED（issue 419）。
- 修正 0.5.3 整包審查（io 份）的 8 項問題（FR-io-01～08）：
  
  - **F1（FR-io-01）**：`FileSink` 改以單一步驟 `open_append_private` 開啟記錄檔（POSIX `O_CREAT | O_APPEND | O_NOFOLLOW | O_CLOEXEC | O_NONBLOCK`、Windows `OPEN_ALWAYS | FILE_FLAG_OPEN_REPARSE_POINT`），消除首次建檔時競爭行程覆蓋現役 log 的競態，並拒絕符號連結與非一般檔案，既有檔內容保留、輪替照舊。
  - **F2（FR-io-02）**：POSIX 開檔時在同一個 fd 上收緊為 `0600` 並於 Linux 清除繼承／既有的 `system.posix_acl_access`；Windows 建檔時即以 `SECURITY_ATTRIBUTES` 套用受保護（`SE_DACL_PROTECTED`）且僅含目前使用者、`SYSTEM`、`Administrators` 的 DACL，既有檔於同一 handle 以 `SetSecurityInfo` 收緊（開檔權限含 `READ_CONTROL` 與 `WRITE_DAC`；缺 `READ_CONTROL` 時 Windows 一律拒絕收緊、記錄檔完全不寫），收緊失敗即拒絕寫入並依契約提示一次。
  - **F3（FR-io-03）**：op 執行緒 panic 的結算警告改帶固定 op 類別（`command`／`interactive_command`／`recover`／`self_test`／`interactive_send`／`interactive_open`／`file_transfer`／`other`）與結果狀態，不再將 panic 本文寫入記錄檔；panic 本文仍只印到 stderr（panic hook 抽成 `daemon_main::install_panic_hook`，行為不變）。
  - **F4（FR-io-04）**：daemon 控制平面診斷行的 stderr 輸出改由獨立、有界的非同步 `StderrSink`（256 KiB）處理，與檔案 sink 隔離；管線塞滿時 `command.submit` 與 `daemon.stop` 不再被反壓阻塞，佇列滿時捨棄並計數，恢復後補出一行丟棄計數（寫在第一筆被捨棄的行原本的位置：之前已入佇的行先寫完，之後入佇的行排在提示之後）；啟動失敗的致命訊息維持先有界沖刷前置訊息再同步輸出的原順序。
  - **F5（FR-io-05）**：WAL 啟動掃描與正／反向讀取改採固定緩衝與串流分類，消除單列無換行時無界配置記憶體的問題；合法超長列（如 1 MiB）照常回傳且損壞列不影響鄰近正常列。
  - **F6（FR-io-06）**：取消 WAL 首列錨點 64 KiB 上限，改為只保存長度、seq 與摘要並以分塊串流雜湊驗證，首列超過 64 KiB 時檔尾查詢仍走稀疏索引。
  - **F7（FR-io-07）**：`available_with` 與相關回報路徑將讀取首列的 I/O 錯誤以 `Err` 傳回 RPC，不再偽裝為 `available_from_seq: null`；從檔頭掃描時順記第一個可見 seq，空檔仍維持 `null`。
  - **F8（FR-io-08）**：CLI 在 `-v` 下的失敗提示改依最後一次嘗試的型別化失敗階段決定（涵蓋一般 RPC、event RPC 與 on-demand 自動啟動後的重試）；僅解析端點或連線階段失敗（含 connect 逾時）才印連線提示，送出後（send／recv）失敗明確標示「請求可能已送達」。失敗階段只給提示用：端點無法解析、AF_UNIX 不可用各有獨立的階段值、不併入連線失敗，型別化失敗資訊（`RpcFailure`）與修正前相同，rollback 健康判定原因、`windows-task` 停止序、自動啟動與重試、結束碼與 stdout JSON 皆不變。
- 修正 0.5.3 整包審查（proto 份）的 10 項問題（FR-proto-01～10，規則 G1～G9）：
  
  - **G1（FR-proto-01）**：`scripts/rust/release_assets.py` 的 `package_linux_bundle`、`prepare_rc_assets` 與 `prepare_formal_assets` 改為每次呼叫建立獨占暫存目錄，僅清理自己建立的檔案，並以不覆寫既有檔的方式（`os.link`／`O_CREAT | O_EXCL`）交付成品，避免並發或失敗時誤刪既有檔案與別人的 `.partial` 檔。
  - **G2（FR-proto-02、FR-proto-08）**：`scripts/rust/mkbundle_windows.py` 新增 `check-paths` 子命令，`scripts/rust/mkbundle-windows.ps1` 在任何刪除或寫入之前完成全部路徑關係（`Out`／`SymbolsOut` 相等或包含、`ZipPath`／`SymbolsZipPath` 依 Windows 規則互異含大小寫與 `.`/`..`、任何輸出不在輸入樹內）與兩邊目錄所有權檢查；`cmd_zip` 同步改用獨占暫存與不覆寫交付，被拒絕時既有檔案內容不變。
  - **G3（FR-proto-03）**：`.github/workflows/release.yml` 與 `scripts/rust/release_assets.py` 新增 `check-legacy-fallback`，0.5.3 起的正式 tag 找不到可驗證且提交相容的同版 RC 時，在建立或公開任何 Release 之前即失敗並阻止進入舊流程；0.5.2 以前的舊 tag 維持既有行為。0.5.3 本身沒有做 RC，逐版明列為例外；無 RC 的流程同時改為先建草稿，整組資產驗證通過才公開。
  - **G4（FR-proto-04）**：Windows 補傳改以 `release_assets.py` 的 `check-backfill-prereqs` 與 `verify-backfill-assets` 依版本列舉必要資產，上傳前即核對既有 Linux 資產與 `SHA256SUMS` 齊全，上傳後下載全部必要資產逐一核對存在與雜湊，不再使用 `sha256sum -c --ignore-missing`。
  - **G5（FR-proto-05）**：新增 `release_assets.py backfill-plan`，舊 tag 補傳依該版規則分流（v0.5.0 使用該版無 com0com／無符號建包器、v0.5.1～v0.5.2 使用該版含 com0com 無符號建包器、v0.5.3 起套用 0.5.3 授權／符號／xz 規則），低於 v0.5.0 或缺必要檔的版本在開頭即拒絕並寫明最舊可補傳版本為 v0.5.0。
  - **G6（FR-proto-06）**：`scripts/ci/pytest_shard.py` 與 `scripts/ci/shard_tests.py` 的 `--forbid-skips` 納入收集階段整檔跳過（同時檢查 `shard.json` 的 `collect_skips` 與 `junit.xml`），輸出跳過模組與原因，僅放行於排除清單明確以模組路徑列出的項目並做精確集合核對；一般 pytest 批次政策不變。
  - **G7（FR-proto-07）**：`scripts/rust/release_assets.py` 抽出共用的可重現 tar／gzip／zip 寫入器與 `package-symbols` 子命令，固定時間（manifest `created_at`）、權限（不受 `umask` 影響）、擁有者與 gzip header（無檔名、`mtime=0`、level 9）；Linux／Windows 的符號檔、安裝包、RC 路徑與 tag 路徑共用同一實作。
  - **G8（FR-proto-09）**：`scripts/rust/third_party_licenses.py` 改為對每個（target, 出貨執行檔）以正式建置的 feature 分開執行 `cargo tree` 再合併歸屬，重新產生並提交 `packaging/third-party/THIRD-PARTY-LICENSES-{linux,windows}.txt`（`aho-corasick` 與 `memchr` 不再誤標給 `serialwrap`／`serialwrap.exe`）。
  - **G9（FR-proto-10）**：`scripts/rust/goldens/gen_pyre_names.py` 在名稱分類前統一驗證 Unicode scalar value，拒絕 surrogate（`D800`～`DFFF`）與超界碼位（`110000` 以上），於寫出 `unicode_names_table.rs` 前中止。
  
  第 2 輪審查補強：
  
  - **G1／G2**：`release_assets.py` 的目錄成品改以一次原子、不覆寫的改名（Linux `renameat2(RENAME_NOREPLACE)`、Windows `os.rename`）交付，不再先建空目錄逐檔填入，目錄權限和直接建立時相同（依 umask），也不再遞迴清理已公開的目的目錄；檔案交付在不支援 hard link 時同樣用原子不覆寫改名，無此原語的平台於建立最終檔名前拒絕。`mkbundle_windows.py check-paths` 補：兩個 zip 輸出互為祖先、或任何輸出的既有祖先是一般檔時，在清理既有候選包之前拒絕。
  - **G4**：0.5.2 以前的舊 tag 補傳，若既有 `SHA256SUMS` 已宣告該版 Linux xz，上傳前須確認其存在，上傳後下載並核對雜湊；沒有 xz 列的舊版行為不變。
  - **G5**：新增 `release_assets.py backfill-run`，依版本規則選出 Windows 補傳的建包器、imports 檢查、smoke 與符號驗證命令，並在同一步執行、傳回結束碼，不會只選了命令卻沒執行（`backfill-argv` 只印出命令，供核對）；逐版（0.5.0／0.5.2／0.5.3）核對最終 argv。
  - **G6**：`--forbid-skips` 的跨批比對收集階段整檔跳過時只比對模組集合，不再以各 runner 不同的原因文字作相等判準；一般批次維持不比對。
- 補強閒置等待的回歸測試：在讀到舊時間與開始等待之間推進假時鐘、分開觀測回收執行緒的停止與離開通知，並以工作執行緒自己記下的時刻判定 50 ms。分別移除對應通知時，測試都會轉紅。產品行為沒有變更。
- agent log（`session log-start`）不再偶爾漏記命令剛完成後的輸出。以前先讓呼叫端查得到「完成」，再清掉「命令執行中」的標記；daemon 剛好在兩者之間被系統暫停時，這段輸出會被當成命令的輸出而略過，事件規則也不會觸發。現在先清標記再公布結果。命令執行期間的輸出照舊不記。
- 依 Python 3.12／PyYAML 6.0.3 的先紅案例，修正 YAML merge 對帶 tag mapping 的展開、原始 NEL 換行正規化、空與非空 binary key 的明確鍵輸出，以及正規表示式條件群組、名稱參照與 Unicode 跳脫的錯誤文字和位置。
  規格補上 RPC 整數參數的範圍（128 位元，超出時回錯誤），行為不變。
- 修正 YAML 1.1 區塊字串中 CR 後接 NEL 時遺失換行，以及正規表示式空反向參照與空條件群組名稱的錯誤診斷，對齊 PyYAML 6.0.3 與 Python 3.12。
- F5 共用 console 的兩個案例在判定失敗時也會清掉自己打的半行，避免後續案例被半行保護擋下而連帶失敗；判定條件不變。
- 修正換 profile 的瞬間送出的請求偶爾回 `SESSION_NOT_FOUND`：session 其實還在，只是內部編號剛好改變。現在會送到同一個 session，且只送一次。以 `COM`、別名或編號查詢的規則不變。
- 密碼遮罩回歸測試（`issue311_window_regression`）的失敗保護由 3～10 秒改為 30 秒：主機忙碌時外部事件程式還沒跑完就被判失敗，main 上同樣會發生。關機期限與「不得超過」類的判準不變。`issue312_drain_timeout_recovers_and_masks_at_most_one_extra_line` 原本要等到測試自己的保護到期才往下走，改為直接注入板端回覆，真正驗到兩秒上限之後的恢復。
- 修正開埠還沒完成時拔除或重插裝置，session 停在錯誤狀態的問題：同一塊板同一時間只會有一個 handle。只影響 Rust daemon；Python 0.4.x 不變。
  
  - **開埠在途時拔除**：0.5.2 會先把 session 改成 `DETACHED`、忽略拔除，插回後又送出第二次開埠。第二次開埠會被保管帳本擋下，但 session 可能顯示 `DETACHED` 而 handle 仍開著，或插回後不再接回。現在在途的開埠結算之前不改狀態、不另開；結算後 handle 立即關閉，收斂為 `DETACHED`＋`DEVICE_REMOVED`。
  - **拔除後又插回**：等舊 handle 確認關閉後，以目前的路徑重新 attach 一次。
  - **`last_error`**：沒有開埠在途的 `DETACHED` session 收到拔除時改為 `DEVICE_REMOVED`（與 Python 相同）；契約標為終局的錯誤（例如 `RECOVERY_TIMEOUT`）保留。
  - `docs/serialwrap-spec.md` 的狀態機章節與 `contracts/behavior_changes.yaml` 的 BC-40 補上上述規則。
  - **session 收斂（BC-45）**：每個在途工作結束時都經同一個結算處理，session 不再停在沒有人推進的 `ATTACHING`／`RECOVERING`。設計與驗證範圍見 `docs/session-convergence.md`，以 actor 與 manager 兩層的有界窮舉驗證。
    - `READY`／`ATTACHED` 一般拔除的排空期間插回：排空結束後以最新路徑重新 attach 一次（0.5.2 與 Python 會停在 `DETACHED`、插著卻不接）。
    - 等待中的 `device.attach`／`session.attach` 被 clear、shutdown、`recover --force` 接手時回 `SESSION_RECOVERING`，不再等不到回覆。
    - 停止已逾時或關閉未確認時，release、clear、bind 的等待者立即回覆，不再等到 RPC 逾時（daemon 停止序的 shutdown 照舊以期限判定未排空）。
    - clear、`recover --force`、`session.attach` 撞上排空中的舊 handle 或收尾中的作業時，結算後接回，不再停在 0 handle 的 `ATTACHING`。
    - bind 等在途工作逾時之後，在途工作結算再過 3 秒寬限即離開 `RECOVERING`：裝置在線則以原本的綁定接回，原本 `RELEASED` 者回到 `RELEASED`（0.5.2 與 Python 會一直停在 `RECOVERING`）。
    - `RELEASED` 佔位的 `device.attach` 落盤期間，這塊板改綁到既有 session 時，交接中的 handle 交給該 session，不再永久殘留、擋住之後的開埠。
    - 改綁落盤失敗後，`session.attach` 可以接手留下的預開 handle；bind 關閉舊的預開 handle 期間到達的 release 會隨關閉完成，不再等到 `DRAIN_STALLED`。
    - 改指時正在關閉預開 handle、期間又收到 clear 的 session，以新路徑只開一次，不再開了又關、再開。
    - 改指後不自動開新路徑的規則（issue 384）延伸到被取消開埠的結算期間與 manager 的 clear；改指打斷開埠時，結果不隨主機忙碌程度而不同。
    - BC-34 H9：板子改歸宣告的 target 後，原動態 session 的 `last_error` 改為 `DEVICE_REMOVED`。
  - **clear 不再解除別人剛完成的 release**：`session clear` 先查狀態、再執行，`device release` 若在兩者之間完成，0.5.2 會把剛釋出的裝置重新打開（釋出者正要燒錄時會變成兩個讀者）。現在維持 `RELEASED`，回 `released:true`，與 Python 相同。
  - `RELEASED` 上的 `device.attach` 開埠失敗後，`released_by` 等欄位立即清除，不會留在之後的 `READY`。
  - `contracts/behavior_changes.yaml` 登記 BC-45（revision 72）。
- Linux 的 daemon 在建立執行緒之前就讓核心把 fd 表撐到 256 格。實測同時開 8 個 session 時會超過初始的 64 格，等核心換表約多花 30 ms。
- 0.5.3 測試決定性（issue 351、352、353 第 2 項、358、383 與 hosted Windows 兩個偶發）：只改測試與測試替身，產品行為不變。
- 修正 TestPilot 與實機案例的判定缺陷（v053 裁決「TestPilot 與實機案例」C1～C8）。只動測試案例、測試工具與文件，產品行為不變。
- 容器假板上 `f7-push-stop-midline-clean-restart` 真的會停在半行並通過，不再每輪都略過（issue 282、431）。
  
  - **原因**：案例用 `stty -echo` 關板端回顯，但 busybox ash 的行編輯器自己回顯字元，關掉 tty 的 ECHO 擋不住，push 照常跑完，從沒有半行。改成每隔兩個 chunk 凍結（SIGSTOP）互動 shell 3 秒：凍結中不回顯，收到的字元留在輸入佇列；這一輪沒有落在半行就解凍、復原，下一輪再試（最多 6 輪）。成功那一輪由案例送 SIGTERM。
  - **判定沒有放寬**：仍須在兩個完整 chunk 之後、板端回顯停在沒有換行的 base64 半行、daemon 在途；停機恰好一次 Ctrl-U＋換行；重啟回 READY、self-test 通過；板端暫存檔不再變大、沒有多送 chunk、沒有建立目的檔。唯一調整：行編輯器行寬滿時的換行回顯 `\r\r\n` 不再被誤認成命令已送出（送出的 Enter 回顯是 `\r\n`，仍視為行已結束）。
  - 沒有觸發而略過時，報告多一份診斷（push 的回覆、watcher 輪次與標記、關回顯後板端是否還在回顯、WAL 的 chunk 數）。
- 覆蓋率量測逐支保存結果並在總預算到期前停止，前置失敗與取消時仍上傳紀錄。Windows 分組採用已保存的實測秒數；插樁下抽樣大量回合並保留滿載、資料送達與工作量邊界的檢查。修正 release 測試以固定等待推測取消已登記的排程假設。
- 修正 Rust daemon RPC 回應寫出在停止要求後的總期限判定與 Windows 阻塞傳送問題（S1～S4、R1～R3，只影響 Rust daemon；Python 0.4.x 不變）：
  
  - **`sw-daemon::framing::write_line_with`（S1／S2／S4、R1～R3）**：寫出回應改以 `WRITE_CHUNK_MAX`（64 KiB）分塊；每一筆回應不論停止期限是否已到都至少嘗試送一次（R1），迴圈開頭的 `stop.write_deadline()`（停止時刻 + 2 秒）檢查只從第二次嘗試起適用。handler 在停止超過 2 秒後才完成時，小回應（≤ 64 KiB）仍一次完整送達；對端即使持續緩慢讀取使每次寫入都回 `Ok(n)`，期限到達後仍於下次嘗試前中止並關閉連線；期限內寫得完的回應（含 `daemon.stop` 回應）則完整送達，同一連線在停止後不再處理下一個要求，未要求停止時行為與大回應吞吐不變。
  - **`sw-pal::rpc_transport::listener_windows`（S3／S4，落地 `LOCAL-WINDOWS-TODO`）**：Windows RPC server accepted `TcpStream` 維持非阻塞模式並以 `WinRpcServerStream` 封裝，寫入快路徑直接非阻塞寫入、緩衝暫滿時改以 `WSAPoll(POLLWRNORM, 100 ms)` 短輪詢，且等待之後不論到期或已可寫一律回傳 `WouldBlock`（遇 `POLLERR`／`POLLHUP` 直接回錯誤）交回 framing 重查停止期限、不在輪詢醒來後越期再送一次，不再使用阻塞模式與 Winsock `SO_SNDTIMEO`，既讓停止期限在 Windows 準時生效、避免 F102 逾時後 socket 狀態未定義風險，也讓平時慢速讀取端不再於 2 秒被截斷。
  - **停止期限的最壞耗時（R1／R2）**：期限內已在寫出者，上限為「停止時刻 + 2 秒」加至多一次 100 ms 短輪詢（最壞約 2.1 秒）；若 handler 在停止期限已過後才完成，該筆回應最多再用一次寫入嘗試（單次上限 64 KiB，緩衝已滿時 POSIX 100 ms `SO_SNDTIMEO`／Windows 一次 100 ms `WSAPoll` 短輪詢），送不完即關線；多條連線各有獨立執行緒並行收尾並受 `join_handlers` 共用期限約束，不隨連線數線性累積（契約文字與測試容差以此為準）。
- Windows：WAL 目錄因權限（ACL）無法寫入時，daemon 啟動時就會發現，`health.status` 立即顯示不健康，登入探測不再先送出一個位元組。先前要等第一筆記錄寫入失敗才知道。Linux 行為不變。

### Security
- 修正 issue 414 helper 在 READY 查詢跨越八小時期限後的派送、陣列參數與完整連線碼誤入私有 daemon 的路徑；恢復 provider 握手秘密觀測。已認證連線可閒置，接受正常 CLI 的預設 agent source，依 JSON 編碼大小截斷輸出，並依證據區分確定拒絕與結果未知。契約測試明確使用 UTF-8。
- 新增 issue 414 獨立分享閘道的原子邀請、撤銷與方法投影回歸；TLS 與 WebSocket 僅置於專用 helper，主執行檔不連入網路相依。

## [0.5.2] - 2026-12-23

### 重點

**human 與 agent 共用 console（Rust daemon）**

- human 的命令還沒回到 prompt，或一行只打到一半時，agent 命令會先等待，不再插進同一行（issue 364、264）。等到期限仍輪不到，回 `SESSION_BUSY`，`detail.reason` 為 `human_line_in_flight`。
- human 停在 `vi`、`top` 這類程式後離開時，`command submit` 立即回新的非錯誤狀態 `pending_human`，由 agent 協助排除後重送；CLI 結束碼為 2。
- console 在 agent 命令執行期間斷線，已打完的整行仍會送出；送不出去的會留下 WARNING 與 WAL 記錄，不再無聲消失（issue 355）。

**持續印 log 的 console（Rust daemon）**

- 命令輸出中途出現像 prompt 的內容，不再一出現就提早結束；log 一直不停時，也不會等到命令期限（issue 363）。代價：安靜的 console 每筆命令多等約 0.06 秒（115200 baud）；持續印 log 時每筆約多 0.5 秒，結果多為 `partial=true` 並夾帶 log。
- 登入時 prompt 被緊接的 log 蓋掉，不再必然停在 `ATTACHED`；仍失敗時會自動重試，同一段最多 3 次（issue 356、361）。

**其他修正**

- `session recover` 執行後 session 沒有回到 `READY` 時，結束碼改為 2（passthrough 除外），只看結束碼的呼叫端可以分辨成敗（issue 362）。
- `device attach` 成功後，`last_error` 不再停在 `RELEASED`。
- PTY console 在被接管前就關閉時，不再留下殘留（issue 354）。

**相容性**

- 上述行為只適用 Rust daemon；Python 0.4.x 的行為不變。完整的行為變更登記見 `contracts/behavior_changes.yaml` 的 BC-25～BC-33。
- 已知限制：human 命令的輸出中若有一行像 prompt，人機仲裁可能提早放行 agent 命令，後續版本處理。
- 已知限制：console 不是正常斷線、而是由清理程序移除時，當下還在排隊、尚未處理的按鍵仍可能沒有記錄就被丟棄（0.5.1 即有）。

**這一版的驗證範圍**

- 合併前已執行：Rust 全部測試與完整的 Python 測試。
- 打 tag 後由發布流程執行：再跑兩遍完整的 Python 測試，建置安裝包並做煙霧測試；安裝包在通過後才上傳到本頁。
- 沒有執行：0.5.1 發布時的完整本機 gate、實機序列埠，以及 Windows 實體 COM 驗證。

以下為逐項變更；標示 Stage 3 者是開發與驗收工具，不影響安裝的產品。

### Added
- 新增 Stage 3 T4 A→B 資源釋放驗證，檢查 daemon 與子程序、殘留程序映像、端點、鎖、裝置持有者及裝置獨占開啟；任何 unknown 都不視為已釋放。停 A 前要求 daemon status 實際端點及 manifest 端點都通過正向對照；未明示 status endpoint 時，以 spec 第一個 endpoint 明確帶入 `--endpoint`（若不合法則拒絕），避免查到 CLI 預設的其他 daemon。L1.5 的 `endpoints.json` 缺檔或未傳入時記錄 evidence gap 並產生 unknown check，存在檔案則必須含三個完整字串陣列欄位且元素不得為空字串；spec 中空字串保留為 unknown，不得在去重時刪除。
  
  所有裝置路徑在能力或探測開關判斷前先驗證；不合法路徑產生單一 unknown，且不呼叫裝置 probe。TCP endpoint 限定 IPv4／IPv6 數字位址與 1–65535 port，hostname 不合法，probe 每個數字端點只連線一次。Windows 鎖檔實際探測要求磁碟機或完整 UNC 路徑；core 仍接受跨平台絕對路徑。POSIX L1.5 與停 A 前共用啟動鏈檢查，拒絕 setuid／setgid 與 Linux `security.capability`，無法確認 capability 時 fail closed。
  
  依 2026-11-30 裁決採用以下規則：daemon status 僅接受有效的成功回應，或搭配所有端點確認關閉的 `SOCKET_ERROR`；停 A 前記錄 daemon 的實際映像與 Python `.py` 腳本；相對、模板或不合法路徑不呼叫 probe；timeout 與 poll 必須是有限正數且睡眠截斷至 deadline；程序、端點、鎖與裝置 probe 依能力與平台回報 held／released／unknown；POSIX holder 以 `(st_dev, st_ino)` 比對，hidepid 或 mountinfo 不可讀時程序掃描回 unknown；exe 不可讀時比對 cmdline，再確認 `Uid:` 四欄都與 harness euid、ruid 不同才排除，root harness 不做 UID 排除；POSIX 啟動鏈不允許 setuid／setgid，Linux capability 存在或無法確認時拒絕。root 或具 CAP_SYS_ADMIN 權限時讀取 `CapEff` 第 21 位並以 TIOCGEXCL 與 flock fail closed，非 root 讀不到或無法解析 `CapEff` 時回 unknown；Windows PID 使用 `WaitForSingleObject`，端點逾時為 5 秒，COM 獨占錯誤碼 5／32 判 held。
  
  修正 `ab_manifest._number` 拒收 NaN 與無限值，沿用「must be a positive number」驗證錯誤。
  
  SPEC-GAP：L1.5 使用 Docker 時的 PID namespace 與路徑界線延至 T5B 決定；T4 目前只支援 host。POSIX root 或具 CAP_SYS_ADMIN 權限時的 TIOCEXCL 與 flock 判定只有受控反例，尚無實機驗證；待 a250113 或具 root／CAP_SYS_ADMIN 權限的 runner 驗證前，`ROOT_DEVICE_PROBE_VERIFIED` 維持 `False`。因此 release gate 的 L1.5／L2 若以 root 或具 CAP_SYS_ADMIN 權限執行，`device_exclusive` 有持有證據時回 held，沒有持有證據時回 unknown，不會判 released。
  
  BO-P9-15：Windows 真實 COM 獨占測試在一般 CI 會 skip，僅代表證據不足；須由 a250113 在原生 Windows 真 COM pair 上實跑並回收 PASS。可攜的 `TestComPairFormat` 以固定反例驗證 `_com_pair()` 的格式、兩端重複與缺埠判定，不檢查環境中的 `SW_TEST_COM_PAIR`；實際環境值由原生 Windows 的 `TestRealComPair` 呼叫 `_com_pair()` 檢查，非空格式錯誤即 FAIL。空字串依 conftest 視同未設定並 skip。
- 新增 Stage 3 A/B 實例隔離與 DUT 狀態檢查：建立不可重用的側別目錄、選定各側 CLI／daemon artifact、複製並核對凍結 profile，提供唯讀環境映射；L2／L3 另執行 reset、READY、fingerprint 與 state.json 檢查。依 2026-12-01 編排者裁決落實 12 項：
  
  1. L1.5 的 `verify_clean` 只代表「實例新鮮度自檢」，不得當作 DUT 乾淨證據。
  2. Windows L1.5 僅在 `com0com-pair` 宣告 pair 時設 daemon 端 allowlist；空項、重複值或未宣告 daemon 端均拒絕，且不由 T5 設 Windows TCP endpoint。
  3. L1.5 先移除所有繼承的 `SERIALWRAP_*`，再設定實例目錄；system config 指向實例內不存在的檔案、install root 位於實例內，daemon env file 指向實例內空檔，避免讀到外層設定或帳密。
  4. profile 相對路徑使用 `m.repo_root`；實例根目錄及 argv `{out_dir}` 使用本輪 `out_dir`，`fresh_instance` 的 `HarnessError` 可直接交由 T6 作為 abort code。
  5. L2／L3 未設定 reset 或 fingerprint 時 fail closed；BO-P9-02／03 的實機 reset 與 fingerprint 指令仍由擁有者提供。
  6. reset 後以可注入 clock／sleep 有界輪詢所有板子的 READY；reset timeout、`OSError`、非零 rc 及 READY timeout 均回傳明確違規，reset 失敗即停止後續檢查。
  7. fingerprint 透過 `proc.run_json` 解析；值必須是字串，regex 使用 ASCII `fullmatch` 且不 trim；無法取得有效輸出回報 `fingerprint unavailable`。
  8. state.json 路徑依序使用 `state_dir`、實例 env 的 `SERIALWRAP_STATE_DIR`、`XDG_STATE_HOME/serialwrap`、`HOME/.local/state/serialwrap`；只讀實例 env，讀取或 JSON 結構錯誤均違規，綁定值檢查 POSIX 與 Windows 暫存路徑哨兵。
  9. POSIX cleanup 要求 `run-dir.txt` 內容精確等於 env 的 RUN_DIR，只刪除符合安全條件的 `/tmp/sw-ab-*` 真目錄；記錄遺失但實例 RUN_DIR 仍存在時回報失敗。實例 root 與短 RUN_DIR 權限為 0700，root 建立前先 resolve，任何建立失敗都清理已建立的暫存 RUN_DIR。
  10. `SERIALWRAP_AB_LABEL` 依 CLI implementation、將 run id 的 `.`／`_` 正規化為 `-`、以及小寫側別組成，再驗證小寫連字號格式；CLI 種類僅接受 `rust` 或 `python`。
  11. L2／L3 缺少非空 endpoint 時，在建立實例或執行命令前以 `HARNESS_MANIFEST_INVALID` 拒絕。
  12. round 限正整數且不接受 bool；side 必須符合 manifest 的 A／B 位置；env 使用 `MappingProxyType` 並隱藏於 repr；POSIX 暫存目錄、權限、symlink 與 cleanup 由獨立 POSIX 測試覆蓋。
  
  R1 修正補強：AB label 拒收會撞到既有 gate 的保留 run_slug；state、WAL 與 RUN_DIR 只有明確 ENOENT 才算不存在，查詢或走訪失敗回報 unreadable；state_dir 依執行主機與實例 env 展開家目錄；T5 管理的環境鍵以大小寫不敏感方式隔離與覆寫。
  
  R3 修正補強：建立實例失敗後，只有 RUN_DIR 明確不存在或本次建立的安全真目錄已成功移除才算清理完成；安全路徑檢查、lstat、目錄型態或 rmtree 任一步失敗都保留原始錯誤碼，附加 `run dir cleanup failed` 並串接原始例外。跨實例 cleanup 反例使用與記錄格式一致的精確 RUN_DIR 字串，確認不會刪除另一側目錄。
  
  SPEC-GAP：L1.5 的 T5 檢查只證明新建實例的 state、WAL 與 RUN_DIR 沒有殘留；真正隔離證據來自 func-test 每個 case 的隔離及 T5B 的 `dut_generation`。BO-P9-02／03 的實機 reset、fingerprint 與 READY 行為待擁有者提供設定並在 bench 實跑，本次不宣稱取得實機證據。
  
  R7 審查修正：WAL 以不跟隨 symlink 的迭代走訪完成檢查；深層 RUN_DIR 清理在 `shutil.rmtree` 遇到 `RecursionError` 時改用迭代後序刪除，並確認路徑已移除；state.json 限定為有界讀取的普通檔；RUN_DIR 僅容許空的真 `dev/` 目錄。
  
  R8／R9 審查修正：Windows 主機的 WAL 走訪與迭代刪除只用路徑，不開目錄 fd；POSIX 走訪與刪除在正常和錯誤路徑都關閉所有自有 fd，每個 fd 只關一次；close 回錯時不重複關閉、不遺漏新 fd，並在全部 fd 收尾後回報為 `wal unreadable` 或 `run dir cleanup failed`。
- 交付 Stage 3 T5B 子 PR 5B-1 的 suite adapter 核心與 L1.5 func-test adapter，依凍結案例表分派 runner，逐案執行 func-test 並保存 root 報告；報告 PASS 要求 rc=0，FAIL 僅接受 rc=0 或 1 並保全產品 FAIL。另核對 bridge 收尾、依 scenario logical_reboot 推導的 DUT 世代、daemon 洩漏、docker image ID 與整批案例結束後的容器殘留，並提供 artifact、凍結 context、部署樹及 endpoints.json 的共用核對。
  
  T5B 拆為四個子 PR：5B-1 核心與 L1.5 func-test、5B-2 contract-blackbox、5B-3 L2／L3 非長跑、5B-4 Windows。依 2026-12-01 編排者裁決，本次只實作 bridge runner；未交付的 runner fail closed。endpoints.json 每條退出路徑都寫出，三個持久資源清單只收本側可確認的持久資源，每案端點列在 ephemeral。
  
  T4 的 leaked-daemon 掃描新增依啟動時間排除：`not_before` 與 `/proc/<pid>/stat` 第 22 欄都使用 boot-relative clock ticks；啟動時間無法讀取或解析、或不早於 `not_before` 時維持 unknown；每個被排除程序的 pid、comm 與 starttime 寫入釋放證據；exe 可讀的程序照舊比對。Task 4 已登錄此行為變更，並以早於 run 開始可排除、等於或晚於 run 開始及啟動時間不可讀時維持 unknown 的正反例驗證。
  
  將 func-test 的凍結 run context 由 `SW_STAGE3_RUN_CONTEXT` 傳入，在選案前驗證，並把原始檔 SHA-256 與七欄 context 寫入每個 run 的 manifest.json 及 root func-test-report.json；未設定時維持原有報告與選案行為。另修正 T7B bridge run_index 接受 `0`，仍拒絕前導零，其他 runner 的 envelope 規則不變。
  
  SPEC-GAP：5B-1 對 contract-blackbox、windows-native、rust-l1 一律 fail closed，待各自子 PR 交付；ephemeral 目前不含每案 lock 與 device，因 func-test 未提供可核對來源。
  
  第 1 輪審查修正：L1.5 `extra_args` 僅允許 `--verbose`／`-v`；報告不完整或 runner 異常時仍逐筆核對已完成 iteration 的 FAIL 證據，只有 evidence_dir 精確對應該案例且含 manifest 才保全產品 FAIL。suite timeout 同時計入單調時鐘與子程序 elapsed；run context schema 拒絕結尾換行，producer 測試固定未設 env 的惰性與 PASS／FAIL／SKIP 退出碼。
  
  第 2 輪審查修正：PASS 與 FAIL 共用逐筆結果至 run 證據核對，完整報告要求 run index 與實際目錄一對一；case、bridge、run 與 manifest 的 symlink、錯誤身分或非正規項目均判 INFRA。安全驗證 elapsed 並保全已成立的產品 FAIL；suite deadline 從 `run_side` 入口涵蓋 cases 載入至 endpoints.json 寫出後的最終檢查。
  
  第 3 輪審查修正：先驗證每筆 func-test verdict 為合法字串，再進行證據核對；非法值記 INFRA，不能遮蔽同份 repeat 報告中任一已核對 FAIL。逐筆核對後的一般例外也保留此前已核對的 FAIL；KeyboardInterrupt 與 SystemExit 繼續往外傳遞。
- 交付 Stage 3 T5B 子 PR 5B-2：contract-blackbox suite adapter（`tools/stage3/suites/contract_blackbox.py`）與 L1 黑箱測試的 CLI 觀測產生端（`stage3-cli-observations.v1`）。
  
  adapter 每案以凍結 `cases.yaml` 的 `source_ref` 啟動一個 pytest session（`-q -p no:cacheprovider --junitxml`，不套 L1 selector、`cwd` 為 repo 根），子程序 env 另帶 `SW_STAGE3_RUN_CONTEXT`、`SW_RESOURCE_REPORT`、`SW_STAGE3_CLI_LOG` 與 `PYTHONDONTWRITEBYTECODE=1`，`inst.env` 本身不變。判定依保存的 `source/l1-results.json`，不依 rc：結果只接受 passed／failed，skipped 記 `required case skipped`，其餘、缺列、未完成、收集到本案以外或被 deselect 的 nodeid 皆判 INFRA；rc 只做一致性檢查。參數化案例以基底 nodeid 執行，變體依收集順序歸同一案（任一可核對 failed → FAIL，skipped 等 → INFRA，全部 passed → PASS），`case_results` 逐變體列出。每案寫出 `<report>/<case>/contract-blackbox/1/` 的五個來源檔與 `runner-observation.json`（`invariants: []`、`case_map` 指向凍結的案例表）；零 CLI 呼叫的案寫出 0 位元組觀測檔，由 T7B 判斷。
  
  身分分兩種視圖：envelope 的 `artifacts` 依 T7B 契約由 release manifest 複本對應；`identity["runs"]` 取自報告 `deployed_content` 起訖量測，供 `verify_run_identity` 核對實際執行的 release。release manifest 只讀一次，SHA 與凍結值不符時整側 INFRA、不啟動 pytest。不支援的平台、`extra_args` 中 `--verbose`／`-v` 以外的 token、`m.tools` 未凍結選定案 pytest session 執行期載入或執行的任一 repo 內測試碼時（`tests/contract_blackbox`、`tools/stage3`、`tools/uart_stdio_bridge` 三棵樹，以及 `tests/conftest.py`、`tests/ab_env.py`、`tests/liveguard.py`、`tests/resource_report_plugin.py`、`tests/resource_report.py`、`tests/windows_home_snapshot.py`、`realhw/deployed_content.py`、`scripts/rust/event_latency_measure.py`、`scripts/rust/p7_ab_report.py`、`scripts/rust/probe_daemon_version.py`，以及 s24 更新案 fixture 以子行程執行的 `scripts/rust/mkbundle.sh` 與它以 `python3` 呼叫的 `scripts/rust/check_test_hook_markers.py`、`scripts/rust/extract_com0com.py`、`scripts/rust/com0com_digest.py`；內容偏離由 T3 `verify_frozen` 重驗），在任何呼叫前整側 INFRA。`run_side` 依 bridge → contract-blackbox 的固定順序共用同一個期限，狀態依可核對 FAIL ＞ INFRA ＞ PASS 合併，rc 沿用 5B-1 的彙總規則，各 adapter 各掃一次殘留 daemon；`endpoints.json` 的 `ephemeral.endpoints` 擴及 contract-blackbox 的 CLI 觀測。新 notes 與 envelope `reason` 只記受控字串：例外一律經 `safe_text.exception_label`（型別名稱，`HarnessError` 加受控 code，型別名稱不是 Python 識別字時為 `Exception`），case id 與行程 comm 經 `token_label`／`name_label`（併入 main 的小 PR「T5B／T3 回傳文字不含例外字串」後套用其 R1～R9，`tests/test_stage3_no_exception_text.py` 的 AST 守門已涵蓋 `contract_blackbox.py`）。
  
  CLI 觀測寫入端 `tests/contract_blackbox/cli_observations.py`：呼叫開始時取號、完成後依號延後寫出（`call_index` 恆等於行號減 1）；逾時列 `rc:null, stdout:null, timeout:true`，其他例外只記型別名，行程結束仍未完成的呼叫記 `error:"incomplete"`；第一次取號即註冊 `atexit` flush，flush 之後才到的完成事件丟棄。`bb_harness.run_cli`、slice21 `Slice21Daemon.sw`、`bb_p7.cli_json`、`bb_l15.run_cli` 新增 keyword-only `observe`（預設 True），三個輪詢 helper 內部傳 False；凍結契約測試迴圈內的三處呼叫明示 `observe=True`，清單見 `tests/fixtures/cli_observe_loop_sites.json`；經包裝函式、lambda 或巢狀函式的呼叫也一律明示（次數取決於時序的輪詢為 False，固定次數為 True），`P7Rig.cli`、`P7Rig.wal_records`、`SwEnv.cli` 與測試內 `_row` 等包裝新增 keyword-only `observe` 往下傳，清單見 `tests/fixtures/cli_observe_indirect_sites.json`，凍結契約測試只加 `observe` 參數、nodeid 不變。未設 `SW_STAGE3_CLI_LOG` 時行為不變。
  
  `tests/resource_report_plugin.py`：設了 `SW_STAGE3_RUN_CONTEXT` 就驗證（不論有沒有 `SW_RESOURCE_REPORT`），通過時報告多一個選填的 `stage3_context`（`l1_results.schema.json` 同步加入，嚴格度比照 `l15_manifest.schema.json`），不合法則結束碼 2、不寫報告；`SW_STAGE3_CLI_LOG` 已存在時結束碼 2；sessionfinish flush 觀測寫入端，零呼叫時建立 0 位元組檔，寫入失敗使結束碼非 0。raw failure、phase、封存清單仍屬 T14B。
  
  SPEC-GAP：根 conftest 與 live guard 載入的產品碼（`sw_core`）、黑箱 harness 參照的 `serialwrap`／`serialwrap.py`／`serialwrapd.py` 不在凍結集合內，由 A/B manifest 的 artifact 身分處理；`mkbundle.sh` 建置時讀取的產品與契約輸入（`crates/`、`sw_core/`、`VERSION`、`contracts/`、`packaging/com0com/`）同樣不在測試碼凍結集合內，s24 更新案 fixture 自 checkout 建置的 bundle 與 A/B artifact 身分的關係待編排者裁決；contract-blackbox 不產生 invariant 證據，`safety_violations` 恆為空，不代表已做安全檢查；只觀測 CLI，以 env 指定、不在 argv 的 socket 不會進入 `ephemeral.endpoints`。N1a（宣告根）、N1b（正規化擴充）、N2（A 側配對包身分）、N3（A 側 NOT_APPLICABLE 與 verdict-only 清單）不在本 PR。
  
  已知限制：`p7-latency-noise-login-with-delay-and-noise` 唯一的 CLI 呼叫是輪詢（`observe=False`），本 adapter 產出的觀測為 0 筆；依擁有者 2026-12-12 裁決列入「只比通過與否」的零 CLI 具名清單，比較器接線於 N1b-1a，在此之前 T7B 會以缺少必要觀測判為證據不足。
- 交付 Stage 3 T5B 子 PR 5B-3：L2（TestPilot `serialwrap_regression`）與 L3（`python -m realhw`）suite adapter，以及兩個產生端的 Stage 3 輸入與報告欄位。
  
  adapter（`tools/stage3/suites/l2_regression.py`、`l3_realhw.py`，共用 `l23_common.py`）：`run_side` 依凍結 `cases.yaml` 把 regression 案分給 L2、realhw 案分給 L3（順序 bridge → contract-blackbox → regression → realhw，各 runner 只收自己的層）。本側要交給引擎的案例清單集中成單一參數，在執行前檢查之前決定。執行前檢查（任何外部命令之前）：explicit endpoint、凍結模板只讀一次並核對 SHA、模板可解析、`extra_args` 為空；L2 另核對 testbed 模板自帶的 `endpoint` 與 manifest 的 explicit endpoint 逐字相同（adapter 只覆寫 `serialwrap_exe`，plugin 的本側 CLI 由這個鍵帶 `--endpoint`），以及 bench lock、boards、`allow_destructive` 與授權／選案的一致性，L3 另核對 tier（含 `longrun` 拒收，OD-113）、`uart_kind` 必須是 native，並在本行程內載入凍結的 realhw 算出 tier 選案，必須與本側集合精確相等（單一案改用 `--only`）。L3 在 realhw 之前做監管檢查（`supervision-mode` 必須是 on-demand，systemd 兩個 scope 或 Windows 排程工作明確不存在），不成立或無法確認時 notes 以 `HARNESS_FAILURE_RETENTION_UNVERIFIED` 開頭。L2 以 `SW_STAGE3_TESTBED` 傳本側 testbed、只複製新出現且唯一的 `tp-*` 並核對 `report.json` 位元組；L3 的 realhw 報告直接寫到 `report_dir/realhw`，rc 2 為 preflight 拒跑。`regression-run.json`／`realhw-run.json` 在每條路徑都於建立最終結果之前寫出；寫入失敗時保留錯誤 note，原本非 FAIL 的結果改為 INFRA_ERROR、FAIL 保持 FAIL。身分列只取產生端量測（缺值留 None，不從 manifest 回填），daemon implementation 由每筆 live 量測交給共用分類器 `daemon_identity.classify`，全部一致才採用；`verify_run_identity` 的 L2／L3 分支兩側都依本側 manifest 宣告比對 implementation，另檢查 live 量測必須有起訖兩筆且都在安裝內（pid 改變不算違規），L1.5 分支不變。`endpoints.json` 的 L2／L3 持久端點列出 `m.endpoint`。L2 manifest 也要求 explicit endpoint（T3 與 schema）。
  
  產生端：realhw 與 regression plugin 都在選案前驗證 `SW_STAGE3_RUN_CONTEXT`（不合法時 realhw rc 2、plugin `PreflightRefused`，訊息只含型別名）；plugin 設了 `SW_STAGE3_TESTBED` 就只讀該檔，設了 context 卻沒設 testbed 時拒跑；plugin 報告補 `cli_identity`、`started_at_utc`、`daemon_identity`；兩者起訖量測用同一個解析後的 CLI 並補傳宣告的 daemon launcher，`daemon_live` 改為起點、終點各一筆；`realhw.drivers.SwCli` 新增選填 `endpoint`，設定檔有 `endpoint` 鍵時只有本側 CLI 呼叫帶 `--endpoint`（throwaway daemon 不受影響）。未設這些 env 與 `endpoint` 鍵時，選案、判定與 argv 與既往相同。
  
  D1 (a)（擁有者 12-19 裁決）：realhw 設定有 `endpoint` 鍵時，`p1-rst-daemon`、`p1-ho-persist`、`p1-hp-reorder` 的重啟驅動改為新增的 `drivers.EndpointDaemon`，以本側 daemon 的 on-demand `serialwrap --socket <path> daemon restart`（不帶 `--endpoint`、`--force-spawn`）重啟，前後以帶 `--endpoint` 的 `daemon status` 比對 pid，pid 未變或任一步失敗即回非 0；POSIX 上非 Unix endpoint 或起點 pid 取不到時不呼叫重啟。案例程式碼與 reason_code 不改，這是「不得改變判定語意」的例外。已知差異：`p1-rst-daemon` 在「restart 回 0 但 pid 未變」時，原本報 `systemd_restart_ineffective`，改報 `systemd_restart_failed`，兩者都是 FAIL、category 都是 environment。未設 `endpoint` 鍵時照舊使用 `sudo -n systemctl restart serialwrap`。
  
  D7 (a)（擁有者 12-19 裁決）：1.0.0 接受 L2／L3 安全違規「未檢查」。兩個產生端在 `meta.safety` 寫 `{"checked": false, "source": null}`，adapter 據此在 notes 記 `l2 safety not checked (s3:32)`／`l3 safety not checked (s3:32)` 並在身分填 `safety_checked: false`，不因此 INFRA；下游不得把空的 `safety_violations` 當成「已檢查無違規」，來源另案補。
  
  D8 (b)：L3 adapter 對 realhw 子行程設 `SERIALWRAP_CLI_BUNDLE_DIR` 為本側 CLI 的版本根，rm-topo 系列的容器改用本側 bundle 的 CLI；rm-live 的容器端仍使用容器內建的 `serialwrap`（SPEC-GAP，記在 `realhw-run.json`）。
  
  報告結果列的 `verdict` 缺漏、非字串或不在既有集合時，adapter 判 INFRA、不判 PASS；同一份報告另有 FAIL 時仍判 FAIL。
  
  L3 的監管探測與引擎共用同一個 suite 期限：每次探測前重算剩餘時間，用完就停止查詢並判 INFRA。
  
  本 PR 只交付 adapter 與產生端。正式 A/B 執行器（`tools/stage3/ab_runner.py`）的 L2／L3 層別防線仍在，拆除防線、執行 activate／deactivate 與改接 `compare_l2_reports` 屬後續的 T6-2。
  
  真實的 L2／L3 執行在實機進行，替身結果不代表任何實機 PASS；systemd／schtasks 的實際輸出、bench 上 `daemon restart` 的行為等列為實機驗收項（HW-01～HW-06）。
- 交付 Stage 3 T6-1 的 L1.5 Sequential A/B 執行器 `tools/stage3/ab_runner.py`：依凍結 manifest 的順序執行 A、B 與預先設定的複驗輪，逐側核對凍結內容、artifact 身分、實例新鮮度、UART 釋放與清理後 tree 不變；任一 abort 停止後續側別與複驗輪，並在可寫的輸出目錄寫出 `ab-report.json`。本次只做 T6-1：L2／L3 在任何命令之前以 `HARNESS_SUITE_INFRA_ERROR` fail closed，並於 5B-3 交付後由 T6-2 移除防線、補上其執行序、長跑分支與 T15 交接的其餘測試。
  
  行為語意：
  
  - **out_dir 防線**：已存在或位於 repo_root 內即拒絕（`HARNESS_MANIFEST_INVALID`）；POSIX 以 0700 建立，並分 ALLOCATED／SECURED 兩段安全邊界，確認安全前不寫入 context、報告或原始附件。
  - **harness 身分**：任何命令之前檢查；POSIX 拒絕 root、CAP_SYS_ADMIN 與無法讀取的身分資料。Windows 記 `checked: false`（SPEC-GAP，是否拒絕管理員權杖待評估，範圍含以系統管理員權限啟動的 WSL interop Windows 程序）。`not_before` 只取一次、`tool_revision` 只取一次並固定傳給每次凍結驗證。l2／l3 的層別防線在身分檢查前執行；非長跑不載入、不讀取或建立 OD-09 帳本與檢查點。
  - **事件模型**：所有可觀測結果追加到單一、只追加的事件序列，由純事件 reducer 依 `FAIL > BASELINE_INVALID > INFRA_ERROR > ABORTED > PASS` 決定全域 verdict 與 reason_code；側別、輪與 run 層結果都是這份紀錄的投影。報告為 schema v2，新增 `events` 與 `decision`（含勝出序號），事件只記型別與受控原因碼，不寫例外字串。
  - **FAIL 保全**：身分已驗證側別的產品 FAIL 與安全違規，在後續的 abort、釋放失敗、比較器錯誤、報告收尾錯誤或中斷下，最終仍是 FAIL；身分驗證未成功的側別，其逐案 FAIL 只留在 `unverified_failures`。T7 判出的可信差異失敗也登錄於頂層 `product_failures`。
  - **中斷語意**：`KeyboardInterrupt`、`SystemExit` 等非一般例外先入冊、再登記來源；依賴返回值與保存在同一敘述內擷取，保存之前被打斷就補做一次、保存之後不補做；已保存的違規或不完整結果不會被補做覆寫。收尾段（列冊、cleanup、結束時間）是有上限的重做迴圈，進入外部依賴之前的中斷不消耗外部呼叫；cleanup 外部最多呼叫 2 次，第二次只在第一次於返回值保存前被打斷，或以一般例外失敗後有例外使收尾段重做時發生。完成當側釋放與清理、寫出報告後，原樣重拋最先發生的原例外物件。
  - **報告**：SECURED 之後必有報告；報告組裝與原子寫入最多嘗試 2 次；run notes 去重。除 `required_cases_sha256`、`stage3_context`、`files`、`harness_identity`、`not_before` 與 run 層級 `notes` 外，每側加入 `round`，L1.5 的 `clean_violations` 改名為 `instance_fresh_violations`；`product_failures`、`unverified_failures` 記 `round` 與相對 `out_dir` 的 `report_ref`，另記 `safety_findings`。輸出前核實候選 context 複本與已執行側別的 `endpoints.json`，必要附件缺漏、非一般檔、無法雜湊或遍歷錯誤時 fail closed。
  
  T7B 變更：`ab_diff` 新增公開的 `collect_side_findings`，讓 T6 在沒有另一側報告或比較器失敗時，仍依 T7 同一套規則收集單側已驗證的產品 FAIL 與安全違規；它重用既有 loader 與判定函式，不改動 `diff_l15` 語意。收集記錄可附 `round` 與 `report_ref`，`side` 維持小寫。測試專用的 Git 快照、凍結輸入 patch 與 fixture-small 分母只存在於 `tests/fakes_suites.py` 的假 repo，產品路徑不縮小必要案例集合。
  
  已知限制（PASS 證據必須同時有 PASS 報告與 `run_ab` 正常返回）：
  
  1. 非一般例外在 except 第一個敘述之前到達時，原物件遺失，但結果不會是 PASS。
  2. 報告 rename 之後才到的中斷，磁碟上可能留著 PASS 報告而 `run_ab` 拋出例外。
  3. `jsonio` 未刪除暫存檔時留下 `ab-report.json.<隨機>.tmp`；報告本名只會是 INFRA 或不存在。
  4. 同一敘述內的位元組碼時窗。
  5. 驅動迴圈最外層回邊與離開點的第二個中斷會逸出 `run_ab`。
  6. 報告兩次嘗試都在寫入前被中斷時沒有報告。
  7. cleanup 第二次外部呼叫的成因（MY3）：若 `finish_owned` 在 cleanup 以一般例外失敗後，改讓其他段的例外逸出而重入共同出口，外部 cleanup 會多呼叫一次，現行測試判斷器不會攔下。此情形只在測試替身出現，正式的 `dut_state.cleanup_instance` 自行接住一般例外；即使出現，第一次失敗已記為 `INFRA_ERROR`，該輪不會判 PASS，多出的一次只刪除已比對過的暫存目錄。
  
  SPEC-GAP：L1.5 bridge runner 未提供 `daemon_status_version`，報告記 null 並註記未觀測；5B-2 合併前 contract-blackbox 必要案例尚無 runner，Step 4 彩排會 fail closed 並回報 INFRA_ERROR。
- 依 G3 將遺留義務範圍升為 schema_version 2：僅 stage=legacy 可使用 null item_id，非 legacy 列限 Stage 0～2 必要目錄義務；依 G4 新增精確七欄的 legacy_review_record，要求帶時區時間、來源雜湊及外層核定欄位相符，且只有 accepted 可通過。這修復 T14 changelog 記錄的兩項 SPEC-GAP：scope schema 不接受 null item_id／fixture 使用合成 ID，以及 review 附件細部結構未定義。G1（原始報告綁定）與 G2（legacy 來源清冊產生器）仍待後續處理。
  
  第 2 輪修正統一標準 Draft 2020-12 的數值語意（接受數值相等的 2.0／1.0，拒絕布林），收緊時間欄位的月日、時分秒與時區範圍，並明示 date-time assertion／parse_iso 的日曆檢查責任。畸形欄位驗證只有在 required_scope 結構有效時才比較其 case_ids，避免驗證中斷。
- Stage 3 T16-a1：Rust 端與契約認得「Python daemon 已退役」的 release manifest，未退役 manifest（Stage 1／2）的行為逐位元組不變。
  
  - 契約：`contracts/release_manifest.schema.json` 新增頂層 `retirement`（只允許 `{"python_daemon":"removed"}`）。stage `"3"` 時必帶標記，daemon 只能是 Rust launcher，不得帶 `python_cli_delegate` 或 daemon 的 `entry`／`runtime`／`package`；其他 stage 維持既有必填，且不得帶標記。另新增選填布林 `dev_build`。`x-catalog-revision` 升為 4。
  - `sw-proto`：`python_cli_delegate_entry` 改為 `Option`，新增 `Retirement`、`retirement()`、`python_daemon_retired()`、`validate_retirement` 與 `ManifestError::RetirementInconsistent`。不一致的退役 manifest 一律是解析錯誤，不降級為未退役。頂層 `dev_build` 帶了但不是布林時同樣是解析錯誤。
  - `serialwrapd` launcher：退役的 Rust manifest 直接執行 Rust daemon。被竄改成「退役標記加 python」時，stderr 印 `serialwrapd: INTERNAL_ERROR: python daemon retired by release manifest` 並 exit 2，不啟動 Python 子行程。新增 `resolve_launch`／`LaunchPlan`／`LaunchError`。
  - CLI：daemon 定位在退役 manifest 下一律跳過 manifest runtime。安裝驗證與 `version_pairing` 不核對 runtime、package、delegate，資產改核對版本根 `assets/skill/…`、`assets/profiles/**`。delegate 缺席時走既有 INTERNAL_ERROR，不新增錯誤碼。
  - doctor（BC-29，rust_only）：退役 manifest 下 `python`、`pyyaml` 為 `ok:true`、`advisory:true`，detail 為 `python daemon retired`，不執行 Python runtime 查詢。檢查項目的名稱、數量、順序不變。
  - Stage 3 A/B（`tools/stage3/ab_manifest.py`）：候選 B 帶 `dev_build` 鍵時回 `HARNESS_MANIFEST_INVALID`（D11 (b)）。
  
  建出 Stage 3 bundle（`mkbundle.sh --stage 3`）屬 T16-a2，不在本項。
- Stage 3 T16-a2：`scripts/rust/mkbundle.sh --stage 3` 建出 Python daemon 已退役形狀的候選 B（`--dev` 與 `--release-bundle` 都支援），Stage 1／2 的建包與 stdout（成功時只輸出絕對目錄）逐位元組不變。
  
  - Stage 3 版本根只有 `bin/serialwrap`、`bin/serialwrapd`、`assets/skill/SKILL.md`、`assets/skill/SKILL_WINDOWS.md`、`assets/profiles/**`、`release-manifest.json` 與 `SHA256SUMS`，沒有 `py/`、不建 venv。資產與監管雜湊以主機 `python3 -I -B` 匯入 repo 內的 `sw_core.release_manifest` 計算，演算法與輸入檔和 Stage 1／2 相同，所以 `contract_revision`、`target`、`components.assets`、`components.supervisor` 與 A 配對包逐值相等。
  - manifest 為 `stage:"3"`、帶 `retirement:{"python_daemon":"removed"}`，`components.daemon` 只有 Rust launcher 與 `code_fingerprint`，沒有 `python_cli_delegate`，產出後以 release manifest schema 驗證。`--dev` 建置另帶 `dev_build: true`（T3 拒收當候選 B），`--release-bundle` 建置不帶這個鍵。`--stage 3` 與 `--delegate-sentinel`、`--with-com0com`、`--with-com0com-fixture` 互斥（正式 Windows 包由 `mkbundle-windows.ps1` 附 com0com，不受影響），Windows target 沿用既有拒絕。
  - 新增 `--plan-only`：呼叫 `python3 -m tools.stage3 retirement bundle-plan`，向 stdout 輸出 bundle_plan 規則表的 JSON 後結束；不呼叫 cargo，也不建立或清除 `--out`，可搭配任何 `--stage`。一般建包（含 `--release-bundle --stage 1|2`）也在 cargo、Git 工作樹檢查與 `--out` 寫入之前先依同一張規則表守門，不合法組合以同樣的結束碼拒絕、不寫 `--out`；規劃 JSON 丟棄，成功時 stdout 仍只有絕對目錄。
  - 新增 `tools/stage3/retirement.py`（`MANIFEST_MARKER`、`load_retirement`、`bundle_plan`）與 `tools/stage3/__main__.py`（`retirement bundle-plan`、`retirement pre-rc-context`）。「1A～2.4、retired、非 dev」回 `HARNESS_RETIREMENT_INCONSISTENT`（exit 2）；錯誤輸出只含受控文字。
  - 預發佈 context 工具 `retirement pre-rc-context`：依 Stage 3 B 寫出 `candidate_context.load_run_context_bytes` 接受的七欄位檔，讓 B 經正式 loader 與 L1.5 adapter 跑通，不需記憶體注入。B 不是退役形狀、manifest 帶 `dev_build`（dev 建置）、manifest 不符合 release manifest schema（例如 daemon 仍帶 `entry`／`runtime`／`package`）、`SHA256SUMS` 與實際檔案不符或 `run_id` 格式不合時 exit 2 且不寫檔。**這份檔不寫入證據索引，不得作為出口證據。**
  
  不含 Windows Stage 3 建包與 archive 打包（T16-b）。
- 交付 Stage 3 子 PR N1a：非 bridge runner（`contract-blackbox`、`windows-native`）的實例根（instance roots）。L1.5 A/B 比較要把兩側 run 各自建立的暫存目錄替換成占位符；現行比較器只能由 socket／endpoint、`wal.wal_dir`、`mirror_path` 推導實例根，黑箱測試實際使用的根（`/tmp/swp7-*`、`/tmp/swp8-*`、`/tmp/sw21-*`、pytest basetemp）推不出來。N1a 讓產生端把這些根宣告在 `source/instance-roots.json`（`stage3-instance-roots.v1`：`{"schema_version","roots":[{"label","path"}…]}`，`roots` 可為空），比較端讀進來替換。
  
  比較端（`tools/stage3/ab_diff.py`）：`contract-blackbox` 與 `windows-native` 的每個 run 必須有 roots 檔，列入 `source_files` 並核對 SHA（缺少 → `missing source file: source/instance-roots.json`；`rust-l1` 不受約束，bridge 行為完全不變）。`label` 須符合 `^[a-z][a-z0-9_-]{0,31}$`，同一 run 內 label 與 path 皆不得重複；path 須為絕對、已正規化、不含 `..`、不以分隔符結尾，並拒收 `/`、`/tmp`、`/var/tmp`、`/dev/shm`、`/home`、`/root`、`/run`、`/var`、只有 1 個路徑段的根，以及該側報告目錄的祖先或等於它的根；違反 → `instance root invalid: <label>`。同一案兩側 label 集合不同 → 兩側都記 `instance root labels differ: <case>`；以上皆為完整性問題，判 INFRA，不判產品 FAIL；根證據不可信時（任一側 roots 文件缺少、雜湊不符或 schema 不合法，或有不合法項目、單側才有的 label、重複的 label／path），依編排者裁決 N1a-12 只用 roots 文件列出的字面值判斷（不猜路徑形狀）：可信 label 集合 T 內的根照常替換，其餘絕對路徑字面值為不可信；`argv`、`value` 的差異以「遮罩比較」（已知側命中不可信字面值即截斷、未知側在第一個絕對路徑的起點截斷：`X:\`、`X:/` 截在磁碟機字母上，否則截在第一個 `/` 或 `\`；磁碟機字母須符合左邊界（位於字串開頭，或前一個字元不屬於 `[A-Za-z0-9._-]`），不符合的 `X:`（例如 `file:/` 的 `e:/`）只是一般文字；截斷前的部分相同，或只有一側截斷時另一側在其後緊接 `<ROOT`、`/`、`\` 或符合左邊界的 `X:\`／`X:/`）判斷是否與根有關，與根有關者標為未核實，其餘差異（獨立的值差異、結構差異、其他 kind）維持原判；同一呼叫只要有一處獨立差異就回報一筆 verified 差異，全部與根有關才回報一筆未核實差異；建立不可信字面值時先去掉結尾的 `/` 與 `\`（去掉後成為空字串或只剩 `X:` 就保留原值）；G2 判斷兩側 argv 是否相等時，與根有關的 argv 差異視為相等（該 argv 差異本身仍是一筆與根有關的差異）；Windows 磁碟機字母的替換不分大小寫。替換範圍是 argv 每個 token（含 `--opt=value`）與回應中所有字串值，物件的鍵不替換；只在路徑段邊界、單次掃描由長到短，占位符為 `<ROOT:label>`；既有推導出的根與 `<ROOT>` 占位符保留，推導根與宣告根同一路徑時以宣告根為準。`normalize_response` 新增 keyword 參數 `roots: Sequence[tuple[str, str]] = ()`（`(label, path)`），原有的 `instance_root` 參數不變。沒有登記到的暫存路徑照原樣比較，比較器不猜測補上。
  
  產生端：`tests/contract_blackbox/instance_roots.py` 為登記表（固定模組名 `sw_stage3_instance_roots`），`bb_harness.register_instance_root(path, kind)` 登記、`isolated_env`（`iso`）、`bb_p7.P7Rig`（`p7`）、`p8_fixtures.SwEnv`（`p8`）、slice21 `start_daemon`（`s21`）建根處呼叫它；label 為 `<種類>-<登記序號>`，同一路徑只登記一次。`tests/resource_report_plugin.py` 於 sessionfinish 把 `--basetemp`（label `basetemp`）與登記的根依序寫入 `SW_STAGE3_INSTANCE_ROOTS` 指向的檔案，寫入失敗使結束碼非 0；未指定 `--basetemp` 時只列已存在的預設 basetemp。巢狀 pytest（`bb_l15` 的 pid namespace 子行程會繼承 env）只有最外層寫目標檔：外層於 sessionstart 以 `SW_STAGE3_INSTANCE_ROOTS_PARTS` 宣告暫存目錄，子 session 各以 `O_EXCL` 佔用一個 part 檔寫入自己的根，外層結束時依啟動順序合併（同一路徑只留第一次；子 session 的 label 依種類接續外層計數重新編號，其 basetemp 為 `child_basetemp-<n>`）後移除目錄；殘留的舊 env（目錄已不存在或標記不符）視為外層。**未設 `SW_STAGE3_INSTANCE_ROOTS` 時 `tests/contract_blackbox/**` 的任何行為都不變**（不登記、不載入登記表、不建檔）。adapter（`tools/stage3/suites/contract_blackbox.py`）每案以系統暫存目錄下的短路徑 `--basetemp` 啟動 pytest（案例結束後移除）、設 `SW_STAGE3_INSTANCE_ROOTS=<run>/source/instance-roots.json`，並把 roots 檔列入 `source_files`（由五個來源檔增為六個）。plan 的 `normalize_response` 段註明 `roots` 參數與 `<ROOT:label>`，`test_adapter_reports_follow_t7b_observation_contract` 加「宣告根」情境。
  
  `contracts/**`、`behavior_changes.yaml`、`cases.yaml` 不動；N1b（正規化擴充、欄位層級登記）、N2（同 CLI 的 A 配對包）、N3（NOT_APPLICABLE 與 verdict-only）不在本 PR。
- 交付 Stage 3 子 PR N1b-1a 與 N3（擁有者 2026-12-18 裁決：N1b-1a 啟用 `l15_case_scope` 後，比較器要求 A 側寫 NA 紀錄、零 CLI 案不得有觀測，adapter 端必須同時到位，故合成一張 PR）。N1b-1a：L1.5 A/B 比較器（`tools/stage3/ab_diff.py`）開始套用 `contracts/ab_normalization.yaml` 的既有正規化規則，並加入「只比通過與否」清單、逾時列，以及比較器端的 NOT_APPLICABLE（NA）規則與 B 對 B（bb）模式。實作者識別：`claude-opus-5-5`（設計 §6.6：`reviewed_by` 追加的審查者不得與此相同）。
  
  正規化（R-M1～R-M7）：順序固定為 R-M8 (a) 完整性 → 實例根替換、`mappings`、`volatile_keys`、`identity_values`、具名轉換 → 比較。`mappings` 的 `apply_to` 為封閉集合（`non_null_string`、`non_null_int`、`non_null_number`、`int_list_elements`、`loopback_endpoint`），型別不符的值原樣比較，null 對值仍是差異；`consistent` 映射以 `:n>` 結尾的占位符依同側首次出現順序編號，保留值之間的關聯；`argv_value_options` 列出的選項值（如 `--cmd-id`）與回應共用同一組編號。`identity_values` 只在值等於該側已核實 release manifest 的宣告值時換成 `<FIELD>`。`value_transforms` 只能選用內建的 4 個具名轉換：`embedded_decimal`（`<NUM>`）、`log_filename_timestamp`（`_<LOG_TS>.log`）、`wal_ready_nonce`（解碼後的 `__READY__<hex>` 換成 `__READY__<NONCE>`；確實替換時 `crc32`、`len` 改為 `<CRC32>`、`<LEN>`）、`human_source_client`（`human:<HUMAN_CLIENT:n>`）。WAL 記錄的 13 個欄位只准既有的 `wall_ts`、`mono_ts_ns`、`cmd_id` 三條映射，`wal_ready_nonce` 只綁 `payload_b64`、`human_source_client` 只綁 `source`（F-14）；規則檔出現未知鍵或違反上述限制時以 `HarnessError` 中止。`normalize_response` 單獨呼叫時不知道命令與 release manifest，只套用不限命令的具名轉換。
  
  WAL 記錄完整性（R-M8 (a)）：`log tail-raw` 回應的每一筆 `records` 都在 nonce 轉換之前驗證 `payload_b64`（嚴格 base64）、`len`、`crc32`；不符 → 該側完整性問題 `wal record integrity: <case> call[i].records[j] <base64|len|crc32>`，該筆記錄原樣保留、不套轉換，它的差異不得核實。U-27（編排者 2026-12-12 裁定第 2 項）：套用 `mono_ts_ns` 映射之前，該值須為非負整數且不是 bool，逐側、逐個已執行 run 判定，不依賴 A/B 配對（A 側 NA、配對失敗的 run 也檢查）；B 側違反記產品 FAIL `wal record format: <case> call[i].records[j] mono_ts_ns`（來源未核實時為未核實 FAIL），A 側違反記 A 側完整性問題（INFRA）。
  
  只比通過與否（V-1～V-6）：`l15_case_scope.verdict_only` 與 `required_case_ids` 的交集只比 `verdict`，`source/cli-observations.ndjson` 必須存在、0 位元組且 SHA 已核實；清單案有觀測 → `verdict-only case has cli observations: <side> <case>`。0 位元組的 NDJSON 讀為零列（不再記 `empty NDJSON row`），清單外的零觀測案照舊記 `missing required observation`。逾時列（T-1～T-4）：`{"argv","call_index","rc":null,"stdout":null,"timeout":true}` 兩側同為逾時視為相同，逾時對有 rc 為 `kind:"rc"` 差異，形狀不合 → `missing required observation: source cli_observations[i].timeout`；帶 `error` 的列 → `cli observation error: <型別名>`（完整性）。
  
  NOT_APPLICABLE 比較器端（NA-1～NA-9、NA-13）：`l15_case_scope.not_applicable.a_side` 只適用 A 側、`both_sides` 適用兩側；清單案以 `<case>/contract-blackbox/1/runner-observation.json`（`stage3-runner-observation.v1`、`verdict:"NOT_APPLICABLE"`、`not_applicable.{list,l15_case_scope_sha256}`，run 目錄只含此檔）表示未執行，清單 SHA 綁本次規則檔的 `l15_case_scope` 內容；NA 案不配對、不產生差異，記入輸出的 `not_applicable`。非清單案出現 NA 紀錄、清單案有執行結果、紀錄不合法或清單 SHA 不符皆為完整性問題。`diff_l15` 新增 keyword-only 參數 `mode`（`"ab"` 預設、`"bb"` 只供 B 對 B 量測：`a_side` 不適用、`registered` 必須為空），輸出新增 `mode`、`rules_sha256`、`l15_case_scope_sha256`、`verdict_only_cases`、`not_applicable`。`tools/stage3/ab_verdict.py` 的 `combine` 判定表不變，只在 L1.5 diff 的 `mode` 不為 `"ab"` 時一律回 `INFRA_ERROR`（`bb-mode diff is measurement only`）。
  
  `contracts/ab_normalization.yaml` 追加 `l15_case_scope`（`verdict_only` 7 案、`not_applicable.a_side` 8 案、`not_applicable.both_sides` 1 案，皆為擁有者點名；`verdict_only_observed` 隨 N1b-2），`approved_revision` 4 → 5，既有 `mappings` 不變，`reviewed_by` 留非實作者審閱的紀錄位置。plan 的 T7B 段與 T7 `combine` 判定表同步。欄位層級登記（`CaseChanges`、`ab_fields`，N1b-1b）與 `verdict_only_observed`（N1b-2）不在本 PR；adapter 端的 NA 紀錄產生（N3）見下段。
  
  NOT_APPLICABLE adapter 端（N3，NA-10～NA-12、NA-13 的 adapter 對應）：`tools/stage3/suites/contract_blackbox.py` 的 NA 清單只取自 `m.tools` 以單檔項目 `{path, sha256}` 凍結的 `contracts/ab_normalization.yaml`（只被樹項目涵蓋不算）；讀一次位元組、SHA 等於凍結值才解析，清單形狀與清單 SHA 沿用比較器的同一組函式。規則檔未以單檔項目凍結、讀不到、雜湊不符或 `l15_case_scope` 形狀不合時整側 `INFRA_ERROR`，不啟動任何 pytest。依 manifest 的 side 角色（不依 label）：`baseline` 對 `not_applicable.a_side` 與 `both_sides` 清單案、`candidate` 只對 `both_sides` 清單案不啟動 pytest，只寫 `<case>/contract-blackbox/1/runner-observation.json` 的 NA 紀錄（`not_applicable.{list,l15_case_scope_sha256}`，run 目錄只含此檔）；NA 案不產生 notes、rc 與身分列，suite 狀態只由實際執行的案彙總（NA-11）。B 對 B 量測兩次都以 `candidate` 角色產生，`a_side` 案兩次都照常執行。`verdict_only` 清單案照常執行，pytest 沒有 CLI 呼叫時觀測檔為 0 位元組（adapter 不另判 INFRA）。`tools/stage3/suites/__init__.py` 的 `verify_run_identity`（NA-12、U-13）新增逐案檢查：L1.5 contract-blackbox 案缺身分列時記 `run identity missing: <case>`，免列的只有本側依同一份凍結清單適用的 NA 案，清單無法確立時不排除任何案；bridge 案維持原判定。測試替身 `tests/fakes_suites_blackbox.py` 的 `verdict_only` 清單案預設零 CLI 觀測（0 位元組觀測檔），與真實 pytest 一致；替身 manifest 以單檔項目凍結規則檔的位元組複本。plan 第 5B 段裁決第 10 項旁加註：contract-blackbox 的 A 側 NA 比照 cargo 先例。
- 交付 Stage 3 子 PR N1b-1b：L1.5 A/B 比較器的欄位層級登記（擁有者 2026-12-11 裁決：absolute_only BC 只登記實際會不同的欄位，同一回應的其他欄位照常比較，整案吸收移除；2026-12-12 裁決第 1 項：不做 drop_elements，只有三種語意）。只交付登記**機制**；`contracts/behavior_changes.yaml` 的實際 `ab_fields` 內容與 revision 前進屬 N1b-3，`verdict_only_observed` 屬 N1b-2，本 PR 都不動。實作者識別：`claude-sonnet-5-5`。
  
  BC 的選填鍵 `ab_fields`（`tools/contracts/catalog.py`）：新增 `_BC_OPTIONAL`，只允許 `ab_participation == absolute_only` 的條目（F-1）；每一項為封閉鍵集 `cases`、`commands`、`match`、`path`、`reason`，`match` 只接受 `any`、`present_only_in_a`、`present_only_in_b`（已撤回的 `drop_elements` 與 `where`、`side`、`element_contract`、`adjust` 一律記問題）；`path` 為回應根起算的點分路徑，物件鍵限 `[A-Za-z0-9_]+`，`*` 只比對清單索引，不接受 `call[i]` 前綴、空段、`**` 或其他字元；路徑首段為 `records` 時記問題（F-13 靜態）。`commands` 有鍵時才限定命令（空清單等於沒有任何前綴可符合，不吸收）。`ab_fields[].cases` 與 `case_ids` 彼此獨立，`case_ids` 全檔唯一的既有檢查不放寬。`BehaviorChange` 新增帶預設值的 `ab_fields` 欄位，`schema_version` 維持 1（舊檔照樣合法）。
  
  載體（`tools/stage3/ab_verdict.py`）：`case_changes()` 回傳 `CaseChanges`（dict 子類，鍵值語意不變：case → 主要 BC），另帶 `field_scopes`（change → `FieldScope` 序列，只含有 `ab_fields` 的條目）；形狀不符、或 `ab_fields` 出現在非 absolute_only 的條目為比較器錯誤。`combine` 判定表不變，只在 diff 帶 `field_scope_notes` 時把它們併入 notes（診斷，不影響判定）。
  
  比較（`tools/stage3/ab_diff.py`）：處理順序為 R-M8 (a) 完整性 → 正規化與 G2 → 欄位範圍遮罩 → 比較（F-3），被遮罩的節點從兩側移除，同一回應的其他葉節點照常比較。`present_only_in_b` 只在 A 缺該節點或為 null、B 有且非 null 時遮罩（`present_only_in_a` 對稱）；範圍只在 `cases` 含該案、且（有 `commands` 時）兩側邏輯 argv 都以其中一個前綴開頭時生效；只有 `kind == "value"` 的差異能被吸收（verdict、call_count、argv、rc 含逾時不能，F-2）；多個 BC 的範圍可同時命中同一路徑（F-7）。F-6：`registered_change` 只指派給 `diff` BC 的案（reason 仍為 `both-scope change differs`），absolute_only BC 的 `case_ids` 不再整案吸收，未被遮罩的差異是未登記差異；N1b-1b 合併到 N1b-3 之間，原本靠整案吸收過關的案會判 FAIL（預期，彩排紀錄註明）。路徑最後一段為 `*`（清單元素）的位置不處理：移除清單元素會移動索引，等於 drop_elements，所以這種範圍不命中、差異保留。F-13 執行期：遮罩的子樹含同時帶 `payload_b64` 與 `crc32` 的 WAL 記錄形狀物件、或路徑穿過這類物件時，該遮罩不生效、差異照常產生。`diff_l15` 只在 `isinstance(case_changes, CaseChanges)` 時讀 `field_scopes`，plain Mapping 視為沒有欄位範圍（fail closed）；`mode="bb"` 且 `case_changes` 帶欄位範圍時 `HarnessError`（NA-13 補半）。輸出新增 `waivers_applied`（逐案 `{"change","scope","matched"}`，只列實際遮罩過節點的範圍）與 `field_scope_notes`（`unused field scope: <BC>[<i>]`、`field scope cannot waive WAL records: <BC>[<i>]`，只作診斷）。
  
  plan 的 T7B 輸出契約、T7 判定表（absolute_only 的整案略過改為欄位範圍命中者略過）與 `case_changes` 介面同步；`tests/fakes_ab_diff.py` 的資料契約說明同步。
- 交付 Stage 3 N2：同 CLI 的 A 配對包 builder（`scripts/rust/mk_ab_pair.py`）與 A 側身分／清點接線。
  
  builder 輸入已建好的候選 B bundle（daemon 為 rust，stage 為 `rust-2`、`rust-2-dev` 或 `3`）與 HEAD 等於 B 的 `git_revision`、工作樹乾淨的 checkout（`--py-bundle` 傳入已建好的 Stage 1 bundle 根，省略時在 checkout 以既有 `mkbundle.sh --release-bundle --stage 1` 產生），輸出扁平、不含 symlink 的 A 包 bundle 根：`bin/serialwrap`、`bin/serialwrapd` 是 B 的逐位元組複本，Python 部分逐檔移植，manifest 以 Stage 1 manifest 為底只改寫 CLI／launcher 的 SHA256 與 `stage: "ab-pair"` 並新增 `ab_pair`，另寫差異清單 `ab-pair-sw-core-diff.json`／`ab-pair-sw-core.patch`（對 `v0.4.1`）。來源核對全部靜態：`sw_core` 兩份副本與 `serialwrapd.py` 逐檔對 git tree 的 blob，`code_fingerprint` 由 builder 自 git blob 以 `sw_core/version.py` 的同一演算法計算，不匯入任何受檢樹；venv 不得含 re2；輸入端的位元組碼快取一律剝除（不開啟、不複製），staging／產物一律禁止快取與 `.pth`／`sitecustomize`／`usercustomize`／`.pyo`；PyYAML 逐檔對 `RECORD` 且須為釘版 6.0.3；不在輸入樹上啟動任何行程（git 與 mkbundle 除外）。結束碼：0 成功、2 輸入不合法、3 配對不成立、4 環境不合、5 來源或部署樹不符、6 mkbundle 失敗（不產生 `--out`）、1 內部錯誤；除 stdout 最後一行 JSON 外不輸出例外字串。
  
  新增 `tools/stage3/ab_pair_tree.py`：V-1～V-6 單向雜湊鏈（`ab-pair-tree.json`→`ab-pair.json`→`release-manifest.json`，外部錨點為 A/B manifest 凍結的 manifest SHA，`SHA256SUMS` 為衍生檔）與標準函式庫樹雜湊（含 symlink 目標）的唯一實作，builder 與 adapter 共用。contract-blackbox adapter 在 baseline 側設 `SW_STAGE3_DAEMON_PAIR_MANIFEST`（candidate 側明確移除），並對宣告為 `ab-pair` 的 A 側在啟動前與全部案例結束後各清點一次（不符整側 INFRA，說明只含受控字串）。slice21 `check_artifact_identity` 新增 keyword-only `proc_root`，設了該環境變數時改驗 A 配對包的 runtime（`/proc/<pid>/exe` 與其 SHA256、`cmdline` 對 manifest entry）；未設時行為與先前逐位元組相同。A/B manifest 載入新增縱深檢查：A 側不得帶退役標記或自稱 stage 3。plan 的整合契約 3 與 OD-113 移植驗收註明 builder、錨點來源規則與信任邊界。
  
  SPEC-GAP：真實 A 包的 doctor 動態 pairing 測試（`tests/test_stage3_ab_pair_runtime.py`）需要真實候選 B 與 checkout，本機未提供時 skip，待 T6 彩排環境以 `SW_AB_PAIR_REAL_*` 實跑；Stage 3 形狀候選 B 的互通測試（U-26）依設計由 T16-a 與本項後合併的一方補；Windows 版隨 5B-4。
- 新增 Stage 3 D-PR0「A 側身分基礎」：`realhw.deployed_content.live_daemon` 的量測列新增 `argv`（POSIX 讀 `/proc/<pid>/cmdline` 以 NUL 還原，保留空字串參數；讀不到為 null，且不算量測錯誤；只記 argv、不記環境變數），並新增關鍵字 `proc_root`（POSIX，預設 `/proc`），讓合成的 `/proc` 與實際行程走同一個量測函式。Windows 的 `argv` 暫填 null（待 5B-4）。不升 `deployed-content.v1`，`measure()` 文件欄位不變；`tests/acceptance/l15_manifest.schema.json` 的 `liveDaemon` 新增選填 `argv`（字串陣列或 null）。
  
  新增共用分類器 `tools/stage3/daemon_identity.py`，只做行程實測分類：輸入一筆 live 量測、本側 release manifest 與 bundle 根目錄，先依 manifest 的 `entry[0]` 指向 runtime 或 launcher 只套用該分支（比 realpath、SHA，python 分支再比 argv），輸出 `(implementation, reason)`；缺 argv 時 python 分支 fail-closed。分類器認得 Stage 3 退役形狀（manifest 沒有 entry／runtime，只有 launcher；判別為 stage 為 "3"、退役標記成立且 daemon 不帶 entry 與 runtime，走 rust 分支比對 launcher），其他缺 entry 的情況一律 fail-closed。分類器不讀宣告的 implementation、也不知道啟動 prefix（這兩項守門仍屬 P-11）。本項不改任何呼叫端，也不改 slice21 harness 的 P-11；新增 `tests/test_stage3_daemon_identity.py`。
- Stage 3 A/B 改以逐列的案例處置表 `contracts/stage3_case_disposition.yaml`（`approved_revision: 1`，schema 在 `tests/acceptance/stage3_case_disposition.schema.json`）決定每個（出口, 平台, 案）的處置：FULL、VERDICT_ONLY、NA_A、NA_BOTH、EXTERNAL。
  
  - **取代 `l15_case_scope`**：處置表取代 `contracts/ab_normalization.yaml` 的 `l15_case_scope`。原 16 列遷移為 Linux L1.5 的 VERDICT_ONLY／NA_A／NA_BOTH 列；規則檔移除該節，`approved_revision` 升為 6，再帶這一節即以未知鍵拒收。
  - **分母不縮**：處置檔逐列明列分母鎖的全部 280 個三元組。缺列、鎖外列、重複列一律拒收整個檔，不補 FULL。
  - **非 FULL 列的必填欄**：缺 `reason`／`decision_ref`／`alt_coverage`，或 EXTERNAL 缺地點與計分模式，一律拒收。
  - **唯一 loader**：比較器、判定器與 L1.5 adapter 都經 `tools/stage3/disposition.py` 讀 `m.tools` 凍結的處置檔。A/B runner 不直接呼叫處置模組，而是把 run manifest 與凍結的 case 列交給比較器（`diff_l15` 的 `frozen_manifest`、`frozen_cases`），由比較器在 `round.diff_l15` 依賴內讀取；manifest 沒有凍結處置檔時不授予任何 NA／VERDICT_ONLY 例外。
  - **執行前選案**：處置在選案、preflight 與 spawn 之前生效。
    - 不交給引擎的（側, 案）不呼叫引擎、不選節點或情境、不啟動子行程，改寫 NA 紀錄。
    - 反向守門：處置規定不跑的案出現執行證據時，記 `disposition violated: <side> <case> executed`，該側 integrity 失敗。
  - **NA 紀錄 v2**：NA 紀錄改為 `stage3-runner-observation.v2`，帶處置碼與處置檔 SHA，任何 runner 都適用；v1 NA 紀錄不再接受。
  - **計分**：
    - NA_BOTH 缺替代證據、EXTERNAL `pre_release` 時出口 INCOMPLETE。
    - EXTERNAL `post_release` 該列永遠 `EXTERNAL_PENDING`。無證據、有效且地點相符的 PASS 不擋出口；有效且地點與 bundle 都相符的 FAIL 使出口 FAIL；地點不符的 PASS 只留 note；地點不符的 FAIL 與任何格式不合的證據（含 bundle 不符、`bundle_sha256` 不是 64 碼小寫 hex）使出口 INCOMPLETE。外部 FAIL 由結構化旗標判定，不比對 note 文字。
    - `external_evidence` 的鍵不是本出口的 EXTERNAL 列時，出口 INCOMPLETE。
    - `a02_extra_nodes` 未證明時一律擋出口，不論該列處置。
    - L1 結果摘要必須帶 `platform`，只採等於本出口平台者。
    - NA_A 的 B 側 FAIL 即 FAIL；B 側 SKIP／ERROR 不解決該列。
    - `artifact_under_test.daemon=source_commit_build` 只能 NA_A。任一側有 `source_commit_build` 元件時，dev bundle manifest 的 `git_revision` 必須等於 B 側已核實 release manifest 的 `git_revision`（兩側都與 B 比）；B 側沒有已核實的 release manifest，或其 `git_revision` 不是 40 碼小寫 hex 字串（含 `[]`、`{}` 等非字串值），即判不符，比較器不拋例外。
  - **`execution_location` 與分段組合**：run manifest 新增選填 `execution_location`（缺值為 EL-1）。
    - 單段比較只輸出各（列, 側）結果與「不屬本段」清單，`combine` 不以單段判出口 PASS；該段 runner 報告為 INFRA_ERROR／`HARNESS_CASE_SET_INCOMPLETE`（待組合，不是比較器錯誤）。
    - `ab-report.json` 新增 `exit_item_id`、`execution_location`，側別列新增 B 候選的 `git_revision`。
    - 出口組合函式 `ab_verdict.assemble_exit` 只接受呼叫端組好的記憶體內分段；四個條件全部成立才組合，否則記 `segment assembly: <原因>`，出口 INCOMPLETE。讀段報告、證據索引收錄與 L1 結果帶 commit 的正式轉接留給後續項目。單段執行永遠不判出口 PASS。
    - 每段比較輸出自帶的地點、出口與平台必須與外層宣告及本出口相同；採用的 VERDICT_ONLY 例外必須恰為處置表在該地點授予的集合，否則記段組合問題。`diff_l15` 輸出新增 `exit_item_id`、`platform`（未凍結的嚴格模式為 `null`）。
    - 選填段輸入 `run_status`（該段 runner 在比較之外的判定）依 runner 優先序只會讓該段更嚴重；形狀不合即段組合問題。
    - 逐列 FAIL 只採該段 `combine` 核實的 B 側產品失敗；未核實的 FAIL 保留該段 INFRA，A 側 FAIL 為基線無效。出口優先序與 runner 相同，FAIL 最優先。
- Stage 3 D-PR1b：L2（TestPilot `serialwrap_regression`）與 L3（`python -m realhw`）suite adapter 依凍結的案例處置表選案（機制設計 DP-6、DP-10）。
  
  兩個 adapter 在任何檢查、寫檔與外部命令之前算出本側要交給引擎的案（`execution_plan` 的結果與本 runner 分到的案取交集；共用邏輯在 `tools/stage3/suites/l23_common.py`）。本側不跑的案在預設地點寫 v2 NA 紀錄，寫入失敗時本側 INFRA；本側一案都不跑時不呼叫引擎、不做引擎前檢查與監管探測。處置表已凍結但讀不到、SHA 不符或不合規時本側 INFRA，不退回沒有處置表的行為。沒有凍結處置表、或本出口全為 FULL 時行為不變。
  
  L3 在處置表拿掉部分案、且剩下的集合不等於 tier 選案時（擁有者 2026-12-19 裁決 (a)），依 tier 順序逐案 `--only`：監管檢查與寫 config 只做一次，整段共用 suite 期限；單一案的啟動失敗、逾時、preflight 拒跑或報告不可核對只讓本側 INFRA，其餘案照常執行，可核對的 FAIL 不遺失。各案原始報告保存在 `realhw/cases/<id>/`，`realhw/report.json` 由它們合成（`merged` 記 `stage3-l3-merged.v1` 與各原始報告的 SHA256，缺報告的案不補列）；每次呼叫各一筆身分列，`realhw-run.json` 的 `runs` 陣列記每一次呼叫。
  
  L2 與 L3（含單次執行與逐案執行）的引擎逾時後，現存報告照常核對：可核對的 FAIL 保留並使本側 FAIL，逾時的非 FAIL 不當成有效結果。
  
  比較器讀 L2／L3 的 NA 紀錄與改接合成檔屬 T6-2；本側集合為空時的身分核對屬 D-PR3。
- func-test 的 `cli.ndjson` 每列帶 op 脈絡與命令關聯欄位（Stage 3 機制設計 r4 D-PR2a，bridge 比較路徑的產生端）：呼叫前寫入 `op_id`、`parent_op_id`（parallel 子步驟為所屬 parallel 步驟）、`step_index`、`action`、`op_kind`（`cmd submit`／帶 `--cmd-id` 的 `cmd status`／其他帶 `--cmd-id` 的子命令，以固定對照表決定）、`cmd_ref`、`poll.key`／`poll.attempt` 與代入前的 `argv_template`；前導 `daemon status` 標 `__preamble__`、收尾 `daemon stop` 標 `__teardown__`。輪詢改由 runner 在呼叫點以 `PollSpec(key, attempt, until)` 宣告，6 個輪詢 handler 依 `_cli` 回傳的 `final` 離開迴圈。回應衍生的 `cmd_origin`（只在 `op_kind=submit` 的列）與 `poll.final` 由 `cli_run` 在逾時、空輸出或非 JSON、正常回應三個分支都於落盤前經 `annotate` 併入同一列，每次呼叫恰好一列；`annotate` 失敗時該列仍落盤並帶 `annotate_error`。各 handler 的成功、失敗與逾時判定不變，不帶新參數的呼叫落盤列與先前相同。
- Stage 3 L1.5 A/B 的 bridge（func-test）比較端改依產生端標記的 op 脈絡比較，並由逐案報告決定每側的 PASS／FAIL（Stage 3 機制設計 r5 §2.②、DP-9）。
  
  - **輪詢折疊**：只折疊 `cli.ndjson` 中宣告了 `poll` 的呼叫，每個 `(op_id, poll.key)` 留最後一次。沒有宣告的呼叫逐筆計數，數量不同記 `call_count`；只有一側輪詢記 `poll_presence`。
  - **配對**：依 `op_id` 配對，parallel 子步驟不受完成順序影響。argv 比代入前的 `argv_template`。差異路徑由 `call[i]` 改為 `op[<op_id>].call[k]`／`op[<op_id>].poll[<key>]`（只限 bridge，其他 runner 不變）。
  - **命令關聯與 parallel 終態**：以 `cmd_origin`／`cmd_ref` 關聯 submit 與查詢，parallel 內各命令的終態五欄（`status`、`error_code`、`partial`、`recovery_action`、`exit_code`）改以 parent 為單位比無序集合，記 `outcome_multiset`。終態取最後一筆有效觀測，之後的查詢失敗不覆蓋它，查詢失敗本身仍在自己的 op 比較。
  - **fail-closed**：缺標記、標記互相矛盾、孤兒查詢、重複來源、關聯欄位不合格、與同一列的 argv 或回應矛盾，或 `annotate_error`，一律令該側 `integrity=false`，不猜歸屬。
  - **身分核對**：adapter 在每個 bridge run 目錄寫入本側 `release-manifest.json` 副本。比較端核對它與 manifest 宣告的 SHA、CLI SHA、起訖兩棵部署樹，並以 `tools/stage3/daemon_identity.py` 分類每一筆 `daemon_live`；func-test 自報的 `implementation` 標籤不參與判定。身分值遮罩因此對 bridge 生效。
  - **PASS／FAIL 來源**：可核對的 FAIL 即使沒有 `comparison.json`，也歸為 B 側產品失敗或 A 側基線失敗，不再降成 INFRA；比較檔寫 PASS、損壞，或 case／run 身分不符時也一樣（後兩者另記為該側完整性問題）。VERDICT_ONLY 案須有可核對且 `gate_eligible` 的 PASS，比較檔可以不存在。其他情形記 `bridge verdict evidence insufficient`，該側 `integrity=false`。
  - **「可核對」規則只留一份**：由 L1.5 adapter 抽成 `tools/stage3/functest_evidence.py`，adapter 與比較端共用。
- Stage 3 D-PR3「A 側身分」（Stage 3 機制設計 r4 §2.① DP-10、DP-12 與 §2.③ ID-2、ID-3、ID-4、ID-6、ID-7，接縫 S-E、S-G、S-H、S-I、S-J）。Stage 3 兩側的 CLI 都是 Rust、label 都是 `rust-*`，光看 label 分不出 A 側跑的是不是 Python daemon，所以改以每次啟動的實測身分逐筆核對兩側。
  
  測試台端（只有設了對應的 `SW_STAGE3_*` 環境變數才生效；都沒設時行為不變）：
  
  - **daemon 身分列（ID-4）**：設了 `SW_STAGE3_DAEMON_ID_LOG` 時，PyDaemon、slice21、slice22 與 P8 `SwEnv` 每次啟動在 `health.ping` 成功後寫一列 `realhw.deployed_content.live_daemon` 的量測，加上 `role`。量測不到或寫不出去時，停掉該 daemon 並讓測試失敗。
  - **受測與輔助 daemon（ID-6）**：`start_daemon`／`check_artifact_identity` 新增 `role`，跨行程用 `SW_STAGE3_DAEMON_ROLE`。沒宣告的一律當受測 daemon，不由 prefix 推斷；目前只有 `verify_bundle` 為探測版本而啟動的 daemon 宣告為 `auxiliary`，它不套 A 配對包規則，但仍核對是所選的 artifact。
  - **P-11 改成三層**：宣告守門、啟動入口守門留在 harness，行程實測改用共用分類器 `tools/stage3/daemon_identity.py`。既有 6 個向量與未設配對環境變數的 3 個向量結論不變。
  - **以 daemon 實作分支（ID-7）**：`bb_harness` 新增 `daemon_is_rust()`，依 `SW_STAGE3_SIDE_ROLE` 與 `SW_STAGE3_DAEMON_IMPLEMENTATION` 判定；處於 Stage 3 卻缺其中之一或值不認得時直接報錯，不退回 CLI label。P7 的 login 不交錯、SC-30 子情境、re2 探測與 login 延遲雜訊四處改用它；`rust_only` 依 side role，`rust_daemon_only`、`needs_py_daemon` 依 daemon 實作。確實以 CLI exit code 分支的三案登記在 `tests/contract_blackbox/stage3_label_branches.yaml`。
  - **建置紀錄（S-G）**：設了 `SW_STAGE3_SOURCE_BUILD_LOG` 時，`update_bundles`（元件 `cli`）與 `cross_stage_bundles`（元件 `daemon`）對每個 dev bundle 寫一列 manifest 路徑、SHA 與 `git_revision`。
  
  比較與判定端：
  
  - **兩側都核對實測身分（ID-3、ID-4）**：L1.5 不再「只在預期 Rust 時才比」。contract-blackbox 讀每案的 `source/daemon-identity.ndjson`，bridge 讀 `deployed_content.daemon_live`；每一筆受測 daemon 都要經共用分類器判為本側 manifest 宣告的實作，否則記 `daemon implementation mismatch: <case>`。已執行的 blackbox 案沒有受測 daemon 的身分列時記 `daemon identity missing: <case>`，bridge 沒有量測時記 `deployed daemon unmeasured: <case>`（L2／L3 沒有逐案列，字串不帶案例）。runner 自報的標籤不再用來判定 daemon 是哪一種實作（同側各 run 的標籤仍須一致）；`auxiliary` 列不判定。
  - **受測物是來源 commit 建置的案（DP-12）**：處置登記 `daemon: source_commit_build` 的案改核對 daemon 位於本次建置目錄內。adapter 把建置紀錄收成 `source/source-build.json`；同一元件可有多筆，每一筆的 `git_revision` 都要等於 B 的 revision，`manifest_path` 重複時拒收。
  - **NA 側不得有執行證據（DP-10）**：不執行的一側出現 daemon 身分列時，記 `disposition violated: <side> <case> executed`。
  - **執行地點的環境佐證（S-I）**：非預設地點的 L1.5 段必須由 `SW_STAGE3_EXECUTION_EVIDENCE` 提供佐證檔（`stage3-execution-evidence.v1`：地點、映像 ID 或 VM ID、旗標摘要）。缺漏或與 manifest 宣告不符時整側 INFRA，不啟動任何子行程。EL-4（本機靜默窗）沒有映像或 VM，佐證改為 `cpu_count` 與 `loadavg_1m_start`，起始 1 分鐘負載不得高於 CPU 數；出現映像、VM 或旗標欄位時拒收。
  - **單案身分缺漏不影響其他案**：某一案缺身分列、缺量測或實作不符時，只有該案的 FAIL 與安全違規列入 `unverified_failures`；同側其他已核實的 FAIL 照常登記（B 側為產品 FAIL，A 側為 baseline）。CLI／daemon SHA、release、context、部署樹等整側級違規，認不得的違規，以及核對沒完成時，仍是整側全部未核實。不論哪一種，該側都不算通過核對，仍記 INFRA 並停止後續側別；中斷後的補登用同一個判斷。
  - **L2／L3 本側沒有案要執行時不要求身分列**：依凍結的處置表判斷，不是依「身分列是空的」。
  - **`s24-upd-guards` 由 NA_A 改為 VERDICT_ONLY（OD-124）**：前提 ID-6 已交付，A 側開始執行這一案。處置表 `approved_revision` 前進為 3，分布為 FULL 216、NA_BOTH 34、NA_A 18、VERDICT_ONLY 10、EXTERNAL 2。
  
  已知限制：
  
  - `s24-upd-rollback-cross-stage` 的 A 側仍不執行（NA_A）：該案兩側受測的都是測試自建的 Rust daemon。
  - 「依 label 分支須登記」的靜態守門只掃同一模組，跨模組 helper 不在範圍內。
  - Windows 的行程身分（ID-5）屬 5B-4。
  - daemon 啟動即崩潰的案留不下身分列，它自己的 FAIL 列為未核實；若同側沒有其他已核實的 FAIL，該輪判 INFRA（不會是 PASS）。
  
  已知差異（ID-2a）：daemon 的 argv 若以相對路徑帶 `.py` 腳本，P-11 原本以檢查者的工作目錄解析後比對，現在一律判為 cmdline 不符（fail-closed）。配對包的 launcher 以絕對路徑啟動 runtime，不受影響。另外，配對 manifest 的 `entry` 為空串列時由接受改為拒收。
- 案例處置表 `contracts/stage3_case_disposition.yaml` 依擁有者裁決寫入全部非 FULL 列，`approved_revision` 升為 2。280 列的分布：FULL 216、NA_BOTH 34、NA_A 19、VERDICT_ONLY 9、EXTERNAL 2。比較器、判定器與 adapter 的程式未改。
  
  - **Windows gap 批次（OD-123）**：24 列（L1.5 2、L2 8、L3 14）記 NA_BOTH，替代覆蓋指向 Linux 同案或 Windows 承接案；案例不刪、分母不變。
  - **逐案暫記（OD-123）**：10 列（3 列 NA_A、7 列 NA_BOTH）在 `reason` 寫明「暫記」，Windows 第一次實跑後逐列定案。
  - **G1 未量四案（OD-124）**：
    - `s24-sup-systemd-runtime` 記 VERDICT_ONLY，執行地點 EL-3。
    - `s24-upd-guards` 在 ID-6 合併前暫記 NA_A（cli 用 `source_commit_build`，EL-2）。
    - `s24-upd-rollback-cross-stage` 記 NA_A（daemon 用 `source_commit_build`，EL-2）：只看 B 側結果。
    - `p7-latency-noise-control-latency-under-flood-with-events` 維持 FULL，改在 EL-4 安靜時段執行。
  - **EXTERNAL（OD-125）**：Windows 的 `l15-transport-disconnect` 與 `sm-04-device-unplug` 記 EXTERNAL、`post_release`。
  - **其他**：cargo 類 5 案與 `ev-01-spawn-handler` 的 Windows 列記 NA_A；`win-task-72h` 記 NA_BOTH（擁有者特批）。
  - **coverage_map 多登記節點（DP-11）**：Linux L1.5 出口的 5 列登記 `a02_extra_nodes`，共 11 個 nodeid（含各參數）；同一候選、同一平台的 L1 結果須逐節點 PASS，該列才算覆蓋。
    - `s24-flash-holder-gone`、`s24-mcu-rpc-shapes`、`s24-sup-systemd-runtime`、`s24-upd-rollback-cross-stage` 各 1 個。
    - `s24-upd-guards` 7 個（4 個測試函式，其中兩個有參數）。
  - **守門測試**：`tests/test_stage3_ab_contract_scope.py` 新增資料守門測試，逐項釘住上列裁決；另由 `coverage_map.yaml` 與 L1 鎖推導 `a02_extra_nodes`，要求與處置表完全相等。
  
  已知限制（交 T14B）：目前沒有程式核對 `alt_coverage.kind: exit_row` 的替代覆蓋。31 列 NA_BOTH 用這個形式，全在 Windows 出口；在 T14B 完成前一律未解決、出口 INCOMPLETE（fail closed，不會誤判 PASS）：
  
  - **L1.5（6 列）**：`ab_verdict.assemble_exit` 一律記 `NA_UNRESOLVED`，不看被引用列的結果；該出口因此不會判 PASS（其他證據全部通過時為 INCOMPLETE）。
  - **L2（8 列）、L3（17 列）**：`assemble_exit` 目前只支援 L1.5 出口，這兩個出口的處置計分尚未實作；替代覆蓋要在實作時一併處理。
- 新增 Thala `cargo-test` gate `cargo-unit`（`.thala/gates/cargo-unit.json`，`revision` 1）：非必要（`ship_required: false`），只有改 Rust 的 claim 在 spec 中引用它時才會執行；擁有者 2026-12-15 裁定「Rust 項目的 spec 列入」。`how_to_execute` 為 `cargo test --locked --all-features --no-fail-fast --tests`（`--all-features` 提供 `test-fakes`，`--tests` 因 `sw-com0com-helper` 只有 bin target 而不用 `--lib`；範圍不寫 `-p`／`--workspace`，由執行器的 `scope=changed-crates` 決定，有任何改動落在 `crates/<crate>/` 之外即退回全 workspace），`--` 之後以 `--skip` 跳過 6 個在 Thala 容器內一定或可能失敗的測試（`handoff_then_successor_never_double_held`、`default_cli_update_scope_cannot_bypass_foreign_daemon`、`uds_mode_0660_baseline`、`resolve_tcp_gai_matches_python`、`tcp_refused_and_gai_and_timeout0_match_python`、`non_root_holder_scan_permission_does_not_block_open`；原因為需要 CI 先建好的 bundle、需要可 chgrp 的附加群組、結果取決於外部 DNS、容器內實測失敗等，PR CI 與 Linux 主機仍會執行）；`required_environment` 另設 `SW_TEST_PYTHON` 指向容器內含 `jsonschema` 的虛擬環境。容器內 cargo 強制離線，改動 `Cargo.lock` 後需先更新 Thala 的 image 才能跑這個 gate。說明與本機重現見 `docs/thala-gate.md` 的 `cargo-unit` 一節。
  
  契約測試 `tests/test_thala_cargo_gate.py`（`memory_only`，只讀檔、不啟動子行程）鎖住：定義檔各欄位與 `required_environment` 逐行內容；建置參數恰為上列四項且不得含 `-p`／`--workspace`／`--lib`；`--` 之後只有成對的 `--skip <名稱>`，名稱集合必須恰好等於測試檔內的具名對照表（名稱 → 原因）；每個 skip 名稱在 `crates/**/*.rs` 中函式名包含該字串的 `fn` 定義恰好一個且帶 `#[test]`（libtest 的 `--skip` 是子字串比對，這同時防止改名後 skip 悄悄失效與誤 skip 到其他測試）；文件的 `cargo-unit` 一節必須列出每個 skip 名稱與原因。比對函式各有反例自測（對照表多／少一個名稱、改名、子字串撞名、缺 `#[test]`、環境多／少一行等）。
  
  不動 `sw_core/`、`crates/`、`.github/workflows/`、`tools/`、`.thala/gates/pytest-memory.json` 與 `pytest_memory/`，也不改外部可觀察行為。
- 新增 Thala worktree-exec gate `pytest-memory`（`.thala/gates/pytest-memory.json`、`.thala/gates/pytest_memory/`）：在同一行程內以 `pytest.main` 執行 `memory_only` 測試子集（由 marker 選取，並排除 `process_rpc`、`posix_pty`、`windows_native`、`windows_com`、`physical_uart`、`supervisor_runtime`、`interactive_desktop`；另有擁有者 2026-12-15 裁定的唯一路徑排除 `--ignore-glob=tests/test_stage3_*.py`，寫成單一具名常數 `IGNORE_GLOB`，Stage 3 A/B 工具測試由每張 PR 的 GitHub CI 全套 pytest 補驗），整段不啟動 python 或 shell 子行程；pytest exit 5（子集為空）判失敗，basetemp 建在 worktree 外。說明與本機重現步驟見 `docs/thala-gate.md`，契約測試見 `tests/test_thala_gate.py`（含以 gate 的真實參數對真實 `tests/` 做行程內 `--collect-only` 的檔案層級檢查，與拿掉該參數的對照組）。
  
  測試基礎設施：`tests/liveguard.py` 的 `snap_daemon()` 在探測 systemd 前先以 `shutil.which("systemctl")` 判斷，找不到 `systemctl`（例如 Thala 容器）時把 system／user 兩個 scope 視為不可達、不啟動子行程；有 `systemctl` 的主機行為與 argv、例外處理完全不變。`tests/test_liveguard.py` 新增三個案例（無 systemctl 不得呼叫 `subprocess.run`、無 systemctl 時 RPC 探測照舊、有 systemctl 時兩個 scope 的呼叫不變），並讓既有四個 `snap_daemon` 測試明確宣告「systemctl 存在」，使其不依賴執行主機是否安裝 systemctl（斷言未改）。
  
  子集內的 marker 修正（斷言與測試本體不動）：實跑發現 59 支「標 `memory_only` 卻啟動子行程」的測試與 `test_slice21_wal_s1w_import.py` 整檔（模組層 import 時就執行 `git rev-parse HEAD`，整檔依賴 git 歷史）會讓 gate 判失敗或在容器內因沒有可解析的 `.git` 而失敗，已改標 `process_rpc`：`test_docker_upgrade.py`（21 支，以 python 直譯器執行 YAML 探測）、`test_p7_gate_report.py`（14 支，`git`／`bash p7_gate.sh --dry-run`）、`test_functest_harness.py`（7 支，`serialwrap --version`、`regen_lock.py`）、`test_event_latency_measure.py`（3 支）、`test_check_p4_cases.py`（2 支，`python -m pytest --collect-only`）、`test_functest_oracles.py`（2 支，`regen_lock.py`、`git ls-tree`）、`test_p7_ab_report.py`（2 支）、`test_stage0_wal_av_sim.py`（2 支）、`test_rust_ab_blackbox_1b_identity.py`（4 支）、`tests/contract_blackbox/test_mcu_flash_parity.py`（2 支）。模組層原本帶 `memory_only` 的檔案改為模組層只留平台 marker、逐支標註（資源 marker 不得模組層與函式層混用）；`test_p7_gate_report.py` 同時移除已不需要的 `RESOURCE_AUDIT_WAIVERS`。
  
  另外：`test_state_path_injection.py::test_empty_state_path_does_not_fallback` 改在 `tmp_path` 下的專用目錄當 cwd 執行（產品對空 `state_path` 以 cwd 建暫存檔；原本在唯讀 cwd 會拋 `OSError` 而非預期的 `FileNotFoundError`，可寫 cwd 時則會在 repo 根目錄建立再刪除暫存檔），斷言不降低並加驗 cwd 無殘留。`test_file_transfer.py::test_pull_default_local_path` 改在暫存目錄內執行（原本會把 `config.txt` 寫進 repo 根目錄，唯讀 worktree 會 `OSError`），並加驗檔案內容。`test_changelog_fragments.py` 維持對 policy engine（`policy_check`）的硬匯入：它屬於 p7_gate／s21_gate 凍結必要集合，缺必要依賴必須是收集錯誤，不得轉成 skip；`tests/test_thala_gate.py` 新增回歸測試鎖住這點。因此 gate 的 Python 環境必須安裝與 CI 相同的 policy engine（見 `.github/workflows/tests.yml` 的安裝步驟）。
  
  不動 `sw_core/`、`crates/` 與外部可觀察行為。

### Changed
- Rust daemon 的人機仲裁閘門納入半行（BC-27，issue 264，0.5.2 起；Python 0.4.x 不變，照舊會黏行）：raw owner console 或其回放送出、沒有以 CR、LF 或 Ctrl-U 結尾的 human 位元組開啟半行（與 BC-22 共用 `human_raw_line_open`），非 passthrough 的 session 有半行在途時視同 human 行在途，agent 命令的等待、到期 `SESSION_BUSY`、卡住 `pending_human` 與 self-test／file.push／file.pull／interactive_open 立即忙碌全部沿用，不新增 `detail.reason` 與 META 欄位。半行在按 Enter、按 Ctrl-U、Ctrl-C 之後出現 prompt 候選、既有的 human 行歸零事件時結束；程式執行中按的鍵在 human 行結案後等 200 ms，依讓該行結案的 prompt 候選判定（shell 在 prompt 之後重新顯示了文字才維持在途，與 `prompt_regex` 有無行尾錨點無關），這段期間不算卡住、不判到期；板子的回應早於寫入結果回報時，回報當下立即以現有 RX 補判，不等下一批 RX；換成新連線之後才到的舊寫入結果，不改動新連線的 human 行與半行；`interactive_send` 送 Ctrl-U、CR、LF 立即清行、送 Ctrl-C 等 prompt，但不開半行。已知限制：退格刪光或方向鍵叫出歷史仍算半行；shell 不重新顯示的 type-ahead 仍可能黏行；終端機自動回覆也算 human 按鍵。
- Rust daemon 不再無聲刪除離線 console 已收下的 deferred 輸入（BC-28，issue 355，0.5.2 起；Python 0.4.x 不變，照舊無聲刪除）：agent 命令執行期間進入 DeferredBuffer 的 human 輸入，若 console 在 replay 前因斷線、`session.console_detach`、reap 或 prune 離線，到最後一個 CR 或 LF 為止的完整行（line-buffer console 在登入 probe 窗口內的整行亦同）保留至原本的 replay 點，以 `human:<原 client_id>` 送出、保留原 secret 遮罩並照一般 human 回放進入人機仲裁閘門；console 紀錄與 ownership 仍在離線當下移除。結尾殘片（`client_gone_fragment`）、離線 30 秒內未送出（`client_gone_expired`）、BC-02 失效點（沿用其 reason）與連線世代改變（`connection_changed`）一律丟棄（lane 已收下但尚未送出的孤兒回放遇失效點同樣記錄；line-buffer console 的孤兒整行被 line 上限或 arbiter 拒收時記 `line_overflow`／`line_rejected`，human TX backlog 溢位清掉孤兒回放時記 `backlog_overflow`），每次恰寫一筆 WARNING 與一筆不含輸入內容的 `console_input_rejected` WAL META（`items=1`）；lane backlog 延後移除 console 紀錄時仍在實際離線當下切割並起算 30 秒，與回放撤銷放回前端的情形下每段輸入只送出一次或記錄丟棄一次（回放出列後 client 才離線者，失效時照實際 reason 記錄，放回前端時照 O2 切割殘片）；line-buffer 孤兒整行任一來源分段在密碼窗口內收到即整行以 secret 處理；整行交給命令佇列但還沒開始執行時仍算未送出，同樣受 30 秒與失效規則約束（逾時不執行，命令以 `SESSION_BUSY` 結束；失效、沖刷、取消或出列被拒各恰記錄一次）。lease 失效（stash）清除 deferred 時原本只記 WARNING，改照同一規則切割與記錄。沒有孤兒輸入時不排計時器、行為與輸出不變。
- Rust 登入流程的每一個 regex 等待（prompt、login、password、post_login_cmd 後、READY 的 nonce 與 prompt、console unlock）改為先比起點之後視窗文字經 `clean_text` 清理後的結果，再比原文，任一命中即命中（issue 356，BC-26，0.5.2 起；Python 0.4.x 只比原文）：自訂 profile 的 `[ \t]*$` 收尾可比到 CRLF／CRCRLF 行尾；以多行模式（`(?m)`）行尾錨定的 regex，在 prompt 或 login 提示後換行接 log 時不再錯過（issue 361 的一部分）。非多行的 `$`（例如出貨 shell 範本 `.*[$#] $`）只認視窗尾端，以及 log 接在 prompt 同一行的情況，仍會錯過（本條單獨的限制；同版的 BC-31～BC-33 另行處理，見各條）。副作用：清理後的比對對象是整段等待視窗，行尾錨定的 regex 會命中其中任一完整行，READY probe 前已印出的 prompt 行可滿足 READY 的 prompt 步驟，送 post_login_cmd 前的 CLI prompt 行可滿足其後的等待。新增 `RxShared::wait_for_regex_cleaned_first_cancellable`（只給登入流程用，file transfer 的等待不變）與 `crates/sw-core/tests/i356_login_wait_cleaned.rs`；`login_fsm_full` 以 `BC26_DIVERGENT_ROWS` 登記與 golden 不同的 `login_fsm_scenarios:046`（虛擬耗時 15.0 秒變 0.0 秒，結果與 TX 序列不變）。
- 發布流程的 GitHub Release 頁面內容改由腳本產生，不再使用 `gh release create --generate-notes`（issue 357）。新增 `scripts/rust/release_notes.py`（只用標準函式庫、不連網、不呼叫 `gh`）：正式版 `vX.Y.Z` 的頁面內容取自 `CHANGELOG.md` 對應版本的 dated 段落，之後附固定的安裝說明連結；RC 的頁面內容取自 git 中該 tag 的 `changelog.d/`，含「相對上一個 RC 的變更」與「相對上一個正式版的變更摘要」，第一個 RC 明寫是第一個，再接既有試裝說明。
  
  正式 tag 對應的版本在 `CHANGELOG.md` 沒有 dated 段落、段落是空的、`changelog.d/` 還有未收斂的 fragment，或內容超過 GitHub 的 125000 字元上限時，產生步驟在建立 Release 之前失敗並說明原因與修正指令，不再發布沒有變更說明的正式版。「從 RC 轉正」（`promote-rc-assets`）與「沒有 RC 直接發布」（`publish`）使用逐字相同的產生步驟，內容與失敗條件一致；`publish_rc_assets.sh` 改以產生的內容建立 RC 頁面。資產清單、檔名、`SHA256SUMS`、promote guard 放行範圍與各 job 的觸發條件不變。發布程序見 `docs/rust-refactor/procedures/release-notes.md`。
- Rust CLI 的 `serialwrap session recover` 在 RPC 回 `ok:true` 但 session 沒有進入 `READY` 時改回結束碼 2（issue 362，擁有者裁決 OD-117，0.5.2 起），讓只看結束碼的呼叫端能分辨 recover 是否成功。依序套用：`ok` 不是 `true` → 2（不變）；`session.platform == "passthrough"` 的所有 `ok:true` → 0；`recovered` 為布林 `false`、`action == "REATTACH"`、`released` 為布林 `true` → 2；其餘 `ok:true` → 0。欄位缺漏或型別不符視為不符合該列；endpoint 解析失敗與崩潰仍回 1。只改 CLI 結束碼，RPC 回應、stdout 與 stderr 逐位元組不變，其他子命令不受影響。同步更新 contract blackbox 的 4 處 Rust 側斷言（REPROBE `recovered:false` 改為 2，Python 側維持 0）、`docs/serialwrap-spec.md` SC-34、README 兩語段與 `docs/rust-refactor/stage2-release-install.md` 第 7 項；新增 `crates/sw-cli/tests/recover_exit.rs`。
- Rust 命令完成判定把散在 `CompletionEvaluator` 的 prompt 候選判斷抽成不依賴時鐘、I/O 與 rig 狀態的純函式分類器（行為不變），並新增 `crates/sw-core/tests/i363_364_guards.rs` 的 6 支守門測試，為 issue 363 與 issue 364 的後續批次鎖住現行行為。
- Rust 一般 agent `line` 命令恢復靜置觀察期 Q，並加上飢餓上限 C（issue 363，BC-30，0.5.2 起）：prompt 候選須再靜置 Q（公式值，115200 約 55.6 ms；0.5.1 為 0）才完成，輸出中途的 prompt 樣式內容不再一出現就提早完成。console 持續印 log、間隔短於 Q 時，改在命令 TX 之後第一個合格候選的發布時刻起滿 C（500 ms，且不小於 2Q，不可設定）之後，以第一個可採用的快照照 Q＝0 的分類採用，`command_prompt_decision` META 的 `reasons` 帶新值 `quiet_starved`；之後出現的候選不重新起算；但安靜滿過 Q、當時沒有合格候選且停在完整行時，改由下一個候選重新起算。`completion_regex`、`background`、login／ready probe、self-test、recover、檔案傳輸、passthrough、interactive 與 reboot 不加任何等待；期限優先、human 否決、`=>` 否決與 stdout 裁切規則不變。
  
  - 已知代價：平時每筆 `line` 命令多等 Q；持續印 log 時每筆約多 C，結果多為 `partial=true` 並夾帶 prompt 之後的 log 行；輸出持續超過 C、且中途有 prompt 樣式行時仍會提早完成；期限早於上限的命令仍以期限結算。
  - 期限到時合格候選還在（包括期限當下停在半行 log），回 `PROMPT_TIMEOUT`、`partial=true`，不送救援鍵、session 不降級、不沖其他 agent 的佇列；從來沒有候選、或候選已被後續輸出推翻者照舊送救援鍵。輸出極端（很長、不換行、每次都停在 prompt 符號附近）以致期限前檢查不完時，無法確定有沒有候選，也不送救援鍵。
  - 持續印 log 的 console 上，以 Ctrl-U 清掉半行之後的第一筆命令可能等滿期限；要避開可改送 Ctrl-C 並等 prompt。
  - Q 與 C 不套用於人機仲裁閘門與 `pending_human`：兩者在 0.5.2 維持 RX 發布當下結案。
  - `line` 命令的 `command_prompt_decision` META 恢復帶七個靜置觀測欄位（24 欄），以中間候選完成者也會寫。
  - 新增 `crates/sw-core/tests/i363_quiet_starvation.rs`（情況表 A01～A14、B01～B04、C01～C09 與補充列）。
- Rust daemon 新增人機仲裁閘門（BC-27，issue 364，0.5.2 起；Python 0.4.x 不變）：raw owner console 或其回放的 human 行被 UART 接受後、尚未出現批 0 分類器的 prompt 候選前，所有 agent 命令留在佇列（`accepted`、零 TX），human 輸入照常即時送出，human 行結束後依既有排序執行、期限自命令 TX 完成起算；BC-22 的 pending_human 改以同一分類器結清；prompt 後還有未完成尾行的中間候選要等尾行補完才算，DeferredBuffer 回放開啟 human 行時，停在回放之後的命令同樣等待。到 `min(最後一次 human TX + 10 秒, 第一次被擋 + 60 秒)` 仍在途時，命令以 `SESSION_BUSY` 結束並附 `detail={"reason":"human_line_in_flight"}`（`done_at` 為到期時刻），self-test、file.push、file.pull 與 interactive_open 則立即回同樣的忙碌；`contracts/rpc_schema.json` 的 CommandRecord 新增選填 `detail`，並新增 WAL META `command_human_arbitration`（`wal_meta_events.schema.json` catalog revision 12）。已知限制：human 輸出中途的 prompt 樣式行會讓閘門提早打開；分次 type-ahead 在第一個 prompt 候選就打開閘門。
- Rust daemon 新增 human 行卡住時的非錯誤結果 SESSION_PENDING（BC-27，issue 364，0.5.2 起；Python 0.4.x 不變）：human 行在途，且距最後一次 human TX 已達 10 秒時，新送到的受管 agent 命令不執行、不排隊，`command.submit` 立即回 `ok:true`、`status:"pending_human"`，並附 `detail={"reason":"human_line_stuck","idle_s":<秒>,"recommended_action":"resolve_human_line"}`；命令紀錄同樣以 `pending_human` 結束（終態、零 TX、不占佇列額度、不可取消），並寫一筆 WAL META `command_human_arbitration`（`outcome:"pending"`）。可信 human 來源、passthrough 與最後一次 human TX 不明時不算卡住；self-test、file.push、file.pull 照第一張回 `SESSION_BUSY`；`session.interactive_open` 在卡住時放行，且 human console 的 lease 可立即以 soft preempt 取得（`soft_preempted:true`，不受 60 秒 human 活躍視窗限制；沒有 human 行時 60 秒的保護照舊），讓 agent 以 lease 送按鍵排除，`interactive_send` 不重計閒置時間。已在等待的命令不受影響，照原本的期限結束。`serialwrap cmd submit` 收到 `pending_human` 時結束碼為 2。`contracts/rpc_schema.json` 的 CommandRecord `status` 新增 `pending_human`，`command.submit` 結果新增選填 `detail`；func-test、regression 與延遲量測工具的終態集合同步加入 `pending_human`。
- `tests.yml` 的 Linux pytest job 拆成兩個平行 job：`pytest`（預設安裝，無 google-re2）與新增的 `pytest-re2`（先安裝 google-re2 再跑，覆蓋 #91 的 re2 線性引擎路徑）。原本兩遍整套 pytest 串在同一個 job，release PR 時已約 4 小時 22 分，Stage 3 T6-1 的測試檔讓每遍再多約 45 分鐘，job 實際超過 GitHub hosted 的 6 小時上限而被中止；依擁有者 2026-12-12 裁決拆成兩個平行 job。
  
  覆蓋不變：兩個 job 的 pytest 命令列（含所有 `--deselect`）逐字相同，只差有無 re2。Stage 3 證據索引逐提交檢查、L1 必要集合鎖只增檢查與 Stage 3 分母鎖只增檢查留在 `pytest` job，鎖檢查維持 `!cancelled()` 條件；兩個 job 互不等待（無 `needs`），因此 PR #278 要求的「第一遍紅時第二遍仍要跑」自然成立，兩個 job 都沒有 `continue-on-error`。`pytest-re2` 是新的 PR check 名稱，分支保護若設有必要檢查須由擁有者另行加入。
  
  同步把釘住「同一 job 兩遍」的 `tests/test_rust_ci_workflow.py` 與 `tests/test_gate_pytest_argv_alignment.py` 改為驗證新的平行結構（兩個 job 存在且無 `needs`、命令列逐字相同、google-re2 只在 `pytest-re2` 且先於 pytest 安裝、鎖檢查只在 `pytest` 並維持 `!cancelled()`、無 `continue-on-error`），並加入 40 個對 workflow 的破壞案例（含 `pytest`／`pytest-re2` 的步驟序列釘死），每個都必須被拒絕。`release.yml` 的 publish job 仍是同 job 兩遍，不在本次範圍。
- `release.yml` 的 `publish` job 把兩遍整套 pytest 拆成兩個平行測試 job，比照 PR #366 對 `tests.yml` 的拆法：新增 `publish-pytest`（預設安裝，無 google-re2）與 `publish-pytest-re2`（先安裝 google-re2 再跑，覆蓋 #91 的 re2 線性引擎路徑）。原本兩遍串在 `publish` 同一個 job，`tests.yml` 的同樣結構已實際超過 GitHub hosted 的 6 小時上限而被中止；`publish` 只在 tag push、正式版、無有效 RC 的回退路徑才執行，風險相同，依擁有者 2026-12-13 裁決拆開。
  
  覆蓋不變：兩個測試 job 的 pytest 命令列（含所有 `--deselect`）與測試相依安裝，和 `tests.yml` 的 `pytest`／`pytest-re2` 逐字相同；兩個 job 的 `if` 與 `publish` 逐字相同（含 `github.event_name == 'push'`，`workflow_dispatch` 補件路徑與 RC tag 都不觸發）、互不等待（無 `needs`）、沒有 `continue-on-error`。相較原本的 `publish` job，兩個測試 job 另設 job 層 `permissions: contents: read` 與 checkout 的 `persist-credentials: false`，讓只跑測試的 job 不持有 workflow 層 `contents: write` 權杖，權限範圍與 `tests.yml` 一致。測試相依不再含 `build`（沒有測試依賴它），改由 `publish` 的「安裝 build 相依」步驟安裝。
  
  發布安全：`publish` 的 `needs` 加入兩個測試 job，`if` 維持不變且不得加入 `always()`、`!cancelled()` 等狀態函式，保持 GitHub 預設的隱含 `success()`，因此任一測試 job 失敗或被略過時，`publish`、`publish-windows-exe`、`publish-linux-bundle` 與 `publish-windows-bundle` 都不會執行。`publish` 其餘步驟順序不變：驗證 tag、安裝 build 相依、build wheel、建 Release、上傳；job 名稱 `publish` 保留，下游 job 的 `needs: publish` 不變。
  
  同步在 `tests/test_rust_ci_workflow.py` 新增 `_assert_release_publish_split` 結構不變式與 63 個對 `release.yml` 的破壞案例（每個都必須被拒絕，含三個 job 同時加 `always()`、三個 `if` 同時以 `||` 放寬、兩個測試 job 同時改成同一個錯誤命令列、re2 安裝搬進 `publish-pytest`、舊的單 job 兩遍結構等；`publish`、`publish-windows-exe`、`publish-linux-bundle` 的 `if` 釘成原條件 literal，不只比對子字串），並強化 `tests/test_gate_pytest_argv_alignment.py`（release 兩個測試 job 的命令列逐字等於 CI 且 `--deselect` 精確，`publish` 零條 pytest）、`tests/test_release_workflow.py` 與 `tests/test_release_rc_workflow.py`（補件與 RC 不觸發的 job 清單納入兩個測試 job）。`docs/rust-refactor/inventory/10-gaps.md` 的 release publish 流程描述同步改為新結構。
- `recover_not_ready` 的 action 比對改為直接比對字串常值 `"REATTACH"`，取代為了繞過錯誤碼稽核而寫的 `to_ascii_uppercase` 加 `eq_ignore_ascii_case` 組合；`emitted_codes` 稽核允許清單新增 `REATTACH`（session.recover 回應的 action 值，不是 RPC 錯誤碼）。結束碼行為不變。
- `tests/test_config_profiles.py` 內 YAML 字串的 `\s` 改為 `\\s`，消除 invalid escape sequence 的 SyntaxWarning；執行期字串內容與測試行為不變。

### Fixed
- Rust daemon 的 PTY console 在 ConsoleHub 收養前就被 detach 或 close-all 時，關閉請求不再落空（issue 354，0.5.2 起）：hub 記下「收養前已關閉」的 client（標記數有固定上限，命中即移除），並以 close-all 世代快照核對收養命令，命中者丟棄未收養的 PTY（master 與 slave keepalive 一併釋放），不再持續收到 session 全部 RX 或佔住 PTY；行為與 Python 基線一致。TCP Telnet 與 com0com 由 hub 自己建立，不受影響。新增 `crates/sw-core/tests/hub_close_before_adopt.rs` 與 `crates/sw-daemon/tests/i354_console_close_before_adopt.rs`。
- 持續印 log 的 console 上，登入步驟的 prompt 被緊接的 log 蓋掉時不再必然逾時（issue 361，擁有者裁決 OD-121，Rust 0.5.2 起；Python 0.4.x 不變）。三條規則：(1) BC-31：prompt／login／password 的等待除了目前視窗，也逐一評估每次 RX 發布結束時的視窗狀態（最多保留 1024 次），prompt 與 log 分兩次收到時不再錯過（包括在初次 probe 期間就出現的 login 提示），所有範本適用；(2) BC-32：預設 `ready_probe` 的 READY 步，以恰好等於 `__READY__<nonce>` 的完整輸出行為錨，下一行以 prompt 開頭即成立，同一行後面可以接 log；(3) BC-33：session 停在 `ATTACHED`、失敗碼為 prompt／login 類逾時或 `PROMPT_UNAVAILABLE`，而 RX 一直不靜默時，滿 `max(30 秒, timeout_s)` 就自動重探，同一段連續失敗最多 3 次，計入 10 次總預算，其餘守門不變；human 行或半行在途、agent 的 interactive lease 未到期，或失敗碼為 `RX_FLOOD` 時不適用。回顯行、bootloader prompt 與 human 輸入那一行的剩餘文字都不會被新規則當成 prompt；nonce 判定、`last_error` 碼集合、console unlock 流程、出貨 profile 與 WAL 契約不變。已知限制：`prompt_regex` 有行尾錨點的範本（出貨 brcm、op3 與自訂 `…$`），prompt 與 log 在同一次收到、同一行時，READY 以外的步驟仍會逾時，靠自動重探恢復（prpl、Speedport 這類沒有行尾錨點的範本不受影響）；自動重探在 human 行或半行在途、或有未過期的 agent interactive lease 時不規劃也不送出；brcm／op3 範本的寬鬆 `prompt_regex` 可能在 log 行中段提早命中；READY 可能略早於真正的 prompt。`SERIALWRAP_LOG_LEVEL=DEBUG` 時，daemon stderr 會列出每個登入等待由哪條規則命中，不含 console 內容。
- device attach 成功後立即清除 last_error 與 last_error_detail，不再停在 RELEASED 直到 READY。
- 修正 sw-core 測試 `i309_background_capture_waits_for_rx_inflight_before_finalizing` 的偶發失敗：延長後的截止點是 late RX 接收時間後 1 秒，產品以大於等於判定到期，測試原本恰在截止點斷言 capture 仍為 active，改為在截止點前 100 ms 斷言並先結算延後的收尾；僅改測試，產品行為不變。
- 沒有 RC 直接發布時，Windows 安裝包會因 com0com 上游檔的雜湊不符而建不起來：SourceForge 對 PowerShell 的下載回傳 HTML 下載頁，不是 zip。改用 `curl.exe` 下載（含重試與逾時），並先確認回應是 zip 再驗證雜湊；核准的雜湊與驗證方式不變。
- Stage 3 小 PR「T5B／T3 回傳文字不含例外字串」（s3.md T6-1 第 11 輪裁決第 2 項與待辦）：T5B `SuiteRun.notes` 與 T3 `verify_frozen` 的違規字串不再寫入例外訊息、`HarnessError.detail`、絕對路徑或外部自由文字，只留固定模板與受控值。新增 `tools/stage3/safe_text.py`：`exception_label`（型別名稱，`HarnessError` 且 code 在原因碼登錄表者為 `HarnessError(<code>)`，格式與 T6-1 一致且絕不拋例外）、`token_label`、`option_label`（命令列參數只留選項名稱）、`name_label`、`path_label`（只有可攜 repo 相對路徑原樣保留，其餘 `<withheld>`）、`value_label`、`hex_label`。
  
  `SuiteRun.notes`：`run_side`、`endpoints.json write failed`、func-test 結果檢查、bridge run 列舉、DUT reboot allowance、docker 查詢與檢查、frozen cases 載入、report 保存、func-test 啟動、L1.5 證據檢查、時鐘檢查、最外層 `l15 run` 等例外 sink 一律改為「前綴 + 例外標籤」；`rc`、`timed_out` 的非預期物件只記型別名稱；目錄項目名、suite 名、行程 comm、案例 id 經 token／name 規則，extra arg 只記選項名稱（`--name=value` 的 value 不印）。
  
  `verify_frozen`：`manifest repo_root mismatch` 不再附兩個絕對路徑；manifest 本身、release manifest、bundle 元件、source-manifest 與 exit catalog 的 `file missing` 改為定位符或 repo 相對路徑；`trusted pair map invalid`、`required cases invalid` 改記 `HarnessError(<code>)`；T1 鎖驗證器的自由文字清單改為每個來源錯誤一筆 `lock validation error <i>`；`contract_revision mismatch` 的 git 輸出非十六進位時為 `<withheld>`；工具樹成員名與識別字經 `path_label`／`token_label`。冒號前的前綴、違規順序與筆數、判定結果（status、rc、空清單＝已凍結）不變；plan 10 第 3 步的違規格式同步更新並記錄改前與改後。
  
  T6-1 的外洩測試同步改為零容忍（僅測試，不改 `tools/`）：`tests/test_stage3_ab_runner.py` 原把 T5B `SuiteRun.notes` 與 T3 `verify_frozen` 的四個來源列為允許出現的「已知來源」，現已修正，已知來源允許清單對真實產品報告一律為空；判斷函式本體不變，其偵測力改由合成允許清單的測試格守住；R11-02／R12-05／R13-06／R14-03 編號沿用。
  
  這個 PR 合併前，任何 ab-report 都不得進入公開證據，也不得留存正式的實機 A/B 證據；合併後 5B-2 rebase 並沿用 `safe_text` 的標籤。SPEC-GAP：`release_check` 與 retirement 檢查的 `file missing: <絕對路徑>` 類字串不屬本項（非 `verify_frozen`／`SuiteRun.notes`），另列待辦。
- 修正 `i363_guard_background_ignores_quiet` 的測試時序缺口：斷言前先輪詢 `ResultTail`，等最後一筆雜訊進入 background capture，避免 actor 排程落後時 capture 為空而偶發紅燈；只改測試，產品行為不變。
- 修正四個會讓 CI 誤紅或證據不完整的測試與工具問題：
  
  - **func-test 證據檔漏列**：`parallel` 步驟的子執行緒同時寫 `cli.ndjson`、`correlation.ndjson`、`control.external.ndjson` 時，Windows 的附加寫入不是原子的，後寫的可能蓋掉先寫的整列。三處改經 `func-test/lib/evidence_log.py` 在行程內互斥寫入；correlation 的 `seq` 也在同一個臨界區決定，不會重號。
  - **CI 的 L1 鎖只增檢查誤報**：基準改為這次測試的合併提交的第一個 parent。原本在 job 開始時才取 `origin/<base>`，排隊期間別張 PR 合併並新增節點時，測試全過也會紅。
  - **密碼外洩測試誤報（issue 368）**：兩支測試的密碼哨兵 `abc`、`def` 全由十六進位字元組成，會撞到隨機的 console 識別碼（實例 `human:e43abc2e3900`）。改用不含十六進位字元的哨兵，斷言不變。
  - **契約抽取的時間上限改量 CPU 時間**：`test_many_mutually_recursive_functions_finish_quickly` 原本量牆鐘時間，CI 主機停頓時會超過 2 秒。門檻不變。
- 出口組合不再遺失已核實的產品 FAIL：某一段的執行地點缺漏或不合法、或同一地點重複兩段時，段內已核實的 B 側失敗仍讓出口與該列判 FAIL，該段照舊不解決任何列。處置檔的 `disposition` 欄位型別不合時改以 `DispositionError` 拒收整個檔，不再洩漏 `TypeError`。
- T6-2 前置修正：
  
  - **測試用假 DUT 把 CR 當 Enter**：`uart_stdio_bridge` 的 DUT 模型（bridge 情境與 func-test 的 FakeTarget 共用）改為 CR 或 LF 都結束一行，同一次輸入中相鄰的 CR LF 只算一次，與真實板子的 tty 一致。先前只認 LF，human 以 CR 送出的行在假 DUT 上從未執行。
  - **`mkbundle.sh --version-override` 對 Rust daemon 也生效**：CLI 與 daemon 的對外版本改取自 sw-proto 的同一個常數，編譯時有非空的 `SW_BUNDLE_VERSION` 就採用，否則為 repo 的 `VERSION`。先前 daemon 一律回報 repo 的 `VERSION`，以其他版號建出的 bundle 會出現 CLI 與 daemon 版本不一致。沒有覆寫時輸出不變；正式發布路徑仍不得覆寫版本，並以測試守住。
  - **bridge 案例的假 DUT 回顯改成和真機相同**：Stage 3 Linux bridge A/B 會執行的 26 個案例，回顯行由 `EXEC:{cmd}` 改為 `{cmd}`（14 個 L1.5 情境的 `revision` 一併前進）。先前的前綴讓 Python（刪掉以命令結尾的首行）與 Rust（只剝除可證明的回顯）的 `stdout` 多出只由測試台造成的差異；命令回應的其他內容與斷言不變。假 DUT 的內建預設值與範圍外的案例（含 Linux 兩側都不跑的 `l15-wal-interference`）不變。
  - **`--cmd-id=值` 的辨識兩端一致**：func-test 產生端與 `tools/stage3/ab_diff.py` 比較端都把 `--cmd-id 值` 與 `--cmd-id=值` 視為相同。先前產生端不認得等號寫法，落盤列的 `op_kind` 為 `null`，比較端則判為未標記。`--cmd-id=`（空值）視為有旗標、沒有值，`cmd_ref` 為 `null`。
  - **`ha-05`、`hk-03` 的 WAL 斷言改為直接讀檔**：`assert_wal` 新增選填 `source: cli|file`（預設 `cli`，行為不變）。`file` 不呼叫 CLI，直接讀本 run 的 WAL 目錄，以同一套斷言判定；讀不到、壞行或沒有該 COM 的記錄一律失敗。這兩案的 `log tail-raw` 回應不再進 A/B 比較，其他回應照常比較。
- 修正 Thala worktree-exec gate `pytest-memory` 在 Thala 容器部署下必紅的問題，`revision` 由 1 升為 2：容器內 gate job 的 `TMPDIR` 形如 `/claim/candidate-test/j-<16 位 hex>@<n>/tmp`（46 bytes），舊版 `make_basetemp()` 在它底下建 basetemp（約 69 bytes），pytest 的 `tmp_path` 約 101 bytes，使 `tests/test_stage0_handoff_stop.py::test_pytest_tmp_path_stays_short_for_unix_socket_children`（`tmp_path` 須小於 64 bytes，Unix socket 的 `sun_path` 上限）判失敗。
  
  `.thala/gates/pytest_memory/serialwrap_thala_gate.py` 的 `make_basetemp()` 改為：優先建在模組層具名常數 `SHORT_TEMP_ROOTS`（`("/tmp",)`；需為目錄、非 symlink、可寫可進入）之下，都不可用才退回 `tempfile.gettempdir()`；目錄前綴縮短為 `swg-`（約 17 bytes）；新增具名常數 `BASETEMP_MAX_BYTES`（24），僅在 POSIX 檢查，超過時先刪除已建目錄再以 `GateError` 失敗並寫明實際長度與上限（Windows 不檢查）；位於 worktree 內仍先刪除再失敗。`.thala/gates/pytest-memory.json` 只有 `revision` 改變。
  
  測試：`tests/test_thala_gate.py` 的 revision 斷言改為 2，並新增以注入點驅動的可攜案例；新增 `tests/test_thala_gate_basetemp.py`（`posix_only`），以真實 `/tmp` 與 Thala 形狀的長 `TMPDIR` 驗證 basetemp 短、不在長路徑下、模擬 `tmp_path` 小於 64 bytes，並含「清空 `SHORT_TEMP_ROOTS` 時抓得到」的反例自測。既有「basetemp 位於 worktree 內即拒絕並清除」測試只改前置設定，斷言不變。`tests/test_stage0_handoff_stop.py` 不修改。說明見 `docs/thala-gate.md`。
  
  不動 `sw_core/`、`crates/` 與外部可觀察行為。

## [0.5.1] - 2026-12-10

### Added
- Rust CLI 的 `serialwrap doctor` 新增 Rust-only advisory 檢查 `profile_template_fields`：比較出貨資產與線上單一 `profiles/default.yaml` 中共同 template 的頂層欄位存在性，不比較值與巢狀欄位。check.extra 提供 `comparison_status`、`missing_fields`、`compared_templates`、`reason`；未物化、不可讀、不可解析、結構錯誤或沒有共同 template 時明確標示不可比較且 check `ok=false`，但不改整體 doctor 結果或 exit code。OD-33 只豁免一般 `devices` advisory；新 check 依執行前選定的受版控情境政策嚴格核對唯一性、可比較狀態、payload 與完整缺漏集合。p290 政策識別 `p290-template-migration-v1` 僅對管理目錄中缺欄的 `platform: prpl` template 補 `timeout_recovery_keys: [CTRL_C]`，其他 profile 保存由 p290 負責。本項保留 Python 19 項基線，僅增加 Rust 行為與 Rust-only 黑箱證據。
  
  OD-33 升級 driver 依執行模式選擇 `migrated` 或 `materialized` 政策，並在升級完成時分別核對 p290 候選資產與實際管理目錄的 `prpl-template.timeout_recovery_keys`。
  
  issue 289 升級 gate 以候選 bundle runtime 的 PyYAML 解析 profile；候選 runtime 缺 PyYAML 時回退舊版安裝 venv，並在 evidence 記錄直譯器路徑與 PyYAML 版本。解析失敗、結果非 mapping、template 不存在或候選／live 欄位缺漏一律 FAIL。安裝完成後比對實際 CLI 與 bundle 候選的 SHA-256，再對安裝副本執行內嵌資產檢查；候選 CLI 路徑不符也回結構化 FAIL。
- 受監管與前景啟動的 Rust daemon 現在可從 config.yaml 頂層 `wal_dir` 解析 WAL 目錄；優先序為 `SERIALWRAP_WAL_DIR`、config 設定、預設 `<state_dir>/wal`。複製 system fallback 到新建的 user config 時，相對 `wal_dir` 會依 system config 所在目錄解析並寫成絕對路徑；Windows 磁碟機相對值依該磁碟的原生目前目錄解析後也會固化成完整絕對路徑。含 `~` 的值會在複製時展開，原本的絕對路徑維持原字串；使用者之後編輯的相對值一律依目前 config 所在目錄解析。config 不寫入來源中繼資料，既有使用者設定鍵保持原樣。daemon status 回報實際 WAL 路徑；doctor 比對 Windows 路徑時會處理大小寫、分隔符與 verbatim prefix，保留磁碟機差異且不在 symlink 解析前消去 `..`。setup、監管切換、更新與 rollback 會保留設定。
- 正式 Windows 發佈 zip 內含 com0com 3.0.0.0 選用元件，預設不安裝；使用 `serialwrap setup --with-com0com` 安裝時僅 helper 需要 UAC 提權。元件仍屬實驗性，並附 GPLv2 授權與原始碼提供說明。
- 新增 Stage 3 前置工具的契約檔：A/B manifest、Canary policy（draft，OD-10 配額下限不可下修）與帳本紀錄 schema、Stage 0～3 出口項目錄（OD-113 新定義，必要／參考角色分離）、證據索引、`HARNESS_*` 原因碼登錄表與 Python daemon 退役開關（預設關閉）。
- 新增 Sequential A/B manifest 載入與凍結檢查：依 OD-113 錨定出口 ID、候選 context、B 退役候選與同 CLI SHA 配對；依 R4-01 重驗 T1 逐出口分母、固定 seed、family 不可重分類與只增契約。`tool_revision` 是 repo 凍結輸入的唯一版本錨點；檔案比對原始 Git blob，工具與 contracts 樹比較完整成員集合並逐檔核對。`base_revision` 是選用的額外只增檢查，Task 6 可照原介面呼叫。loader 從明確的 `repo_root` 讀取 A/B schema 與 Windows L1.5 的可信 pair schema，保存實際載入 schema 位元組摘要，凍結檢查再比對目前檔案及 tool_revision；loader 獨立要求 `tools/stage3` 樹，並要求 import 快照、目前 `tools/stage3` 樹與該 FrozenTree 三者一致，執行根目錄固定為本模組 checkout。manifest source、release sidecar、候選 context、Stage 3 source-manifest 與 Windows L1.5 transport map 都以單次讀取的位元組解析並計算 SHA，保存載入摘要；凍結檢查核對載入摘要、目前檔案與宣告值。依 R12-01 加入僅適用 Windows L1.5 出口的逐案傳輸映射格式與驗證，以注入的 `trusted_pair_map` 綁定核准 COM pair、兩個不同的 COM 埠、不同的去識別 port ID 與精確 allowlist；未注入時回報 BLOCKED-OWNER（BO-P9-01），映射必須位於 repo 內並納入 tool_revision；權威映射與實際對照內容由 T5B 建立。執行產物以 SHA 與交叉綁定凍結；repo 外 profile 僅接受絕對路徑，載入時雜湊並於執行前重驗；repo 內 profile 維持 tool_revision 控制。repo 內的 FrozenTree、release component、package 與 delegate 樹成員統一經同一路徑分類；repo 內執行產物只對 ASCII 路徑使用 Git `:(icase,literal)` 查詢；含非 ASCII 字元的路徑保守拒絕，拼字不符或有歧義亦拒絕；只有 index 與 tool_revision 均確認未追蹤時才豁免版本比對。缺少 release component `path` 會回報明確違規，具名 digest-only assets 保持合法。1A／1B 的 Python 基線元件與 Docker image 亦須通過最小身分驗證。依 R2-F7 驗證 bundle 元件、完整樹與路徑邊界；依 R3-F2 提供 runtime manifest 摘要及排除根層 metadata 的受測樹摘要；依 R4-03 拒絕 bundle 樹中的 symlink 與非一般檔案。
  
  第 7 輪將 `load_manifest`、`verify_frozen` 與其案例／seed 驗證呼叫鏈改為每次呼叫共用 resolved-path bytes 快照，解析、SHA、coverage、授權與工具版本比對均使用同一份輸入。Git NUL 路徑清單改以 bytes 擷取並 fail closed；repo 路徑含 ASCII 控制字元（0x00–0x1F、0x7F）時拒絕，以保留路徑身分。
  
  案例涵蓋的 invariant 判定在「選集涵蓋」與「該 layer／platform 原有引用」兩側一致套用 layer 與 manifest platform 條件；任何已選且存在於 `cases.yaml` 的 destructive 案例都檢查授權，不因 layer 或 platform 不符而略過。新增 AST 靜態讀檔白名單稽核，與既有執行期讀取計數共同檢查快照讀取路徑。
- 擁有者於 2026-11-28 追認 B11 `foreign_holders` 窄版規則，新增 `contracts/ab_normalization.yaml` 的 `b11_foreign_holders_self_snapshot` 契約鍵，並將 `approved_revision` 從 3 升至 4。`ab_diff.py` 改由契約載入與驗證規則；既有比對行為不變。
- 依 OD-113 實作 Stage 0～3 出口證據索引與分平台判定：逐項保留目錄中的 required/reference 真實狀態，required 項全滿足才可通過；同 artifact 的正式 FAIL 優先保留，依 A5 換新 RC 與共同輪次、重設兩平台 target 並完整重跑。R1-02 驗證凍結的 S3-E／B5 義務清冊、來源快照、審閱引用與 resolutions，尚未裁決的 BO-P9-14／BO-P9-19 維持阻擋；R3-01 綁定共同候選輪次、archive、target、entry 與歷史 OD-09／合法歷史例外；R4-01 重驗逐出口案例鎖、指定 revision 的 seed 與附件；R7-01 不把私有 hash 或遮罩摘要當成 BO-P9-19 的公開替代驗證；R8-01 以最小 restricted FAIL 列保全已核實失敗；R9-01／R10-01 提供 entries 完整內容只增純函式，並在 PR workflow 逐提交、逐父節點檢查，歷史缺失時 fail closed；R11-01 只接受指定 revision 的靜態 seed 來源與原位元組 SHA。
  
  `.github/workflows/tests.yml` 使用既有 `fetch-depth: 0`，在 PR pytest job 內不加路徑過濾地呼叫跨提交檢查；索引曾於任一 commit 改動即逐父節點檢查，並另比對 merge-base 與 PR head。T14 不修改正式 evidence index、T1 schema 或既有 BO 裁決。
  
  PR 332 審查修正：索引只增檢查在逐提交、逐父節點與 merge-base/head 比對之外，也對照目前 base_ref 端點，確保 base 後續新增的 entry 仍完整存在於 PR head；缺少時提示先合入 base 或 rebase。workflow guard 移到釘住的 CPython 3.12.3 setup-python 步驟之後。
  
  SPEC-GAPS：`legacy_obligations_scope.schema.json` 的 `item_id` 不接受 plan 所允許的 null，測試 fixture 使用合成 ID，本步不改 T1 schema；review `record` 的 schema 目前只固定 FrozenFile，T14 讀取附件中的 `source_hashes` 與 `scope_sha256`，其細部格式仍待規格裁決。T1 `candidate_context` 固定七個身分欄位，未定義原始報告引用；在引用欄位及其驗證方式補齊前，所有 Stage 3 執行 evidence kind（含 reference）均為 `STALE`，`satisfying_entries` 留空，已成立 `FAIL` 仍優先，reference 不改變 stage 完成性分母。若任一 legacy scope source 無法解析、缺機器義務鍵／範圍或 inventory 為空，T14 回 `BLOCKED` 並列 SPEC-GAP；不允許其他可讀來源代替。BO-P9-14 與 BO-P9-19 均維持阻擋，未假設擁有者已裁決。
  
  第 1 輪審查修正：所有索引讀取後修改入口共用跨平台鎖；Stage 3 判定重驗 T1 執行 context、seed 與分母治理，拒絕跨輪 reuse，archive 逐檔對照已驗證 bundle；reuse 比對平台、證據 kind、凍結案例與報告範圍。BO-P9-19 影響的必要來源在核定公開替代驗證前一律回 MISSING；legacy gate 先保留正式 FAIL，再驗完整義務清冊與逐平台 resolutions。分母鎖快照改為依內容 hash 不可變保存；Git 歷史測試改走 production guard、正式 CLI 與 workflow 形狀；memory-only fixture 注入固定 revision 來源 bytes。新增紅綠紀錄與回歸案例，未修改正式 evidence index 或 T1／契約檔。
  
  第 2 輪審查修正：OD-09 凍結報告仍不重寫，但其 target 與分平台 entry 必須綁定目前共同輪次及 archive；每份 legacy source 都須有非空、可機器核對的義務鍵與範圍，任一來源不可讀即 SPEC-GAP／BLOCKED；T1 尚無原始報告引用契約時，Stage 3 執行 item（含 reference）個別維持 STALE 且不產生 satisfying entry；legacy 正式 FAIL 僅套用目前 target artifact，替換 artifact 後舊 FAIL 保留歷史，同 artifact 換 revision 仍阻擋。
- 新增 Stage 3 OD-09 凍結結果的唯讀消費端 `tools/stage3/od09_consume.py`（plan 10 Task 15，OD-113 移植驗收）。導出結果前，先以原始 bytes 核對凍結報告：artifact path 與 SHA 必須符合 Stage 0 `S0-OD09-DEFERRED-FROZEN`；再依序核對 acceptance SHA、凍結欄位，以及候選長跑的最早開跑時刻。最後由 P2 `check_frozen_before` 推導結果，不手寫 PASS。
  
  P2 `realhw/acceptance/od09_freeze.py` 同步調整如下：
  
  - **候選清單**：只保留 Stage 1B 與 2.4。兩個舊 S3 長跑 ID 只保留歷史讀取，不得新登記。
  - **帳本檢查點**：檢查點涵蓋整本帳本，內容為 SHA-256 加筆數。新增一次性 `init-candidate-ledger`；日常 `register-candidate` 接受檢查點檔，或沿用明確的 SHA／筆數，兩者擇一。帳本追加後會 fsync，再以同目錄的 `O_EXCL` 暫存檔原子更新檢查點。
  - **共用解析器**：registration 與 consumer 共用同一個唯讀解析器。以下一律拒收：缺檔、截短、替換、錯帳本、錯檢查點、重複 `run_id`、新登記不含時區。舊帳本中無時區的時間，依 P2 舊語意視為 UTC，原始 bytes 不變。
  - **路徑規則**：帳本、sidecar 鎖、檢查點、暫存檔各用專用後綴，彼此分開。開啟時不跟隨連結，並在取鎖後核對檔案身分；遇到符號連結、硬連結、reparse point，或操作期間被替換，一律拒收。
  - **合作併發**：取鎖前若檢查點被合法前進，會在上限內重讀；等鎖期間帳本 inode 不得改變，檢查點只能前進。Windows 替換檢查點時若遇到共享衝突，也會在上限內重試；重試用完就回報新檢查點，改走人工復原程序。
  
  帳本威脅模型已由編排者依 OD-112 追認，記錄在 plan 10 §0.4 契約 2、模組 docstring，以及 `procedures/od09-deferred-freeze.md`。範圍內要防的是合作呼叫併發、意外損壞、設定錯誤造成的別名，以及崩潰窗口。「有目錄寫入權、主動製造競態的攻擊者」列為已知限制，對應防線是 checkout 外可信 run context 中的檢查點、T14 index 只增，以及 hosted 端重驗。
  
  交接給 T6 與 T14B 的事項，已寫入 plan 10 各 Task 的「T15 交接」：run context 要在 checkout 外固定帳本與檢查點；T14B ingest 必須與 T15 使用同一份檢查點，以及同一個 Stage 0 報告 SHA。

### Changed
- - 強化 issue 227 在途 TCP console 的零 human TX 驗收：確認 actor data lane 已處理 A、B 各段輸入，等待 human TX writer 結算，並以 submit 前暫停涵蓋部分 byte 延後外洩；另標記 BC-20 後僅能注入的重探前置。
- 承接 PR 290（原作者 weisheng-lin-227），並納入 issue 308：Rust profile 支援 `timeout_recovery_keys` 的 template 預設、target 繼承與覆寫；逾時恢復預設改為只送 `[CTRL_C]`，不再自動送可能讓已登入 shell 登出的 Ctrl-D。`[]` 不送救援鍵，一般 recovery 仍使 deferred human 輸入失效。setup 會在管理目錄中為缺欄位的 prpl template 精確補 `[CTRL_C]`，保留既有值與其他位元組，並在降級時保留新增欄位。POSIX 原子遷移同時保留 system profile 的 access ACL；若無法讀取或複製 ACL，會拒絕替換並保留原檔。
- - 架構文件改為「架構總覽＋13 個功能頁」：總覽改釘 `12eb9a0e`（main，含 issue 282 停機行收尾），逐條重核 evidence；加上四個行程／函式庫／外部邊界（使用者端、serialwrapd、平台層 sw-pal、外部）；sw-pal 拆成序列埠、RPC transport、console 端點、實例鎖、裝置來源、檔案層／行程掃描六個平台能力節點，Linux｜Windows 差異只寫在這些節點。
  - 新增 `tools/architecture_overlay.py`（與 custom-skills `architecture-fact-layer/scripts/viewer_overlay.py` 逐位元組相同）為每頁加上滾輪縮放與功能導覽列；`docs/architecture/pages.json` 為頁面清單的單一來源；`toolchain.json` 改為 schema 2，逐頁記錄 facts／IR／原版交付／最終 HTML 雜湊與加工版本。
  - `tools/architecture_review.py`、`tools/architecture_browser.py` 涵蓋總覽與已整合的功能頁（含滾輪與導覽列驗證；導覽列依加工版本 2 的定位規則判定：工具列帶→頁頂到圖容器上緣的空白帶→一般區塊）；新增 `tools/architecture_integrate.py` 串起功能頁整合；`tools/architecture_feature_check.py` 加入篇幅上限、variant、自畫箭頭、phase 至少兩則訊息等規則。
- 流程架構圖（`docs/architecture/`）依 Stage 2 的 Rust CLI＋Rust daemon（0.5.0，來源 revision `85a16533`）重繪：26 個元件、40 條方向關係，新增 Session actor、TX Fence、ConsoleHub、serialwrapd 主流程與 sw-pal 平台後端，並以「Linux｜Windows」標出 RPC、序列埠、console、實例鎖與裝置來源的後端差異。Archify 引擎由 `a07fa1d5` 升至 v3.2.0（`208acba8`），Viewer 固定介面改為繁體中文；`tools/architecture_review.py` 重建時關閉 Archify 的連網更新檢查，`tools/architecture_browser.py` 的一屏判定改採 Archify 3.x 的定義（圖下方的節點索引側欄不計入，另直接量主 SVG 是否完整落在第一屏）。
- 新增 Stage 3 共用測試替身，提供穩定時間、WAL、bundle、A/B manifest、stub CLI、假時鐘／探針與命令記錄 runner。OD-113 增量加入可重現的 Linux tar.gz／Windows zip RC archive，以及隔離假 repo 的 current 與 historical-deferred 接受資料；R4-01 增量以 T1 逐出口完整分母鎖、seed 附件與同一 SHA 建立 manifest 和候選 context。補上各階段案例分母與 A/B 身分、跨平台共用輪次、依 release manifest 只涵蓋 `sw_core/` 的 Python package/delegate tree digest 與 CLI SHA 覆寫；runner 依明定程式分類和值旗標清單產生精確命令鍵，archive 另以兩平台成員、內容及 metadata 測試固定佈局。R4-01 修正 bundle 摘要，使 profiles 以來源目錄樹計算、wheel 無來源時為 `null`，並以實際 bundle 資產檔案重算 skills／supervisor／package／delegate 欄位。
- OD-09 延後項凍結（擁有者核准 OD-109，核准人 hamanpaul）：`longrun_acceptance.yaml` revision `2026-11-21.1`，`resources`、`min_effective_load`、`comparison_uncertainty` 依 Linux（兩塊 BRCM 板）與 Windows（OPI）各 24 小時 Python 0.4.1 基線以固定公式凍結，無覆寫。兩平台基線判定檔與凍結報告登記於 Stage 0 證據索引（`evidence/stage0/baseline/`、`evidence/stage0/od09/`）；`.project-policy.yml` 的 R-21 放行清單加入基線判定檔路徑。
- 長跑判定的觀測缺口（observer、快照、daemon pid 空值、Windows 獨占探測）超出 `max_observation_gap_factor × interval` 不超過 `observation_gap_tolerance_s`（1 秒）時視為量測誤差（擁有者 OD-107）；門檻檔 revision 2026-11-20.1。
- - 契約目錄驗證器的 BC 核准來源改為逐項對照：BC-01～BC-05 仍必須是 OD-04，BC-06 起必須是 OD-111（Python 凍結後的 Rust-only 行為差異）；不在對照表內的來源一律拒絕。
  - 釘定測試改為 add-only 擴充：五項 BC 的斷言不變，0.5.1 新增的 BC 只能是 `_V051_BC_IDS` 明列者；OD-88 靜態 universe 維持 269，新增 ID 以 `_V051_ADDED_CONTRACT_IDS` 逐項計入。
- README（中英）與 Windows 安裝指南補上 com0com 選用元件的用途與設定方式：serialwrap 只在 `config.yaml` 設定 `windows.serial_console` 時使用它（Serial console：daemon 開虛擬序列埠對的一端，終端機以 Serial 模式開另一端）；`setup --with-com0com` 只安裝驅動並建立 `COM20`↔`COM21`，不修改設定；安裝後未設定時，這兩個埠會被當成一般序列埠列舉，可用 `windows.exclude_coms` 排除。
- `crates/sw-core/tests/command_exec.rs` 的測試台順序競態修正（純測試，不改產品碼）：推入 RX 後只等 `wait_for_reader_bytes_for_test`（位元組計數），該函式在 reader「已累計位元組、尚未寫 WAL 並追加進 RX 視窗」時就返回；若測試前提是「這段 RX 必須在下一個邊界（命令 TX、human write 返回、重接）之前已進視窗」，reader 被排程延後時這段 RX 就落在邊界之後，被算進命令輸出。
  
  受影響節點與症狀：`bc22_daily_row_087`（`i294_r17_profile_switch_rejects_old_regex_prompt_for_both_timeouts`，nodeid 與同名測試共用同一函式）推入舊 profile prompt 後提交命令，`command.get.stdout` 變成 `root@t:/# R17_HUMAN`（0.5.1 rc.2 共用證據 a1 一次；12-04 h2i 4x3、12-06 r2f2 加壓、12-07 x0-4x 各出現同型紀錄一次）。同檔同型用法依情況表 081／082／083／089 逐一核對，前提都是「RX 先於下一個邊界」（081.01～06：old／new epoch prompt 已結案後才提交命令；082：suffix 先於 agent TX；083.01／089：prompt 在 human write 返回前已追加），一併改成等「位元組計數與視窗結尾都到位」：`i1_r16_reconnect_after_old_human`（081）、`i294_r16_epoch_human_counter_domain_matrix` 的基準 prompt、`i294_r16_unsettled_human_remains_pending_after_reconnect` 的新 epoch prompt、`i294_r17_human_prompt_must_follow_tx_boundary` 的 BEL／ANSI 尾綴（082）、`i294_r18_prompt_received_before_human_os_write_return_is_before_boundary`（083）與 `i294_r19_prime_pending` 的 `PromptBeforeWriteReturn`（089）。
  
  修法：改用既有的 `wait_reader_published`（產品狀態，不是實時延遲），並在 087 取基準前斷言沒有在途 raw 發布（`raw_publication_pending_for_test() == 0`，既有測試 API）。斷言、預期值、情況表不變，不新增、改名或移除任何 nodeid，不加實時 sleep。
  
  驗證（單份循序、PATH 去掉 /mnt/）：以 reader before-WAL 掛鉤把發布延後 150 ms 的強制交錯，修正前 `bc22_daily_row_087`、`bc22_daily_row_081` 各 0/20 通過（20/20 紅）、修正後各 20/20 通過；綁兩核加 3 個忙迴圈時 `--exact bc22_daily_row_087` 修正前 296/300 通過（4 次紅，訊息與 gate 相同）、修正後 300/300。081 的 helper（`i1_r16_reconnect_after_old_human`）與 082、083、089 在強制延遲下修正前也不紅（150 ms 與 1 s 皆然），無法由強制延遲區分，其修正依情況表的前提判定，非由延遲重現驗證；修正後各 100 次一般與 100 次加壓皆通過。

### Fixed
- Rust 0.5.1（BC-20）於核准的初次登入／readiness 錯誤後保留有效 UART bridge 並停在 `ATTACHED`，讓 human console 可經 broker 手動處理；agent 命令維持 `SESSION_NOT_READY` 零 TX，只有原 bridge 上的 nonce 與 prompt 重新驗證成功才進入 `READY`。未知失敗、TX／開埠／UART I/O 故障與拔除仍沿既有停止流程。Python 基線維持不變。
  
  出貨的 `minicom_router.sh` 現在會在 attach 等待失敗後重新查詢 session，以最新狀態輸出 selector、錯誤與重試診斷，並以非零狀態結束；若 session 已是 `ATTACHED`，仍透過 broker 開啟人工 console。
  
  若啟用 `MINICOM_WAIT_READY=1`，attach 等待失敗後會直接以已選 selector 在既有上限內輪詢 READY；短暫缺少 session row 或查詢失敗不會中止輪詢，逾時仍以非零狀態附診斷結束。
- issue 267（BC-21）：Rust session 對目前 bridge epoch 的非空原始 RX 與已確認 TX 增加零副作用的條件式 `transport_health`。reader 在 WAL／observer 前記錄 RX；RX 靜默滿 60 秒與有效 TX 完成後再滿 10 秒仍無 RX 是兩個獨立條件，兩者齊備才顯示 `stall_suspected`。`CREDENTIALS_UNRESOLVED` 等帳密終態、state、detail 與重探資料保持不變；沒有較高優先分類時，self-test 疑似停流回 `TRANSPORT_STALL`／`check_host_transport`，不送 probe。診斷固定 `corroboration=not_collected`，RX 恢復、bridge 更換或離開監測狀態即清並於重入從新證據累積，不包含 kernel 佐證、通知或自動 USB 復原。
- Rust 0.5.1 的 console-unlock profile 缺少 secret 時，若目前 shell prompt 已可見，允許透過既有 post-login 與 nonce READY 驗證恢復；無合格 prompt 時維持 `CREDENTIALS_UNRESOLVED` 並保證零 TX，不主動送空行。若設備需 Enter 喚出 prompt，操作者先由 human console 送 Enter，再手動 attach/recover。Python 基線與有 secret 的既有 unlock 順序不變。
  
  被動辨識目前 prompt 時，先按原始 RX 行界切分，再清理目前行的 ANSI 與編輯控制字元；backspace/delete 不會跨越已結束的行。
- Rust 0.5.1（BC-23）為 Windows TCP console 的 raw owner 在 session lease 層補上 lifetime 鏡像，使 `self-test`、reprobe 與 agent interactive 仲裁能看見 TCP human。EOF 僅撤除對應 client lifetime 的鏡像；A 斷線後 B 接手時，不會清除 B 的 raw owner。閒置 human 可被 agent soft preempt；close／expiry 沿既有 `execute_post_close`／`resume_human` 恢復 raw ownership，再由同步路徑依現況建立 mirror。明確的 `session.interactive_close` 關閉仍登記 TCP client 的 human lease（不論是 mirror 或普通 lease）後，同步不會立即補回 mirror。self-heal、retained／stash 還原與 `interactive_open` 等既有授權路徑重新授予該 client 時，會以目前 console lifetime 清除撤權，並維持各路徑修前的 Lease／LeaseIndex 記法；`interactive_open` 的普通 human lease 仍是 `Insert`，不帶 `mirror_client_lifetime`。`console_detach`、EOF、stale prune 與 release close-all 在 lifetime 離開 `human.consoles` 時立即清除撤權，不必等待 EOF。撤權只影響 Lease／LeaseIndex 簿記，不改 raw ownership、admission、suspend／resume、deferred input、回放或 raw／line 輸入路由。flash、handoff、release 等 guard 關閉期間不建立、不回放、不提升 TCP mirror lease，既有 mirror 簿記由同步路徑撤除；其他 raw 行為維持修前 Rust 基線。guard 開放至下一次同步之間，TCP human 可能暫時沒有 mirror lease，agent command 依既有仲裁執行。PTY 與 Python 語意不變。活躍 human 維持 `SESSION_INTERACTIVE_BUSY`。鏡像只記於內部 LeaseIndex，不產生 handoff 的 `AdmissionFlag::Lease`。已有 human lease 時，預設 line mode 的 bare `--source human` `command.submit` 在執行 gate 終結為 `SESSION_INTERACTIVE_BUSY` 且零 UART TX。`file.push`／`file.pull` 保留 agent 執行政策與既有傳輸 gate。Linux native TCP + fake UART/WAL 覆蓋本次接線；Windows 原生與 Tera Term smoke 待另行驗證。
- 修正 Windows `windows-task` 監管模式下，`daemon stop` 被中途打斷（Ctrl-C、關閉視窗）後排程工作一直停在停用、之後 `daemon start`／`service start` 只回 `UNKNOWN_ERROR`（schtasks「排程工作已被停用」）的問題。stop 停止期間本來就會暫時停用工作、停完才恢復；現在 `service start`（含 `daemon start` 轉送）只有在監管切換 hold（`autostart-hold.json`）與更新／回滾 journal（`install-journal.json`）都不存在時，才先 `schtasks /Change /ENABLE` 再 `/Run`。任一 hold 存在時只執行 `/Run`，維持原 JSON 回應與 exit code，並在 stderr 說明原因及等待 `serialwrap setup` 完成。start 會在安裝交易鎖及 autostart 鎖下序列化，分別最多等待 5 秒與 15 秒。鎖逾時維持 exit code 2 與 `TIMEOUT`（或鎖錯誤傳出的碼），並保留 `message`：安裝鎖回 `phase=install_lock`；autostart 鎖依 rollback.rs 的既有形狀回 `phase=update_autostart_hold`、`reason=autostart_lock_timeout`，兩者都不以 `hint` 取代，也不執行 `/Run`。取得兩把鎖後會重讀 `config.yaml`；若監管模式已不是 `windows-task`，會釋放生命週期鎖並依新模式重新分派原命令一次；`daemon start` 重讀為 `on-demand` 時會繼續走 daemon 啟動流程。涉及 `windows-task` 的 `supervision-mode set` 也會取得安裝交易鎖，逾時可能回 `TIMEOUT`（`phase=install_lock`）。持鎖時 hold 檢查與 schtasks 動作依序執行；setup hold 復原亦使用同一安裝交易鎖，即使 hold 已存在而 `.install.lock` 尚未建立。`service restart` 逾時提示要使用者執行的 `serialwrap service start` 也因此能正常運作（#276）。
  
  SC-18 的巢狀 autostart 若等待 `autostart.lock` 期間切成 `windows-task`，`/Run` 成功只代表排程已接受；CLI 最多等待 10 秒，以正式 `health.ping` 回應的 `ok`／`pong` 判定 daemon 就緒，另以 `health.status` 取得 PID 後重送原 RPC。若 status 沒有可用 PID，仍依 ping 結果處理且不虛報 PID；逾時回既有 `DAEMON_NOT_READY` 且不重送。
  
  這項 Rust 與 Python 的行為差異登錄為 BC-07（OD-111，Rust-only）。
- 修正 Rust dynamic／pin session 的自訂 alias 在 daemon 重啟後遺失，以及 `alias assign --by-id` 不會立即生效的問題。by-id alias 優先於 session alias 與自動 alias；有效名稱跨重啟和 pin template 切換保留，`alias list` 顯示有效狀態與衝突。YAML `targets` 行為不變。
  
  延伸修正 issue 281 alias 持久化的名稱衝突與即時解析：保留離線 registry claim、避免 alias 遮蔽其他 session 的 COM／session ID、序列化 alias 更新，並讓 `alias.unassign` 立即更新線上 session。`alias.list` schema 同時接受既有 Python 與 Rust 輸出。
  
  補強 alias 操作的提交重驗與 selector 唯一性：同名執行期並行設定只有一方成功；dynamic session 對 YAML 原始配置名稱呼叫 `alias.set` 維持基線成功行為，只有原配置的 YAML target 仍是 registry owner 時才適用此例外，並以自動名稱供 dynamic session 使用、標記 `conflict=true`。YAML target 執行期改設的新 alias，或原名稱已由其他 session 接手，仍依 registry owner 衝突回 `INVALID_ARGS`。由另一個 runtime session 持有的名稱也回既有 `INVALID_ARGS`。COM 與 session ID 形狀的 alias 一律拒絕，舊登錄資料在載入時停用；解除名稱若等於原自動名稱不會復活。`alias.unassign` 的 Rust 交錯錯誤也同步登錄既有錯誤碼與 RPC 契約。
- - 新增 issue 282 停機行收尾所需的待凍結 Fence 狀態與傳輸持有者軟喚醒基礎。
  - echo-paced 傳輸持有命令列並在 750 ms 內完成行尾或送 `\x15\n` 清除半行；停機對所有 session 共用最多 1250 ms，並從既有 drain 預算扣除耗時。
  - 停機旗標與待凍結／凍結狀態在同一 fence 臨界區發布，避免持有者落入誤拒窗口而留下半行。
- Rust 0.5.1（BC-11）在真正 probe 已送出且失敗、probe 前後 raw RX 計數皆為零，且 session 自 attach 起無 RX 歷史時，維持 `PROMPT_UNAVAILABLE` 並附上收發方向與可能原因的 detail。取消或 TX 拒絕不附提示；Python 0.4.x 基線與既有 Python golden 不變。零 RX 不足以單獨判定接線、鮑率或 USB 原因。
- 承接外部 PR 288（原作者 weisheng-lin-227，保留其提交歷史）。Rust daemon 的 `cmd submit` 改為遵守 profile 的 `max_console_line_chars`：命令的 UTF-8 長度超過這個 console 單行上限時，在入列與任何 TX 之前回 `CMD_TOO_LONG`，`limit` 為該 profile 的值（broker 的 16 KB 硬上限仍回 `limit: 16384`）。超限命令不建立紀錄、不入列、不送 UART；檢查順序為 16 KB 硬上限之後、換行檢查之前。計法與 file transfer 相同（完整命令的 UTF-8 bytes，不含結尾換行）；未設此欄位的 profile 行為不變，出貨 template 也沒有預設值。所有 `command.submit` mode 均套用，human console 的整行輸入不套用。
- - Rust 一般 agent line／background 命令完成與 stdout 共用同一 snapshot；完整 command echo 仍是輸出下界，BusyBox／readline 單一局部折行與狹義重複 echo 相容規則保留。READY evidence 只取 probe 的獨立 nonce 輸出＋相同既知 prompt；probe echo、舊 prompt 與非同步輸出三類拒絕字面不寫入 evidence，後續同字面缺互證前綴時也不提前完成。evidence 清除、被拒或 PS1 改變時，echo 前綴固定為該行真實行首到 echo 起點的完整字面，可跨 TX 延伸到同 epoch、未修剪且行首可證明的前一段，不再剝除舊 evidence 或改取 suffix。完整前綴與 echo 後真實行首 prompt 完全相等才完成並重建 evidence；否則只有既有 evidence 與 tail 完整相等可完成。只作命令輸出的 `Path => ` 不得學成 evidence。
  - 已找到本命令 echo 時，已知且至少含字母或數字的完整 prompt 可裁掉無換行 stdout 尾端 suffix，精確保留 `printf abc`、`router => `、`router=> ` 與 NUL；純符號 `=> `、`> `、`# ` 只在行首接受，不成為 evidence。沒有 human 訊號的無 echo 命令不要求 evidence，只由 profile regex 從真實最後一行行首完整匹配到 snapshot 尾端；同行 suffix 仍不完成，必要 post-TX RX 修剪時回 `ok:true`、`partial=true`。
  - evidence 寫回與完成線性化共同驗證 snapshot revision、profile revision、RX watermark／epoch；clear、換 epoch、profile rebind 與接管後舊 evidence 不可復活。跨 TX 前綴遇 human 訊號時走既有 human partial、不互證學習；同一 snapshot 的 `human_in_flight > 0` 或 `tx_submit_pending` 也算在途訊號，在途消失後才由 revision 變動重新評估。前綴所在行首被修剪、或 prompt 與 echo 不在同一行時，不由該前綴恢復；這類與同一行連續 prompt 仍回保守 partial，已列為已知限制。tail candidate 為最後一行完整 profile match、已知 prompt suffix，或 profile 可辨識的純符號短 suffix。無 human 且完全沒有候選時保留 9af187ca timeout／recovery 與救援 TX；有候選但身分不足時回 `PROMPT_TIMEOUT`、`partial=true`、`NONE`、保留輸出、零救援。
  - 無 human 且無候選的 timeout，只有在 `timeout_recovery_keys` 設定相同時，結算與救援 TX 才與 9af187ca 基線逐位元組相同；預設鍵集合依 BC-09 為 `[CTRL_C]`。
  - human 交錯且無 echo 時維持既有 pending 線性化與一次性消耗規則；未改 `completion_regex`／producer、passthrough、登入、reboot／recover、檔案傳輸、Python、錯誤碼集合或案例分母。
  - Human TX guard 不變式違反只在 `test-fakes` build 下 panic；一般產品 build（包含 debug profile）仍只警告一次並使用後備 guard。
- ### Fixed
  
  - 為 issue 294 的測試新增 accepted-snapshot 屏障，確認 evaluator 已辨識本次命令的輸出／prompt，或已接受本次負例 snapshot，再推進 FakeClock；成功案例等命令結算後才跨過期限，避免 RX 到達與 evaluator 完成之間的排程競態。
  - 修正測試用 snapshot hook 的鎖釋放與重新掛載順序，並記錄 regex waiter 已檢查的 RX 終點，讓 recovery 與 timeout 測試能等待本回合指定輸出。
- issue 297：Shutdown Phase 1 凍結 Fence 後立即取消在途 self-test、recover、interactive open／send 等待，並在 WorkerStopped 前以 `FLUSHED_BY_SHUTDOWN` 回覆；已送出的 probe、救援鍵或 interactive bytes 不回滾，Fence 凍結後不再新增 TX，不延長停機上限。沿用 Phase 1 清除 interactive lease，忽略晚到完成結果。可重送性改為 conditional：排隊中、未送出的命令可在 READY 後重送；停機時在途的 self-test、recover、interactive open／send 也回此碼，bytes 可能已送出，須先確認副作用，不得只憑此碼自動重送。
- Rust 0.5.1 對裝置仍在清單中的 DETACHED `ATTACH_FAILED:FileNotFoundError` 沿用既有 reprobe 預算與退避最多自動重試 10 次；其他 attach 錯誤不取得重試資格，耗盡後提示人工 attach／recover。release、shutdown、拔除與 bind 會取消等待中或在途的重試；在途開埠的遲到 handle 先完成關閉，再回覆 release 或提交新 bind。人工 attach 在自動重試開埠在途時可重置預算，但保留該作業身分到終態；關閉屏障拒絕後以重置後的預算恢復可重試狀態。
- passthrough 靜默升為 READY 時沿用共用 reprobe 重置，避免前一輪已耗盡的自動重試預算阻止後續斷線恢復。
- issue 306／307（BC-13）：Rust self-test 在前景操作、有效 queue、login／Recover、agent interactive lease、另一個 probe 或進行中 background capture 時被動回 busy／wait，不送 probe、不 suspend human、不更新 `last_probe_at`、不 confirm ready。閒置 probe 取得排他的前景槽，並以完整 TX、TX 外執行標記、零 RC、標記後 prompt 與有效世代確認 READY；標記行終止後仍保留自訂 prompt regex 所需的 CRLF／LF 行界，略過結尾未越過 marker 的早期命中，並支援同 chunk 與分 chunk 回應。Shutdown、Recover 介入及晚到結果依核准生命週期收尾。Python golden 維持不變；自訂 `ready_probe` 須符合 POSIX shell 框架，不相容時失敗關閉。
- Rust 0.5.1（BC-15，issue 309）將 `command.result_tail` 改為純讀取：命令仍在執行時，即使 RX 靜默超過 `quiet_window_s`，capture 仍維持 active。reader 在同一發布臨界區取得 RX 接收時間與單調接收序號，並寫入對應 WAL 紀錄；actor 以原子接收序號取得終態快照，不等待 reader 的 WAL 寫入。終態前後依接收序號區分；`last_seq` 只使用本 capture 已納入 RX 的 WAL seq，尚未納入 RX 時為 0，不以全域 WAL 序號或終態邊界推進。逾時回填會把 stdout 與其 RX WAL seq 一起快照，避免快照後的 RX 抬高 `last_seq`。`quiet_window_s: 0` 時，序號不大於快照的 RX 收入 capture；序號大於快照的 RX 直接排除，不依接收時間判斷。非零靜默窗口仍依接收時間計算。晚 dispatch 的較早 RX 不會把終態活動時間往回改寫，無人輪詢時 capture 仍會自行收尾；快速完成輸出保留，輪詢不改變收錄內容或完成時機。
- 未開始送出 secret 前，保留含未決回顯前綴的遮罩 RX read；失配、完整命中或登入結束時依原接收序號與順序發布安全資料及遮罩前綴。reader 停止時依序發布所有已結算資料至 WAL、RX event、RX 視窗、console 與 capture，分別結算 WAL 與 RX 視窗以完整保留已安全釋出的內容，只省略未決前綴並回報 evidence gap；RX event 無法交付時記錄有界缺口並保留未決前綴容量，飽和時記錄溢位警告後繼續其他出口。登入流程開始送出 secret 後，逐 byte 收到的回顯仍即時以遮罩內容記錄。
- - BC-16 的密碼 echo 與 prompt 先於 writer 回報時，讓符合 profile 的 prompt 進入內部完成判定窗口；一般輸出行仍遮罩，後續行繼續檢查 prompt，regex 接受的尾隨水平空白也保留於內部窗口。密碼與 echo 在外部輸出仍維持遮罩。
- Windows 本機管理動作統一解析 endpoint；setup 在內建 TCP 埠不可用時自動選用並保存可用埠，且以 singleton lock 區分未回應與未執行的 daemon。daemon 執行期 bind 失敗會提供 Windows 保留埠診斷。更新、回滾與監管模式切換保留設定的 `socket_path`。
  
  自動選埠的 config 寫入納入安裝交易，supervisor 查詢、切換或健康檢查失敗時還原原始狀態；若安裝前沒有 `config.yaml`，失敗回復會移除交易新建的檔案。寫回只接受可安全編輯的根 block mapping 或獨立空 `{}`；非空根 flow mapping 會 fail closed 並提示手動設定。首次 bundle 安裝使用原始 YAML 格式保留註解，並對新選埠執行 health check。
  
  中斷復原的 journal 綁定交易原本使用的 config 絕對路徑、存在狀態、SHA-256 與 POSIX owner/group/mode；mtime、ctime 不作為授權依據。config 還原後、重新啟動 daemon 前先驗證 journal 記錄的內容、中繼資料與存在狀態；記錄為不存在且實際仍不存在時可繼續，任何不符都保留 journal。daemon 啟動後只驗健康與 endpoint，因此合法寫回 config 不會阻止回滾完成。on-demand daemon 沿用載入環境檔後的有效環境與 config 路徑，不再覆蓋為交易快照。Rust daemon 啟動時若讀寫目標相同且 `socket_path` 已等於啟動 endpoint，也略過 config 重寫，保留原始 YAML 位元組與 metadata。回復既有 config 時使用 SHA-256 驗證的快照，保留原始 POSIX owner/group/mode。config 回復不保留 POSIX ACL 與延伸屬性；若有設定，回復後需重新套用。
  
  更新安全檢查仍以 `SESSION_BUSY` 拒絕，但會列出所有忙碌 session、各自的原因與建議處置。bundle 內未列入 manifest 的 `__pycache__/*.pyc` 改列驗證警告；manifest 內檔案的修改或缺少及其他未宣告檔案仍會失敗。bundle Python 呼叫停用 bytecode 寫入。Windows setup、service start 與 daemon start 啟動的 daemon 不繼承呼叫端標準串流。Windows bundle setup/update 依當下的 HKCU User PATH 與登錄型別重新計算排序，把目前安裝 `bin` 排在 PATH 最前及舊 serialwrap 安裝之前；第一次實際調整前只記錄一次原始值與登錄型別於安裝根 `user-path-original.json`，發生調整時 setup 輸出調整及紀錄檔位置，並廣播 `WM_SETTINGCHANGE`。不改 System PATH、不刪除舊 exe。
  
  User PATH 不再有版本交易快照或 pending 狀態；每次 setup/update 都從當下值重算，失敗時回報 `user_path_update_failed` 並提示重跑 setup，bundle 安裝保持完成。rollback 不修改 User PATH；需要還原時由使用者依安裝根 `user-path-original.json` 手動恢復原始值與登錄型別。未列入 manifest 的 bytecode 警告只涵蓋直接位於 `__pycache__` 的 `.pyc`，巢狀路徑仍判失敗。
  
  User PATH 寫入或廣播失敗時，重試提示只提供可直接貼入 PowerShell 的單引號字面值命令；路徑中的五種 PowerShell 單引號字元（U+0027、U+2018、U+2019、U+201A、U+201B）都以相同字元成對跳脫，並另起一行原樣列出完整安裝路徑，避免特殊字元被 shell 解讀或舊 PATH 遮蔽重試入口。
- 第 3 輪修正：`absolute_only` 差異一律不建立產品 FAIL；僅沿用 T7B 已核實的 B 側 FAIL 記錄，狀態不足、未知或缺案則記完整性問題並進入 comparator INFRA。歷史 gate 的產品 FAIL 僅取已驗證 candidate 的 engine FAIL 或非 evidence、非 safety 的明確 check FAIL；evidence check 非 PASS 會記具體側別完整性原因，頂層彙總 FAIL 本身不作產品失敗來源。`combine` 先處理產品／安全 FAIL、suite INFRA 與 integrity，再判定完整 gate 的 BLOCKED／證據不足分支。
  修正 A/B 判定的失敗優先與來源驗證：L1.5 依差異實際引用的來源逐筆核實 `verified`；CLI 差異核對原始觀測 hash，bridge verdict 核對 comparison／manifest 身分與 artifact 身分，非 bridge verdict 核對已映射的原始 L1 結果列。同 case 的其他未核實線索不會遮蔽獨立有效差異。已核實且未豁免的差異保留為產品 FAIL，公開 `collect_product_failures` 供報告消費端取得結構化失敗與正確側別來源；未核實差異仍保留 INFRA 診斷。A FAIL／B PASS 的 verdict 差異依基線規則回報 `BASELINE_INVALID`。L2 與非長跑 L3 在已成立的產品／安全 FAIL 後檢查 suite `INFRA_ERROR`，一般 suite `FAIL` 不推導逐案結果。XFAIL 僅在兩側都有有效且可比較結果時因差異列入 needs_review。L2 的 TestPilot 結果沒有逐案安全欄位，因此安全違規保持空清單，不從 `cases.yaml` 的 `invariants` 覆蓋項推論；歷史 L3 只採用 P2 gate `checks` 中明確的 `group: safety`、`result: FAIL`，並保留兩側來源。歷史 gate 依 P2 `release-gate.v1` 檢查必要欄位及每筆 check 的 `group`、`id`、`result` 列舉，核對 `release_gate_result` 是否符合 P2 對 checks 的彙總；evidence check 僅接受 PASS，另接受 baseline 模式 P2 定義的不適用值。先驗證 A `baseline`／B `candidate` mode，再收集對應側的失敗。L2 產品失敗 `source_ref` 指向相對側 `report_dir` 的 TestPilot／realhw `report.json#/results/<index>`，額外 evidence 引用另列於 `evidence_refs`。L3 一般逐案比較仍走 required case 與 sentinel 規則，不讀取長跑 gate；`case_changes` 展開所有 scope（包括 rust_only）。
- 第 3 輪補正 CLI 來源契約：非 bridge 的 argv、rc、stdout 比較值與 source_ref 一律取自 hash 已核實的 `source/cli-observations.ndjson` 第 i 列；`runner-observation.json` 的 `cli_observations` 僅供一致性核對，不一致時記完整性問題而不改比較資料。`call_count` 的 `verified` 要求 A、B 兩側整份觀測集合 hash 正確、每列可解析且無截斷；任一側受損或 A/B CLI SHA 不同時，CLI 類差異均不得核實。
  修正 L1.5 A/B 報告差分的身分、來源與 FAIL 歸屬：Python daemon 驗 package tree，Rust daemon 驗 executable SHA；非 bridge 的身分只有在原始 release manifest 存在、列於 `source_files`、位元組雜湊已核實且適用 artifact 欄位一致時才成立。Rust L1 依 Cargo 收集器的頂層 `runner`／`finished` 與 `_provenance()` 實際欄位驗證；pytest L1 fixture 對齊資源報告收集器。逐筆保留已映射的原始 FAIL，並獨立掃描 envelope verdict 與原始／envelope invariant FAIL；識別欄位無效或來源未核實時仍以原始索引留在 `unverified_failures`。CLI artifact 自身身分與 A/B CLI SHA 配對分開記錄；配對不符令 B 側 integrity 失敗，但不降級已核實的 B 產品 FAIL 或安全違規。比較每次呼叫的 logical argv，保留未列明的參數，只移除 CLI 執行檔與 `--endpoint`、`--socket`、`--bench` 及其值，並替換 instance root；命令差異以新增的 `kind: "argv"` 記錄，呼叫數差異逐筆以新增的 `kind: "call_count"` 記錄，兩者均含來源引用。每筆差異另有 `verified`，只依該差異實際引用的來源與身分判定（各 kind 的條件見下段）；同 case 的其他未核實線索不會單獨降級獨立來源；`call_count` 須 A、B 兩側整份觀測集合都已核實，缺少的一側只是 `source_refs` 為 null。缺少來源、完成狀態或必要觀測會令 integrity 失敗，但退出碼不單獨推導產品 FAIL。A 側一般 FAIL 列入 `baseline_failures`；B 側只有當側身分、來源及 required case 對應已核實的 FAIL 才列入 `product_failures`。T7B 保留差異與 `registered_change`，T7 依 `absolute_only` 處理，B 側 FAIL 保留。`foreign_holders` 子樹不套用通用 volatile 欄位刪除或 instance-root 替換；B11 自身 PID 快照仍是候選規則，待擁有者追認。
  
  第 3 輪審查補強未核實 FAIL 的 fail-closed 行為：每筆 `unverified_failures` 都會在該側新增對應 `integrity_problems`，令 `integrity=false` 與 `ok=false`；非 bridge envelope 的 FAIL 只有在原始 failed 結果映射到本 case 時才由原始證據佐證，否則保留 envelope 自身來源。Bridge 與三種 runner 的 CLI observation 都拒絕空 argv、只有執行檔或只有實例路由選項，並以缺少必要 argv observation 診斷。logical argv 現依 Python root parser 與 Rust root spec 的語法，只在子命令前移除 `--socket`、`--endpoint`、`--bench` 及其值，支援分離值和 `--flag=value`；`--` 後與子命令層級 token 全部保留。`--socket`／`--endpoint` 由 CLI resolver 選定 daemon endpoint，`--bench` 經已儲存 bench 解析 endpoint，因此三者屬實例路由參數；其他 root 選項及所有子命令參數保留。差異 `verified` 改依實際來源逐筆核實：`value`、`rc`、`argv`、`call_count` 檢查 CLI 原始觀測檔 hash 與兩側 run／case 身分；bridge `verdict` 檢查 comparison／manifest 的 case／run 身分與 artifact 身分，若 manifest 有 comparison hash 宣告則一併核對；非 bridge `verdict` 指向已映射且已核實的 `l1-results.json` 結果列。同 case 的其他未核實線索不會單獨降級獨立來源。測試新增兩側來源矛盾反例與同一 case 映射 passed／failed 的混合結果覆蓋。
- `test_login_with_delay_and_noise` 的 Python 基線輪改為只觀察（擁有者裁決 2026-11-21）：Python 0.4.x 在每 50 ms 一行雜訊下會回 `*_PROMPT_TIMEOUT` 並自動重探，可能到期限仍未收斂，結果取決於主機排程；現在未收斂時發出警告而不判失敗，但整段期間出現的錯誤碼必須全部屬於登入逾時類，其他錯誤照樣失敗。Rust 輪維持必須 READY。
- OD-09 相關測試不再假設 `realhw/acceptance/longrun_acceptance.yaml` 的延後項仍是 `deferred`，門檻檔凍結前後都通過：`od09_env` 與 `LongrunFixture` 改由真門檻檔衍生尚未凍結的內容（`tests/fakes_od09.py` 的 `deferred_acceptance`，衍生結果以 schema 驗證）；`test_acceptance_file_schema` 與 `test_stage0_index_od09_item_ids` 改為斷言凍結前後兩種合法狀態各自的不變量。
- 修正 hosted CI 的 Python 相依、跨平台測試 fixture 與 Windows 路徑處理；將依賴 Bash／POSIX 的測項標為 `posix_only`，並保留 Rust 專屬測項在 Rust 輪執行。
- PR #278 十輪 hosted CI 審查的一批修正（只動 workflow 與測試，不動產品碼）：`rust.yml`／`tests.yml` 的後續步驟改為 `if: !cancelled()`、Linux `cargo test` 加 `--no-fail-fast`，前面步驟失敗時仍跑完第二遍 pytest、L1 鎖檢查與 Stage 2 黑箱（job 結論仍為失敗）；`test_login_with_delay_and_noise` 失敗時印出 session 狀態變化序列；`test_cmd_judge_reloads_parity_like_assemble` 固定日期（原自 2027-04-08 起必紅）；`test_stop_during_push_flushes_wal` 記錄 issue #282 的可觀察量並限制重啟後至多多執行一個 chunk 命令；結構檢查改以 AST／Dockerfile 指令序判定，不再釘字面次數與行序；sw-daemon 測試 rig 的共用等待上限改回 10 秒，只有 reboot recovery 那一處保留 60 秒。
- L1.5 Docker smoke 以逐行 BuildKit 輸出保留建置診斷；逾時時附上輸出尾端，並延長 hosted runner 的 smoke 等待上限。
- rust-linux 黑箱契約步驟改用 Stage 2 Rust CLI 與 daemon；Stage 1A 保留專用 CLI 委派回歸，避免以 Rust label 搭配 Python daemon 執行 Stage 2 測項。
- 放寬 hosted runner 上三項測試的外層等待上限，保留 Python 登入終態、Rust ServiceRig 狀態與 Windows 鎖路徑互斥的原判定。
- CI 的 Stage 2 黑箱步驟以 `tmp_path_retention_policy=failed` 讓通過的測試即時清掉暫存，避免 tmpfs（8G）被各測試複製的 bundle 塞滿；p7 golden 新鮮度測試改為 `posix_only`（重現的是 Linux Python 基線，Windows 的 Python 走不同平台分支）。
- PR #278 第六輪 hosted CI：systemd 黑箱等待 READY 的觀察上限 20 s → 60 s；bridge writer 停滯測試依比例放大時間（50 ms／500 ms）避開 Windows 計時粒度；p7 golden 新鮮度測試在安裝 google-re2 的測試輪略過（擷取以無 re2 為前置，由無 re2 輪覆蓋）。
- `test_stop_during_push_flushes_wal` 的 no_auto_resend 判準改以 DUT 端位元組位移檢查「重啟後才收到的 bytes 不含 chunk 命令」，取代完整行數比對；停機時寫到一半的 chunk 行被新 daemon 的換行補成完整行，不再被誤算為重送（判準仍在 DUT 端，真的重送仍會失敗）。
- PR #278 第八輪：rust.yml 結構檢查改驗 systemd 停機黑箱的三個 RX 靜定同步點與位移判定；`windows_pid_alive_never_terminates_target` 的 `cmd /c pause` 子行程改持有 stdin 管線，hosted runner 的 EOF stdin 不再讓它提前結束。
- `od09_freeze.propose()` 新增可注入的 `generated_at`（預設仍為現在 UTC）；od09 凍結測試改以固定時點產生提案，不再於 2026-11-20T09:00Z 之後因「now 早於 proposal.generated_at」全數失敗。
- Hosted Docker 驗證映像改用 HTTPS 連線至 Ubuntu archive；P7 auth golden fixture 同時設定 `HOME` 與 `USERPROFILE`，讓兩平台以相同合成家目錄解析 `~`，維持 Linux golden 不變。
- P7 golden 擷取將 profile 與暫存路徑正規化為相同的 `/` 格式，並以 `ntpath` 窮舉模擬 19 組情境；保留 Linux golden，不變更凍結鎖。
- 長跑 observer 在 Windows 獨占探測提早喚醒時，不再多取一筆樣本並跳過下一筆排定取樣；修正每 300 秒出現約 19.5 秒觀測缺口、僅比 gate 門檻少 0.5 秒的問題。
- `sw-pal` 的 `handler_spawner` 測試在 GitHub hosted Windows runner 上不再互相干擾：同檔測試依序執行，避免平行測試以 std `Command` 起的子行程繼承探針 handle 而誤判 LEAKED；期限溢位測試的子行程延長存活、偵測窗口放寬，斷言不變。
- 修正停止 daemon 時進行中的 `file.push`／`file.pull` 偶發回 framing `EXCEPTION`（`session actor stopped`）而非 OD-62 中止碼：drain 收尾的 `WorkerStopped` 先於傳輸 op 的 `OpFinished` 被 session actor 處理時，actor 隨即結束並丟棄傳輸的回覆通道。現在停機已排空但傳輸回覆仍待 OpRunner 結果時，actor 等該結果回覆後才結束，回應維持 `COMMAND_ABORTED_IN_FLIGHT`（已寫出 ≥1 byte，附 `chunks_sent`／`chunks_total`）或 `FLUSHED_BY_RECOVERY`；停止序順序、期限與其他命令不變。
- dev profile 將 `sha2` 以 `opt-level = 3` 編譯（`[profile.dev.package.sha2]`），消除黑箱更新測試（`test_cli_mgmt_update.py`、`test_cli_mgmt_l15.py` 共 6 支）在 hosted CI 成批逾時。根因是 `mkbundle.sh --dev` 的 debug bundle 約 230 MiB，`setup` 在預檢（`safety_check`）前要對來源與 staging 各驗一次、共約 850 MiB 的 SHA-256，而未最佳化的 sha2 只有約 60 MiB/s（軟體後端約 30 MiB/s）：本機到 `handoff_stop:replied` 掛鉤即需 12.7～15.9 s，2 核加負載時 20.2～22.9 s，超過測試的 20 s 等待上限。最佳化後同一段為 1.1～1.2 s（2 核加負載 1.7～2.1 s）。只影響 dev／test profile；release profile 設定與正式候選執行檔位元組不變，測試判準與等待上限未改。
- `wp73_rpc_reboot_clears_rx_for_console_unlock_service_rig` 等待 recovery 時每圈改推 10 ms 假時間（原為 200 ms）：原本的節奏會在較慢的 CI runner 上把 `ensure_console_unlocked` 的 2 秒假時間預算耗盡，使每次解鎖嘗試都在送出密鑰前逾時，session 落在 ATTACHED 而測試等到上限。等待上限由 60 秒改回 10 秒，逾時或落入終態時印出 session 狀態與 TX。只改測試，產品行為不變。
- 將長跑 observer 樣本測試改為完成六筆樣本後停止，以虛擬時鐘取代固定真實時間窗；同時保留至少四筆樣本須在原 0.3 秒窗口內完成的頻率判準與原有紀錄形狀斷言。
  
  另將 UART writer 停滯測試的期限與每步等待等比例放大，並驗證總排空時間確實超過停滯期限；L1.5 update 測試改以 rig 私有 by-id 目錄的 inotify 事件確認連結移除與復原後各有一次新掃描，仍保留 3 秒窗口及零 TX 判準。console overflow 測試先持有兩個 console PTY，再以 h1 的明確 client_id detach，固定 line-buffered 測試前提。
  
  依擁有者 OD-115，DF-23 黑箱測試改為只在 Rust 執行，並記錄 Python 0.4.x 的時序相依終態與偶發一次自動重試。
  P7 coverage 在 Python A 輪的 rust-only 節點已由 selector 精確 deselect 時，仍要求 A JUnit 可解析；缺檔或 XML 損壞會回報明確的證據缺失 GAP，不再讓診斷程式中止。
  
  補強 update 黑箱證據：僅掛入拋棄式 daemon 的 `opendir/closedir` trace，記錄 `opendir` 入口時間、PID、watcher TID、同一目錄 handle 與 link 狀態；掃描必須在 bridge 控制呼叫完成後開始。排空窗口使用啟動 CLI 子行程前的 monotonic 下界，並在 pause marker 後加入 150 ms observer 延遲驗證截止時間不被推後。舊版與新版 bundle 以各自版本輸入建置，rig 核對 manifest、版本與實際 executable。
  
  console overflow 測試持續保留 16390-byte payload、2 秒零 RX 與 warning 斷言；ownership 異常先記錄，待 DUT TX、WAL、stderr 與 attach/detach 回應都擷取後才判 FAIL，並以受控 ownership 交錯鎖定診斷完整性。hosted Windows bridge 測試容忍狀態檔原子替換瞬間的 `PermissionError` 後重試同一等待上限。
  
  ci-thin 雙版本更新驗收從同一乾淨 HEAD 建舊版與目前版 bundle；舊版由 HEAD 封存到指定 CARGO_TARGET_DIR 的隔離來源快照，只改快照內的 `VERSION`，不改寫目前 worktree 或其 Git 中繼資料。每次切換來源建置前僅清除共用 target 中的 `sw-proto`，避免沿用另一版來源內嵌的版本。準備器核對 CLI、manifest 與實際 daemon RPC 版本，並將 bundle 與 cargo artifacts 放在指定的 CARGO_TARGET_DIR 範圍內。
  
  黑箱沙箱入口先用相同 pytest 參數收集選取結果，只在被選 item 的 fixture closure 含 `update_bundles` 時預建雙版本 bundle；單檔、目錄與 nodeid 選取一致，marker 與 `--deselect` 完整排除後不建置。使用者自己的 collect-only 與收集失敗直接交回 pytest，不觸發預建。測試結束後預設回收自動建立的 bundle pair，並保留小型來源與 manifest 雜湊報告；只有 SW_G5_KEEP_BUNDLE_PAIR=1 才保留完整 pair。
  
  預收集與正式測試統一從 repo 根目錄解析 selector，並把 JUnit、resource report、coverage 與 pytest 輸出重導向到一次性探針目錄；預建失敗或正式 pytest 未啟動時，呼叫者的驗收檔不會被預收集覆寫。
  
  預收集外掛在 pytest-cov 初始化 controller 前改寫覆蓋報告參數，並隔離 pytest 設定檔中的 `log_file`；即使建置器隨後失敗，原有 XML 報告與日誌仍保持不變。
  
  sticky retarget 取消測試以既有 close／open hook 固定 actor 的取消事件順序：兩個窗口都先精確確認 `RECOVERING`，再放行 open worker，並在作業與 actor 完成後重新讀取公開的 `DETACHED` 終態；避免以發布前快照取代終態，同時保留取消後新路徑零開埠斷言。
- console attach 的 PTY handoff 與 timeout 現在以單一 token 狀態同步。timeout 勝出時關閉暫存 PTY，並撤回遲到的 console／lease；handoff 勝出時，即使 RPC 等待期限已到，呼叫端仍收到成功回覆。
- Rust BC-22 完成判定、stdout 裁切與 prompt evidence 學習全面分離，涵蓋日常使用情境與行首來源防線（issue 294）：
  
  - **靜置觀察期（0.5.1 產品不啟用，值為 0；機制保留給 0.5.2，見 `v051-rc2-line-quiet-off.md`）**：啟用靜置時，一般 profile-prompt agent `line` 命令的 prompt 只是候選，須在命令 TX 送完或最後一次非空 raw RX／資料發布（取較晚者）之後再靜置 Q 才完成；Q 為 `50 ms + 64 個字元時間`（`Q_ns = 50_000_000 + floor(64 × 每字元位元數 × 1_000_000_000 / 鮑率)`，飽和運算），依各連線世代 session 的 UART profile 計算一次，8N1 於 115200／38400／9600 為 55,555,555／66,666,666／116,666,666 ns。`background`、`completion_regex`、login／ready probe、self-test、recover、檔案傳輸、passthrough、interactive 與 reboot 不等待。50 ms 與 64 是擁有者同意試行的常數，不提供 profile／CLI／RPC／環境變數設定。
  - **期限與中間候選**：命令期限與 Q 同時到達算期限到，期限當下只分類與擷取 partial；未滿 Q 但已有合格候選時回 `PROMPT_TIMEOUT`、`partial=true`、`recovery_action=NONE`，不送救援鍵、session 維持 `READY`，沒有候選仍走原 recovery；較短的 silence cutoff 不得提前結束觀察。無 human 訊號時，prompt 之後只有完整行的中間候選可在滿 Q 後以 `done`／`partial=true` 完成：已知字面只移除字面、後續行保留；只有 regex 時保留候選行與其後內容；不學 evidence。
  - **採用前重驗**：line 命令採用前在同一臨界區重驗 RX 活動世代、視窗 revision、epoch、profile、human、raw 發布在途狀態、期限與這筆命令是否已中止；已讀到但尚未發布的 raw RX 不以舊快照採用，發布後依發布時間重新起算靜置；prompt evidence 只在判定通過重驗、實際採用時寫入，失效判定不學 evidence。命令已被 `command.cancel`、detach、release 或 stop 中止後，舊等待者越過 Q 或期限不再寫決策記號、不學 evidence、不改命令紀錄（沿用 TX fence 的授權失效訊號 `active_epoch` 失效與 op 已撤銷，等待者照原時機結束，前景槽釋放時機不變）；單純的停機凍結（停止序 `begin_shutdown` 只凍結 fence、不終止前景命令）不算中止，凍結之後、排空之前正常完成的命令照常寫決策記號（採用者並學 evidence，期限出口不學，與未中止相同）。human 輸入、detach、release、stop、list、cancel 在靜置等待期間不被阻塞（經真 Service／RPC 驗證），啟用靜置時（0.5.1 產品不啟用，測試以 override 注入公式值），Q 在重新 attach 換 profile 後依新鮑率重算、檔案傳輸在該 Q 下不等 Q 亦經真 Service／RPC 驗證。
  - **已知限制**：`cat` 等輸出中途出現 prompt 樣式內容時仍可能提早 `done`（0.5.1 不啟用靜置，與 0.4.x、rc.1 相同）（`partial` 視候選種類；TX 之後的 RX 有遺失，或保留了未證明的命令樣式前綴時仍為 `true`），以 decision META 與 raw log 查證；現有 profile 的整數 `stop_bits` 無法表示 1.5 stop bits（YAML 載入時截斷，Q 用整數值計算，只見於 5 data bits 的少見設定）；Q 的常數僅依據一台 Windows 主機高負載下約 17.6 分鐘連續輸出（CP210x 於 115200、CH340 於 38400），CH340 於 115200、FTDI 與 Linux／WSL usbip 未量測，Windows 原生 COM 與實體 UART 時序待驗證。
  
  - **完成與尾行裁切**：無 human、無 raw 半行時，優先以既有完整字面 evidence（echo 與無 echo 路徑皆支援同行 suffix 精確裁切，保留 NUL 與 prpl／Speedport prefix）或同 epoch 真實行首之完整 echo 前綴互證完成，其次為純符號短 prompt，最後採尾行非空 regex 啟發式（只觀測尚未換行的最後一行，zero-width 空匹配不為候選，須以 `[#$>%][ \t]*` 結尾且不以文字箭頭 `=>` 結尾，純 `=>` 加水平空白且完整覆蓋者除外）。行首匹配裁去尾行；非行首匹配（含只匹配結尾符號的 regex）仍可完成，保留整個尾行並設 `partial=true`。
  - **echo 剝除與 TX 邊界 echo 假設**：分開「已證明真實行首來源的 echo 剝除」與「TX 邊界 echo 假設」（須同時滿足完整命令緊接換行、原始起點等於本命令 TX `from` 且不以清理後 index 0 代替、post-TX RX 未遺失、起點與命令窗口均無 human 訊號含跨 `clear()` 保留之 raw 半行）；兩者同時成立時只剝除一次，不重複剝除唯一一行恰等於命令的輸出。假設於成功與逾時 stdout 出口一致套用，但僅作 stdout 剝除，不建立行首證據、不學 evidence、不影響候選分類與 recovery 分流。**已知限制**：不回顯裝置輸出第一行恰等於命令，或 TX 後非同步資料恰等於命令時會被誤剝（與 Python 0.4.x 及先前 Rust 行為相同，須以 raw WAL 查證）。
  - **兩種修剪與未證明內容**：僅遺失 TX 前前綴行首（`window_start <= from`）不可學習，但符合 TX 邊界假設者可剝除且不單獨設 `partial=true`；post-TX RX 遺失（`from < window_start`）則假設不成立、保留內容並設 `partial=true`。stdout 開頭保留未證明命令樣式內容（清理後才落於 index 0、clear／修剪後未證明帶前綴行、多次或混合折行、首行為命令真前綴的打斷 echo）時一律 `partial=true`。
  - **prompt evidence 來源**：僅接受同 epoch READY probe 獨立 nonce 後重現之完整 prompt，或真實行首可證明、位於最近一次 evidence 重設後且 regex 從頭完整匹配（`matched.start == 0 && matched.end == literal.len()`）的完整 echo 前綴互證；符號 regex、`clear()`／修剪窗頭與截取 suffix 不得建立 evidence。
  - **human 否決與過期逾時救援分流**：human 否決完成時只以已知完整 prompt 字面界定 stdout，否則保留未修剪全文。期限出口除既有 human／`Uncertain` 零救援外，因 epoch／profile 變更而過期無法提交時，依當下生效的 profile regex 重新檢查（不套用 TX 邊界假設）：仍有已證明行首之完整命令 echo 與其後 prompt 候選時回 `CompletionUncertain`（保留尾行、零救援），否則維持既有救援鍵流程。
  - **raw log 完成判定記號（`command_prompt_decision` WAL META）**：一般 agent `line`／`background` 命令經 `echo_evaluator` 線性化採納完成快照後、離開 gate 與 RX 鎖且結果發布前，以空 payload 寫入一次 `command_prompt_decision` META；具產品 Q 的 `line` 命令另記實際 `quiet_required_ns`、活動 anchor、decision monotonic 時刻、活動世代、尾端／中間候選位置及 `completed`／`deadline` 結算點，期限優先採納未滿 Q 候選時保留 `quiet_not_reached` 原因（catalog revision 11）。META 既有 `method`（`exact_literal`／`mutual_echo`／`regex_tail`）、`heuristic`、`boundary_proven`、`reasons`、epoch／revision、snapshot 與候選／裁切座標、WAL 查證範圍及 `partial` 不含 prompt、stdout、命令或秘密；寫出前於產品層與 `WalWriter::append` 檢查跨欄位與規則一致性，違規時透過既有 WAL 健康／loss 機制回報。stale 提案、無候選路徑與已中止的命令不寫決策記號，晚到 RX 不回填已提交 snapshot；期限分類記號的 `decision_kind=deadline` 不改 `command.get` 的 error／partial 結果，也不更動 mirror 或 Python 基線。
  
  - 更新中英操作文件及完成規則、WAL 查證與限制；新增實機回歸案例 `f1-prompt-cwd-change-completes`，實體 UART 驗證待擁有者安排。
  - 修正實機回歸案例對原 cwd 的還原：保留目錄名稱尾端的空白與 tab，並精確驗證還原結果。
  - 登錄實機回歸案例 `f1-prompt-cwd-change-completes` 至驗收案例清單（`necessity: conditional`、不入切片分母、BLOCKED-OWNER）；cases revision 前進至 2026-12-06.1，Slice 2.1～2.4 以 OD-76 追加 revision advance，分母維持 48／93／154／187。
- console 斷線或 detach 時，保留已接受且排在 human TX lane backlog 的輸入（包含已轉成 Replay 的項目）；在途工作結算後依序送出，再移除 client。若 session 在送出前失效，依 writer 的提交結果記錄未送出的輸入，寫 WARNING 與 WAL 拒絕原因，避免將已送出的輸入誤記為拒絕。
  - BC-16 手動密碼回顯窗口改用注入的單調 Clock；五秒只作讀空結算門檻，非空 RX 持續遮罩，主 reader 與零期限 drain 共用判準，持續資料沒有強制放行上限。
- 0.5.1 關閉 line 命令的靜置觀察期（擁有者決定，2026-12-08），並保留公式與機制給 0.5.2：
  
  - **使用者可見的變化**：一般 agent `line` 命令符合完成規則的 prompt 在該次判定即完成，不再另等 Q（115200 約 55.6 ms）。console 持續印 log、間隔短於 Q 時，命令不再等滿期限而回 `PROMPT_TIMEOUT`＋partial；`tests/test_multiagent_e2e.py`（假板子每 50 ms 印一行，5 agent × 3 輪）在 rc.2 候選決定性失敗，關閉後 rc.1 水準的 0.6 秒內通過。
  - **與 rc.1／0.4.x 同類的已知限制**：命令輸出中途出現符合 prompt 的內容時，可能提早完成，後續輸出不回填。rc.2 起有中間候選，範圍略大於 rc.1：prompt 樣式行之後全是完整行時，即使該行不是尾行也會以 `done`、`partial=true` 完成。
  - **不變的規則**：已知字面與 evidence、symbol／regex heuristic、文字箭頭 `=>` 結尾不算 prompt、human 保護、中間候選、期限優先與 recovery 全部維持。
  - **decision META**：不啟用靜置時 `line` 命令的 `command_prompt_decision` 不帶 `observation_mode`、`quiet_required_ns` 等七個靜置觀測欄位（17 欄）；以中間候選完成的命令不寫 `command_prompt_decision`。
  - **實作**：`OpRunner::spawn` 的 line 靜置值改取 `line_quiet::product_quiet_ns_for_uart`（常數 `PRODUCT_LINE_QUIET_NS_0_5_1`＝0，所有鮑率）；`quiet_ns`／`quiet_ns_for_uart` 公式、等待機制與測試 override 保留。測試台改以 override 明確注入公式值（`ActorRig::formula_line_quiet*`、`ServiceRig::build_formula_line_quiet*`），既有 Q 機制測試的 nodeid 不變；新增 `bc22_q_off_product_noisy_console_completes_without_q`、`bc22_q_off_product_plain_command_completes_at_prompt_batch`（產品 rig；前者在 prompt 前後 console 都持續每 10 ms 印 log，總長超過一個公式 Q）與 `line_quiet::tests::bc22_product_line_quiet_is_off_in_0_5_1` 證明產品值為 0。
  - 更新 `docs/command-completion.md`、README 中英段、`docs/rust-refactor/stage2-release-install.md` 與 `docs/rust-refactor/reviews/r2f2d6-case-map.md` 的靜置觀察期敘述。
- READY 階段的 `session recover` 完成前暫停佇列派送；Recover 成功時先以 `FLUSHED_BY_RECOVERY` 結束所有已受理的排隊命令，避免競態送出 q0。若 Recover 失敗且 file.push 已先結束，傳輸期間已排隊的命令仍以 `SESSION_BUSY`、零 TX 結算，傳輸結束後才提交的命令則恢復派送。
- 0.5.1 rc.2 修正批次的測試、L1 鎖檔登記、fixture 與環境修正。
  
  `contracts/state_file.schema.json` 的 session alias 列改為接受選填的 `source`（automatic／session／yaml，以 Rust 實作寫出的值為準），BC-18 補記 YAML target 列也會記 `source:"yaml"`、alias 行為不變、Python 0.4.x 讀到保留不動。孤立 surrogate 的 fail-closed 黑箱測試改依 BC-18 計算錯誤位置：Python 參考位置加上受測 artifact 在 aliases 區段插入的 `source` 欄位元組數；rc 1、Traceback 首行、原檔不動與不產生 `.corrupt` 的斷言不變。
  
  L1.5 情境 `l15-dut-reboot-port-alive`：重開機輸出補上產品認得的 boot banner（`U-Boot`／`Hit any key to stop autoboot`），在重開機期間的命令送出後才出現；原 fixture 只有 `boot done`，daemon 認不出重開機，重開機前未換行的 human 輸入會在重開後送上 wire。`no_stale_context_replay` 改在兩筆命令都到終態之後才判定，判定窗口從 DUT 重開那一刻起算；重開機期間送出的命令明確斷言以 `AUTOBOOT_QUIET` 結束且零 TX（Python 與 Rust 相同）；等待命令終態的上限放寬為 30 秒（命令 timeout 10 秒加 banner 延遲 3 秒再加餘裕）。
  
  `crates/sw-cli/tests/mgmt_update.rs` 的 journal recovery 測試改以同行程的 `set_mode`（chmod(2)）變更隔離 config 的權限位，不再 fork `chmod` 子行程。子行程在 exec 前持有測試行程所有 fd 的複本，會讓並行測試剛釋放的 `.install.lock` flock 延後放開，`rollback_twice_rolls_forward` 因而偶發 install_lock TIMEOUT。
  
  `tests/test_rust_win_scripts.py` 的 Windows 執行檔路徑改依 `CARGO_TARGET_DIR`（未設時為 `<repo>/target`），與 `scripts/rust/win-test.sh` 一致；gate 把 target 指到 worktree 外時不再找不到剛建好的執行檔，也不會誤用 worktree 內殘留的舊執行檔而假綠。
  
  L1 鎖檔更正（2026-12-02 編排者裁決，例外於 add-only）：`test_line_overflow_owner_change_keeps_full_diagnostics` 補登 `p7_gate:contract-blackbox-slice22-b` 與 `s22_gate:blackbox_rust`（linux）。
  
  SC-30 比照 OD-115：`p7_gate:contract-blackbox-p7-a` 的 selector、`scripts/rust/run_p7_ab.sh` 的 `P7_A_TESTS` 與 `tests/test_p7_gate_collection.py` 一起精確 `--deselect` `test_rust_quiet_mid_login_aborts_sc30`，Python A 輪 collect-only 不再多出這個 rust_only 節點；`tests/acceptance/regen_lock.py` 只放行這一個精確的 selector 遷移（不移除任何 nodeid）。
  
  p289 的 3 個 rust_only `test_doctor_profile_template_fields_*` 移出 Python 的 `p7_gate:python3-m-pytest-q-tests` 與 `s21_gate:pytest_full`（Python 輪必定 skip），CI 的 `regen_lock --check --base` 逐名核准這 6 筆移除。
  
  i294 登記的 18 個 lib 單元測試 nodeid 少了 `sw_core::`／`sw_proto::` 段，在 `p7_gate:cargo-test-workspace`、`s21_core`、`s22_gate:cargo_workspace`（linux）改為 cargo 測試清單中的真實 nodeid；CI 的 `regen_lock --check --base` 逐名核准舊名移除。
  
  上述 3 個 rust_only doctor 測試改由新的 `p7_gate:rust-only-doctor-profile-template-fields`（linux）承擔：`scripts/rust/p7_gate.sh` 新增「Rust-only doctor profile template fields」列，以 Rust CLI／daemon 執行 `-m rust_only tests/contract_blackbox/test_cli_mgmt_doctor.py -k test_doctor_profile_template_fields`，`p7_gate_report.py` 列為必要列。
  
  `contracts/state_file.schema.json` 再依「契約跟著實作改」補上 Rust 0.5.1（BC-18／i281）實際寫出的其餘 alias 列欄位：session 列的 `device_by_id`、兩種列的 `active:false`、`conflicting_session_ids`、`conflicting_device_by_ids`，以及 by-id 列的 `source:"by_id"`；這些欄位 0.5.0 都還沒有。新增 Rust 測試以 alias set／assign、by-id alias、衝突與舊列停用的情境產生 state.json，逐欄確認有寫出並以 schema 驗證。
- 0.5.1 rc.2 修正 Windows 原生 L1 的測試可攜性（不改產品碼）：`cargo_l1_results.py` 只採計 libtest `failures:` 段之前的結果行，父行程 panic 訊息內嵌的子行程輸出不再造成重複 nodeid。
  
  `ServiceRig` 新增 `RigPathStyle`：預設仍為 POSIX；把真實暫存路徑寫進 YAML 的 issue 311／312 測試改用 `Native`，在 Windows 依 `ntpath` 解析 `C:\…` 的 agent log 目錄，不再被接到 `/fake/profiles` 之後。
  
  issue 311／312 視窗回歸測試在 Windows 原生的第二層修正：agent log 預期內容改依 Python 文字模式（Windows `\r\n`）比對；事件規則完成的同步點另等 counter 寫回，避免下一筆 match 遇到同規則仍 busy 而被丟棄；over-1024 逐 byte echo 驗證依擁有者 2026-12-02 裁決改為結尾比對：逐 byte 只以不 sleep 的輪詢等 fake reader 恰讀出一 byte、EventEngine 之後的 observer 收到該次遮罩 chunk，console、WAL、mirror、agent log 與 event.tail 在整行結束後一次比對完整內容，不再因測試逐 byte 讀檔把 echo 拖過產品實時 5 秒的手動窗口（產品面加固另案處理）。
  
  `issue312_unfinished_wal_record_survives_abrupt_process_exit` 依 `session.console_attach` 回應的 `transport` 選擇 console 連線：Windows 原生（`tcp`）以 loopback TCP 連線並先讀掉 Telnet greeting，POSIX 照舊開 PTY。
  
  `daemon_process` 7 個依賴 PTY 假 DUT 的 wal_dir 測試依 OD-95 只在 POSIX 執行；另以 in-process daemon（FakeSerial）新增 4 個跨平台測試，在子行程以指定工作目錄啟動，涵蓋相對 `SERIALWRAP_WAL_DIR`、config 相對路徑的 `..`、system config 複製固化與重啟、config 目錄 symlink 後的 `..`。
  
  handoff 證據目錄改在執行期決定基底：執行期 `CARGO_TARGET_TMPDIR`（本平台絕對路徑）優先，其次為本平台是絕對路徑的編譯期值，否則改用 `std::env::temp_dir()`；交叉建置的 Windows 執行檔不再在 `C:\home\…` 留下目錄。
  
  issue 281 的 alias.list JSON Schema 驗證器改由 `SW_TEST_PYTHON` 指定直譯器（預設 `python3`），先探測能否匯入 jsonschema；不可用時回報「直譯器不可用」，不再誤報為 schema 不符。`win-runner.sh` 轉送 `SW_TEST_PYTHON`（WSL 路徑轉成 Windows 路徑）。
  
  `i294_r7_absolute_deadline_is_not_restarted_before_snapshot_wait` 與 `self_test_during_recover_after_boot_done_is_passive` 推進 FakeClock 前，改以 regex 等待已起算期限（`regex_wait_checks`）為同步點，不再於救援等待起算前推進而永不到期；判準與實時逾時不變。`self_test_during_recover_after_boot_done_is_passive` 另有一個成因：ActorRig 的非 threaded FakeClock 會在 regex 等待內自行推進（約 1 s 實時就耗盡 2 s 首鍵等待），測試執行緒在注入 boot_done 前被搶占時首鍵等待在 U-Boot quiet 解除前到期、Ctrl-D 被拒而 Recover 不回覆；改為情境期間持有 `FakeClock::sleeps` 鎖凍結自行推進，到測試自己推進時鐘前才釋放，self-test 被動回覆的 1 s 實時上限改為安全網。推進時 actor Tick 觸發的 READY 再確認 reprobe 若晚於 Ctrl-D 才清 RX 視窗，Recover 仍會看不到 prompt；此交錯涉及產品 reprobe 與 READY recover 並行，未以測試修正，轉觀察。
  
  rc.2 第 2 類偶發失敗（測試時序問題、產品行為正確）只改測試的等待時機與條件，判準不變：`issue312_f7_partial_echo_line_end_masks_prefix_in_rx_order` 釋放 writer 前改等 reader 已把部分 echo 後的 RX 行尾發布到 WAL 與 human console，不再以 fake 讀取計數當作 daemon 已處理。`i294_r19_timeout_submit_interleavings_preserve_pending` 的「決策後新 human submit 可在 timeout hook 釋放前入列」改為在 hook 仍卡住時等待入列事件（10 s 安全網，短於 hook 自身 30 s 的自行釋放），不再以 100 ms 實時上限判定。`issue311_secret_split_across_one_byte_rx_chunks_is_masked` 每個 byte 改等該次 read 的 RX WAL row 寫出後再檢查列數與遮罩內容（fake 讀取計數在 reader 寫 WAL 前就遞增）；逐 byte 迴圈期間持有 ServiceRig 的 `FakeClock::sleeps` 鎖凍結登入等待的自行推進，避免測試的實時延遲被換成假時間、使登入在 echo 送完前逾時。
  
  `bc16_window` 的 agent log 預期內容改依 Python 文字模式比對（Windows `\r\n`，與 issue 311／312 相同的 `text_mode_bytes` 作法）：新增 `agent_log_text`，`close_sample` 的 `EndsWith` 收尾標記與六出口／async／C13／C20a／wall skew 的 agent log 精確比對都先轉成本平台的文字模式位元組；WAL、mirror、console、result_tail 與空出口檢查不變。POSIX 行為不變。
  
  Windows gate 腳本對 WSL interop 的暫時性失敗（hv_sock 配置失敗導致 `cmd.exe` 偶發無法啟動）加有界重試：`win-runner.sh` 的 `cmd.exe /c exit 0` preflight 與 `%LOCALAPPDATA%` 讀取、`win-stage-lib.sh` 的 `%LOCALAPPDATA%` 讀取，最多 4 次、間隔 2／5／10 s；全失敗時印出最後一次的 rc 與 stderr，之後的訊息與結束碼不變（fail-closed）。測試執行檔的啟動與有副作用的呼叫不重試。新增 `tests/test_rust_win_probe_retry.py`。
- `contracts/coverage_map.yaml` 的 `bc:BC-24` 移除 `#[cfg(windows)]` 節點 `cargo:sw-pal::process_ctl::spawn_daemon_detached_standard_handles_are_isolated`（rc.2 Linux gate 探路中 Slice 2.4 contract-coverage 因此對 `bc:BC-24` 判 `nodeid not collected`，exit 1）。
  
  這個節點只在 Windows 編譯，`coverage_map` 目前無法對單一節點標平台，留在 BC-24 會讓 Linux 契約覆蓋必然判缺。它的必過證據沒有放寬：`tests/acceptance/l1_required.lock.json` 的 `s21_core`、`p7_gate:win-test-sh-non-com`、`s22_gate:win_test` 三個 Windows 集合仍要求它通過。0.5.2 待辦：`contract_coverage.py` 支援單一節點的平台限定後，把引用加回 BC-24。不改 `contract_coverage.py`、不改任何測試與 nodeid；`contract_revision` 因 `contracts/` 內容變動而前進（見 commit 訊息）。依 OD-112 的編排者裁決（rulings v051 2026-12-09，BC-24 Windows 專屬節點），擁有者可推翻。
- POSIX `FileLockGuard` 在 drop 時先明確 `flock(LOCK_UN)` 再關閉 fd，符合型別文件「drop 時明確解鎖，再關閉 handle」（與 `InstanceLockGuard::release` 一致）。
  
  根因：flock 綁在「開啟檔案描述」而非單一 fd，原本 drop 只 close；同一行程在別的執行緒 fork 子行程時，子行程在 exec 前持有 fd 複本，鎖要到子行程 exec（close-on-exec 關閉複本）才放開，期間重取鎖回 `EWOULDBLOCK`。rc.2 Linux gate 探路中 `sw-pal` `fs_lock::file_lock_nonblocking_contention_wouldblock` 整支 binary 約 5.4% 因此偶發紅。rc.1 卡關點第 10 項（`sw-cli` `rollback_twice_rolls_forward` 安裝鎖逾時）走同一條鎖取得與釋放路徑（`install_layout::install_lock` → `FileLockGuard`），經讀碼確認機制相同；該測試端的 fork 已於 f36759e8 移除，本修正讓產品鎖本身不再受 fork 窗口影響。
  
  新增單元測試 `fs_ops::lock_guard_tests::drop_unlocks_even_when_fd_duplicate_remains_open`：以 `try_clone` 複製鎖檔 fd 模擬 fork 窗口，drop guard 後新開檔必須能非阻塞取鎖（只 close 的實作必然失敗）。`crates/sw-pal/tests/fs_lock.rs` 的重取鎖斷言失敗時改印出 Err 內容，節點名稱不變。
- BC-22 啟用靜置（測試以 override 注入公式值；0.5.1 產品不啟用）時的 Service／RPC 測試同步修正（rc2fix-1，issue 294）：`bc22_rpc_middle_candidate_meta_matches_rx_wal_range` 在 4 份並行的高負載下偶發失敗（`Armed { at_ns: 55555554 }` ≠ `Deferred`）。
  
  根因在測試、產品行為正確：reader 對同一筆 raw RX 會兩度推進 line 活動世代——讀到時（anchor＝讀到時刻）與發布進視窗時（anchor＝發布時刻，產品依規則以發布時刻重新武裝靜置）。等待者在第一次推進就會發出 `Armed`，此時回覆尚未發布；測試取到該 `Armed` 就把它當成發布點、立刻把時鐘推到 Q−1，reader 在這之後才發布，等到的就成了第二個 `Armed`。
  
  修法只等明確事件、不放寬斷言、不改產品與預期值：`crates/sw-daemon/tests/support/service_rig.rs` 新增 `rx_baseline`／`wait_reply_published`（reader 已計數收齊並把文字追加進視窗，與 sw-core 測試台 `inject_rx_reader_processed` 同一種屏障）；`bc22_line_quiet_rpc.rs` 的 `arm_with_reply`／`arm_drifted_candidate` 與 `bc22_rpc_middle_candidate_meta_matches_rx_wal_range` 先等整段回覆發布才取 `Armed` 並推進時鐘；`file_transfer_rpc.rs` 的 `bc22_rpc_file_transfer_does_not_wait_for_q_under_product_quiet` 對照段有同一缺口，一併修正。`crates/sw-core/tests/command_exec.rs` 的產品 Q 節點逐一核對，回覆皆經 `inject_rx_reader_processed` 或刻意以 hook 暫停發布，無同類缺口。不新增、改名或移除任何 nodeid。
- Slice 2.4 出口腳本 `scripts/rust/slice24_exit.sh` 的斷路器列改走 `slice_breaker.py evaluate-gate`（與 `p7_gate.sh` 對 2.3 相同）並寫出 `breaker.json`；`slice24.md` 新增「承接率斷路器」段，列出實際狀態、gate 判定、豁免出處與 `breaker.json` sha256／exit，driver 列在豁免時註明實際狀態、缺 `breaker.json` 時判 FAIL。
  
  這一項只改出口腳本的呼叫方式與報告，不含豁免：沒有擁有者豁免時，窗口結束後 evaluate-gate 維持 exit 3（fail-closed），`breaker.json` 與 `slice24.md` 仍保留實際 INSUFFICIENT 與判定原因。2.4 的擁有者豁免（OD-116）由另一項變更套用，見同版「Slice 2.4 承接率斷路器納入擁有者豁免」。`docs/rust-refactor/plans/09-slice24-transfer-flash.md` 對斷路器呼叫方式的描述同步更新。
  
  新增測試（`tests/test_slice_breaker_snapshots.py`，資源標記比照 `tests/test_slice24_cases.py`：模組層只留 `core_portable`，逐支 `memory_only`／`process_rpc`，子行程帶 `-I -X utf8`）：無豁免／有豁免兩種情境都用 tmp_path 的合成凍結檔與快照夾具驗證，對 repo 內真實 `slice_2.4` 凍結檔只驗結構，不斷言有沒有豁免。
- Slice 2.4 承接率斷路器納入擁有者豁免（OD-116，2026-12-09）：`scripts/rust/slice_breaker.py` 的豁免規則由「只認 OD-87／2026-11-14 的 2.1～2.3」改成「每個切片一組（裁決編號、裁決日期）」規則表，2.4 對應 OD-116（2026-12-09）；`tests/acceptance/breaker/slice_2.4.amendments.json` 在套用當下的最後一筆修訂原地新增 `breaker_exemption` 欄位（做法比照 d42d5558 對 2.1～2.3 的 OD-87 豁免；修訂筆數不變）。理由：比照 OD-87——0.5.0 收尾漏記窗口內快照屬流程缺漏（快照沒記，不是沒有進展）；豁免只解除 gate 阻擋，實際判定值（INSUFFICIENT）與原因仍保留於 breaker.json 與出口報告；OD-02 超限不在豁免範圍。
  
  豁免只解除 gate 阻擋，不覆蓋實際狀態：`breaker.json` 與 `slice24.md` 仍保留實際 INSUFFICIENT、快照數／分母與判定原因，`gate_verdict` 為 `OD-87_EXEMPT`（字串值沿用，泛指擁有者豁免；實際裁決見 `exemption.decision`），`slice24_exit.sh` 的 `slice-breaker` 列因而 exit 0。OD-02 超限（Stage 2 已耗週數＋剩餘預估 > 24 週）不在豁免範圍：2.4 一旦 OD-02 超限，實際與 gate 判定皆為 FAIL、exit 1。2.1～2.3 的豁免規則（OD-87／2026-11-14）與行為不變。
  
  新增測試（`tests/test_slice_breaker_snapshots.py`）：真實 2.4 凍結檔的「有豁免」斷言與 CLI exit 0 且保留實際值；合成夾具驗證規則表（裁決編號／日期不符即拒絕、od02 不被豁免、2.1～2.3 不接受本裁決）。
  
  `slice24_exit.sh` 的 `slice24.md`：driver 列改顯示「豁免（裁決編號；實際狀態）」，「承接率斷路器」段加註 `OD-87_EXEMPT` 為泛指字串值、實際裁決編號與日期見「豁免」列；`docs/rust-refactor/plans/09-slice24-transfer-flash.md` 對豁免語意改為依 `slice_breaker.py` 實際行為描述（豁免解除 INSUFFICIENT 與「tripped 但 OD-02 未超限」，OD-02 超限不豁免）。
- `tests/test_stage3_ab_manifest.py::test_stage3_t3_changelog_has_only_current_optional_base_behavior` 不再無條件讀取 `changelog.d/rust-p9-03-ab-manifest.md`：發版時 `python3 -m policy_check.changelog collate` 會刪除該 fragment 並收斂進 `CHANGELOG.md`，原測試在合回 main 後必紅。改成 fragment 存在就讀它；不存在時改以第一句錨定 `CHANGELOG.md` 內已收斂的對應 bullet，做同樣的關鍵內容斷言（`base_revision` 是選用、不得出現「要求可信 base revision」；找不到條目或關鍵內容不符都會失敗，不是無條件通過）。節點名稱不變，不新增、改名或移除任何 nodeid。
- `crates/sw-core/tests/timeout_recovery_keys.rs` 的 `stale_mailbox_input_after_recovery_is_not_replayed` 測試台順序競態修正（純測試，不改產品碼）：裝上 `RecoveryStart` 屏障後原本呼叫 `h.advance(2s)`，其結尾的同步 `get_state` 與 op runner 自行送出的 `RecoveryStart` 同走 control lane；`RecoveryStart` 先入列時 actor 停在測試屏障上，`get_state` 等滿 5 s 後 internal timeout（`--exact` 單跑約 1/100）。
  
  修法：屏障 entered 之前只推進 FakeClock（兩次 1 s）並投遞 `ControlEvent::Tick`，不做任何同步 RPC；斷言與語意不變（recovery 之後 stale mailbox 輸入不得重播）。以暫時移除 `RecoveryStart` 的 `invalidate_input` 驗證測試仍會紅在「舊 epoch input 不得回放」斷言（`--exact` 19/20 與修正前相同；整支 binary 平行跑修正後 83/100、修正前 94/100，差異可能來自時序雜訊，也可能是推進方式改變所致，未能分辨）；該負向斷言本身在 `is_done` 後立刻檢查，回放尚未寫出時會漏紅，修正前就存在，不在本修正範圍。同檔其餘 `h.advance`／`advance_until` 呼叫都在屏障之外，不受影響；另一個 `RecoveryStart` 屏障測試（`stale_recovery_start_does_not_invalidate_new_connection_input`）在 entered 前不做同步 RPC。不新增、改名或移除任何 nodeid。
- `scripts/rust/cargo_l1_results.py` 對測試執行檔的清單探測（`--list`、`--ignored --list`；不執行任何測試、無副作用）加有界重試，消除 WSL interop 偶發啟動失敗使整份 L1 報告 `finished=false` 的基礎設施中斷（rc.2 共用證據第 2 輪 `test_win_test_report_schema`：25 支 exe 只收集到 2 支、0 個測試失敗）。
  
  - 重試條件：該次探測無任何 stdout，且結束碼屬啟動失敗類（1、126、127）才重試；有輸出的非 0（清單探測回報的真實錯誤）、`win-runner.sh` 自身的 `exit 2`、libtest panic（101）、逾時（124）、訊號結束一律不重試。
  - 次數與間隔比照 `win-runner.sh` 的 `probe_retry`：最多 4 次，次間 2／5／10 s（`SW_WIN_PROBE_DELAYS` 可覆寫，僅供測試）；`--list` 與 `--ignored --list` 各自獨立重試。用盡仍失敗維持原行為（`finished=false`、非 0 結束碼、不執行任何測試）。
  - 稽核：每次失敗（含最後一次與重試成功者）寫入報告 `provenance.list_probe_failures`（crate、target、probe、attempt、rc、complete、stdout_empty、stderr 末 2000 字元、是否重試）並印到 stderr；`--list-only` 輸出鍵集合不變，只印 stderr。順手補上 list 階段 stderr 未留存的觀測缺口。
  - 實際執行測試的啟動（含 cap run）仍不重試。Linux 與 Windows 共用同一收集器，同樣受益。
  
  新增 `tests/test_rust_cargo_l1_results.py` 的 9 個案例（假 runner，不呼叫任何 Windows 程式）並登記於 L1 鎖。

### Security
- - 自動登入密碼在 TX 前啟用單一 pattern 內容遮罩：完整回顯在寫 WAL 前換成等長 `*`；可能是 secret 開頭的尾段會扣住、不發布也不參與 prompt 判定，一旦已比對 prefix，後續失配或行尾前仍以 `*` 結算，真正的非 prefix byte 依原順序發布，絕不因逾時明文放行。首次完整命中後停止遮罩；登入結束時未決前綴以 `*` 釋出。secret 等於 prompt，或 secret 以 prompt 開頭且 DUT 不回顯時，登入會以既有 prompt-timeout 錯誤碼結束；有回顯的重疊情境仍可完成登入。WAL META 僅記 byte 長度。
  - issue 312：手動登入密碼仍在 actor 接收當下依 session 提示窗口分類；TX payload 省略 secret bytes，並記錄長度與 `human:<client_id>` source META。RX 遮罩窗口在 writer 嘗試寫出第一個 secret byte 前開啟，窗口內所有非 CR/LF RX bytes 等長換成 `*`；RX 行尾維持原值與順序。輸入者換行寫出後，reader 看到下一個 RX 換行時窗口結束；輸入者換行確認寫出後以注入的單調 Clock 設五秒門檻；門檻已到且同一窗口取得 TimedOut 或 Data(0) 才因期限結束，Woken、EOF、讀取錯誤與 stop 不算讀空。非空 RX 持續遮罩，不設強制時間或位元組放行上限，bridge epoch 結束時清除。窗口不保存密碼內容、不做增量比對。已知限制：write would-block 且 0 byte 尚未送出期間的 DUT 輸出仍被遮罩；reader 若在 writer 回報換行前先處理 echo 行尾，最多多遮下一個 RX 行；若密碼回顯前先到一行非回顯輸出，窗口會提早結束，後到回顯可能明文發布。窗口內其他非回顯非同步輸出（例如 kernel log）也會被遮罩。提示送到 console 前已輸入的 bytes 屬窗口外；沒有匹配的 `password_regex` 且沒有可辨識的 console unlock 提示時，輸入仍可能明文記錄。
  - i311-f6：line-buffer 的模式與 secret 分類共用出列當下的 password generation 快照，實際被當作 secret 的文字一律以一般 line 模式送出；先入列的普通 `vim` 仍可在 secret 窗口結束後建立 lease，反向排隊亦不得因文字開啟 lease。tracker 鎖只在分類與窗口狀態更新的短區段持有，TX would-block 時 RX reader、cancel 與 shutdown 仍可前進。raw 模式每個接收 chunk 各有一筆判定與 META，line-buffer 每次出列整行判定一次。
  - i311-f7：human secret 分類改在 actor 接收當下只判定一次；line mode 出列與 raw chunk、backlog、deferred replay、interactive lease、TxWriter 與 WAL/META 共用同一判定，writer 不再依提交當下窗口重新分類。deferred 合併與撤銷後 restore 保留每筆 actor 輸入邊界；手動密碼 RX 出口依 BC-16 窗口規則共用同一遮罩與位元組順序。issue 311 自動登入維持原有單一 pattern 的內容遮罩。
  - i311-f10：line-buffer 在同一輸入 chunk 內將相鄰 LFCR 與 CRLF 摺成單一行尾，跨 chunk 行為維持原狀；raw 與 deferred replay 在同一輸入的首個行尾後清除 secret TX 分類，後續一般命令保留 TX WAL payload，且不重新開啟 RX 遮罩窗口。BC-16 與其已知限制不變。
  - i311-f11：raw 輸入 chunk 維持單一 TX job；actor 將 secret 範圍帶到 writer，由 writer 將首個密碼行及其完整 CRLF／LFCR 行尾記為長度 META、後續一般內容記為 TX WAL，直接送出與 deferred replay 共用此分段。writer 確認第一個行終止 byte 後先發布提示世代已消耗，再等待 reader 排空。
  - i311-f13：新 bridge 在 reader 啟動前依 actor 已接受的 profile matcher 初始化，並隨 `OpenBridge`／`ClaimCustody` 傳入開埠工作，避免 manager profile 鏡像更新前 reader 使用舊 matcher；adopt 不清除已辨識的提示世代。只有確認寫出行終止 byte 才消耗世代，結果不明時保留 secret 判定。human secret drain 逾時後由成功同步恢復行尾結算，最多額外遮一行；`secret_tx` 契約分列自動登入與手動輸入的 WAL 外層形狀。BC-16 與既有窗口限制維持不變。

## [0.5.0] - 2026-11-22

### Added
- Rust daemon 啟動時讀取 release manifest 指紋快照；`health.status` 依序輸出 `code_fingerprint` 與 `code_path`，一般 RPC 僅在指紋可用時附加 `code_fingerprint`。
- OD-39：func-test runner 新增 `pre_daemon_steps`（daemon 啟動前步驟）、`assert_when`／`assert_value`（條件式斷言）、`assert_wal_tx_total`（cmd_id TX 總和聚合斷言）、`assert_any`（OR 斷言）、`query_dut_generation`、`assert_wal_window`（以 WAL 紀錄判定 op 窗口）與 `assert_wire_offsets`；Slice 2.1 的 exclusive-conflict／credentials／partial-tx-abort 情境改用之，bridge 工具樹未改。OD-43：`rx_rate_window_entries` 的 NC-P5-01 依 DF-22 結案。OD-41 依裁決停下回報（五種事件在兩個 daemon 的 WAL 皆無對應紀錄）。
- Slice 2.1 gate 的 WAL 寫入效能判定改依主機類型選門檻（擁有者裁決 OD-66）：WSL2 證據使用 append p50 ≤ 0.050／p95 ≤ 0.100／p99 ≤ 0.200 ms、rotate 最大停頓 ≤ 100 ms，且每項不得劣於同主機同時段的 Python 基線（基線證據一併匯入）；原生 Linux／Windows 維持規格 §1.2 原門檻。判定一律以證據數值重算、可匯入多輪取最差，判定結果標明所用門檻。
- Slice 2.1 gate 新增 Python 基線 parity section（以完整 selector 的新集合 `s21_gate:py_parity_full` 實跑，舊集合保留並仍由全套 pytest 判定），以及 OD-55 四個 linux 能力集合各自的 section：gate 先探測能力（CAP_SYS_ADMIN、systemd user 執行期、原生 Windows），具備才以 `--caps` 實跑，否則記證據不足並標明所需能力與實跑方式，不得記 PASS。`test_cargo_toml_bypass` 改用明確參數 id，在 pytest 9.0.3 與 9.2 下 nodeid 相同。
- 新增 Windows COM 至 loopback TCP 與 WSL PTY 橋接器、隔離測試，以及 Linux 24 小時長跑操作程序。
- ### Added
  
  - Rust daemon 承接 #234 `boot_done_regex`：boot quiet 期間 RX 命中 profile 的開機完成訊號即提早解除 quiet，與 `login_regex`／`prompt_regex` 同列判定、受 `bootloader_prompts` 尾行例外約束、無效 regex 靜默略過；不清 `ready_reconfirm_pending`（仍由 nonce probe 確認）。
- ### Added
  
  - Rust 重構 P7 Task 15：事件 dispatcher 子程序池（per-rule 併發 1、per-daemon 上限、`event_dropped`／`fire_completed`／`fire_timeout`／`fire_failed` 事件與 counter 更新，payload／env 對齊 Python），以及關機時有期限的 handler 終止（SC-11 細化、R1-F2 停止受理）。
- ### Added
  
  - Rust 重構 P7 Task 16：Rust Event Engine（規則 CRUD、COM 啟停、counter reset、reload、tail；auto enable 的 `ALL` 展開與事件順序對齊 Python）與 10 個 `event.*` RPC 分支（engine 掛上後提供）。
- P7 Task 12：Rust event engine 的 `LineBuffer`（16 KiB 切行、嚴格 `>` 截斷、截斷段不剝 `\r`、UTF-8 replace＋ANSI 剝除，golden `line_buffer` 鎖定）與 `matcher`（regex 只看前 4096 字元、contains 字面量、scope→profile→max_fires→cooldown gate 與 debug `match_skipped`、drop-oldest 有界佇列與 `event_dropped`、求值例外收斂、stop 2 s WARNING、`replace_rules` 失敗保留舊 compiled 與 Python 同）。上游補件 UP-P7-02：`sw_proto::pyre::compile_capturing`／`PyRegex::search_groups`（保留全部擷取群組，供 `MatchResult.groups`）。
- ### Added
  
  - Rust 重構 P7 Task 13：事件規則註冊表（`RuleRegistry`）、fire counter（`CounterStore`，write-through 快取）與 `events.ndjson`（`EventLogger`，10 MiB×3 輪替、`tail` 過濾與切片語意）的 Rust 承接；`DaemonDirs.events_log_path`（`SERIALWRAP_EVENTS_LOG_PATH`）。
  
  ### Fixed
  
  - Rust 承接 DF-01（不合法 rule_id 不碰檔案系統）、DF-09（規則檔 ValueError／TypeError 收斂為 load 失敗、不崩潰）、DF-18（tmp→正式檔一律覆寫式取代）。
- ### Fixed
  
  - DF-15：事件引擎取用該 RX chunk 的精確 WAL seq（reader 於 WAL append 後依序呼叫 RX observer，observer 例外不影響 reader）。
  
  ### Added
  
  - Rust daemon：Event Engine 隨 daemon 啟停（先於 bootstrap attach 啟動；停機時於 drain 前停止受理、drain 後以共用期限收尾 handler），10 個 `event.*` RPC 正式提供；`SessionManager` 承接 `BridgeQueries`（`known_coms`／`profile_for`／`active_cmd_id_for`）。
- ### Added
  
  - Rust 重構 P7 Task 14：跨平台事件 handler 子程序執行器（POSIX setsid＋fd CLOEXEC＋killpg SIGTERM→SIGKILL；Windows Job Object、`cmd.exe /d /s /c` shell、只繼承 stdio pipe），對齊 SC-26。
- ### Fixed
  
  - Rust daemon `health.status` 的 `multi_open_detail.holders_status` 對已 attach 但已消失的 tty 回 `ok`（與 Python `detect_multi_open` 略過不存在 tty 一致），不再沿用更新／回滾確認釋放的 fail-closed 掃描而回 `unknown`；更新／回滾路徑維持 fail-closed（目標 tty 身分不明即 `DEVICE_STILL_HELD`＋`holder_unknown`）。
- ### Added
  
  - Rust 重構 P7 Task 10：agent log 改由 reader 端同步寫入（不經 session actor 佇列、不丟資料），文字模式換行與 Python 相同；`session.log_start`／`log_stop`／`log_status` 回應與 Python 位元組相容。
- P7 Task 3：Rust 全平台 Login FSM——`ensure_ready` 補 bcm／`post_login_cmd`（含 #174 login guard 與逾時分流）、console unlock 被動靜默解鎖（錨定 nonce、CFE 尾行判定、空行辨識 1 s）、`detect_template`、`maybe_reclassify_flood`（RX_FLOOD ≥ 20000 bytes/10 s）；無效 regex 以 `LoginOutcome::Raised("error")` 立即結束、TX 拒絕／未提交／部分寫出以 `LoginOutcome::Aborted` 結束且不再送任何 byte；`LoginIo` 增 `cancel`（`RunCancel`，SC-30）與 `class`、`tx` 改回 `TxReport`；`RxShared::wait_for_regex_cancellable` 以喚醒通道等待（不輪詢）。以 Python 基線 golden `login_fsm_scenarios` 69 列逐列鎖定 TX 序列、結果與虛擬時間。
- ### Added
  
  - Rust daemon 承接 SC-30（OD-35 擁有者裁決維持）：自動 login／attach probe／既有 bridge 再探／READY 再確認／reboot recovery 進行中偵測到會擋 probe 的 boot banner 時，於同一事件內取消該 run（`RxShared::cancel_login_runs` 使 run 端 `RunCancel` 轉真）並收斂——非 READY 收斂 ATTACHED＋`PROMPT_UNAVAILABLE`、READY 不變、自動重探記 attempt、reboot recovery 回等待迴圈；banner 前已取得但尚未套用的成功結果不得推 READY、不得解除 #162 gate。console unlock profile 不取消。
  
  ### Fixed
  
  - SC-30 取消 login run 後，舊 run 遲到的完成事件一律依 `(epoch, fsm_gen)` 丟棄，不再被同 epoch 新 run 的分派接受（reboot recovery 誤推 READY、手動再探誤回覆新等待者）。
- 上游補件（P3 缺口，UP-P7-01）：新增 `sw_proto::pyre::escape`，語意與 CPython 3.12 `re.escape(str)` 逐位元組相同；附 `contracts/golden/pyre_escape.tsv` golden、產生器 `gen_pyre_escape.py` 與新鮮度測試（P7 Task 3 前置）。
- P7 Task 4：Rust quiet gate 純函式 `boot_quiet_blocks_probe`（console unlock／passthrough 不擋 probe）、`QuietState::agent_gate_active`、`submit_gate_reject`／`execute_gate_reject`（與 Python `gate_responses` golden 位元組相同）；passthrough 的 `on_rx_text` 不 arm（SC-35）。SessionCore 的 attach／再探／reboot recovery 改以 `boot_quiet_blocks_probe` 判定 quiet；console unlock profile 的 quiet arm 不推進 fence 登入世代、不擋其登入 probe（`FenceState.probe_quiet_exempt`），在途 unlock run 的結果照常套用（parity #49，與 Python 不遞增 `login_gen` 同）。arm 時改呼叫 07 `invalidate_human_input` 一項待 P6 07 T6。
- ### Added
  
  - Rust 重構 P7 Task 9：`session.recover` 的分支順序與回應組裝對齊 Python（手動 recover 重置自動重探進度）；force recover 依 1 秒輪詢點判定 READY、最多 10 次，並發呼叫各自輪詢。
- P7 Task 5：Rust readiness reprobe（`reprobe.rs`）——`_prepare_reprobe_locked` 13 步（帳密終態、exhausted、退避、quiet、RX 安靜 3 s、human 活躍、single-flight）、`_record_reprobe_attempt_locked` 退避 2／4／8／15 s 至 10 次耗盡、`_reprobe_target_still_valid_locked`（READY＋bootloader 尾行 → 直接落 READY_UNCONFIRMED 終態、last_error 不動）、`_finish_probe_reprobe`（pending 中確認失敗累加、bootloader 尾行 → `BOOTLOADER_STUCK`＋`matched_prompt=`）；以 Python golden `reprobe_decisions`（43 列）、`reprobe_valid`（18 列）逐列鎖定。SessionCore 1 s tick 接線：ATTACHED／READY 再確認走既有 bridge probe、DETACHED 逾時類失敗自動重新 attach；`session list` 的 `reprobe_attempts`／`next_reprobe_at`／`reprobe_exhausted` 改輸出實值。
- P7 Task 2：`session_auth.rs` 以 Python 基線 golden（`env_file`、`auth_resolution`）鎖定帳密解析，並修正與 `auth.py` 的偏差：env 檔改以 universal newlines＋`\n` 切行與 Python `str.strip` 語意、`env_file` 先 `os.path.expanduser`（`SysEnv::path_flavor` 選 posixpath／ntpath）、`local or environ` 保留環境變數空字串、補 `env_file 不存在`／`無法解析 env_file` WARNING（`resolve_session_auth_with_warnings`）；`SessionAuth` 除錯輸出遮蔽密碼與 console unlock 值。
- ### Added
  
  - Rust 重構 P7 Task 17：session RPC（self_test／recover／attach／log_*）的 Slice 2.3 行為回歸鎖（參數轉型順序、`force` 依 Python 真值、passthrough attach 不 probe、log 回應鍵序、session 公開欄位）。
  
  ### Fixed
  
  - Rust daemon `session.attach` 在 bridge 存在的 FLASHING 與 reboot recovery（RECOVERING、無 drain）狀態下，回應改為 Python `_attach_state_result` 的 `{"ok":false,"error_code":…,"session":…}`（不再多帶 `selector` 或 drain 欄位）。
- P7 Task 6：Rust transport stall 分類（`transport_stall.rs`：`is_transport_refinable_error`、`classify_probe_failure`（零 RX＋曾有 RX＋凍結 ≥30 s）、`transport_stall_hint` 逐字、`refine_probe_failure` 的一次性告警 log／WAL META 與 login 失敗碼 RX tail detail），以 Python golden `transport_stall`（30 列）鎖定；sw-pal：POSIX `UsbTopology` 由 sysfs tty `device` 連結解析 USB busid（`SysfsUsbTopology`，可注入 root）、Windows 恆 `None`；`FsOps` 寫入側 `open_append`／`create_truncate`／`file_size`／`remove_file_if_exists` 原生實作（錯誤訊息照 Python `str(OSError)` 帶 `: '<path>'`）。
- P8（Slice 2.4）Task 5：新增 `OpTransferPort`（`crates/sw-core/src/file_transfer/op_port.rs`），以前景 op 的 `OpCtx` 實作檔案傳輸的 `TransferPort`：一般命令補一次換行、echo-ACK 節流逐段送出並以 echo 確認後才送下一段（以字元切段、去尾端 CR／LF、容許段間雜訊與 ANSI；全部確認才送換行，停滯回 `ok:false` 且不送換行）、取消半行 `\x15\n`（`cmd_id` 為 null）、RX 讀取與可取消的 prompt 等待（期限依注入 Clock；timeout 為零不檢查即回 false）。TX 被拒或等待被取消時回 `TxRejected`，被拒那筆不重送，reason 依 fence 現況分類（quiet／reconfirm → Quiet、凍結 → Draining、epoch 過期 → StaleGeneration、op 撤銷 → Cancelled、其餘含 FLASHING → Other）。`TxJob` 新增 `aggregate`（`Append`／`Finish`）：節流各段 OS 確認的 bytes 累加在 TxWriter 的有界緩衝（超過該行命令長度或未結上限即零 TX 拒絕），結束時以一筆 TX 落 WAL（結果不明仍先寫 META）；`Finish` 不經 Fence，凍結後仍能落已確認 bytes。TxWriter 收尾時先 flush 未結緩衝再交回 writer，`WorkerStoppedReceipt` 必晚於這些 TX 紀錄，寫入失敗列入回條 `unrecorded`。drain Phase 1（`begin_stop`，所有停止種類）新增 `RxShared::cancel_transfer_runs`，只喚醒以 `RunCancel::watching_transfers` 監看的檔案傳輸等待，不改 login run 的取消行為。
- P8（Slice 2.4）Task 6：Rust daemon 承接 `file.push`／`file.pull`。RPC 層逐行照 Python 轉型（`chunk_size=max(1,int(x or 512))`、`chunk_timeout_s` 原值 `float()`、`ack_mode` 白名單、`check_source` 先於必填檢查；轉型失敗回 `INVALID_ARGS`、保留前綴回 `SOURCE_RESERVED`，成功回應依正規化來源附 `source`／`source_normalized_from`）；session actor 在同一次事件處理內完成 resolve 層（passthrough 任何狀態回 `PROFILE_NOT_COMMAND_CAPABLE`、`SESSION_RECOVERING`／`FLASHING_BUSY`／`SESSION_NOT_READY`、quiet／reconfirm 回 `AUTOBOOT_QUIET`、`READY_UNCONFIRMED`）與 manager 層（recovering、agent lease 回 `SESSION_INTERACTIVE_BUSY`、human lease 暫停並於結束時回放、前景槽占用回 `SESSION_BUSY`，皆零 TX）後取得前景槽交 OpRunner；傳輸占用前景槽期間送入的 `command.submit` 比照 Python 照常出列，於 execute-time gate／lease 判定後以 `SESSION_BUSY` 結束（`status=error`、零 TX），不延後到傳輸結束才執行。傳輸中被拒依 OD-62 比照 BC-03：quiet 且被拒那筆零寫出回 `AUTOBOOT_QUIET`＋`retry_after_s`；drain／取消／世代過期且整段已確認寫出 ≥1 byte 回 `COMMAND_ABORTED_IN_FLIGHT` 並寫 `command_aborted_in_flight` META（`cmd_id` 為傳輸前綴 `ft-<8hex>`、`confirmed_tx_bytes` 為整段累計），零寫出回 `FLUSHED_BY_RECOVERY`；其餘回 `TRANSFER_TIMEOUT`；不自動重送。傳輸期間 `foreground_busy` 為 true（`device.release` 回 `aborted_cmd:true`、flash probe 不授權）；回覆等待上限 600 s，drain Phase 1 取消傳輸等待使 release／shutdown 不被卡住。
- P8（Slice 2.4）Task 8：Rust daemon 的 SessionCore 承接 MCU flash 仲裁。`TxPermit` 新增 `probe_id`，fence 只在同一 probe 的 `Probe(id)` 放行 `FlashProbe` TX、只在 FLASHING 放行 `Flash` TX，上一個 probe 的 stale permit 一律零 TX；新增 `FlashSyncProbeStart`／`FlashProbeReleased`／`FlashSyncMatched`／`FlashHolderGone` 事件（拒絕原因 `FlashReject`，含 SC-14 前景忙），Matched 是同一 bridge handle 的模式切換（不重開、不 drain）並依 BC-02 失效 human deferred 輸入；FLASHING 與 probe 窗口期間 submit／interactive／release／clear／bind／recover 回 `FLASHING_BUSY`，human console 輸入丟棄，probe 窗口的 interactive send 依 UIO-12.3-d 靜默回 ok、外部零 TX。`SessionManager` 新增 `collect_flash_candidates_and_mark`／`unmark_flash_critical`／`flash_critical`，flash-critical 期間 destructive RPC 回 `FLASHING_BUSY`、passthrough 不安靜升 READY（SC-35）。
  
  SC-32（Rust-only）：Probe／FLASHING 期間 `UartIoError` 照常進 Two-Phase Drain 轉 RECOVERING（回條前不重開 UART），`DeviceDetached` 延後到 flash 結束（HolderGone、未匹配釋放或 I/O error drain）後再 reconcile（裝置已回同一路徑則不 detach、換路徑則依 DEVICE_REBOUND_REQUIRED）；所有 flash 結束路徑無條件清 Fence 與 Ownership 的 `flash_mode`。不新增錯誤碼與 WAL META；Python 基線不變。
- P8（Slice 2.4）Task 9：Rust daemon 承接 `/dev/ttyMCU` flash 端點與認線協調（`sw_core::flash_endpoint`）。端點 thread 只等 flasher 寫入、未 bridge 時從不寫 master；認線 probe 只轉送 flasher 自己的 sync bytes（首讀為空才退回 pattern probe），命中後把 MCU 回應整段回放給 flasher 一次、不重送；matched 後鏡射 flasher 的 baud 一次（B0 視為未設、走 pattern baud），pump 每筆以 `source:"flash"` 記 WAL；flasher 斷線以 holder-probe（armed 後持有者歸零，每 0.5 s、上限 1800 s，依 `pids` 判定，`/proc` 不可讀時永不 armed）結束本次 flash 並回 ATTACHED。停止旗標分兩層：單次 flash 結束只取消該次 `FlashRunCancel`，常駐端點繼續服務下一次燒錄；只有 `FlashEndpoint::stop`／`Drop` 設 `EndpointShutdown`，stop 於 2.0 s 內收斂、逾時以 `stalled_threads`（去重、有界）回報且不關閉仍在使用的 master，任何退出路徑都移除 ttyMCU symlink。`SessionManager` 新增 `tx_for`／`line_control_for`／`send_control`（以目前 bridge epoch 取值）。依編排者裁決，flash-critical 期間、probe 開始前收到的 `DeviceDetached` 與 Python 相同直接略過（不 drain、不延後）。daemon 組裝（啟動端點、`mcu.status` 接線）由 Task 10 承接。測試台 `FlashRig::run_until_flashing` 另等 holder watch thread 登記第一次等待後才返回（高負載下 thread 晚起跑會錯過之後的時間推進）。
- MCU pattern registry 承接 Python `mcu_patterns` 語意：hex 解析、`from_dict` 欄位預設與 non_destructive 守衛、同名覆蓋的 `load`，並以 `contracts/golden/mcu_patterns.ndjson` 對照 Python 基線；`mcu.patterns` 回應改由 `patterns_rpc` 產生。
- P8（Slice 2.4）Task 10：Rust daemon 組裝 `/dev/ttyMCU` flash 端點，`mcu.status` 回傳真值。`mcu.status` 的 `flashing` 取自端點（flasher 首讀之後、偵測進行中即為 true，MCU-STATUS-01），`flashing_com`／`last_detect` 取自認線協調者；`candidates` 仍為唯讀快照、不標 flash-critical；`mcu.patterns` 位元組不變。daemon 於 bootstrap attach 之前建立認線協調者（RX observer），bootstrap attach 與 watcher 啟動之後才開端點（`caps.flash_endpoint=false` 的 Windows 不建端點，`flashing` 恆 false）；端點啟動失敗 exit 1；端點以 RAII 持有，RPC 綁定失敗、正常停止、panic unwind 都在釋放實例鎖之前移除 link（有序的端點停止步驟由 Task 12 承接）。`RuntimePaths` 新增 `ttymcu_path`（`$SERIALWRAP_TTYMCU_PATH` 或 `RUN_DIR/dev/ttyMCU`，與 Python `TTYMCU_PATH` 相同），`runtime_paths` golden 加欄並補 `SERIALWRAP_TTYMCU_PATH` 案例。
- sw-pal 新增 `/dev/ttyMCU` flash 端點所需的平台能力：`ConsoleTransportFactory` 的 `link`／`unlink`／`tty_setraw`／`tcgetattr_speed`、`ConsoleIo` 的 `clone_writer`／`wait_readable`、`SerialLineControl`（`set_baud`／`mirror_termios_from`，絕不把 B0 寫到實體 UART）與 `Capabilities.flash_endpoint`（POSIX true、Windows false，其餘 Windows 路徑回 `Unsupported`）。記憶體替身同步補上。
- P8（Slice 2.4）Task 12：Rust daemon 在 systemd 監管下的有序停止。停止序依 arch §6.1 為 `server.stop_accept`（只停 accept、不等 handler）→ stopping gate → `watcher.stop` → `engine.close_intake` → `/dev/ttyMCU` 端點停止（2.0 s join）→ 全部 session drain Phase 1（取消進行中的檔案傳輸等長 RPC）→ `join_handlers`（與 drain 共用 5 s 期限，逾時列出仍在執行的 method）→ Phase 2 回條與 `FLUSHED_BY_SHUTDOWN` 收尾 → `engine.stop` → WAL sync／close → 釋放實例鎖。任一步逾時不跳過後續步驟，flash 端點未收斂（`flash endpoint stop incomplete: <threads>`）與 handler 未收斂（`rpc handlers did not converge: <methods>`）併入既有的 `serialwrapd: shutdown incomplete:` 診斷並 exit 1，讓 `Restart=on-failure` 辨識異常停機；停止序進行中的第二次 SIGTERM／SIGINT 只記一行 log。新增 `crates/sw-daemon/tests/shutdown_order.rs` 與 systemd 黑箱 `tests/contract_blackbox/test_s24_supervision_systemd.py`（transient `systemd --user` unit；docker 執行屬 L1.5-docker）。停止序測試另涵蓋：Phase 1 之後的熱插與 Rebound reconcile 不開 UART、不新增 worker；越過 stopping gate 的在途 attach 納入 drain 並於 WAL close 前關閉；flash／handler／drain／WAL 四種失敗同時注入時依停止序累積成單行診斷；FLASHING 中 `systemctl --user stop` 移除 `ttyMCU` 且重啟後不保留 FLASHING。test-fakes 新增 `SessionManager::spawned_worker_count`（session actor 與 attach worker 累計數）供上述 gate 斷言使用。
- Rust sw-core 新增 `file_transfer` 的 `push_file`／`pull_file` 引擎（只依賴 `TransferPort`），含 OD-62 的 TX 被拒證據與 OD-80 的分段 pull（不再受 131072 字元 RX 視窗限制）。
- Rust sw-core 新增 `file_transfer` 的板端命令樣板（templates）與 RX 判定 helper（rx_match），逐字承接 Python 基線並以 `contracts/golden/file_transfer.ndjson` 逐列驗證；新增相依 `md-5 =0.10.6`。
- - Slice 2.1 parity judge 支援附具體計畫／裁決行號的逐列 `NOT_APPLICABLE`；Windows 原生 pytest L1 可透過共用證據匯入並納入 parity passed pool，同時核對候選 HEAD、乾淨狀態與鎖定 selector。
- 新增 Stage 2 `0.5.0-rc.N` 資產驗證與手動預發布封裝流程；正式版優先驗證並沿用同版 RC 位元組，無有效 RC 時才走明確指定 Stage 2 的既有建置 fallback。補上 Linux／Windows 試裝、回滾與已知限制說明。
- S2-GPX 第 10 項：完成 Windows com0com console 的獨占開啟與讀寫多工，並讓 s22 gate 對原生 Windows 能力證據缺漏明確回報 EVIDENCE_MISSING。
- 接通 Rust daemon 的 Windows TCP/Telnet console 與選配 com0com console，並補上 socket 收發、斷線、限流、lease 回應及 Windows A/B 測試入口。
- - 在 Windows 提供 loopback TCP console listener 與 WSAPoll 多工，支援非阻塞 socket I/O 和可喚醒的等待器。
- 新增以凍結必要案例與逐案 verdict 計算承接率快照的工具，並依 OD-87 在 Slice 2.1～2.3 報告實際斷路器狀態與豁免來源。
- Slice 2.4 coverage 可匯入 slice 2.1、2.2、2.3 的逐案 gate 結果；匯入前核對候選 HEAD 與 daemon SHA，缺列或 GAP 保留為證據缺漏。Slice 2.4 Rust 收集範圍納入 L15／func-test 案例。
- 依 OD-90 支援正式 Linux 與 Windows Stage 2 bundle。Rust daemon 的 `code_fingerprint` 改為其 launcher 檔案 SHA-256 前 12 位小寫十六進位；Stage 1 維持 Python `sw_core` 指紋。setup 的指紋不符警告與受管理服務自動重啟語意維持不變。
- Rust 命令仲裁：Python 相容的 admission 順序與回應、優先序＋FIFO 出列、512 筆 history 淘汰、pending 上限 256 納入已取消但仍在執行者（SC-06）。
- 新增 Slice 2.1 黑箱契約案例（F1／F2／F3／F4／F12 L1 承接、零 TX、獨占、release／attach、帳密未解析、WAL 自癒），同一批案例可指向 Python 或 Rust daemon；修正 Rust daemon 與基線不一致處：attach probe 進行中收到開機 banner（boot quiet arm）時，attach 結果不再因登入世代遞增而被丟棄、永久停在 ATTACHING，改依 Python `_attach_by_id` 立即落定：登入 TX 被 quiet 撤銷 → ATTACHED＋`PROMPT_UNAVAILABLE`、登入已就緒 → READY、登入失敗 → DETACHED（詳見 `rust-s21-p5-review-fixes.md` F15／F99）；`session clear`（含 recover 救援失敗後的 clear）drain 收尾重新開埠進 ATTACHING 時，回應仍帶 Python 的 `CLEARED`，其後再解析時才清除 `last_error`（F97）。
- 凍結 Slice 2.1 必要案例集合、分母與觀測窗口起點，並新增承接率斷路器判定器。
- Rust 命令執行：line／background／completion_regex、逾時後 CTRL_C／CTRL_D 救援並清空佇列、reboot 命令進 RECOVERING 與重開機恢復、agent interactive lease（1 s tick 主動到期，SC-13）、self-test 分類與 background／agent log capture；passthrough 命令依 completion_regex／可用 prompt／timeout 三規則完成，未命中不送 CTRL_C／CTRL_D、不降級，self-test 零 TX（SC-35）；recover REPROBE 未恢復回 SESSION_NOT_READY＋頂層 last_error（SC-34）。
- Rust serialwrapd：Python 相同的參數、路徑 env 與 exit code（0/1/2/3）；啟動時先掃描、排定 COM、bootstrap attach 再啟 watcher（DF-14）；RPC 綁定後寫 config.yaml 的 socket_path（SC-09 寫入路徑）；關機先停 server、設 manager stopping gate、停 watcher、drain 全部 session（含在途 attach）、WAL sync 再釋放鎖（SC-11），未收斂時以 exit 1 與診斷回報；OD-11 allowlist 僅允許隔離實例。
- Rust RPC 分派：39 個 method 依 Python 參數轉型與回應順序實作、所有 service 回應補 version、health.status 完整欄位（含 OD-11 allowlist 顯示），Slice 2.1 未承接的 15 個 method 回 METHOD_NOT_FOUND 且無副作用。
- Rust 實作兩階段 drain 與 release 收尾：先凍結新 I/O、取消在途寫入，再等 worker 關閉 handle 的回條；3000 ms 未收斂時標記 `drain_stalled` 並回覆 `DRAIN_STALLED`。Drain 期間的 attach、clear、bind 與 recover 回覆 `SESSION_RECOVERING`，部分寫出中止命令依帳本回覆 `COMMAND_ABORTED_IN_FLIGHT` 並寫入 META。動態 session 的 RELEASED 狀態會跨重啟持久化，`device.attach` 重新取得獨占後才回到 ATTACHING。真 actor 端到端案例另驗證 data lane 滿載時 release、命令取消與 lease 到期最多延後 1 個 data item 才被處理。
- 新增 Slice 2.1 出口 gate 腳本與報告 schema：彙整 Linux／Windows 原生 L1、黑箱 A/B、L1.5 與 policy 結果，並把需擁有者執行的證據明列為 BLOCKED-OWNER、不得標 PASS。
- Slice 2.1 L1.5：以 Rust daemon 重跑 P2 凍結的 2.1 情境，新增 Quiet 零 TX、部分寫出中止不重送、release／attach 交接、外部占用、帳密未解析、WAL 外部刪除、reboot 最小防護與事件延遲情境（情境檔與驗收測試；A/B 實跑待 bridge 資格報告與 release artifact）。
- Rust 最小登入（shell／prpl；passthrough 不登入、不 probe、不 arm quiet，SC-35）、帳密未解析終態 CREDENTIALS_UNRESOLVED（不送空帳密）、boot banner／reboot 命令觸發的 Quiet Gate 與 Ready Reconfirm 期限；RPC 帶入的 human: source 一律以 agent 對待（DF-02）；Slice 2.1 不支援的 profile 能力不自動送 TX。
- Rust PAL 裝置來源：POSIX by-id／by-path 掃描（realpath 去重）、Windows SERIALCOMM＋藍牙雙重排除＋exclude_coms、OD-11 測試裝置 allowlist 過濾，以及以初始快照、可控單調時鐘和有界停止運作的 watcher。
- 新增 Rust PAL Tier 1 實例鎖（POSIX flock 與 socket 探測、Windows LockFileEx 與 TCP 探測、SC-10 路徑正規化）及 daemon 停止訊號等待。
- Rust PAL Windows 序列埠：CreateFileW 獨占、overlapped I/O 與取消收斂；只有本地取消流程中的 CancelIoEx 成功時才把 995 歸因本地取消。成功短寫或驅動逾時的部分完成會回報已確認前綴並停止，不重送餘段；每次 64-byte chunk 都經 submit gate。讀取會將 200 ms COM idle timeout 當內部輪詢，遵守呼叫端期限；DCB 對齊 pyserial，ACCESS_DENIED 以 holder_unknown 表示。取消與 USB 拔除並發時，995 來源仍無法確定；實體 USB-UART 拔除驗證維持 BLOCKED-OWNER。
- Rust PAL POSIX 序列埠：flock＋TIOCEXCL 獨占開啟（關閉與失敗路徑先 TIOCNXCL）、可喚醒讀取、可取消寫入與三態 TX 結果、/proc holder 診斷（BC-04、BC-03 前提）。
- Rust PAL WAL 檔案層：常駐 append handle、檔案 identity 與 unlink／DeletePending 偵測、Windows FILE_SHARE_DELETE、不覆蓋既有歸檔的 rename（DF-03）。
- 補齊 daemon 所需的 Python 相容 helper、RPC 參數轉型、RuntimeConfig accessor、wall clock 與 RPC server stream，並以 Python oracle golden 驗證。
- Rust UART reader：RX 先落 WAL（精確 seq）再更新絕對偏移 RX 視窗、哨兵 console 與 actor；等待錯誤以 SELECT:<errno>、讀取錯誤以 SERIAL_READ:<errno> 回報，EOF 不視為斷線。regex 在 RX 鎖外搜尋；RX handler panic 會告警並續行，有界 data lane 滿載時 stop 仍可中斷等待。
- Rust RPC server：UDS 權限維持 Python 基線 0660，SERIALWRAP_SOCKET_GROUP 有值時 chgrp（SC-08 撤回，OD-14）、Windows 只綁 loopback TCP、每連線依序處理（允許 pipelining）、Python 位元組相容的 framing 早退回應與超長行斷線。
- Rust SessionActor：sans-IO 狀態機、control／safety／data 有界 mailbox、conn_epoch／fsm_gen／owner_gen 世代隔離，Release 與 WorkerStopped 不受依賴 RX backlog 阻塞；RECOVERING／FLASHING 下的提交改回 SESSION_RECOVERING／FLASHING_BUSY（SC-01、SC-02）。passthrough 不登入、ATTACHED 連續 30 s 無 RX 由 tick 轉 READY，未滿時 submit 回 SESSION_NOT_READY＋passthrough_ready_in_s（SC-35）。帳密 gate、console unlock、WARNING／WAL META 去重與 env 檔 export／註解／引號解析對齊 Python；empty value 不再誤判為已解析。Removed during attach 設 DEVICE_REMOVED_DURING_ATTACH；AccessDenied 記為 ATTACH_FAILED:PermissionError。
- Rust SessionManager：初次掃描後先排定動態 COM 再啟動 watcher（DF-14）、模板 pin／sticky／detect／fallback 四層解析、PROBE 偵測與正式開啟依序交接、selector 解析、bind／pin／clear／recover 與裝置移除／改指的 drain 後重開。
- 新增 Slice 2.1 Rust daemon 範圍清單、有界資源契約與 crate 骨架（尚無行為）。
- Rust state.json 單一寫入者：與 Python 相同的 5 個 key、位元組相容的原子寫入、讀取失敗拒絕啟動、JSON 損毀改名 .corrupt；alias registry 行為逐字承接；動態 session 的 released 列跨重啟保留（DF-04）。
- Rust 單一 TX 寫入者：每次 OS 提交都在 fence 鎖內重驗 epoch／凍結／Quiet／Reconfirm／WAL 健康／世代／取消後才交 OS（授權與提交同一臨界區，鎖不跨完成等待），TX WAL 只記 OS 確認的 bytes 且順序等於實際寫入順序；TX 帳本只保留未結算 op，終態 op 經 actor 結算後退休，證據缺口另有上限與合併計數。
- Rust WalWriter：以 Python 相容位元組格式寫入 WAL 與 mirror，使用常駐 handle，偵測並自癒外部刪檔或替換並寫入 `WAL_RECREATED_AFTER_EXTERNAL_UNLINK`；歸檔遇同名時加上數字後綴，mirror 寫入失敗不會重複 WAL 行，重建失敗時停止自動 TX。
- 新增不阻塞的 ConsoleHub thread（07 Task 9）：每 session 一條 `serialwrap-console-<COM>` thread 以 `ConsoleMux` 管理 PTY／Telnet console，RX 經 `HubTap` 依 WAL→console→data lane 順序 fan-out 到每 console 出向 ring（Telnet 做 IAC 轉義、greeting 先於 fan-out 送出）；console 輸入經 `TelnetFilter` 後帶 `input_epoch` 快照排入有界 pending（64 筆，滿時暫停讀取並寫 WARNING），斷線事件與輸入同一條 data lane；每 3.0 s peer 掃描送 `ConsoleScan{Hub}` 並依 D-05 清空無人持有 PTY 的 Display；Telnet console 上限 32（達上限暫停 accept）；`mux.wait` 失敗 20 ms 退避後重整（#37）、單一 console 處理 panic 只寫 WARNING（#89）；close／close_all／shutdown 走 critical 旁路不經 channel。
- 第一 console raw ownership、suspend／resume 巢狀計數、admission gate、單筆在途的 human TX lane 與 OS 寫入前 input_epoch／ownership 重驗（07 Task 6）：`OwnershipState` 移植 `uart_io.py` 的 owner／pending／suspend 規則；`SessionCore` 處理 `ConsoleInputBytes`／`ConsoleDisconnected`／`ConsoleConnected`／`HumanTxCompleted`，提供 `fg_begin`／`fg_finish`、`human_suspend_begin`／`end`、`invalidate_human_input`（BC-02 唯一入口）與 `foreground_busy`（含 D-22 回放保留）；`Fence::admit` 依 D-03 對 HumanRaw 比對 input_epoch→owner_gen→admission、對 HumanReplay 比對 input_epoch→replay_auth；新增 `HumanTxPump`（`serialwrap-human-tx-<COM>`）。drain Phase 1 撤銷回放、清 deferred、重設 ownership 並記 retained human owner，Release 關閉全部 console；self-test probe 期間 suspend human；banner／reboot 命中點遞增 input_epoch。
- 每個 console 1 MiB 出向 ring，慢速 console drop-oldest 不阻塞 UART／WAL。
- Rust daemon 承接 `session.console_attach`／`console_detach`／`console_list`（Slice 2.2）：PTY 後端在 RPC thread 預建 PTY 後交 session actor，core 決定 adopt（交 ConsoleHub）或丟棄；產品 executor 接上每 session 的 ConsoleHub（RX 分流、console 輸出）與每 epoch 的 human TX pump，並以 core 的 `LeaseIndex` 效果在回覆前同步更新 interactive 索引（console attach 開的 human lease 可立即 `interactive_status`）。查無 selector 時 console 三方法與 `interactive_open` 回 `SESSION_NOT_READY{selector}`（Python 原樣 selector）；`sw_core::SLICE` 改為 `2.2`，延後 method 剩 event／file 12 個。
  SessionPublic 的 `console_count` 改為哨兵計數加 human console（無 bridge 時為保留的 console 數），`vtty` 取首個 console 設定的快取（D-20）；`session.console_*`、`session.get_state`／`activity`／`list` 在送 request 前先以同一條 control lane 送 `ConsoleScan{source: Rpc}`（D-09），`console_list` 據此 prune 逾 2 s 無 peer 的非 primary console。
  `config.yaml` 新鍵 `windows.serial_console`（D-12／SC-29，Rust-only、OD-01 選配）：`<by_id>: {console_port, peer_port}` 的兩個 com0com 埠自動併入 `DeviceSelection.exclude_coms`；形狀不符寫一筆 WARNING 並忽略整個鍵，非 Windows 平台出現此鍵寫「windows.serial_console 在此平台不支援，已忽略」後忽略（hub 開啟 com0com console 屬 Task 12，LOCAL-WINDOWS-TODO）。
  `session.interactive_open`／`interactive_send`／`interactive_status`／`interactive_close` 送出前同樣先送 RPC `ConsoleScan`，對齊 Python `_refresh_interactive_locked` 與 close 時 `console_has_external_peer` 的即時掃描：human console 失去 peer 逾 grace 後 open 會拆除其 lease，soft preempt 期間 minicom 才開啟的 console 於 close 時正確還原並回放。
- Rust daemon 的 POSIX bridge 起來且沒有保留 console 時，建立 internal 哨兵 primary console（`label="primary"`，對齊 `uart_io.py` `_create_console_client("primary")`），交 ConsoleHub 管理；`session.vtty` 指向哨兵 PTY、`console_count` 與 `console_list` 皆計入哨兵，release 回應的 `closed_consoles` 改為 `len(list_consoles())` 語意（哨兵＋全部 console）。
  哨兵改由 executor 在開埠成功時預建並隨 `BridgeOpened` 交給 core，於 bridge adopt 的同一事件登記，passthrough 等立即 ATTACHED 的平台也不會被搶先 attach 的 human console 取代；drain 後 `vtty` 改指保留 console 的 primary、release 後為 null。executor 交付 PTY 失敗時移除該 console，不留下無 fd 的幽靈 console。
  ATTACHED 救援分支（`interactive_open{allow_attached:true}`）在 refresh 惰性結束過期 lease 並排出回放時不再回 `SESSION_BUSY`（Python 該分支無此出口），改依 D-22(4) 撤銷該回放（位元組退回 deferred）後照常開救援 lease（`recovery_mode:true`），close 後回放。
- 新增 Rust daemon human console 模組骨架、Slice 2.2 常數與測試 harness 簽章。
- Rust daemon DeferredBuffer 依 BC-02 溢位時刪除整段、跨上下文以 input_epoch 失效。
- interactive lease 承接 human lease、soft preempt、stash 還原、可重複讀的 tombstone 與 ATTACHED 救援的 human 分支（07 Task 7）：`console_attach` 自動開 human lease；READY 閒置 human lease 被 agent soft preempt 時 stash 並 suspend，close／到期依 `_PostCloseAction` 還原並回放（stash 過期或 peer 不在時依 D-16 丟棄該 client 的 deferred）；ATTACHED 救援判定抽出為 `rescue.rs`（bootloader prompt→boot banner→login），並檢查 worker running／serial_alive／vtty；tombstone FIFO 擠出才發 `LeaseIndex(Remove)`；human lease 的 3.0 s peer-loss grace 與 self-heal 隨 hub 掃描執行；drain 後新 epoch 進 READY／ATTACHED 時重開 retained human lease；line editor 來源的 reboot 升格為 `PROMOTE_HUMAN_INTERACTIVE`；tick 到期還原結算前 `interactive_open`／`console_attach` 回 `SESSION_INTERACTIVE_BUSY`（#56）；`RxShared::tail_py` 承接 Python `text[-n:]`。
- Rust daemon 第二 console 起的 line-buffer 編輯、本地回顯、16385 bytes 行上限（SC-16）與 POSIX shlex 分詞。
- PAL 新增 PTY console（raw termios＋keepalive）、127.0.0.1 TCP console listener、ConsoleMux 多工與選配 com0com console（Windows 原生 TCP／mux／com0com 本體待擁有者 Windows host 實作）。
- Rust daemon 的 TCP console 後端（SC-28 `SERIALWRAP_CONSOLE_BACKEND=tcp`；Windows 原生為同一路徑）：每次開埠由 executor 綁定一個 127.0.0.1 ephemeral Telnet listener 交給 ConsoleHub，端點隨 bridge adopt 同一事件登記（bridge 停止時關閉、端點清為 null）；`session.console_attach` 回 `{"client_id":null,"label",…,"vtty":端點,"endpoint":端點,"transport":"tcp","protocol":"telnet","session"}` 且不開 lease（對齊 `uart_io.py` `attach_console` 無 PTY 分支），SessionPublic 恆輸出 `console_endpoint`。
- Rust daemon 新增與 Python 位元組相同的 Telnet greeting、入向 NVT filter 與出向 IAC 逸出。

### Changed
- - 將來源檢查與分類移入 `sw-proto` 共用，並以 Python `TestCheckSource` 全輸入 golden 驗證對齊。
- - `command.get` 由 daemon service 對命令紀錄副本追加 `source_class`，對齊 Python 顯示分類且不修改 registry 原始紀錄。
- - `device.release` 驗證並正規化外部來源；`session.interactive_open` 拒絕 daemon 保留 owner，並保留 bare `human` 原值。
- - Rust 命令 record 固定記錄 `expect_reboot` 布林值，submit 成功回應僅於旗標為 true 時回聲。
- - sw-pal：`FakeWalFs` 支援依路徑設定一次性寫後暫停（`pause_after_next_write`），供 DF-25 interactive cancel 測試在 TX WAL 寫入後、執行器返回前確定性暫停並釋放鎖；寫入端等待至明確 release 或 handle Drop 才放行，離開暫停時重設 paused 狀態（P8-a94151a-1）。
  - sw-daemon：新增 DF-25（OD-77 B1）ServiceRig 黑箱回歸 `df25_interactive_cancel_preserves_lease`（interactive 命令 TX 完整交 OS 並落 TX WAL、執行器返回前經 RPC 取消，存活 lease 不被撤銷，後續兩次 `session.interactive_send` 送達）與 `df25_cancel_queued_interactive_zero_tx`（排隊中取消零 TX、不開 lease）；Rust 取消只撤銷原命令前景 grant 的 op、lease 依 interactive id 判定，初次即綠，產品碼不變。
  - acceptance：登記 DF-25 conditional 黑箱案例 `df25-interactive-cancel-preserves-lease`，前進 cases revision 至 `2026-11-10.2`，追加 2.1～2.4 OD-76 修訂，並將 2 個 Rust 回歸節點以 add-only 登記至 `s22_gate:cargo_workspace.linux` L1 必要集合。
  - docs/acceptance：完成 DF-25 跨模組端到端呼叫鏈（`command.submit` → `start_next` → `InteractiveOpenCmd` → `lease_send`、`command.cancel` → `CancelQueued` → fence 撤銷、`session.interactive_send` → `lease_matches` → `interactive_send` → UART / WAL / complete）核對與可追溯驗收報告（`docs/rust-refactor/reviews/s2-par-df25-wiring-e2e.md`，P8-32219f2-1），載明各命令 exit code、既有限制與測試通過數字；全套 host pytest 保留待編排者驗收。
- 依 OD-99 補齊真實契約 universe 的逐項 L1-only 裁決、Python A/B 對照與平台節點排除；coverage evaluator 現會拒絕未核准例外及未列名平台 skip。
- - contracts：依擁有者裁決 OD-79 撤回 SC-33（傳輸中途被拒回 AUTOBOOT_QUIET／COMMAND_ABORTED_IN_FLIGHT），編號保留不重用，亦不新增 pending owner item 8；檔頭註解與調和表同步撤回說明。
  - tests/contracts：新增 `test_sc33_withdrawn_per_od79` 斷言 SC-33 不得登記、pending_owner_confirmations 無 item 8。
  - tests/sw-daemon：新增 ServiceRig 端到端回歸測試 `file_rpc_rejected_during_boot_quiet_returns_autoboot_quiet_zero_tx`，驗證 `file.push` 與 `file.pull` 於 boot quiet 期間依 SC-03 拒絕並回傳 `AUTOBOOT_QUIET`、帶 `retry_after_s` 與 `hint`，DUT 零 TX 且無 WAL／state 副作用。
  - acceptance：以 add-only 登記 `file_rpc_rejected_during_boot_quiet_returns_autoboot_quiet_zero_tx` 至 `p7_gate:cargo-test-workspace.linux` L1 必要集合。
- - contracts：依擁有者裁決 OD-80 登記 DF-26（檔案拉取不依賴 131072 字元 RX 視窗上限，Python 受限、Rust 不受限），`applies_to.rust.stage` 為 `slice-2.4`，案例 `f7-larger-file-not-truncated` 改列 DF-26（不採 XFAIL）。
  - tests/contracts：`tests/test_contracts_catalog.py` 更新 DF 範圍斷言至 1～27 並補齊 DF-26 屬性檢查；`tests/test_acceptance_cases.py` 新增 `f7-larger-file-not-truncated` 改列 DF-26 驗證。
  - tests/sw-daemon：新增 ServiceRig 端到端回歸測試 `file_pull_over_rx_window_succeeds_od80_df26`，驗證 `file.pull` 於 150 KiB 檔案（base64 超過 131072 字元視窗）時能以分段串流完成拉取與 MD5 驗證。
  - acceptance：以 add-only 登記 `file_pull_over_rx_window_succeeds_od80_df26` 至 `l1_required.lock.json`。
- - 補齊 OD-69 receipt 排序整體驗收：release、shutdown 與重掛後舊 epoch 隔離各 20 輪，檢查 receipt 前 RX capture／WAL、background capture、無依賴 N_pre＝0 與證據缺口；保留 OD-64 依賴 gate 與 flood 負載斷言並輸出逐輪證據。沿用既有產品 barrier，未修改 event_latency 凍結契約。
- 依擁有者裁決調整 Slice 2.1 出口範圍與判定：OD-34 `l15-delayed-reply`（凍結修訂 #1，分母 49→48）與 `s21-reboot-minimal-guard` 延至 Slice 2.3；`regen_lock.py --allow-defer` 與 `freeze_slice_cases.py --amend` 提供逐名、引用 OD 的延後與凍結修訂（凍結檔本體不改寫）；OD-40 `l15-wal-interference` 移出 l15_ab、改由逐名列出的 pytest 承擔並新增 WAL reset／reader-hold 黑箱 A/B；OD-42 parity #32 替代案例；OD-21 登記 SC-37；OD-44 斷路器固定窗口。
- Slice 2.1 出口 gate 的 `event_latency` 改依 OD-45：控制事件不被資料擠掉以 L1 結構測試為 gate（五事件皆保留 `at_most_one_data_item_before_control`），外部只量 stop_request、command_cancel、release_request（RPC 送出 → RPC 回應；idle 與 flood 20000 B/s），新增 `scripts/rust/event_latency_measure.py`；`contracts/resource_limits.yaml` `event_latency` 改 method_revision `2026-10-29.1`，上限值待獨立審閱重新凍結。不在 daemon 加計時欄位、不改 WAL。
- Slice 2.1 gate：`linux_l1` 須以非 root 執行（root 下經 `SW_GATE_L1_USER` 以 setpriv 降權，無法降權即 EVIDENCE_MISSING；judge 以 `run_euid` 判定，F108）；identity 的 `daemon_version` 改由新工具 `scripts/rust/probe_daemon_version.py` 以 throwaway daemon 的 `daemon.status` RPC 取得（F139）；`s21_gate:linux_cap_posix_pty`、`s21_gate:existing_suites_rust` 依實際收集 add-only 登記（F50／F57）；計畫 06 的 `SERVER_STOP_BUDGET` 勘誤為 20 s（F100）。
- OD-55：`s21_core.linux` 中從不執行的 `#[ignore]` 列移出——24 個 `cap_<cap>__*` 能力測試改登記於新增的 `s21_gate:cap_{posix_pty,sys_admin,windows_native,interactive_desktop,supervisor_runtime}`（selector `--ignored cap_<cap>__`，`linux_cap_posix_pty` section 以 `--caps posix_pty` 實跑 `s21_gate:cap_posix_pty`），非能力列 `plain_holder_child`、`real_mkbundle_dev_output_verifies`、`windows_switch_running_exe_rename` 直接移除；`test_l1_lock_cargo_sets_exclude_ignored_tests` 僅依 OD-53 對能力集合條件豁免。`s21_core.windows` 待 Windows 原生收集後處理。
- OD-58：`s21-event-latency` 自 Slice 2.1 gate 的 `l15_ab` 判定逐名移出（情境檔保留），改由 `event_latency` section 承擔；gate 判定器的 `l15_ab_excluded` 新增 `covered_by_sections`，承擔的 section 非 PASS 時 `l15_ab` 不得 PASS。
- OD-60：Slice 2.1 gate 斷路器輸入 `stage2_estimate_weeks` 填 6 週；新增 `slice21_gate_judge.py case-verdicts`，依 l15_ab（Python／Rust 兩邊逐案 outcome）、移出 l15_ab 者的承擔測試與 func-test runner 結果彙整 `case_verdicts.json`（每案取最差判定 FAIL＞EVIDENCE_MISSING＞PASS，缺證據即 EVIDENCE_MISSING，另附明細檔）；gate 每次正式實跑於判定前附加一筆斷路器快照（含 passed／denominator／results_sha256／run_id）。
- OD-61：Slice 2.1 gate 的 `wal_s1w_perf` 可匯入外部量測證據（`SW_GATE_WAL_S1W_IMPORT`＋主機類型標註 `SW_GATE_WAL_S1W_HOST`），由新子命令 `slice21_gate_judge.py wal-s1w-verdict` 核對 schema、Linux 門檻、正式量測參數、主機類型（wsl2／native）與 `env.git_revision` 可追溯性（本分支歷史且其後 WAL 寫入相關路徑未變更）；雲端 vm 本機量測改只作診斷（EVIDENCE_MISSING），不再判 PASS／FAIL。
- P6 SPEC-GAP #4：新增非 root daemon 級回歸 `daemon_process::non_root_holder_scan_permission_does_not_block_open`——一般使用者執行時鎖後 holder 掃描讀不到他人行程的 `/proc/<pid>/fd`（`Permission`）須與 Python `serial_port.probe_holders` 相同：警告並照常開埠、`health.status.foreign_holders` 回報 `holder_unknown`、session READY；fail-closed 判定只保留在 CLI 升級／回滾安全檢查。
- 記錄 Slice 2.1 出口 gate 第七輪非 dry-run 實跑（`r7-261029`）：wal_s1w_perf 以擁有者 WSL2 證據依 OD-66 門檻首次 PASS、黑箱兩邊與 py_parity 全綠；附 event_latency 量測證據與斷路器快照。
- 黑箱 FakeTarget 支援自訂登入步驟（`login_steps`）、命令覆寫、回應延遲、背景雜訊、RX 凍結、開機腳本、console lock 與 daemon 相容模式（`release_slave`），預設值逐位元組維持 P3 行為；新增 `bb_p7.py`（`p7_profile_dir`、`cli_json`、`wait_state`、`P7Rig`／fixture `p7`）、`p7_profiles/` 六個 profile 樣板，`win-blackbox.ps1` 新增選用參數 `-Tests`（P7 Task 18A）。
- 新增 Slice 2.3 黑箱契約案例（P7 Task 18）：`test_p7_login.py`（帳密終態零 TX、補帳密不自動重探、shell／prpl／bcm 平台矩陣、SC-35 passthrough 安靜 READY 與 banner 不 gate、console unlock）、`test_p7_quiet_reconfirm.py`（自發重開機 gate、quiet 期間 attach／recover 零 TX、READY bootloader 尾行 D1、ATTACHED bootloader STUCK）、`test_p7_selftest_recover.py`（self-test 六種分類、SC-34 last_error 欄位、force recover 逾時與按鍵、CTRL_C 救援）、`test_p7_stall.py`、`test_p7_events.py`、`test_p7_log_capture.py`、`test_p7_latency_noise.py`、`test_p7_invariants.py`（§11.3-1／-4／-5）；斷言依 Python 基線實測，Python 與 Rust daemon 皆通過。
  
  新增 `scripts/rust/run_p7_ab.sh`／`scripts/rust/p7_ab_report.py`：先跑 Python 基線（A）並確認其 daemon 全數結束，再跑 Rust（B），依 cases.yaml 逐案判定 PASS／FAIL／SKIP＋原因／INCOMPLETE（缺證據不得 PASS），寫出綁定 git HEAD、contracts／cases／工具 revision 與 artifact sha256 的 A/B 紀錄；`tests/acceptance/l15/test_slice23_l15.py` 補列 `l15-dut-reboot-port-alive`、`l15-dut-silent`、`brcm-01-login-flow`。
- L1 必要集合鎖新增 `p7_gate:cargo-test-workspace`（linux，selector `cargo test --workspace --features test-fakes`），以 `regen_lock.py --l1-add-only` 登記 parity #49 `cargo:sw-core::login_quiet::console_unlock_arm_mid_login_finish_applied`；既有集合不變（sol 補審 #4）。
- Rust `sw_core::event_engine::schema` 承接 Python `validate_rule_dict`：欄位檢查順序、錯誤訊息、`int()`／`str()`／truthiness 語意與大整數逐列對齊 `contracts/golden/p7/event_schema.ndjson`；`sw_proto::pyre::redos` 以 P3 regex AST 重現 `sre_parse` 的 alternation 正規化，計算 ReDoS 歧義分數並對可疑樣式 fail-closed 拒絕（EVT-D-S15，P7 Task 11）。
- 新增 Slice 2.3 出口 gate 編排 `scripts/rust/p7_gate.sh`（P7 Task 19）：依序執行並記錄 cfg 邊界、cargo L1、Windows 原生（能力缺失記 BLOCKED-OWNER）、黑箱 A/B 與先前切片回歸、func-test 兩案、案例鎖、`slice_2.3` 涵蓋（`scripts/rust/p7_case_coverage.py`）、全套 pytest 與 policy check，再以 `p7_gate_report.py build`／`verify` 產出綁定 run_id、HEAD 與 artifact sha256 的報告；`p7_gate_report.py` 新增只記錄不判定的 `init`／`record`。`scripts/rust/run_p7_ab.sh` 併入 slice21／slice22 黑箱、l15 slice21／slice23 與 func-test `brcm-01-login-flow`、`ev-01-spawn-handler`，`p7_ab_report.py` 逐階段判定（缺證據、skip、BLOCKED-UPSTREAM 皆不得 PASS）。新增 `crates/sw-daemon/tests/cap_windows_com_p7.rs`（三案 `cap:windows_com`，peer 端腳本化 DUT `tests/support/com_peer.rs`）與 B-01 擁有者程序 `docs/rust-refactor/evidence/p7-b01-procedure.md`。
- `scripts/rust/capture_p7_goldens.py` 改為只接受 CPython 3.12（其他版本 exit 2）：re 錯誤訊息、sre AST 與 `int()` 位數檢查順序依版本而異，3.11／3.13 重擷取會產生不同 golden（審查 L5-4）。
- Slice 2.3 Python 基線 golden 產生器（scripts/rust/capture_p7_goldens.py、p7_fake_bridge.py、p7_login_cases.py、p7_sm_goldens.py）與 contracts/golden/p7/ 十九個 golden 檔。
- 新增 Slice 2.3 bridge 模式 wire 證據情境六案（P7 Task 18）`func-test/scenarios/s23-*.yaml`：登入 wire＝WAL（secret 只在 wire）、登入中 U-Boot banner 之後零 TX、登入／逾時救援不重送、登入序列不被 agent／human 夾入、reboot recovery 不回放重開機前輸入、force recover 期間零 TX；`tests/acceptance/l15/test_slice23_l15.py` 以 Python 基線與 Rust daemon 各跑一次。新增 `scripts/rust/p7_chg_probe.py` 與 `docs/rust-refactor/slice23-chg-register.md`，逐列登記第 5 輪案例設計修正並附 Python 基線實測；`p7_gate:*` 測試列必要集合以 `regen_lock --l1-add-only` 登記。
- 新增 Slice 2.3 出口 gate 報告產生器與驗證器 `scripts/rust/p7_gate_report.py`（P7 Task 19）：測試列以 P2 `l1_judge` 依凍結 nodeid 逐案判定（缺 l1_results／0 測試／必要案例 skip 或重複一律 INCOMPLETE）、能力缺失列為 BLOCKED-OWNER＋B 編號、擁有者項目需核對證據 sha256、`verify` 重算比對防竄改。
- Slice 2.3 gate／A/B 報告器依審查收緊（sol 7bb9cfd_cd7acf0）：A/B、先前切片回歸各階段與 `slice_2.3` 涵蓋的必要節點一律取自 L1 鎖預先凍結的 `p7_gate:*` 集合（缺漏、重複、替代節點皆不得 PASS）；`verify` 要求 Rust CLI 與 daemon artifact；repo 外證據路徑保留可定位的完整相對路徑；Windows COM gate 列改用 win-test.sh 可解析的參數；`cap_windows_com_p7` 改逐位元組比對 wire／WAL、quiet 零 TX 視窗自送出 banner 前起算、三案以鎖序列化共用的 COM pair。
- Slice 2.3 審查修正第二批（sol cd7acf0_f9e90a9、f9e90a9_de7a95a）：全套 pytest gate 列的必要集合改為完整 `-q tests/` 收集（扣除 Linux 平台 skip）；s23 quiet 零 TX 窗口自送出 banner 前起算、interleave 核對到 READY nonce probe 的完整登入區間、force handoff 以 `bridge_generation` 證明實際重開；A/B 表頭記下可還原的 run_dir；依 OD-56 於 CI `--allow-removal` 追認兩個 `s21_core.linux` 舊 nodeid；依 OD-57 登記 DF-23（login 進行中 release 後 attach：Rust 回 READY、Python 落 `ATTACH_FAILED:TxIncompleteError`）並改以 DF 判定該案例。
- Slice 2.3 審查修正第三批（sol de7a95a_b85eec5）：新增黑箱 `test_force_recover_attached_closes_before_reopen`，以 fd 層級取樣證明 ATTACHED 起手的 force recover 實際關閉並重開恰一次、任何時刻至多一個 tty fd；出口 gate 的 results.json 與報告記錄受測 Python／pytest 版本。
- Slice 2.3 第七輪（擁有者裁決 OD-59 與編排者裁決落實）：新增黑箱 `test_control_latency_under_flood_with_events`，以 `event_latency` 的 flood 規則（stop_request／command_cancel 每輪最大值 ≤ 100 ms）在 RX 洪水＋全行比對規則下判定控制延遲，並確認 `event_dropped` 有界出現；l15 `s23-interleave-login-agent-human` 另以 WAL 先後判定 nonce probe 到 READY 之間沒有 agent／human 的寫入；Slice 2.3 出口 gate 的案例涵蓋改為先前切片 L2 回歸依 B-09～B-16 記擁有者待辦、2.1／2.2 案例匯入對應切片 gate 的逐案證據，Windows COM 列依 OD-53 以能力集合（`--ignored cap_windows_com__`）執行。匯入的先前切片證據須與本次 gate 的 commit 與受測 daemon 相符才採用。
- Slice 2.3 模組骨架與介面凍結（login_run／reprobe／recover／transport_stall／mono、event_engine 八個子模組、pyre::redos、PAL HandlerSpawner／UsbTopology／FsOps 寫入側）；登記 SC-30、DF-18；Slice 2.3 必要案例凍結（新增 38 案，分母 154）。
- P8（Slice 2.4）Task 0：新增上游介面核對（`scripts/rust/check_p8_prereqs.py` 的 MISSING／SKELETON／DIFFERS／PLANNED:Tn／LANDED:Tn 狀態與 `crates/sw-core/tests/p8_upstream_interfaces.rs` 編譯期核對），以及黑箱共用 fixture：`SwEnv`（`sw_env`／`throwaway_daemon`）、以真實 `/bin/sh` 扮演 DUT 的 `ShellTarget`、TI SBL 子集 `FakeMcu`、`FakeFlasher`、`ExternalHolder` 與連續取樣的 `HolderSampler`。
- - 新增 Slice 2.4 宣告式契約覆蓋判定、Cargo 結果匯入與出口報告，並保留待補 Phase、Windows 原生及擁有者證據狀態。
- P8（Slice 2.4）Task 11：外部工具裝置交接（`device.release`／`device.attach`）的黑箱與整合驗證，不改產品碼。新增 POSIX 黑箱 `tests/contract_blackbox/test_s24_device_handoff.py`（17 案，Python 基線與 Rust artifact 同檔 A/B；含凍結案例 `s24-ho-ext-tool`、`s24-ho-second-daemon`、`s24-ho-persist-restart`，以 `HolderSampler` 10 ms 連續取樣證明交接期間從未雙持有、以 DUT 端 `rx_log()` 證明零 TX）與 Windows 原生黑箱 `test_s24_device_handoff_windows.py`（`s24-ho-windows-com`，OD-15 擁有者 host gate；無原生 Windows／`SW_TEST_COM_PAIR` 時 SKIP、記證據不足）。Rust L1 `crates/sw-core/tests/handoff.rs`（6 案，`ActorRig`）驗證 P8 新增交互：FileTransfer 占前景槽時 release 回 `aborted_cmd:true`、flash-critical 標記到 probe 結束解除前 release／clear 皆回 `FLASHING_BUSY`、FLASHING 中 release 被拒，以及 drain 卡住（`DRAIN_STALLED`、attach 回 `SESSION_RECOVERING` 且零 open、重複 release 不產生第二個 StopOp）。
- 新增 `/dev/ttyMCU` 端點的真 PTY 回歸測試 `cap_posix_pty__endpoint_slave_never_exclusive`（`crates/sw-core/tests/flash_coordinator.rs`）：端點啟動後與完成一次 matched→pump→FlashHolderGone 循環後，以一般 open 讀 `TIOCGEXCL` 皆為 0，第二次 flasher 一般 open 成功且 sync 仍得 ACK 回放。`sw_pal::testutil`（僅 `test-fakes`）新增 `PlainTty`／`tty_exclusive`，讓 sw-core 測試不需自行分支平台；產品行為不變。
- P8（Slice 2.4）S2-P8X-df28b：回放保留期間 `file.push`／`file.pull` 的兩邊一致回歸測試，不改產品碼（rulings s2「編排者更正（2026-11-08）」：OD-82 的前提不成立，DF-28 作廢、不登記任何 DF）。agent 命令執行期間 human console 打的字在命令結束後回放到 UART，回放寫完之前 Python（前景 token）與 Rust（07 D-22 replay hold）都立即回 `{"ok":false,"error_code":"SESSION_BUSY","selector":"COM0"}`、不排隊（EVT-D-F6），回放照常寫出，結束後也不補執行傳檔。新增 Rust L1 `session_core_console::file_transfer_busy_during_replay_hold_not_queued`（`CoreHarness`），以及 A/B 黑箱 `tests/contract_blackbox/test_s24_xfer_replay_hold.py`：`ShellTarget` 新增 `hold_read_on(marker)`／`read_held()`／`release_read()`，DUT 讀到回放開頭的 marker 即停讀，回放剩餘量遠大於 kernel PTY 緩衝，回放保留窗口由寫入量而非等待時間保證（附 fixture 自測 `test_shell_target_hold_read_on_marker`）。
- P8（Slice 2.4）Task 1：`tests/acceptance/cases.yaml` 追加 24 筆 `s24-*` 案例（revision 2026-11-08.1；schema `suite` 新增 `rust-l1`、`family` 新增 `S24`，只增不改），鎖檔經 `regen_lock.py --add-only` 重算；`contracts/behavior_changes.yaml` 登記 Rust-only 的 SC-32（Probe／FLASHING 期間 `UartIoError` 進 drain 轉 `RECOVERING`、`DeviceDetached` 延後 reconcile），catalog revision 11。SC-33 依擁有者 OD-79 撤回不登記，原列案例改列 SC-03；`s24-xfer-abort-on-release` 依 OD-62 比照 BC-03。以 `freeze_slice_cases.py` 凍結 Slice 2.4 分母（187 筆，三週固定觀測窗口自 2026-11-08 起，Stage 2 起算日沿用 2026-10-21），並為 2.1～2.3 追加 OD-76 `revision_advance` 修訂；調和表補 SC-32、SC-33 撤回、XFER-ABORT-01（OD-62）、MCU-STATUS-01 與 EVT-D-F4（OD-80）。
- 補齊 Slice 2.1 parity 回歸測試：DeviceWatcher 停止期限（包含實際 2 s WARNING 輸出斷言）、POSIX by-path 去重與排序、WAL 檔案縮小後取消輪替排程，以及 bootloader 無效 regex 後續有效樣式的分類；將新增節點以 add-only 登記至對應 L1 集合。
- 新增 Windows 互動桌面 CTRL_C／CTRL_BREAK 有序停機回歸，並更新 #72／A-94 parity 與 A-86 免測裁決引用。
- 逐名稽核 OD-98 的 Linux 全套 pytest 必要集合：僅將 46 個在替代必要集合實際 passed 的 skipped nodeid 從兩個集合移出，其餘 139 個 skipped 與 1 個 xfailed 保留；另只從 P7 A 輪移除 SC-30，P7 B 輪不變。以目前 HEAD 更新 Windows Cargo add-only 集合並登記 F-S19 的 Windows parity selector；只放行其精確的凍結 parity node/selector 組合，該列僅有 collect-only 證據、狀態仍為 INCOMPLETE。完整逐名證據見 `docs/rust-refactor/reviews/od98-linux-pytest-skipped-audit.md`。
- 依 OD-101 獨立審查核准 UART bridge 工具 revision，並保存 ST-05 審查摘要與資格依據。
- 新增 P7 reboot recovery stale-input、S24 rollback `--force` 在 `after_probe` 時拒絕交接，以及 Stage 2 Rust daemon rollback 至 Stage 1A Python daemon 的跨階段黑箱覆蓋；`mkbundle.sh` 新增 Stage 2 dev manifest 支援，預設 Stage 1A 輸出維持原樣。新增節點以 add-only 登記 L1。登入期間 human bytes 的 P7 interleave 案依 R5 停止，等待後續裁決。
- Stage 2 gate 的 pytest selector 改為與 CI 一致，並以裁決 OD-85 登記 Windows TCP console 尚未提供 human lease 的兩個案例差異。補上 P7 登入交錯 WAL 判定、T6 SPEC-GAP 4 報告依據、Windows daemon 測試工具的 `SW_TEST_SERIALWRAPD` 選擇，以及 P8 已知差異紀錄。
- 新增 OD-89 Windows Terminal interactive_desktop L1 harness，輸出含候選 HEAD 與 executable SHA256 provenance 的兩列 `l1-results.v1`；補上 `wintask_stop_harness.exe` supervisor_runtime 擁有者執行準備。
- S2 gate 前置衛生：preflight 全套 pytest 上限依 6449.73 秒實測加 15% 餘裕，向上取整為 7500 秒；將條件 backref 的多分支錯誤檢查改為單次條件判斷，保留原有錯誤行為；Unix 權限測試使用八進位 mode；daemon 目錄預設測試依 Python 的平台路徑分隔符精確比對。
- 新增 OD-91 MCU 燒錄模擬 A/B 工具：以 v0.3.2、origin/main 與 Rust daemon 執行既有 flash、MCU RPC、handoff 與忙碌守衛案例，逐節點比較穩定輸出並要求每個差異具來源歸因。
- - OD-95：將依賴 POSIX 訊號、PTY 與權限操作的 daemon 整合測試限制在 Unix，並保留 Windows 可執行的 endpoint 寫入測試。
- 依 OD-88 將 Stage 2 契約 ID 對應至已鎖定的 Rust L1 節點，並明列擁有者／硬體阻塞項目。
- 取消樣本在命令維持 `accepted` 並逾時時，現在回報等待階段、cmd_id、最後一次 `command.get` 回應、經過時間及 session 狀態；狀態診斷失敗會附註而不取代主要錯誤，RPC 非 ok、缺少 command 與終端態仍各自明確失敗。
- - 依候選 `cda9eae2` 的 Windows 原生 py_parity 證據更新 Slice 2.1 F-S19，保留 judge 對通過 node 與來源 provenance 的核對。
- 新增 L1.5 func-test `co-02-line-backspace`（#107）：owner console 先 detach 後，第二個 line-buffer console 以 0x08／0x7F 退格編輯整行，UART 只收到編輯後的命令；Python 基線與 Rust daemon 皆通過。Slice 2.2 測試／oracle 變更改登記於 `docs/rust-refactor/slice22-chg-register.md`。
- 新增 Slice 2.2 console 黑箱契約 `tests/contract_blackbox/slice22/`（第一批 9 案：首個 PTY console 取得 raw owner、第二個走 line buffer、RX 分流到所有 console、owner detach 後第二個 console 的整行送出與 WAL `cmd_id`、backspace 本地回顯、detach 釋放 owner、`CONSOLE_NOT_FOUND`、`INVALID_ARGS`／alias selector／`SESSION_NOT_READY{selector}`、PTY 平台無 `console_endpoint`、`session.vtty` 快取），可對 Python 基線與 Rust artifact 執行。
  第二批 11 案：lease 期間第二個 console 的行不送出、agent 命令期間 human 位元組進 deferred 並於命令結束後依序回放（WAL seq）、agent 多輪後 raw owner 保留、無 peer 的 console 於 2 s 後被 prune、line editor 的 interactive 命令開 human lease、行溢位 WARNING、斷線前最後一行仍送出；interactive lease 的 open／send／status／close 形狀、重複 open BUSY 零 TX、soft preempt 還原回放、send 的 key／base64／hex 編碼。
  第四批：`FakeTarget` 追加 keyword-only 選用能力 `scripts`（指定行延遲回覆，可選不回 prompt）、`ready=False`（不回 ready nonce）與 `hold_reply(on)`（暫停所有回覆），預設行為不變；新增 open 拒絕（RECOVERING／BUSY）零 TX、ATTACHED 救援（boot interrupt、login required、NOT_BOOTLOADER、未帶 allow_attached）、stash 丟棄不回放（Rust-only）、BC-02 banner 使 deferred 失效、恢復窗輸入不回放（Rust-only）、雙板交錯命令不互相餓死、第二個 daemon 被動偵測、tty 持有者回報；lazy 到期後 send／status／close 一律 `INTERACTIVE_EXPIRED`（#54），BC-02 不交錯改以每個 agent 命令的 WAL TX seq 區間斷言。
- 登記 Slice 2.2 Rust-only 契約 SC-28、SC-29、SC-31，凍結 Slice 2.2 必要案例集合並細化 console 架構。
- 新增 Slice 2.2 出口判定 `scripts/rust/s22_gate_check.py`（逐 `s22_gate:*` 集合委派 P2 `l1_judge` 判定、逐案要求 `AUTOMATED` 測試在報告中恰一列 passed，函式存在不等於已執行）；BLOCKED-OWNER 程序 `docs/rust-refactor/procedures/{windows-telnet-frontends,cross-reboot-console,console-echo-loopback}.md`；README 兩語段補 Rust daemon console 後端（`SERIALWRAP_CONSOLE_BACKEND`、`windows.serial_console`、OD-12 信任範圍）；`docs/regression-plugin.md` 記錄本 Phase #155 評估（不新增 `regression/` case）。
  `tests/acceptance/slice22_evidence_map.yaml` 填妥凍結 `slice_2.2` 的 94 案（32 AUTOMATED、62 BLOCKED-OWNER；Slice 2.1 繼承者沿用 BO-S21-NN），新增 `docs/rust-refactor/slice22-owner-runbook.md`（BO-S22-01～07）與 `docs/rust-refactor/procedures/windows-serial-console.md`，`tests/test_acceptance_slice22.py` 驗證對照表靜態一致；`s22_gate:blackbox_rust/linux` 以 `--l1-add-only` 登記 slice22 黑箱 46 個 nodeid。
- Slice 2.2 出口判定 `scripts/rust/s22_gate_check.py` 補強（審查 3317987_d6e3b3c-opus）：必要集合固定為 `s22_gate:{cargo_workspace,console_conformance_pty,blackbox_rust,win_test,py_parity}`，lock 少登記即 INSUFFICIENT；對照表鍵集合須等於凍結 `slice_2.2`；func-test／scenario 參照須由 `--l15-results`（`s22-l15-results.v1`）恰一列 passed 佐證；以全表模式執行 `check_p6_prereqs.py --strict`（增補 #180）；`parity-amendments-2026-10-26.md` 承接 Phase 為 P6 的承接編號逐列輸出 PASS／BLOCKED-OWNER／OWNER-DECISION-PENDING（增補 #187），未登記或待裁決者不得 PASS。黑箱 FakeTarget 的 `hold_reply` 與 `pause_responding` 改為可疊加；BC-02 不交錯黑箱改以每輪命令完成（prompt RX）為界斷言。
- Slice 2.2 出口 JSON 新增來源身分：受測 HEAD、serialwrapd SHA-256、release 建置命令／退出碼／建置當下 SHA，以及 `dry_run` 與 `identity_problems`。只有實際產物、release 快照及 HEAD 身分自檢完整且一致時才輸出可供 P7 綁定的 `identity.daemon_sha256`；既有 S22 result 判定不變。
- 併入 P5 第四輪（開埠移出 actor 的工作者佇列）後，TCP console listener 與哨兵 PTY 改在開埠工作者中建立並隨 `BridgeOpened` 同一事件交給 core；listener 所屬 epoch 於 `AdoptBridge` 接手（未接手即排空時同樣停止 listener）。
  `tests/acceptance/regen_lock.py --add-only` 同時接受 P5 的 `--allow-defer <case_id>:<from>:<to>:OD-NN` 與 P6 的 `--authorize-deferral <case_id>:OD-<n>` 逐名延後核准；Slice 2.2 凍結檔改以 `breaker/slice_2.2.amendments.json` 記錄 OD-34 的兩筆延後（`cowork-01-agent-bad-cmd`、`l15-delayed-reply`），凍結本體不再改寫。
- 依擁有者裁決 OD-37 登記 DF-20：`device.release` 後再 `device.attach`，以 release 前取得的 `interactive_id`（agent lease 或 human console lease）呼叫 `session.interactive_send`，Rust daemon 回 `INTERACTIVE_NOT_FOUND`（帶 `interactive_id`）且不送任何 bytes；Python 現行照送，維持不改。
  依擁有者裁決 OD-34：func-test `cowork-01-agent-bad-cmd` 自 Slice 2.2 gate 逐名移出、改列 Slice 2.3；`tests/acceptance/regen_lock.py --add-only` 新增 `--authorize-deferral <case_id>:OD-<n>`，只放行擁有者逐名授權案例的 `daemon_slice` 往後移，其餘屬性改動、其他案例與未對應實際延後的授權仍拒絕。
- Slice 2.2 出口對照表依 OD-40 調整繼承案例 `l15-wal-interference` 的證據：自 L1.5 runner 判定逐名移出（`compare: none` 不產比較檔，Linux 上 not_applicable 段恆為證據不足），改由 `slice21_gate_expect.yaml` `l15_ab_excluded` 所列 Rust 側 WAL 黑箱三案與 `sw-core::wal_writer` 三個 L1 測試於 2.2 artifact 重跑承擔；六個 nodeid 以 `--l1-add-only` 登記到 `s22_gate:blackbox_rust`／`s22_gate:cargo_workspace`。情境檔與必要案例保留。
- OD-55（Windows 部分）：`s21_core.windows` 中從不執行的 13 個 `#[ignore]` 能力列（`cap_<cap>__*`）移出。名單以原生 Windows `cargo_l1_results.py --list-only` 收集核對（全數為 ignored）。移出的列改登記於能力集合（selector `-- --ignored cap_<cap>__`）：`s21_gate:windows_cap_windows_com.windows`（8 列，沿用 gate 既有 `windows_cap_windows_com` section 的必要集合，selector 限 `--package sw-pal`）、`s21_gate:cap_windows_native.windows`（2 列）、`s21_gate:cap_interactive_desktop.windows`（2 列）、`s21_gate:cap_supervisor_runtime.windows`（1 列）。之後以 `--allow-removal` 逐名自 `s21_core.windows` 移除。各集合只收錄自 `s21_core.windows` 移出的列，原生收集中其餘未凍結的能力列不在此次登記範圍。
  
  OD-56 擴及 windows（擁有者裁決 2026-11-12）：`s21_core.windows` 依 P7-LW-1 一對一替換，以原生收集到的
  `sw-core::login_quiet::post_login_cmd_profile_logs_in`、`sw-core::session_manager::detect_skips_passthrough_and_console_unlock`
  取代已刪除的 `login_quiet::unsupported_profile_no_auto_tx`（`fa847c78`）與已改名的
  `session_manager::detect_skips_passthrough_console_unlock_and_unsupported`（`94526b40`）。
  
  Slice 2.1 gate：新增 `windows_cap_{windows_native,interactive_desktop,supervisor_runtime}` 三個 windows 能力 section，
  承擔 `s21_gate:cap_<cap>.windows`。證據只能於原生 Windows 本機產生（`SW_GATE_LOCAL_WINDOWS_DIR` 匯入
  `<dir>/windows_cap_<cap>/l1-results.json`）；缺證據檔、平台不是 windows 或未完成時，判 EVIDENCE_MISSING（LOCAL-WINDOWS-TODO），
  不得 PASS。依擁有者裁決（2026-11-12）退役 `linux_cap_windows_native`、`linux_cap_interactive_desktop` 兩個 linux section
  （OD-68 後已無 linux 必要集合），改由對應的 windows section 承擔。`test_l1_lock_frozen_set_excludes_capability_gated`
  比照 OD-53 豁免明確能力集合；OD-68 的「不在 lock」斷言改為「不得有 linux 平台列」。
- 將保管 owner、ActorExited、Reclaim、送達義務與開埠／停止路徑統一改用建立後不變的 ActorId；W6 改名只搬移 manager 的 sid 索引與 Entry，延遲舊 actor 退出通知不再命中新 handle。
- 補上 WP5-8 ServiceRig 正式 RPC 接線驗證：登入 attach 在途回成功、clear drain 與 release drain 在途維持完整 `SESSION_RECOVERING` 回應；同時以完整 `RPC_WIRE` 比對 clear／release 欄位與 interactive lease 清理結果。
- OD-55 留下的 windows_com 能力列（擁有者 2026-11-12 裁決第 6 點：實際驗證通過才凍結）：新增能力集合 `p7_gate:win-test-sh-caps-windows-com.windows`（P7-LW-9，selector `--package sw-daemon --test cap_windows_com_p7 --features test-fakes -- --ignored cap_windows_com__`），登記 `cap_windows_com__p7_{login_ready,quiet_banner_zero_tx,event_fire}` 3 列。`support::DaemonProc` 現優先使用 `SW_TEST_SERIALWRAPD`，未設定時仍使用 `CARGO_BIN_EXE_serialwrapd`；這讓 Windows runner 可啟動其 staging daemon。擁有者在舊 HEAD `21932ff9` 曾以 COM20:COM21 完成 3 列診斷重跑；本次只套用測試工具修正與原生收集清單，未重跑 Windows／COM，gate 候選版本仍須重取原生執行證據。`sw-pal::console_conformance::cap_windows_com__console_com0com_*` 3 列因 Windows console backend 尚未實作而失敗，不登記。
- P8 Task 13 第 2 輪先新增正式 `service stop` 隔離 harness 與 Windows staging WAL 證據的回歸測試；以 memory-only 假環境核對正式 P4 停止路徑、測試工作／RPC 埠限縮，以及缺少 WAL 時回報證據不足。
- - 依 OD-83 更新 windows-task runtime 案例，驗證崩潰後不自動重啟及 `service start` 恢復。

### Removed
- P7 Task 3 補完（08 §0.6 退役清單）：移除 Slice 2.1 profile 能力閘 `slice21_unsupported_feature` 與其呼叫點（attach、既有 bridge 再探、reboot recovery），`post_login_cmd`（bcm）與 `console_unlock_env` profile 改走全平台 Login FSM 自動登入；`slice21_scope.yaml` 的 `unsupported_profile_features` 改為 `[]`；動態偵測（`SessionManager` detect）只略過 passthrough 與 `console_unlock_env`，`post_login_cmd` 模板恢復為候選（Python `detect_template`）。06 T13 測試 `unsupported_profile_no_auto_tx` 以 `post_login_cmd_profile_logs_in`、06 T16 `detect_skips_passthrough_console_unlock_and_unsupported` 以 `detect_skips_passthrough_and_console_unlock` 取代（L1 鎖以 `--allow-removal` 逐名核准移除）。

### Fixed
- 收緊 Slice 2.1 免測引用及 Windows pytest provenance／selector 判定；coverage 平台排除改為逐筆核准並禁止清空平台必要節點。限制 sys_admin Docker 驅動的 `--out` 僅能寫入工作樹 `target/` 或 repo 外。
- 依 OD-105 逐名自兩個 Linux 全套 pytest L1 必要集合移出 139 個 skipped 與 1 個 xfailed nodeid；不刪除測試或改變 selector。S24 Windows COM 節點改由其凍結必要 case `s24-ho-windows-com` 精確承擔，不混入 Linux required set。四個 gate 僅以 `VERSION` 推導的 `release:<version>` label 執行 `policy_check`，並將實際 label 留存在 gate 記錄中；同時修正審查文件中的本機絕對路徑。
- - 修正共用 L1 證據遭拒後仍回退採用舊報告、Slice 2.4 coverage 封裝層級與 Cargo／pytest 同標籤合併問題（重複封裝的 Python 結果不再重複計入）、Linux 檔案 I/O timeout 遺失 errno，以及 Windows 測試 dry-run 提前建置與 staging 的問題。
- S2-PAR mergep8x：P8 線併入整合線後，admission 凍結的早退回應（`FLUSHED_BY_SHUTDOWN`＋`reason:"handoff_frozen"`）與一般回應共用 Python `_versioned_response` 的補欄位邏輯，啟動指紋可用時在 `version` 之後補 `code_fingerprint`（`origin/main:sw_core/service.py:870-874`、`:894-901`）。
- S2-PAR mergep8x（P8-1533cb5-1）：session actor 在每個事件分派前判定交接凍結狀態時，改以不取鎖的鏡像讀取 TX fence 的 `handoff_frozen`（每次取 fence 鎖結束前於鎖內發布）。背景 TX 的 OS 提交持 fence 鎖期間，`daemon.handoff_stop` 的 session 查詢不再逾時成 `ops:["session.get_state"]`，恢復由有期限的 TX fence 收斂回 `SESSION_BUSY`＋`ops:["tx.in_flight"]`（Python `_handoff_frozen` 由 manager 鎖保護、不經 bridge TX fence，`origin/main:sw_core/session_manager.py:1146-1172`；`tests/test_stage0_handoff_stop.py:372`）。Pending／Permanent 判定與回滾語意不變。
- 讓測試範圍內的更新交接與正式建置共用相同交接迴圈，避免測試捷徑略過首次 handoff 失敗偵測。
- Rust daemon：command.submit 來源標註：`command.submit` 成功回應依 Python 基線追加來源分類；僅在 bare `human`／`human:` 正規化時附上 `source` 與 `source_normalized_from`。
- Rust daemon：command.submit 來源驗證：`command.submit` 在命令 admission 前拒絕保留的 `system` 來源，並將 bare `human`／`human:` 正規化後寫入命令紀錄；非字串來源沿用 Python 的字串轉換規則。
- OD-63 RELEASED 佔位在 attach worker、熱插拔、bootstrap 與 profile 再解析路徑都依佔位標記封鎖，避免持久化 RELEASED 阻擋遺失或狀態變為 DETACHED 後自動開埠；新增零 UART I/O 與命令拒絕回歸。
- `session.bind` 遇到 OD-63 RELEASED 佔位時立即回傳 `released:true` 與 `device_attach` 建議，不取消或等待在途 attach，也不產生持久化、開埠或 UART 副作用。
- `device.attach` 對 OD-63 RELEASED 佔位改走專用交接：成功時保留原 COM、退休舊身份並交給 template 動態偵測；離線或 holder 衝突維持佔位，一般開埠錯誤則交給 dynamic fallback。
- OD-63 佔位 `device.attach` 的離線與 holder 錯誤回應保留呼叫者輸入的 session ID、COM 或 alias selector。
- 依定稿設計第 5 版與擁有者裁決（方案 A′、D1 三態＋T-1、D2～D6），重寫 OD-63 RELEASED 佔位 session 的 `device.attach` 交接與共用的保管路徑（S2-PAR-wp510r R1～R6）：
  - **保管帳本**：manager 以 by-id 帳本記錄尚未被 actor 確認接手的 handle 或 IoWorker（Opening／Held／Taken／Bridged／BridgeDraining／Closing／CloseFailed），session 生命週期一律由 actor 決定；關閉工作者、回收者、送達者分屬不同執行緒，`ExitReclaim`／`Reclaim` 守衛的 Drop 只送命令、不取 manager 鎖；actor 建構改用 `try_spawn_actor`，持鎖建構失敗在原鎖內清理、解鎖後交關閉工作者（DR-9）。回收者停止後才送交的未接手 IoWorker 退回就地收尾，不再直接丟棄。
  - **關閉語意（D1）**：仍待回條時阻擋開埠，release 等首次期限；成功回條才解除；失敗或未知終態轉 CloseFailed 並永久阻擋到重啟。release 等待帳本紀錄或退休 bridge 時依 T-1 等滿首次 release 的 3 s 絕對期限才回 DRAIN_STALLED，期限已過的 release 立即回；session 自身 bridge 的排空維持立即回覆。首次期限記在被等待的對象上，之後的 release 沿用；RPC 執行緒以實時到期送帶身分的通知，只結算目前那一筆。
  - **交接流程**：dynamic 偵測建立的正式 session 出生即接管 PROBE 用過的 handle（`ClaimCustody`）；adopt 提交點看到取消即關閉而不接手；同一 session 單次在途（改指時舊 bridge 回條到了才以新路徑重開）；`retired_drains` 承接所有退休 bridge，release 與 shutdown 都等其收斂；bind 一律等保管在途的終態；#181 熱插再解析改走 `BeginExternalAttach`／`CustodyOffer`；parked（退休落盤失敗保留的 handle）只由已知開埠在途的開埠工作以同一 token 認領，bind 之後首次 DeviceOnline 送不進去時由送達者以 `try_send` 加退避重送（凍結 Pending 暫停、Permanent 丟棄、總時限 30 s 扣除凍結區間）。
  - **佔位 W1 改由 actor**：佔位 actor 先準備交接 worker 再以 PlaceholderRaw 模式開埠，退休在佔位 actor 執行緒上、manager 鎖內一次完成；落盤失敗依 D2 以同一 token 存回 parked；`device.attach` 帶 manager 的裝置快照與原 selector；並行 release 回應形狀相同、`already_released` 鍵序與 Python 一致；一般 OSError 收尾保留不可撤銷的裝置取消到退休決策。
  - **熱插拔除 parked**：拔除時關閉 parked handle 期間，同一 by_id 的重插不另開，關閉成功後補排一次 attach；已綁到該 by_id 的 session 其 release 等這次關閉的回條（首次期限依 T-1）；逾時回 DRAIN_STALLED 之後回條才 closed:true 時，由該 session actor 保留的停止待決補完 release（RELEASED、清 `drain_stalled`／`drain_timeout_epoch`、落盤、不重開，對齊 Python `_finish_attach_op`）；shutdown 掃描關閉 parked 後以同一 token 結算帳本紀錄。
  - **T14 交接凍結**：新增的事件、請求與效果依設計 §3.1.7 分類；交接凍結期間建構的出生即接管 session 不再執行 `ClaimCustody`（Pending 延後到撤銷凍結、Permanent 只關閉）。
  - **flash 入口（G-6）**：by_id 在未確認關閉集合者不列為 flash 偵測候選；退休 bridge 排空中或已登記未確認關閉時，flash probe 與進 FLASHING 一律拒絕（對齊 Python `_draining_by_ids`）。
  - **凍結節點**：110 個 wp510 L1 節點名稱與步驟順序全部保留，只依設計 §6 與擁有者裁決改寫 S（#3～#6、#55、#78 與表外 `attach_finish_respawns_when_state_requires`）、F（#10、#94）、H*（#1、#2）與 H 類的觸發手段或內部查詢；新增回歸以 `regen_lock.py --l1-add-only` 登記。
- 統一保管帳本的在途判定；自身與 by-id 認領的等待都會補收遺失的關閉通知，成功後完成 RELEASED、清除 drain 欄位並落盤。
  一般開埠已提交、actor 尚未接手時，改綁會取消原開埠並等待配對排空回條；期限內成功才改綁，逾時保留 RECOVERING，遲到的開埠不再觸發登入。
- 保留 Bridged 改綁與 release 交錯時的在途停止語意；即使兩個請求都已逾時，配對退休排空回條仍會恢復 RELEASED、清除 drain 欄位與退休等待鏡像，並完成落盤。
- 保管 token 換成退休 epoch 時持續發布待排空鏡像，避免 shutdown 在 RELEASED 快照後漏列仍未關閉的 IoWorker；只有配對成功回條結算後才清除該等待。
- 區分保管帳本的純觀察等待與關閉義務，避免開埠在途的重複 device.attach 把正常 bridge 取消排空。
  保留接手確認前的回覆等待與 CustodyPoll 補收；release、bind、shutdown 加入時只升級關閉義務，維持 D1／T-1。
- 以同一個 by-id 保管帳本查詢保護 release 成功、attach 收尾與開埠判定；任何未終態資源都由 actor 登記等待並補收回條。
  修正熱插關閉先拿走 handle 時，佔位退休失敗與 release 因拿不到 parts 或 owner 相同而提前回覆的交錯，保留 D1／T-1 的首次期限及既有交接契約。
- 綁定世代統一由 actor 在實際套用時產生並同步至 manager，即使 bind RPC 等待逾時、稍後才完成，後續重試與重插的有效通知仍可開埠；保留過期送達義務的路徑與世代重驗。
- 送達義務保留實際綁定世代，裝置改指或改綁時撤銷舊義務；登記、投遞及 actor 套用時重驗路徑與世代，避免舊通知讓 self-test 誤報裝置改指。
  送達重試遵守退避期限，背景執行緒在期限前等待、不反覆取得 manager 鎖；被狀態忽略的裝置通知不再覆寫診斷路徑。
- Windows 能力證據匯入與重判均核對受測工作樹起訖的候選 commit 與乾淨狀態；版本不符、缺 provenance 或工作樹不乾淨時記為 EVIDENCE_MISSING（LOCAL-WINDOWS-TODO），附上拒收原因。
  DR-1(d) 回歸改為確實填滿 release 的 safety lane，並同步確認排空後再送下一個 release，保留成功、關閉一次、帳本移除與不得重開的原斷言。
- Rust 保管回收者停止時排空已受理的回收命令並等候 worker 回條；actor 連續 panic 進入停止流程時以立即回饋路徑執行 `ClaimForStop`；`session.bind` 也會取消並等待一般開埠帳本紀錄終態，再套用改綁。
- Rust session 出列時的 execute-time 判定改用 `SubmitReq::is_trusted_human()`（`trusted_human` 旗標與 `HumanConsole` 來源取 OR），quiet gate 與 interactive lease 判斷共用同一結果，對齊 Python `session_manager.py` 的 `human = trusted_human`：RPC 依原始 source 判定的可信 human 於 quiet 期間出列不再被 `AUTOBOOT_QUIET` 終結，遇 human lease 改回 `SESSION_INTERACTIVE_BUSY`；明寫 `human:` 字首但非可信的 RPC 與 `agent:*` 一律以 agent 對待，仍被 gate 擋下且零 TX。
- Rust session 提交時（submit-time）的 quiet／reconfirm gate 改以 `SubmitReq::is_trusted_human()`（`trusted_human` 旗標與 `HumanConsole` 來源取 OR）決定是否豁免，對齊 Python `service._resolve_session_id` 的 `if not trusted_human`：RPC 原始值 bare `human`（及空名 `human:`）於 boot quiet、READY reconfirm pending、READY_UNCONFIRMED 期間可正常 admission；明寫 `human:cli` 等字首與 `agent:*` 仍回原本的 `AUTOBOOT_QUIET`／`READY_UNCONFIRMED` 且不產生命令紀錄。有界化終態仍於 gate 前先評估、不因來源略過；非 READY、RECOVERING、FLASHING 等前置檢查不受可信標記影響。
- S2-PAR WP6-1（G7b，OD-74）：session actor 於前景命令開始時保存請求的 `trusted_human` 與正規化 `source` 快照，結算時與 line editor 的 `HumanConsole` 取 OR 判定 human 分支。RPC bare `human`（及 `human:`）命令逾時或 reboot 改升格 interactive lease（`PROMOTE_HUMAN_INTERACTIVE`），lease owner 為正規化後的 source `human:cli`（Python `owner=source`，`origin/main:sw_core/session_manager.py:6476-6504`、`:6988-7012`）；reboot 轉 ATTACHED、`last_error=REBOOTING`，不進 agent 自動登入恢復。明寫 `human:<x>`（含 `human:cli`）的 RPC 仍比照 agent；可信判定不看 source 字首或 `source_class`。快照於命令結算與 drain 時清除，不讓下一筆命令承接。OpRunner 命令逾時分流同樣改以 `SubmitReq::is_trusted_human()`（`trusted_human` OR `HumanConsole`）判定：可信 human 逾時不再送救援鍵 CTRL-C／CTRL-D（UART 與 WAL TX 只有命令本身），直接交由 actor 升格 lease；`trusted_human=false` 的 `human:cli`、`human:<x>` 與其他來源照舊依 CTRL-C → CTRL-D 兩階段救援（Python `_recover_after_failure`，`origin/main:sw_core/session_manager.py:6988-7012`）。
- - Rust daemon：`run_reboot` 在送出 reboot 命令前，若 `console_unlock_env` 已宣告，丟棄 `ctx.rx` 舊資料（`ctx.rx.clear()`，對應 Python `session_manager.py:6421-6423` 的 `bridge.clear_rx_buffer()`），避免已重開的舊 root prompt 在 recovery unlock 流程中被誤當成解鎖成功的證據；WAL 紀錄仍完整保留。
- 新增 `SubmitReq` 的 `expect_reboot` 與 `trusted_human` 資料欄位，讓旗標經 admission 與命令佇列傳遞時保留；可信 human 判定將明示欄位與 `HumanConsole` 來源取 OR。console 請求標記為可信 human。
  
  RPC `command.submit` 把驗證後的旗標寫進 `SubmitReq`：`expect_reboot` 只在原始值為 bool true 時啟用（缺省、null、false 皆為 false），`trusted_human` 取來源檢查的空名 human 判定（`human`、`human:` 等），`origin` 仍維持 RPC；旗標經佇列送到 `OpSpec::Command`，命令照常執行並由 `command.get` 回報。旗標不繞過非 READY、boot quiet 與 READY_UNCONFIRMED 的提交時 gate，也不繞過入列後才武裝的 execute-time quiet gate。reboot 分支、WAL META 與可信 human 的 gate／timeout 消費端尚未接上。
  
  共用驗證原始 `expect_reboot` 值：缺省、null、bool 合法，其他型別拒絕；`interactive` 搭配 true 依 Python 基線拒絕，並在命令長度檢查與入列前完成驗證。
  
  RPC 入口依序驗證 completion regex、source、`expect_reboot` 型別與模式，再轉型 timeout 並解析 selector；非法旗標與不支援模式均在 selector 查找前以 Python 錯誤字典拒絕，不產生 UART TX 或命令副作用。
- Rust `OpRunner::run_command` 的 reboot 分流改為 `expect_reboot || guessed_reboot`，對齊 Python `session_manager.py` 的 `if expect_reboot or guessed_reboot`：帶 `expect_reboot:true` 的命令不論命令文字（如 `echo a && reboot`）、也不排除 passthrough，一律交給 reboot 分支；命令文字猜法仍只對非 passthrough 生效、未擴大。分流位於 completion pattern 與 `command_completion` META 之前，故旗標優先於 `completion_regex`：prompt 未在等待期限內回來時結算為 `EXPECT_REBOOT`（partial），不送 Ctrl-C／Ctrl-D、不依 completion regex 正常完成。無旗標的串接命令維持一般命令路徑。prompt 等待時間見 `242-wp53-reboot-prompt-wait.md`，actor 端 reboot quiet arming 見 `242-wp53-reboot-arming.md`。帶旗標的命令在 reboot 分流與命令 UART TX 之前先寫一筆 WAL META（`dir=META`、`source=system`、本命令 `cmd_id`、空 payload、`meta={"event":"command_expect_reboot","expect_reboot":true}`），對齊 Python `session_manager.py` 的 `if expect_reboot:` 稽核紀錄與 `contracts/wal_meta_events.schema.json` 的 `command_expect_reboot`：不分命令文字是否猜中、passthrough 也寫；旗標與 `completion_regex` 並用時只寫此 META、不寫 `command_completion`；無旗標命令不寫；被 submit-time 或 execute-time gate 拒絕的命令不寫。
- Rust TX Fence 新增 `bridge_passthrough`，由 `SessionCore::adopt_opened_bridge` 在每次 adopt 時依目前 profile 寫入（預設 false），對齊 Python `agent_gate_active()` 對 passthrough 固定回 False、`_push_tx_gate()` 據此發布 bridge 的 `_gate_quiet`（SC-35、裁決 s2 D2）。passthrough 帶 `expect_reboot:true` 的命令照常走 reboot 路徑，TX 提交後照常 arm boot quiet 與 READY 再確認，但這兩個狀態不再擋 passthrough 後續的合法 agent 命令：修正前 prompt 回來後的下一筆命令在 TX 提交點被擋，回 `AUTOBOOT_QUIET`，修正後會實際寫入 UART 並完成。豁免只限 `Command` 的 quiet／reconfirm，frozen、stale epoch、cancelled、flash 等共同拒絕維持原樣；`FileTransfer`、登入／probe、救援鍵與非 passthrough 的 `Command` 不受影響。
- Rust session actor 的 reboot 判定改為與 `OpRunner::run_command` 相同的 `expect_reboot || (!passthrough && 命令文字猜中)`，對齊 Python `_handle_reboot_command` 不分旗標或猜中的處理：帶 `expect_reboot:true` 的命令（如 `echo a && reboot`）送出前失效 human deferred 輸入；TX 實際提交（confirmed > 0 或結果不明）後由 TxWriter 在同一 Fence 臨界區 arm boot quiet 與 READY 再確認，提交點被撤銷、零 OS 提交時不 arm、不進 RECOVERING；prompt 在等待期限內回來時只清 TX 靜默、保留 `ready_reconfirm_pending`，下一筆 agent 命令以 `AUTOBOOT_QUIET`（retry 5 s）拒絕且零 UART TX，不再把串接重開命令後的 prompt 當成 READY 再確認證據。
- Rust reboot 分支的 prompt 等待期限對齊 Python `session_manager.py` 的 `prompt_wait_s`：帶 `expect_reboot:true` 且命令文字未被猜中（如 `echo a && reboot`，或 passthrough 上的 `reboot`）時，`OpRunner::run_reboot` 等待 `max(timeout_s, expected_duration_s or 0)`，前段執行超過 2 秒後 prompt 才回來仍判為正常完成（partial:false），不再提早進 `EXPECT_REBOOT` recovery；一直沒有 prompt 則等滿該期限才進 recovery。被猜中的單獨 `reboot` 維持 `min(timeout_s, 2 s)`；無旗標命令仍走一般命令 timeout。超出 `Duration` 範圍的期限（如 `expected_duration_s` 為 `1e300` 或 `inf`）飽和為無限等待，不再讓 OpRunner thread panic。
- Rust daemon 的 `command.submit` 對成功且未帶 `expect_reboot:true` 的非 interactive 串接重開機命令加入非致命 `CHAINED_REBOOT_WARNING` 與 `warnings`；命令仍照常送出，既有 `CMD_LENGTH_WARNING` 保持 `warning` 首則相容欄位。
- Rust 開埠在途（Attaching、bridge 尚未接上）收到 clear、拔除、重綁或 release 時，現在同樣歸零非同步 reboot 的開機證據等待，對齊 Python 的同步 `_detach_session_locked`（`sw_core/session_manager.py:2704`），#243。clear 與拔除／重綁在請求當下歸零（`:3059`、`:4470`）。release 在開埠收斂時歸零（`_finish_attach_op` `:4344`），開埠成功或失敗都一樣；已 RELEASED 的冪等 release 不歸零。修正前，async reboot 後經 clear 重掛、開埠未完成時送 release，session 進 RELEASED 後 `boot_evidence_wait_remaining_s` 仍會倒數最多 60 s。quiet 與 READY reconfirm 照既有規則保留。
- Rust 既有 bridge probe 與 self-test 新增非同步 reboot 開機證據等待的零 TX 守衛（對齊 Python `_probe_existing_bridge` 與 `self_test`，`sw_core/session_manager.py:4746-4753`、`:7816`，#243）：手動 `session attach`／非 force `session recover` 在 ATTACHED 走既有 bridge probe 時，quiet 或證據等待有效即不送 probe、不開新登入世代、不排 backoff、不加 attempts，非 READY 誠實回報 `PROMPT_UNAVAILABLE`，READY 不覆寫 `last_error`；`console_unlock_env` 只豁免原 quiet，不豁免等待；banner 解除等待後恢復原 quiet 豁免。READY 的 self-test 於 quiet 或等待有效時回既有 `AUTOBOOT_QUIET`／`recommended_action="wait"`，不送 nonce probe，分類優先序不變。passthrough 維持 SC-35（不送 probe、不另設 gate）。共用的 `boot_quiet_blocks_probe` 維持 Python `_boot_quiet_blocks_probe` 只看 quiet 的語意，reprobe 規劃、fence 豁免旗標、attach plan 與 reboot recovery 的判定不變。
- Rust session public 投影新增 `boot_evidence_wait_remaining_s`（對齊 Python `SessionRuntime.to_public_dict()`，`sw_core/session_manager.py:897-903`，#243）：插在 `ready_reconfirm_remaining_s` 之後、`idle_for_ms` 之前，與同一次投影的其他欄位共用 `now`；非同步 reboot 開機證據等待有效時照 Python `round(until - now, 1)` 輸出，未開始、已解除或恰好到期為 null。欄位為 transient、不寫 `state.json`，讀取 public 不清除等待、不動 reconfirm 的 pending／deadline。本項只公開欄位，尚未接 reboot 路徑與 probe 守衛。
- Rust reboot 路徑接上非同步 reboot 開機證據等待（對齊 Python `_handle_reboot_command` 與 `_detach_session_locked`，`sw_core/session_manager.py:6409-6411`、`:6463-6466`、`:2704`，#243）：reboot 類命令（命令文字猜中或 `expect_reboot` 旗標，含串接命令）於送出命令前即歸零上一輪殘留的等待期限，不延後到 TX 結算；2 s 內 prompt 回來時只清 TX 靜默維度並起算 60 s 寬限，不確認 READY，舊 shell 在 banner 前的 nonce 應答不再清掉 Ready Reconfirm pending，等待期間 agent 命令回可重試的 `AUTOBOOT_QUIET`；看到 boot banner 即解除等待，寬限到期照常送確認 probe，且不延長 reconfirm 期限、不消耗 reprobe 次數或 backoff。2 s 內沒有 prompt 的 recovery 分支、一般命令與自發重開機都不起等待。無 bridge 的同步 detach（clear、release、拔除、重綁）歸零等待，quiet 與 reconfirm 照既有規則保留；有 bridge 的 drain 收斂與 Python `_complete_drain` 相同，不清等待，重掛後登入確認才清。
- Rust readiness reprobe 新增非同步 reboot 開機證據等待守衛（對齊 Python `_prepare_reprobe_locked` 與 `_reprobe_target_still_valid_locked`，`sw_core/session_manager.py:2218-2223`、`:2339-2340`，#243）：`reprobe::prepare` 在 boot quiet 守衛之後檢查 `boot_evidence_wait_active`，等待中直接不規劃 probe／attach，不排 backoff、不設 inflight、不記 attempt；`reprobe::target_still_valid` 在 quiet 守衛之後重驗，規劃後才開始的等待同樣擋下寫入。寬限到期（`now >= boot_evidence_wait_until`）後下一個 tick 恢復原規劃，READY 再確認的 deadline 不延長。既有的 expire、bootloader 終態、帳密、human-active 與 single-flight 次序不變。
- Rust `QuietState` 新增非同步 reboot 的開機證據等待狀態（對齊 Python `SessionRuntime.boot_evidence_wait_until`，#243）：`begin_boot_evidence_wait` 自起算點設 60 s 寬限（`BOOT_EVIDENCE_GRACE_S`，`sw-proto` 常數），`boot_evidence_wait_active` 以 `now < until` 判定，剩餘秒數照 Python `round(…, 1)` 投影；RX 命中 boot banner（含跨 chunk）時先解除等待再照舊重臂 quiet，`confirm_ready` 與真正翻入 `READY_UNCONFIRMED` 終態的 expire 一併清除。等待不延長 300 s reconfirm 期限、不動 pending／attempts，`clear_quiet` 與 `arm` 不清等待。本項只建立狀態，尚未接 reboot、probe 守衛與 public 欄位入口。
- Rust daemon 完成非同步 reboot 開機證據等待（G8，#243，WP5-6 併 WP7-1）的整體驗收：以 ServiceRig 黑箱證明 `command.submit` 送出 `reboot`、假 DUT 立即重印 prompt 後，session 公開 `boot_evidence_wait_remaining_s`，舊 shell 仍能應答 nonce 但等待期間 UART 零 TX；後續 agent 命令以可重試的 `AUTOBOOT_QUIET` 拒絕（無 cmd_id、零副作用），`session.self_test` 回 `AUTOBOOT_QUIET`／`wait` 且不送 nonce probe；RX 見 boot banner 即解除等待並重臂 boot quiet，開機完成的 prompt 解除 quiet 後確認 probe 才真正送出並 `confirm_ready`，後續命令照常寫到 UART。Python 基線新增欄位後已過期的 `contracts/golden/p7/gate_responses.ndjson` 以 `scripts/rust/capture_p7_goldens.py` 重新擷取，差異僅為各列 session 新增 `boot_evidence_wait_remaining_s: null`，Rust 回應與之逐位元組一致。
- 修正 S24 共用黑箱驗證，改以同 HEAD 的正式 Stage 2 release bundle 執行，並將 bundle tree、manifest、CLI、daemon 與 `s24_ab` 證據互相綁定；Rust 版本與 setup 指紋改依受測 manifest 精確比對。另將 supervision 測試暫存目錄移至固定短路徑，並使 `daemon.stop` 回覆後立即拒絕新的 RPC 連線。
- 凍結修訂鏈新增 `revision_advance`，記錄 cases_revision 前進且必要案例、分母與指紋維持不變；延續修訂鏈雜湊驗證，保留既有移除修訂格式。
- - Rust daemon：登入後命令逾時（`POST_LOGIN_CMD_TIMEOUT`）改為與其他可重探的登入錯誤一樣，依既有退避規則（2／4／8／15 秒、10 次耗盡、READY 後重置）自動重探，不再永久停在 DETACHED；ATTACHED 既有 bridge 的再探失敗同樣可重探。Python 基線維持 DETACHED 不重探（OD-75），差異依 OD-81 登記為 DF-27。
- P5 第四輪併入主線：`ProcScan` holder 掃描拆成兩種語意——`serialwrapd_tty_holders` 維持主線 fail-closed（目標 tty 取不到身分或 fd 讀取錯誤即 `Permission`／`Unknown`，供 CLI 更新／回滾確認釋放），新增 `multi_open_tty_holders` 對齊 Python `detect_multi_open`（略過無法 stat 的 tty 與 fd），daemon `health.status` 改用後者；Rust daemon 的最小 passthrough template 補上 `boot_done_regex` 預設空字串。
- Rust daemon release 中止已部分送出的前景命令時，`command_aborted_in_flight` WAL META 只寫一筆（原本 op runner 與 drain 回條各寫一筆，與 Python 不一致）。func-test runner：`assert_any` 的副作用白名單改為遞迴檢查 `then`／`else`／`of`，替代分支內的 `wait_cli_until` 限唯讀查詢；新增 `assert_wire_tx_window`，以 op 窗口的 wire `serial_read` 獨立計量 TX 並要求等於該命令 WAL TX 總和，`s21-partial-tx-abort` 改以 wire 計量判定錯誤碼。
- Slice 2.1 sol 補審修正（`sol-backfill/p5-20261028.md`）：session executor 的開埠與 state commit 等待移出 actor 執行緒（開埠或持久化卡住時查詢仍可回覆、release 於 3 s 期限回 `DRAIN_STALLED`）；動態偵測 PROBE fence 註冊 WAL 健康通知；interactive 模式命令 TX 帶 cmd_id 並依命令帳結算部分送出；`alias.set` 同步更新 actor profile；啟動存檔失敗比照 Python traceback 後 rc 1；`serialwrapd --` 比照 argparse rc 2；capture 淘汰以 COM 精確找 owner；gate `judge` 子命令與 `assemble` 共用 expect 建構（含 parity）。
- Rust daemon 修正兩項 Codex sol 增量審查問題：release 持久化改為依 actor 順序同步套用 model delta、工作者只在暫停點後提交當下快照，release 暫停期間完成的 bind 不再被舊 `Released` 列覆寫（重啟不會再成為 RELEASED）；line mode 折行回顯剝除改依原始串流證據（BusyBox 須有 `\r\r\n`、readline 依原始 `" \r"` 標記且標記優先於命令空白），與 Python 主線 842c014 一致，一般 stdout 換行恰好拼出命令時不再被誤刪。
- Rust daemon 的 line mode stdout 承接長命令折行回顯剝除（PR 237 修正後語意）：BusyBox `\r\r\n` 與 readline `" \r"` 折行的命令回顯會被剝除；只接受命令原文加上換行或單一空白的插入（插入點間隔至少 20 字元、自第一行開始並止於行尾），輸出剛好等於命令去空白（`cat file`→`catfile`）等情況不剝。Slice 2.1 黑箱案例依 OD-36～OD-38 修正前置與判準（DF-20／DF-21 逐列標記、METHOD_NOT_FOUND 為 Rust 專屬）。
- Rust daemon line mode 折行回顯剝除改依修正 PR（`fix/wrapped-echo-false-positive`）語意：只接受「命令原文＋終端折行插入字元」，命令字元（含空白）須依序全中，僅可跳過換行或多一個空白，插入點（第一個以首行欄位計、含殘留 prompt）彼此至少相隔 20 字元，首字前不得插入，回顯須從首行開始並止於行尾；插入字元另須有原始串流證據（BusyBox `\r\r\n`／readline `" \r"`），一般 CRLF stdout 不拼接。
- `scripts/rust/cargo_l1_results.py` 的能力測試判定改以 libtest 名稱最後一段比對 `cap_<cap>__`：lib 單元測試帶模組路徑（如 `console_pty::posix::tests::cap_posix_pty__*`）先前不被 `--caps` 執行且 skip_kind 記成 other。
- `event_latency` 量測方法依獨立審閱（Codex gpt-6.1-sol，rejected）修正為 method_revision `2026-10-29.2`：flood 實際負載須驗證（送出失敗、送出端中途停止、速率不足、持續時間不足即證據不足；stop_request 每樣本暖機 `stop_warmup_s`）、host 作廢改看量測期間每秒取樣的峰值且監測缺失判證據不足、有效樣本超限不再被錯誤降級、release 重新 attach 失敗保留已取得耗時；gate 建置前移除舊 artifact、建置失敗即 FAIL，且只在建置成功時以建置當下 sha256 綁定量測來源；判定器讀取 event_latency 證據並核對 artifact／commit／run／工具／契約身分。L1 延遲探針改為逐事件見證數（含 `stopped` 中的排空回條）。`release_request` 上限依 OD-58 改 idle 250／flood 300 ms（0.5.0 前須以同工具重測三輪）。
- sol `c4cfb96..4f8acdf` 修正：(1) Slice 2.1 gate 判定器對鎖中未被任何 section 承擔的 `s21_gate:*` 集合（如 OD-55 的 linux 能力集合 sys_admin／windows_native／interactive_desktop／supervisor_runtime）判 INCOMPLETE 並列名，不得 READY；(2) `wal_s1w` 量測輸出記錄 `env.source_tree_dirty`，gate 匯入要求為 false，可追溯路徑加入 workspace 與 crate `Cargo.toml`；(3) Rust 鎖後 holder 掃描不完整的 WARNING 改印 Python `report.status` 字串（`status=permission`），與 `daemon_logging.yaml` `uart_holder_scan_unknown` 逐字一致。
- Slice 2.1 黑箱 harness：`start_daemon(share_tty_with=…)` 讓第二個 daemon 共用第一個 daemon 的 FakeTarget 與 by-id symlink（不另建、不改寫、stop 時不關閉）；`test_two_daemons_same_tty` 改用之，修正舊寫法蓋掉第一個 daemon 的 `fake-uart0` 致兩個 daemon 實際不是同一 tty 的缺陷。
- WAL rotate 停頓（OD-61 WSL2 實測約 855 ms，Python 基線 132 ms）：根因為 rotate 前 fsync 須寫出整個檔案的髒頁。`sw_pal::wal_fs::posix` 寫入路徑改為每 1 MiB 以 `sync_file_range(SYNC_FILE_RANGE_WRITE)` 啟動非同步回寫（Linux；不等待、不改持久性語意），cloud 同主機 rotate max 由 368～440 ms 降為 65～66 ms（Python 基線 221～360 ms）。
- 修正 Slice 2.1 gate 三個間歇或恆定失敗的測試根因（皆為測試／收集器前提，產品行為不變）：`test_queue_full_backpressure` 改以 RPC 在前景命令執行期間填滿佇列（Python CLI 逐筆送出太慢、佇列永遠到不了上限），再以 CLI 驗證溢位回應；`lock_conformance_suite` 的失效 socket 改為只 bind 不 listen（避免同執行檔平行測試 fork 時複製 listener 使探測誤判仍在執行）；PTY 測試夾具改以 CLOEXEC 建立 fd，能力測試改單執行緒執行（fork 後 exec 前的子行程會暫時持有全部 fd，被 holder 掃描誤判為外部 holder）。`cargo_l1_results.py` 在測試失敗時把 libtest 失敗段轉印到 stderr，並保存完整輸出。
- event_latency 的 drain_receipt 改依擁有者裁決 OD-64 判定：排空回條等待同 epoch 的依賴事件時，只允許先處理「依賴等待前已讀入 mailbox 的同 epoch data」再加 1 筆（排空順序維持與 Python 相同）。測試用延遲探針另記錄依賴等待前已讀入的筆數，新增 release／shutdown 依賴情境的 L1 gate，既有 flood gate 每個事件改為重複 20 輪並補上探針自測；契約補記 OD-65 的 Python 基線數字與 stop_request 外部量測範圍，附入第 2 次獨立審閱紀錄（凍結狀態待編排者核對條件後才改）。
- 依擁有者裁決 OD-67，`test_invalid_regex_rpc_and_arbiter_reject_without_enqueue` 與 `test_classify_pyserial_open_error` 改用明確參數 id（沿用 pytest 9.0.3 的自動 id 形式）：已凍結的 nodeid 全數不變，pytest 9.2 起被改名的過長參數改為兩版本相同的穩定 id，並以 add-only 登記於 Slice 2.1 全套集合。
- Slice 2.1 gate 的能力集合 section 改以收集器 `--caps-only` 只執行能力測試（不再先跑整個 crate 的預設測試），使 `linux_cap_sys_admin` 在具備能力（root）時可依能力列判定；`linux_cap_posix_pty` 比照 `linux_l1` 於 root 時降權為非 root 執行，無法降權即記證據不足。
- Slice 2.1 gate 判定器的「未承擔集合」守門改以（集合, 平台）為粒度，且只計測試類 section；windows section 承擔同名集合或非測試類 section 自行宣告，皆不再使 linux 列被當成已承擔。wal_s1w 匯入證據的可追溯性路徑加入 sw-proto（WAL append 熱路徑的 crc32／JSON 序列化），量測 commit 之後 sw-proto 變更即不採用舊證據。
- Slice 2.1 gate 的 WAL 寫入效能判定改以數值重算延遲門檻後，補回兩個非門檻條件：寫入失敗（`write_failures > 0`）與任一流未跨越 rotate 仍判 FAIL，缺欄判證據不足（避免全數寫入失敗時延遲數字反而更好而誤判 PASS）。匯入證據的可追溯性路徑另納入 sw-pal 的時鐘、`native()` 組裝點與 WalFs／Clock trait。
- 修正 sw-pal 測試的 fd 重用與 fork 時窗競態：`invalid_serial_fd_is_a_poll_wait_error` 改用永不可能被配置的 fd 號（POLLNVAL／EBADF 斷言不變）；實例鎖測試的失效 socket 改為只 bind 不 listen、需「立即重新取得」的權限斷言與並行 spawn 壓力測試改在單執行緒子行程執行。Slice 2.1 gate 的收集器 `--caps` 改由 L1 鎖 selector 推導（與 Slice 2.2 gate 相同的 OD-53 規則），推導不出即證據不足。
- 新增僅限 POSIX `test-fakes` 的 sysenv fork→exec 暫停點與回歸，讓測試可有界確認子行程進入 pre-exec、等待明確放行，並驗證呼叫與子行程正常收尾。
- 接上僅限 POSIX `test-fakes` 的 process_tunnel pre-exec 暫停協定：parent 在 fork 前取得一次性設定，子行程在 setsid 成功後、額外 fd 清理前回報 PID 並有界等待 release。沿用並行 native attach 回歸，確認仍持有非 CLOEXEC PTY slave 的自身子行程不被誤判為外部 holder，且 attach 在 release 前完成；保留 fd 不繼承、stdio／setsid、spawn 錯誤與整群組終止的既有斷言。
- 對齊 OD-69：release／shutdown 回條送出前，先排空讀取器已入列的同 epoch RX，並在回條前完成 capture 與 WAL；逾時仍送回條並記錄證據缺口。holder 重掃改排除 daemon 自身行程樹，避免 fork→exec 窗口內繼承 tty 的子行程被判為外部 holder。新增 `s21_gate:py_parity_76_80` 實際收集集合，修正凍結鎖工具對冒號集合名稱與全平台移除的處理，依 OD-68 移除核准的 Linux 列，並將 event_latency 契約改為 frozen。
- - 在 `test-fakes` 建置下將更新交接掃描限制到隔離測試 socket，保留正式建置的 fail-closed 行為。
- - 讓 update／rollback 共用測試專用 daemon 範圍掃描；正式建置仍檢查完整 daemon 清單。
- 交接回滾時保留凍結期間完成的自動重探結果，解凍後正確回填 session 狀態。
- - 交接凍結期間結算已受理的 bridge、reprobe、force-recover、console 與 capture 事件；傳檔票據延後至 human 回放完成，避免截斷輸入或遺失終態回覆。
- ### Fixed
  
  - 事件引擎：Windows 上第二次寫入同一事件規則或 counter 不再失敗（tmp→正式檔改名由 `os.rename` 改為 `os.replace`，DF-18）。
- Rust daemon 的 event handler 子行程於 exec 前清空 signal mask 並將 SIGPIPE／SIGXFSZ 還原預設（與 Python `subprocess` 子行程一致）：daemon 以 sigwait 阻擋 SIGINT／SIGTERM，先前 handler 的背景 job 繼承被阻擋的 SIGTERM，逾時 `killpg(SIGTERM)` 殺不掉、`fire_timeout` 要等背景行程自然結束才產生。
- 事件規則 schema 的 `int(str)`：超過 4300 位數的數字字串改回 CPython 3.12 位數上限 `ValueError` 訊息（`Exceeds the limit (4300 digits) …`），invalid literal 訊息的 repr 依 `%.200R` 截斷至 200 字元；`sw_proto::pycompat` 新增 `py_int_parse_checked`／`PyIntParseError`（審查 L1）。
- `sw_proto::pyre`：`(?P` 後接非 `<`／`=` 字元時，錯誤訊息依 CPython 3.12 `sre_parse` 帶出下一字元（`unknown extension ?P>`，跳脫取兩字元 `?P\d`）；pattern 於 `(?P` 結束改報 `unexpected end of pattern`，結尾孤立反斜線報 `bad escape (end of pattern)`（審查 L2）。
- `sw_core::recover::RecoverPlan::AwaitDrain` 改為 `DrainBusy`：drain 進行中的 session recover 依 Python 立即回 `SESSION_RECOVERING`＋drain 欄位，不等待 StopOp 回條後 reattach（parity-amendments-2026-10-26 #57）。
- `sw_proto::pyre::redos`：歧義分數改在 `sre_parse` 等價的 SubPattern 項目序列上計算——無 flags 的非捕獲群組先攤平進外層序列，alternation 在攤平後的分支上做共同前綴抽出與 IN 化（字元類別依 `_uniq` 去重）；修正 `(?:(?:a)|b)+`、`(?:(?:ab)|(?:ac))+` 等 Python 接受（score 1）的規則被 Rust 誤拒（sol 補審 #1）。
- `sw_proto::pyre::redos`：歧義分數改為 `u64` 並全面採飽和加乘；巢狀固定 `{2}` 每層倍增，原 `u32` 於 32 層（226 字元）溢位——debug 下 panic、release 下回繞為 0 而放行可疑規則。現與 Python 任意精度判定一致（超大分數封頂 `u64::MAX` 仍判可疑）（sol 補審 #2）。
- P7 雲端審查修正（第 1 輪）：attach 只在 Python 會解析帳密處解析（boot quiet 時不讀 env_file、不多寫 `env_file 不存在` WARNING；既有 bridge 再探不以 `pending_auto_login` 決定 require_login）；login run 部分寫出／結果不明（`Aborted(TxIncomplete)`）改與 Python `TxIncompleteError` 穿出同收斂（`DETACHED`＋`ATTACH_FAILED:TxIncompleteError`），不再標成 `PROMPT_UNAVAILABLE`；`pyre::compile_capturing` 的零寬可選擷取群組（`()?`、`(\b)?`、`()??`…）不再被省略而使 `MatchResult.groups` 序號錯位；event matcher cooldown 以任意精度整數比較，不再因 i128 飽和誤判。
- ### Fixed
  
  - Rust 重構 P7 審查第 9 輪（Opus a0cad06_4221ba2）：session 公開快照的 `capture.line_count／byte_count` 改讀 reader 端即時計數（修前恆為 0）；`session.recover force` 的 10×1 s 輪詢改以 clear 返回（drain 回條或 3 s 逾時）為起點，與 Python `_force_recover` 一致（drain 慢時 `recovered:true` 與 `FORCE_RECOVER_TIMEOUT` 不再互換）；`recover_request` 分支只依 `plan_recover`。
- P7 雲端審查修正（第 2 輪）：login run 的 Python 例外（TX 未完整 `TxIncompleteError`、WAL 不健康 `WalUnavailableError`、`Raised`）依 run 種類收斂——attach `DETACHED`＋`ATTACH_FAILED:<型別>`、手動 attach／recover 再探回 RPC `EXCEPTION`（session 不變）、自動重探 `REPROBE_FAILED:<型別>`、reboot recovery `RECOVERY_ERROR`＋WARNING 並續迴圈；pyre 零寬重複上限 0 的擷取群組永不參與、lookaround 本體的可選重複可載入；console unlock 在 quiet 中起再探／reboot recovery 時 fence 保留 quiet（救援鍵與 self-test 仍擋）；detach 不再清除 boot quiet／READY reconfirm（與 Python 同，DUT reboot 期間重新列舉的 attach 不送 probe），passthrough 重掛才清；SessionCore submit／execute gate 改用 `quiet_gate` 的同一組函式。
- ### Fixed
  
  - Rust 重構 P7 審查第 3 輪：自動重探中遇 quiet arm 不再永久卡住（結果回填為 probe_refused、記 attempt、手動 attach 照常回覆）；reprobe tick 在 probe 被占用時照常排程；pending 中確認失敗累加補 golden；transport stall 計數倒退不再誤判零 RX；USB busid 解析對齊 `realpath(strict=False)`。
- ### Fixed
  
  - Rust 重構 P7 審查第 4 輪：重掛 bridge 時延續的 boot quiet 會依原視窗到期解除 fence（self-test／救援鍵不再被永久擋）；自動重探在 probe 期間 banner 才 arm 時依實際結果收斂（ok → READY）；手動再探例外只回覆發起者、併發請求重新 probe；USB busid 解析完整對齊 `realpath(strict=False)`（懸空 symlink）。
- ### Fixed
  
  - Rust 重構 P7 審查第 5 輪：事件規則 diff 與 `event.tail` 過濾對容器內 NaN 採 Python identity 語意；Windows 上規則檔以文字模式（CRLF）寫出，與 Python 位元組一致；`event.tail` 的 UTF-8 解碼錯誤位置依 8 KiB 分塊計算。
- ### Fixed
  
  - Rust 重構 P7 審查第 6 輪：POSIX 事件 handler 不再經 glibc `execvp` 的 ENOEXEC 後備以 `/bin/sh` 執行無 shebang 檔（與 Python 同回 `[Errno 8] Exec format error`），子程序環境變數依規格順序；dispatcher 關機逾時後才登記的 handler 立即終止；Windows handler pipe 與其他 CreateProcessW 互斥。
- ### Fixed
  
  - Rust 重構 P7 審查第 7 輪：`event.tail` 解碼錯誤位置對齊 CPython 截斷代理對的分塊延後；Windows `fire_completed.exit_code` 與 Python `returncode` 同為不帶號 DWORD。
- ### Fixed
  
  - Rust 重構 P7 審查第 8 輪：同步 P5 審查修正後，登入 TX 例外以 Python 類別名與 `str(exc)` 回報（結果不明為 `TxUnknownError`）；停機「drain 前關閉事件受理」與「handler 逾時 WARNING」補行為回歸。
- ### Fixed
  
  - Rust 重構 P7 審查第 9 輪（Codex sol 補審 p7-20261028）：event handler `timeout_ms` 超大（POSIX > INT_MAX ms、Windows > `threading.TIMEOUT_MAX`）時比照 Python `communicate` 的 OverflowError——子行程照常啟動且不被終止、不 emit、不更新 counter，名額以 RAII 釋放、worker 以 `catch_unwind` 存活（修前 `start + Duration::MAX` panic，worker 與併發名額永久流失）；完成事件寫入 events log 失敗時不推進 counter／cooldown（新增 `Dispatcher::start_fallible`，凍結的 `start` 不變）；interactive open／send 的 TX 不再把事件分類為 `foreground`；首次 `session.log_start` 回應的 `session.capture` 即為本次 capture。
- `sw_core::event_engine::schema`：`rule_id must equal '…'` 錯誤訊息改依 Python f-string 直接嵌入衍生 id（不再 repr 跳脫），名稱尾端換行等字元與 Python 逐字一致（sol 補審 #3）。
- Rust daemon 接上 transport stall 精煉（#150）：既有 bridge 再探、自動 reprobe 與 attach 的 probe 失敗於全程零 RX 且 RX 凍結 ≥ 30 s 時翻轉為 `TRANSPORT_STALL`（detail 帶 host 層復原提示），並一次性寫 stderr WARNING 與 WAL META `transport_stall_suspected`、RX 恢復重臂；先前 `refine_probe_failure` 未接正式路徑，stall 永遠不會被回報。
- 依 SG-P76-S23-REVISION 裁決，凍結工具新增 `--amend --attr-update CASE:FIELD:OLD:NEW:OD-NN`。
  修訂鏈記錄分母屬性快照，寫入與讀取時皆將具名欄位還原成舊值，驗證其指紋等於前一版；
  未列出的欄位變動、案例增刪或順序變動皆拒絕。Slice 2.3 以 OD-34 補記兩筆 `daemon_slice` 延後，
  維持原凍結本體、必要案例及觀測窗口。
- 合併 P6 與 P7 時，為 RX observer 測試補齊 P6 新增的 hub 欄位，保留既有 observer 與 WAL 順序斷言。
  Python session manager 恢復 main 基線的取消語意，避免原命令 TX 完成後的取消連帶撤銷仍存活的 interactive lease。
- - Slice 2.4 覆蓋判定：`--longrun` 改為逐項驗證並匯入長跑證據，有效才解除 `lr-mixed` 的擁有者阻擋；參數化基底展開為宣告的完整參數集合；Cargo 節點只驗 Rust、雙邊黑箱與 Python contract_tests 分別驗證；artifact 雜湊改依平台分組並以 Windows runner `SHA256SUMS` 核對；Rust label 納入 rust-l1 案例的 pytest 檔；補齊 `mcu.patterns`／`mcu.status` 的 P8 映射。
- - Slice 2.4 覆蓋判定：長跑證據的 pinned bundle、CLI 與 daemon 映像須等於本輪候選 bundle（`slice24_exit.sh --candidate-bundle`／Windows runner `bundle/`，經 `contract_coverage.py --record-candidate-bundle` 記錄），且候選 bundle 的 CLI／daemon 等於同輪實際受測 artifact，舊候選的長跑結果不得替新候選解除 `lr-mixed` 阻擋；長跑 candidate／baseline 的檢查列須恰為正式 P2 gate 推導的完整集合（ID 唯一、group 與 `NOT_APPLICABLE_BASELINE` 適用性一致），彙總以正式規則重算；雙邊參數聯集中兩側皆未通過的節點不再漏判。
- - Slice 2.4 覆蓋 plugin 改以具名 plugin 由根 conftest 註冊，記錄 `tests/contract_blackbox` 以外測項的各 phase 結果；受測 artifact 改取根 conftest 清除前的 `ab_env` 快照並與實際受測入口交叉核對；載入時清除覆蓋環境變數，避免巢狀 pytest 把結果併入外層 run。
- SC-32 狀態依編排者裁決（2026-11-08）改回 `APPROVED`：SC／DF 條目一律在該 slice 出口 gate 取得證據後才改為 `IMPLEMENTED`（Slice 2.4 出口 gate 負責）。契約內容與案例對應不變。
- P8（Slice 2.4）Task 1 第 2 輪：`tests/test_slice24_cases.py` 新增 Slice 2.4 凍結後逐案指紋漂移檢查（審查 P8X-0aa7457-1）。`cases.lock.json` 的 `case_attrs` 只含分母屬性，2.4 必要案例的 `evidence`／`contract`／`source_ref` 在凍結後被改動且 revision 依 OD-76 前進時，原有守門全數維持綠燈；現以有效凍結指紋（套用修訂鏈後）逐案重算比對，凍結後要改必要案例須先取得擁有者逐名 OD，再以 `freeze_slice_cases.py --amend --fingerprint-update` 追加修訂。
- - OD-94：長跑時數門檻由 48 h 調為每平台 24 h；Slice 2.4 不再匯入或消費長跑證據，`lr-mixed` 固定 `BLOCKED-OWNER`，RC 後另以 `realhw/acceptance/gate.py` 產生並封存綁定 RC bundle 身分的 `release-gate.json`。更新出口報告，列出共用 Windows L1 實際狀態、OD-91 MCU 模擬 A/B 與 OD-96 COM6 smoke 基準及差異、六個 coverage-map-only 案例和八個 dev-hook 測試的 CLI／daemon 證據層級；正式 Slice 2.4 不帶 `--windows-run`，BO #5 保持阻擋。
- P8（Slice 2.4）Task 14 審查 P8X-ee2b64c-1：Rust daemon 的 `command.submit` admission ticket 改在 `CommandRegistry::admit` 的命令驗證之後、入列之前取得（對齊 Python `CommandArbiter.submit()`；`command.submit` 不在 RPC 分派前的 admission 清單）。交接排空窗口或 shutdown 凍結期間，selector 查無、缺 selector、非法 completion regex、`expect_reboot` 型別錯誤、`CMD_TOO_LONG`、`CMD_CONTAINS_NEWLINE` 與 session 狀態閘門（`SESSION_RECOVERING`／`FLASHING_BUSY`／`SESSION_NOT_READY`）照 Python 回原錯誤碼，只有通過全部驗證者才回 `FLUSHED_BY_SHUTDOWN`＋`reason:"handoff_frozen"`；human console 行仍不取 ticket。
- - 交接凍結嘗試期間以有界 FIFO 暫存背景事件；TX fence 撤銷後依序重播，凍結成立後丟棄，避免舊重探結果覆寫較新的 boot 取消。
- P8（Slice 2.4）Task 14：更新／回滾守衛對 Rust daemon 的驗證與補強（SC-23）。CLI `safety_check` 的 daemon 健康判定改為三態：連線被拒或端點不存在且無 `serialwrapd` 行程才視為不存在並放行；`health.ping` 逾時、壞回應、其他連線失敗或行程存在但 RPC 不通一律視為健康不明並拒絕（`TIMEOUT`／`INVALID_RESPONSE`／`SOCKET_ERROR`／`DEVICE_STILL_HELD`，detail 帶 `health:"unknown"` 與 `reason`），`--force` 不影響。Rust daemon 新增共同 admission 邊界 `AdmissionGate` 並承接 `daemon.handoff_stop`：busy 判定、凍結新操作與發 token 原子完成，忙碌回 `FLASHING_BUSY`／`SESSION_BUSY`＋`busy[].ops`、不凍結不停止；成立後凍結背景來源與既有 bridge 的新 TX（TX fence 逾時回 `SESSION_BUSY`＋`tx.in_flight` 並只撤銷本次凍結），保留 3 秒排空窗口（有副作用請求回 `FLUSHED_BY_SHUTDOWN`＋`reason:"handoff_frozen"`），窗口結束才進入有序停止；flash sync-probe 寫第一個 byte 前先取 admission ticket。
- `windows-task` 監管下的 `serialwrap service stop`／`service restart`／routed `daemon stop` 一律經 P4 `graceful_stop`：`/Change /DISABLE` → RPC `daemon.stop` → 等待 daemon 結束（≤10 s）→ 只有等待逾時，或 `daemon.stop` 連不上且排程工作查詢仍為 Running 時才 `schtasks /End` → `/Change /ENABLE`（restart 在 `/Run` 前才重新啟用）。daemon 已正常結束時不再執行 `/End`，也不查詢工作狀態；RPC 連不上且工作已停止時不 `/End`、回報成功；RPC 連不上且工作狀態查不到時不 `/End`，以 `INTERNAL_ERROR` 回報（仍還原啟用），不再誤報健康的停止。輸出形狀不變。
- 修正一般開埠共用保管帳本閘門、Reaper shutdown 排空、W6 rematerialize 回收身分重鍵，以及 release RPC 進入時起算的絕對期限。
- P8X-fixdl：dispatcher stop 的 deadline 等待改用注入的單調時鐘，並以 `FakeClock` 確認 deadline 前不返回、期限到達後觸發 handler abort；保留 abort 後 100 ms 回收寬限與既有回報語意。停機測試不再以牆鐘排程延遲作 judge。
- P8（Slice 2.4）Task 12 停止序測試修正：`sigterm_graceful_exit_0_and_flushes_queue` 在 daemon_process 全集並行負載下，socket bind 時 COM0 仍在 `ATTACHING`，前景命令被拒為 `SESSION_NOT_READY`，第一筆排隊命令因此成為執行中的前景命令而不被 `FLUSHED_BY_SHUTDOWN` 沖刷。測試改為等 COM0 `READY`、前景命令進入 `running` 後才排隊，並於停機前確認排隊命令仍為 `accepted`；停止序產品行為不變。test-fakes 的 `SessionManager::spawned_worker_count` 改為只計 spawn 成功的 attach worker。
- P8X-t4fix：修正 `file.push` 的 prompt 逾時後清理 TX 遭拒時，不再回傳 Python 基線未提供的 chunk 進度欄位；正常 chunk 逾時仍保留進度。
- Stage 2 gate 正式執行前拒絕髒工作樹並列出變更；前置檢查／建置失敗會在 run log 保留原因並使用專用結束碼。P7 預設報告改寫入 `target/p7-gate/<run_id>/`，避免污染文件目錄。
- 對齊 Windows Stage 2 與 Linux release bundle 的 daemon 測試鉤子檢查：只逐名允許四個測試鉤子，CLI 與其他測試鉤子仍拒絕；以 NUL 結尾的 Rust CStr 保留執行檔 hook 名邊界，不放寬相鄰字串或同前綴變數；系統設定路徑覆寫在非隔離 daemon 中忽略。
- Bridge ST-05 改以有界等待 `dut_stdout_eof` META 作為同步點，再驗證後續 TX；逾時仍判 FAIL，未調整 ST-12 或資格判準。
- Slice 2.4 共用證據以候選 release bundle 身分標記逐案 Cargo 與 S24 結果，並在 S24 A/B 前後核對 bundle；候選檢查失敗時保留 `EVIDENCE_MISSING` 並繼續 Windows L1 匯入。先前 Slice 2.3 的案例改以 release daemon SHA 對齊本輪候選，同時在出口報告說明 2.3 debug 與 2.4 release 的差異。
- Slice 2.4 覆蓋 plugin 將 pytest `unittest.subTest` 對同一 nodeid／phase 發出的多份報告彙整為單列，並保留其中最差結果；判定端對結果檔真實重複列的 R5-F3 不完整規則不變。
- P7 共用模式下，Windows L1 匯入被拒時改記為證據不完整，不再冒充主機缺少 Windows 能力；文件補充共用證據目錄不可搬動及 Slice 2.2 `win_test` 共用匯入方式。
- P7 gate 納入 Windows Stage 2 Rust daemon 的 `ev-01-spawn-handler` 原生結果；缺少證據、候選 HEAD／bundle SHA-256 不符或結果未達 `PASS`＋`gate_eligible` 一律不通過，缺證據標為 `INCOMPLETE`。bundle 身分檢查亦拒絕含禁用測試鉤子的執行檔。`win-func-test.sh` 支援 Stage 2 bundle 與只跑一次指定案例。
- 依 OD-103 將 interactive 模式的 `SESSION_BUSY` 納入長跑預期拒絕；line 與 background 模式仍計為錯誤，並保留 `SESSION_INTERACTIVE_BUSY` 的既有計數規則。
- 修正 WSL PTY 橋接在 TCP 連線中斷後無法以同一個 PTY 重連的問題。
- - Slice 2.1 正式執行改將斷路器快照寫入 run 目錄，判定合併讀取已提交與本次待提交快照；新增四個 slice gate 完成後的快照收尾命令，並在正式執行前拒絕不乾淨的工作樹。
- Slice 2.1 將 POSIX PTY 能力列改由完整 workspace 的獨立收集段承擔，確保 sw-daemon 必要列納入 L1 判定；dry-run 也記錄 py_parity_76_80。
- Slice 2.1 與 Slice 2.2 在缺少 bridge 自測報告時會先核對共用證據，否則自動產生 POSIX PTY 自測報告並記錄路徑；Slice 2.1 在 WSL2 缺少 Python WAL 基線時，會於同一檔案系統自動量測並交由既有 judge 配對。Slice 2.2 拒收共用證據時明確輸出 `EVIDENCE_MISSING`，不變更原有資格判定。
- Slice 2.1 的 sys_admin Docker 收集器會在執行 L1 前核對容器可見的 Git HEAD 與乾淨狀態，並保留 provenance 預檢結果。
- Slice 2.1 的 sys_admin Docker 收集器以唯讀掛載 linked worktree 的 Git metadata，讓容器內保留真實 HEAD 與乾淨工作樹 provenance。
- Slice 2.1 的 sys_admin 能力段新增可丟棄 Ubuntu 24.04 root 容器收集與嚴格證據匯入，保留 HEAD、鎖 selector 與 CAP_SYS_ADMIN 探測驗證。
- 修正 Slice 2.2 gate driver：自動執行鎖定計畫中的 PTY conformance 與共用 Stage 2 release artifact 黑箱，並從共用 manifest 匯入 `win_test`。報告與日誌記錄受測 CLI／daemon 摘要及實際 bundle 來源；Rust L1.5 使用共用 release CLI，非共用正式執行明確拒絕。
- - 修正 Slice 2.2 L1.5 參照收集與執行環境：納入 parity 列、缺少 daemon 時保留為 unchecked、Rust 輪綁定共用 release CLI，並加入逾時、逐輪報告目錄及 target/ 輸出限制。
- 補齊 Slice 2.1 parity 回歸節點：Rust 序列埠 backend 環境變數診斷、系統設定檔路徑覆寫、Unknown TX WAL 確認前綴、watcher 未確認 Delta 重送，以及跨 devpts holder 判定；修正相關執行路徑，並以 ServiceRig 驗證 watcher 熱插更新可由 RPC 觀察。
- 修正兩支逐項 Cargo 測試的行程隔離與時序同步：PTY holder 改用呼叫者行程樹外的獨立 session；RPC bind 逾時案例等待晚到提交完成後再重試，保留 holder PID、未知狀態及拔插後開埠等原有斷言。
- Stage 2 bundle 測試鉤子檢查器只在已知 CLI 與 daemon 執行檔中放行共用系統設定 parity 鉤子，避免未知執行檔藉同一白名單通過驗證。
- Stage 2 bundle 驗證器依 Python parity 規則放行 CLI 與 daemon 共用的 `SERIALWRAP_TEST_SYSTEM_CONFIG_PATH`，其餘三個 daemon 專用鉤子仍只允許出現在 daemon。CLI 與 daemon 共用的系統設定路徑讀取處都改用 NUL 結尾 C 字串保存，讓二進位掃描仍以完整 token 精確比對；未知鉤子與 `SW_TEST_UPDATE_*` 繼續拒絕。
- 修正 OD-101 第 9 項的 Windows parity argv 正規化與凍結集合登記；正式版 promote 驗證 RC 祖先及允許差異，同版最新 RC 驗證失敗時 fail-closed。補強 RC 封裝的四 gate 同 HEAD 證據、正式版 bundle 說明轉換與 Windows workflow_dispatch 資產防覆寫，並明確指定升級驗證 bundle 為 Stage 2。
- 修正候選版 Windows 原生證據工具的兩個缺陷：`scripts/rust/win-func-test.sh` 寫 ev-01 meta 的命令行尾誤寫成雙反斜線而被截斷（ev-01 的 meta 永遠寫不出），並新增全 repo 掃描測試防止同類錯誤；`scripts/stage0/win-pytest.sh` 的 staging 複製改由 `lib-stage-copy.sh` 處理，symlink 寫成「內容＝連結目標」的一般檔並明確設定 `core.symlinks=false`，Windows 原生 pytest 證據（F-S19）的 provenance 才會是 clean。
  
  另修 `gate_shared_evidence.py` 的 `init_manifest`：候選版實跑時 `gate_shared.sh` 先寫 `RUN_DIR/logs/gate-prereqs.log` 才初始化 manifest，舊檢查把整個目錄拒收；現在只額外接受這一個前置 log（`logs/` 內別無他物、一般檔），其他內容仍拒絕。
- 依 OD-101 最後一次增量審查修正：OD-105 分類表的 DF-20 案例承擔改為 `s24_ab`（原寫的 `s21_gate:blackbox_rust` 會以 `deferred_rust_s21` skip 它），OD-72 測試同步改查新承擔並拒絕列入 blackbox_rust 必要列（OD101F-01）；slice21 judge 對 `py_parity_windows` 報告 argv 的型別錯誤記為證據缺失，不再以例外中止（OD101F-07）。
- Rust `device.attach` 遇到 Held／AccessDenied 開埠失敗時，依 Python `attach_device` 回覆鍵序並省略 `session`；force 仍拒絕已識別的外部 holder，維持 RELEASED 且不新增 UART TX。
  實際開埠 NotFound 回覆 Python 的 `DEVICE_NOT_PRESENT` 鍵序；一般 RELEASED session 在 OSError 後若 unreleased 落盤失敗，維持 DETACHED 並清除 released provenance；reboot recovery 已有 bridge 時，`device.attach` 冪等回覆 `already_attached`。
  Rust `session.bind` 由 actor 原子保存新 binding 並清除舊 RELEASED 列，逾時後 actor 完成仍可落盤；parked handle 關閉期間的重插快照不再被舊拔除事件覆蓋。
  Gate 前置腳本會為候選版建置獨立 no-fakes CLI 與 Stage 2 handoff bundles；slice 2.1、2.3、2.4 共用主機預檢，Windows 與 slice 2.2 證據依候選 HEAD 綁定。
- 更新 Rust 已交付切片標記至 2.4，使範圍黑箱依實際交付狀態判定 `daemon.handoff_stop`。
- Windows com0com console 改以有界背景 writer 完成 overlapped 寫入並喚醒 hub；serial 與 TCP 同時 ready 時，mux 以零 timeout 合併 socket 事件。bridge 重新 attach 時，只重開 hub 已實際關閉的 serial console。
- - 對齊 Python 的 `session.attach` 在途分流：一般開埠中回覆 `ok` 並沿用現有作業；裝置離線回 `DEVICE_NOT_FOUND`；release 在途與 `RELEASED` 維持各自回應。無 bridge 的 release 收尾清除 `drain_stalled`，bind 等待逾時遇 `RELEASED` 也轉為 `RECOVERING`。
- 保管開埠進行中呼叫 `session.clear` 時，裝置在線即回覆 ATTACHING／`last_error=null` 並清零 reprobe；開埠工作結束後，僅在保管 handle 回報 `closed:true` 時交由 manager 重解析並重試一次，`closed:false` 維持 by_id 關閉未確認封鎖。
- - 對齊 Python 的自動重探 human 活躍判定；超大 timeout 轉為飽和 Duration，避免 OpRunner 與登入流程 panic；background reboot 不建立 capture，`command.result_tail` 維持 Python 的執行中 fallback。
- Rust daemon 停機 gate 立即凍結 session 與偵測 PROBE 的 TX，並由 actor 沖刷尚未啟動的命令為 `FLUSHED_BY_SHUTDOWN`；已在執行的前景命令仍可收尾，watcher 與 flash endpoint 停止期間不再啟動新命令或送出 TX。
- 補上 sticky 重指在 pre-take／post-take 取消窗口的關閉終態與零重開回歸，並確認有效 sticky 重指於舊路徑 close receipt 後只開新路徑一次。
- 修正七項 gate 前獨立審查 Medium：ConsoleHub 的 com0com 開埠命令綁定 close-all 世代；S2/P7 前置流程分開驗證 L1.5 Python 與 Rust daemon artifact、合併先前切片 verdict 時保留最差結果、MCU parity 缺少 observation 時 fail closed、slice24 gate prereq 失敗即記錄並終止，以及 gate build 明確使用本輪 artifact 目錄。另將 `coverage_map.yaml` 中錯誤碼映射改為實際觸發與斷言的節點，並為 `daemon_stop_during_force_recover_with_client_gone` 的假 DUT 加入可控暫停，避免過快回覆掩蓋 client disconnect 順序。
- S2 L1.5 依 artifact 實際身分、候選路徑、成功建置狀態與建置 SHA 核對 daemon；斷線 recover 測試恢復立即 prompt 情境並等待 handler 結算。
- Windows 序列讀取依 Python pyserial 語意合併首 byte 與當下佇列資料；Stage 2 doctor、manifest 尋找、多開狀態與 MCU 兩輪 parity 工具同步對齊。
- 修正 Windows 原生測試的資料 staging、ProfileFs 路徑風格、RPC 路徑 JSON 編碼及平台換行／路徑期望值；Linux 原有斷言維持不變。
- 對齊 Windows 本機檔案錯誤與 Python OSError、提高原生時鐘精度，並讓 Windows 時序替身與 com0com 測試在清理殘留資料時維持既有虛擬時間和案例斷言。
- 依 OD-72 恢復 Linux slice21 凍結集合的案例歸屬，保留既有 startup 與 background reboot 案例；DF-27 黑箱改為等待精確的 Python timeout 錯誤，再核對 DETACHED 狀態；release 黑箱固定 FakeTarget 回應時序，避免舊回應在重新 attach 後抵達。
- 依 OD-93 新增四個 Slice gate 共用 evidence manifest，綁定候選 HEAD、乾淨工作樹、debug/release artifact 與鎖定 selector；共用段拒收時保留 EVIDENCE_MISSING 且不重跑，測試失敗維持 FAIL。Windows L1 以既有 l1_judge 核對凍結 nodeid 集合與執行結果。補上 P7 與 Slice 2.4 dry-run，並匯入編排者提供的 Windows 原生集合。
- Windows loopback TCP connect timeout 時，補查同使用者的 serialwrapd 行程並回報其 PID；掃描沒有行程證據時仍以 TIMEOUT fail-closed。
- - 依編排者 2026-11-16 裁決修復合併 gpz 第 16～22 項後的兩支紅燈：
    - 恢復 `tests/test_rust_cfg_boundary.py` 中 `test_detects_forbidden` 的 `src-` 變體，並依裁決核准自 `p7_gate` 與 `s21_gate` 移除 `tests-` 變體。
    - 修正 `scripts/rust/s22_gate.sh` 的 `--dry-run` 行為，在列出計畫後仍產出 `s22-gate.json`。
- - `gate_shared.sh` 在建置與 Cargo L1 前執行共用 gate 前置檢查；失敗時記錄結果並停止後續工作。
- - 共用 gate 證據與匯入副本改用 `serialwrap`／`serialwrapd` 檔名，讓行程身分偵測可辨識 gate 啟動的 daemon。
- Windows 原生 daemon 測試的隔離環境預設只允許 COM250，並補上健康狀態與零動態 session 的行程層回歸驗證。
- 取消延遲量測（`scripts/rust/event_latency_measure.py` 的 `_sample_cancel()`）現在等被取消命令的 worker 收尾後才結束樣本：取消成功、命令記錄已有 `done_at` 之後，還要在同一份 `session.get_state` 快照看到 READY 且 `foreground_busy` 為 false。Python 與 Rust 都在取消回覆前寫入 `done_at`，原本的等待迴圈第一次輪詢就會結束；實測 Python 200／200、Rust 32／200 筆在 worker 仍忙時結束樣本，下一筆的 accepted 等待因此算進前一筆的收尾時間。收尾等待沿用原有的 15 秒期限，超過就記錯；狀態 RPC 失敗、缺 `foreground_busy` 欄位或 session 不在 READY 都不算收尾。計時區間（`command.cancel` 從 RPC 送出到回應）、10 秒 accepted 等待、樣本數與判準都沒有變更。
- - 修正序列埠後端警告測試依平台選擇非原生後端，保留恰好一行警告與 daemon 正常回應的檢查。
- Docker 升級驗證改以 `/proc/<pid>/exe` 的實際執行檔路徑確認 Stage 2 daemon 來自候選 bundle；權限不足時以 `swtest` 身分重讀，並將 argv 結尾 NUL 正確解析。
- 修正 slice21 與 P7 gate 匯入 Windows L1 證據時的 Bash 變數展開順序，並新增掃描測試，防止同一宣告敘述引用較早宣告的變數。
- 修正 flash 偵測測試 rig 的完成條件：等待 probe 終止事件由 session actor 套用、flash mode 回到 Off，且 flash-critical 標記清除。
- 黑箱 L1.5 Python 基線 daemon 前置失敗時，將 session、daemon／bridge 診斷、PTY symlink 與世代、prompt 前置狀態及同路徑開埠 errno 附入失敗訊息，便於定位 attach 失敗根因。
- 修正 `event_dispatcher` 測試在完成事件送出後立即讀取 counter 的競態。測試改以有時限的 `fires` 與 `last_fire_ts` 條件同步，並在 stop 前確認 worker 已完成計數寫入。
- 清除整合線重複的 console 事件分支、未使用 import 與無呼叫端的 P7 骨架函式／Slice 2.1 巨集；保留骨架測試引用的 `SelfTestFinal` 型別。安全黑箱測試維持填滿佇列期間的 RX 活動，force-spawn 互斥測試先確認第一個 daemon 持有測試 PTY，再啟動第二個；既有斷言不變。
- Slice 2.1 審查修正（P5 雲端雙審 p5-cloud／p6-cloud／p7-cloud 指向 P5 的發現）：holder 測試不再依賴主機 `/dev/pts/9` 且缺 proc 根目錄對齊 Python 回 `permission`；multi_open 的 serialwrapd tty 持有者改以 inode 身分（`same_tty`）判定並移植 `TestDetectMultiOpenNamespace` 3 案；其餘修正見 `docs/rust-refactor/reviews/p5-fix-responses.md`。
- Slice 2.1 第三輪審查修正：sw-daemon 行程測試的 `wait_ready` 逾時改為輸出 `last_error` 與假 DUT PTY 的外部持有者、自行 spawn 的子行程以守衛於 panic 時回收（F91／F111：外部行程搶開測試 PTY 時 daemon 依 #82 正確拒開，原本只剩狀態名且孤兒子行程會卡住 `cargo test`）。其餘處理見 `docs/rust-refactor/reviews/p5-fix-responses.md` 第三輪段。
  
  state.json 含孤立 surrogate（surrogatepass 位元組或 `\uXXXX` 跳脫）時，Rust daemon 比照 Python 載入成功、於啟動存檔重現 `UnicodeEncodeError`（rc 1、原檔不動、不產生 `.corrupt`、不 attach），不再改名損毀備份並丟掉 RELEASED；UTF-16／32 解碼錯誤訊息位置含 BOM。release 存檔前暫停點的 OSError 與 state.json 提交失敗的 RPC `EXCEPTION` message 改為 Python `str(OSError)` 形式。Slice 2.1 出口 gate：`case_uptake` 依承接率斷路器判定（tripped／OD-02 → FAIL、證據不足 → EVIDENCE_MISSING）、非測試 section 須明確帶判定、OWNER-DECISION-PENDING 列須對應登記的裁決項、L1.5 缺合格 bridge 自測報告時記為證據缺失。
  
  L1.5：func-test expect 新增 `list_contains`；`s21-reboot-minimal-guard` 依 #162 等待再確認後才送命令；exclusive-conflict 情境斷言 `DEVICE_STILL_HELD.pids` 含外部行程。gate 新增 `--evidence-run`（凍結檢查未過仍收集證據、判定恆 INCOMPLETE），L1.5 仍有待裁決缺口時 `l15_ab` 不計 PASS。
  
  測試支援：sw-daemon 測試經 `tests/common/mod.rs::data_root()` 定位 FakeTarget 與 repo 檔（不再依賴 cwd，使 `cargo_l1_results.py` 收集結果正確）；gate 的 Rust 黑箱改帶 Rust CLI。
- Rust POSIX 序列埠對齊 Python：holder 同一 tty 改以 (st_dev, st_ino) 判定（僅非 devpts 字元裝置允許 rdev 別名），目標 tty 無法 stat 時回 holder_unknown；open 只有 ENOENT／EBUSY 分類，EACCES／EPERM／ENODEV／ENXIO 原樣為 OSError；flock EACCES 視為被占用（parity-amendments-2026-10-26 #62／#63／#64）。
- Rust SessionManager 動態偵測的 PROBE `\n` 改經 TxWriter／Fence 送出（單一寫入者、TX WAL 由 TxWriter 寫一筆），不再直接寫 OS；PROBE 與正式 bridge 仍共用同一預開 handle。
- Rust WAL health 補齊 Python 的 OD-19 三鍵（rotate_retry、rotate_deferred、deferred_delete_pending，位於 recreated_count 之後，共 14 鍵）；暫時性輪替失敗（EACCES／EBUSY）計入 rotate_retry（parity-amendments-2026-10-26 #61）。
- Rust daemon 的 `session.console_attach` 在內部請求逾時（actor 未及回覆）後，core 才處理到的遲到 attach 改以 detach 語意撤回：除移除沒有 fd 的 console 外，一併關閉它開出的 human lease（ERR-7.5-b），避免留下幽靈 `human:<client_id>` lease 使之後 attach 的 console 取不到 `interactive_session_id` 與 raw ownership；預建 PTY 照舊隨 RPC handler 丟棄、不洩漏 fd。Python daemon 的 attach 為同步呼叫、無此逾時出口，行為不受影響。
- Rust daemon：`session.interactive_open` 的 ATTACHED 救援分支改以現行 bridge 的 IoWorker 快照判定 worker 健康（running／serial_alive 任一為假回 `SESSION_NOT_READY`、零 TX），與 Python `bridge.snapshot()` 一致；先前正式路徑未注入健康探針而恆視為健康。
- `scripts/rust/compare_test_baseline.py` 將基線非 `ignored`（如 `FAILED`）而待測變成 `ignored` 的測試視為縮減（`REDUCED`，exit 1），不再當成「狀態變化」放行；核准的平台排除須以 `--allow-ignored '<binary>::<測試名>'` 逐名記錄（sol 補審 P6 #5）。
- console reaper 的 `held_slave_paths()` 改以 `(st_dev, st_ino)` 身分判定同一 tty（新增可共用的 `sw_pal::tty_identity::same_tty`，與 Python #R2 `serial_port.same_tty` 同一判準；devpts 不以 rdev 判定、非 devpts 字元裝置允許 rdev 相等別名），他 mount namespace 同名 `/dev/pts/N` 不再被誤計為外部 peer（parity-amendments #40／#64）。
- P6 console conformance 的 D-01（console PTY 不建 symlink）斷言改為掃描 PAL 實際可能落 symlink 的目錄（`SERIALWRAP_RUN_DIR`、`XDG_RUNTIME_DIR`、temp、cwd、`/dev`）並比對 `create_pty` 前後快照；舊斷言只掃測試自建的空目錄而恆真。新增 `testutil::{d01_scan_dirs, symlink_snapshot, new_symlinks_to}` 與植入違規的自我檢查案。
- Rust daemon 依 DF-20 範圍（OD-37，rulings/p6.md）：受理的 `session recover`（READY／ATTACHED 或 `--force`）與觸發 boot quiet 的 U-Boot banner（重新開機）使既有 agent interactive lease 失效；之後以舊 `interactive_id` 呼叫 `session interactive-send` 回 `INTERACTIVE_NOT_FOUND` 且不送任何 bytes（release→重新 attach 既有行為不變）。仍掛著的 human console lease 不受影響。Python 0.4.0 現行照送，依 OD-37 不改。DF-20 登記文字同步涵蓋三種情境，新增 conditional 案例 `df20-recover-reboot-stale-interactive-id`。
- Slice 2.2 出口判定 `scripts/rust/s22_gate_check.py`：對照表測試的「恰一列 passed」改逐份報告（集合×平台）計算。`s22_gate:console_conformance_pty` 的 selector 會執行整個 `console_conformance` 測試執行檔，其非 cap 測試同時出現在 `s22_gate:cargo_workspace` 報告，先前以平台合計兩列而誤判證據不足；單一報告內重複仍判證據不足，任一列 failed 仍判 FAIL。
- P6 新增的 Rust 測試以 `regen_lock.py --l1-add-only` 登記進 L1 凍結分母：`s22_gate:cargo_workspace`（linux，141 筆）與 `s22_gate:console_conformance_pty`（linux，7 筆 `cap_posix_pty__*`）；新增 `tests/test_s22_l1_lock_rust.py` 靜態掃描 P6 Rust 測試檔，未登記即紅。Windows 集合待原生收集（LOCAL-WINDOWS-TODO，sol 補審 P6 #1）。
- human console line mode 判定（`human_console_mode`）的 basename 改依 PAL 路徑風格（`PalPathFlavor`）取 `posixpath`／`ntpath` 語意，Windows 上 `'C:\bin\vim' file`、`'C:vim' file` 與 Python 一致判為 `interactive`；新增 `contracts/golden/human_console_mode.windows.tsv`（Python oracle 以 `ntpath` 取代 `os.path`，sol 補審 P6 #2）。
- `crates/sw-core/tests/lease_selftest.rs` 讀 golden 改經 `tests/common::repo_path`，不再直接使用 `CARGO_MANIFEST_DIR`，使合併 P5 T10～T14 後 `scripts/rust/check_cfg_boundary.py` 的 `test-data-path` 規則恢復 exit 0（測試斷言不變）。
- 凍結修訂鏈新增「指紋更新」修訂（OD-52）：`scripts/rust/freeze_slice_cases.py --amend --fingerprint-update <case>:<OD-NN> --source-commit <sha> --field <欄位>` 只追加修訂紀錄、不改凍結本體與分母，逐案記錄舊／新指紋、欄位、來源 commit 與 OD，舊指紋須等於前一版有效指紋；`load_effective_freeze()` 回傳套用後的 `case_fingerprints`。`slice_2.1`、`slice_2.2` 修訂鏈各追加一筆，涵蓋主線 `dbbc1f7` 對 `l15-release-inflight.windows_gap_reason` 的變更。
- Slice 2.2 出口判定依 rulings/p6.md「OD-53 selector 記錄 caps」：不改 L1 鎖 schema，`s22_gate_check.py` 由現有 selector 推導收集器 `cargo_l1_results.py --caps`（test-binary 參數恰為 `--ignored cap_<cap>__` → `--caps <cap>`）；推導不出的集合（如 `--include-ignored`）記 EVIDENCE_MISSING，其 passed 列不充當逐案證據、failed 列仍判 FAIL。各集合輸出推導的 `caps` 與收集命令，`--plan` 只依鎖印出前置收集命令。
- L1 鎖 `#[ignore]` 列稽核依 OD-53 只豁免 selector 以 `--ignored cap_<cap>__` 明確執行 ignored 能力測試的集合（如 `s22_gate:console_conformance_pty`，重現命令為 `cargo_l1_results.py --caps posix_pty`），且只豁免符合該 cap 前綴的列；其他集合仍禁止。Slice 2.2 出口判定依 OD-54：跨集合皆 passed、無 failed 判 PASS，但任一份報告內部重複仍判證據不足，不再被其他報告的單列 passed 遮蔽（sol P6-c6ddda1-1）。
- Slice 2.2 對照表依 rulings/p6.md 處理 #108／#185：#108 的 file 傳輸部分改列 P8，Windows TCP `attach_console` 不開 lease 改為 BLOCKED-OWNER（`slice22-owner-runbook.md` 新增 #108 節，LOCAL-WINDOWS-TODO）；#185 流程項以新增的 `docs/rust-refactor/slice22-exit-report.md` §#185（T0 `ae33e28` 紅燈紀錄與終態綠燈）為證據。`s22_gate_check.py` 新增 `PROCESS-EVIDENCE` 狀態，只限逐名核准的承接編號（#185），且只依報告段落內的 `json process-evidence` 結構化區塊判定（紅燈須為核准 commit 的非零退出與失敗清單，綠燈須為同一命令的零失敗成功退出），否則證據不足。
- Rust daemon console 依 1:1 稽核修正（parity-amendments-2026-10-26）：第二 console 行超過 16385 bytes 的溢位 WARNING 改在第 16386 個 byte 到達當下寫出、同一段兩行溢位寫兩筆（與 Python 相同，#177）。
  出向 ring 在保護已部分寫出的 front 而丟掉剛推入的新項時改回報 `DroppedNewest`，不再誤報 `DroppedOldest`（#178）。
- 補 07 Task 10 `attach_interactive_owner_false_during_replay_hold` 的 daemon 級回歸：回放 hold 期間（前景已清、無 lease）attach 的第二個 console 回 `interactive_owner:false` 並開 lease（owner pending），回放結算後前景空閒、按鍵恰寫出一次（可達前置改由 owner console 的 human lease 在前景命令期間關閉）。
- Slice 2.2 human console 對齊 Python 基線（p6-cloud 雙審 ac46a0e..1f1fa67）：被撤銷回放結算後的延後回放只在前景空閒、admission 開且未 suspend 時送出，不再混進新前景命令；console 斷線、backlog 溢位、detach／prune 刪除的回放一併結算 replay hold，佇列不再永久卡住；reboot 寫入後 arm quiet 時再做一次 `input_epoch` 失效（Python `arm_boot_quiet` → `invalidate_deferred("boot_quiet")`）；interactive 模式先關 admission 再開 lease，第二個 console 不再搶走 raw owner，空命令補成對 begin／finish；line editor（`SubmitOrigin::HumanConsole`）命令逾時改開 human lease 回 `PROMOTE_HUMAN_INTERACTIVE`，不送 CTRL-C／CTRL-D；drain Phase 1 時在途的 human TX 晚到結算仍結算 TX 帳本。
- Slice 2.2 interactive lease 與 console 對齊 Python（p6-cloud 雙審 1f1fa67..4f710c3）：`interactive_open` 的 refresh 若惰性結束過期 lease 並排出 human 回放，本次回 `SESSION_BUSY`（tick 還原期間回 `SESSION_INTERACTIVE_BUSY`），不再撤銷剛排出的回放後立即 soft preempt；ATTACHED 救援只在確定開 lease 時撤銷回放授權；tick 還原結算前提交的 interactive 模式命令以 `SESSION_INTERACTIVE_BUSY` 結束；ConsoleHub 每次掃描時 core 依 Python `reap_stale_consoles` 回收無外部持有者、逾 2 s 的非 owner PTY console（primary 轉給下一個）。
  ConsoleHub 在 pending 已滿（64）時不再以 level-triggered poll 空轉，改以 10 ms 逾時重試；週期 peer scan 在 pending 中合併為最新一筆、已滿時略過，pending 維持有界（D-17(1)、D-18）。
- Rust daemon：並行的 `session.self_test` probe 各自保存並配對自己的 human suspend／resume（READY `session.recover` 完成不再解除另一個 probe 的 suspend），重疊 self-test 不再讓 human 按鍵永久停在 deferred；停在回放 hold 的命令被 `command.cancel` 後，回放結算或 drain 會結算在途指標，不再永久占用一格佇列額度（`SESSION_QUEUE_FULL` 提前一格）。
- Rust daemon 修正兩個 human console／interactive lease 的順序缺陷（Codex sol 補審 p6-20261028）：命令出列時若 refresh 惰性結束已過期的 agent lease 並排出 human 回放，命令改為等回放上 UART 並結算後才送出（UART 順序 Q → B，與 Python `execute_command` 先同步 `post.execute()` 一致；reboot 命令不再讓該回放失效遺失），期間遇 drain 則該命令以未送出終結；`device.release` 一律通知 ConsoleHub 關閉全部連線並遞增 close 世代，hub 在 close-all 之前 accept、事件晚於 release 到達的 TCP／com0com 連線不再復活為已關閉的 console 或幽靈 raw owner（core 拒收並要求關閉）。
  與 P5 合併時一併整合：哨兵 vtty 存活判定改經 console 工廠 `slave_path_exists`，self-test 改為與前景並行的 side op 後仍於結束時恢復 human 輸入並回放。
- Windows `NativeConsoleFactory` 的 `bind_tcp_console()`、`new_mux()` 與 `open_com0com_console()` 在 Winsock／WSAPoll／com0com 實作完成前改回 `PalErrorKind::Unsupported`，不再落到 `todo!` 而 panic；新增主機端原始碼守門與 Windows 原生行為測試（sol 補審 P6 #4）。
- S2-GP-gpb：新增 `command.submit` 到 UART／WAL 的 `ServiceRig` 接線回歸，並以 L1 add-only 登記工作區與 `s21_core` 的新增測試節點。
- 修正更新交接黑箱回歸的路徑：帶 `test-fakes` 且明確設定隔離 socket 時，停止監管步驟經正式 daemon 範圍掃描產生交接回報；正式建置不包含這條測試路徑。
- - `alias.set` 在持久化前於 manager 鎖內重新確認 session 仍存在並持鎖提交；佔位已退休時回 `SESSION_NOT_FOUND`，不會把 alias 寫回已退休的 sid。
- Rust 佔位 attach 作業對齊 Python `_AttachOp` 生命週期：取消後關閉失敗一律保留 inflight 阻擋，重複及並行 release 共用首次排空期限。
- - 佔位 attach 開埠逾時後，未取得 handle 可完成排空；已取得 handle 須有 `closed:true` 回條才解除阻擋，關閉失敗時保留 stall 診斷並阻止再次開埠。
- OD-63 佔位 session 經成功獨占開埠後會退休並交由 template 動態偵測；偵測與正式 bridge 共用預開 handle，保留原 COM，且不搶用離線 DETACHED 空槽。
- Rust SessionManager 啟動時將缺失 template 的 RELEASED 記錄實體化為 passthrough 佔位 session，保留 session 身分、裝置綁定、alias 與 release metadata，並跨重啟保存阻擋；通用 `passthrough`／`others-template` 不標記為 OD-63 佔位。
- OD-63 佔位 session 開埠遇一般 `OSError` 時，先回傳舊佔位的 DETACHED／`ATTACH_FAILED` 快照，再退休佔位並以原 COM 交給 dynamic 重試；有 fallback 時留下可重新 attach 的 DETACHED 列，無 fallback 時僅在裝置仍在線且 daemon 未重啟期間暫留 COM，拔除後釋放。Held、Windows `AccessDenied` 與 NotFound 維持既有錯誤回應。
- OD-63 佔位交接遵守 `device.release` 的取消與排空語意；落盤失敗會回傳錯誤並保留佔位，併發 attach 與 `SESSION_RECOVERING` 回應補齊 Python 基線欄位。取消與退休由 manager lock 排序；逾時後的收尾依 op token 清除 drain stall。
- - attach 作業的 PROBE 改用作業自有的 Fence 與 CancelToken；shutdown、release、bind 與裝置改指取消作業時會在 fence 鎖內凍結並取消 PROBE，已通過有效性檢查但尚未提交的 `\n` 不再送出（佔位交接與一般熱插都適用）。
- - release、bind、shutdown 或裝置改指認領尚未由正式 bridge 接手的預開 UART handle 後，關閉期間 handle 仍登錄為在途作業，確認關閉才移出：重複的 `device.release` 會等同一個作業、沿用第一次的期限，不再於 handle 仍開啟時回 ok；關閉卡住超過期限時兩個 release 都回 `DRAIN_STALLED`，關閉遲到完成後 handle 已關閉、不重新開埠。
  - release 認領交接 handle 時照 Python 立即把 session 設為 RECOVERING；開埠 worker 先撞到撤銷標記回報時，之後的 release 不再把已結束的開埠當成在途而等待到逾時。
- - 一般 session 的 `device.release` 等待進行中的 attach 作業逾時、回 `DRAIN_STALLED` 之後，作業遲到收尾（開埠返回後關閉 handle）時照 Python 完成 release：session 轉 RELEASED，`released_by`／`released_reason` 取第一個 release 請求的 source 與 reason，清除 `drain_stalled`／`drain_timeout_epoch` 並寫入 state.json；不再停在 RECOVERING、也不必再下一次 release。
- - `device.release` 撤銷尚未由正式 bridge 接手的預開 UART handle 後，撤銷標記不再隨 release 逾時回 `DRAIN_STALLED` 而移除，改由 session 確定被取消的開埠不會再取用時才清除：遲到的開埠 worker 不會在 release 之後另開新 handle，遲到的關閉完成後 session 直接轉 RELEASED 並落盤，不需再次 release。
  - release 進行中（session 已是 RECOVERING）的開埠不論成功或失敗都視為已結束，遲到的 release 收尾不再等待不會回報的開埠而停在 RECOVERING。
- - 開埠成功但 session 不接手而退休的 bridge（例如 `session.bind` 等待開埠逾時、session 已是 RECOVERING 之後開埠才成功），在 UART handle 確認關閉前，`device.release` 不再回成功、轉 RELEASED 或落盤；收到該 bridge 的關閉回條後才完成 RELEASED。關閉失敗時 release 回 `DRAIN_STALLED`，該裝置登記為關閉未確認並阻擋重新開埠。裝置於開埠途中改指、改以新路徑重開的情形同樣等待舊 bridge 關閉。
- - 佔位 `device.attach` 開埠途中被 `device.release` 撤銷時，handle 安全關閉後比照 Python 補齊 `released_by`／`released_at`（`released_by or source`、`released_at or now`，reason 沿用既有值）並寫入 state.json；持久化失敗時 `device.release` 走錯誤路徑而非回成功，磁碟恢復後下一次 release 重試落盤。
  - 預開 UART handle 關閉失敗（`closed:false`）時，以 by_id 與關閉錯誤輸出 daemon 告警後保留阻擋；涵蓋 attach 作業收尾，以及已交給 session、正式 bridge 接手前的關閉路徑。
  - 已 RELEASED session 的 release 持久化改以 session 自身的 `released_by`／`released_at`／reason 組列（對齊 Python `_save_state`），不再以 `cli`／null 覆寫既有值。
- - session 狀態改變時一律更新 `last_state_change_at`（對齊 Python state setter）：啟動還原的 RELEASED（含 OD-63 佔位）會寫入時間；自 RELEASED 的 `device.attach` 落盤成功轉 ATTACHING、開埠或落盤失敗還原先前狀態時也會更新。
  - OD-63 佔位 `device.attach` 的交接回應（ATTACHING 與一般開埠錯誤的 DETACHED）改帶交接當下的 `last_state_change_at`，不再沿用佔位建立時的時間。
- - OD-63 佔位 `device.attach` 的 attach worker 執行緒建立失敗時改回 RPC 錯誤（`can't start new thread`，對齊 Python `worker.start()` 的 `RuntimeError`）並留下含 by_id 的告警；worker 於開埠與退休佔位前建立，失敗時 RELEASED 佔位與持久化阻擋原樣保留，不再回 `ok:true`／`ATTACHING` 卻新舊 session 皆不存在。
  - 自動 attach 的 worker 建立失敗同樣以 by_id 告警留下診斷。
- - OD-63 佔位交接後、正式 bridge 接手前關閉 UART handle 失敗（`closed:false`）時，該裝置持續參與排空判定與阻擋：shutdown 回報 `attach:<by_id>` 與該 session 未收斂，release 回 `DRAIN_STALLED`，自動 attach 與佔位交接維持阻擋；不再因後續 `daemon stopping` 或 UART 設定失敗等一般開埠錯誤清除 stall 而回報成功（對齊 Python `_finish_attach_op` 保留作業與 `shutdown_drain` 收集未完成作業）。
  - shutdown 只把 `ok:true` 的收斂回覆計為已排空。
- - OD-63 佔位交接的 attach worker 收尾與正式 bridge 開埠失敗並行時，若正式 bridge 關閉 UART handle 的回條為 `closed:false`，該 attach 作業不再被收尾以取鎖前的舊判定移除：收尾改在 manager 鎖內重讀未確認關閉標記，release 維持回 `DRAIN_STALLED`、shutdown 維持列出 `attach:<by_id>` 未收斂（對齊 Python `_finish_attach_op` 關閉失敗保留作業）。
- - OD-63 佔位交接退休時 state.json 寫入失敗（例如 ENOSPC），Rust daemon 不再把 RELEASED 佔位、binding、aliases 還原回記憶體（對齊 Python：退休已在記憶體完成，`_save_state()` 例外只穿出 RPC）：之後查詢、bind、attach 舊佔位一律 `SESSION_NOT_FOUND`，下一次成功存檔寫入退休結果。已開的 UART handle 照 Python 留在作業內、不啟動 dynamic 偵測；之後的 bind 或 attach 重試沿用同一 handle，裝置拔除或 shutdown 時關閉。
- - UART handle 關閉回條為 `closed:false`（attach 作業、正式 bridge 接手前、正式 bridge 自身）後，Rust daemon 以全 daemon 共用的「未確認關閉 by_id 集合」擋下所有重新開埠入口（對齊 Python `_draining_by_ids`）：`device.attach` 回 `SESSION_RECOVERING` 並附 drain 欄位；`session.attach`、`session.recover`、`session.clear`、`session.bind` 與 reprobe 自動 attach 照 Python 停在 ATTACHING、不開埠；hotplug／watcher、drain 收尾的再 attach 與 attach worker 的 PROBE 皆不再開埠或送出 TX。
- - OD-63 佔位退休落盤失敗留下未消費的 UART handle 後，若把 session 改綁到該裝置又遇存檔失敗，空間恢復後重試同一 `session.bind` 不再卡住約 3 秒並回 `SESSION_RECOVERING`（`drain_stalled:true`）。Rust daemon 改照 Python：先關閉這個沒有 worker 的 handle 再重試 bind，回 ok＋ATTACHING 並重新排程 attach；關閉未確認時照常改綁並重新排程 attach（Python 先取出作業，關閉失敗只告警；見 review9 修正）。
- - 預開 UART handle 交給 session、正式 bridge 接手之前，`device.release`、shutdown 與 `session.bind` 一律查得到這個 handle，並照 Python 關閉或等待：release 不再在 handle 仍開啟時回 ok（裝置交給外部燒錄工具時不再被 daemon 占住），shutdown 不再漏關 DETACHED／RELEASED session 手上的 handle，release 撤銷的交接也不會另開新 handle。關閉未確認時照 Python 保留作業並回 `DRAIN_STALLED`／列入 stalled。
  - 一般 session 的 `device.release` 遇到進行中的 attach 作業（例如重插後的 profile 再偵測）改為取消並等待作業收尾才回覆，取消後不再送 PROBE；session 已改綁到 parked handle 的裝置時，release 會先關閉該 handle（關閉未確認只告警並回 `DRAIN_STALLED`）。
- - 佔位退休落盤失敗留下的 parked UART handle，在 `session.bind` 重試時關閉未確認，改照 Python 只告警、不再登記永久的未確認關閉阻擋；改綁後照常重新排程 attach（handle 仍被占用時回 `ATTACH_FAILED:DeviceHeldError`），之後的 `session.bind`／`device.attach` 也照常嘗試開埠。
- - S2-PAR-wp510r 第 15 項（擁有者 2026-11-11 裁決）：`device.release` 等待 parked、帳本紀錄或在途 attach 作業關閉的流程改由 session actor 主導。actor 以 `ClaimByIdForRelease` 在 manager 鎖內認領 by_id 上的紀錄（parked 轉 Closing、在途作業寫入取消、別人的 Closing 只加入 watcher），首次期限記在被等待的對象上並由後續 release 沿用；關閉終態以 `CustodyTerminal` 通知（送不進去時由 `CustodyPoll` 自帳本補收），actor 收齊終態後才 RELEASED 並落盤，失敗或未知終態依 D1／T-1 於首次期限回 `DRAIN_STALLED` 並維持阻擋。DRAIN_STALLED／RELEASED／already_released 的回覆一律由 actor 依自身狀態組成；manager 層的期限、session 快照、遲到 release 補送與相關測試鉤子全部移除，actor 暫停期間 release 不再由 manager 代答。release 自己觸發的 parked 關閉失敗改為等到首次期限才回 `DRAIN_STALLED`（已知差異 N-14）。
- 修正 W6 rematerialize 後 actor 世代與目標 sid 歷史世代碰撞，避免延遲退出通知關閉新 actor 的序列埠 handle。
- Rust TX fence 新增可信 human 命令類別 `TxClass::HumanLine`（對應 Python `human_line`）：`OpRunner` 的一般命令與 reboot 命令只依 `SubmitReq::is_trusted_human()` 選擇 `HumanLine` 或 `Command`，`HumanLine` 不受 quiet／reconfirm 擋，frozen、stale epoch、cancelled、flash 等共同檢查照常，reboot 提交後仍武裝 quiet。RPC 原始值 bare `human`（及空名 `human:`）於 boot quiet 期間提交或入列後才進 quiet 時，命令會真正送上 UART、寫入 WAL TX 並完成；明寫 `human:cli`、`human:spoof` 與 `agent:*` 仍以 `AUTOBOOT_QUIET` 拒絕且零 TX，RPC 參數 `trusted_human` 不授權（OD-74、DF-02）。
- Rust daemon 的 `command.submit {mode:"interactive"}` 非空命令未完整送出（提交點被 fence 拒絕、送出失敗、部分寫入或結果不明）時，關閉本命令剛開的 interactive lease 並自全域 LeaseIndex 移除，後續命令不再被遺留 lease 擋成 `SESSION_INTERACTIVE_BUSY` 直到逾時；只在目前 lease 仍是本命令所開時關閉，期間被收回或換掉的 lease 不動。錯誤碼映射、`command_aborted_in_flight` META 與完整送出時的 lease 保留行為不變（對齊 Python `sw_core/session_manager.py` S1X-a-1）。
- Rust daemon 的 `device.attach` 遇 attach 在途（開埠中、已開埠等落盤，含自 RELEASED 發起者）但裝置已拔除時，改回 `{"ok":false,"error_code":"DEVICE_NOT_PRESENT","selector","device_by_id"}`，不再回 `{"ok":true,"session"}` 或 `SESSION_RECOVERING`，也不重複開埠；裝置在場檢查依 Python `attach_device` 的順序位於在途分流之前（對齊 `sw_core/session_manager.py` `:3423-3424`）。drain 進行中仍回 `SESSION_RECOVERING`，`session.attach` 行為不變。
- Rust daemon 的 `device.attach` 遇一般 attach 進行中（待開埠、開埠中、已開埠等落盤、bridge 已開但登入未完成）時回 `{"ok":true,"session"}`，不再回 `SESSION_RECOVERING`，登入途中也不再帶 `already_attached`，且不重複開埠或登入；drain、release 進行中、session 仍為 RELEASED 或 release 持久化未完成時維持 `SESSION_RECOVERING`（含 `drain_stalled`、`drain_timeout_epoch`、`session`，SC-04）。`session.attach` 行為不變（對齊 Python `sw_core/session_manager.py` S1X-a-3）。
- Rust daemon 的 `session.clear` 在 session 有 bridge（drain 收尾）且裝置在場時，回應與即時狀態即為 `state:"ATTACHING"`、`last_error:null`，不再先帶 `CLEARED` 等再解析後的 `DeviceAttached` 才清除（取代先前依審查 F97 保留 `CLEARED` 的行為，裁決 D6）；裝置不在場仍為 `DETACHED`＋`CLEARED`，drain 進行中仍為 `RECOVERING`＋`CLEARED`，無 bridge 路徑行為不變（對齊 Python `sw_core/session_manager.py` `_complete_drain` S1X-a-7）。
- Rust daemon 的 `device.release` 收尾（drain、無 bridge、開埠在途三條路徑）比照 Python `_complete_drain`／`_detach_session_locked` 更新 `detached_at`，並把 `reprobe_attempts`、`next_reprobe_at`、`reprobe_exhausted` 歸零；`session.clear` 收尾（drain 與無 bridge，裝置在場或不在場）同樣歸零 reprobe 進度，無 bridge 的 clear 即使原本已是 `DETACHED` 也更新 `detached_at`。已 `RELEASED` 的冪等 release 不刷新 `detached_at` 與 `released_*`（對齊 Python `sw_core/session_manager.py` S1X-a-7）。
- 補上 `PartialOtherUid` 在 POSIX 開埠、`device.attach` 與 `health.status` 的整合回歸驗證。
- holder probe 遇到他 uid 行程的 fd `stat` 權限拒絕時回報 `partial_other_uid`，不把空 PID 清單標成 `holder_unknown`；同 uid 或 UID 無法確認時仍回報 `permission`。POSIX 開埠接受此狀態且不發警告；health 掃描的對外狀態仍為 `permission`。
- holder probe 遇到 fd 目錄列舉權限拒絕時，僅在確認行程屬於他 uid 才回報 `partial_other_uid`；同 uid／owner 未知維持 `permission`，其他 I/O 錯誤維持 `unknown`，health 掃描仍回 `permission`。
- - T13 測試收尾先停用並結束具名排程工作，確認停止後才刪除，避免延遲啟動的 staging daemon 逃過清理。
- P8 T13 實跑以正式 `sw-cli` graceful stop 驗證停止流程，並要求 staging daemon WAL 尾端包含可核對的 test-fakes 記錄。
- 修正 Rust daemon 交接期間的傳輸 admission、session 查詢與背景狀態推進，並驗證正式更新交接的單寫入者順序。
- 修正 actor 建構失敗與回收者的 UART 關閉責任：鎖內只轉移所有權，關閉交獨立工作者；shutdown 關閉 parked handle 仍遵守排空期限。共用帳本終態保留原關閉錯誤，Held 與未接手 IoWorker 關閉失敗各輸出一次包含 by-id 與錯誤文字的告警。
- 修正未被 actor 接受的 UART 交接改用非同步關閉後，release 可能在 handle 尚未關閉時提前成功：交出 handle 時同步轉移關閉責任，保留 attach 作業與 release 等待直到同 token 的實際回條；失敗終態維持永久阻擋與首次期限語意。
- 修正 RELEASED 佔位 session 在預開成功、退休驗證因裝置離線而失敗後，關閉通知遇到滿載佇列時未啟動補收，造成 device.attach 無法完成的問題。登記關閉等待後啟動 CustodyPoll，補收成功終態後回覆 DEVICE_NOT_PRESENT、清除等待，裝置恢復上線即可重新交接。
- S2-PAR-wp510r R18：讓關機在共用期限內等待回收者，逾時回報未收斂並保留背景收尾；一般開埠的 bind 重試接續等待同一保管終態。
- 修正回收執行緒在關機期限逾時並 detach 後，因 wake 通道斷線而空轉耗用 CPU；回條仍可送達並完成收尾。

## [0.4.1] - 2026-11-08

### Added
- GitHub Release 開始附上 Windows 正式 bundle `serialwrap-<版本>-windows-x86_64.zip`（OD-78），隨 tag 由 release workflow 的 `publish-windows-bundle` job 在 GitHub hosted `windows-latest` 建置：內含 Rust CLI／launcher 與 Python daemon，runtime 為自帶的 CPython 3.12.3（含 PyYAML、pyserial），不需系統 Python；解開後 smoke 通過才把雜湊併入 `SHA256SUMS` 上傳。zip 不含 com0com、未做程式碼簽署；PyInstaller 的 `serialwrap.exe`／`serialwrapd.exe` 照發。安裝步驟見 README「Windows 發佈 zip」。
  - release workflow 新增 `workflow_dispatch`（輸入 tag），可對既有 tag 補傳 Windows zip，不重發 wheel、exe 與 Linux bundle。
  - 建置與 smoke 腳本：`scripts/rust/mkbundle-windows.ps1`、`scripts/rust/mkbundle_windows.py`、`scripts/rust/smoke-windows-bundle.ps1`；相依套件以雜湊釘版於 `scripts/rust/win-bundle-requirements.txt`。`tests/test_release_workflow.py` 由禁止 Windows bundle 改為驗證該 job。

### Changed
- skill 新增「CLI 效能比較」一節，附 Rust 與 Python CLI 的比較腳本與判讀注意事項。

### Fixed
- 修正 0.3.x daemon 仍在執行時直接升級，`setup` 在有 systemd user session 的 Linux（含 WSL）上一定等滿 330 秒，回 `TIMEOUT`（`legacy_stop_pending`）的問題（#257，即 0.4.0 已知問題「daemon 接著序列裝置時直接升級會失敗」）。`setup` 等舊 daemon 結束時，要確認沒有同使用者行程還持有 UART；但同使用者的 `(sd-pam)` 是 non-dumpable 行程，`/proc/<pid>/fd` 整個讀不到，`systemd --user` 的 fd 條目也全部被拒，整次掃描因此一律判為讀取失敗，「UART 已釋放」永遠不成立。
  - 現在若只剩「整個無法檢查」、且送出 stop 前就已存在（以 pid＋start_ticks 快照比對）的行程，照原本的 5 秒穩定窗放行；不論這些行程的 real、effective、saved、fs 四個 uid 是否全同（例如常駐的 setuid `fusermount3`，`Uid: 1000 0 0 0`）。`legacy_stop` 以 `holders_status: "partial"` 與 `uninspectable_procs`（pid、start_ticks、comm、reason、四 uid 分類 `uid_match` 與 `uids`）列出它們。
  - 以下情況維持原本的保守判定、不放行：stop 之後才出現的無法檢查行程（含 pid 重用）、停止前快照取得失敗、目標 tty 讀不到、同一行程只有部分 fd 讀不到、其他讀取失敗。已知代價：停止前就存在的 setuid 工具若在等待期間才打開 UART，不會被擋下。
  - 掃描途中行程結束（fd 目錄 NotFound）與等待中拔除裝置（目標 tty 節點不存在）不再算讀取失敗，忙碌機器上的穩定窗不會因此一再重置。
  - 逾時回應附最後一次輪詢的 `holders_status`、`uninspectable_procs`（標 `seen_before_stop`）、`before_stop_snapshot`（ok／failed）、`daemon_scan`，以及最後一次不穩定的 `last_unstable`（`waited_ms`、`reasons`）。
  - 其他使用 holder 掃描的路徑（`serialwrapd_tty_holders`，即 `update_confirm_released`）判定不變。
  - 新增 Docker 升級驗證情境 `scripts/docker/run-upgrade.sh --scenario attached-legacy`：0.3.2 daemon 以 PTY 假裝置 attach，容器內 uid 1000 有真實的 `systemd --user` 與 `(sd-pam)`；先確認 fd 掃描因這兩個行程回 Permission，再斷言新版 `setup` 在有限時間內成功切換。既有升級情境與必要檢查不變。另新增實機回歸 case `f8-legacy-attached-upgrade`。
- 修正 interactive 命令 TX 完成後、執行器返回前取消時，連帶撤銷仍開著的 interactive lease，之後同一 lease 每次 interactive send 都回 `SESSION_BUSY` 直到 lease 逾時的競態（OD-77 B1，登記 DF-25；即 0.4.0 已知問題中的互動租約項）。取消現在只撤銷原命令的 op，提交前取消仍維持零 TX。另在契約補註 `session.bind` 對 release 佔位 session 的早退排在 `FLASHING_BUSY` 檢查之前（OD-77 B5，只補說明、不改行為）。
- 修正 `uart_stdio_bridge` 收尾時 `control.ndjson` 已關閉的競態：`shutdown` action 觸發結束後，主執行緒 `_finish()` 可能在 control 執行緒寫入 `completed` 前就關閉 `control.ndjson`，造成 `HARNESS_EVIDENCE_WRITE_FAILED`（`control.ndjson 未開啟`）與 return code 3。
  - `_finish()` 關檔前會有上限地等待進行中的 control action 寫完；之後才到的 action 直接回 `{"ok": false}`，不寫證據、不影響 return code。等待上限 7 秒，另加關閉 control 檔的取鎖上限 1 秒，總和小於黑箱的 SIGTERM 窗 10 秒；逾時或取不到鎖時判 `HARNESS_EVIDENCE_WRITE_FAILED`（rc 3、manifest 標為非乾淨關閉），manifest 仍會寫出。
  - 另修 control 檔關閉與寫入並行時的 `ValueError` 逃逸，以及收尾期間 `pause_pump`／`resume_pump` 回報假狀態。
- `uart_stdio_bridge` 證據 writer 的 close、flush 與背壓期限改依成功寫入的進度判斷是否停滯，bridge 失敗時 stderr 附上路徑細項；Windows 序列埠寫入在 timeout 設定耗時後，只要剩餘期限還夠再設定一次就重試，不再提前回 0。
  - `uart_stdio_bridge` 核准 tree 依序更新為 `f79f330f…`（兩位非實作者審查皆 `BRIDGE: APPROVE`）與 `fa3c2b4b…`（收尾競態修正）。
- GitHub Pages 排除 `rust-refactor/inventory` 與 `rust-refactor/plans`，修正其中的 `{%` 造成的建置失敗，並以 pytest 在合併前攔截。
- release workflow 的測試環境對齊 Tests workflow，避免 tag 發布時才失敗。
- 修正 Windows bundle 建置腳本在 GitHub hosted Windows runner 上印中文時丟 `UnicodeEncodeError`（runner 的 Python stdout 是 cp1252）；`mkbundle_windows.py` 與 `check_win_imports.py` 改為在入口把 stdout／stderr 設為 UTF-8。對 v0.4.0 預演補傳 Windows zip 時發現並修正，v0.4.0 Release 也已補上 Windows zip。
- CI 與測試可攜性：
  - hosted Windows pytest 修正測試替身、部署版面與 golden 產生器的可攜性，並補齊固定的 Rust 工具鏈；出口證據整合檢查仍由 driver 強制執行。WAL 測試先關閉常駐 writer 再清理暫存目錄，既有內容與輪替斷言不變。
  - hosted Windows Cargo 測試不再假設語系與 ACP：以同機 Python 3.12 取得 Windows 系統訊息與 mbcs 解碼基線，仍比對完整字串與錯誤碼；固定 Rust 內嵌 Unicode 名稱表與安裝資產的 LF 檢出，並加入 autocrlf 位元組回歸測試。
  - Rust Linux 黑箱測試補上獨立 conftest 的 Windows 原生平台防線，巢狀 A/B 改在唯讀根目錄、獨立 PID 與 runtime 的 bubblewrap 沙箱執行。CI 以與容器相同的系統 Python base 建 bundle，保留 A/B 與 systemd 診斷，L1.5 報告失敗時輸出完整原因；`INSUFFICIENT_EVIDENCE` 仍判失敗。沙箱自測在沒有 `target/` 的乾淨 checkout 也會建立成果目錄；明確要求 Docker 但缺少 Unix socket 時回 exit 3（證據不足）與診斷，不執行後續命令。CI 命令順序自測同步要求沙箱入口與 resource／JUnit 報告，並以負向測試拒絕改回直接執行黑箱的工作流程。

## [0.4.0] - 2026-11-06

### Added
- Rust bundle manifest 新增同 bundle Python daemon 的 `sw_core` 程式碼指紋；沿用 Python 基線演算法，並保留舊 manifest 與無 manifest 的相容行為。
- Rust CLI 的 setup 對齊 Python #241 的 `--no-restart` 預設值與 help；stale 指紋且 systemd 服務 active 時會重啟 daemon、比對重啟後指紋，並依結果輸出 action、after 與 hint。
- Rust CLI `doctor` 會以 bundle manifest 的 Python daemon 指紋比對 `health.ping` 回報；指紋不同或舊 daemon 未回報時列為 advisory，不改變既有 `version_pairing` 判定。
- Rust setup reconcile 新增可選的同模式 systemd daemon restart 與重啟後程式碼指紋輪詢；system scope 未帶 sudo 時將 restart 列入待執行指令。
- Rust CLI 的 `--version` 改從同 bundle manifest 輸出 Python daemon 程式碼指紋；共用警告邏輯依 Python 基線先判版本差異，再判程式碼指紋差異。
- Rust CLI 新增可獨立測試的 setup daemon 指紋評估與重啟動作選擇，依 Python 基線保留評估欄位、判斷順序及 flash 中不重啟的護欄。
- Rust CLI `setup` 使用既有 `health.ping` 回應與安裝 manifest 比對 daemon 程式碼指紋；無法比較時省略 `daemon_code`。
- 新增 profile 選配欄位 `boot_done_regex`（開機完成訊號），boot quiet window 期間 RX 命中即提早解除，與 `login_regex`／`prompt_regex` 同列判定、同樣受 `bootloader_prompts` 尾行例外約束，不參與登入流程；target 可覆寫，`serialwrap profile test` 一併回報命中。出貨 `prpl-template` 設為 askconsole 的「Please press Enter to activate this console」：prplOS 開機停在 askconsole 時既不匹配 login 也不匹配 prompt，過去只能等滿 180s 才恢復探測；實測 askconsole 在 U-Boot banner 後約 18s 出現，READY 可提早約 2 分半。#162 的 READY 再確認不變（解除 quiet 不清 `ready_reconfirm_pending`，仍由 nonce probe 確認並順帶消耗啟用 banner）。線上 `~/.config/serialwrap/profiles/*.yaml` 不會被 setup 覆寫，既有安裝需手動把此欄位補進對應 template。
- 看得出 daemon 跑的是哪份程式碼，且 `serialwrap setup` 升級後會讓 systemd 服務的 daemon 換新碼。版本字串只來自 `VERSION`，release、分支 build、main 全印 `0.3.2`；`pipx install --force` 加 `serialwrap setup --user` 之後，已在跑的 systemd 服務不會被重啟（同模式刷新只重寫 unit，轉換路徑的 `systemctl start` 對 active 服務是 no-op），daemon 靜默沿用舊碼，agent 只能靠檔案時間猜，曾因此判斷錯誤。

  - 程式碼指紋：`sw_core/**/*.py` 的 sha256 前 12 碼（不含 assets、`__pycache__`；每個行程只算一次）。`serialwrap --version` 印 `0.3.2 (code 1a2b3c4d5e6f)`（僅被問時才算）；daemon 啟動時算一次，`daemon status` 回 `code_fingerprint` 與 `code_path`，每個 RPC 回應也帶 `code_fingerprint`。
  - client↔daemon 比對：版本相同但指紋不同時，CLI 在 stderr 印一行並建議 `serialwrap service restart`；exit code 與 stdout JSON 不變。舊 build 的 daemon 沒有此欄位時靜默。
  - `serialwrap setup`：同模式的 systemd 服務 active 且 daemon 指紋與剛安裝的不同（或 daemon 完全不回報指紋）時，刷新 unit 後自動 restart 並核對重啟後的指紋，結果放在輸出的 `daemon_code`；指紋相同、daemon 連不上、服務非 active、flash 進行中、on-demand 一律不動。system scope 未帶 `--with-sudo` 只把 `sudo systemctl restart serialwrap` 列入 `pending_sudo`。新增 `--no-restart` 略過重啟。
  - `serialwrap doctor` 新增 advisory 檢查 `daemon_code_current`。
  - 相容性：`serialwrap --version` 輸出由 `serialwrap 0.3.2` 變成 `serialwrap 0.3.2 (code …)`，以 regex 取 `\d+\.\d+\.\d+` 的既有消費者（realhw、regression preflight）不受影響。實測 CLI 每次呼叫約多 1.6 ms（約 59 ms 的 2.7%）。
  - 規格見 `docs/serialwrap-spec.md` §8.7。
- 新增可選 `cmd submit --expect-reboot`（RPC `command.submit` 的 `expect_reboot` 布林）：明示這條命令會重開機，不管命令文字一律走既有 reboot 路徑（送出當下 arm boot quiet window、不送 Ctrl-C／Ctrl-D、由 recovery 等板子回 READY）。過去 broker 只認單獨一條的 `reboot`／`systemctl reboot`／`shutdown -r`／SysRq，`firstboot -y && reboot`、`bcm_bootstate 3 && reboot`、`sysupgrade …` 會被當一般命令、送出當下不 arm 開機靜默窗：shell 不再回 prompt 的板子等到逾時再送 Ctrl-C／Ctrl-D，打在 U-Boot autoboot 倒數上；shell 立刻重印 prompt 的板子（prplOS 非同步 reboot）則被當成正常完成，後續命令落進正在 shutdown 的系統；agent 只能記住「reboot 必須單獨一條」。旗標經 CLI、RPC、submit-time gate、arbiter queue 傳到 execute；未帶旗標時 arbiter callback 仍是既有七參數，`command.get` 一律回報 `expect_reboot`，帶旗標的命令執行前於 WAL 寫 `command_expect_reboot` META，submit 回應回聲 `expect_reboot: true` 以便發現舊版 daemon 默默忽略旗標。

  - 串接命令的 prompt 等待：單獨 reboot 維持等 2 秒；帶旗標的串接命令改等 `max(--cmd-timeout, --expected-duration)`。原本固定 2 秒時，前段超過 2 秒就誤入 recovery 分支，之後 prompt 回來（prplOS 的 reboot 非同步）會被 recovery 迴圈當成開機完成、對仍活著的 shell 過早 `confirm_ready()`，session 在板子真正掉線前就回 READY，後續命令落進正在 shutdown 的系統（以 PTY 假 target 重現，修正後 gate 維持 `AUTOBOOT_QUIET`）。
  - 與其他參數：`--mode interactive` 帶旗標以 `EXPECT_REBOOT_MODE_UNSUPPORTED` 零 TX 拒絕；非布林值（如字串 `"false"`）以 `INVALID_EXPECT_REBOOT` 拒絕，不做真值轉換；同時帶 `--completion-regex` 時 reboot 優先；開機靜默窗內旗標不繞過 `AUTOBOOT_QUIET`。
  - 沒帶旗標、但命令在 `&&`／`||`／`;`／`&` 之後含 broker 認得的 reboot 區段時，submit 回應多一則非致命 `CHAINED_REBOOT_WARNING`（`warning` 維持單一欄位、既有 `CMD_LENGTH_WARNING` 優先，`warnings` 列出全部）。只提示，不改變執行；`_is_reboot_command` 的判定範圍沒有擴大。
  - 新增回歸 case `f9-expect-reboot-chained`（真板 reboot 時序，寫成後尚未上板跑過）。
- 0.4.0 `setup` 遇到 0.3.x 舊 daemon（`daemon.handoff_stop` 回 `METHOD_NOT_FOUND`）時不再一律拒絕（OD-48）：確認版本低於 0.4.0、正向辨識為 Python 0.3.x daemon 行程且不在 bundle 的 `versions/` 底下後，先做停止前檢查（其他同使用者 daemon、flash／session 忙碌、外部監管者），把行程資訊寫進 `install-journal.legacy.json` 並 fsync，再於自動啟動 hold 之下停止舊 daemon（該 pid 為 systemd unit 的 MainPID 時用 `systemctl stop`，否則 RPC `daemon.stop`；不硬殺）。舊行程樹全部結束、沒有同使用者行程持有 UART、且沒有新出現的 serialwrapd，連續維持 5 秒才算停止（上限 330 秒；被重拉時對新行程重做檢查後再停，最多 3 次）。成功後照常切換並由 setup 啟動新版 daemon，報告新增 `legacy_stop`。舊 daemon 停止後若任何一步失敗，自動還原安裝狀態但不重啟任何 daemon，報告附 `legacy_daemon_stopped`、`restored` 與啟動指令（OD-48 修訂）；等待逾時回 `legacy_stop_pending`，保留 journal 與 hold，下一次 `setup` 先確認舊行程已結束再還原。`supervision-mode set` 維持拒絕。

  同時修正 `setup` 更新／首次安裝與 `supervision-mode set` 一律以 `local_default_endpoint` 探測舊 daemon 的問題（S1X-c-1）：改依舊模式解析 daemon instance endpoint（systemd-system 固定 `/run/serialwrap/serialwrapd.sock`、Windows 模式用預設 endpoint、其餘優先取 config 中可連線的 unix `socket_path`），啟新／驗證改用目標模式的 endpoint；endpoint 不可 RPC 時，掃到任何同使用者的 serialwrapd 一律以 `DEVICE_STILL_HELD` 拒絕，systemd 監管顯示 running 卻連不上 daemon 時亦同。修正 systemd enabled 狀態誤判（D8）：enabled 改以 `systemctl is-enabled` 判定，撤銷自動啟動 hold 時還原 hold 取得當下的原值，原本 disabled 但正在執行的 unit 不再因一次升級或拒絕被改成 enabled。
- release workflow 新增 `publish-linux-bundle` job（RELEASE-TODO-01）：tag push 時於 `publish` 之後以 `cargo build --release` 與 `mkbundle.sh --release-bundle --profile release` 建出 Linux x86_64 Rust bundle，打包為 `serialwrap-<VERSION>-linux-x86_64.tar.gz` 並產生 `SHA256SUMS`，解開後 smoke（`--version` 等於 `VERSION`、`--help`、release manifest 版本一致、內層雜湊核對、不含 test-fakes 故障注入鉤子）通過才以 `gh release upload` 附加；tag、`VERSION` 與 Cargo workspace 版號不一致即失敗。既有 wheel 與 PyInstaller exe job 不變；Windows bundle 由擁有者 runner 建置後附加（見 `docs/rust-refactor/release-0.4.0-plan.md` RELEASE-TODO-01）。
- 新增 `contracts/behavior_changes.yaml`：登記 OD-04 核准的 BC-01～BC-05（核准者、日期、目標版本、核准時 catalog revision、案例 ID、A/B 參與方式、相容性影響、核准條件），以及依定稿規格推導的 SC-01～SC-27 與缺陷修正 DF-01～DF-17、DF-19（self-test nonce probe 提交點 quiet 重驗；DF-18 保留給 P7），另含 §11.3 六項安全不變量對照與 7 項待擁有者確認事項及預設值。
- 新增 `contracts/cli_schema.json`：凍結全域選項、20 個頂層群組（含群組層選項與互斥組）的子命令與選項、每個子命令送出的 RPC 與參數組裝、stdout／stderr 格式、exit code 總表、重試白名單、預設與硬編逾時、env 變數、`--version` 與版本不符警告，以及 Stage 1A 委派集合，並以測試對照 `build_parser()` 與實際 RPC 呼叫防漂移。
- 新增宣告式 AST 抽取器以追蹤 `sw_core` 的 error_code 與 session last_error，涵蓋 scope 正確的預設值、重綁參數、字典查找、callback、tuple 傳遞、例外欄位與動態前綴，並以有界 memoization 保留未解析原因（OD-06）。
- 新增 `tools/contracts` 契約目錄 loader，逐條驗證 `error_codes`／`session_last_errors`／`behavior_changes`／`diagnostic_aux` 的結構與 YAML 1.1 型別陷阱（Rust 重構 P0）。
- 新增 `python3 -m tools.contracts`（extract／check／summary／skill-section／effective）：比對程式抽出的碼與契約目錄、檢查契約測試（解析到 test node）、行為變更交叉參照與狀態一致性、`x-pending` 併入協定、命名空間分離、排除項稽核與 SKILL 文件覆蓋；所有計數由資料產生。
- 新增 `contracts/error_codes.yaml`：依 Python 基線凍結全部 RPC／CLI error_code 的意義、副作用、可重試性、Agent 處置、介面與附帶欄位，last_error 外流以單一 passthrough 項表示，BC-03 與 SC-19 新碼以 APPROVED（未生效）登錄。
- 新增 `contracts/session_last_errors.yaml`（31 個具名值＋3 個動態前綴的終態性、自動重探、手動恢復、記錄與 detail 規則）與 `contracts/diagnostic_aux.yaml`（warning、detail、self-test classification 與 recovery action 目錄），與 RPC error_code 分屬不同命名空間。
- 新增 `contracts/rpc_schema.json`：凍結 NDJSON framing、早退回應位元組、實測的請求行長上限（`contracts/golden/rpc/line_limit.json`）、54 個 RPC method 的參數轉型、selector 別名鏈、成功回應 schema、錯誤碼與判定先後、副作用與重試／阻塞／長逾時旗標，以及 SessionPublic 等共用子結構的欄位順序；CI 安裝 jsonschema 供契約測試使用。
- `SKILL.md` 與 `SKILL_WINDOWS.md` 新增自動產生的「錯誤碼與 last_error 處置目錄」，列出每個 error_code 與 session last_error 的意義、介面、可重試性與 Agent 處置（OD-06）。
- 新增 `contracts/wal_record.schema.json`（WAL 行欄位、型別、crc32 格式、排序序列化、rotate 門檻與 seq 語意）、`contracts/wal_meta_events.schema.json`（META 事件唯一 schema，涵蓋 credentials_unresolved、transport_stall_suspected、command_completion 與 BC-01 核准的重建事件與缺口範圍規則）與 `contracts/state_file.schema.json`（state.json 五個頂層 key 與列結構），並以實際 WalWriter／SessionManager 輸出驗證。
- 偵測 WAL 被外部刪除或替換，以有界重試重建並先寫入 `WAL_RECREATED_AFTER_EXTERNAL_UNLINK` 缺口 META。重建失敗時標示 WAL 不健康並停止新增的系統自動 TX。
- 支援 Windows 上的 `serialwrap remote -R/-L`、`connect` 與 `benches`，並新增 Windows 行程存活判定、整棵行程樹終止及跨行程檔案鎖；`remote stop` 新增為 `remote close` 的別名。
- 新增隔離實例專用的測試裝置 allowlist（`SERIALWRAP_TEST_DEVICE_ALLOWLIST` 或 `windows.test_device_allowlist`，只接受明確列出的 COM 名稱）：僅在 `SERIALWRAP_STATE_DIR`、`SERIALWRAP_RUN_DIR`、`SERIALWRAP_CONFIG_DIR` 三者皆明確設定且不等於預設路徑時生效，正式實例設定時拒絕啟動（`TEST_DEVICE_ALLOWLIST_REJECTED`，exit 2）；生效時 `daemon status` 顯示 `test_device_allowlist`。隔離實例下若 `config.yaml` 存在但無法解析且未以 env 提供 allowlist，同樣拒絕啟動（`invalid config.yaml`）；正式實例的啟動行為不變。不影響獨占鎖與 serial backend。
- 新增 `SERIALWRAP_CONFIG` 與系統設定檔唯讀 fallback，正規化 lock／socket 路徑並讓 Windows singleton lock 使用 `LockFileEx`。監管切換與 `daemon restart` 會先確認舊 daemon 已結束；daemon 啟動時先掃描裝置、配好 COM rank，再啟動 watcher。
- 新增 Python 側 release manifest 讀取與部署程式碼 `tree_sha256`（`sw_core/release_manifest.py`，契約見 `contracts/release_manifest.schema.json`）：位於發佈組合（bundle）內時，`doctor` 新增非 advisory 的 `version_pairing` 檢查，比對 CLI／daemon 版本、launcher／runtime／套件樹與 SKILL 資產雜湊；純 Python 安裝的 `doctor` 輸出不變。`daemon start` 改依 manifest launcher、同目錄 `serialwrapd`、checkout 腳本、`python -m sw_core.daemon` 順序定位 daemon（DF-05），修正 pipx 安裝下 spawn 不存在的 `serialwrapd.py`（CLI-7.4）。同機多開偵測（`doctor` 的 `single_daemon`、`daemon start` 防線）同步計入 `python -m sw_core.daemon` 形式的 daemon。
- release、clear、bind、斷線與關機改用 drain barrier，期間提供 drain 診斷並等 handle 關閉回條；已確認送出至少 1 byte 後中止的命令回報 `COMMAND_ABORTED_IN_FLIGHT`。新增 `daemon.handoff_stop`，原子凍結新操作後再有序關機並同步 WAL。
- passthrough 命令以明確的 completion regex 或可用的 profile prompt 判定完成；沒有完成條件時，等待 RX 靜默或逾時後回傳 `PROMPT_TIMEOUT` 與已擷取輸出，不送 Ctrl-C／Ctrl-D，session 維持 `READY`。`file.push`／`file.pull` 對 passthrough 一律以零 TX 拒絕。
- passthrough session 不再登入或送 probe；連續 30 秒沒有輸出即自動進入 READY，可直接送命令。
- 建立 Stage 0 案例承接清單 `tests/acceptance/cases.yaml`（regression、realhw、func-test、§15.7.1 情境、Windows-native 與 MCU 手動程序，共 120 筆）、欄位 schema `cases.schema.json`（單一權威）、切片凍結鎖 `cases.lock.json` 與唯一寫入者 `regen_lock.py`（`--add-only` 拒絕消失或延後既有案例）、統計檔 `cases.counts.json`，鎖檔另快照每案例的分母屬性（platforms、layer、expected 等，改動即拒絕）；新增 Stage 0 出口證據索引 `stage0_evidence_index.yaml`（逐案例、逐適用平台、逐證據檔登錄，§4 必要項目缺列即 FAIL）、其 schema 與校驗器 `check_evidence_index.py`（exit 0 僅表示索引完整且檔案完整性相符，不是 verdict PASS；目前 exit 5，未滿足前不得視為通過）；新增 MCU 韌體升級手動程序 `realhw/procedures/p2-1-mcu-flash.md`（不計入任何計數；隔離實例以 `daemon start --force-spawn` 另起）；`docs/regression-plugin.md` 的 `f4-background-result-tail-consistent` 改為預期 PASS（#159 已修），不再保留紅燈哨兵。
- 新增 `uart_stdio_bridge` bridge 核心：TX／RX 獨立 worker、有界背壓、DUT stderr 持續排空、loopback 權杖控制通道、checkpoint 與 DUT／傳輸故障動作。資料以 binary bytes 轉送並依實際接受長度留證；不確定寫入與證據失敗會 fail-stop。
- 新增 POSIX PTY 與 Windows pySerial bridge 端點 adapter，提供 byte 保真的讀寫、端點世代、斷線與重連能力，以及依平台回報的 transport 能力。修正 PTY 關閉時尾端資料排空、EAGAIN 重試的 peer gate 與無 peer 時的忙等；同步保護 I/O 和重連，並讓斷線窗口依 timeout 回空結果。Windows adapter 驗證 pySerial 寫入長度、限制零 timeout 的不確定路徑，並遵守 peer-close 能力閘門。`open_endpoint` 現在回傳已開啟的 adapter。
- 補齊 `uart_stdio_bridge` bridge.v1 證據契約（P2-T2）：新增 `tests/acceptance/` 的 `bridge_record`／`bridge_control`／`correlation`／`l15_manifest` 四份 JSON Schema（draft 2020-12，`comparison` schema 補 `$id`）、CRC golden vectors 與紀錄／writer 單元測試。紀錄建構改為拒絕未知 observation／META event、空 payload 與 generation／seq <1；`wall_ts` 固定符合 WAL 的 UTC 格式。writer 的 flush／close 有期限、保留失敗碼、在可行時記錄 `evidence_failure` META，並拒絕生命週期外的寫入；Windows `platform_info()` 由 bridge manifest 與 selftest 傳入 endpoint、COM driver 與安裝方式，查詢不足列入 `evidence_insufficient`。
- 實作 `uart_stdio_bridge` §15.4.3 / Spike 4 自測項目（ST-01～ST-14）、核准 revision 治理與 gate 資格判定報告。
- 建立 `tools/uart_stdio_bridge/` 獨立外部 bridge 套件骨架、依賴定義、產品邊界守衛（禁止 import `sw_core`）、`identity.tree_sha256` 演算法、`HARNESS_*` 測試原因碼、CLI 骨架與 GitHub Actions CI 自測 job。
- 新增 OD-15 Docker L1.5 驗證環境：兩容器假 UART PTY 拓樸、systemd PID 1 驗證、長跑與監管 runner，以及會拒收 Docker／throwaway 假冒真板證據的層級標記與索引檢查。Docker 證據保留三個 image digest 與套件樹摘要；48 h／>72 h runner 僅在 P1 與 P1-OC 門檻通過後啟動。
- 新增 DUT Docker 執行模式（`-i` 無 `-t`，固定 python:3.12-slim digest 映像檔）與 local-process 隔離模式，包含映像檔建置指令稿及命令列參數組裝。
- 自 `FakeTarget` 抽離 sans-IO 的 DUT 行為模型 `DutModel` 與 `ScenarioPlan`，支援開機 banner、命令回應、登入狀態機、動態提示符、串行延遲、雜訊以及故障注入。新增 `uart_stdio_bridge.dut` 模組，提供標準串流模擬器（`run_stdio`）與純二進位回顯模式（`run_echo`），並實作基於目錄檔案的控制通道（`ControlFileChannel` 與 `DutControlClient`）。改寫 `func-test/lib/fake_target.py` 內部委派至 `DutModel`，並新增安全匯出模組 `target_config.py`，保持位元組層級完全等價。
- 實作 `uart_stdio_bridge` WAL↔wire 比較器、correlation 窗口判定、中途 checkpoint 驗證、竄改拒絕與敏感資訊遮罩（redact）。
- 新增 func-test 外部 bridge 模式、隔離 harness 與 artifact/deployed-content 證據；補上 correlation、settle/quiesce、Windows Telnet console，以及修復對應的案例 oracle。
- 實作 §15.7.1 外部情境腳本與協調器新動作：新增 15 個 L1.5 故障注入與邊界情境、3 個 Windows-native COM 情境，擴充 runner 動作表（op/bridge/dut/wal/wire/hold 等 16 個動作）、不變量執行者約束與衍生變數展開，並嚴格校驗 meta.scenario。
- 新增跨平台 PID／RSS 觀測、Windows 共用 bench lock、平台能力式 case SKIP 與 Telnet human frontend；realhw、regression、reliability 均使用 pinned CLI 與 client／daemon 版本 gate，回歸報告記錄 deployed content，長跑即時收斂 background 結果並記錄 worker 存活事件。
- 新增長跑發版判定套件 `realhw/acceptance/`：`longrun_acceptance.yaml` 為發版長跑門檻唯一來源（延後項待 OD-09 凍結），外層 `release_gate_result` 判定器原樣保留引擎 `engine_result` 且不把引擎 FAIL 轉為 PASS；新增唯讀長跑觀測器（只呼叫 `daemon status`、`session list`）、獨立 WAL 掃描器（驗 crc32、重送與禁止窗口），以及 Windows 原生 COM 獨占開啟證據（`winexcl`，零 I/O 的 `CreateFileW` 探測與 handoff 循環）。
- 新增 OD-09 延後項凍結工具 `realhw/acceptance/od09_freeze.py`（stats、propose、freeze、check、register-candidate）作為延後項唯一寫入者；基線統計與違規檢查、固定公式提案、一次凍結兩平台並附加 owner-decisions addenda，候選長跑開跑前須先登記，未凍結者拒絕。
- 新增 pytest 資源報告外掛 `tests/resource_report_plugin.py`（`SW_RESOURCE_REPORT=<path>` 寫出 `l1-results.v1` 報告，含每案 outcome、收集與取消收集清單、`deployed_content` 量測）與純函式 `tests/resource_report.py`；`core_portable` 項目若帶平台條件 SKIP 即 exit 1（以 marker 結構判定，不看 reason 文字）；Windows collection 前排除模組層 `posix_only` 測試檔；新增 L1 必要案例集合鎖 `l1_required.lock.json`（`regen_lock.py --l1-add-only` 只增、`--check --base` 禁止基準 nodeid 消失）與唯一判定實作 `tests/acceptance/l1_judge.py`（單一 pass、required skip、重複、deselected、未執行、exit 非零、未完成、junit 不符皆不得 PASS）；`check_evidence_index.py` 以 `l1_set` 判定 `S0-L1-BC`、`S0-L1-WIN-PYTEST`；`.github/workflows/tests.yml` 新增 hosted `pytest-windows`（免驅動 Windows L1）與自架 `windows-com-selfhosted`（label `run-windows-com` 或 workflow_dispatch，runner 未註冊時不視為通過）。
- 新增 socat PTY＋EXEC 接線可行性 spike 腳本（§15.4.1、P2-T9），驗證 raw 轉接、binary 保真、no-echo 與子程序結束時 PTY EOF 語意與延遲。
- 新增 Windows host 的隔離 throwaway 排程監管程序與 WhatIf XML 預覽；補上 Spike 1 剩餘控制線隔離、Console-side pair、peer-close 實測工具及報告 schema，並登錄對應 Stage 0 證據項目。
- 新增 Rust Cargo workspace 骨架與平台 cfg 邊界檢查。
- 實作 pyjson 解析與 Python json.dumps 等價序列化。
- 實作 Python 相容語意層：`int`／`float` 字串解析、`repr(str)`、`str.splitlines`／`strip`、UTF-8 解碼錯誤字串、`posixpath`／`ntpath` 路徑操作與 `OSError` 字串格式，並以 CPython 3.12.3 產生的 golden 驗證。
- 新增 Python re 相容層：解析 CPython 3.12.3 regex 語法與錯誤位置，依 Unicode 15.0.0 表格轉譯字元類及 IGNORECASE，並實作 code point 搜尋、超大字面重複項搜尋及 CLI／daemon completion regex 驗證入口。
- 實作 `sw-proto::yaml11` 與 `config_types`：以 `yaml-rust2` 事件流支援 PyYAML 1.1 SafeLoader 子集解析（含 YAML 1.1 型別判定、tag 建構與 SafeLoader 子集相容），並依 Python 基準實作 profile 目錄載入、template 解析與 `RuntimeConfig` 存取。
- 實作 sw-proto 資料型別：常數、執行期路徑（含 SC-09 設定檔解析）、RPC endpoint 解析、版本資訊、RPC 方法表、WAL 紀錄序列化與 release manifest 驗證。
- 新增 `scripts/rust/gen_error_codes.py`，由 `contracts/error_codes.yaml`（依 YAML 順序）與 `contracts/session_last_errors.yaml` 生成 sw-proto 的 `ErrorCode`（含 `META`）與 `SessionLastError` 列舉，`--check` 可作為生成物同步閘門；並於 sw-cli 實作唯一的錯誤回應入口 `output::error_resp(ErrorCode, Option<&str>)`。生成器不產生任何 passthrough 變體（SC-34）。
- 新增 `sw-pal` client 側環境查詢、檔案讀取、RPC 傳輸、跨平台行程委派、時鐘與可腳本化測試替身。
- 新增 CPython 3.12.3 argparse 相容解析、help／usage／錯誤格式、20 個 CLI 群組規格，以及保留非 UTF-8 argv 的委派路由分類。
- 新增 Rust CLI 的 stdout JSON（sort_keys、緊湊分隔符）、stderr 錯誤行與版本不一致警告的輸出函式，以及 `-v`／`SERIALWRAP_LOG_LEVEL` 的 RPC trace 層級解析、endpoint 摘要與 trace 行序列化，行為與 Python 基線位元組一致；並新增 `scripts/rust/goldens/gen_cli_trace.py` 與 `contracts/golden/cli_trace.tsv` 作為 trace 解析的 golden 基準。
- 實作 Rust CLI endpoint 解析（--endpoint、--socket、--bench、config.yaml、預設 local endpoint）、#108 dangling fallback 機制與 benches.state.json 唯讀讀取。
- 新增 RPC client 的唯讀白名單重試、指數退避與 TIMEOUT 後 daemon 探測。
- 實作 Rust CLI 資料面 RPC 子命令（device、session、alias、cmd、stream、log、file、wal、mcu）的參數組包、wire 格式與有效 timeout，並接上 `main` 分派；RPC 失敗、endpoint 解析失敗與 stdout 寫入失敗的 stdout／stderr 與 exit code 對齊 Python 基線（exit 0／1／2／120）。非 UTF-8 argv 依 Q-19 處理：路徑型值（`--socket`、`--endpoint`）以原始位元組連線，進入 RPC 請求者於送出前失敗（daemon 收 0 筆），`--bench` 回顯者 strict 失敗（Q-19(c)，登記為與 Python 的非契約差異）。
- 實作 Rust CLI 的 `event` 群組（10 個子指令的 RPC 組包、`add --file` 讀檔與 JSON 解析、非 UTF-8 參數與 timeout 例外的 INTERNAL_ERROR 訊息）、離線 `profile test`（regex 命中行、`UNKNOWN_PROFILE`、`SAMPLE_READ_FAILED` 與 Python 未攔截例外的 exit 1）與內嵌 `skill` 操作指南輸出（Windows 上 `\n` 轉 `\r\n`）；stdout、stderr 與 exit code 對齊 Python 基線。
- 新增 Stage 1A 管理指令的 manifest 固定入口透明委派、遞迴防護與完整開發 bundle。
- Windows Rust bundle 新增預設不安裝、需 UAC 同意的實驗性 com0com 選用元件，可用 `setup --with-com0com` 安裝及 `setup --remove-com0com` 移除；並附 GPLv2 授權與原始碼提供資訊，基本安裝不需管理員權限。
- Rust CLI 原生承接 `connect` 與 `benches`，Windows 亦可使用（移除 `REMOTE_NOT_SUPPORTED`）；bench endpoint 記憶改以 `benches.state.json.lock` 跨行程鎖與原子寫入維護，並沿用 remote 隧道核心。
- Rust CLI 原生承接 daemon start／stop／status／restart，加入 graceful stop、多開預檢與 Windows on-demand 首次需求啟動。
- Rust CLI 原生承接 doctor 全部檢查（Linux 18 項、Windows 12 項），並新增 release manifest 版本配對檢查 version_pairing（SC-25）。
- 新增版本目錄安裝佈局、穩定入口原子切換與回復、release manifest／SHA256SUMS 驗證及 CLI／daemon 版本配對檢查。開發 bundle 會記錄 Python state schema 與 Windows task XML 樣板摘要。
- 新增 Rust daemon launcher、PyYAML 相容輸出與 bench registry，並讓開發 bundle 內含 Python runtime、daemon、套件、版本 manifest 與檔案雜湊清單。
- 補齊 PAL 管理面環境查詢、子行程執行與 Windows SERIALCOMM／BTHENUM 登錄讀取。
- 新增 POSIX daemon 背景啟動、非阻塞輪詢與前景執行；Windows 以 `DETACHED_PROCESS` 啟動 daemon，並保留完整 DWORD 結束碼。加入保守處理不可讀 `/proc` 狀態的 daemon 與 zombie／PID 世代掃描；以 Toolhelp32 掃描 Windows daemon，合併 launcher 與其 Python 或 launcher 子行程。
- 實作 POSIX 與 Windows 的分離行程通道、行程身分核對及終止；補齊 PAL 檔案原子寫入、目錄複製與刪除、symlink、跨行程鎖等寫入操作。POSIX 終止行程群組於 SIGKILL＋回收後即視為完成（同 Python `_terminate_pgid`），不再因 PID 1 不回收的 zombie 把已終止的隧道標為 error。
- Rust CLI 原生管理 SSH -R／-L 隧道，支援狀態查詢、關閉及 remote stop 別名；Windows 路徑使用非 ControlMaster readiness 探測、行程身分核對與 fail-closed bind 驗證。Docker 拓樸驗收可唯讀掛載並執行指定 CLI bundle。
- Rust CLI 原生承接 `service`（start／stop／restart／status）與 `supervision-mode` 查詢，不再委派 Python；`config.yaml` 寫入改為位元組相容的 PyYAML 輸出，壞 YAML 改為明確錯誤（DF-07）。系統唯讀設定檔不會被寫入。
- 實作 systemd、Windows 工作排程器與 Windows 服務的 PAL 監管控制，並加入交接期間持久停用自動拉起及釋放還原流程。修正 held 重新註冊、具名 hold 釋放、systemd 家目錄解析與安裝失敗回報，並補齊對應回歸案例。
- Rust CLI 原生承接 setup 資產物化、WSL systemd 準備與監管 reconcile，並驗證 supervision-mode set 參數。
- Stage 1B 出口驗證工具：新增 CLI 暖快取往返量測（`bench_cli_roundtrip.py`，nearest-rank 分位數與 §1.2 gate；WSL、容器、平台不符一律 `NOT_STANDARD_ENV`，`--env-manifest` 不得覆寫工具自動量測的身分欄位）、單檔解壓檢查（`check_no_onefile_extract.py`，Linux inotify、Windows `ReadDirectoryChangesW`；共用系統暫存根的事件判 `INSUFFICIENT`，不得判 PASS）、P4 必要案例凍結與完成度檢查（`check_p4_cases.py`；L1 判定唯一委派 P2 `l1_judge`，BLOCKED-OWNER 以 exit 2 分流）。
  狀態：全群組 A/B 兩輪執行器、L1.5 黑箱案例、Windows 原生 cargo L1 報告與 `s1b_*` L1 集合登記仍為 BLOCKED-PREREQ（需併入 `feature/rust-refactor`），以明確失敗呈現，未以 xfail 交付。
  黑箱 Rust 輪的 `setup`／`supervision-mode` `--help` 改以 Rust-only golden 為 oracle（SC-22／SC-23／SC-24／SC-36 為 absolute_only，與 Python 必然不同），`capture_cli_help.py --rust-only` 擷取寬度擴至與平台 golden 相同的 20～120 九種欄寬。
- Rust CLI 原生支援首次安裝、版本更新、`setup --rollback` 與中斷復原，並為 `supervision-mode set` 加入 fail-closed 交接護欄。
- Stage 1 出口 gate 讀取 Python daemon 基線缺陷登記（OD-75）。符合平台、狀態與失敗訊息特徵的案例維持證據 FAIL，另列「基線已知缺陷（不擋）」；未登記、只有 B 輪失敗、特徵不符，以及 A/B 兩輪都失敗尚未分類者仍擋出口。`l15_exit_driver.py --rejudge` 可用既有證據重判，不重跑測試。OD-30～OD-32 的擁有者延後列行為不變。初始登記為空。
- Rust CLI 跟進 #234 `boot_done_regex`：`sw-proto` profile 載入新增 `boot_done_regex`（template 載入與 target 覆寫語意與 Python 一致），`serialwrap profile test` 回報 `checks.boot_done_regex` 是否命中，CLI help golden 依 Python 變更重產。
- 新增 0.3.2 正式版 → 0.4.0 候選的 Linux 升級驗證（OD-33）：`scripts/docker/run-upgrade.sh` 在 OD-16 (5) 的 ubuntu:24.04 systemd 容器（`tools/docker/upgrade.Dockerfile`，不連網、不帶裝置）內，對 systemd-user 與 on-demand 兩種監管模式各自執行 pipx 安裝 0.3.2 → bundle 升級 → `setup --rollback` → 手動降級 → 重新升級，檢查入口取代、config／profiles 保留、alias／binding 相容、監管收斂、doctor 與全程無 two-reader，結果寫 `upgrade-report.json`。並新增 `docs/rust-refactor/release-0.4.0-plan.md`（發佈內容、升級／降級程序、已知升級問題與 release notes 草稿）。

  升級驗證判準收緊（雲端審查 e270e89#1～#3）：基線必須實際含重綁後的 `shellboard:COM7` by-id（binding 相容檢查不得空轉）；兩個拒絕型檢查除現場未改動外，拒絕原因也須與規格相符（舊 daemon 執行中為 `METHOD_NOT_FOUND`＋`daemon.handoff_stop`、回滾為 `INVALID_ARGS`＋`rollback_unavailable`）；`setup --rollback` 若成功，CLI 與 daemon 皆須回到 0.3.2 且設定逐位元組保留。
- 追蹤 [#229](https://github.com/hamanpaul/serialwrap/issues/229)，驗證紀錄見 [每命令完成條件驗證](../docs/229-command-completion-validation.md)。

  - 新增可選 `cmd submit --completion-regex`，經 RPC、仲裁佇列與命令記錄傳到執行層；noisy console 無 shell prompt 時可依本命令的新 producer RX 完成，只裁切完成標記之後的 profile prompt、保留完整 stdout 與既有 reboot recovery。
  - 在所有提交／執行入口檢查有界、可編譯且不匹配空串的 regex，無效值以 `INVALID_COMPLETION_REGEX` 零 TX 拒絕；命令記錄與 WAL META 提供完成設定稽核。
  - PTY 覆蓋 numeric RC／END、echo-only、歷史標記、原 prompt fallback、CLI/RPC 傳遞及七參數 callback 相容性。
- 新增 `smart4R-profile`、`console_unlock_env` 與 `console_unlock_idle_s`，在實際 UART RX 靜默滿額後處理隱藏 console lock；已有 shell prompt 不送 secret，CFE prompt 不送 probe，缺來源以 `CREDENTIALS_UNRESOLVED` 停止。
- Attach、recover、自動 reprobe 與 reboot recovery 支援只需 console unlock 的憑證；以獨立 nonce 輸出確認 READY，提供不含 secret 的解鎖時序日誌。
- 精確識別 `echo b > /proc/sysrq-trigger` 的立即 reboot，其他 profile 保持既有 boot quiet 行為；以 PTY 覆蓋實際 RX 靜默與各 recovery 入口。

### Changed
- Rust CLI 的 `cmd submit`、`file push`、`file pull`、`device release` 與 `session interactive-open` 對齊 #240 來源檢查：拒絕 daemon 保留的 `system` 前綴，接受 bare `human` 並保留原始 RPC 參數，空白判定遵循 Python `str.strip()`；錯誤輸出與 Python CLI 逐位元組一致。
- Rust CLI 的 `cmd submit` 新增 `--expect-reboot`，互動模式拒絕訊息與 Python CLI 對齊，並只在旗標啟用時向 `command.submit` 傳送 `expect_reboot: true`。
- `install.sh` 改為安裝 Rust bundle（OD-50）：預設從 GitHub release 下載 `serialwrap-<版本>-linux-x86_64.tar.gz` 與 `SHA256SUMS` 並驗證（未給 `--version` 取最新 release；雜湊不符或缺列即失敗、不執行 setup），或以 `--bundle <目錄或 .tar.gz>` 離線安裝，解到暫存目錄後執行 `<bundle>/bin/serialwrap setup` 並回傳其 rc。安裝前檢查 x86_64、glibc ≥ 2.39 與 `/usr/bin/python3.12`，不符時 rc=2 且不改動任何東西；偵測到舊 pipx 安裝時提示可 `pipx uninstall serialwrap`（不自動移除）。pipx 安裝路徑退役，README 安裝章節改以 `install.sh`／bundle 為主要方式。
- `mkbundle.sh` 接受呼叫端指定的 `CARGO_TARGET_DIR`，並只在 `--dev` bundle 啟用 `sw-cli/test-fakes` 更新測試鉤子；正式 bundle 不含該 feature。Cargo L1 凍結清單排除 ignored 與 `cap_*` 測試，完整執行報告仍保留 ignored 結果；cfg 邊界檢查器不設原生平台測試例外，POSIX／Windows 測試改由 pytest 明確驅動。
- 修正 Rust 重構 P0 階段盤點出的文件與註解勘誤，行為不變：`SKILL.md` 的 `file push` 預設 chunk 改為 512、`file pull` 省略 `--local` 時寫入 daemon 工作目錄並附 `local_path`、event counter 與 event log 改述為 `STATE_DIR/events`（非 tmpfs）；`README.md` 的事件規則僅讀 `*.json`、stdin payload 欄位更正為 `selector`／`matched_at`；`docs/design-event-trigger.md` 改述飽和時丟棄新 fire、`match_skipped` 的 4 種 reason、`matched_line` 與 `bridge_generation` 的實際值；`CLAUDE.md` 補上 CLI `sort_keys=True`、動態 session 不套用 `defaults.log_dir`、passthrough 的 probe 由 `ready_probe` 決定，並補充隔離實例需同時設 `SERIALWRAP_BY_ID_DIR` 與 `SERIALWRAP_BY_PATH_DIR`；`docs/serialwrap-spec.md` 更正 Windows 走 TCP loopback。同時新增 `contracts/p0_row_coverage.yaml` 與規格勘誤節，並以 `tests/test_contracts_doc_errata.py` 防止勘誤回退與 P0 列漏登。
- 為盤點時沒有任何測試斷言的 error_code 與 session last_error 補上 Python 基線特徵化測試（framing 位元組、alias、console、file transfer、bench、service、lock 等），使每個生效碼都有契約測試。
- 新增 `contracts/daemon_logging.yaml`（daemon logging 去向、等級、格式與全部訊息模板）與 `contracts/golden/last_error/transport_stall_hint.json`（TRANSPORT_STALL detail 位元組級 golden），並以特徵化測試凍結 config 載入的已知 quirks（錯誤分流、login_regex 預設值、templates 只取最後一檔、字串 "false" 的 truthiness），供 Rust 重構對照。
- `.project-policy.yml` 宣告 OD-06 診斷碼文件覆蓋設定（抽取命令、說明文件、條目格式）、以 R-26 同步 SKILL 受管區段、將 `contracts/**` 納入 code_paths，並在 preflight 加入 `python3 -m tools.contracts check`；CLAUDE.md 新增契約治理政策段。
- pytest 註冊 core_portable／posix_only／windows_native 三種平台 marker 與 memory_only／process_rpc／posix_pty／windows_com／physical_uart／supervisor_runtime／interactive_desktop 七種資源 marker，逐檔標註既有測試，並以 AST 稽核測試防止漏標、誤標與 core_portable 平台 SKIP。
- 新增 C13 與 R-27 共用的語意對等 fixture 與測試，確保契約驗證器與 paulsha-conventions 規則具有一致的覆蓋判定行為。
- WAL 與 mirror 改為常駐 handle 並逐筆 flush，關閉時同步後釋放。mirror 寫入失敗只重試 mirror，不再重複寫入同一 seq 的 WAL 行。Windows 新寫入 WAL 行尾與 mirror 內的換行由 CRLF 改為 LF；`health.status.wal` 新增 `unhealthy_reason`。
- F12 `f12-wal-path-live` 與 L3 `p0-wal-live` 改以讀回含 marker 的新增 WAL 紀錄並驗證 CRC 判定活性，不再依賴 mtime。
- 新增 Stage 0 Python 基線凍結值擷取與 S1-W WAL 寫入微基準工具。
- 新增 Stage 0 行為變更的實機回歸 case（F10 `f10-release-drain-receipt`、`f10-release-aborts-inflight-command`，F5 `f5-deferred-dropped-after-reboot`；擁有者開立 issue 前以 `pending_issue` 標示待補），並新增 Windows WAL／EDR Spike 3 腳本、release 持久化前後 kill、Windows remote 三拓樸與 Spike 1 虛擬 COM 資格的實機程序 runbook；隔離實例下 `SERIALWRAP_TEST_KILL_AFTER_SAVE` 測試鉤子僅於 release 持久化落盤後生效（建構子不觸發），`SERIALWRAP_TEST_PAUSE_BEFORE_RELEASE_SAVE` 提供 commit 前的確定性暫停點；非隔離實例只寫警告。
- 新增 Stage 0 共用測試替身、TX 結果純型別、平台條件 skip，以及 Windows 原生 pytest runner 與 JUnit 摘要。
- 同步 OD-14 對外文件：`session attach`／`session recover` 失敗時 `error_code` 固定為 `SESSION_NOT_READY`，原診斷值改由頂層 `last_error`、`last_error_detail` 回報；`device release` drain 逾 3 秒改回 `DRAIN_STALLED`（RECOVERING，不得交接）；`platform=passthrough` 不 login、不 probe，靜默 30 秒自動 READY 並建議以 `--completion-regex` 指定完成條件；UDS socket 維持 `0660`（可用 `SERIALWRAP_SOCKET_GROUP` 指定群組）。同步 README（英文與繁體中文）、`docs/command-completion.md`、CLAUDE.md、兩份 SKILL 的未受管段落，並新增 passthrough 實機回歸 case `pt-quiet-ready`（待擁有者開立 issue）。regression case 對帳密解析終態改以 `last_error` 判定。
- `device release` drain 超過 3 秒或 handle 關閉回條失敗時回新錯誤碼 `DRAIN_STALLED`，並附上 `drain_stalled` 與 `drain_timeout_epoch`。release 仍可能在背景完成；請在有限等待內以 `session get_state` 確認狀態為 `RELEASED` 後再交接。等待期限內仍為 `RECOVERING` 時停止重試並交由操作員檢查；期間勿重開裝置。release 尚未完成時，`session attach`／`session clear` 仍回 `SESSION_RECOVERING`。
- 依 OD-14 登記 SC-34、SC-35，撤回 SC-08，擁有者確認清單 #1～#7 全數裁決；放寬 `tools/contracts/catalog.py` 的 `owner_item` 驗證為 ≥1 的整數。
- `session.attach` 與 `session.recover` 失敗時固定以 `SESSION_NOT_READY` 作為 `error_code`，原有診斷值改由 `last_error`、`last_error_detail` 回報。
- 依 OD-14 #3 撤回 P1 的 SC-08 權限變更：POSIX Unix socket 維持 `0660`，可用 `SERIALWRAP_SOCKET_GROUP` 指定群組；新建執行期目錄沿用 process umask。
- 新增可指向 Python 或 Rust artifact 的 CLI 黑箱契約測試框架，BB-proc 套件改讀受測 artifact 選擇器。
- 新增 Windows GNU interop 執行器、逐案 Cargo L1 報告、匯入 DLL 檢查、黑箱 A/B 執行與 100 次啟動檢查；黑箱基線支援固定 CPython 3.12.3。
- 新增 A/B 比較器（ab_compare.py）、A/B 黑箱執行腳本（ab_blackbox.sh）、Stage 1A gate 判定器（stage1a_gate.py）與驗收鎖檔（cases.lock.json、l1_required.lock.json），並更新 README 相關建置與驗證說明。
- 新增 Rust CI workflow（Linux 原生與 Windows GNU 交叉檢查、GitHub 託管 Windows L1、自架 COM bench 限 label 或手動、排程觸發）；tests.yml 的 Python 釘為 CPython 3.12.3。
- 新增 Agent 權限模型文件（§10.3）、Windows 安裝更新回滾文件與權限阻斷驗證工具（verify_agent_perms.py），並同步 README 雙語段落與 SKILL 錯誤碼受管區段。
- 建立 Stage 1B（P4）管理面的介面骨架與測試替身：`sw-pal` 的 `Platform`／`Capabilities` 超集（`ClientPlatform`、`ClientCaps` 保留別名）、`ServiceCtl`／`ProcScan`／`ProcessTunnel`／`RegistryView` 簽章、`fakes` 組裝點替身與 `TestEnv` 測試支援模組；`sw-cli` 的 8 個委派群組（`daemon`、`service`、`supervision-mode`、`remote`、`connect`、`benches`、`setup`、`doctor`）補上宣告式 parser 與 Rust-only 旗標（`supervision-mode set`、`setup --windows-task／--windows-service／--rollback`）及其 help golden；新增黑箱 stub、委派哨兵、P4 案例綁定映射表與 `check_p4_cases.py`。執行期路由仍由 `DELEGATED_GROUPS` 決定，行為不變。
- 新增 windows-task Spike 2 程序、腳本、證據 schema 與判定器，補齊 Windows Task Scheduler 監管與遠端 Live E2E 驗證程序。
- 清空 Stage 1A 委派集合（20 個頂層群組全部由 Rust 原生承接）並承接終端類操作（console-attach／detach 及 serialwrap-minicom 端到端驗證）。
- Stage 1 出口 gate 的會計與來源修正（S1X）：擁有者機台相依的 cargo 列（`cap_*` 與 `windows_switch_running_exe_rename`）不論是否在凍結鎖內，未執行時一律列為 BLOCKED-OWNER，不再靜默消失；pytest JUnit 必須帶 HEAD、`SW_REQUIRE_CARGO=1`、`git_clean=1`（工作樹含未追蹤檔乾淨，排除 `target/`）、以 pytest 實際生效設定（`effective`：keyword、markexpr、deselect、ignore、maxfail、collectonly、lf、ff，已涵蓋 `addopts`、`PYTEST_ADDOPTS` 與合併短旗標）判定未縮小範圍，以及涵蓋 `tests/` 的 argv provenance（`scripts/rust/junit_provenance.py`）；spike3 證據須 `artifact.git_clean=true`（`spike3_win_wal.py` 產出，schema 新增 `git_head`／`git_clean`）；spike3 Windows WAL 證據（`win-wal-av-*`）依 schema 與 git_head 讀入，EDR 未知不得 PASS。`func-test/runner.py` 的 `compare: none` 以斷言步驟全數 PASS 定義 gate_eligible，平台不適用的 step（`platforms`）記為 not_applicable 且不計 PASS；結果輸出結構化 `not_applicable_steps`、`na_only_gap`，gate 僅將「缺口純為 n/a」的列排除於阻擋之外，PASS 須由其他平台列 PASS＋eligible 提供；INSUFFICIENT／SKIP 對映 evidence-insufficient，不再記為 FAIL。`capture_cli_help.py --out` 不再改寫受版控的 `contracts/cli_help/_meta.json`。計畫 04／05／03 的 L1.5 指令改為 `--mode bridge`（提議待 OD-S1X-03），docker Rust-CLI L1.5 宣告為 BLOCKED-PREREQ。
- 依 OD-17（擁有者裁決，2026-10-22）將 mkbundle 相關的 `#[ignore]` cargo L1 列改由 pytest 替換登記：新增 L1 集合 `s1_pytest_full`（linux，selector 為 Stage 1 pytest 全套 `-q tests/ -p junit_provenance`），收錄 `tests/test_rust_mkbundle.py::test_mkbundle_respects_cargo_target_dir_override` 與 `tests/test_rust_release_manifest_schema.py::test_manifest_schema_accepts_new_optional_fields` 兩個替換案例（兩者內含 `--ignored --exact` 驅動並斷言 `1 passed`），再逐名移除 `s1a_cargo`／linux、`s1b_cargo`／linux、`s1b_cargo`／windows 中對應的 `real_mkbundle_dev_output_verifies` 與 `mkbundle_respects_cargo_target_dir_override` 列（共 4 處、2 個唯一 nodeid）。`tests/acceptance/regen_lock.py --l1-add-only` 全程 add-only，移除以 `--allow-removal` 逐名核准；`.github/workflows/tests.yml` 與 `tests/test_resource_report.py::test_workflow_ci_l1_gates` 的核准清單同步。

  Stage 1 出口 gate（`scripts/rust/stage1a_gate.py`）新增 `s1_pytest_full`／linux 列：報告讀 `<--l1-results>/linux/pytest-full/resource-report.json`，junit 取 `--pytest-junit-report`，每個凍結 nodeid 須在通過 provenance 驗證的 JUnit 中恰出現一次且為 passed（CHG-S1X-OD17-GATE-01，收緊，未新增放行規則）；缺報告、集合不存在、INSUFFICIENT 或 INVALID 一律為證據不足，FAIL 仍為 FAIL，未新增放行規則。`check_p4_cases.py` 未接線，以避免循環依賴。尚未執行 Stage 1 pytest 全套，故該列在產生報告前不得標為 PASS。
- 依 OD-18 收斂 Stage 1 P4 證據閘門：平台不適用的（案例, 平台, 節點）組合不再要求該平台 rust PASS，但僅限 `check_p4_cases.py` 內 15 列核准清單（`APPROVED_NOT_APPLICABLE`），實算不適用列與清單不一致即 FAIL（待擁有者核准）；每個必要案例仍須至少一個平台有 rust PASS，不適用節點出現紀錄仍計為 FAIL。Windows dev bundle 的 `current-release.json` 指標 `dir` 一律以正斜線 `versions/<V>` 表示（launcher 拒收含反斜線之 dir），計畫 04 Task 17 與 `win-blackbox.ps1` 同步修訂；讀取端仍相容舊反斜線指標。
- 登錄擁有者 OD-34～OD-44，新增 DF-20～DF-22，並使 Slice 2.4 計畫的承接率斷路器使用切片開始時凍結的三週觀測窗口。
- S1X G5（sc20-daemon-restart）：`tests/contract_blackbox/test_cli_mgmt_daemon.py::test_daemon_restart_ab` 補上 P0 T14 規定的唯一平台 marker `posix_only` 與資源 marker `process_rpc`（依賴 `/proc` 與 `sh`，Windows 由 cargo `mgmt_daemon::restart_*` 承接 sc20）。該節點因此被 Linux `s1b_20groups` selector（`-m "core_portable or posix_only"`）收集，原先為「兩平台凍結 selector 皆不收集」而一律 FAIL 的狀態解除。

  L1 凍結鎖 `tests/acceptance/l1_required.lock.json` 以 `regen_lock.py --l1-add-only` 於 `s1b_20groups`／linux 新增該 nodeid（新增 1 筆、移除 0 筆）；收集輸入限定為既有鎖定節點加該節點，逐字取自實際 `--collect-only` 輸出。windows 集合未變動。未放寬任何 judge、check 或斷言。

  同步調整 `tests/test_check_p4_cases.py::test_pass_for_node_outside_every_selector_is_rejected`：原以 `test_daemon_restart_ab` 作為「兩平台皆不收集」之例，該前提因本變更不再成立，改用仍無平台 marker 之 `test_daemon_start_ab_conflict`，斷言不變。
- Stage 1B 20groups 委派 sentinel bundle 改為扁平佈局（PENDING-OD-S1X-20GROUPS-LAYOUT 選項 (i)）：`scripts/rust/mkbundle.sh --delegate-sentinel` 的組成與 dev bundle 相同（`bin/serialwrap`、`bin/serialwrapd`、`py/sw_core`、`py/serialwrapd.py`、`SHA256SUMS`、`release-manifest.json`），僅將 `python_cli_delegate.entry` 改為 P4 sentinel（非委派守門：任何漏網委派都寫入 `DELEGATED` marker 並 exit 97）；stage 仍為 `rust-1b-dev`。組裝程序抽為 `assemble_bundle` 由 dev 與 sentinel 共用。`SHA256SUMS` 涵蓋包含 `.mkbundle-owner` 在內的全部檔案（僅排除 `release-manifest.json` 與 `SHA256SUMS` 本身；本段原述之排除已由 `rust-s1x-sentinel-checksum-owner-marker.md` 取代）。

  測試端：`tests/contract_blackbox/test_cli_mgmt_doctor.py::test_doctor_ab_version_pairing_in_bundle` 標 `pidns_rig`，host 上其他 serialwrapd 造成的 pid 計數不穩由隔離 namespace 排除（測試斷言不變）。plan 05 Task 16 Step 4 的 20groups 命令補 `SERIALWRAP_DAEMON_EXE` 並於執行前移走既有 ab-suite 輸出。整段重跑證據尚未取得（見 `owner-decisions-addenda.md` CHG-S1X-OD16-OPEN-01 (e)）。
- Stage 1 出口驅動腳本與計畫命令修正（S1X G2）：新增 `scripts/rust/stage1_exit_driver.sh` 作為 Stage 1A＋1B 一併出口的可重現入口。自測報告改以 `tools/uart_stdio_bridge/APPROVED_REVISION.json` 的核准 tree（c4c22c0e）挑選（`selftest-linux-20261022`、`selftest-windows-20261022`），找不到即非 0 結束，不再退回 tree 9eaed6de 的舊報告；`SW_BUNDLE` 明確 export；完整 pytest 改為唯一一次，並於 1B 證據登記與 `check_p4_cases` 之後執行（`SW_RESOURCE_REPORT` 寫入 `l1/linux/pytest-full/`，供 gate 第 7 列）；register 帶入 Windows CLI 與 junit；Windows L1.5 改接 G3 wrapper `win-func-test.sh`（帶 `--bundle <OutDir>/bundle` 與 `--selftest-report`，不帶 `--case`）、spike3 改接 `win-spike3.sh`（`--evidence-dir <run>`，單次執行四案，證據寫入 `<run>/spike3/<case>.json`），gate 帶 `--l15-report windows=` 與 `--spike3-evidence`；未設 `SW_EDR_*` 時 spike3 為 evidence-insufficient（整體 FAIL），非 BLOCKED-OWNER，驅動啟動時警示；既有 `target/p4-evidence` 與 `p4-bench-*.json` 於開頭整個搬到證據目錄（搬不刪），並以 mtime 檢查各報告產生於本次開跑之後（`cp -p` 保留來源時間）；報告路徑一律取工具輸出的 run_id，不以 `ls -t` 猜測；補跑 plan 05 Step 4 的兩步 bench（隔離 throwaway serialwrapd 與 bb_stubd）；移除重複的 `pytest_final` 與同一 HEAD 的重複 cargo 測試。plan 04 Task 19 Step 5 與 plan 05 Task 16 Step 4 已附 S1X 修訂說明。
- Stage 1 systemd docker 實跑基底 pin 變更（OD-16 (5)，解除 BLOCKED-PREREQ-S1X-04）：`tools/docker/systemd.Dockerfile` 的基底由 `debian:12-slim`（glibc 2.36）改為 `ubuntu:24.04@sha256:68ee22004a9109b44973313b02ff7b1de250f1de0f5ecb628d73f579aaff33ac`（glibc 2.39，與 host 建置一致；Python 3.12.3）。digest 取自 `docker buildx imagetools inspect ubuntu:24.04` 的 index digest。apt 來源改為 Docker 官方 `ubuntu noble` 套件庫，`docker-ce-cli` 釘為 `5:29.8.2-1~ubuntu.24.04~noble`；新增 `python3-yaml`（bundle 的 py 執行環境以 `--system-site-packages` 建立，daemon 以 `-I` 啟動，須由系統 site 提供 PyYAML，與 host 的 `python3-yaml` 同源）；image 內預設 UID 1000 的 `ubuntu` 使用者先移除，以容納測試使用者 `swtest`（UID 1000）。原因：`test_update_systemd_exit1_not_relaunched_l15` 於 debian 基底下因 host 建置的 Rust 二進位需 `GLIBC_2.39` 而失敗（`GLIBC_2.39 not found`）。本 pin 同時影響 `scripts/docker/run-l15.sh`（其 build 步驟亦建置 systemd image）與 `run-systemd.sh`；`tools/docker/serialwrap.Dockerfile` 未變更。

  同輪於 `scripts/docker/run_systemd_container.py` 的 `_run_update_exit1` 修正 harness 缺陷（非測試斷言變更；未放寬任何判定）：(1) 初次 `setup --user` 後以 `service restart` 啟動受監管 daemon 再等待 READY，與 `systemd_container.initialize_supervised` 相同（跨模式 setup 只註冊 unit）；(2) bridge 建立的 PTY slave 交給 swtest（`serve()` 既有做法）；(3) `_read_daemon_status` 的 `REPO` 改用 `systemd_container.REPO`（原為未定義名稱）；(4) `_holder_pids` 改為 root 與 daemon 使用者兩輪 `/proc` fd 掃描取聯集，仍無法讀取的現存行程拋出 RuntimeError（fail-closed）。原掃描以 root 執行，容器 root 無 CAP_SYS_PTRACE，讀不到 swtest 行程 fd 表，`OSError` 被吞為「無持有者」，會使 holder 判定恆真。

  實跑證據：`tests/contract_blackbox/test_cli_mgmt_update.py::test_update_systemd_exit1_not_relaunched_l15` 1 passed（report verdict PASS、`evidence_layer: "L1.5-docker"`、producer `run-systemd.sh`、old daemon exit 1、NRestarts 0、holder marks 成對、current release 0.4.1）；`scripts/docker/run-systemd.sh --scenario hold` 亦 PASS。
- 新增 Windows 原生 CPython 3.12.3（embeddable）擷取的 argparse help／usage／錯誤 golden：`contracts/cli_help/windows/` 共 14 筆情境（`--help`、`profile test --help`、10 個錯誤情境，以及 `test_platform_oracle_exists_and_boundary_values_are_native` 強制要求的 2 個平台 oracle 邊界值 `boundary_socket_connect`、`boundary_endpoint_connect`）與 `_meta.json`（`python_version` 3.12.3、擷取時的 git revision）。計畫字面為 12 筆；多出的 2 筆由該測試與凍結 lock 直接要求，須由審查者確認。`scripts/rust/capture_cli_help.py` 補 Windows 擷取可攜性：以擷取用直譯器執行 CLI、子行程輸出以 UTF-8 解碼、golden 一律寫為 LF、固定 env 與黑箱測試 `_env` 一致（`/golden/...`），新增 `--git-revision`，且 Windows 擷取不再改寫共享的 Linux `contracts/cli_help/_meta.json`；Linux golden 位元組不變。

  oracle 變更：新增 Windows cli_help oracle（規格 §0.4），須由非實作者的審查者核可後方可凍結進 `s1a_blackbox.windows`。
- Stage 1A 出口 G3 的 Windows 證據產生器：新增 `scripts/rust/win-func-test.sh`（以 WSL interop 在 Windows 本機 staging 執行 `func-test/runner.py --mode bridge --scenarios --daemon-com COM20 --bridge-com COM21 --transport-mode virtual_com0com`，產出 `--l15-report windows=` 來源）、`scripts/rust/win-spike3.sh`（以同一套 staging 執行 spike3 四案 `win-wal-av-rotate`／`win-wal-av-unlink`／`win-wal-av-reader-handle`／`win-wal-f12-progress`，產出 `--spike3-evidence` 來源），以及共用的 `scripts/rust/win-stage-lib.sh`（HEAD 子集 staging、以 PID＋起始時間監管 Windows 子行程）。EDR 參數只透傳呼叫者提供的值，wrapper 不自填；COM 僅限 COM20:COM21。新增 `tests/test_rust_win_func_test.py` 以靜態與 `--print-argv` 斷言 argv、COM 範圍、EDR 透傳與拒絕路徑。本變更不改 runner、spike3 工具與 gate 的判定規則。
- 收緊正式 bundle 的 `test-fakes` 守門（cargo argv 的 `--features`）、L1.5 等待測試（LF 寫入前不得返回），以及 changelog fragment 的 policy_check 解析。README 的 0.3.x 升級步驟改為 OD-48 已可在 daemon 執行中升級；可觀察變更表更正 Rust CLI 已接受 `--expect-reboot`。
- `uart_stdio_bridge` 核准 tree 更新為 `dde967aa…`（外層第 4 輪兩位非實作者審查皆 `BRIDGE: APPROVE`）；`s1x-bridge-review-3.md` 標明來源無法核對的舊核准原文不採信，新增第 4 次送審審查原文作為 `review_ref`。
- 收緊 L1 凍結鎖的移除核准粒度（行為變更僅限測試閘門工具）：`tests/acceptance/regen_lock.py` 的 `--allow-removal` 改為 `set_id:platform:nodeid` 三元組，裸 nodeid 與非法格式以用法錯誤（exit 2）拒絕，`--check --base` 與 `--l1-add-only` 皆逐三元組比對。CI 之 `--allow-removal` 清單與釘定清單同步改為 545 筆三元組，逐筆對應真實移除事件（OD-16 (1)(2)、OD-17、既有 Linux 占位與舊裁決），不新增任何放行。`tests/test_rust_bench_tools.py` 之三個 pid namespace／`/proc` 測試移至 `tests/test_rust_bench_tools_posix.py`（模組層 `posix_only`，函式名稱不變）以修正平台分類。
- Stage 1 出口 G5 黑箱 L1.5 oracle 修正（test oracle 變更；審查狀態：待兩位非實作者審查，未放寬任何斷言）：

  - `tests/contract_blackbox/test_cli_mgmt_l15.py`：`test_restart_no_reopen_before_handoff`、`test_restart_no_stale_console_replay` 的 holder 交接判準改為 restart 期間背景取樣（`bb_l15.HolderObserver`），斷言取樣中新舊 holder 不得同時存在，且舊 holder 最後一次釋放不晚於新 holder 首次開啟（`bb_l15.assert_holder_handoff`）。Before：操作完成後才以 `wait_holder` 探測並依測試自身的呼叫順序寫入 `closed`／`opened` 標記再比較，因此即使新舊 holder 重疊，`old_close < new_open` 仍必然成立（假綠）。After：取樣自操作開始前即進行，取樣起點須已見舊 holder，重疊即 FAIL；`control.ndjson` 的 `opened`／`closed` 標記改為依取樣邊緣回放，僅供留存、不作判準。
  - `tests/contract_blackbox/bb_l15.py`：`run_nodeid_in_pidns` 的子 pytest exit status 非零一律回 `failed`，診斷保留 exit code 與 stderr／stdout 尾段。Before：`del returncode` 丟棄 exit status，僅憑單筆 JUnit 判定，子行程以 exit 1／3 結束而 JUnit 為 passed 時會被判為 PASS（例如 conftest live guard 以 `session.exitstatus=1` 回報的失敗）。
  - 新增 `tests/test_bb_l15_holder_observer.py`（含刻意重疊的負向測試，oracle 必須拒絕）與 `tests/test_bb_l15_pidns_exit.py`（stub 子行程回歸）。
  - 限制：取樣為 polling（單次掃描約 15–30 ms，觀測期間約佔一個 CPU 核心的大部分），短於一次掃描週期的瞬時重疊無法被觀測；判準為「已取樣到的重疊不得存在」，不宣稱完備。
  - 案例名稱與數量不變；`s1b_20groups` 之 nodeid 未改動。新增 nodeid 之 add-only 登記另由 G8 處理。
- OD-19（2026-10-23）端點防毒驗收改為與防毒產品無關（S1X）：Windows WAL 的 rotate 與 unlink 遇共用違規（ERROR_SHARING_VIOLATION）或存取拒絕（ERROR_ACCESS_DENIED）時改為有上限的退避重試（10／50／200 ms），仍失敗者進入延遲佇列（1 s 間隔、非阻塞，於後續 append 或 `tick()` 重試直到完成），寫入路徑不持鎖睡眠且不因輪替阻塞；`health.status` 的 `wal` 新增 `rotate_retry`、`rotate_deferred`、`deferred_delete_pending` 三個整數觀測欄位（不改 `healthy`）。新增 `scripts/stage0/av_sim.py` 模擬防毒持有（不含 FILE_SHARE_DELETE、seed 可重現、10～500 ms）作為可重現的故障注入；spike3 改以 av_sim 注入與 `binary_integrity`（執行檔前後存在、sha256 不變、啟動未被拒）判定，防毒產品名與狀態改為工具唯讀查詢的資訊欄位，`--edr-*` 自填參數與 `SW_EDR_*` 已移除，`stage1a_gate` 的 spike3 判準隨之改為 binary_integrity。

  接線與收緊（2026-10-23 審查修正）：`SerialwrapService` 的 DeviceWatcher 週期回呼改為先 `WalWriter.tick()` 再 `reconcile_readiness()`，使延後輪替在無新寫入時仍會完成；tick 驅動的現行檔輪替完成時寫入 `WAL_ROTATED_AFTER_DEFERRAL` META（維持現行檔存在與重啟後 seq 續接）。`AdmissionGate` 僅撤銷由交接自身建立的凍結。spike3 gate 收緊為逐 subject 重算 sha256、要求 `grabs ≥ 1`、`launch_error == none`，且 oplock 變體未實作（`not_implemented`）時不得 PASS（`oplock_not_covered`）。producer 現記錄每次 `WalWriter.append` 毫秒耗時；缺少有效樣本不得 PASS，上限未經 owner 裁決時維持 BLOCKED-OWNER。WAL 輪替持續 deferred 時每 60 秒最多再告警一次。
- `file.push`／`file.pull` 傳輸中遇 drain、bridge 世代過期或取消時，改依擁有者裁決 OD-62（比照 BC-03）回應：本次傳輸尚未寫出任何 byte 回 `FLUSHED_BY_RECOVERY`（可在 READY 後重送），已寫出 ≥1 byte 回 `COMMAND_ABORTED_IN_FLIGHT`（不得自動重送），push 附 `chunks_sent`／`chunks_total`；0.3.2 在這些情境回 `TRANSFER_TIMEOUT`。「已寫出」以整段傳輸共用的操作 permit 累計。同步 `contracts/rpc_schema.json` 兩方法 `errors`／`error_order`、`contracts/error_codes.yaml` 兩碼 scope、BC-03／SC-04 `compatibility_impact` 與 SKILL 受管區段（S1X-a-4 第 2 輪）。
- 契約補記 OD-63 佔位 session 的兩個既有行為（編排者裁決 S1X-a 第 3 輪 SPEC-GAP 1、2），程式不變：`contracts/rpc_schema.json` 的 `session.bind` result 比照 `session.attach` 的 RELEASED 分支補 `released`、`recommended_action` 屬性與 `x-order`，side_effects 的一般路徑一筆加 x-condition 排除佔位，另補一筆佔位早退項（佔位不離開 RELEASED、無其他副作用），`x-catalog-revision` 依 P0 規則遞增（rpc_schema 14→15；file.* META 說明同輪修改的 wal_meta_events 4→5）；DF-04 的 compatibility_impact、`openspec/specs/device-handoff/spec.md` 的 OD-63 情境與 README（中英）補述佔位 `session bind` 的回應，以及佔位開埠失敗且無 passthrough fallback template 時不留列（`device attach` 回 `SESSION_NOT_FOUND`）、`_pending_com` 保留原 COM 至裝置拔除或 daemon 重啟，之後依 dynamic 規則重新分配 COM。
- 補上游 agent skill（`sw_core/assets/skill/SKILL.md`）三處過時或缺漏，並同步 README／`docs/serialwrap-spec.md` 中同樣不準的句子；不改程式行為，每個數字與行為皆對照 `session_manager.py`、`config.py`、`setup_cmd.py` 核實。

  - `cmd submit` 的期限語意：總期限是 `--cmd-timeout`（命令一直有輸出也一樣會到點進恢復）、靜默上限是 `min(--cmd-timeout, 30s)`；`--expected-duration` 只延長總期限、不延長靜默上限，舊文「暫停 prompt timeout」不成立，已更正。逾時後非 human 來源依序送 Ctrl-C、Ctrl-D（各在 `min(--cmd-timeout, 2s)` 內比對 prompt），Ctrl-D 打在已登入的 shell 等於登出，開機靜默窗內不送。建議長時間或會靜默的命令在板上以 `setsid` 丟背景再輪詢；`--mode background` 與 `line` 共用同一段等待邏輯，不是長命令出口。
  - boot quiet window 補 `boot_done_regex`：命中 `login_regex`、`prompt_regex`、`boot_done_regex` 任一即解除（尾行為 `bootloader_prompts` 例外），三者都不中才等滿 180s；prplOS askconsole 要靠此欄位。`serialwrap setup` 不覆寫既有 profile，舊安裝需手動補欄位並重啟 service。
  - `--completion-regex`：指向 `docs/command-completion.md`，補要點（行首錨定、數字 RC 加獨立 END 行、每次換 nonce、上限 1024 bytes、不匹配空串）；它只換掉「等什麼」，總期限、靜默上限、逾時恢復語意不變，reboot 仍走既有 recovery。
  - README 長命令範例原把全域 `--timeout 300`（RPC 等待秒數）寫在 `cmd submit` 之後，argparse 回 `unrecognized arguments` 直接拒絕，改為 `--cmd-timeout 30 --expected-duration 300`；`docs/serialwrap-spec.md` §6.5／§14 同步更正。

### Fixed
- 修正 `brcm-template` 漏配帶前導 space／tab 的 BDK `>`／`#` 提示符，避免正確帳密下仍發生自動登入與 READY 確認逾時；保留行首錨定及 banner 裝飾線排除，並新增直接載入出貨 YAML 的 regex、登入流程與自動偵測回歸測試，以及 TestPilot 實機重開機自動登入 case。
- 修正 #224 TestPilot 實機 case 的 WAL 分頁判定，並讓 Windows TestPilot 可在既有 serialwrap broker 上執行單一 BRCM 重開機登入回歸 case；保留版本、doctor、WAL、READY 與 benchlock 前置檢查，其餘 POSIX 專用 case 在 Windows 明確略過。
- 修正 console unlock 空行回應晚於一秒、於第二次 RX 靜默等待到達時仍送出解鎖值的問題；送 secret 前重新檢查此次空行後的新 RX，包含 prompt 後緊接非同步 log，已解鎖時只驗 nonce。加入真 PTY 延遲回覆回歸測試（#229）。
- bundle CLI 被複製離開 `release-manifest.json` 時，仍以編譯期印入的 Python daemon 程式碼指紋回報 `--version` 與 setup `daemon_code`，與 Python 基線一致。開發建置維持占位、不謊報指紋；manifest 缺欄位或損壞時不改用編譯期值。
- `doctor` 的 `version_pairing` 在 release manifest 的 `components.daemon.code_fingerprint` 不是 12 位小寫十六進位時，回報該欄位自己的 key，不再落成 `unreadable`。缺欄的舊 manifest 仍略過。
- Rust CLI 的一般 RPC、event 與 daemon status 警告路徑接入共用 release manifest 程式碼指紋來源，在 daemon 程式碼指紋不符時輸出警告並保留既有錯誤行與 exit code。
- 補齊 Rust CLI 正式 setup 入口的指紋重啟跳過回歸，鎖住 Python 基線的 action、原文 hint 與判定優先序，並驗證 flash 未帶 force 時在物化前拒絕，以及 --no-restart 仍保留模式轉換的 stop／start、不得追加 restart 或指紋輪詢。既有產品接線已符合這些行為，本次僅新增測試。
- 升級驗證改依 Python 基線指認 `--version`：純版本或附 12 位程式碼指紋都算該版本，版本號仍須整段相等，入口切換與 pipx 備份條件不變。
- 修正非同步 reboot（prplOS／OpenWrt 的 `reboot` 在 shell 重印 prompt 後才慢慢關機）後，關機中的舊 shell 回應 READY 確認 probe 的 nonce，讓 READY 在板子重開前就被確認（stale-READY）、#162 防線被繞過的問題。過去 `_handle_reboot_command` 在 2 秒內 prompt 回來時只清 TX 靜默、保留 `ready_reconfirm_pending`，但 quiet 一清，readiness reprobe 在 RX 閒置 3 秒後就送 `\n`＋`echo __READY__<nonce>`，舊 shell 照常應答，`confirm_ready()` 清掉 pending，agent 命令因此通過 gate、落進關機中的系統（讀到舊 boot_id 或被重開打斷）；IB8 實機 8 次單獨 `reboot` 的 WAL 都在 +3.1～+6.3s 發生，而 U-Boot banner 要到 +16.9～+25.9s 才出現。現在判定為非同步 reboot 後，確認 probe 要等 RX 出現 boot banner（沿用既有 `detect_boot_banner`，不寫死平台字串）才送；寬限 `BOOT_EVIDENCE_GRACE_S`（60s，約最慢觀測值的 2.3 倍）內都沒看到 banner 則視為板子其實沒重開，照常確認，不卡死。等待期間 agent 命令維持可重試的 `AUTOBOOT_QUIET`，`session list` 新增 `boot_evidence_wait_remaining_s`；`READY_RECONFIRM_MAX_S` 的有界上限、`READY_UNCONFIRMED` 終態、自發重開機與 human 來源的 reboot 路徑不變。
- 將 Windows Task Scheduler throwaway 長跑 allowlist 限定為專用 COM24，並保留 COM20:COM21 與 COM22:COM23 供其他原生 gates 使用。
- 修正 Docker 升級驗證 driver（`scripts/docker/run_upgrade_container.py`）在 on-demand 模式的預熱競態：0.3.2 的 `daemon stop` 先回應、行程稍後才結束，driver 立即 `daemon start` 會得到 `DAEMON_ALREADY_RUNNING_ELSEWHERE`，之後沒有 daemon，使 `seed_user_data` FAIL、`legacy_handoff_direct_setup` INSUFFICIENT。現在每個 `daemon stop` 之後（基線預熱、停舊後 setup、install.sh 前、手動降級、重新升級），先有界等待舊 daemon 行程樹結束、socket 移除，才執行下一步；逾時該步驟判 FAIL，等待結果記錄於 `detail.stop_wait`。判定與必要檢查不變。
- Docker 升級驗證（`scripts/docker/run-upgrade.sh`）自建的 0.4.0 bundle 改比照 release workflow 的 `publish-linux-bundle`：先確認主機 `/usr/bin/python3.12` 可執行、實體位於 `/usr/bin` 且版本符合 `contracts/cli_help/_meta.json`，以它建立 build venv 後執行 `mkbundle.sh --release-bundle`；自建或 `--bundle` 提供的 bundle 皆須 `py/pyvenv.cfg` 為 `home = /usr/bin` 且 `include-system-site-packages = false`。任一不符以 rc=3 拒絕，不回退其他 python（release 前置第 2 輪 OWNER-BATCH #2）。合入 OD-48 後新出現的 `--scenario install-sh --mode systemd-system` 組合改為 rc=2 明確拒絕。
- OD-48 第 2 輪修正：首次以 bundle 升級 pipx 安裝（沒有 `current-release.json`）時，若在寫完舊 daemon 擷取檔、尚未送出 stop 前中斷，下一次 `setup` 的 journal 復原改以行程辨識確認 endpoint 上仍是 0.3.x 舊 daemon，不再因「沒有 current 卻有 daemon」回 `restore_verify_failed` 並卡住 journal（S1-4baca8c-1）。跨監管模式升級（舊 endpoint 與目標 endpoint 不同）在啟動新版 daemon 後中斷時，journal 會記錄目標模式與 endpoint，復原先停止目標 endpoint 上的新版 daemon並確認釋放後才還原，避免新版 daemon 繼續持有 UART（S1-4baca8c-2）。Linux 改以 `/proc/<pid>/cgroup` 判定舊 daemon 是否由外部監管者管理：位於 serialwrap 以外的 systemd service unit 或其他監管者 scope 時，在送出任何 stop 之前以 `DEVICE_STILL_HELD`（`external_supervisor`）拒絕，父行程清單保留為輔助判定。舊 daemon 停止後還原本身失敗時，報告以 `unrestored` 逐項列出未還原的項目（`entries`／`config`／`unit`／`enabled`／`current`）。
- release workflow 的 `publish-linux-bundle` job 改為 `runs-on: ubuntu-24.04`，以系統 `/usr/bin/python3.12` 建立 bundle 內附的 Python runtime（`pyvenv.cfg` 為 `home = /usr/bin`，對齊 OD-50 的使用者主機），不再使用 `actions/setup-python` 的 hosted toolcache Python——後者建出的 runtime 依賴 `/opt/hostedtoolcache` 的 libpython 與標準函式庫，搬到使用者主機後 daemon 無法啟動（S1-3185c6d-1）。smoke 新增 `pyvenv.cfg` 可攜性檢查，並在乾淨 `ubuntu:24.04` 容器（`--network none`、只唯讀掛載解開的 bundle）內以 bundle 的 `bin/serialwrap daemon start`／`status`／`stop` 啟停 on-demand daemon，失敗即阻擋上傳。
- 出口 driver 只有在完整 Windows L1.5 原始報告、執行 metadata 與 gate 列逐筆一致，且所有非通過結果皆為核准的 `BLOCKED-OWNER` 延後項時，才略過 Windows producer 的非零結束碼。
- 長跑收尾輪詢背景命令時，將單次 RPC timeout 限制在設定的總期限內，避免浮點捨入使逾時略超上限。
- `tests/test_human_agent_coexist.py` 的 FakeTarget 對空行重印 prompt（比照真實 shell 與 `test_multiagent_e2e.py`），消除 prompt probe 依賴開機殘留 prompt、被 `clear_rx_buffer()` 清掉後 20s 內到不了 READY 的競態（Rust 重構 P0 gate）。
- `python3 -m tools.contracts` 入口固定 stdout／stderr 為 UTF-8＋LF，原生 Windows（locale 編碼如 cp950、CRLF 換行）下讀取端不再解碼失敗；C13／C14 子行程的 `PYTHONPATH` 改以 `os.pathsep` 串接（Rust 重構 P0 gate）。
- 原生 Windows 執行 `-m core_portable` 時，四個頂層 `import pty` 的 posix_only 測試模組（agent defer TX、flash pump、human／agent 共存、multi-agent E2E）改以既有的模組層 POSIX 守衛略過，不再因缺 termios 中斷整次收集；契約測試的 `SessionPublic` 鍵順序依平台判定 `console_endpoint` 條件欄，真實 repo 契約檢查測試明示以 UTF-8 解碼 CLI 輸出。
- WAL 與 mirror 輪替及重設前先同步並關閉常駐 handle；歸檔名稱碰撞時加上數字後綴，避免覆蓋既有資料。檔案系統不支援原子 no-replace 改名時，採相容降級方式維持輪替與重設。
- Windows WAL 與 mirror 改用含 share-delete 權限的常駐檔案 handle，讓外部工具能在寫入期間改名或刪除檔案；新增 DeletePending、FileId 與 LockFileEx 包裝。
- human 延遲輸入超過上限或遇重開機、recovery、release、flash 時整段丟棄，不再截頭留尾，也不會在上下文失效後回放舊按鍵。
- TX 區分未提交、已確認 N bytes、結果不明；TX WAL 只記確認寫出的 bytes 並依實際寫入順序。寫入等待可被取消，RX 觀察者取得該 chunk 的精確 WAL seq。
- 修正 RECOVERING 與 FLASHING 狀態下送命令及開啟 interactive 時的錯誤碼；已排隊命令與檔案傳輸遇到 autoboot quiet 時附上 `retry_after_s`；已取消但 worker 仍執行中的命令計入 pending 上限；RPC 偽造的 `human:` 來源不再繞過 gate 或升格為 interactive。
- Agent interactive lease 到期改由背景 tick 主動收回並保留 tombstone；flash 認線排除 released、recovering、drain 中與前景忙碌的 session；human console 單行超過 16385 bytes 或被拒時記錄 WARNING。
- UART bridge 停止改為兩段式 drain：先凍結 TX 與取消等待，確認在途寫入收斂並關閉 handle 後才產生回條。
- 每次 UART 寫入都在實際送出前重新驗證命令仍有效，避免送出已取消、quiet、release、lease 換手或 human 輸入上下文失效的命令與按鍵。自動登入、密碼與 ready probe 在提交前偵測到開機 banner 或登入流程已被取代時不再送出；`session.self-test` 的 nonce probe 在 quiet 期間改回 `AUTOBOOT_QUIET`（`recommended_action: wait`），不送 UART、不等待 nonce。
- 修正 OD-15 長跑 Docker Compose 未將 `dialout` 補充群組授予主機 UID 執行者，解除 realhw `serialwrap doctor` preflight 阻擋；補裝 realhw metadata 所需的 `git`，保存隔離環境下完整 doctor JSON 與 stderr，並讓 observer 以固定期限排程取樣，避免 RPC 耗時造成長跑樣本數不足。
- 修正 Windows 原生測試的 CLI 身分量測、家目錄隔離 guard 與 POSIX-only 分類理由，並保留 L1 鎖移除的精確審核清單。
- 補齊 Stage 1B 更新交接的 P2 bridge 黑箱案例、開發 bundle 專用同步測試鉤子，以及 systemd exit-1 隔離驗證。
- `service` 收到不可 JSON 序列化的 `supervision_mode` 時，改輸出與 Python CLI 相同的 `INTERNAL_ERROR` JSON 與 stderr 鏡像。
- Windows Cargo runner 新增 `--l1-set s1b_cargo`，Stage 1B 測試會依對應的凍結集合產生 L1 判定；未指定時維持 Stage 1A 預設。
- 移除 `sw-cli` 對自身的 dev-dependency。測試鉤子改由 `cargo test --features test-fakes` 啟用，不再以自我依賴打開 `test-fakes`，依賴方向回到 arch §1.3 允許表。正式 release binary 仍不包含 `SERIALWRAP_TEST_`／`SW_TEST_UPDATE_` 字串。
- Stage 1B 凍結 selector（`cargo test --workspace` 與 Windows `--package sw-pal --package sw-cli`，皆不含 `--features`）會再編譯兩支委派整合測試。行程內 override 不進入環境變數鉤子；`SERIALWRAP_TEST_DELEGATE_GROUP` 與 `SW_TEST_UPDATE_` 仍只在 `test-fakes` 建置讀取。不恢復 `sw-cli` 自我依賴，正式 release binary 不含那些字串。
- Stage 1B A 輪若所有必要節點都是核准的 `rust_only` skip，且 JUnit 與 PID 日誌證明未啟動受測行程，改記實際 runner 環境摘要；其他設定紀錄缺失仍 fail-closed。
- Stage 1B A/B 執行器的 Python 輪 skip 登記改為只核准 `rust_only` 節點，同一登記案例內的共用節點須實際執行並比較，不再因案例登記而整案拋出錯誤、導致 `summary.json` 未產生。`mkbundle.sh` 拒絕覆寫非空且非 mkbundle 建立的輸出目錄（exit 2，不寫入），mkbundle 建立的目錄則整個重建，避免 sentinel 與 dev 佈局混用、bundle 定位取到過期的頂層 manifest。

  遷移（一次性，擁有者確認後執行）：舊版留在 `target/mkbundle-dev` 的無標記目錄會使 `mkbundle.sh --dev --out target/mkbundle-dev` 以 exit 2 拒絕，指令為 `rm -rf target/mkbundle-dev`。`ab_blackbox.sh` 已改為 `target/ab-runs/<run>/bundle`，不再讀取該目錄；pytest 的 `SW_BUNDLE` 預設改為 `target/mkbundle-pytest`（`test_fresh_install_blackbox` 與 `test_cli_mgmt_doctor`），該目錄不存在時測試明確失敗並提示建置指令，不再以舊目錄的過期 bundle 驗證。
- 依 COM20:COM21 原生實測（`g3-peer-gate/261023-061416-2646662`），win-serial 端點於 com0com 且 `peer_gate=True` 時宣告 `peer_state`，對外 `status.peer_open` 為 DSR 即時取樣；非 gate 情境仍為 null。`transport_disconnect` 恆為 False（com0com 無不需管理員權限的斷線原語）。測試名稱同步改為描述新行為（`test_win_serial_status_reports_peer_open_when_peer_gated`、`test_peer_gate_declares_peer_state_capability`），並移除「函式名稱保留以維持 nodeid」之註解（該名稱未見於任何凍結鎖或腳本）。工具 tree 已變動，核准狀態見 `CHG-S1X-BRIDGE-PEER-STATE-01`（未核准）。
- 修正 holder 探測以 readlink 字串或 `st_rdev` 判定同一 tty 的缺陷：docker 容器內獨立 devpts instance 的 `/dev/pts/N` 與主機同名、同 rdev（136:N），卻非同一裝置，會被誤判為外部 holder（可能使 host namespace 的 daemon attach 回 `DeviceHeldError`，並使黑箱 helper 的等待條件假成功）。

  現行判準（`sw_core/serial_port.py::same_tty`）：`(st_dev, st_ino)` 相同即同一 tty；另允許非 devpts 字元裝置的 mknod 別名（兩邊皆 char device、rdev 相等且非零、major 不在 136–143），以涵蓋容器以 mknod 掛入同一實體 UART 節點之情境。devpts 不以 rdev 判定。`probe_holders`、`UARTBridge._enumerate_all_held_paths`（先以字串篩除非 `/dev/` link，降低 reaper 的 syscall 成本）與 `detect_multi_open` 皆採此判準；Rust `crates/sw-pal/src/proc_scan/posix.rs::serialwrapd_tty_holders` 同步。目標 tty 無法取得身分時回 `unknown`，不再當成確認無 holder。保留既有 permission／unknown 狀態語意。

  黑箱測試 helper `_external_holders` 同步採同一判準。既有以假路徑佈置 holder 的單元測試改用實體檔案，rdev-only 正面案例改為非 devpts mknod 別名正面，並新增 inode 別名與跨 devpts 負面案例。新增 `tests/test_holder_probe_namespace.py` 作為 namespace 碰撞回歸（#155：pytest 可覆蓋，免 `regression/` case）。行為變更之擁有者登記見 `CHG-S1X-HOLDER-IDENTITY-01`（OPEN）。
- Stage 1 黑箱 rig 改於獨立 user+pid+mount namespace 內執行：自啟 daemon 並呼叫 CLI `daemon start／restart`、`setup` 更新／回滾、`supervision-mode set` 的 Linux rig（`pidns_rig` 標記）整段重跑於隔離 namespace，不再因宿主生產 `serialwrapd` 或容器 daemon 被多開偵測而誤判 `DEVICE_STILL_HELD`／`DAEMON_ALREADY_RUNNING_ELSEWHERE`；namespace 不可用時 skip 並註明能力原因，不以 PASS 放行。`ab_blackbox.sh` 整段（A 輪、釋放確認、B 輪）於同一 namespace 內執行，並以 preflight（exit 4）判定非隔離或可見外部 `serialwrapd` 的 run 為 INVALID，身分檔記錄 `pid_namespace_isolated`（僅記錄，守門為 preflight）。`ab_blackbox.sh` 改於 `target/ab-runs/<run>/bundle` 建置本次 bundle，不再共用 `target/mkbundle-dev`。

  修正 Rust CLI 回滾時 `start_and_verify` 誤啟動新版 daemon 的缺陷：POSIX 穩定入口為 symlink，PAL `is_file` 不跟隨連結，改以 `CLI 自身 bundle` 的 launcher 啟動，回滾必回報 `pairing_mismatch`；改為跟隨連結判定穩定入口。交接停止（`daemon.handoff_stop`）成功後，Python daemon 的 RPC 監聽保留有界排空窗口（`HANDOFF_DRAIN_GRACE_S`，3 秒）再停止，窗口內有副作用請求取得 `FLUSHED_BY_SHUTDOWN`＋`reason:"handoff_frozen"`，而非 socket 錯誤（此為 SC-11 字面「回覆後立即停止」的偏離，待擁有者或規格協調確認）。交接停止成功後的 `handoff_stop` 記入 setup／supervision 回報的 `ran`（與 `daemon stop` 對稱）。黑箱 chunk 延遲改以實際送出的 chunk 指令前綴觸發；busy push 測試以 ACK-gated 傳輸（`ack_mode=auto`）、16 KiB 檔案、20 秒首個 ACK 延遲，並以 `--chunk-timeout`（`BUSY_CHUNK_TIMEOUT_S`＝60 秒）避免 CLI 在 ACK 前逾時送出清理指令而破壞零 TX 斷言；背景執行緒例外於 `join()` 重新拋出；supervision 切換測試等待 holder 行程以 `serialwrapd` 身分出現於 `/proc`，消除競態。
- 修正 Stage 1 出口 gate 與 P4 完成度檢查的 junit 計數：pytest 9 的 subtests 會計入 testsuite 的 `tests` 屬性，但不產生對應的 testcase 元素，致使 `s1_pytest_full` 的 junit 與 l1-results 列數永遠不符（5024 對 4932，差值 92）而判為證據不足。`scripts/rust/stage1a_gate.py`（黑箱分支與 `_junit_totals`）與 `scripts/rust/check_p4_cases.py`（`_junit_counts`）改以 testcase 元素逐一計數，計數實作依路徑載入 P2 `tests/acceptance/check_evidence_index.py::_junit_counts`，不另寫一份；P2 模組缺席或載入失敗時 fail-closed（閘門記入 errors 而整體 FAIL，P4 檢查列為 BLOCKED-PREREQ）。l1_judge 的逐項嚴格相等比對不變，pytest JUnit 含失敗或錯誤的整份失敗判定照舊；真正不一致（testcase 數與報告不等）仍判為證據不足。

  補充（S1X 出口收尾）：`register_p4_evidence.py` 之 junit 計數改委派 `check_p4_cases`（再委派 P2 `check_evidence_index._junit_counts`），登記與檢查路徑採同一 testcase 層計數。
- Windows L1.5 exit driver 依案例 YAML 驗證重複執行次數、run index 與證據路徑，接受完整合法重複報告並繼續拒絕缺次、重複索引及未授權失敗。
- 依計畫 05 L3733 與附錄 B-17 修正 Stage 1 P4 完成度檢查對 `p1-rst-daemon` 的擁有者分類。該案例的 windows-task 面證據須以擁有者 throwaway Windows 工作實跑（`spike2 -Phase restart`）產生，該實跑不得於 73 h 長跑進行中執行，且 stage1 driver 不執行 judge_spike2；先前 `check_p4_cases.py --check` 僅對 L2／L3／manual 且標 `evidence_status: BLOCKED-OWNER` 的案例歸類擁有者缺口，`p1-rst-daemon`（L1.5、無該標記）因而只能判為 FAIL，exit 2 不可達。現改為：`JUDGE_SPIKE2_CASES` 之案例證據檔缺席時判為 BLOCKED-OWNER（exit 2，不得 PASS）；證據檔存在時照一般規則判定，FAIL 紀錄與無效紀錄（含 INSUFFICIENT_EVIDENCE）仍為 FAIL。`JUDGE_SPIKE2_CASES` 改為 `check_p4_cases.py` 的單一共用常數，`register_p4_evidence.py` 直接引用，兩支腳本的 owner 判定不再分歧。本次未修改 `p4_case_map.yaml`、`p4_required.lock.json`、案例 layer 或 evidence_status，亦不屬 lock amendment。
- 修正 Stage 1 P4 證據管線與 Windows 黑箱腳本的缺陷（G4-p4-evidence-pipeline-and-windows-bundle-pointer），各項皆先以紅燈測試界定再修正：

  - (a) `win-blackbox.ps1` 的 `bin\current-release.json` 之 `dir` 回復為 plan 04 Task 17 的 `versions\<V>`（相對安裝根）。`realhw/deployed_content.install_dir` 的 Windows 分支與 `register_p4_evidence` 的 manifest 候選改以 `cli.parent.parent` 解析，反斜線先正規化；絕對路徑與 POSIX 行為不變。Rust launcher 對反斜線 `dir` 的拒絕規則與 plan 04 Task 17 的衝突另列 OPEN（PENDING-OD-S1X-WIN-DIR-SEP），未在本次裁定。
  - (b) `pidns_rig` 子行程寫入的 pid 為 namespace 內部編號。`bb_daemon` 的 pidlog 列附 `pid_ns`，`bb_l15` 另記錄外層 unshare 的 host pid。`ab_blackbox_1b._release_check` 對不同 namespace 的列改以「host 上無行程屬於該 namespace」判定，仍有成員即 unreaped 並列出其 host pid；與 host 同 namespace 的列照原邏輯檢查，嚴格度不降低。**`bb_daemon.py` 與 `bb_l15.py` 為黑箱 oracle 基礎設施，待非實作者審查。**
  - (c) `register_p4_evidence` 的 cargo 執行檔改由凍結 `s1b_cargo` selector 的 argv 執行 `cargo test --no-run --message-format=json`（Windows 加 `--target x86_64-pc-windows-gnu`）取得，依 package＋target 唯一對應；對應不到或不唯一仍 FAIL。取代先前以 glob 搜尋 `target/debug/deps` 的做法。
  - (d)(e) 平台適用性共用規則（`check_p4_cases.platform_applicability`，`register`、`check`、`ab_blackbox_1b` 皆採用）：cargo 節點以是否在該平台 `s1b_cargo` 凍結鎖中判定；contract_blackbox pytest 節點以該平台 `s1b_20groups` 凍結 selector 的 markexpr 收集結果判定。不適用的（案例, 平台, 節點）組合不產生紀錄、不在該平台執行，並逐列列於 `summary.json` 與標準輸出的 `not_applicable`。兩平台皆不適用者一律 FAIL。**此規則縮小了必要證據的分母，須擁有者核准：見 CHG-S1X-P4-APPL-01（OPEN，共 14 組）。** Windows 巢狀 ab-suite 因此不再執行 `test_daemon_restart_ab`（依賴 /proc 與 sh，不在 Windows selector 中）。
  - (d') Linux A/B 選取回復 HEAD 之負向標記過濾，`test_daemon_restart_ab` 仍在 Linux A/B 內（A/B 覆蓋不縮減，CHG-S1X-P4-LINUX-AB-01）。
  - (f) `win-blackbox.ps1` 於 staging 刪除前把 `l1\windows\blackbox\ab-suite\` 複製回 OutDir；Windows dev bundle 匯出到 `<OutDir>\bundle\`（`bin\serialwrap.exe`、`bin\current-release.json`、`versions\<V>\release-manifest.json`，以及 manifest 的 `cli.path` 所指的 `versions\<V>\bin\serialwrap.exe`）。匯出失敗只記錄警告、不覆蓋原錯誤，且 scratch 一定刪除（巢狀 `finally`）；逐檔檢查來源存在，缺者略過並警告。`register_p4_evidence` 的 Rust CLI 以 `<OutDir>\bundle\bin\serialwrap.exe` 登錄時，Windows 穩定入口是 manifest 所指檔案的 byte 複本，故新增 `_windows_stable_entry_of`：僅限入口位於 `bin\`、同目錄指標解析到該 manifest 版本目錄，且內容仍須通過既有 sha256 比對；位於他處的同 byte 複本仍拒絕。

  未修改 `p4_case_map.yaml`、`p4_required.lock.json` 與 `l1_required.lock.json`；未刪除案例、未放寬斷言或 judge 的判定規則。(d)(e) 之分母縮減與 `_windows_stable_entry_of` 的路徑放寬，皆待擁有者核准（見 CHG-S1X-P4-APPL-01 與 addenda）。

  未完成項（OPEN，不得記為 PASS）：`test_daemon_restart_ab` 不在任一平台的凍結 selector 內，sc20-daemon-restart 兩平台皆 FAIL（PENDING-OD-S1X-P4-SC20）；bc05-three-topologies 在 Windows 無任何適用節點（PENDING-OD-S1X-P4-BC05-WIN）。兩者使 `check_p4_cases.py --check` 與 `test_p4_required_cases_have_passing_evidence` 恆為 FAIL，此為事先存在之缺口（sc20 於 HEAD 即無 Linux 紀錄來源），須由擁有者或計畫層級裁決。原生 Windows 黑箱實跑（2026-10-22）：巢狀 ab-suite 因 Windows selector 僅剩 rust-only 的 `test_autostart_l15_tx_once`，A 輪無受測行程而未留下 PID 日誌，B 輪未啟動；Windows COM 自測 ST-04 為 FAIL（bridge 工具，非本組）。`ab_blackbox_1b._bundle_identity` 於 Windows staging（無 `.git`）執行 `git rev-parse HEAD` 未捕捉 `CalledProcessError`，屬潛在缺陷，本次未修。
- `process_ctl` 測試中以重新執行自身方式驗證 SIGCHLD 忽略（ECHILD）的 helper 改以 `output()` 擷取子行程 stdout／stderr，避免子 libtest 的 `running 1 test`、`.` 與 `test result:` 列繼承到父行程，與並行的 `test … ok` 結果列交錯，造成 L1 結果列解析缺漏；子行程失敗時輸出放入斷言訊息，斷言條件與 helper 行為不變。

  同類寫法 `crates/sw-pal/tests/exec_delegate.rs` 的 `exec_or_wait_propagates_exit_code_and_env` 改以 `output()` 擷取子行程輸出（原 `status()` 繼承 stdout），斷言條件不變；`windows_process_ctl_preserves_unsigned_exit_code`（cfg(windows)）之 spawn 路徑仍繼承 stdio，屬 production 行為，未在本次修改。
- 修正前置空行後 readline 折行命令回顯未剝除的問題。只接受命令原文加上符合間距的折行標記，保留其他 stdout。
- 修正 Stage 1B sentinel 扁平 bundle（`scripts/rust/mkbundle.sh --dev --delegate-sentinel`）的 `SHA256SUMS` 缺列問題。先前組裝腳本刻意排除根目錄的組裝期所有權標記 `.mkbundle-owner`，但 Rust 驗證器（`verify_bundle`）要求 bundle 內除 `release-manifest.json` 與 `SHA256SUMS` 外每個檔案都有 checksum，因此 `serialwrap setup --on-demand` 回 `CHECKSUM_VERIFY_FAILED`（`sha256:.mkbundle-owner missing`）。現改為將 `.mkbundle-owner` 納入 `SHA256SUMS`，僅 `release-manifest.json` 與 `SHA256SUMS` 本身豁免；驗證器未放寬。所有權拒絕覆寫（`refuse_foreign_out`）保留不變。本條取代 `rust-s1x-sentinel-flat-bundle.md` 中「`SHA256SUMS` 排除 `.mkbundle-owner`」的敘述。

  測試端：`tests/test_rust_mkbundle.py` 新增 `test_sha256sums_lists_every_file_dev`、`test_sha256sums_lists_every_file_sentinel`（除 `release-manifest.json` 與 `SHA256SUMS` 外每個檔案都列於 `SHA256SUMS` 且數值相符）與 `test_setup_on_demand_from_sentinel_bundle_isolated_home`（隔離 HOME 執行 `setup --on-demand` 須 rc=0）。最後一項於非特權 pid namespace 內執行，與 `pidns_rig` 同一隔離手段，避免宿主上無 `--socket` 的生產 daemon 進入 setup 的 safety check。
- Spike 1 控制線隔離量測修正（S0-SPIKE1-REMAINING）：量測前改為把所有已開埠埠位的 RTS／DTR 全部拉低。pyserial 開埠預設 RTS／DTR 為 True，原先只拉低 COM20／COM22，未拉低的 COM23 會把 COM22 的 CTS／DSR／CD 釘在 true，使隔離比較無法偵測 console 端的洩漏。隔離判定改為基線與各 DUT 階段，兩個 console 埠的輸入線皆須全低，不再以「與基線相同」比對。新增 B→A（COM23→COM22）反向正向對照，確認兩個 console 埠的輸入線皆可觀測，缺此方向時不得判為隔離通過。報告新增 `outputs_cleared_before_baseline` 欄位與 `console_pair_positive_control` 的 `reverse_rts_only`／`reverse_dtr_only`。

  證據登錄：Windows 原生重跑（DUT-side COM20:COM21、Console-side COM22:COM23）三項皆 PASS 後，將報告存入 `evidence/stage0/owner/p2-t18/spike1-remaining.json` 並登錄 `S0-SPIKE1-REMAINING` 為 present（sha256 已填）。證據索引相關測試的暫存根目錄改為一併複製既有 present 項目的 artifact，只調整夾具，不改動任何斷言。
- Spike 3 將 go/ack 綁定至實際 lease acquisition 與期限，拒絕過期 acknowledgement；producer 與 Stage 1A gate 同時檢查主要 WAL workload 和 oplock 變體的 append 延遲樣本，依 OD-22 驗證 p99 不高於 100 ms、最大值不高於 600 ms。
- Spike 3 現在記錄主案例 lease／刺激時點，以及 oplock 變體的實際 rename request、完成時間、append 樣本時間窗、RH break 通知與 close-handle 隱含 ACK。Stage 1A gate 以同一 lease request id 關聯這些事件，允許 ACK 後完成輪替，但要求 request 位於有效 lease、完成時間有界且與 append 樣本一致；主案例與 oplock append 樣本各自依 OD-22 檢查 p99 ≤100 ms、最大值 ≤600 ms。缺證據仍為 INSUFFICIENT_EVIDENCE，超限仍為 FAIL。
- Windows Rust 黑箱 workflow 建立來源 HEAD 的 Git bundle 並傳給 `win-blackbox.ps1`，讓 staging 測試可驗證提交歷史；A/B comparator 明確驗證兩側 config digest 各自有效，但不把不同的 runner／夾具設定誤當成不相容。新增回歸固定這兩項行為。
- 隔離 systemd L1.5 測試容器只增加 `SYS_PTRACE` capability，使非 dumpable 行程的 fd holder 可讀；掃描仍對未讀取成功的 PID fail-closed，並在證據中保留 PID 與讀取錯誤細節。
- 修正 Stage 1B A/B 執行器在全 `rust_only` 選取下的 A 輪釋放檢查（S1X 出口 G2，PENDING-OD-S1X-WIN-AB-A-ROUND）。Windows 平台的 `ab_blackbox_1b` 只選到 `test_autostart_l15_tx_once`（rust_only），A 輪（Python 基線）於 conftest 即以 `rust-only contract` skip、不啟動受測行程，因此不會留下 PID 日誌；原本的 release 判定要求必有 PID 日誌，判為 `ok:false`，B 輪未啟動，`test_cli_mgmt_ab_suite_execution`、`s1a_blackbox.windows`、`s1b_20groups.windows` 與 `sc18-windows-ondemand-autostart` 因此 FAIL。Linux 的 `_release_check` 在同一條件下有相同問題。

  依據 plan 05 Task 16（`docs/rust-refactor/plans/05-stage1b-rust-cli-mgmt.md` 第 3523 行）：「`rust_only` 案例只跑 B 並驗絕對契約」。新增共用前置判斷 `_a_round_release`（Linux 與 Windows 共用），僅當下列條件全部成立時，release 記為 `ok:true`、`a_round_spawned:false`、`reason` 為「全部選取節點為 rust_only，A 輪僅收集並 skip，未啟動受測行程」，並照常啟動 B 輪：

  - 每個選取節點皆為 `_approved_python_skips` 核准的 `rust_only` 節點。
  - A 輪 exit 0，JUnit 可解析，且每個選取節點恰一列、結果為 `rust-only contract` 的 skip（passed、xfail 或其他理由的 skip 不符合）。
  - `a.pids` 不存在或無任何非空白列。

  任一條件不成立（含選取中有共用節點、有 PID 列）一律沿用既有 `_release_check`，缺 PID 日誌仍判 FAIL（fail-closed）。

  未放寬任何 judge 或斷言：`test_cli_mgmt_ab_suite_execution` 的斷言、`ab_compare` 判定規則、`_junit_required` 的 skip 核准規則與凍結 lock（`p4_required.lock.json`、`p4_case_map.yaml`）皆未改動；`_release_check` 本身的判定也未改，僅在上述前置條件成立時不呼叫它。B 輪仍須通過 Windows COM pair 與 selftest。`_junit_matches` 只抽出既有的節點比對邏輯，行為不變。

  測試以 failing-first 方式加入 `tests/contract_blackbox/test_cli_mgmt_ab_suite.py`：全 rust_only 且 A 輪 skip 乾淨者放行並啟動 B 輪；混入共用節點者仍 `ok:false`；全 rust_only 但 A 輪有 passed、未核准 skip 或 exit 非 0 者仍 `ok:false`；PID 日誌有列者沿用既有檢查。

  **待非實作者審查**：本變更對應 `docs/rust-refactor/owner-decisions-addenda.md` 中 PENDING-OD-S1X-WIN-AB-A-ROUND 的選項 (b)（放寬 release 判定），依該登記須經擁有者或非實作者核准。在核准前不得記為 PASS；該項狀態更新由 G5 負責，本 fragment 不改變其 OPEN 狀態。

  **核准範圍（2026-10-23）**：Reviewer A（Sonnet max，非實作者）判定 G2 實作 sound；`_a_round_spawned_nothing` 之前置條件在真實凍結資料上 Windows 僅選到 `test_autostart_l15_tx_once`（核准 rust_only）、Linux 選取 13 節點且含共用節點故不觸發。正式核准仍待辦，PENDING-OD-S1X-WIN-AB-A-ROUND 維持 OPEN。
- Windows 黑箱 runner 的 bridge 自測改以本機 scratch 作為 `--out`（與 stdout／stderr），不再直接寫入 OutDir（`\\wsl.localhost` 網路路徑）。ST-04 會對 `--out` 持續寫入 50 MB stderr 證據，網路路徑上曾出現 `dut.stderr.log` 截斷（48431104 bytes）與 `HARNESS_EVIDENCE_WRITE_FAILED`（bridge rc=3），連鎖使 `windows-com` 判 FAIL、B 輪缺 COM pair、`test_autostart_l15_tx_once` SKIP。行程結束後整份回寫 `OutDir\windows-com\bridge-selftest`（`selftest-report.json` 與 `work/`），並以 SHA256 逐檔比對；回寫不一致只會使證據不足，不會放行。資格判定（`is_qualified`、`verdict`、`tree_sha256`）維持原樣，`windows-com.json` 新增 `selftest_paths` 記錄本機與 OutDir 兩個路徑。新增 `tests/test_rust_win_scripts.py` 靜態斷言，鎖定 `--out` 不在 OutputRoot 或網路路徑之下、回寫步驟存在且位於行程結束之後。

  補充（S1X 出口收尾）：selftest 回寫最多 3 次有界重試；stdout／stderr 兩份 log 併入 SHA256 逐檔比對，不一致即證據不足，不放行。
- 修正 Windows COM 橋接自測與黑箱腳本的 Stage 1 出口缺陷：`WinSerialEndpoint` 原以單一狀態鎖包住阻塞的讀取與寫入，寫入阻塞（對端不讀、緩衝區滿）時會連帶阻住讀取端，bridge 無法排空接收端，即 ST-03(a) 所描述的雙向死鎖。現改為狀態鎖只保護 handle／generation／timeout 設定，讀與寫各以獨立串行鎖進行、彼此並行。ST-03(a) 的 Windows 分支回到計畫定義的「一次寫 2 MiB 且不讀，之後再讀」，寫入與讀取皆有界期限（逾時即 FAIL，不無限等待，不回傳部分資料當成功）；先前的並行 helper 已移除，改以端點層級測試（`tools/uart_stdio_bridge/tests/test_selftest_win_round_trip.py`）驗證。Windows 實機結果於 Stage 1 證據中另行記錄，未通過即 FAIL，不得以測試改寫放行。`win-blackbox.ps1` 快取 Process Handle，ExitCode 為 null 一律判定失敗；B 輪 junit 與 `SW_RESOURCE_REPORT` 改寫入 staging `l1\windows\blackbox\` 後再複製回 OutDir。bridge 工具樹的 `APPROVED_REVISION.json` 已還原為 HEAD（先前由實作者自行 re-pin 的內容不得保留）；新工具樹須由非實作者獨立審查後才可 pin。
- 修正 Windows 委派 Job 的終止傳遞：`exec_or_wait` 的 Job 不再設定 `SILENT_BREAKAWAY_OK`，委派父行程被終止時，一般方式建立的孫行程不再靜默脫離 Job 而殘留；正常結束時改於關閉 Job 前解除 `KILL_ON_JOB_CLOSE`，維持 `daemon start` 類背景行程存活。
- 修正 Stage 1 出口 Windows L1.5 producer（`win-func-test.sh`，COM20:COM21）首次實跑未產生 `func-test-report.json` 的六項缺陷（S1X G3）：

  - runner 崩潰：`daemon_harness.stop()` 的臨時目錄回收遇 WinError 32 時中止整次執行。改為 daemon 行程以 Popen 確認結束、案例自建的 WAL 讀取 handle 持有者於回收前等待結束、臨時目錄回收有界重試；回收仍失敗者只寫入該案 `harness_diagnostics`，不改變案例判定。daemon 未確認結束或關閉失敗者判為 INSUFFICIENT_EVIDENCE、不得 `gate_eligible`，原已 FAIL 者保留判定。runner 於每案結束後寫出 `func-test-report.json`（原子取代），單一案例的未預期例外記為該案 INSUFFICIENT_EVIDENCE 並繼續其餘案例。
  - DUT 開機 banner 遺失（HARNESS_STREAM_MISMATCH）：未修正（BLOCKED，見下）。根因已實測確認：pyserial 開埠會清除該埠尚未讀取的位元組（COM20:COM21 實測），bridge 於 daemon 開啟 COM20 前輸出的 banner 因此遺失。harness 端無法僅以延後 banner 解決：延後 banner 會使 DUT 的 prompt（取自 boot_banner 末行）消失，probe 無法取得 prompt。需 bridge win-serial 端點提供寫入閘門（對應 posix peer_gate），屬 tools/uart_stdio_bridge 變更，本組未修改。（Supersede，2026-10-23：本條之「未修正（BLOCKED）」已由 `rust-s1x-win-serial-peer-gate.md` 所述之寫入閘門取代並完成原生實測；PENDING-OD-S1X-WIN-BANNER 仍 OPEN，待 Windows L1.5 重跑證實。）
  - 編碼：wrapper 不再全域強制 `PYTHONUTF8=1`（改以 `PYTHONIOENCODING=utf-8` 僅作用於 runner 自身的 stdio），bridge 的 stdout 明確以 UTF-8（`errors=replace`）解碼，使 bridge 子行程呼叫 git／powershell 時依系統 locale 解碼。
  - 基本案例：`win-func-test.sh` 於同一 staging 另跑一次基本案例（不帶 `--scenarios`），輸出 `basic/func-test-report.json`；驅動以第二個 `--l15-report windows=` 交給 gate（gate 5c-iv：cases.lock 宣告的 windows 平台都須有列）。`cases.lock.json` 的 platforms 未變動。
  - 測試資源標記：`tests/test_rust_win_func_test.py` 的 13 個項目逐一補上資源 marker（純字串讀取為 `memory_only`，執行 bash 子行程為 `process_rpc`），斷言未改。
  - 驅動 `stage1_exit_driver.sh`：`RUN_ID`、`WIN_L15_WRAPPER`、`SPIKE3_WRAPPER` 不再列於 `local`，環境覆寫恢復生效。

  補充（報告完整性，S1X 出口收尾）：`func-test/runner.py` 之 `func-test-report.json` 加入 `complete` 旗標；每案中途寫出為 `false`，僅全部案例結束後的最後一次寫出為 `true`。`stage1a_gate.py` 拒收缺少或非 `true` 的 l15-report（整體 FAIL）。
- Windows serial endpoint 改用高解析度 `perf_counter` 計時；讀寫於鎖等待後重算剩餘期限。bridge core 以 50 ms 呼叫 `read()`；當端點期限較短時，endpoint 只取 driver buffer 現有 bytes，沒有可讀資料時每 10 ms 輪詢一次 `in_waiting`，不進入固定 50 ms 的 pySerial 阻塞讀取。寫入 timeout 依 1 ms driver 精度向下量化，降低亞毫秒抖動引起的 setter churn；setter 耗時後若已設定 timeout 超出呼叫剩餘預算，端點不送出資料。DSR 在 reconfigure setter 前與 write 前都重新取樣；保留 busy-reader、鎖等待期限與未送出資料回歸案例。

  期限邊界以可控時鐘驗證，包括 read/write 鎖等待、setter 完全或部分耗盡期限、零期限空讀取與 DSR 在鎖等待期間關閉。Bridge core 的 Windows serial 測試替身補上 `in_waiting`，與短期限讀取使用的 pySerial 介面一致。
- 修正 `uart_stdio_bridge` Windows win-serial 端點缺少寫入閘門的問題（S1X，PENDING-OD-S1X-WIN-BANNER）：

  - 端點以 COM-B 的 DSR 取樣對端（COM-A）是否開啟；`peer_gate=True` 時，對端未開啟或仍在 settle 窗口內不寫入（寫入串流長度為 0），以跨過 pySerial `open()` 的 `PurgeComm`。settle 窗口 0.2 s 為未經量測的選值，待原生實測校準。
  - `peer_gate` 僅對 `virtual_com0com` 啟用（CLI 預設啟用，`--no-peer-gate` 可關閉）；`physical_usb_uart` 建構時拒絕啟用，因其 DSR 映射未實測。
  - 寫入鎖等待期間 peer 可能關閉；端點在持有寫入串行鎖、呼叫 pySerial 前重新取樣 DSR，若已關閉則持續等待至呼叫期限並回 0，不送出 bytes。
  - 需要 reconfigure `write_timeout` 時，取得寫入與讀取鎖後、呼叫 setter 前再取樣 DSR；等待期間 peer 關閉時不改寫 COM timeout。
  - `peer_open()` 不等待 endpoint I/O lock，避免 peer-state 查詢被關閉中的寫入卡住。
  - `peer_gate=False`（selftest 既有規格與 CLI 的 `--no-peer-gate`）時 `peer_open()` 回 None、不取樣，維持既有行為；若回 False 會使對端關閉時寫入逾時並 fail-stop（HARNESS_WRITE_UNCERTAIN）。
  - 對外 `status.peer_open` 僅於端點宣告 `peer_state` 能力時揭露；win-serial 的 virtual com0com 且 `peer_gate=True` 時提供 DSR 狀態，其餘模式仍回 null。
  - `assert_peer_closed` 會依執行端點能力判定；Windows com0com 啟用 `peer_gate` 時可執行，未啟用或使用實體 UART 時仍須回報 `cap_missing:peer_state`。
  - `capabilities()` 僅在 virtual com0com 且 peer gate 啟用時宣告 `peer_state`；`transport_disconnect` 仍未宣告，避免把 peer close 誤當成傳輸斷線。
  - 原生實測（COM20:COM21）：peer 開啟後 DSR 轉高並寫出 banner；peer 關閉後 1 s 內 `peer_open` 轉 False，關閉期間寫入回 0 且不到達 peer（`b-log/rust-refactor/g3-peer-gate/261023-061416-2646662`）。本 fragment 不代表 Windows L1.5 案例已重跑；PENDING-OD-S1X-WIN-BANNER 維持 OPEN。
  - 本變更改動 `tools/uart_stdio_bridge/src`，`APPROVED_REVISION.json` 的核准 tree 失效，須經非實作者審查並重新核准後，Windows 與 Linux 的 L1.5 結果才可視為有效證據。
- Windows Stage 1 黑箱 runner 改由 WSL 端輸出 exact HEAD 的 Git bundle，再複製至本機 staging 載入歷史；避免 Windows Git 無法沿 UNC 路徑解析 WSL worktree 的 `.git` common-dir。
- Stage 1 出口收尾第 2 輪：黑箱 A/B 腳本可於腳本模式執行、A 輪不再要求 release-manifest、必要清單改為正規化形式；P4 證據登記拒絕髒樹；daemon EIO 回 LOGIN 語意與 POSIX `current-release.json` 路徑修正；L15 延遲回覆情境補 READY 等待，runner 對未解析樣板 fail-closed；Windows COM 閘門改讀真機 `sequence.json` 佈局。未放寬任何斷言，凍結鎖未變動。

  Stage 1 出口收尾修正輪：黑箱 L1 報告 deployed_content 於 B 輪恆為 null 之根因修正（contract_blackbox 共用已載入 plugin；ab_blackbox B 輪明定 SERIALWRAP_DAEMON_EXE；Windows current-release 指向改為相對 bin）；Windows 黑箱 staging 補 owner_gated 並加入間接 import 覆蓋測試；doctor A/B 比對前於隔離 namespace 輪詢殘留 daemon；bc05 三拓樸改 A/B 雙輪（test oracle 變更，待非實作者審查）。凍結鎖未變動，未放寬任何斷言。
- 修正 bash readline 折行標記緊貼命令原有空白時，命令回顯未能剝除而混入 stdout 的問題；補上前置空行與多次折行回歸案例。
- 修正 update／rollback／`setup` 中斷復原的交接停止等待：daemon 回 `daemon.handoff_stop` 後先保留 3 秒排空窗口才關閉監聽，CLI 卻自 grant 起只等 10 秒，排空窗口吃掉 SC-12「ping 不通且行程消失，上限 10 秒」的時間，已凍結、正在有序關機（bridge drain、thread join、WAL fsync）的 daemon 稍慢結束時，on-demand 模式即回 `TIMEOUT`（`reason:"handoff_timeout"`）並保留 journal。仍回 ping 時維持 grant 起 10 秒上限；只在 ping 於連線階段以 `ConnectionRefused`／`NotFound` 失敗且舊行程仍在時，改自監聽關閉起算 10 秒；ping 恢復時清除此計時。recv 逾時等仍連得上的失敗維持 grant 起 10 秒上限。
- 修正 fake ProcScan 對重拉 daemon 回報的 socket：Unix RPC URL 轉回原始 `--socket` 路徑，TCP endpoint 維持原值。這讓 Windows 原生 legacy handoff 測試與真實行程掃描的欄位語意一致。
- 修正 Linux release bundle smoke 的版本檢查：只接受 Python 基線的純版本行或附 12 位小寫十六進位程式碼指紋的整行，避免正式 Rust bundle 因合法指紋被拒絕；錯版、格式錯誤與多餘輸出仍會失敗。
- 修正 Stage 1 出口 driver 對 `RC_SUMMARY` 的 fail-closed 判定。`l15_exit_driver.py` 未捕捉例外或摘要不是合法 JSON、缺少非負整數 `failed_steps` 時一律失敗，避免空字串被 `[[ -eq 0 ]]` 誤判通過。註解改為第二層判定：唯一核准的 `win_l15_func_test 1` 可不擋出口。
- Docker 升級驗證的 PyYAML wheelhouse 明確鎖定容器的 CPython 3.12／cp312／manylinux x86_64，映像與容器固定 linux/amd64，避免主機 Python 版本影響離線安裝。正式 bundle 與升級驗證入口拒絕未提交的來源變更，並在結束時再次核對；升級報告新增 driver 版本與容器內實際載入的兩支 driver 雜湊，區分 bundle 來源與驗證工具來源。開發 bundle 與 dry-run 保留開發用途，判定及必要檢查集合不變。
- `contracts/cli_schema.json` 補記 e8aa5aa6 更新 `--expect-reboot` 說明時漏掉的 `x-catalog-revision`（其後 a494670c、ac9e0e0c 已各為自己的修改 +1，現行 9→10）。
- 不完整的十六進位跳脫（`\x`、`\u`、`\U`）錯誤訊息改為帶上已讀到的跳脫原文與位置，與 CPython 3.12.3 `re.error` 逐字一致（例如 `\x4` 為 `incomplete escape \x4 at position 0`）。
- 委派測試新增子行程在 `exec_or_wait` 前停住的負向自測，與 Windows Ctrl 事件測試共用 ready 等待判準，避免將子行程存活誤認為孫行程已就緒。
- 錯誤碼抽取測試改寫入 Cargo 指定的輸出目錄，允許原始碼／測試資料樹唯讀，並補上兩種目錄覆寫的回歸。
- 修正 OD-75 出口判定：保留 nodeid 的參數、類別與路徑，依 L1 案例引用的全部 A/B 證據套用登記；已登記失敗不再污染其他通過的 JUnit 列，仍對帳其餘必要節點與 suite 失敗數。producer 退出碼只在自己的完整原始報告全部失敗均已獲准時不擋，並保存 BB-proc 與 Stage 1B 原始報告。`--rejudge` 同時重判 gate 與 producer，輸出分類明細，預設以新的出口結果決定退出碼；另提供 `--assert-same-judgment` 比對舊判定。原始 FAIL 與 OD-30～OD-32 行為維持不變。
- `setup` 在重啟 daemon 後輪詢程式碼指紋時，每一輪都重新解析本機 endpoint，與 Python `_resolve_local_endpoint_info` 對齊。reconcile 把 `config.yaml` 的 socket 寫回 canonical 之後，不再沿用 reconcile 前的舊 endpoint。明示的 `--endpoint` 或 `--socket` 仍優先於設定檔。
- 正式 Rust CLI 僅在 `test-fakes` 建置中讀取 `SERIALWRAP_TEST_DELEGATE_GROUP`。
  release profile 不含 `SERIALWRAP_TEST_` 或 `SW_TEST_UPDATE_*` 測試鉤子；
  dev bundle 與啟用 `test-fakes` 的 Cargo 測試仍可使用委派覆寫。
- Windows 黑箱 B 輪改以 `test-fakes` 建置的 `serialwrap.exe` 執行（比照 Linux dev bundle 才讀得到 `SERIALWRAP_TEST_DELEGATE_GROUP`）。標準 release 路徑在其後以不含該 feature 的建置覆寫，且不得含 `SERIALWRAP_TEST_` 或 `SW_TEST_UPDATE_`。Windows `help_root_col80` golden 依 CPython 3.12.3 實測輸出對齊 Python 基線的 `--version` 說明。
- Rust CLI 解析 systemd user unit 時，環境變數 `HOME` 優先於 passwd 家目錄，路徑固定為 `HOME/.config/systemd/user/serialwrap.service`，不改走 `XDG_CONFIG_HOME`。一般 config 與 state 仍依既有 XDG 與 `SERIALWRAP_*` 覆寫。Rust 黑箱 session 結束時比對真實 user unit 的存在性、mtime 與內容雜湊，與 session 開始不同即失敗，且不改寫該檔。
- 修正監管模式切換沿用 `HOME` 優先的家目錄解析，避免把 systemd user unit 寫到 passwd 家目錄。
- Rust CLI 的 systemd user unit 寫入、更新快照、失敗還原與 hold 計畫共用 `HOME/.config/systemd/user` 路徑，避免誤用 XDG 或 passwd 家目錄；一般 config／state 維持既有覆寫優先序。
- 負路徑測試的 passwd 家目錄改放測試暫存目錄，並拒絕指向行程真實家目錄，避免回歸時寫入真實 systemd user unit。
- 修正 Windows 原生 Cargo 測試的 passwd 對照夾具位置：由 runner 提供本 worktree 的隔離暫存根，保留真實家目錄防線，讓 HOME 優先序、hold 與 unit 快照還原回歸能進入原有行為斷言。
- 統一 systemd-user unit、更新 hold drop-in 與中斷恢復計畫的 HOME/.config 根目錄；XDG_CONFIG_HOME 指向其他目錄時，恢復仍可移除本次寫入的 hold 並保留其他檔案。
- 修正 `mode=interactive` 命令（含 human line console 輸入 `vim`／`top`／`less` 等被判為 interactive 的行）永遠送不到 UART 的回歸：interactive 分支的 TX permit 改用與 lease owner 一致的 `interactive:<lease_id>`，恢復 0.3.2 的 `ok:true` 並寫出命令；送出被拒或拋例外時會關閉剛開的 lease，後續命令不再被遺留 lease 卡成 `SESSION_INTERACTIVE_BUSY`（S1X-a-1）。
- 修正 attach 進行中（probe／login 期間，無 drain、無 release 請求、非 RELEASED）再呼叫 `device attach` 時誤回 `SESSION_RECOVERING` 的回歸：恢復 0.3.2 的 `{"ok":true,"session":{...,"state":"ATTACHING"}}`；`SESSION_RECOVERING` 只保留給 drain／release 進行中（S1X-a-3）。
- 修正 `file.push`／`file.pull` 傳輸中目標重開機（boot quiet）或 bridge drain 時 `TxIncompleteError` 穿越 RPC 邊界、回 `EXCEPTION` 的回歸：quiet 拒絕改回 `AUTOBOOT_QUIET`＋`retry_after_s`（SC-03），其餘 TX 拒絕回傳輸自身的 `TRANSFER_TIMEOUT`（0.3.2 結束碼），push 附 `chunks_sent`／`chunks_total`；被拒後 best-effort 清半行與遠端暫存檔，再被拒即停，不送 bytes 進 autoboot 倒數（S1X-a-4）。
- 修正共用主機上另有他人（或本人以 systemd-user、不帶 `--socket`）執行的 `serialwrapd` 時，`serialwrap setup` 模式切換與 `serialwrap daemon restart` 在舊 pid 未知時 10 秒後回 `TIMEOUT` 的回歸：舊 daemon 存活掃描改為略過 uid 不同的行程，同 uid 但不帶 `--socket` 的 daemon 以預設 endpoint 比對，讀取失敗只在同 uid 行程上視為掃描不完整（S1X-a-5）。
- 修正一般使用者執行的 daemon 每次開埠都因讀不到他 uid 行程的 `/proc/<pid>/fd` 而寫 WARNING、`daemon status`／`doctor` 的 `foreign_holders` 全面變成 `{dev: {"device":…,"holder_unknown":true}}` 的回歸：掃描不完整只因他 uid 行程不可讀時記為 `partial_other_uid`、不升為 holder_unknown，`foreign_holders` 回到 0.3.2 的 `{dev: pid}` 形狀；同 uid 行程不可讀仍為 holder_unknown（BC-04）。實機 case `f8-tty-holders-reported` 與 `p0-multiopen` 改為同時接受 dict entry，不再拋 TypeError 或假 FAIL（S1X-a-6）。
- 修正 drain 化後 `device release`／`session clear` 收尾欄位與 0.3.2 不同的回歸：release 完成時更新 `detached_at` 並重置 `reprobe_attempts`／`reprobe_exhausted`；clear 在裝置在場轉 ATTACHING 時把 `last_error` 清為 `null`，不再於 attach 完成前在 `session list` 看到 `"CLEARED"`（S1X-a-7）。
- `scripts/rust/ab_blackbox.sh` 在 A/B 比較器回非 0 但已寫出報告時，仍輸出報告路徑並照傳 exit code，exit driver 不再因取不到路徑使 gate 誤判「缺少 ab-report」；比較器未產生報告時不印路徑。
- Stage 1 A/B 黑箱身分的 `config_digest`（G4-ab1b-config-digest）改為反映各夾具實際建立的設定內容：`isolated_env` 登記的隔離根於每個案例 call 階段結束時，以 `tests/contract_blackbox/config_digest.py` 記錄 YAML（config.yaml、profiles）內容雜湊與正規化後的 env 摘要（隔離根路徑為 `<ROOT>`，認證類鍵只記存在與否），逐案例、逐夾具保存於 `SW_AB_CONFIGLOG` 紀錄，A／B 兩輪身分各自引用彙整後的摘要。`scripts/rust/ab_blackbox_1b.py` 不再以鎖檔與 applicability 檔的雜湊充當 `config_digest`，該雜湊改存獨立欄位 `lock_applicability_sha256`；設定紀錄缺失或為空不以例外中止，而記入 summary 的 `config_errors` 並判 fail。`scripts/rust/ab_blackbox.sh`（1A）同步改用設定紀錄，原以 bundle 目錄雜湊充當的 `config_digest` 改存獨立欄位 `bundle_tree_sha256`。比較器（`ab_compare.py`）的正規化與比較規則不變。
- 修正 Rust CLI 的 `pyre` 字元類別解析：範圍 `a-b` 改在讀到當下即檢查（對照 CPython `sre_parse`），`bad character range` 的報錯優先序先於其後的 `unterminated character set` 與類別內跳脫錯誤；`-` 後直接結束仍回 unterminated。跳脫 token 的範圍訊息與位置亦對齊 CPython（例如 `[\x7a-a]` 回 `bad character range \x-a at position 3`）。`profile test` 的 `checks.<regex>.error` 因此與 Python 3.12.3 逐字一致（S1X-b-1）。`pyre.tsv` golden 新增 14 筆語料（add-only）。
- 修正 Rust CLI `event add --file`：規則 JSON 含孤立 surrogate 跳脫（如 `"\udc80"`）時，原本依 RPC-H-03 改寫成 U+FFFD 後照送並寫入 daemon（exit 0）；現比照 Python 在連線成功後、送出前以 `INTERNAL_ERROR`（context=`event.rule_set`，訊息 `'utf-8' codec can't encode character '\udcXX' in position N: surrogates not allowed`，連續者為區間）exit 1 結束，daemon 收不到請求行（S1X-b-2）。回應端的 RPC-H-03（孤立 surrogate 轉 U+FFFD）不變；`sw_proto::pyjson` 新增 `loads_keep_lone_surrogates` 供請求端檔案內容使用。
- 修正 Rust CLI `event add --file`：規則 JSON 以重複鍵覆寫掉含孤立 surrogate 的值（如 `{"lone":"\ud800","lone":"ok"}`，或被覆寫的巢狀物件）時，原本仍以 `INTERNAL_ERROR` 拒送；現比照 Python `json.load`（後值覆寫前值）只依最終物件判定，最終值不含孤立 surrogate 即正常送出（S1-2a65438-1）。最終值仍含孤立 surrogate 時的拒送行為不變。
- 修正 Rust CLI 的 `pyre`：樣式以單獨的 `\` 結尾時，比照 CPython `sre_parse` tokenizer 的預讀語意，取走倒數第二個 token 的當下即報 `bad escape (end of pattern)`，優先於該 token 之後才判定的錯誤（如 `[z-a\`、`[\d-z\` 的 bad character range、`[z\A\` 的 bad escape、`a\8\` 的 invalid group reference、`(?P<\` 的 unterminated name、`a{2,1}\` 的 min repeat）；原本通過的 `(?x)a#c\`（註解內讀到結尾）現亦正確報錯。在此之前已判定的錯誤（如 `++\` 的 nothing to repeat）與偶數個反斜線結尾者不變。`profile test` 的 `checks.<regex>.error` 因此與 Python 3.12.3 逐字一致（S1-2a65438-2、S1X-b-X1）。`pyre.tsv` golden 新增 25 筆語料（add-only）。
- 修正 Rust CLI `event add --file`：規則 JSON 同時含合法鍵「NUL＋U+FD800」（如 `"\u0000\udbb6\udc00"`）與孤立 surrogate 鍵（如 `"\ud800"`）時，兩者原本被當成同一鍵合併，本應拒送的請求被改寫後送出；現比照 Python `json.load` 保留兩個鍵，於送出前以 `INTERNAL_ERROR` 拒送（S1-f2a23b1-1）。拒送時的錯誤位置也不再把合法的 NUL＋U+FD800 或 `\\u0000` 文字誤認為 surrogate，與 Python 相同。只含合法鍵時照常送出。
- 修正 `process_ctl` 測試 `spawn_daemon_detached_new_session` 讀 `/proc/<pid>/environ` 的時序競態：原本 spawn 回傳後立即讀取，若子行程尚未完成 exec，會讀到 fork 自測試行程的父環境（缺 `P4_DETACHED_ENV=supplied`、帶 `HOME=`）或尚未發布的空 env 區段。改為先等 `/proc/<pid>/exe` 指向目標執行檔、再等 environ 非空（3 秒有界期限，逾時以 exe／environ 長度／stat 診斷判失敗）後才讀；`P4_DETACHED_ENV=supplied` 與不含 `HOME=` 兩項斷言不變。`spawn_daemon` 正式行為未改動。
- 收斂 Stage 1 出口 gate 的 cargo 證據綁定與 junit 計數（G2-cargo-evidence-binding-junit-suite-counts），各項皆先以會失敗的測試界定再修正：

  - (1) cargo 執行檔綁定（sol 58e539d#5、3f05797#1）。`cargo_l1_results.py` 於建置後、任何測試執行前記錄每個測試執行檔的 path 與 sha256，執行結束後重新核對（改寫或移除即 `finished: false`），並在報告頂層寫入 `provenance`（`cargo-l1-provenance.v1`）：受測 git HEAD 與工作樹乾淨狀態（開始與結束各一次）、`rustc -vV` 逐字輸出與摘要、RUSTFLAGS／CARGO_ENCODED_RUSTFLAGS 的設定狀態與 sha256（旗標文字不落盤），以及每個執行檔所含的 nodeid。Cargo 固定在收集器所在 repo 執行，並拒絕指向其他 workspace 的 `--manifest-path`，避免把外部產物配上本 repo 的 provenance。`register_p4_evidence.py` 移除登錄時的 `cargo test --no-run` 重建與以 `--list` 推定身分的路徑，改為只核對報告內的紀錄：缺 provenance、HEAD 或工作樹狀態不符、缺 rustc 紀錄、執行檔未唯一對應、缺 sha256，或磁碟上檔案的 sha256 與報告不符（改寫或重建後未重跑）一律 FAIL 並要求重跑。Windows 仍由 `win-test.sh` 呼叫同一收集器，`win-stage-lib.sh` 未修改。
  - (2) junit suite 宣告值（sol 11b1fd4）。P2 `tests/acceptance/check_evidence_index.py::_junit_counts` 同時讀取 testsuite 宣告的 failures／errors；宣告值大於 testcase 層計數即拋出 ValueError（fail-closed）。`check_p4_cases.check_l1` 將其判為 INVALID；pytest 集合的 junit 缺席或無法解析改判 INSUFFICIENT（原先會略過交叉核對）。`register_p4_evidence.py` 的 junit 列表與計數同樣 fail-closed。只拒收「宣告大於實際」方向，宣告值小於 testcase 層者不在此拒收（testcase 層失敗仍由 l1_judge 判 FAIL）。
  - (3) 測試可攜性（sol 3f05797#3）。`tests/test_register_p4_evidence.py` 不再使用 shebang 假 cargo、假 win-runner 與文字 `.exe` 替身（登錄器已不執行任何測試執行檔）；每個測試改用自備的乾淨 git repo 作為受測 repo，使登錄結果不受開發中工作樹的變更影響。
  - (4) manifest 指標邊界（58e539d#4 殘留）。`current-release.json` 的 `dir` 含 `..`、絕對路徑、空段、`.` 或磁碟代號即拒收，與 Rust launcher 的 `current_release_manifest_path` 同一規則；原「絕對路徑照用」的測試案例已依此改為拒收。

  未修改凍結鎖（`l1_required.lock.json`、`p4_required.lock.json`）、selector、l1_judge 判定規則與 `win-stage-lib.sh`；未刪除或弱化既有斷言。plan 04／05 的對應文字由 G10 處理，addenda 列由 G8 處理，本次只在 commit 與本段說明。既有未含 provenance 的 cargo L1 報告將被拒收，須以新收集器重跑。
- Windows `.py` daemon launcher 缺 manifest runtime 時，`daemon start` 訊息改為指出 launcher 與缺少的 runtime 路徑（仍為 `DAEMON_BINARY_NOT_FOUND`、fail-closed）。
- 修正 docker systemd 實跑 harness 的 holder 掃描假釋放缺陷（sol 300f383，Medium）：`scripts/docker/run_systemd_container.py` 的 `_PROC_FD_SCAN` 原本只要 fd 目錄可列舉就把行程計為 `readable`，之後 `readlink()` 的 `PermissionError` 全被吞掉。兩輪掃描都無法解析某個現存 fd 時，該 PID 仍被視為已覆蓋，`_holder_pids()` 可能回傳空集合，使交接測試誤認裝置已釋放。

  現行判準（fail-closed）：掃描 `scan()` 的輸出新增 `unresolved` 清單。fd 目錄列舉失敗（非 `FileNotFoundError`）、或有 fd 的 `readlink()` 失敗（非 `FileNotFoundError`）且未找到目標者，計為 `unresolved` 而非 `readable`。fd 或行程於讀取期間消失（`FileNotFoundError`）與無 fd 目錄者可忽略，不計為未解析。`_holder_pids()` 合併 root 與 daemon 使用者兩輪掃描：行程只要任一身分能完整解析其 fd 表即視為已覆蓋；兩個身分皆無法解析、行程仍存在、且屬於權限所及 uid（0／1000）時拋出 `RuntimeError`（證據不足，不回傳空集合）。判定範圍以 root 掃描時已存在的行程為準，兩輪之間新出現者（例如 `runuser` 父行程）不計入，避免誤報；其他 uid 行程仍不計入判定不足。殘留風險與原註記相同。

  測試：新增 `tests/test_docker_holder_scan.py`（`posix_only` 與 `memory_only`，行程內以暫存假 `/proc` 樹執行與 harness 相同的掃描原始碼，注入 `PermissionError`／`FileNotFoundError`）。涵蓋：可列舉但 readlink 拒絕的行程不得為 readable、同行程另一 fd 命中仍判為 holder、消失的 fd 與行程可忽略、兩身分皆無法解析須 fail-closed、單一身分可解析時以其結果為準、消失的行程不 fail-closed。既有 `tests/test_docker_l15.py::test_holder_scan_fail_closes_only_on_reachable_uids` 未修改、仍通過。本變更不改動任何 L1 凍結鎖或已凍結的測試節點。
- docker smoke 的 selftest 診斷遇到頂層非物件的報告 JSON 時改列「頂層非物件」，不再於 assert 訊息求值時拋 `AttributeError` 吞掉原失敗訊息。
- `test_docker_smoke_two_container` 失敗時把 bridge selftest 報告的 verdict 與非 PASS 檢查附進斷言訊息（POSIX 短 basetemp 於 pytest 結束時刪除，失敗當次證據原本無法事後查閱）；判定不變。
- Stage 1A gate 依 OD-30 (2) 把 Windows `l15-transport-disconnect` 因 com0com 無斷線能力（`HARNESS_CAPABILITY_UNAVAILABLE`）未執行的列判為 BLOCKED-OWNER（不計 PASS），Linux 列仍須 PASS，其他失敗照判 FAIL；延後只適用登記的 verdict 與完整符合的訊息型態，列帶 harness 關閉失敗診斷時不延後。
- Stage 1A gate 依 OD-31 把 Windows `ev-01-spawn-handler` 因 Python 基線 shell handler 在 Windows 不觸發（等待 `ev-fired` 逾時）的列、依 OD-32 把 Windows `sm-04-device-unplug` 的 `cap_missing:by_id_link` SKIP 列判為 BLOCKED-OWNER（不計 PASS）；Linux 列仍須 PASS，其他失敗型態照判 FAIL。
- Stage 1A gate 的 `s1_pytest_full` 逐列對帳保留參數化 id，`[linux]`／`[windows]` 各自恰一次 passed 才放行，不再合併成同 key 而恆判證據不足，也不再以同函式另一參數補位；key 與 pytest JUnit classname 同形並保留完整目錄路徑，不同目錄的同名模組不會合併。
- ### Fixed

  - 修正 Python 基線交接凍結（SC-11 `daemon.handoff_stop`）的 fail-closed 缺口，違反 OD-16 窗口零 TX：TX fence 於期限內未收斂時，`freeze_tx` 回傳未收斂結果，交接回 `SESSION_BUSY`＋`busy`（不再回 `ok:true`），並撤銷本次新建立的 admission 與背景凍結（不凍結、不停止）；probe 於鎖外執行期間完成交接時，結果不得把 session 推進至 READY 或清除 `last_error`；reconcile tick 的 lease 到期、重探排程、console 回收與 lease 自癒區段於鎖內重新檢查凍結；attach 因凍結早退時還原預先標記的 `ATTACHING`。新增互斥交錯測試 `tests/test_handoff_freeze_races.py` 與 `tests/test_stage0_handoff_stop.py::test_handoff_refused_when_background_write_holds_tx_fence`。
- 新增 R-21 整檔豁免防線 `tests/test_policy_r21_allow_guard.py`（逐字複製的雲端審查原文只容許第 3 行一處 structural 命中、不得有 credential／marker）；OD-23／OD-24／能力閘防線與此防線共 12 筆以 add-only 登記進 `s1_pytest_full.linux` 凍結集合。
- OD-24：`scripts/rust/cargo_l1_results.py --list-only` 輸出改為 `{"collected":[...],"ignored":[...]}`，`tests/acceptance/regen_lock.py --l1-add-only` 新增時排除 ignored nodeid（鎖中既有 ignored 列不視為移除，只能逐名 `--allow-removal`）；新增防線要求所有 cargo 凍結集合不得含 `#[ignore]` 列，並自 `s1b_cargo` 逐名移除 5 筆 `#[ignore]` 列（CI `--allow-removal` 與 pinned 清單同步列名）。同次真實收集另登記 `start_windows_python_launcher_without_runtime_does_not_fall_through`（linux、windows 各 1 筆）。
- OD-25：`scripts/rust/win-startup-100.ps1` 改為只做隔離環境——100 次 CLI 執行的子行程 TEMP／TMP／LOCALAPPDATA 指向本次專用的空隔離目錄，隔離目錄內任何新增（不限副檔名）即 FAIL；exe 目錄新增目錄／exe／dll 仍 FAIL；真實 `%LOCALAPPDATA%`／`%TEMP%` 的新增只記於 `ambient_changes`，不再因其他桌面程式的目錄誤報。
- OD-29 (4) `cap_interactive_desktop__exec_or_wait_ctrl_c`：子行程重入補 `--ignored`（首跑空跑根因）、子行程先寫 ready 標記才送事件、委派前重新啟用 Ctrl+C 使 `CTRL_C_EVENT` 可送達新 process group，並由父／子寫診斷檔；期望值不變。runbook 更新新 exe 與重跑指令；新增 OD-28 登出觸發 runbook。
- OD-29：`cap_supervisor_runtime__systemd_hold_blocks_restart_on_failure` 的清理一併移除 release 後留下的空 `<unit>.service.d` 目錄，確保本 host 實跑後 `~/.config/systemd/user` 不留暫時 unit 痕跡；新增擁有者 runbook `docs/rust-refactor/owner-runbook-od29.md`（`cap_interactive_desktop__exec_or_wait_ctrl_c` 需互動 console）。
- 所屬 template 已改名或刪除的 RELEASED 紀錄不再永久阻擋裝置（S1X-a-8，擁有者裁決 OD-63）：載入時實體化為 RELEASED 佔位 session（passthrough、`command_capable:false`），by_id 維持阻擋並跨重啟保留；`device attach COMx` 時佔位移除自身並解除 by_id，已取得的 UART 交 template 偵測在同一 COM 建立正式 session（不以佔位 profile attach、不改綁其他 DETACHED 空槽）。不新增 RPC／CLI 表面；DF-04 說明同步。
- `check_no_onefile_extract.py` 新增 `--private-tmp`（Linux）：於 user+mount namespace 內以 bind 進來的全新空目錄作為獨占 /tmp 執行，其中任何建立或殘留都判 FAIL（含寫死 /tmp 的解壓器），不再因共用 /tmp 的他人事件恆判證據不足；無法隔離時判 INSUFFICIENT。直譯器、本工具、受測 CLI（含 /tmp 下的 symlink）或工作目錄位於 /tmp 下時一律以用法錯誤 exit 2 拒絕。Stage 1 exit driver 改用此模式，並核對報告新鮮度與 `verdict PASS`＋`tmp_isolation`。
- 依非實作者 oracle 審查（`docs/rust-refactor/reviews/s1x-oracle-review-1.md`）後續：Spike 3 主／oplock 分開記錄案例的替身改由第一次 rename 請求觸發 break（修正高負載下的 INSUFFICIENT 誤判）；SC-18 被拒請求的零 TX 檢查前確保距被拒回傳已過 wire 落盤等待上限並 settle，並新增「被拒請求延遲落盤＋最後一次送出遺失」必 FAIL 的回歸；L1 新增 `autostart_resend_carries_original_command_params`，斷言 SC-18 重送的 `command.submit` params 與原請求相同且請求數為 1。
- 修正 Stage 1 擁有者機台登記掃描（`scripts/rust/owner_gated.py`，sol ccf29ce）的靜默消失缺口：owner-gated 節點若同時列於 `collected` 與 `deselected`、且 `results` 無對應列，舊版 `scan_cargo_report` 仍視其為「存在」，`owner_gated_skipped` 與 `absent_expected` 皆不列，最小報告可使 `l1_judge` 判 PASS，`stage1a_gate.py` 與 `check_p4_cases.py --check` 因而不列 BLOCKED-OWNER 亦不列缺失。現改為：`present` 不再計入 deselected 且無結果者；deselected 且無結果的擁有者節點一律列入 `owner_gated_skipped`（BLOCKED-OWNER 待補），登記列另列入 `absent_expected`（收集失效，INSUFFICIENT）。`scan_cargo_report` 新增回傳鍵 `owner_gated_deselected`。本次未修改 `l1_judge.py`、`stage1a_gate.py`、`check_p4_cases.py`、凍結鎖與 selector；新增 `tests/test_rust_owner_gated.py` 覆蓋 scan 層與兩支閘門的子行程情境。
- 修正 interactive 命令改以 `interactive:<lease_id>` permit 送出後，取消若落在送出前檢查與實際提交之間仍會寫出命令的競態：permit 帶著原命令 `cmd_id` 的取消身分（`TxPermit.cancel_op_id`），由 TX fence 內的提交點同時檢查 `cmd_id` 與 lease op 的撤銷狀態，取消後零 TX 並回 `FLUSHED_BY_RECOVERY`、關閉本命令開的 lease（sol S1-6485e90-1）。
- R-21 整檔豁免防線在無 policy engine（CI）時改以釘選的 engine baseline markers 解析 marker 集合（與 `resolve_markers` 同式，集合為空即 FAIL），修正 CI 上 marker 維度空轉；新增無 engine 反證測試並登記進 `s1_pytest_full.linux`。
- 撤回 `68d0941` 以 `--l1-add-only` 夾帶回 `s1b_cargo` 的 10 筆已由 OD-16／OD-17 核准移除的凍結列（cap_* 擁有者機台列、`windows_switch_running_exe_rename`、`real_mkbundle_dev_output_verifies`），經 `regen_lock.py --allow-removal` 逐名撤回，修復 `test_l1_lock_frozen_set_excludes_capability_gated`。
- `session bind` 不再繞過 OD-63 以佔位 profile 實體化 RELEASED 佔位 session（sol 增量審查 S1-9990b18-1）：對佔位 bind 比照 `session attach` 的 RELEASED 早退，回 `ok:true`、`released:true`、`recommended_action:"device_attach"`，不解除 by_id 阻擋、不寫 binding override、不取消在途 attach、不開埠；`_attach_by_id` 另加防線，佔位 session 一律不建 bridge（attach worker 也不對佔位重試）。佔位仍只能經 `device attach` 解除後交 template 偵測。
- `device attach` 對 RELEASED 佔位 session 開埠遇一般 OSError（如 dialout 權限不足的 `PermissionError`、`EIO`）時不再讓裝置成為孤兒（sol 增量審查 S1-9990b18-2，OD-63）：比照成功分支交接，佔位移除自身並保留原 COM，交 dynamic 偵測重新開埠；仍開不了埠時依現行 dynamic 開埠失敗語意（有 passthrough fallback template 即在原 COM 留下 `DETACHED`／`ATTACH_FAILED:<例外名>` 列），修好後可再 `device attach`，不必拔插或重啟 daemon。回應仍為 `ok:true`＋`DETACHED` session，不新增 RPC／CLI 表面。
- SC-18 原生案例的首次 `cmd submit` 接受原驗收形狀（直接成功）或零 TX 的 `SESSION_NOT_READY` 拒絕，其他錯誤一律 FAIL；passthrough READY 等待上限改為 120 秒。
- SC-18 原生案例只比對自身開始後的 DUT TX（wire 為整個 B 輪共用），並要求該段恰為 daemon 實際送出的 `echo X\n` 一行；修正從未在原生跑到的 `echo X\r` 錯誤期望。
- SC-18 原生案例在成功送出後有界等待 bridge 證據 writer 落盤再比對 TX，並把被拒請求的零 TX 檢查移到 READY 等待之後。
- Stage 1A gate 撤除未經 OD-22 授權的「oplock rotation 完成 ≤ 600 ms」FAIL 條件；OD-22 上限只作用於 append 延遲樣本，rotation 仍須在某次受上限涵蓋的 append 內完成。
- Windows Rust CLI 以 on-demand／`daemon start` 啟動背景 daemon 時，不再讓 daemon 繼承 CLI 的 stdout／stderr pipe；擷取 CLI 輸出的呼叫端（agent、`subprocess.run`）在 CLI 結束後即 EOF，不再等到 daemon 結束（SC-18 autostart 在原生 Windows 卡死 3600 秒的根因）。
- Windows 黑箱 dev bundle 的內嵌 3.12.3 runtime 依 PyYAML 與 pyserial 實際匯入位置（含 user site）補入 `._pth` 並驗證兩者可匯入；修正 B 輪 on-demand daemon 開 COM20 時 `ATTACH_FAILED:OSError`（SC-18）。
- Windows Rust CLI 在 manifest 宣告 `.py` daemon launcher 但缺 manifest runtime 時改為 `DAEMON_BINARY_NOT_FOUND` fail-closed，不再落到 CLI 同層 `serialwrapd.exe` 而繞過版本配對。
- Windows bridge selftest 資格檢查輸出 raw verdict 與報告／目前／核准 tree 診斷，`selftest-result.json` 的 `reason` 區分 raw 失敗與核准 tree 不符；判定不變。
- `file push`／`file pull` 傳輸中因 drain、bridge 世代過期或取消中止且已寫出 ≥1 byte 而回 `COMMAND_ABORTED_IN_FLIGHT` 時，比照一般命令（BC-03）寫 `command_aborted_in_flight` WAL META（編排者裁決 S1X-a 第 2 輪 SPEC-GAP 1：欄位與時機相同）：`source=system`、`cmd_id` 為該次傳輸的 cmd_id 前綴 `ft-<8hex>`（各子命令 TX 紀錄為 `ft-<8hex>-<子命令>`）、`confirmed_tx_bytes` 為整段傳輸累計、`tx_outcome` 依同一規則判定，於映射當下（回應送出與 foreground 操作釋放之前）寫入；零寫出回 `FLUSHED_BY_RECOVERY` 時照舊不寫。一般命令與 file.* 共用同一個 META 寫入 helper。
- 收緊 Stage 1 驗收與 0.4.0 升級驗證：SC-18 以 bridge barrier／checkpoint 核對完整 TX wire 前綴；出口 driver 只豁免 gate 已判定的 OD-30～OD-32 Windows `BLOCKED-OWNER` 列；正式候選 bundle 隔離 Python runtime、自帶 PyYAML 且不編入測試故障注入 feature。升級容器不再安裝系統 PyYAML 或共享 site-packages，避免掩蓋一般 pipx 使用者缺少執行依賴。
- Stage 1 出口 G9b：補上 POSIX 回滾入口 symlink 的啟動回歸測試（sol 72a887e，Low）。新增 `crates/sw-cli/tests/rollback_entry_symlink.rs`：穩定入口 `bin/serialwrapd` 為指向回滾目標版本 launcher 的 symlink 時，on-demand 回滾的 `spawn_daemon` 必須以該入口啟動，測試直接斷言 spawn 的 argv[0]、入口解析結果與入口位元組，不再只依賴版本回報替身。spawn 路徑以原生 `Path` 比較，保留入口身分斷言並接受 Windows 的 `/`、`\` 等價分隔符表示。以暫時把入口判定還原為 `is_file()` 語意驗證測試會失敗（spawn 改用 CLI bundle launcher），驗證後已恢復。本次未變更產品碼 `crates/sw-cli/src/rollback.rs`。
- 修正 func-test runner 的未解析樣板檢查（`TestRunner._require_resolved`）把合法的 shell 參數展開誤判為樣板的缺陷：原本以 `\{([a-zA-Z0-9_.]+)\}` 掃描展開後的字串，`${HOME}` 這類 DUT 端 shell 形式會被判成未解析樣板並拋出 StepError，例如 `cmd submit --cmd "echo ${HOME}"` 在送出前即被拒絕。

  現行判準（`func-test/runner.py::_UNRESOLVED_TEMPLATE_RE`）：裸 `{var}`／`{var.field}`（前面不得緊接 `$`）與誤加 `$` 前綴的點號形式 `${var.field}` 仍視為未解析樣板並 fail-closed；`${NAME}`（不含點號）與 `$NAME` 為字面字串，原樣送出。`${var.field}` 含點號、不是合法 shell 識別字，因此仍予拒絕，避免 `${after_cmd.cmd_id}` 這類樣板因誤加 `$` 而漏檢。

  已知殘留（未於本次處理）：(1) 不含點號的 `${NAME}` 若實為未就緒的 harness 樣板，無法與 DUT 端 shell 參數從字串區分，會被視為字面字串放行；(2) `_expand` 仍會把 `${NAME}` 中的 `{NAME}` 替換為同名 save_as 變數的值，與 save_as 名稱同名的 shell 變數會被展開錯誤，此行為未變更。

  測試：`tests/test_functest_harness.py` 新增兩組案例，分別驗證 shell 形式（`${HOME}`、`$HOME`、`${A:-b}`）通過檢查，以及未解析樣板（含 `{after_cmd.cmd_id}`、`${after_cmd.cmd_id}`）仍拋出 StepError 且錯誤訊息不列出合法的 shell 形式。
- 穩定 Stage 1A Spike 3 的 Windows helper 證據：ready 記錄以同目錄暫存檔原子發布，consumer 對未完成記錄重試；四種主案例都先確認 helper 已持有現行 WAL 再注入操作。helper 啟動失敗仍輸出符合 schema 的 INSUFFICIENT_EVIDENCE，保留可診斷證據。
- 修正 Spike 3 在 Windows 使用粗解析度 `monotonic_ns()` 量測 append 的問題，改用 `perf_counter_ns()` 並將實際時鐘與解析度寫入證據；helper 到期釋放改以相同 QPC 截止值判定。oplock ACK 記錄 CloseHandle 呼叫區間，gate 對齊 helper 原始 break 記錄及延遲樣本。
- Spike 3「主／oplock 分開記錄」案例的替身改以虛擬 `perf_counter_ns` 推進 lease、break 與 rename 等待，判定不再依賴真實排程；失敗訊息另列 `lease_acquired_ns` 與 append 延遲樣本。
- Stage 1A gate 保留 Cargo 的實際 `FAIL`，並補上 provenance 缺漏與格式錯誤的回歸案例。
- 修正 Stage 1 exit closure 第二輪審查缺陷：handoff holder observer 在隔離 PID namespace 逐次掃描候選行程；bundle evidence reader 與 Rust launcher 一致拒絕不安全指標；Cargo provenance 綁定 repo toolchain 與乾淨 HEAD；Spike 3 以 no-delete share 作主注入並另記 oplock 變體。修正深層 checkout 下 handoff 測試的 AF_UNIX 暫存路徑，並同步 SC-11 的 TX fence timeout 契約與 P8 實作計畫。
- Stage 1 exit closure 第四輪補強 Spike 3 lease 握手與 oplock workload 證據、holder observer 的 zombie leader 判定及短 socket temp root，並保留 Cargo provenance 拒絕理由。
- 修正 Spike 3 unlink 案的 helper 啟動競態：ready 改為首次目錄掃描後回報已持有檔案，unlink 前先確認 helper 實際持有現行 WAL；避免在注入尚未生效時誤判干擾未發生。
- 修正 Stage 1B A/B harness 的 B 輪 daemon 路徑，改由 release manifest 解析版本安裝樹內 launcher；Windows COM autostart 案例也等待 passthrough session READY 後才送出唯一命令。
- systemd autostart hold 驗證失敗的撤銷路徑（`rollback_hold`）比照 release，best-effort 移除已空的 `<unit>.service.d`（user：`remove_dir`；system：`sudo rmdir --ignore-fail-on-non-empty`）；release 的 rmdir 失敗不影響結果改以腳本化非零 rc 的測試固定。
- systemd hold release 移除 drop-in 後，若 `<unit>.service.d` 已空則 best-effort 一併移除（systemd-user 經 `FsOps::remove_dir`；systemd-system 以 `sudo rmdir --ignore-fail-on-non-empty`），目錄內另有他人 drop-in 時保留；`FsOps` 新增 `remove_dir`（空目錄 `rmdir` 語意，預設回 `Unsupported`）。
- 修正 Windows COM 黑箱 runner：raw selftest 通過時執行 COM 與 B 輪診斷案例，並為隔離的 autostart 測試傳入 staging bundle manifest；核准 revision qualification 仍控制最終 PASS。
- `scripts/rust/win-blackbox.ps1`：`Stop-WindowsComBridge` 拋例外時（主流程 catch 與 finally 兜底）也先回寫本機 bridge 證據再刪 scratch，回寫錯誤附到 `bridge_stop`；B 輪結果另記回寫後的 `bridge_wire_output`，避免只留下指向已刪 scratch 的路徑。判定不變（例外路徑仍為 FAIL）。
- `win-blackbox.ps1` 的 COM 序列 bridge 改把 `--evidence-dir` 與 stdout／stderr 寫在 Windows 本機 scratch，停止後（啟動失敗時亦然）整份回寫 `OutputRoot\windows-com\bridge` 並逐檔比對 SHA256；回寫不完整時 bridge stop 降為 EVIDENCE-INSUFFICIENT。避免 `\\wsl.localhost`（9P）上 `os.fsync` 失敗（CRT 一律回 EBADF）使 bridge 未建立 `control.json` 即結束。
- Windows COM 寫入在 setter 或重複 DSR 取樣耗時時，會將實際量到的成本預留於呼叫期限內，再以最後一次 peer 樣本和剩餘期限決定是否寫入。新增延遲 DSR 路徑回歸，確認穩定 peer 可在期限內完成寫入，且不會設定超過剩餘預算的 pySerial timeout。
- 修正 Windows COM peer gate 在最後寫入檢查沿用重連前 settle 起點的競態。DSR low→high 後重新起算 200 ms settle；新回歸確認過渡期間不會把 banner 寫入 COM。
- 修正 sol ca0106f（Medium）：win-serial 端點的期限設定原本在取得讀寫串行鎖之前完成，並行呼叫會互相覆寫 pySerial 的 `timeout`／`write_timeout`，可能使第一筆寫入提早逾時並觸發 `HARNESS_WRITE_UNCERTAIN`；且 setter 會在另一方向 I/O 進行中呼叫，pySerial 會重設整個 COM handle。修正後寫入期限設定於雙向靜止（寫入鎖與讀取鎖皆取得）時執行，鎖序固定為寫入 → 讀取，且期限設定與本次寫入共用寫入鎖。讀取期限固定為開啟時的 50 ms；`read()` 以短讀取輪詢至呼叫期限，不再等待寫入鎖來改設讀取期限，使阻塞寫入期間讀取仍能排空資料。已補交錯測試（以 fake serial 記錄實際期限、資料排空與 setter 違規），既有 com0com 與 peer gate 行為不變。工具 tree 已變動，核准狀態見 `PENDING-OD-S1X-BRIDGE-REVISION` 之 G9 段落（未核准；`APPROVED_REVISION.json` 本輪未變更）。
- Windows `exec_or_wait` 以原始標準 handle 建立行程時，與背景 daemon spawn 暫時取消繼承旗標的區段串行；並新增呼叫端以單一 pipe 合併 stdout／stderr 時 `daemon start` 須立即 EOF 的原生案例。

  此鎖修正沒有決定性回歸測試：合併 pipe 案例只覆蓋 `spawn_daemon` 的去重路徑，拿掉 `exec_or_wait_opts` 的鎖仍會通過（`exec_or_wait_opts` 成功時以 `process::exit` 結束行程，無法在測試內重現並行視窗）。
- `win-com-txrx-bridge` 情境改依規格送 `echo W_1`～`echo W_50`，斷言每個 payload 在 wire 依序恰一次、50 個命令逐一 done（burst 送出後以第二個 `repeat` 逐一檢查），並新增 console bytes 原樣出現的檢查；func-test runner 的 `repeat` 提供 `{repeat.index}`，cli 的 `save_as` 可含參照逐次另存，並支援一層巢狀參照 `{w_{repeat.index}.cmd_id}`。舊情境以相同 payload 送 50 次卻預期 1 次，正確行為也會 FAIL。
- 修正 Windows Rust 黑箱 bundle 將 daemon launcher 留在 staging 樹外的問題，並讓 SC-18 原生案例明確綁定 COM0 至核准的 COM20 DUT。
- 修正 Windows Rust CLI 啟動 manifest 指定的 Python daemon shim 時，改以同一 manifest 的 Python runtime 執行 `.py` launcher。
- POSIX backend 的 `serialwrap setup --on-demand` 在同模式刷新時保留
  `config.yaml` 既有有效 TCP `socket_path`，包含 loopback SSH tunnel；
  不因 endpoint 暫時無法連線而改寫為本機 Unix socket。

  - 保存規則限定目前與目標都是 on-demand、未顯式指定 endpoint 的情境；
    systemd、模式轉換與 win backend 維持既有契約。
  - `./install.sh --on-demand` 可轉交模式旗標；未帶旗標的 auto 安裝在有
    systemd 時會轉換模式，不能視為本次已修復的遠端客戶端流程。
  - 顯式 `--socket`／`--endpoint` 仍供探測使用，setup 寫回 canonical
    socket，並非持久化旗標值。詳見 `docs/setup-tcp-endpoint.md`。
  - 原 PR 的四個新增案例改為隔離測試矩陣，補重跑冪等、一般 RPC 路由、
    斷線保存及各排除邊界；不使用真實 TCP endpoint 或系統控制指令。
  - policy engine 與 PR／release reusable workflow 同步釘選正式 v1.0.18；
    manifest 明確啟用 `branch_source.allowed_prefixes: [feature, fix]`，
    由中央 R-12 原生驗證既有分支契約，不注入自動豁免 label。
  - Policy Check 同時響應 PR 內文更新，R-11 以最新驗收勾選與 event context 重驗；
    不以舊事件快照重跑或豁免宣告檢查。
- 修正 `--source` 打錯或冒用時默默改變恢復行為的問題。外部命令入口的 human／agent 權限依 RPC 原始輸入判定：bare `human` 與 `human:`（沒名字，不分大小寫）正規化為 `human:cli`，依 OD-74 享有 human gate 與逾時升格；明寫 `human:<x>`（包括 `human:cli`）仍依 DF-02 比照 agent，不能由 `source_class` 或正規化結果授權。外部傳 `system:recover` 可能觸發 force clear + reattach，因此來源入口（`command.submit`／`file.push`／`file.pull`／`device.release`／`session.interactive_open` 的 `owner`，CLI 與 RPC 兩端）拒絕 `system`／`system:*` 並在入列與送 UART 前回 `SOURCE_RESERVED`。成功正規化的回應帶 `source` 與 `source_normalized_from`；`command.submit` 回應與 `command.get` 記錄另帶僅供顯示的 `source_class`。內部路徑（human console 行、`recover_session`、self-test、login probe）不經外部驗證。skill、README 與 spec 同步說明 raw-source 權限差異。
- Smart4 空行 prompt 辨識使用獨立且有界的一秒回應窗，不再被小於 reader 排程週期的 RX idle 門檻縮短；已解鎖 shell 不會因過短等待誤送 unlock。PTY fixture 保留短 idle 門檻，提供完整解鎖／nonce 的總時間預算。
- Smart4 shell prompt 後立即接非同步 Wi-Fi log 時，保留 hostname 行首與 `#` 邊界而不要求行尾，避免已完成命令誤判 timeout／partial 並注入 recovery 按鍵。出貨模板 PTY 測試涵蓋 nonce 與 marker 命令；實機驗證由 TestPilot ST-06 案例執行。
- 修正 #237 折行回顯剝除的誤判：舊判定把命令與輸出都去掉所有空白後比對，echo 關閉時若輸出剛好等於命令去掉空白（例如 `cat file` 印出 `catfile`），整行有效 stdout 會被當成回顯刪掉，不需要發生折行就會觸發。現在只接受「命令原文加上終端折行插入的字元」：命令本身的每個字元（含空白）都必須依序出現，只有換行（BusyBox ash）或多出的一個空白（bash readline）可以跳過，插入點彼此至少相隔 20 個字元，且回顯須結束在行尾。既有 BusyBox／readline 折行與帶 prompt 前綴的案例行為不變。
- 命令回顯剝除支援同一行中多次 readline 自動折行，並只在第一個換行前驗證及移除回顯標記，避免命令內容殘留在有效標準輸出中。
- 修正長命令回顯被終端折行拆成多行時殘留在 line mode `stdout` 的問題，同時保留命令中的有效空白。只有原始串流帶 BusyBox ash 的 `\r\r\n` 折行標記時才跨行接合；bash readline 的單行 `" \r"` 插入空白則由呼叫端只在辨識到該控制字元後處理。一般 stdout（例如 `cat file` 輸出 `catfile`，或普通換行輸出 `echo x `／`y`）不會因去除空白或跨行拼接而被誤刪。新增兩種反例回歸，既有 BusyBox／readline 折行測試仍通過。

### Security
- POSIX 開啟 UART 時取得非阻塞 flock 並設定 TIOCEXCL；開啟衝突會拒絕收送並回報可識別的 holder，掃描不完整時在日誌與 daemon status.foreign_holders 標示 holder_unknown。Windows 存取拒絕映射為 DEVICE_STILL_HELD。device.attach 改為同步取得獨占後才進入 ATTACHING，`--force` 不會略過實際開檔與鎖後 holder 檢查；release、rebind 與 hot-unplug 會等在途 PROBE 安全收斂後才交還 handle。動態 session 的 RELEASED 狀態跨重啟保留，裝置離線時不會降為 DETACHED。
- 修正 event 規則 ID 路徑穿越、`contains` flags 驗證與規則載入容錯；client 非 JSON 回應及壞 YAML 改以穩定錯誤回覆；修正 setup state 遷移目標、WSL sudo 閘門、實際命令記錄、minicom broker 路徑與 Windows skill link 複製退路。

## [0.3.2] - 2026-09-21

### Added
- 新增全域 `--bench <code>` 參數：以 `connect` 記住的 bench 代號解析 endpoint，讓後續命令免帶 `--endpoint`。
  
  - 端點解析優先序為 `--endpoint` > `--socket` > `--bench` > config fallback；`--bench` 指向尚未 connect 的代號時回明確錯誤，不靜默 fallback 到本機 daemon。
  - 同步修補 `daemon start`／`daemon stop`（含 systemd 模式 route）與 `remote` 路徑對 bench endpoint 的定址與錯誤處理。
  - README 內嵌的 `serialwrap --help` 區塊同步更新（R-16）。
- 新增 bench 佈署腳本（provider-specific，刻意放 `tools/` 不進 `sw_core`，維持 #185 provider-neutral）：
  
  - `tools/bench-issue.sh <code>`：管理端一鍵發代號——`tunnel create`／`route dns`／產 cloudflared config／打包 `handoff/<code>/` 憑證包／寫入 `benches.yaml`。domain 由 `--domain` 或 `BENCH_ISSUE_DOMAIN`／`SERIALWRAP_BENCH_DOMAIN` 提供，未給即非零退出。
  - `tools/bench-enroll.sh --bundle <dir>`：bench 端一鍵入列——安裝 cloudflared（帶 `NEEDRESTART_SUSPEND=1`）→ 佈署 `/etc/cloudflared/` → 以 `--config` 做 service install → 加 sshd 金鑰限定 drop-in 並 `reload`（不 restart）→ 追加 controller 公鑰 → 跑 CP-1/CP-2 檢查點。任一步失敗即非零退出，且不改動既有 serialwrap 設定。
  - 兩支皆支援 `--help` 與 dry-run，shellcheck 乾淨；`tests/test_bench_tools_cli.py` 以 pytest 包裝覆蓋參數解析與檢查點分支，不需實機。
- 新增 `serialwrap benches`：列出 `benches.yaml` 的各 bench 代號、`connect` 記住的 endpoint 與 tunnel alive 狀態，讓操作者不必自己去翻 `benches.state.json`。
  
  - `bench_registry` 新增 `load_configured_benches()`，供 CLI 直接取全部代號（`resolve()` 改為呼叫它，行為不變）。
  - endpoint 記憶改為嚴格驗證：非字串／空值／非 `tcp://`／非 loopback host 一律視為記憶損壞並回明確錯誤，不再靜默當成「未 connect」。
  - alive 判定改為比對記住的 endpoint 實際 port，而非 `benches.yaml` 宣告的 `local_port`。
  - `connect --code --close` 同步改用記住的 port 拆隧道；tunnel 仍存在時不清除 endpoint 記憶。
  - README 內嵌的 `serialwrap --help` 區塊同步更新（R-16）。
- 新增 `serialwrap connect <code>` 代號連線子命令：從 `benches.yaml` 解析代號，展開成等價的
  `remote -L` 參數並重用既有 spawn 路徑建立隧道，成功後把 loopback endpoint 記入
  `benches.state.json`；`--close` 拆除該代號的隧道並清除 endpoint 記憶。
  
  - 未知代號、參數錯誤一律走既有 `TunnelError` → CLI JSON `{ok:false,error_code}` 邊界，例外不穿越 CLI。
  - 建立失敗時回滾已開的隧道；拆除前驗證隧道歸屬，避免誤關他人或孤兒隧道。
  - endpoint state 更新序列化，避免併發寫入互相覆蓋。
- 新增 provider-neutral 的 bench registry 載入層（`sw_core/bench_registry.py`），讓
  `benches.yaml` 可定義 `target`、`remote_socket`、`local_port`、`ssh_opts`、
  `autossh`，並強制 schema 驗證：拒絕 provider 專屬欄位、要求 `user@host`、
  保留 `ssh_opts` 原樣與 `SERIALWRAP_BENCHES_FILE` 覆寫行為。
- `sw_core/bench_registry.py` 新增 `to_remote_argv(entry)`：把 `BenchEntry` 展開成等價 `serialwrap remote -L` 的 argv（`--remote-socket`、逐項 `--ssh-opt`、`--autossh`、`user@host:port`），供 `connect` 重用既有 spawn 路徑而不重造隧道建構邏輯。

### Changed
- CLI 新增最小控制平面 RPC trace：`-v`/`-vv` 與 `SERIALWRAP_LOG_LEVEL` 可在 stderr 輸出單行白名單 JSON，記錄實際 RPC method、endpoint 來源、遮罩後 endpoint 識別、elapsed、error_code、retry 次數與最後一次主請求 attempt 的 errno。
  
  - 新增專用 `serialwrap.cli_trace` logger，`propagate=False` 且 handler 冪等，不污染 root / `serialwrap` logger；預設 `WARNING`，因此既有 stdout/stderr 契約維持不變。
  - `_run_rpc()`、event 路徑、`daemon stop` 與 `daemon start` 的**前置 health probe／就緒等待** CLI RPC 呼叫統一走同一個 trace wrapper；`event add` 會正確記錄真正送出的 `event.rule_set` method。
  - `-v` / `--verbose` 為公開 help 旗標，README `serialwrap-help` marker 同步更新，不再以隱藏旗標繞過 R-16。
  - trace wrapper 不再因 `trace_sink` 相關 `TypeError` 退回第二次 `rpc_call()`；mutating RPC 維持無額外重送契約。
  - Unix socket path 一律 SHA-256；TCP 僅對 loopback literal 保留 `host:port`。trace 不輸出 params、command、secret、raw endpoint path 或完整 response。
  - `sw_core.client.rpc_call()` 新增內部 metadata sink：`elapsed_ms` 含既有 retry/backoff/TIMEOUT enrich，`errno` 僅取最後一次**主請求** attempt 的 `OSError.errno`，因此 retry 後 success 與 TIMEOUT enrich 失敗都不會留下錯誤 errno。
  
  **regression-case 評估**：新增 `tests/test_cli_diagnostics.py`，搭配既有 CLI / endpoint / timeout / event / Windows seam 測試即可完整覆蓋；此變更只碰 client/CLI transport seam，不依賴真板、真 daemon 或外部工具搶 tty，故不需新增 `regression/` 真機 case。
- 釐清兩條對外契約的邊界，皆為純文件變更、不動實作。
  
  - **`file push` 的檔案大小與通道界線（#188）**：`SKILL.md` 的「避免 base64 inline」原本只寫
    「改用 `serialwrap file push`」，照這條規則走 agent 會把整包 firmware image 也交給
    `file push`。實測一顆 81 MB image 走 SCP 經 LAN 數秒完成；同一顆走 UART 115200
    （原始上限約 11 KB/s，echo-ACK 節流後更低）即使通道穩定也需數小時。現在明訂
    `file push` 適用**數十 KB 內的小檔**（設定檔／腳本／探針），DUT 有 SSH／TFTP／HTTP
    通道時大檔一律走 SCP／TFTP、serialwrap 只負責控制面，`file push` 用於大檔僅能是
    「確認無網路通道後」的明確 fallback。`README.md`（中英雙語）與 `SKILL.md` 的範例
    一併從 `./firmware.bin` 改為 `./probe.sh`——原範例本身正是要避免的反面示範。
  - **`serialwrap remote` 的責任邊界與拓樸模型（#185）**：明訂 `serialwrap remote`
    **不實作 NAT traversal**，只在一個本來就可達的 SSH target 上管理 forward lifecycle；
    可達性由外部 reachability provider 提供（LAN／Cloudflare Zero Trust／Tailscale／
    WireGuard／ZeroTier／VPN／jump host），新增責任分層圖。拓樸重新分級：overlay 已提供
    互相可達性時，`UART host -R→ agent` 為 **preferred**（即使兩端皆在 NAT 後也不需要
    relay 或成對的 `-L`）；public relay 的 `-R/-L` 鏈降為兩端完全互不可達時的
    **fallback**，不再是雙 NAT 的唯一描述。明文記錄刻意**不提供** `--cloudflare`／
    `--tailscale` 之類 provider-specific 旗標、不引入 provider SDK 或執行期依賴——
    provider 細節屬於 `ssh_config` alias／`ProxyJump`／`--ssh-opt`。既有 loopback bind
    不變量、`--remote-socket` 硬化與單租戶 relay 要求在所有拓樸下維持不變。
  
  同時涵蓋 #185。`code_paths`（`**/*.py`／`**/*.sh`／`scripts/**`）未變動，本 fragment
  為自願記錄以利 release 收斂。
- 補上 `serialwrap remote` 的 **agent-pull** 形狀：測試覆蓋、文件範例，以及兩處會誤導的敘述。
  不改 `sw_core/` 任何實作——現行程式碼本來就支援，缺的是驗證與文件。
  
  - **agent-pull 形狀**（`serialwrap remote -L --remote-socket <UART host 的 socket> user@dut:7777`）：
    agent 主動 ssh 進 UART host、把對方的 `serialwrapd.sock` 拉回自己的 loopback，
    **UART host 端不需跑 `-R`、不需任何 relay**。這是「開發機要連一台在 NAT 後的 bench」
    最自然的形狀，搭配把 SSH 架在 overlay 上的 provider 即得到兩端皆只有出站連線的路徑
    （遠端桌面工具用的模型），且不必自己營運 relay。
    `sw_core/remote_tunnel.py` 早已支援——`_direction_args()` 的 connect 分支對「對端是誰」
    無任何假設，全檔亦無強制 `-L` 必須配 `-R` 的檢核——但三個既有 docker 拓樸
    （`direct`／`nat_host`／`dual_nat`）**全是 UART host 用 `-R` 推出去**，方向相反的
    agent-pull 從未被測過，README／SKILL 也沒有任何範例。
  - **新增第 4 個 docker 拓樸 `agent_pull`**（`tools/docker/remote_tunnel_test.sh`）：
    方向反轉，sshd 改跑在 uart 容器、agent 容器主動連入。斷言粒度比照 `topology_direct()`
    ——①預設不啟用 ②session list＋cmd submit/status ③daemon pid 全程不變
    ④close all 後乾淨復歸 ⑤loopback 不變量＋獨立 attacker 容器連不到。
    `realhw/cases/remote.py` 註冊 `rm-topo-agent-pull`（`remote` tier ×7 → ×8）。
    - 兩個新 helper：`uart_sshd_up()` 強制以 `-u root` 在 uart 容器起 sshd
      （`start_uart` 用 `docker run -u tester`，`docker exec` 不帶 `-u` 會繼承該非 root
      使用者、讀不到 0600 的 host key 而 `no hostkeys available -- exiting`；既有
      `sshd_up()` 只用在 `start_plain`/`start_role` 建的 root 容器上，未踩過此坑）；
      `uart_socket_path()` 讀 uart 容器的 `sw-uart.env` 推算 `RUN_DIR/serialwrapd.sock`
      （`DaemonHarness` 用 tempdir，路徑每次啟動都不同，不能寫死）。
  - **`BatchMode=yes` 為強制且不可覆寫**（README 中英雙語＋SKILL.md）：readiness／安全預設
    `-o` 置於使用者 `--ssh-opt` 之前，OpenSSH 取同鍵第一個值，故蓋不掉（刻意如此）。
    後果是不接受任何互動式認證；provider 憑證會過期時（如 Cloudflare Access token），
    過期會讓 ssh 直接失敗且無有用診斷，無人值守需用 service token 或事先 refresh。
    此限制先前完全沒有記載。
  - **修正 `--remote-socket` 的配對敘述**：原文「`-R`／`-L` 兩端須成對指定同一路徑」的脈絡
    是共享 relay 的硬化情境，但照字面讀會讓人以為 agent-pull 不合法。改為明確界定該配對
    要求只適用 relay 類形狀。
  - 順帶修掉 `role_exec` 一段「connect 端（-L，僅拓樸 3 用）」的過期註解（拓樸 4 也用它）。
  
  **regression-case 評估**：本變更的驗證面**就是** `regression/`／realhw 這一側——新增的
  `rm-topo-agent-pull` 即為回歸 case，涵蓋 pytest 無法覆蓋的部分（真 sshd、真 ssh forward、
  真 unix socket 轉發、跨容器隔離）。不需另加 pytest：`sw_core/` 零改動，無新的 in-process
  行為可測；既有 `tests/test_remote_tunnel.py`／`test_remote_cli.py` 已覆蓋 argv 組裝與 CLI 解析。
- README（中英雙語）與 `SKILL.md` 新增「以 Cloudflare 當 reachability provider」的可操作實例。純文件變更，`sw_core/` 零改動。
  
  - **情境**：agent 跑在本機、bench 在遠端，兩端皆在 NAT 後；本機不裝 overlay client、不對 bench 建立系統級 ssh 關係——只有 `serialwrap remote` 派生的那條 ssh 過去；不自養 relay VPS。這是 #193 拓樸二（agent-pull）的實例化：Cloudflare Tunnel 讓 bench 的 sshd 以 hostname 可達，bench 只跑 `cloudflared`、**不跑 `serialwrap remote`**；本機的 `cloudflared` 只是 serialwrap 那條 ssh 的 per-connection `ProxyCommand` helper，透過 `--ssh-opt` 傳入而非寫進 `~/.ssh/config`。
  - **兩條路線**：Quick Tunnel（無帳號無網域，hostname 每次重啟換，`cloudflared tunnel --url ssh://localhost:22` 一行）與 Named Tunnel 不開 Access（帳號裡有網域，hostname 固定，`tunnel login` → `create` → `route dns` → `config.yml`）。本機指令兩條路線相同。附對照表、bench 一次性前提（sshd key-only／pubkey／`dialout`）、以及「先用純 ssh 驗 ProxyCommand」的里程碑。
  - **刻意不寫 Access**：它是把服務發佈給組織的企業形狀工具，對「我連我自己的 bench」是錯的量級；其瀏覽器登入 token 會過期、撞上 serialwrap 強制的 `BatchMode=yes` 會靜默失敗。只註明日後要加需用 service token。
  - 附自養 relay（拓樸三）與 tmate 的一句話對照，避免讀者再繞一次：前者功能等價、差在誰養會合點；後者同為「別人養 relay＋token 會合」但只橋 terminal 不傳 socket。
  - 寫進文件的 `cloudflared` 旗標（`tunnel --url`／`access ssh --hostname`／`--service-token-id`／`--service-token-secret`／`tunnel route dns [TUNNEL] [HOSTNAME]`／`service install`）已對 cloudflared 2026.8.3 的 `--help` 逐一核對；`ssh://` ingress scheme 以離線 `tunnel ingress validate` 驗證為 OK。未實際開 tunnel（會把本機 sshd 曝到公網），Cloudflare 端到端待帳號加上網域後由使用者實跑。
- README（中英雙語）與 `SKILL.md` 的 Cloudflare 路線 B（Named Tunnel）補上 2026-09-16 真機實跑發現的兩個坑，並註明已驗證版本。純文件變更，`sw_core/` 程式碼零改動。
  
  - **`tunnel login` 要選 zone 再按 Authorize**：只登入 Cloudflare 帳號不會產生 `~/.cloudflared/cert.pem`，cloudflared 會一直印 `Waiting for login...`。
  - **`sudo cloudflared service install` 找不到設定**：sudo 之下 `~` 是 `/root`，直接執行報 `Cannot determine default configuration path`。步驟改為把 `config.yml` 與該 tunnel 的 `<UUID>.json` 搬到 `/etc/cloudflared/`、改寫 `credentials-file` 路徑，再以 `--config` 明確指定安裝，並以 journal 的 `Registered tunnel connection` 當檢查點。
  - 註記路線 B 已以 cloudflared 2026.9.1 於 WSL2 Ubuntu 24.04 bench 端到端實跑（純 ssh 往返約 3 秒、`cmd submit` 取得真實 UART 輸出），對應 #197 Phase 2／Phase 3 的 Named Tunnel 部分；Quick Tunnel（Phase 1）與重開機測試仍待做，故本 PR 不關閉 #197。
- README（中英雙語）新增「新 bench 佈署檢查清單」：把原本分散在 Cloudflare 實例、bench 代號、發代號與入列三節的資訊，收斂成一份可逐項打勾的操作清單——每網域一次的帳號前提、新 bench 在跑腳本前要自備的條件（含 socket 路徑確認與監管模式選擇）、三條佈署指令、controller 端驗收步驟，以及「已跑 Named Tunnel 的 bench 不可裸跑 `cloudflared tunnel --url`」的陷阱。
- 回填 Cloudflare 路線 A（Quick Tunnel）的真機實跑結果與一個新坑：bench 若已跑 Named Tunnel，裸的 `cloudflared tunnel --url ssh://localhost:22` 會沿用 `/etc/cloudflared/config.yml` 的 `tunnel:`／`credentials-file:`，起出來的是**該 Named Tunnel 的第二個 connector** 而非 Quick Tunnel——仍會印出 trycloudflare hostname，但該 hostname 一律回 `websocket: bad handshake`，且 production hostname 會被 edge 分流到這個多出來的 replica。必須以 `--config <空檔>` 隔離，並檢查啟動的 `Settings: map[...]` 不含 cred-file。同步標註路線 A 已驗證版本與延遲數據（README 中英兩段＋SKILL.md）。
- 架構事實層（#200）：
  - 新增 serialwrap 來源固定的原生 Archify 流程架構 HTML 與 facts／JSON，區分命令呼叫鏈、Session、lease、背景結果及實體證據。
  - 補齊中英 README 入口、文件負控制與只讀 Architecture HTML CI；不改 runtime、不部署 github.io，清除中斷留下的一次性傳輸檔。
  - 交付驗收包含來源雜湊核對、原生 HTML 逐位元組重建及 CI 中實際 file:// 瀏覽器測試；驗證紀錄與最終 CI 狀態附於 PR，並與使用者流程驗收、實機 E2E 分開記錄。
- 文件對齊 bench 代號層：README 中英雙語新增「bench 代號」與「發代號與入列」兩節（`connect`／`benches`／`--bench` 用法、`benches.yaml` 五個必填欄位 schema 與 provider-neutral 約束、endpoint 記憶與解析優先序、`tools/` 兩支佈署腳本的職責與檢查點）；`docs/serialwrap-spec.md` §11.1 補 `--bench` 與 `remote`／`connect`／`benches`；`sw_core/assets/skill/SKILL.md` 補精簡版供 agent 取用。
- 同步 hamanpaul project policy 1.0.15 → 1.0.17：`.project-policy.yml`、`Policy Check` workflow **與** `Publish Release` workflow（`uses:` 與 `policy_engine_ref` 雙重釘選至 `9e7fabbf0b5eea9ad933fa6798764b723934a0b7`）、canonical `CLAUDE.md`（symlink `AGENTS.md` / `GEMINI.md` / `.github/copilot-instructions.md` 自動跟隨，含內文兩處內嵌 pinned SHA 安裝指令引用）全數同步至 v1.0.17。1.0.16／1.0.17 對下游 repo 未新增或變更任何規則，僅上游引擎自身的 distribution identity、runtime bundle 與 release workflow 修正，故本次為純版本同步；其中 1.0.16 引入的引擎版本 gate（執行中引擎版本與 repo 宣告的 `policy_version` 不符即 fail-loud）是本次同步的實益。

### Fixed
- 檔案傳輸新增 base64／OpenSSL 雙向工具 fallback 與可選的 `max_console_line_chars` 單行預算；
  以實際成功 sentinel 驗證 probe、chunk、checksum 與搬移，避免命令回顯或 prompt 假成功。
  profile 不足以容納固定命令時會在 TX 前回報 `CONSOLE_LINE_LIMIT_TOO_SMALL`。
  preflight 的驗證 payload 受實際檔案長度封頂；pull 的 encoder 失效、partial failure
  marker、GNU escaped `md5sum` 與 YAML target budget 物化均有回歸防線。
- `session pin` 對既有 session 恢復生效，`others-template` fallback 不再是沒有出口的單向門。
  
  - **根因**：#95 建立的四層優先序（pin > sticky > detect > fallback）只實作在
    `_attach_by_id_dynamic`——也就是「該裝置**從未**建過 session」的路徑。既有 session 走
    `_attach_by_id`，它以 `device_by_id` 找到 session 後就原封不動沿用 `session.profile`；
    而 `clear_session` 只 detach bridge、**不刪 session 物件**，於是 re-attach 又回到
    `_attach_by_id`。結果是 `session pin` 被接受、被寫進 `state.json`（key 正確），然後
    在 attach 時被完全忽略——連 `session clear` 強制重新 attach 也一樣。pin 的說明是
    「最高優先，繞過偵測」，是使用者唯一被告知的逃生口，而它是壞的；配上 fallback 的空
    `ready_probe` 讓 `command_capable` 永久 false，掉進 `others-template` 後**沒有任何 CLI
    途徑**能救回，只能改設定檔再重啟 daemon（#182 描述的代價）。
  - **修法**：新增 `_reresolve_profile_on_reattach()`，在 `_attach_by_id` 開 bridge **之前**
    重新解析既有 session 的 profile：
    - **pin**：命中且與現行 profile 不同即改用該 template，`profile_source` 標 `pin`。pin
      存在即為最高優先，命中與否都不再往下偵測（維持「繞過偵測」契約，不開 PROBE bridge）。
    - **fallback 視為暫時分類**：`profile_source == "fallback"` 是**未經量測**的結果
      （attach 當下板子還在噴 boot log、`last_probe_at` 為 `null` 就會掉進來），因此下一次
      attach 以獨立 PROBE bridge 再偵測一次（與 `_attach_by_id_dynamic` 對稱）。
      `yaml-target` / `sticky` / `detected` 是宣告過或量測過的，一律不重解析。
    - 偵測會送 `\r`，故 boot quiet window（#130 U-Boot autoboot 保護）內跳過；session 已有
      bridge 時也跳過（避免再開 PROBE bridge 造成 two-reader）。
  - **`_rematerialize_profile_locked()`**：原地 mutate 既有 session 物件而非重建——
    `retained_consoles`（保留給 human minicom 的 PTY）、boot quiet 狀態等執行期欄位都掛在
    該物件上，重建會把正掛著的 human console 一併丟掉。保留 `com` / `act_no` /
    `device_by_id`；alias 只在仍是自動產生的 `<profile_name>+<act_no>` 形式時跟著改名，
    使用者自訂過的一律保留。`session_id` 依新 profile 名重算（`others-template:COM2` →
    `prpl-template:COM2`），並同步搬移 `_sessions`（以 comprehension 重建以保留插入順序，
    #186 的 tiebreak 看得到它）／`_binding_overrides`／`_reprobe_probe_locks`／
    `_loaded_released`／alias registry。新 session_id 已被別的 session 佔用時不動作，
    避免把兩個 session 併成一個。
  - **`self-test` 給得出可執行的出口**：`profile_source == "fallback"` 的 PASSTHROUGH 分類
    改為把最近的 RX 餵給所有非 passthrough template 的 `prompt_regex`（`_suggest_profile_from_rx`，
    與 `serialwrap profile test` 同源的判斷），命中則回 `recommended_action: "pin_profile"`
    ＋ `suggested_profile` ＋可直接照抄的兩行 hint，而不是只回 `console_attach`。
    `others-template` 這類 passthrough template 的 `prompt_regex` 是 `.*`、恆真，一律排除在
    建議之外。顯式宣告的 passthrough（`yaml-target`，如 `uboot-template` target）不勸退。
  - **`PROFILE_NOT_COMMAND_CAPABLE` 的 hint** 改為寫出可用的動詞（`session self-test` →
    `session pin` → `session clear`），並明講 `command_capable` 純粹由 `ready_probe` 決定、
    **與 session state 或 console 是否被佔用無關**——#181 的排查一開始正是被「COM2 有
    console 佔用所以不能下命令」帶偏（實測 COM1 同樣掛著 console 卻能正常 `cmd submit`）。
  - **文件**：`README.md`（中英雙語）的 profile 解析優先序補上「每次 attach 都重新套用」與
    fallback 的暫時性；`session pin / unpin` 段落原本寫「對已存在的 session 下次 daemon
    重啟才生效」已過期，改為 `pin` + `session clear` 即可。`SKILL.md` 補 fallback 出口 SOP
    與 `command_capable` 的判準澄清。
  
  **regression-case 評估**：新增 `tests/test_profile_reresolve_on_attach.py`（22 個 pytest，
  修復前全數可重現地 FAIL）——涵蓋 pin 對既有 fallback session 生效、session_id 重算與
  COM／act_no／alias 保留、pin 命中不開 PROBE bridge、跨重啟、`yaml-target` 不受影響、
  未知 profile no-op、session_id 佔用時不合併、fallback 再偵測、偵測仍失敗時維持原狀、
  boot quiet 內不偵測、`detected` 不重偵測、已有 bridge 時不偵測、`_attach_by_id` 確實接上
  再解析，以及 `self-test` 的建議與 hint 文字。全部為 in-process session-state 與純函式
  邏輯，unit/mock 已完整覆蓋，**不需**新增 `regression/`（TestPilot 實機）case——本修復
  不依賴真板 boot 時序、USB 列舉順序或外部工具搶 tty。
- explicit `targets` binding 的 `device_by_id` 現在對其他 target 排他：restart 後不再受
  profile 檔案載入順序（`self._sessions` insertion order）擺佈而把裝置指派給錯的
  session。
  
  - **根因**：`SessionManager.__init__` 套用持久化 `_binding_overrides`（`session.bind`
    或 `_attach_by_id` 的 DETACHED-rebind fallback 留下的紀錄）時，未檢查該值是否與
    「另一個 explicit target 自己在 YAML 宣告」的 `device_by_id` 衝突。實測（TI XDS110
    探棒兩個 CDC-ACM port）：`00-com2-prpl.yaml` 綁 `COM2` 到一顆未插著的 CH340；另一份
    profile 檔把 `COM3`/`COM4` explicit 綁到 XDS110 的 `-if00`/`-if03`（皆在線）。
    `systemctl restart serialwrap` 後 `COM2` 佔用了 `-if00`、`COM3` 反而 `DETACHED`；
    把 XDS110 的 profile 檔改名成排序上先載入即可讓結果反過來——即裝置指派實際上是
    first-come-by-load-order。
  - **修法**：`__init__` 建 session 前先收集本次載入的所有 explicit target `device_by_id`
    宣告集合；套用某 session 的持久化 override 時，若該值與**另一個** target 自己宣告
    的值衝突，視為過期殘留紀錄，改用該 target 自己的 YAML 宣告值，並清掉這筆過期
    override，避免下次載入再誤用。修復後「哪個 target 拿到哪顆裝置」不再依賴 profile
    檔案載入順序。
  - 刻意不動 `_attach_by_id` 的 DETACHED-rebind fallback 本體：那條路徑同時也是
    `test_session_bind.py::test_auto_bind_on_device_attach` 涵蓋的既有功能（`targets`
    用佔位符 `device_by_id`、讓任意上線裝置依 `act_no` 自動填入指定 COM slot），與本次
    要修的「明確裝置被搶走」不是同一件事，收窄修復範圍避免波及該功能。
  - **文件**：`README.md` 新增「範例：debug probe（如 TI XDS110）passthrough explicit
    target」小節，附可直接套用的 profile 範例，並記錄兩個 bench 排查坑：探棒韌體版本
    內嵌在 by-id 字串裡（升級韌體後綁定會安靜失效）、UART baud 常非模板預設的
    115200（本例實測 921600）。
  
  **regression-case 評估**：`tests/test_explicit_target_device_ownership.py` 新增兩個
  pytest（重建 restart 情境本身、驗證結果與 profile 傳入順序無關），修復前皆可重現地
  FAIL、修復後 PASS；純 in-process session-state 邏輯，unit/mock 已完整覆蓋，不需另加
  `regression/`（TestPilot real-hw）case。
- WAL 檔案不存在時不再靜默回 `ok:true` ＋ 空陣列；daemon 會自癒重建被刪掉的 WAL 目錄。
  
  - **事故**：daemon 同一 PID 連續運行六天，`log tail-raw` / `log tail-text` /
    `wal export` 全部回 `ok:true` ＋ 空陣列 ＋ rc=0，而 `current_seq` 已累加到
    1,261,000——WAL 目錄被外部工具 rmtree 掉了（testpilot 的 `clean_wal()`，已於
    hamanpaul/testpilot-core#36 追蹤），服務對此毫無所覺、也不告訴任何人。該 bench
    六天的 console 紀錄因此無法回溯，兩輪事故取證落空。`doctor` 的 `wal_dir` 檢查
    當時回的是 ok:true——它只比對 shell/daemon 的 WAL_DIR 是否一致並印出路徑，
    **從不檢查該路徑是否存在**。
  - **機制修正**：issue 原文推測是「daemon 對著已 unlink 的 fd 續寫」。實際不是——
    `append()` 每筆都重新 `open(path, "a")`，被刪掉的是**整個目錄**，於是每次 append
    都以 `FileNotFoundError` 失敗、被既有的 `except OSError` best-effort 分支吞掉
    （#79 STA-1 的「稽核寫入失敗不得讓 RX thread 崩潰」），而 `_seq` 照常累加。
    告警確實有發，但走 `logging` 而沒有任何 log 落地（正是 #171 的論點）。
  - **自癒**：`append()` 撞到 `OSError` 時先 `os.makedirs(wal_dir, exist_ok=True)`
    並重試一次；成功即續寫並告警（記 `recreated_count`），重試仍失敗才維持既有的
    best-effort 標 loss 行為（記 `write_failures` / `last_write_error`）。因為每筆
    append 都重開檔，目錄被刪之後**下一筆寫入**就會偵測到並修好，不需要另開週期性
    自檢執行緒。
  - **讀取路徑誠實化**：`WalWriter.health()` 攤開 `wal_dir` / `wal_path` /
    `wal_dir_exists` / `wal_file_exists` / `wal_dir_writable` / `current_seq` /
    `write_failures` / `last_write_error` / `recreated_count` / `healthy`。
    `log.tail_raw` / `log.tail_text` / `wal.range`（＝`serialwrap wal export`）在
    「`current_seq > 0` 但現行檔不存在」時回 `ok:false` ＋
    `error_code: "WAL_MISSING"` ＋ 實際 `wal_path` ＋ 可行動 hint。
    **`current_seq == 0` 不誤報**——全新 daemon 尚無 UART 流量時檔案本來就還沒建立。
    成功路徑也一律帶 `wal_path` / `wal_file_exists`，讓呼叫端分辨「查得到但沒有符合
    的紀錄」與「稽核檔案不見了」。
  - **輪替可分辨**：`wal.range` 另回 `available_from_seq`（現行檔最小 seq）與
    `rotated_out`（請求區間是否落在已輪替掉的範圍），使「這個區間本來就沒有紀錄」與
    「曾經存在但已被 rotate 掉」不再都只是空陣列。
  - **`doctor` 新增 `wal_writable` 檢查**（消費 `health.status` 新增的 `wal` 欄位）：
    實際驗證目錄存在且可寫，**非 advisory**——稽核紀錄整個消失必須拉低 doctor 整體
    ok。既有 `wal_dir`（shell/daemon 一致性）維持 advisory WARN，兩者各司其職。
    `tests/test_doctor.py` 的兩份 pinned 清單同步更新。
  
  **契約變更**：WAL 檔案缺失時三條讀取路徑由 `ok:true` 改為 `ok:false` ＋
  `WAL_MISSING`。這是本 issue 的核心訴求（先前的靜默成功正是讓事故延續六天的原因）。
  只讀 `records` / `lines` 的呼叫端行為不變（仍是空的）；檢查 `ok` 的呼叫端會開始看到
  失敗——那正是期望的行為。
  
  **regression-case 評估**：新增 `tests/test_wal_missing_detection.py`（19 個 pytest，
  修復前 18 個可重現地 FAIL）——涵蓋 health 欄位、rmtree 後自癒重建並告警、重建後可再
  讀、重建失敗時標 loss 且不崩、`available_from_seq`、三條讀取路徑回 `WAL_MISSING`、
  全新 daemon 不誤報、成功路徑帶 `wal_path`/`wal_file_exists`、`rotated_out` 判定、
  `health.status` 暴露 wal 健康，以及 doctor `wal_writable` 的四種情形與非 advisory
  性質。全部可用 tmpdir ＋ `shutil.rmtree` 精確模擬，**不需**新增 `regression/`
  （TestPilot 實機）case——本修復不依賴真板時序或外部工具。
- Session ownership 補強（#198）：
  - 補強同一 session 的 foreground/file transfer admission 與 operation
    epoch cleanup；競爭 writer 會以 `SESSION_BUSY` 拒絕且不產生 UART TX，舊
    bridge callback 不會清除新 epoch 的 busy 狀態。
  - 操作期間的新 POSIX／TCP human console 延後取得 raw ownership；raw write 在
    實際寫入前重驗 admission，已接收輸入進 bounded deferred buffer。收尾在
    manager lock 外回放，保留 agent interactive 接管與 FLASHING 優先丟棄政策。
- #198 補充 review fix：未知 `SERIALWRAP_LOG_LEVEL` 安靜回退 `WARNING`，數字值固定最多
  4300 位（不計合法負號），超限不受 Python 整數字串轉換限制設定影響；`setup` 的既有
  `health.ping`／`mcu.status` RPC 接入 CLI trace 且保留原 probe 順序、timeout、best-effort
  與 `FLASHING_BUSY` 行為；F7 對明確 `CHECKSUM_MISMATCH` 回報
  `FAIL/test/binary_roundtrip_mismatch`，不再被工具探測結果降為環境 `SKIP`。
  `rpc_call()` 的 trace sink 例外也採 best-effort，不覆蓋既有 RPC 結果或重試／enrich 行為。
- 修復 `SessionManager._probe_external_holder` 在非 POSIX 或 Windows 環境下因 `os.stat` 結果缺乏 `st_rdev` 屬性而拋出 `AttributeError` 的問題。
  
  - **根因**：`_probe_external_holder` 直接存取 `os.stat(real_path).st_rdev` 與 `os.stat(fd_path).st_rdev`，原僅以 `try ... except OSError` 包裹。在非 POSIX / Windows 等缺少 `st_rdev` 屬性的環境下，直接存取會引發未捕獲的 `AttributeError`，中斷 holder 探測與狀態判斷。
  - **修法**：兩處皆改以 `getattr(..., "st_rdev", 0)` 防禦性取得。若值為 `0`，依契約不視為裝置同一性證據（由既有 `if not matched and target_rdev:` 排除），避免跨裝置誤配；同 path 字串比對及正常 POSIX char-device 裝置比對維持原有邏輯。
  - **測試與邊界**：新增 `tests/test_holder_probe_portability.py`，驗證 endpoint 缺 `st_rdev`、fd 缺 `st_rdev`、正常 POSIX `st_rdev` 匹配、不同 `st_rdev` 不誤判、同 path 匹配、`rdev=0` 不誤判、無 `/proc` 安全回傳空結果等情境。
  - **regression-case 評估**：本變更屬 in-process 平台相容屬性存取，pytest 邊界測試已完整覆蓋；真實 Windows 序列埠與外部 flasher 斷線為既有實機回歸項目，本輪不假稱實機通過，無需新增 `regression/` 案例。
- Windows（nt）上 `wal reset` 與 WAL 大小輪替不再對目錄做 POSIX fsync：`os.open(<dir>)` 在 Windows
  會拋 Permission denied，導致 `wal.reset` RPC 回 EXCEPTION（檔案已輪替但 seq 未歸零）、
  每次輪替誤記「WAL 輪替失敗」警告。兩處抽成 `_fsync_dir()`，nt 跳過（比照 session_manager
  #84 PORT-4 守衛），POSIX 行為不變。

## [0.3.1] - 2026-08-11

### Fixed
- CLI 失敗時 stderr 不再丟棄具體錯誤原因（#172）。
  
  - `_run_rpc`：原本 `resp.get("error_code") or resp.get("message")` 的 `or` 短路，讓有
    `error_code` 時 `message` 永遠不會出現在 stderr——對 `SOCKET_ERROR` 來說，`message`
    正是 `str(OSError)`（errno 與連線細節），三種截然不同的根因（socket 路徑算錯／daemon
    已死／權限不符）被壓成同一個字串，只讀 stderr 的呼叫端（如 testpilot）事後無法定案。
    現在 stderr 一行同時輸出 `error_code`、`message`（有值才追加）與 `hint`（有值才追加），
    形狀為 `serialwrap: {method} failed: {code}[: {message}][（hint: ...)]`；
    `serialwrap: {method} failed: {code}` 這段前綴逐字保留，既有以 substring 比對
    `failed: SOCKET_ERROR` 之類的下游不受影響。
  - 新增 `_mirror_err()` helper，補齊先前只 `_print()` JSON 到 stdout、exit 非零時 stderr
    卻全空的多個出口：`daemon start` 的 `--endpoint` 拒收 / `--endpoint`,`--socket` 不一致 /
    systemd 監管模式重導 `service start`（含 `NEEDS_SUDO`）/ Windows 找不到 daemon binary /
    env file 載入失敗 / daemon 提前結束 / daemon 逾時未就緒；`daemon stop` 重導
    `service stop` 與 on-demand `daemon.stop` 失敗；`event` 未知子命令與各 `event.*` RPC
    失敗；`remote`（native Windows 不支援 / tunnel 例外 / 未預期例外）；`setup` 的
    `FLASHING_BUSY` 兩處；`service` 子命令失敗；未知頂層子命令的 `INVALID_ARGS`。stdout
    的 JSON 契約與 `ok:True` 路徑完全不動。
  - 對應實地事故：systemd-system 模式未帶 `--with-sudo` 執行 `daemon start`
    時，呼叫端原本只拿到 `serialwrap: daemon start failed: ` 這種冒號後空白的字面，
    現在會看到 `NEEDS_SUDO` 與代跑提示（hint）。
- 修正 daemon endpoint 無法被非 wrapper client 發現的問題（#173）：POSIX 上
  `serialwrapd` 過去只有 Windows 後端才會把實際 bind 的 socket 寫回
  `config.yaml`（理由是「POSIX on-demand 模式下 CLI 一定算得出同一個
  `SOCKET_PATH` 預設值」），但部署 wrapper 若以 `SERIALWRAP_STATE_DIR` 把 socket
  搬離 XDG 預設路徑，任何不經過該 wrapper 的 client（例如其他工具內嵌的
  venv、CI runner）就永遠連不到健康運作中的 daemon，只會拿到
  `SOCKET_ERROR`，且沒有任何診斷指出真正原因；更危險的是，這類「探測失敗」
  的 client 若接著自己觸發 on-demand `daemon start`，會在 XDG 預設路徑另外
  spawn 出第二個 daemon，兩個 daemon 同時開同一批裝置（two-reader）。
  
  三處修法：
  
  1. **daemon.py**：拿掉 `_write_config_endpoint()` 呼叫外層「僅 Windows」的
     gate，改為 server 啟動成功後全平台無條件寫入 `config.yaml` 的
     `socket_path`（`_write_config_endpoint` 本身不變，仍是 best-effort、失敗
     只記 stderr、不影響 daemon 運行）。讓「daemon 實際綁在哪」有一個與呼叫端
     環境變數無關的單一事實來源。
  2. **doctor**：新增 `endpoint_reachable` 檢查（非 advisory，會拉低整體
     `ok`）。以與 CLI 相同的解析 seam 得出本 client 會連上的 endpoint 與其來源
     （`config.yaml` 或平台預設），並掃 `/proc` 找出實際執行中的 `serialwrapd`
     行程與其 `--socket` 引數：沒有任何 daemon 行程時視為 on-demand 模式正常
     （advisory ok）；有行程但本 client 解析到的 endpoint 連不上時明確判定
     `not ok`，`detail` 同時列出本 client 解析到的路徑（含來源）與實際執行中
     daemon 綁定的路徑，方便一分鐘內定位落差，而不是像本次事故那樣耗掉一整個
     下午。
  3. **`serialwrap daemon start`（on-demand spawn 防線）**：spawn 新 daemon
     前先掃 `/proc`，若已有 `serialwrapd` 行程且其 `--socket` 與本次 spawn
     目標不同，預設拒絕（`error_code=DAEMON_ALREADY_RUNNING_ELSEWHERE`，訊息
     帶出兩個路徑與修復提示），避免同一批裝置被兩個 daemon 同時開啟；新增
     `--force-spawn` 供已確認情境下跳過此防線。既有「同一個 socket」的冪等
     探測路徑不受影響。
  
  `sw_core/multi_open.py` 的 `detect_multi_open()` 同步擴充：每個偵測到的
  daemon 項目現在附帶從 cmdline 擷取到的 `socket`（供上述 doctor 檢查與 spawn
  防線共用；擷取不到時為 `None`，呼叫端須視為「無法判定、保守處理」）。
  
  README.md 與 `docs/serialwrap-spec.md` 補充「自訂 wrapper 若以
  `SERIALWRAP_STATE_DIR` 搬移 socket，必須讓 config.yaml 同步（本修正後
  daemon 啟動即自動寫入，不需再手動處理）」的說明。
- login FSM 硬化：`POST_LOGIN_CMD_TIMEOUT` 混淆三種原因且 `last_error_detail` 恆為 `null`、`brcm-template` 的 `prompt_regex` 未錨定行首在洪流／banner 板上可誤配登入成功。
  
  - **送 `post_login_cmd` 前的 login guard**：`login_fsm._finalize_ready()` 送出前先查 rx tail 是否命中 `login_regex`／`password_regex`（`login_fsm.matches_login_or_password()`）——命中就代表 `prompt_regex` 誤配（如 BDK login banner 的 `#####` 裝飾線／CEVENT 洪流被誤配成 prompt）、`_maybe_login` 整段被跳過，此時**絕不**把 `post_login_cmd` 當帳密送進 login prompt，直接回可行動的 `LOGIN_REQUIRED`。
  - **失敗分流**：`POST_LOGIN_CMD_TIMEOUT`／`READY_NONCE_TIMEOUT` 逾時後，若 rx tail 已回到 login/password prompt（憑證錯導致板子重印 `login:`，或 guard 仍漏接的邊界情況），改分流為 `LOGIN_REQUIRED`，不再與「登入成功但指令無回應」擠同一個 timeout 碼。`LOGIN_REQUIRED` 依既有 RX_FLOOD 反分類原則永不被遮蔽。
  - **`last_error_detail` 帶 rx tail**：`session_manager._refine_probe_failure()`（attach/recover/reprobe/自動登入五處呼叫共用的單一 choke point）在 login FSM 失敗碼（`login_fsm.LOGIN_FSM_DETAIL_ERRORS`）未被翻轉為 `TRANSPORT_STALL` 時，附上失敗當下的 rx tail（`clean_text()` 去控制碼／ANSI 後截尾 300 字元），取代舊行為恆為 `null`。
  - **出貨 `brcm-template` 的 `prompt_regex` 錨定行首**：`(?m)[>#]\s*$` → `(?m)^(?:.*[^>#\s])?[>#][ \t]*$`，並排除連續 `#`/`>` 裝飾線；`login_regex` 維持不錨定行首（getty 是 `<hostname> login: `，錨定會打壞這個最常見格式）。
  - **login recovery lease**：`session_manager.interactive_open(..., allow_attached=True)` 的 `ATTACHED` 分支，bootloader prompt／boot banner 皆未命中時再檢查 rx tail 是否命中 `login_regex`／`password_regex`——命中則同樣授予 recovery lease，回應標 `login_required: true`（比照既有 `boot_interrupt` 欄位模式），讓 agent／人可用 `interactive-send` 打帳密把 session 救回 `READY`，不必整個 `device release`。三者皆未命中才維持既有 `NOT_BOOTLOADER`。
  - **`serialwrap profile test --profile <name> --sample <file> [--profile-dir DIR]`**：離線診斷子命令，不連 daemon、不碰任何 UART，對樣本文字跑 prompt/login/password/bootloader regex，stdout 印 JSON 回報命中結果，供 operator 收緊 regex 前先驗證，不必上板試錯。
  
  canonical 規格見 `openspec/specs/session-interactive/spec.md`（interactive_open 的 login recovery lease 分支）；`README.md` / `docs/serialwrap-spec.md` 同步。
  
  **regression-case 評估**：mock/unit 已覆蓋 guard／分流／last_error_detail／regex 四類樣本／login recovery lease／`profile test` CLI，共 5 個新測試檔＋既有 login FSM／RX_FLOOD／bootloader-recovery 回歸線全綠。「真板 login banner 誤配」（S2'／S4）屬只有實機才驗得到的行為，建議新增 F10（登入帳密 family）realhw case 作 follow-up，不在本 PR 實作。

## [0.3.0] - 2026-08-01

### Added
- 新增 daemon／CLI 版本可診斷性（#154）：daemon 端 `health.status`（`daemon status`）過去完全不帶版本欄位，只有 CLI 自帶的 `_resolve_version()`（#131）可用，daemon 端無等價解析器可用（架構慣例：daemon 不依賴 cli.py 這層 client），逼得 preflight 得繞 `/proc cmdline + importlib.metadata` 才問得到 daemon 版本。修法：(1) 新模組 `sw_core/version.py`，把版本解析邏輯搬出 `cli.py`（改為重新匯出、既有呼叫點不動），供 daemon／CLI 共用；(2) `SerialwrapService.__init__` 常駐 `self._version`，`health()` 顯式帶 `version` 欄位；`rpc()` 機械改名為 `_dispatch()`，新增薄 `rpc()` wrapper 對所有 method 回應 `setdefault("version", ...)`，不需逐一 handler 加；(3) CLI 新增 `_warn_version_mismatch()`，`_run_rpc()`／`_dispatch_event()` 兩條路徑收到回應後即比對 client／daemon 版本，不一致時印一行 stderr 警告（純副作用、不擋、舊版 daemon 無此欄位時靜默略過）；(4) `sw_core/sysenv.py` 新增 `Effects.which_all()`（掃 PATH 全部相符可執行檔，`shutil.which()` 只回第一個）與 `run(..., timeout_s=...)`（doctor 對 PATH 上未知來源二進位跑 `--version` 的「永不卡住」防線）；(5) doctor 新增 `other_serialwrap_installs` 檢查（advisory），偵測同機 PATH 上多份 serialwrap 安裝版本是否一致。已知限制：doctor 檢查只看得見呼叫行程 PATH 上的安裝，絕對路徑呼叫（如 TestPilot venv）看不到，該類漂移的即時防線是 (3)。回歸 plugin：preflight 的 `daemon_version_probe()` 改為優先讀 `status.get("version")`（欄位缺席才落回原 `/proc` fallback，向下相容），新開 family **F12**（診斷保真）與 case `f12-version-reported-consistent`（`cases/f12_diagnostics.py`），驗證版本欄位悄悄消失不被 preflight 的 fallback 靜默掩蓋。
- 新增 `serialwrap_regression` TestPilot 回歸 plugin（#155）：把已 CLOSED 且有實際修正、只有實機才驗得到的 bug 固化成 10 個 Scenario Family（F1 命令契約／F2 背壓／F3 失敗可觀測性／F4 狀態語義／F5 console 共存／F6 RPC 不凍結／F7 檔案傳輸／F8 daemon 單一性／F9 開機-U-Boot／F10 登入帳密）約 30 個實機回歸 case。含 #154 防線（testbed pin `serialwrap_exe`＋preflight client↔daemon 版本 gate）、`allow_destructive` gate、U-Boot 唯讀護欄（`UBootConsole` 白名單）、`ThrowawayDaemon` 隔離；realhw `SwCli` 支援注入執行檔路徑（預設行為不變）。文件：README「TestPilot 回歸測試」雙語章節、`docs/regression-plugin.md`（family↔issue 對照＋新增 case SOP）、CLAUDE.md 條件式回歸 case 政策。

### Changed
- 同步 hamanpaul project policy 1.0.14 → 1.0.15：`.project-policy.yml`、`Policy Check` workflow **與** `Publish Release` workflow（`uses:` 與 `policy_engine_ref` 雙重釘選至 `a764806046c410eb4f254ac0b6a8aec8b7559dab`）、canonical `CLAUDE.md`（symlink `AGENTS.md` / `GEMINI.md` / `.github/copilot-instructions.md` 自動跟隨，含內文兩處內嵌 pinned SHA 安裝指令引用）全數同步至 v1.0.15。

### Fixed
- 自發重開機過渡態的 agent 顯式命令 gate（#139，收斂 #130 Finding 4 已知架構限制）：DUT 自發重開機（或過早 READY 競速）時 session 名義上仍停 `READY`，agent 顯式命令過去被放行、bytes 落入 U-Boot autoboot 倒數窗打斷開機、10s 後以 `PROMPT_TIMEOUT` 吞掉。修正：(1) 新常數 `ERROR_AUTOBOOT_QUIET`（字串沿用 self-test classification `AUTOBOOT_QUIET`，統一單一常數）；(2) **submit-time gate（第一層）**——`service._resolve_session_id` 增 `source` 參數，非 human 來源且 `boot_quiet_remaining_s` 非 null 時即時拒絕（附 `retry_after_s`＋session dict、不產生 cmd_id），`command.submit`／`file.push`／`file.pull` 三呼叫端傳入實際 source；(3) **execute-time gate（第二層）**——`execute_command`／`file_push`／`file_pull` locked 開頭補同語意 gate，堵「submit 通過後 banner 才到、命令已在 arbiter queue」的競態（arbiter 把 error_code 寫回、`cmd status` 可觀測、零 UART 副作用、可重送）；(4) **READY ⇒ 清除 gate（相容性關鍵）**——四個 READY 轉移點（`_probe_existing_bridge`／`_attach_by_id` 兩路徑／`_spawn_reboot_recovery`）同 locked 區塊 `clear_boot_quiet()`，另 `_handle_reboot_command`「板其實沒重開」提前返回分支補清（belt-and-suspenders），保證「READY 後立即 submit 必成功」恆真、gate 生效窗口精確等於過渡態；human console／interactive lease 循 #130 慣例永不 gate（#114 刻意進 bootloader 相容）。README（en/zh）、`docs/serialwrap-spec.md` §9.3、SKILL.md 同步改寫。回歸 plugin：F9 新增 `f9-spontaneous-reboot-agent-gated`（destructive，human console reboot 模擬自發重開機、驗雙層 gate 與 READY 後重送），`f9-quiet-window-agent-passthrough` 增 `AUTOBOOT_QUIET` 有界重試（stale-READY 窗訊號），oracle 本體「（真）READY 後命令必須成功」不變。
- 新增 `serialwrap doctor` 的 `wal_dir` 診斷項並修正誤導性文件（#148）：systemd 託管的
  daemon 不會繼承 shell 匯出的 `SERIALWRAP_WAL_DIR`（`render_system_unit()` 產生的 unit
  本就不含對應 `Environment=` 那一行，`.bashrc` 的 export 對它無效），daemon 仍照自己
  解析出的預設路徑（XDG state home）持續寫入；使用者卻常誤把 `SERIALWRAP_WAL_DIR` 指到
  `~/b-log`（那其實是 §10.4 agent on-demand capture 目錄，語意完全不同），造成「我以為
  WAL 在 A，daemon 實際寫在 B」的落差，且舊版 `doctor` 完全沒有任何一項能揭露 daemon
  實際生效的 WAL 路徑，只能用猜的。
  
  修法：`sw_core/doctor_cmd.py` 新增 `_check_wal_dir()`——經既有 `health.status` RPC
  （0.5s 短逾時、`rpc_call` 永不拋例外）讀 daemon 實際回報的 `wal_path`，與 shell 端
  `SERIALWRAP_WAL_DIR`（若有顯式覆寫）比對：daemon 未在跑／連不上時降級為 informational
  （`ok=True`，doctor 常在啟動 daemon 前執行，「連不到」本身不是這項要抓的錯誤）；一致
  或無 shell 覆寫時 `ok=True`；不一致時 `ok=False` 並在 `fix` 附 systemd `Environment=`
  與 on-demand 重啟兩種修復指引。掛入 Linux（`single_daemon` 之後、`devices` 之前）與
  Windows（`daemon_endpoint` 之後、`devices` 之前）兩份檢查清單；`cli.py` 的
  `_DOCTOR_ADVISORY_CHECKS`／`_DOCTOR_ADVISORY_CHECKS_WIN` 同步加入 `wal_dir`，避免
  shell/daemon 不一致把整體 `doctor` 的 `ok` 拉成 `false`（WARN 語意，不擋）。
  
  同時修正 `README.md`（英/繁中 Logs and Evidence／日誌與輸出章節＋既有誤導範例）與
  `docs/serialwrap-spec.md` §10.2（過期的 `/tmp/serialwrap/wal/` 預設路徑敘述＋主動建議
  把 `SERIALWRAP_WAL_DIR` 指到 `~/b-log` 的誤導範例），明確區分「WAL（權威）」與
  「`~/b-log`（agent on-demand capture）」兩種用途，並說明 systemd daemon 不繼承 shell env
  的行為。
  
  回歸 plugin：`f12-wal-path-live`（`cases/f12_diagnostics.py`，F12 診斷保真 family，
  非破壞性）驗證 `daemon status` 的 `wal_path` 真實存在、送一筆命令後 mtime 前進（非死
  路徑），以及 `doctor` 報告含 `wal_dir` 檢查項；`docs/regression-plugin.md` 的 F12 對照
  列同步補上 #148。
- 補齊 `serialwrap doctor` 的 human console 就緒檢查組，並修正 README 自相矛盾的
  `minicom` 範例（#149）：`doctor` 過去只驗 `serialwrap`／`serialwrapd` 是否在 PATH，
  完全沒驗證 `serialwrap-minicom`（human console broker wrapper 本體）、`jq`、`minicom`
  （`sw_core/assets/tools/minicom_router.sh` 的執行期依賴）是否就緒——doctor 全綠不代表
  human console 真能動。同時 `README.md` 繁中「多 minicom 使用」段落自 2026-06-22 改名
  commit 起就帶著 stale code block（`minicom` / `minicom -D /dev/ttyUSB0` 等未改名的
  裸指令），與同段落下方「不要直接打 `minicom`」的警語自相矛盾，讀者照抄該 code block
  正好重現本 issue 的錯誤重現步驟。
  
  修法：(1) `sw_core/doctor_cmd.py` 的 `_check_on_path()` 新增 keyword-only
  `check_name` 參數（既有呼叫端 100% 相容），供 `serialwrap-minicom` 產生底線命名
  `serialwrap_minicom_on_path`；Linux 檢查清單於 `dialout` 之後、`systemd` 之前插入
  `serialwrap_minicom_on_path`／`jq_on_path`／`minicom_on_path` 三項（純 `fx.which()`
  查表、無 I/O 副作用）。(2) `sw_core/cli.py` 的 `_DOCTOR_ADVISORY_CHECKS` 納入新三項
  （與 `devices`／`systemd` 同哲學：headless agent-only 部署不需要 human console，缺席
  不拉低整體 `ok`）；`_run_setup()` payload 新增 `console_hint` 主動提示
  `serialwrap-minicom COMx`；`doctor` 子命令 help／description 同步補一句（R-16）。
  (3) `README.md`：英文 Prerequisites／Quick Start 補走 wrapper 的提示與範例；繁中
  `## 依賴`／`## 快速開始`（含結尾同名的 `## 安裝` 附錄區塊）把 `serialwrap-minicom`
  提示提升為第 2 條並加粗；`## 多 minicom 使用` 段落的 stale code block 全面改用
  `serialwrap-minicom`，並在最後一行加註解澄清「僅示意 wrapper 內部 fallback 語意」，
  消除與下方警語的自相矛盾；`serialwrap --help` 的 `cli-help` marker 區塊（R-16 pinned）
  同步以實際指令輸出重新產生。
  
  真機驗證：本變更 100% 由 pytest 覆蓋（3 個新 check 為純 `fx.which()` 查表，
  `FakeEffects` 可完全模擬每種 PATH 組合；不涉及 daemon/PTY/UART，不符合
  `docs/regression-plugin.md` 的 realhw case 定位），故未新增 TestPilot
  `serialwrap_regression` case；`docs/func-test/realhw-stability-checklist.md` 的
  `p0-doctor` row 追加 `serialwrap-minicom --help` 手動等效命令與新三項 check 的驗收
  判定，讓既有 bench smoke 近似「免費」獲得覆蓋。
  
  已知風險（見 PR 描述）：`realhw/preflight.py::_doctor_ok()` 與
  `regression/serialwrap_regression/preflight.py` 皆用 `all()`（不分 advisory）判定
  suite-refuse，新 `jq_on_path` 一旦落地會讓「bench 是否裝了 jq」首次成為真機測試套件
  的 preflight 硬門檻——本批次僅以 pytest 驗證（任務範圍禁止對 live daemon 做
  attach/console 等寫操作），**合併前仍建議在真機 bench 手動跑一次 `serialwrap doctor`
  確認新三項皆 `ok:true`**，避免 realhw／regression suite 意外全面拒跑。
- Transport stall 分類與觀測面（#150）：WSL2＋usbip 偶發 USB read-endpoint stall（TX 通、RX 全凍，dmesg `urb stopped: -32`）過去被折疊進 `PROMPT_UNAVAILABLE`／`LOGIN_PROMPT_TIMEOUT`，誤導 operator 去 power-cycle DUT 或反覆 recover（皆無效）。新增：(1) 純偵測模組 `sw_core/transport_stall.py`——probe 全程零 raw RX（連 echo 都無，`UARTBridge.rx_total_bytes()` 新計數器取差）＋該 session 曾有 RX＋`last_rx_age_s >= 30s` 才翻轉為新錯誤碼 **`TRANSPORT_STALL`**（與 #153 RX_FLOOD 高 RX 特徵天然互斥）；(2) 三個 probe 落地點（`_probe_existing_bridge`／`_attach_by_id`／`_attach_by_id_dynamic`）經單一 choke point `_refine_probe_failure` 精煉，boot-quiet 合成錯不精煉；(3) `last_error_detail` 新欄位附可複製的 host 層復原指令（USB busid authorized 0→1 toggle／usbipd detach+attach），`last_error` 改 property、值變更自動清 detail；一次性 log＋WAL META（`transport_stall_suspected`，RX 恢復重臂）；(4) session 公開 dict 新增 `last_rx_age_s`／`last_tx_age_s`（RX 單邊凍結一眼可判，`idle_for_ms` 看不出）；(5) `TRANSPORT_STALL` 保留自動重探資格（RX 恢復即自癒回原分類或 READY）；`minicom_router.sh`／SKILL.md／README（含 WSL2+usbip 復原 SOP）同步。回歸 plugin F11 新增 `f11-last-rx-age-sane` 觀測面 case（真 usbip stall 依 #155 裁定排除自動化、heuristic 由 pytest 覆蓋）。
- RX 洪水分類（#153）：console 被大量輸出灌爆時，probe 失敗過去被折疊進 `PROMPT_UNAVAILABLE`／`TARGET_UNRESPONSIVE`（「灌爆」與「死了」擠同一碼），上層被誤導去重建 session 而非等排空。新增：(1) `UARTBridge` RX 速率統計視窗（`rx_stats()`，最近 10s raw bytes，含 ANSI）；(2) `login_fsm` 兩個公開出口（`probe_ready`／`ensure_ready`）統一反分類——probe 失敗且 `rx_bytes_last_10s >= 20000`（`RX_FLOOD_BYTES_PER_10S`）時回新錯誤碼 **`RX_FLOOD`**（`LOGIN_REQUIRED`／`CREDENTIALS_*` 永不被遮蔽）；(3) self-test 於洪水中回 `classification=RX_FLOOD`＋`recommended_action=wait`（ATTACHED 與 READY nonce probe 兩分支，BOOTLOADER 優先序不變）；(4) `RX_FLOOD` 保留自動重探資格——洪水中 RX-idle 閘天然退避、排空後 3s 內自動接手升 `READY`（自癒）；(5) session 公開 dict 新增 `rx_bytes_last_10s`／`rx_rate_bps` 欄位；`minicom_router.sh`／SKILL.md／README 契約同步。回歸 plugin 新增 F11 family 與 `f11-flood-probe-classified`（destructive）實機 case。
- 修復 `session recover`／命令逾時內部觸發 recovery 時，CTRL_C/CTRL_D 攔截成功路徑不 flush 舊佇列的缺口（#156）：`#128` 建立的 flush 機制唯一掛點是「detach」事件（`_on_detached` → `CommandArbiter.unregister_session`），但 `SessionManager._recover_after_failure()` 的 CTRL_C/CTRL_D 攔截成功分支語意是「session 沒有真的離線」，全程停留 `READY`、不觸發 detach，因而天生跳過既有 flush 路徑——該 session 尚未啟動的排隊命令永久卡在 `accepted`，佔用 `CMD_PENDING_MAX` 額度，之後每次 submit 連鎖 `SESSION_QUEUE_FULL`。`session.recover` RPC 在 `READY` 狀態下沿用同一段程式碼，受相同缺口影響。
  
  修法：`SessionManager` 新增第 4 個建構子 callback `on_command_flush: Callable[[str, str], None] | None`（預設 `None`，向下相容）；CTRL_C/CTRL_D 攔截成功分支於鎖外顯式呼叫 `self._on_command_flush(session.session_id, "FLUSHED_BY_RECOVERY")`，補上與 detach 路徑相同的終態語意。`SerialwrapService` 新增 `_on_command_flush()` 方法，直接委派 `CommandArbiter.flush_session()`（既有公開方法，`arbiter.py` 本身無需改動）。刻意不動「human interactive promotion」分支（`source.startswith("human:")`）：那是暫時把 raw 控制權交給人類，不是宣告佇列作廢，其餘排隊命令在人類結束 interactive lease 後仍是合法待執行工作。
  
  回歸 plugin：`f2-recovery-flushes-queue`（`issues` 疊加 `#156`）的排空 oracle 由首輪實測時因本缺口被迫放寬的 30s 收緊為 10s 嚴格斷言；相關歷史註解（`f2_queue_full_backpressure` 收尾、module docstring）同步更新為「已修復」。
- 修復 `file.push`／`file.pull` 每段等待逾時寫死常數、與 profile 完全脫鉤（#157）：`SessionManager.file_push()` 原固定 `timeout_s=10.0`（`file_pull()` 固定 30.0），即使 bcm 類慢板已把 `profile.timeout_s` 調大也從未生效。改為未顯式指定時沿用 `profile.timeout_s`（push 夾 5.0s、pull 夾 30.0s 地板），並於 CLI（`--chunk-timeout`）／RPC（`chunk_timeout_s`）開放顯式覆寫。同時將 `DEFAULT_CHUNK_SIZE` 由 2048 降為 512（單行 base64 命令 ~2789 字元在真機 UART console 實證會被截斷——issue 附 WAL 證據；512B → 單行 ~741 字元，~3.8x 安全餘裕；此值為依截斷證據反推的保守估計、非真機量測值），四處各自硬寫的 2048 收斂為 `sw_core/file_transfer.py` 單一常數。`file.push` RPC 對 `chunk_size<=0` 夾 `max(1, ...)` 防呆，避免 `ValueError` 穿越 RPC 邊界。已知殘留缺口（#157 範圍外）：`pull_file` 不分段一次讀全部，受 RX 視窗 128KiB 上限（`sw_core/uart_io.py`）限制，base64 輸出超過上限的大檔 pull 仍會 `PULL_PARSE_FAILED`，`f7-larger-file-not-truncated` 因此仍預期 SKIP，待 follow-up。
- 修復 RX 視窗有界修剪破壞 offset 語意（#158）：`UARTBridge` 的 `_rx_text` 觸頂（131072 字元）修剪前端但不記帳，使 `rx_snapshot_len()` 飽和後恆等於視窗上限、`wait_for_regex_from()`／`rx_text_from()` 以舊 offset 切片永遠空字串——prompt 永不匹配 → 快速命令迴圈於百次級必中 PROMPT_TIMEOUT（stdout 空），且 recovery 同因匹配不到 CTRL_C 拿回的 prompt 而續送 CTRL_D 誤登出 console。改為**絕對串流偏移**記帳：新增 `_rx_trimmed`（修剪／clear 累計丟棄量，單調不減），`rx_snapshot_len()` 回傳絕對偏移、切片 API 每次持鎖重算相對偏移，頭段已修剪時降級回傳現存全窗；`clear_rx_buffer()` 亦推進基準保持單調（同時修復飽和下 RX 靜默偵測恆真的隱性誤判）。`bridge.snapshot()` 新增 `rx_dropped_chars` 欄位供鑑識。回歸 plugin：`f2-history-bounded-rss` 收緊為零容忍（移除 ≤3 次 PROMPT_TIMEOUT 容忍，恢復即紅），新增決定性重演 case `f2-rx-window-crossing-prompt`（awk 大輸出推飽和 RX 視窗後連發短命令，驗證 prompt 跨界不失效）。
- 修復 background 模式快速完成命令整段輸出遺失且回 `lost: False` 假保證（#159）：複合根因——`BackgroundCapture` 在 prompt 比對成功「之後」才回溯建立（快速完成命令的全部輸出都落在建立之前，`chunks` 恆空）、`_on_bridge_rx` 用 `foreground_busy` gate 連坐擋掉 background capture 的 RX 累積（bg 命令自己的等待視窗內 `foreground_busy=True`）、`maybe_finalize()` 的 quiet-window 活動時鐘建立在從未被真實餵過資料的空殼物件上（首次輪詢即誤判 `done`）。修法三段：capture 於命令送出「之前」掛好（`from_seq` 語意由「TX 寫入 WAL 後」略前移為「TX WAL 記錄本身」，metadata 精度差異）；`_on_bridge_rx` 的 background 累積迴圈移到 `foreground_busy` gate 之前（agent-log capture 維持原 gate 行為）；`_set_terminal_capture_locked` 僅「先前未掛載」（line 模式逾時）分支回填 chunks，避免 CTRL_C 復原路徑對已即時累積的 capture 全量重讀重複疊加。修後 `last_activity_mono` 被真實 RX 正確推進、quiet-window 判定誠實，`dropped_chunks`／`lost` 如實反映唯一剩餘遺失來源（環形上限主動丟棄）。回歸 plugin：`f4-background-result-tail-consistent` oracle 不變，hints 改註「#159 已修，本 case 為其常駐回歸防線」。
- 修復 `file.push` 在無流控（`flow_control: none`）真機 console 上被節流靜默掉字（#161，#157 真機驗收揭露的更深根因——512B chunk 的 echo 於 ~73% 處斷掉）：新增 `UARTBridge.send_command_echo_paced()` 原語，把 chunk 命令行拆成 64 字元短 slice 逐段送出，每段等板端 echo 回讀確認（`_await_echo_progress()` 以 strip-ANSI＋去 CR/LF 正規化、移動起點 find 逐 slice 比對，吸收 slice 間 printk 噪音）才續送——echo 即天然的應用層流控；**全行確認後才送換行**，故 echo 停滯時命令必未執行，以 `cancel_input_line()`（Ctrl-U＋換行）清半行復原後回新錯誤碼 `TRANSFER_ECHO_STALL`（含 `chunks_sent`／`acked_chars` 診斷欄），可安全重試。`push_file()` 以 `ack_mode` 選路：`auto`（預設，bridge 支援即節流、否則 legacy 不破第三方 fake bridge）／`echo`（強制，缺原語回 `ECHO_ACK_UNSUPPORTED`）／`none`（legacy 整行送出，急件換吞吐）；CLI（`--ack-mode`）／RPC（`ack_mode`，白名單驗證）打通，#157 的 `chunk_size`／`chunk_timeout_s` 參數面與優先序完整保留。WAL 維持一命令一筆 TX。F7 回歸案：`transfer_echo_stall` 獨立 reason_code（不併一般逾時）、1MB 案 timeout 調升 1500s（echo-paced 約 10–17 分）。已知限制（範圍外、待另開 issue）：pull 側受 RX 視窗 128KiB 上限，1MB pull 仍 `PULL_PARSE_FAILED`。
  
  **review 收斂＋實機調校**：(1) `send_command_echo_paced` 的 `cmd.rstrip("\n")` 改 `rstrip("\r\n")`（Copilot review）——CRLF 結尾的命令會把 `\r` 留在 body 尾端當命令本文送出，板端多半直接當換行執行命令（早於本原語自己送的 `\n`），破壞「全段確認才送換行＝停滯時命令未執行＝可安全重試」的核心不變量；且 `_await_echo_progress` 的比對已把 RX 的 CR/LF 正規化掉，該字元永遠 ack 不到、必然假性 stall。(2) `push_file()` 模組入口補 `ack_mode` 白名單（Copilot review），非法值回 `INVALID_ARGS`（形狀與 RPC 層一致、另附 `ack_mode`）——`push_file` 亦被 `SessionManager.file_push` 與非 RPC 呼叫端直接呼叫，只在 RPC 層驗證會讓 `ack_mode="ehco"` 這類手誤從那些路徑漏進來、**靜默降級**成 legacy 整行送出而失去無流控保護。(3) echo 逾時調校：`DEFAULT_ECHO_TIMEOUT_S` 2.0 → **5.0**，並由 `SessionManager.file_push` 依 profile `timeout_s` 推導（`max(profile.timeout_s, _MIN_FILE_ECHO_TIMEOUT_S)`，比照 #157 `chunk_timeout_s`；新增可選參數 `echo_timeout_s=None`）——實機兩案都在**第 8 個 slice（448/512 字元）確定性卡住**，固定的失敗位置說明不是隨機掉字，而是板端累積輸入到某長度後 echo 延遲超過 2s，被誤判成停滯；bcm 類已調大 `timeout_s` 的慢板因此自動放寬。調高只影響失敗路徑的等待上限，成功路徑吞吐不變。
- quiet 清空改綁 READY 再確認（#162，f9-spontaneous 紅燈哨兵根修）：連續重開機後，agent 第一個命令的 stdout 吃到 prpl/OpenWrt askconsole「Please press Enter to activate this console」啟用 banner、命令文字被 askfirst 吞掉（status=done 假成功、marker 遺失）。設計實證推翻 issue 原假說——污染不是 RX buffer 殘留，而是 askconsole 提示既不匹配 `login_regex` 也不匹配 `prompt_regex` → quiet window 只能靠 180s 過期清空，期間 session 名義 `READY` 且 reprobe 跳過 READY、無人重新確認，過期即開 gate。修正：(1) `SessionRuntime` 新增 transient `ready_reconfirm_pending`（`arm_boot_quiet()` 置 True；不進 `_save_state`），`to_public_dict()` 新增同名欄位（additive）；(2) **agent gate 改判統一入口 `agent_gate_active()`**（`boot_quiet_active() or ready_reconfirm_pending`）——execute-time 三處（`execute_command`／`file_push`／`file_pull`）與 submit-time（`service._resolve_session_id`，pending-only 時 `retry_after_s` 固定 `READY_RECONFIRM_RETRY_S=5.0`、hint 改「等 daemon 重新確認 READY 後重送」，回應形狀不變）；(3) **解除唯一路徑＝READY 確認點呼叫新 `confirm_ready()`**（`clear_boot_quiet()`＋清 pending）——`_probe_existing_bridge` ok／`_attach_by_id` 兩路徑 READY 落定／`_spawn_reboot_recovery` ok／`_handle_reboot_command` 2s prompt-return／`_self_test_impl` READY nonce 成功共六點；quiet 的 RX prompt 解除與過期維持只清 TX 靜默維度；(4) **reprobe 引擎新增 READY 再確認分支**——`_prepare_reprobe_locked`／`_reprobe_target_still_valid_locked` 放行「READY＋pending 且 quiet 已結束」的確認 probe（沿用既有 RX-idle／backoff／human-active／single-flight 守衛），probe 的 `\n`＋nonce 順帶消耗 askconsole 啟用 banner，成功即 `confirm_ready()`、失敗誠實降 `ATTACHED`；`_probe_existing_bridge` quiet 早退分支對 `state==READY` 不再覆寫 `last_error=PROMPT_UNAVAILABLE`。回歸 plugin：`f09` 的 `_wait_quiet_cleared` 加等 `ready_reconfirm_pending` 歸 False（舊 daemon 無欄位→falsy 向下相容），`f9-spontaneous-reboot-agent-gated` 由紅燈哨兵改記常駐防線。README（en/zh）、`docs/serialwrap-spec.md` §9.3、`docs/regression-plugin.md`、SKILL.md 同步。
  
  **回歸修（實機事故 2026-07-31，f9-quiet-window-agent-passthrough 9 分鐘零收斂）**：初版 #162 引入三個缺陷，本次一併修正並補回歸測試。(A) **pending 有界化＋明確失敗終態**——`ready_reconfirm_pending` 原本只有一個 clearer（`confirm_ready()`，且要求對 UART probe 成功），沒有 deadline／attempt 上限／失敗終態；只要確認 probe 的任一守衛長期不成立（`reprobe_exhausted` latch 只在 READY **轉移**點解開、而「已經是 READY」的 session 不會再轉移／RX 洪水下 `_rx_idle_enough` 永不成立／human console 持續活躍／RX 週期性出現字面 `U-Boot` 重臂 quiet），pending 就永久 True，`AUTOBOOT_QUIET`（可重試）遂變成**永遠不可能成功的「可重試」錯誤**、把 agent driver 的重試迴圈拖進無界迴圈。新增 `ready_reconfirm_deadline`／`ready_reconfirm_attempts`／`ready_reconfirm_failed` 三個 transient 欄位、常數 `READY_RECONFIRM_MAX_S=300`（＝180s quiet＋120s，**重臂不延長 deadline**）／`READY_RECONFIRM_MAX_ATTEMPTS=5`／`ERROR_READY_UNCONFIRMED`，並新增 pending 的第二個也是最後一個 clearer`expire_ready_reconfirm()`；逾時／逾次後四個 gate（`execute_command`／`file_push`／`file_pull`／`service._resolve_session_id`）改回**不可重試**的 `READY_UNCONFIRMED`（不帶 `retry_after_s`、帶 `recommended_action="self_test"`），`to_public_dict()` additive 新增 `ready_reconfirm_failed`／`ready_reconfirm_remaining_s`。(B) **autoboot 保護涵蓋 agent-reboot 路徑**——(B1) `_recover_after_failure` 的 CTRL_C/CTRL_D gate 由「迴圈外評估一次」改為**逐 byte 重驗**：兩次寫入間隔最長 2s、恰好落在 U-Boot autoboot 3s 倒數窗內，WAL 物證顯示 CTRL-D 在 quiet armed 後 1.48s 才寫出、直接把板子留在 `=> `；(B2) banner 偵測比對窗改為「舊 tail 尾段＋**整個** chunk」（只有保存才截 256 字元），舊碼 `(tail+chunk)[-256:]` 會截掉大 chunk 的**開頭**，實機兩個含 `U-Boot` 的 banner chunk（345/354 字元）都因此漏判；(B3) `_handle_reboot_command` 的 2s prompt-return **不再**是 READY 確認點（改回只 `clear_boot_quiet()`）——prpl/OpenWrt 的 `reboot` 非同步，shell 11ms 內就重印 prompt 但板子確實在重開，舊碼的 `confirm_ready()` 是假確認、正是本次事故的入口。(C) **bootloader 卡死可診斷**——新增 `ERROR_BOOTLOADER_STUCK` 與 `UBOOT_FALLBACK_PROMPTS`；readiness probe 失敗且 RX tail 尾行命中 bootloader prompt 時落**有理由的**終態（`last_error=BOOTLOADER_STUCK`＋`reprobe_exhausted`＋pending 立即終結），取代原本「第 10 次靜默 exhausted、state/last_error 不變、不發事件」的無資訊放棄；`self_test`／`recover` 據此回`classification="BOOTLOADER"`＋`recommended_action="recover_interactive"`；profile 缺 `bootloader_prompts` 時退回 fallback 樣式（線上 prpl-template 實測就漏配），並新增 `serialwrap doctor` 的 `profile_bootloader_prompts` advisory 檢查指出配置漂移。(D) READY 再確認 probe 在寫 bytes 前先驗 bootloader 證據，命中即不送、直接落終態。

## [0.2.4] - 2026-07-20

### Added
- `interactive-open --allow-attached` 的 recovery lease 授予條件擴充至 **autoboot 倒數窗**：原本僅在 session `ATTACHED` 且 RX tail 末行匹配 `bootloader_prompts`（如 `=> `）時才授予 lease；現在若未匹配 prompt、但 RX tail 命中 boot banner（`Hit any key to stop autoboot` 倒數行／`U-Boot` 版本行，複用 #130 `detect_boot_banner` 與 `BOOT_BANNER_PATTERNS` 單一事實來源），亦授予相同的 recovery lease（`recovery_mode=True`），並在回應多帶 `boot_interrupt: true`（bootloader prompt 命中則省略此欄位，additive、向後相容）。用途：agent 燒壞 fw 後，若板子會 autoboot 載入壞 image，可在倒數窗搶開 lease → 以 `interactive-send` 連打按鍵中斷 autoboot 停在 `=> ` → 再逐字驅動 U-Boot 救 fw，不必等它先停在 bootloader prompt。與 #130 boot quiet window 相容——lease TX 永不受 quiet window gate，故倒數窗內連打按鍵有效。純 POSIX/共用邏輯，Windows daemon 走同路徑同步受益。README（中英）／`docs/serialwrap-spec.md`／`SKILL.md` 同步。
- 新增實機穩定性測試套件 `python3 -m realhw`（#122）：P0 煙霧×8＋P1 核心穩定性×20（console 對抗／重啟恢復／裝置交接／usbipd 插拔／命令執行／WAL）全自動、長跑（`lr-mixed`，預設 32h）無人看護＋事後分析報告（`~/b-log/realhw-reports/`，含 `snapshots.ndjson`／`events.ndjson`／`longrun-analysis.md`）；preflight 守門（部署新鮮度／doctor／兩板 READY／工具可用／環境乾淨／破壞性預告，任一不過整場拒跑）；continue-on-failure 執行引擎＋逐 case evidence 與診斷提示。`docs/func-test/realhw-stability-checklist.md` 人可讀清單含 P0/P1 逐 case 手動等效命令與 P2 手動程序（MCU flash `/dev/ttyMCU`、U-Boot recovery lease、self-test 全譜、監管模式轉換、Windows loopback）。**測部署後系統**（用已安裝 `serialwrap` CLI 操作 live daemon 與真板，不 import `sw_core`、不進 CI、不入 wheel、pytest `tests/` 不收集）。
- `serialwrap remote`：按需開關 SSH 反向隧道（`-R` expose 預設／`-L` connect），讓遠端 agent 取得本機 serialwrap 操作；background 常駐、flock registry、readiness 確認、`--remote-socket` 硬化、fail-closed 遠端 bind 驗證。daemon 零改動、不做預設、僅 POSIX（native Windows 回 `REMOTE_NOT_SUPPORTED`）。
- 擴充 `serialwrap_reliability.core` 的 case dict 映射能力：新增 longrun checkpoint steps 合成、`realhw` case → plugin case dict 轉換、依 registry 順序建構 case list，以及執行前預設排除 destructive／顯式點名才納入的選擇期過濾；同步加入 `tests/test_reliability_core.py` 覆蓋 schema 形狀、longrun steps 與 destructive filtering。
- 新增 `serialwrap_reliability.core` 最小 bootstrap：以 `REPO_ROOT` 定位 repo root、冪等注入 repo root 使 `realhw` 可 import，並提供 `load_registry()` 載入 realhw registry；同步加入 `tests/test_reliability_core.py` 驗證 repo-root、bootstrap 冪等、registry 唯一且含 `p0-doctor`，以及 `__init__.py` / `core.py` 不得 import `testpilot`。
- 新增 `serialwrap_reliability` 的 testpilot plugin 薄殼與執行契約檔：補上 `plugin.py`、`agent-config.yaml`、`testbed.yaml.example`，並以 `tests/test_reliability_pluginfiles.py` 釘住 entry point、testpilot import 邊界、remediation/retry 鎖死組態，以及 testbed example 與 `realhw/config.json` 的 bench 事實等價性。
- 新增 `serialwrap_reliability.reporter`，以不 import `testpilot` 的 duck-typed reporter 重用 `realhw.harness.write_reports()` 產生 `report.md`／`report.json`，將報告複製到 testpilot `artifact_dir`，並在 meta/payload 烙上 deployed 版本、`fw_ver`、`run_id` 與 retry `diagnostic_status` 統計；同步加入 `tests/test_reliability_reporter.py` 覆蓋一般路徑與 `run_meta`／`artifact_dir` fallback。
- 新增 `serialwrap_reliability.testbed_loader`，讓 `testbed.yaml` 與 `realhw/config.json` 都透過 `realhw.load_cfg` 單一正規化路徑產生等價 cfg；同步加入 `tests/test_reliability_testbed.py` 驗證雙來源等價、selector 排序、`longrun.duration` → `duration_s`、`win_serialwrap_exe` 直帶，以及 config.json 會剝除 `_` 開頭註解鍵。
- realhw 實機穩定性套件 Phase 1 擴充：`CaseResult` 增 `category`/`reason_code` 分類欄並擴到報表與既有 29 case；preflight 新增兩級判決（suite-refuse 的 benchlock / Windows daemon 診斷，以及 family-gate 的 remote/版本/docker 能力缺項執行期 SKIP）；`p1-hp-cycle` 接上 Windows 端自動救援鏈；新增 `remote` tier 7 case（rm-topo×4、rm-live×3）；`realhw.load_cfg()` 與 `win_serialwrap_exe` 組態欄位就緒，供後續 reliability plugin 消費。
- `reliability/`：serialwrap-reliability testpilot plugin 殼（dev-only editable dist，永不 release）——entry point 註冊、PluginBase 生命週期映射（prepare_run＝realhw preflight gate、execute_step＝black-box `case.run(ctx)`、evaluate＝分類抄寫 `_last_failure`）、testbed.yaml 與 config.json 雙來源等價 loader、md/json reporter 重用 realhw 報告與 deployed 版本烙印；release wheel 零改動。
- `SKILL.md` 的 Remote Support 章節補上 `--remote-socket` 硬化模式下的 agent 端連線格式（`unix:///path/to.sock`）、`remote_hint` 欄位在該模式下不會更新為 unix endpoint 的已知落差，以及給「隧道對端」agent 的操作提醒（`--source` 標記、共用硬體先 `session self-test`、隧道非常駐服務需回報而非自行繞過）。

### Fixed
- 帳密宣告但解析為空時不再靜默送空帳密狂 probe，改回明確 `CREDENTIALS_UNRESOLVED` 終態：`resolve_session_auth()` 除 `SessionAuth` 外新增回傳 `AuthResolution`（`reason` 為 `ok` / `env_file_missing` / `env_file_unreadable` / `key_absent` / `not_configured`，並帶實際解析到的 env_file 絕對路徑；只要帳密實際解析成功即為 `ok`，即使 env_file 缺失、只要 `os.environ` 補齊亦不誤擋）。當 profile **宣告了帳密來源**（`user_env`／`pass_env`／`env_file` 任一）但解析為空時，login 流程 **不對** `Login:`／`Password:` 送空字串、不進無限 `Login incorrect` 迴圈，session 標 `last_error=CREDENTIALS_UNRESOLVED`（與「板子尚未到 login prompt」的 `LOGIN_REQUIRED` 明確區分）並停止自動 reprobe（明確終態）；四條 attach/recover 路徑一致套用。進入此態時 daemon 輸出一次性（去重）log + WAL 警告，含 env_file 實際解析絕對路徑與原因，**絕不含帳密值**。手動 `session attach`／`recover` 視為重新介入、重置去重旗標並重解析（補齊帳密即恢復；daemon 重啟亦重讀 env_file）。profile **未宣告**帳密來源（`not_configured`）者行為完全不變（passwordless/auto-login 不受影響）。新增 error_code 為 additive，不改既有欄位；純 POSIX/共用邏輯，Windows daemon 走同路徑同步受益。
  
  **排查重點（易踩）**：profile YAML 內的**相對** `env_file` 是**相對 daemon 的 profile-dir** 解析（systemd-system＝`/etc/serialwrap/profiles/`、pipx/XDG＝`~/.config/serialwrap/profiles/`），**不是** shell CWD 或 XDG config——帳密檔要放在 daemon profile-dir，警告訊息印出的絕對路徑即 daemon 實際查找位置。README（中英）／`docs/serialwrap-spec.md`／`SKILL.md` 同步。
- docker 三拓樸驗收 harness（`tools/docker/remote_tunnel_test.sh`）補 review 發現的攻擊者隔離覆蓋缺口：`topology_nat_host`（net_a）與 `topology_dual_nat`（net_a／net_b 雙 NAT）先前僅以 `ss -ltn` 檢查 relay 綁 loopback，未實際驗證「同網段的獨立攻擊者容器」真的連不到——現在兩個拓樸都在 tcp 模式 `-R` 隧道存活期間，另起一個獨立 `attacker` 容器（與 relay 同網段），以 relay 的**非 loopback 容器位址**（`tcp://<relay-container>:7777`，而非合法路徑用的 relay 自身 `127.0.0.1`）嘗試 `daemon status`，斷言真連線失敗（`ok:false` + `SOCKET_ERROR`）；`topology_dual_nat` 額外驗證 net_b 上的 agent 若繞過自身 `-L` 轉發直連 relay 容器位址同樣失敗，證明合法路徑必須經過 relay 自身 loopback。另外 `topology_gatewayports_failclosed` 的 `--remote-socket` 成功案例先前只有 tcp fail-closed 分支有 teardown 收尾複查，現補上同樣的 `assert_default_off`／pid 不變複查，避免該路徑的 teardown 迴歸漏測。攻擊者容器已納入既有 `teardown_now` 回收流程，不留殘留資源。
- `serialwrap remote`：收斂 Copilot PR review 三項發現。① `--local` 新增範圍／角色驗證——搭 `-R`／預設（expose）帶入視為誤用，早擋 `INVALID_ARGS`；搭 `-L` 但超出 `1..65535` 範圍同樣早擋，不再交給 ssh 晚爆成非 `INVALID_ARGS` 錯誤。② `Registry` 新增 `log_path()` 單一事實來源，`remove()`（`status` prune／`close` 皆走此路徑）與 `open_tunnel` 的 spawn log 皆改用此方法，`<port>.log` 隨 state／control socket 同生命週期清除，不再於重試／失敗後於 `<run_dir>/remote/` 累積孤兒 log 檔。③ docker 測試映像（`Dockerfile`）的 host-key-skip（`StrictHostKeyChecking no`／`UserKnownHostsFile /dev/null`）改由全域 `/etc/ssh/ssh_config` 收斂至僅 `tester`（唯一會執行 `serialwrap remote`／spawn ssh 的帳號）的 `~/.ssh/config`，不再弱化映像內其他使用者（`otheruser`／`root`）的 host-key 驗證基準；已以獨立 throwaway 容器驗證 `tester` 免 host-key 提示連線成功，`root`／`otheruser` 仍正常觸發 host-key 驗證失敗。
- `serialwrap remote`：修全分支複查發現的 merge-blocker——native Windows 下 `_run_remote` 在 `guard_platform()` 之前就先 `from . import remote_tunnel`（該模組頂層 `import fcntl`，POSIX-only），導致 `ModuleNotFoundError` 穿越 CLI 邊界變成原始 traceback（而非 `REMOTE_NOT_SUPPORTED`）；且該 import 發生於 `try:` 外，`status`／`close` 兩條路徑更是完全沒呼叫 `guard_platform()`。改為在 `_run_remote` 最頂端、`import remote_tunnel` 之前先攔截 `os.name == "nt"`，一律回 JSON `REMOTE_NOT_SUPPORTED`，涵蓋 `status`／`close`／open 三條路徑。另補一個 catch-all `except Exception`，讓非 `TunnelError` 的非預期例外（如 `SERIALWRAP_RUN_DIR` 父路徑非目錄觸發的 `NotADirectoryError`）同樣轉為 JSON `INTERNAL_ERROR`，不穿越 CLI 邊界。

## [0.2.3] - 2026-07-17

### Added
- 暴露可查詢的命令長度上限，讓 client 執行期查詢而非硬編碼：`health.status`（CLI `serialwrap daemon status`）回應新增 `limits` 欄位——`max_submit_cmd_bytes`（16384 硬上限，超過拒 `CMD_TOO_LONG`）、`warn_submit_cmd_bytes`（4096 軟上限，超過附 `CMD_LENGTH_WARNING`）、`reject_error_code`、`newline_error_code`、`warning_code`、`newline_forbidden`——上限值與錯誤碼／警告碼字串皆直接引用 `sw_core/arbiter.py` 常數（單一事實來源，含 `ERROR_CMD_TOO_LONG` 等字串常數）。`serialwrap cmd submit --help` 補上限說明：`--cmd` 以 UTF-8 位元組計、broker 不截斷、含 `\n` 直接拒（`CMD_CONTAINS_NEWLINE`），並區分 broker 參數上限與 target 端 tty line buffer（常見 4096）的物理單行限制；README／spec／SKILL.md 同步。
- Windows human console listener 直接講 **Telnet**（`sw_core/telnet_console.py`）：accept 即主動協商（IAC WILL ECHO／WILL SGA／DO SGA／WILL BINARY），入向 IAC 狀態機過濾（吞協商/子協商、IAC IAC 還原、NVT CR NUL／CR LF 摺疊為單一 CR，狀態跨 recv 邊界存活）、出向 0xFF 逸出——Tera Term／PuTTY 以 **Telnet** 服務連入即得 ssh 般逐字元互動與遠端回顯；POSIX PTY 路徑逐位元組不變。`serialwrap doctor` 平台感知：Windows 檢查 pyserial／PATH／daemon endpoint／SERIALCOMM COM 列舉（dialout 等 Linux 檢查不再誤殺整體 ok），Linux 檢查清單與輸出逐字不變。新增 `serialwrap skill --platform {auto,linux,windows}` 子命令，輸出內嵌操作指南原文（新資產 `sw_core/assets/skill/SKILL_WINDOWS.md`：安裝→daemon start→用戶端→**profile 設定（路徑／三區段結構／Windows targets 綁定範例／no_profiles_loaded 語意）**→console_endpoint→Tera Term Telnet 設定→Windows/Linux 差異對照→MCU 燒錄→疑難排解）。新增 `serialwrap --version`（repo VERSION → pip/pipx metadata → PyInstaller 內嵌 assets/VERSION 三段 fallback，release exe 也能報版本）；`daemon start --profile-dir` 補 help 字串（顯示預設路徑）。

### Changed
- **README：英文 operator reference + runtime path 修正**：新增英文 README 段；flash endpoint 與 daemon socket 範例路徑由舊 `/tmp/serialwrap/…` 改為 `<run-dir>/…`（RUN_DIR 預設 `$XDG_RUNTIME_DIR/serialwrap`，可 `SERIALWRAP_TTYMCU_PATH` / `SERIALWRAP_SOCKET` 覆寫），中英範例與 endpoint 對照表對齊。新增 `brag-output/composition-brief.md`（發表影片 composition brief），舊 `brag-plan.md` 改為指向 brief 的 tombstone。

### Fixed
- 修復測試污染 live state.json 的兩個向量：`SessionManager`/`SerialwrapService` 注入 `state_path`（in-process 測試不再寫 live）；CLI `--socket` 改 None sentinel（有傳即明確，杜絕等值誤判把測試 RPC 路由到 live daemon）。新增 `tests/conftest.py` 三層防線（強制 env 隔離／autouse STATE_PATH patch／live guard gate：state/WAL/config/daemon 四維快照，`SERIALWRAP_LIVE_GATE=warn` 逃生閥）、8 檔 per-file 隔離（unittest runner 防線）、coexist/e2e 隔離 config/events 維度（e2e 另補 WAL）＋`addCleanup` 根絕 daemon 洩漏。
- 修復 host 過載／長操作下 CLI 假性 TIMEOUT（daemon 端 recover/attach/self-test/console-attach 為同步長操作，執行時間結構性超過 CLI 舊預設 5s socket timeout；實測 recover CLI 5.08s 報 TIMEOUT、daemon 其實健康且 ~7-8s 後成功），並收斂 review 意見。修法：(1) 全域 `--timeout` 預設改 None，未顯式指定時長操作（session.recover/attach/self_test/console_attach，對照 daemon 端 BLOCKING_RPC_METHODS——console_attach 的 recover 升級分支可同步跑數十秒，先前遺漏，review MAJOR-1 補上）一律採固定 45s 的 timeout floor，一般方法維持 5s、顯式指定一律照用；floor 為誠實推導的寬鬆常數（CTRL_C 2s + CTRL_D 2s + force 硬輪詢 10s + bcm 類慢板多階段 login/ready probe 裕度），不再依 CLI 端 `recover_timeout_s`／`probe_timeout_s` 做「+25s／+15s」縮放——daemon 端對這兩個參數皆有 `min(x, 2.0)` cap，超過 2.0 對執行時間無作用，該推導前提是錯的（review MINOR-2，四處文件與測試同步改寫為誠實版）；(2) TIMEOUT 錯誤 enrich——逾時後以新連線補 1s `health.ping` 輕量探測，錯誤 JSON 附 `daemon_reachable`（bool），可達時再附 `daemon_busy`（`health.status` 的 in-flight commands/sessions 計數），供呼叫端分辨「daemon 死亡/斷線」與「daemon 忙碌、操作仍在跑」（探測總預算 ≤2s，另加 2.5s wall-clock deadline 兜底避免探測本身拖時間，review MINOR-3）；(3) 全域 `--retries N`（預設 0、行為不變），僅對冪等唯讀方法白名單（session list、health.*、device list 等查詢類；console_list 額外 prune 已死 console，該副作用冪等、retry 安全，review MINOR-4）在 TIMEOUT／連線失敗／`EMPTY_RESPONSE`（review NIT-6，與 SOCKET_ERROR 同等可重試）時做指數退避重試（0.5s 起 ×2、單次上限 5s，review NIT-7），寫入類絕不自動重送；file.push/file.pull 暫不納入 floor——誠實列為已知缺口、defer 至 follow-up（review MINOR-5）；event.\* 子命令改用實際送出的 RPC method 名查詢 floor／retry（review NIT-8）。
- `log tail-raw` / `log tail-text` 預設改為 **latest 模式**：省略 `--from-seq` 時回傳符合條件的**最新 N 筆**（seq 升冪），修正原本預設 `from-seq=0` 從最舊 seq 起算、`--limit 10` 在 WAL 100 筆時回 seq 1-10 的反直覺行為。回應新增五個 metadata 欄位：`from_seq`（實際使用值，latest 模式為 `null`）、`last_seq`（回傳紀錄最大 seq，無紀錄為 `null`，可作下次增量起點）、`current_seq`（WAL 目前 seq 計數）、`returned`（回傳筆數：`tail-raw` 計 WAL records、`tail-text` 計文字行數）、`truncated`（是否還有符合但被 limit 截掉的紀錄；latest 模式指視窗前還有更舊紀錄、range 模式指視窗後還有更新紀錄；**判定範圍僅現行 WAL 檔**——輪替歸檔 `raw.wal.ndjson.<ts>` 不列入，rotation 剛發生時 latest 模式可能回不足 limit 筆且 `truncated=false`，需要歸檔紀錄請直接讀取歸檔檔）。RPC 邊界：`from_seq` 顯式 JSON `null` 視同未帶 key（走 latest）；非法值（如空字串、非數字）回 `{"ok": false, "error_code": "INVALID_ARGS"}`。相容性：顯式帶 `--from-seq N`（含 0）仍走舊的 range 增量語意（自 `seq > N` 起最舊 N 筆），老 client 不受影響；legacy `result.tail`（無 cmd_id 的 WAL fallback）與 `wal export` 行為完全不變。
- **recovery/re-attach 時 flush session 命令佇列，修掉 stale accepted 永久佔 pending 額度的洩漏（#128）**：session 因 PROMPT_TIMEOUT 等 recovery 路徑離開 `READY` 時（`_on_detached` → `arbiter.unregister_session`），原本只丟棄 PriorityQueue，佇列中尚未啟動（`status=accepted`、`done_at=None`）的命令記錄永無終結——stale accepted 永久計入 `_count_pending_locked`、佔用 `CMD_PENDING_MAX` 額度，數次 recovery episode 後該 session 直到 daemon 重啟前一律 `SESSION_QUEUE_FULL`，且 client 對被丟棄命令 `command.get` 永遠看到 `accepted`、無從得知已丟失。新增 `CommandArbiter.flush_session()`：unregister 時把尚未啟動的佇列命令以 `status=error`、`error_code=FLUSHED_BY_RECOVERY`、`done_at` 終結（**行為變更**：client 收到此終端態即代表命令未執行、應於 session 回 `READY` 後重送），記錄轉為可淘汰並即刻釋放 pending 額度；in-flight（running/interactive）命令不重複標記，由 worker 以真實結果終結；worker 取件處補「已終結（`done_at` 非 None）即跳過」防 flush/consume race。flush 於 `unregister_session` 首段鎖內與 pop queue 原子完成（防舊 worker 卡 send_cb 超過 join timeout 時，遲到 flush 誤殺 re-register 後新 submit 的 epoch race）；所有 detach 類路徑（clear/release/rebind/熱拔/re-attach）皆用 `FLUSHED_BY_RECOVERY`，daemon shutdown 用 `FLUSHED_BY_SHUTDOWN`（語意相同＝未執行、可重送）；flush 不主動 evict，避免超量時剛 flush 的記錄被當場淘汰成 `CMD_NOT_FOUND`。
- 新增 U-Boot autoboot 保護（boot quiet window）：DUT reboot 時 daemon 的自動 probe（reboot recovery／readiness reprobe 送的 `\n`）必然落入 U-Boot autoboot 倒數窗，打斷開機、把板子永卡 bootloader prompt（`=> `），session 從此回不到 `READY`。現在 agent 送出 reboot 類指令當下、或 RX 見到 boot banner（`U-Boot`／`Hit any key to stop autoboot`，涵蓋 DUT 自行重開）即進入 quiet window（預設 180s）：視窗內 gate 所有 `source=system` 的自動 probe TX（reboot recovery 迴圈、reprobe 的 prepare 與寫入前最終驗證、attach probe），純被動等 RX；RX 匹配該 session 的 `login_regex`／`prompt_regex`（開機完成訊號）即刻解除並自動回 `READY`。human console bytes、interactive lease TX 與 agent 顯式命令一律不受 gate（與 #114 刻意進 bootloader 相容）。recovery deadline 延伸涵蓋視窗結束後至少一輪 probe，並設上限防 boot-loop 板無限延命。session 公開欄位新增 `boot_quiet_remaining_s` 供觀測。另 prpl-template 資產補上 `bootloader_prompts`（`^=> $`、`^U-Boot> $`），卡 bootloader 時 `interactive-open --allow-attached` 的正規 recovery lease 可用。
  
  **對抗審查收斂（同 PR 追加）**：初版把 gate 撒在 reboot recovery／reprobe／attach 三處呼叫端，但漏了另外三條一樣會送 `source=system*` bytes 的路徑，逐一補上：(1) `_recover_after_failure` 的 CTRL_C/CTRL_D 強制按鍵迴圈——agent 命令逾時、target 恰好自發重開時最容易踩到，quiet window 內改為跳過強制按鍵直接走 timeout 收尾；(2) `session self-test` 的 READY 分支 nonce probe——`session.state` 未被 boot quiet 降級（見下方已知限制），會出現「state=READY 但已在 quiet window」的過渡態，改回報 `classification: "AUTOBOOT_QUIET"` 不送 probe；(3) `attach_session`（ATTACHED 無 human lease 分支）與 `recover_session`（ATTACHED 分支重探）共用的 `_probe_existing_bridge`——兩條呼叫路徑於此單點一起補 gate，回 `PROMPT_UNAVAILABLE`、不改動 `session.state`。另修正 quiet window 解除條件的誤觸：寬鬆撰寫的 `prompt_regex`（如 brcm-template 風格 `[>#]\s*$`）會誤配 U-Boot 自己的 `=> ` prompt，在板子仍卡 bootloader 的最危險時刻解除視窗；`_update_boot_quiet_locked` 現在解除前先用既有 `_matches_any_bootloader_prompt` 排除該 session 的 `bootloader_prompts`，命中即視為仍在 bootloader、本輪不解除。`_spawn_reboot_recovery` 順手改呼叫 `boot_quiet_active()` 統一入口，不再直接比較 `boot_quiet_until` 屬性。四項均補上 `tests/test_boot_quiet.py` 回歸測試（含「拿掉 gate 會變紅」的反證，確認測試非 vacuous）。
  
  **已知限制（未修，待開 follow-up issue）**：`boot_quiet_until` 只影響上述自動 probe/按鍵 gate，不會降級 `session.state`；自發重開機與進行中的 agent 顯式命令競速、session 仍（名義上）停在 `READY` 時，該顯式命令仍可能在 autoboot 倒數期間打到 UART——需要新增 state 或 arbiter 層 gate 才能堵住，本次收斂範圍不含此項。
- 原生 Windows CLI 三修（POSIX 行為逐位元組不變）：(1) CLI endpoint 解析平台感知——win backend 預設改用 `DEFAULT_ENDPOINT`（tcp loopback）；`_endpoint_alive`／`rpc_call` 於無 `AF_UNIX` 平台對 unix endpoint 回結構化錯誤／視為不可連，不再 `AttributeError` 崩潰；config.yaml 殘留 WSL unix `socket_path` 時比照 #108 語意自動改連 tcp canonical 並印 stderr 提示。(2) `daemon start` 於 Windows 可用：spawn 預設 `--socket` 改 tcp、支援 PyInstaller 凍結模式（同層 serialwrapd.exe → PATH → `-m sw_core.daemon` fallback，全落空回 `DAEMON_BINARY_NOT_FOUND`）、以 `DETACHED_PROCESS|CREATE_NEW_PROCESS_GROUP` 脫離父 console、readiness 等待窗放寬至 10s、env 檔於 Windows 改用內建最小解析（不經 bash——Git Bash 的 `env -0` 會把整個環境 MSYS 化，spawn 出的 daemon 拿到不可用 PATH）；`--endpoint` 於 Windows 開放 loopback tcp:// 作為本機 bind 位址（非 loopback 照舊 `REMOTE_NOT_SUPPORTED`；與 `--socket` 同給且不一致回 `INVALID_ARGS`）。另：win backend 下 config 殘留死 tcp port 時 `_endpoint_alive` 改實測（lock_win 0.2s probe）使 #108 fallback 生效；`SERIALWRAP_RPC_BACKEND` 為未知值時 CLI 退回實際平台判斷不 traceback。(3) session payload（`session list`／`attach`／`self-test`）新增 `console_endpoint`（僅非 None 時輸出，POSIX 輸出不變），直接可見 COM ↔ human console TCP port 對應。
- 修復 Windows 上 `_save_state` 並發 `os.replace` 撞 `WinError 5`（存取被拒）導致 attach 執行緒靜默死亡、`state.json` 更新遺失：I/O 段以 instance 級 `_state_io_lock` 序列化（消除行程內並發 replace；仍為 last-writer-wins），並新增 `_replace_state_file()` 於 Windows 對 `PermissionError` 短退避重試（外部讀者／防毒瞬時 handle），重試耗盡才上拋。POSIX `rename()` 語意不受影響（不重試、行為不變）。原 flaky 的 `test_session_bind::test_multi_device_auto_bind_order`（clean main 2/4 重現）修復後 6/6 通過。
- 修復 Windows TCP console 於 agent 命令執行期間（suspend）連入時被誤授 raw interactive ownership 的問題（自 #84 PORT-2 起存在）：`suspend_interactive()` 會把 `_interactive_owner` 暫存為 None，新連入的 console 因此被誤判為「首個 console」直接取得 raw ownership——鍵擊繞過 deferred buffer 直寫 UART、汙染 agent 命令輸出，且 `resume_interactive()` 以暫存值蓋回後該 console 永久卡在 line-buffer 模式。修正授予條件為 suspend-aware：suspend 中且原無 owner 時改記到 `_suspended_owner`，期間輸入走既有 deferred 分支累積、resume 時無縫接手 raw ownership 並 flush；suspend 前已有 owner 者維持第二 console 的 line-buffer 行為。POSIX（PTY／lease 路徑）不經此程式碼、行為不變。
- `serialwrap setup` 物化新版 `~/.agents/skills/serialwrap` skill 後，會清理舊版 `~/.agents/skills/serialwrap-mcp` legacy symlink，避免 agent 同時載入新舊 skill 並誤走已退役 MCP 流程；清理僅針對已知 legacy symlink，不刪除同名真實目錄或一般檔。

## [0.2.2] - 2026-07-01

### Added

- **release flow 自動產出 Windows exe（#84 PORT-4 follow-up）**：`.github/workflows/release.yml` 新增 `publish-windows-exe` job（`windows-latest`，`needs: publish`）——`pip install .`（帶入 pyyaml/pyserial 供打包）+ `pyinstaller serialwrap.spec`，smoke 測試 `serialwrap.exe`/`serialwrapd.exe --help`，再 `gh release upload` 把兩個 exe 附到同一個 tag release。tag `v*` push 時，release 將同時含 wheel 與 Windows one-file exe（先前僅手動 `scripts/build_windows.ps1`）。
- **Windows daemon 完整實作（#84 PORT-4 整合）**：Windows daemon 走 TCP loopback RPC（預設 `tcp://127.0.0.1:48700`，可 `--socket` 參數或 `SERIALWRAP_ENDPOINT` / `SERIALWRAP_TCP_PORT` 環境變數覆寫）＋ msvcrt singleton lock（`WindowsSingletonLock`）；SERIALCOMM registry 列舉可用 COM，雙重藍牙排除（BTHENUM PortName 掃描 + `bthmodem` device path 啟發式兜底），`config.yaml::windows.exclude_coms` 可再手動排除；閒置非藍牙 COM 自動以 `passthrough` profile 接管 session（agent 可觀察 UART，需下命令請先 pin profile 並 attach）；PyInstaller one-file 打包為 `serialwrapd.exe`/`serialwrap.exe`（`serialwrap.spec`，建置腳本 `scripts/build_windows.ps1 -Clean`）；三個平台 seam（RPC/lock/device）分檔於 `rpc_posix.py`↔`rpc_win.py`、`lock_posix.py`↔`lock_win.py`、`device_source.py`，由 `platform_backends.py` 的 `select_*_backend()` 依 `os.name` 自動選擇（`SERIALWRAP_{RPC,LOCK,DEVICE}_BACKEND` env 可覆寫）；POSIX 路徑全程 byte-identical（shim 維持相容）。
  - **已知限制（follow-up）**：持續被外部程序佔用的 COM 不會每輪自動輪詢重試（與 POSIX dynamic-session 同語意；需拔插或手動 `session bind`/`session clear` 觸發）。— #84 PORT-4 已知限制，後續處理。
  - **後續工作（follow-up）**：Windows TCP RPC loopback 目前無 token 驗證，本機任意行程可連並下任何 RPC 指令（不同於 POSIX AF_UNIX 的檔案權限保護）；RPC token 驗證（Windows TCP loopback 存取控制）列為後續工作項目。

- **daemon/service 接線 selector，Windows 走 TCP/msvcrt/SERIALCOMM（#84 PORT-4）**：`daemon.py` 的 `--socket` 預設改為 `DEFAULT_ENDPOINT`（POSIX 等同 `SOCKET_PATH`，Windows 為 `tcp://127.0.0.1:48700`）；`_build_lock()` / `_build_server()` 依 `select_lock_backend()` / `select_rpc_backend()` 以延遲 import 選 `WindowsSingletonLock` / `TcpRpcServer`（Windows）或 `SingletonLock` / `JsonRpcUnixServer`（POSIX）；`server.start()` 後呼叫 `_write_config_endpoint()` 將有效 endpoint 寫入 `config.yaml::socket_path`，供 CLI `_resolve_endpoint` 連得上。`service.py` 的 `DeviceWatcher` 建構依 `select_device_backend()` 注入 `WindowsDeviceSource(exclude_coms=_load_exclude_coms())`（Windows）或預設 `PosixDeviceSource`（POSIX）；`_load_exclude_coms()` 從 `config.yaml::windows.exclude_coms` 讀取排除清單。`RuntimeConfig` 新增 `set_socket(endpoint)` 方法，只更新 `socket_path` 不改動 `supervision_mode`。新增 `tests/test_daemon_service_selector.py`（含 parser default、_build_lock/server win/posix、_write_config_endpoint、set_socket、_load_exclude_coms、DeviceSource 注入等共 13 個測試項）。

- **Windows 相容性：flash_endpoint、session_manager dir-fsync（#84 PORT-4 衍生）**：`flash_endpoint.py` 將 `import pty` / `import tty` 移入 `FlashEndpoint.start()` 延遲 import，使模組在 Windows 可正常 import；`start()` 在無 PTY 平台（`ImportError`）為 no-op。`session_manager.py` 的 `_save_state()` 對目錄 `os.open`+`fsync`（POSIX 磁碟 entry 持久化）加 `sys.platform != "win32"` 守衛，消除 Windows `PermissionError`。兩項修正使 `import sw_core.daemon` / `import sw_core.service` 在 Windows 不報錯，並同時解除多支 service 相關測試在 Windows 的 collection error（`test_command_guard`、`test_flash_guard`、`test_flash_probe`、`test_mcu_cli_rpc`、`test_service_human_console` 等）。`test_flash_endpoint.py` 加 `pytestmark skipif(win32)`（PTY 功能 Windows no-op，跳過對應測試）；`test_rpc_blocking_offload.py` 的 Unix-socket 並發測試加 `skipif(win32)`（AF_UNIX 不適用）。

- **Windows singleton lock（#84 PORT-4）**：新增 `sw_core/lock_win.py` 的 `WindowsSingletonLock`，以 `msvcrt.locking`（`LK_NBLCK`）對 lock 檔取獨佔鎖，並以 TCP connect 探測 endpoint 存活。語意對齊 POSIX `SingletonLock`（flock + Unix socket probe）：endpoint 可連 → `DAEMON_ALREADY_RUNNING`；refused/timeout（stale）→ 繼續取 msvcrt 檔鎖；檔鎖已被持有 → `DAEMON_ALREADY_RUNNING`。`_endpoint_alive` 抽成 module-level 函式可 monkeypatch，測試跨平台；`msvcrt` 延遲 import 使模組在非 Windows 亦可 import。

- **COM 編號確定性綁定 by-id（#100）**：`serialwrapd` restart 後 COM 名與實體板的對應會被重新指派（對調）——根因是 COM 號**不是**在裝置列舉時決定（`device_watcher._scan` 已 `sorted`），而是在**每個裝置各自的並發 attach thread 內**取「目前最低空 COM 號」（`_next_dynamic_com`），startup 多裝置並發時誰先搶到 `self._lock` 誰拿 COM0 → 分配順序＝thread 完成順序（受 probe/IO timing 影響）→ restart 後對調。修法：(1) 新增 module-level `device_sort_key(by_id, by_path)` 排序鍵（以 by-id 為主）；(2) `SessionManager.prepare_dynamic_rank(by_ids)` 在 `self._lock` 內、**spawn attach threads 之前**對整批在線 dynamic 裝置依排序鍵一次配好 COM rank（存入 `_pending_com`），`_session_from_template` 建立 dynamic session 時優先消費預配號（`_pending_com.pop`）、無則 fallback `_next_dynamic_com`；(3) `SerialwrapService.start()` 於 `update_devices`/`bootstrap_attach`（兩條會觸發並發 attach 的入口）之前呼叫 `prepare_dynamic_rank`，兩入口收斂走預配。rank 作用域僅 dynamic 自動偵測 session——explicit YAML `targets`、`session.bind`/`_binding_overrides`、RELEASED 的 by-id 一律排除在 pool 外，COM 由其權威來源決定。`_pending_com` lifecycle：裝置離線時 `update_devices` 會 prune 其 pending（避免已離線 by-id 長期 reserve COM 號），`_next_dynamic_com` 改為純掃描最低空號（移除原 `max_sessions` cap 全滿時可能回已用號的 fallback bug）。runtime hotplug 維持現有行為：不同 by-id 的板繼承空出的 DETACHED 槽，同 by-id 重接拿回原槽。**by-path tiebreak**：`device_sort_key` 已接受 by-path 參數做同款晶片（如 CH340）by-id 衝突的次序 tiebreak（排序單元已備），但 end-to-end 完整支援為 **TODO**——需 `DeviceInfo.by_path` 欄位接上資料來源，在此之前 rank 僅依 by-id。**on-demand `session renumber`（RPC/CLI）已 defer 至 follow-up（#103）**：強制重編 active session 牽動 attach 時以值捕捉 `session_id` 的 bridge callback、flash state、lease reverse-link，須改以「拆 bridge → 改號 → 重 attach」另案重做。新增 `tests/test_com_rank.py`。
- **同機多開（two-reader）被動偵測，暴露到 doctor / daemon status（#101）**：同機可同時跑多個 `serialwrapd`（不同 socket / 監管模式，如 systemd-user 與 system 並存）造成 two-reader 靜默掉字，`SingletonLock`（per-`(lock_path, socket_path)` flock）擋不到不同 socket 的第二個 daemon。新增 module-level `sw_core/multi_open.py` 的 `detect_multi_open(proc_root, tty_paths)`：掃 `/proc/*/cmdline` 找其他 `serialwrapd`、best-effort 讀 `/proc/<pid>/fd` 找 tty 持有者，回 `{multi_open, daemons, holders, holders_status}`；跨 uid 讀不到 fd symlink 時**明確降級**為 `permission`/`unknown`（此降級資訊本身即為輸出契約）。**純被動、on-demand、不終止任何 daemon、不退讓、無背景週期掃描**。兩個 surface：`serialwrap doctor` 新增 daemon-less 的 `_check_single_daemon`（回 `{check, ok, detail, fix}`，多開時 `ok=False` 並給停掉多餘 daemon 的 fix）；`serialwrap daemon status`（`health()`）回應加 `multi_open` / `foreign_holders` / `multi_open_detail`（`daemons` + `holders_status`）三欄，tty 持有者比對各 session 的 `attached_real_path`，`/proc` 掃描留在 service lock 之外。新增 `tests/test_multi_open_detect.py`。
- **PyInstaller one-file 打包（#84 PORT-4，Task 12）**：新增 `serialwrap.spec`（PyInstaller 兩 EXE 單 spec，內嵌 `sw_core/assets`，hiddenimports 含 `winreg`/`msvcrt`/`serial`/`yaml`）與 `scripts/build_windows.ps1`（`-Clean` 旗標、自動安裝 PyInstaller、煙霧測試 `--help`）。`pyproject.toml` 的 `[project.optional-dependencies]` 新增 `dev = ["pyinstaller>=6"]`。`sw_core/daemon.py` 與 `sw_core/cli.py` 補 `if __name__ == "__main__": sys.exit(main())` 入口，使 `python -m PyInstaller` 可直接以模組路徑作為 entry。`dist/` 與 `build/` 已在 `.gitignore` 涵蓋，不入版控；實機建置驗收於 Task 14 進行。

### Changed

- **採用 policy conventions v1.0.5 → v1.0.10（pin 重釘到 `ee87a6d5…`）**：`.paul-project.yml`、四份 agent 檔（`managed-by@v1.0.10` marker / `policy_version` / body 內兩處 install·pinned SHA）、`.github/workflows/policy-check.yml`（`uses:` / `policy_engine_ref` / `policy_version` 三處）一併同步至 engine commit `ee87a6d5ed91209d944934a2559f4f2622fd1ac2`（v1.0.10 tag 指向的 release commit；RELEASES.md 表記的 merge SHA `c13a68b0` 為 pre-bump、自報 1.0.9，故不採）。跨版取得 R-23（engine pin attestation，本 repo 未設 `conventions_engine.repo` → NA）／R-24（moc-alignment，未宣告 `moc` → NA）／R-25 `doc_coverage`／R-26 `generated_facts`（皆 opt-in、未宣告 → NA），對現有 policy_check 結果零破壞。並跨越 v1.0.9 的 CHANGELOG per-PR fragment 硬切換——日後 code PR 改在 `changelog.d/<issue>-<slug>.md` 記錄變更，release 時以 `python3 -m policy_check.changelog collate --version X.Y.Z --date YYYY-MM-DD` 收斂為 dated 段；`CLAUDE.md` 變更紀錄政策同步改寫（本次 release 屬過渡版，仍以既有 `[Unreleased]` 手動收斂）。
- **說明文件對齊現行設計（除 spec）**：`CLAUDE.md` 補上 `sw_core/serial_port.py`（#84 PORT-1 SerialPort 抽象）/`sw_core/multi_open.py`（#101）到架構模組清單、human console 的 Windows TCP socket 路徑（#84 PORT-2）、COM 編號 by-id 確定性 rank（#100）與 daemon 多開被動偵測（#101）兩條慣例。`README.md` 修正過時敘述：WAL/state 預設路徑改 XDG（`~/.local/state/serialwrap/`，舊 `/tmp/serialwrap/` 標為舊版）、human attach 命令 `~/.paul_tools/minicom COMx`→`serialwrap-minicom COMx`、OPI 範例 profile 目錄改 `~/.config/serialwrap/profiles` 並改用 `serialwrap service restart`。`docs/design-file-transfer.md`（含 #59 已退役的 MCP 段）與 `docs/design-heartbeat-keepalive.md` 補「歷史快照」banner 指向現行來源。serialwrap **skill**（`sw_core/assets/skill/SKILL.md`）修正 socat 範例 socket 路徑（`/tmp/serialwrap/serialwrapd.sock`→`/run/serialwrap/serialwrapd.sock` + 監管模式註記）並補 #101 多開（two-reader）診斷 FAQ；CLI `daemon status` **help** 字串補 `multi_open` 偵測。spec（`docs/serialwrap-spec.md`、`openspec/specs/*`）與歷史快照／release notes 不在本次範圍。
- **policy R-16 cli-help 覆蓋擴大**：`.paul-project.yml` 的 `cli` 段新增 `daemon`／`session`／`device` 三個群組 help 宣告，並於 `README.md` 補對應 `cli-help` marker 區塊（pin `serialwrap <group> --help` 輸出）。新增子命令但未同步 README 群組 help 時 R-16 會 FAIL，補掉「子命令層漏記」的盲區（policy 引擎側的範圍/語意擴充另記於 paulsha-conventions#26）。

### Fixed

- **`session attach` 未達 READY 時誠實回報錯誤（#94 ask#1）**：對已 `ATTACHED` 且 command-capable 的 session 做同步 readiness probe，probe 失敗時 `attach_session`（`sw_core/session_manager.py`）原本一律回 `ok:True`、把真錯（如 `PROMPT_UNAVAILABLE`）只埋進巢狀 `session.last_error`、頂層無 `error_code` → 上層（如 wifi_llapi driver）拿到空 error（`serialwrap command failed: session attach ...:` 冒號後空白）。修正（方案 C）：attach 進入點在 command-capable session 未達 READY 時改回 `{ok:False, error_code:<last_error or NOT_READY>, session:...}`（**同步 probe post-process、human interactive lease 早退、bridge-present 其他態（`FLASHING`→`FLASHING_BUSY`／`RECOVERING`→`SESSION_RECOVERING`）三條路徑皆涵蓋**——後兩者為 codex 對抗審查兩輪補洞；`READY`／`ATTACHING`／passthrough 維持 `ok:true`），CLI exit code 隨之為 2；共用 helper `_probe_existing_bridge` 不動（保留 reprobe/recover 的 stay-ATTACHED、非硬錯語意），passthrough（非 command-capable）停在 ATTACHED 仍視為成功。另 `_run_rpc`（`sw_core/cli.py`）失敗時除 stdout 的機器可解析 JSON 外，加印一行具體 error 到 stderr，讓依 Unix 慣例讀 stderr 解釋非零 exit 的 consumer 不再拿到空字串。實機重現＋修正後複驗（throwaway daemon + ttyUSB1 強制 probe 失敗）。新增 `tests/test_attach_error_surface.py`（handler `ok:False`+頂層 `error_code`、passthrough gate 守護、CLI stderr 共 3 測試，TDD RED→GREEN）。
- **測試臨時目錄洩漏修正（test hygiene）**：數個測試以 `tempfile.mkdtemp()`（不會自動清）建臨時目錄卻無對應清理，每跑一次就在 `/tmp` 留下殘骸（`sw-wal-*` 等 prefix 與 generic `/tmp/tmpXXXX`）；累積會混淆實機除錯（誤把測試殘留當 production WAL 洩漏）。修正：`tests/test_event_engine.py`（`sw-wal-` wal_dir）、`tests/test_file_transfer.py`（2 處 `outdir`）、`tests/test_session_capture.py`（8 處 setUp `self._tmpdir` + 4 處 local `tmpdir`）各以 `self.addCleanup(shutil.rmtree, <dir>, ignore_errors=True)` 補清（失敗亦清、不依賴 tearDown）。production `sw_core/` 不受影響（WalWriter 寫 XDG state dir，從不建 `/tmp/sw-wal-*`）。
- **daemon start/connect 韌性強化（#108 #1/#2 hardening）**：#108 頭號根因（POSIX daemon 啟動改寫 `config.yaml`）已由 #84 PORT-4 POSIX guard（PR #109）修掉；本變更補其殘留兩項：
  - **#1：`serialwrap daemon start` 納入監管模式 gate（`sw_core/cli.py` `_run_daemon_start`）**——systemd 模式下重導到 `service start`（回應含 `_routed_to:"service start"`，對稱於既有 `daemon stop`→`service stop`），不再顯式 spawn 非託管 daemon；故 `minicom_router` 的 `AUTO_START_DAEMON=1` 在 systemd 模式不再生 coexist daemon。on-demand 模式 spawn 前以 `health.ping` 冪等探測（`_probe_healthy_daemon`），已有健康 daemon 時回 `{ok:true, already_running:true}` no-op。`daemon start` subparser 補 `--with-sudo`；`should_auto_spawn()` 由 dead code 接回使用。
  - **#2：`_resolve_endpoint` 對 dangling socket 依 `supervision_mode` fallback**——當 `config.yaml` 的 `socket_path` 為不可連的 unix socket 時，依 `supervision_mode` 推 canonical endpoint（`systemd-system`→`SYSTEM_SOCKET`；其餘→`SOCKET_PATH`）並改連之（stderr 提示），canonical 不可連或同值則回原值讓既有錯誤照常浮現；新增 `_endpoint_alive()` helper（unix connect probe，非 unix endpoint 跳過）。CLI 對 `config.yaml` 維持唯讀、不 self-heal 改寫。明確 `--endpoint`/`--socket` 不受 fallback 影響。
  - **不實作（結案說明）**：`/tmp/sw-coexist-*` GC 與 dead-pid lock GC——前者為測試（`tests/test_human_agent_coexist.py`）tempdir、非 production 產生；後者已被 `SingletonLock`（flock 持有者死亡由 kernel 自動釋放 + stale socket `unlink` 回收）容忍。
  - 新增 `tests/test_cli_daemon_start.py::TestDaemonStartSupervision`、`tests/test_resolve_endpoint_fallback.py`（TDD RED→GREEN）；實機驗證（systemd-system，COM0/COM1）：`daemon start` 無 `--with-sudo` 回 `NEEDS_SUDO`+`_routed_to` 不 spawn、`--with-sudo` 走 `service start` idempotent、config.yaml 不被改寫、doctor 單一 daemon；config socket 改死路徑後 `session list` 仍依 fallback 連上系統 daemon（COM0/COM1 READY）並印提示。
- **PyInstaller exe CLI entry 修正（#84 PORT-4 follow-up）**：`serialwrap.exe` 實機建置後 `--help` 因 `sw_core/cli.py` 為 package-relative import、被 PyInstaller 當 `__main__` 直接執行而 `ImportError: attempted relative import with no known parent package`。新增 root `serialwrap.py` 薄 shim（絕對 import `from sw_core.cli import main`，鏡像既有 `serialwrapd.py`），`serialwrap.spec` 兩個 Analysis entry 改指向 root shim（`serialwrapd.py` / `serialwrap.py`）。實機建置驗證：`serialwrap.exe` / `serialwrapd.exe` `--help` 均 exit 0。
- **Windows exe `--help` UTF-8 修正（#118）**：PyInstaller exe 在 Windows console 預設 `cp1252` 印含繁中的 argparse `--help` 時 `UnicodeEncodeError`（`release.yml::publish-windows-exe` 的 smoke test 於首次 tag release 浮現；manual `scripts/build_windows.ps1` 因終端為 UTF-8 未捕捉此坑）。新增 `sw_core/sysenv.py::force_utf8_stdio()`，於 `cli.py` / `daemon.py` 的 `main()` 在 `parse_args()` 之前對 `win32` 把 `sys.stdout` / `sys.stderr` `reconfigure(encoding="utf-8")`（非 Windows no-op；stream 無 `reconfigure` 或 reconfigure 失敗皆安全略過，不讓修正本身成為新失敗點）。新增 `tests/test_sysenv.py` 4 測試（TDD RED→GREEN）。使 v0.2.2 成為完整 win+linux release。
- **Copilot PR #109 review 四項修正（#84 PORT-4 follow-up）**：
  - `platform_backends._select()`：未知後端值（非 auto/posix 別名/win 別名）改 raise `ValueError`，不再靜默退化為 auto。
  - `rpc_win._parse_tcp()`：新增 loopback 驗證，非 loopback host（如 `0.0.0.0`/LAN IP）raise `ValueError` 並附說明，避免 RPC server 對外暴露（RPC 無認證）。
  - `openspec/specs/windows-device-claim/spec.md` Scenario「被佔用埠跳過後重試」：文案對齊實際行為——持續被佔用的埠不會每輪自動輪詢重試；需裝置重新出現（拔插）或手動 `attach`/`clear`。
  - `device_source.WindowsDeviceSource.scan()`：對 `_read_bt_ports()`（BTHENUM registry 遞迴走訪）加 TTL 快取（預設 5 秒，`time.monotonic()`），避免每輪 1s 都重掃。
- **#84 PORT-4 根因修正：Windows daemon 無 profile 時不接管 COM（Task 14b）**：`SessionManager._attach_by_id` 守衛 `if session is None and self._templates:` 在空 templates 時跳過動態接管，導致 daemon 偵測到 COM8（`devices:1`）但 `session list` 為空（`sessions:0`）。修法：`daemon.py` 新增 `_make_windows_passthrough_templates()` 函式，在 `select_device_backend()=="win"` 時若 templates 無任何 passthrough template，自動注入 `ProfileTemplate(profile_name="windows-default-passthrough", platform="passthrough", ready_probe="")` 後再傳入 `SerialwrapService`；POSIX 路徑（`!="win"`）維持「無 profiles → 不自動接管」行為，零 regression。實機驗證（COM8 loopback）：`daemon status` 顯示 `sessions:1`，`session list` 顯示 `platform:"passthrough"`、`state:"ATTACHED"`、`device_by_id:"COM8"`、`profile:"windows-default-passthrough"`。新增自動化測試（不需真硬體）：`test_daemon_injects_windows_passthrough_template_when_no_profiles`（單元，驗證注入邏輯三個分支：空注入/已有不重複/有其他追加）、`test_no_profiles_windows_passthrough_claim`（機制端對端，monkeypatch bridge.start + polling inflight，驗證動態接管 ATTACHED）——兩者均以 TDD RED→GREEN 流程開發。

## [0.2.1] - 2026-06-29

### Fixed

- **`reconcile_readiness` 週期回收孤兒 console（#76）**：`DeviceWatcher` tick 的 `reconcile_readiness` 原只重探非 READY session，從不主動清理 console client，導致死掉的 minicom process 的孤兒 `ConsoleClient` 在 steady state 長期積存（observed：COM0/COM1 死掉的 `primary` console 不消失）。新增 `_HUMAN_PEER_GRACE_S`（3.0s）節流常數、`_last_console_reap_at` 節流時間戳；`reconcile_readiness` 在 jobs loop 之後、節流通過時做一次**共享 /proc 掃描**（`_enumerate_all_held_paths`，鎖外執行）並對所有 bridge 呼叫 `reap_stale_consoles`，單一 bridge 例外不中斷 tick；不具備該方法的測試假物件（`held=None`）各自 fallback 保守掃描。新增 `test_reconcile_reaps_orphan_console` 回歸（RED：孤兒存活；GREEN：孤兒被回收）。底層回收原語為 `UARTBridge.reap_stale_consoles`（lock-split：鎖內快照候選 → 鎖外掃 /proc → 回鎖 pop → 鎖外 close fd，沿用 pop-in-lock/close-out-of-lock 防 #83 use-after-close；硬性跳過當前 `_interactive_owner`/`_suspended_owner` 與 `internal=True` 哨兵 primary，防 #78 suspend 簿記損壞），新增 `ConsoleClient.internal` 旗標標記 `start()` 建立的哨兵 primary（永不回收），死掉的非-internal primary 則可被回收並重指。
- **minicom 無法 Tab 補完、方向鍵變 `[A` 亂碼（症狀1）**：human console 掉回 line-buffer ＝連入 client 未持有 `_interactive_owner == human:<id>`（活機坐實：COM0/COM1 `interactive_session_id:null`、`interactive_owner:false`）。**非 #84 造成**（#84 對 POSIX raw 路徑逐位元組未改、`test_interactive_raw` 全綠）。三條同源觸發分別修復：
  - **觸發A（孤兒讓新 minicom 被跳過授予）**：由上述孤兒週期回收消除。
  - **觸發B（瞬時 peer flap 誤拆 human lease）**：`_refresh_interactive_locked` 對 human lease 的被動拆除加 **peer-loss grace**——`InteractiveLease.peer_lost_at` 記首次 peer 消失時間，僅持續超過 `_HUMAN_PEER_GRACE_S`（3.0s）才 detach+close；peer 在 grace 窗內回復則清除。
  - **觸發C（owner 因故掉失後不自癒）**：`reconcile_readiness` tick 新增 **lease-backed 週期自癒**——bridge idle-無-owner（由原子鎖內 `snapshot()` 判定）且有活 primary console 時，以 `bridge.try_grant_interactive_if_idle()`（單 `_state_lock` check-and-set，消除 snapshot→grant 的 TOCTOU；Codex 對抗審查 finding-2）重授並同時建 session-layer lease（ownership 永遠 lease-backed，不在 bridge 層裸設 owner，防 agent 命令漏 suspend 致 #78/#81 deferred-input 污染）。`snapshot()` 擴充 `agent_active`/`suspended_owner`/`flash_mode`/`primary_client_id` 供決策。新增 grace/自癒/TOCTOU/agent-active-不奪權 回歸測試；#78 suspend/resume 全綠。
- **症狀1/#76 調查附記：SIGHUP trap 非必要**：原以為「關終端 SIGHUP 跳過 console-detach」為孤兒來源之一，經真機驗證（真 minicom + 真 tmux pane kill ＝ process-group SIGHUP）**推翻**——前景 minicom 被 HUP 殺死後 wrapper 仍跑到顯式 cleanup→detach、不留孤兒；故**未改** `minicom_router.sh` trap。真正孤兒來源為 SIGKILL/crash，由上述 broker 週期回收涵蓋。

- **ReDoS `_ambiguity_score` 補 GROUPREF_EXISTS 條件遞迴，杜絕條件分支藏匿指數歧義（#91 follow-up，Codex final3 [high]）**：`_ambiguity_score` 原未處理 `(?(1)yes|no)` 條件 opcode，致 `^(a)?(?(1)(a+)+b|c)$` 把指數 `(a+)+` 藏進條件 yes-分支而漏算（score=1 → 無 re2 時被接受、可凍 matcher）。改為對未明列的容器型 opcode 一律遞迴其子 SubPattern（取 max；單路徑只走一支），涵蓋 GROUPREF_EXISTS 及任何未來容器節點——避免「漏處理某 opcode → 子樹歧義被丟棄」整類盲點。條件 opcode re2 不支援 → 落標準 `re` → 兩引擎皆拒；安全條件（分支非 catastrophic）不誤擋。新增條件藏匿指數 upsert 拒絕回歸。
- **flash 偵測 probe 期間取得 bridge 寫入仲裁，且命中線 gate 持有到 enter_flashing 接管，消除雙寫入者競態（#83 RACE-2）**：`_on_flash_open` 先 `detect_mcu_line` probe 候選、命中後才 `enter_flashing`；probe 期間 `flash_mode` 仍為 False，候選 bridge 上若有 human raw console 正鍵入，其 `send_bytes` 會與 probe 的 sync bytes 在同一 UART 交錯（兩個邏輯寫入者 → 污染 target 輸入行／干擾 ACK 判讀；calibrated medium）。`_BridgeProbe.probe` 在 `flash_tx`+ACK-wait 視窗開 `flash_mode` gate 取得該 bridge 寫入仲裁：console→device 寫入被 drop，而 probe 的 `flash_tx`（帶 `_allow_during_flash`）與 device→buffer 的 ACK 擷取（`_handle_serial_rx` 不看 flash_mode）皆不受影響。**Codex 對抗式審查 [high] 補強**：`detect_mcu_line` 會掃完所有候選做 ambiguity scan，故命中候選若於其 probe 結束即解 gate，會在後續候選 probe 期間（含較晚候選 timeout 拖慢）重新可被 human/console 寫入而污染 bootloader 串流。改為**命中（收到 ACK）即「持有」gate（`transport.held`）不解**，直到偵測完成由 `_on_flash_open` 將命中線交接 `enter_flashing`（`release_held(adopt=com)`，gate 維持）、其餘 held 與早退／例外路徑於外層 `finally` 統一釋放——命中線自 probe 命中到 `enter_flashing` 全程連續 gated、無窗口。**Codex final [high] 補強**：`flash_mode` gate 只擋 console→device **寫入**，但 probe 窗口（`enter_flashing` 之前、`session.state` 仍 READY/ATTACHED）內 destructive **lifecycle op**（`clear_session`/`release_device`/`bind_session`）只守 `state == "FLASHING"` → 仍可 detach/rebind bridge 中斷 probe。新增 per-session `flash_critical` 標記：**四個** destructive guard（`clear_session`/`release_device`/`bind_session`/**`recover_session`** 含 force）改以 `_flash_busy_locked`（`FLASHING` 狀態 **或** probe critical）回 `FLASHING_BUSY`；命中線於 `enter_flashing` 後即由 FLASHING state 接管、立即解標其餘候選（避免長時 pump 誤擋無關 COM）。候選 snapshot 與標記改由 `collect_flash_candidates_and_mark` **在同一把鎖內原子完成**，杜絕「收集候選→釋鎖→標記」之間並發 bind/release 的 TOCTOU（標記後 bind 被擋，probe 期間 device_by_id 不變）。**Codex final2 [high] 補強**：`flash_critical` 不僅 RPC 路徑，**device_watcher 與 bridge-down 回呼**亦須 flash-aware——`_detach_by_id`（device hotplug：MCU reset/BSL 期間 by_id 常短暫消失）與 `_handle_bridge_down` 改為 `_flash_busy_locked` 時略過 detach/reattach，不切斷燒錄/偵測 transport，待 flash 結束後下一個 watcher tick 再 reconcile。**至此 #83 RACE-1/STA-4/RACE-2 全數收斂，issue 結案**。新增 held-on-match、release_held(adopt)、「先命中後較晚候選 timeout」、probe 窗口 clear/release/bind/**recover(force)** 一律 FLASHING_BUSY（含不誤擋他 COM）、snapshot+mark 原子性等回歸。
- **事件規則 regex ReDoS 防護：有 re2＝線性免疫、無 re2＝結構可疑 fail-closed 拒絕（#91，9 輪 Codex 對抗式審查後定案）**：標準 `re` 於 catastrophic backtracking 期間獨佔 GIL 且不可中斷，使用者可控規則 regex 可凍結單執行緒 matcher。`PatternMatcher`：可匯入 `re2`（可選依賴 `pip install 'serialwrap[redos]'` / `google-re2`）時以其線性引擎（Thompson NFA、無回溯）求值，**徹底免疫所有 catastrophic backtracking**（flags 以 inline `(?ism)` 帶入、群組語意與 `re` 一致）；否則退回標準 `re`。**關鍵結論**：對「無 re2 的標準 `re` 路徑」，任何**靜態 AST 啟發式**或**經驗式子行程探測**都被對抗式審查**逐輪繞過**（指數→多項式→寬原子 `[\s\S]*`→大量有界 `a{0,4096}`→backref `(a*)\1`→多字元單元 `(?:ab\|abab)*`→負類排除→inline flags `(?i:…)`→失敗尾→path-context prefix，共 9 輪），且 timing-based 探測本質 flaky——這是無界軍備競賽。故最終定案 **fail-closed**：`validate_rule_dict` 於 upsert，當 pattern 將落到標準 `re` 路徑（`_re2_compile` 回 None＝re2 不可用或 pattern 用 re2 不支援的構造 backref/lookaround）且**結構上可疑**時一律拒絕。可疑判準＝沿 concatenation 路徑「回溯歧義來源數」`_ambiguity_score >= 2` **或** backreference。歧義來源＝可變量詞（`?`/`*`/`+`/`{m,n}` with `mn != mx`）與 alternation（BRANCH）；固定 `{N>=2}` 重複一個有歧義 body 則以 `2*body_score` 反映（把歧義序列化）。理論：單一來源至多 O(n) 回溯（線性）、沿同一路徑 **≥2 來源即可 compound 成超線性**——此統一度量**取代逐一列舉各 catastrophic 類**，一併涵蓋多項式（`a.*a.*`）、指數（`(a+)+`、`(a|aa)+`）、optional-chain（`a?a?…aaa`）、固定重複歧義（`(a?){30}`）與 **unrolled 重疊 alternation 序列**（`(a|aa)(a|aa)…b`，無量詞，Codex final2 [high]）。經 13 輪對抗式審查全部攻擊 + 經典安全 pattern 驗證為 catastrophic 的**完整結構超集**（單一非歧義量詞、單 alternation、固定非模糊 body 如 MAC `(?:[0-9A-F]{2}:){5}…` 皆為線性、安全），故無漏放、確定性、無 flaky，且**不誤擋** `contains` 與單量詞 regex（`Kernel panic`、`temp=(\d+)C`、`root@.*# `、`dhd_dpc.*firmware_trap`；專案內現有事件規則零受影響）。保守代價：少數實際安全的多量詞 regex（`\d+\.\d+`、`\w+\s+\w+`、`tx=\d+ rx=\d+`）在無 re2 時被拒——裝 `serialwrap[redos]` 即解禁。matcher 另以 `REGEX_MATCH_INPUT_MAX=4096` 封頂 re 路徑輸入長度作 runtime 兜底。CI 於同一 job **先無 re2 跑一輪**（驗 fail-closed）**再裝 google-re2 跑一輪**（驗 re2 免疫）。回歸涵蓋 9 輪全部 catastrophic（指數/多項式/寬窄原子/大量有界/backref/多字元單元/負類/inline-flags）無 re2 拒、re2 接受；re2-不可編譯者（backref/超大 repetition）兩引擎皆拒；單量詞安全 pattern 兩引擎皆不誤擋。`_re2_compile` 為 schema 與 matcher 共用的單一引擎判定。**#91 結案**。

- **`_load_state` 讀取失敗改 fail-closed，杜絕以空狀態 clobber RELEASED 交接（#82 Codex 必修）**：原 `_load_state` 以 `except Exception` 將 `PermissionError`／暫時性 I/O 等讀取失敗一律當「損毀」備份至 `.corrupt` 後回傳空狀態，`__init__` 尾段 `_save_state()` 隨即以空的記憶體狀態覆寫磁碟檔 → 遺失 RELEASED（裝置交接）→ 重啟後 daemon 重新 attach 已交給 flasher/人類的 tty 形成 two-reader。改為**嚴格區分**：僅「確認的 JSON 格式損毀」（`json.JSONDecodeError`/`UnicodeDecodeError`）才備份重建；讀取失敗（`OSError`/`PermissionError`）改拋 `StateLoadError`，由 daemon 啟動層攔截、釋放 lock、以非零碼拒絕啟動（原檔絕不動），fail closed 杜絕帶病啟動 clobber 交接。新增 fail-closed 與 `__init__` 不 clobber RELEASED 兩項回歸測試。
- **`_save_state` 改原子寫入，崩潰/磁碟滿不再損毀 state.json 致 RELEASED 交接遺失（#82）**：原 `_save_state` 以 `open(STATE_PATH, "w")` 直接覆寫（先 truncate 再寫、無 fsync），崩潰/斷電/ENOSPC 中途失敗會留下截斷檔，`_load_state` 解析失敗即靜默全棄 → alias/binding/**released（裝置交接）**歸零，重啟後 daemon 重新 attach 已交給 flasher/人類的 tty 形成 two-reader。改為 `tempfile.mkstemp`（唯一名，並發 `_save_state` 安全）+ `fsync` + `os.replace` + 目錄 `fsync`（比照 `wal.py` 慣例）；`_load_state` 遇損毀檔改備份至 `state.json.corrupt` + 告警，而非靜默全棄。新增 `tests/test_state_persistence_atomic.py`。
- **無界 in-memory 結構加上限/淘汰，防長壽 daemon OOM（#81）**：(1) `BackgroundCapture.chunks` 對狂吐 target 無上限 → 改環形上限 `BG_CAPTURE_MAX_BYTES`（增量維護 `total_bytes`、超量丟最舊、`dropped_chunks` 累計使 `get_background_result` 絕對 cursor 仍對齊，未丟棄時行為不變並回報 `dropped_chunks`/`lost`）；(2) `_background` dict 永不淘汰 → 加 `BG_CAPTURE_MAX_COUNT`，超量淘汰最舊「已終結」capture（進行中永不淘汰）；(3) arbiter `_commands` 永不淘汰 → 加 `CMD_HISTORY_MAX`，淘汰最舊「已完成（有 `done_at`）」命令（進行中保留）；(4) agent 命令期間 human deferred 輸入緩衝無上限 → 加 `DEFERRED_INPUT_MAX_BYTES`，超量丟最舊位元組。新增 `tests/test_bounded_memory.py`。
- **補齊 #81 兩處 OOM 漏洞（Codex 對抗式審查必修）+ Copilot perf**：(A) **[high] arbiter command queue admission control**——原 `submit()` 無 per-session pending 上限，`_evict_commands_locked()` 只淘汰已完成（有 `done_at`）命令；client 比 UART worker 快時 `_commands` 與 `PriorityQueue` 會持續累積 accepted/running records 而永不被 cap 淘汰，OOM 修復在 backlog 場景仍失效。新增 `CMD_PENDING_MAX`（每 session 進行中命令硬上限），`submit()` 於同一把鎖內原子完成 admission check + 入列，超限以 `SESSION_QUEUE_FULL`（含 `pending`/`limit`/backpressure hint）拒絕而非排隊——eviction 無法回收尚未執行者，admission control 不可省。(B) **[medium] 淘汰 background capture 同步清 `background_cmd_ids`**——`_evict_background_locked()` 原只從 `_background` 移除，未從擁有者 `SessionRuntime.background_cmd_ids` 移除對應 id；該 per-session list 僅在 detach 時 clear，會隨長壽 daemon 無界成長且 `_on_bridge_rx` 每筆 RX 都逐一掃描死 id（記憶體 + per-RX CPU）。改為淘汰時一併 `owner.background_cmd_ids.remove(cid)`。(C) **Copilot 審查 perf**：`BackgroundCapture.chunks` 環形淘汰由 `list.pop(0)`（O(n) 位移、狂吐時成 CPU 熱點）改 `collections.deque.popleft()`（O(1)，`get_background_result` 切片改 `itertools.islice`）；arbiter `_commands` 的 `CMD_HISTORY_MAX` 淘汰除 `submit()` 外，命令轉終結（done/error/canceled 設 `done_at`）時也觸發，確保尖峰後收斂回上限。新增 admission control（含 drain 後可再 submit）、淘汰同步清 list、deque 環形、終結後收斂的回歸測試。
- **補齊阻塞型 RPC handler 的 executor offload，避免單一慢 RPC 凍結全 daemon（#80，延伸 #52）**：#52/PR#73 僅 offload `file.push`/`file.pull`，但 `session.recover`（force 路徑硬 sleep 10s + probe 數十秒）、`session.attach`（reprobe 完整 ensure_ready/probe）、`session.self_test`（同步等 UART 2×timeout）、`session.console_attach`（可觸發 recover）、`result.tail`/`log.tail_raw`/`log.tail_text`/`wal.range`（整檔讀取）仍在單執行緒 asyncio loop 上同步執行，期間**所有** RPC（含 `health.ping`）凍結。將以上方法併入 `BLOCKING_RPC_METHODS` 一併 offload。安全性：這些 handler 都經 `service.rpc` → `SessionManager`/`WalWriter` 鎖保護方法、本已被多執行緒並發呼叫，於 executor 跑亦執行緒安全；RPC 為每連線請求/回應模型，不影響回應對應。新增 `tests/test_rpc_blocking_offload.py`。（REACT-4：reader thread `_write_all` 於 serial EAGAIN 自旋，屬 reader thread 而非 RPC loop，列為後續。）
- **補漏 `command.result_tail` 的 offload（#80 Codex 必修）**：上一條只加了 legacy `result.tail`，但 CLI `serialwrap cmd result-tail` 實際送的是 `command.result_tail`（`service.rpc` 內與 `result.tail` 同樣 `get_background_result` 讀取/切片大 capture 並序列化）。漏了它，**最常用**的 background 結果查詢路徑仍跑在 asyncio loop 上，大 capture 慢查詢照樣凍結其他 RPC（含 `health.ping`）。將 `command.result_tail` 併入 `BLOCKING_RPC_METHODS`；新增以「實際 CLI 方法名 + 真實 BLOCKING set」驅動的並發回歸（大 `command.result_tail` 進行中 `health.ping` < 1s 仍即時回應）。
- **RX fan-out use-after-close 競態 + 規則 regex ReDoS 防護（#83）**：(RACE-1) `_handle_serial_rx` 原在 `_state_lock` 外才對快照到的 `console.master_fd` 做 `os.write`，與另一執行緒「pop 後 `os.close(fd)`」形成 use-after-close／寫到被重用 fd（資料誤送）窗口 → 改在持 `_state_lock` 下逐一 best-effort 寫入（所有關閉路徑都先在鎖內移出 `_clients` 再於鎖外 close，故持鎖迭代永不含已移除者）。(STA-4) 使用者可控規則 regex 由單執行緒 matcher 無 timeout 逐行求值，catastrophic backtracking 可凍結 event engine → `validate_rule_dict` 對 regex 加長度上限 + 巢狀量詞（`(a+)+` 類）靜態拒絕。新增 `tests/test_concurrency_races.py`。（RACE-2 flash 偵測 probe 與進行中命令的雙寫入者競態，需 flash 流程寫入仲裁，列為後續，#83 保留追蹤。）
- **強化 ReDoS 防護，堵住可繞過的 catastrophic regex（#83 STA-4 Codex 必修）**：原靜態防護只是「長度上限 + regex-on-regex 巢狀量詞 heuristic（`(...[+*]...)[+*]`）」，可被 `(a|aa)+$`、`(a?)+$`、`(a{1,3})+$` 等同樣指數回溯的模式繞過（matcher 仍單執行緒 `re.search` 無 timeout）。CPython `re` 於 catastrophic backtracking 期間獨佔 GIL、不檢查 signal，thread/signal per-line timeout 無法中斷，故改採兩層：(1) upsert 時以 **stdlib 解析器走訪 AST** 結構性拒絕「重複>1 次且重複單元含巢狀量詞或 alternation（模糊重複）」的整類指數 ReDoS（取代脆弱 heuristic，完整涵蓋上述繞過例，且不誤拒 `(abc)+`／頂層 alternation／單一 bounded repeat 等安全 pattern）；(2) matcher 對 regex 求值的輸入長度封頂 `REGEX_MATCH_INPUT_MAX=4096`（contains 字面量不截斷），使殘餘多項式回溯成本有界、即便靜態分析漏放亦不凍結 matcher。新增 bypass pattern 拒絕、安全 pattern 不誤拒、輸入封頂三組回歸。（多項式 ReDoS 殘餘移交 #91 追蹤；完全消除需 re2 類線性引擎。）
- **長壽 worker thread 加例外防護，單一 I/O/handler 例外不再靜默殺死整條 thread（#79）**：(STA-1) UART reader `_loop` 的 RX handler 派發包 try/except——原本 `_handle_serial_rx` 首步 `wal.append` 在 ENOSPC/EROFS/fd 耗盡時拋 OSError 會殺死 reader（RX 永久停擺、session 卻仍顯示 READY）；另 `WalWriter.append` 寫入改 best-effort（失敗標 `loss_flag`+告警、不拋，讓 console fan-out 續行）。(STA-2) `DeviceWatcher._loop` 的 `poll_once`/`on_tick` 包 try/except，避免一次例外讓 hotplug 與週期 reconcile 永久停擺。(STA-3) event matcher `_run` 的 `_evaluate` 包 try/except，counter store I/O 失敗只丟該 item、不殺 matcher。(STA-6) reboot-recovery worker 的 `ensure_ready`/login 包 try/except，例外時續迴圈待逾時收尾、不讓 session 永卡 RECOVERING。新增 `tests/test_thread_survival.py`。（STA-7 SingletonLock liveness 邊界為 low，列為後續。）
- **WAL 輪替例外納入 append 失敗含住，rotation 失敗不再逃出殺 RX reader（#79 Codex 必修）**：上一條只把 `append` 的「開檔/寫入」包進 best-effort，但 `_rotate_if_needed()` 在 try 之外先執行；rotation path 的 `getsize`/`replace`/`open(dir)`/`fsync(dir)` 因 EIO/權限/fd 耗盡拋 OSError 時，例外仍會逃出 `append` → 上拋 `_handle_serial_rx` 殺死長壽 RX reader（含 console fan-out 一併中止）。改為 `_rotate_if_needed()` 自身 best-effort 含住 OSError：失敗則告警、續用既有（可能超大的）檔案、回傳 `rotation_failed` 旗標，`append` 將其標於 record（conditional key，常態 record 向後相容）且資料仍正常寫入。新增「rotation 失敗不殺 reader、仍落盤、標 rotation_failed」回歸。
- **`suspend_interactive`/`resume_interactive` 改為可重入，修正並發 agent 操作使 human 永久失去 raw ownership（#78）**：原本以單一 `_suspended_owner` 保存 owner，兩條 agent 路徑（`execute_command`／`file_push`/`pull`／`self_test`／interactive lease soft-preempt）重疊呼叫時，第二次 suspend 會把已保存的 `human:X` 覆寫成 `None`，resume 後 human 永久掉到 line-buffer/deferred（打字卡/掉字）。改以巢狀深度計數（`_suspend_depth`）：只有最外層 suspend 保存 owner、最外層 resume 才還原並 flush deferred；不平衡 resume 為 no-op；被 suspend 的 human console 斷線則重置深度。新增 `tests/test_suspend_resume_reentrant.py`。
- **systemd-system 模式可在 pipx 使用者安裝下實際啟動（#76）**：原 system unit 寫死 `User=serialwrap` dedicated account 且 `ExecStart=/usr/local/bin/serialwrapd`，但 pipx 只把 serialwrapd 裝到安裝者家目錄 venv（`~/.local/bin/serialwrapd`）、且 install 從未建立 `serialwrap` 帳號 → `setup --system` 起不來。改為 **run-as-user**：`render_system_unit(exec_start, run_user=...)` 參數化 `User=`，`setup_cmd` 以 `_resolve_run_user()`（`SUDO_USER`→`getpass.getuser()`）帶安裝者本人帳號、`_resolve_serialwrapd_path()` 解析其 pipx serialwrapd 絕對路徑組 ExecStart。保留「非 root + dialout」安全邊界，socket 仍於 `/run/serialwrap`（不受 WSLg `/run/user` 遮蔽、不依賴脆弱的 `user@<uid>`）。

### Added

- **跨平台序列埠抽象 `SerialPort` + Windows 原生序列埠與 TCP human console 支援（#84 PORT-1/PORT-2）**：核心 broker 邏輯（仲裁/狀態機/WAL）本就 OS 無關，但序列埠 I/O 原先在 `sw_core/uart_io.py` 直接綁 `termios` + `os.open` + `fcntl`（`_BAUD_MAP` 用 `termios.Bxxxx` 常數於 import 期求值），使該模組在 Windows（無 `termios`/`fcntl`）**連 import 都 `ModuleNotFoundError`**，整個 daemon 載入即失敗；且 repo 文件聲稱依賴 `pyserial` 但實際完全沒 import（pyproject 僅 `PyYAML`）。新增 `sw_core/serial_port.py` 把序列埠 I/O 收斂成單一 `SerialPort` 介面（`open`/`configure`/`read`/`write`/`close`/`set_baud`/`is_alive`/`fileno`）與兩個後端：`_PosixSerialPort`（維持現有 termios 行為，**Linux/WSL 生產路徑逐位元組等價**，`fileno()` 暴露可被 `select()` 多工的整數 fd）、`_PySerialPort`（pyserial，Windows；序列埠 handle 無法被 `select()` 故 `fileno()` 回 `None`，改走「阻塞讀取＋read timeout」路徑）；後端由 `open_serial_port` 依平台選擇，並可用 `SERIALWRAP_SERIAL_BACKEND`（`auto`/`posix`/`pyserial`）覆寫以利測試。`uart_io.py` 移除 top-level `import termios/fcntl` 與 `_BAUD_MAP`（PTY console 相關 termios/fcntl 改 lazy import），`_loop`/`send_bytes`/`snapshot`/`mirror_termios_from` 依 `_serial_fd`（POSIX 為真實 fd、Windows 為 None）分派：**POSIX 熱路徑（select/`os.read`/`self._write_all`）逐字不變**，Windows 走 pyserial 分支。（唯一刻意的 POSIX 行為微調：`mirror_termios_from` 鏡射失敗時的 fallback baud 由原本 raw 寫 `c_ispeed/c_ospeed`（不設 `CBAUD`）改為 `port.set_baud()` 走 `cfsetispeed/cfsetospeed`——後者同時設 `CBAUD`、在現代 glibc 上才能讓標準速率真正生效，屬修正而非回歸，僅影響 #55 flash 接手且鏡射拋例外的罕見分支。）**PORT-2（Windows human console）**：無 PTY 平台 `start()` 改開 `127.0.0.1` TCP listener ＋ console accept/pump thread，**TeraTerm（TCP/IP, Other）/PuTTY（Raw）**連入即一個 socket-backed `ConsoleClient`，沿用既有 console 狀態機（raw ownership、suspend/resume coexistence、RX fan-out），agent 下命令期間連線不中斷；`ConsoleClient` 增 `sock` 欄位、`_console_send` 依 sock/PTY 分派、斷線由 `recv b""` 偵測 drop，`console_endpoint()`/`attach_console()` 回傳端點。Linux PTY 路徑邏輯逐字不變（新行為一律 gate 在 `sock is not None`/`not _pty_available()`）。`#69` flash gate 原子性（`_write_lock ⊃ _state_lock`、授權綁內部能力而非可控 `source`）完全保留。`pyproject.toml` 新增 `pyserial>=3; sys_platform=='win32'` 依賴（修正「文件聲稱依賴卻未使用」）。新增 `tests/test_serial_port.py`（factory 後端選擇、device 名稱正規化、importability、POSIX PTY 往返、env-gated 真機 loopback 與 UARTBridge 端到端；並含 **`_serial`/`_serial_fd` 成對設定/清除不變式**回歸與 **Windows 雙執行緒（serial reader ↔ console thread ↔ flash gate）並發無死鎖**壓力回歸——後者守護 `_write_lock ⊃ _state_lock` 單向鎖序）。`UARTBridge` 補上鎖序/reader-thread 模型/`_serial` 配對不變式的 class docstring。**真機 gate 已通過**：Windows 對 CH340（COM8，TxRx 短接 loopback）實測 `import sw_core.uart_io` 成功、`UARTBridge` start/RX/TX/WAL/clean-stop 全過、`test_uart_flash_bridge.py` 既有契約測試（直接戳 `_serial_fd`/monkeypatch `_write_all`）於 Windows pytest 全過。**Copilot PR review 補強**：factory 對非 POSIX 強選 posix 後端回明確 `OSError`（不再回傳會在 `open()/configure()` 才 `NameError` 的物件）；`snapshot` 的 `vtty_alive` 在 TCP console 改以 listener 是否監聽判定（不再因 `host:port` 非檔案而恆 False、誤觸 `VTTY_STALE`）；`_console_send` 修 non-blocking socket partial-send 截斷（迴圈送完）；`SessionManager.attach_console` 對無 PTY（`client_id is None`）只回端點、不開 `human:None` lease 覆寫 bridge accept 時授予的 raw ownership。本變更涵蓋 **PORT-1（序列埠）與 PORT-2（Windows TCP human console）**；AF_UNIX 控制通道（PORT-4，含 `device release` 編排與 **Windows MCU flash 之 detach-COM 流程**，見 README）、`/proc`（PORT-5）、`/dev` 列舉（PORT-6）、WAL 目錄 fsync（PORT-7）、systemd/dialout（PORT-8）仍為 Linux-only，列為後續。
- 動態裝置 profile 持久化（#95）：`session pin`/`unpin` 手動釘選 + 偵測達 READY 後自動 sticky，根治 daemon 重啟後 profile 漂移；`session list` 新增 `profile_source` 欄位（pin/sticky/detected/fallback/yaml-target）。
- **`serialwrap setup` 在 WSL 上主動啟用 systemd（#76）**：新增 `ensure_wsl_systemd()`——偵測到 WSL 但 systemd 尚未啟用時，合併寫入 `/etc/wsl.conf` `[boot] systemd=true`（保留既有段落／鍵，經 staging + `sudo install`，不破壞性丟棄無法解析內容），並早退提示使用者於 Windows 端 `wsl --shutdown` 重啟後再跑 `setup --system`。非 WSL 或 systemd 已啟用 → no-op。新增 `tests/test_wsl_systemd.py` 與 system unit run-as-user 測試。


### Added

- **`serialwrap setup` / `doctor` 子命令接線（`feature/install-flow-systemd-pipx`，T12）**：新增 `sw_core/doctor_cmd.py`（`run_doctor` 對 Python 版本／PyYAML／`serialwrap`+`serialwrapd` 是否在 PATH／`dialout` 群組／systemd／監管模式／by-id 裝置／WSL systemd 做唯讀診斷，每項永不拋例外並附繁中修復提示；systemd／wsl_systemd／devices 為 advisory 不拉低整體 ok）；`sw_core/setup_cmd.py` 新增 `detect_legacy_install`（偵測舊版 `~/.paul_tools/serialwrap` 安裝並回報 minicom 符號連結／`/tmp/serialwrap/state.json` 殘留與退役指引，只指引不刪除）；`sw_core/cli.py` 註冊 `setup`（`--user`/`--system`/`--on-demand` 互斥目標模式、`--force`、`--with-sudo`）與 `doctor` 子命令並接上 `materialize_assets`＋`reconcile`（daemon/flash 偵測為 best-effort try/except 預設 False，不阻擋 setup；`FlashingBusy` → `FLASHING_BUSY` rc 2），同步重生 `README.md` `serialwrap-help` marker（R-16）。
- **修整 `reconcile` 對真實 `SystemEffects` 的相容性（T12 整合時發現）**：`reconcile` 回傳的 `ran` 欄位原直接讀 `fx.calls`（僅 `FakeEffects` 測試替身有此屬性），接上真實 `SystemEffects` 時會 `AttributeError`；改以 `getattr(fx, "calls", [])`，真實路徑回空 `ran`、`FakeEffects` 行為不變。
- **安裝流程重構為 pipx + systemd（進行中，`feature/install-flow-systemd-pipx`）**：新增 `pyproject.toml`（setuptools，console_scripts `serialwrap`/`serialwrapd`、宣告 `PyYAML`、`requires-python>=3.10`、資產 relocate 進 `sw_core/assets/` 並以 `importlib.resources` 取用）；新增 `serialwrap setup`/`doctor`/`service` 子命令；daemon 生命週期改以 systemd 服務為主（`systemd-user` 預設、`--system` 選項），無 systemd 平台退回現有 on-demand spawn 降級備援，並以 `config.yaml` 的 `supervision_mode` 為單一事實來源 gate 掉 auto-spawn 競態；路徑改 XDG（脫離 `/tmp`）並保留所有 `SERIALWRAP_*` 覆寫；minicom wrapper 改以 `command -v minicom` 解析；向後相容遷移既有 `~/.paul_tools` 安裝。設計見 `docs/superpowers/specs/2026-06-22-install-flow-systemd-pipx-design.md`，OpenSpec 變更 `openspec/changes/install-flow-systemd-pipx/`。
- 四份 agent 檔（`CLAUDE.md`/`AGENTS.md`/`GEMINI.md`/`.github/copilot-instructions.md`）新增「MCU flash 真機驗證手法（#55 `/dev/ttyMCU`）」段：throwaway daemon + FTDI-only sandbox `SERIALWRAP_BY_ID_DIR` 隔離跑法、DUT console GPIO BSL-invoke（長指令需逐行）、以及三個只有實機才現形的坑（idle 汙染／double-sync 吃 ACK／PTY 無 EOF 卡 FLASHING）。
- **MCU 韌體升級 flash 端點 `/dev/ttyMCU`（#55）**：daemon 持續 maintain tty（維持 real device 唯一 reader、無 two-reader race）下提供 byte-transparent flash 端點，外部 flasher（如 `ocp-mcu-upgrade -d /dev/ttyMCU`）原生走通燒錄。以非破壞性 **sync-probe** 自動認 MCU 線（偵測階段排除 `command_capable` console，避免燒到 DUT；多候選 ACK → 不自動挑，狀態經 `mcu status` 的 `last_detect` 呈現），不依賴會漂移的 `/dev/ttyUSBx`/by-id；FLASHING 期間封鎖 console / interactive 注入（`FLASHING_BUSY`），確保 SBL binary 不被汙染；可擴充 **pattern registry**（`sw_core/mcu_patterns.py`，預設 TI CC2674/CC2652 `55 55`→`00 cc`，非破壞不變式守於 `__post_init__`）；新增 `FlashEndpoint`（`sw_core/flash_endpoint.py`，常駐 PTY slave 設 raw 確保 byte-transparency、未 bridge 時一律沉默不主動寫入、偵測 client 寫入才進 flash、雙向 pump；清單查詢走 `mcu patterns`/`mcu status` 不經此 PTY——真機實證 idle 寫入會汙染 flasher sync）；`UARTBridge.flash_tx`（原樣 TX 跳過行處理）+ baud termios 鏡射；session `FLASHING` 狀態（不 detach，`cmd submit` 回 `FLASHING_BUSY`，結束自動恢復 console）；`mcu patterns` / `mcu status` RPC+CLI 與 MCP tool。全程 RAW WAL 留證。設計／計畫見 `docs/superpowers/specs/2026-06-17-mcu-fw-upgrade-flash-broker-design.md`、`docs/superpowers/plans/2026-06-17-mcu-fw-upgrade-flash-broker.md`。**真機 gate 已通過**：OCTOPUS/CC2674（FTDI as COM0）經 `/dev/ttyMCU` 完整實燒 `Return error code : 0x0`（APP+CCFG erase/write/CRC）、燒後 session 自動恢復 `ATTACHED`。真機過程另修三個只有實機現形的問題：idle 清單寫入汙染 flasher（改為端點一律沉默）、獨立 probe 吃掉 MCU sync ACK 的 double-sync（改用 flasher sync 並回放 ACK）、flasher 斷線因 PTY 無 EOF 卡 FLASHING（改用 holder-probe 偵測斷線收尾）。
- `device release` / `device attach`（RPC `device.release` / `device.attach`）：把單一 session 綁定的 UART 乾淨交給外部 flasher 並可手動收回（#54）；新增 `RELEASED` 狀態、`_spawn_attach` released guard、跨 daemon 重啟持久化、`self_test` 的 `external_holder`/`reclaimable` 標註與 `device attach` 安全 guard（`DEVICE_STILL_HELD`，`--force` 可略過）
- 新增 device release / handoff 設計文件 `docs/superpowers/specs/2026-06-15-device-release-handoff-design.md`、OpenSpec change（已封存於 `openspec/changes/archive/2026-06-16-device-release-handoff/`，含 proposal/design/specs/tasks）與實作計畫 `docs/superpowers/plans/2026-06-15-device-release-handoff.md`（#54：daemon 持續運作下把單一 device 交給外部 flasher、燒完手動收回的 surgical release 機制）
- 新增 `.github/workflows/tests.yml`：在 PR 上以 `python3 -m pytest -q tests/` 執行測試套件（修補 R-19：repo 有 `tests/` 但無 CI 執行測試）。
- **command_capable 判準與 `PROFILE_NOT_COMMAND_CAPABLE` 錯誤碼（#51）**：以 `command_capable = bool(profile.ready_probe.strip())` 判定 session 可否下命令，取代以 `platform == "passthrough"` 寫死；非 command-capable（無 ready_probe，含 passthrough / others-template 等僅 console 的 profile）在 `ATTACHED` 下 `cmd submit` 改回語意明確的 `PROFILE_NOT_COMMAND_CAPABLE`（附 hint），不再回易誤解的 `SESSION_NOT_READY`；`to_public_dict()` 新增 `command_capable` 欄位。
- **`self_test` 在最外層 result dict 暴露 `command_capable`（#51）**：所有分類分支（含 `SESSION_NOT_FOUND` 早退、`RELEASED`、`ATTACHED`/`READY`/`OK` 等）的最外層 result 都帶 `command_capable`，呼叫端不必鑽進巢狀 `"session"` dict；查無 session 時為 `False`。
- **新增 `uboot-template` profile（#51）**：`profiles/default.yaml` 增加 bootloader 導向的 command-capable profile（`platform: passthrough`、`prompt_regex` 匹配 `=>` / `u-boot>` / `CFE>`、`ready_probe: echo __READY__${nonce}`），讓停在 U-Boot prompt 的 session 能進 `READY` 並接受 line command；`ProfileTemplate` 比照 `SessionProfile` 新增 `command_capable` property。
- **追蹤 human 真實鍵入並新增 `human_active` 時間窗語意（#53）**：`UARTBridge` 新增 `last_human_input_at`（僅在 human-OWNER 的直接 raw 送出分支更新，deferred buffer／serial RX loop／agent 注入皆不更新）並由 `snapshot()` 暴露；`sw_core/constants.py` 新增 `HUMAN_ACTIVE_WINDOW_S = 60.0` 時間窗常數；`self_test` 結果在最外層新增 `human_active`（僅在 `human_attached` 且最後鍵入仍在時間窗內為 `True`），讓「人類已 attach 但長時間 idle」的 lease 不再被當成正在使用。`human_attached` 語意維持不變（#53 issue groundwork）。
- **閒置 human lease 可被 agent soft preempt（#53）**：`interactive_open` 在 READY 路徑遇到既有 human lease 但 `human_active=False` 時，改以 suspend + stash 將 human **降級**（console 不中斷、其鍵入進 deferred buffer，agent 關閉 lease 後還原並回放）取得控制權，回傳 `soft_preempted`；human 仍 active 或既有為 agent lease 維持 `SESSION_INTERACTIVE_BUSY`。死孤兒（console peer 已關）沿用既有 liveness 在 `self_test` 時 detach；活著但 idle 的 console 只降級、不自動 detach（清理交由 agent 主動 `recover`/`console-detach`）。解決孤兒 minicom 假性佔用 console 導致 co-work 卡住的問題。

### Changed

- **agent 檔改為單一事實來源 + symlink**：`AGENTS.md` / `GEMINI.md` / `.github/copilot-instructions.md` 改為指向 `CLAUDE.md` 的 symlink，往後只維護 `CLAUDE.md`；原 `.github/copilot-instructions.md` 專屬的「實際命令／高層架構／關鍵慣例／測試與除錯重點」併入 `CLAUDE.md`（操作事實對齊現行 pipx + systemd + XDG 流程）。policy_check R-13（`is_file()`）/ R-14（`read_text()` 找 `policy_version`）跟隨 symlink 解析至 `CLAUDE.md`，仍合規 v1.0.5。
- agent skill 整併為 repo 內唯一權威來源 `skills/serialwrap/SKILL.md`（CLI-first，改名 `serialwrap-mcp` → `serialwrap`），`install.sh` symlink 到 `~/.agents/skills/`；移除 root `skills.md`。(#59)
- 移除 `Dockerfile` 對已退役 `serialwrap-mcp` 的 `chmod +x`（該檔已隨 MCP 退役刪除，否則 `docker build` 及 `tools/docker/remote_smoke.sh` remote smoke 會因檔案不存在而失敗）。(#59)
- 文件與現行架構對齊：刪除 `sills.md` 轉址 stub；`docs/serialwrap-spec.md` 降級為概覽並指向 `openspec/specs/*`；`docs/plan.md`/`docs/todos.md` 標為歷史快照；`README.md` 狀態機補 `RELEASED`(#54)/`FLASHING`(#55)；`skills.md` 加 #59 cross-ref 與過時標記。
- 升級 policy conventions v1.0.4 → v1.0.5（pin 重釘到 `484f963a…`）：`.paul-project.yml`、四份 agent 檔（marker/policy_version/install·pinned SHA）、`.github/workflows/policy-check.yml`（uses/policy_engine_ref/policy_version）一併同步。新增 R-22 doc_reference 於本地與 CI 生效。
- **command_capable 改以 ready_probe 為準（#51）**：`_attach_by_id` / `_attach_by_id_dynamic` / `_probe_existing_bridge` 不再以 `platform == "passthrough"` 寫死 `ok=False`，改以 `profile.command_capable` 判定——有設 `ready_probe` 的 target（含 passthrough）能走正常 probe 進 `READY`，無 `ready_probe` 者維持 `ATTACHED`。

- **同步 policy 1.0.1**：`policy_version` 1.0.0 → 1.0.1（`.paul-project.yml` + 四份 agent 檔 + `managed-by@v1.0.1` + agent 檔內 engine pinned SHA），caller `policy-check` workflow 的 `uses:` 與 `policy_engine_ref` 重新雙重釘選至 `hamanpaul/paulsha-conventions@4ff59b6c35a46a87af3c3e641975743ee8fa0858`（含 R-17 / R-18）；agent 檔追加 R-17 / R-18 與語言規範說明
- `tools/minicom_router.sh` 的 broker minicom 自動 transcript **預設維持 minicom 內建 `-C`**（乾淨序列 log）；新增 `MINICOM_CAPTURE_MODE=script|minicom|off` 控制模式，`script` 為顯式 opt-in 的完整終端 transcript。（修正先前一度把預設改為 `script` 導致 `mini_*.log` 夾帶 minicom UI ANSI 的回歸；查證「`-C` native crash」無實證。）
- **採用 policy 1.0.4**：`policy_version` 1.0.1 → 1.0.4（`.paul-project.yml` + 四份 agent 檔 + workflow `uses:`/`policy_engine_ref` 重釘至 `hamanpaul/paulsha-conventions@v1.0.4`，SHA `77a3e83`）；`.paul-project.yml` 宣告 `tier: shareable`。
- **強化 CLI help（`sw_core/cli.py`）**：為全部命令群組（`daemon`/`device`/`session`/`alias`/`cmd`/`stream`/`log`/`file`/`wal`/`event`）補上 `help=` 摘要與 `description=`，並為每個子命令（含先前看不到的 `recover`/`self-test`/`release`/`attach` 等）補繁中 `help=`；子命令選單 `metavar` 由冗長的 `{...}` 改為 `<group>`／`<command>`，`event` 既有英文 help 一併改為繁中；同步重生 `README.md` `## Usage` 的 `serialwrap-help` marker 區段（R-16）。純說明文字調整，不影響任何指令行為與參數。

### Removed

- 退役 vestigial MCP 層：刪除 `sw_mcp/`（含 server.py）與 `serialwrap-mcp` shim，並移除/改寫 4 個 MCP-coupled 測試（event/remote/bootloader 改走 CLI/RPC 路徑覆蓋）。(#59)

### Fixed

- **bulk 傳檔不再凍結共用 daemon 的所有 RPC（#52）**：`file.push`/`file.pull` 過去在單執行緒 asyncio event loop 內**同步**執行整段 UART base64 分段傳輸（含阻塞式 `wait_for_regex_from` 輪詢），傳輸期間 `JsonRpcUnixServer` 無法服務任何其他連線，導致所有 COM 的 `cmd submit`／`session *`／`file *`／RPC-mediated interactive console 全部凍結（真機實測：一次 `health.ping` 被卡 **19.8s**＝整段傳輸時間）；reporter 當初量到「控制面 0.045s」是閒置時量的。修法（B-lite）：`JsonRpcUnixServer` 新增 `blocking_methods` 參數，`serialwrapd` 以 `BLOCKING_RPC_METHODS = {"file.push", "file.pull"}` 把這兩個長阻塞 handler 丟到 executor 執行（`loop.run_in_executor`），event loop 於傳輸期間維持可服務其他 RPC；CLI 介面與同步語意完全不變。**真機驗證**：傳輸進行中 40 次 `health.ping` 全部 **0–1ms**（修前 19.8s）；資料面 raw console（走 `_loop` 執行緒、繞過 RPC）本就不受影響（傳輸期間最差 gap 86ms）。已知限制：同一 session 並發兩個傳輸在罕見情況可能各自回 `CHECKSUM_MISMATCH`（已偵測、非靜默損壞），列為後續強化。
- **#69 開機窗自動重探**：daemon 針對 `ATTACHED/PROMPT_UNAVAILABLE` 與 `DETACHED/*_PROMPT_TIMEOUT` 等可復原非 READY session，於 RX 閒置後以有界 backoff 自動重跑既有 readiness probe；公開 `reprobe_attempts` / `next_reprobe_at` / `reprobe_exhausted`，並讓 `minicom_router.sh` 在 DUT 開機窗提示自動重探與手動 `session recover` 路徑。
- **#69 對抗式審查（codex adversarial-review）修正**：(1) `UARTBridge.send_bytes` 於 `_flash_mode` 期間丟棄非 `flash` 來源寫入，堵住 reconcile/probe 在 FLASHING 競態下寫 bytes 汙染 SBL 串流的真正 choke point；auto worker 寫 probe 前在 lock 內再驗證狀態（Finding 1）。(2) 新增 per-session probe 互斥鎖，auto 自動重探與 manual `session attach`/`session recover` 不再並發 probe 同一 bridge（Finding 2）。(3) ATTACHED readiness probe 改背景 worker 執行（`reconcile_readiness` 不再同步阻塞 DeviceWatcher tick／延誤裝置偵測；新增 `join_reprobe_workers()`，Finding 3）。(4) 手動 `session recover` 視為顯式介入，先重置 reprobe 上限/進度（re-arm），避免 exhausted 的 ATTACHED session 在手動 recover 仍失敗後永遠被 reconcile 跳過（Finding 4）。(5) 失敗重探的 backoff 改以 probe「完成時間」計算 `next_reprobe_at`（而非開始時間），避免慢速/靜默開機下 probe 阻塞超過 backoff 間隔時 `next_reprobe_at` 落在過去、下一 tick 立刻重探、過早 `reprobe_exhausted`（Finding round6）。
- **FLASHING 狀態完整性硬化（#69 對抗式審查 r2–r5，含既有 gap）**：(a) `send_bytes` flash gate 與 `set_flash_mode` 共用 `_write_lock`（鎖序 `_write_lock ⊃ _state_lock`），使「檢查 flash_mode → 寫入」原子化，杜絕 flash 開啟插進空隙；flash 寫入授權改用內部能力 `_allow_during_flash`（僅 `flash_tx`），不再綁可偽造的 `source` 字串。(b) `exit_flashing` 不論 state 一律 `set_flash_mode(False)`（防禦縱深），並為 `_probe_existing_bridge`/`_transition_to_attached`/reconcile reprobe except／reboot-recovery 迴圈加 FLASHING/RELEASED guard，杜絕競態路徑把 FLASHING 打回 ATTACHED 導致 bridge 永久卡 flash 模式。(c) `clear_session` / `release_device` / `bind_session` / `recover --force` 在 FLASHING 期間一律回 `FLASHING_BUSY`、不 detach bridge，避免並發管理操作切斷進行中的 MCU 燒錄 transport（既有 gap，比照 cmd submit 既有 FLASHING_BUSY 守法）。
- 修正 broker minicom 正常或非 0 結束時可能因 shell 被 `exec` 取代而跳過 `session console-detach` 的 lifecycle cleanup 風險。
- **device handoff（#54）C1**：修正飛行中的 attach 在 `bridge.start()`+probe 窗口期間遇到 `release_device` 時，會在最終 commit 把 `RELEASED` 覆寫成 `READY`/`ATTACHED` 並重開燒錄中裝置 raw FD 的 race；`_attach_by_id` 與 `_attach_by_id_dynamic` 兩段防護：設 `ATTACHING` 前 RELEASED 早退（常見情形不開 FD），最終 commit 前加 RELEASED backstop（關掉剛開的 FD、保留 `RELEASED` 不打回 `DETACHED`）。
- **device handoff（#54）C2**：`attach_session` / `recover_session` 對 RELEASED session 改為比照 `clear_session` 早退（回 `released=True` + `recommended_action: device_attach`），不再把 session 打成 wedged-`ATTACHING`；同時避免下一次 `_save_state` 因 `state != "RELEASED"` 把 released map 寫空，確保重啟後 RELEASED 保護不失、bootstrap 不搶回裝置。
- **device handoff（#54）I1**：`bind_session` 對 RELEASED session 重綁新 by_id 時，先把舊 by_id 移出 `_released_by_ids` 並清 provenance（`released_by`/`released_at`/`released_reason`），避免舊 by_id 永久殘留集合。
- **device handoff（#54）I2**：`self_test` 的 RELEASED 早退分支改為在 `self._lock` 內擷取 `real_path`/provenance/`to_public_dict()`，出 lock 後才呼叫 `_probe_external_holder`（掃整個 /proc），避免持 lock 期間阻塞所有 RPC。
- **device handoff（#54）PR review 修正**：`device.attach` 對「已 attached 且非 RELEASED」的 session 改為冪等回覆 `already_attached`，不再誤設 `ATTACHING` 導致 `_attach_by_id` 早退而卡死；`_probe_external_holder` 加上 device number（`st_rdev`）比對，外部即使以 `/dev/serial/by-id/...` 等 symlink 開啟裝置也能偵測到，避免 `device.attach` 誤判可收回而重回 two-reader race；`to_public_dict` 補 `released_reason`。

### Security

- 配合 `tier: shareable` 的 R-21（已對公開廠商/OS 名減敏），清除 tracked 內容中的個人家目錄絕對路徑（docs/skills 改 `~/`、func-test 改 `/tmp/` 以維持可攜）與雇主裝置型號（改用公開的 `Broadcom CFE 平台` 通稱）；停止追蹤 ctags 索引檔（含絕對路徑）並加入 `.gitignore`。
- 將 `profiles/brcm.env`（含 `BRCM_USER` / `BRCM_PASS`）改為 `profiles/brcm.env.example` 範本並停止追蹤；`.gitignore` 新增 `profiles/*.env`，避免本機憑證 profile 被提交。實際憑證由使用者複製範本後在本機填入（`profiles/default.yaml` 的 brcm-template 仍以 `env_file: brcm.env` 載入）。

## [0.1.0] - 2026-05-15

### Added

- 導入 [paulsha-conventions](https://github.com/hamanpaul/paulsha-conventions) v1.0.0 治理基線（`.paul-project.yml`、`policy_version: 1.0.0`）
- 新增 `VERSION` 檔案並將正式 release 版本更新為 `0.1.0`
- 新增 `CLAUDE.md` / `AGENTS.md` / `GEMINI.md`（AI agent policy checklist）
- 新增 `.github/pull_request_template.md`（含 R-11 policy checklist）
- 新增 `.github/workflows/policy-check.yml`（PR 自動 policy 驗證）
- README.md 補充 `## Install`、`## Usage`、`## Version` 段落與 CLI help marker
- `sw_core/config.py`：`ProfileTemplate` 與 `SessionProfile` 均新增 `bootloader_prompts: tuple[str, ...]`（預設 `()`，immutable）；loader 從 YAML list 解析時只保留 `str` 元素，並傳播至 session profile
- `sw_core/constants.py`：新增 `MAX_RECOVERY_LEASE_S = 120.0` 與 `BOOTLOADER_RX_TAIL_BYTES = 512`（為 Issue #44 bootloader recovery 所需）
- `profiles/default.yaml`：`brcm-template` 加入 `bootloader_prompts`（CFE、U-Boot、BCM 系列 prompt pattern）
- `sw_core/session_manager.py`：新增模組層級 helper `_matches_any_bootloader_prompt`，以 RX tail 最後一個非空行比對 profile bootloader_prompts regex list（Issue #44 Phase B）
- `sw_core/session_manager.py`：`session.self_test` ATTACHED 路徑在 passthrough / LOGIN_REQUIRED / REBOOTING 之後、ATTACHED_NOT_READY 之前，新增 BOOTLOADER classification；命中時回傳 `matched_prompt`、`rx_tail`、`recommended_action: recover_interactive`
- `sw_core/session_manager.py`：`InteractiveLease` 新增 `recovery_mode: bool = False` 與 `suspended_human: bool = False` schema 欄位（Phase B 基礎，後續 interactive_open allow_attached/stash 使用）
- `sw_core/session_manager.py`：`SessionRuntime` 新增 `_stashed_human_lease: InteractiveLease | None = None`（Phase B 基礎，不透出 RPC）
- `sw_core/session_manager.py`：`_lease_context()` 新增 `recovery_mode` 欄位（所有 self_test 分類結果均含此欄位）
- `sw_core/session_manager.py`：`interactive_open(allow_attached=True)` 支援 ATTACHED 狀態下通過 bootloader prompt 比對後開啟 recovery lease；human lease 自動暫停（stash），close 時恢復
- `sw_core/session_manager.py`：recovery lease timeout 受 `MAX_RECOVERY_LEASE_S`（120s）clamp
- `sw_core/session_manager.py`：`interactive_open` / `interactive_status` 回傳 `recovery_mode` 欄位
- `sw_core/session_manager.py`：`_PostCloseAction` 機制保證 `bridge.resume_interactive()` 在 `_lock` 外執行
- `sw_core/session_manager.py`：`_detach_session_locked` 清除 `_stashed_human_lease`
- `sw_core/session_manager.py`：`_refresh_interactive_locked` 自動清除 expired 非 human lease，並透過 lock 外 post-close action 恢復 human deferred input
- `sw_core/service.py`：RPC `session.interactive_open` 透傳 `allow_attached` 參數
- `sw_core/cli.py`：`session interactive-open` 新增 `--allow-attached` 選項
- `sw_mcp/server.py`：`serialwrap_open_interactive` 工具 schema 新增 `allow_attached: boolean`
- `tests/test_bootloader_recovery.py`：新增 56 個 TDD 測試，涵蓋 recovery lease 完整生命週期（開啟、stash/restore、逾時 clamp、send、status recovery_mode、expired 清理、BUSY early-return post-close、detach 清除 stash、RPC/CLI/MCP 透傳）
- 新增 `docs/superpowers/specs/2026-05-15-release-repo-hygiene-design.md` 與本實作計畫，記錄 repo hygiene release 流程。

### Changed

- `.github/copilot-instructions.md` 前置 paulsha-conventions marker 與 policy_version
- `.gitignore` 新增 `test/reports/` 與常見本機測試、報告、log、coverage 產物規則。
- `.github/pull_request_template.md` 與 `docs/releases/v0.1.0.md` 補充 release PR 階段 label-aware policy check 與 post-tag plain policy check 的驗證時機。

### Removed

- 從目前 tracked tree 移除 `test/reports/` 測試報告；不重寫既有 git history。

### Fixed

- `sw_core/session_manager.py`：動態 auto-detect session 現在會從 `ProfileTemplate` 傳播 `bootloader_prompts`，避免未宣告 targets 的 template session 無法進入 BOOTLOADER recovery

### Security

- 掃描 tracked paths 與 tracked content，確認未發現需移除的非例外機敏資料；`profiles/brcm.env` 屬 console login profile 例外。

### Notes

- Phase A 為治理/文件/CI scaffolding，不含 Issue #44 recovery 功能
- Release PR 必須標記 `release:0.1.0`，讓 R-07 在 tag `v0.1.0` 建立前跳過
- policy_check engine pinned to `ff1a031172ec24fc155699f9f3ce5bdea24d9e24`
