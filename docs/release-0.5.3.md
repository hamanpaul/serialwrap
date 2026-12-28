# serialwrap 0.5.3 完整發布說明

發布頁只放摘要；這裡是完整的數據、相容性、升級注意、已知限制與驗證範圍。逐項變更見 [CHANGELOG.md](../CHANGELOG.md)。

[English](#english)

## 繁體中文

0.5.3 的 daemon 與 CLI 執行檔縮小到十分之一以下，閒置時每秒喚醒次數減少 58～120 倍，session 就緒時 daemon 的匿名記憶體約為原本的三成到五成；也有項目沒有變快，完整數字見下表。Windows 上的一個 COM 現在可以用一行命令暫時分享給 WSL／Linux 上的人，結束就撤銷。改 profile 不必重啟 daemon，`device release` 之後開著的 minicom 也不會失效。這一版另外修正兩個帳密問題：YAML 設定的帳密可能被送到別塊板子，以及 WAL 可被同機其他帳號讀取。**升級前請先看「升級時要注意的事」。**

**效能改進（以 0.5.2 正式版為基準）**

| 項目 | 0.5.2 | 0.5.3 | 改善幅度 |
|---|---:|---:|---:|
| **體積** |  |  |  |
| Linux `serialwrapd` | 50.68 MB | 4.98 MB | 10.1× |
| Linux `serialwrap`（CLI） | 36.11 MB | 3.53 MB | 10.2× |
| Windows `serialwrapd.exe` | 50.69 MB | 4.69 MB | 10.8× |
| Windows `serialwrap.exe`（CLI） | 36.23 MB | 3.31 MB | 10.9× |
| Linux 安裝包，解開後 | 130.40 MB | 17.72 MB | 7.36× |
| Linux 安裝包 `.tar.gz` | 38.71 MB | 7.43 MB | 5.20× |
| Linux 安裝包 `.tar.xz`（0.5.3 新增；對 0.5.2 的 `.tar.gz`，格式不同） | 38.71 MB | 4.53 MB | 8.53× |
| Windows 安裝包，解開後 | 201.81 MB | 44.85 MB | 4.49× |
| Windows 安裝包 zip | 57.14 MB | 21.82 MB | 2.61× |
| **記憶體（匿名／RSS）** |  |  |  |
| 0 個 session | 1,014／8,284 KB | 740／6,424 KB | 1.37×／1.28× |
| 1 個 session 就緒 | 2,608／11,122 KB | 1,258／7,260 KB | 2.07×／1.53× |
| 4 個 session 就緒 | 7,408／15,990 KB | 2,352／8,338 KB | 3.14×／1.91× |
| 8 個 session 就緒 | 13,084／21,280 KB | 3,868／9,796 KB | 3.38×／2.17× |
| 執行 1,000 筆命令後 | 7,062／15,750 KB | 2,436／8,456 KB | 2.89×／1.86× |
| 5 份背景擷取後 | 30,910／39,596 KB | 2,624／8,646 KB | 11.7×／4.57× |
| 重新啟動時的 RSS 峰值 | 40,168 KB | 7,318 KB | 5.48× |
| 單次 `wal.range` 的峰值記憶體增量 | 63,186 KB | 268 KB | 235× |
| **接收與命令** |  |  |  |
| 接收 CPU，115200 baud | 4,859 ms/MB | 1,366 ms/MB | 3.55× |
| 接收 CPU，開機靜默期 | 12,875 ms/MB | 1,402 ms/MB | 9.18× |
| 接收 CPU，全速 | 58.2 ms/MB | 53.0 ms/MB | 1.09× |
| 大輸出命令 CPU | 93.9 ms/MB | 97.9 ms/MB | 0.95× |
| 16 KB 輸出命令 CPU | 7.24 ms/筆 | 6.37 ms/筆 | 1.13× |
| 混合負載 CPU（2 個 session、1 個 console） | 590 ms/分 | 106 ms/分 | 5.57× |
| 命令額外延遲（扣除靜置等待） | 0.706 ms | 0.671 ms | 1.05× |
| 命令總時間 | 57.3 ms | 56.9 ms | 1.00× |
| console 回顯延遲 | 0.719 ms | 0.726 ms | 0.99× |
| **閒置** |  |  |  |
| 閒置 CPU，0／1／4／8 個 session | 226／307†／486／743 ms/60 秒 | 9.00／12.5／13.0／23.3 ms/60 秒 | 25.0×／24.6×／37.2×／31.9× |
| 每秒喚醒次數，0／1／4／8 個 session | 155／185／276／397 次 | 1.28／1.87／3.67／6.75 次 | 120×／98.7×／75.0×／58.8× |
| **啟動與查詢** |  |  |  |
| 啟動到就緒，1／4／8 個 session | 18.5／31.0／80.7† ms | 18.2／21.8／29.3 ms | 1.01×／1.42×／2.75× |
| `session list` 的 RPC，1／8 個 session | 1.64／12.7 ms | 0.230／0.743 ms | 7.12×／17.0× |
| `health.status` 的 RPC，8 個 session | 24.0 ms | 3.28 ms | 7.30× |
| RPC ping | 119 µs | 103 µs | 1.15× |
| **管理命令** |  |  |  |
| `daemon status`，1／8 個 session | 5.05／24.9 ms | 2.68／3.48 ms | 1.88×／7.16× |
| `daemon start` | 204 ms | 39.1 ms | 5.22× |
| `doctor` | 108 ms | 26.8 ms | 4.01× |
| `setup`，以安裝包再安裝一次 | 492 ms | 168 ms | 2.92× |
| `setup`，由已安裝的入口重跑 | 3.01 ms | 3.10 ms | 0.96× |
| **WAL（約 64 MiB）** |  |  |  |
| daemon 啟動 | 507 ms | 57.1 ms | 8.87× |
| 查最新 50 筆 | 475 ms | 0.792 ms | 600× |
| 查檔尾附近的範圍 | 551 ms | 0.507 ms | 1,086× |

- 量測條件：AMD Ryzen 9 9900X（24 執行緒）、WSL2 上的 Ubuntu 24.04、核心 6.18；量測期間主機沒有其他重工作。兩版交錯各跑 4 輪，表中是中位數，倍數無條件捨去。量測的執行檔與發布版的產品程式碼相同，只差版號；板子以模擬裝置代替。Windows 只比較體積，沒有量效能與記憶體。
- 閒置兩列是 60 秒窗口，短於原訂的連續 25 分鐘，僅供參考。† 表示 0.5.2 各輪之間差距超過 10%，倍數只供參考：8 個 session 的啟動時間，0.5.2 各輪為 65～89 ms，0.5.3 為 28～30 ms。
- 0.5.3 原訂目標是體積與記憶體改善 10 倍、效率改善 100 倍。達到的有：Linux 與 Windows 的 daemon、CLI 執行檔體積、5 份背景擷取後的匿名記憶體、單次 `wal.range` 的記憶體增量、兩種 WAL 查詢，以及 0 個 session 時的閒置喚醒次數。**其餘項目都沒有達到原訂目標。** 命令總時間、console 回顯、1 個 session 的啟動時間與已安裝入口的 `setup` 幾乎沒有變化；大輸出命令的 CPU 多約 4%。

**新功能：分享一條 UART（issue 414）**

- Windows 端執行 `serialwrap share COM5 --profile prpl-template`，就會得到一組一次性連線碼，以及給自己看畫面的本機 `telnet://127.0.0.1` 入口。只會開啟所選的 COM，分享最長八小時。不加 `--profile` 時，對方只能看連線狀態、不能下命令。
- WSL／Linux 端執行 `serialwrap connect '<連線碼>'`，就能用 `--bench share-<代號>` 查狀態、下命令。主機有其他使用者時請改用 `serialwrap connect --code-stdin`，連線碼不會出現在行程參數。
- Windows 沒有安裝 serialwrap 也能分享：從 Release 頁面複製一行 PowerShell 即可。下載的檔案先核對 SHA-256，不符就不執行。
- 按 Ctrl+C、執行 `serialwrap share stop` 或到期時，先撤銷授權再釋放 COM。視窗被關掉或電腦重開機後，再執行一次 `share stop` 就會清理殘留。接收紀錄可選擇保留或丟棄。
- 分享途中換了板子，無法證明是同一塊就停止分享。COM 被別的程式占用時，能證明是誰才會顯示程式名稱與 pid。
- 受邀者能做什麼與安全須知見 `docs/share.md`；尚未驗證的部分見本節最後。

**其他新功能（Rust daemon）**

- `serialwrap daemon reload`：改完 profile YAML 不必重啟 daemon，既有連線不中斷。任何一個檔有誤就全部保留舊設定。各 session 在下一次 `session clear` 或重新 attach 時套用（issue 182）。
- 序列埠卡死與恢復時可以觸發事件通知，同一次卡死只通知一次。Linux 另有 `serialwrap device usb-reset --selector <COM>`，由你明確下令重置 USB；daemon 不會自行重置（issue 233）。
- Windows 的 TCP console 可以依裝置固定 port（`windows.console_ports`），Tera Term 不必每次改設定（issue 280）。
- Windows 可以依 USB 識別排除裝置（`windows.exclude_usb`），換 COM 號後仍有效（issue 322）。
- daemon 有自己的記錄檔 `serialwrapd.log`，記下啟停、session 狀態變化與原因，不含帳密、命令內容與 UART 資料。詳細程度由 `SERIALWRAP_LOG_LEVEL` 決定（issue 171）。
- daemon 停不下來時，`daemon stop`、`service stop` 會說明行程卡在哪裡與復原步驟（issue 228）。

**帳密與命令安全的修正（Rust daemon）**

- YAML `targets` 指定的板子離線時，插入別塊板不再占走它的 COM，也不再用它的帳密登入別塊板（issue 412、420）。
- WAL 與 mirror 檔改成只有擁有者可讀。WAL 可能含有人在登入提示輸入的密碼（issue 444）。
- 取消執行中的命令後，期限到時照常送出中斷鍵，下一筆命令不再被送進還在跑的程式（issue 418）。
- `cmd submit --mode interactive` 不再搶走別人正在使用的操作權（issue 419）。
- 人的命令輸出裡有一行像 prompt 時，排隊中的 agent 命令不再因此立即插入（issue 415）。

**連線與登入的修正（Rust daemon）**

- 板子停在 U-Boot、CFE 等 bootloader 時不再誤判為 `READY`，也不送帳密。session 停在 `ATTACHED`，原因為 `BOOTLOADER_STUCK`（issue 326）。
- 送出 `reboot` 後，可以用 `session interactive-open --allow-attached` 取得並保有操作權，用來中斷 autoboot（issue 325）。
- Linux 上執行 `device release` 再 `device attach`，開著的 minicom 繼續可用。daemon 重啟時，`serialwrap-minicom` 會自動接上新的路徑，預設最多等 60 秒（issue 329）。
- 開埠途中拔插或改綁裝置，session 不再卡在 `RECOVERING` 或停在沒接上的狀態（issue 384）。
- 自動重探途中執行 `session recover` 或 `session attach`，不再一直等不到回覆。
- `session clear` 不會再解除剛完成的 `device release`。`device attach` 存檔失敗時，也不會留下半釋出的狀態。
- 某個 session 沒有回應時，`session list` 仍會列出它並標示 `stale: true`，不再少一列。

**傳檔、console 與其他修正（Rust daemon）**

- `file pull` 只要持續收到資料就繼續等，不再固定約 30 秒就放棄；沒有指定 `--timeout` 時，CLI 也會等 daemon 回覆，最多 630 秒（issue 441）。
- `file push`／`file pull` 改看命令自己印出的結果。prompt 或 log 造成的誤判減少，讀不到可信的 checksum 時不會回報成功。
- 失聯的 console 被清理時，已收下的按鍵會照常處理；送不出去的會留下警告與 WAL 記錄（issue 416）。
- `session console-attach` 不再回報成功卻給出沒有反應的 console。
- Windows 的 com0com console 不會因為對端沒開而消失；埠出錯時會自動重開（issue 393）。
- Windows 的 WAL 目錄沒有寫入權限時，daemon 啟動時就會顯示不健康，不必等到第一筆寫入失敗。
- `session log-start` 不再偶爾漏記命令剛完成後的輸出。
- daemon 剛啟動就結束時，`daemon start` 會回報失敗；session 多時，`doctor` 不再誤報連不上 daemon。

**相容性與行為變更**

- 執行期行為的變更只適用 Rust daemon，Python 0.4.x 不變。例外：隨附 profile 補了 bootloader prompt，Python 讀同一份 profile，也會多認這幾種。完整登記見 `contracts/behavior_changes.yaml` 的 BC-34～BC-52、SC-40～SC-44。
- **YAML target**：指定真實裝置的 target 離線時不再由新板接手。要換板請用 `serialwrap session bind`。
- **排隊中的命令**：session 離開 `READY` 時，還沒開始的命令以 `FLUSHED_BY_RECOVERY` 結束；進入燒錄時以 `FLASHING_BUSY` 結束。請在恢復後自行重送。
- **interactive 命令**：操作權被占用時改回 `SESSION_INTERACTIVE_BUSY`，不再直接取代。
- **人與 agent 輪流**：人的命令結束後，排隊的 agent 命令會多等一小段靜置時間（115200 baud 約 0.06 秒）；持續印 log 時約 0.5 秒。
- **操作 bootloader**：以 `=> `、`U-Boot> `、`CFE> ` 當命令 prompt 的 profile 會停在 `ATTACHED`。請改用 `uboot-template`，或自行設定 `bootloader_prompts`。
- **`device release` 的回應**：有保留 console 時多一個 `retained_consoles`，`closed_consoles` 只算真的關掉的。釋出期間在保留的 console 打的字會丟棄，不會補送。
- **傳檔失敗的時機**：板子沒有印出該步驟的結果時，會等到期限才回 `TRANSFER_TIMEOUT` 或 `MOVE_TIMEOUT`，不再看到 prompt 就回失敗。
- **`session list` 與 WAL 查詢**：沒有回應的 session 多 `stale`、`stale_reason`；`log.tail_raw`、`log.tail_text` 帶 `from_seq` 時多 `available_from_seq`、`rotated_out`。
- **console 關閉的偵測**：minicom、picocom、screen、tio 不受影響；多執行緒的終端程式關閉後，最長可能約 60 秒才被發現。

**升級時要注意的事**

- **評估是否更換板子的密碼**（issue 412、420）：如果你在 YAML 設了帳密，又曾在該板離線時插過別塊板，帳密可能已送到那塊板上。0.5.2 以前與 Python 0.4.x 都有這個問題。
- **檢查舊的 COM 占用**（issue 420）：升級後若啟動記錄出現 WARNING，指出 COM 的現用裝置與 YAML 不同，請確認是不是你自己改綁的。不是的話，執行 WARNING 裡的 `serialwrap session bind` 命令改回；回 `DEVICE_ALREADY_BOUND` 時的處理方式見 CHANGELOG 的逐項變更。
- **WAL 權限**（issue 444）：其他帳號不能再直接讀 WAL，需要時由擁有者執行 `serialwrap wal export`。現行檔在 daemon 開檔時自動收緊，升級前的歸檔檔不會改，請自行收緊或刪除。升級後不要在 daemon 寫入第一筆之前就執行 `wal reset`，否則現行檔會以原權限歸檔。
- **WAL 合併窗口**（只在 Linux）：沒有人看、也沒有工作在等輸出時，16 ms 內連續到達的小段會合併成一筆。內容與先後不變，但 daemon 被強制終止時，最多比以前多遺失 20 ms 內的輸出。
- **新的落地檔**：背景命令的擷取內容與超過 1,024 bytes 的命令輸出改放磁碟，在 `<state_dir>/spool/`；另設 WAL 目錄時在 `<wal_dir>/spool/`。請預留空間。只有擁有者可讀，daemon 正常停止時刪除。
- **新的記錄檔**：`<state_dir>/serialwrapd.log`，超過 4 MiB 時輪替，只留一份舊檔。
- **主機的 Python**：Linux 安裝包不再內附 Python 直譯器複本，改用主機的 `/usr/bin/python3.12`。0.5.2 安裝時就需要它，這一版起請不要在安裝後移除。
- **選用的相依**：Linux 另提供較小的 `.tar.xz`，主機有 `xz` 時 `install.sh` 會優先下載，沒有就用 `.tar.gz`。分享功能需要 cloudflared，安裝包不含；免安裝腳本會下載固定版本並核對，已安裝的使用者請照 `docs/share.md` 先放好。
- **退回 0.5.2**：0.5.2 不接受新的 `session_event` 規則，請先移除。daemon 若曾被強制終止，留下的落地檔也不會由 0.5.2 清掉。

**已知限制**

- 人的命令輸出中，像 prompt 的那一行之後停頓較久，或輸出連續較久時，agent 命令仍可能提早送出（issue 415）。
- `file pull` 接收超過 600 秒會失敗；在 115200 baud 與預設設定下約是 5 MiB 以上（issue 441）。
- 板子的 log 剛好切斷 checksum 時，傳檔會回 `CHECKSUM_VERIFY_FAILED`，請重試。
- prompt 只有 `# `、開機又沒有 kernel 訊息與登入提示的板子，離開 bootloader 後要手動執行 `session recover`。重啟 daemon 或重新開埠後的第一次探測，仍會對 bootloader 送一個空行（issue 326）。
- 板子已接上之後才出現 YAML 指定的裝置名稱時，不會在線上換 COM，要拔插或重啟 daemon（issue 420）。
- 板子由別的 session 釋出時，請在原 session 執行 `device attach`；接到別的 session 後，原 session 仍停在 `RELEASED`。
- `device usb-reset` 最後一次核對到寫入之間（毫秒級）若剛好換板，無法偵測（issue 233）。
- WSL2 的 USB/IP 異常造成的行程卡死，仍無法由 serialwrap 根治（issue 228）。
- 分享：同一個 USB 孔換上同型號、沒有序號的板子，或使用讀不出 USB 身分的埠時，分不出是否換了板。換板前請先停止分享（issue 414）。

**這一版的驗證範圍**

- 自動測試：Linux 與 Windows 的 Rust 測試、完整的 Python 測試都由 CI 執行，通過才發布；程式碼覆蓋率 95.39%（2026-12-27 量測，Linux、Windows 合計，目標 95%）。
- 發布流程：打 tag 前先在 GitHub 上演練 Linux 與 Windows 安裝包的建置、符號核對與煙霧測試。0.4.1、0.5.1、0.5.2 升級到這一版、回滾、再升級，在 Ubuntu 24.04 容器中全部通過。這次沒有跑整套本機發布關卡。
- 模擬板子的回歸案例：TestPilot 共 93 案，68 案在容器假板上通過、0 失敗；其餘 25 案需要實體設備，標為環境不支援，不算通過。
- 實機序列埠：不在自動測試範圍；Windows 的 COM 測試使用虛擬序列埠（com0com）。真實 USB 裝置在 `usb-reset` 後重新出現，尚未在實機驗證。24 小時長跑在發布後進行。
- 分享功能已驗：完整流程在 Linux 以替身環境執行；Windows 專屬行為在 Windows 11 以虛擬序列埠（com0com）與假隧道執行，程式帶有系統管理員權限。這些都不等於正式環境的驗證。
- 分享功能**未驗**：經公開網路的實際連線，包括兩端各在不同 NAT 後面，以及真的 cloudflared 斷線重連。
- 分享功能**未驗**：接上實體板子的實際分享。
- 分享功能**未驗**：以 Tera Term 開啟本機 `telnet://` 入口並實際操作。
- 分享功能**未驗**：標準使用者權限，包括在乾淨的 Windows 11 上執行，以及能否查出占用 COM 的程式。
- 分享功能其他未驗：關閉視窗或重開機後的還原、以作業系統追蹤確認沒有嘗試開啟其他 COM、電腦上已有 cloudflared 服務在執行。

## English

The 0.5.3 daemon and CLI binaries are less than a tenth of their previous size, the idle daemon wakes up 58 to 120 times less often, and the daemon's anonymous memory with ready sessions is roughly 30% to 50% of what it was. Some items did not get faster; see the table below for all the numbers. You can now share one Windows COM port with someone on WSL/Linux using a single command, and access is revoked when you stop. Profile changes no longer need a daemon restart, and an open minicom survives `device release`. This release also fixes two credential problems: credentials set in YAML could be sent to a different board, and the WAL was readable by other accounts on the same machine. **Read "Before you upgrade" first.**

**Performance (compared with the 0.5.2 release)**

| Item | 0.5.2 | 0.5.3 | Improvement |
|---|---:|---:|---:|
| **Size** |  |  |  |
| Linux `serialwrapd` | 50.68 MB | 4.98 MB | 10.1× |
| Linux `serialwrap` (CLI) | 36.11 MB | 3.53 MB | 10.2× |
| Windows `serialwrapd.exe` | 50.69 MB | 4.69 MB | 10.8× |
| Windows `serialwrap.exe` (CLI) | 36.23 MB | 3.31 MB | 10.9× |
| Linux package, unpacked | 130.40 MB | 17.72 MB | 7.36× |
| Linux package, `.tar.gz` | 38.71 MB | 7.43 MB | 5.20× |
| Linux package, `.tar.xz` (new in 0.5.3; compared with the 0.5.2 `.tar.gz`, a different format) | 38.71 MB | 4.53 MB | 8.53× |
| Windows package, unpacked | 201.81 MB | 44.85 MB | 4.49× |
| Windows package, zip | 57.14 MB | 21.82 MB | 2.61× |
| **Memory (anonymous / RSS)** |  |  |  |
| 0 sessions | 1,014 / 8,284 KB | 740 / 6,424 KB | 1.37× / 1.28× |
| 1 session ready | 2,608 / 11,122 KB | 1,258 / 7,260 KB | 2.07× / 1.53× |
| 4 sessions ready | 7,408 / 15,990 KB | 2,352 / 8,338 KB | 3.14× / 1.91× |
| 8 sessions ready | 13,084 / 21,280 KB | 3,868 / 9,796 KB | 3.38× / 2.17× |
| After 1,000 commands | 7,062 / 15,750 KB | 2,436 / 8,456 KB | 2.89× / 1.86× |
| After 5 background captures | 30,910 / 39,596 KB | 2,624 / 8,646 KB | 11.7× / 4.57× |
| Peak RSS during restart | 40,168 KB | 7,318 KB | 5.48× |
| Peak memory added by one `wal.range` | 63,186 KB | 268 KB | 235× |
| **Receiving and commands** |  |  |  |
| Receive CPU, 115200 baud | 4,859 ms/MB | 1,366 ms/MB | 3.55× |
| Receive CPU, boot quiet period | 12,875 ms/MB | 1,402 ms/MB | 9.18× |
| Receive CPU, full speed | 58.2 ms/MB | 53.0 ms/MB | 1.09× |
| Large-output command CPU | 93.9 ms/MB | 97.9 ms/MB | 0.95× |
| 16 KB output command CPU | 7.24 ms each | 6.37 ms each | 1.13× |
| Mixed-load CPU (2 sessions, 1 console) | 590 ms/min | 106 ms/min | 5.57× |
| Extra command latency (quiet wait excluded) | 0.706 ms | 0.671 ms | 1.05× |
| Total command time | 57.3 ms | 56.9 ms | 1.00× |
| Console echo latency | 0.719 ms | 0.726 ms | 0.99× |
| **Idle** |  |  |  |
| Idle CPU, 0 / 1 / 4 / 8 sessions | 226 / 307† / 486 / 743 ms per 60 s | 9.00 / 12.5 / 13.0 / 23.3 ms per 60 s | 25.0× / 24.6× / 37.2× / 31.9× |
| Wakeups per second, 0 / 1 / 4 / 8 sessions | 155 / 185 / 276 / 397 per s | 1.28 / 1.87 / 3.67 / 6.75 per s | 120× / 98.7× / 75.0× / 58.8× |
| **Startup and queries** |  |  |  |
| Start to ready, 1 / 4 / 8 sessions | 18.5 / 31.0 / 80.7† ms | 18.2 / 21.8 / 29.3 ms | 1.01× / 1.42× / 2.75× |
| `session list` RPC, 1 / 8 sessions | 1.64 / 12.7 ms | 0.230 / 0.743 ms | 7.12× / 17.0× |
| `health.status` RPC, 8 sessions | 24.0 ms | 3.28 ms | 7.30× |
| RPC ping | 119 µs | 103 µs | 1.15× |
| **Management commands** |  |  |  |
| `daemon status`, 1 / 8 sessions | 5.05 / 24.9 ms | 2.68 / 3.48 ms | 1.88× / 7.16× |
| `daemon start` | 204 ms | 39.1 ms | 5.22× |
| `doctor` | 108 ms | 26.8 ms | 4.01× |
| `setup`, reinstalling from the package | 492 ms | 168 ms | 2.92× |
| `setup`, rerun from the installed command | 3.01 ms | 3.10 ms | 0.96× |
| **WAL (about 64 MiB)** |  |  |  |
| Daemon startup | 507 ms | 57.1 ms | 8.87× |
| Latest 50 records | 475 ms | 0.792 ms | 600× |
| Range query near the end | 551 ms | 0.507 ms | 1,086× |

- Measurement conditions: AMD Ryzen 9 9900X (24 threads), Ubuntu 24.04 on WSL2, kernel 6.18, with no other heavy work on the host. The two versions were run alternately for 4 rounds each; the table shows medians, and ratios are rounded down. The measured binaries have the same product code as the release and differ only in the version number. The board is a simulated device. Only size is compared on Windows; performance and memory were not measured there.
- The two idle rows use a 60-second window, shorter than the planned continuous 25 minutes, so treat them as indicative. † means the 0.5.2 rounds differed by more than 10%, so the ratio is indicative only: for startup with 8 sessions, the 0.5.2 rounds took 65 to 89 ms and the 0.5.3 rounds took 28 to 30 ms.
- The original 0.5.3 goals were a 10x improvement in size and memory and a 100x improvement in efficiency. These items reached them: the size of the daemon and CLI binaries on Linux and Windows, anonymous memory after 5 background captures, the memory added by one `wal.range`, both WAL queries, and idle wakeups with 0 sessions. **All other items missed the original goals.** Total command time, console echo, startup with 1 session, and `setup` from the installed command are nearly unchanged; CPU for large-output commands is about 4% higher.

**New: share one UART (issue 414)**

- On Windows, `serialwrap share COM5 --profile prpl-template` gives you a one-time connection code and a local `telnet://127.0.0.1` address for watching the console yourself. Only the selected COM port is opened, and a share lasts at most eight hours. Without `--profile`, the guest can only see the connection status and cannot submit commands.
- On WSL/Linux, run `serialwrap connect '<connection code>'`, then use `--bench share-<alias>` to check status and submit commands. If the machine has other users, run `serialwrap connect --code-stdin` instead so the code does not appear in the process arguments.
- You can share from Windows without installing serialwrap: copy one PowerShell line from the Release page. Downloads are checked against SHA-256 and are not run if they do not match.
- Ctrl+C, `serialwrap share stop` and expiry all revoke access before releasing the COM port. If the window was closed or the PC restarted, run `share stop` again to clean up. You choose whether to keep or discard the receive log.
- If the board changes during a share and cannot be proven to be the same one, the share stops. When another program holds the COM port, its name and pid are shown only if that can be proven.
- See `docs/share.md` for what a guest can do and for safety notes. What has not been verified is listed at the end of this section.

**Other new features (Rust daemon)**

- `serialwrap daemon reload`: apply profile YAML changes without restarting the daemon or dropping connections. If any file has an error, all the old settings are kept. Each session picks up the change at its next `session clear` or re-attach (issue 182).
- Serial port stalls and recoveries can trigger event notifications, once per stall. Linux also gets `serialwrap device usb-reset --selector <COM>` for an explicit USB reset; the daemon never resets USB by itself (issue 233).
- On Windows, a TCP console can keep a fixed port per device (`windows.console_ports`), so Tera Term settings no longer change every time (issue 280).
- On Windows, devices can be excluded by USB identity (`windows.exclude_usb`); this still applies after the COM number changes (issue 322).
- The daemon has its own log file, `serialwrapd.log`, covering start and stop, session state changes and their reasons. It contains no credentials, command text or UART data. `SERIALWRAP_LOG_LEVEL` sets the level of detail (issue 171).
- When the daemon will not stop, `daemon stop` and `service stop` explain where the process is stuck and how to recover (issue 228).

**Credential and command safety fixes (Rust daemon)**

- When a board named in YAML `targets` is offline, plugging in another board no longer takes over its COM or logs in to the other board with its credentials (issues 412, 420).
- WAL and mirror files are now readable only by their owner. The WAL can contain passwords typed at a login prompt (issue 444).
- After you cancel a running command, the interrupt keys are still sent when its deadline passes, so the next command no longer goes into the program that is still running (issue 418).
- `cmd submit --mode interactive` no longer takes control away from someone who is using it (issue 419).
- When a line in a human command's output looks like a prompt, queued agent commands no longer jump in right away (issue 415).

**Connection and login fixes (Rust daemon)**

- A board stopped in a bootloader such as U-Boot or CFE is no longer reported as `READY`, and credentials are not sent to it. The session stays `ATTACHED` with `BOOTLOADER_STUCK` as the reason (issue 326).
- After sending `reboot`, you can use `session interactive-open --allow-attached` to get and keep control in order to interrupt autoboot (issue 325).
- On Linux, an open minicom keeps working across `device release` and `device attach`. When the daemon restarts, `serialwrap-minicom` reconnects to the new path, waiting up to 60 seconds by default (issue 329).
- Unplugging, replugging or rebinding a device while its port is opening no longer leaves the session stuck in `RECOVERING` or not connected (issue 384).
- `session recover` or `session attach` issued during an automatic re-probe no longer waits forever for a reply.
- `session clear` no longer undoes a `device release` that has just completed, and a failed save during `device attach` no longer leaves a half-released session.
- When a session does not respond, `session list` still lists it, marked `stale: true`, instead of dropping the row.

**File transfer, console and other fixes (Rust daemon)**

- `file pull` keeps waiting as long as data keeps arriving instead of giving up after about 30 seconds. Without `--timeout`, the CLI also waits for the daemon to reply, up to 630 seconds (issue 441).
- `file push` and `file pull` now rely on results printed by their own commands. Prompts and logs cause fewer wrong results, and success is not reported without a trustworthy checksum.
- When a lost console is cleaned up, keystrokes already accepted are still processed; any that cannot be sent leave a warning and a WAL record (issue 416).
- `session console-attach` no longer reports success while handing out a console that does not respond.
- On Windows, a com0com console no longer disappears because the other end is not open, and it reopens automatically after a port error (issue 393).
- On Windows, if the WAL directory is not writable, the daemon reports itself unhealthy at startup instead of after the first failed write.
- `session log-start` no longer occasionally misses output that arrives right after a command finishes.
- `daemon start` reports failure if the daemon exits right after starting, and `doctor` no longer wrongly reports the daemon as unreachable when there are many sessions.

**Compatibility and behavior changes**

- Runtime behavior changes apply only to the Rust daemon; Python 0.4.x is unchanged. One exception: bootloader prompts were added to the bundled profiles, and Python reads the same profiles, so it recognizes them too. The full register is BC-34 to BC-52 and SC-40 to SC-44 in `contracts/behavior_changes.yaml`.
- **YAML targets**: a new board no longer takes over an offline target that names a real device. Use `serialwrap session bind` to change boards.
- **Queued commands**: when a session leaves `READY`, commands that have not started end with `FLUSHED_BY_RECOVERY`, or with `FLASHING_BUSY` when flashing starts. Resubmit them yourself after recovery.
- **Interactive commands**: if someone else has control, you now get `SESSION_INTERACTIVE_BUSY` instead of replacing them.
- **Human and agent turns**: after a human command ends, queued agent commands wait for a short extra quiet period (about 0.06 seconds at 115200 baud), or about 0.5 seconds while logs keep printing.
- **Working in a bootloader**: a profile that uses `=> `, `U-Boot> ` or `CFE> ` as its command prompt now stays `ATTACHED`. Use `uboot-template`, or set `bootloader_prompts` yourself.
- **`device release` response**: when consoles are kept, there is an extra `retained_consoles` field, and `closed_consoles` counts only those actually closed. Anything typed in a kept console while the device is released is discarded and not sent later.
- **When transfers fail**: if the board does not print the result of a step, the command now waits for the deadline and returns `TRANSFER_TIMEOUT` or `MOVE_TIMEOUT` instead of failing as soon as a prompt appears.
- **`session list` and WAL queries**: unresponsive sessions have extra `stale` and `stale_reason` fields; `log.tail_raw` and `log.tail_text` with `from_seq` return extra `available_from_seq` and `rotated_out` fields.
- **Detecting a closed console**: minicom, picocom, screen and tio are not affected; closing a multi-threaded terminal program may take up to about 60 seconds to be noticed.

**Before you upgrade**

- **Consider changing board passwords** (issues 412, 420): if you set credentials in YAML and ever plugged in another board while the intended one was offline, those credentials may have been sent to that other board. This affects 0.5.2 and earlier as well as Python 0.4.x.
- **Check for old COM takeovers** (issue 420): if a startup WARNING after the upgrade says a COM's current device differs from YAML, check whether you rebound it yourself. If not, run the `serialwrap session bind` command shown in the WARNING. If it returns `DEVICE_ALREADY_BOUND`, follow the steps in the itemized changes in the CHANGELOG.
- **WAL permissions** (issue 444): other accounts can no longer read the WAL directly; the owner can run `serialwrap wal export` when needed. Current files are tightened when the daemon opens them, but archives from before the upgrade are not changed, so restrict or delete them yourself. Do not run `wal reset` after upgrading until the daemon has written its first record, or the current file is archived with its old permissions.
- **WAL merge window** (Linux only): when nobody is watching and nothing is waiting for output, small pieces arriving within 16 ms are merged into one record. Content and order do not change, but if the daemon is killed, up to 20 ms more output can be lost than before.
- **New on-disk output files**: background command captures and command output larger than 1,024 bytes are now stored on disk in `<state_dir>/spool/`, or `<wal_dir>/spool/` if you set a separate WAL directory. Allow space for them. Only the owner can read them, and they are deleted when the daemon stops normally.
- **New log file**: `<state_dir>/serialwrapd.log`, rotated above 4 MiB with one old file kept.
- **Python on the host**: the Linux package no longer includes a copy of the Python interpreter and uses the host's `/usr/bin/python3.12`. 0.5.2 already required it for installation; from this release, do not remove it afterwards.
- **Optional dependencies**: Linux also gets a smaller `.tar.xz`; `install.sh` prefers it when `xz` is available and otherwise uses `.tar.gz`. Sharing needs cloudflared, which is not in the package: the no-install script downloads and checks a pinned version, and installed users should put it in place first as described in `docs/share.md`.
- **Going back to 0.5.2**: 0.5.2 does not accept the new `session_event` rules, so remove them first. If the daemon was ever killed, 0.5.2 will not clean up the output files left on disk.

**Known limitations**

- If output pauses for a while after a prompt-like line, or keeps running for a while, an agent command may still be sent too early during a human command (issue 415).
- `file pull` fails if receiving takes more than 600 seconds, which is about 5 MiB or more at 115200 baud with default settings (issue 441).
- If a board log happens to split the checksum, the transfer returns `CHECKSUM_VERIFY_FAILED`; try again.
- A board whose prompt is only `# ` and that prints no kernel messages or login prompt at boot needs a manual `session recover` after leaving the bootloader. The first probe after a daemon restart or port reopen still sends one empty line to the bootloader (issue 326).
- If the device name given in YAML appears only after the board is already connected, the COM is not switched while it is online; replug the board or restart the daemon (issue 420).
- If a board was released by another session, run `device attach` on that original session. If you attach it to a different one, the original stays `RELEASED`.
- `device usb-reset` cannot detect a board swapped in the milliseconds between its last check and the write (issue 233).
- serialwrap still cannot cure processes that get stuck because of WSL2 USB/IP faults (issue 228).
- Sharing: a swap cannot be detected if a board of the same model without a serial number is plugged into the same USB port, or if the port has no readable USB identity. Stop sharing before you change boards (issue 414).

**What was verified for this release**

- Automated tests: CI runs the Rust tests on Linux and Windows and the full Python test suite, and the release requires them to pass. Code coverage was 95.39% when measured on 2026-12-27 (Linux and Windows combined; goal 95%).
- Release workflow: the Linux and Windows package builds, symbol checks and smoke tests were rehearsed on GitHub before tagging. Upgrading from 0.4.1, 0.5.1 and 0.5.2 to this version, rolling back, and upgrading again all passed in Ubuntu 24.04 containers. The full local release gate was not run this time.
- Regression cases on simulated boards: 93 TestPilot cases in total; 68 passed on container-based fake boards and none failed. The other 25 need physical equipment; they are marked as unsupported in that environment and do not count as passed.
- Physical serial ports: not covered by the automated tests; Windows COM tests use virtual serial ports (com0com). A real USB device reappearing after `usb-reset` is not yet verified on hardware. The 24-hour soak test runs after the release.
- Sharing, verified: the full flow ran on Linux with stand-in components; Windows-specific behavior ran on Windows 11 with virtual serial ports (com0com) and a fake tunnel, with administrator rights. None of this is equivalent to verification in a real environment.
- Sharing, **not verified**: real connections over the public internet, including each side behind a different NAT and a real cloudflared disconnect and reconnect.
- Sharing, **not verified**: actual sharing of a physical board.
- Sharing, **not verified**: opening the local `telnet://` address in Tera Term and using it.
- Sharing, **not verified**: standard user rights, including running on a clean Windows 11 and finding the program that holds a COM port.
- Sharing, other items not verified: recovery after closing the window or restarting the PC, OS-level tracing to confirm that no other COM port was even tried, and a PC that already runs a cloudflared service.
