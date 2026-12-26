## Purpose

定義 `session.self_test` readiness 分類、human interactive context 欄位，以及 Issue #44 bootloader recovery 所需的 BOOTLOADER 分類與 profile schema。
## Requirements
### Requirement: self_test SHALL evaluate full readiness regardless of human lease by default

`SessionManager.self_test` 在預設模式下（`strict_human_lock=False`）SHALL 執行完整的 readiness 判斷順序：session 存在 → recovering 檢查 → device by-id 存在 → attached_real_path 一致 → bridge / vtty alive → ATTACHED 子狀態判斷 → `ready_probe` 寫入並等 nonce + prompt。human interactive lease 的存在 SHALL NOT 在預設模式下中斷此流程。

#### Scenario: human attaches console while session is otherwise ready

- **WHEN** session 處於 `READY`、bridge 存活、device 一致，且有 lease owner 以 `human:` 開頭
- **AND** caller 以 `strict_human_lock=False`（或省略此參數）呼叫 `session.self_test`
- **THEN** result `ok` 為 `True`、`classification` 為 `OK`、`probe_ok` 為 `True`、`recommended_action` 為 `none`
- **AND** result 不再含有 `HUMAN_INTERACTIVE_ACTIVE` 或 `wait_or_detach_console`

#### Scenario: device missing while human is attached

- **WHEN** session 有 human lease 但 by-id 已不存在
- **AND** caller 以預設模式呼叫
- **THEN** classification 為 `DEVICE_MISSING`、`recommended_action` 為 `check_cable_or_bind`
- **AND** result 同時帶上 `human_attached=True` 與 `interactive_owner` 為 lease owner 字串

### Requirement: self_test SHALL expose human attach context in every result

self_test 的所有 return SHALL 在最外層 dict 包含：
- `interactive_owner: str | null` — 若 lease 存在，為 lease owner 字串（例：`"human:abcd1234"`）；否則為 `null`。
- `human_attached: boolean` — 當 lease 存在且 owner 以 `"human:"` 開頭時為 `true`；其他情況（含無 lease、agent owner）為 `false`。

#### Scenario: lease present and human-owned

- **WHEN** session lease 存在且 owner 為 `"human:c11f019e6da44c4fabb25ab737e861d3"`
- **THEN** result 含 `interactive_owner == "human:c11f019e6da44c4fabb25ab737e861d3"` 且 `human_attached == True`

#### Scenario: lease present and agent-owned

- **WHEN** session lease 存在且 owner 為 `"agent"`
- **THEN** result 含 `interactive_owner == "agent"` 且 `human_attached == False`

#### Scenario: no active lease

- **WHEN** session 無 active interactive lease
- **THEN** result 含 `interactive_owner == None` 且 `human_attached == False`

### Requirement: self_test 的 interactive_owner 與 human_attached SHALL 涵蓋所有 classification

此兩欄位 SHALL 出現在所有 classification（`OK` / `SESSION_RECOVERING` / `DEVICE_MISSING` / `DEVICE_REBOUND_REQUIRED` / `BRIDGE_DOWN` / `VTTY_STALE` / `TARGET_UNRESPONSIVE` / `LOGIN_REQUIRED` / `ATTACHED_NOT_READY` / `REBOOTING` / `PASSTHROUGH` / `HUMAN_INTERACTIVE_ACTIVE`）的 result 中。

#### Scenario: 所有 classification 均含 human context

- **WHEN** self_test 回傳任一 classification 的 result
- **THEN** 最外層含 `interactive_owner` 與 `human_attached` 兩欄位

### Requirement: self_test SHALL suspend human interactive during ready_probe

當 self_test 執行到 `ready_probe` 階段（即 session `READY`、bridge 存活、device 一致、未走早期 return）且 lease owner 以 `"human:"` 開頭時，self_test SHALL 在送出 probe 之前呼叫 `bridge.suspend_interactive()`，並在 probe 結束（含 nonce 與 prompt 等待完成或 timeout）後於 `finally` 區塊呼叫 `bridge.resume_interactive()`。`suspend_interactive()` 與 `resume_interactive()` SHALL 在 `SessionManager._lock` 之外呼叫。

當 lease 不存在或 lease owner 不以 `"human:"` 開頭時，self_test SHALL NOT 呼叫 `suspend_interactive` / `resume_interactive`。

#### Scenario: probe runs while human is attached

- **WHEN** session lease owner 為 `"human:xxx"`
- **AND** self_test 走到 probe 路徑
- **THEN** `bridge.suspend_interactive` 在 `bridge.send_command(probe, ...)` 之前被呼叫一次
- **AND** `bridge.resume_interactive` 在 probe / nonce / prompt wait 完成後被呼叫一次
- **AND** 即使 probe 內部例外，`resume_interactive` 仍透過 `finally` 被呼叫

#### Scenario: probe runs with agent lease

- **WHEN** session lease owner 為 `"agent"` 或 `"agent:xxx"`
- **AND** self_test 走到 probe 路徑
- **THEN** `bridge.suspend_interactive` 與 `bridge.resume_interactive` 皆未被呼叫

#### Scenario: early-return path with human attached

- **WHEN** session 處於 `BRIDGE_DOWN`、`VTTY_STALE`、`DEVICE_MISSING` 或其他不送 probe 的狀態
- **AND** human lease 存在
- **THEN** `bridge.suspend_interactive` 與 `bridge.resume_interactive` 皆未被呼叫
- **AND** result 仍含 `human_attached=True`、`interactive_owner` 為 lease owner

### Requirement: self_test SHALL accept strict_human_lock opt-in for legacy short-circuit

`SessionManager.self_test` SHALL 接受 `strict_human_lock: bool = False` keyword argument。當 `strict_human_lock=True` 且 lease owner 以 `"human:"` 開頭時，self_test SHALL 立即 return `classification == "HUMAN_INTERACTIVE_ACTIVE"`、`recommended_action == "wait_or_detach_console"`，並仍包含 `interactive_owner` / `human_attached` 兩個欄位以及 `interactive_id`。

`session.self_test` RPC SHALL 從 `params.get("strict_human_lock", False)` 讀取此參數並傳遞給 SessionManager。

#### Scenario: strict mode with human attached

- **WHEN** caller 以 `strict_human_lock=True` 呼叫 `session.self_test`，且 session 有 human lease
- **THEN** classification 為 `HUMAN_INTERACTIVE_ACTIVE`、`recommended_action` 為 `wait_or_detach_console`
- **AND** result 含 `interactive_owner` 為 lease owner、`human_attached == True`、`interactive_id` 為 lease 的 id

#### Scenario: strict mode without human lease

- **WHEN** caller 以 `strict_human_lock=True` 呼叫，但 session 無 human lease（無 lease 或 agent lease）
- **THEN** self_test 行為與預設模式相同，走完整 readiness 流程

### Requirement: self-test CLI SHALL 傳遞 strict-human-lock flag

`session self-test` CLI SHALL 接受 `--strict-human-lock` flag，無此 flag 時值為 `False`。

#### Scenario: CLI flag passthrough

- **WHEN** 使用 `serialwrap session self-test --selector COM0 --strict-human-lock`
- **THEN** CLI SHALL 在 RPC params 中送出 `strict_human_lock=True`

### Requirement: self_test SHALL classify BOOTLOADER when ATTACHED RX tail matches bootloader_prompts

`SessionManager.self_test` 在 `session.state == "ATTACHED"` 路徑下，SHALL 在既有 `LOGIN_REQUIRED` / `REBOOTING` / `PASSTHROUGH` 子分類判斷之後，但在落入 `ATTACHED_NOT_READY` 之前，先檢查 `profile.bootloader_prompts`：將 `bridge.rx_tail(BOOTLOADER_RX_TAIL_BYTES)` 的最後一行對 `bootloader_prompts` 中每條 regex 逐一匹配；若任一命中，SHALL 回傳 `classification: "BOOTLOADER"`、`recommended_action: "recover_interactive"`，並在 result 上附帶：

#### Scenario: bootloader_prompts empty falls back to ATTACHED_NOT_READY

- **WHEN** session profile 的 `bootloader_prompts` 為 `()`、`session.state == "ATTACHED"`、無 `LOGIN_REQUIRED` / `REBOOTING` / `PASSTHROUGH` 條件
- **THEN** result `classification` 為 `"ATTACHED_NOT_READY"`、`recommended_action` 為 `"console_attach"`（既有行為，向後相容）

#### Scenario: bootloader prompt and OS prompt both could match

- **WHEN** `bridge.rx_tail` 同時可能匹配 `prompt_regex`（OS）與 `bootloader_prompts`
- **THEN** 因 self_test 在 `state == "ATTACHED"` 才走 bootloader 分支，而非在 probe 後分類，因此實務上不會與 OS prompt 同步成立；若 ATTACHED 路徑下 RX tail 命中 bootloader regex，SHALL 取 `BOOTLOADER` classification

### Requirement: ATTACHED 排除既有子分類並命中 bootloader 後的 self_test 證據欄位

`BOOTLOADER_RX_TAIL_BYTES` SHALL 為 daemon 內部常數（`sw_core/constants.py`，初值 512），不暴露為 RPC 入參。

- `matched_prompt: str` — 命中的 regex 字面值。
- `rx_tail: str` — `clean_text(bridge.rx_tail(BOOTLOADER_RX_TAIL_BYTES))` 的結果，作為 agent 判斷階段（kernel banner / boot menu / U-Boot prompt）的證據。

#### Scenario: bootloader prompt visible in RX tail

- **WHEN** session profile 帶 `bootloader_prompts: ["^=> $"]`、`session.state == "ATTACHED"`、`bridge.rx_tail(512)` 末行為 `"=> "`
- **AND** caller 以預設模式（`strict_human_lock=False`）呼叫 `session.self_test`
- **THEN** result `ok` 為 `True`、`classification` 為 `"BOOTLOADER"`、`recommended_action` 為 `"recover_interactive"`、`matched_prompt` 為 `"^=> $"`、`rx_tail` 含子字串 `"=> "`

### Requirement: self_test result SHALL expose recovery_mode in lease_context

`SessionManager.self_test` 的所有 return（不分 classification）SHALL 在 `_lease_context` 既有 `interactive_owner` / `human_attached` 兩欄之外，新增 `recovery_mode: bool`：當 lease 存在且 `lease.recovery_mode == True` 時為 `true`，其他情況（無 lease、agent 一般 lease、human lease）為 `false`。

#### Scenario: recovery lease in progress

- **WHEN** session 已經有 lease owner 為 `"agent"`、`lease.recovery_mode == True`
- **AND** caller 呼叫 `session.self_test`
- **THEN** result 含 `recovery_mode == true`、`interactive_owner == "agent"`、`human_attached == false`

#### Scenario: no lease

- **WHEN** session 無 active lease
- **THEN** result 含 `recovery_mode == false`、`interactive_owner == null`、`human_attached == false`

### Requirement: profile parser SHALL accept optional bootloader_prompts list

profile 載入流程 SHALL 接受可選 YAML 欄位 `bootloader_prompts: list[str]`（預設 `[]`）。loader SHALL 只保留 list 中的 `str` 元素，並在 `ProfileTemplate.bootloader_prompts` 與 `SessionProfile.bootloader_prompts` 內以 immutable `tuple[str, ...]` 儲存。每個字串元素 SHALL 為 Python regex 字串（與既有 `prompt_regex` 同 flavor）；loader SHALL NOT 驗證 regex 在 RX tail 上的可行性（profile 維護者責任）。

#### Scenario: profile without bootloader_prompts

- **WHEN** profile YAML 不含 `bootloader_prompts` key
- **THEN** profile 載入成功、`profile.bootloader_prompts` 為 `()`、self_test 行為與導入此欄位前一致

#### Scenario: profile with bootloader_prompts list

- **WHEN** profile YAML 含 `bootloader_prompts: ["^=> $", "^Marvell>> $"]`
- **THEN** profile 載入成功、`profile.bootloader_prompts == ("^=> $", "^Marvell>> $")`

### Requirement: self_test SHALL 回報 RELEASED handoff 狀態與可收回性

當 session 處於 `RELEASED` 狀態，`SessionManager.self_test` SHALL 在 result 中加入 handoff
provenance 與唯讀偵測結果：
- `released_by` / `released_at` / `reason` — release 來源、時間、原因。
- `external_holder` — 唯讀偵測（讀 `/proc` 或 `lsof`，**不開 tty、不碰 I/O**）所得的外部持有者
  pid 清單；無持有者時為 `none`／空。
- `reclaimable` — 當無外部持有者時為 `true`，否則 `false`。
- `recommended_action` — 有持有者時為 `wait_external_flash`；無持有者時為 `device_attach`。

唯讀偵測 SHALL NOT 對 raw device 進行任何開啟或讀寫，以免干擾外部燒錄。

#### Scenario: RELEASED 且外部仍在燒錄

- **WHEN** session 為 `RELEASED`，唯讀偵測顯示外部 process（如 flasher）仍持有該裝置
- **AND** caller 呼叫 `session.self_test`
- **THEN** result 含 `external_holder` 為非空 pid 清單、`reclaimable=false`、`recommended_action="wait_external_flash"`
- **AND** result 含 `released_by` / `released_at`

#### Scenario: RELEASED 且外部已結束（可安全收回）

- **WHEN** session 為 `RELEASED`，唯讀偵測顯示已無外部持有者
- **AND** caller 呼叫 `session.self_test`
- **THEN** result 含 `external_holder` 為 `none`／空、`reclaimable=true`、`recommended_action="device_attach"`

### Requirement: self_test SHALL expose human_active in every result

`SessionManager.self_test` 的所有 return SHALL 在最外層 dict 包含 `human_active: boolean`：當 session 存在 human lease 且 `now - last_human_input_at <= HUMAN_ACTIVE_WINDOW_S`（60s）時為 `true`；其他情況（無 lease、agent owner、human lease 但已閒置超過視窗）為 `false`。

#### Scenario: human lease present and active

- **WHEN** session 有 human lease，且 `now - last_human_input_at <= 60s`
- **THEN** result 含 `human_attached == True` 且 `human_active == True`

#### Scenario: no lease

- **WHEN** session 無 interactive lease
- **THEN** result 含 `human_attached == False` 且 `human_active == False`

### Requirement: self_test 預設建議 SHALL 依 human_active 判斷

此欄位 SHALL 與既有 `human_attached` 並存且不改變 `human_attached` 語意（`human_attached` 仍為「有 human lease」）。在**預設模式**（`strict_human_lock=False`）下，`self_test` 的 idle 相關 `recommended_action` SHALL 以 `human_active`（而非 `human_attached`）為依據——閒置（`human_active=False`）的 human lease SHALL NOT 阻擋 readiness 判定或 agent 操作建議。

#### Scenario: human lease present but idle

- **WHEN** session 有 human lease，但 `now - last_human_input_at > 60s`
- **THEN** result 含 `human_attached == True` 且 `human_active == False`
- **AND** `recommended_action` SHALL NOT 因 human lease 而要求 wait/detach（不被閒置 human 阻擋）

### Requirement: self_test 嚴格模式 SHALL 保留任何 human lease 閘門

`strict_human_lock=True` 為明確 opt-in 的嚴格模式，刻意尊重**任何** human lease（不論 active/idle），故其 `HUMAN_INTERACTIVE_ACTIVE` / `wait_or_detach_console` 行為 SHALL NOT 受 `human_active` 放寬影響——這是設計上的刻意例外。

#### Scenario: strict 模式不因 human idle 放寬

- **WHEN** `strict_human_lock=True` 且存在 human lease（不論 active/idle）
- **THEN** `HUMAN_INTERACTIVE_ACTIVE` / `wait_or_detach_console` 行為不受 `human_active` 放寬影響

### Requirement: self_test SHALL expose command_capable in every result

`SessionManager.self_test` 的所有 return SHALL 在最外層 dict 包含 `command_capable: boolean`，其值為 `bool(profile.ready_probe.strip())`。此欄位讓呼叫端能區分「ATTACHED 但本來就不可下命令」與「ATTACHED 且應可進 READY」。

#### Scenario: passthrough profile without ready_probe

- **WHEN** session 綁定的 profile `ready_probe` 為空字串
- **THEN** result 含 `command_capable == False`

#### Scenario: profile with ready_probe

- **WHEN** session 綁定的 profile `ready_probe` 非空
- **THEN** result 含 `command_capable == True`

### Requirement: Rust self_test SHALL expose passive transport suspicion without masking terminal login errors

Rust 0.5.1（BC-21）在非 passthrough、有效 `ATTACHED` 或 `READY` bridge 中，SHALL 以目前 bridge epoch reader 已見的非空原始 RX 與 writer 的已確認 TX 建立查詢時診斷。診斷資料 SHALL 只包含數值與 monotonic 時間，不保存 payload，且 SHALL NOT 送 probe、console bytes 或任何 UART TX。

reader 確認讀到非空原始 RX 後，SHALL 在 WAL append 與 observer 之前、以不跨越這兩者的短臨界區記錄目前 epoch 的 RX 時間與序號並清除 TX witness；原有 WAL、observer 與下游資料流順序 SHALL 保持不變。writer SHALL 以此提早記錄的序號判斷 TX 期間是否已有 RX。

#### Scenario: 有效 bridge 的被動觀測不送 TX

- **WHEN** Rust 0.5.1（BC-21）在非 passthrough、有效 ATTACHED 或 READY bridge 查詢 transport 診斷
- **THEN** 以目前 epoch 的非空原始 RX 與已確認 TX 建立僅含數值與 monotonic 時間的診斷，不保存 payload，不送 probe、console bytes 或任何 UART TX

### Requirement: 非 passthrough 有效 bridge 的 RX quiet 與 TX witness SHALL 判定 transport 狀態

目前 epoch 曾收到非空 RX 並連續靜默至少 60 秒時，`session.list` 與 self-test 巢狀 session SHALL 條件式包含 `transport_health.status == "rx_quiet"`；這個狀態只表示 RX 靜默，SHALL NOT 單獨改變 self-test classification。若既有 TX 為 `Completed(n>0)`、結果不是 unknown、完成期間 reader 沒有讀到 RX，且完成觀測後再經至少 10 秒仍無 RX，`status` SHALL 為 `stall_suspected`。60 秒與 10 秒是獨立條件，SHALL NOT 要求 TX 發生在 60 秒之後。Rejected、NotSubmitted、Unknown SHALL NOT 建立 witness；連續 TX SHALL NOT 延後第一筆未獲 RX witness 的期限。

#### Scenario: quiet without qualifying TX is not reported as a stall

- **WHEN** session 有過非空 RX 且已靜默 60 秒
- **AND** 沒有確認完成、非 unknown、完成期間零 RX 的 TX witness
- **THEN** `transport_health.status` 為 `rx_quiet`
- **AND** self-test 保留既有分類，不回 `TRANSPORT_STALL`

### Requirement: 非 passthrough 有效 bridge 的 TRANSPORT_STALL SHALL 保留登入終態與既有分類優先序

只有 `stall_suspected` 且沒有更高優先序的安全／busy／quiet／passthrough／bootloader／RX_FLOOD 分類時，self-test SHALL 回 `ok=true`、`classification="TRANSPORT_STALL"`、`recommended_action="check_host_transport"`，頂層 `transport_health` 與巢狀 session 使用同一快照，且 SHALL NOT 回 `probe_ok`。結果 SHALL 保留原 `last_error`、`last_error_detail`、state、reprobe 資料與 `state.json`；`CREDENTIALS_UNRESOLVED` 等登入終態 SHALL 保持不變。

#### Scenario: terminal credentials error remains visible while transport is suspected

- **WHEN** session 為 `ATTACHED`、`last_error="CREDENTIALS_UNRESOLVED"`，且同世代曾有 RX、60 秒靜默與有效 TX 後 10 秒仍無 RX
- **THEN** session 保留原帳密終態與 detail/state/reprobe 資料
- **AND** `session.list` 顯示 `stall_suspected`，self-test 回 `TRANSPORT_STALL`／`check_host_transport`
- **AND** 診斷本身的 UART bytes、write、OS submit、WAL TX 與 state 寫入數量不增加

### Requirement: 被動 transport 診斷 SHALL 限制佐證宣稱與平台提示

`corroboration` SHALL 固定為 `not_collected`，不得把被動觀測表述成已證實 USB STALL。只有可信 busid 才能附該裝置的人工作業提示；Windows SHALL NOT 輸出 Linux `/sys`／sudo 指令。

#### Scenario: 未蒐集佐證不宣稱 USB STALL

- **WHEN** 回傳被動 transport 診斷
- **THEN** `corroboration` 固定為 `not_collected`，不表述成已證實 USB STALL；只有可信 busid 才附該裝置人工作業提示，Windows 不輸出 Linux `/sys`／sudo 指令

### Requirement: transport_health SHALL 在 RX 恢復或離開有效範圍時清除

RX 恢復、bridge epoch 更換或離開有效 `ATTACHED`／`READY` 監測範圍 SHALL 立即清除 `transport_health`；監測期間外的 TX／RX SHALL NOT 在重新進入後被沿用，重新進入 SHALL 從新證據累積。欄位缺席不代表 transport 已通過健康驗證。

#### Scenario: RX recovery clears passive observation

- **WHEN** 非空原始 RX 在 actor dispatch 前已到 `RxShared`
- **THEN** 原 `stall_suspected`／`rx_quiet` 立即由下一次查詢清除
- **AND** 原登入終態與重探資料維持不變

### Requirement: Rust TCP raw ownership SHALL participate in self-test and reprobe through its lease mirror

Rust 0.5.1（BC-23）中，存活的 TCP/Telnet raw owner SHALL 以 session-layer mirror lease 參與 `self-test` 的 `interactive_owner`、`human_attached` 與 `human_active` 計算。`human_active` 依最後一次真實 TCP raw input 的 60 秒視窗判定；鏡像 lifetime 為內部欄位，不改變 RPC schema。

#### Scenario: TCP raw owner appears in self-test context

- **WHEN** READY 或 ATTACHED session 有存活 TCP/Telnet raw owner並已建立 mirror lease
- **AND** mirror guard 開放
- **AND** 呼叫 `session.self_test`
- **THEN** result 回報該 human 的 `interactive_owner` 與 `human_attached == true`
- **AND** 最後一次真實鍵入在 60 秒內時 `human_active == true`

### Requirement: guard 開放期間 TCP mirror SHALL 暫緩 reprobe 並保留在途 mirror

人類活動窗內，readiness reprobe SHALL 暫緩。self-test、lease refresh 或 agent command 在途期間不得因 raw owner 被 suspend 而拆除 mirror；agent 完成後 deferred input SHALL 只回放一次。

#### Scenario: recent TCP input defers readiness reprobe

- **WHEN** TCP raw owner 最近 60 秒內有真實輸入，session 處於允許 reprobe 的狀態
- **THEN** 自動 reprobe 尊重 human activity window，不啟動 login probe
- **AND** 超過活動窗後再依既有 reprobe 排程判定

#### Scenario: self-test and refresh during an agent command preserve the mirror

- **WHEN** agent command 已 suspend TCP raw owner，human bytes 正在 deferred buffer
- **AND** 呼叫 `session.self_test` 或 interactive refresh
- **AND** mirror guard 開放
- **THEN** TCP mirror lease 不被拆除，agent command 的 TX 仲裁不變
- **AND** command 結束後 deferred bytes 恰回放一次

### Requirement: TCP self-test 與 reprobe mirror 的 guard 關閉與重開例外

上述 self-test 與 reprobe mirror 行為適用於 guard 開放期間。flash、handoff、release 等 guard 關閉期間不建立、不回放、不提升 TCP mirror lease；既有 mirror 簿記會在同步路徑撤除。guard 剛開放至下一次 sync 之間，TCP human 可能暫時沒有 mirror lease，agent command 依既有仲裁執行。此例外期間 raw ownership、admission、suspend／resume、deferred input、回放與 raw／line 輸入路由 SHALL 維持修前 Rust 基線；guard 開放時仍適用上述 mirror 驗收。

#### Scenario: guard closed removes mirror bookkeeping

- **WHEN** guard 關閉期間的既有同步路徑處理存活 TCP raw owner
- **THEN** 同步路徑撤除既有 mirror 簿記，guard 剛開放至下一次 sync 之間 TCP human 可能暫時沒有 mirror lease，agent command 依既有仲裁執行
- **AND** raw ownership、suspend／resume、deferred input、回放及 raw／line 路由維持修前 Rust 基線

