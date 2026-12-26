## Purpose

定義 session interactive lease 的對外契約，包含 READY-only 預設行為、Issue #44 bootloader recovery 的 `allow_attached` opt-in、human lease stash/restore、recovery timeout cap 與 `recovery_mode` 回傳欄位。
## Requirements
### Requirement: interactive_open SHALL accept allow_attached opt-in for bootloader recovery

`SessionManager.interactive_open` SHALL 接受 `allow_attached: bool = False` keyword argument。`session.interactive_open` RPC SHALL 從 `params.get("allow_attached", False)` 讀取此參數並傳遞給 SessionManager。`session interactive-open` CLI SHALL 接受 `--allow-attached` flag（store_true，default False），無此 flag 時值為 `False`。

當 `allow_attached == False`（預設）時，`interactive_open` SHALL 維持既有 READY-only gate 行為。

#### Scenario: allow_attached=False rejects ATTACHED state

- **WHEN** `session.state == "ATTACHED"`、無論是否在 BOOTLOADER 子狀態
- **AND** caller 呼叫 `interactive_open(selector, allow_attached=False)`（或省略）
- **THEN** result `ok` 為 `False`、`error_code` 為 `"SESSION_NOT_READY"`（既有行為，向後相容）

### Requirement: allow_attached 鎖內 gate 拒絕缺失 session 與其他狀態

當 `allow_attached == True` 時，`interactive_open` SHALL 改用以下 gate 邏輯（在 `_lock` 內以原子方式執行）：

1. `session is None` 或 `session.bridge is None` → 回 `SESSION_NOT_READY`。
4. 其他 state（`ATTACHING` / `RECOVERING` / `PASSTHROUGH` 等）→ 回 `SESSION_NOT_READY`。

#### Scenario: opt-in 拒絕缺失 bridge 與其他 state

- **WHEN** `interactive_open` 的 `allow_attached == True`，且 `session is None`、`session.bridge is None` 或其他 state（`ATTACHING` / `RECOVERING` / `PASSTHROUGH` 等）
- **THEN** 在 `_lock` 內以原子方式回 `SESSION_NOT_READY`

### Requirement: allow_attached 鎖內 gate 保持 READY 路徑

當 `allow_attached == True` 時，`interactive_open` SHALL 改用以下 gate 邏輯（在 `_lock` 內以原子方式執行）：

2. `session.state == "READY"` → 走原 READY 路徑、不檢查 bootloader（`allow_attached` 在 READY 下無作用）。

#### Scenario: allow_attached=True with READY state behaves like normal interactive_open

- **WHEN** `session.state == "READY"`
- **AND** caller 呼叫 `interactive_open(selector, allow_attached=True)`
- **THEN** result 與 `allow_attached=False` 在 READY 下相同（不檢查 bootloader/banner、`recovery_mode` 為 `False`）

### Requirement: allow_attached 鎖內 gate 匹配 bootloader prompt

當 `allow_attached == True` 時，`interactive_open` SHALL 改用以下 gate 邏輯（在 `_lock` 內以原子方式執行）：

3. `session.state == "ATTACHED"` 且 `bridge.snapshot()["running"]` 與 `["serial_alive"]` 與 `["vtty_alive"]` 皆 True → 對 `bridge.rx_tail(BOOTLOADER_RX_TAIL_BYTES)` 依序判定：
   - 末行匹配 `profile.bootloader_prompts` 任一條（bootloader prompt，如 `=>`）→ 開 lease（`recovery_mode=True`），回應 `boot_interrupt` 省略或為 `False`。

#### Scenario: allow_attached=True opens lease in BOOTLOADER

- **WHEN** `session.state == "ATTACHED"`、bridge healthy、`bridge.rx_tail(512)` 末行匹配 profile.bootloader_prompts 任一條
- **AND** caller 呼叫 `interactive_open(selector, allow_attached=True)`
- **THEN** result `ok` 為 `True`、回傳 `interactive_id`，且該 lease 的 `recovery_mode == True`、回應 `boot_interrupt` 非 `True`

### Requirement: allow_attached 鎖內 gate 無 bootloader prompt 才判斷 banner

當 `allow_attached == True` 時，`interactive_open` SHALL 改用以下 gate 邏輯（在 `_lock` 內以原子方式執行）：

`session.state == "ATTACHED"` 且 `bridge.snapshot()["running"]` 與 `["serial_alive"]` 與 `["vtty_alive"]` 皆 True → 對 `bridge.rx_tail(BOOTLOADER_RX_TAIL_BYTES)` 依序判定：
- 否則，RX tail 命中 boot banner（`detect_boot_banner`，比對 `BOOT_BANNER_PATTERNS`＝`U-Boot` 版本行／`Hit any key to stop autoboot` autoboot 倒數行；#130 既有單一事實來源）→ 開 lease（`recovery_mode=True`），回應標 `boot_interrupt: True`（表「autoboot 倒數窗中斷模式」，供呼叫端連打按鍵中斷 autoboot）。

#### Scenario: allow_attached=True opens lease during autoboot countdown (banner)

- **WHEN** `session.state == "ATTACHED"`、bridge healthy、`bridge.rx_tail(512)` 未匹配 `bootloader_prompts` 但命中 `detect_boot_banner`（如末段含 `Hit any key to stop autoboot`）
- **AND** caller 呼叫 `interactive_open(selector, allow_attached=True)`
- **THEN** result `ok` 為 `True`、回傳 `interactive_id`、該 lease `recovery_mode == True`，且回應 `boot_interrupt == True`

### Requirement: allow_attached 鎖內 gate 無 prompt 與 banner 才判斷登入

當 `allow_attached == True` 時，`interactive_open` SHALL 改用以下 gate 邏輯（在 `_lock` 內以原子方式執行）：

`session.state == "ATTACHED"` 且 `bridge.snapshot()["running"]` 與 `["serial_alive"]` 與 `["vtty_alive"]` 皆 True → 對 `bridge.rx_tail(BOOTLOADER_RX_TAIL_BYTES)` 依序判定：
- 否則，RX tail 命中該 session 的 `login_regex` 或 `password_regex`（`login_fsm.matches_login_or_password`；#174）→ 開 lease（`recovery_mode=True`），回應標 `login_required: True`（表「板子健康、只差登入」，供呼叫端用 `interactive-send` 打帳密把 session 救回 `READY`，不必整個 `device release`）。

#### Scenario: allow_attached=True opens lease when RX tail is at a login/password prompt

- **WHEN** `session.state == "ATTACHED"`、bridge healthy、`bridge.rx_tail(512)` 未匹配 `bootloader_prompts` 也未命中 `detect_boot_banner`，但命中該 session 的 `login_regex` 或 `password_regex`
- **AND** caller 呼叫 `interactive_open(selector, allow_attached=True)`
- **THEN** result `ok` 為 `True`、回傳 `interactive_id`、該 lease `recovery_mode == True`，且回應 `login_required == True`（`boot_interrupt` 省略或非 `True`）

### Requirement: allow_attached 鎖內 gate 拒絕三者皆未命中

當 `allow_attached == True` 時，`interactive_open` SHALL 改用以下 gate 邏輯（在 `_lock` 內以原子方式執行）：

`session.state == "ATTACHED"` 且 `bridge.snapshot()["running"]` 與 `["serial_alive"]` 與 `["vtty_alive"]` 皆 True → 對 `bridge.rx_tail(BOOTLOADER_RX_TAIL_BYTES)` 依序判定：
- 三者皆未命中 → 回 `SESSION_NOT_READY`、`error_detail: "NOT_BOOTLOADER"`。

#### Scenario: allow_attached=True rejects ATTACHED without bootloader, banner, nor login/password match

- **WHEN** `session.state == "ATTACHED"`、bridge healthy、`bridge.rx_tail(512)` 既不匹配任何 `bootloader_prompts`、不命中 `detect_boot_banner`，也不匹配 `login_regex` / `password_regex`
- **AND** caller 呼叫 `interactive_open(selector, allow_attached=True)`
- **THEN** result `ok` 為 `False`、`error_code` 為 `"SESSION_NOT_READY"`、`error_detail` 為 `"NOT_BOOTLOADER"`

### Requirement: banner 與 login recovery lease 的共同屬性與 TX

當 `allow_attached == True` 時，`interactive_open` SHALL

`session.state == "ATTACHED"` 且 `bridge.snapshot()["running"]` 與 `["serial_alive"]` 與 `["vtty_alive"]` 皆 True →
banner／login 命中所授予的 lease 與 prompt 命中者相同（`recovery_mode=True`、`owner` 沿用 `--owner`，預設 `agent`、human lease stash/restore 行為一致）；差異僅在回應的 `boot_interrupt` / `login_required` 欄位（兩者互斥、additive，向後相容）。此 lease 的 TX 不受 #130 boot quiet window gate（human/lease TX 永不 gate），故 agent 可於倒數窗連打按鍵中斷 autoboot，或於 login lease 下用 `interactive-send` 打帳密。

#### Scenario: banner 與 login lease 保持 recovery 屬性

- **WHEN** `allow_attached == True`、session 為 ATTACHED、bridge 的 running/serial_alive/vtty_alive 皆 True，且依序判定未匹配 bootloader prompt 而命中 boot banner，或前兩者皆未命中而命中 login/password
- **THEN** 所授予的 lease 與 prompt 命中者相同，差異僅在互斥的 `boot_interrupt` / `login_required` 欄位；此 lease 的 TX 不受 boot quiet window gate

### Requirement: recovery interactive lease SHALL stash human lease and restore on close

當 `interactive_open(allow_attached=True)` 在 ATTACHED + bootloader 命中下開 lease 時，若 `_refresh_interactive_locked(session)` 回非 None 且 owner 以 `"human:"` 開頭，daemon SHALL 採 **stash-and-restore** 機制——把 human session-layer lease 從 `self._interactive` 暫存到 `session._stashed_human_lease`、呼叫 `bridge.suspend_interactive()` 切換 bridge-layer ownership、開出 agent recovery lease；recovery 結束時 SHALL 還原 stashed lease 並 resume bridge-layer ownership。

#### Scenario: recovery lease auto-expires resumes human

- **WHEN** recovery lease 已開、human 已 stashed
- **AND** `lease.expired()` 變成 True、agent 後續呼叫 `interactive_send`
- **THEN** `interactive_send` 走 expired close path（與 `interactive_close` 相同的 stash 還原流程）、回傳 `ok: false` / `error_code: "INTERACTIVE_EXPIRED"`

### Requirement: recovery 開啟時原子暫存既有 human lease

當 `interactive_open(allow_attached=True)` 在 ATTACHED + bootloader 命中下開 lease 時，若 `_refresh_interactive_locked(session)` 回非 None 且 owner 以 `"human:"` 開頭，daemon SHALL 採 **stash-and-restore** 機制——

具體步驟（在 `_lock` 內以原子方式執行）：

1. 將該 human lease 從 `self._interactive` pop 移除，並指派給 `session._stashed_human_lease`。
2. 將 `session.interactive_session_id` 設為 None。

#### Scenario: open recovery with human lease stashes existing lease

- **WHEN** session 既有 lease owner `"human:abc"`（透過 `console-attach` 開）、ATTACHED + bootloader 命中
- **AND** agent 呼叫 `interactive_open(allow_attached=True, owner="agent")`
- **THEN** human lease 從 `self._interactive` 移除、`session._stashed_human_lease` 指向該 lease、`bridge.suspend_interactive()` 被呼叫一次、新 recovery lease.recovery_mode=True、suspended_human=True、`session.interactive_session_id` 指向 recovery lease

### Requirement: recovery 開啟時原子 suspend 並建立 agent lease

當 `interactive_open(allow_attached=True)` 在 ATTACHED + bootloader 命中下開 lease 時，若 `_refresh_interactive_locked(session)` 回非 None 且 owner 以 `"human:"` 開頭，daemon SHALL 採 **stash-and-restore** 機制——

具體步驟（在 `_lock` 內以原子方式執行）：

3. 呼叫 `bridge.suspend_interactive()`（與 self_test 共用機制）。
4. 開出新的 agent recovery lease（`recovery_mode=True`、`suspended_human=True`）並置入 `self._interactive`、`session.interactive_session_id` 指向此 lease、`bridge.set_interactive_owner("agent")`。

#### Scenario: human stash 後建立 recovery agent lease

- **WHEN** `interactive_open(allow_attached=True)` 在 ATTACHED + bootloader 命中下開 lease，且 `_refresh_interactive_locked(session)` 回非 None、owner 以 `"human:"` 開頭
- **THEN** 在 `_lock` 內以原子方式呼叫 `bridge.suspend_interactive()`，開出 `recovery_mode=True`、`suspended_human=True` 的 agent lease 並設 bridge owner 為 `"agent"`

### Requirement: recovery close 原子移除 recovery lease

當 recovery lease 透過 `interactive_close` 或 `lease.expired()` 走 close path 時，daemon SHALL：

1. 從 `self._interactive` pop recovery lease、`session.interactive_session_id` 設為 None。

#### Scenario: close path 移除 recovery lease

- **WHEN** recovery lease 透過 `interactive_close` 或 `lease.expired()` 走 close path
- **THEN** 從 `self._interactive` pop recovery lease、`session.interactive_session_id` 設為 None

### Requirement: recovery close 在鎖外 resume 與 flush human bytes

當 recovery lease 透過 `interactive_close` 或 `lease.expired()` 走 close path 時，daemon SHALL：

2. 若 `lease.suspended_human == True`：
   - 回傳 lock 外 post-close action 呼叫 `bridge.resume_interactive()`。`resume_interactive` 既有實作會將 `_suspended_owner` 還原為 human、把 deferred buffer 中累積的 human bytes 以 `bridge.send_bytes(source="human:<client_id>", payload=<deferred>)` 一次性 flush 到 UART。

#### Scenario: refresh caller returning busy still resumes human

- **WHEN** recovery lease 已開、human 已 stashed，且 `lease.expired()` 變成 True
- **AND** 後續 caller 經由 `_refresh_interactive_locked` 清理 expired recovery lease 後仍要回 `SESSION_INTERACTIVE_BUSY`
- **THEN** caller SHALL 先在 `SessionManager._lock` 外執行 post-close action，呼叫 `bridge.resume_interactive()` flush deferred bytes，再回傳 busy result

### Requirement: recovery close 按存活條件還原或丟棄 stash

當 recovery lease 透過 `interactive_close` 或 `lease.expired()` 走 close path 時，daemon SHALL：

2. 若 `lease.suspended_human == True`：
   - 從 `session._stashed_human_lease` 取出 stashed lease。若 stashed 仍未 expire 且 `bridge.console_has_external_peer(client_id) == True`，SHALL 把 stashed lease 還原回 `self._interactive`、`session.interactive_session_id` 指向它、呼叫 `bridge.set_interactive_owner(stashed.owner)`。否則 SHALL 丟棄 stashed lease（human 已離開或 lease 已 expire）。
   - 將 `session._stashed_human_lease` 設為 None。

#### Scenario: close recovery flushes deferred buffer and restores human lease

- **WHEN** recovery lease 已開、human 在期間從 console 寫入若干 bytes（這些 bytes 進入 deferred buffer）、stashed human lease 仍未 expire、human 仍 console-attached
- **AND** agent 呼叫 `interactive_close`
- **THEN** recovery lease 從 `_interactive` 移除、`bridge.resume_interactive()` 被呼叫一次、`bridge.send_bytes(<deferred bytes>, source="human:abc")` 被呼叫一次、stashed human lease 還原回 `self._interactive`、`session.interactive_session_id` 指向 human lease、`session._stashed_human_lease` 為 None

#### Scenario: close recovery discards expired stash

- **WHEN** recovery lease 已開、stashed human lease 在 recovery 期間 expire（`lease.expired() == True`）
- **AND** agent 呼叫 `interactive_close`
- **THEN** recovery lease 移除、`bridge.resume_interactive()` 被呼叫一次（仍 flush 任何 deferred bytes）、stashed human lease 被丟棄、`session._stashed_human_lease` 為 None、session 回到「無 lease」狀態

#### Scenario: close recovery discards stash when human detached

- **WHEN** recovery lease 已開、human 在 recovery 期間透過 `console-detach` 斷開（或 console connection 自然中斷）、`bridge.console_has_external_peer(client_id) == False`
- **AND** agent 呼叫 `interactive_close`
- **THEN** stashed human lease 被丟棄、session 回到「無 lease」狀態

### Requirement: recovery stash 欄位生命週期

`SessionRuntime` SHALL 新增欄位 `_stashed_human_lease: InteractiveLease | None = None`。此欄位只在 recovery lease 存在時非 None；recovery close 後恢復 None。

#### Scenario: stash 欄位在 recovery close 後清空

- **WHEN** recovery lease close
- **THEN** `SessionRuntime._stashed_human_lease` 恢復 None；此欄位只在 recovery lease 存在時非 None

### Requirement: 無既有 lease 的 recovery 不 suspend 或 resume

如果開 recovery lease 當下 `_refresh_interactive_locked` 回 None（無既有 lease），SHALL NOT 呼叫 `suspend_interactive`、SHALL 將 lease.suspended_human 設為 False、close 時亦 SHALL NOT 呼叫 `resume_interactive`。

#### Scenario: open recovery without human attached

- **WHEN** session 無 lease、ATTACHED + bootloader 命中
- **AND** agent 呼叫 `interactive_open(allow_attached=True, owner="agent")`
- **THEN** `bridge.suspend_interactive()` SHALL NOT 被呼叫、lease.suspended_human=False、`session._stashed_human_lease` 維持 None

### Requirement: recovery lease SHALL enforce MAX_RECOVERY_LEASE_S timeout cap

當 `interactive_open(allow_attached=True)` 開 lease 時，daemon SHALL 對 caller 傳入的 `timeout_s` 做 `min(timeout_s, MAX_RECOVERY_LEASE_S)` 的 clamp。`MAX_RECOVERY_LEASE_S` SHALL 是 daemon 內部常數（`sw_core/constants.py`，初值 120.0），不暴露為 RPC 入參。Result 內 `session` 或 lease snapshot SHALL 反映實際生效的 `timeout_s`，使 caller 能觀察到 clamp 結果。

READY 路徑（`allow_attached=False` 或 `state == "READY"`）SHALL NOT 受此 clamp 影響。

#### Scenario: clamp caller-supplied timeout

- **WHEN** caller 呼叫 `interactive_open(allow_attached=True, timeout_s=600.0)`、ATTACHED + bootloader 命中
- **THEN** lease.timeout_s == 120.0、result 反映實際 timeout 為 120.0

#### Scenario: small timeout passes through

- **WHEN** caller 呼叫 `interactive_open(allow_attached=True, timeout_s=30.0)`、ATTACHED + bootloader 命中
- **THEN** lease.timeout_s == 30.0（不被 clamp）

#### Scenario: READY path unaffected

- **WHEN** caller 呼叫 `interactive_open(allow_attached=True, timeout_s=600.0)`、`session.state == "READY"`
- **THEN** lease.timeout_s == 600.0（READY 路徑不受 recovery clamp 約束）

### Requirement: lease snapshot SHALL expose recovery_mode field

`InteractiveLease` SHALL 新增 `recovery_mode: bool`（預設 False）與 `suspended_human: bool`（預設 False）兩個欄位。`recovery_mode` SHALL 在以下處透出：

- `SessionManager._lease_context(lease)` 的 return dict（被 `self_test` 使用）。
- `SessionManager.interactive_status` 的 return dict（在 `lease` / `session` 旁的最外層）。
- `SessionManager.interactive_open` 開 lease 成功時的 return dict（最外層）。

`suspended_human` SHALL 為 daemon 內部 lifecycle 旗標，不必透出至 RPC result（避免 caller 依賴內部實作細節）。

#### Scenario: recovery_mode visible to caller

- **WHEN** agent 呼叫 `interactive_open(allow_attached=True)` 成功
- **THEN** result 最外層 `recovery_mode == true`

#### Scenario: recovery_mode visible in interactive_status

- **WHEN** recovery lease 開著、agent 呼叫 `interactive_status(interactive_id)`
- **THEN** result 最外層 `recovery_mode == true`

#### Scenario: recovery_mode false for normal READY lease

- **WHEN** agent 在 READY 狀態呼叫 `interactive_open(allow_attached=False)` 成功
- **THEN** result `recovery_mode == false`

### Requirement: recovery lease SHALL NOT preempt non-human lease

`interactive_open(allow_attached=True)` 的「stash human lease」行為 SHALL 僅限於既有 lease owner 以 `"human:"` 開頭的情況。若 `_refresh_interactive_locked(session)` 回非 None lease 且 owner **不**以 `"human:"` 開頭（例如 owner=`"agent"` 的既有 interactive lease 或 command path lease），SHALL 回 `ok: false` / `error_code: "SESSION_INTERACTIVE_BUSY"`，不執行 stash。

理由：recovery 的設計目的是不打擾人類觀察者；agent 之間的搶 lease 沒有同樣的協作正當性，應由 caller 自行協調而非由 daemon 強制 stash。

#### Scenario: agent lease present blocks new recovery lease

- **WHEN** session 已有 lease owner `"agent"`、`recovery_mode == False`
- **AND** agent 呼叫 `interactive_open(allow_attached=True)`
- **THEN** result `ok` 為 `False`、`error_code` 為 `"SESSION_INTERACTIVE_BUSY"`、stashed lease 不被建立

#### Scenario: existing recovery lease blocks new recovery lease

- **WHEN** session 已有 recovery lease（owner=`"agent"`、`recovery_mode == True`）
- **AND** 同一個或另一個 agent 呼叫 `interactive_open(allow_attached=True)`
- **THEN** result `error_code` 為 `"SESSION_INTERACTIVE_BUSY"`、不影響既有 recovery lease 與 stashed human lease

### Requirement: UARTBridge SHALL track last real human input time

`UARTBridge` SHALL 記錄當前 human interactive owner 的「最後一次真實鍵入時間」`last_human_input_at`。此時間 SHALL 僅在 human owner 真實鍵入（`_handle_console_rx` 的 human-owner 直送路徑）時更新，SHALL NOT 因 broker 週期 probe 的 RX 或 agent 命令注入而更新。`UARTBridge.snapshot()` SHALL 對外暴露此值。

#### Scenario: human keystroke updates last_human_input_at

- **WHEN** human owner 經其 console 送出真實位元組
- **THEN** bridge 的 `last_human_input_at` 更新為當前時間

#### Scenario: broker probe does not update last_human_input_at

- **WHEN** broker 週期 probe 在 UART 上產生 RX，但無 human owner 鍵入
- **THEN** `last_human_input_at` SHALL NOT 因此更新

### Requirement: human lease SHALL be soft-preemptible when idle

當 agent 要取得 interactive 控制權、而 session 存在 human lease 但該 human **非 active**（`now - last_human_input_at > HUMAN_ACTIVE_WINDOW_S`，`HUMAN_ACTIVE_WINDOW_S = 60s`）時，`SessionManager` SHALL 允許 agent 以 **soft preempt** 取得 owner：沿用既有 `suspend_interactive()` / `_deferred_buffers` 將 human 降級（human 鍵入進 deferral 暫存），agent 結束後 SHALL `resume_interactive()` 還原並回放，human console SHALL NOT 被中斷。

當 human **為 active**（視窗內有真實鍵入）時，SHALL 維持既有行為，agent SHALL NOT 奪取互動 owner（命令仍走 deferral 共存路徑）。

#### Scenario: agent preempts idle human lease

- **WHEN** session 有 human lease，且 `now - last_human_input_at > 60s`
- **AND** agent 請求取得 interactive 控制權
- **THEN** agent 取得 owner、human 被降級為 suspended（console 不中斷）、human 後續鍵入進 deferral
- **AND** agent 結束後 human owner 還原、deferral 內容回放

#### Scenario: active human lease is not preempted

- **WHEN** session 有 human lease，且 `now - last_human_input_at <= 60s`
- **AND** agent 請求取得 interactive 控制權
- **THEN** agent SHALL NOT 奪取互動 owner（維持既有共存行為）

### Requirement: dead orphan console SHALL be detached via liveness

`SessionManager` SHALL 在 self-test 與 agent 取得控制權之前，沿用既有 `console_has_external_peer` liveness 檢查：當 human lease 的 console peer 已關閉（process 已結束）時 SHALL detach 該 console 並關閉 lease。

#### Scenario: dead console peer is detached

- **WHEN** human lease 存在但其 console peer 已關閉（`console_has_external_peer` 為 False）
- **THEN** 該 console 被 detach、lease 關閉、`interactive_owner` 清為 null

### Requirement: alive idle console SHALL 保留連線

系統 SHALL NOT 對 alive-but-idle 的 console 做自動 detach（該情形以 soft preempt 處理；真正清理交由 agent 主動 `recover`/`console-detach`）。

#### Scenario: alive idle console is not auto-detached

- **WHEN** human lease 存在、peer 仍開著、但已閒置超過視窗
- **THEN** 該 console SHALL NOT 被自動 detach（僅可被 soft preempt 降級）

### Requirement: Rust TCP raw console ownership SHALL have a lifetime-bound session lease mirror

Rust 0.5.1（BC-23）中，`ConsoleTransportKind::TcpTelnet` 的 raw owner SHALL 在 `SessionCore` 以內部 mirror `InteractiveLease` 表示，使 self-test、reprobe 與 interactive arbitration 看見同一位 human。鏡像只記錄既有 ownership，不得重新授予 raw owner、增加 `owner_gen`，或把 client lifetime 標記透出 RPC；內部 mirror kind SHALL NOT 產生 handoff 的 `AdmissionFlag::Lease`。

#### Scenario: TCP accept creates a mirror without changing raw ownership

- **WHEN** READY 或 ATTACHED session 接受第一個 TCP/Telnet console
- **AND** mirror guard 開放且其他建立條件成立
- **THEN** raw owner 仍由既有 accept 路徑授予，session 同事件新增一筆 human mirror lease
- **AND** mirror 不額外改變 `owner_gen`，內部 lifetime 標記不出現在 RPC 欄位

#### Scenario: secondary line console follows the mirrored lease arbitration

- **WHEN** TCP client A 持有 raw owner／mirror lease，client B 以 line mode 輸入命令
- **THEN** B 的 line submission 回 `SESSION_INTERACTIVE_BUSY` 且零 UART TX
- **AND** 經公開 `session.console_detach` 移除 A 後，B 原有 line submission 行為恢復

#### Scenario: bare human command is busy while file transfer stays on agent policy

- **WHEN** TCP human mirror lease 存在，RPC 以 bare `source: "human"` 提交預設 line `command.submit`
- **THEN** 命令執行 gate 終結為 `SESSION_INTERACTIVE_BUSY` 且零 UART TX
- **AND** `file.push`／`file.pull` 維持 RPC agent 執行政策與各自既有傳輸 gate

### Requirement: guard 開放期間 Rust TCP mirror 同步與建立守衛

mirror SHALL 隨目前存活的 TCP raw owner（active、suspended 或 pending）同步。它不得覆蓋 agent lease、一般 human lease 或非 mirror stash；建立 mirror 前 SHALL 遵守 bridge、READY／ATTACHED、stop、flash、handoff 與 admission guards。

#### Scenario: soft-preempt close restores the replacement TCP owner

- **WHEN** agent soft-preempt 期間 A 離線、B 成為 suspended TCP raw owner並有對應 mirror stash
- **AND** agent lease close 或 expiry
- **AND** mirror guard 在 close／expiry 前維持開放
- **THEN** B 的 mirror lease 還原、ownership resume，且僅回放 B 的 deferred bytes 一次

### Requirement: Rust TCP mirror 的 guard 關閉與重開例外

上述 mirror 行為適用於 guard 開放期間。flash、handoff、release 等 guard 關閉期間不建立、不回放、不提升 TCP mirror lease；既有 mirror 簿記會在同步路徑撤除。guard 剛開放至下一次 sync 之間，TCP human 可能暫時沒有 mirror lease，agent command 依既有仲裁執行。此例外期間 raw ownership、admission、suspend／resume、deferred input、回放與 raw／line 輸入路由 SHALL 維持修前 Rust 基線；guard 開放時仍適用上述 mirror 驗收。

#### Scenario: mirror guard closes and later reopens

- **WHEN** guard 關閉期間有存活的 TCP raw owner
- **THEN** 同步路徑撤除 mirror 簿記，raw ownership 與輸入路由沿修前 Rust 基線
- **AND** guard 剛開放至下一次 sync 之間，TCP human 可能暫時沒有 mirror lease，agent command 依既有仲裁執行
- **AND** guard 開放後仍由既有同步路徑依存活 owner 建立 mirror

### Requirement: Rust TCP human lease 明確撤權與 lifetime 清除

EOF 與 detach SHALL 依 `(client_id, client_lifetime)` 精確移除 mirror，不呼叫清 owner 的路徑。

明確 `interactive_close` 關閉仍登記 TCP client 的 human lease（不論是 mirror 或普通 lease）後，同步不得立即補回 mirror。self-heal、retained／stash 還原與 `interactive_open` 等既有授權路徑重新授予該 client 時，以目前 console lifetime 清除撤權，並維持各路徑修前的 Lease／LeaseIndex 記法；`interactive_open` 的普通 human lease 仍是 `Insert`，不帶 mirror 標記。`console_detach`、EOF、stale prune 與 release close-all 會在該 lifetime 離開 console table 時立即清除撤權，不等待 EOF。

#### Scenario: 明確 close 不立即補回 mirror

- **WHEN** 明確 `interactive_close` 關閉仍登記 TCP client 的 human lease（mirror 或普通 lease）
- **THEN** 同步不得立即補回 mirror；既有授權路徑重新授予該 client 時，以目前 console lifetime 清除撤權

### Requirement: Rust TCP 舊 lifetime 清理保留 replacement owner

當 client A 離線、client B 已成為 raw owner時，A 的 EOF、舊 stash close 或 expiry SHALL NOT 清除 B 的 ownership；agent soft preempt 後 close／expiry SHALL 保留 B 並只清掉 A 的 deferred bytes。不得新增第二 console 即時接班；未被既有 ownership 指定的第二 console 仍沿用 self-heal。

#### Scenario: old EOF cannot remove a replacement client's mirror

- **WHEN** TCP client A 的 mirror 已被 client B 的 raw ownership 取代
- **AND** A 的舊 lifetime EOF 或 detach 事件到達
- **THEN** B 的 mirror 與 raw owner 保留，且 B 的 deferred input 不被刪除

