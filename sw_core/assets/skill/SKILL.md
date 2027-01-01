---
name: serialwrap
description: 透過 serialwrap broker + CLI 進行多 agent UART 存取，提供單寫入者仲裁、RAW logging、session-safe 命令執行、device handoff 與 MCU 韌體燒錄。當任務涉及 UART 命令執行、UART 狀態蒐集、多 agent UART 協調、UART 證據匯出、device release/attach 把 raw UART 暫時交給外部工具（如 MCU 韌體燒錄），或需要在人類 minicom 與 agent 同時運作下保持一致視圖時觸發。
---

# serialwrap Agent Skill

> 本檔為 serialwrap agent 操作的**唯一權威來源**（CLI-first）。所有指令以 `serialwrap <group> <subcmd>` 表達；不存在 MCP tool。語意以 `README.md` 與 `openspec/specs/*` 為準。


## STALL 通知與明確 USB 重置（Rust 0.5.3，SC-43，issue 233）

- 以 `serialwrap event add --file rule.json` 註冊 `kind:"session_event"` 規則，`pattern:{"kind":"event","value":"transport_stall"}`；離開事件用 `transport_recovered`。沿用既有 handler／逾時／停用機制；重探與 daemon 重啟不重複通知，收到 RX 後才重新武裝。完整格式見 `docs/serialwrap-spec.md` 8.7。
- `serialwrap event list` 列出規則；`serialwrap event test --selector COM0 --event transport_stall` 只預覽名稱與 selector 符合的規則，不執行 handler。0.5.2 拒絕新增此種類，載入時跳過並記錄規則錯誤；降版前另存規則檔。
- 通知保存失敗由既有 actor tick 重試，交付成功後才清除待送事件；不新增執行緒。
- 只有操作者明確要求才執行 `serialwrap device usb-reset --selector COM0`。daemon 只通知，重置在 CLI 同一次程序內執行；PAL 由當下 by-id → tty → busid 核對 USB 身分，寫入前再核對一次，不使用 attach 快取。
- 重置只接受本機 Unix socket；TCP／bench 轉送即使為 loopback 也拒絕，請在 daemon 主機執行。PAL 核對核心對端 PID、PID／mount／user namespace 及 root／dev／sys 掛載；attached tty 與 by-id 身分矛盾時，force 也不可略過。FLASHING 同 READY 須明確 force；holder 以 inode／裝置號比對，換路徑名稱仍會擋下。每筆通知在 actor 首次排入時固定啟停決定，恢復事件排在保存失敗的 STALL 後方也不例外。
- READY、前景／背景命令、lease、正在使用的主控 human console、共用 USB 的其他埠（含未綁定埠）及外部 tty holder，須明確 `--force`；先檢查 `affected_ports` 的埠名與對應 session。holder 由當次 `/proc` 掃描取得，空的 internal primary 不算使用中；force 不略過 by-id／busid 身分核對。
- 權限不足回 `USB_RESET_PERMISSION_DENIED`、結束碼 1，零寫入、不自行提權；只交給使用者完整的 `sudo <CLI 絕對路徑> --socket <目前 endpoint> device usb-reset --selector COM0`（原命令有 `--force` 才帶）。sudo 重新執行全部檢查，沒有直接寫 sysfs 的 shell 提示。
- CLI 寫入後最多等 15 秒讓同一 by-id 重新列舉，再回報 `reenumerated`、`session_state`、`last_error`。只有 `TRANSPORT_STALL` 清除才說已恢復；否則回「已重置，session 尚未恢復」、`USB_RESET_NOT_RECOVERED`、非零結束及下一步。不主動 attach、不自動重置或重試。非 Linux（含 Windows）、非 USB、by-id 不在、sysfs 不可讀明確失敗。
- 通知保存失敗由既有 actor tick 重試，沿用首次接收時的啟停決定；回條走立即回饋佇列，不阻塞 actor。`timeout_ms`／`cooldown_ms` 沿用 rule_set 的數字字串寫法。
- 實體 USB、sudo 及真實重新列舉尚未在實機驗證；最後檢查到寫入間毫秒級換板列已知限制。通知不代表重置授權，不把未恢復或未驗證的結果改成 PASS。

## 目的
定義 Agent 在 UART 任務中使用 `serialwrap` CLI 的觸發條件、操作順序與安全邊界，避免直接碰觸實體 UART 造成資料失真或多 writer 衝突。serialwrap daemon（`serialwrapd`）對每條 UART 維持**唯一 reader/writer**，所有 agent 與人類 minicom 共用同一仲裁視圖。

## 重讀 profile（Rust 0.5.3，issue 182）

修改啟動時 profile-dir 內的 YAML 後執行 `serialwrap daemon reload`，再以 `serialwrap daemon status` 的 `profile_generation`、`profile_loaded_at` 與 `profile_refs`（路徑、mtime_ns、SHA-256 digest）確認載入版本。`config.yaml` 不在範圍，修改監管／socket 等設定仍須依原程序處理。
新 target 的 YAML alias 在 reload 返回前可見；只支援板子尚未插上的情況，動態 COM 預配也受 owner 衝突保護。離線手動 attach 先取新世代 UART，fallback clear 後的 self-test 使用新 template 清單。

reload 不斷線、不送 UART TX，保留 human console、lease、capture 與背景命令。新設定在所選 session 下一次 clear 或無連線的 attach／recover 才套用；clear 會中斷該 session，請按目標逐一操作。fallback 重偵測、pin 同名也更新、detected／sticky 保留；YAML target 保留 COM／裝置 owner。主要用途是不斷線套用 template 修改。新 target 只在板子尚未插上、裝置（含已知別名與實體路徑）及 COM 均無 session／動態預配占用，且 alias 未指派（含離線持久化指派）時接受；只建 DETACHED，不送 presence，日後插入走既有熱插路徑。任一衝突整批回 `PROFILE_RELOAD_CONFLICT`，設定不變。在線板請用 `session pin`＋`session clear` 套用 template，或重啟 daemon 讓新增 target 生效；這些操作會中斷相應連線。同名 fallback 命中也會更新內容與來源，重試保留 holder 預查與 force。一次新增多筆 target 時，`alias.list` 在交換期間可能短暫只看到部分新 alias（已知 Low 限制）。

重讀與 alias 指派會序列化，既有離線指派及仍有效的自動 alias 不會被覆寫。任一 session 正在暫定偵測窗口（新 template 已重物化，bridge 尚未提交且尚未宣告 attach 失敗）時，整批回 `PROFILE_RELOAD_CONFLICT`；`conflicts` 列出該 COM 與「正在重新偵測 profile，完成後再重讀」，設定與世代不變。窗口檢查與設定交換在同一個 ownership 臨界區；提交、失敗、取消、session 移除或 actor 結束都會關閉窗口，完成後可再重讀。重物化之前若世代已變，依新設定重新偵測；未命中仍保留原 fallback。

`PROFILE_RELOAD_INVALID`：依 file／reason 修正檔案後重試；`PROFILE_RELOAD_CONFLICT`：依 conflicts 的 session／files 排除 owner、重複宣告或上限衝突。兩者均保留舊 catalog。舊 daemon 回 `METHOD_NOT_FOUND` 時 CLI 提示升級並 exit 2，不會代為重啟。

## 固定 TCP console 埠（Rust 0.5.3，issue 280）

在 `config.yaml` 設定 `windows.console_ports: {COM20: 5020}`，key 是實體裝置 by_id（Windows 為實體 COM 名），不是 session 的 COM 編號。只接受 1024～65535 的整數；格式錯、重複或等於 daemon RPC port 的相關筆目會被忽略並記 WARNING，由 `doctor` 指出。未設定仍隨機；TCP 只綁 `127.0.0.1`，Windows 採獨占綁定，已接受的 socket 關閉時以零 linger 送 TCP reset，可能丟棄尚未送出的 console 輸出，以免等待狀態阻擋停止後立即重綁。

指定埠綁不到時只記一次 WARNING 並退回隨機埠。以 `session list` 的 `console_endpoint` 連線，同時檢查 `console_port_configured`、`console_port_fallback` 與 `console_port_error`；`console_port_endpoint` 為 listener 的診斷地址，RELEASED 時仍保留（`console_endpoint` 維持 null）；指定與隨機 bind 都失敗時端點為 null，原因包含兩次失敗，後續 attach 成功更新診斷。`doctor` 顯示原因與實際端點，無 listener 時明示，無法取得清單時不宣稱成功。reattach、clear、換 template 保留同一個 session listener 與 port（含 fallback）；異板改綁先關閉舊 listener 與全部 clients，再依新裝置設定重建；session 移除或 daemon 停止也會關閉 listener。修改這項設定需重啟 daemon，`daemon reload` 不讀 config.yaml。Python 0.4.x 不變。

## 何時該使用
- 需要多 Agent 共用同一 UART 並保證單寫入仲裁。
- 需要完整 RAW log（含 timestamp/source/cmd_id/seq/crc）做回放或稽核。
- 需要在人類 minicom／console 與 Agent 任務同時運作下保持一致視圖。
- 需要把 raw UART 暫時交給外部工具獨佔（如 MCU 韌體燒錄），完成後收回（device release/attach）。

## 何時不要使用
- 單次、一次性、無需追溯的本機 serial 測試。
- target 不經 UART 而經 SSH/ADB 等其他通道，且不需 UART 證據鏈。

## 前置條件
- `serialwrapd` 必須啟動（`serialwrap daemon status` 確認）。
- daemon 跑的要是目前安裝的那份程式碼：`serialwrap --version` 印 `0.3.2 (code <12 碼>)`，`daemon status` 的 `code_fingerprint` 是 daemon 啟動時載入的那份（`code_path` 為其安裝位置）；兩者不同、或任何指令的 stderr 出現「client 程式碼 … 與 daemon 程式碼 … 不一致」，代表升級後 daemon 還在跑舊碼——先 `serialwrap service restart`（on-demand 模式：`daemon stop` 後 `daemon start`）再繼續，別靠檔案時間猜。版本字串（如 `0.3.2`）在 release／分支 build 間相同，不能拿來判斷。
- 目標 session 必須是 `READY`（或對 console-only profile 為 `ATTACHED`，見下方 command_capable）。
- profile 與 target 已綁定（`session bind` + `session attach` 至少完成一次）。

## 安裝與升級前
- 升級前先關閉所有透過 serialwrap 附加的互動 console。`setup` 遇到忙碌 session 仍回 `SESSION_BUSY`，並在 detail 列出所有可辨識的忙碌 session、原因與建議處置；等待在途命令完成後再重試。
- 升級或安裝期間不要讓互動 console 繼續連線；升級完成後再重新附加。

## Windows 安裝、升級與本機 endpoint
- Windows 上 `setup` 與升級在啟動 daemon 前先確認 RPC 埠可 bind。管理動作依序使用明確 `--endpoint`／`--socket`、`SERIALWRAP_ENDPOINT`／`SERIALWRAP_TCP_PORT`、`config.yaml` 的 `socket_path`、內建預設；TCP endpoint 必須是 loopback。
- 只有內建預設 `48700` 無法 bind 時，setup 才由低到高試 `48701` 至 `49151`，並將選中的 endpoint 寫回 `socket_path`，使排程工作與 daemon 共用同一埠。config 或環境變數指定的埠不會被自動更換；setup 會失敗並提供修正提示。
- update、rollback 與 supervision-mode set 會保留已選定的 `socket_path`。
- 查 Windows 保留埠：`netsh int ipv4 show excludedportrange protocol=tcp`。daemon 執行期 bind 失敗不會自動換埠；依提示調整 `socket_path` 或 `SERIALWRAP_TCP_PORT` 後再啟動。
- setup 的 health ping 若逾時，會檢查 singleton lock；鎖仍持有時視為 daemon 執行中並阻止啟動第二個 daemon，鎖可取得並釋放才視為未執行。
- Windows bundle 每次 setup／update 都依當下 User PATH 與登錄型別重新計算，把固定安裝根的 `bin` 排在 PATH 最前及其他含 `serialwrap.exe` 的目錄之前；保留其餘項目、舊 exe 及登錄型別，不改 System PATH。第一次實際調整前會在安裝根的 `user-path-original.json` 記錄原始值與登錄型別，後續不覆寫；發生調整時 setup 會輸出調整內容及紀錄檔位置。PATH 寫入或環境廣播失敗時 bundle 安裝仍完成，回報 `user_path_update_failed` 並提示重跑 `serialwrap setup`。`setup --rollback` 不修改 User PATH；手動還原方式見 README 的 Windows 升級說明。

## 標準執行順序（Agent 必須遵守）
1. 健康檢查：`serialwrap daemon status`。
2. 探測資源：`serialwrap session list`、`serialwrap device list`。
3. **只有 session 狀態不明時才做診斷**：`serialwrap session self-test --selector COM0`（回報 classification 與 recommended_action）。每次命令前不必 probe；self-test 是當下診斷，不會鎖定目標或保留下一個 RPC 的操作權。
   - **忙碌時的 self-test 是被動式回應，不發 probe、不送 TX**：若前景槽仍有在途命令、有效 queue、login／recover 或進行中的 background capture，回應為 `ok: true`、`classification: "SESSION_BUSY"`、`recommended_action: "wait"`；有效 agent interactive lease 則回 `classification: "SESSION_INTERACTIVE_BUSY"`。兩種回應都**不附 `probe_ok`**，也不更新 `last_probe_at`、不 suspend human、不確認 ready、不清除 readiness pending。操作者應等待前景操作或 capture 結束後重跑 self-test；也可依既有規則由下一個命令終結 background capture。忙碌不代表故障，只表示當下不適合探測。
   - probe 實際執行時才有 `probe_evidence`：`tx_complete`、`execution_marker`、`probe_rc_zero`、`prompt_after_marker`。四項全真且 op／連線 epoch／證據世代有效，才可確認 READY。完整回應語意見 [Self-test 行為](../../../docs/self-test.md)。
4. 若 session 未 READY、tty 已變更、或 bridge stale：
   - tty 變更／需重綁：`serialwrap session bind --selector COM0 --device-by-id <by-id>` → `serialwrap session attach --selector COM0`。
   - 不健康／`TARGET_UNRESPONSIVE`：`serialwrap session recover --selector COM0`（非 device attach；可加 `--force` 做 clear+reattach+wait-ready）。
5. 提交命令：`serialwrap cmd submit --selector COM0 --cmd '<...>' --source agent:<name> --mode line`（必填 `--selector`，必填 `--source` 以維追蹤性）。
   - **human 行在途時（Rust 0.5.2 起，BC-27，issue 364；Python 0.4.x 沒有）**：命令以 `error`／`SESSION_BUSY` 結束且 `detail.reason=human_line_in_flight`，表示 human 在 console 上的命令還沒回到 prompt，稍後重試。`cmd submit` 回 `ok:true`、`status:"pending_human"`（`detail.reason=human_line_stuck`，附 `idle_s` 與 `recommended_action:"resolve_human_line"`；CLI 結束碼 2）表示 human 已有 10 秒以上沒有輸入、板子沒有回到 prompt（例如停在 `vi`、`top`）：命令沒有執行也不在佇列，不必 cancel；先用 `serialwrap session interactive-open --selector COM0` 開 lease，以 `interactive-send` 送 Ctrl-Z、`:q` 加 Enter 等按鍵讓板子回到 prompt 再 `interactive-close`，或執行 `serialwrap session recover --selector COM0` 清除在途行，再重送原命令。human 只留下半行（已打、尚未按 Enter 的字；issue 264）時，用 `interactive-send` 送 Ctrl-U 清行即可。卡住時（human 最後一次輸入已達 10 秒）`interactive-open` 即以 soft preempt 取得 lease（`soft_preempted:true`），不必等 human 的 60 秒活躍視窗；沒有 human 行在途時，60 秒的 human 活躍保護照舊（human 60 秒內有鍵入時 `interactive-open` 回 `SESSION_INTERACTIVE_BUSY`）。輪詢命令終態時把 `pending_human` 當成已結束。
6. `line` 前景命令：`serialwrap cmd status --cmd-id <cmd_id>` 直接讀 stdout。
7. `background` 命令：`serialwrap cmd result-tail --cmd-id <cmd_id> --from-chunk 0 --limit 100` 增量取回 chunk。
8. `interactive` 任務：用 `session interactive-open/-send/-status/-close`，不要拿 `cmd submit` 硬跑全螢幕互動程式。
9. 需要完整證據時：`serialwrap log tail-raw --selector COM0` 預設只讀現行 WAL 的最新資料；增量讀取帶 `--from-seq N`，回應的 `last_seq`、`current_seq`、`truncated` 用於續讀。Rust 0.5.3 起（issue 272），範圍模式另回 `available_from_seq`（現行檔第一筆可解析的 seq，無資料為 null）及 `rotated_out`：當 `N + 1` 小於該值時為 true，表示要求的起點已早於現行檔；latest 模式沒有這兩欄。`truncated` 只描述現行檔的截斷，不能用來判斷歸檔是否缺段。seq 由所有 COM 共用，單一 COM 的相鄰回傳 seq 不連續是正常的。`rotated_out` 為 true 時，從回應的 `wal_path` 所在目錄讀取 `raw.wal.ndjson.<UTC 時間戳>` 歸檔檔（同名可能帶數字後綴），依各行 JSON 的 `seq` 與 COM 篩選並合併現行資料；歸檔可能已被移走或刪除。舊版可用相同起點檢查：例如原查詢是 `--from-seq 150` 時執行 `serialwrap wal export --from-seq 150 --limit 1`，有區間終點則再加 `--to-seq`；依這次回應的 `rotated_out`／`available_from_seq` 決定是否讀歸檔，它也只回現行檔。只查目前 seq 用 `serialwrap wal current-seq`。
   - **範圍模式的輪替欄位（Rust 0.5.3 起，BC-36，issue 272；Python 0.4.x 沒有）**：帶 `--from-seq N` 時回應另附 `available_from_seq`（現行 WAL 檔第一筆記錄的 seq，沒有記錄時為 null）與 `rotated_out`；`rotated_out:true` 表示 N + 1 早於現行檔第一個可解析 seq；可能缺少更早的記錄，要補齊就讀歸檔檔 `raw.wal.ndjson.<ts>`。語意同 `wal range`；latest 模式不附這兩欄。`log tail-text` 相同。
   - **`error_code: WAL_MISSING`（#189）**：已寫過紀錄但現行 WAL 檔不存在＝稽核紀錄在 daemon 運行期間被刪掉（常見於外部工具 rmtree 掉 WAL 目錄），該區段**無法復原**。不要當成「這段時間沒有輸出」。daemon 會在下一次寫入自動重建目錄續寫；用 `serialwrap doctor` 的 `wal_writable` 檢查確認目錄狀態。所有回應都帶 `wal_path` / `wal_file_exists`，可據此分辨「查得到但沒資料」與「檔案不見了」。

## command_capable 與 READY 判定（#51）
- 一個 session 是否「可下命令」由其 profile 的 `ready_probe` 是否非空決定（`command_capable = bool(profile.ready_probe.strip())`），**與底層是 OS shell 或 bootloader 無關**——非 passthrough 的 profile 只要 `prompt_regex` 對得上、`ready_probe` 執行後印出 nonce 即可進 `READY`（含非 passthrough 的 U-Boot 之類 bootloader command profile）；預設的 `echo __READY__${nonce}` 只看到回顯不算，主控台沒有 `echo` 命令時要自訂 `ready_probe`。`platform=passthrough` 的 profile（如 `uboot-template`）不 probe，靜默 30 秒後才升 `READY`（見下）。
- **非 passthrough 且無 `ready_probe`**：session 維持 `ATTACHED`、**不**轉 `READY`；此時 `cmd submit` 回 `PROFILE_NOT_COMMAND_CAPABLE`。
- **`platform=passthrough`（含 `others-template`，即使設了 `ready_probe`）**：經 pin／explicit target 選定後 attach 不 login、不 probe，零 TX 停在 `ATTACHED`（動態偵測與 `fallback` 的 re-attach 仍先送一個 `\n` 探測，見下方 `pin_profile` 出口）；連續 30 秒無 RX 後自動升 `READY`（SC-35），之後可下命令。`ATTACHED` 時 `cmd submit` 回 `SESSION_NOT_READY` 並附 `passthrough_ready_in_s`（剩餘秒數）；`file.push`／`file.pull` 對 passthrough 一律回 `PROFILE_NOT_COMMAND_CAPABLE`。命令完成依序以 `--completion-regex`（console 不送 prompt 時建議每次都帶）、可用的 `prompt_regex` 判定；兩者皆未命中（或皆不可用）則回 `PROMPT_TIMEOUT`（`recovery_action: NONE`），不送 Ctrl-C／Ctrl-D，session 維持 `READY`；擷取輸出以 `serialwrap cmd result-tail --cmd-id` 讀回。
- `command_capable` **純粹由 profile 的 `ready_probe` 決定**，與 session state 或 console 是否被佔用無關——COM 上掛著 human console 一樣能下命令，看到這個錯誤不要往「session 被佔用」排查（#181）。
- **卡在 `others-template` fallback 時的出口（#181）**：先 `serialwrap session self-test --selector <COM>`；若回 `recommended_action: "pin_profile"` 與 `suggested_profile`（daemon 拿最近 RX 比對過所有 template 的 `prompt_regex`），照它給的兩行套用即可（`others-template` 的 `prompt_regex` 為 `.*`，不能作為完成條件；pin 到有 prompt 的 profile 才有 prompt 完成判定）：
  ```bash
  serialwrap session pin   --selector <COM> --profile <suggested_profile>
  serialwrap session clear --selector <COM>   # 下一次 attach 就套用，不必重啟 daemon
  ```
  `fallback` 是**未經量測**的暫時分類（attach 當下板子還在噴 boot log 就會掉進來），下一次 attach 本來也會自動再偵測一次；pin 則是繞過偵測的權威指定。`yaml-target` 的 session 不接受 pin（回 `PROFILE_IS_EXPLICIT`）。
- `SESSION_NOT_READY` 用於 `command_capable` session 尚未達 `READY` 的情形。遇到 `session.attach`／`session.recover` 回應時，先讀頂層 `last_error`、`last_error_detail` 並依 Session last_error 表處置；終態值不可盲目重試。
- `serialwrap session self-test` 的最外層 result 直接帶 `command_capable` 欄位，不必鑽進巢狀 dict 判斷。

## Dynamic session alias
- `serialwrap alias set --session-id <session_id> --alias <name>` 將自訂名稱設到目前 session；`serialwrap alias assign --by-id <by-id> --alias <name>` 將名稱綁到裝置。
- Alias 優先序是 by-id 自訂名稱、session 自訂名稱、自動 `<template>+<number>`。dynamic／pin session 的有效名稱會跨 daemon restart 與 pin template 切換保留。
- Selector 只接受有效 alias、session ID 或 COM。用 `serialwrap alias list` 查看 `effective` 與 `conflict`；同名衝突時先登錄的 session 保留名稱，後續 session 使用自動 alias。YAML `targets` 維持 YAML alias。

## 裝置 handoff（把 raw device 暫時交給外部工具，如 MCU 韌體燒錄）（#54）
當外部工具需要對同一 raw `/dev/ttyUSBx` 做**獨佔**存取（例如 `ocp-mcu-upgrade` 燒錄 MCU SBL 二進位協定）時，serialwrap 持有該 FD 會造成 two-reader 競爭、外部工具 timeout。**不要**用 `session clear`（detach 後會自動 re-attach 搶回），改用 first-class handoff：
1. `serialwrap device release --selector COM0 --source agent:flash --reason "flash MCU"`：serialwrap 關閉該 UART FD、clean-slate 清空沒人開著的 console、進入 `RELEASED`，**不會自動搶回**（跨 daemon 重啟亦保留）。Rust 0.5.3 起（BC-39，issue 329），人類 minicom 仍開著的 POSIX PTY console 保留（路徑不變，回應多 `retained_consoles`，`closed_consoles` 只算真的關掉的；只要有 console 保留，primary 也一起保留，`session list` 的 vtty 不變）；`RELEASED` 期間 console 只顯示一行釋出說明，人打的字一律丟棄、收回後不送進板子。
2. 外部工具獨佔該 raw device 完成燒錄。
3. `serialwrap device attach --selector COM0`：收回裝置並重建 primary console（有保留的 console 時沿用原本的 PTY，`session list` 的 vtty 與 release 前相同，除非 primary 先前已被 `console-detach` 移除、收回時才另建；human 的 raw 操作權以新的 `interactive_id` 交還原本的 console；release 前的 `interactive_id` 一律失效）。外部仍持有時回 `DEVICE_STILL_HELD`（附 pids）；`--force` 只略過開檔前預檢，鎖後仍識別到 holder 時不會強制搶占，須等外部持有者釋放後再試。
4. 期間 `serialwrap session self-test --selector COM0` 在 `RELEASED` 會回 `external_holder` / `reclaimable` / `recommended_action`（`wait_external_flash` 或 `device_attach`）；屬唯讀偵測，不開 tty、不干擾燒錄。
5. 被遺忘的 release 可由 self-test 的 `reclaimable=true` 辨識（裝置不會永久卡住，但需明確 `device attach` 收回）。
6. 若 `device release` 回 `DRAIN_STALLED`（drain 逾 3 秒仍無成功的 handle 關閉回條）：session 維持 `RECOVERING`，**不要**讓外部工具開啟該裝置；以 `session list` 輪詢，只有 `RELEASED` 才交接，上限到期仍為 `RECOVERING` 時交由操作員檢查 daemon 與 handle。`DRAIN_STALLED` 不可盲目重試；晚到的成功回條仍會完成 release。

## UART 獨占、socket 權限與設定探索（BC-04、SC-09）
- **BC-04**：daemon 持有裝置時**不可再直接開 tty**（勿 `minicom -D /dev/ttyUSBx`、勿在外部腳本 `open()` 同一 tty）。POSIX 以 `flock`＋`TIOCEXCL` 獨占，並在任何 I/O 前重掃 holder；衝突時 `session attach`／`device attach` 回 `DEVICE_STILL_HELD`（附 `pids` 與 `holder_unknown`；`holder_unknown: true` 代表查不到 PID 不等於無 holder，不可視為可收回）。人類 console 走 `serialwrap session console-attach`（或 `serialwrap-minicom`），外部工具獨佔走上方 `device release`／`device attach`。
- **POSIX socket 權限基線**：Unix socket 維持 `0660`；新建執行期目錄權限依 process umask 決定。可設定 `SERIALWRAP_SOCKET_GROUP` 將 socket 設為指定群組。
- **SC-09**：設定讀取順序為 `SERIALWRAP_CONFIG` → `~/.config/serialwrap/config.yaml` → 存在時的 `/etc/serialwrap/config.yaml`（系統檔唯讀）；寫入落在 `SERIALWRAP_CONFIG`（有設定時）或使用者設定檔。排查 socket 路徑或監管模式不符時，先確認實際生效的是哪一份設定。

## MCU 韌體燒錄端點 `/dev/ttyMCU`（#55）
serialwrap 另提供原生 MCU flash 端點（與上面 device handoff 互補）：daemon 持續維持 real tty 唯一 reader 的同時，提供 byte-transparent 的 `/dev/ttyMCU`（位於 daemon RUN_DIR 下）給外部 flasher 直接燒錄。
- 查詢可燒的 MCU 家族 pattern（family／probe／expect／baud）：`serialwrap mcu patterns`。
- 查詢 flash 端點狀態（候選 COM port 清單、目前 `is_flashing`、`last_detect`）：`serialwrap mcu status`。
- 燒錄由外部 flasher 直接打端點，例如：`ocp-mcu-upgrade -d <RUN_DIR>/dev/ttyMCU -b 115200 ... -i <fw.bin>`（期望 `Return error code : 0x0`）。
- 端點以非破壞性 **sync-probe** 自動認 MCU 線，偵測階段排除 `command_capable` console（避免燒到 DUT）。
- FLASHING 期間封鎖 console／interactive 注入（`cmd submit` 回 `FLASHING_BUSY`），燒完 session 自動恢復 `ATTACHED`。
- **重要**：清單／狀態查詢一律走 `serialwrap mcu patterns` / `serialwrap mcu status`，**不要**對 `/dev/ttyMCU` idle 寫入查詢字串（會被 flasher 讀成假回應、汙染 SBL sync）。

## human_active 與 soft-preempt（#53）
- serialwrap 追蹤人類在 console 的真實鍵入時間窗（`HUMAN_ACTIVE_WINDOW_S = 60s`）。`self-test` 最外層帶 `human_active`：僅在 human 已 attach 且最後鍵入仍在時間窗內為 `True`；「已 attach 但長時間 idle」不再被當成正在使用。
- `session interactive-open` 在 READY 路徑遇到既有 human lease 但 `human_active=False` 時，會把 human **soft-preempt 降級**（console 不中斷、其鍵入進 deferred buffer），agent 取得控制權並回 `soft_preempted`；agent `interactive-close` 後還原 human lease 並**回放** deferred buffer。human 仍 active 或既有為 agent lease 則維持 `SESSION_INTERACTIVE_BUSY`；例外是 Rust 0.5.2 起 human 行卡住時（見上方「human 行在途時」），human 仍 active 也會 soft preempt。daemon 正在確認 READY（例如板子剛重開完）時也回 `SESSION_INTERACTIVE_BUSY`，不論有沒有帶 `--allow-attached`（Rust 1.0.0 之後的版本，BC-58，issue 485），過幾秒重試即可。
- **`cmd submit --mode interactive` 遇既有 lease（Rust 0.5.3 起，BC-35，issue 419；Python 0.4.x 沒有）**：命令出列時與 `interactive-open` 同規則，不搶既有 lease。既有 agent lease（含自己開的）或 human 60 秒內有鍵入 → 命令以 `error`／`SESSION_INTERACTIVE_BUSY` 結束（附 `interactive_session_id`，零 UART TX），命令沒有送出；先 `interactive-close` 自己的 lease，或等 human 停手後重送。human 閒置 → soft preempt，命令結束後還原 human 並回放其鍵入。human 行在途 → 留在佇列等 prompt。
- 解決孤兒 minicom 假性佔用 console 導致 co-work 卡住的問題：死孤兒（console peer 已關）由 self-test 時 detach；活著但 idle 的 console 只降級、不自動 detach（清理交由 agent 主動 `session recover` / `session console-detach`）。
- bootloader recovery（#44）：板子掉進 bootloader 時 session 為 `ATTACHED`，可用 `serialwrap session interactive-open --selector COM0 --allow-attached`（需通過 bootloader prompt 比對）開 recovery lease。`READY` 下只有 reboot 之後的開機週期內此 flag 才有作用（Rust 0.5.3 起，見下方「reboot 後中斷 autoboot」）；其他時候的 `READY` 帶此 flag 仍開一般 lease。
- **停在 bootloader 不判 READY（Rust 0.5.3 起，BC-37，issue 326；Python 0.4.x 只在自動重探耗盡時才標記）**：RX 視窗最後一個非空行符合該 profile 的 `bootloader_prompts`（未設定時用內建 `^=> $`、`^U-Boot> $`、`^CFE> $`；出貨的 `prpl-template`、`brcm-template`、`smart4R-profile` 都含這三式加各自原有的）就是「bootloader 尾行」。首次 attach、`session recover`、自動重探、READY 再確認與 reboot 恢復的登入流程看到 bootloader 尾行時一律不採用 prompt 命中，立即停在 `ATTACHED`、`last_error=BOOTLOADER_STUCK`（`last_error_detail=matched_prompt=<pattern>`），第一個 probe 就看到時不會再送帳號、`post_login_cmd` 或 ready probe 進 bootloader；U-Boot 自己的 `echo` 印出 nonce 也不算 READY。`ATTACHED` 且 `last_error` 可自動重探時，任何一塊 RX 處理完尾行是 bootloader 尾行也立即改為 `BOOTLOADER_STUCK`，不先送空行。
  - **鎖定期間 daemon 不會自動送任何字元**：停在 `BOOTLOADER_STUCK` 之後，自動重探、READY 再確認、quiet 期滿後的動作、`post_login_cmd`、ready probe 一律不送（U-Boot 的空 Enter 會重複上一個命令，或執行 human 打到一半的命令），`last_error` 一直是 `BOOTLOADER_STUCK`。U-Boot／CFE 的 banner、autoboot 倒數、prompt 重畫、命令回顯、`printenv` 等輸出與 `Loading: ###` 進度都不會解除鎖定。human console 與 `interactive-open --allow-attached` lease 的輸入照常送出，也不會解除鎖定。
  - **自動解除**只認已離開 bootloader 的證據：kernel 開機訊息（行首的 `Starting kernel`、`Linux version <數字>`、`Booting Linux on`，或以 `[    1.234567]` 這種 kernel 時間戳開頭的行）、尾行是 login 提示或 `boot_done_regex`、尾行是含 `名稱@名稱`（如 `root@prplOS:/# `）的 shell prompt。出現後改回 `PROMPT_UNAVAILABLE` 重新確認，板子已在 shell 時自動回到 READY。kernel 訊息之後尾行又是 bootloader prompt 或 bootloader 命令的回顯時（例如 U-Boot 的 `echo Starting kernel`，或開到一半又重開機回到 `=> `）不算，仍維持鎖定。
  - **要自己 `serialwrap session recover --selector COM0` 確認的情況**：板子開到 shell 但沒有上述證據（沒有 kernel 訊息、沒有登入提示、prompt 只有 `# ` 或 `$ `）時會一直停在 `BOOTLOADER_STUCK`。鎖定中 `session recover`（不帶 `--force`）與 `session attach` 只在尾行像 prompt（符合 `prompt_regex`／`login_regex`／`boot_done_regex`，且不是 bootloader 尾行或 bootloader 命令的回顯）時才送出確認；尾行仍是 `=> `、打到一半的命令或 bootloader 輸出時回 `BOOTLOADER_STUCK`、零 TX，先用 lease 讓板子開機（打 `boot`）或清掉打到一半的命令再 recover。`session recover --force` 行為不變。
  - 鎖定只對本次連線有效：daemon 重開或 session 重新開埠後的第一個 probe 仍會送一個空行。
  - 要脫困請照 `session self-test` 的 `classification: "BOOTLOADER"`＋`recommended_action: "recover_interactive"` 以 `interactive-open --allow-attached` 打 `boot`。動態偵測時尾行是 bootloader 尾行不選 template（落 fallback passthrough、不寫 sticky、`last_error=BOOTLOADER_STUCK`）。shell 輸出中間出現 `=> `、尾行是正常 prompt 時照舊 READY；passthrough 不變。自訂 `bootloader_prompts` 照你寫的判斷、不會自動補內建三式，不要涵蓋 shell prompt，否則正常 shell 也會被當成 bootloader；非 passthrough 的 profile 若以 `=> `、`U-Boot> `、`CFE> ` 當命令 prompt 且未設 `bootloader_prompts`，內建清單會把它判為 bootloader 尾行，session 永遠停在 `ATTACHED`＋`BOOTLOADER_STUCK`；要操作 bootloader 請用 passthrough 的 `uboot-template`，或明確設定不含該 prompt 的 `bootloader_prompts`。
- bootloader recovery 於 **autoboot 倒數窗**（#114）：`--allow-attached` 的授予條件已擴充——除板子已停在 bootloader prompt（`=> `／`U-Boot> `）外，session 為 `ATTACHED` 且 RX tail 命中 boot banner（`Hit any key to stop autoboot` 倒數行／`U-Boot` 版本行）時也授予 lease，回應多帶 `boot_interrupt: true`。**用途（agent 自救壞 fw）**：燒壞 fw 後若板子會 autoboot 載入壞 image，在倒數窗 `interactive-open --allow-attached` 搶開 lease → 以 `interactive-send` 連打按鍵（如 space）中斷 autoboot 停在 `=> ` → 再逐字驅動 U-Boot 重燒。lease TX 不受 #130 boot quiet window gate，倒數窗內連打按鍵有效。
- **reboot 後中斷 autoboot（Rust 0.5.3 起，BC-38，issue 325；Python 0.4.x 沒有）**：agent 送出 `reboot` 之後，session 名義上可能仍是 `READY`（非同步 reboot，prompt 立刻回來：`session list` 的 `ready_reconfirm_pending`、`boot_evidence_wait_remaining_s` 或 `boot_quiet_remaining_s` 有值），或是 `RECOVERING`（同步 reboot，daemon 在 quiet 中被動等待、還沒有起登入）。這段開機週期內 `interactive-open --allow-attached` 直接授予救援 lease：回 `recovery_mode: true`、`boot_interrupt: true`，期限上限 120 秒，不看 RX 尾行，不必等 banner 或倒數行出現。完整流程：
  1. `serialwrap cmd submit --selector COM0 --cmd reboot` 回來後，立刻 `serialwrap session interactive-open --selector COM0 --allow-attached --timeout 120`，確認回應帶 `boot_interrupt: true`。
  2. 以 `serialwrap session interactive-send --interactive-id <id> --data enter --encoding key` 每 0.3 秒左右送一次，同時以 `serialwrap session interactive-status --interactive-id <id>` 的 `screen` 看尾行，出現 `=> `／`U-Boot> ` 即停手。之後的 U-Boot banner、autoboot 倒數行、又一次重開機的 banner 都不會撤銷這個 lease，已送出的按鍵不會失效；lease 期間 daemon 不做 READY 再確認、自動重探與 reboot 恢復，不送任何字元，也不判逾時（`cmd submit` 仍回可重試的 `AUTOBOOT_QUIET`，不會因 lease 開太久變成 `READY_UNCONFIRMED`）。
  3. 在 `=> ` 逐字驅動 U-Boot（燒錄、`printenv` 等）。lease 只有 120 秒；不夠時 `interactive-close` 後再 `interactive-open --allow-attached`——close 時板子停在 U-Boot，session 已依第 4 步收斂為 `ATTACHED`，重開的是 ATTACHED 救援 lease（同樣不被 U-Boot 的輸出撤銷）。
  4. `interactive-close`（或到期）的當下（還有 `interactive-send` 在途時等它結束）：板子仍停在 U-Boot prompt → 立即收斂為 `ATTACHED`、`last_error=BOOTLOADER_STUCK` 並鎖定（BC-37），daemon 不送空 Enter；板子已開到 Linux → 照常再確認回 `READY`（READY 再確認與同步 reboot 恢復的期限都自 lease 結束重新起算）。中斷鍵不是 Enter（例如空白鍵）而沒攔到 autoboot 時，關閉 lease 前補送一個 Ctrl-U（`--data $'\x15'`），否則 READY 確認會等到最後一次按鍵後 60 秒（Rust 1.0.0 之後的版本，BC-57）。lease 開著時下 `session recover`：lease 照 DF-20 失效；板子停在 U-Boot 時不帶 `--force` 回 `recovered: false`、`last_error=BOOTLOADER_STUCK`、零 TX，不會把救援鍵送進 U-Boot。同步 reboot 的恢復送第一個空 Enter 之前也先看尾行，已停在 U-Boot 就不送。
  5. 要離開 U-Boot：`interactive-open --allow-attached` 開 ATTACHED 救援 lease，送 `reset`（或 `boot`）加 Enter，`interactive-close`；之後出現 kernel 開機訊息即解除鎖定、自動回 `READY`。
  開機前就開著的一般 lease（例如 `READY` 下沒有開機週期狀態時開的）在 banner 出現時照舊失效（DF-20），舊 `interactive_id` 回 `INTERACTIVE_NOT_FOUND`；救援 lease 開著而 session 已確認回到 `READY` 之後，下一次重開機的 banner 同樣使它失效，要中斷那次 autoboot 請重新 `interactive-open --allow-attached`；human console 60 秒內有鍵入時 human 優先、回 `SESSION_INTERACTIVE_BUSY`，閒置時 human lease 先 stash、回應帶 `soft_preempted: true`；reboot 恢復的登入已在跑時回 `SESSION_RECOVERING`、`READY` 再確認的登入在跑時回 `SESSION_INTERACTIVE_BUSY`（Rust 1.0.0 之後的版本，沒帶 `--allow-attached` 也一樣，BC-58），稍候再開。

## daemon 記錄（issue 171）
- daemon 的啟停、endpoint、取鎖、session 狀態轉移（含原因代碼）、quiet／reconfirm／bootloader 閘門與裝置出現／消失，寫到 stderr 與 `~/.local/state/serialwrap/serialwrapd.log`（`SERIALWRAP_STATE_DIR` 下的 `serialwrapd.log`；0600、超過 4 MiB 改名為 `.log.1`、只留一代）。
- 等級 `SERIALWRAP_LOG_LEVEL`＝`ERROR`／`WARNING`（預設）／`INFO`／`DEBUG`。預設等級下 stderr 與舊版相同；`INFO` 看狀態轉移，`DEBUG` 另記每個 RPC 的 method、耗時、結果與 error_code。
- on-demand：`serialwrap -v daemon start`（`-vv` 為 DEBUG）啟動時帶等級（其他命令的 `-v` 觸發的自動啟動與 `daemon restart` 不帶）；背景 daemon 的 stderr 丟棄，**排查時看記錄檔**。systemd 模式的 stderr 進 journal（`journalctl --user -u serialwrap`），等級改在 unit 環境設定。
- 記錄不含帳密、命令內容、completion_regex、UART 資料與環境變數值；要看 console 內容仍用 WAL／mirror 或 `session log-start`。
- CLI 連不到 daemon 時加 `-v`：錯誤行之後會多一行 `serialwrap: 連線失敗 endpoint=... source=... errno=...`，顯示實際連的 endpoint 與其來源。

## FAQ：開機窗連不到 / broker not ready（#69）
- 先跑 `serialwrap session self-test --selector COM0` 與 `serialwrap session list`，看 `classification`、`state`、`last_error`、`reprobe_attempts`、`reprobe_exhausted`。
- `ATTACHED_NOT_READY` + `last_error=PROMPT_UNAVAILABLE` / `PROMPT_TIMEOUT`：通常是 attach 撞 DUT 開機窗、prompt 尚未出現；daemon 會等 RX 閒置後自動重探，成功會回 `READY`（Rust 0.5.2 起，log 不停時滿 max(30 秒, timeout_s) 就不等閒置重探，同一段連續失敗最多 3 次）。
- `BRIDGE_DOWN` + `DETACHED` + `*_PROMPT_TIMEOUT`：若 device 還在位，daemon 會重新走 attach/probe 路徑。
- `last_error=RX_FLOOD`（#153）：console 正被大量輸出灌爆（session 的 `rx_bytes_last_10s` 超閾 ≥20000B/10s），probe 被洪水淹沒——**不是 console 死了**。self-test 亦回 `classification: "RX_FLOOD"`＋`recommended_action: "wait"`。**等排空勿重建 session**：洪水停止、RX 閒置 3s 後 daemon 自動重探升 `READY`；反覆 recover/attach 只會白等。以 `session list` 的 `rx_bytes_last_10s`／`rx_rate_bps` 觀測排空進度。
- `last_error=TRANSPORT_STALL`（#150）：TX 通、RX 凍——probe 全程連 echo 都沒收到、且 `last_rx_age_s` 已逾 30s。疑似 USB/usbip read-endpoint stall（host `dmesg` 常見 `urb stopped: -32`）。**serialwrap 的 recover／release+attach 無法自復**，需 host 層 USB re-enumeration（`last_error_detail` 附可複製的 authorized 0→1 toggle 指令或 usbipd detach/attach）。**勿先 power-cycle DUT**：也可能是 DUT 斷電/當機，先以 `dmesg` 佐證再動作。
- `last_error=CREDENTIALS_UNRESOLVED`（#140）：profile 宣告了帳密來源（`user_env`／`pass_env`／`env_file`）但解析為空（env_file 缺失／不可讀／缺 key）。這是**終態、不自動重探**——daemon 刻意不再對 login prompt 送空帳密，故反覆 `session recover` 不會成功。**排查**：profile YAML 內的相對 `env_file` 相對 **daemon profile-dir** 解析（systemd-system＝`/etc/serialwrap/profiles/`、pipx/XDG＝`~/.config/serialwrap/profiles/`），**不是** shell CWD 或你的 XDG config——log/WAL 警告會印出實際解析的絕對路徑與原因（不含帳密值）。把帳密檔補到該路徑後，手動 `serialwrap session attach`／`recover`（或重啟 daemon）即重試。
- `minicom_router.sh` 會提示「DUT 可能仍在開機、serialwrap 正在自動重探」；需要阻塞等 READY 時可設 `MINICOM_WAIT_READY=1`。
- 若 `reprobe_exhausted=true` 或等待過久仍未 READY，再手動 `serialwrap session recover --selector COM0`（必要時 `--force`）。
- 懷疑 RX 掉字／狀態被污染：可能是同機多開（two-reader）。`serialwrap daemon status` 的 `multi_open`／`foreign_holders` 欄位與 `serialwrap doctor` 的 `single_daemon` 檢查會掃 `/proc` 報出其他 `serialwrapd` 與 tty 持有者（#101，純偵測）。勿用 `serialwrap daemon start`（systemd 模式會另起非託管 daemon 造成 two-reader）；生命週期用 `serialwrap service ...`。

## 怎麼判斷板子沒反應（BC-43）
- 看 `session list` 的 `last_rx_age_s`（距最後一次收到 UART 資料的秒數），**不要看 `idle_for_ms`**：`idle_for_ms` 取收、送兩者中較近的一次，有人持續打字（或 daemon 在探測）時，就算板子完全沒回應，它仍然很小。
- 閒置的板子本來就可能很久沒有輸出，`last_rx_age_s` 大不代表故障。剛送過命令或按鍵之後 `last_rx_age_s` 仍是 `null`（從沒收過資料）或持續增加，才值得懷疑，再跑 `serialwrap session self-test --selector COM0` 確認。
- `last_tx_age_s` 小不代表真的有位元組送到線上；`last_probe_at` 有值也不代表送過探測。
- Rust 0.5.0 起（與 Python 0.4.x 不同）：`last_tx_at`／`last_tx_age_s` 在任何送出都更新，含登入探測、human 打字、救援鍵（寫出 0 byte 也算）；Python 只在部分路徑更新，其餘時候保留舊值或 `null`。`ATTACHING` 期間就看得到 `vtty`、`attached_real_path`、`rx_*`，但 `session console-attach` 仍回 `SESSION_NOT_READY`，看到 `vtty` 不代表能接。

## Timeout 語意（#123）
- **呼叫端必須自行處理 timeout**：CLI 回 `TIMEOUT` 只代表「CLI 不再等待」，daemon 端操作可能仍在執行、稍後成功（host 過載時尤然）。看到 TIMEOUT 先讀附帶欄位再決定下一步，勿直接重送寫入類命令。
- **長操作自動固定 floor**：`session attach`／`session recover`／`session self-test`／`session console-attach`／`device release`／`device attach`／`session clear`／`session bind` 為 daemon 端阻塞方法（`session console-attach` 的 recover 升級分支可同步跑數十秒）；未指定全域 `--timeout` 時 CLI 自動採固定 45s 的 floor，一般方法維持 5s。顯式指定 `--timeout` 一律照用。floor 為誠實的寬鬆常數——CLI 無從得知 daemon 端 profile 的 `timeout_s`（bcm 類平台常 15s+、多階段 probe），不隨 recover/self-test 的子命令參數縮放（daemon 端對那些參數本就有 2s cap）；仍逾時時改看下一條的診斷欄位與 `session list`。
- **TIMEOUT 錯誤帶診斷欄位**：`daemon_reachable`（1s `health.ping` 探測）分辨「daemon 死亡／斷線」（false → 檢查 daemon／裝置）與「daemon 忙碌」（true → 操作多半仍在跑，稍候以 `session list`／`self-test` 確認結果）；可達時另附 `daemon_busy`（in-flight `commands`／`sessions` 計數）。
- **`--retries N` 僅作用唯讀方法**：只有冪等唯讀白名單（`session list`、`health.*`、`device list` 等查詢類）會在 TIMEOUT／連線失敗／`EMPTY_RESPONSE` 時指數退避重試（0.5s 起 ×2、單次上限 5s）；寫入類（attach／recover／submit…）絕不自動重送。白名單呼叫最壞總耗時約 `(retries+1) × timeout_s + 退避總和`。

## `cmd submit` 的期限語意（非 human 來源；reboot 類命令另有流程）
`--cmd-timeout`（預設 10s）是命令在 broker 內**等多久**，與上節全域 `--timeout`（CLI 等 RPC 的秒數）無關。`line` 與 `background` 共用同一段等待邏輯，`--mode background` **不會**讓命令脫離這些期限（它只是讓輸出可用 `result-tail` 增量取回）。
- **總期限＝`max(--cmd-timeout, --expected-duration)`**。到點還等不到 prompt（或 `--completion-regex`）就進恢復流程——**命令一直有輸出也一樣**。
- **靜默上限＝`min(--cmd-timeout, 30s)`**：以此為窗長，一個等待窗內完全沒有新 RX 即視為靜默，同樣進恢復流程。命令回顯本身算 RX，所以完全靜默的命令約在最後一次輸出後 1～2 個窗長觸發。
- **`--expected-duration <秒>` 只延長總期限，靜默上限不變**；它不會暫停 prompt timeout。只對持續有輸出的命令有用；會靜默的命令（如 `sleep 60`）光加它沒用，仍在 1～2 個窗長內被打斷（預設 `--cmd-timeout 10` 即 10～20s）。持續輸出的長命令：`--cmd-timeout 30 --expected-duration 300`。
- **逾時恢復**：依 profile 的 `timeout_recovery_keys` 順序送鍵；Rust 0.5.1 語言層預設只送 Ctrl-C，`[]` 不送鍵。每個已送按鍵最多等 `min(--cmd-timeout, 2s)` 比對 profile 的 `prompt_regex`。任一次比到 prompt 回 `ok: true`、`error_code: PROMPT_TIMEOUT_RECOVERED`、`partial: true` 與實際 `recovery_action`；若清單用盡仍未恢復，session 轉 `ATTACHED` 並回 `PROMPT_TIMEOUT`。開機靜默窗內不送救援鍵。
- **送哪些鍵看 profile 的 `timeout_recovery_keys`（Rust 0.5.1，BC-09）**：語言層預設與出貨的 `prpl-template` 都是 `[CTRL_C]`。template 省略或設 `null` 時使用預設；target 省略或設 `null` 時繼承 template。明確清單完整覆蓋繼承值，只有列出 `CTRL_D` 才會送 Ctrl-D；`[]` 完全不送鍵。一般 recovery 都會使 deferred human 輸入失效；救不回 prompt 時回 `PROMPT_TIMEOUT`、session 轉 `ATTACHED`。`READY` 時的 `session recover` 使用同一清單。setup 只對管理目錄中缺欄位的 prpl template（包含改名 template）精確補 `[CTRL_C]`；已有值與其他 bytes 保留，降級也不移除此欄位。
- **Ctrl-C 會中斷前景程式；Ctrl-D 落在已登入 shell 的空提示符上＝EOF＝登出**，console 變回 login 畫面、session 要重新登入——所以別讓會靜默的命令走到恢復流程。
- **建議做法**：在板端先用 `command -v setsid` 判斷；有則以 `setsid` 啟動，沒有則使用 `sh` 的 `trap` 忽略 INT／HUP（issue 273）。以下是以 `sleep 5` 模擬工作的可貼上範例，須有 READY 的 COM0 與可寫的板端 `/tmp`；換成實際工作前先確認命令與路徑。每次啟動先清空結果檔，避免誤讀上次結果，不要同時啟動多份使用相同路徑的工作：
  ```bash
  serialwrap cmd submit --selector COM0 --source agent:diag --cmd 'command -v setsid'
  serialwrap cmd submit --selector COM0 --source agent:diag --cmd ': > /tmp/sw-job.rc'
  ```
  每次提交後以回應的 cmd_id 用 `cmd status` 讀取終態與 stdout。確認探測結果後，只擇一執行：

  ```bash
  # 有 setsid
  serialwrap cmd submit --selector COM0 --source agent:diag --cmd 'setsid sh -c '"'"'trap "" INT HUP; sleep 5 >/tmp/sw-job.log 2>&1; echo $? >/tmp/sw-job.rc'"'"' </dev/null >/dev/null 2>&1 &'
  # 沒有 setsid
  serialwrap cmd submit --selector COM0 --source agent:diag --cmd 'sh -c '"'"'trap "" INT HUP; sleep 5 >/tmp/sw-job.log 2>&1; echo $? >/tmp/sw-job.rc'"'"' </dev/null >/dev/null 2>&1 &'
  ```
  反覆提交以下短命令，並以 `cmd status` 讀取每次的終態與 stdout，直到 stdout 第一行是數字狀態碼（工作結束後，板端互動 shell 可能在後面多印一行 `[1]+ Done …`，不要拿整段 stdout 比對）：

  ```bash
  serialwrap cmd submit --selector COM0 --source agent:diag --cmd 'if [ -s /tmp/sw-job.rc ]; then cat /tmp/sw-job.rc; else echo running; fi'
  ```
  0 表示工作成功，非零表示失敗。`cmd submit` 的回應不代表背景工作成功。可讀板端 `/tmp/sw-job.log` 排查。忽略訊號不能保證工作在重開機或其他終止情況下存活。此組範例由測試以真 daemon 與假板逐條執行；實機證據（issue 273，prplOS）只涵蓋不使用 `setsid` 的寫法。

### `--completion-regex`（console 持續吐 log、等不到 prompt 時）
`cmd submit --completion-regex <regex>`（限 `line`／`background`）把「等什麼」從 profile 的 `prompt_regex` 換成呼叫端自訂的完成標記。完整契約見 `docs/command-completion.md`，要點：
- 標記由命令自己印出：**數字 RC 行加獨立 END 行**，兩者**行首錨定**，例如命令尾巴 `rc=$?; printf "__RUN_RC__=%s\n__RUN_END__\n" "$rc"` 配 `--completion-regex '(?m)^__RUN_RC__=[0-9]+\r*\n__RUN_END__\r*$'`（`\r*` 容忍板端 ONLCR 多出的 CR）。命令回顯含字面標記、但沒有數字 RC，才不會被誤當完成。
- **標記每次換 nonce**。regex 只比對本命令送出後的新 RX，不接受 buffer 內歷史標記。
- 限制：最多 1024 UTF-8 bytes、可編譯、**不匹配空串**；否則回 `INVALID_COMPLETION_REGEX`，零 TX、不排隊。
- **只換掉「等什麼」**：總期限、靜默上限、逾時恢復與 partial 語意都不變（Ctrl-C／Ctrl-D 之後仍用 profile 的 `prompt_regex` 判斷）；`reboot` 類命令仍優先走既有 recovery，此參數不生效。
- 非 partial 完成只代表 broker 等到標記，不代表命令成功；呼叫端要自己驗 RC 數值與唯一 payload。

## U-Boot autoboot 保護（boot quiet window，#130）
- 對 DUT 下 `reboot` 後 session 停在 `RECOVERING`／`ATTACHED`、且 `session list` 的 `boot_quiet_remaining_s` 有值：**這是正常的 autoboot 保護**，daemon 正在靜默等 DUT 開機（避免自動 probe 打斷 U-Boot autoboot 倒數把板子卡在 `=> `）。**等它自己回 `READY`**（RX 命中 profile 的 `login_regex`、`prompt_regex`、`boot_done_regex` 任一即解除，三者都不中才等滿 180s），勿反覆下 `session recover`——反覆下也一樣會被 gate 擋下（見下方「保護 gate」一點），不會提早成功，只會浪費時間。
- **`boot_done_regex`（profile 選配欄位，開機完成訊號）**：與 `login_regex`／`prompt_regex` 同列判定，命中即解除 quiet window，不參與登入流程；空字串＝不設。例外：RX 尾行（最後一個非空行）命中該 profile 的 `bootloader_prompts`（如 `=> `）時**不**解除，板子仍視為卡在 bootloader。prplOS 開機停在 askconsole（`Please press Enter to activate this console`），它既不匹配 `login_regex` 也不匹配 `prompt_regex`，要靠 `boot_done_regex` 才不必等滿 180s；出貨的 `prpl-template` 已設。解除 quiet 後仍要經 READY 再確認才放行 agent 命令（見下方「過渡態拒絕」一點）。
  - **舊安裝要手動補**：`serialwrap setup` 不覆寫既有的 `~/.config/serialwrap/profiles/*.yaml`（只有 `setup --force` 會覆蓋，連本機改動一併蓋掉；systemd-system 模式則由 setup 以 sudo 把出貨 profile 複製進 `/etc/serialwrap/profiles`，同名檔會被蓋掉），升級後舊 profile 沒有這個欄位，askconsole 的板子照舊等滿 180s。補法：在對應 template（或 target）加 `boot_done_regex: "Please press Enter to activate this console"`，再 `serialwrap service restart` 讓 daemon 重讀；可先用 `serialwrap profile test --profile <template> --sample <console log>` 離線確認命中（不連 daemon、不碰 UART）。
- **Rust 0.5.1 doctor 的 `profile_template_fields`（BC-08）**：Rust-only advisory，比較出貨資產與單一線上 `profiles/default.yaml` 中共同 template 的頂層 key 是否存在，不比較值或巢狀欄位。結果為 `matched`、`missing_fields`、`not_materialized`、`unavailable` 或 `no_common_templates`；不可比較時此 check 為 `ok=false`，但不改 doctor 整體 `ok` 或 exit code。它不證明 daemon 已載入／重讀 profile。OD-33 gate 依執行前選定的受版控政策精確比對缺漏；不可比較或缺漏集合不相等均 FAIL。p290 的 `p290-template-migration-v1` 僅在管理目錄的 `platform: prpl` template 缺 `timeout_recovery_keys` 時補 `[CTRL_C]`，其他欄位仍依既有方式處理。
- **含重開機的命令一律加 `--expect-reboot`**：broker 只認單獨一條的 `reboot`／`systemctl reboot`／`shutdown -r`／`echo b > /proc/sysrq-trigger`。`firstboot -y && reboot`、`bcm_bootstate 3 && reboot`、`sysupgrade …` 這類串接或自帶重開機的命令，請用 `serialwrap cmd submit --selector COM0 --cmd '<…>' --cmd-timeout <秒> --expect-reboot`（RPC `expect_reboot: true`），它不管命令文字一律走 reboot 路徑（立即 arm quiet window、不送 Ctrl-C／Ctrl-D）；沒帶旗標的串接 reboot 會被當一般命令（不 arm quiet window；shell 不回 prompt 時逾時再送 Ctrl-C／Ctrl-D 打在 autoboot 倒數上，回 prompt 時後續命令會落進正在 shutdown 的系統），submit 回應會附 `CHAINED_REBOOT_WARNING` 提醒。`--cmd-timeout` 要涵蓋 reboot 之前那段命令的耗時；前段超過開機靜默窗（180s）就拆成兩條。旗標不可與 `--mode interactive` 併用（`EXPECT_REBOOT_MODE_UNSUPPORTED`），不繞過 `AUTOBOOT_QUIET`；submit 回應若沒有 `expect_reboot: true` 回聲，代表 daemon 版本過舊而忽略了旗標。
- **命令執行中板子自己重開**（1.0.0 之後的版本）：daemon 確定板子已重開並開完機（停在登入提示或 `boot_done_regex`）就以 `COMMAND_ABORTED_IN_FLIGHT` 結束該命令並再確認 READY，不等命令逾時；指定 `--completion-regex` 的命令照舊等自己的條件。命令做到哪裡不確定，先查板子狀態再決定要不要重下；重開前的輸出用 `serialwrap cmd result-tail --cmd-id <id>` 讀。
- 保護 gate 所有自動 probe/按鍵，**含手動觸發的 RPC**：`session attach`、`session recover`（兩者共用同一個 probe 入口）、`session self-test`（回報 `classification: "AUTOBOOT_QUIET"`）、命令逾時後的強制恢復按鍵，在 quiet window 內都會誠實回報「還在等」而不會送 bytes 進 UART。只有 human console bytes 與 interactive lease TX 永遠不受影響——刻意要進 bootloader（先送 reboot 再於 lease 連打按鍵）仍可行。
- **agent 顯式命令的過渡態拒絕（#139；#162 解除改綁 READY 再確認）**：`cmd submit`／`file push`／`file pull` 僅在「quiet 已 arm 且 session 尚未重新確認 `READY`」的過渡態（疑似板卡自發重開機、state 名義上停 `READY`）拿到**可重試的 `error_code: AUTOBOOT_QUIET`**（submit-time 即回、附 `retry_after_s`；或 queue race 時 `cmd status` 終態帶同碼）——命令未送 UART、零副作用，**等 daemon 重新確認 `READY` 後重送即可**，勿當永久失敗、勿反覆 recover。#162 起 quiet 視窗過期**不等於**放行：gate 由 daemon 的確認 probe（nonce）解除，過渡態可看 `session list` 的 `ready_reconfirm_pending`（pending-only 拒絕的 `retry_after_s` 固定 `5.0`，如實照等即可）。`reboot` 送出後 prompt 立刻回來（prplOS／OpenWrt 的非同步 reboot）時，shell 其實還在關機：daemon 會等到 RX 見到 U-Boot banner（最多 60 秒寬限，`session list` 的 `boot_evidence_wait_remaining_s` 為剩餘秒數）才送確認 probe，這段期間舊 shell 看起來有回應也一樣回 `AUTOBOOT_QUIET`，照等重送即可，勿改用 interactive 硬送。**但重試是有上限的**：再確認逾 300s／5 次仍不成功時，同樣三個命令改回**不可重試**的 `error_code: READY_UNCONFIRMED`（不帶 `retry_after_s`、帶 `recommended_action: "self_test"`，`session list` 的 `ready_reconfirm_failed` 為 `true`）。收到此碼請**停止重試迴圈**，改跑 `session self-test` 取分類——若板子卡在 bootloader 會回 `classification: "BOOTLOADER"` ＋ `recommended_action: "recover_interactive"`（session 的 `last_error` 為 `BOOTLOADER_STUCK`），再以 `interactive-open --allow-attached` 打 `boot` 脫困。刻意進 bootloader 的正路是 `interactive-open --allow-attached`（#114，不受 gate），不要用 `cmd submit --mode interactive`（quiet 內同樣會被拒）。
- 若板子已卡在 bootloader prompt（`=> `／`U-Boot> `）：prpl-template 有 `bootloader_prompts`，用 `serialwrap session interactive-open --selector COM0 --allow-attached` 開 recovery lease 打 `boot` 脫困。
- 若板子會 autoboot 載入壞 image、想**刻意中斷** autoboot（#114；Rust 0.5.3 起 BC-38）：不必等它停在 `=> `——`ATTACHED` 時在倒數窗（RX 見 `Hit any key to stop autoboot`／`U-Boot` banner）、自己送 `reboot` 時在送出後的開機週期內（session 仍是 `READY` 而 `ready_reconfirm_pending` 等有值，或是 `RECOVERING`），即可 `serialwrap session interactive-open --selector COM0 --allow-attached` 開 lease（回應帶 `boot_interrupt: true`），再以 `interactive-send` 連打按鍵中斷 autoboot 停在 `=> ` 後救 fw；完整流程見上方「reboot 後中斷 autoboot」。lease 送鍵不受 boot quiet window gate，banner 與倒數行不撤銷 lease。

## Remote Support 用法（serialwrap remote，ssh-tunnel）

Agent 要從遠端操作本機 UART 時：**在 UART host（daemon 所在機）** 跑一行反向隧道，agent 端照舊用 `--endpoint`。daemon 不重啟、不做預設。

**責任邊界**：`serialwrap remote` 不做 NAT traversal，只在一個**本來就可達**的 SSH target 上管理 forward 的 lifecycle。可達性由外部提供——公網位址、公司 LAN、SSH jump host，或 overlay／private network（Cloudflare Zero Trust、Tailscale、WireGuard、ZeroTier、VPN）皆可。provider 專屬細節寫在 `ssh_config`（host alias、`ProxyJump`）或 `--ssh-opt`，**不要**去找 `--cloudflare`／`--tailscale` 這類旗標，serialwrap 刻意不提供。

```bash
# UART host（有 serialwrapd）：把本機 daemon 反向推到對端（-R 為預設）
serialwrap remote tester@AGENT_OR_RELAY:7777
```

Agent 端連線（依「誰連得到誰」擇一）：

- **direct**（agent host 就是上面 ssh 的對端）：直接
  `serialwrap --endpoint tcp://127.0.0.1:7777 session list`。
  兩端已有 overlay／private network 互相可達時，**即使都在 NAT 後也走這條**——`-R` 直接落在 agent 的 loopback，不需要 relay、不需要成對的 `-L`。
- **agent-pull**（反過來：**agent 連得到 UART host**，例如開發機要連一台在 NAT 後的 bench）：
  **UART host 端什麼都不用跑**，由 agent 主動把對方的 daemon socket 拉回自己的 loopback：
  ```bash
  serialwrap remote -L --remote-socket <UART host 的 serialwrapd.sock> tester@dut:7777
  serialwrap --endpoint tcp://127.0.0.1:7777 session list
  ```
  socket 路徑取自 UART host 上 `serialwrap daemon status` 的值；ssh 帳號要在擁有該 socket 的群組內（0660），否則 forward 建得起來但 `health.ping` 不通、readiness 停在 `starting`。此形狀**只有 `-L`、沒有 `-R`**，不適用「兩端須成對指定同一 `--remote-socket` 路徑」那條（那是 relay 硬化情境的規則）。
- **relay / 雙 NAT（fallback）**（兩端**完全**互不可達，各自對 relay 撥出）：agent 端先
  `serialwrap remote -L tester@RELAY:7777`（回傳 `endpoint`），再用該 endpoint。
  這是「無 overlay、無路由」時的退路，不是跨雙 NAT 的唯一解法。

**`BatchMode=yes` 為強制、`--ssh-opt` 蓋不掉**：不接受任何互動式認證，開隧道當下認證就必須已是非互動的。provider 憑證會過期時（如 Cloudflare Access token），過期會讓 ssh 直接失敗且無有用診斷——無人值守需用 service token 或事先 refresh。

**實例：Cloudflare 當 reachability provider**（雙 NAT、本機不裝 overlay、不自養 relay；agent 在本機、bench 在遠端）——bench 只跑 `cloudflared`、**不跑 `serialwrap remote`**：
- Quick Tunnel（無帳號無網域，hostname 每次重啟換）：bench `cloudflared --config <空檔> tunnel --url ssh://localhost:22`，抄它印出的 hostname（`*.trycloudflare.com`，**去掉 `https://`**——ssh 目標是 hostname 不是 URL）。**`--config` 指空檔不是可選的**：bench 若已跑 Named Tunnel，裸的 `tunnel --url` 會沿用 `/etc/cloudflared/config.yml` 的 `tunnel:`／`credentials-file:`，起出來的是「那條 Named Tunnel 的第二個 connector」而非 Quick Tunnel——照樣印 hostname，但該 hostname 一律 `websocket: bad handshake`，且 production hostname 會被分流到這個 replica。看啟動那行 `Settings: map[...]` 不可含 cred-file。2026-09-21 以 2026.9.1 實跑通過：純 ssh 約 2.4 秒、`remote -L` 一次 `active`（約 2.8 秒）、`cmd submit` 取得真實 UART 輸出。
- Named Tunnel 不開 Access（帳號裡有網域，hostname 固定）：bench 一次性 `cloudflared tunnel login` → `tunnel create <name>` → `tunnel route dns <name> <hostname>` → `~/.cloudflared/config.yml`（ingress `service: ssh://localhost:22`）→ `tunnel run <name>` 或 `sudo cloudflared service install`。兩個實跑坑（2026-09-16，cloudflared 2026.9.1）：`tunnel login` 的瀏覽器頁要**選 zone 再按 Authorize** cert.pem 才落地；`service install` 在 sudo 下 `~` 是 /root 找不到設定，要先把 `config.yml` 與 `<UUID>.json` 搬到 `/etc/cloudflared/` 再 `sudo cloudflared --config /etc/cloudflared/config.yml service install`。

本機兩條路線同一行（`cloudflared` 只是這條 ssh 的 per-connection helper，放 `--ssh-opt`、**不要**寫進 `~/.ssh/config`；`access ssh` 只是子命令名稱、走 Tunnel 就會用到，**不代表**啟用 Access 身份政策）：
```bash
serialwrap remote -L --autossh --remote-socket /run/serialwrap/serialwrapd.sock \
  --ssh-opt=-o --ssh-opt='ProxyCommand=cloudflared access ssh --hostname %h' \
  tester@<hostname>:7777
serialwrap --endpoint tcp://127.0.0.1:7777 session list
```
前提（bench）：sshd 只開金鑰（`PasswordAuthentication no`，hostname 對外可達）、本機公鑰在 `tester` 的 `authorized_keys`、`tester` 在 `dialout`（socket 0660）。`--remote-socket` 取 bench 的 `config.yaml` `socket_path`。**先用純 ssh 驗** `ssh -o 'ProxyCommand=cloudflared access ssh --hostname %h' tester@<hostname> hostname`，通了再接 serialwrap。不開 Access（其瀏覽器 token 會過期、撞 `BatchMode=yes` 靜默失敗）；日後要加請用 service token。完整兩條路線與對照表見 README「實例：以 Cloudflare 當 reachability provider」。

**bench 代號層（#203）**：上面那條長指令可以收成一個代號——一台 bench 一個不變的代號（AnyDesk 形狀）。

```bash
serialwrap connect eit-test                  # 依代號開隧道（內部展開成同一條 remote -L）
serialwrap --bench eit-test session list     # 用代號定址，免帶 --endpoint
serialwrap benches                           # 列代號 + 記住的 endpoint + alive
serialwrap connect eit-test --close          # 拆隧道並清 endpoint 記憶
```

`benches.yaml`（`~/.config/serialwrap/benches.yaml`，`SERIALWRAP_BENCHES_FILE` 可覆寫）每個 bench **五個欄位全部必填**：`target`（`user@host`，**帳號由 host 端自己維護，serialwrap 不推導也不代入當前使用者**）、`remote_socket`（bench 上的 socket 路徑）、`local_port`、`ssh_opts`（字串陣列，原樣傳 ssh）、`autossh`（布林）。loader **拒絕**這五個以外的任何欄位——寫 `cloudflare:`／`tailscale:` 是載入錯誤，schema 在結構上就 provider-neutral（#185）。

endpoint 記憶在 `$XDG_STATE_HOME/serialwrap/benches.state.json`。端點解析優先序 `--endpoint` > `--socket` > `--bench` > config fallback；**未 connect 的代號回明確錯誤、不會靜默 fallback 到本機 daemon**（否則會把命令送錯機器）。

佈署腳本在 `tools/`（provider-specific，刻意不進 CLI）：`tools/bench-issue.sh --domain <domain> <code>`（管理端建 tunnel／設 DNS／產 `handoff/<code>/` bundle／寫 benches.yaml；沒給 domain 即非零退出）、`sudo tools/bench-enroll.sh --bundle <dir>`（bench 端裝 cloudflared／佈署 `/etc/cloudflared`／裝服務／sshd 金鑰限定並 **reload 不 restart**／追加公鑰／跑 CP-1 journal `Registered tunnel connection` 與 CP-2 self-ssh）。bench 端因此**不需要瀏覽器登入、也拿不到管理端的 `cert.pem`**。細節見 README「bench 代號」與「發代號與入列」。

管理：`serialwrap remote`（列隧道）、`serialwrap remote close 7777|all`（拆除）。
回傳 `status`：`active`＝就緒可用；`starting`＝尚未確認（慢速認證／上游未就緒），需再 `remote status` 或重試。

安全：隧道讓對端全權操控 DUT。**只用單租戶／可信 relay**；共享 relay 加 `--remote-socket /path`（遠端改建檔案權限把關的 unix socket）。`-R` tcp 模式若偵測遠端被 `GatewayPorts` 綁到對外，會拒絕（`REMOTE_BIND_UNVERIFIED`）。

### `--remote-socket` 模式：agent 端連線格式與已知落差

硬化後對端**不開 TCP port**，只落地一個檔案權限管控的 unix socket。agent 端連線指令要相應改為：

```bash
serialwrap --endpoint unix:///path/to.sock session list
```

**已知落差**：`serialwrap remote` 回傳 JSON 裡的 `remote_hint` 欄位固定顯示 `tcp://127.0.0.1:<port>`，**不會**因為用了 `--remote-socket` 而更新——照抄會連不上（該 port 根本沒開）。硬化模式下請忽略 `remote_hint`，改用 `unix://` + 該次回傳的 `remote_bind` 欄位組出正確 endpoint。

### 給「隧道對端」agent 的操作提醒

若你是被交接 `--endpoint`（tcp 或 unix）的那一端，而非起隧道的那一端：

- 每筆命令帶 `--source agent:<your-name>`，方便回溯是誰下的。
- 這條隧道等同對端全權操控 DUT／STA（`command.submit`／`file.push`／`daemon.stop` 皆可達，daemon 不做額外身分驗證，安全性完全靠 ssh）。共用硬體時，動作前先 `session self-test` 確認目前狀態、無人在用再下手。
- 隧道是背景 ssh process，不是常駐服務；UART host 重開機或該 ssh process 被殺掉都會讓連線失效。你這端沒有權限重建，遇到 `SOCKET_ERROR` 或連不上時回報給 UART host 那邊的操作者，不要自行嘗試繞過。
- 不要直接碰 `/dev/ttyUSB*`；一切透過 `serialwrap` CLI 走 broker 仲裁（見上方「安全規則」）。

## Event Trigger Engine
用於 UART RX 觸發自動化 handler。**先呼叫 `serialwrap event status`** 確認狀態再 enable/disable，避免假設狀態。
```bash
# 1. 寫 rule 檔案（JSON），含 schema_version/owner/name/kind/selectors/pattern/handler
# 2. 載入
serialwrap event add --file /path/to/rule.json
# 3. 確認狀態（必須在 enable/disable 之前）
serialwrap event status --selector COM0
# 4. 若未啟用，手動啟用
serialwrap event enable --selector COM0
# 5. 查看 fire 記錄
serialwrap event tail --rule-id owner.name -n 20
```
- `auto_enable_com_on_load: true` 的規則在 daemon 重啟後，對具體 COM selector 自動啟用；`selectors: ["ALL"]` 只在 daemon 啟動時展開到當下已知 COM（event engine 啟動早於 device watcher／bootstrap_attach，實務上只含 YAML explicit target），之後熱插或動態偵測的 COM 須手動 `serialwrap event enable --selector COMx`。
- Counter 與 event log 位於 `STATE_DIR/events`（非 tmpfs，主機重開機後保留）；counter 由 disable/delete/reset 清除，daemon 重啟後 counter 保留。

## 透過 UART 推送／拉取檔案
```bash
serialwrap file push --selector COM0 --local ./probe.sh --remote /tmp/probe.sh --source agent:diag
serialwrap file pull --selector COM0 --remote /etc/config/wireless --local ./wireless.bak --source agent:diag
```
- `--remote`／`--local` 必填於 push；pull 省略 `--local` 時寫到 daemon 工作目錄的 `basename(remote)`，回應附 `local_path`。
- `--chunk-size` 預設 512（push）。
- **`file pull` 的時限是「多久沒有進展」（Rust 0.5.3 起，BC-46）**：`--chunk-timeout`（預設 `max(profile timeout_s, 30)` 秒）內只要持續收到這次 pull 的 base64 內容行或開始、結束標記就繼續等；kernel log、prompt 重畫等其他輸出不算進展，停住後 N 秒回 `TRANSFER_TIMEOUT`。沒有指定 `--timeout` 時 CLI 等到 daemon 回覆（最多 630 秒），有指定時照該值；接收階段另有總上限（自送出起 `max(N, 600)` 秒），來源不會結束時也一定結束；預設 N 下 115200 鮑率約 5 MiB 以上會先在 600 秒收到 daemon 的 internal timeout，傳輸隨後以 `TRANSFER_TIMEOUT` 結束、不寫本地檔。Python 0.4.x 仍是總時間、CLI 預設等 5 秒。
- remote 模式下 `--local` 指 daemon 所在 host 的路徑。
- **適用範圍＝小檔（設定檔、腳本、探針等，數十 KB 內）**。UART 115200 baud 的原始上限約 11 KB/s，echo-ACK 節流後更低（1 MB 約 10–17 分鐘）——`file push` 的設計目標本來就不是大檔。
- **大檔走網路通道，不走 UART**：firmware image 這類檔案，只要 DUT 有 SSH／TFTP／HTTP 可達，一律用 SCP／TFTP 傳輸，serialwrap 只負責控制面（以 `cmd submit` 觸發板端的 `scp`／`tftp`／`wget` 並觀察結果）。實測一顆 81 MB image 走 SCP 經 LAN 數秒完成；同一顆走 UART 即使通道完全穩定也需兩小時以上。
- `file push` 用在大檔只能是**確認 DUT 無任何網路通道後**的明確 fallback，並在紀錄裡說明原因。

## 安全規則
- 禁止 Agent 直接寫 `/dev/ttyUSB*` 或 `/dev/ttyACM*`。
- 禁止繞過 broker 自行開多個 serial writer。
- 外部工具需要獨佔 raw device 時，用 `device release` / `device attach` 正式交接（或走 `/dev/ttyMCU` 燒錄端點），**不要**直接 kill daemon 或用 placeholder bind 繞過。
- 長流命令（`logread -f`、`tcpdump`、kernel debug）：`--mode background` 不會讓命令脫離 `--cmd-timeout` 期限，到點（或靜默超過上限）一樣被 Ctrl-C 結束，期間也佔住該 session 的命令佇列。限時抓取可用 `--mode background` 並把 `--cmd-timeout` 設成想抓的時長；要長時間或可能靜默的，改在板上丟背景（見「`cmd submit` 的期限語意」）。
- 每筆自動化命令必填 `--source`，不可省略，確保追蹤性。
- 卡住時先 `serialwrap session self-test`，再決定是否 `serialwrap session recover`（可加 `--force`）。recover 成功恢復 prompt 時回 `ok: true`（附 `error_code: PROMPT_TIMEOUT_RECOVERED`, `partial: true`），表示 session 可繼續使用。
- session 於命令排隊期間發生 recovery/re-attach（掉出 `READY`）時，尚未啟動的排隊命令會被終結為 `status=error`、`error_code=FLUSHED_BY_RECOVERY`（#128）——代表該命令**未執行**，等 session 回 `READY` 後重送即可；執行中的命令不受影響，仍以真實結果收尾。所有 detach 類路徑（含 clear/release/熱拔/re-attach）皆用 `FLUSHED_BY_RECOVERY`；daemon shutdown 則用 `FLUSHED_BY_SHUTDOWN`。Rust 0.5.1 起，排隊中、未送出的命令可在 `READY` 後重送；停機時在途的 `self_test`、`recover`、`interactive open`／`send` 也可能回此碼，bytes 可能已送出，須先確認副作用，不得只憑此碼自動重送（BC-06）。

## `--source` 的語意
`--source`（`cmd submit`／`file push`／`file pull`／`device release`）與 `session interactive-open --owner` 的字串**不只是追蹤標籤**：daemon 用它的**前綴**決定命令逾時（沒等到 prompt）時怎麼處理。

| 前綴 | 歸類 | 命令逾時時 |
|------|------|-----------|
| `agent:<名>`；`agent`、`codex` 等其他任何字串 | agent | 依 profile 的 `timeout_recovery_keys` 順序送鍵（語言層預設只有 CTRL-C）；boot quiet window 內不送按鍵，且 `cmd submit`／`file push`／`file pull` 會被 `AUTOBOOT_QUIET` 擋下 |
| RPC 原始輸入恰為 bare `human`／`human:` | 正規化為 `human:cli`；依 OD-74 為 human | **不送任何按鍵**，命令逾時升級成 interactive lease；此來源可通過 human gate |
| 明寫 `human:<名>`（包括 `human:cli`） | 顯示分類仍為 human；依 DF-02 為 agent | 逾時與 boot quiet gate 都照 agent 處理；不可用 `source_class` 或正規化結果授權 |
| `system`、`system:*` | 保留 | daemon 內部（強制恢復、self-test、登入探測）專用，外部呼叫回 `SOURCE_RESERVED` |

- 自動化一律用 `agent:<名>`。只有 RPC 原始輸入恰為 bare `human`／`human:` 才按 OD-74 取得 human gate 與逾時行為；明寫 `human:<名>` 仍依 DF-02 作 agent 行為，即使其顯示分類為 `human`。
- **bare `human`（沒冒號）與 `human:`（沒名字）會正規化為 `human:cli`**；成功回應帶 `source`（正規化後的值）與 `source_normalized_from`（原始輸入）。正規化只提供追蹤資訊，不作權限依據。前綴不分大小寫；`session interactive-open --owner` 使用不同規則，不將 bare `human` 正規化或授予 human 權限。
- `system`／`system:*`（不分大小寫）會被 CLI 與 daemon 兩端拒絕：`error_code: SOURCE_RESERVED`，回應帶 `reserved_prefix` 與 `hint`，命令不入列、不送 UART。`systemd:x` 之類只是長得像的字串不受影響。
- 其他沒見過的前綴（`codex`、`cli`、`agent`、`agent-A`…）維持 agent 行為，不報錯。打錯 `agent:` 不會被攔——為了追蹤性仍請照 `agent:<名>` 寫。
- 想確認顯示分類：`cmd submit` 的回應與 `cmd status` 的 `command` 記錄帶 `source_class`（`human`／`agent`）。它是顯示欄位，不代表授權結果。

## stdout 混入 prompt 的排查（issue 271、273）

stdout 結尾出現 `user@host:/` 等 prompt 殘片，或輸出與 prompt 黏在同一行時，先確認**執行中 daemon 實際載入的 profile 目錄**：檢查其啟動參數 `--profile-dir`、啟動環境與監管服務設定；systemd-system 常見為 `/etc/serialwrap/profiles/`，不應假設目前 shell 的設定就是 daemon 使用的設定。再檢查該 target 的有效 `prompt_regex`，target 設定可覆蓋 template；舊的未錨定規則可能只匹配 prompt 尾端，留下前綴。自行維護的 target YAML 需自行更新並依部署方式重新載入。輸出結尾沒有換行的處理已於 Rust 0.5.1 修正（issue 271）；若仍異常，保留原始輸出和有效 profile 供排查。

## 短命令原則（Best Practice）
- **避免 heredoc**：heredoc 經 UART 傳輸時容易遺失字元或打亂 prompt，改用 `echo ... > file` 分步寫入。
- **單行盡量短**：每條命令控制在 2 KB 以內；UTF-8 位元組 > 4 KB 會 warning、> 16 KB 會被 reject（`CMD_TOO_LONG`）。命令不得含 `\n` 換行字元，否則回 `CMD_CONTAINS_NEWLINE`。broker 不截斷；但 broker 上限與 target 端 tty line buffer（常見 4096 bytes）的物理單行限制是兩回事，過長單行仍可能在 target 端被截斷。Rust daemon 中，profile 設了 `max_console_line_chars` 的 session，超過的 `cmd submit` 在提交時就回 `CMD_TOO_LONG`（零 TX，`limit` 為該 profile 的值）；收到時縮短命令，或把內容寫成腳本 `file push` 上去再執行。broker 的全域上限（4 KB warning／16 KB reject）可由 `serialwrap daemon status` 的 `limits` 欄位執行期查詢，不需硬編碼；profile 的 `max_console_line_chars` 不在 `limits` 中，以 profile 設定為準。
- **避免 base64 inline**：不要將整個檔案 base64 編碼塞進 `cmd submit`。小檔（數十 KB 內）改用 `serialwrap file push`；firmware image 這類大檔在 DUT 有網路通道時一律走 SCP／TFTP，不要交給 `file push`（界線見「透過 UART 推送／拉取檔案」）。
- **長命令拆分**：管線命令過長時，先寫成 script 檔再 `source` 或 `sh /tmp/script.sh`。
- **長命令**：`--expected-duration <秒>` 只延長總期限、不延長靜默上限（見「`cmd submit` 的期限語意」）；會靜默的長命令依上節先檢查 `setsid`，或使用不依賴它的 `trap` 替代寫法，再用短命令輪詢。
- **line vs background**：`line` 命令直接看 `cmd status`，不要用 `cmd result-tail`（那是給 `background` capture 用的）。

## 最小可用範例
```bash
serialwrap daemon status
serialwrap session self-test --selector COM0
serialwrap cmd submit --selector COM0 --cmd 'ifconfig' --source agent:diag --mode line --cmd-timeout 10
serialwrap cmd status --cmd-id <cmd_id>
serialwrap cmd submit --selector COM0 --cmd 'logread -f' --source agent:diag --mode background --cmd-timeout 300
serialwrap cmd result-tail --cmd-id <cmd_id> --from-chunk 0 --limit 100
serialwrap log tail-raw --selector COM0 --limit 200   # latest 模式（預設）：最新 200 筆；--from-seq N 走 range 增量
serialwrap wal current-seq
serialwrap device release --selector COM0 --source agent:flash --reason "flash MCU"
serialwrap device attach --selector COM0
serialwrap mcu status
```

## CLI 效能比較（Rust vs Python，僅 Linux／WSL）
比較 Rust CLI 與 Python CLI 的暖快取往返（`daemon status`）。兩邊連同一個隔離的拋棄式 Python daemon，差距幾乎都來自 CLI 本身。

- **需要 repo checkout**：量測工具 `scripts/rust/bench_cli_roundtrip.py`、Python CLI 與 `serialwrapd.py` 都只在 repo 裡，安裝版沒有。
- **對外引用的數字用 release build，並標明 build 種類**：`cargo build --release -p sw-cli` 產生的 `target/release/serialwrap`，或正式 bundle 的 `bin/serialwrap`。`mkbundle.sh --dev` 預設是 debug build；交錯實測 p50 只慢約 1.1 倍，但它不是發布版的 binary。
- **不碰 production**：daemon 與量測都以 `env -i` 執行，state／socket 全部在暫存目錄，by-id 目錄是空的，不會開任何裝置；結束或中斷時關閉 daemon 並刪除暫存目錄。
- **怎麼讀數字**：有背景負載時絕對值會偏高，看倍數。WSL2 會被工具判為 `NOT_STANDARD_ENV`，只能當開發參考；正式判定（規格 §1.2）要在 Linux 原生環境量。
- 只量 CLI。WAL、rotate、console 回顯屬於 daemon 效能，這支腳本量不到。

存成 `bench-cli-compare.sh` 後執行 `bash bench-cli-compare.sh <repo> <Rust CLI> [輸出目錄]`；`ROUNDS` 可調輪數（預設 3 輪，每輪每個 CLI 200 次，兩邊交錯）：

```bash
#!/usr/bin/env bash
set -u
repo=$(realpath "$1"); rust=$(realpath "$2"); out=${3:-$(mktemp -d)}; rounds=${ROUNDS:-3}
mkdir -p "$out"; out=$(realpath "$out")
base=$(mktemp -d "${XDG_RUNTIME_DIR:-/tmp}/swcmp.XXXXXX"); d=$base/d; pid=  # AF_UNIX 路徑長度有限
mkdir -p "$d"/{home,state,run,config,blog,events.d,events-rt,by-id,by-path,profile}
cleanup() {
  if [ -n "$pid" ]; then kill "$pid" 2>/dev/null; sleep 1; kill -9 "$pid" 2>/dev/null; fi
  rm -rf "$base"
}
trap cleanup EXIT; trap 'exit 130' INT TERM HUP
iso=("PATH=$PATH" "LANG=C.UTF-8" "HOME=$d/home" "SERIALWRAP_STATE_DIR=$d/state"
  "SERIALWRAP_RUN_DIR=$d/run" "SERIALWRAP_CONFIG_DIR=$d/config" "SERIALWRAP_WAL_DIR=$d/state/wal"
  "SERIALWRAP_LOG_DIR=$d/blog" "SERIALWRAP_EVENTS_DIR=$d/events.d"
  "SERIALWRAP_EVENTS_RUNTIME_DIR=$d/events-rt" "SERIALWRAP_BY_ID_DIR=$d/by-id"
  "SERIALWRAP_BY_PATH_DIR=$d/by-path")
cd "$repo" || exit 1
env -i "${iso[@]}" python3 serialwrapd.py --profile-dir "$d/profile" --socket "$d/s.sock" \
  --lock "$d/s.lock" >"$d/daemon.out" 2>"$d/daemon.err" &
pid=$!
for _ in $(seq 1 100); do [ -S "$d/s.sock" ] && break; sleep 0.1; done
[ -S "$d/s.sock" ] || { echo "daemon 未就緒" >&2; tail -3 "$d/daemon.err" >&2; exit 1; }
for r in $(seq 1 "$rounds"); do
  for spec in "rust:$rust" "python:$repo/serialwrap"; do
    env -i "${iso[@]}" python3 scripts/rust/bench_cli_roundtrip.py --cli "${spec#*:}" \
      --endpoint "$d/s.sock" --platform linux --json-out "$out/${spec%%:*}-$r.json" >/dev/null 2>&1
  done
done
python3 - "$out" <<'PY'
import glob, json, math, sys
stats = {}
for name in ("rust", "python"):
    samples, gates = [], set()
    for path in sorted(glob.glob(f"{sys.argv[1]}/{name}-*.json")):
        report = json.load(open(path, encoding="utf-8"))
        if not report.get("ok"):
            sys.exit(f"{path}: 量測失敗（{report.get('gate')}）")
        samples += report["samples_ms"]
        gates.add(report.get("gate"))
    if not samples:
        sys.exit(f"{name}: 沒有樣本")
    samples.sort()
    rank = lambda p: samples[math.ceil(p / 100 * len(samples)) - 1]
    stats[name] = (samples[0], rank(50), rank(95))
    print(f"{name:7} n={len(samples)} min={samples[0]:.1f} p50={rank(50):.1f} p95={rank(95):.1f} ms {sorted(gates)}")
rust, python = stats["rust"], stats["python"]
print(f"倍數    min={python[0] / rust[0]:.1f} p50={python[1] / rust[1]:.1f} p95={python[2] / rust[2]:.1f}")
print(f"原始報告：{sys.argv[1]}")
PY
```

## 停止診斷（issue 228）

RX STALL（`TRANSPORT_STALL`）只表示疑似無 RX，與停止行程卡在核心 D state 分開處理。監管停止失敗的 `stop_diagnostics` 及 doctor 的殘留行程說明含 state、wchan 與 SIGKILL 證據；權限不足或 Windows 不支援 proc 時為未知。殭屍與讀取途中消失為已停止，原結束碼不變；on-demand `daemon stop` 仍不等待退出。D 等待解除前再送 SIGKILL 無效，不能靠反覆 kill 或另起 daemon 根治。

systemd 停止診斷依 proc cgroup 的實際 unit 與 system／目前使用者 manager 範圍選取目標（含無參數 ExecStart），不依顯式 socket 推測另一個 daemon。停止前保留 PID 與建立時間，快照前後核對；PID 重用視為原行程已停止，無法證明身分則標未知。原生 Windows 沒有 proc 證據，維持明確降級。

依 `docs/serialwrap-spec.md`「停止診斷與復原」先確認正確裝置；WSL USB/IP 才由 Windows 擁有者執行 usbipd detach／attach，確認重新列舉與舊 PID 退出後再啟動。必要時先保存工作再執行 `wsl --shutdown`，它會關閉所有 WSL 發行版。原生 Windows 不套用 Linux D state 判讀。真實 USB/IP 故障、硬體復原及 Windows 原生尚未在實機驗證；不要把重置完成當作已恢復。

## Windows USB 排除與 WSL 交接（Rust 0.5.3，issue 322）

- Windows `config.yaml` 的 `windows.exclude_usb` 為清單，每筆可填 `vid_pid: "10c4:ea60"`、`serial`、`location`；同筆 AND、多筆 OR，值不分大小寫。空筆、未知鍵或錯誤型別整筆忽略並 WARNING；設定後重新啟動 Windows daemon。無設定沿用原有接管。 USB 反查先核對目前在場的 PnP instance，忽略離線歷史 PortName；在場清單不可讀時維持未知。doctor 與 daemon 共用含 serial_console 兩端的有效 COM 排除集合，登錄失敗仍揭露排除設定警告。
- `session list` 的選填 `usb` 與 doctor 裝置項的 `usb_devices` 提供 VID:PID、instance 以對照 `usbipd list`。`usb_excluded` 為排除 COM，`usb_warnings` 為格式警告；`usb_unknown` 表示未知身分仍自動接管，不代表排除成功。非 Windows 不輸出這些欄位。位置比對登錄 LocationInformation，無序號的 CH340 不可依生成的 instance 當序號匹配。
- 交給 WSL：Windows 先 `serialwrap device release --selector <Windows-session>`，新增排除並重新啟動 Windows daemon，再 `usbipd attach --wsl --busid <BUSID>`。已排除、沒有 session 時略過 release。
- 還給 Windows：`usbipd detach --busid <BUSID>`，移除排除並重新啟動 Windows daemon，再對保留的 RELEASED session `serialwrap device attach --selector <Windows-session>`。全新裝置可自動接管。兩端的 session selector 不一定等於實體 COM。
- 同一個 COM 號換成另一塊板（在場的 USB 裝置清單改變）時，下一次掃描就會重新辨識並套用規則；只有修改 `exclude_usb` 設定才須重新啟動 daemon。

## 錯誤碼與 last_error 處置目錄（自動產生；勿手改）

本節由 `python3 -m tools.contracts skill-section` 依 `contracts/error_codes.yaml` 與 `contracts/session_last_errors.yaml` 產生；`error_code` 與 session `last_error` 是兩個不同命名空間。修改請改 `contracts/` 後重新產生。

### RPC／CLI error_code

<!-- BEGIN: generated-fact marker="error-codes" -->
| code | 介面／平台 | 可重試 | 意義 | Agent 處置 |
|---|---|---|---|---|
| `ALIAS_NOT_FOUND` | rpc／posix、windows | 修正參數後 | 要移除的 alias 不存在 | 以 session list 確認 alias 名稱後再重試 |
| `AUTOBOOT_QUIET` | rpc、rec／posix、windows | 是 | session 名義為 READY，但 boot quiet 視窗進行中或 READY 再確認尚未完成 | command.submit／file.* 直接拒絕依 retry_after_s 等待後重送；execute-time command.get 紀錄未帶 retry_after_s 時每 5 秒重試 |
| `BASE64_DECODE_FAILED` | rpc／posix、windows | 視情況 | 擷取到的 base64 內容無法解碼 | 檢查目標端 base64 工具與擷取內容後再重試 |
| `BENCH_ENDPOINT_NOT_REMEMBERED` | cli_local／posix、windows | 修正參數後 | --bench 指定的 bench 尚未以 connect 記住 endpoint | 先執行 serialwrap connect 記住該 bench 的 endpoint 後再重試 |
| `BENCH_STATE_IO_ERROR` | cli_local／posix、windows | 視情況 | benches.state.json 讀寫失敗（OS 錯誤） | 檢查 benches.state.json 的權限與磁碟狀態後重試 |
| `CHECKSUM_MISMATCH` | rpc／posix、windows | 視情況 | 傳輸後 md5 校驗值不符 | 重新傳輸；若持續不符，檢查來源檔與目標端儲存狀態 |
| `CHECKSUM_VERIFY_FAILED` | rpc、cli_local／posix、windows | 視情況 | 目標端 md5sum 無回應或無法擷取校驗值 | 確認目標端具備 md5sum 工具後重試；若為 setup bundle 驗證失敗則確認 release manifest 與 bundle 檔案完整性 |
| `CMD_CONTAINS_NEWLINE` | rpc／posix、windows | 修正參數後 | 命令字串含換行字元，拒絕送入 UART | 移除命令中的換行並以單行命令重送 |
| `CMD_NOT_CANCELABLE` | rpc／posix、windows | 否 | 命令已是 done 或 error 狀態，無法取消 | 改以 command.get 讀取既有結果，不需取消 |
| `CMD_NOT_FOUND` | rpc／posix、windows | 否 | cmd_id 不存在（已被淘汰或從未提交），或 result_tail 無法取得該命令的結果 | 確認 cmd_id 來源；命令紀錄只保留有限筆數，紀錄不存在不代表命令未執行，不得因此重送；先以 session self-test、log tail 或 WAL 查證目標狀態，是否重新執行由操作者決定 |
| `CMD_TOO_LONG` | rpc／posix、windows | 修正參數後 | 命令的 UTF-8 長度超過硬上限 16384 bytes，或超過 session profile 的 max_console_line_chars（console 單行上限，不含結尾換行），拒絕提交；limit 為實際套用的上限 | 縮短命令內容；limit 是 profile 的 console 單行上限時，做不到就把內容寫成腳本，以 file push 傳到 target 後執行。超過 4096 bytes 的軟上限仍會成功，但會附 CMD_LENGTH_WARNING 警告（非錯誤碼） |
| `COMMAND_ABORTED_IN_FLIGHT` | rpc、rec／posix、windows | 否 | 已確認至少寫出 1 byte 後，因 release 或 recovery 而中止，或命令執行中板子已重開（Rust，BC-55）；file.push／file.pull 為傳輸已寫出至少 1 byte 後，因 drain、世代過期或取消而中止（OD-62） | 命令已送出部分或全部：勿重送；先以 session self-test 確認目標狀態；file.push 另需確認 remote_path 與 /tmp/.sw_upload_* 後再決定是否重新傳輸 |
| `COMMAND_FAILED` | rec／posix、windows | 否 | 命令結果為 ok:false 但未帶 error_code 時的後備碼 | 視為失敗，先以 session self-test 確認狀態 |
| `CONSOLE_LINE_LIMIT_TOO_SMALL` | rpc／posix、windows | 否 | profile 的 max_console_line_chars 太小，放不下傳輸必要的命令 | 調大 profile 的 max_console_line_chars 後重試 |
| `CONSOLE_NOT_FOUND` | rpc／posix、windows | 否 | 指定的 console client_id 不存在 | 以 console list 取得現存 client_id 後再操作 |
| `DAEMON_ALREADY_RUNNING` | proc／posix、windows | 否 | daemon 啟動時發現同一實例鎖已被持有，或 socket 已可連線（非 JSON 回應，以 stderr 行與 exit 2 表示） | 勿重複啟動；以 serialwrap daemon status 確認既有實例 |
| `DAEMON_ALREADY_RUNNING_ELSEWHERE` | cli_local／posix | 否 | /proc 發現另一個 serialwrapd 綁定不同 socket（未使用 --force-spawn） | 改用既有 daemon 的 socket，或先停止另一個實例後再啟動 |
| `DAEMON_BINARY_NOT_FOUND` | cli_local／posix、windows | 修正參數後 | Windows 後端找不到 serialwrapd 可執行檔 | 確認 serialwrapd 已正確安裝且位於預期路徑後重試 |
| `DAEMON_EXITED` | cli_local／posix、windows | 視情況 | spawn 後 daemon 行程在就緒前即退出 | 查看 daemon 的 stderr 並排除原因後再執行 daemon start |
| `DAEMON_NOT_READY` | cli_local／posix、windows | 視情況 | spawn 後等待時間內 health.ping 未成功 | 以 serialwrap daemon status 確認是否已就緒；未就緒時檢查 daemon 行程，勿盲目重複 spawn |
| `DEVICE_ALREADY_BOUND` | rpc／posix、windows | 修正參數後 | 指定的 by_id 已綁定到其他 session | 以 session list 確認該裝置目前所屬 session，改用其他 by_id 或先解除既有綁定 |
| `DEVICE_NOT_BOUND` | rpc／posix、windows | 修正參數後 | session 未設定 device_by_id，無法 attach | 先以 session.bind 綁定裝置後再 attach |
| `DEVICE_NOT_FOUND` | rpc／posix、windows | 視情況 | 指定的裝置或 selector 解析不到對應裝置 | 以 device list 確認裝置在線且 by_id 正確，裝置出現後再 attach |
| `DEVICE_NOT_PRESENT` | rpc／posix、windows | 視情況 | by_id 不在目前的裝置清單中（未插入或尚未列舉） | 確認裝置已插入且 device list 可見後重試 |
| `DEVICE_STILL_HELD` | rpc、cli_local／posix、windows | 視情況 | UART 獨占開啟或 holder 預檢確認裝置仍被占用 | 等待已識別的外部持有者釋放後重試；force 只略過開檔前預檢，不會繞過實際開檔或鎖後 holder 掃描 |
| `DRAIN_STALLED` | rpc／posix、windows | 否 | device.release 的 drain 超過 3000 ms 仍無成功 handle 關閉回條，或收到 handle_closed=false 失敗回條（後者可立即回應） | 不要重開或讓外部工具開啟該裝置；依呼叫端等待上限輪詢 session get_state，只有 state 為 RELEASED 才交接；上限到期仍為 RECOVERING 時停止輪詢並交由操作員檢查 daemon／handle；再次 device release 不會加速完成 |
| `ECHO_ACK_UNSUPPORTED` | rpc／posix、windows | 修正參數後 | ack_mode 為 echo，但 bridge 不支援 echo 節流送出 | 改用其他 ack_mode 重試 |
| `EMPTY_RESPONSE` | cli_client／posix、windows | 視情況 | 連線已關閉但未收到任何一行回應 | 僅白名單唯讀方法可由 CLI 重試；其他方法先以 health.ping 確認 daemon 狀態 |
| `ENV_FILE_SOURCE_FAILED` | cli_local／posix、windows | 修正參數後 | env 檔以 bash -lc source 執行失敗（非 0 退出），或 Windows 讀取檔案時發生 OS 錯誤 | 確認 env_file 路徑與內容後重試 |
| `EXCEPTION` | rpc_frame／posix、windows | 否 | handler 拋出未預期例外，framing 層以 message 回傳（回應無 version） | 視為結果不明：先以 command.get 或 session get_state 確認狀態，不可假設未執行而直接重送 |
| `EXPECT_REBOOT_MODE_UNSUPPORTED` | rpc、cli_local／posix、windows | 修正參數後 | expect_reboot=true 與 interactive lease 按鍵模式不相容 | 移除 --expect-reboot 或改用 line／background 模式 |
| `FLASHING_BUSY` | rpc、rec、cli_local／posix、windows | 是 | session 處於 FLASHING 或 flash 臨界區，命令或操作被拒；Rust phase 包含 update_safety_check、supervision_set_safety_check | 等待燒錄結束（session 回到 ATTACHED 或 READY）後再重試 |
| `FLASH_TARGET_IS_CONSOLE` | rpc／posix、windows | 修正參數後 | 燒錄目標是可下命令的 console 裝置，且未指定 force，拒絕執行 | 改選非 console 的燒錄目標；此碼目前 production 不可達，僅作為契約保留 |
| `FLUSHED_BY_RECOVERY` | rpc、rec／posix、windows | 是 | 命令尚未執行即因 recovery 或 detach 被清空（未送出，可在 READY 後重送）；file.push／file.pull 為傳輸尚未寫出任何 byte 即因 drain、世代過期或取消而中止（OD-62） | 確認 session 已回到 READY 後才可重送 |
| `FLUSHED_BY_SHUTDOWN` | rpc、rec／posix、windows | 視情況 | daemon 停止時，尚未執行的排隊命令被清空（未送出）；在途的 session.self_test、session.recover、session.interactive_open 與 session.interactive_send 可能已送出 bytes，須依裝置狀態確認實際副作用；原子交接凍結後的有副作用 RPC 回 reason:"handoff_frozen" | 確認操作類型：排隊中且尚未送出的命令，待 daemon 重新啟動並確認 session 為 READY 後可重送；在途操作可能已送出 bytes，須先確認實際副作用，不得只憑此錯誤碼自動重送 |
| `FORCE_RECOVER_TIMEOUT` | rpc／posix、windows | 視情況 | 強制 recover（clear 後重新 attach）在 10 次、每次 1 秒的窗口內未達 READY | 以 session get_state 確認目前狀態後，再決定重試 recover 或處理裝置 |
| `INTERACTIVE_EXPIRED` | rpc／posix、windows | 否 | 互動 lease 已逾時失效 | 重新 interactive open 取得新的 lease 後再送出 |
| `INTERACTIVE_NOT_FOUND` | rpc／posix、windows | 否 | interactive_id 不存在，或 lease 狀態已不是 active | 重新 interactive open 取得 interactive_id |
| `INTERNAL_ERROR` | cli_local／posix、windows | 否 | CLI 本地流程發生未預期例外；Rust CLI phase 包含 service_disable、service_enable、service_restart_enable、autostart_lock、update_journal、update_autostart_hold、update_autostart_release、install_recover、update_start_and_verify | 回報例外訊息；勿假設操作已失敗而重送寫入型命令 |
| `INVALID_ARGS` | rpc、cli_local／posix、windows | 修正參數後 | 參數缺漏或型別／值不合法（RPC 分派或 CLI 參數驗證） | 依 CLI 或 RPC 說明修正參數後重送 |
| `INVALID_BENCH_CONFIG` | cli_local／posix、windows | 修正參數後 | benches.yaml 驗證失敗 | 修正 benches.yaml 的欄位後重試 |
| `INVALID_BENCH_STATE` | cli_local／posix、windows | 修正參數後 | benches.state.json 結構錯誤 | 檢查 benches.state.json 內容，結構損壞時需人工修復後重試 |
| `INVALID_COMPLETION_REGEX` | rpc、rec、cli_local／posix、windows | 修正參數後 | completion_regex 驗證失敗（空字串、超過 1024 bytes、無法編譯，或可匹配空字串） | 修正 completion_regex 後重送 |
| `INVALID_ENDPOINT` | cli_client、cli_local／posix、windows | 修正參數後 | endpoint 格式錯誤（tcp 缺 host 或 port、unix 路徑非絕對、未知 scheme） | 改用 tcp://host:port 或絕對 unix socket 路徑格式後重試 |
| `INVALID_EXPECT_REBOOT` | rpc、cli_local／posix、windows | 修正參數後 | expect_reboot 必須為布林值或 null；字串、整數等不做真值轉換 | 以 --expect-reboot 開啟旗標或省略旗標，不要傳字串／整數 |
| `INVALID_JSON` | rpc_frame／posix、windows | 修正參數後 | 該行不是合法 JSON，連線保持並續讀下一行（回應無 id 與 version，且為非緊湊分隔符） | 修正請求的 JSON 格式後重送 |
| `INVALID_METHOD` | rpc_frame／posix、windows | 修正參數後 | 請求的 method 欄位不是字串（回應保留 id，無 version） | 以字串形式的 method 重送 |
| `INVALID_REQUEST` | rpc_frame／posix、windows | 修正參數後 | 請求 JSON 不是 object（回應無 id 與 version，且為非緊湊分隔符） | 以 JSON object 格式重送 |
| `INVALID_RESPONSE` | cli_client／posix、windows | 否 | daemon 回應不是合法 JSON，或解析後不是 object | 勿直接重送寫入型命令；先以 health.ping 與 session get_state 確認 daemon 與 session 狀態 |
| `INVALID_RULE_SCHEMA` | rpc／posix、windows | 修正參數後 | 事件規則的 schema 驗證失敗 | 依 schema 修正 rule 欄位後重送 event.rule_set |
| `INVALID_TARGET` | cli_local／posix、windows | 修正參數後 | remote target 不是 [user@]host:port 格式，或 port 超出範圍 | 修正 target 格式後重試 |
| `LOCAL_FILE_NOT_FOUND` | rpc／posix、windows | 修正參數後 | daemon 端看不到 local_path（以 daemon 身分判斷檔案是否存在） | 確認路徑存在且 daemon 具讀取權限後重試 |
| `LOG_OPEN_FAILED` | rpc／posix、windows | 視情況 | session log 檔案開啟失敗（OS 錯誤） | 檢查 log 目錄權限與磁碟空間後重試 |
| `METHOD_NOT_FOUND` | rpc／posix、windows | 否 | method 不存在 | 改用 serialwrap 支援的 method 名稱重送 |
| `MOVE_FAILED` | rpc／posix、windows | 視情況 | mv 之後未見 sentinel，無法確認檔案搬移結果 | 先確認目標檔與暫存檔狀態，再決定是否重試 |
| `MOVE_TIMEOUT` | rpc／posix、windows | 視情況 | mv 之後 prompt 逾時，搬移結果不明 | 先確認目標檔與暫存檔狀態，再決定是否重試 |
| `NEEDS_SUDO` | cli_local／posix | 修正參數後 | systemd-system 的 start、stop 或 restart 未帶 --with-sudo | 加上 --with-sudo 後重試（提權動作需人工確認） |
| `NOT_READY` | rpc／posix、windows | 視情況 | session 為 command-capable 且狀態非 READY／ATTACHING，又無 last_error 可回報；SC-34 起 session.attach 改回 SESSION_NOT_READY | 此碼目前 production 不可達，僅作為契約保留；session.attach／session.recover 失敗時請讀取頂層 last_error 並依該值的處置指引操作 |
| `NO_ACTIVE_CAPTURE` | rpc／posix、windows | 否 | session 沒有進行中的 log capture | 確認是否已執行 log start；若無進行中的 capture 則無需 stop |
| `NO_SYSTEMD` | cli_local／posix、windows | 修正參數後 | on-demand 或未知的監管模式下呼叫 service 管理動作 | 依 supervision_mode 改用正確的 daemon 管理方式（on-demand 使用 daemon start 與 daemon stop） |
| `PROFILE_IS_EXPLICIT` | rpc／posix、windows | 修正參數後 | session 的 profile 來源為 yaml-target，不可 pin 或 unpin | 改為修改 YAML target 設定，而非使用 pin 或 unpin |
| `PROFILE_NOT_COMMAND_CAPABLE` | rpc／posix、windows | 否 | session 為 ATTACHED 且非 passthrough 的 profile 不支援命令（command_capable 為 false），或 file.push／file.pull 的目標為 passthrough（任何狀態） | 命令使用 command-capable profile；passthrough 檔案傳輸改用互動 console |
| `PROFILE_RELOAD_CONFLICT` | rpc／posix、windows | 修正參數後 | profile candidate 與既有 owner 或 session 上限衝突 | 依 session 與檔案清單排除 ownership 衝突後再 reload |
| `PROFILE_RELOAD_INVALID` | rpc／posix、windows | 修正參數後 | profile 讀取、解析、驗證或建立新 target 失敗 | 修正回報的檔案與原因後再 reload |
| `PROMPT_TIMEOUT` | rpc、rec／posix、windows | 否 | 命令逾時且未達完成條件；Rust 依有效 profile timeout_recovery_keys 救援，語言層預設只送 CTRL-C，passthrough 維持 READY 且不送救援按鍵 | 命令結果不明：先以 session self-test 與 session get_state 確認狀態，再由操作者決定是否重送 |
| `PROMPT_TIMEOUT_FORCE_RECOVERED` | rpc／posix、windows | 否 | session.recover 的設定救援鍵未恢復 prompt 後，經 force clear 與重新 attach 成功（ok:true 回應，非失敗）；空清單時直接進入此路徑 | 命令已執行，勿重送；以 session get_state 確認當前狀態 |
| `PROMPT_TIMEOUT_RECOVERED` | rpc、rec／posix、windows | 否 | 命令逾時後由有效 profile 設定的救援鍵救回 prompt（Rust 預設只送 CTRL-C；ok:true 回應）；命令紀錄不寫入此碼，僅 capture 保留 | 命令已中止且不會自動重送；依 stdout 判斷結果，必要時由操作者決定是否重送 |
| `PULL_PARSE_FAILED` | rpc／posix、windows | 視情況 | 擷取輸出中找不到 sentinel 區段，且無 encoder 失敗 sentinel | 確認目標端 encoder 輸出正常後重試 |
| `READY_UNCONFIRMED` | rpc、rec／posix、windows | 否 | READY 再確認逾 300 秒或已達 5 次仍未確認，拒絕 agent 命令 | 勿重送；執行 serialwrap session self-test 取分類，再依分類處理 |
| `REMOTE_BIND_UNVERIFIED` | cli_local／posix、windows | 視情況 | expose tcp 模式下 relay 的 ss 驗證失敗，或綁定位址非 loopback | 確認 relay 僅綁定 loopback 位址後重試 |
| `REMOTE_NOT_SUPPORTED` | cli_local／posix、windows | 修正參數後 | daemon start 不支援遠端 endpoint；Windows 僅接受 loopback endpoint | 在本機啟動 daemon；Windows 若使用 TCP endpoint，請指定 loopback 位址 |
| `RULE_NOT_FOUND` | rpc／posix、windows | 否 | 指定的 rule_id 不存在 | 以 event rule list 確認 rule_id 後重試 |
| `SAMPLE_READ_FAILED` | cli_local／posix、windows | 修正參數後 | profile test 讀取樣本檔失敗 | 確認樣本檔路徑與讀取權限後重試 |
| `SEND_FAILED` | rec／posix、windows | 否 | send 回呼拋出例外，無法確定命令是否已送出（結果不明） | 勿自動重送；先以 session self-test 與 command.get 確認狀態，再由操作者決定 |
| `SESSION_BUSY` | rpc、rec、cli_local／posix、windows | 是 | 同一 session 的前景操作仍在進行中 | 等待前景操作完成後重試 |
| `SESSION_INTERACTIVE_BUSY` | rpc、rec／posix、windows | 是 | 已有不可搶占的 interactive lease、SC-13 到期收尾的 ownership restore 尚未完成，或 daemon 正在確認 READY（session.interactive_open；Rust，BC-58）；相關操作被拒 | 等待 interactive lease 結束、到期收尾或 READY 確認完成後重試 |
| `SESSION_NOT_FOUND` | rpc／posix、windows | 修正參數後 | selector 未對應任何 session | 以 session list 確認 selector 正確後重送 |
| `SESSION_NOT_READY` | rpc、rec／posix、windows | 視情況 | session 狀態不符（非 READY，或 bridge 不存在）；session.console_attach 於 console 轉送執行緒不可用，或 TCP console 沒有可連的端點時亦回此碼（Rust 0.5.3 起）；session.attach／session.recover 失敗時另附 last_error、last_error_detail；passthrough ATTACHED 時附 passthrough_ready_in_s | session.attach／session.recover 失敗時先讀 last_error、last_error_detail 並依 Session last_error 表處置；終態值勿反覆重試，其他暫時狀況可等待 READY 後再重試 |
| `SESSION_QUEUE_FULL` | rpc／posix、windows | 是 | session 已接受或執行中的命令（含已 cancel 但 worker 仍執行）達 256 筆上限 | 等待排隊命令完成後重試 |
| `SESSION_RECOVERING` | rpc、rec／posix、windows | 是 | session 恢復中（RECOVERING），操作暫不可用 | 等待恢復完成（session get_state 不再顯示 RECOVERING）後重試 |
| `SHARE_CLEANUP_PENDING` | proc／posix、windows | 視情況 | 已有一場分享、RX 紀錄尚未處置、無法確認有沒有分享，或連線端的代號還沒清完 | 依 message 處理後執行 share stop --keep-log 或 --discard-log；連線端用 connect <代號> --close |
| `SHARE_DAEMON_DOWN` | proc／posix、windows | 視情況 | 已認證分享的私有 daemon 無法提供狀態或命令結果 | 由分享端確認授權與連線；不自動重送 submit |
| `SHARE_DEVICE_EXCLUDED` | proc／posix、windows | 修正參數後 | 私有分享目標命中排除條件，或無法完整驗證限制；初掃前拒絕啟動 | 檢查私有設定中的排除規則與實體 COM；不可停用排除規則來繼續分享 |
| `SHARE_ENDED` | proc／posix、windows | 視情況 | 僅依內層已認證的結束通知回報；傳輸中斷不能推論分享已停止 | 檢查 benches 的證據狀態；重新取得分享或 connect <代號> --close |
| `SHARE_FORBIDDEN` | proc／posix、windows | 視情況 | 分享方法、欄位、selector、ticket 或能力不允許；沒有 profile 或未 READY 時零 submit | 由分享端確認授權與連線；不自動重送 submit |
| `SHARE_INTEGRITY_FAILED` | proc／windows | 否 | 隨附 cloudflared 的 SHA-256 不符 | 重新安裝；不要略過核對 |
| `SHARE_INVITE_INVALID` | proc／posix、windows | 視情況 | 未認證、邀請無效或過期、重放、世代撤銷；未認證者一律相同回覆 | 由分享端確認授權與連線；不自動重送 submit |
| `SHARE_OUTCOME_UNKNOWN` | proc／posix、windows | 視情況 | submit 可能已抵達私有 daemon，但未取得可確認結果；不可自動重送 | 由分享端確認授權與連線；不自動重送 submit |
| `SHARE_PROBE_FAILED` | proc／windows | 視情況 | 無法從公開入口或本機 console 驗證分享 | 檢查網路後重新分享 |
| `SHARE_PROVIDER_UNAVAILABLE` | proc／windows | 視情況 | cloudflared 缺少、結束或逾時 | 檢查安裝與對外連線後重新分享 |
| `SHARE_TUNNEL_UNREACHABLE` | proc／posix | 視情況 | 無法取得代理或已認證分享的傳輸；沒有遠端停止證據，不會改連本機 daemon | 檢查 benches 的證據狀態；重新取得分享或 connect <代號> --close |
| `SHARE_UNSUPPORTED` | proc／posix、windows | 否 | share 只支援 Windows，或找不到隨附的 serialwrap-share.exe | 在接著 UART 的 Windows 執行 |
| `SOCKET_ERROR` | cli_client／posix、windows | 視情況 | 連線失敗（connect 或 send／recv 的 OS 錯誤，或平台不支援 AF_UNIX） | 僅白名單唯讀方法可由 CLI 自動重試；其他方法先以 health.ping 確認 daemon 狀態再決定 |
| `SOCKET_UNAVAILABLE` | proc／posix | 否 | socket 路徑存在但 connect 失敗（非 ENOENT 與 ECONNREFUSED），非 JSON 回應，以 stderr 行與 exit 2 表示 | 檢查 socket 路徑的權限與殘留檔案後重試 |
| `SOURCE_RESERVED` | rpc、cli_local／posix、windows | 修正參數後 | 外部來源或 owner 使用 daemon 內部保留的 system 前綴 | 自動化使用 agent:<名>；人工操作使用 human:<名>，不可使用 system 或 system:* |
| `SSH_NOT_FOUND` | cli_local／posix、windows | 修正參數後 | PATH 中找不到 ssh 或 autossh | 安裝 OpenSSH 客戶端（ssh 或 autossh）並確認 PATH 後重試 |
| `STATE_CHANGED` | rpc／posix、windows | 視情況 | probe 期間 session 狀態被其他操作改變（進入 FLASHING 或 RELEASED） | 以 session get_state 確認當前狀態後再決定是否重試 |
| `TARGET_DECODER_FAILED` | rpc／posix、windows | 視情況 | chunk 的 sentinel 未見，目標端 decoder 失敗 | 重新傳輸；若持續失敗，檢查目標端 decoder |
| `TARGET_DECODER_MISSING` | rpc／posix、windows | 否 | 目標端沒有 base64 或 openssl decoder | 在目標端安裝 base64 或 openssl 後再重試 |
| `TARGET_ENCODER_FAILED` | rpc／posix、windows | 視情況 | 目標端 encoder 回報失敗（encoder failure sentinel 出現） | 檢查目標端 encoder 後重試 |
| `TARGET_ENCODER_MISSING` | rpc／posix、windows | 否 | 目標端沒有可用的 encoder | 在目標端安裝 encoder 後再重試 |
| `TEST_DEVICE_ALLOWLIST_REJECTED` | proc／posix、windows | 修正參數後 | 隔離測試實例的裝置 allowlist 判定不通過（非隔離實例設定了 allowlist）；stderr 印出 serialwrapd: TEST_DEVICE_ALLOWLIST_REJECTED 與原因，exit 2 | 移除 allowlist 設定，或改在三個隔離目錄均明確設定的實例中使用 |
| `TIMEOUT` | cli_client、cli_local／posix、windows | 視情況 | 連線、傳送或接收逾時，或 daemon 管理操作等待舊行程結束逾時；CLI phase 包含 restart_wait_old_exit、reconcile_wait_old_exit、service_stop_wait_stop、service_restart_wait_stop、autostart_lock、install_lock、update_confirm_released、update_start_and_verify、update_autostart_hold、update_revert、install_recover、supervision_set_safety_check；白名單唯讀方法可重試，其他方法不可直接重送 | 非白名單方法不得直接重送；先以 health.ping 與回應中的 daemon_busy 判斷 daemon 狀態 |
| `TRANSFER_ECHO_STALL` | rpc／posix、windows | 是 | echo-ACK 路徑 echo 停滯；換行未送出，命令未執行 | 命令未執行，可重新傳輸 |
| `TRANSFER_PROBE_FAILED` | rpc／posix、windows | 視情況 | 工具探測命令回報 shell 錯誤 | 確認目標端工具可用後重試 |
| `TRANSFER_TIMEOUT` | rpc／posix、windows | 視情況 | 檔案傳輸過程中 prompt 逾時 | 確認目標端狀態後重新傳輸 |
| `TUNNEL_CONFLICT` | cli_local／posix、windows | 修正參數後 | 指定的 port 已有身分不同的 tunnel | 關閉既有 tunnel（connect --close）或改用其他 port 後重試 |
| `TUNNEL_SPAWN_FAILED` | cli_local／posix、windows | 視情況 | ssh 行程在就緒前即結束 | 檢查 ssh 參數與遠端可達性後重試 |
| `TUNNEL_STATUS_ERROR` | cli_local／posix、windows | 視情況 | connect 與 benches 讀取 tunnel 狀態時，回應格式異常或缺少 tunnels 清單（若回應帶 code 則透傳該 code） | 檢查 remote 狀態與 ssh 控制通道後重試 |
| `TUNNEL_STILL_ACTIVE` | cli_local／posix、windows | 視情況 | connect --close 之後 tunnel 仍在運作 | 以 remote status 確認 tunnel 行程狀態後再重試 close |
| `UNKNOWN_BENCH_CODE` | cli_local／posix、windows | 修正參數後 | bench_registry 找不到指定的 bench code | 以 benches.yaml 內存在的 bench code 重試 |
| `UNKNOWN_EVENT_CMD` | cli_local／posix、windows | 修正參數後 | event 子命令未知 | 改用 event 支援的子命令重試 |
| `UNKNOWN_PROFILE` | rpc、cli_local／posix、windows | 修正參數後 | profile 名稱不存在 | 以 profile 目錄中存在的名稱重試 |
| `USB_RESET_BUSY` | cli_local／posix、windows | 否 | session 有命令、lease、human 使用或 tty 外部持有者；拒絕重置 | 等待命令、lease 與 human 使用結束；確認整個 USB 的影響後才由操作者明確 --force |
| `USB_RESET_FAILED` | cli_local／posix、windows | 否 | authorized 切換失敗；不宣稱重置成功 | 確認 USB 與權限；錯誤後可能需人工檢查 USB 及 session |
| `USB_RESET_NOT_RECOVERED` | cli_local／posix、windows | 否 | authorized 已切換，但 15 秒內未確認同 by-id 重新列舉或 TRANSPORT_STALL 未清除 | 檢查 sessions；明確回報 recovered=false，不視為恢復 |
| `USB_RESET_PERMISSION_DENIED` | cli_local／posix、windows | 否 | authorized 不可寫；未 release、未寫入、不提權 | 由操作者檢查 error 中的確切 sudo 命令；CLI 結束碼 1 |
| `USB_RESET_SHARED` | cli_local／posix、windows | 否 | 同一 USB 裝置有其他序列埠（含未綁定埠），未明確允許共同重置 | 檢查 affected_ports 後由操作者明確加 --force |
| `USB_RESET_UNAVAILABLE` | cli_local／posix、windows | 否 | Windows、非 USB、sysfs 無法讀取或拓樸改變，無法安全解析 USB 裝置 | 確認 Linux USB 裝置及 sysfs 可讀；不猜 busid |
| `WAL_MISSING` | rpc／posix、windows | 視情況 | WAL 曾寫入過（current_seq 大於 0）但目前的 WAL 檔不存在 | 執行 serialwrap doctor 檢查 WAL 目錄與狀態 |
<!-- END: generated-fact marker="error-codes" -->

### Session last_error

<!-- BEGIN: generated-fact marker="session-last-errors" -->
| last_error | 終態 | 自動重探 | 意義 | Agent 處置 |
|---|---|---|---|---|
| `ATTACH_FAILED:*` | 非終態 | 僅 DETACHED 自動重探 | Python 0.4.x 基線中，attach 過程的例外會使 session 回到 DETACHED，實際值為 ATTACH_FAILED:<例外類別名>。Rust 0.5.1 僅在裝置仍於清單、狀態為 DETACHED 且值精確等於 ATTACH_FAILED:FileNotFoundError 時自動重試；其他 ATTACH_FAILED 變體不因本項取得重試資格 | Rust 0.5.1 對仍在清單且 last_error 精確為 ATTACH_FAILED:FileNotFoundError 的 DETACHED session，沿既有 reprobe 預算最多自動重試 10 次；耗盡後或其他錯誤時，以 session attach 或 session recover 人工介入。Python 0.4.x 不具此自動重試 |
| `BCM_PROMPT_TIMEOUT` | 非終態 | ATTACHED／DETACHED 自動重探 | platform 為 bcm 時等待 BCM CLI 提示（>）逾時 | 檢查 profile 的 prompt_regex 與 timeout_s（bcm 建議 15 秒以上）後以 session attach 重試；裝置未回應時先排除線材與 USB 問題 |
| `BOOTLOADER_STUCK` | 非終態 | 不自動重探 | 板子停在 bootloader。Python 0.4.x：ATTACHED 狀態下自動重探命中 U-Boot 或 bootloader 提示且重探已耗盡；session 停在 ATTACHED，不再自動重探。Rust 0.5.3 起（BC-37）：目前視窗最後一個非空行符合 profile 的 bootloader_prompts（未設定時用 UBOOT_FALLBACK_PROMPTS）即為 bootloader 尾行，首次 attach、session recover、自動重探、READY 再確認與 reboot 恢復的登入流程不採用此時的 prompt 命中，立即收斂為 ATTACHED 並設此值、不再自動重探；動態偵測看到 bootloader 尾行時不選 template，fallback 的 passthrough session 也設此值。U7 改版起，設此值時同時鎖定本連線：鎖定期間 daemon 不主動送出任何位元組（不自動重探、不送空 Enter、不做 READY 再確認），此值維持不變，直到出現已離開 bootloader 的正面證據（kernel 開機訊息、login 或 boot_done 尾行、含 名稱@名稱 的 prompt）或手動確認到 READY | 以 session self-test 取得 classification BOOTLOADER 與 recommended_action recover_interactive，依其指示以 interactive-open --allow-attached 脫困後，再以 session attach 重新進入流程；Rust 0.5.3 起鎖定期間 daemon 不自動送出任何字元，之後出現 kernel 開機訊息、login 或 boot_done 提示、或含 名稱@名稱 的 shell prompt 時才改回 PROMPT_UNAVAILABLE 並自動重新確認；板子開到只有 # 之類、沒有 名稱@名稱 的 prompt 時維持此值，需自行執行 session recover 確認 |
| `BRIDGE_DOWN:*` | 非終態 | 不自動重探 | UART 讀取或 select 失敗，bridge 已斷，session 轉為 DETACHED；實際值為 BRIDGE_DOWN:<reason> | 以 session list 確認裝置在線後執行 session attach 或 session recover；裝置不在線時先排除線材或 USB 問題 |
| `CLEARED` | 非終態 | 不自動重探 | operator 執行 session clear 後，session 解除綁定並以此值記錄 | 裝置在線時會立即清除；否則以 session attach 或 device attach 重新附掛後再操作 |
| `CONSOLE_UNLOCK_BOOTLOADER` | 終態 | 不自動重探 | console_unlock 步驟遇到 CFE 或 bootloader 提示，不送 secret 並停止後續 TX；空行 probe 之前判定者為零 TX，之後判定者該處之前已送出一次空行 probe | 以 interactive-open --allow-attached 手動進入 bootloader 處理，完成後以 session attach 重試 |
| `CONSOLE_UNLOCK_IDLE_TIMEOUT` | 終態 | 不自動重探 | console_unlock 等待 RX 閒置逾時（console 持續有輸出，未能靜默）；從未送出 secret。空行 probe 之前判定者為零 TX，之後判定者該處之前已送出一次空行 probe（已有 TX，仍未送 secret） | 等待 console 靜默後以 session attach 重試；若 console 持續輸出，先排查 RX 洪水（RX_FLOOD） |
| `CONSOLE_UNLOCK_PROMPT_TIMEOUT` | 非終態 | ATTACHED／DETACHED 自動重探 | 送出 console_unlock secret 後等不到 prompt（逾時） | 此值具自動重探資格；若持續出現，以 session self-test 排查 console 狀態 |
| `CREDENTIALS_UNRESOLVED` | 終態 | 不自動重探 | profile 宣告的登入／解鎖帳密來源（user_env、pass_env、env_file 或 console_unlock_env）解析為空（env_file 缺失、不可讀或缺 key）；Python 0.4.x 維持原終態。Rust console_unlock profile 僅在缺 secret 且沒有目前合格 shell prompt 證據時維持此終態，仍零 TX | 不要反覆 recover 或 attach。補齊宣告的帳密來源後再手動 session attach/recover；Rust console_unlock 缺 secret 時，若 human 已解鎖且 prompt 可見，可手動 attach/recover 讓 daemon 驗證 READY；若 prompt 尚未出現，先由 human console 送 Enter，再手動 attach/recover。沒有 prompt 時不會自動送空行或重探；WARNING 與 WAL 警告不含帳密值 |
| `DEVICE_NOT_FOUND` | 非終態 | 不自動重探 | bind 或 attach 時 device_by_id 不在目前裝置清單中 | 以 device list 確認裝置已接上，接上後以 session attach 重試 |
| `DEVICE_REBOUND_REQUIRED` | 非終態 | 不自動重探 | 同一 device_by_id 的裝置 real_path 改變（rebound），session 轉為 DETACHED | 確認新裝置節點正確後以 session attach 重新附掛；若 session 未自動恢復，手動 attach |
| `DEVICE_REMOVED` | 非終態 | 不自動重探 | 裝置自 /dev 消失，session 轉為 DETACHED | 確認裝置重新接上後會自動附掛；若未自動恢復，以 session attach 重試 |
| `DEVICE_REMOVED_DURING_ATTACH` | 非終態 | 不自動重探 | attach 收尾時發現裝置已移除（passthrough 不做 probe，收尾才檢查裝置是否仍在） | 等裝置重新出現後以 session attach 重試 |
| `LOGIN_PROMPT_TIMEOUT` | 非終態 | ATTACHED／DETACHED 自動重探 | 等待 login 提示逾時（未見 login 提示） | 此值具自動重探資格；逾期未恢復時檢查 profile 的 login_regex 與 timeout_s，並以 console attach 觀察開機輸出 |
| `LOGIN_REQUIRED` | 終態 | 不自動重探 | rx tail 命中 login 或 password 提示，但目前流程不自動登入（#174 分流），需要人類 console 介入 | 以 console attach 進入人類 console 完成登入，或補齊 profile 的登入設定後以 session attach 重試 |
| `LOGIN_USER_REQUIRED` | 終態 | 不自動重探 | login 提示出現，但未設定帳號（pass_env 有值以進入登入流程） | 在 profile 設定 user_env 或補齊帳號環境變數後，以 session attach 重試 |
| `PASS_ENV_MISSING` | 終態 | 不自動重探 | login 提示需要密碼，但 pass_env 指向的環境變數為空 | 補齊 profile 的 pass_env 對應環境變數（或 env_file 內的 key）後，以 session attach 重試 |
| `PASS_ENV_REQUIRED` | 終態 | 不自動重探 | profile 設定了 user_env 但缺 pass_env，login 與 password 提示皆出現 | 在 profile 補上 pass_env 設定後，以 session attach 重試 |
| `POST_LOGIN_CMD_TIMEOUT` | 非終態 | ATTACHED／DETACHED 自動重探 | 登入成功後執行 post_login_cmd 逾時 | 會自動重探，最多 10 次；仍失敗再檢查 profile 的 post_login_cmd 與 timeout_s（bcm 切換 shell 的情境建議加大），並以 session attach 重試 |
| `PROMPT_TIMEOUT` | 非終態 | ATTACHED／DETACHED 自動重探 | Rust 0.5.1：命令逾時未達完成條件，設定的 timeout_recovery_keys 未恢復 prompt、清單為空，或 boot quiet 期間略過救援鍵時，session 轉為 ATTACHED；passthrough 仍維持 READY | 依 profile 的 timeout_recovery_keys 檢查救援鍵設定；逾期未恢復時以 session recover 或 console attach 檢查 target 狀態 |
| `PROMPT_UNAVAILABLE` | 非終態 | 僅 ATTACHED 自動重探 | attach 後 prompt 不可用（開機窗或 probe 未見 prompt） | attach 撞上 DUT 開機窗時屬暫態，daemon 會等 RX 閒置後自動重探（Rust 0.5.2 起，BC-33：log 不停時，滿 max(30 秒, timeout_s) 就不等閒置重探，同一段連續失敗最多 3 次）；逾期未恢復時以 console attach 觀察；Rust 0.5.1 若真正 probe 失敗且自 attach 起零 RX、raw RX 計數前後皆為零，last_error_detail 會提供分收發方向提示；Python 0.4.x 維持 null |
| `PRPL_PROMPT_TIMEOUT` | 非終態 | ATTACHED／DETACHED 自動重探 | platform 為 prpl（其餘未指定者一律歸此）時等待 prompt 逾時 | 此值具自動重探資格；逾期未恢復時檢查 profile 的 prompt_regex 與 timeout_s，並以 session attach 重試 |
| `READY_NONCE_TIMEOUT` | 非終態 | 僅 ATTACHED 自動重探 | READY 確認 nonce 逾時（ready_probe 的回聲未出現） | 停在 ATTACHED 時會自動重探，最多 10 次；仍失敗再檢查 profile 的 ready_probe 設定與 target 是否可執行命令，並以 session attach 重試 |
| `READY_PROMPT_TIMEOUT` | 非終態 | ATTACHED／DETACHED 自動重探 | ready_probe 之後等不到 prompt，或預設 ready_probe 只有回顯、沒有執行輸出（逾時） | 此值具自動重探資格；逾期未恢復時檢查 profile 的 ready_probe 與 prompt_regex（主控台沒有 echo 命令時要自訂 ready_probe），並以 session attach 重試 |
| `REBOOTING` | 終態 | 不自動重探 | human 來源的 reboot 命令已送出，session 停留於 ATTACHED，等待 target 重新開機 | 等待開機完成後以 session self-test 確認狀態；需要立即操作時以 console attach 觀察開機輸出 |
| `REBOUND` | 非終態 | 不自動重探 | session.bind 將 session 改綁到不同 device_by_id，session 轉為 DETACHED | 裝置在線時會立即清除；否則以 session attach 重新附掛 |
| `RECOVERY_ERROR` | 終態 | 不自動重探 | reboot 恢復迴圈中 ensure_ready 拋出例外；worker 不結束，記錄此值並續迴圈 | 等待恢復逾時收尾後，以 session self-test 取得分類；若仍異常，以 console attach 觀察並以 session recover 重試 |
| `RECOVERY_TIMEOUT` | 終態 | 不自動重探 | reboot 恢復逾時收尾；bridge 不存在時轉為 DETACHED，bridge 存在時保留既有的 last_error，無既有值則以此值收尾 | 以 session self-test 確認分類後，以 session recover 手動重試；bridge 不存在時以 session attach 重新附掛 |
| `RELEASED` | 終態 | 不自動重探 | session 經 device release 讓出 UART（燒錄或裝置交接），僅操作者可重新附掛；daemon 重啟後由 state.json 還原為 RELEASED，但 last_error 不寫入 state.json，重啟後為 null | 燒錄或交接完成後，以 device attach 重新附掛（session attach／recover 對 RELEASED 只回 released:true＋recommended_action=device_attach，不會附掛）；在此之前不要嘗試 probe |
| `REPROBE_FAILED:*` | 終態 | 不自動重探 | 自動重探的 probe 拋出例外；session 保持 ATTACHED，且此類錯誤不具自動重探資格。實際值為 REPROBE_FAILED:<例外類別名> | 以 session self-test 排查 bridge 狀態；仍異常時以 session recover 手動重試 |
| `RX_FLOOD` | 非終態 | ATTACHED／DETACHED 自動重探 | console 輸出洪水淹沒 probe（rx_bytes_last_10s 超過閾值）；不是 console 死亡 | 等待 RX 排空，daemon 會於閒置後自動重探並升為 READY；不要反覆 recover 或 attach，以 session list 的 rx_bytes_last_10s 觀察排空進度 |
| `SHELL_PROMPT_TIMEOUT` | 非終態 | ATTACHED／DETACHED 自動重探 | platform 為 shell 時等待 shell 提示（#）逾時 | 此值具自動重探資格；逾期未恢復時檢查 profile 的 prompt_regex 與 timeout_s，並以 session attach 重試 |
| `TRANSPORT_STALL` | 非終態 | ATTACHED／DETACHED 自動重探 | probe 全程零 RX 且 RX 凍結 30 秒以上，疑似 USB 或 usbip read-endpoint stall；serialwrap 的 recover 與 release+attach 無法自復 | 勿先 power-cycle DUT；以 dmesg 佐證後，依 last_error_detail 的 host 層指令做 USB re-enumeration（authorized 0 然後 1 或 usbipd detach 與 attach） |
| `USER_ENV_MISSING` | 終態 | 不自動重探 | user_env 指定的帳號環境變數缺漏（目前不可達） | 目前不會由程式回出；若日後遇到，依 user_env 的設定補齊環境變數後以 session attach 重試 |
<!-- END: generated-fact marker="session-last-errors" -->

Python 0.4.x 的 `PROMPT_TIMEOUT`：命令送出後等不到 prompt，且 CTRL_C／CTRL_D 皆未恢復（或 boot quiet 期間跳過強制按鍵）時，`_transition_to_attached` 會將 session 轉為 ATTACHED。

## Windows com0com 序列 console（Rust 0.5.3，issue 393）

DUT 移除時會釋放 console handle 並取消尚未到期或仍在開啟中的重開；下次 bridge 接上才重新啟用。設定名稱會以同一次裝置掃描確認的同板名稱解析，`COM20` 與 `\\.\COM20` 可互查；同板別名改綁仍關閉舊 hub、建立新 hub 並重開同一 pair，異板只採用新板的 pair。名稱或 pair 有歧義時不開啟並記 WARNING。

在 `config.yaml` 的 `windows.serial_console` 以 DUT 的 COM 名對應 `{console_port: COM22, peer_port: COM23}`；daemon 持有 COM22，人類開 COM23。peer 未開或關閉只丟逾時顯示，保留 handle；真正 I/O 錯誤以遞增間隔重開。`session list`／`console-list` 的 `serial_console` 顯示 transport、peer 與失敗原因。建立專用 pair、選用 FriendlyName 與 ComDB 保留號碼的處理見 `SKILL_WINDOWS.md`「com0com 序列 console」與 README 同節。

## 參考檔案
- `README.md`
- `docs/command-completion.md`（`--completion-regex` 每命令完成條件）
- `openspec/specs/session-command-readiness/spec.md`（#51）
- `openspec/specs/session-interactive/spec.md`（#53）
- `openspec/specs/device-handoff/spec.md`（#54）
- `openspec/specs/mcu-flash-broker/spec.md`（#55）
