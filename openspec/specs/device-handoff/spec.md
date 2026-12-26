# device-handoff Specification

## Purpose
定義 serialwrap 的 device handoff 能力：把單一 session 綁定的 UART 裝置暫時交給外部工具獨佔（如 MCU 韌體燒錄），燒完手動收回。涵蓋 `RELEASED` 狀態、`device.release` / `device.attach`、跨 daemon 重啟持久化、所有自動 re-attach 路徑的 guard、唯讀外部持有者偵測，以及 `device.attach` 的 `DEVICE_STILL_HELD` 安全 guard（#54）。

## Requirements
### Requirement: device.release SHALL clean-slate detach 並標記 RELEASED

`device.release`（RPC）／`serialwrap device release --selector <COM>`（CLI）SHALL 對指定 session 關閉真實 UART FD、以 clean slate 方式拆除 console client（不 stash），並將 session 置於 `RELEASED` 狀態。release SHALL NOT 觸發任何自動 re-attach。release SHALL 記錄 provenance：`released_by`（caller `source`，預設 `"cli"`）、`released_at`（ISO 時間）、`released_reason`（caller `reason`，可為 null）。

release 前的 `interactive_id` 失效（DF-20 不變）。

#### Scenario: release 一個 attached session

- **WHEN** session 處於 `ATTACHED` 或 `READY`、bridge 存活，且沒有外部程式開著的 console
- **AND** caller 呼叫 `device.release` 帶 `source="agent:flash"`、`reason="flash CC2674"`
- **THEN** session.state 變為 `RELEASED`，真實 UART FD 已關閉、bridge 為 None
- **AND** 所有 console client 被關閉，回應不含 `retained_consoles`
- **AND** result 含 `released_by="agent:flash"`、`released_at`、`reason="flash CC2674"`

#### Scenario: release 強拆進行中的 foreground 命令與人類 console

- **WHEN** session 有 foreground 命令在跑或有 `human:` interactive lease
- **AND** caller 呼叫 `device.release`
- **THEN** clean slate 仍強制執行（FD 關、沒人開著的 console 全清、human lease 失效）
- **AND** result 透明回報拆除內容（如 `closed_consoles` 數量、是否 `aborted_cmd`）

### Requirement: release 保留外部開啟的 POSIX PTY console

Rust 0.5.3 起（BC-39，issue 329），release SHALL 保留外部程式仍開著的 POSIX PTY console（fd、路徑、client id、label、順序不變；剛 attach、仍在 2 秒 grace 內的，或持有者掃描失敗、不知道有沒有人開著的，視為有人開著），只關閉沒人開著的 console。只要有任一個 console 保留，internal primary console（`session list` 的 vtty）即使沒人開著也 SHALL 一起保留，vtty 不變；Windows 的 TCP console 照舊關閉。保留 console SHALL NOT 延後交出 UART：裝置 fd 的釋放順序、期限與 `released` 的時點不變。有保留時回應 SHALL 多一個選填欄位 `retained_consoles`（保留數），`closed_consoles` 只算真的關掉的；沒有保留時不出現該欄位，回應與修正前逐位元組相同。

Python 0.4.x 基線照舊關閉所有 console。

#### Scenario: release 保留人開著的 PTY console（Rust 0.5.3 起，BC-39）

- **WHEN** session 有外部程式（如 minicom）開著的 POSIX PTY console
- **AND** caller 呼叫 `device.release`
- **THEN** UART FD 照原本的時點與期限關閉，session 變為 `RELEASED`
- **AND** 開著的 console 與 primary console 保留（路徑與 `session list` 的 vtty 不變），其他沒人開著的照舊關閉
- **AND** 回應含 `retained_consoles`，`closed_consoles` 只算真的關掉的
- **AND** 保留的 console 收到一行釋出說明；`RELEASED` 期間在 console 打的字丟棄並記錄，收回後不送進板子

### Requirement: RELEASED 期間保留的 console 顯示說明並拒絕輸入

`RELEASED` 期間，保留的 console SHALL 顯示一行說明（誰、原因、收回前輸入不會送出；source 與 reason 清掉控制字元、長度上限 64 字元），人打的字一律丟棄並依 BC-28 記一筆 `console_input_rejected`（reason=release），收回後 SHALL NOT 補送。

#### Scenario: RELEASED 期間保留的 console 收到輸入

- **WHEN** Rust 0.5.3 在 `RELEASED` 期間人在保留的 console 打字
- **THEN** 保留的 console 顯示一行說明，輸入丟棄並依 BC-28 記 `console_input_rejected`（reason=release），收回後不補送

### Requirement: RELEASED 裝置 SHALL 被所有自動 attach 路徑略過

當某 by-id 對應的 session 處於 `RELEASED`，`_spawn_attach(by_id)` SHALL 在最前面略過，使
`clear_session` re-attach、`update_devices`、`bootstrap_attach`、recovery 的 force re-attach 都
不會重新開啟該裝置。released by-id 集合 SHALL 由 session 欄位衍生並在 release/attach/load 時同步維護。

#### Scenario: clear_session 不再搶回 released 裝置

- **WHEN** session 為 `RELEASED`
- **AND** 對該 session 呼叫 `clear_session`
- **THEN** 不會呼叫 `_spawn_attach` 重開裝置，session 維持 `RELEASED`、FD 維持關閉

#### Scenario: USB 重插不搶回 released 裝置

- **WHEN** session 為 `RELEASED`
- **AND** `update_devices` 收到該 by-id 的 realpath 變動或重新出現（模擬 USB 重插）
- **THEN** `_spawn_attach` 對該 by-id 直接 return，session 維持 `RELEASED`

#### Scenario: bootstrap_attach 不搶回 released 裝置

- **WHEN** session 為 `RELEASED`
- **AND** 呼叫 `bootstrap_attach`（模擬 daemon 啟動）
- **THEN** `_spawn_attach` 對該 by-id 直接 return，session 維持 `RELEASED`

### Requirement: RELEASED 狀態 SHALL 跨 daemon 重啟保留並在 bootstrap 前還原

`_save_state` SHALL 持久化 released 資訊（`by_id` / `released_by` / `released_at` / `reason`，以
session_id 為鍵）。`_load_state` SHALL 在 `bootstrap_attach` 之前還原對應 session 的 `RELEASED`
狀態與 released by-id 集合，確保 daemon 重啟後燒錄中的裝置不被 bootstrap 搶回。

#### Scenario: release 後 daemon 重啟仍維持 released

- **WHEN** session 被 release 並寫入持久化 state
- **AND** 模擬 daemon 重啟：重新 `_load_state` 後執行 `bootstrap_attach`
- **THEN** 該 session 仍為 `RELEASED`，`bootstrap_attach` 不會開啟該裝置

#### Scenario: 所屬 template 已不存在的 released 紀錄以佔位 session 解除（OD-63）

- **WHEN** state 內的 released 紀錄所屬 template 已被改名或刪除
- **THEN** 載入時實體化為 `RELEASED` 佔位 session（`platform=passthrough`、`command_capable:false`），by_id 仍被阻擋、跨重啟保留
- **AND** 對該 COM 執行 `device attach` 時，佔位移除自身並解除 by_id，已取得的 UART 交 template 偵測建立正式 session（保留原 COM，不以佔位的 passthrough profile attach）；無 template 可匹配時依現行 dynamic 偵測
- **AND** `device attach` 開埠遇一般 OSError（如權限不足）時，佔位同樣移除自身並交 dynamic 偵測（保留原 COM）；仍開不了埠時依現行 dynamic 開埠失敗語意：有 passthrough fallback template 即在原 COM 留下 `DETACHED`（`last_error=ATTACH_FAILED:<例外名>`）列，可再 `device attach`
- **AND** 無 passthrough fallback template 時不留列（`device attach COMx` 回 `SESSION_NOT_FOUND`），以 `_pending_com` 保留原 COM 至裝置拔除或 daemon 重啟為止（期間不分配給其他裝置）；之後由熱插或重啟重新偵測建立 session，COM 依 dynamic 指派規則重新分配（熱插依 runtime 規則繼承 DETACHED 空槽或取最低空號、重啟依 by-id 排序預配），不保證沿用原 COM。與 dynamic 對新裝置開埠失敗的現行語意相同，不新增錯誤碼或回應形狀
- **AND** 對佔位執行 `session bind` 時不解除阻擋、不寫 binding override、不開埠，比照 `session attach` 的 RELEASED 回應回 `ok:true`、`released:true`、`recommended_action:"device_attach"`

### Requirement: device.attach SHALL 收回裝置並還原 session

`device.attach`（RPC）／`serialwrap device attach --selector <COM>`（CLI）SHALL 清除 session 的
released 狀態與 released by-id 集合、persist，然後重新 attach 該裝置（重建一個乾淨的 primary
console），使 session 回到 `ATTACHED`／`READY`。

#### Scenario: attach 收回並恢復 console

- **WHEN** session 為 `RELEASED` 且外部已無持有者，release 時沒有保留 console
- **AND** caller 呼叫 `device.attach`
- **THEN** released 狀態被清除、persist
- **AND** 裝置重新 attach、session 進入 `ATTACHING`→`ATTACHED`/`READY`，並有一個新的 primary console

### Requirement: device.attach 沿用 release 保留的 console

Rust 0.5.3 起（BC-39），release 有保留 console 時，`device.attach` SHALL 沿用保留的 PTY、不為它們另建 console（`session list` 的 vtty
與 release 前相同），收回時再依最新持有者判定關閉已沒人開著的；UART 輸出恢復後照常送到原本的 console，
console 顯示一行已收回，並以新的 `interactive_id` 把 human 的 raw 操作權交還原本的 console。收回前（含 hub 尚未讀取、
還在 PTY 內的）輸入一律丟棄、不補送。

attach 失敗（外部仍占用、裝置不在）期間 session 仍是 `RELEASED`、console 照樣保留；
`RELEASED` 期間人全部離開 console 後再 attach，行為與沒有保留時相同（新建 primary console）。

#### Scenario: attach 沿用保留的 console（Rust 0.5.3 起，BC-39）

- **WHEN** session 為 `RELEASED`，release 時保留了人開著的 PTY console 與 internal primary console
- **AND** caller 呼叫 `device.attach` 成功
- **THEN** `session list` 的 vtty 與 release 前相同，不建新的 console
- **AND** UART 輸出送到原本開著的 minicom，console 顯示一行已收回
- **AND** `RELEASED` 期間在 console 打的字沒有任何一個 byte 送進板子

#### Scenario: primary 沒人開著、只有其他 console 開著（Rust 0.5.3 起，BC-39）

- **WHEN** `session list` 的 vtty 沒人開著，只有 `serialwrap-minicom` 以 console attach 開的 console 有人開著
- **AND** caller 先後呼叫 `device.release` 與 `device.attach`
- **THEN** primary 與開著的 console 一起保留，release 前、`RELEASED` 期間與收回後 `session list` 的 vtty 都相同
- **AND** 收回時不另建 console
- **AND** 保留的 console 之後不論以 detach 或直接關閉離開，session 仍是 `READY`、`session list` 的 vtty 仍指向存在的 PTY

#### Scenario: 外部仍占用時 attach 失敗

- **WHEN** release 時保留了 console，且 attach 因外部仍占用而失敗
- **THEN** session 仍是 `RELEASED`、console 照樣保留

### Requirement: Rust 0.5.3 release 有保留 console 且先前移除 primary 時收回另建 primary

release 之前 primary 已被 `console-detach` 移除時，收回 SHALL 另建新的 internal primary console 並由它接手 `session list` 的 vtty。

#### Scenario: release 前 primary 已被移除

- **WHEN** Rust 0.5.3 的 release 有保留 console，且 release 之前 primary 已被 `console-detach` 移除
- **THEN** 收回另建新的 internal primary console 並由它接手 `session list` 的 vtty

### Requirement: device.attach SHALL 預設拒絕外部仍持有的收回

`device.attach` SHALL 先以唯讀方式偵測該真實裝置是否仍被其他 process 持有；若仍被持有且未帶
`force`，SHALL 回 `DEVICE_STILL_HELD`（附持有者 pid 清單）並 NOT re-attach，避免重回 two-reader
race。帶 `force=true` 時 SHALL 略過此檢查並強制 re-attach。

#### Scenario: 外部仍持有時安全拒絕

- **WHEN** session 為 `RELEASED`，且唯讀偵測顯示外部 process 仍持有該裝置
- **AND** caller 呼叫 `device.attach`（未帶 force）
- **THEN** result `ok=false`、`error_code="DEVICE_STILL_HELD"`，附 `pids`
- **AND** 裝置未被 re-attach，session 維持 `RELEASED`

#### Scenario: force 略過持有檢查

- **WHEN** 同上但 caller 帶 `force=true`
- **THEN** 略過偵測，裝置被 re-attach

### Requirement: release/attach SHALL 提供冪等與明確錯誤碼

`device.release` 對已 `RELEASED`/`DETACHED` 的 session SHALL 冪等回 `ok`（標示 `already_released`）。
selector 不存在 SHALL 回 `SESSION_NOT_FOUND`。`device.attach` 對 by-id 不在 device 表的 session
SHALL 回 `DEVICE_NOT_PRESENT`。

#### Scenario: 對已 released 的 session 再 release

- **WHEN** session 已為 `RELEASED`
- **AND** caller 再次呼叫 `device.release`
- **THEN** result `ok=true` 且標示 `already_released`，狀態不變

#### Scenario: selector 不存在

- **WHEN** caller 以不存在的 selector 呼叫 `device.release` 或 `device.attach`
- **THEN** result `ok=false`、`error_code="SESSION_NOT_FOUND"`

