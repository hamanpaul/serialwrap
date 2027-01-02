# serialwrap 規格書

## 1. 文件目的

> ⚠️ 本文件為**概覽**，非完整規格。canonical 規格已轉移到 `openspec/specs/*`（見下方各 capability 連結）；本文件僅保留高層脈絡，不再追蹤逐項行為。

本文件提供 `serialwrap` 主線的高層脈絡：讓單一 UART 可以安全地被多 Agent 與多個 minicom 共享，同時保留可追溯性、可診斷性與可恢復性。

本版重點：

- daemon 與 CLI 都是 Rust；安裝包不含 Python
- 不再使用 tmux / shell marker
- target UART 只接收原始 command 或 raw keystrokes
- human console 改為 multi-console fan-out
- CLI / RPC 對齊新主線

## Canonical 規格（openspec/specs）

- 裝置 handoff（release/attach、#54）：[`openspec/specs/device-handoff/spec.md`](../openspec/specs/device-handoff/spec.md)
- MCU flash 端點（`/dev/ttyMCU`、FLASHING，#55）：[`openspec/specs/mcu-flash-broker/spec.md`](../openspec/specs/mcu-flash-broker/spec.md)
- command_capable readiness（#51）：[`openspec/specs/session-command-readiness/spec.md`](../openspec/specs/session-command-readiness/spec.md)
- 互動 session / soft-preempt（#53）：[`openspec/specs/session-interactive/spec.md`](../openspec/specs/session-interactive/spec.md)
- self-test：[`openspec/specs/session-selftest/spec.md`](../openspec/specs/session-selftest/spec.md)

## 2. 核心目標與不變量

### 2.1 目標

- 單 UART 單寫入仲裁
- 多 Agent / 多 minicom 可共享同一 COM
- command 可回傳結構化結果
- background / interactive / recover 有明確模型
- 裝置換 tty、bridge stale、target 無回應可被分類
- 只有 agent 明確 reboot 時才自動重新 login / READY

### 2.2 核心不變量

- 任一時刻只有一個真正的 UART writer
- 所有自動化寫入都經 broker
- RAW WAL 是權威證據
- human-visible 文字輸出不得污染 target
- target UART 上不得插入 broker marker

### 2.3 閒置喚醒（Rust 0.5.3）

manager、reaper、matcher、ttyMCU 與送達者依事件或下一個期限醒來。送達者在讀義務前訂閱容量一的變動通知；新增、取代、取消義務與交接凍結結案均通知，無義務或交接尚未結案時不設重試期限，其餘沿用最早的 `next_at` 與既有退避。停止另以事件打斷等待，不延長關機期限。ttyMCU 第一次可讀到資料才算被開啟，只開啟而未寫入不必喚醒。

正式版保留 30 秒保底重查，有工作就照常處理，透過既有日誌機制記一行 DEBUG；不推定是漏喚醒、不累計次數，也不記漏喚醒 WARNING。`test-fakes` 停用保底，漏通知必須由測試揭露。50 ms 測試以被測執行緒記下的事件時刻判定，觀測者讀取結果的排程延遲不計入，失敗後的清理亦須有期限。

## 3. 系統元件

### 3.1 元件清單

| 元件 | 位置 | 職責 |
|---|---|---|
| CLI | `crates/sw-cli/` | 參數解析、RPC client、安裝／更新／回滾／診斷 |
| daemon 組裝 | `crates/sw-daemon/src/daemon_main.rs` | 啟動與停止順序 |
| RPC | `crates/sw-daemon/src/framing.rs`、`service.rs` | 連線、framing、方法分派 |
| SessionManager | `crates/sw-core/src/session_manager.rs` | session 登記、裝置熱插、binding／alias |
| Session actor | `crates/sw-core/src/actor.rs`、`session_core.rs` | 每個 session 一條 thread，擁有狀態與命令佇列 |
| OpRunner | `crates/sw-core/src/op_runner.rs` | 前景作業（命令、傳檔、self-test），一次一件 |
| 登入 | `crates/sw-core/src/login_fsm.rs`、`session_auth.rs` | prompt／login／ready_probe、帳密解析 |
| UART I/O | `crates/sw-core/src/tx_writer.rs`、`uart_bridge.rs` | 唯一寫入者、RX 分發 |
| Console | `crates/sw-core/src/human_console/` | 多 console、行編輯、ownership |
| WAL | `crates/sw-core/src/wal.rs` | `raw.wal.ndjson` 與 `raw.mirror.log` |
| 平台層 | `crates/sw-pal/` | 序列埠、RPC transport、鎖、裝置掃描、行程、監管 |
| 共用型別 | `crates/sw-proto/` | 設定、錯誤碼、JSON／YAML／regex |
| minicom 包裝 | `sw_core/assets/tools/minicom_router.sh` | 編入 CLI，setup 時裝成 `serialwrap-minicom` |

`sw_core/` 的 Python 程式是凍結的行為基線，只供測試與契約對照。本文部分章節（主要是 §6、§9.3）仍以基線的函式名描述行為，Rust 對應如下：

| 文中名稱 | Rust |
|---|---|
| `_execute_command_inner` | `op_runner::run_command` |
| `_recover_after_failure` | `op_runner::recover_after_failure` |
| `_self_test_impl` | `self_test::classify_pre_probe` 與 `op_runner` 的 probe |
| `_is_reboot_command` | `quiet_gate::is_reboot_command` |
| `_spawn_reboot_recovery` | `SessionCore::reboot_recovery_tick` |
| `arm_boot_quiet`、`clear_boot_quiet`、`expire_ready_reconfirm` | `QuietState` 的 `arm`、`clear_quiet`、`expire` |
| `_update_boot_quiet_locked` | `QuietState::on_rx_text` |
| `_prepare_reprobe_locked`、`_reprobe_target_still_valid_locked`、`_finish_probe_reprobe` | `reprobe` 的 `prepare_with_busy`、`target_still_valid`、`finish_probe` |
| `_probe_existing_bridge` | `SessionCore::reprobe_existing_bridge` |
| `_on_detached` | `SessionCore::set_state_with` |
| `_attach_by_id_dynamic` | `SessionManager` 的 `attach_dynamic` |

### 3.2 系統架構圖

```mermaid
flowchart LR
    subgraph C["Clients"]
        CLI["CLI / agent"]
        MINI["minicom xN"]
    end

    subgraph D["serialwrapd"]
        RPC["RpcServer + Service"]
        MGR["SessionManager"]
        ACT["Session actor<br/>state / queue"]
        OP["OpRunner"]
        TX["TxWriter"]
        RX["UART reader"]
        HUB["ConsoleHub"]
    end

    CLI --> RPC
    RPC --> MGR
    MGR --> ACT
    ACT --> OP
    OP --> TX
    MINI <--> HUB
    HUB --> ACT
    HUB --> TX
    ACT --> TX
    TX --> U["UART"]
    U <--> T["Target"]
    U --> RX
    RX --> W["raw.wal.ndjson<br/>raw.mirror.log"]
    RX --> HUB
    RX --> ACT
    TX --> W

    classDef client fill:#e8f0fe,stroke:#355c9a,stroke-width:1px,color:#111;
    classDef core fill:#e8f5e9,stroke:#2f6b3f,stroke-width:1px,color:#111;
    classDef io fill:#fff3e0,stroke:#9a6b16,stroke-width:1px,color:#111;
    classDef log fill:#fce4ec,stroke:#9a3f64,stroke-width:1px,color:#111;

    class CLI,MINI client;
    class RPC,MGR,ACT,OP,HUB core;
    class TX,RX,U,T io;
    class W log;
```

逐功能的圖與程式碼出處見 [`docs/architecture/`](architecture/README.md)。

## 4. 啟動流程

### 4.1 啟動步驟（on-demand）

1. `serialwrap daemon start`；CLI 載入 env 檔（`SERIALWRAP_DAEMON_ENV_FILE`；未設時為 `~/OPI.env` 與 profile 目錄的 `OPI.env`）
2. CLI 啟動 `serialwrapd`，以 `health.ping` 輪詢到就緒（最多 3 秒，Windows 10 秒）
   - 背景 daemon 的標準串流接到空裝置，不繼承呼叫端的任何管線，CLI 結束後呼叫端就讀得到輸出結尾
   - 工作目錄是使用者家目錄，不占住呼叫端的目錄。`--profile-dir`、`--lock`、`--socket` 或 `SERIALWRAP_*`、`XDG_*` 的路徑設定只要有一個不是絕對路徑（`~` 開頭也算），就改沿用呼叫端的目錄，路徑才不會指到別處
3. daemon 載入 `profiles/*.yaml`，取得 singleton lock，載入 `state.json`
4. 首次掃描裝置，建立 `SessionManager` 與 `Service`，排定動態 COM 編號
5. 開始 attach 已知裝置（各 session 並行，不擋 RPC），啟動 `DeviceWatcher`
6. 開始接受 RPC，寫回有效 endpoint；CLI 回報成功
7. 各 session 開埠、登入、ready_probe，成功後進 `READY`，才可提交命令

### 4.2 啟動時序圖

```mermaid
sequenceDiagram
    participant User as User
    participant CLI as serialwrap
    participant D as serialwrapd
    participant M as SessionManager
    participant A as Session actor
    participant T as Target

    User->>CLI: daemon start
    CLI->>CLI: load env files
    CLI->>D: spawn
    D->>D: profiles / lock / state / device scan
    D->>M: create, rank COM, bootstrap attach
    D->>D: start DeviceWatcher, bind RPC
    CLI->>D: health.ping
    D-->>CLI: ok
    M->>A: open UART
    A->>T: newline
    T-->>A: login / prompt
    A->>T: ready_probe
    T-->>A: nonce + prompt
    A->>A: READY
```

### 4.3 Client ↔ Daemon transport

- daemon 本體：POSIX 只 listen **Unix socket**；Windows 改 listen `tcp://127.0.0.1:48700`（TCP loopback；`crates/sw-pal/src/rpc_transport/`）
- Unix socket 權限為 `0660`。`SERIALWRAP_SOCKET_GROUP` 去空白後非空時，daemon 把 socket 的群組改成該名稱；群組不存在或無權限時忽略，daemon 照常啟動。systemd-system 的 unit 預設設為 `dialout`；Windows 不適用
- CLI client 端可接受：
  - `--socket /tmp/serialwrap/serialwrapd.sock`
  - `--endpoint unix:///tmp/serialwrap/serialwrapd.sock`
  - `--endpoint tcp://host:port`
- POSIX 上，`tcp://...` 的用途是讓 client 經由 **ssh-tunnel / socat / 隔離測試網路** 連到遠端 daemon；**不是**讓 daemon 直接 listen TCP。Windows daemon 本體直接 listen loopback TCP（預設 48700，`SERIALWRAP_TCP_PORT` 可改）。
- `daemon start` 只支援本機：POSIX 不支援 `--endpoint`；Windows 僅接受 loopback `tcp://`（127.0.0.1／localhost／::1）作為 bind 位址。

## 5. Session / Console / Command 狀態

### 5.1 Session 狀態

- `DETACHED`
- `ATTACHING`
- `ATTACHED`
- `READY`
- `RECOVERING`

**開埠交接被取消之後的收斂（Rust 0.5.3，BC-40，issue 384）**：

- 停止流程（改指、拔除、clear、release、shutdown）只在有**明確的在途標記**時才等開埠終態，不由 `ATTACHING` 推定。在途標記為：開埠工作在途（已送出開埠、尚未收到結果）、等開埠結果的 attach RPC、本 session 持有的保管紀錄（外部 attach 或接受保管）、落盤中的 attach；release／shutdown 另等退休 bridge 的關閉回條。被未確認關閉擋下的 `ATTACHING` 照 0.5.2 等待。clear 之後等 manager 再解析、單次在途的等待與已被取消的開埠都不是開埠在途。
- 開埠工作發現保管紀錄已被改指關閉（by_id 沒有未確認關閉）時，`ATTACHING` 的 session（或 `DETACHED` 上等開埠結果的 attach RPC）立即收斂為 `DETACHED`（bind 等待逾時後的 `RECOVERING`、`RELEASED` 上的 `device.attach` 等其他狀態照 0.5.2），等待中的 attach RPC 照 0.5.2 回覆（`session.attach` 回成功、`device.attach` 回 `SESSION_RECOVERING`）。取消原因的裝置事件之後才到時寫入原因：改指為 `DEVICE_REBOUND_REQUIRED`，拔除為 `DEVICE_REMOVED`。
- 改指取消了在途的 attach 時，不論 `CloseBlocked` 與改指事件先後，都收斂為 `DETACHED`＋`DEVICE_REBOUND_REQUIRED`（`contracts/session_last_errors.yaml`），同一次改指隨後送來的新路徑只更新裝置事實、不自動開埠。之後 `session.attach` 開新路徑一次；原路徑回來時以原路徑接回；拔除後重插照常接回。任何後續的拔除、改指、attach／recover／bind 請求或接受保管都結束這個「不自動開埠」的狀態。
- `DETACHED` 上的 attach RPC 仍在等開埠結果時收到改指：照 Python `_detach_by_id` 以一般停止等該開埠的終態（`RECOVERING`），等待中的 attach RPC 回 `SESSION_RECOVERING`，開埠終態後收斂為 `DETACHED`＋`DEVICE_REBOUND_REQUIRED`；停止期間不另開新路徑。
- 開埠仍在途時（開埠工作已取走保管紀錄）照 0.5.2：session 停在 `RECOVERING` 等開埠結果，期限到則 `drain_stalled`，期間操作回 `SESSION_RECOVERING`；開埠結果到達後依上兩點收斂。

**同一塊板同一時間只有一個 handle：開埠在途時的拔除與重插（Rust 0.5.3，BC-40）**：

| 情況 | 行為 |
|---|---|
| 開埠在途（在途標記同上） | 該次開埠結算（成功、失敗、取消並關閉）之前，任何入口都不為同一裝置另送開埠 |
| 開埠在途時拔除 | 記下拔除、狀態不變；結算時 handle 一律關閉，收斂為 `DETACHED`＋`DEVICE_REMOVED`（拔除當下仍是 `DETACHED`、這次 attach 尚未生效者，原本的錯誤為 `terminal` 時保留，見下；`device.attach` 落盤成功即已生效，不保留），不進 issue 300 的重試、不寫 `ATTACH_FAILED` |
| 拔除後又插回（同路徑或新路徑） | 在途的先結算並確認關閉，之後才以目前路徑重新 attach 一次 |
| `DETACHED`、沒有開埠在途時收到拔除 | `last_error` 改為 `DEVICE_REMOVED`；`contracts/session_last_errors.yaml` 標為 `terminal` 的錯誤不覆寫 |
| 停止流程或開埠在途時，裝置清單判定裝置消失 | 不直接改成 `DETACHED`，由停止的收尾或在途的結算收斂；只有清單判定、沒有拔除事件時 `last_error` 為 `DEVICE_NOT_FOUND`（原本已有錯誤則保留；`device.attach` 落盤成功者已清除原本的錯誤） |

- 停止流程（release、shutdown、clear、改指、改綁）一旦開始就接管在途的開埠；停止期間拔除又插回者，停止收斂後接回（release、shutdown、改綁除外）。
- 等待中的 attach RPC 在裝置拔除後於結算時回覆：`device.attach` 在裝置不在或路徑已變時回 `DEVICE_NOT_PRESENT`，已插回同一路徑回 `SESSION_RECOVERING`，開埠本身失敗依其原因；`session.attach` 在裝置不在時回 `DEVICE_NOT_FOUND`，已插回回 `SESSION_RECOVERING`。在途期間另外送出的 `device.attach`，裝置不在時立即回 `DEVICE_NOT_PRESENT`。
- `RELEASED` 上的 `device.attach` 在途時拔除或改指：不接手，維持 `RELEASED`，不自動接回。已開埠成功、解除 release 正在落盤時才拔除者，落盤成功即離開 `RELEASED`，照上表收斂；落盤失敗維持 `RELEASED`。

**收斂規則（Rust 0.5.3，BC-45；rulings v053「收斂規則」Q1～Q7）**：每個在途工作（開埠、停止排空、退休 bridge 與保管紀錄的關閉、落盤、manager 的 attach 作業）結束時都經同一個結算處理；設計、在途標記總表、可合併的標記與驗證範圍見 [`docs/session-convergence.md`](session-convergence.md)。結論：

- session 不會停在沒有在途工作的 `ATTACHING`／`RECOVERING`。bind 等在途工作而逾時者照舊回 `SESSION_RECOVERING`＋`drain_stalled`，在途工作結算後再過 3 秒寬限離開 `RECOVERING`（裝置在線則以原本的綁定接回，原本 `RELEASED` 者回到 `RELEASED`）。規則允許的停留（關閉未確認）與待裁決項目見設計文件第 8 節。
- 每個已受理的 RPC 恰好回覆一次。停止接手在途開埠時，等待中的 attach 回 `SESSION_RECOVERING`；停止已逾時或關閉未確認時，release、clear、bind 的等待者立即回覆（release 回 `DRAIN_STALLED`，clear 與 bind 回 `SESSION_RECOVERING`＋`drain_stalled`；daemon 停止序的 shutdown 不是用戶端 RPC，關閉未確認時照舊不回覆、以期限判為未排空）；改指的停止待決時 clear 回 `SESSION_RECOVERING`。
- 裝置消失又出現（包括 `READY`／`ATTACHED` 一般拔除的排空期間插回）或 clear 之後，等在途工作都結算，以最新路徑重開恰好一次；改指後不自動開新路徑（issue 384），優先於前一條。
- 同一塊板同一時間最多一個 handle；移除保管紀錄或 attach 作業前比對 token。

#### 5.1.1 活動欄位與「板子沒反應」的判斷

Rust 0.5.3（BC-50）的 `session.list` 以 manager 登記快照決定列數，依 `session_id` 排序；actor 忙碌、失聯或回覆失敗均不得少列。共用的 console 持有者同步掃描結束後，全部 actor 的送出與回覆共用一次三秒期限；掃描沿用既有計時，不消耗 actor 預算，讓預設五秒用戶端留有接收回覆的時間。滿載的 mailbox 不阻擋其他 session 的查詢。本次登記的 SID、profile、綁定與 alias 在等待期間固定；actor 回覆的身分若已換版，不混入該列。正常回覆內容不變；在期限內未取得符合登記身分回覆的列附 `stale: true`、`stale_reason: "actor_unresponsive"`，正常列省略這兩欄。

未回應列以 manager 既有 profile／身分鏡像組成，`state` 與 schema 不允許空值的執行期欄位取 actor 在事件之間發布的最後已知純量。此固定大小結構不保存字串內容、capture 或完整公開字典；完整列只在這次呼叫中組成。同 SID、最後狀態為 RELEASED，且同一份裝置快照以既有無歧義同板判定確認 by-id／by-path／實體路徑相符時（相同名稱沿用離線規則），沿用 manager 已實體化釋出紀錄的 `released_by`、`released_at`、`released_reason`，三欄與正常 actor 初始化共用轉換，前兩欄為字串或 `null`，reason 保留任意 JSON；不同板或名稱有歧義均不帶出。其餘未知且 schema 允許空值的欄位填 `null`，不能把它解讀為確定沒有錯誤、沒有 lease 或沒有活動。`transport_health` 為可省略的未知欄位，未回應列不輸出。

整個 stale 列均為目前狀態未知，不得把最後已知 `READY`／`ATTACHED`／`RELEASED` 或活動分類用作操作許可。`mcu.status` 不把它列為燒錄候選，CLI 更新前的閒置檢查與新版 daemon 狀態驗證會拒絕它。`health.status.sessions` 仍計入這一列；背景結果擷取保留命令 owner 優先，其他候選略過本輪未回應的列，再沿用 registry fallback。`serialwrap-minicom` 的自動選列、等待與重接均不接受 stale READY／ATTACHED，明確指定 stale selector 時保留 selector 並回報未回應。需要完整成功快照的 `list_sessions_checked` 與交接流程維持既有的失敗時拒絕。CLI `session list` 原樣轉交 JSON；`doctor` 目前只讀健康摘要、不逐列列出 session。Python 0.4.x 的鎖內完整快照不變。

`session.list`／`session.get_state` 的 session 物件帶下列活動欄位（`*_age_s` 是距今秒數、取到小數一位；從未發生為 `null`）：

- `last_rx_at`／`last_rx_age_s`：最後一次從 UART 收到資料。
- `last_tx_at`／`last_tx_age_s`：最後一次記到的 UART 送出（哪些送出會記，兩版不同，見下表）。
- `idle_for_ms`：上述收、送兩者中較近的一次距今多久。
- `last_probe_at`：最後一次連線收尾或 readiness 探測（兩版不同，見下表）。

**判斷板子有沒有反應看 `last_rx_age_s`，不要看 `idle_for_ms`。** 送出會把 `idle_for_ms` 拉小：有人持續打字（或 daemon 在探測）時，就算板子完全沒回應，它仍然很小。閒置的板子本來就可能很久沒有輸出，所以 `last_rx_age_s` 大本身不代表故障；剛送過命令或按鍵之後 `last_rx_age_s` 仍是 `null`（從沒收過資料）或持續增加，才值得懷疑，再以 `session self-test` 確認。`last_tx_age_s` 小也不保證真的有位元組上線。

Rust 0.5.0 起與 Python 0.4.x 的差異（BC-43）：

| 項目 | Rust 0.5.0 起 | Python 0.4.x |
|---|---|---|
| `last_tx_at`、`last_tx_age_s` | 寫入執行緒每結算一個 TX 工作就更新：登入探測、human 打字、逾時救援鍵都算；送出前被擋下、寫出 0 byte 也算 | 只有命令佇列執行的命令（含 reboot）、逾時救援、`interactive-open`／`interactive-send`、self-test 會更新（self-test 在送出前就記） |
| `last_probe_at` | attach 收尾（含完全不送探測的情形：passthrough、只供 console 的 profile、boot quiet、帳密未解析）、登入與重探的結果、reboot 恢復到 `READY`、self-test 實際送出探測時 | 只有 self-test 實際送出探測時 |
| `ATTACHING` 期間（首次接上與重新接上） | 開埠後即公開 `attached_real_path`、`vtty`／`console_count`（PTY console）或 `console_endpoint`（TCP console）、`rx_bytes_last_10s`、`rx_rate_bps` | 登入探測結束才公開。熱插拔後重新接上時，`vtty`／`console_count` 沿用原 console、開埠前就有值（Rust 相同） |

兩版在 `ATTACHING` 期間 `session.console_attach` 都回 `SESSION_NOT_READY`，看到 `vtty` 不代表能接。

### 5.2 Console 模型

- 每個已掛上 bridge 的 session 都至少有一個 primary console PTY
- `session.console_attach` 會再建立一個專屬 PTY
- 所有 console 都收到同一份 RX fan-out
- **console 轉送執行緒不可用（Rust 0.5.3 起）**：Rust 每個 session 有一條執行緒（ConsoleHub）轉送 console 與 UART，Python 0.4.x 沒有這一層。它建不起來（例如 fd 用盡）或已結束時，`session.console_attach` 會先重建，不重新開埠；仍建不起來就回 `SESSION_NOT_READY`＋`selector`，不留下 console、human lease 與 PTY，可稍後重試。TCP console（Windows）的監聽端點隨它關閉，`session.console_attach` 同樣回 `SESSION_NOT_READY`，下次開埠時才重建並換新端點，例如 `session clear` 之後；監聽本身沒開成（指定的 port 與退而使用的隨機 port 都綁不到，例如 port 用盡）時也一樣回 `SESSION_NOT_READY`，不回 `ok:true` 加空的 `endpoint`。它因內部錯誤結束時，原本的 console 全部關閉，視同斷線

#### device release／attach 與開著的 console（Rust 0.5.3 起，BC-39，issue 329）

- **release 保留人開著的 PTY console**：`device release` 只關閉沒人開著的 console；外部程式（minicom 等）仍開著的 POSIX PTY console 保留，fd、路徑、client id、label、順序不變。只要有任一個 console 保留，internal primary console（`session list` 的 vtty）即使沒人開著也一起保留，vtty 不變：`serialwrap-minicom` 開的是自己 attach 的 console，不是 primary。都沒有人開著時全部關閉。剛 attach、仍在 2 秒 grace 內的，或持有者掃描失敗、不知道有沒有人開著的，都視為有人開著。Windows 的 TCP console 照舊關閉。UART fd 的釋放順序、期限與 `released` 的時點不因保留而改變。
- **回應**：有保留時多一個選填欄位 `retained_consoles`（保留數），`closed_consoles` 只算真的關掉的；沒有保留時不出現該欄位，release 與 attach 的回應與修正前逐位元組相同。
- **RELEASED 期間**：保留的 console 收到一行說明「`[serialwrap] <COM> 已由 <source> 釋出（原因：<reason>）。收回前在此輸入的內容不會送出。`」（source 與 reason 清掉控制字元、各以 64 字元為上限）；人打的字（半行、整行、連打）一律丟棄，每段記一筆 WARNING 與 `console_input_rejected` WAL META（reason=release，BC-28），收回後不補送。minicom 不會斷線，只是沒有 UART 資料。
- **收回**：`device attach` 沿用保留的 PTY、不為它們另建 console；`session list` 的 vtty 與 release 前相同。收回時再依最新持有者用同一規則判定：關閉已沒人開著的，全部沒人開著時全部關閉並建新的 primary。release 之前 primary 已被 `console-detach` 移除時，收回另建新的 internal primary console 並由它接手 vtty。hub 先讀完收回前還留在 PTY 內的輸入（同樣丟棄並記錄）才開放輸入，console 顯示一行「`[serialwrap] <COM> 已收回，此 console 恢復輸入。`」；之後 UART 輸出照常送到原本的 minicom。release 前的 `interactive_id` 失效（DF-20 不變），收回後以新 id 把 human 的 raw 操作權交還原本的 console。attach 失敗（外部仍占用、裝置不在）期間仍是 `RELEASED`，console 照樣保留。例外：hub 在讀完收回前的輸入之前就結束，或還沒讀完就改綁到另一塊板時，保留的 console 已關閉，直接開放輸入，之後新接的 console 照常可用。
- **人離開**：`RELEASED` 期間人離開 minicom，照一般回收規則處理；全部離開後再 attach，行為與今天相同（新建 primary console）。`clear`、`recover`、拔除、停止 daemon、`FLASHING` 的 console 處理不變；`RELEASED` 期間再下 `session clear`、拔插時保留的 console 照該操作原本的規則不動，停止 daemon 時隨行程關閉。
- **daemon 重啟**：PTY 必然換號、無法保留。`serialwrap-minicom` 發現自己開的 vtty 消失時，結束自己啟動的 minicom、印出原因，session 可用時自動接上新的 vtty 並印出新路徑；`SERIALWRAP_MINICOM_RECONNECT_TIMEOUT_S`（預設 60 秒）內等不到就以非 0 結束並說明。正常退出 minicom 或 Ctrl-C 時不重接，別人的 minicom 不受影響。直接 `minicom -D <vtty>` 開的不在此列，需自行以 `serialwrap session list` 查新的 vtty。
- Python 0.4.x 不變：release 照舊關閉所有 console，attach 建新的 primary console。

#### Raw Interactive（預設行為）

- **`console-attach` 在 `ATTACHED` 或 `READY` 狀態下，會自動授予第一個 human console raw interactive ownership**。minicom 連上即可使用方向鍵、Tab、ESC 序列等特殊按鍵，不需手動 `interactive-open`。
- Raw interactive 期間，所有 console bytes 即時透傳到 UART，不做 line buffering 或 local echo。
- 第二個以後的 console 因為 interactive lease 已存在，仍走 line-buffer 模式。

#### Agent 命令搶佔（Suspend / Resume）

- Agent 提交 foreground 或 background 命令時，若 human 持有 interactive ownership，daemon 會 **暫時掛起（suspend）** human 的 raw mode：
  1. 保存 owner、切到 deferred mode
  2. 執行 agent 命令
  3. 恢復 owner、flush deferred buffer 到 UART
- Human 在 agent 執行期間的按鍵輸入會累積在 deferred buffer（不做 local echo），agent 完成後一次性 flush 到 UART，由 target 自然回顯。
- **孤兒輸入（Rust 0.5.2 起，BC-28，issue 355）**：console 在回放之前因斷線、`session.console_detach`、reap 或 prune 而離線時，deferred buffer 裡屬於該 client（同一 lifetime）的輸入稱為孤兒輸入。console 紀錄、ownership、vtty 與 mirror lease 仍在離線當下移除；孤兒輸入中到最後一個行終止符（CR 或 LF）為止的完整行保留，於原本的 replay 點照一般 human 回放送出；agent lease 關閉一定是 replay 點，不論開啟時有沒有人正在使用主控台；直接輸入的整行若遇到前景命令正在執行或 agent 持有 lease（確認 READY 途中可信命令可以起跑，lease 也可能早已開啟），先留著，等命令結束後的 replay 點再送，逾 30 秒照下述期限丟棄並記錄（WAL source 仍為 `human:<原 client_id>`，保留各分段原本的 secret 遮罩，多個 client 維持首次插入順序，並照常開啟 human 行、進入人機仲裁閘門）。終止符之後的殘片立即丟棄（`reason=client_gone_fragment`），不分 raw 或 line-buffer console：Rust 1.0.0 及以前，line-buffer console 在登入 probe 窗口內打的半行會在離線後被補上 Enter 執行（issue 493），之後的版本改為丟棄並記錄；line editor 裡較早的半行接在已按 Enter 的後段前面，送出的是使用者打的整行；合計超過暫存上限時整批丟棄並記錄一筆（`deferred_overflow`）；同一次連線已有一批孤兒輸入還沒送出時（例如 lease 過期後又繼續打字才離線），新的一批接在後面，依序送出；離線 30 秒（常數，不可設定）內未送出的丟棄（`client_gone_expired`）；BC-02 失效點（boot_banner、quiet_rearm、reboot_command、recovery、release、flash）照該 reason 丟棄，連線世代改變而未觸發上述失效點時以 `connection_changed` 丟棄；已交給 human TX lane 但尚未送出的孤兒回放不受 30 秒期限限制，遇到失效點時同樣照該 reason 記錄；lane backlog 未清而延後移除 console 紀錄時，切割與 30 秒起算仍在實際離線當下；回放已出列、client 才離線而該回放又被撤銷放回前端時，放回當下依同一 lifetime 合併後的內容照同一規則切割（殘片記 `client_gone_fragment`），失效時照實際失效點的 reason 記錄。line-buffer console 的孤兒整行照一般 line 規則提交：任一來源分段在接收當下處於密碼窗口即整行以 secret 處理（line 命令以整行為遮罩單位），超過 line 上限被 line editor 整行丟棄時記 `line_overflow`、arbiter 拒收時記 `line_rejected`；human TX backlog 溢位清掉孤兒回放時記 `backlog_overflow`。孤兒整行交給命令佇列後，在真正開始執行之前仍算未送出，同樣受 30 秒與失效規則約束：離線滿 30 秒仍未開始就不執行（記 `client_gone_expired`，命令紀錄以 `error`／`SESSION_BUSY` 結束、`started_at` 為 null）；排隊期間遇到失效點、佇列沖刷或連線世代改變照該 reason 記錄（recovery 與停機的沖刷記 `recovery`；命令紀錄為 `FLUSHED_BY_RECOVERY`，停機為 `FLUSHED_BY_SHUTDOWN`）；被取消或出列時被拒而沒有執行者記 `line_rejected`；開始執行後照一般 human 命令處理。每次丟棄恰寫一筆 WARNING 與一筆 `console_input_rejected` WAL META（reason、client_id、client_lifetime、input_epoch、bytes、`items=1`，不含輸入內容）；每段孤兒輸入只會送出一次或丟棄並記錄一次。沒有孤兒輸入時不排計時器、不多寫紀錄。Python 0.4.x 照舊在 console 離線時無聲刪除該 client 的 deferred 輸入。
- **在線 console 的輸入被丟棄（Rust 1.0.0 之後的版本，BC-65，issue 484）**：仍在線的 console，字在下列情況丟棄並各留一筆 `console_input_rejected` WAL META（不含內容）：世代改變（boot_banner、quiet_rearm、reboot_command、recovery、release、flash）之前打的字，若到達時世代已變，每段一筆（`reason=stale_epoch`、`items=1`）；世代改變時還留在暫存或 human TX lane 的字，每個 client 合併一筆（`reason` 為該次失效原因）。世代改變之後才打的字照常送出或暫存，不丟棄；daemon 在世代改變後立刻喚醒 console hub 重取快照，板子沒有輸出時也不必等下一次掃描。
- **清理程序移除 console 時的佇列輸入（Rust 0.5.3 起，BC-28 擴充，issue 416）**：console 不是正常斷線，而是由 `session.console_list` 順便清理（prune：非 primary、已過 2 秒 grace、peer 不在）或 hub 掃描回收（reap：非 internal 的 PTY console、非 owner／suspended owner、已過 grace、沒有外部持有者）時，若該 client（同一 lifetime）在 human TX lane 仍有已受理、尚未出列的佇列項目，比照正常斷線：先結算佇列，再移除 client。結算時每個佇列項目依當下的路由照規則送出一次：仍是 raw owner 照 raw 送出；已失去 ownership 者改走 line 路由，完整行交給命令佇列，client 移除後照常執行。送不出去的照既有失效點（BC-02 失效、裝置移除、release、關機）記一筆 WARNING 與一筆 `console_input_rejected` WAL META，同一 client 的多筆佇列項目合併為一筆（`items` 為筆數）。佇列結算後仍留在 line editor、沒有行終止符的半行，於移除時丟棄並記一筆 `client_gone_fragment`；正常斷線與 `session.console_detach` 的延後移除同樣適用。Rust 1.0.0 之後的版本，佇列還沒結算完之前不切割，結算後把 line editor 與暫存的內容當成同一行切一次：有行終止符就整行送出，沒有就整段丟棄；30 秒仍從實際離線當下起算（issue 493）。`ConsoleClose` 在清理當下送出，hub 端不留 fd；結算期間該 console 對外視為已移除：`session.console_list` 不列、`console_count` 不計入、`session.console_detach` 回 `CONSOLE_NOT_FOUND`（不因此關閉該 client 的 human lease，由結算完成後的 lease 刷新收尾），再次清理或 hub 的斷線事件不重複送出、不重複記錄。佇列沒有項目時照原本立即移除，輸出與時序不變。Rust 0.5.1、0.5.2 會無聲刪除這些佇列項目；Python 基線不變。
- **等候期間失去輸入權的字（Rust 1.0.0 之後的版本，BC-58，issue 485）**：可直接輸入的 console 打的字，有兩種情況要等一下才送：確認 READY 的探測在途（暫存到探測結束），或前一段還在寫入 UART（排隊）。輪到送出時照該 console 當下的身分處理：仍可直接輸入就照原順序直接送出；已經換人取得輸入權（新的 console attach、human lease 被關閉、agent 開了 lease）就進它的行編輯器，與之後打的字合成一行，按 Enter 時送出恰一次，取回輸入權後繼續打字也一樣（BC-61）。補送到一半被收回時，還沒寫出去的字排回最前面，等在途那一筆有了結果就自動接著處理，不必等下一次按鍵；前面還有字在排隊時，後面的字一律等，順序不會顛倒（1.0.0 以前（含）可能把後打的字先送出）。daemon 不替失去輸入權的 console 直接寫 UART，所以不會插進別人的命令或 lease。已經按了 Enter 的整行照 line-buffer 規則成為 human 命令；這時別人仍持有 lease 就照既有規則以 `SESSION_INTERACTIVE_BUSY` 結束，命令紀錄可查。agent 命令或 lease 結束時 UART 正在燒錄或探測，先前暫存的字留到燒錄或探測結束後再照順序送；燒錄中新打的字照舊不收。命令結束時，輸入權與閘門都恢復之後才補送，所以補送的行就算讓下一個命令開始執行，之後打的字也不會混進那個命令。release、recover 與開機 banner 照原本的規則丟棄；`session recover` 關閉 agent lease 時不補送，暫存的字不會搶在救援鍵之前寫到板子；recover 沒有送救援鍵就結束時，才在結束時補送。
- **取得輸入權前打的半行（Rust 1.0.0 之後的版本，BC-61，issue 492）**：console 沒有直接輸入權時打了字、還沒按 Enter，之後才取得直接輸入權（agent 命令或 lease 結束後接手、前一個 console 離線）。以前這半行留在 broker 的行編輯器沒有人送出，板子只收到後半段，等下次回到 line-buffer 模式時又黏到另一行前面。現在接在下一次輸入前面一起送出，板子收到的就是使用者打的整行，恰好一次；使用者沒有繼續打字之前不主動送出，命令執行中也不插進去。整行只要有一段是在密碼提示期間打的，就整行照密碼處理，不寫進 WAL；直接輸入也一樣：在密碼提示期間開始打的一行，提示關閉後繼續打的字仍算密碼，到按 Enter、Ctrl-C、Ctrl-D、Ctrl-U 或用退格刪光為止（1.0.0 以前（含）提示關閉後打的後半段會以明文寫進 WAL）。打完半行之後輸入作廢過（板子重開、recovery、燒錄），要看使用者之後有沒有再在這一行打過字：有，就和 line-buffer 模式按 Enter 一樣，整行仍有效；沒有，接手或離線時丟棄並留一筆 `console_input_rejected`（`reason=stale_epoch`）。同一行的後半段在送出之前被丟掉時（輸入作廢、連線中斷、暫存超過上限），前半段也一起丟並記錄，之後按 Enter 不會執行缺了後半的一行；沒有例外。broker 已經回顯過半行，板子收到後會再回顯一次。
- **燒錄認線探測期間打的字（Rust 1.0.0 之後的版本，BC-66，issue 501）**：燒錄工具開啟 `/dev/ttyMCU` 時，daemon 會對 passthrough session 短暫探測以確認 MCU 接在哪條線。探測期間 console 打的字（含還在寫入排隊的字）先暫存，不寫 UART、也不丟棄。探測結束而且不是這條線時，暫存的字照原順序送出恰好一次，不必等下一次按鍵；前景命令、agent lease、suspend 等既有回放條件不成立時，照既有規則等下一個回放點。確認是這條線、進入 FLASHING 時，暫存的字照輸入作廢處理（`reason=flash`）並留下紀錄，燒錄中與燒錄後都不送出；FLASHING 期間打的字照舊丟棄。探測以其他方式結束（I/O 錯誤、裝置拔除、release、bind、daemon 關閉）時，暫存的字照各路徑既有的作廢或保留規則處理（1.0.0 以前（含）探測期間打的字直接丟棄，之後按 Enter 可能只執行前半段）。
- **沒有 human lease 的 console 被 agent 接手（Rust 1.0.0 之後的版本，BC-67，issue 503）**：直接輸入者沒有 human lease（Windows com0com console，或 PTY、TCP 的 human lease 已結束但輸入權還在）時，agent 開 lease（`interactive_open`、`mode=interactive` 命令、開機週期的 boot_interrupt、ATTACHED 救援）和 soft preempt 相同：暫停他的輸入，期間打的字先暫存，不寫 UART、也不當成命令被 `SESSION_INTERACTIVE_BUSY` 拒絕；READY 與開機週期分支的回應帶 `soft_preempted: true`。lease 結束（close、到期）時，同一個 console（client_id 與連線世代都相同）還在線就把直接輸入權還給他（仍沒有 lease），暫存的字照原順序補送恰好一次，不必等下一次按鍵；他在 lease 期間離線，暫存照孤兒輸入規則處理、輸入權不還，同名的新連線不算同一人。recover、重新開機 banner、release、裝置拔除、燒錄、daemon 關閉而結束 lease 時照 soft preempt 既有規則。另外，某個 console 的字沒有送出（暫存超過 262144 bytes 整段清掉，或他打的整行以 `SESSION_INTERACTIVE_BUSY` 結束），而板子上還留著他自己先前直接送出、還沒用 Enter、Ctrl-U 或 Ctrl-C 結束的前半行時，只對那個 console 顯示一行說明（不含輸入內容，不寫 UART、不加 WAL 事件），請他按 Enter 前先確認或按 Ctrl-U 清除。
- **排隊的整行先執行（Rust 1.0.0 之後的版本，BC-63，issue 499）**：console 以 line-buffer 模式打的整行還在排隊時（agent 連續下命令），不取得直接輸入權；整行依序跑完才取得，等候期間打的字排在後面。等候期間 `interactive_owner` 為空；自己排隊的整行執行中卡住時按的 Ctrl-C，要等它逾時、取得輸入權後再按一次鍵才一起送出。例外是為了操作執行中的程式而取得的輸入權（整行打開互動程式，或整行逾時升格）：立刻給，排在後面的整行以 `SESSION_INTERACTIVE_BUSY` 結束，不送進那支程式。排隊的整行沒有執行就離開佇列（取消、recovery）時，最晚由下一次 console 定期掃描給回輸入權。
- **只剩一部分的行不執行（Rust 1.0.0 之後的版本，BC-64，issue 498）**：line-buffer 模式下超過行長上限（16385 bytes）的一行整行丟棄，到行終止符為止都屬於那一行；期間取得直接輸入權或離線也一樣，尾段不會被當成一行執行，並留一筆 `console_input_rejected`（`reason=line_overflow`）。直接輸入時 Ctrl-C、Ctrl-U 也結束那一行，按鍵照常送出。暫存的輸入超過上限（262144 bytes）整段清掉時，最後那一行還沒打完的部分也照同一規則丟棄；寫入排隊超過上限時只清掉已排隊的並記 WARNING。另外，直接輸入的 console 在 agent lease 期間打的半行因 lease 過期而丟棄時（SC-31(b)），該 console 會收到一行說明：板子上可能還留著前半行，按 Enter 前先確認，或按 Ctrl-U 清除；daemon 不主動清除。
- Agent 命令**不再需要等待 human 關閉 minicom**；human lease 在活動視窗內與 agent interactive lease 衝突時仍回 `SESSION_INTERACTIVE_BUSY`，閒置時可 soft-preempt；agent-vs-agent 衝突亦回此碼。

**半行（issue 264）**：human 在 raw interactive 模式下已打、但尚未按 Enter 的半行，早已即時送到 UART。
- 現象：板端輸入緩衝若已有半行（例如 `echo BUSYCHK`），agent 再送出 `echo MODE_LINE`，板端實際執行的是 `echo BUSYCHKecho MODE_LINE`。
- 成因：suspend／deferred 只延後 agent 命令執行期間才到達的 human 按鍵；命令提交之前所打的半行，在 raw 模式下已即時送到 UART。
- Python 0.4.x：照舊會黏行，沒有閘門；命令狀態可能仍回 `done`，結果卻是黏接後那一行的輸出，不易察覺。讓 agent 送命令之前，human 先按 Enter 送出，或先用 Ctrl-U 清掉手上的半行。
- Rust 0.5.2 起（BC-27）：由人機仲裁閘門擋下。非 passthrough 的 session 有半行在途時，視同 human 行在途：agent 命令等待、到期回 `SESSION_BUSY`、卡住回 `pending_human`，self-test、`file.push`、`file.pull`、`interactive_open` 立即回 `SESSION_BUSY`，規則全部沿用（見 `docs/command-completion.md`「human 行在途時的 agent 命令」）。半行在按 Enter、按 Ctrl-U（立即生效）、按 Ctrl-C 之後出現 prompt、遇到會把 human 行歸零的事件時結束；程式執行中按的鍵在該程式的 prompt 出現後 200 ms 判定。Rust 0.5.3 起（issue 415）最後一條 human 行在 prompt 之後靜置 Q（或自首個候選起滿飢餓上限 C，與 BC-30 同一組）才結案，200 ms 仍從該 prompt 的發布時刻起算，開閘取兩者較晚者。agent 可用 `interactive-send` 送 Ctrl-U（或 Ctrl-C 並等 prompt）清行。BC-22 對半行的完成判定不變：命令開始時若仍有半行，仍不回 `done`。
- Rust 0.5.2 的已知限制：
  1. 用退格把字全部刪掉、或按方向鍵叫出歷史命令後，仍算半行在途，要按 Enter 或 Ctrl-U。
  2. human 在命令執行時先打了下一行的前半，而該 shell 不會在 prompt 之後重新顯示它時，agent 命令仍可能接在後面。
  3. 終端機自動送出的回覆（例如游標位置查詢的回應）也算 human 按鍵。
  4. Rust 0.5.3 起（issue 415 後續，C1～C5）：prompt 與重新顯示的半行、或換行後未完成的行，即使同批 RX 發布，也視同先足夠再重新分類，C 從該批發布時刻起算。human 行仍在途、不走 200 ms 判定；候選在足夠與不足間反覆、但相鄰 RX 間隔都小於 Q 時，C 起點不重設。候選不足期間曾靜置滿 Q（相鄰間隔 ≥ Q）時，下一個足夠候選以自己那批的發布時刻重新起算 C，並照常等滿 Q；human 行與 BC-22 pending 共用邏輯。因此 prompt 後 1 秒才按 Ctrl-U，清行回顯後等滿 Q；輸出半行停 2 秒再補完，補完後重新等 Q，連續輸出則等新的 C。Enter 先結掉舊行，以本筆 TX 位置開新行，回顯不算新行候選，等新命令之後的 prompt 靜置 Q。Ctrl-C 依半行規則 3，TX 邊界後出現 prompt 即結束半行，prompt 靜置 Q 開閘；退格、方向鍵、`q` 等其他按鍵維持半行，等 Enter、Ctrl-U、Ctrl-C 後 prompt 或 W。一般執行中的程式輸入與完整 prompt 樣式行分類不變。任意切分後相鄰 RX 間隔小於 Q 時結果一致；間隔 ≥ Q 時閘門可能已開，已送命令無法撤回，不在一致保證內。尚無任何 prompt 前綴時的分次 type-ahead 仍不加計行數；詳細時序見 `docs/command-completion.md`。 中間 prompt 後接著未完成 log 時，若 RX 持續到 C，仍在 C 採用中間候選，不受每批停在換行前後影響；若不足期間先靜置滿 Q，則等下一個新候選。本批內新 prompt 曾足夠、隨即接未完成 log，也以該批重新起算 C；只追加普通文字、重掃到舊 prompt 前綴不算新候選。Ctrl-U 回顯還原 prompt 後，尾端沒有 log 或只有完整 log 都等 Q，未完成 log 則依同一套 Q／C 規則處理，human 行與 pending 同步結清。

Rust 0.5.1（BC-23）在 Windows TCP/Telnet raw owner 上補 session-layer lifetime mirror lease，讓 self-test、human activity reprobe 暫緩與 agent interactive arbitration 看見 TCP human；EOF 僅移除該 client lifetime 的鏡像，不清除替換後 owner。鏡像只在內部 LeaseIndex 標記，不產生 `AdmissionFlag::Lease`，因此 handoff 不會只因 TCP console 持續連線而被阻擋。flash、handoff、release 等 guard 關閉期間不建立、不回放、不提升 TCP mirror lease；既有 mirror 簿記由同步路徑撤除，raw ownership、admission、suspend／resume、deferred input、回放及 raw／line 輸入路由維持修前 Rust 基線。guard 開放至下一次同步之間，TCP human 可能暫時沒有 mirror lease，agent command 依既有仲裁執行。PTY 路徑與 Python 基線語意不變。此鏡像不改變 agent 命令與 human 命令的來源政策：已有 human lease 時，bare `source: "human"` 的預設 line `command.submit` 在執行 gate 回 `SESSION_INTERACTIVE_BUSY` 且零 TX；`file.push`／`file.pull` 仍沿 RPC agent 路徑與既有傳輸 gate 執行。Windows 原生與 Tera Term smoke 不由此 Rust Linux 測試證明。

#### Line-Buffer 模式

- 非 interactive owner 的 human console（第二個以後的 minicom）仍走 line-buffer 路徑。
- line-buffered human input 由 broker 提供本地回顯與基本 backspace 行編輯。
- 常見 human/minicom 互動式命令（如 `vim`、`top`、`less`、`menuconfig`）可自動升級為 human interactive ownership，避免被誤判為 prompt timeout 故障。

#### 其他

- 若 session 僅為 `ATTACHED`，`session.console_attach` 仍可使用，且該 console 會自動拿到 raw human ownership，方便手動登入或觀察 boot/log
- **外部持有者判斷（Rust 0.5.3 起，效率計畫 C1）**：「console 有沒有外部程式（minicom 等）開著」仍由全機 `/proc/*/fd` 掃描決定（`peer_present`、reap／prune、human 優先與 `console_count` 的判準不變），但 Linux 以 inotify 監看 daemon 自己建立的 vtty，沒有開啟／關閉事件時沿用上次掃描結果；有事件時當下掃一次，100 ms 後再掃一次才算穩定；事件不可靠（inotify 建立失敗、佇列溢位、監看被非預期移除、讀取失敗）時退回每次都掃，退回與恢復各記一行 WARNING；沒有事件時仍保底掃描：上次結果中有 daemon 監看的 vtty 有人開著時每 60 秒一次，否則每 600 秒一次（全 daemon 合計，不隨 session 數增加）；結果與事件推得的不同時記一行 WARNING，同一次差異只記一次。`session.list`、`health.status`（`daemon status`）一次請求的持有者掃描最多一次、serialwrapd 列舉最多一次，不隨 session 數增加。Windows（TCP console、com0com）不受影響。已知限制：(1) 多執行緒程式在另一條執行緒卡在 `read()` 時關閉 vtty，fd 立刻從 `/proc` 消失，但關閉事件要等那個 `read` 返回（UART 有資料進來）才送出，這段期間仍算有人開著；0.5.2 在 3 秒內就會看到已關閉，0.5.3 要等到有 RX，或最長約 60 秒的保底（再加最多一個 3 秒的 hub 週期）。minicom、picocom、screen、tio 是單執行緒，不受影響。(2) 以 SCM_RIGHTS 把 vtty 的 fd 傳給別的行程時，傳遞途中沒有行程持有、接收端取得時也沒有開啟事件；途中剛好有別的事件觸發掃描時，會記成沒有人持有，直到下一個事件或保底掃描（此時已記成沒有持有者，保底為 600 秒）。
- `platform=passthrough` 的 session attach 後不做 prompt/login/ready 探測（即使設定 `ready_probe`，SC-35），經 explicit target／pin 選定時零 TX 停在 `ATTACHED`（動態偵測仍先送一個 `\n` 探測），供未知設備走純 bridge/passthrough 路徑；連續 30 秒無 RX 後自動升 `READY` 並可下命令

### 5.3 Command record

每筆 command 至少包含：

- `cmd_id`
- `session_id`
- `command`
- `source`
- `mode`
- `execution_mode`
- `status`
- `stdout`
- `partial`
- `background_capture_id`
- `interactive_session_id`
- `recovery_action`
- `expect_reboot`（`cmd submit --expect-reboot` 的設定，未明示為 `false`）
- `error_code`
- `started_at`
- `done_at`

`command.get` 的 command 記錄另帶衍生欄位 `source_class`（`human`／`agent`）。

**密碼不進命令紀錄（Rust 1.0.0 之後的版本，BC-62，issue 497）**：行模式的 console 在密碼提示期間打的一行（只要有一段在提示期間打，整行都算），命令紀錄（`command.get`，CLI 為 `cmd status`）的 `command` 一律是 `<redacted>`。板子照樣收到原本的內容，WAL 沿用既有的遮蔽。

### 5.3.1 `source` 前綴語意與外部入口驗證

外部 `source`（`command.submit`／`file.push`／`file.pull`／`device.release`）的權限依 RPC
**原始輸入**判定。只有 bare `human`／`human:`（沒名字，不分大小寫）才正規化為 `human:cli`，
並依 OD-74 享有 human gate 與逾時升格；明寫 `human:<x>`（包括 `human:cli`）依 DF-02 當 agent
處理，即使 `source_class` 顯示 `human` 也不授權。`session.interactive_open` 的 `owner` 使用
相同保留前綴驗證，但 `normalize_human=false`：bare `human` 不改寫也不授予 human 命令權限。
外部入口經 `crates/sw-proto/src/source_policy.rs` 的 `check_source`：

- bare `human`、`human:` 成功回應帶正規化後的 `source` 與原始 `source_normalized_from`；CLI 將原字串送到 daemon。
- `system`、`system:*`（不分大小寫）→ 拒絕，`error_code: SOURCE_RESERVED`（帶 `field`、`value`、
  `reserved_prefix`、`hint`），在 resolve session／入列／送 UART 之前回傳。CLI 於送 RPC 前先預檢。
- 其餘字串原樣放行（未知前綴維持 agent）。
- `command.submit` 成功回應與 `command.get` record 帶 `source_class` 顯示分類；不得用此欄位判權。
- 內部路徑（human console 行 `human:<client_id>`、`recover_session`、self-test、login probe）直接進
  arbiter／bridge，不經此驗證。

### 5.4 com0com 序列 console（Rust 0.5.3，issue 393）

`serialwrap setup --with-com0com` 安裝選用驅動；另在系統管理員 PowerShell 以 bundle 的 helper 建立 **console 專用** pair（與 DUT 的 COM20:COM21 分開）：

```powershell
& '<bundle>\bin\sw-com0com-helper.exe' install --pair CNCA0=COM22,CNCB0=COM23 --physical-port COM3
```

`COM3` 是實體 DUT 的識別名稱，這個命令不會開啟它。`--physical-port` 可省略；指定時將 COM22 的 FriendlyName 設成 `c0c-COM3`、COM23 設成 `c0c-swrap-COM22-COM3`。更新名稱需要系統管理員；失敗只警告，不影響 pair 或 daemon。daemon 本身不寫登錄。

在 `config.yaml` 設定，再重新啟動 daemon：

```yaml
windows:
  serial_console:
    COM3: {console_port: COM22, peer_port: COM23}
```

daemon 獨占 **COM22**；人類在 Tera Term／PuTTY 的 **Serial 模式開 COM23**，不要開 COM22 或直接開 DUT。只有連上的對應 session 才會開 console 埠；peer 未開或開後關閉時，daemon 仍持有 COM22。寫入逾時且沒有前進會丟棄該 console 的顯示，之後有新輸出再試，不重播已丟棄內容；UART、WAL 與其他 console 不受影響。真正裝置 I/O 錯誤才關閉並依 1、2、4、8、16、30 秒退避重開；成功歸零，主動移除 console、session 結束或 daemon 停止則取消重開並釋放 handle。

DUT 移除時會釋放 console handle 並取消尚未到期或仍在開啟中的重開；下次 bridge 接上才重新啟用。設定名稱會以同一次裝置掃描確認的同板名稱解析，`COM20` 與 `\\.\COM20` 可互查；同板別名改綁仍關閉舊 hub、建立新 hub 並重開同一 pair，異板只採用新板的 pair。名稱或 pair 有歧義時不開啟並記 WARNING。

`serialwrap session list` 與 `serialwrap session console-list --selector COM0` 的 `serial_console` 提供 `transport: com0com`、`console_port`、`peer_port`、`connected`、`error`；console 列也附 transport 與 peer，沒開成時可從 error 看原因。開啟／關閉／重開記 INFO，開不起來記 WARNING；相同錯誤在恢復前不重複記錄。

若 setupc 回報 COM 號被 **ComDB 保留／logged as in use**，先在裝置管理員開啟「顯示隱藏的裝置」，確認號碼是否仍屬於有效或離線裝置。優先選另一組未占用號碼並同步修改設定；只在確認舊裝置已淘汰後，才由管理員移除其隱藏裝置／解除舊號碼保留。不要強制搶占、直接改寫 ComDB，或移除仍在使用的埠。helper 會保留 setupc stdout／stderr 的原因供判斷。

## 6. Execution Modes

### 6.1 line

適用：

- `ifconfig`
- `iw dev wl0 link`
- `cat /proc/...`

流程：

1. queue 出隊
2. 送出原始 command + newline
3. 記錄 RX 起點 offset
4. 未指定 `completion_regex` 時，搜尋完整命令 echo；完成判定與 stdout 擷取
   共用同一份 RX snapshot，echo 前的文字不進入一般 stdout。Rust 0.5.2 起
   （BC-30），prompt 候選須再靜置 Q 才完成；持續印 log 使靜置一直被重置時，
   第一個候選出現後滿飢餓上限 C（500 ms，且不小於 2Q）改照 Q＝0 的分類採用。
   輸出不停、視窗一直停在半行時，另從已學到的完整 prompt 行起算 C（BC-54）。
   Q、C 與已知代價見 `docs/command-completion.md`
5. epoch 內既有 prompt evidence 只取自可辨識 READY 結果；evidence 遺失或
   與 echo 前綴不同時，前綴固定為 echo 行真實行首到 echo 起點的完整字面，
   同 epoch、未修剪、行首可證明時可跨 TX 前延伸。不得剝舊 evidence 或取後段
   suffix；該完整字面須匹配目前 profile、且 echo 後真實行首到 snapshot 尾端
   重現相同字面才能原子更新。互證不成立時，舊 evidence 完整等於 tail 才完成，
   否則 partial；跨 TX 判讀另包含同一 snapshot 的 human_in_flight 與
   tx_submit_pending，在途訊號未消失前不得互證，revision 更新後才重評，不新增
   TX 閘門。`Path => ` 只作命令輸出時不能只因寬鬆 regex 命中而學習
6. 已知完整 prompt 若含字母或數字，可作無換行 stdout 的尾端 suffix；只移除
   suffix。短／未知 prompt 不猜測，NUL 原樣保留
7. 無 echo 且無 human 訊號時不要求 prompt evidence；目前 profile regex 從真實
   最後一行行首完整匹配至 snapshot 尾端，或通過方案 B 的 prefix 啟發式時即可
   完成。未知 prefix 必須以 `[#$>%][ \t]*` 結尾，且 regex 實際 match 範圍不含
   `=>`；這是啟發式，不證明 prompt 身分，human pending／submit 在途／raw 半行
   仍走既有 human 規則。必要 RX 已被窗口修剪則回 `ok:true`、`partial:true`、無
   error_code
8. echo 前綴行首被修剪、prompt 與 echo 不在同一行，或同一行連續 prompt 時，
   不以後段 suffix 恢復 evidence；身分不足的候選保守回 partial
9. `stdout` 寫回 `command.get`

#### 命令限制

- 命令字串不得含有 `\n` 換行字元。Rust daemon 在命令 admission 檢查（`command.submit` 與 human console 的整行輸入走同一個 admission），若偵測到換行則拒絕並回傳 `error_code: CMD_CONTAINS_NEWLINE`。
- 命令長度（UTF-8 位元組）> 4 KB 回 warning（`CMD_LENGTH_WARNING`），> 16 KB 拒絕（`CMD_TOO_LONG`）。broker 對接受的命令**不做截斷**，全量寫出到 UART。
- 上述為 **broker 對單一 command 參數的上限**；**target 端 tty line buffer（常見 4096 bytes）的物理單行限制**是另一回事——即使 broker 接受，過長單行仍可能在 target 端被截斷，兩者需分開考量。target 端單行上限為 target-dependent（依 target 的 OS／tty 驅動而異，例如 Linux N_TTY 常見 4096），broker 無從權威得知，故**不經 `limits` 欄位暴露**，僅於文件提示常見值。已量測的板可在 profile 設 `max_console_line_chars`：Rust daemon 的 `command.submit` 在 16 KB 硬上限之後、換行檢查之前比對命令 UTF-8 位元組數（不含結尾換行），超過即回 `CMD_TOO_LONG`，`limit` 為該 profile 的值（`cmd_length`、`hint` 同硬上限），不入列、零 TX；未設則不檢查。錯誤碼沿用 `CMD_TOO_LONG` 是因為 Stage 1B 凍結了錯誤碼集合。human console 的整行輸入不套用。
- broker 送出時會補尾端 `\n`（`uart_io` 的 `send_command`；含換行的命令已在入口被拒，故必補），on-wire 單行位元組數 = 命令 UTF-8 位元組數 + 1。
- 上限可執行期查詢（#129）：`health.status`（CLI `serialwrap daemon status`）回應的 `limits` 欄位——`max_submit_cmd_bytes`（硬上限）、`warn_submit_cmd_bytes`（軟上限）、`reject_error_code`、`newline_error_code`、`warning_code`、`newline_forbidden`——上限值與錯誤碼／警告碼字串皆直接引用 `sw_core/arbiter.py` 常數（單一事實來源），client 不需硬編碼。
- 長命令建議拆分為多步驟或使用 `file.push` 傳輸 script 後在 target 執行。

### 6.2 background

適用：

- `wl assoc scan`
- `cmd &`

流程：

1. queue 出隊
2. 送出原始 command
3. 等 prompt 回來
4. 開啟 background capture
5. 後續 chunk 由 `command.result_tail` 讀取

背景結果不是由 agent 直接 parse raw WAL，而是由 daemon 維護 capture 狀態與 chunk 邊界。

#### Background capture 何時結束（issue 462）

擷取在下列任一條件成立時結束（有 `error_code` 者為 `error`，其餘為 `done`）：

- RX 靜默滿 `quiet_window_s`（預設 2 秒）；
- 同一 session 的下一筆命令真正開始執行（不論 `line`、`background`、`interactive`、`reboot`）。開始前已收到的輸出留在舊擷取，開始之後的輸出（含新命令的回顯）不進舊擷取；命令在開始前被拒絕、取消或沖刷時，不結束先前的擷取。

Rust 1.0.0 之後的版本起，「下一筆命令開始」這一條也適用於 background 命令；之前只有非 background 的命令會結束先前的擷取。因此每個 session 同時最多一份 active 擷取，全域 64 份上限才能淘汰已結束者。沒有下一筆命令時行為不變：console 持續有輸出就保持 active 並繼續收錄（例如 `cmd &` 每秒印一行的長時間工作），沒有總時限。

需要完整收錄長時間背景工作的輸出時，期間不要對同一 COM 送其他命令，或把輸出導到檔案。

#### Background capture 建立前的 fallback

background 命令送出後，prompt 回來之前（capture 尚未建立），若 agent 立即呼叫 `command.result_tail` 或 `result.tail`，daemon 會回傳 pre-capture sentinel：

```json
{"ok":true,"from_seq":0,"last_seq":0,"chunks":[],"status":"pending","note":"capture not yet created"}
```

Agent 收到 sentinel 後應短暫 sleep 後重試，而非視為錯誤。

### 6.3 interactive

適用：

- `menuconfig`
- `vi`
- `top`

流程：

1. `session.interactive_open`
2. 建立 interactive lease
3. 設定 `UARTBridge.interactive_owner`
4. 透過 `session.interactive_send` 送 key / bytes
5. `session.interactive_status` 讀畫面
6. `session.interactive_close` 釋放 lease

**Rust 0.5.3 差異（BC-35，issue 419；Python 0.4.x 沒有）：`command.submit mode=interactive` 遇既有 lease**。命令出列時與 `session.interactive_open` 共用同一套判斷，不再直接以新 lease 取代既有 lease：

| 請求者 | 既有 lease | 結果 |
|---|---|---|
| 任何 | 無，或已過期 | 開 lease（不變） |
| agent | agent（含同一 owner） | 命令以 `error`／`SESSION_INTERACTIVE_BUSY` 結束，附 `interactive_session_id`，零 TX |
| agent | human，60 秒內有鍵入、無行在途 | 同上，零 TX；human 之後打的字照常送到 UART |
| agent | human，閒置超過 60 秒 | soft preempt：human 鍵入進延後緩衝；命令結束關閉 lease 後還原 human 並回放 |
| agent | human，行在途 | 留在佇列（BC-27，不變） |
| 可信 human | 自己的 human lease | 換新 interactive id（不變） |
| 可信 human（第二個 console） | 別的 human | 命令出列，raw owner 暫不變（不變） |
| 可信 human | agent | `SESSION_INTERACTIVE_BUSY`（與 line mode 一致） |
| 任何 | tick 到期還原中 | `SESSION_INTERACTIVE_BUSY`（不變） |

可信 human 指 bare RPC `source=human` 與 daemon 內部 human console 路徑；明寫 `source=human:<x>` 依 DF-02 按 agent。以新 lease 取代舊 lease 時一併移除舊 id 的索引。同一變更併修兩個既有缺陷：命令被 `command.cancel` 後，不論以 clear、detach、release、daemon 停止或正常結束收尾，命令登錄表的在途指標都會結算，`pending` 不再多算，下一批命令的佇列上限不受影響；op 執行緒 panic 時前景槽釋放，命令以 `error`／`EXCEPTION` 結束（interactive 命令同時關閉自己的 lease），session 轉 `ATTACHED`，daemon 與其他 session 不受影響（Python 基線的 worker 例外為 `SEND_FAILED`）。

若 daemon 內部 human console 路徑送出的 line command（WAL `source=human:*`）未回 prompt，daemon 會優先把該 console 升級成 human interactive，再觸發 recover。這條可信保護只適用於明確標記的內部 console 路徑。RPC 的明寫 `source=human:<x>`（含 `human:cli`）依 DF-02 按 agent 處理；bare RPC `source=human` 則依 OD-74 以原始輸入身分走 human 行為。agent foreground command 仍保留既有 prompt timeout / recover 路徑。

> bootloader recovery lease（`allow_attached=True`）、recovery lease 的 stash/restore、`MAX_RECOVERY_LEASE_S` clamp、`recovery_mode` 欄位語意、idle human lease soft-preempt 與 orphan console liveness 等逐項行為，canonical 規格見 [`openspec/specs/session-interactive/spec.md`](../openspec/specs/session-interactive/spec.md)（#53）。本概覽不再追蹤這些細節。

> **#114 續補（autoboot 倒數窗）**：`allow_attached=True` 的授予條件除既有 bootloader prompt 命中（`ATTACHED` 且 RX tail 末行匹配 `bootloader_prompts`）外，擴充至 RX tail 命中 boot banner（`detect_boot_banner`，比對 `BOOT_BANNER_PATTERNS`＝autoboot 倒數行／`U-Boot` 版本行，複用 #130 單一事實來源）——即 autoboot 倒數當下。此情境同樣授予 recovery lease（`recovery_mode=True`），並於回應標 `boot_interrupt: true`（bootloader prompt 命中則省略此欄位，additive、向後相容），供呼叫端於倒數窗連打按鍵中斷 autoboot 進 `=>`。此 lease 的 TX 不受 #130 boot quiet window gate。詳見 canonical 規格 [`openspec/specs/session-interactive/spec.md`](../openspec/specs/session-interactive/spec.md)。

> **#174 續補（login recovery lease）**：bootloader prompt 與 boot banner 皆未命中時，`allow_attached=True` 再檢查 RX tail 是否命中該 session 的 `login_regex` 或 `password_regex`（`login_fsm.matches_login_or_password`）——board 完全健康、只差有人打帳密，語意上比 bootloader recovery 更安全（不必整個 `device release` 出去）。命中則同樣授予 recovery lease（`recovery_mode=True`），回應標 `login_required: true`（比照 `boot_interrupt` 欄位模式，additive），供呼叫端用 `interactive-send` 打帳密把 session 救回 `READY`。三者（bootloader prompt／boot banner／login-password）皆未命中才回 `SESSION_NOT_READY` + `NOT_BOOTLOADER`。詳見 canonical 規格 [`openspec/specs/session-interactive/spec.md`](../openspec/specs/session-interactive/spec.md)。

> **issue 325（BC-38，Rust 0.5.3 起）**：reboot 之後的開機週期內——`READY` 而 quiet armed、`ready_reconfirm_pending` 或非同步 reboot 的開機證據等待中，或 `RECOVERING` 而在 reboot 恢復的被動等待段（沒有 login run）——`allow_attached=True` 不看 RX 尾行直接授予救援 lease（`recovery_mode=True`、`boot_interrupt: true`，期限 clamp 到 `MAX_RECOVERY_LEASE_S`）。READY 再確認的 login run 在途回 `SESSION_INTERACTIVE_BUSY`；其他 `RECOVERING` 仍回 `SESSION_RECOVERING`；沒有開機週期狀態的 `READY` 仍為一般 lease。作用中的救援 lease（含 `ATTACHED` 開的）遇到之後的 banner、autoboot 倒數行與 bootloader 輸出不被 DF-20 撤銷，quiet arm 也不遞增 owner 世代；豁免只到開機週期結束（session 已確認 `READY` 之後的 banner 照 DF-20 使它失效）；開機前就開著的一般 lease 照 DF-20 失效。開機週期內開的 lease 期間 READY 再確認、自動重探與 reboot 恢復都不送 TX、不判逾時（READY 再確認的期限也暫停）；lease 結束的同一個事件內（結束時 op 仍在途則等它結束）評估：板子仍停在 bootloader 尾行即依 BC-37 零 TX 收斂為 `ATTACHED`＋`BOOTLOADER_STUCK` 並鎖定，否則恢復確認（READY 再確認期限延到 quiet 結束後 120 秒、reboot 恢復期限自此重新起算）。READY 的 `recover` 使 lease 失效後先做同一個評估，停在 bootloader 時照 `ATTACHED` 分支處理（不帶 `force` 零 TX 回 `BOOTLOADER_STUCK`）。reboot 恢復每次起登入之前也先看尾行，已是 bootloader 尾行就不送空 Enter、直接收斂（不論有沒有開過 lease）。human console 正在使用時 human 優先（`SESSION_INTERACTIVE_BUSY`；reboot 恢復期間 TCP console 的鏡像也保留），閒置時 stash human lease 並回 `soft_preempted: true`。

> **issue 485（BC-58，Rust 1.0.0 之後的版本）**：確認 READY 的 login run 在途時，`interactive_open` 一律回 `SESSION_INTERACTIVE_BUSY`（附 `interactive_session_id`，零 TX、不開 lease），不分 owner、有沒有 `command` 或 `allow_attached`。以前沒帶 `allow_attached` 時會開成 lease，打斷探測並讓 console 暫存的字留在行編輯器；帶 `command` 時則回 TX 未完成的錯誤，卻留下一個呼叫端不知道 id 的 lease。探測結束後重試即可，通常幾秒；板子沒有回應時要等這次探測逾時。

### 6.4 recover

適用：

- prompt timeout
- unmatched quote / continuation prompt
- interactive timeout
- target shell 卡住

升級順序固定：

1. 依 profile 的 `timeout_recovery_keys` 順序送鍵；語言層預設為 `[CTRL_C]`。
2. 清單為 `[]` 時不送救援鍵，直接進入既有逾時收尾。
3. 若未恢復 prompt，session 降級為 `ATTACHED`。

進入一般 recovery 時，先使 deferred human 輸入失效，不論清單是否為空；Rust 1.0.0 之後的版本每個 console 各留一筆 `console_input_rejected`。欄位在 template
省略或設為 `null` 時使用 `[CTRL_C]`；target 省略或設為 `null` 時繼承 template。明確清單
完全取代繼承值；只有清單明列 `CTRL_D` 才會送 Ctrl-D。`READY` 狀態的 `session recover`
使用同一份有效清單。

#### `_recover_after_failure` 語義

當前景命令因 `PROMPT_TIMEOUT` 失敗後，`_recover_after_failure()` 依 profile 的 `timeout_recovery_keys` 恢復 prompt（語言層預設 `[CTRL_C]`；出貨 `prpl-template` 明列 `[CTRL_C]`）。若成功恢復：

- 回傳 `ok: true`（表示 session 已回到可用狀態）
- 保留 `error_code: PROMPT_TIMEOUT_RECOVERED`
- 保留 `partial: true`（原始命令的輸出可能不完整）

這讓 caller 可以區分「命令失敗但 session 仍可用」與「session 完全失聯」。

#### 佇列 flush 語意（`FLUSHED_BY_RECOVERY`，#128）

session 因 recovery/re-attach 離開 `READY`（`_on_detached` → `arbiter.unregister_session`）時，該 session 的 PriorityQueue 會被丟棄；佇列中**尚未啟動**（`status=accepted`）的命令一律以終端態終結：

- `status: error`
- `error_code: FLUSHED_BY_RECOVERY`
- `done_at` 設為 flush 當下

語意：該命令**未被執行**（從未送進 UART），client 對這些 `cmd_id` 的 `command.get` 收到此終端態即應於 session 回 `READY` 後重送。in-flight（`running`/`interactive`）命令不重複標記，由 worker 以真實結果終結。flush 使記錄轉為可淘汰並即刻釋放 `CMD_PENDING_MAX` pending 額度——修掉 stale accepted 記錄永久佔額度、導致該 session 直到 daemon 重啟前一律 `SESSION_QUEUE_FULL` 的洩漏。

所有 detach 類路徑（含 recovery、`session clear`、device release、rebind、熱拔、re-attach 等 `_on_detached` 上游）皆以 `FLUSHED_BY_RECOVERY` 終結未啟動命令；daemon shutdown（`service.stop()`）則用 `FLUSHED_BY_SHUTDOWN`。Rust 0.5.1 起，排隊中、未送出的命令可在 `READY` 後重送；停機時在途的 `self_test`、`recover`、`interactive open`／`send` 也可能回此碼，bytes 可能已送出，須先確認副作用，不得只憑此碼自動重送（BC-06）。

**BC-47（Rust 0.5.3 起）佇列只在 `READY` 註冊**：session 不論因何離開 `READY`，尚未啟動的命令都在離開當下結束並釋放 `pending` 額度，回到 `READY` 後不會補送。除上列路徑外，READY 再確認失敗、bind 的 attach 作業逾時與 bind stall 也以 `FLUSHED_BY_RECOVERY` 終結（BC-55 的中止亦同）；轉 `FLASHING` 時以 `FLASHING_BUSY` 終結。非 `READY` 時 console 打的整行立即以 `SESSION_NOT_READY` 拒絕並記 WARNING，不再收下後延後送出。`session recover`／`session attach` 併入進行中的自動重探時，一定會收到恰好一次回覆。

### 6.5 長命令 keepalive hint

`command.submit` 支援選填的 `expected_duration_s` 參數，用於延長長命令的**總期限**。機制（`SessionManager._execute_command_inner`，`line` 與 `background` 共用）：

1. **總期限**：`max(timeout_s, expected_duration_s)`。到點仍未等到 prompt（或 `completion_regex`）即進 `_recover_after_failure`；命令持續有輸出也一樣。
2. **靜默上限**：`min(timeout_s, 30s)`，**不受 `expected_duration_s` 影響**。以此為窗長，單一等待窗內 RX 完全沒有增加即視為靜默，不再等待、同樣進恢復流程（命令回顯亦算 RX，故完全靜默的命令約在最後一次輸出後 1～2 個窗長觸發）。
3. **Foreground busy 觀測**：前景命令執行期間 `foreground_busy` 為 true，`fg_cmd_expected_duration_s` 記錄提示值（`session list` 可見）；`expected_duration_s` 本身只影響第 1 點的總期限。

範例：

```json
{"method":"command.submit","params":{
  "selector":"COM0",
  "cmd":"python3 -m unittest discover -s tests -v",
  "source":"agent:ci",
  "mode":"line",
  "timeout_s":30,
  "expected_duration_s":300
}}
```

適用場景：`make`、`python -m unittest` 等長時間**且持續有輸出**的命令。會靜默的長命令不適用——改在板上 `setsid sh -c '…' </dev/null >/dev/null 2>&1 &` 丟背景，再以短命令輪詢。

詳見設計文件：[`docs/design-heartbeat-keepalive.md`](./design-heartbeat-keepalive.md)。

### 6.6 明示 reboot（`--expect-reboot`）

`_is_reboot_command` 只認單獨一條的 `reboot`、`systemctl reboot`、`shutdown -r` 與 `echo b > /proc/sysrq-trigger`，不猜 shell 串接。`command.submit` 的選填布林 `expect_reboot`（CLI：`cmd submit --expect-reboot`）讓呼叫端明示「這條命令會重開機」，不管命令文字一律走 `_handle_reboot_command`（送出當下 arm boot quiet window、不送 Ctrl-C／Ctrl-D、由 `_spawn_reboot_recovery` 等板子回 `READY`）。

- 傳遞：CLI → RPC → service submit-time gate → arbiter queue → `execute_command`；未帶旗標時 arbiter callback 維持既有七參數，只有帶旗標才多傳 `expect_reboot=True` keyword。命令記錄與 `command.get` 一律回報 `expect_reboot`；帶旗標時 submit 回應回聲 `expect_reboot: true`，執行前於 WAL 寫 `META event=command_expect_reboot`。
- 驗證：只接受 JSON 布林（`null` 視同 `false`），其餘型別 `INVALID_EXPECT_REBOOT`；`mode=interactive` 帶旗標 `EXPECT_REBOOT_MODE_UNSUPPORTED`。兩者在 CLI、RPC、arbiter、`execute_command` 皆於排隊／TX 前拒絕。
- 互動：同時帶 `completion_regex` 時 reboot 優先（regex 通過驗證但不使用）；旗標不繞過 §9.3 的 `AUTOBOOT_QUIET`／`READY_UNCONFIRMED` gate。
- 串接命令的 prompt 等待：單獨 reboot 等 `min(timeout_s, 2.0)`；帶旗標且 `_is_reboot_command` 認不出的命令（`A && reboot`）等 `max(timeout_s, expected_duration_s)`。2s 內（或等待期間內）prompt 回來＝非同步 reboot 的 prompt 回顯，與單獨 reboot 相同處理（`clear_boot_quiet()`、不 `confirm_ready()`、回 `ok`／`partial=false`）；沒等到才走 recovery（`status=recovering`、`recovery_action=EXPECT_REBOOT`）。若串接命令仍只等 2s，前段超過 2s 會誤入 recovery 分支，prompt 隨後回來被 recovery 迴圈當成開機完成而過早 `confirm_ready()`（stale-READY，#162）。
- 非致命提示：未帶旗標、非 `interactive`、命令在 `&&`／`||`／`;`／`&` 之後含 `_is_reboot_command` 認得的區段時，submit 回應多一則 `CHAINED_REBOOT_WARNING`（`warning` 維持單一欄位、`CMD_LENGTH_WARNING` 優先，`warnings` 列出全部）；不改變執行。

詳見 [`docs/expect-reboot.md`](./expect-reboot.md)。

## 7. 呼叫流程圖

```mermaid
flowchart TD
    SUBMIT["command.submit"] --> GATE{"actor: READY?"}
    GATE -->|no| REJ["error_code"]
    GATE -->|yes| MODE{"mode"}

    MODE -->|line| LQ["session queue"]
    LQ --> LS["OpRunner: send raw command"]
    LS --> LP["wait completion"]
    LP --> LO["trim echo / prompt"]
    LO --> LR["command.get stdout"]

    MODE -->|background| BQ["queue"]
    BQ --> BS["OpRunner: send raw command"]
    BS --> BP["prompt returns"]
    BP --> BC["background capture"]
    BC --> BR["command.result_tail"]

    MODE -->|interactive| IO["interactive_open"]
    IO --> IK["interactive_send"]
    IK --> IS["interactive_status"]
    IS --> IC["interactive_close"]

    LP --> TO["timeout"]
    TO --> RC["send timeout_recovery_keys<br/>(default Ctrl-C)"]
    RC -->|prompt back| RR["PROMPT_TIMEOUT_RECOVERED"]
    RC -->|no prompt| RA["mark ATTACHED"]
```

## 8. Device 變更與 reattach

### 8.1 掃描來源

- 來源（Linux）：先掃 `/dev/serial/by-id`，再掃 `/dev/serial/by-path`（可用 `SERIALWRAP_BY_ID_DIR`、`SERIALWRAP_BY_PATH_DIR` 覆寫）
- 同一個 `real_path` 只保留先掃到的連結，其餘記為別名；因此有 by-id 的裝置以 by-id 為準，沒有 by-id 或 by-id 撞名而少掉的裝置仍能從 by-path 找到
- 來源（Windows）：registry 的 `SERIALCOMM`，排除藍牙與設定指定的裝置
- key：`device_by_id`（保留下來的連結路徑；Windows 為 COM 名稱）
- 值：`real_path`

### 8.2 重新 attach 條件

以下任一條件成立都視為需要重建 bridge：

- `device_by_id` 消失
- `device_by_id` 重新出現
- `device_by_id` 不變但 `real_path` 改變

### 8.3 預期行為

- bridge 停止
- session 先進 `DETACHED`
- 重新 attach
- 若看到 shell prompt，送 `ready_probe` 後回 `READY`
- 若沒看到 prompt，保留 bridge 並停在 `ATTACHED`

### 8.4 COM 編號確定性 rank（#100）

dynamic 自動偵測 session 的 COM 編號**依裝置 by-id 字典序確定性分配**（排序鍵 `device_sort_key(by_id, by_path)`：以 by-id 為主）：

- daemon startup 在 spawn 並發 attach threads 之前（`daemon_main.rs` 於 `bootstrap_attach` 之前呼叫 `prepare_dynamic_rank_devices`），對「當下在線的 dynamic 裝置」一次排序配好 COM rank，因此 restart 後 COM↔板對應穩定不變。
- rank 作用域**只限 dynamic**：explicit YAML `targets`、`session.bind` 的 override、RELEASED 裝置排除在 pool 外，COM 由其權威來源決定。
- startup 預配的 COM：對應裝置離線時即釋放，該號可再被使用（一律取最低空號）。
- runtime hotplug：不同 by-id 繼承空出的 DETACHED **動態** session 槽；同 by-id 重接拿回原槽；active session 的 COM 名在 daemon 存活期間不變。
- **YAML target 不被占用（Rust 0.5.3 起，BC-34；issue 412、420）**：YAML `targets` 的 `device_by_id`（Windows 為 COM 名稱）是**真實裝置宣告**——位於 by-id／by-path 目錄之下（`SERIALWRAP_BY_ID_DIR`／`SERIALWRAP_BY_PATH_DIR`，預設 `/dev/serial/by-id`、`/dev/serial/by-path`）、以 `/dev/` 開頭，或形如 `COM<數字>`——時，該 target 離線也不會被別的裝置改綁：新裝置只繼承動態 session 的空槽，沒有就走動態偵測取下一個空 COM，已達 `max_sessions` 時忽略並警告；原板插回仍是 YAML 指定的 COM，YAML target 的帳密不會送到宣告以外的板子。判斷一律用 YAML 原始宣告值，不用 state.json override 的值。寫佔位值（例如 `placeholder`）的 target 照舊由第一塊插入的裝置自動綁定；之後該 target 有了 binding override（自動綁定或 `session bind` 寫入，兩者無法區分），離線時同樣不被占用。state.json 留下的 override 若與真實宣告不同，啟動時沿用並記一筆 WARNING，寫明 COM、宣告值、現值與還原命令 `serialwrap session bind --selector <COM> --device-by-id <宣告值>`。啟動時 state.json 若有舊 session id 的 RELEASED 列、其裝置正好由另一個 YAML target 宣告（例如 target 改了 profile 名稱），該列改歸現在的 target（維持 RELEASED，之後 `device attach` 用 YAML 的 profile），移除舊 id 的 released、binding 與自動 alias，並記 WARNING 與 WAL META `released_row_migrated`；target 已有自己的 RELEASED 列時保留目標的、丟棄舊列；target 在啟動時讀到的原始 bindings 有指到別的裝置的 override（即使已被 issue 186 的過期清理刪除），或同一裝置被兩個 target 宣告時不搬移，前者另記 Y7 WARNING。**同一塊板的其他路徑（Y12）**：裝置來源在同一次掃描中把以實體路徑去重時略過的連結帶出（`DeviceInfo.aliases`；Windows 恆為空），manager 以「掃描保留的路徑、被略過的連結、實體路徑」為同一塊板的名稱集合，只做字串相等比對、不另外解析檔案系統；YAML target 的 `device_by_id`（by-id、by-path 或 `/dev/…`）落在集合內即視為宣告的裝置，接回該 target，不算占用、不寫 override、不記 Y7 WARNING。manager 內部以 session 使用的名稱稱呼該裝置（`device.list` 照舊列出掃描保留的路徑），依序：有 released 列的名稱；裝置在線且名稱已有 session 認領時沿用（在線期間不改名、不在線上把板子轉給別的 session，也不在 YAML target 之間轉手）；YAML target（目前綁定的名稱等於掃描保留路徑者優先，其次其他名稱，YAML 順序，兩個 target 宣告同板不同路徑時只有一個取得）；其他 session；都沒有則是未知裝置。**等待裝置名稱穩定（H1～H4）**：udev 常先建 by-id、稍後才建 by-path 連結。有離線（本次掃描沒有任何裝置的名稱等於它目前的 `device_by_id` 或宣告值）、以真實裝置宣告的 YAML target 時，新出現的未知裝置（以及只由動態 session 認領的裝置）先不 attach、不走動態偵測，等名稱集合連續兩次掃描相同才處理（watcher 約每秒掃描一輪；daemon 啟動時的初次掃描算第一次，watcher 啟動後立即進行的第一輪算第二次，因此板子已插著、連結已齊全時不會多等）；穩定後任一名稱符合宣告即接回該 target，否則照上述未知裝置規則處理。等待期間宣告的名稱一出現即接回該 target，不必等到穩定；名稱集合一直改變時，自第一次看到起最多等 3 秒，之後以當時的名稱集合處理；等待中裝置消失即丟棄，不建 session、不開埠、不留紀錄，再出現時重新計算；多塊板各自計算。沒有這種 target 時立即處理，不增加延遲。等待中的裝置有了持有者就結束等待，之後才出現的宣告名稱依下述 H5 處理，不會被改歸別的 session：手動 `session clear` 與 `session bind` 於受理時結束，`device attach`、`session attach`、`session recover` 於登記開埠時結束；後三者開埠失敗（沒有 session 持有這塊板）即恢復等待，並以最近一次掃描重新判斷歸屬，`session clear` 與 `session bind` 之後開埠失敗則不恢復等待，依下述 H9 處理。偵測或改綁作業進行中才出現宣告的名稱時，作業沿用原名稱做完、不另開第二個 handle：作業建立了 session 依 H5 處理，沒有建立則於下一次掃描完成時接回宣告的 target。板子在兩次掃描之間重新列舉、沿用同一個 tty 但名稱不同時，新名稱視為新出現的未知裝置，同樣等待。**已知限制（H5）**：動態 session 已接上這塊板之後才出現符合宣告的名稱時（例如 by-path 連結晚於 3 秒才出現），不交接、不中斷——該 session 照常使用，執行中的命令不受影響——只記一筆 WARNING，寫明板子目前的 COM、宣告它的 COM 與宣告值，以及「拔插或重啟 daemon 後會回到宣告的 COM」；只在動態 session 真的持有這塊板時才記，同一組（板、target）只記一次，裝置離線後才會再記。之後拔插或重啟 daemon，照上述規則回到宣告的 target。**沒有持有者的板子（H9）**：動態 session 認領了板子，但沒有 session 持有它的 handle、也沒有開埠在途（例如開埠失敗而停在 `DETACHED`）時，不算已接上；之後的掃描出現符合宣告的名稱即回宣告的 target，不記 H5 的 WARNING，動態 session 留在 `DETACHED`，`last_error` 改為 `DEVICE_REMOVED`（對它是裝置離開，0.5.3 收斂 O4，BC-45）。宣告的名稱在開埠途中出現時，先等這次開埠結束再判斷：成功依 H5、失敗依本條。名稱集合沒有變化時照舊不自動重試（BC-12）；`RELEASED`、`FLASHING` 與停止流程進行中的 session 不適用，維持各自的規則。宣告的 target 自己以 state.json 沿用的同板 override 在線、宣告名稱晚出現時（H6），不重新開埠、override 保留，下次 attach（含不拔插的 `session clear`、`session recover --force`，以及對 DETACHED target 的 `device attach`、`session attach`、`session recover`）或重啟時照宣告值接上並清掉 override；`device release` 之後的 `device attach` 不算在內：RELEASED 的占用保護優先，仍照 override 接上（外部仍占用時回 `DEVICE_STILL_HELD`、維持 RELEASED），override 留到下一次一般 attach 或重啟 daemon 時才清掉；下次 attach 時 target 尚未 DETACHED（例如舊 bridge 仍在關閉）或照宣告值的改綁未被受理，之後每次裝置掃描再照宣告值改綁，接上後清掉 override。自動流程不會停止、撤銷或改綁另一個在線 session（H8）；宣告的 target 為 `RELEASED`、它的名稱在別的 session 接上同一塊板之後才出現時亦同，該 session 照常使用。啟動時 rank 以同一規則排除已認領的裝置。state.json 沿用的 Y7 override 與宣告值是同一塊板的名稱時，照宣告值接上並清掉 override（記一筆清除 WARNING），不記 Y7 WARNING：daemon 的 Y7 WARNING 延到初次裝置掃描之後依掃描結果發出，該次掃描確認是同一塊板者不發；裝置不在線、無法判斷時沿用 override，Y7 WARNING 寫明可能是同一塊板的另一個路徑，之後的掃描確認是同一塊板時同樣照宣告值接上並清掉。`session bind` 綁到線上裝置的其他名稱時，以最近一次掃描結果重新命名後接上；指定的名稱（正式名稱或別名）所屬的板子由另一個 session 持有時，回 `DEVICE_ALREADY_BOUND`、沒有任何副作用（H7），同一 session 改用自己所持板子的別名照常允許。Python 0.4.x 不變。

**by-path tiebreak（TODO）**：`device_sort_key` 已接受 by-path 參數作為同 by-id（如同款 CH340）的次序 tiebreak，但 end-to-end 完整支援為 **TODO**——需 `DeviceInfo` 帶出 by-path，在此之前 rank 僅依 by-id。（Rust 0.5.3 起 `DeviceInfo.aliases` 已帶出同一塊板被去重的 by-path 連結，目前只供上述 Y12 比對使用，rank tiebreak 仍未接上。）

**on-demand `session renumber` 已 defer 至 follow-up**：把執行期漂移的 COM snap 回 sorted by-id 序的 RPC/CLI，因強制重編 active session 牽動 bridge callback / flash state / lease reverse-link，須改以「拆 bridge → 改號 → 重 attach」另案重做，本版不含。

### 8.5 同機多開（two-reader）偵測（#101）

純被動、on-demand 偵測同機是否有一個以上 `serialwrapd`（不終止任何 daemon、不退讓、無背景週期掃描）。`crates/sw-daemon/src/health.rs` 的 `detect_multi_open` 經平台層掃 `/proc/*/cmdline` 找 `serialwrapd`、best-effort 讀 `/proc/<pid>/fd` 找 tty 持有者。兩個 surface：

- **`serialwrap doctor`** → `single_daemon` 檢查項（daemon-less，回 `{check, ok, detail, fix}`）：多開時 `ok=false`。
- **`serialwrap daemon status`**（RPC `health.status`）→ 回應加欄位：
  - `multi_open`（bool）。
  - `foreign_holders`：已識別 holder 的值為 PID；掃描不完整時值為 `{"device": tty_real_path, "holder_unknown": true}`，若另有已收集 PID 則物件含 `pids` 陣列。
  - `multi_open_detail`：`{"daemons": [{"pid": N, "socket": "<path>" | null}, ...], "holders_status": "ok" | "permission" | "unknown"}`。`holders_status` 在跨 uid 讀不到 `/proc/<pid>/fd` 時降級為 `permission`、procfs 不可用時為 `unknown`，此降級資訊本身即為輸出契約的一部分。`socket`（#173）為從各 daemon `--socket` 引數擷取的值（`crates/sw-pal/src/proc_scan/` 的 `extract_socket_arg`），擷取不到時為 `null`。

### 8.5a Endpoint 發現與跨進程一致性（#173）

**根因**：POSIX `serialwrapd` 過去只有 Windows 後端會把有效 bind endpoint 寫回
`config.yaml::socket_path`（理由是「POSIX
on-demand 模式 CLI 一定算得出同一個 `SOCKET_PATH` 預設值」）。當部署 wrapper 以
`SERIALWRAP_STATE_DIR` 之類的環境變數把 socket 搬離 XDG 預設路徑時，這個假設不成立：
任何不經過該 wrapper 的 client 永遠解析不到 daemon 實際綁定的路徑，只會拿到
`SOCKET_ERROR`，且沒有任何診斷指出真正原因；若該 client 進一步觸發 on-demand
`daemon start`，還可能在 XDG 預設路徑另外 spawn 出第二個 daemon（two-reader）。

**修法**（三個獨立防線）：

1. **無條件寫入**：RPC server 啟動成功後，daemon 一律把有效 endpoint 寫回設定
   （`daemon_main.rs` 的 `write_endpoint`），POSIX／Windows 行為對稱。
2. **doctor `endpoint_reachable` 檢查**（`crates/sw-cli/src/doctor_cmd.rs`，非 advisory）：
   - 以與 CLI 相同的解析（`endpoint_resolve::resolve_endpoint_info`，視為未帶
     `--endpoint`/`--socket`）得出本 client 會連上的 endpoint 與其來源（`config.yaml` 或平台預設）。
   - 掃 `/proc` 找執行中的 `serialwrapd` 行程（沿用 `detect_multi_open`）。
   - 判定：無 daemon 行程 → `ok=True`（on-demand 模式正常，不掛入
     `DOCTOR_ADVISORY_CHECKS` 是因為「有行程但連不上」這個真正異常必須拉低整體 `ok`，
     而非被 advisory 吞掉）；有行程且本 client 解析到的 endpoint 連不上 → `ok=False`，
     `detail` 同時列出本 client 解析到的路徑（含來源）與實際執行中 daemon 綁定的路徑。
3. **`daemon start` on-demand spawn 防線**（`crates/sw-cli/src/commands/daemon_cmd.rs`）：
   先探測解析到的 endpoint 是否已有健康 daemon（冪等），spawn 之前再以
   `find_conflicting_daemon` 檢查——ground-truth 直接掃 `/proc`
   （不依賴 `config.yaml`，因為後者正是本 issue 想修的東西，暫時失準時不能拿來當唯一防線）：
   若找到「行程存在且其 `--socket` 與本次 spawn 目標 `sock` 不同」的 `serialwrapd`，回傳
   `error_code=DAEMON_ALREADY_RUNNING_ELSEWHERE`（訊息帶出兩個路徑與修復提示），
   `rc=2`、不 spawn。新增 CLI flag `--force-spawn` 可跳過此防線；與目標 `sock` 相同的既有
   daemon 不算衝突（既有冪等探測已經處理）。
   同一個 socket 的舊 daemon 正在結束（行程還在、尚未釋放單一執行個體鎖，例如剛執行完
   `daemon stop`）時，啟動前先等它結束再啟動（POSIX 最多 3 秒、Windows 最多 5 秒；等待期間
   `health.ping` 回 ok 則視為 already_running）；等到上限仍在就照舊啟動、不拒絕，由 daemon
   的單一執行個體鎖決定（Rust 1.0.0 之後的版本，BC-68，issue 505）。

**已知邊界**：`--force-spawn` 是使用者顯式的逃生門，不做進一步限制；`find_conflicting_daemon`
在找到第一個 socket 不同的行程即回傳，多個既有 daemon 並存時只回報其中一個（診斷已足夠指向
「有衝突」，逐一列舉留給 `serialwrap daemon status` 的 `multi_open_detail`）。

### 8.6 human console 就緒檢查組（#149）

`serialwrap doctor`（Linux）於 `dialout` 之後、`systemd` 之前新增三項只查 PATH 的
檢查（advisory，缺席不拉低整體 `ok`，與 `devices`／`systemd` 同哲學）：

- `serialwrap_minicom_on_path`：broker minicom wrapper 本體（`serialwrap setup` 物化到
  `~/.local/bin/serialwrap-minicom`）是否在 PATH。
- `jq_on_path`：`serialwrap-minicom`（由 `minicom_router.sh` 物化而來）解析 `session
  list` JSON 所需。
- `minicom_on_path`：wrapper 實際呼叫的 `minicom` 二進位是否在 PATH。

`serialwrap setup` 完成時的輸出另加 `console_hint` 一行，主動提示 human console 一律
經 `serialwrap-minicom COMx`，勿直接對 tty 開裸 `minicom -D /dev/ttyUSBx`（會與 daemon
搶 tty，two-reader）。

### 8.7 STALL 通知與明確 USB 重置（SC-43，issue 233）

> 程式碼指紋原本也編為 8.7，現為 [§8.8](#88-程式碼指紋與升級後-daemon-換新碼build-fingerprint)。

Rust 0.5.3 新增 `session_event` 規則種類，第一版只支援精確名稱 `transport_stall` 與 `transport_recovered`。前者沿用既有 `TRANSPORT_STALL` 判定、WARNING 與 WAL META；後者在再次收到非空 RX 時發出，代表傳輸恢復，並不保證登入已達 READY。RX 文字即使恰好包含事件名稱也不觸發這類規則。

規則仍使用 schema version 1、既有 owner／name／selectors／handler 欄位及同一個 matcher、dispatcher、handler timeout、cooldown、max_fires、COM enable／disable 機制，不新增執行緒。`pattern.kind` 必須是 `event`，`pattern.value` 為上述兩個名稱之一，不接受 flags；scope 只接受 `spontaneous`。例如將以下 JSON 存成規則檔，並以 `serialwrap event add --file rule.json` 註冊（handler 路徑由操作者提供）：

```json
{
  "schema_version": 1,
  "owner": "operator",
  "name": "stall-notice",
  "kind": "session_event",
  "selectors": ["COM0"],
  "pattern": {"kind": "event", "value": "transport_stall"},
  "scope": "spontaneous",
  "handler": {"exec": ["/usr/local/bin/notify-stall"]}
}
```

同一次 STALL 只入列一次，三次重探、last_error 重寫、actor 重連或 daemon 重啟不重複。edge 狀態存於 events runtime 目錄的 `transport-stalls.json`，由 PAL 原子更新；收到 RX 的離開事件才清除。通知交付與 WARNING 各自去重：首次保存失敗時，actor 保留待送事件，由既有 tick 重試，成功確認後才移出待送佇列；恢復事件保持在先前 STALL 之後，不新增執行緒。停用期間也更新 edge，不補發停用期間的通知；佇列上限與 handler 停用、逾時語意沿用既有 Event Engine。`event list`／`event.rule_list` 保留新種類與格式；`serialwrap event test --selector COM0 --event transport_stall`／`event.test` 只預覽事件名稱及 selector 符合的規則 ID，不執行 handler、不更新計數與 edge，也不模擬 cooldown／profile gate。0.5.2 的 schema 不認識 `session_event`：`event add` 回 `INVALID_RULE_SCHEMA`，載入／reload 時跳過該檔並記錄規則錯誤，舊種類照常載入。

`serialwrap device usb-reset --selector <COM> [--force]` 是 CLI 本程序的明確重置入口。daemon 只通知；`device.usb_reset` RPC、manager／actor 重置預約及 attach USB 身分記錄均已移除。CLI 以既有 `session.list`、`session.get_state` 取得 session 裝置與狀態，以 `health.status` 取得 daemon PID，PAL 負責所有 sysfs 與 `/proc` 存取。CLI 不接受 busid 或 sysfs 路徑參數，不從 selector 猜裝置。只接受本機 Unix socket，PAL 核對核心提供的對端 PID 與 health PID 相同，且 PID／mount／user namespace 與 root／dev／sys 掛載身分一致；TCP（含 loopback、bench 轉送）與無法驗證者回 `USB_RESET_UNAVAILABLE`，即使 force 也零寫入，提示在 daemon 主機以本機 socket 執行。首次檢查與寫入前均另核對 `/proc/<pid>/exe` 檔名去掉 ` (deleted)` 字尾後恰為 `serialwrapd`，讀不到也拒絕且 force 不可略過；TCP 在查詢本機 USB 前即拒絕，fd 掃描權限不足回完整 sudo 命令且零寫入，輪詢讀取失敗不算裝置消失。

Linux PAL 從當下 by-id 連結解析 tty，再由嚴格 sysfs 拓樸取得最近 USB busid、列舉身分與同裝置的全部序列埠，核對 USB bus 連結。非 Linux、非 USB、by-id 不在、sysfs 不可讀或無法完整取得持有者資訊，皆明確失敗、非零結束。預檢與寫入由同一程序完成、不快取或跨程序傳遞；開啟既有 authorized（不建立、不截斷）後，寫入前最後再核對 by-id → tty → busid 與列舉身分；authorized inode 被替換亦拒絕。`--force` 不略過身分核對。session 回報 attached tty 時，首次檢查與最後寫入前均以 inode／裝置號確認它與 by-id 指向同一裝置；矛盾或不可讀一律拒絕。

下列任一成立時回 `USB_RESET_BUSY` 或 `USB_RESET_SHARED`、零寫入，除非操作者明確帶 `--force`：READY／FLASHING、有前景／背景命令、有 lease、human 正在使用主控 console、同一 USB 裝置有其他序列埠（含未綁定埠）、tty 被 daemon 以外的行程開啟。holder 沿用 PAL 的 `same_tty` 以 inode／實體字元裝置號比對，不以路徑文字判斷，且 devpts 不只憑裝置號認定相同。以當次狀態與當次 `/proc` 掃描判斷，不沿用 actor 的 holder 快照；主控 console 路徑也掃持有者，無人開啟的 internal primary 不算使用中。`affected_ports` 列出各埠及對應 session，重置會影響整個 USB 裝置，不只 selector 指定的埠。

權限不足回專用 `USB_RESET_PERMISSION_DENIED`、結束碼 1、零寫入，提示完整的 `sudo <目前 CLI 絕對路徑> --socket <目前使用 endpoint> device usb-reset --selector <COM>`；只有原命令帶 `--force` 才附上。不能確認 CLI 絕對路徑就明確失敗。命令不自動提權、不印直接寫 sysfs 的命令；使用者執行 sudo 時重新做全部檢查。

寫入 authorized 0 再 1 後，最多等待 15 秒讓同一 by-id 重新出現；必須看到消失後出現或列舉身分改變，原本仍在的連結不算完成。再讀 session 狀態並回報 `reenumerated`、`session_state`、`last_error`；只有重新列舉完成、session 身分未變且 `TRANSPORT_STALL` 已清除才回 `ok:true,recovered:true`。否則回 `USB_RESET_NOT_RECOVERED`、非零結束與「已重置，session 尚未恢復」，附明確檢查／recover 下一步。不主動 release 或 attach、不重試重置；切換失敗回 `USB_RESET_FAILED`，可能已有部分寫入，不能宣稱恢復。

每筆通知於 actor 首次排入時固定啟停決定，包含排在未保存 STALL 後方的恢復事件；持久化失敗後的重試沿用該決定，之後啟停不補發或漏發。observer 的交付回條走 actor 既有立即回饋佇列，不阻塞送回自己的信箱。`timeout_ms`、`cooldown_ms` 接受既有 `rule_set` 的整數轉換（含數字字串），由同一組案例核對 schema 與實作。`device`、`event` 群組 help 使用相同 Python 產生器的 `contracts/cli_help/rust_only`，Python 0.4.x golden 不變。

實體 USB reset、真實拔插／重新列舉、sudo 權限差異與 Windows 實機驗收尚未執行。本輪僅有暫存 sysfs／proc 與假 RPC 測試。最後核對到寫入之間（毫秒級）換板的競態為已知限制；不宣稱原子地排除所有使用中狀態變化。

### 9.1 `session.self_test`

`session.self_test` 對指定 session 做唯讀 readiness 診斷，回傳裝置/bridge/target 的健康分類（如 `OK` / `DEVICE_MISSING` / `BRIDGE_DOWN` / `BOOTLOADER` / `ATTACHED_NOT_READY` / `TRANSPORT_STALL` 等），並隨回應帶上 lease/handoff context（如 `human_active`、`recovery_mode`、`command_capable`、RELEASED 可收回性）。

Rust 0.5.1 的 BC-21 另以目前 bridge 世代的非空原始 RX 與已確認 `Completed(n>0)` TX 建立條件式 `session.transport_health`。RX 靜默至少 60 秒與第一筆未獲 RX 的有效 TX 完成觀測至少 10 秒是兩個獨立條件；兩者同時成立才為 `stall_suspected`，TX 不必發生在 60 秒之後。只有安全、busy、quiet、passthrough、LOGIN_REQUIRED、REBOOTING、BOOTLOADER、RX_FLOOD 等較高優先分類均未成立時，self-test 才在不送 probe、不改 `last_error`／state 的情況下回 `TRANSPORT_STALL`／`check_host_transport`。`corroboration=not_collected` 表示僅疑似；RX 恢復、世代更換或離開監測狀態立即清除，重新進入後由新證據開始，Windows 提示不含 Linux sysfs 復原命令。無有效 TX 的長靜默僅加標記，不改分類。

Rust 0.5.3（BC-42）：self-test probe 的 execution marker 與 marker 之後的 prompt 兩段等待，在等待途中期限到時，先以當下 RX 視窗內容再判一次，命中即照常判定，沒有命中才回報逾時；回應已在期限前進入視窗、判斷執行緒還沒看到就到期時不再誤判逾時。開始時期限已過（`timeout_s` 為 0 或負值）照舊立即逾時；shutdown 取消優先。

> self_test 的完整輸出分類、欄位定義、判斷順序、collaborative monitoring（預設 `strict_human_lock=false` 與 probe 期間 suspend/resume）、`BOOTLOADER`/`command_capable`/RELEASED handoff 等逐項行為，canonical 規格見 [`openspec/specs/session-selftest/spec.md`](../openspec/specs/session-selftest/spec.md)（#51 / #54 / #55）。本概覽不再追蹤這些細節。

### 9.2 `session.recover`

若 session 狀態為 `ATTACHED` 且 bridge 仍在：

- 直接對現有 bridge 做 re-probe
- 成功則回到 `READY`
- 失敗則保留 `ATTACHED`，並把失敗原因留在 `last_error`

若 session 狀態為 `READY` 且 bridge 仍有可用：

1. 送 `Ctrl-C`
2. 等 prompt
3. 失敗則送 `Ctrl-D`
4. 再失敗則把 session 降級成 `ATTACHED`

Rust 0.5.3（BC-41，issue 353 第 1 項）：READY recover 進行中（送出第一個救援鍵到回報結束），自動重探不起跑：不送換行、不清 RX 視窗、不推進退避期限與次數。recover 結束後，下一個 tick 照原本的條件重新評估（例如 `boot_done_regex` 命中留下的 READY 再確認照常起跑）。

若 session 已無 bridge 但裝置還在：

- 直接走 reattach
- attach 流程只做被動 prompt probe，不自動 login

### 9.3 U-Boot autoboot 保護（boot quiet window，#130）

DUT 重開機時，U-Boot autoboot 倒數窗（`Hit any key to stop autoboot`）收到任何 byte 即中斷開機、卡在 bootloader prompt。daemon 以 **boot quiet window** 防止自動 probe 落入此視窗：

**觸發（arm）**：

1. `_handle_reboot_command` 收到 reboot 類指令**當下**（送出命令前）即設定，不等 banner。命令文字認不出的串接命令可用 `--expect-reboot` 明示走此路徑（§6.6）。
2. RX 路徑（`_on_bridge_rx`）偵測到 boot banner——以 `BOOT_BANNER_PATTERNS`（`U-Boot`、`Hit any key to stop autoboot`；大小寫敏感 substring）比對 rolling tail（`BOOT_BANNER_TAIL_CHARS=256` 字元，跨 chunk 邊界）。倒數每 tick 會延長視窗。此路徑涵蓋 DUT 自行重開／斷電重開。

**效果**：視窗內（`BOOT_QUIET_WINDOW_S=180s`）gate 所有 `source=system` 的自動 probe TX——這裡的「自動」指呼叫端不需人為觸發 UART 寫入本身，**手動觸發的 RPC（`session attach`／`session recover`）一樣受 gate**，因為它們最終都會走到下列同一批共用 probe/按鍵函式（#130 review 收斂前，這幾條路徑各自遺漏過 gate，現已逐一補上）：

- reboot recovery 迴圈（`_spawn_reboot_recovery`）：純被動等 RX；deadline 延伸至「視窗結束 + 一輪 `hard_timeout_s`」，上限為「一個完整視窗 + 一輪 probe 預算」（防 boot-loop 板反覆吐 banner 使執行緒無限延命）。
- readiness reprobe（`_prepare_reprobe_locked` 與 worker 寫入前的最終驗證 `_reprobe_target_still_valid_locked`）：不 fire、不累加 attempts、不排 backoff。（#162：兩函式另放行「READY＋`ready_reconfirm_pending` 且 quiet 已結束」的**確認 probe**——沿用既有 RX-idle／backoff／human-active／single-flight 守衛，見下方 #162 段。非同步 reboot 後另受「開機證據等待」約束：banner 出現（或寬限過期）前同樣不 fire、不累加 attempts、不排 backoff，見下方「#162 非同步 reboot 的開機證據等待」段。Rust 0.5.2 起，log 不停時另有不等 RX 靜默的有界重探，同樣受本視窗 gate，見 §13.3 的 BC-33。）
- attach probe（`_probe_existing_bridge`）：`session attach`（`attach_session` 的 ATTACHED 分支、無 human lease 時）與 `session recover`（`recover_session` 的 ATTACHED 分支重探）共用同一個 probe 入口，於此單點 gate 同時涵蓋兩條呼叫路徑；掛 bridge 純收 RX，以 `PROMPT_UNAVAILABLE` 停在 `ATTACHED`。
- 初次 attach（`_attach_by_id`）：掛 bridge 純收 RX，以 `PROMPT_UNAVAILABLE` 停在 `ATTACHED`，視窗解除後由 reprobe／recovery 接手（涵蓋 reboot 期間序列裝置 re-enumerate 的 re-attach）。
- 命令逾時後的強制按鍵迴圈（`_recover_after_failure` 的 CTRL_C/CTRL_D）：跳過強制按鍵，直接落到既有 timeout 收尾（session 轉 `ATTACHED`）——這是最容易觸發的路徑，agent 正常送命令途中 target 自發重開機、逾時即進入本函式。
- `session self-test`（`_self_test_impl` 的 READY 分支 nonce probe）：回報 `classification: "AUTOBOOT_QUIET"`，不送 probe（非同步 reboot 後的開機證據等待期間亦同）。

**解除（clear）**：RX 匹配該 session 的 `login_regex` / `prompt_regex`，或 profile 選配的 `boot_done_regex`（開機完成訊號，例：askconsole 的「`Please press Enter to activate this console`」）即刻解除並恢復探測；否則過期自動解除。例外：若命中的尾行本身就是該 session `bootloader_prompts` 名單中的一員（如 U-Boot 自己的 `=> `），視為仍在 bootloader、非開機完成，本輪不解除——寬鬆撰寫的 `prompt_regex`（如 brcm-template `(?m)[>#]\s*$`）會誤配 bootloader 自身 prompt，若不先排除會在板子正卡 bootloader 的最危險時刻誤解除（`_update_boot_quiet_locked` 於解除前先呼叫 `_matches_any_bootloader_prompt`）。（#162：解除／過期只結束 **TX 靜默**維度；agent 顯式命令 gate 的解除另綁 READY 再確認，見下方 #162 段。）

**不 gate**：human console bytes、interactive lease TX。與 #114「刻意進 bootloader」相容——human/lease 送鍵永遠放行。

**agent 顯式命令的過渡態 gate（#139 雙層 gate；#162 清空判定改綁 READY 再確認）**：`boot_quiet_until` 仍**不**降級 `session.state`，但 agent 顯式命令（`command.submit`／`file.push`／`file.pull`）在「quiet 已 arm 且 session 尚未重新確認 `READY`」的過渡態（自發重開機、state 名義上停 `READY`）被 **`AUTOBOOT_QUIET`**（可重試）拒絕——雙層 gate：(1) submit-time（`service._resolve_session_id`，判「quiet 剩餘 or `ready_reconfirm_pending`」；quiet 進行中 `retry_after_s`＝剩餘秒數、pending-only 固定 `READY_RECONFIRM_RETRY_S=5.0`；拒絕回應附 session dict、不產生 cmd_id）；(2) execute-time（`execute_command`／`file_push`／`file_pull` 的 locked 開頭改判統一入口 `agent_gate_active()`＝`boot_quiet_active() or ready_reconfirm_pending`，堵「submit 通過後 banner 才到、命令已在 arbiter queue」的競態，arbiter 把 error_code 寫回命令記錄、`cmd status` 可觀測）。兩層皆零 UART 副作用、命令可於 READY 再確認後重送。

**#162 清空判定＝READY 再確認（nonce probe），probe 同時消耗 askconsole 啟用 banner**：`arm_boot_quiet()` 同步置 transient 欄位 `ready_reconfirm_pending=True`；quiet 過期或 RX prompt 解除都**不**清它，僅各 READY 確認點呼叫 `confirm_ready()`（＝`clear_boot_quiet()`＋清 pending）解除——確認點＝`_probe_existing_bridge` ok／`_attach_by_id` 兩路徑 READY 落定／`_spawn_reboot_recovery` ok／`_handle_reboot_command` 的 2s prompt-return／`_self_test_impl` READY nonce 成功。根因：prpl/OpenWrt askconsole 停在「`Please press Enter to activate this console`」，既不匹配 `login_regex` 也不匹配 `prompt_regex` → quiet 只能靠 180s 過期清空；舊行為過期即放行，第一個 agent 命令的 `\n` 觸發 askconsole 啟用、命令文字被 askfirst 吞掉、stdout 吃到啟用 banner（marker 遺失、status=done 假成功）。現由 reprobe 引擎在 quiet 結束、RX 靜默（`REPROBE_RX_IDLE_S`）後放行「READY＋pending」的確認 probe（`\n`＋nonce **順帶消耗啟用 banner**），成功即 `confirm_ready()`；失敗則誠實降 `ATTACHED` 走既有 reprobe 流程。quiet 早退分支（`_probe_existing_bridge`）對 `state==READY` 不覆寫 `last_error=PROMPT_UNAVAILABLE`（名義 READY 的 last_error 恆 `null`）。刻意進 bootloader 請走 `interactive-open --allow-attached`（#114，不受 gate）。

**觀測**：session 公開欄位 `boot_quiet_remaining_s`（剩餘秒數；`null`＝未啟用/已解除）、`ready_reconfirm_pending`（#162；`true`＝agent gate 因待 READY 再確認而持續）、`ready_reconfirm_remaining_s`（#162 有界化；pending 距 deadline 的剩餘秒數，非 pending 時 `null`）、`ready_reconfirm_failed`（#162 有界化；`true`＝已落 `READY_UNCONFIRMED` 終態）。

**#162 有界化與失敗終態（回歸修）**：`ready_reconfirm_pending` 必須有界——初版只有一個 clearer（`confirm_ready()`，且要求對 UART probe 成功），只要確認 probe 的任一守衛長期不成立（`reprobe_exhausted` latch 僅於 READY **轉移**點解開，而「已經是 READY」的 session 不會再轉移；RX 洪水下 `_rx_idle_enough` 永不成立；human console 持續活躍；RX 週期性出現字面 `U-Boot` 重臂 quiet），pending 就永久 `true`，`AUTOBOOT_QUIET`（可重試）遂成為**永遠不可能成功的可重試錯誤**。修法：`arm_boot_quiet()` 於 pending 由 `false` 翻 `true` 的**那一刻**起算 `READY_RECONFIRM_MAX_S`（300s＝180s quiet＋120s）deadline 與 `READY_RECONFIRM_MAX_ATTEMPTS`（5）次數上限，**重臂不延長 deadline**；新增 pending 的第二個也是最後一個 clearer `expire_ready_reconfirm(now, *, force=False)`，逾越即置 `ready_reconfirm_failed=True`。終態後四個 gate（`execute_command`／`file_push`／`file_pull`／`service._resolve_session_id`）改回**不可重試**的 `READY_UNCONFIRMED`（不帶 `retry_after_s`、帶 `recommended_action="self_test"`）。`_prepare_reprobe_locked` 的 `reprobe_exhausted` 早退在 READY 再確認分支不再靜默凍結 gate，改為 `force` 落終態。

**#162 autoboot 保護補強（回歸修，實機事故 2026-07-31）**：(1) `_recover_after_failure` 的 CTRL_C/CTRL_D gate 改為**逐 byte 重驗**——兩次寫入間隔 `min(timeout_s, 2.0)`，恰好落在 U-Boot autoboot 3s 倒數窗內，只在迴圈外評估一次會讓 CTRL-D 在 quiet armed 之後仍寫出（WAL 物證：`\x03`@23:39:11.414 → banner arm@23:39:11.948 → `\x04`@23:39:13.424 → `=> `）；(2) `_update_boot_quiet_locked` 的 banner 比對窗改為「舊 tail 尾段＋**整個** chunk」，只有保存才截 `BOOT_BANNER_TAIL_CHARS`——舊式 `(tail+chunk)[-256:]` 會截掉大 chunk 的**開頭**，實機兩個含 `U-Boot` 的 banner chunk（345/354 字元）都因此漏判；(3) `_handle_reboot_command` 的 2s prompt-return **移出** READY 確認點清單、改回只 `clear_boot_quiet()`——prpl/OpenWrt 的 `reboot` 非同步、shell 於 11ms 內重印 prompt 但板子確實在重開，該回顯不是 READY 實證。

**#162 非同步 reboot 的開機證據等待（stale-READY 修正）**：`_handle_reboot_command` 在 2s 內 prompt 回來（prpl/OpenWrt 非同步 reboot）時只 `clear_boot_quiet()`、保留 `ready_reconfirm_pending`，但這只擋住「板子還沒重開就放行」的一半：quiet 一清，readiness reprobe 在 RX 閒置 `REPROBE_RX_IDLE_S`（3s）後就送 `\n`＋`echo __READY__<nonce>`，此時板子**還沒真正開始關機**，舊 shell 照常回應 nonce，`confirm_ready()` 清掉 pending → session 變 stale-READY，agent 命令通過 gate、落進關機中的系統（讀到舊 boot_id 或被重開打斷），之後 banner 才重臂 quiet。實機（IB8，prplOS／BusyBox，WAL 8 次單獨 `reboot`）：nonce 在 reboot 後 +3.1～+6.3s 被舊 shell 應答，`SMCOS: rebooting` 在 +8.9～+17.8s，`U-Boot` banner 在 +16.9～+25.9s（`Hit any key` +20.7～+29.7s）。修法：判定為非同步 reboot 的那一刻（`SessionRuntime.begin_boot_evidence_wait()`，寬限 `BOOT_EVIDENCE_GRACE_S=60s`）起，**確認 probe 不送、READY 不確認**，直到 (a) RX 出現 boot banner（`_update_boot_quiet_locked` 偵測到 `BOOT_BANNER_PATTERNS` → `note_boot_evidence()`，開機證據只認既有 banner 判定、不寫死平台字串），或 (b) 寬限過期——超過寬限仍沒看到 banner 視為板子其實沒重開（或開機不印 banner），照常確認，不卡死。等待期間 agent 顯式命令維持可重試的 `AUTOBOOT_QUIET`（pending 撐住 gate，`retry_after_s` 為固定 `READY_RECONFIRM_RETRY_S`）；擋的是確認 probe 的送出，涵蓋共用入口：`_prepare_reprobe_locked`／`_reprobe_target_still_valid_locked`（不累加 attempts、不排 backoff）、`_probe_existing_bridge`（attach／recover／reprobe 共用）、`_self_test_impl` READY 分支（回 `classification: "AUTOBOOT_QUIET"`）。寬限自 prompt 回來那一刻起算，所以串接命令（`--expect-reboot` 的 `A && reboot`）的 A 執行時間不計入；判斷掛在 `_handle_reboot_command` 而非命令文字，`_is_reboot_command` 猜到的單獨 reboot 與明示的串接 reboot 走同一條路。有界性不變：寬限不延長 `ready_reconfirm_deadline`（`READY_RECONFIRM_MAX_S=300s` 仍自 arm 起算），pending 逾時／逾次照樣落 `READY_UNCONFIRMED`，並同步清除證據等待，讓 operator 的 `session self-test` 不被擋；下一次 reboot 命令、`confirm_ready()`、bridge detach 也都會清除它。不受影響的路徑：自發重開機（daemon 沒送 reboot，從不起等待）、2s 內沒 prompt 的 recovery 分支與 human 來源（不起等待）、非 reboot 命令。代價：2s 內 prompt 回來但其實沒重開的命令（例如 reboot 被拒）最多多等 `BOOT_EVIDENCE_GRACE_S` 才恢復 agent 命令。觀測：session 公開欄位 `boot_evidence_wait_remaining_s`（剩餘寬限秒數；`null`＝未等待／已見 banner／已過期）。數值依據：寬限 60s ≈ 最慢觀測 banner（25.9s）的 2.3 倍，且小於 `READY_RECONFIRM_MAX_S`。`console_unlock_env` profile 的 quiet 本來就不擋 probe，但舊 root shell 的 nonce 應答同樣不是實證，故一體適用本等待。

**#162 bootloader 卡死的可診斷終態**：readiness probe 失敗且 RX tail 尾行命中 bootloader prompt 時，`_finish_probe_reprobe` 落`last_error=BOOTLOADER_STUCK`（附 `last_error_detail=matched_prompt=<pattern>`）＋`reprobe_exhausted=True`＋`expire_ready_reconfirm(force=True)`，取代舊版「第 10 次靜默 exhausted、state/last_error 不變、不發事件」；`self_test`／`recover_session` 據此回 `classification="BOOTLOADER"` ＋ `recommended_action="recover_interactive"`。比對樣式優先 `profile.bootloader_prompts`，缺配置時退回 `UBOOT_FALLBACK_PROMPTS`（`^=> $`／`^U-Boot> $`／`^CFE> $`），使線上 profile 漂移下偵測仍成立；漂移由 `serialwrap doctor` 的 advisory 檢查 `profile_bootloader_prompts` 指出。READY 再確認 probe 於寫 bytes 前亦先驗 bootloader 證據，命中即不送、直接落終態。

**BC-55（issue 468，Rust 1.0.0 之後的版本）命令在途時板子重開**：agent 的 `line`／`background`（未指定 `completion_regex`）或 reboot 命令送出之後收到開機 banner，而且 RX 顯示板子已開完機（停在登入提示，或最後出現的是 `boot_done_regex` 而不是提示符），READY 再確認又只被這筆命令擋住時，中止該命令（`COMMAND_ABORTED_IN_FLIGHT`；reboot 命令為 `EXPECT_REBOOT`），不送救援鍵，接著照原本的條件送確認探測。之前要等命令逾時、救援送出 Ctrl-C 之後才恢復。中止與逾時救援由 session actor 決定，先到先贏。排隊的命令以 `FLUSHED_BY_RECOVERY` 結束；命令期間暫存的人工按鍵等這次探測結束才送出。其他情況照舊：命令在途不送探測。完整規則與代價見 [`docs/command-completion.md`](./command-completion.md)。

**BC-57（issue 483，Rust 1.0.0 之後的版本）還沒按 Enter 的字，60 秒內不送確認用的 Enter**：daemon 為確認 READY 會送空 Enter，板子輸入列上若留著半行就會被執行。以前只有持有 human lease 的 console 受保護；com0com、失去 lease 的 console、已離線的 console 與 `interactive-send` 都不在內，板子安靜 3 秒就送。現在 daemon 記住每條連線「UART 上最後一行是否還沒結束」與最後一次送出的時刻：

- **算什麼**：console 直接輸入、暫存後補送、`interactive-send`（human 與 agent lease）送出的位元組，不看 lease，也不看打字的人還在不在。時刻從位元組實際寫到 UART 起算；寫入結果不明時算未結束。行編輯器送出的是整行，不會留下半行。
- **何時算結束**：CR、LF、Ctrl-U 或 Ctrl-C 之後沒有其他位元組。Ctrl-D、Tab、倒退鍵與方向鍵都算未結束（用倒退鍵刪光也一樣，daemon 不解讀板子的行編輯）。daemon 自己送出的 Enter、Ctrl-C 與命令換行也會結束這一行。
- **延後多久**：最後一次送出後 60 秒，到期照舊送出，否則 session 可能永遠確認不了 READY。持有 human lease 者 60 秒內一律延後（不論有沒有按 Enter），照舊；沒有 lease 的人按了 Enter 就不延後。READY 再確認的整體期限不延長：一直打字、從不按 Enter，期限到仍以 `READY_UNCONFIRMED` 失敗。
- **適用**：READY 再確認、`ATTACHED` 自動重探（含 BC-33），以及 reboot 恢復（`RECOVERING`）。reboot 恢復的期限跟著順延，最晚到總時限（180 秒加一輪 `hard_timeout_s`）前一次完整嘗試為止；它只看未結束的行，不看「有 lease 就延後」。還在寫入或排隊的 human 輸入先送完才起跑探測；期限照算，輸入一直寫不出去時仍在總時限結束。
- **不適用**：首次登入、手動 `session attach`／`session recover`、self-test、agent 命令與逾時救援鍵。agent 命令與 self-test 照舊由人機仲裁閘門（BC-27）判斷，那裡的規則不變。
- **歸零**：換連線、detach、release、flash、停止、開機 banner、`session recover` 與 READY 確認成功。
- **boot_interrupt lease（BC-38）**：沒攔到 autoboot 就關閉 lease 時，送過的按鍵同樣算未結束，READY 確認會等到最後一次按鍵後 60 秒。用 Enter 當中斷鍵，或關閉前補一個 Ctrl-U（`--data $'\x15'`），就不必等。

**BC-37（issue 326，Rust 0.5.3 起）bootloader 尾行不確認 READY**：「bootloader 尾行」＝目前 RX 視窗（尾段 512 字元，經 `clean_text`）最後一個非空行符合該 profile 的 `bootloader_prompts`，未設定時用 `UBOOT_FALLBACK_PROMPTS`；視窗以還沒換行、沒有結尾空白的半行結尾時（`=>` 已到、空白還沒到），另以補上一個空白的行比對。判斷只有一個函式（`quiet_gate::bootloader_tail`），登入狀態機各步、動態偵測、自動重探、READY 再確認、recover 與 self-test 的分類共用。U1：probe、login／password 等待、密碼後與無密碼時的 prompt、post_login_cmd 後的 prompt、READY 的 nonce 與 prompt 各步命中時，尾行是 bootloader 尾行就不採用，立即收斂為 `ATTACHED`、`last_error=BOOTLOADER_STUCK`、`last_error_detail=matched_prompt=<pattern>`，不等滿逾時；prompt／登入類逾時與 `LOGIN_REQUIRED` 結束時尾行是 bootloader 尾行也改為 `BOOTLOADER_STUCK`。U2：第一個 probe 不論是否命中，尾行是 bootloader 尾行就不再送帳號、`post_login_cmd` 與 ready probe；每個登入步驟（含密碼）送出前也再看一次尾行。U3：bootloader 自己的 `echo` 印出 nonce 完整行仍依 U1。U4：`detect_template` 時尾行是任一候選 template 的 bootloader 尾行，不選 template、不寫 sticky，fallback 的 passthrough session 記 `last_error=BOOTLOADER_STUCK`（之後照 passthrough 原規則 30 秒無 RX 升 READY 並清除）。U5：首次 attach、`session recover`、自動重探、READY 再確認（quiet 期滿後的確認點，以及以期限或次數結束時；後者在每個 tick 依狀態判斷，期限先由 submit 的 gate 判定也一樣，零 TX）與 reboot 恢復都走同一出口：`ATTACHED`、`BOOTLOADER_STUCK`、`reprobe_exhausted=true`、不排下一次重探、READY 再確認以失敗結束；probe 被 quiet 撤銷（SC-30；例如 `U-Boot> ` 的回應本身含開機 banner 字樣 `U-Boot`）而尾行是 bootloader 尾行時，首次 attach、`session recover` 與 reboot 恢復同樣走這個出口，不記 `PROMPT_UNAVAILABLE`。U6：shell 輸出中間出現 `=> `、尾行是正常 prompt，照舊 READY。U7（改版 L1～L10，取代第一版「收到開機 banner 或像 prompt 的尾行即重新開始確認」）：L1 任何入口收斂為 `BOOTLOADER_STUCK` 時鎖定本連線（bridge epoch，`SessionCore` 的 `BootloaderLock`，由 `converge_bootloader_stuck` 建立）。L2 鎖定期間 daemon 不主動送出任何位元組——自動重探（含 log 不停時的重探路徑）、READY 再確認、quiet 期滿後的動作、post_login 與 ready probe 都不送——`last_error` 一直是 `BOOTLOADER_STUCK`。L3 只有「已離開 bootloader」的正面證據解除鎖定（判斷集中在純函式 `quiet_gate::bootloader_exit_evidence`）：(a) 行首（可先有 kernel 時間戳）的 `Starting kernel`、`Linux version` 接數字、`Booting Linux on`，或整行以 kernel 時間戳 `[ 秒.六位小數]` 開頭；(b) 尾行符合 `login_regex` 或 `boot_done_regex`；(c) 尾行符合 `prompt_regex` 且含 `名稱@名稱`；(a)(b)(c) 都要求尾行不是 bootloader 尾行，也不是 bootloader prompt 之後的命令回顯（行首到某個空白為止的前綴符合 `bootloader_prompts`）——尾行如此表示板子此刻仍在 bootloader，同一段文字裡較早的 kernel 訊息（U-Boot 的 `echo` 印出的、開到一半又重開機的）不採用，等同解除後在同一塊 RX 內立即再鎖定，但 `last_error` 不在兩個值之間來回。U-Boot／CFE 的 banner、autoboot 倒數、prompt 重畫、bootloader 命令的回顯、輸出與進度（如 tftp 的 `Loading: ###`、`printenv` 中的 `bootcmd=…; echo Starting kernel`），以及只以 `#`、`$`、`>` 結尾而沒有 `名稱@名稱` 的尾行都不是證據。解除後改為 `PROMPT_UNAVAILABLE`、重置重探次數並重新開始確認，板子已在 shell 時自動回到 READY。解除判斷只在鎖定期間、`ATTACHED` 時計算：自鎖定當下的最後一行起，之後每塊 RX 從上一塊處理完時的最後一行開頭重新判斷（`RxShared::text_since_last_line`），一行被切成多塊 RX 時以累積的文字判斷，鎖定之前的歷史行不參與。L4 `ATTACHED`、`last_error` 可自動重探（含剛解除者、也含從未鎖定者）、沒有登入在途、沒有停止待決時，任何一塊 RX（含單獨清理後為空的一塊，例如 U-Boot 的退格回顯 `\x08 \x08`）處理完尾行是 bootloader 尾行即收斂並鎖定，不先送空行；自動重探送出第一個 TX 之前以同一個 `bootloader_tail` 再看一次。L5 鎖定中的 `session recover`（不帶 `--force`）與 `session attach`：尾行不像 prompt（`quiet_gate::prompt_like_tail` 為假：不符 `prompt_regex`／`login_regex`／`boot_done_regex`，或是 bootloader 尾行、命令回顯）→ 回 `BOOTLOADER_STUCK`、零 TX；尾行像 prompt → 照常確認，沒有到 READY 時維持 `BOOTLOADER_STUCK` 與鎖定；`self-test` 在 `ATTACHED` 只分類、不送出；`recover --force` 不變。L6 human 與 agent lease 的輸入照常送出，不解除鎖定。L7 鎖定不跨連線：重新開埠後的第一個 probe 仍送一個空行（已知限制）；沒有 kernel 訊息、沒有登入提示、prompt 只有 `# ` 的板子開機後停在 `BOOTLOADER_STUCK`，由 L5 手動確認。L8 shutdown 或有停止待決時不把撤銷的結果改判為 `BOOTLOADER_STUCK`，也不再鎖定。L9 出貨的可執行命令 profile 的 `bootloader_prompts` 至少含內建三式加各自原有的（`prpl-template` 補 `^CFE> $`、`brcm-template` 補 `^U-Boot> $`、`smart4R-profile` 補三式；`op3-template` 未設、用內建三式）；自訂 profile 照使用者寫的，不強制補。L10 SC-30 的例外見 `contracts/behavior_changes.yaml`。效能：未鎖定且 `READY`（或其他非 `ATTACHED` 狀態）時每塊 RX 不多做任何正規化或比對；鎖定中每塊 RX 多一次自上一行開頭起的清理與比對；`ATTACHED` 未鎖定而 `last_error` 可自動重探時每塊 RX 多一次 512 字元的尾行比對。U8：passthrough 不變；console unlock profile 另有 `CONSOLE_UNLOCK_BOOTLOADER`，不套用。因為 U7 改版的正面證據會解除鎖定，`BOOTLOADER_STUCK` 在契約中不再是終局錯誤（此值只出現在 `ATTACHED`，BC-45 O4 的 `DETACHED` 拔除規則看不到它，結果不變）。已知限制：清單由 profile 決定（自訂 profile 照使用者寫的，不自動補內建三式）；鎖定判斷讀的是處理該塊 RX 當下的視窗，負載高時 prompt 與第一個按鍵若都已進視窗（尾行已是 `=> n`），這一行不算 bootloader 尾行，未鎖定的 session 不會因此再鎖定，送出前的檢查也看不到（鎖定中的 session 不受影響）；自訂清單涵蓋 shell prompt 時正常 shell 也會判為 bootloader；非 passthrough 的 profile 若以 `=> `、`U-Boot> `、`CFE> ` 當命令 prompt 且未設 `bootloader_prompts`，內建清單會把它判為 bootloader 尾行，session 永遠停在 `ATTACHED`＋`BOOTLOADER_STUCK`；要操作 bootloader 請用 passthrough 的 `uboot-template`，或明確設定不含該 prompt 的 `bootloader_prompts`；fallback 再偵測（既有 session 重新 attach 前的再解析）看到 bootloader 尾行時同樣不選 template，但不改 `last_error`。沒有 bootloader 輸出時結果不變。

另 `prpl-template` 資產已定義 `bootloader_prompts`（`^=> $`、`^U-Boot> $`、`^CFE> $`），卡 bootloader 時 `interactive-open --allow-attached` 的 recovery lease 可匹配進入。#114 進一步讓同一 lease 可在 **autoboot 倒數當下**開啟（RX tail 命中 boot banner 而尚未停在 `bootloader_prompts` 時，`interactive-open --allow-attached` 授予 lease 並回 `boot_interrupt: true`）：lease TX 不受本節 quiet window gate（human/lease 送鍵永不 gate），agent 可於倒數窗連打按鍵刻意中斷 autoboot 停在 `=>`。見 §6.3 與 [`openspec/specs/session-interactive/spec.md`](../openspec/specs/session-interactive/spec.md)。

## 10. Logging 與輸出層

### 10.1 RAW WAL

檔案：

- `raw.wal.ndjson`

內容：

- `seq`
- `mono_ts_ns`
- `wall_ts`
- `com`
- `dir`
- `source`
- `cmd_id`
- `len`
- `crc32`
- `payload_b64`
- `loss_flag`
- `meta`

查詢（`log.tail_raw`、`log.tail_text`、`wal.range`）只讀現行 WAL 檔，輪替歸檔 `raw.wal.ndjson.<ts>` 不列入：

- latest 模式（`log.tail_*` 不帶 `from_seq` 或為 null）回最新 N 筆；範圍模式（帶 `from_seq`）回 seq 大於 `from_seq` 的記錄，`limit` 滿時 `truncated=true`。
- **範圍模式的輪替欄位（Rust 0.5.3 起，BC-36，issue 272）**：`log.tail_raw`／`log.tail_text` 的範圍模式回應在 `wal_file_exists` 之後多 `available_from_seq`（現行檔第一筆可見記錄的 seq，沒有記錄時為 null）與 `rotated_out`（`from_seq+1` 小於 `available_from_seq` 時為 true，表示 `from_seq` 之後有記錄已輪替到歸檔檔、本次結果不含，需要時直接讀歸檔檔），語意同 `wal.range`；兩欄與記錄取自同一份檔案快照。latest 模式不加這兩欄。Python 0.4.x 沒有這兩欄。
- **讀法（Rust 0.5.3 起，issue 272）**：latest 模式由檔尾往前分塊讀，湊滿 N 筆即停；範圍模式由寫入端維護的稀疏位移索引（上限 64 KiB）定位後循序讀；`available_from_seq` 只讀現行檔第一列驗證；daemon 啟動以固定緩衝串流掃描取 seq 範圍。查詢開始時取得一次檔案長度，之後（含退回整檔掃描）都以它為界，看不到開始之後追加的記錄；讀檔期間不持有 WAL 寫入鎖。對外結果與 0.5.2 相同（上述 BC-36 兩欄除外）。
- **外部改動（issue 272）**：WAL 是 daemon 專有、只往後加的檔案。範圍查詢採用索引時，由讀取端驗證檔案身分、長度、第一列、索引指到的那一列（列首、能解析、seq 相同）與記錄長度之前 64 bytes 的尾端；任何一項不符就放棄索引、從檔頭掃描，直到下一個新檔。寫入端另以每次寫入前既有的路徑 `stat` 比對長度，不符即放棄索引。因此外部刪除、改名、整檔替換、截斷，以及截斷後又長回（下列限制的情形除外），結果都與 0.5.2 相同。
  - **限制**：外部以同一個 inode 原地改寫中間的列，而長度、第一列、索引指到的列與尾端都不變時，不保證察覺，範圍查詢可能漏掉被改寫的列。外部截斷後長回到**恰好原長度**、第一列與索引指到的列也相同，且寫入端在下一次採用索引的範圍查詢之前又追加了記錄，同樣不保證察覺：記住的尾端已換成新追加的內容。寫入路徑不為此增加任何系統呼叫；需要確認時，直接讀 WAL 檔或重啟 daemon（啟動會重新掃描整檔）。

- **檔案權限（Rust 0.5.3 起，BC-49，issue 444）**：WAL 記錄收到與送出的位元組，可能含敏感內容（已辨識的密碼除外，見下），所以 `raw.wal.ndjson`、`raw.mirror.log` 與輪替後的新檔只有擁有者可讀寫：POSIX 為 `0600`（建檔時直接以 `0600` 建立，不受 umask 與目錄預設 ACL 影響，建檔與收緊之間沒有空窗）；Windows 為受保護的 DACL（建檔當下套用），只含目前使用者、`SYSTEM`、`Administrators`。**其他帳號不能再直接讀 WAL**，需要時請用 `serialwrap wal export`（由 daemon 代為讀取）。
  - **密碼怎麼記**：已辨識的密碼不寫內容，只寫一筆 `secret_tx` META 記長度；DUT 的回顯以等長 `*` 記錄。「已辨識」只有兩種：
    1. daemon 自動登入時送出的密碼。
    2. 人在 console 上輸入、且收到輸入當下目前這一行符合該 profile 的 `password_regex`（設了 `console_unlock_env` 時，另含以 `:`、`?`、`>` 結尾且帶有 password／passphrase／unlock 的提示）。從提示出現算到該行換行為止。
  - **密碼仍會被記錄的情況**：提示不符合 `password_regex`（例如板子上另一個程式的提示）、提示出現前先打的字，以及 agent 以 `command.submit` 或 `interactive.send` 送出的內容（包括寫在命令列裡的密碼、token）。請把 WAL 當成敏感檔案處理。
  - **既有檔案**：daemon 開檔時就地收緊（同一個 fd／handle，內容與 inode 不變）；此前輪替出去的歸檔檔不會被追溯修改。
  - **收緊失敗**（例如檔案擁有者不是目前使用者、檔案系統不支援）：照常寫入，整個 daemon 生命週期只記一筆 WARNING，WAL 不因此停止記錄。
  - **非一般檔案（POSIX）**：路徑本身是符號連結、FIFO、目錄時拒絕，走既有的 WAL 開檔失敗處理；WAL 目錄本身是符號連結則照常可用。
  - **Windows 只有兩級**：先以能收緊權限的存取權開檔；被拒絕時改用 0.5.2 原本的開檔參數照常寫入，並記為收緊失敗。
  - **已知限制**：升級後尚未追加就執行 `wal reset`，尚未開過寫入 handle 的非空現行檔以原權限歸檔（`wal reset` 與讀取端行為不變）。
  - **不變**：WAL 格式、輪替、外部刪檔後重建、讀取與 `wal export`、`wal reset` 的行為與錯誤類別不變；收緊只在開檔時做一次，寫入熱路徑不增加系統呼叫。Python 0.4.x 不改（維持 `0666` 扣 umask）。

**接收熱路徑（Rust 0.5.3 起，C6 X8～X11）**：板端 RX append 平時只查 `raw.wal.ndjson` 與 `raw.mirror.log` 各一次；任一檔不見或查詢失敗、輪替到期、距上次完整檢查滿 50 ms、目前健康狀態不健康時，同一筆恢復完整檢查。外部刪檔仍在下一筆 append 重建並寫既有 META。TX、META、命令與 lease 等非 RX append 的檢查內容及時點不變，`health()` 也維持即時查詢。混合流量不會延後上次真正執行身分比對的 50 ms 期限；受 WAL 健康狀態保護的 TX 在出列與每次 OS 提交前同步刷新健康判定，仍由 fence 重驗授權。只有 RX 流量時，目錄不可寫或目錄被換掉但兩個檔仍在，傳到健康通知對象的時間最多晚 50 ms（在到期的下一筆 RX 檢查）；WAL 內容與時戳語意不變。RX 發布的時點見下節「低速接收合併」。

ConsoleHub 依既有 holder 判定，未知或仍在 grace 內視同有人。有人時逐塊立即喚醒；無人時可合併顯示喚醒，最晚 50 ms 處理一次，佇列達 quota 時提早處理。新開啟的人最多晚 50 ms 看到第一段；內容、順序、保留尾段與既有 Display 清空時點不變。控制成功入列時記下 RX 界線，只先交付該界線以前的 RX，界線之後的 RX 於控制執行後交付，避免控制輸出亂序或新 client 漏收／重複回放。合併期限與 peer scan 同時到期時，先給可寫端一次非阻塞送出機會，剩餘 Display 仍在原掃描時點依既有規則清空；critical 關閉仍優先，detach、release、停止照既有規則丟棄已失去目的地的顯示。

#### 低速接收合併（Rust 0.5.3 起，C9；只在 Linux／POSIX）

115200 時板子的輸出一小段一小段到，成本幾乎都在每次處理（寫 WAL、寫 mirror、喚醒 actor），與位元組數無關。reader 仍然一有資料就讀走並記下到達時間；沒有人在等這些資料時，相隔很近的小段先留在 reader 端，最多一個窗口（16 ms）才一次發布：一筆 WAL、一次 mirror、一次 RX 視窗更新、一次 actor 事件。

**何時合併、何時結束**（任一列成立就照該列處理；預設不合併）：

| # | 情況 | 處理 |
|---|---|---|
| 1 | 距上一次發布已滿 16 ms 的第一段 | 立即發布，不等待 |
| 2 | 距上一次發布不到 16 ms，session 為 `READY`（含開機靜默窗口）且沒有下列任何情況 | 保留；最晚在上一次發布後 16 ms 發布，後到的小段不延長期限 |
| 3 | 單次讀到超過 256 bytes，或保留累計達 1,024 bytes（高速、大量輸出） | 立即發布；先保留的在前 |
| 4 | 保留的內容湊成開機 banner、autoboot 倒數，或在開機靜默中湊成 login、prompt、`boot_done_regex` | 湊齊的那一段到達時立即發布 |
| 5 | 有 console 連線，或還不能確定沒有人在看 | 不合併，逐段立即發布 |
| 6 | 前景命令（執行、排隊、等 prompt、逾時收尾）、self-test、recover、檔案傳輸 | 不合併 |
| 7 | attach、登入、重探、重開機恢復；session 不是 `READY`；`platform=passthrough` | 不合併 |
| 8 | 背景擷取進行中或等待結算；`log-start` 的日誌進行中 | 不合併 |
| 9 | interactive lease；human 輸入在途、未送出的半行、等待結清；人工密碼窗口開啟，或回顯遮罩仍在判定 | 不合併 |
| 10 | 停止、release、改綁、裝置交接、韌體燒錄、更新交接凍結 | 不合併 |
| 11 | 這個 COM 有啟用中的事件規則 | 不合併；到達時沒有啟用規則、之後才啟用的，保留的內容只接續未完成的一行，不拿來比對 |
| 12 | 保留期間 actor 要處理任何其他事件（RPC、命令、停止、console 連線、timer 或週期檢查到期） | 先發布並處理保留的內容，再處理該事件 |
| 13 | 保留期間有新的 console 連上，或 hub 要取 RX 界線 | 先發布保留的內容再取界線，歸屬與逐段發布相同 |
| 14 | 保留期間 reader 停止、EOF、讀取出錯，或停止前排空 | 先發布保留的內容，再處理該結果 |
| 15 | data lane 已滿 | 內容已寫入 WAL；由 reader 等到有空位後依序交付，不丟棄。等待期間 actor 要處理其他事件時直接接手（同第 12 列），狀態查詢看得到這段內容 |
| 16 | 保留期間有其他寫入 WAL 的動作（別的 COM、TX、META、`wal reset`、延後輪替、關閉） | 先寫出保留內容的 WAL 列，再做該動作；不提早喚醒 actor。延後輪替由定時檢查執行時，保留的 RX 寫進新檔，不另寫 `WAL_ROTATED_AFTER_DEFERRAL`，與 RX 稍晚到達的結果相同 |

第 12～14 列由需要資料的執行緒自己在同一把鎖內取走並發布，不必喚醒 reader 再等它回覆，因此沒有漏喚醒的問題。

- **先後**：console 的輸入、斷線與 RX 走同一條 data lane，一律照進入的順序處理，不因合併而改變。已合併發布的 RX 若排在 console 事件之後，先處理前面的 console 事件，再處理 RX，最後才是第 12 列的其他事件。輪到處理的事件是 console 連上時例外：先登記再處理 lane 的內容，與沒有合併時相同，接連連上的 console 都先登記，才輪到它們的輸入。
- **判定時間**：開機靜默、RX 靜默與閒置期限以每一段實際到達的時間為準，不是發布或處理的時間；`last_rx_at` 與 `last_rx_age_s` 都是最後一段到達的時間。
- **讀取邊界**：合併只減少寫檔與喚醒。UTF-8 解碼、控制字元清理與開機判定仍以每次讀取為單位依序處理（跨段的退格、ANSI 序列與多位元組字元），結果與逐段發布相同；第 4 列的預判使用同一套逐段結果。
- **WAL**：內容、欄位與檔案檢查規則不變，只有一筆的長度可能變大。保留的內容在到達當下就排進 WAL 的先後，任何較晚的寫入都排在它之後（第 16 列），所以 `seq` 的先後與逐段寫入相同，不同 COM 之間也一樣。兩個 COM 交錯輸出時，WAL 會退回接近逐段寫入，actor 與 console 端的處理仍然合併。`mono_ts_ns` 與 `wall_ts` 仍是寫入 WAL 的時間，合併的一筆最多比其中第一段的到達時間晚一個窗口。直接讀 WAL 檔或以 `log.tail_*`、`wal.range` 查詢的一方，最多晚一個窗口看到這些內容。
- **行程被強制終止**（`SIGKILL`、主機當機）：相較逐段寫入，最多多遺失一個窗口內已讀取而尚未寫入的內容：時間上不超過 20 ms（窗口 16 ms，加上 `poll` 以毫秒進位），長度上不超過 1,024 bytes 再加正在處理的一段。正常停止、release 與更新交接都會先發布，沒有這項損失。
- **不會溢位**：等待期間 reader 照常讀取，資料不留在 kernel 緩衝；高速與大量輸出時單次讀取超過 256 bytes，走第 3 列。
- **不增加執行緒與閒置喚醒**：沒有保留內容時，reader 的等待期限與原本相同；只有保留期間才設窗口期限。
- **Windows**：行為不變，逐段發布。Windows 的短等待要取消並重發重疊 I/O，另有成本與語意，本項不改（`SerialReader::supports_short_wait` 預設為否）。Python 0.4.x 不改。

### 10.2 Mirror

檔案：

- `raw.mirror.log`

內容：

- printable stream
- 接近透明 console 視角
- 不附帶每行 metadata prefix

預設目錄是 XDG state home 下的 `~/.local/state/serialwrap/wal/`（可用 `SERIALWRAP_WAL_DIR` 覆寫；舊版預設為 `/tmp/serialwrap/wal/`）。**`~/b-log` 是 §10.4 的 agent on-demand capture 位置，不是 WAL**，勿把 `SERIALWRAP_WAL_DIR` 指到那裡。systemd 託管的 daemon 不繼承 shell 匯出的 env（unit 預設不含對應 `Environment=`），改這個變數對已在跑的 systemd daemon 無效；`serialwrap doctor` 的 `wal_dir` 檢查會印出 daemon 實際生效路徑，並在 shell 端有覆寫卻與其不一致時 WARN。

### 10.4 Agent per-session capture

Agent 可透過 `session.log_start` / `session.log_stop` 對特定 session 啟停純文字 RX capture：

- 日誌寫入 `{log_dir}/{COM}_{YYMMDD}-{HHMMSS}.log`
- `log_dir` 優先序：
  - YAML `targets` 定義的 session：per-target `log_dir` > per-profile `log_dir` > `defaults.log_dir` > `SERIALWRAP_LOG_DIR` env > `~/b-log`
  - 動態偵測的 session：per-profile `log_dir` > `SERIALWRAP_LOG_DIR` env > `~/b-log`（不套用 `defaults.log_dir`）
- 同一 session 同時最多一個 active capture
- session detach 時自動停止 capture
- WAL 是 always-on 審計記錄，agent log 是 on-demand focused capture，兩者互補

### 10.3 Command result

來源：

- line mode：`command.get.stdout`
- background mode：`command.result_tail`（含 `from_chunk` / `next_chunk` 分頁）
- interactive mode：`interactive_status.screen`

line mode 的 `stdout` 會剝掉命令本身的回顯。回顯打到終端寬度（serial console 常見 80 欄）時 shell 會把它折成多行（BusyBox ash 插入 `\r\r\n`、bash readline 補 `" \r"`），此時把開頭幾行接回，只接受「命令原文加上折行插入的字元」：命令本身的每個字元（含空白）都必須依序出現，只有換行或多出的一個空白可以跳過，插入點彼此至少相隔 20 個字元，回顯須從第一行開始（容許前面殘留 prompt）並結束在行尾；單行回顯已剝掉時不再重複比對。因此 echo 關閉時，輸出剛好等於命令去掉空白（例如 `cat file` 印出 `catfile`）不會被誤當回顯。

background mode 的 `command.result_tail` 在 capture 尚未建立時，會回傳 `from_seq=0, last_seq=0` sentinel（詳見 6.2 fallback 說明）。

#### 10.3.1 background capture 與大輸出的落地檔（Rust 0.5.3 起）

background capture 的每段 RX，以及完成命令超過門檻的 `stdout`，改放 daemon 自己的落地檔；記憶體只留索引（每段的檔案、位置、bytes 與字元數）、計數與尚未寫出的段。讀取端（`command.result_tail`、`command.get`、`result.tail`）的回應與修正前逐位元組相同：cursor、`dropped_chunks`、`lost`、上限、截斷、多位元組字元與換行完全照舊，只換存放位置。Python 0.4.x 不變（全放記憶體）。

- **位置**：`<state_dir>/spool/`（`SERIALWRAP_STATE_DIR`；預設 `~/.local/state/serialwrap/spool/`）。WAL 目錄改放別處時（`SERIALWRAP_WAL_DIR` 或 `wal_dir`）改為 `<wal_dir>/spool/`：落地內容和 WAL 同源，不會多寫到 WAL 所在以外的磁碟。不放 `/run`、`/tmp`（可能是 tmpfs，等於仍佔記憶體）。目錄 0700、檔案 0600（Windows：每個落地檔建立當下即為只含目前使用者、SYSTEM、Administrators 的受保護 DACL，不繼承父目錄；目錄本身沿用父目錄的 ACL）；目錄已存在而權限較寬時收緊為 0700；目錄本身是符號連結、不是目錄或不屬於本人時拒用（全部留記憶體並記一次 WARNING）。所有檔案操作都相對於開啟後的目錄 handle、不跟隨符號連結、建檔一律 `O_EXCL`（Windows 為 `CREATE_NEW` 並拒絕 reparse point）。
- **檔名**：`swsp-<實例 hex>-<c|o><序號 hex>.spool`（`c`＝capture 的段，約 1 MiB 換一個檔；`o`＝一筆命令輸出）。同一實例的序號只增不減，前後實例的實例標記不同，檔名不重用。
- **門檻**：`stdout` 為字串且 UTF-8 超過 1024 bytes 才落地；等於或小於者、非字串者照舊放記憶體。
- **目錄鎖**：目錄內 `lock` 檔的非阻塞獨占鎖（POSIX `flock`、Windows `LockFileEx`）。拿不到鎖（另一個 daemon 共用同一個 state 目錄）就不寫、不清、不刪，本 daemon 的內容全部留記憶體，並記一次 WARNING。daemon 停止時清完落地檔即交出目錄鎖（不等行程結束），交出後不再建立、刪除或列出目錄內的檔案。
- **寫入**：只在一條寫入執行緒上做（建檔、寫入、刪檔），有工作才建立、閒置 10 秒收回並關閉所有 handle。RX reader 與 session actor 只把內容放進記憶體並排工作，不碰檔案；慢磁碟時來不及寫的內容留在記憶體，仍受 capture 原本的環形上限約束（被丟掉的段不再寫出），寫入執行緒一次只多留住一段正在寫的內容。不做 fsync（daemon 停止即刪除，不需跨重啟保存）。內容搬到檔案後釋放的記憶體，glibc 通常留在 arena 內：寫入執行緒在佇列清空、且上次整理後搬出至少 1 MiB 時（兩次至少隔 1 秒），以及閒置收回前（有搬出內容時），以 `malloc_trim(0)` 把空頁還給系統（其他平台不做事）。
- **寫入失敗**：磁碟滿、目錄不可寫、寫到一半失敗時，該份 capture 之後全留記憶體（上限不變），已寫出的段照舊從檔案讀；每份 capture 只記一次 WARNING，命令輸出連續失敗只記一次（成功一次後重新計）。
- **讀取失敗**：`command.result_tail` 與 `command.get` 回 RPC 例外（framing 的 `EXCEPTION`，訊息含 OS 錯誤），不回 `ok:true` 加空內容。
- **刪除（保留方式）**：落地檔的最後一個參考消失時刪除——capture 的環形上限丟掉整個檔的段、capture 被全域上限（64 份）淘汰或 session 結束、命令紀錄被 512 筆上限淘汰；daemon 停止時（WAL 收尾之後、釋放實例鎖之前）刪除目錄內全部落地檔；被強制終止留下的檔由下一次啟動（取得目錄鎖之後、任何 attach 之前）清掉；下一次啟動的是不含落地檔的舊版（0.5.2 以前或 Python）或改用別的 state 目錄時，殘留檔不會自動清掉。`wal reset` 與 `session clear` 不刪：修正前這兩個時點也不清 capture，`command.result_tail` 照舊讀得到。清理只刪目錄內**名稱完全符合上述規則、屬於本人的一般檔案**；其他名稱、目錄、符號連結與別人的檔案一律不動。Windows 上刪檔前一律先關閉寫入 handle；刪不掉（例如被其他程式開著）時於寫入執行緒閒置時重試一次，仍失敗者記 WARNING，留待停止或下次啟動再清。
- **敏感內容**：落地檔只含 capture 的段與 `stdout` 本身——兩者都來自已遮蔽的 RX（與 WAL 相同的密碼回顯遮蔽），沒有中繼資料或其他來源，不會出現 WAL 以外的內容。

### 10.6 daemon 控制平面記錄（issue 171）

daemon 的啟停、endpoint、取鎖、session 狀態轉移、閘門與裝置變動等控制平面事件寫到 stderr 與記錄檔；
完整記錄清單與欄位以 `contracts/daemon_logging.yaml` 的 `rust_records` 為準。

**設定**

| 項目 | 值 |
| --- | --- |
| 等級 | `SERIALWRAP_LOG_LEVEL`＝`ERROR`／`WARNING`（預設）／`INFO`／`DEBUG`，不分大小寫；空值視同未設定；其他值退回 `WARNING` 並記一筆 `log_level_invalid`（不轉述原值） |
| 記錄檔 | `<STATE_DIR>/serialwrapd.log`（預設 `~/.local/state/serialwrap/serialwrapd.log`），權限 0600，超過 4 MiB 改名為 `serialwrapd.log.1`，只留一代 |
| stderr 行 | 新增記錄為 `<LEVEL> <id> key=value ...`；既有訊息原樣不變 |
| 記錄檔行 | `<本地時間（毫秒、含時區）> <LEVEL> <內容>` |
| on-demand | `serialwrap -v daemon start` 以 `INFO`、`-vv` 以 `DEBUG` 啟動 daemon（其他命令的 `-v` 觸發的自動啟動與 `daemon restart` 不傳等級）；背景 daemon 的 stderr 丟棄，記錄改看記錄檔。daemon 在就緒前結束時還沒有記錄檔：加 `-v` 會多印一行結束碼，以相同參數執行 `serialwrap daemon start --foreground` 可看到原因 |
| systemd | stderr 進 journal（`journalctl --user -u serialwrap`），記錄檔照寫；等級改由 unit 的 `Environment=SERIALWRAP_LOG_LEVEL=...` 設定 |

預設等級下 stderr 與改版前逐位元組相同；等級只控制新增記錄，既有警告與錯誤訊息不受等級過濾。
INFO 記錄啟停（`daemon_start`／`daemon_lock`／`daemon_listening`／`daemon_stopping`／`daemon_stop`）、
`session_state`（含觸發事件與 last_error 代碼）、`session_gate`（quiet、boot_evidence、reconfirm、bootloader 進出）
與 `device_added`／`device_removed`／`device_changed`；DEBUG 另記每個 RPC 的 method、耗時、結果與 error_code、
連線開關與 reprobe 排程。記錄不含帳密、命令內容、completion_regex、UART 資料與環境變數值
（執行期路徑、實例鎖與生效的 endpoint 除外，即使由環境變數指定也會記錄）。後端環境變數、無效 endpoint 與 YAML 解析錯誤
在 stderr 照舊帶原值，記錄檔只留變數或來源名稱、錯誤類別與行列位置。

寫檔由獨立執行緒處理：RPC、RX 與 session 事件只把記錄放進有界佇列（1 MiB，其中 256 KiB 保留給 WARNING 以上），
不等磁碟；磁碟停住而佇列滿時捨棄新記錄。daemon 停止時在釋放實例鎖前與行程結束前各等記錄寫完，每次最多 2 秒。
quiet 與開機證據等待自然到期時，由到期後第一個事件記錄 `action=exit`（最遲約 1 秒）。

**排查**

- 背景 daemon 沒有輸出：看 `<STATE_DIR>/serialwrapd.log`；要看 session 狀態轉移，以 `SERIALWRAP_LOG_LEVEL=INFO` 重新啟動（on-demand 用 `serialwrap -v daemon start`）。
- stderr 出現一次 `serialwrapd: 無法寫入記錄檔 …`：記錄檔或 state 目錄不可寫（唯讀、磁碟滿、路徑是目錄），或寫檔跟不上而捨棄部分記錄。服務不受影響、記錄仍寫 stderr，修好後約 5 秒內自動恢復寫檔。
- CLI 連不到 daemon：`serialwrap -v ...` 在錯誤行之後多印一行 `serialwrap: 連線失敗 endpoint=... transport=... source=... errno=...`，顯示實際連線的 endpoint（家目錄以 `~` 表示，TCP 為 `host:port`）、來源與 errno。
- 參數錯誤、allowlist 拒絕、STATE_DIR 無法建立，以及 Rust runtime 的 abort 訊息只在 stderr；on-demand 背景啟動時改以 `serialwrap daemon start --foreground` 重現。其他執行期目錄建立失敗會記在記錄檔（標示是哪一個目錄）。

## 10.5 檔案傳輸（file.push / file.pull）

內建的 UART 檔案傳輸 primitive，透過 base64 分段傳輸與 MD5 校驗，取代不可靠的 inline base64 / heredoc workaround。

### file.push（host → target）

1. 讀取本地檔案，分割為 chunk（預設 512 bytes，`--chunk-size` 可改；profile 設了 `max_console_line_chars` 時會再縮小）
2. 探測 target 的解碼工具：先試 `base64 -d`，不可用時改用 `openssl enc -base64 -d -A`
3. 每個 chunk：編碼後以 `printf '%s' '<b64>' | <解碼工具>` 寫入 `/tmp/.sw_upload_<id>`（第一個覆寫，其後追加）；每筆命令都要看到自己的結果標記才送下一個
4. 所有 chunk 送完後以 `md5sum` 校驗
5. 相符才把暫存檔 `mv` 到最終路徑

### file.pull（target → host）

1. 探測 target 的編碼工具：先試 `base64`，不可用時改用 `openssl enc -base64`
2. 執行 `<編碼工具> < /path/to/file`，輸出前後加標記，透過 UART 分段擷取
3. 解碼後與 target 的 `md5sum` 比對
4. 相符才寫入本地

### Remote endpoint 模式下的語意

- `file.push` / `file.pull` 中的「host」是 **daemon 所在主機**
- 若 agent 透過 `--endpoint tcp://...` 連到遠端 daemon，`local_path` 也是 **遠端 host/container** 的路徑，不是 agent 自己機器上的路徑
- 若需要傳輸 agent 本機檔案到遠端 host，應先透過 ssh/scp/rsync 把檔案送到 daemon host，再呼叫 `file.push`

### 前置條件

- Session 必須處於 `READY` 狀態
- Target 必須有 `md5sum`，以及 `base64` 或 `openssl` 其中之一（校驗只用 MD5，不用 `sha256sum`）

設計背景見 [`docs/design-file-transfer.md`](./design-file-transfer.md)（歷史快照；chunk 大小與所需工具以本節為準）。

<a id="87-程式碼指紋與升級後-daemon-換新碼build-fingerprint"></a>

### 8.8 程式碼指紋與升級後 daemon 換新碼（build fingerprint）

**根因**：版本字串只來自 `VERSION`，release、分支 build、main 全印同一個版本；而
重新安裝之後 `serialwrap setup` 的同模式刷新只重寫 unit／`daemon-reload`／
`enable`、從不 `start`，模式轉換送的 `systemctl start` 在服務已 active 時也是 no-op——
正在跑的 daemon 靜默沿用舊碼，外面看不出來，也無從用版本比對抓到。

**指紋定義**：安裝包內 `serialwrapd` 執行檔 sha256 的前 12 碼十六進位。建包（`scripts/rust/mkbundle.sh`）時
寫入 `release-manifest.json` 的 `components.daemon.code_fingerprint`，並嵌入 CLI。profile、skill 與
`VERSION` 不列入（改文件或範本不需重啟 daemon）。讀不到 manifest 或指紋時視為「無從比對」，靜默略過、
不當作不一致。

**三個 surface**：

- **daemon**：啟動時從 manifest 讀一次、常駐（`crates/sw-daemon/src/code_identity.rs`）。
  `health.status`（`daemon status`）回 `code_fingerprint` 與 `code_path`（該版本的安裝目錄）；
  **每個** RPC 回應都帶 `code_fingerprint`，讀不到時略過該欄位。
- **CLI `--version`**：印 `serialwrap <版本> (code 1a2b3c4d5e6f)`。
- **client↔daemon 比對**（`output.rs` 的 `warn_version_mismatch_with_fingerprint`）：版本字串不同 → 既有的版本警告
  （只印這一行）；版本相同但 `code_fingerprint` 不同 → stderr 一行
  `serialwrap: client 程式碼 X 與 daemon 程式碼 Y 不一致…請執行 serialwrap service restart`。
  只寫 stderr、exit code 與 stdout JSON 不變。daemon 回應無此欄位（舊 build）或 client 算不出
  指紋時靜默。
- **`doctor` 的 `daemon_code_current`**（advisory）：以 `health.ping` 取 daemon 指紋與本行程
  比對；daemon 沒回報 `code_fingerprint` 視為舊 build（不一致）；daemon 連不上或本行程算不出
  指紋 → informational ok。
- **Rust-only `doctor` 檢查 `install_journal`（BC-69，issue 506，非 advisory，只在需要時才出現）**：安裝根有 `install-journal.json`，或沒有 journal 與 `autostart-hold.json` 但 systemd 監管模式的暫停設定（`90-serialwrap-update-hold.conf`）仍在時才附加，一般安裝沒有這一項。journal 存在而且別的行程持有安裝鎖：`ok=true`，說明升級或退回進行中。沒有人持有安裝鎖且 journal 可解析：`ok=false`，`detail` 列出完整路徑與中斷的步驟，`fix` 為執行 `serialwrap setup` 自動復原（日誌牽涉 systemd-system 或 windows-service 時加 `--with-sudo`，issue 510）。無法解析：`ok=false`，`fix` 為改名保留後重跑 setup 的四個處理步驟（同 setup 失敗回應的 `hint`）。沒有 journal 但有殘留的暫停設定：`ok=false`，`fix` 為執行 `serialwrap setup`（systemd-system 加 `--with-sudo`）。doctor 仍然唯讀：只以不等待的方式取得安裝鎖並立刻釋放，鎖檔不存在時不建立；`setup` 不會自動忽略、改名、修復或刪除 journal。
- **Rust-only `doctor` 檢查 `profile_template_fields`（BC-08，advisory）**：比較編譯時出貨資產 `profiles/default.yaml` 與指定 `PROFILE_DIR/default.yaml` 這兩個磁碟檔案；只對兩邊共同 template 比較頂層欄位存在性，不比較值、不比較 `uart.*` 等巢狀欄位，也不納入線上額外 template 或欄位。空字串、`null`、空集合等值只要 key 存在就算存在。Python 0.4.x 基線不新增此 check；`profile_bootloader_prompts` 維持原判準。

  `check.extra` 將四個欄位攤平輸出：`comparison_status`、`missing_fields`、`compared_templates`、`reason`。狀態與 invariant 如下：

  | `comparison_status` | `check.ok` | `missing_fields` | 語意 |
  |---|---:|---|---|
  | `matched` | `true` | `{}` | 已完成比較且沒有缺漏 |
  | `missing_fields` | `false` | 排序後的 template → 欄位清單 | 已完成比較且有缺漏 |
  | `not_materialized` | `false` | `null` | 線上檔案不存在 |
  | `unavailable` | `false` | `null` | 讀取、UTF-8、YAML 或結構錯誤 |
  | `no_common_templates` | `false` | `null` | 兩端沒有共同 template |

  `compared_templates` 與每個缺漏欄位清單皆排序；成功比較時 `reason=null`，不可比較時提供穩定原因分類，不回顯 YAML 原文或值。此 check 是 advisory：不可比較時 check 自身 `ok=false`，但不改 doctor 整體 `ok` 或 exit code，也不表示 daemon 已載入或重新讀取 profile。OD-33 升級判定另依執行前從受版控情境資料選定的政策，要求唯一且可比較的 check、正確 payload，以及實測缺漏映射與固定預期完全相等；不可比較或任何額外／缺少欄位一律 FAIL，不從結果反選政策。p290 的 `p290-template-migration-v1` 僅於管理 profile 目錄中缺欄位的 `platform: prpl` template 精確插入 `timeout_recovery_keys: [CTRL_C]`（含改名 template），不處理 target 或其他平台。既有值（含 `null`）不覆寫，其餘位元組保持不變；檔案遷移失敗時 setup 整體失敗、該檔保持原文並列出已成功檔案，重跑可續行。成功訊息寫入 stderr，不改 setup JSON；降級保留補入欄位。systemd-system 先遷移 `/etc/serialwrap/profiles`，再以 no-clobber 複製新資產。遷移後預期缺漏不含 `timeout_recovery_keys`。

**`serialwrap setup` 的行為**（`crates/sw-cli/src/setup_cmd.rs`）：
以既有的 `health.ping` 探測回應取 daemon 指紋（不多一次 RPC），與本行程（＝剛安裝的版本）比對：

| 情境 | 動作 |
|---|---|
| daemon 連不上 | 同過去，輸出不含 `daemon_code` |
| 指紋相同 | 不重啟（`daemon_code.action = "none"`，連 `is-active` 都不查） |
| 不同／daemon 不回報指紋，同模式 systemd-user／systemd-system，服務 `is-active` | 刷新 unit 後 `systemctl [--user] restart serialwrap`（system scope 為 `sudo systemctl restart`，未帶 `--with-sudo` 時只列入 `pending_sudo`），再輪詢 `health.ping` 核對指紋，`daemon_code.after` 為 `match`／`mismatch`／`unreachable` |
| 同上但服務非 active（daemon 是手動 start 的） | 不動，`action = "service_inactive"` 並附提示 |
| 模式轉換 | 轉換本來就停舊起新，不另補 restart（`action = "mode_transition"`） |
| on-demand | 不自動停 daemon，`action = "manual_restart"` 並提示 `daemon stop`／`daemon start` |
| flash 進行中（含 `--force`） | 不重啟，`action = "skipped_flashing"` |
| `--no-restart` | 不重啟，`action = "skipped_no_restart_flag"` |

`daemon_code.after = "mismatch"` 代表重啟了但 unit 的 ExecStart 指向的不是這份安裝（例如從 checkout
跑 `./serialwrap setup`），setup 會在 stderr 明講，不回報成功。注意此處與 `ensure_wsl_systemd`
回傳的 `needs_restart` 無關——那個是「須在 Windows 端 `wsl --shutdown` 讓 systemd 生效」。

## 11. Public Interface

### 11.1 CLI

- 全域 transport 參數：
  - `--socket <path>`（預設，本機 Unix socket）
  - `--endpoint <endpoint>`（優先於 `--socket`，支援 `unix://` / `tcp://`）
  - `--bench <code>`（#203，以 `connect` 記住的 bench 代號解析 endpoint；優先序
    `--endpoint` > `--socket` > `--bench` > config fallback。未 connect 的代號回
    明確錯誤，不 fallback 本機 daemon）
- `serialwrap daemon start|stop|status`
- `serialwrap device list`
- `serialwrap session list|bind|attach|clear`
- `serialwrap session self-test|recover`
- `serialwrap session console-attach|console-detach|console-list`
- `serialwrap session interactive-open|interactive-send|interactive-status|interactive-close`
- `serialwrap session log-start|log-stop|log-status`
- `serialwrap alias list|set|assign|unassign`（優先序見下）
- `serialwrap supervision-mode [set MODE]`（見下）
- `serialwrap cmd submit|status|result-tail|cancel`
- `serialwrap file push|pull`
- `serialwrap log tail-raw|tail-text`
- `serialwrap stream tail` (legacy alias，對應 `result.tail`)
- `serialwrap wal export`
- `serialwrap session pin|unpin`
- `serialwrap profile test --profile <name> --sample <file> [--profile-dir DIR]`（#174，純離線診斷）
- `serialwrap remote [-R|-L] ...|close <port>|all`（ssh 隧道 lifecycle；可達性由外部 provider 提供）
- `serialwrap connect <code> [--close]`（#203，bench 代號別名層；解析 `benches.yaml`
  後展開成等價 `remote -L` argv 並重用同一條 spawn 路徑，成功時寫入 endpoint 記憶
  `$XDG_STATE_HOME/serialwrap/benches.state.json`）
- `serialwrap benches`（#203，列出 `benches.yaml` 各代號、記住的 endpoint 與 tunnel alive 狀態）

#### CLI 失敗輸出（stdout JSON + stderr 一行，#94／#172）

任何子命令回應 `ok:false`（或非 RPC 的內部錯誤出口，如 `daemon start` 監管模式
gate、`REMOTE_NOT_SUPPORTED`、`INVALID_ARGS`）且 exit code 非零時：

- **stdout**：機器可解析 JSON（契約不變，含 `ok`／`error_code`／`message`／`hint` 等欄位）。
- **stderr**：固定補一行 `serialwrap: {method 或 context} failed: {error_code}[: {message}][（hint: ...)]`。
  - `{error_code}` 一定露出（下游可用 substring 比對，如 `failed: SOCKET_ERROR`）；
    `message`／`hint` 有值才追加在後，缺席不補空段。
  - #172 修正前：`_run_rpc` 用 `error_code or message` 短路，有 `error_code` 時
    `message` 永遠看不到——`SOCKET_ERROR` 的 `message` 正是 `str(OSError)`（區分
    socket 路徑算錯／daemon 已死／權限不符的關鍵資訊），且多個非 RPC 錯誤出口
    （`daemon start`／`daemon stop`／`event`／`remote`／`setup`／`service` 等）
    完全不印 stderr，只讀 stderr 判讀失敗原因的呼叫端（如 testpilot）因此拿到空
    字串或只有 code 沒有原因。現已涵蓋所有「`_print(ok:false)` + 非零 exit」出口。

#### alias 的優先序

動態、pin 與 `RELEASED` session 的 alias 依序取第一個符合者（`crates/sw-core/src/alias_registry.rs`；同一級有多筆時取 `updated_at` 最新，再比名稱）：

1. `alias assign`：指定給裝置（by-id），跟著板子走
2. `alias set`：指定給 session
3. 已保存的自動名稱
4. 新產生的 `<template>+<編號>`

- 所以同一塊板先 `assign` 再 `set`，仍以 `assign` 為準；`alias unassign` 後才輪到下一級。
- 同一裝置再次 `assign` 時，前一個名稱停用。
- YAML target 的 session 用 YAML 的 `alias`，不受 `assign` 影響。
- 名稱與 selector 保留字、其他 session 的 COM 或 session id 相同時回 `INVALID_ARGS`。
- `assign` 的名稱已屬於別的裝置或 session 時，不搶走：只在該列記下衝突並回 `ok:true`，本裝置改用下一級名稱。

#### supervision-mode

- 不帶參數：印出 `config.yaml` 的 `supervision_mode`，未設定時為 `on-demand`。
- `set MODE [--with-sudo]`：切換監管方式。Linux 可用 `on-demand`、`systemd-user`、`systemd-system`；Windows 可用 `on-demand`、`windows-task`。不適用於本平台的值回 `INVALID_ARGS`，exit 2。
- `systemd-system` 未帶 `--with-sudo` 時只列出待執行的命令；Windows 的 `windows-service` 一律只列出命令，不自動安裝。
- 順序：安全檢查 → 暫停舊模式的自動啟動 → 舊 daemon 交接停止 → 安裝並啟動新模式 → 寫回 `config.yaml` → 恢復自動啟動。
- daemon 狀態不明或正在燒錄時拒絕，`--force` 也不能略過；帶了 `--force` 的失敗回應附 `force_ignored: true`。
- 舊 daemon 沒有在期限內結束時回 `TIMEOUT`，並保留自動啟動的暫停，排除原因後重跑同一命令即可。

#### session pin / unpin（動態裝置 profile 持久化，#95）

`serialwrap session pin --selector <COM|alias|by-id|by-path> --profile <name>` 把裝置釘到指定 profile（最高優先，繞過動態偵測，跨重啟保留）；`serialwrap session unpin --selector <...>` 解除 pin（保留自動 sticky）。

- **同款晶片（如 CH340）by-id 相同時，務必以 `/dev/serial/by-path/...` 當 selector**，避免 pin/sticky 張冠李戴（與既有 binding 規範一致）。
- profile 解析優先序：pin > sticky（偵測達 READY 後自動記住）> 動態偵測 > others-template fallback。
- `session list` 的 `profile_source` 欄位顯示來源：`pin` / `sticky` / `detected` / `fallback` / `yaml-target`。
- 錯誤碼：`UNKNOWN_PROFILE`（profile 名不存在）、`PROFILE_IS_EXPLICIT`（對 YAML explicit-target 裝置 pin/unpin）、`DEVICE_NOT_FOUND`（selector 解析不到裝置）、`INVALID_ARGS`（缺 selector/profile）。
- **生效時機**：pin/unpin 寫入後不主動重新 attach；對已存在的 session，**下次 daemon 重啟生效**（重啟時 session 重建走動態偵測路徑才重讀 pin/sticky）。執行期 `clear`/`attach` 沿用既有 session 的 profile、不重選。

#### profile test（離線 regex 診斷，#174）

`serialwrap profile test --profile <name> --sample <file> [--profile-dir DIR]` 不連 daemon、不碰任何 UART：從 `--profile-dir`（預設 `PROFILE_DIR`）載入 profile YAML，找出名為 `<name>` 的 template，對 `--sample` 檔案的文字內容跑 `prompt_regex` / `login_regex` / `boot_done_regex` / `password_regex`（整段文字 `re.search`，比對基準同 `wait_for_regex`）與 `bootloader_prompts`（清單逐條，僅比對樣本**最後一個非空白行**，比對基準同 `_matches_any_bootloader_prompt` 的 recovery gate 語意），stdout 印 JSON 回報各 regex 是否命中與命中的行，exit code 恆為 0（純診斷、不因未命中而失敗）。用途：operator 自訂／收緊 regex 前，先拿一段真實 console 文字（例如外部 minicom capture log 的片段）離線驗證，不必上板試錯導致 session 卡死。

### 11.2 RPC

- `health.ping`
- `health.status`
- `device.list`
- `session.list`
- `session.get_state`
- `session.clear`
- `session.bind`
- `session.attach`
- `session.self_test`
- `session.recover`
- `session.console_attach`
- `session.console_detach`
- `session.console_list`
- `session.interactive_open`
- `session.interactive_send`
- `session.interactive_status`
- `session.interactive_close`
- `session.log_start`
- `session.log_stop`
- `session.log_status`
- `session.pin`
- `session.unpin`
- `alias.list`
- `alias.set`
- `alias.assign`
- `alias.unassign`
- `command.submit`
- `command.get`
- `command.cancel`
- `command.result_tail`
- `file.push`
- `file.pull`
- `log.tail_raw`
- `log.tail_text`
- `wal.range`

> **`session.attach`／`session.recover` 回傳契約（SC-34）**：command-capable session 的 attach 未能達 `READY`，一般拒絕分支固定回 `ok:false`、頂層 `error_code=SESSION_NOT_READY`、`last_error` 與 `last_error_detail`（可為 null）；`FLASHING` 與 `RECOVERING` 仍分別回 `FLASHING_BUSY`、`SESSION_RECOVERING`。recover 的 REPROBE 未恢復時回 `ok:true`、`recovering:false`、`action=REPROBE`、`recovered:false`、`error_code=SESSION_NOT_READY`，並附頂層 `last_error`、`last_error_detail`。依 `last_error` 判斷後續處置；終態值不可盲目重試。CLI 對 attach 失敗回 exit code `2`。**`session recover` 結束碼（issue 362，0.5.2 起，只改 CLI 結束碼，RPC 回應、stdout、stderr 不變）**：依序套用下表、第一個符合的列決定結束碼；`recovered`、`released` 只認布林值，欄位缺漏或型別不符視為不符合該列；未設 `ready_probe` 但非 passthrough 的 session 不例外。

| 順序 | 條件 | 結束碼 |
|---|---|---|
| 1 | `ok` 不是 `true`（`FLASHING_BUSY`、`SESSION_NOT_READY`、`SESSION_RECOVERING`、`STATE_CHANGED`、`FORCE_RECOVER_TIMEOUT`、`PROMPT_TIMEOUT` 等） | 2 |
| 2 | `ok:true`，且 `session` 為物件、`session.platform == "passthrough"`（含 REATTACH 與 released） | 0 |
| 3 | `ok:true`，且 `recovered` 為布林 `false`（REPROBE 未恢復） | 2 |
| 4 | `ok:true`，且 `action == "REATTACH"` | 2 |
| 5 | `ok:true`，且 `released` 為布林 `true` | 2 |
| 6 | 其餘 `ok:true`（`recovered:true` 的 REPROBE／FORCE_CLEAR_REATTACH、`PROMPT_TIMEOUT_RECOVERED`、`PROMPT_TIMEOUT_FORCE_RECOVERED`） | 0 |

endpoint 解析失敗與崩潰仍回 1。**attach 回 `ok:true` 的情形**：達 `READY`、`ATTACHING`（fresh attach 進行中／async accept）、`RELEASED`（裝置已 release／`released_by_id`，回 `released:true` + `recommended_action=device_attach`，需 `device attach` 重取）、`platform=passthrough`（不論 `ready_probe`，停 `ATTACHED` 即成功）。

> **`command.submit` 入列前拒絕附 `session`（Rust 0.5.0 起，BC-44；Python 0.4.x 沒有）**：請求通過 RPC 層的輸入驗證、但在命令佇列入列前被拒時（`CMD_TOO_LONG`、`CMD_CONTAINS_NEWLINE`、`SESSION_QUEUE_FULL`，以及正常運作到不了的「佇列未註冊」`SESSION_NOT_READY`），Rust 回應另附 `session`（當下快照）；`error_code`、`hint`、CLI 結束碼與 Python 相同（`max_console_line_chars` 造成的 `CMD_TOO_LONG` 本身是 Rust-only，見 BC-10）。依 session 狀態與 quiet 閘門的拒絕，兩版本來就附 `session`。RPC 層驗證失敗（`INVALID_COMPLETION_REGEX`、`SOURCE_RESERVED`、`INVALID_EXPECT_REBOOT`、`EXPECT_REBOOT_MODE_UNSUPPORTED`、`INVALID_ARGS`、`SESSION_NOT_FOUND`）與停機交接凍結（`FLUSHED_BY_SHUTDOWN`，`reason=handoff_frozen`）兩版都不附。

整數參數的範圍（Rust daemon）：介於 −2¹²⁷ 與 2¹²⁷−1 之間；超出時回 `EXCEPTION`，訊息為 `int too large to convert`，不截斷也不改成浮點數。Python 0.4.x 沒有這個上限。

## 12. `minicom_router.sh` 行為

1. 確認 daemon 存活，必要時自動啟動
2. 找到 selector 對應 session
3. session 既非 `READY` 也非 `ATTACHED`，且允許自動 attach 時，先 `session attach`
4. `session console-attach`
5. 以回傳的 PTY 啟動 `minicom`
6. minicom 結束後 `session console-detach`

`minicom_router.sh` 不再依賴 session 單一 `vtty` 當唯一入口。

預設 transcript 走 minicom 內建 `-C` capturefile（乾淨序列 log，不含 minicom UI）；可設 `MINICOM_CAPTURE_MODE=script`（或舊式 `MINICOM_CAPTURE_WRAPPER=1`）改用 `script -qef` 包一層 PTY 來保留含完整終端畫面的 transcript。後者可能增加 human 體感延遲。

## 13. Profile 規格

### 13.1 YAML 結構

Profile YAML 由三個頂層區段組成（`targets` 為可選）：

```yaml
defaults:
  log_dir: "~/b-log"       # targets 的 agent log 預設目錄（動態 session 不套用）
  max_sessions: 16         # 動態 session 上限（預設 16）

profiles:
  <template-name>:
    platform: ...
    prompt_regex: ...
    # ... 其餘 template 欄位

# targets 區段為可選：省略 → 全部走動態偵測
targets:
  - act_no: 1
    com: COM1
    alias: <alias>
    profile: <template-name>
    device_by_id: /dev/serial/by-path/...  # 或 /dev/serial/by-id/...
```

`defaults` 區段支援：
- `log_dir`：agent log 寫入目錄，只用於 `targets` 定義的 session（優先序見 §10.4）
- `max_sessions`：動態 session 上限，預設 16，超過時忽略新裝置

### 13.2 Template 欄位

關鍵欄位：

- `platform`：`shell` / `prpl` / `bcm` / `passthrough`
- `prompt_regex`：寫得太寬會把 log 行誤認成 prompt，log 多的 console 尤其明顯；見 §13.3 的 #174 與 BC-31 已知限制
- `login_regex`
- `password_regex`
- `username`
- `user_env`
- `pass_env`
- `env_file`
- `post_login_cmd`：登入後自動送出的命令（用於 `bcm` 平台兩階段切換）
- `ready_probe`
- `timeout_s`：登入等待超時（預設 10s）
- `quiet_window_s`：background capture idle finalize 安靜等待時間
- `hard_timeout_s`：命令硬超時
- `log_dir`：per-profile agent log 目錄，覆寫 `defaults.log_dir`
- `uart.*`：序列埠參數（baud、data_bits、parity、stop_bits、flow_control、xonxoff）
- `bootloader_prompts`：bootloader prompt 的 regex 清單（YAML list，預設為空）。僅接受 `str` 元素；int/null/dict 等非字串元素會被過濾。此欄位供 `self_test` 的 `BOOTLOADER` 分類與 `interactive_open(..., allow_attached=True)` recovery gate 使用；只在 `ATTACHED` 狀態下比對 RX tail 最後一個非空行，並優先於 `ATTACHED_NOT_READY` fallback。支援 Python `re` 語法。範例：
  ```yaml
  bootloader_prompts:
    - "^CFE> $"       # Broadcom CFE bootloader
    - "^=> $"         # U-Boot 標準 prompt
    - "^BCM\\d+>> $"  # Broadcom BCM 系列 bootloader
  ```
- `boot_done_regex`：開機完成訊號 regex（字串，預設空＝不設）。boot quiet window 期間 RX 命中即提早解除，與 `login_regex`／`prompt_regex` 同列判定，同樣受 `bootloader_prompts` 尾行例外約束；**不參與登入流程**（不會因命中而送帳密）。target 可覆寫。出貨 `prpl-template` 設為 `"Please press Enter to activate this console"`。
- `timeout_recovery_keys`：命令逾時（以及 `READY` 時的 `session recover`）依序送出的恢復按鍵；YAML list，元素只能是 `CTRL_C`、`CTRL_D` 且不得重複。語言層預設 `[CTRL_C]`，出貨 `prpl-template` 明列 `[CTRL_C]`。template 省略或 `null` 取預設；target 省略或 `null` 繼承 template；明確清單完整取代繼承值。`[]` 不送按鍵，未恢復時仍回 `PROMPT_TIMEOUT` 並轉 `ATTACHED`；一般 recovery 一律使 deferred human 輸入失效。只有清單明列 `CTRL_D` 才會送 Ctrl-D，避免預設將已登入 shell 登出。未知鍵名、重複或非 list 時載入失敗。boot quiet window、passthrough 與 bare human 來源的既有例外不變。

### 13.3 Platform 行為

**`platform=shell`**：generic Linux login。可使用 `user_env` / `pass_env` 做帳密。帳密解析採用 **per-session 隔離**：在每次 session attach 時，`crates/sw-core/src/session_auth.rs` 的 `resolve_session_auth()` 會從 `env_file` 解析帳密（自行解析，不 fork shell），不同 COM / template 可用不同的 `env_file` 指向不同帳密。查找順序為：`env_file` 內的 key → daemon 環境變數 fallback → `username` 欄位。相對路徑會以該 YAML 所在目錄（即 daemon 的 profile-dir，systemd-system 為 `/etc/serialwrap/profiles/`、其他模式為 `~/.config/serialwrap/profiles/`）解析。若 profile 沒有宣告 `env_file`，帳密仍從 daemon 的環境變數讀取（向後相容）。若裝置 login prompt 會帶 hostname（例如 `orangepi3 login:`），建議 `login_regex` 使用 `(?mi)^.*login:\\s*$`。若裝置已自動登入並直接出現 prompt，daemon 會略過 login 流程，直接做 `ready_probe`。

**帳密解析狀態與 `CREDENTIALS_UNRESOLVED` 終態（#140）**：`resolve_session_auth()` 除回傳 `SessionAuth` 外，另回一個 `AuthResolution`，其 `reason` 為 `ok` / `env_file_missing` / `env_file_unreadable` / `key_absent` / `not_configured` 之一，並帶「實際解析到的 env_file 絕對路徑」。只要 `username`／`password` 皆非空即為 `ok`（即使 env_file 缺失、只要 `os.environ` 補齊亦然，避免誤擋可用帳密）。當 profile **宣告了帳密來源**（`user_env`／`pass_env`／`env_file` 任一）但 `reason` 非 `ok`（帳密為空）時，login 流程 **不對** `Login:`／`Password:` 送空字串，session 標 `last_error=CREDENTIALS_UNRESOLVED`（與「板子尚未到 login prompt」的 `LOGIN_REQUIRED` 區分），且此為明確終態——自動 reprobe 不再反覆送空帳密，需操作者補帳密後手動 `session attach`／`recover`（或重啟 daemon 重讀 env_file）才重試。進入此態時 daemon 輸出一次 log + WAL 警告（去重），內含 env_file 實際解析絕對路徑與 `reason`，**絕不含帳密值**。profile **未宣告**帳密來源（`not_configured`）者行為完全不變（既有 passwordless/auto-login 路徑不受影響）。

**`platform=bcm`**：Broadcom 原生平台（如 BCM968575）。登入後 target 進入 BCM CLI shell（`>`），需再執行 `post_login_cmd`（通常是 `sh`）才進到 Linux shell（`#`）。`timeout_s` 建議加大（15s+），因 Broadcom 登入流程較慢。

**login FSM 硬化（issue 174）**：`login_fsm::finalize_ready` 送出 `post_login_cmd` 前，先以 `login_fsm::matches_login_or_password` 檢查 rx tail 是否命中該 session 的 `login_regex` / `password_regex`——命中就代表 `prompt_regex` 誤配（例如 BDK login banner 的 `#####` 裝飾線、CEVENT 洪流誤配成 prompt）、`_probe_prompt` 假成功、整段 `_maybe_login` 被跳過，此時**絕不**把 `post_login_cmd` 當帳密送進 login prompt，直接回可行動的 `LOGIN_REQUIRED`。同一檢查也用於**失敗分流**：`POST_LOGIN_CMD_TIMEOUT`／`READY_NONCE_TIMEOUT` 逾時後，若 rx tail 已回到 login/password prompt（憑證錯導致板子重印 `login:`，或前述 guard 仍漏接），改回 `LOGIN_REQUIRED`，不再與「登入成功但指令無回應」擠同一個 timeout 碼；`LOGIN_REQUIRED` 依既有原則永不被 RX_FLOOD 反分類遮蔽（login prompt 可見＝可行動）。所有 login FSM 失敗碼（`login_fsm.LOGIN_FSM_DETAIL_ERRORS`：`LOGIN_REQUIRED`／`LOGIN_PROMPT_TIMEOUT`／`*_PROMPT_TIMEOUT`／`POST_LOGIN_CMD_TIMEOUT`／`READY_NONCE_TIMEOUT`／`USER_ENV_MISSING`／`PASS_ENV_*` 等）在 `transport_stall::refine_probe_failure`（attach/recover/reprobe/自動登入共用的單一 choke point）未被翻轉為 `TRANSPORT_STALL` 時，`last_error_detail` 會帶上失敗當下的 rx tail（`clean_text()` 去控制碼／ANSI 後取最後 300 字元），取代舊行為恆為 `null`。出貨 `brcm-template` 的 `prompt_regex` 亦已錨定行首並排除連續 `#`/`>` 裝飾線（見 §13.2 範例），可用 `serialwrap profile test --profile <name> --sample <file>` 離線驗證 prompt/login/password/bootloader regex 對一段真實 console 文字的匹配結果，不必上板試錯。

**Rust 0.5.1 差異（BC-11）**：Python 0.4.x 的 `PROMPT_UNAVAILABLE` 仍為 `last_error_detail=null`。Rust 0.5.1 僅在真正 probe 已送出且失敗、probe 前後 raw RX 計數皆為零，且 session 自 attach 起沒有 RX 歷史時附方向提示；取消或 TX 拒絕不附提示。這是 detail 差異，不改 `last_error`、狀態或自動重探資格。提示把收發方向與可能原因分開，零 RX 不足以判定接線、鮑率或 USB 原因，也不證明 DUT 收到了 host TX。

**Rust 0.5.2 差異（BC-26）**：Python 0.4.x 的登入流程等待 prompt／login／password 只比 RX 視窗原文；原文保留 CR，所以自訂 profile 常見的 `(?m)^host login:[ \t]*$` 遇到 `host login: \r\n` 或 `\r\r\n` 比不到而逾時，prompt 後面換行再接一行 log 時行尾錨定的 `prompt_regex` 也比不到（issue 356、issue 361）。Rust 0.5.2 起，登入流程經 `wait_regex`／`wait_regex_from` 的每一個等待（初次 probe 的 prompt、login、password、密碼後與無密碼時的 prompt、`post_login_cmd` 後的 prompt、READY 的 nonce（預設 `ready_probe` 自 BC-53 起另有規則，見下方）與 prompt、console unlock 的空行 probe 與送出 secret 後的 prompt），先比「同一起點之後的視窗文字經 `clean_text` 清理後」的結果，再比原文，任一命中即命中；清理不越過起點，原文仍是退路（明寫 `\r` 的 regex 照常命中）。範圍只限登入流程的等待，file transfer 的等待、`matches_login_or_password`、READY prompt 證據的觀察不變。影響：自訂 profile 用 `[ \t]*$` 收尾也能比到 CRLF 行尾；以多行模式（`(?m)`）行尾錨定的 regex，在 prompt 或 login 提示後換行接 log 時不再錯過。**限制**：非多行的 `$`（例如出貨 shell 範本的 `.*[$#] $`）只認視窗尾端，prompt 之後只要還有 RX 就比不到；log 接在 prompt 同一行時，任何行尾錨定的 regex 仍會錯過。這兩種情況見下方 BC-31～BC-33。**副作用**：清理後的比對對象是整段等待視窗（自最後一次清空或指定起點起），行尾錨定的 regex 會命中其中任一完整行，不再只認最後一行；因此 READY probe 前已印出的 prompt 行可滿足 READY 的 prompt 步驟（probe 收到兩次 prompt、送出 READY probe 後只收到 nonce，Rust 進入 READY，Python 為 `READY_PROMPT_TIMEOUT`），送 `post_login_cmd` 前的 CLI prompt 行（如 bcm 的 `CM> `）可滿足其後的等待（Rust 接著送 READY probe，Python 為 `PROMPT_UNAVAILABLE`）。此為擁有者在已知上述副作用下的決定。

**Rust 0.5.2 差異（BC-31、BC-32、BC-33，issue 361）：console 持續印 log 時的登入**：Python 0.4.x 與 BC-26 都只看「等待者醒來那一刻」的視窗，prompt 被緊接的 log 蓋過就逾時；自動重探又要求 RX 靜默 3 秒，log 不停時永遠不觸發。Rust 0.5.2 起加上三條規則，都不改 nonce 判定、BC-26 的比對、file transfer 與命令完成判定：

- **發布邊界（BC-31）**：prompt、login、password 的等待，除了目前視窗，也逐一評估「每次 RX 發布結束時的視窗狀態」，比對方式與 BC-26 相同，任一狀態命中即命中。所以 prompt 與 log 分兩次收到時（同行或換行都算），即使兩筆都已進視窗也不會錯過；所有範本適用，包括只認視窗尾端的 `.*[$#] $`。只看這一步開始之後的內容：初次 probe 從清空視窗起算，login 沿用同一輪初次 probe 的起點（login 提示通常在 probe 等 prompt 的期間就出現），其餘從這一步的 TX 送出前起算，password 即送出帳號之前。READY 步另要求 nonce 已經出現，之前的狀態不採用。這一步 TX 的回顯行、符合 `bootloader_prompts`（未設定時用內建清單）的行、human 輸入那一行的剩餘文字都不採用。login 步另不採用已登入紀錄（同一行的 `login:` 之前有獨立單字 `last` 或 `failed`，例如 `Last login: `）；login 與 password 步的提示之後若已出現 shell prompt，也不採用那個提示，帳號與密碼都不送。判斷只看提示所在行的換行（LF）之後：有某一行在目前視窗或之後任一次發布結束時符合 `prompt_regex`，就算出現 shell prompt；提示同一行後面的 log（包括以 CR 重畫的內容）不論內容都不算。最多保留最近 1024 次發布。
- **READY 的 nonce 輸出行（BC-32）**：只用於預設的 `ready_probe`（`echo __READY__${nonce}`）。送出 probe 之後，出現一個內容恰好等於 `__READY__<nonce>` 的完整行，而且緊接的下一行以符合 `prompt_regex` 的文字開頭時，READY 的 prompt 步驟成立，後面可以在同一行接著 log。下一行帶 nonce、以 bootloader prompt 開頭，或 probe 之後有 human 輸入時不適用。
- **log 不停時的自動重探（BC-33）**：session 停在 `ATTACHED`，`last_error` 為 `READY_PROMPT_TIMEOUT`、`POST_LOGIN_CMD_TIMEOUT`、`BCM_PROMPT_TIMEOUT`、`SHELL_PROMPT_TIMEOUT`、`PRPL_PROMPT_TIMEOUT`、`LOGIN_PROMPT_TIMEOUT` 或 `PROMPT_UNAVAILABLE`，而且失敗之後 RX 一直沒有 3 秒的空檔時，滿 `max(30 秒, timeout_s)` 就不等靜默直接重探。每次失敗都重新計時，同一段連續失敗最多 3 次，計入 10 次總預算；到 `READY` 或 RX 靜默滿 3 秒才算另起一段。用完後回到原本的「RX 靜默 3 秒才重探」。human 最近有輸入、boot quiet、開機證據等待、`reprobe_exhausted`、`CREDENTIALS_UNRESOLVED` 與 passthrough 的既有限制全部保留；`RX_FLOOD`（10 秒內收到 20,000 bytes 以上）與 `READY_NONCE_TIMEOUT`（issue 480）仍要等靜默，不走這條不等靜默的路徑。另外，有 human 行在途、有尚未按 Enter 的半行（console 已離線也算），或 agent 的 interactive lease 未到期時不重探；規劃之後、第一個 TX 送出之前會再查一次 human 行與半行，在途就取消。被擋下或取消都是零 TX，不計次數，也不重新計時，結束後照一般條件重探。
- **console unlock profile 不適用**這三條規則：解鎖流程本來就要求 RX 靜默。動態偵測選範本的那一次 probe 也不變。

已知限制：

- `prompt_regex` 有行尾錨點的範本（出貨 brcm、op3 與自訂 `…$`），prompt 與 log 在**同一次收到、同一行**時，初次 probe、密碼後與 `post_login_cmd` 後三步仍會逾時；prpl、Speedport 這類沒有行尾錨點的範本不受影響。出貨 op3 範本的 `.*[$#] $` 在同一次收到的「換行接 log」也一樣（READY 步除外，見 BC-32）。這時靠 BC-33 恢復，但重探可能再遇到同樣的情況，3 次都失敗後就要等 RX 靜默，或人工執行 `session recover`。
- **human 行沒有結案時不會自動重探**：人手動登入之後，prompt 若被同一行的 log 蓋住，human 行不會結案，BC-33 就一直不重探，要執行 `session recover`。
- **沒按 Enter 的半行最多保護 60 秒**：RX 靜默 3 秒後的重探會等到最後一次送出後 60 秒（BC-57，Rust 1.0.0 之後的版本；見 §9.3），之後照舊送出空行，留在板子上的半行會被執行。半行在 `ATTACHED` 期間可能一直清不掉（例如開機時按過鍵），一直等下去會讓 session 永遠進不了 `READY`。1.0.0 以前（含）與 Python 0.4.x 只保護持有 human lease 的 console。
- **login／password 提示之後的 log 可能讓這一次登入不成立**：提示換行之後的 log 行，剛好在 `port # ` 這種符合寬鬆 `prompt_regex` 的地方切成兩次收到時，會被當成 shell prompt，這一次就不送帳號或密碼。這是刻意的取捨：寧可這次不登入，由 BC-33 重試，也不把帳號密碼送進可能是 shell 的地方。反過來，提示換行之後的 shell prompt 若和同一行的 log 在同一次收到，行尾錨定的 `prompt_regex` 認不出來（同第一點），提示仍會被採用。
- **含環視等構造的自訂 `prompt_regex` 或 `bootloader_prompts`**：READY 步比對 nonce 輸出行的下一行時，只看該行前 4096 個字元。受影響的是 `$`、`\Z` 以外還帶環視、`\b`、反向參照、條件式、原子群組或佔有量詞，錨點不在最後，或能匹配空字串的 regex；出貨範本都不受影響，整行參與判定。
- **寬鬆的 `prompt_regex` 可能提早命中**：發布邊界可能落在 log 行的中段。`brcm-template` 會把停在 `[ 6.0] a->` 的半行當成 prompt，`op3-template` 會把停在 `port # ` 的半行當成 prompt，`post_login_cmd` 或 READY probe 因此可能提早送出；後面的 nonce 與 READY 步仍會把關：開機途中會多送 `sh` 與一行 `echo`，但不會判 `READY`（BC-53）。自訂 profile 應從行首錨定並寫出主機名稱等可辨識的文字，可用 `serialwrap profile test` 離線驗證。
- **READY 可能略早於真正的 prompt**：nonce 輸出行與 prompt 之間插進一行 log，而這行 log 的開頭剛好符合寬鬆的 `prompt_regex` 時，READY 會比 prompt 早一點成立。此時 shell 已經執行過 `echo`，影響是第一筆命令可能比 prompt 早送出。

要查每個登入步驟是哪條規則命中，以 `SERIALWRAP_LOG_LEVEL=DEBUG` 啟動 daemon；stderr 會對每個等待輸出一行 `DEBUG session COM0 login_prompt_match step=ready_prompt rule=after_nonce_prefix publications_lost=false`。`rule` 為 `window`（目前視窗）、`boundary`（BC-31）、`after_nonce_prefix`（BC-32）或 `none`（逾時）；`publications_lost=true` 表示發布次數超過保留上限，有狀態沒有評估到。這些行不含 console 內容，預設不輸出。

**READY 必須看到 probe 的輸出（BC-53，issue 467，Rust 1.0.0 之後的版本起）**：板子開機途中還沒有 shell，主控台只會回顯，較早的核心訊息又可能符合寬鬆的 `prompt_regex`，以前會因此提早判 `READY`。現在使用預設 `ready_probe`（`echo __READY__${nonce}`）時，只有回顯不算，要看到 shell 印出的 `__READY__<nonce>`；回顯被終端折行，或被核心訊息從中間切開，仍算回顯。主控台沒有回顯時，輸出接在同一行的 prompt 或訊息後面也算；輸出前面的文字含 `echo`，或同一行以 `o ` 結尾時，分不出是不是回顯，這一次不算。逾時仍只有回顯時回 `READY_PROMPT_TIMEOUT`（可自動重探），尾行是 bootloader 提示時照 BC-37 收斂；回顯和輸出都認不出來時仍回 `READY_NONCE_TIMEOUT`；issue 480 之後（Rust 1.0.0 之後的版本起），ATTACHED 的 `READY_NONCE_TIMEOUT` 也會在 RX 靜默滿 3 秒後自動重探（退避 2～15 秒、最多 10 次，`DETACHED` 不重探，Python 0.4.x 不變）。console unlock 不變。

- **主控台沒有 `echo` 命令時，要自訂 `ready_probe`**：以前只憑回顯就會成為 `READY`，現在不會。自訂 `ready_probe` 照舊以 nonce 出現為準，回顯也算，例如 `show ${nonce}`。
- **輸出行被 log 從中間切開時**，這一次不成立，由自動重探再試。

**`platform=prpl`**：prplOS 平台。`prompt_regex` 可匹配 prompt prefix，例如 `(?m)^root@prplOS:.*# `。未知 prefix 只有在最後一行以 `[#$>%][ \t]*` 結尾且 regex 實際 match 範圍不含 `=>` 時才依固定啟發式完成；其他候選保留輸出並回 partial，human pending 規則不變。`ready_probe` 保持最小 `echo __READY__${nonce}`。

**`platform=passthrough`**：不做 `ready_probe` / login 流程（SC-35）。daemon 只建立 UART bridge 與 console PTY，attach 零 TX（已選定的 profile；動態偵測仍先送一個 `\n` 探測）停在 `ATTACHED`，由 human console 觀察設備型態；連續 30 秒沒有 RX 即自動升 `READY`（`PASSTHROUGH_READY_QUIET_S`），之後 `cmd submit` 可用，完成條件見 `docs/command-completion.md`（建議帶 `--completion-regex`）。

### 13.4 裝置識別

`device_by_id` 支援兩種穩定路徑：

- `/dev/serial/by-id/...`：基於 USB descriptor，但若多張板使用同款晶片（如 CH340）會完全相同
- `/dev/serial/by-path/...`：基於物理 USB port 路徑，不隨列舉順序變動，同款晶片也能區分

若遇到同晶片無法區分的情境，建議改用 `by-path`。

### 13.5 Auto-detect Template（自動偵測）

當 DeviceWatcher 偵測到新 UART 裝置且無任何 explicit target 綁定匹配時，daemon 進入自動偵測流程。

**觸發條件**：
- 裝置的 `by_id` 路徑不在任何已建立 session 的 `device_by_id` 中
- 也沒有 DETACHED session 可重新綁定（Rust 0.5.3 起只計動態 session 與從未綁定過的佔位 YAML target；真實裝置宣告的 YAML target、已有 binding override 的 YAML target 離線時不被占用，見 §8.4，BC-34）
- `templates` 列表非空（由 `load_profiles()` 從 YAML `profiles` 區段載入）
- 現有 session 總數未達 `max_sessions`

**偵測流程**（`session_manager.rs` 的 `detect_template`；已 pin 或已有 sticky 記錄的裝置直接用該 profile，不偵測）：

1. 用預設 UART 參數（115200/8N1）開啟序列埠
2. 丟棄已收到的舊資料並送 `\n`
3. 等待 3 秒收集 UART 輸出
4. 停在 bootloader prompt → 不選 template，改走 fallback
5. 依序嘗試各 template（略過 passthrough 與設了 `console_unlock_env` 的）：
   - **prompt_regex 匹配** → 立即選定此 template
   - **login_regex 匹配** → 記錄為候選
6. 若有 login_regex 候選 → 選定第一個匹配的 template
7. 全不匹配 → 使用 passthrough fallback

**動態 session 建立**（`SessionManager` 的 `attach_dynamic`）：

1. 偵測成功或 fallback 後，呼叫 `session_from_template_locked` 建立新 session
2. `next_dynamic_com` 分配 COM 編號（COM0, COM1, ...，跳過已用的）
3. session_id 格式為 `{profile_name}:{COM}`
4. 正式 bridge 沿用偵測時開啟的同一個 handle，不關閉重開，只重新套用選定 template 的 UART 參數
5. 繼續 login/ready 流程

**設計決策**：
- 偵測選定的 profile 到達 READY 後記住（sticky），下次直接使用；停在 fallback 的不記，下次重新偵測
- passthrough 永遠是最後 fallback，不會被 `prompt_regex: ".*"` 搶先匹配
- profiles 定義順序決定偵測優先級 → 把 specific（prpl/bcm）排在 generic（shell）前面
- `max_sessions` 預設 16，超過則 log warning 並忽略新裝置

### 13.6 不斷線重讀 profile（Rust 0.5.3，issue 182）

`serialwrap daemon reload` 對應 RPC `daemon.reload`，無參數。來源固定為 daemon 啟動時的 `profile-dir`，不含外層的 `config.yaml`，不更動監管模式或 daemon 執行檔。舊 daemon 回 `METHOD_NOT_FOUND` 時，CLI 保留錯誤碼、加上升級訊息，exit 2；不自動重啟。

只有 SessionManager 擁有不可變 catalog（templates、merged targets、上限、來源 refs）與單調遞增世代。啟動世代為 1；成功 reload 加一。`health.status`（CLI `daemon status`）選填欄位：`profile_generation`、UTC `profile_loaded_at`、`profile_refs`；每個 ref 有完整 `path`、整數奈秒 `mtime_ns` 與 SHA-256 `digest`。無 reload 也回報初次快照，無 profile 時 refs 為空。摘要不包含 YAML 內容或帳密。

重讀依序取得排隊資格，讀檔、解析與樣式編譯不持有 session／catalog 鎖。檔案集合、mtime 與內容經兩次讀取核對；壞 YAML、無效 reference／regex、讀取期間消失或改寫都回 `PROFILE_RELOAD_INVALID`（`file`、`reason`）。已載入的檔案被移除也拒絕。全部成立後在 ownership 臨界區重新核對 session，新增 DETACHED target 並一次交換。新 target 受 `max_sessions` 限制；actor 建立失敗會撤銷新增列。所有新增 actor 成功才登錄 YAML alias；不送 presence，裝置日後出現時走既有熱插路徑。一次新增多筆 target 時，交換期間 `alias.list` 可能短暫只看到部分新 alias（已知 Low 限制）。`profiles` 支援與啟動 loader 相同的 mapping 或具名清單，`defaults` 仍須為 mapping。reload 不開 UART、不取得 lease、不送 TX，不修改既有連線世代、capture、背景命令或 RELEASED／FLASHING 狀態。

主要用途是不斷線套用改過的 template。新增 target 只支援板子尚未插上的情況：宣告裝置（包含掃描已知的任何別名、實體路徑）不在裝置表、沒有 session 或動態預配擁有它、COM 未被使用或預配，且 alias 未指派給任何裝置或 session（含離線持久化指派），才接受。所有占用條件與新增／交換都在同一個 ownership 臨界區檢查。任一不成立，或既有 target 的 COM／原始裝置宣告被更改或刪除、重複 COM／裝置宣告，回 `PROFILE_RELOAD_CONFLICT`，附 `conflicts[{session,reason,files}]`，catalog 不變。不得藉 reload 自動接管既有 owner。在線板要換 template 時，改用 `session pin`＋`session clear`；要讓新增 target 生效則重啟 daemon。後兩種操作會中斷相應連線，請按目標安排。

新設定只於 targeted clear 收尾，或沒有連線的 attach／recover 套用；已有連線的 attach／recover 不宣稱已套用。clear 會中斷所選 session。fallback 重新偵測，命中時依來源與 template 內容／世代重物化（同名也更新），完成才標記新世代；未命中則保留 fallback，並更新 self-test 建議所用的 template 快照；pin 依名稱取新 template（同名 revision 仍更新）；detected／sticky 維持既有 materialized profile；YAML target 依相同 COM／裝置 owner 找新 merged template。手動離線 attach 在第一次開埠前也先解析目前世代，RELEASED 的 binding override 保護維持。attach 作業攜帶開始時的 catalog；PROBE／正式 bridge 提交前檢查世代，過期的未交付 handle 確認關閉後以新 catalog 重試，沿用原請求全部選項（含 holder 預查與 force）；`force:false` 且已知有 holder 時，不進入序列埠後端開埠。已交付 bridge 的登入持續使用其既有 materialized profile，不混用新 catalog。

重讀與 alias 指派會序列化，既有離線指派及仍有效的自動 alias 不會被覆寫。任一 session 正在暫定偵測窗口（新 template 已重物化，bridge 尚未提交且尚未宣告 attach 失敗）時，整批回 `PROFILE_RELOAD_CONFLICT`；`conflicts` 列出該 COM 與「正在重新偵測 profile，完成後再重讀」，設定與世代不變。窗口檢查與設定交換在同一個 ownership 臨界區；提交、失敗、取消、session 移除或 actor 結束都會關閉窗口，完成後可再重讀。重物化之前若世代已變，依新設定重新偵測；未命中仍保留原 fallback。

驗證由 `crates/sw-daemon/tests/profile_reload.rs` 承擔 L1～L9（含真 daemon 組裝／原生 RPC、記憶體 DUT、human console 與 capture），CLI 舊 daemon 行為見 `crates/sw-cli/tests/mgmt_daemon.rs` 的 `l9_reload_old_daemon_has_explicit_message_exit_and_no_spawn`。這不是實體 UART 或原生 Windows 驗證。

## 14. 驗收標準

- line mode 命令完成後 `stdout` 正確回填
- 含 `\n` 的命令在 submit 時被拒絕，回傳 `CMD_CONTAINS_NEWLINE`
- background mode 可用 `result-tail` 取得後續 chunk
- background capture 建立前的 `result-tail` 回傳 `from_seq=0, last_seq=0` sentinel
- prompt timeout 後 `result-tail` 仍可查 terminal status / error_code 與已緩衝 chunk
- 未指定 `completion_regex` 時，tail completion candidate 包含最後一行從行首起的
  非空 prompt regex match（完整匹配或 prefix）、snapshot 尾端完整等於 epoch 內已知
  prompt 字面，或 profile 可辨識的純符號短 suffix。完整字面 evidence 優先；沒有
  evidence 的行首 prefix 只在最後一行符合 `[#$>%][ \t]*$` 且 regex 實際 match 範圍
  不含 `=>` 時，才以行首完成並裁切。此固定尾端集合是啟發式，不是 prompt 身分證明，
  no-echo 與剛好匹配整段片段也套用相同條件。缺少條件的候選回
  `PROMPT_TIMEOUT`／partial／NONE，保留 stdout、零救援且 READY 不降級；無 human
  且無候選則維持基線 recovery。無 echo 且無 human 時不要求既有 evidence；同行
  suffix 裁切只套用已確認本命令 echo。
- `_recover_after_failure` 成功恢復 prompt 時回 `ok: true`（含 `PROMPT_TIMEOUT_RECOVERED`）
- `expected_duration_s` 可延長前景命令總期限（靜默上限 `min(timeout_s, 30s)` 不變）
- interactive lease 可建立、送 key、關閉
- 多 console attach 可同時收到 RX
- human input 在 line-buffer 模式下經 broker 排隊；raw interactive 模式直接透傳 UART
- 裝置 real_path 變更時會 reattach
- `self_test` 可區分主要故障類型
- `recover` 會先對 `ATTACHED` bridge 做 re-probe；`READY` 依 profile 的 `timeout_recovery_keys` 送鍵（預設只送 `Ctrl-C`，`[]` 不送鍵）
- agent 明確 reboot 後可重新回 `READY`
- `file.push` / `file.pull` 可完成 base64 分段傳輸與 md5 校驗
- README / spec / CLI 命名一致
- Docker smoke flow 可用同一個 image 起兩個 container，並透過 `--endpoint tcp://<container-name>:7777` 成功完成 `daemon status` / `session list` / `cmd submit`

## 15. 使用建議

- human / operator：
  - `session self-test`
  - `session recover`
  - `minicom`
- agent：
  - `command.submit`（長命令加 `expected_duration_s`）
  - `command.get`
  - `command.result_tail`
  - `file.push` / `file.pull`（取代 inline base64 / heredoc workaround）
  - interactive 類走 `session.interactive_*`
- 稽核：
  - `log tail-raw`
  - `wal export`

## 16. 非目標

以下不屬於本版：

- 再次引入 tmux / pane marker
- 允許 broker 外部直接寫 `/dev/ttyUSB*`
- 將 raw WAL 降格為非權威資料

## 停止診斷與復原（issue 228）

### RX STALL 與停止卡住的界線

`TRANSPORT_STALL` 是確認 TX 後沒有 RX 的疑似傳輸異常；靜默的 DUT 也可能符合條件，不能單憑此判定 USB/IP 或核心故障。先核對 session、裝置身分、供電與線路，透過 broker console 觀察；確定無人使用且需要重置時才依前述 `device usb-reset` 程序操作。重置後須確認同一 by-id 已重新列舉、session 與 `last_error` 恢復，不能把「完成重置」當成「已恢復」。

停止卡住則指停止要求後行程仍未結束。WSL2 的 USB/IP 異常可能在 `exit_group` 關閉 tty 時卡於 `usb_kill_urb` 等核心等待。D 代表不可中斷等待，不單獨證明 USB 根因；等待解除前再送 SIGKILL 無效。0.5.x 已在既有五秒停止預算內明確關閉每個 UART，逾時列出未收斂 session 並以 1 結束；核心 close 或最終退出仍可能卡住，userspace 無法根治。

### 唯讀診斷與限制

Rust CLI 在 systemd `service stop`／`restart` 失敗及其 `daemon stop` 轉送路徑、既有 Windows 停止等待逾時、on-demand restart 的既有退出等待逾時，附加選填 `stop_diagnostics` 陣列。每項含 `pid`、`status`（`observed`／`stopped`／`unavailable`）、`state`、`wchan`、`sigkill_sent`、`unavailable` 原因及 `message`。未知值為 null，不猜測。讀 `/proc/<pid>/status` 與 `wchan`，結尾再確認 status；途中消失或 Z／X 視為已停止。這是診斷快照，原失敗回應與結束碼仍保留，不把監管停止失敗改成成功。

`sigkill_sent=true` 僅表示 SigPnd 或 ShdPnd 存在 SIGKILL 位元；否則為 null（未知），不是 false。沒有讀取 journal、沒有永久訊號歷史，也不因 unit 設有 SendSIGKILL 就推定實際已送出。wchan 為 0、權限不足、proc 不可用及原生 Windows 均明確降級；不增加依賴、重試、等待或 kill。systemd 停止前以 proc 命令列確認 daemon，再從 cgroup 的葉節點 `serialwrap.service` 與所選 system／目前使用者的 user manager 範圍辨識目標；無參數 ExecStart 也適用，不以 CLI 的 `--socket` 選取另一個 daemon。只接受 v2 或 v1 的 systemd 階層；無法證明 unit／scope 歸屬時回 unavailable。不另查 systemd MainPID、不增加命令逾時。

停止前保留 PID 與 stat 的 `start_ticks`；systemd 停止後及 on-demand restart 逾時的快照前後都核對世代。PID 被重用表示原行程已停止，不讀新行程的 D state 作為舊 daemon 證據；世代缺失、權限不足或格式無法解析時明確降級。快照不是核心原子快照，不保證診斷完成後行程狀態仍相同。

`doctor` 的 `single_daemon` 將 D 且 pending SIGKILL 的殘留獨立列出，不將它算入一般多開。退出中的 Rust daemon 即使 cmdline 已清空，comm 仍為 serialwrapd 時也能辨識。只有 D、沒有 pending SIGKILL 不足以宣稱停不掉；名稱已不可辨識的舊 Python 行程可能無法發現。on-demand `daemon stop` 沿用 Python 基線，只回停止 RPC、不等待 PID 消失，故無新增退出診斷時點。

### 復原步驟與尚未實測項目

1. 保存診斷中的 PID、state、wchan 與 SIGKILL 證據，確認是 RX STALL 還是停止卡住。不要反覆 kill、另起 daemon 或讓外部工具直接開啟 UART。
2. 若確認為 WSL USB/IP 異常，由 Windows 擁有者確認正確 BUSID 與裝置，再執行 `usbipd detach --busid <BUSID>`；確認 Windows 裝置重新列舉，對已正確 bind 的裝置執行 `usbipd attach --wsl --busid <BUSID>`。回 WSL 確認相同裝置的 by-id／by-path、殘留 PID 是否已退出及 session 狀態；重新列舉不保證核心等待一定解除。只有確認舊行程退出後才依原監管模式重啟服務。
3. 若仍無法退出，保存所有 WSL 工作後由 Windows 執行 `wsl --shutdown`。它會關掉所有 WSL 發行版及其中的行程，影響其他專案與服務；恢復 WSL 後重新 attach USB、核對裝置與服務，不保證每種 USB/IP／驅動異常皆可由此修復。

本項只以假 proc 與假監管器測試 D／Z／R、消失及權限錯誤。真正 USB/IP 異常不在測試範圍；detach／attach、實體重新列舉、wsl shutdown 及原生 Windows 均尚未實測，不能將交叉編譯當成硬體復原證據。

## Windows USB 排除與 WSL 交接（SC-41，issue 322）

U8 取代 U2 的查詢時機限制：有有效的 `windows.exclude_usb` 設定時，每次掃描取一次在場 PnP instance 清單（單次系統清單查詢），以不分大小寫的集合比較；清單改變就重新反查候選 COM 的 USB 身分，相同才沿用快取（含未知身分）。新 COM 出現仍須反查。同號 COM 由 A 換為 B，即使中間沒有空快照，下一次掃描也套用 B 的規則。PnP 清單查詢失敗時丟棄舊身分，本輪依 U4 保留接管，恢復後重建快取；沒有設定時依 U6 不增加任何 PnP／USB 查詢。

Rust Windows daemon 的 `config.yaml` 新增選填 `windows.exclude_usb` 清單，啟動時讀取；每筆為非空 mapping，只接受 `vid_pid`、`serial`、`location` 非空字串，VID:PID 固定四位十六進位加冒號再四位。無效項整筆忽略並 WARNING，`doctor` 的裝置項透過 `usb_warnings` 揭露。值大小寫不敏感、同筆 AND、多筆 OR；沒有此鍵不改變接管集合。設定修改須重新啟動 daemon。

PAL 純函式 `read_usb_identities(RegistryView)` 先經同一 seam 的 `present_instances()` 核對目前在場的 PnP instance，再由 `Enum\USB`、`Enum\FTDIBUS` 的 `Device Parameters\PortName` 反查 COM，回傳 VID:PID、完整 instance 與可選序號、位置（`LocationInformation`）。FTDI 通道序號只在 USB 父 instance 唯一可核對時採用；CH340 等位置型 instance 不當作硬體序號。離線 instance 的歷史 PortName 不採用；在場清單無法讀取時全部視為未知。同一 COM 有衝突的在場 instance 時不猜測。Windows 原生以 System32 的 cfgmgr32 `CM_Get_Device_ID_ListW`（PRESENT）讀取清單，不新增相依、不開 COM。USB 快取含查不到的結果，PnP 在場集合改變或新 COM 出現才掃 USB 樹；COM 消失時移除，集合相同時沿用快取。

`WindowsUsbFilter` 供 daemon 與 doctor 共用：共用 `RuntimeConfig.windows_device_excludes` 依平台能力合併 exclude_coms 與 serial_console 兩端，原有藍牙與有效 COM 排除後，再套 USB 規則；匹配者在送給 watcher／manager 前即被移除，因此自動接管路徑不開埠、不建立 session。查不到識別（含權限、非 USB、歧義）依 U4 保留自動接管；要求的序號或位置缺值即不匹配。`session.list` 對可辨識裝置附帶選填 `usb: {vid_pid,instance,serial,location}`；doctor 裝置項加 `usb_devices`、`usb_unknown`、`usb_excluded`、`usb_warnings`、`usb_identity_note`。SERIALCOMM 讀取失敗仍回報獨立解析的 `usb_warnings`。非 Windows 不增加這些欄位；沒有新增 CLI／RPC 方法或錯誤碼，Python 0.4.x 與 CLI help golden 不變。

交給 WSL：Windows 仍持有時先 `device release --selector <Windows-session>`，設定排除並重新啟動 Windows daemon，再 `usbipd attach --wsl --busid <BUSID>`。還給 Windows：`usbipd detach --busid <BUSID>`，移除相應排除並重新啟動 Windows daemon，再對保留的 RELEASED session `device attach --selector <Windows-session>`；沒有舊 session 的新裝置可自動接管。已排除、未建立 session 者不必先 release。

Windows 原生登錄、真實 USB 拔插及 usbipd 交接尚未驗收；Linux 假登錄測試與 Windows target 編譯不能替代實跑。


原生只讀案例分為一般格式檢查與 `cap_windows_usb_adapter__u2_known_usb_adapter_identity`。後者位於不依賴 `test-fakes` 的 `i322_usb_native.rs`，屬獨立 `windows_usb_adapter` 能力，不會被既有 `windows_native` gate 選中；點名時以 `--ignored --exact cap_windows_usb_adapter__u2_known_usb_adapter_identity --list` 確認恰好收集一項。`win-runner.sh` 轉送兩個 USB 硬體參數。後者平時不執行，須先設定 `SW_TEST_USB_COM` 與 `SW_TEST_USB_VID_PID` 後明確執行；缺能力即失敗，不以空 map 通過，先確認指定 COM 存在、VID:PID 相符，再檢查 instance 格式。兩者都不開埠；USB 重插、同號換板與 usbipd 交接仍需另行驗收。

## SC-40：依裝置固定 TCP console 埠（Rust 0.5.3，issue 280）

`config.yaml` 新增 `windows.console_ports: {<by_id>: <port>}`，Windows key 為實體 COM 名，與 broker 的 session COM 編號無關。此設定同樣適用 POSIX 的 TCP console 後端；PTY 後端不使用。

| 規則 | 行為 |
|---|---|
| P1 | port 僅接受 1024～65535 的整數，不接受字串、布林或浮點數。格式錯誤、重複 port 的所有相關筆目、與實際 daemon RPC port 衝突的筆目不採用，各記 WARNING；doctor 與 daemon 共用 endpoint parser（包含大寫 TCP scheme），逐筆指出。其他有效筆目繼續使用。 |
| P2 | 有效設定綁指定 port；未設定維持隨機 port。地址固定 127.0.0.1，不接受外部介面地址。 |
| P3 | 指定 port 綁定失敗（含占用或系統保留）就退回隨機 port，每個 session listener 只記一次 WARNING。session.list 的 console_port_configured 為原設定整數、console_port_fallback 為是否退回、console_port_error 為失敗原因（成功時 null）；console_port_endpoint 為 listener 實際端點，RELEASED 也保留（既有 console_endpoint 維持 null）；指定與隨機 bind 都失敗時仍保留三個診斷欄位，console_port_endpoint 為 null，原因包含兩次失敗，下次 attach 成功更新診斷。doctor 的 console_ports 檢查失敗時列出原因與端點，沒有端點時明示「尚無 listener」；拿不到 session 清單時不能宣稱綁定成功。 |
| P4 | listener 由 session 持有，獨立於 bridge epoch。同裝置重新 attach、clear、換 template 沿用原 listener，包括 fallback port。異板改綁依下述 P11／P12 更換 hub 並等待舊資源收尾。clear 保留既有 TCP clients 的 session 歸屬；重新 attach 期間接入者使用同一 listener，UART 寫入仍受既有 epoch fence 保護。 |
| P5 | Windows 在 bind 前設定 SO_EXCLUSIVEADDRUSE，accepted socket 使用 SO_LINGER={1,0}，關閉以 TCP reset 避免等待狀態阻擋立即重綁（尚未送出的 console 輸出會丟棄）；POSIX 不啟用 SO_REUSEPORT，拒絕第二個 listener。 |
| P6 | session actor 結束時停止並等待 hub 回收 listener；daemon 停止與移除 session 均釋放 port。 |

P7～P9 收斂（優先於上表 P4 的保留範圍）：listener 只在同一個 session、同一個 `device_by_id` 內跨 attach／clear／換 template 保留。與 0.5.2 相同，`session.bind` 改變 `device_by_id` 時更換全新 hub：清掉 primary 與清單，新裝置的 reader 僅持有新 hub 的 RX 通道，舊 hub 從此不可能收到新板資料；舊 hub 收到停止後自行關閉全部 clients 與 listener 並結束（P11）。RPC 在 actor 外最多等待兩秒確認舊 hub 已關閉；逾時記一次 WARNING 並照常成功，清單不受等待影響。並行改綁各自等待 actor 實際退役的 hub 回條；後續 attach 要用尚未釋放的固定埠時，共用該回條與原始兩秒截止時間。同固定 port 在此次等待後仍無法綁定時依 P3 退回隨機（P12）。替代 hub 的 mux 或執行緒建立失敗時記錄 WARNING，下次 attach（含 clear）會重建缺少的 hub。原 close-all 計數僅續接在途連線登記的拒收規則，資料隔離不依賴它。下次 attach 依新裝置設定重建。設定 port 只以同一次裝置掃描確認的名稱集合比對，`COM20` 與 `\\.\COM20` 任一種設定名稱均有效；切換這兩個名稱仍斷線重連，但固定 port 不變。名稱歧義或同板名稱設定衝突時不採用並記 WARNING 原因。

設定 port、實際端點、失敗原因與所屬 `device_by_id` 以一份不可變資料整份替換；清單在登記取樣時短暫取用，取得 actor 端點後再比對同份不可變資料的版本，不等待 hub 或在途作業；版本不同時該次診斷留空。只有列的裝置相同且端點相符時才補入這份診斷（RELEASED 與 stale 列維持既有端點語意）；不同時不帶出診斷欄位（尚無有效設定時亦省略），不得將 B 的 port 或端點列於 A 名下。既有全部 actor 共用三秒期限不因 console 診斷而延長。

設定於 daemon 啟動時載入；daemon.reload 不重讀 config.yaml。未設定固定 port 的 session 不增加診斷欄位。此功能不新增 CLI 子命令、RPC 方法或 error_code，綁定失敗以 WARNING 與 session／doctor 診斷表示。Python 0.4.x 與其 CLI help golden 不變。POSIX loopback 實跑見 sw-pal、sw-daemon 的 console_ports 測試；Windows 專用綁定仍須原生 cap_windows 案例驗收。
