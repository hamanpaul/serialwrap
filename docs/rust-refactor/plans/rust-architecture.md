# serialwrap Rust 架構（全 Phase 共用）

> 依據：`docs/rust-refactor/serialwrap-rust-spec-final.md`（下稱「規格」，章節以 §N 表示）、`docs/rust-refactor/owner-decisions-2026-10-15.md`（OD-01～OD-13）、`docs/rust-refactor/plans/00-master-plan.md`、`docs/rust-refactor/inventory/01～10`（Python 基線，HEAD `93553e6`，`VERSION`=`0.3.2`）。
> 規格與程式碼的逐項裁決見同目錄 `spec-reconciliation.md`（下稱「調和表」，項目以 `RPC-H-01`、`SC-04`、`DF-03` 之類 ID 引用）。
> 本文件是 P3～P9 各分計畫的共同基準。分計畫可細化，不得與本文件牴觸；要牴觸時先改本文件並經審閱。

---

## 0. 基本原則

1. **Python 基線就是契約**（規格 §1.3、§5.3 末段）。標為「待基線擷取」的值由 Stage 0 擷取並凍結進 `contracts/`，實作者沒有選擇權。
2. **凡偏離基線，必須有登記**：已核准的 BC-01～BC-05；依定稿規格推導的 `SC-xx`；缺陷或安全修正 `DF-xx`。三者都寫進 `contracts/behavior_changes.yaml`，並且先在 Python（Stage 0）實作，Rust 再承接。調和表標為「Rust-only」的項目例外：它們不參與 A/B 差分，只驗絕對契約。
3. **位元組級相容的範圍**：只限契約要求的面，包括 CLI stdout／stderr／exit code、RPC wire、WAL／mirror、`state.json`、`benches.state.json`、remote registry、events.ndjson、規則檔與 counter 檔、systemd unit 文字、`config.yaml`。日誌文字與 `EXCEPTION.message` 不在此列（§2.6）。
4. **平台差異只能出現在 `sw-pal`**（§3.1）。業務 crate 透過 capability 值與 trait 物件取得平台能力。
5. **有界資源**：沒有無界 channel，也沒有無界 buffer（§5.4）。所有容量列在 §5.10。

---

## 1. Cargo Workspace

### 1.1 版本與工具鏈

| 項目 | 值 |
|---|---|
| edition | `2021`（與 master plan 一致） |
| MSRV | `rust-version = "1.96"`；`rust-toolchain.toml` 釘 `channel = "1.96.1"`、`targets = ["x86_64-unknown-linux-gnu","x86_64-pc-windows-gnu"]` |
| Linux target | `x86_64-unknown-linux-gnu` |
| Windows target | `x86_64-pc-windows-gnu`。開發迴圈在 WSL 以 `x86_64-w64-mingw32-gcc` 交叉連結，再經 interop 執行（§9.4）。**正式 gate 與 release artifact 一律在擁有者 Windows 自架 runner 上原生 build/link**（同一 target triple，`stable-x86_64-pc-windows-gnu` host toolchain），以符合 ADR-01「cross check 不取代原生 build/link」 |
| profile.release | `opt-level=3`、`lto="thin"`、`codegen-units=1`、`panic="unwind"`、`debug=1`、`strip="none"`（符號另存）；RPC 邊界以 `catch_unwind` 對應 Python 的 `EXCEPTION`。**符號另存（v053 S3）**：cargo 產物保留除錯資訊；正式 bundle 由 `mkbundle.sh --release-bundle`／`mkbundle-windows.ps1` 以 `objcopy --only-keep-debug` 另存 `<執行檔>.debug`、`--strip-all` 剝除後才放進 bundle，且剝除在計算程式碼指紋之前（Stage 2／3 的指紋取剝除後的 daemon）。配對：Linux 以 GNU build-id（執行檔另帶 `.gnu_debuglink`）；Windows（PE 無 build-id）剝除後以 `objcopy --add-gnu-debuglink` 在執行檔寫入 `.debug` 的檔名與 CRC32 作為內在配對，`SYMBOLS.json` 另記兩者的 SHA-256（依當下檔案寫出，不能單獨證明同一次建置）；兩平台都要求執行檔與符號檔為該平台格式（ELF／PE）；符號目錄打包成獨立發布資產 `serialwrap-<V>-linux-x86_64-debug.tar.gz`／`serialwrap-<V>-windows-x86_64-debug.zip`，列入外層 `SHA256SUMS`，不放進安裝包（`scripts/rust/release_symbols.py`、`release_assets.py verify-symbols`） |
| `.cargo/config.toml` | **P3 修訂（§0.7）**：不設 `runner`／`linker`。host triple 即 `x86_64-pc-windows-gnu` 的原生 Windows runner 上，`[target.<triple>].runner` 會套用到不帶 `--target` 的原生 `cargo test`。WSL 交叉執行改由 `scripts/rust/win-test.sh`／`win-runner.sh` 偵測 WSL（`WSL_DISTRO_NAME` 或 `/proc/sys/fs/binfmt_misc/WSLInterop`）後以 `CARGO_TARGET_X86_64_PC_WINDOWS_GNU_RUNNER`、`CARGO_TARGET_X86_64_PC_WINDOWS_GNU_LINKER` 環境變數注入；`.cargo/config.toml` 只放與平台無關的設定，無設定時可省略（P3-T1 省略此檔） |
| Windows 連結檢查 | release pipeline 以 `objdump -p` 確認匯入 DLL 只有 `KERNEL32`、`ADVAPI32`、`WS2_32`、`ntdll`、`bcryptprimitives`／`bcrypt`、`USERENV`、`msvcrt`／`api-ms-win-crt-*`；出現 mingw 執行期 DLL 時判定失敗（明列禁止 `libgcc_s_seh-1.dll`、`libwinpthread-1.dll`、`libstdc++-6.dll`）。**P3 修訂（§0.7）**：允許清單加入 `api-ms-win-core-*`（Rust std 的 `WaitOnAddress` 匯入 `api-ms-win-core-synch-l1-2-0.dll`；2026-10 實測交叉編譯 std exe 的匯入表） |

### 1.2 依賴（全部 `=` 釘版本；版本至 2026-10-15 皆已發佈兩週以上）

| crate | 版本 | 使用者 | 理由 |
|---|---|---|---|
| `indexmap` | `=2.11.4` | sw-proto、sw-cli | `PyDict` 需要保留插入序（Python dict 語意）；sw-cli 的 argparse `Namespace` 同樣需要插入序（P3-T10 Produces）。MSRV 1.63 |
| `fancy-regex` | `=0.16.2`（`default-features=false, features=["std","perf"]`；v053 S2 起不帶 `unicode`：Python 的 `\w \d \s \b` 與 IGNORECASE 一律由 `pyre` 展開成明確碼位範圍，repo 內直接交給 regex 的樣式不得依賴 Unicode 類別） | sw-proto | Python `re` 方言的**執行**引擎：支援 lookaround、backreference、atomic group，並以 `backtrack_limit` 限制回溯（ADR-01）。語法**接受與否**由自製 `pyre` 決定（§3.6） |
| `regex-automata` | `=0.4.18`（`default-features=false, features=["std","syntax","nfa-thompson"]`） | sw-proto | 只取 Thompson NFA 編譯，供單行文字的可延續比對（`pyre/line.rs`，issue 363）；與 `fancy-regex` 內部所用為同一版，不增加編譯單元。一般搜尋仍一律走 `fancy-regex` |
| `yaml-rust2` | `=0.10.4`（`default-features=false`） | sw-proto | 只用低階事件解析器：它保留 scalar style，plain 與 quoted 才能分辨，再由自製 resolver 重現 PyYAML `SafeLoader` 的 YAML 1.1 解析（§3.7）。serde_yaml 走 YAML 1.2 且丟失 style，不採用 |
| `crc32fast` | `=1.5.0` | sw-proto | IEEE CRC-32（zlib 相同 poly／init／xorout） |
| `sha2` | `=0.10.9` | sw-proto | `cli_trace` 的 `endpoint_id`、remote `identity`、release manifest digest |
| `md-5` | `=0.10.6` | sw-core | Python `hashlib.md5`（檔案傳輸 md5 驗證，Slice 2.4 P8-T3） |
| `crossbeam-channel` | `=0.5.15` | sw-pal、sw-core、sw-daemon | 有界 MPMC 與 `select_biased!`：mailbox 的 control lane 優先、deadline receive |
| `dlmalloc` | `=0.2.14`（不開功能旗標） | sw-pal（`cfg(target_os = "linux")`） | `sw_pal::heap::ProcessHeap` 的後端（v053 M1～M5）：全行程一個 heap，前面加每執行緒小區塊快取，取代 glibc 每執行緒一個 arena。純 Rust。**目前沒有發布的執行檔採用**：M6 量測的 8 路全速 RX CPU 為 1.16 倍，觸發規格 12.12 停損，`serialwrapd` 維持系統配置器；只由 sw-pal 的兩個專用測試檔宣告 `#[global_allocator]`。它沒有 fork 保護，重新啟用時 `pre_exec` 與非同步訊號 handler 仍不得配置記憶體 |
| `libc` | `=0.2.186` | sw-pal（`cfg(unix)`） | poll、flock、`TIOCEXCL`、termios、openpty、`/proc`、`getrandom` 等 POSIX syscall |
| `windows-sys` | `=0.61.2` | sw-pal（`cfg(windows)`） | `CreateFileW`、overlapped I/O、`CancelIoEx`、`LockFileEx`、COMM、Toolhelp32、Job Object、`BCryptGenRandom`、`FILE_SHARE_DELETE`、`GetFileInformationByHandleEx`、Winsock、Console。features：`Win32_Foundation`、`Win32_Storage_FileSystem`、`Win32_System_IO`、`Win32_Devices_Communication`、`Win32_System_Threading`、`Win32_Networking_WinSock`、`Win32_System_Console`、`Win32_System_JobObjects`、`Win32_System_Diagnostics_ToolHelp`、`Win32_Security`、`Win32_Security_Cryptography`、`Win32_System_Registry`、`Win32_System_Time`、`Win32_System_SystemInformation`、`Wdk_System_Threading`、`Win32_Globalization`（`MultiByteToWideChar`）、`Win32_System_Diagnostics_Debug`（`FormatMessageW`）、`Win32_System_LibraryLoader`、`Win32_UI_Shell`（**P4-T1／P4-T19 修訂**：前二者支援 KERNEL32 訊息處理；後二者只供 `sw-pal` 以 `LoadLibraryExW(..., LOAD_LIBRARY_SEARCH_SYSTEM32)` 動態解析 `ShellExecuteExW`，不在產品匯入表靜態匯入 SHELL32，仍須通過 `check_win_imports.py`）|
| dev：`tempfile` | `=3.23.0` | 各 crate 測試 | 隔離目錄 |

**刻意不採用**：

- `serde`／`serde_json`：RPC 參數以 Python 方式強制轉型，例如 `int("5")`、`0 or 10`、`bool("false")`，typed 反序列化反而錯；此外還需要 Python `repr(float)`、任意精度 int 與 `NaN`，所以改用自製 `pyjson`（§3.3）。
- `clap`：做不到 argparse 的 usage、help、錯誤文字與 exit 2 的位元組級相同，所以改寫 argparse 相容層（§7.2）。
- `tokio`：理由見 §1.4。
- `base64`：要逐字重現 `binascii.a2b_base64` 的非 strict 語意（§3.4）。
- `chrono`：只需要 UTC civil 轉換與本地 offset，後者由 PAL 提供。
- `getrandom`：亂數由 `SysEnv::random_bytes` 提供，測試可注入。

### 1.3 目錄與檔案（以規格 §3.2 為基礎；**粗體**＝相對規格新增或搬移，理由見調和表 `WAL-D18`、`WAL-D19`、`GAP-G-11`）

```text
serialwrap/
├── Cargo.toml                      # [workspace] members=["crates/*"], resolver="2", [workspace.package] edition/rust-version
├── rust-toolchain.toml
├── .cargo/config.toml              # P3-T1 省略（§0.7：無平台無關設定）
├── contracts/
│   ├── error_codes.yaml            # RPC/CLI error_code（含 interface、reachable、retryable…）
│   ├── session_last_errors.yaml    # session last_error 獨立命名空間
│   ├── behavior_changes.yaml       # BC-01..05、SC-xx、DF-xx
│   ├── rpc_schema.json
│   ├── cli_schema.json
│   ├── wal_record.schema.json
│   ├── state_file.schema.json
│   ├── **cli_help/**               # argparse help／usage／error golden（Python 3.12, COLUMNS=80 與 120）
│   └── **release_manifest.schema.json**
├── crates/
│   ├── sw-proto/                   # 純資料與 Python 相容語意；無 OS 依賴
│   │   └── src/ lib.rs constants.rs error_codes.rs **session_last_errors.rs** rpc_types.rs config_types.rs wal_types.rs
│   │            **pyjson.rs pycompat.rs pyfmt.rs version.rs release_manifest.rs bench_registry.rs runtime_paths.rs endpoint.rs**
│   │            **pyre/{mod.rs,parse.rs,translate.rs,redos.rs}  yaml11/{mod.rs,resolve.rs,emit.rs}**
│   ├── sw-pal/                     # 唯一允許平台 cfg 的 crate
│   │   └── src/ lib.rs traits.rs sysenv.rs serial.rs device_source.rs device_watcher.rs lock.rs wal_fs.rs
│   │            rpc_transport.rs console_pty.rs console_com0com.rs service_ctl.rs process_tunnel.rs
│   │            **console_tcp.rs console_mux.rs proc_scan.rs clock.rs fs_ops.rs process.rs signal.rs select.rs fakes/{mod.rs,env.rs,rpc.rs,process.rs,serial.rs,clock.rs,fs.rs,proc.rs,console.rs}**
│   │            （每個平台相依檔另有 `<name>/posix.rs`、`<name>/windows.rs` 子模組）
│   ├── sw-core/                    # 業務：actor、仲裁、登入、WAL、console、事件
│   │   └── src/ lib.rs session_manager.rs uart_bridge.rs telnet_console.rs arbiter.rs login_fsm.rs wal.rs
│   │            file_transfer.rs flash_endpoint.rs transport_stall.rs alias_registry.rs session_auth.rs
│   │            event_engine/{mod.rs,schema.rs,matcher.rs,line_buffer.rs,counter.rs,registry.rs,dispatcher.rs,event_log.rs}
│   │            **session_core.rs actor.rs mailbox.rs generations.rs tx_writer.rs drain.rs deferred.rs quiet_gate.rs
│   │            lease.rs capture.rs self_test.rs state_store.rs mcu_patterns.rs resources.rs rescue.rs
│   │            human_console/{mod.rs,ownership.rs,line_editor.rs,out_ring.rs,hub.rs,line_mode.rs,human_tx.rs}**
│   │            （`human_console/` 與 `rescue.rs` 由 07 Task 0／Task 1 細化；`rescue.rs` 為 06 T14 救援判定抽出，供 P7 重用）
│   │            （規格的 bench_registry.rs → sw-proto；state_migrate.rs → sw-cli）
│   ├── sw-daemon/                  # bin `serialwrapd`
│   │   └── src/ main.rs service.rs daemon_main.rs **framing.rs health.rs launcher.rs**
│   ├── sw-cli/                     # bin `serialwrap`
│   │   └── src/ main.rs **lib.rs ctx.rs** client.rs remote_tunnel.rs doctor_cmd.rs setup_cmd.rs cli_trace.rs
│                **argparse/{mod.rs,parser.rs,help.rs,usage.rs,error.rs} cli_spec.rs output.rs endpoint_resolve.rs
│                delegate.rs bench_state.rs state_migrate.rs install_layout.rs rollback.rs assets.rs
│                commands/{rpc_cmds.rs,daemon_cmd.rs,service_cmd.rs,supervision_cmd.rs,remote_cmd.rs,connect_cmd.rs,
│                          benches_cmd.rs,event_cmd.rs,profile_cmd.rs,skill_cmd.rs}**
│   └── sw-com0com-helper/          # bin `sw-com0com-helper`；UAC 後唯一呼叫 com0com PAL 的安裝／移除 helper
├── scripts/rust/ **win-runner.sh win-test.sh check_cfg_boundary.py mkbundle.sh capture_cli_help.py gen_error_codes.py**
├── tests/contract_blackbox/        # Python pytest 黑箱；不 import sw_core
└── tests/acceptance/               # 案例承接清單與 schema（規格 §3.2）
```

依賴方向是單向的，CI 以 `cargo metadata` 檢查：

```text
sw-proto  ←  sw-core  ←  sw-daemon
   ↑           ↑
sw-pal ────────┘ ←  sw-cli（只依賴 sw-proto + sw-pal；不得連結 sw-core）
sw-pal ──────────────────────────── sw-com0com-helper
```

`sw-pal` 不依賴 `sw-proto`，平台型別在 PAL 內自行定義。`sw-cli` 不連結 `sw-core`，避免 CLI 夾帶 daemon 邏輯並維持啟動成本。`sw-com0com-helper` 只依賴 `sw-pal`，確保提權後的 setupc 與登錄操作仍經 PAL。CLI 需要的純資料語意（regex 驗證、profile 載入、bench registry）放在 `sw-proto`。

**P7 Task 0 修訂（08-slice23-login-events.md，2026-10-26）**：
- 新增檔：`crates/sw-core/src/{login_run,reprobe,recover,transport_stall,mono}.rs`、`crates/sw-core/src/event_engine/{mod,schema,matcher,line_buffer,counter,registry,dispatcher,event_log}.rs`、`crates/sw-proto/src/pyre/redos.rs`（`pyre` 子模組，經 `super::parse` 取用私有 AST；公開 API 以 `(pattern, flags)` 為輸入、錯誤型別為 `CompileError`）、`crates/sw-pal/src/fakes/usb.rs`。
- §3.1 常數：`FORCE_RECOVER_POLLS = 10`、`FORCE_RECOVER_POLL_S = 1.0`（`session_manager._force_recover`）。
- §4 `Platform` 增欄位 `handlers: Arc<dyn HandlerSpawner>`（§4.9，`process.rs`：`HandlerSpec`／`HandlerOutcome`／`HandlerAbort`／`NativeHandlerSpawner`）與 `usb: Arc<dyn UsbTopology>`（§4.3，`device_source/mod.rs`：`NativeUsbTopology`）；替身 `fakes::{FakeHandlerSpawner, FakeUsb}`，`FakePlatformBuilder` 未設定時為 `Unconfigured`。
- §4.1 `FsOps` 寫入側增補（trait 預設方法，本體由 08 Task 6 交付）：`open_append -> Box<dyn AppendFile>`、`create_truncate`、`file_size`、`remove_file_if_exists`；`AppendFile { write_all_flush, sync }`。`is_file` 沿用既有 `FsRead::is_file`，不重複定義。
- §5.4：06 已有 `TxPermit.fsm_gen: u64` 與 `FenceReject::FsmMismatch`（相等比對）；08 原稿的 `Option<u64>`、`fsm_gen_floor`、`auto_probe_blocked`、`StaleFsmGen` 改由 08 Task 7 在 06 Task 9 實作後一併修訂（沿用 `FsmMismatch` 名稱，不另起別名）。
- §5.8 `append` 簽章以 06 T7 的 `WalAppendReq` 為準（已同步）；§5.10 不新增列（capture 不經佇列）；§6.1 停止序已含 `engine.close_intake()`／`engine.stop(deadline)`。

### 1.4 執行緒模型：std thread＋有界 crossbeam channel（不採用 tokio）

| 規格要求 | 為何以 thread 滿足、tokio 不合適 |
|---|---|
| §5.2.3 Windows `CancelIoEx` 只是取消**要求**；確認完成前不得重用 OVERLAPPED／buffer | 每個 handle 由專屬 I/O worker thread 持有 OVERLAPPED 與 buffer，取消後必定 `GetOverlappedResult(bWait=TRUE)` 才釋放。tokio 的 future drop 不保證等待完成；mio 也沒有 COM 埠的 overlapped 支援 |
| §5.2.3 POSIX 可喚醒讀取 | reader 以 `poll([serial_fd, wake_fd])` 等待；wake 走 `eventfd`，非 Linux 用 self-pipe |
| §5.2.4 等待 drain 不得阻塞 SessionActor mailbox | 等待由 PAL worker thread 進行，actor 只收 `WorkerStoppedReceipt` 與 `WorkerDrainTimeout` 事件 |
| §5.3 mailbox 有界，RX flood 不得餓死控制事件 | 每個 actor 有兩條有界 lane，以 `select_biased!` 讓 control 優先（§5.2） |
| 決定性測試 | 狀態機寫成 sans-IO 的 `SessionCore::on_event(ev, now) -> Effects`（§5.1），L1 不需要 thread 或 async runtime |
| CLI 啟動成本 p50 ≤2ms（Linux） | CLI 是單執行緒同步程式，沒有 runtime 初始化 |

---

## 2. 平台條件編譯邊界（規格 §3.1）

### 2.1 規則

在 `sw-pal` 以外的 crate（sw-proto、sw-core、sw-daemon、sw-cli）禁止下列寫法：

- 任何 `#[cfg(...)]`、`#![cfg(...)]`、`#[cfg_attr(...)]`、`cfg!(...)`，其謂詞含 `unix`、`windows`、`target_os`、`target_family`、`target_env`、`target_vendor`、`debug_assertions`。
- `use std::os::unix`、`use std::os::windows`（含 `use std::{…, os::unix::…}` 群組寫法）、`libc::`、`windows_sys::`。
- `std::env::consts::OS`、`FAMILY` 的執行期比較（**P3 補列（§0.7）**：業務碼不得以 OS 名稱分支）。
- `build.rs`、`[build-dependencies]`（含引號 key 與表形式 `[build-dependencies.x]`）、`[package] build`。
- Cargo.toml 內的任何 `[target.…]` 區段（**P3 加嚴（§0.7）**：triple 表與 `cfg(...)` 表同樣是平台分支）。

允許的寫法：`#[cfg(test)]`，以及 `#[cfg(feature = "test-fakes")]`（白名單只有這一個 feature）。

平台選擇只在組裝點（`sw-daemon::daemon_main`、`sw-cli::main`）呼叫 `sw_pal::native()` 取得 `Platform` 物件。業務碼只看 capability 值，例如 `ConsoleKind::Pty | ConsoleKind::TcpTelnet`、`RpcBackendKind`、`HolderScanCapability`，不得出現 OS 名稱比較。

### 2.2 強制方式

- `scripts/rust/check_cfg_boundary.py`（stdlib-only）：以上列 regex 掃描 `crates/*/src/**/*.rs`、`crates/*/Cargo.toml` 與 `crates/*/build.rs`（排除 `crates/sw-pal`）。命中即列出 `file:line`，exit 1。
- 掛載點：
  - `tests/test_rust_cfg_boundary.py`：讓 repo 必跑的 `python3 -m pytest -q tests/` 一併強制；未建立 `crates/` 時 SKIP。
  - CI 的 Rust job 第一步。
  - `scripts/rust/win-test.sh` 執行前。
- 第二道防線：CI 在兩個 target 下分別執行 `cargo metadata --filter-platform`，確認 sw-core、sw-daemon、sw-cli 的依賴樹不含 `libc` 或 `windows-sys` 的直接依賴。

---

## 3. `sw-proto`：常數、命名空間、型別與 Python 相容語意

### 3.1 `constants.rs`（數值全部取自盤點；改值等同改契約）

| 名稱 | 值 | 來源 |
|---|---|---|
| `DEFAULT_TCP_PORT` | `48700`（env `SERIALWRAP_TCP_PORT` 以 Python `int()` 規則解析；空字串或非整數：CLI 與 daemon 皆 exit 1，stderr 一行 `serialwrap: invalid SERIALWRAP_TCP_PORT: ...`，見 `GAP-X1`） | constants.py:47 |
| `LOOPBACK_TCP_HOSTS` | `["127.0.0.1","localhost","::1"]` | :49 |
| `DEFAULT_WAL_ROTATE_BYTES` | `67108864`（條件 `size >= R`，寫入前檢查；WAL 與 mirror 各自判斷） | :65 |
| `WAL_IDENTITY_CHECK_INTERVAL_S` | `0.05`（外部 unlink／替換身分檢查節流，§8.2） | BC-01 |
| `WAL_RECREATE_BACKOFF_S` | `[0.01,0.05,0.2]`（外部 unlink 後重開檔案的有界退避，§8.2） | BC-01 |
| `WAL_RECREATE_RETRY_INTERVALS_S` | `[1.0,2.0,5.0]`（重建失敗後再次嘗試的間隔，最高 5.0 秒） | BC-01 |
| `EVENTS_LOG_ROTATE_BYTES`／`EVENTS_LOG_BACKUP_COUNT` | `10485760`／`3` | event_log.py |
| `RX_RATE_WINDOW_S`／`RX_FLOOD_BYTES_PER_10S` | `10.0`／`20000` | :91,93 |
| `TRANSPORT_STALL_MIN_RX_AGE_S` | `30.0` | :102 |
| `MAX_RECOVERY_LEASE_S`／`BOOTLOADER_RX_TAIL_BYTES`／`HUMAN_ACTIVE_WINDOW_S`／`HUMAN_PEER_GRACE_S` | `120.0`／`512`／`60.0`／`3.0` | :107-113 |
| `REPROBE_RX_IDLE_S`／`REPROBE_BACKOFF_S`／`REPROBE_MAX_INTERVAL_S`／`REPROBE_MAX_ATTEMPTS` | `3.0`／`2.0`／`15.0`／`10` | :115-121 |
| `BOOT_BANNER_PATTERNS` | `["U-Boot","Hit any key to stop autoboot","CFE version "]`（大小寫敏感 substring） | :125 |
| `BOOT_QUIET_WINDOW_S`／`BOOT_BANNER_TAIL_CHARS` | `180.0`／`256` | :134,149 |
| `READY_RECONFIRM_RETRY_S`／`_MAX_S`／`_MAX_ATTEMPTS` | `5.0`／`300.0`／`5` | :151-163 |
| `UBOOT_FALLBACK_PROMPTS` | `["^=> $","^U-Boot> $","^CFE> $"]` | :182 |
| `BG_CAPTURE_MAX_BYTES`／`BG_CAPTURE_MAX_COUNT` | `4194304`（以字元數計）／`64` | :191,193 |
| `CMD_HISTORY_MAX`／`CMD_PENDING_MAX` | `512`／`256` | :195,197 |
| `DEFERRED_INPUT_MAX_BYTES` | `262144`（BC-02：超過整段清空） | :202 |
| `CMD_WARN_BYTES`／`CMD_REJECT_BYTES` | `4096`／`16384` | arbiter.py:14-15 |
| `COMPLETION_REGEX_MAX_BYTES` | `1024` | command_completion.py:7 |
| `ATTACHED_CONSOLE_LEASE_TIMEOUT_S` | `86400.0` | session_manager.py:65 |
| `MIN_FILE_CHUNK_TIMEOUT_S`／`MIN_FILE_PULL_TIMEOUT_S`／`MIN_FILE_ECHO_TIMEOUT_S` | `5.0`／`30.0`／`5.0` | :69,70,74 |
| `STALE_CONSOLE_GRACE_S`／`RX_WINDOW_MAX_ENTRIES`／`RX_MAX_CHARS` | `2.0`／`4096`／`131072`（字元） | uart_io.py:26,30,152 |
| `SERIAL_READ_CHUNK`／`IO_POLL_S`／`WORKER_JOIN_S`／`CONSOLE_TCP_BACKLOG`／`EAGAIN_BACKOFF_S` | `8192`／`0.2`／`2.0`／`8`／`0.01` | uart_io.py |
| `PYSERIAL_READ_TIMEOUT_S`／`PYSERIAL_WRITE_TIMEOUT_S` | `0.2`／`5.0`（Windows backend 的 `COMMTIMEOUTS` 依此設定） | serial_port.py:227-228 |
| `POSIX_BAUD_MAP` | `{9600,19200,38400,57600,115200,230400,460800,921600}`；未列 baud：configure 用 115200，`set_baud` no-op | serial_port.py:36 |
| flash | `grace=0.3`、首讀 `4096`、pump chunk `4096`／select `0.2`、probe RX buffer `4096`、probe poll `0.02`、holder watch `poll=0.5,max=1800.0`、McuPattern 預設 `baud=115200,timeout_ms=500`、預設 pattern `ti-cc26xx`／`5555`／`00cc`／115200 | 06 §1 |
| Telnet | `IAC=0xFF SE=0xF0 SB=0xFA WILL=0xFB WONT=0xFC DO=0xFD DONT=0xFE`；`TELNET_GREETING = FF FB 01 FF FB 03 FF FD 03 FF FB 00` | telnet_console.py |
| client | `RETRYABLE_READONLY_METHODS`（11 個，§7.5）、`RETRY_BACKOFF_BASE_S=0.5`、`RETRY_BACKOFF_MAX_S=5.0`、transient 錯誤碼 `{TIMEOUT,SOCKET_ERROR,EMPTY_RESPONSE}`、`PROBE_TIMEOUT_S=1.0`、`PROBE_DEADLINE_S=2.5`、`PROBE_METHODS=[health.ping,health.status]`、recv chunk `65536` | client.py |
| CLI | `DEFAULT_RPC_TIMEOUT_S=5.0`、`LONG_RPC_TIMEOUT_FLOOR_S=45.0`、`LONG_RPC_METHODS={session.recover,session.attach,session.self_test,session.console_attach}`；daemon start 輪詢 POSIX 15 次、win backend 50 次，每次 0.2s；ping 0.5／status 1.0；daemon stop 2.0；setup 探測 0.5；doctor 0.5；remote ping 2.0；`LEGACY_DAEMON_ENV_FILE="~/OPI.env"`、`PROFILE_DAEMON_ENV_FILE="OPI.env"` | cli.py |
| lock | 存活探測 `0.2`s；lock 檔 `0o600` | lock_*.py |
| RPC | 請求行上限 `65536`（邊界值由 Stage 0 測試擷取，`RPC-H-02`） | rpc_posix.py |
| file transfer | `DEFAULT_CHUNK_SIZE=512`、`DEFAULT_ECHO_SLICE_SIZE=64`、`DEFAULT_ECHO_TIMEOUT_S=5.0`、`ACK_MODES=[auto,echo,none]`；sentinel 字串逐字照 09 §4.1 | file_transfer.py |
| event | `REGEX_MAX_LEN=512`、`REGEX_MATCH_INPUT_MAX=4096`（字元）、`LINE_BUFFER_MAX=16384`（bytes）、matcher queue `1024`、dispatcher `8`、`STDIO_TAIL_BYTES=4096`、`INHERITED_ENV_KEYS=[PATH,HOME,USER,LANG,LC_ALL]` | event_engine |
| remote | `POLL_INTERVAL_S=0.2`、`ready_timeout=10.0`、runner timeout `10.0`（逾時 rc=124）、terminate `5.0`／step `0.1`、stderr tail `500` | remote_tunnel.py |
| 裝置 | watcher poll `1.0`；Windows BT TTL `5.0`；`max_sessions` 預設 `16` | device_*.py、config.py |
| self-test／recover | probe timeout 預設 `2.0`；force recover `10×1.0s`；CTRL_C／CTRL_D 各等 `min(timeout_s,2.0)` | session_manager.py |
| human console | `timeout_s=30.0`、`priority=100`、`source="human:<client_id>"`、`HUMAN_INTERACTIVE_COMMANDS`（18 個，02 §9） | service.py |
| Drain（新） | `DRAIN_TIMEOUT_MS=3000`（§5.2.5） | constants.py |

`runtime_paths.rs`：`RuntimePaths::resolve(env: &EnvSnapshot, native: NativeTraits, home: &dyn HomeLookup) -> Result<RuntimePaths, PathsError>`（**P3 修訂（§0.7）**：路徑欄位為 `String`，golden 直接比對字串；`default_tcp_port` 為 `PyInt`，Q-15 非法 port 必須回錯，不得截斷）。逐字重現 constants.py 的 import-time 規則，包含：

- `_env_path`：strip 後為空視為未設；非空值不 strip；`expanduser`。
- `_xdg`：空字串視為未設，不 expanduser。
- `RUN_DIR` 三段 fallback。
- Windows 預設值仍走 `%USERPROFILE%\.config` 等 XDG fallback（`GAP-G-05a`）。

`NativeTraits { default_endpoint_is_tcp: bool, path_flavor: PathFlavor }` 由 PAL 提供，避免業務碼以 OS 名稱分支。新增 `SERIALWRAP_CONFIG` 與系統設定目錄 fallback（`SC-09`）。`bench_state_path` 與 `remote_run_dir` 在呼叫時重讀 env，語意與 Python 等價。

### 3.2 錯誤碼命名空間

- `error_codes.rs`：`pub enum ErrorCode`（每個碼一個 variant）、`as_str()`、`ErrorCode::META: &[ErrorMeta]`。`ErrorMeta` 欄位為 `code`、`interfaces: &[Interface]`、`retryable: Retryable`、`reachable: bool`、`status: Status`。
  - `Interface` 取值：`Rpc`、`RpcFrame`、`CliClient`、`CliLocal`、`Rec`、`Proc`。
  - `Retryable` 取值：`Yes`、`No`、`Conditional`、`FixArgs`。
  - `Status` 取值：`Existing`、`Approved`、`Implemented`、`Verified`。
  - 本檔由 `scripts/rust/gen_error_codes.py` 依 `contracts/error_codes.yaml` 產生並 check-in；不使用 build.rs（§2）。
- 一致性測試 `crates/sw-proto/tests/error_codes_sync.rs`：用 `yaml11` 讀 YAML，逐筆比對 enum 與 META。另有 Python 測試以 AST 加常數傳遞路徑掃描 `sw_core`（03 的方法），確認 Python 可輸出的每個碼都在 YAML。計數由資料產生（OD-06），沒有寫死的 78。
- `session_last_errors.rs`：`pub enum SessionLastError`，包含 31 個具名值（03 §5.2），加上動態前綴 `ReprobeFailed(String)`、`AttachFailed(String)`、`BridgeDown(String)`。`USER_ENV_MISSING` 標記 `reachable:false`。此 enum 與 `ErrorCode` 互不轉換。`session.attach`／`session.recover` 不再把 last_error 值當 `error_code` 輸出（`SC-34`，OD-14 #1；原 `RpcErrorCode::LastErrorPassthrough` 刪除）：未達 READY 時固定回 `ErrorCode::SessionNotReady`，另以回應欄位 `last_error: Option<SessionLastError>`（序列化為字串或 null）與 `last_error_detail: Option<String>` 回報，鍵序為 `ok, error_code, last_error, last_error_detail, session`（recover REPROBE 分支附在 `error_code` 之後）。`NOT_READY` 隨之 `reachable:false`。
- 非錯誤碼也有各自的目錄，同樣由 YAML 生成：`WarningCode`（`CMD_LENGTH_WARNING`）、`ErrorDetail`（`NOT_BOOTLOADER`）、`Classification`（self-test）、`RecommendedAction`、`RecoveryAction`。

### 3.3 `pyjson.rs`：JSON 的值、解析與序列化

```rust
pub enum PyValue { Null, Bool(bool), Int(PyInt), Float(f64), Str(String), List(Vec<PyValue>), Dict(PyDict) }
pub enum PyInt { Small(i128), Big(String /* 正規化十進位 */) }
pub struct PyDict(indexmap::IndexMap<String, PyValue>);   // 插入序；重複 key：值取後者、位置保留首次
pub struct DumpOpts { pub sep: Sep, pub ensure_ascii: bool, pub sort_keys: bool, pub allow_nan: bool }
pub enum Sep { Compact /* "," ":" */, Default /* ", " ": " */, Indent(u8) /* ",\n" + ": " */ }
pub fn loads(s: &str) -> Result<PyValue, JsonError>;     // json.loads(strict=True)；**P3 修訂（§0.7）**：`JsonError` 含 `Decode`（ValueError 類）與 `Recursion`（RecursionError 類）兩變體，Python `RecursionError` 不是 `ValueError`
pub fn dumps(v: &PyValue, o: &DumpOpts) -> String;
macro_rules! pydict { ($($k:expr => $v:expr),* $(,)?) => { ... } }  // 回應依 Python 插入序逐行對照
```

規則：

1. **解析**：接受 `NaN`、`Infinity`、`-Infinity`；字串內出現 raw 控制字元（<0x20）時報錯；不含 `.`／`e` 的數字一律是 int，超過 i128 的存為 `Big`；浮點以 correctly-rounded 解析，`1e400` → `inf`；`\uXXXX` 支援 surrogate pair，lone surrogate 轉成 U+FFFD（Python 會保留，屬已登記的非契約差異 `RPC-H-03`）；巢狀深度上限 `JSON_MAX_DEPTH` 為 Rust 自訂常數（**P3 修訂（§0.7）**，登記為非契約差異）：Python 上限隨平台與 C 堆疊而變（Linux 3.12.3 約 9998、Windows 3.12.10 約 2998），不以 Stage 0 單一數值凍結；超過時回 `JsonError::Recursion`，對應 Python `RecursionError`（連線關閉、不回應）。
2. **字串輸出**：`"`→`\"`、`\\`、`\n` `\r` `\t` `\b` `\f` 用短跳脫；其他 <0x20 → `\u00xx`（小寫 hex）；`/`、DEL、U+2028／2029 不跳脫。`ensure_ascii=true` 時非 ASCII → `\uxxxx`（小寫，BMP 外拆 surrogate pair）。
3. **float 輸出**等於 Python `repr(float)`：
   - 非有限值輸出 `NaN`／`Infinity`／`-Infinity`。
   - 其餘取 `format!("{:e}", x)` 得到最短 round-trip 的 digits 與十進位指數 e。`-4 <= e < 16` 用定點表示，整數值補 `.0`；否則用 `d[.ddd]e±XX`，指數至少兩位、一律帶正負號。
   - 範例：`1e16→1e+16`、`1e-05`、`0.0001`、`-0.0`、`5.0`、`31.5`。
   - golden 測試：pytest 產生 10k 筆隨機 float 的 `repr`，兩邊比對。
4. **int 輸出**：十進位，不含 `+`。
5. **sort_keys** 依 code point 排序，等於 Rust `String` 的 Ord。
6. **四種序列化 profile**（逐一對應盤點）：

| profile | 參數 | 使用處 |
|---|---|---|
| `CLI_STDOUT` | Compact、ensure_ascii=false、sort_keys=true，加 `\n` | CLI `_print` |
| `RPC_WIRE` | Compact、ensure_ascii=false、sort_keys=false、allow_nan，加 `\n` | daemon 回應、client 請求（key 順序 `id`,`method`,`params`） |
| `RPC_EARLY` | Default、無 `id`、無 `version` | `INVALID_JSON`／`INVALID_REQUEST`（逐字 `{"ok": false, "error_code": "INVALID_JSON"}\n`） |
| `DISK_STABLE` | Compact、sort_keys=true、ensure_ascii=false | WAL 行、`state.json`、`benches.state.json`（無尾端換行）、remote registry |

   另外三種：events.ndjson 與 handler stdin 用 Default、不排序、ensure_ascii=false；規則檔用 Indent(2)、sort_keys=true、無尾端換行；counter 檔用 Default、ensure_ascii=true。

### 3.4 `pycompat.rs`／`pyfmt.rs`：Python 內建語意

以下函式各自附 Python 對照 golden 測試；測試時 pytest 以 subprocess 呼叫 python3 產生期望值，存入 `contracts/golden/pycompat.ndjson`。

- `py_int(&PyValue) -> Result<PyInt, PyErr>`：`int()` 的規則。字串會 strip，可帶正負號，允許位數之間的 `_`，接受 Unicode 十進位數字，拒絕 `"3.5"`；`bool` 轉 0／1；float 截斷。
- `py_float(&PyValue)`：`float()` 的規則。接受 `nan`、`inf`、`infinity`（不分大小寫）、空白、`_`。
- `py_truthy(&PyValue)`：`bool()` 的規則。
- `py_str(&PyValue)`：`str()` 的規則。`True`→`"True"`、float 用 repr、dict／list 用 Python repr（排版另有 golden）。
- `or_default(&PyValue, default)`：`x or D`。
- `coerce_rpc_bool`：對應 service.py:72-86。
- `py_round(x, n)`：`format!("{:.n$}")` 後再 parse 回 float。CPython 的 round 走 dtoa 正確捨入，兩者結果相同。
- `iso_utc_now(us) -> String`：`datetime.now(utc).isoformat()`，microsecond 為 0 時省略小數部分。
- `strftime_utc("%Y%m%d-%H%M%S")`、`strftime_local("%y%m%d-%H%M%S", offset)`。
- `uuid4_hex(rng)`、`uuid4_dashed(rng)`。
- `a2b_base64_lenient(&[u8]) -> Result<Vec<u8>, B64Error>`：`binascii.a2b_base64` 非 strict 模式，忽略非字母表字元，padding 錯誤回錯。`b2a_base64`。
- `shlex_quote(&str)`：逐字對應 09 §4.3。
- `to_printable(&[u8])`：對應 util.py:24-33。
- `strip_ansi(&str)`：event／transfer 用的 regex。`clean_text(&str)`：capture／result 用的 regex。兩者是不同函式（09 §3.3）。
- `decode_utf8_replace(&[u8])`：位置與 Python `errors="replace"` 一致，每個非法 maximal subpart 換成一個 U+FFFD。
- `splitlines(&str)`：Python `str.splitlines` 的分隔集合，含 `\x1c-\x1e`、`\x85`、U+2028／2029。
- `py_len_chars(&str)`：以 code point 計數。凡 Python 以 `len(str)` 計量的上限都必須用它，例如 `RX_MAX_CHARS`、`BG_CAPTURE_MAX_BYTES`、echo slice。

### 3.5 `rpc_types.rs`

- `pub enum Method { HealthPing, HealthStatus, DaemonStop, DaemonHandoffStop, …（共 55 個：02 §7 的 54 個＋SC-11 `daemon.handoff_stop`，R1-F1）, Unknown(String) }`，附 `as_str()`／`parse()`。另有 `Method::is_retryable_readonly()`（11 個）與 `Method::uses_long_timeout()`（4 個）。
- 參數存取器負責重現 02 §5.2 的強制轉型表：

  ```rust
  pub struct Params<'a>(&'a PyDict);
  impl Params<'_> {
      fn str_or(&self, k:&str, d:&str) -> Result<String, PyErr>;          // str(params.get(k) or d)
      fn int_or(&self, k:&str, d:i128) -> Result<i128, PyErr>;            // int(params.get(k) or d)
      fn float_or(&self, k:&str, d:f64) -> Result<f64, PyErr>;
      fn truthy(&self, k:&str) -> bool;                                    // bool(params.get(k))
      fn raw(&self, k:&str) -> Option<&PyValue>;
      fn selector_chain(&self, chain: SelectorChain) -> String;            // 依 02 §5.3 的 5 種別名鏈
  }
  ```

  `PyErr` 一律映射為 framing 層的 `EXCEPTION`。
- 回應以 `pydict!` 建構，位置照 Python 插入序，`version` 由 service 包裝層以 `setdefault` 補在尾端。`SessionPublic` 等子結構以 `fn to_public(&self) -> PyDict` 逐欄依 02 §6.1 的順序輸出。條件 key `console_endpoint` 由 capability 決定（`ConsoleKind::TcpTelnet` 或 bridge 有 endpoint 時才輸出）。新增欄位 `drain_stalled`、`drain_timeout_epoch`（`SC-04`）插在 `capture` 之後、`console_endpoint` 之前。

### 3.6 `pyre/`：Python `re` 相容層

- `parse.rs`：移植 CPython 3.12 `re/_parser.py`。產出 `sre` AST 並重現 `re.error` 的接受集合，包括 inline flags 必須位於開頭、`(?P<n>…)`／`(?P=n)`、lookbehind 必須固定寬度、條件群組、possessive 與 atomic（3.11+）。
- `redos.rs`：移植 event schema 的 `_ambiguity_score`／`_has_backref`，並採**無 google-re2 的接受集合**作基準（`EVT-D-S15`）。
- `translate.rs`：把 AST 轉成 fancy-regex 語法並保持語意：
  - 非 MULTILINE 的 `$` → `(?=\n?\z)`。
  - `\Z` → `\z`。
  - `\s` 擴成 Python 集合 `[\t\n\x0b\x0c\r\x1c-\x1f \x85\p{White_Space}]`。
  - `(?x)` 展開處理；字元類交集等語法另行轉寫。
  - 無法轉譯的構造回傳 `Untranslatable`。CLI 相容入口 `completion_regex_check` 依 Task 5 契約將其視為可交由 Python daemon 檢查；daemon 入口必須呼叫 `completion_regex_check_strict`，將 `Untranslatable` 視為不合法，避免證據不足時放行。其他 daemon 驗證路徑亦須採 fail-closed。殘餘差異清單由契約測試列舉並登記。
- `line.rs`（0.5.2，issue 363）：不含換行的單行文字逐字元增長時，以 NFA 狀態延續比對，只回答有沒有比對、有沒有結束在行尾的比對。含 lookaround、反向參照、條件式或 `\b` 者不提供，呼叫端改用一般搜尋。
- API：

  ```rust
  pub fn compile(pat:&str, flags:PyFlags) -> Result<PyRegex, CompileError>;
  impl PyRegex { fn search(&self, hay:&str) -> Option<PyMatch>; fn search_from(&self, hay:&str, pos:usize) -> Option<PyMatch>; }
  ```

  completion 驗證分為 `completion_regex_check`（保留 CLI 對 `Untranslatable` 的相容行為）與 `completion_regex_check_strict`（供 daemon 使用，遇到 `Untranslatable` 一律回 `Invalid`）；`valid_completion_regex_strict` 是後者的布林包裝。呼叫端不得以寬鬆入口代替 daemon 的嚴格驗證。

  執行時 `backtrack_limit=1_000_000`。超過上限時當作「未匹配」並遞增 `regex_backtrack_exhausted` 診斷計數，只寫 log。
- 用途：`valid_completion_regex`（CLI 本地預檢與 daemon）、profile regex（prompt／login／password／bootloader）、event rule regex、`profile test`。

### 3.7 `yaml11/`：PyYAML `safe_load`／`safe_dump` 相容層

- `resolve.rs`：以 yaml-rust2 事件流（含 `TScalarStyle` 與 tag）配合 PyYAML `SafeLoader` 的 implicit resolver 逐條移植：
  - bool：`yes/Yes/YES/no/…/true/false/on/off`。
  - int：含 `0x`、`0o`、舊式八進位 `0[0-7]+`、`0b`、六十進位、`_`。
  - float：含 `.inf`、`.nan`、六十進位。
  - null：`~`、`null`、空值。
  - timestamp：輸出 `YValue` 的 timestamp 變體（**P3 修訂（§0.7）**，不再是 `PyValue::Str` 加標記），只有不吃 timestamp 的欄位會讀到。
  - quoted scalar 一律是 str。`!!str` 等 explicit tag 皆支援。
  - 產出 `YValue`（含 timestamp、binary、非字串 key；**P3 修訂（§0.7）**：`PyValue::Dict` 只容字串 key，無法表示 YAML 非字串 key 與 binary，故另立 `YValue`）。
- `emit.rs`：`safe_dump(PyValue::Dict, allow_unicode=true, sort_keys=true)` 的子集輸出，僅限 block mapping／sequence 與 scalar。scalar 樣式選擇移植 PyYAML `Emitter.analyze_scalar` 與 `choose_scalar_style`（plain／single-quoted／double-quoted）。用於 `config.yaml`，golden 對照 PyYAML。
- `config_types.rs`：`load_profiles(dir, fs) -> Result<LoadResult, ConfigError>`，逐字重現 09 §2 的規則，包括 helper 轉型、templates 只取最後一個檔（`EVT-D-C2` 保留）、raise 與靜默的分流。另含 `RuntimeConfig`（`supervision_mode`、`socket_path`、`windows.exclude_coms`，新增 `windows.test_device_allowlist` 見 `SC-19`）與 `UartProfile`。

### 3.8 `wal_types.rs`

`WalRecord { seq:u64, mono_ts_ns:u64, wall_ts:String, com, dir:String, source, cmd_id:Option<String>, len:u64, crc32_hex:[u8;8], payload_b64, loss_flag:bool, meta:PyDict, rotation_failed:Option<bool> }`。

- `to_line()` 用 `DISK_STABLE` 序列化，key 依字母序。
- `crc32` 是 8 位小寫 hex 字串（`WAL-D1`）。
- 新增 META 事件 `WAL_RECREATED_AFTER_EXTERNAL_UNLINK` 的 schema，隨 BC-01 一起凍結：

  ```json
  {"event":"WAL_RECREATED_AFTER_EXTERNAL_UNLINK",
   "reason":"external_unlink"|"replaced"|"dir_missing",
   "previous_identity":"<dev>:<ino>"|null,
   "potentially_lost_seq_range":[first,last]|null,
   "range_known":bool}
  ```

  `previous_identity` 是十進位整數組成的 `<dev>:<ino>`；Windows 為 `<VolumeSerialNumber>:<FileId128>`。

  外層紀錄：`dir:"META"`、`source:"system"`、`com:"WAL"`、`loss_flag:true`。

- BC-03 的 `tx_outcome_unknown` META 事件與欄位定義以 `contracts/wal_meta_events.schema.json` 為準。

---

## 4. `sw-pal`：平台抽象層（完整 trait）

`traits.rs` 定義全部 trait。**P3 修訂（§0.7）**：P3 只交付 client 側子集，組裝點呼叫 `sw_pal::native_client()` 回傳 `ClientPlatform`（`env`、`fs`、`clock`、`rpc`、`process`、`caps`）；P4 擴為 `Platform` 並以 `type ClientPlatform = Platform` 保留別名。下方 `Platform` 為完整目標形狀，內含各 trait 的 `Arc<dyn …>`。`fakes/`（feature `test-fakes`）提供記憶體替身給 L1 使用；替身不得冒充原生 gate（§11.2）。

**P4-T1 修訂（計畫 Task 1）**：`Platform` 為 `ClientPlatform` 的超集，欄位為 `{ env, fs: Arc<dyn FsOps>, clock, rpc, process, procs: Arc<dyn ProcScan>, tunnel: Arc<dyn ProcessTunnel>, service: Arc<dyn ServiceCtl>, registry: Arc<dyn RegistryView + Sync>, caps: Capabilities }`；`Capabilities` 為 P3 `ClientCaps` 全欄位加上 `on_demand_autostart: bool`（SC-18，僅 Windows native 為 true）與 `console_kind: ConsoleKind`（`Pty`／`TcpTelnet`）。`pub type ClientPlatform = Platform`、`pub type ClientCaps = Capabilities`；`native()` 與 `native_client()` 同為組裝點。平台差異只在 `sw-pal` 內（`service_ctl/{posix,windows}.rs` 的 host 模式清單、`lib.rs` 的 `native()`）。

```rust
// ---- 共通 ----
pub type PalResult<T> = Result<T, PalError>;
#[derive(Debug, Clone)]
pub struct PalError { pub kind: PalErrorKind, pub os_code: Option<i32>, pub winerror: Option<i32>, pub strerror: String, pub py_message: String }   // **P3 修訂（§0.7）**：加 `winerror`、`strerror`（Python OSError 的兩個屬性分開保存）
// py_message：Python str(OSError) 格式；POSIX "[Errno N] <strerror>"，Windows "[WinError N] <FormatMessageW 系統語系>"
pub enum PalErrorKind { NotFound, PermissionDenied, AccessDenied, Busy, WouldBlock, TimedOut, Cancelled,
                        Interrupted, InvalidInput, Unsupported, BrokenPipe, ConnectionRefused, AddrInUse, Eof, Io }

pub struct Platform {
    pub env: Arc<dyn SysEnv>, pub clock: Arc<dyn Clock>, pub fs: Arc<dyn FsOps>,
    pub serial: Arc<dyn SerialBackend>, pub uart_excl: Arc<dyn UartExclusive>,
    pub devices: Box<dyn Fn(DeviceSelection) -> Box<dyn DeviceSource> + Send + Sync>,
    pub instance_lock: Arc<dyn InstanceLockFactory>, pub wal_fs: Arc<dyn WalFs>,
    pub rpc_connect: Arc<dyn RpcConnector>, pub rpc_listen: Arc<dyn RpcListenerFactory>,
    pub console: Arc<dyn ConsoleTransportFactory>, pub service: Arc<dyn ServiceCtl>,
    pub tunnel: Arc<dyn ProcessTunnel>, pub procs: Arc<dyn ProcScan>, pub process: Arc<dyn ProcessCtl>,
    pub signals: Arc<dyn SignalWait>, pub caps: Capabilities,
}
pub struct Capabilities { pub console_kind: ConsoleKind, pub native_rpc: RpcBackendKind, pub native_lock: LockBackendKind,
    pub native_device: DeviceBackendKind, pub holder_scan: HolderScanCapability, pub flash_endpoint: bool /* /dev/ttyMCU */,
    pub com0com_console: bool, pub path_flavor: PathFlavor, pub exec_replace: bool }
/// **P3 修訂（§0.7）**：client 側能力值（P4 併入 `Capabilities`）。業務 crate 只讀這些值，不比較 OS 名稱（§2.1）。
pub struct ClientCaps { pub path_flavor: PalPathFlavor, pub af_unix: bool, pub native_backend: BackendKind,
    pub default_skill: SkillPlatform, pub text_newline: &'static str /* "\n" ｜ "\r\n"（Q-05） */, pub exec_replace: bool }
```

### 4.1 `SysEnv`、`Clock`、`FsOps`

**P4-T1 修訂（計畫 Task 1）**：`SysEnv` 增加 `run(argv, timeout) -> PalResult<CmdOutput>`、`run_raw(argv, env, timeout) -> PalResult<CmdOutputRaw>`、`which`、`which_all`、`has_systemd`、`is_wsl`、`user_in_group`、`user_identity`、`local_appdata`（P4-T2 實作）。`FsOps: FsRead` 增加 `write_file`、`replace`、`copy_preserving`、`read_link`、`set_mode`、`sync_dir`、`symlink_file`（P4-T5 實作）；既有 `atomic_write`、`mkdirs`、`remove_file`、`copy_tree`、`remove_tree`、`symlink_or_copy_dir`、`file_lock_exclusive` 維持 P4-T5 簽章。P3 呼叫端僅使用 `FsRead` 方法，不需修改。

**P3 修訂（§0.7）**：P3 的 `SysEnv` 只交付 `var`、`vars`、`system_config_dir`、`current_user_home`、`user_home`、`current_exe`、`realpath`、`terminal_columns`、`stdout_is_terminal`、`errno_name`、`pid`；其餘（`home_dir`、`expanduser`、`is_wsl` 等）由 P4 補。`expanduser` 在 `sw-proto::pypath` 以 `HomeLookup` 實作（golden 可測）；`system_config_dir` 為 SC-09 必需。`FsOps` 在 P3 以唯讀 `FsRead`（`read`、`exists`、`is_dir`、`list_dir`）承接，P4 擴為 `FsOps: FsRead`。`Clock` 在 P3 為 `mono_ns`＋`sleep`。

```rust
pub trait SysEnv: Send + Sync {
    fn var(&self, k: &str) -> Option<String>;               // 非 UTF-8 以 surrogateescape 等價方式保留（lossy 時記錄）
    fn vars(&self) -> Vec<(String, String)>;
    fn home_dir(&self) -> PathBuf;
    fn expanduser(&self, p: &str) -> String;                // os.path.expanduser 的平台語意
    fn local_appdata(&self) -> Option<PathBuf>;             // Windows %LOCALAPPDATA%；POSIX None
    fn program_data(&self) -> Option<PathBuf>;              // Windows %ProgramData%；POSIX None
    fn system_config_dir(&self) -> PathBuf;                 // /etc/serialwrap ｜ %ProgramData%\serialwrap（SC-09）
    fn pid(&self) -> u32;
    fn is_wsl(&self) -> bool; fn has_systemd(&self) -> bool; fn user_in_group(&self, g: &str) -> bool;
    fn which(&self, name: &str) -> Option<PathBuf>; fn which_all(&self, name: &str) -> Vec<PathBuf>; // sysenv.py 語意（PATHEXT）
    fn terminal_columns(&self) -> Option<u16>;              // argparse：COLUMNS → tty size → None(=80)
    fn random_bytes(&self, buf: &mut [u8]);                 // getrandom(2) ｜ BCryptGenRandom
    fn os_error_message(&self, code: i32) -> String;
    fn current_exe(&self) -> PalResult<PathBuf>;
    fn run(&self, argv: &[String], timeout: Option<Duration>) -> PalResult<CmdOutput>; // SystemEffects.run；逾時 (-1,"","TIMEOUT")
}
pub struct CmdOutput { pub rc: i32, pub stdout: String, pub stderr: String }

pub trait Clock: Send + Sync {
    fn mono_ns(&self) -> u64;                  // CLOCK_MONOTONIC ｜ QueryPerformanceCounter（WAL mono_ts_ns 用）
    fn wall_unix_us(&self) -> i64;             // UTC 微秒
    fn local_utc_offset_s(&self) -> i32;        // localtime_r ｜ GetTimeZoneInformation；呼叫端應與 wall_unix_us 同時取值
    fn sleep(&self, d: Duration);              // FakeClock：推進虛擬時間並喚醒等待者
    fn wait_until_or_cancel(&self, deadline_ns: u64, cancel: &Receiver<()>) -> bool; // 單調期限；取消時回 false；FakeClock 等待 advance
}
// 決定性測試：SessionCore 只吃 `now: Mono` 參數；runtime loop 才呼叫 Clock。FakeClock 提供 advance(d)。

pub trait FsOps: Send + Sync {
    fn atomic_write(&self, path: &Path, bytes: &[u8], opts: AtomicWriteOpts) -> PalResult<()>;
    // mkstemp(dir,prefix) 權限 0600 → write → flush → fsync → replace（Windows PermissionError 重試 6 次 0.01×2^n）
    // → 目錄 fsync（POSIX；Windows 跳過）→ 清殘留 tmp。對應 state.json／benches.state.json
    fn replace(&self, from: &Path, to: &Path) -> PalResult<()>;
    fn sync_dir(&self, dir: &Path) -> PalResult<()>;       // POSIX fsync(dirfd)；Windows Ok(())，並在 Spike 3 另行實證
    fn copy_preserving(&self, from: &Path, to: &Path) -> PalResult<()>; // shutil.copy2
    fn set_mode(&self, p: &Path, mode: u32) -> PalResult<()>; fn chgrp(&self, p: &Path, group: &str) -> PalResult<()>;
    fn file_lock_exclusive(&self, p: &Path, blocking: bool) -> PalResult<FileLockGuard>; // remote registry／bench state 跨行程鎖
    fn symlink_or_copy_dir(&self, link: &Path, target: &Path) -> PalResult<LinkKind>;   // DF-16
}
```

### 4.2 `SerialBackend`、`SerialHandle`、`UartExclusive`

```rust
pub struct SerialConfig { pub baud: u32, pub data_bits: u8, pub parity: Parity, pub stop_bits: u8,
                          pub flow: FlowControl, pub xonxoff: bool /* POSIX backend 忽略（UIO-12.1-e） */ }
pub trait SerialBackend: Send + Sync {
    /// 以獨占方式開啟並完成設定。
    /// POSIX：open(O_RDWR|O_NOCTTY|O_NONBLOCK|O_CLOEXEC) → flock(LOCK_EX|LOCK_NB) → ioctl(TIOCEXCL)
    ///        → **鎖後 holder 重掃**（規格 §6.2「拒絕已識別的外部衝突」；P1 T10「非合作式外部 holder」凍結規則）：
    ///          TIOCEXCL 不撤銷既有 handle，外部程式（如 minicom）先以普通 open 開埠、不取 flock 時前三步都會成功，
    ///          因此 `probe_holders(path)`（排除自身 pid）`pids` 非空 → ioctl(TIOCNXCL) → close(fd)、回 `Held{pids, holder_unknown:false}`；
    ///          `pids` 為空且 status∈{Unknown, Permission} → 照常開啟並 WARNING（不得當安全證明，`foreign_holders` 標 holder_unknown）
    ///        → termios（06 §10.2 的位元設定）。重掃在 termios 與任何 RX／TX 之前，故被拒時 UART 零 TX、外部工具的 termios 不被改寫。
    ///        此檢查在 backend 內，所有呼叫者（初次／熱插自動 attach、PROBE、`device.attach`，含 `force:true`）都無法略過。
    ///        **TIOCEXCL 成功後的任何失敗返回**（鎖後重掃拒絕、termios、eventfd 建立失敗）一律先 ioctl(TIOCNXCL) 再 close(fd)
    ///        （`ExclGuard`）：TIOCEXCL 是 tty 物件旗標，不隨 fd 關閉清除，只在 tty 物件釋放（最後一個 handle 關閉且對端不存在）時重置；
    ///        PTY master 仍開啟（測試 harness、bridge 受測端）或外部 holder 仍持有時，殘留旗標會讓之後的一般 open 一律 EBUSY（R0-F3 實測）。
    /// Windows：CreateFileW(\\.\COMn, GENERIC_READ|GENERIC_WRITE, dwShareMode=0, OPEN_EXISTING, FILE_FLAG_OVERLAPPED)
    ///          → SetCommState／SetCommTimeouts（ReadIntervalTimeout=MAXDWORD 等，write constant 5000ms）
    fn open_exclusive(&self, dev: &DevicePath, cfg: &SerialConfig) -> Result<Box<dyn SerialHandle>, OpenError>;
}
pub enum OpenError {
    Held(HolderReport),                                   // POSIX EWOULDBLOCK(flock)、open EBUSY(TIOCEXCL)，或鎖後重掃識別到外部 holder
    AccessDenied { os: PalError, holder: HolderReport },  // Windows ERROR_ACCESS_DENIED：不推斷 holder，holder_unknown=true
    NotFound(PalError),
    Other(PalError),
}
pub struct HolderReport { pub pids: Vec<u32>, pub holder_unknown: bool, pub status: HolderScanStatus }
pub enum HolderScanStatus { Ok, Permission, Unknown, Unsupported }

pub trait SerialHandle: Send {
    fn split(self: Box<Self>) -> (Box<dyn SerialReader>, Box<dyn SerialWriter>, Arc<dyn IoWaker>, CloseToken);
    fn set_baud(&self, baud: u32) -> PalResult<()>;
    fn mirror_termios_from(&self, pty: &PtySlaveRef, fallback_baud: Option<u32>) -> PalResult<()>; // 委派 line_control()；Windows：Unsupported → 呼叫端只 set_baud
    /// split 前取得，split 後仍可持有（P8-T7）。預設實作全部 Unsupported。
    fn line_control(&self) -> Arc<dyn SerialLineControl>;
    fn is_alive(&self) -> bool;
}
pub trait SerialLineControl: Send + Sync {
    fn set_baud(&self, baud: u32) -> PalResult<()>;   // 未列於 POSIX_BAUD_MAP → Ok(()) no-op
    /// POSIX：讀 slave 的 ispeed/ospeed 寫入 serial fd（TCSANOW）。任一方向 B0＝「未設」→ set_baud(fallback)；
    /// 絕不把 B0 寫到實體 UART（B0 拉低 DTR、可能重置 MCU）。tcgetattr 失敗有 fallback → set_baud(fallback)，再失敗忽略。
    fn mirror_termios_from(&self, pty: &PtySlaveRef, fallback_baud: Option<u32>) -> PalResult<()>;
}
pub enum ReadOutcome { Data(usize), Eof, Woken, TimedOut }
pub trait SerialReader: Send {
    /// POSIX：poll([fd, wake_fd], timeout) 後 read；Windows：overlapped ReadFile + WaitForMultipleObjects([io_event, wake_event])。
    /// Windows COM 的 200 ms idle timeout 只供內部輪詢；無資料時重發 ReadFile，直到呼叫端期限到達或被喚醒，`None` 為無限等待。
    /// 被喚醒時 Windows 先 CancelIoEx(h,&ov) 再 GetOverlappedResult(bWait=TRUE)，已完成的 bytes 照實回報，不丟棄。
    fn read(&mut self, buf: &mut [u8], timeout: Option<Duration>) -> PalResult<ReadOutcome>;
}
pub enum TxOutcome { NotSubmitted, Completed(usize), Unknown { confirmed: usize } }
// Unknown.confirmed 是結果不明前 OS 已確認的前綴；未知尾段長度為 requested - confirmed。
pub struct TxResult { pub outcome: TxOutcome, pub error: Option<PalError> } // Completed(n<len)+error 表示部分完成後失敗
/// OS 提交的序列化點（規格 §5.2.2，R0-F1）。PAL 每次要把 bytes 交給 OS 前都必須經過 gate：
/// POSIX 一次非阻塞 `write(2)`（fd 為 O_NONBLOCK，立即返回 n 或 EAGAIN）；Windows 一次 overlapped `WriteFile` 發出（立即返回
/// 完成或 ERROR_IO_PENDING）。`submit` 的實作（sw-core `FenceSubmitGate`）在 Fence 鎖內重驗 permit，通過才呼叫 `os_submit`，
/// 並在同一臨界區登記 `in_flight` 後放鎖；被拒時**不呼叫** `os_submit`。`os_submit` 只做提交、不得等待完成；
/// POLLOUT／GetOverlappedResult 等完成等待一律在 gate 之外進行，因此鎖只跨「非阻塞提交」，不跨完成等待。
pub trait SubmitGate { fn submit(&self, os_submit: &mut dyn FnMut() -> SubmitStep) -> Result<SubmitStep, SubmitRevoked>; }
pub enum SubmitStep { Accepted(usize) /* POSIX write(2)=n>0 或 Windows 同步完成 */, Pending /* Windows ERROR_IO_PENDING：已交 OS */,
                      WouldBlock /* EAGAIN：未交 OS */, Failed(PalError) /* 0 byte 交 OS */ }
pub struct SubmitRevoked;                       // 原因由 gate 實作自行保存（PAL 不依賴 sw-core 的 FenceReject）
pub struct AlwaysOpen;                          // impl SubmitGate：直接呼叫 os_submit；只供 PAL conformance 與 PAL 單元測試
pub trait SerialWriter: Send {
    /// 寫一段 payload，直到完成、取消、失敗或被 gate 撤銷。POSIX：每次 write(2) 都經 `gate.submit`，EAGAIN 時於 gate 外
    /// poll(POLLOUT, wake) 後再經 gate 提交下一段（每段重驗，不再無限 sleep 重試）；Windows：每次最多 64 bytes 的 overlapped WriteFile 經 `gate.submit`
    /// 發出，於 gate 外等 [ov.hEvent, wake]；cancel 時 CancelIoEx 後 GetOverlappedResult(bWait=TRUE)，n=已傳 bytes。
    /// 回傳值必須能區分「從未提交 OS」「OS 確認 n bytes」「結果不明」（BC-03、§5.1.4）。gate 撤銷：尚未提交任何 bytes →
    /// `NotSubmitted`；已確認 k≥1 bytes 後撤銷 → `Completed(k)`＋`PalError::cancelled()`，未提交的尾段不得再交 OS。
    fn write_gated(&mut self, data: &[u8], cancel: &CancelToken, gate: &dyn SubmitGate) -> TxResult;
    /// = `write_gated(data, cancel, &AlwaysOpen)`。sw-core 禁止呼叫（`tx_writer.rs` 以外亦不得持有 SerialWriter）。
    fn write(&mut self, data: &[u8], cancel: &CancelToken) -> TxResult { self.write_gated(data, cancel, &AlwaysOpen) }
}
pub trait IoWaker: Send + Sync { fn wake(&self); }   // eventfd/self-pipe 寫入 ｜ SetEvent
#[derive(Clone)] pub struct CancelToken { /* Arc<AtomicBool> + Arc<dyn IoWaker> */ }
pub struct CloseToken;
impl CloseToken { pub fn close(self, r: Box<dyn SerialReader>, w: Box<dyn SerialWriter>) -> CloseReceipt; }
// close 只能在 reader 與 writer 都交回後呼叫；型別保證 handle 不會被雙重關閉，也不會在 I/O 未收斂時關閉
// POSIX 關閉序（I/O 收斂後、關閉有效 tty fd 前解除獨占；R0-F3）：ioctl(TIOCNXCL) → flock(LOCK_UN) → close(fd) → close(wake_r／wake_w)。
//   TIOCNXCL 失敗：errno ∈ {EIO, ENXIO, ENODEV}（tty 已 hangup／裝置已拔除，tty 物件隨最後一個 handle 釋放、旗標一併消失）→ excl_cleared=true、不記錯；
//   其他 errno → 仍照序 close（不得因此保留 fd），excl_cleared=false、error=Some(該 errno)，daemon stderr WARNING
//   `serialwrapd: TIOCNXCL failed on <dev>: <py_message>`；之後同一裝置的 open 可能得 `Held{pids:[], holder_unknown:true}`，不得被當成成功交接的證據。
// Windows／fake：CloseHandle 即解除共用限制，excl_cleared 恆等於 closed。
pub struct CloseReceipt { pub closed: bool, pub excl_cleared: bool, pub error: Option<PalError> }

pub trait UartExclusive: Send + Sync {
    /// 只供診斷，不是鎖。POSIX 掃 /proc/*/fd（排除自身 pid；readlink 比對 realpath／原路徑，或比對 st_rdev）；
    /// Windows 回 { pids:[], holder_unknown:true, status:Unsupported }。這只表示診斷能力不足（SC-17），不是獨占失敗；
    /// Windows 獨占保證來自 open_exclusive 的 dwShareMode=0，驗收以外部第二次開啟被拒／release 後可取得的證據判定（P2 Task 15 winexcl，R1-F7）。
    fn probe_holders(&self, real_path: &str) -> HolderReport;
}
```

### 4.3 `DeviceSource`、`DeviceWatcher`

```rust
pub struct DeviceInfo { pub by_id: String, pub real_path: String }
pub struct DeviceSelection { pub by_id_dir: PathBuf, pub by_path_dir: PathBuf, pub exclude_coms: Vec<String>,
                             pub test_allowlist: Option<Vec<String>> /* SC-19（OD-11） */ }
pub trait DeviceSource: Send {
    /// POSIX：依目錄順序，sorted(listdir)，exists 才收，realpath 去重（先掃到者勝）。
    /// Windows：HKLM SERIALCOMM＋BTHENUM PortName（TTL 5s）＋bthmodem 啟發式＋exclude_coms；
    /// test_allowlist 存在時只保留清單內的 by_id。
    fn scan(&mut self) -> PalResult<Vec<(String, DeviceInfo)>>;   // 保留列舉順序
}
pub struct DeviceWatcher;  // thread "serialwrap-device-watcher"
impl DeviceWatcher {
    pub fn start(src: Box<dyn DeviceSource>, poll: Duration, tx: crossbeam_channel::Sender<WatcherEvent>, clock: Arc<dyn Clock>) -> WatcherHandle;
    pub fn start_with_baseline(src: Box<dyn DeviceSource>, poll: Duration, tx: crossbeam_channel::Sender<WatcherEvent>, clock: Arc<dyn Clock>, baseline: Vec<(String, DeviceInfo)>) -> WatcherHandle;
}
// `start` 以空快照為基線；daemon 完成 initial_scan、rank、update_devices 後，必須以該快照呼叫 `start_with_baseline`。
// watcher 以注入 Clock 的單調期限等待下一輪；stop 可取消等待，並最多 join 2 s，逾時輸出 WARNING 後 detach。
pub enum WatcherEvent { Delta { added: Vec<DeviceInfo>, removed: Vec<DeviceInfo>, snapshot: Vec<(String, DeviceInfo)> }, Tick, ScanFailed(PalError) }
// 差異演算法照 device_watcher.py:52-68（含 changed 的 append 順序）。單輪失敗只記 log，不終止 thread。
// 呼叫端必須先做一次 initial_scan()、完成 rank 與 update_devices，再以該快照呼叫 start_with_baseline（DF-14）。
```

### 4.4 `InstanceLock`（Tier 1）

```rust
pub enum EndpointSpec { Unix(OsString) /* **P3 修訂（§0.7）**：原 PathBuf；保留非 UTF-8 路徑 bytes（Q-19a） */, Tcp { host: String, port: u16 } }
pub trait InstanceLockFactory: Send + Sync {
    /// POSIX：makedirs → open(0600) → flock(EX|NB)（失敗 → AlreadyRunning）→ socket 檔存在時 0.2s 試連：
    ///   連得上 → AlreadyRunning；ENOENT/ECONNREFUSED → unlink stale；其他錯誤 → SocketUnavailable → 寫 "pid\n" + fsync
    /// Windows：先試連 endpoint（0.2s，連得上 → AlreadyRunning）→ open → LockFileEx(EXCLUSIVE|FAIL_IMMEDIATELY, offset 0, len 1)
    /// 路徑比較以正規化形式進行（SC-10）；lock 檔不刪除
    fn acquire(&self, lock_path: &Path, endpoint: &EndpointSpec) -> Result<Box<dyn InstanceLockGuard>, InstanceLockError>;
}
pub enum InstanceLockError { AlreadyRunning, SocketUnavailable, Io(PalError) }  // daemon：stderr "serialwrapd: <CODE>"，exit 2
pub trait InstanceLockGuard: Send { fn release(self: Box<Self>); }
```

### 4.5 `WalFs`

```rust
pub trait WalFs: Send + Sync {
    /// POSIX：open(O_WRONLY|O_APPEND|O_CREAT|O_CLOEXEC, 0o666 & ~umask)
    /// Windows：CreateFileW(FILE_APPEND_DATA|SYNCHRONIZE, FILE_SHARE_READ|FILE_SHARE_WRITE|FILE_SHARE_DELETE, OPEN_ALWAYS)
    fn open_append(&self, path: &Path) -> PalResult<Box<dyn WalFile>>;
    fn path_identity(&self, path: &Path) -> PalResult<Option<FileIdentity>>;  // None = 不存在；Windows classic DeletePending 的 ACCESS_DENIED = Some((0,0)) 哨兵
    fn size(&self, path: &Path) -> PalResult<Option<u64>>;
    fn tail_needs_termination(&self, path: &Path) -> PalResult<bool>;
    fn read_all(&self, path: &Path) -> PalResult<Option<Vec<u8>>>;   // P5 Task 0 修訂（雙審）：讀取整檔；None = 不存在；Task 7 讀取 API 使用，Task 6 conformance 涵蓋
    fn rename_noreplace_or_suffix(&self, from: &Path, base_to: &Path) -> PalResult<PathBuf>; // DF-03：優先原子 no-replace；不支援時降級；同名加 .1 .2 …
    fn sync_dir(&self, dir: &Path) -> PalResult<()>;
    fn ensure_dir(&self, dir: &Path) -> PalResult<()>;
    fn dir_writable(&self, dir: &Path) -> bool;                               // os.access(W_OK|X_OK) 等價
}
pub trait WalFile: Send {
    /// user space 不留緩衝；每筆一次呼叫（內部可分多次 syscall，EINTR 重試）。
    /// 失敗時**必須**回報失敗前 OS 已確認寫出的長度 `sent`（0 ≤ sent < bytes.len()），不得只回 PalError 而遺失進度
    /// （R2-F3；對應 P1 T02 `PartialWriteError.sent`）。呼叫端據此決定「整行重寫」或「只補寫 bytes[sent..]」（§5.8 第 5 點）。
    fn write_all_flush(&mut self, bytes: &[u8]) -> Result<(), WalWriteError>;
    fn sync(&mut self) -> PalResult<()>;                           // fsync ｜ FlushFileBuffers
    fn identity(&self) -> PalResult<FileIdentity>;                 // (st_dev, st_ino) ｜ (VolumeSerialNumber, FileId128)
    fn unlinked(&self) -> PalResult<bool>;                         // POSIX st_nlink==0 ｜ Windows FileStandardInfo.DeletePending
    fn close(self: Box<Self>) -> PalResult<()>;
}
#[derive(PartialEq, Eq, Clone, Debug)] pub struct FileIdentity(pub u128, pub u128); // Windows classic DeletePending 查詢哨兵為 (0,0)
/// WAL／mirror 寫入錯誤：`sent` 為失敗前已交 OS 且確認的 bytes；`error` 為最後一次 OS 錯誤（py_message 照 str(OSError)）。
/// 開檔失敗等「未呼叫 write」的錯誤由呼叫端視為 `sent == 0`。
#[derive(Debug, Clone)] pub struct WalWriteError { pub sent: usize, pub error: PalError }
```

### 4.6 `RpcTransport`（client 與 server）

```rust
pub trait RpcConnector: Send + Sync {
    fn af_unix_available(&self) -> bool;
    /// connect 逾時 → Err(kind=TimedOut)；其他 → Err(py_message=Python str(OSError))
    fn connect(&self, ep: &EndpointSpec, t: SockTimeout) -> PalResult<Box<dyn RpcStream>>;   // **P3 修訂（§0.7）**：`SockTimeout { Blocking(Duration), NonBlocking }`；Python `settimeout(0)` 非阻塞語意（Q-10）無法以 Duration 表達
    /// **P3 修訂（§0.7）**：只做 getaddrinfo（Q-10：TCP 位址解析早於 timeout 驗證）；失敗的 PalError 與 connect 內的 gaierror 相同。
    fn resolve_tcp(&self, host: &str, port: u16) -> PalResult<()>;
}
pub trait RpcStream: Send {   // **P3 修訂（§0.7）**
    fn send_all(&mut self, data: &[u8]) -> PalResult<()>;   // sendall；Blocking(d) 為整體上限
    fn recv(&mut self, buf: &mut [u8]) -> PalResult<usize>; // 每次呼叫各自套 timeout；0 = EOF
}
// errno 由 PalError.os_code 提供（cli_trace 的 errno/errno_name）；不另設 last_errno。
pub struct ListenOptions { pub mode: u32, pub group: Option<String>, pub ensure_dir_mode: Option<u32> }
// SC-08 已撤回（OD-14 #3）：維持 Python 基線——bind 後 mode 0o660；ensure_dir_mode 為 None（目錄依基線預設建立，不設 0o700）；
// group（SERIALWRAP_SOCKET_GROUP strip 後非空）有值時另 chgrp，失敗時忽略（與 Python 相同）
pub trait RpcListenerFactory: Send + Sync {
    /// Unix：既有 socket 檔一律 unlink 後再 bind（前置 lock 已探測過存活）
    /// TCP：只允許 LOOPBACK_TCP_HOSTS，否則回錯，訊息逐字照 rpc_win.py
    fn bind(&self, ep: &EndpointSpec, opts: &ListenOptions) -> PalResult<Box<dyn RpcListener>>;
}
/// P5 Task 0 修訂（雙審）：server 端連線；P3 `RpcStream` 維持 client 專用。
pub trait RpcServerStream: Read + Write + Send {
    fn shutdown_read(&mut self) -> PalResult<()>;
    fn set_read_timeout(&mut self, d: Option<Duration>) -> PalResult<()>;
}
pub trait RpcListener: Send {
    fn accept(&mut self, timeout: Duration) -> PalResult<Option<Box<dyn RpcServerStream>>>;  // 有界等待，供 stop 檢查；P5 Task 0 修訂回傳型別
    fn close(self: Box<Self>);                                                          // Unix：移除 socket 檔
}
```

### 4.7 `ConsoleTransport`（PTY／TCP listener／選配 com0com）

```rust
pub enum ConsoleKind { Pty, TcpTelnet }
pub trait ConsoleTransportFactory: Send + Sync {
    fn kind(&self) -> ConsoleKind;
    /// POSIX openpty：master 設 O_NONBLOCK；slave raw（iflag=oflag=lflag=0、CREAD|CLOCAL|CS8、VMIN=1、VTIME=0）。
    /// daemon 同時持有 master 與 slave（keepalive）。vtty 路徑為 /dev/pts/N，不建 symlink
    fn create_pty(&self) -> PalResult<PtyPair>;
    /// 127.0.0.1:0 ephemeral、SO_REUSEADDR、backlog 8、nonblocking；accept 後設 TCP_NODELAY
    fn bind_tcp_console(&self) -> PalResult<Box<dyn ConsoleListener>>;
    /// OD-01 選配；不支援時回 Unsupported
    fn open_com0com_console(&self, port: &str) -> PalResult<Box<dyn ConsoleIo>>;
    /// /proc 掃描外部持有的 pts 路徑；Windows 或不可讀時回 None
    fn held_slave_paths(&self) -> Option<HashSet<String>>;
    /// `/dev/ttyMCU` 端點（P8-T7，皆有預設 Unsupported 實作；Windows 全 Unsupported；daemon 絕不對端點 slave 設 TIOCEXCL）
    fn link(&self, slave_path: &str, link: &Path) -> PalResult<()>;   // makedirs；symlink 原子取代（目標為目錄則失敗）
    fn unlink(&self, link: &Path) -> PalResult<()>;                   // 不存在視為成功
    fn tty_setraw(&self, slave: &PtySlaveRef) -> PalResult<()>;       // 等價 CPython tty.setraw（TCSAFLUSH）
    fn tcgetattr_speed(&self, slave: &PtySlaveRef) -> PalResult<TermSpeed>; // 原始 speed_t 代碼；0＝B0＝未設
}
pub struct TermSpeed { pub ispeed: u32, pub ospeed: u32 }
pub enum Readiness { Ready, TimedOut, Woken }
pub trait ConsoleWriteHalf: Send { fn try_write(&mut self, data: &[u8]) -> PalResult<usize>; } // EAGAIN → Ok(0)
pub struct PtyPair { pub master: Box<dyn ConsoleIo>, pub slave_keepalive: KeepAlive, pub slave_path: String, pub slave_ref: PtySlaveRef }
pub trait ConsoleIo: Send {
    fn read(&mut self, buf: &mut [u8], timeout: Option<Duration>) -> PalResult<ReadOutcome>;
    fn try_write(&mut self, data: &[u8]) -> PalResult<usize>;   // 不阻塞；EAGAIN → Ok(0)
    fn waker(&self) -> Arc<dyn IoWaker>;
    fn has_external_peer(&self, held: Option<&HashSet<String>>) -> bool;
    fn close(self: Box<Self>);
    fn clone_writer(&self) -> PalResult<Box<dyn ConsoleWriteHalf>>;   // POSIX dup(master)、TCP try_clone（P8-T7）
    /// 只等可讀、不讀；Woken 沿用 waker() 的同一喚醒通道；Err 只代表等待本身失敗
    fn wait_readable(&mut self, timeout: Option<Duration>) -> PalResult<Readiness>;
}
pub trait ConsoleListener: Send {
    fn endpoint(&self) -> String;   // "127.0.0.1:<port>"
    fn accept(&mut self, timeout: Duration) -> PalResult<Option<(Box<dyn ConsoleIo>, String /* peer "ip:port" */)>>;
}
```

**P6 細化（07 D-04，Task 0）**：一條 `ConsoleHub` thread 要同時等待多個 PTY master、socket、listener 與 waker，PAL 因此新增 `ConsoleMux`。POSIX 用 `poll(2)`＋eventfd（非 Linux 用 self-pipe）；Windows 用 `WSAPoll`＋loopback socket pair 作 waker；com0com handle 由 PAL 內部 reader thread（有界 channel 64）轉成 mux 事件。mux 需要底層 fd／SOCKET，`ConsoleIo`／`ConsoleListener` 追加 `fn mux_handle(&self) -> MuxHandle`；`MuxHandle` 是 PAL 私有建構的不透明型別（POSIX fd、Windows SOCKET、com0com channel id、fake id），只有同一個 PAL 的 mux 能解讀：

```rust
pub struct MuxHandle(/* PAL 私有：Posix(RawFd) | WinSocket(usize) | Com0com(u64) | Fake(u64) */);
pub trait ConsoleIo { /* 上列 + */ fn mux_handle(&self) -> MuxHandle; }
pub trait ConsoleListener { /* 上列 + */ fn mux_handle(&self) -> MuxHandle; }
pub type MuxId = u64;
pub enum MuxEvent { Readable(MuxId), Writable(MuxId), Hangup(MuxId), Acceptable(MuxId), Woken }
pub trait ConsoleMux: Send {
    fn add_io(&mut self, id: MuxId, io: Box<dyn ConsoleIo>) -> PalResult<()>;
    fn add_listener(&mut self, id: MuxId, l: Box<dyn ConsoleListener>) -> PalResult<()>;
    fn remove(&mut self, id: MuxId) -> Option<MuxEntry>;
    fn set_write_interest(&mut self, id: MuxId, on: bool);
    fn wait(&mut self, timeout: Duration) -> PalResult<Vec<MuxEvent>>;
    fn read(&mut self, id: MuxId, buf: &mut [u8]) -> PalResult<ReadOutcome>;
    fn try_write(&mut self, id: MuxId, data: &[u8]) -> PalResult<usize>;
    fn accept(&mut self, id: MuxId) -> PalResult<Option<(Box<dyn ConsoleIo>, String)>>;
    fn waker(&self) -> Arc<dyn IoWaker>;
}
pub trait ConsoleTransportFactory { /* 上列 + */ fn new_mux(&self) -> PalResult<Box<dyn ConsoleMux>>; }
pub fn select_console_kind(env: Option<&str>, has_pty: bool) -> (ConsoleKind, Option<&'static str>);   // SC-28
```

`/dev/ttyMCU`（`caps.flash_endpoint`）使用同一個 `create_pty`，另加 `link`／`unlink`／`tty_setraw`／`tcgetattr_speed`（見上），皆屬 POSIX-only capability（Windows 回 `Unsupported`，flash 工具直接獨占 COM，不走此模型）。

### 4.8 `ServiceCtl`

**P4-T1 修訂（計畫 Task 1）**：實際簽章以 `crates/sw-pal/src/service_ctl.rs` 為準：`action`／`action_named` 回 `ServiceResult { ok, mode, action, rc, stdout, stderr, error_code, hint, phase }`；`install(def, with_sudo) -> Vec<CmdRecord>`、`install_plan(def)`、`uninstall`、`set_enabled`、`query -> TaskQuery`、`hard_stop`；R5-F1 的 `hold_autostart`／`release_autostart`／`autostart_hold_state`／`hold_autostart_named` 回 `AutostartHoldRecord`／`HoldState`。`SupervisorDefinition` 增 `register_held: bool`（Task 10 reconcile 為 false）。`render_task_xml(&TaskXmlSpec)` 含 `enabled` 欄位。`CompositeServiceCtl` 依模式分派至 `SystemdCtl`（`systemd.rs`）、`WindowsTaskCtl`（`windows_task.rs`）、`WindowsServiceCtl`（`windows_service.rs`）。

```rust
pub enum SupervisionMode { OnDemand, SystemdUser, SystemdSystem, WindowsTask, WindowsService, Other(String) }
pub enum ServiceAction { Start, Stop, Restart, Status }
pub struct SupervisorDefinition { pub mode: SupervisionMode, pub exec: Vec<String>, pub run_user: Option<String>, pub env: Vec<(String,String)> }
pub trait ServiceCtl: Send + Sync {
    /// systemd-*：逐字照 service_ctl.py（NEEDS_SUDO／NO_SYSTEMD 的 hint 字串、rc/stdout/stderr）
    /// windows-task：schtasks /Run|/End|/Query /TN serialwrap；windows-service：sc.exe start|stop|query serialwrap
    /// 其他模式：NO_SYSTEMD 形狀
    fn action(&self, mode: &SupervisionMode, action: ServiceAction, with_sudo: bool) -> PyDictLike;
    /// systemd 由 sw-cli 呼叫 render_user_unit／render_system_unit 產生文字（逐字、無尾端換行）。
    /// windows-task 產生 Task XML 後執行 schtasks /Create /XML <file> /TN serialwrap /F，XML 設定：
    ///   <LogonTrigger><UserId>當前使用者</UserId></LogonTrigger>、<ExecutionTimeLimit>PT0S</ExecutionTimeLimit>、
    ///   <RestartOnFailure><Interval>PT1M</Interval><Count>999</Count></RestartOnFailure>、
    ///   <MultipleInstancesPolicy>IgnoreNew</MultipleInstancesPolicy>、<DisallowStartIfOnBatteries>false、<StopIfGoingOnBatteries>false、
    ///   Principal LogonType=InteractiveToken RunLevel=LeastPrivilege；Exec=穩定入口 bin\serialwrapd.exe
    fn install(&self, def: &SupervisorDefinition, with_sudo: bool) -> Vec<CmdRecord>;
    fn uninstall(&self, mode: &SupervisionMode, with_sudo: bool) -> Vec<CmdRecord>;
    fn wait_stopped(&self, mode: &SupervisionMode, timeout: Duration) -> bool;   // SC-12
    /// R5-F1（§6.1、§12.1 步驟 3）：交接停止前抑制所有監管自動拉起，持久化、只由 release_autostart 撤銷（P4 Task 3）。
    /// systemd：持久 drop-in `serialwrap.service.d/90-serialwrap-update-hold.conf`（`[Unit] RefuseManualStart=yes`、`[Service] Restart=no`）
    ///   ＋daemon-reload＋disable（不帶 --now），以 `systemctl show -p Restart -p RefuseManualStart -p UnitFileState` 驗證；
    /// windows-task：/Change /DISABLE（hold 期間重新註冊的 Task XML `Settings/Enabled=false`）；windows-service：sc.exe config start= disabled；
    /// on-demand：無監管項（sw-cli 持 autostart.lock，SC-18 另以 install-journal.json 存在為閘門）。
    fn hold_autostart(&self, mode: &SupervisionMode, with_sudo: bool) -> Result<AutostartHoldRecord, ServiceResult>;
    fn release_autostart(&self, hold: &AutostartHoldRecord, restore_enabled: Option<bool>, with_sudo: bool) -> Result<Vec<CmdRecord>, ServiceResult>;
    fn autostart_hold_state(&self, mode: &SupervisionMode) -> HoldState;
}
pub struct CmdRecord { pub argv: Vec<String>, pub rc: i32 }   // DF-12：setup 的 "ran" 填實際執行過的命令
```

### 4.9 `ProcessTunnel`（BC-05）、`ProcessCtl`、`ProcScan`、`SignalWait`

**P4-T1 修訂（計畫 Task 1）**：`ProcScan` 方法為 `serialwrapd_instances() -> Result<Vec<DaemonProc>, ScanFailure>`、`serialwrapd_tty_holders(&[PathBuf]) -> (Vec<u32>, HolderScanStatus)`、`pid_alive(u32) -> bool`、`identity_alive(&ProcIdentity) -> bool`；`DaemonProc { pid, socket, tree }`。Windows 掃描除 `serialwrapd.exe` 外另辨識 `python*.exe` 子行程，並以 launcher＋其 Python 子行程去重為單一 daemon 實例（`dedup_launcher_children`；否則每個 Stage 1 daemon 會被誤判為多開，見 Review Focus 3）。`HolderScanStatus` 由 `traits` 再匯出，P5 `HolderReport.status` 沿用同型別。`ProcessTunnel` 方法與 §4.9 原樣；`ProcessCtl` 增 `spawn_daemon`、`poll`、`call_foreground`（P4-T4）。

```rust
pub struct TunnelProc { pub pid: u32, pub group: ProcGroupRef, pub start_ticks: Option<u64> }
// start_ticks：POSIX 取 /proc/<pid>/stat 第 22 欄；Windows 取 CreationTime FILETIME
pub enum ProcGroupRef { Pgid(i32), WinTree }   // Windows 終止時以 Toolhelp32 的 parent 鏈加 CreationTime 驗證整棵樹
pub trait ProcessTunnel: Send + Sync {
    /// stdin=NUL，stdout 與 stderr 都導到 log 檔（append）。POSIX setsid；Windows CREATE_NEW_PROCESS_GROUP|CREATE_NO_WINDOW。
    /// 全程不使用 pipe（BC-05：拿掉 POSIX-only 的轉接依賴）
    /// POSIX 子行程的 pre_exec 須解除從 daemon 繼承的 SIGINT／SIGTERM mask，再 exec。
    fn spawn_detached(&self, argv: &[String], log: &Path) -> PalResult<TunnelProc>;
    /// POSIX kill(pid,0) 加 start_ticks 比對；Windows OpenProcess＋GetExitCodeProcess＋CreationTime。
    /// Windows 上絕不可用 os.kill(pid,0)：在 Windows 那等於終止目標行程
    fn alive(&self, p: &TunnelProc) -> bool;
    fn terminate(&self, p: &TunnelProc, grace: Duration) -> PalResult<()>;   // SIGTERM → 每 0.1s 檢查 → SIGKILL ｜ TerminateProcess(tree)
    fn stderr_tail(&self, log: &Path, max: usize) -> String;
    /// 無 ControlMaster 平台（Win32-OpenSSH）在 readiness 改走另一條路徑（§7.7）
    fn supports_control_master(&self) -> bool;
}
pub trait ProcessCtl: Send + Sync {
    fn spawn_daemon(&self, argv: &[String], env: &[(String,String)], detached: bool) -> PalResult<ChildRef>;
    // POSIX：start_new_session、stdout/stderr→DEVNULL、stdin 繼承；Windows：DETACHED_PROCESS|CREATE_NEW_PROCESS_GROUP。
    // POSIX 的所有子行程 pre_exec 都須解除從 daemon 繼承的 SIGINT／SIGTERM mask，再 exec。
    fn poll(&self, c: &ChildRef) -> Option<i64>; // Windows 保留完整 DWORD exit code
    fn call_foreground(&self, argv: &[String], env: &[(String,String)]) -> PalResult<i64>;   // subprocess.call
    /// Stage 1A 委派：POSIX 用 execve（行程被取代，stdio、exit code、訊號天然一致）；
    /// Windows 用 CreateProcess 繼承 handle，加入 Job(KILL_ON_JOB_CLOSE)，SetConsoleCtrlHandler(NULL,TRUE) 後等待並回傳子行程 exit code
    fn exec_or_wait(&self, argv: &[OsString], env_add: &[(String,String)]) -> PalError;   // **P3 修訂（§0.7）**：委派 argv 須保留非 UTF-8 bytes；成功時不返回，只在失敗時回錯誤
}
pub struct DaemonProc { pub pid: u32, pub socket: Option<String> }
pub trait ProcScan: Send + Sync {
    /// POSIX：/proc/*/cmdline，判定規則逐字照 multi_open.py:27-62，--socket 解析照 :65-83，依 pid 排序。
    /// Windows（SC-17）：Toolhelp32 列出 image 名為 serialwrapd.exe 的行程，command line 取自
    /// NtQueryInformationProcess(ProcessCommandLineInformation)，--socket 解析規則相同
    fn serialwrapd_instances(&self) -> Result<Vec<DaemonProc>, ScanFailure>;
    /// 只掃 serialwrapd 行程的 fd（含自身，RPC-D-10 保留）；Windows 回 status=Unsupported
    fn serialwrapd_tty_holders(&self, tty_paths: &[String]) -> (IndexMapLike<String, u32>, HolderScanStatus);
}
pub trait SignalWait: Send + Sync {
    /// POSIX install 必須在 main 建立任何 thread 前封鎖 SIGINT／SIGTERM；重複 install 為 no-op。
    fn install(&self) -> PalResult<()>;
    /// daemon：SIGINT/SIGTERM（以 signalfd 或 sigwait thread）｜ SetConsoleCtrlHandler（CTRL_C/CTRL_BREAK/CLOSE），再加 Task Scheduler 的 /End。
    /// extra sender 全數 drop 視為停止；CTRL_CLOSE_EVENT handler 立即返回，console 關閉時的有序清理盡力完成。
    fn wait_stop(&self, extra: crossbeam_channel::Receiver<()>);
}
```

---

## 5. `sw-core`：Actor 模型與安全骨架

### 5.1 結構

每個 session 由下列元件組成：

- **`SessionCore`**（`session_core.rs`）：sans-IO 狀態機，介面為 `fn on_event(&mut self, ev: Event, now: Mono) -> Effects`。它持有對外狀態、世代、lease、quiet gate、命令佇列（arbiter）、DeferredBuffer 帳本、drain 狀態。L1 測試直接餵事件序列並斷言 `Effects`，不需要 thread。
- **`SessionActor`**（`actor.rs`）：執行 `SessionCore` 的 thread `serialwrap-session-<COM>`。以 `select_biased!` 從 mailbox 收事件，執行 `Effects`（送 TxJob、啟停 worker、排 timer、回覆 RPC、寫 WAL META、要求 StateStore 持久化）。`Effects` 的執行不得阻塞；需要等待的工作一律交給下列 thread。
- **`IoWorker`**（`uart_bridge.rs`）：每個 `conn_epoch` 一組，包含：
  - **Reader thread**：read → `WalWriter::append(RX)` → 推送到 ConsoleHub → `UartRxChunk` 送進 data lane。
  - **TxWriter thread**（`tx_writer.rs`）：唯一呼叫 `SerialWriter::write_gated` 的地方（一律帶 `FenceSubmitGate`，§5.4）。
- **`OpRunner`**：執行前景長操作的 thread，包括 command execute、file transfer、self-test probe、recover 送按鍵與等待、login FSM、force recover 輪詢。一個 session 同時只有一個前景槽（`ForegroundSlot`），對應 Python 的 `_ForegroundOperation`。OpRunner 送 TX 只能向 actor 取得 `TxPermit`，再交給 TxWriter；等待 RX 使用共享的 `RxWindow`（`Arc<Mutex<RxWindow>> + Condvar`，語意照 06 §4.2 的絕對偏移與 `_rx_trimmed`）。
- **`ConsoleHub`**（`human_console.rs`、`telnet_console.rs`）：每 session 一個 thread，處理 PTY master／TCP socket 的入出向；每個 console 有自己的出向 ring（§5.10）。

全域元件：

- **`SessionManager`**（`session_manager.rs`）：全域 actor thread。負責 device delta、rank（#100）、session 建立與 rematerialize、selector 解析、alias、binding、pin，並把 RPC 路由到各 SessionActor。
- **`StateStore`**（`state_store.rs`）：單一寫入者 thread，原子寫入 `state.json` 並回報結果。
- **`WalWriter`**（`wal.rs`）：Mutex 保護的同步 append（§5.8）。
- **`EventEngine`**：matcher thread 一條（queue 1024）、dispatcher pool 8。

### 5.2 Mailbox（`mailbox.rs`）

| lane | 容量 | 內容 | 滿載策略 |
|---|---|---|---|
| `control` | 256 | RPC 請求、`DeviceAttached/Detached`、`DeviceRelease/Attach`、`SessionRecover*`、`CmdSubmit/Cancel`、`Interactive*`、`Console*`、`WorkerStoppedReceipt`、`WorkerDrainTimeout`、`UartIoError`、`UartTxCompleted`、timer、`Flash*`、`LogCaptureControl`、`FileTransfer`、`TransportStallDetected` | 送端最多等 `rpc_timeout`；逾時的 RPC 請求回 `TIMEOUT` 由 client 處理（daemon 不新增碼）。內部事件送端（worker、timer）一律阻塞等待，不得丟棄 |
| `data` | 1024 個 chunk（每個 ≤8192 B） | `UartRxChunk{epoch, wal_seq, bytes}`、`ConsoleInputBytes{client_id, client_lifetime, input_epoch, bytes}`、`ConsoleDisconnected{client_id, client_lifetime}`（07 D-17(3)：與同 client 輸入同一條 FIFO，不得超車） | Reader 阻塞等待（背壓傳到 OS buffer）。WAL 在進 lane **之前**就已落盤，背壓不會丟失 RX 證據。ConsoleHub 對 mailbox 一律 `try_send`，滿載改走 hub 的有界 `pending`（`CONSOLE_HUB_PENDING_EVENTS=64`）並暫停讀取（07 D-17） |

- 優先序：`select_biased!` 先取 control。但只要 control 內含有依 RX 順序判定的事件，就必須先把同一 `epoch` 中、序號在它之前的 data 處理完。實作方式：每個 RX chunk 帶 `rx_seq`；控制事件若依賴 RX，帶 `after_rx_seq`，actor 處理到該序號前把它暫存。這保證規格 §5.3「不得先處理後段 prompt」。
- 有界處理延遲的目標值（規格 §5.3 要求在 Slice 2.1 前凍結，量測方法由 P5 計畫定義）：control 事件從進 lane 到處理完成 p99 ≤ 20 ms；RX flood（20000 B/10s 的 10 倍）期間仍 ≤ 50 ms。

### 5.3 世代（`generations.rs`）

| 名稱 | 遞增的唯一線性化位置 | 隔離對象 |
|---|---|---|
| `conn_epoch: u64` | `SerialBackend::open_exclusive` 成功、建立 IoWorker 的那一刻（全域單調）。對外的 `bridge_generation` 另依 Python 規則維護（attach 成功才 +1） | 舊 worker 的 completion、receipt、RX；TxPermit |
| `fsm_gen: u64` | (a) boot banner arm quiet；(b) 啟動一次 login／probe／ready-reconfirm run（08 P7 Task 0：刪除原「(c) quiet 被清除」——console unlock run 跨 quiet 清除仍須有效；清除後的過期 `BootQuietExpired` timer 由 `until` 比對自然失效）。`fsm_gen` 亦進 `TxPermit`（06 既有 `TxPermit.fsm_gen: u64`／`FenceReject::FsmMismatch`；floor 語意由 08 Task 7 修訂） | login step timer、quiet timer、`ReadyProbeVerified`、`LoginProbe`／`ReadyReconfirm` permit |
| `owner_gen: u64` | owner 變更：lease 開或關、human raw 授予或撤銷、suspend depth 0→1 或 1→0、soft preempt、self-heal grant（**admission 切換不遞增**，07 D-02） | HumanRaw permit、lease timer（不用於 DeferredBuffer 回放判定） |
| `input_epoch: u64` | BC-02 上下文失效（07 D-02；即 P1 Python `UARTBridge._owner_gen` 的 Rust 名稱，原稱 `deferred_epoch`）：BootBannerDetected、quiet 重新 arm、reboot 命令偵測、drain Phase 1（recovery／io_error／release／clear／bind／shutdown）、FlashSyncMatched。唯一入口 `SessionCore::invalidate_human_input(reason, fx)`；遞增、`FenceState.input_epoch` 與 `CoreDeps.input_epoch_pub` 寫入在同一次 `Fence::with` 內完成（線性化點） | DeferredBuffer 回放、`ConsoleInputBytes` mailbox 輸入、human `TxPermit.input_epoch`（之後才進 OS 的 human job 一律 `InputStale`） |

- 事件攜帶建立時的世代；actor 比對不符就丟棄狀態轉移，但 I/O 證據仍保存（§5.6）。
- 對外的 `drain_timeout_epoch` 取值為 `bridge_generation`，以便與 Python 對照（`SC-04`）。

### 5.4 單一 TX 寫入者與 fence（`tx_writer.rs`）

```rust
pub struct TxPermit { pub op_id: OpId, pub epoch: u64, pub owner_gen: u64, pub class: TxClass,
                      pub source: String, pub cmd_id: Option<String>, pub log: bool,
                      pub input_epoch: Option<u64> /* 07 D-03：只有 HumanRaw／HumanReplay 為 Some */,
                      pub replay_hold: Option<u64> /* 07 D-22：只有 HumanReplay 為 Some(hold_id) */,
                      pub probe_id: Option<u64> /* 09 Task 8：只有 FlashProbe 為 Some(probe_id)；不以 op_id 代替 */ }
pub enum TxClass { Flash, FlashProbe, LeaseOwner, HumanRaw, HumanReplay, LoginProbe, ReadyReconfirm, Command,
                   FileTransfer, SystemRecoverKey, SelfTestProbe, InteractiveOpenCmd }
pub struct FenceState { pub active_epoch: Option<u64>, pub owner_gen: u64, pub frozen: bool /* drain phase1／release */,
    pub quiet_active: bool, pub reconfirm_pending: bool, pub flash_mode: FlashMode /* Off | Probe(probe_id) | Flashing */,
    pub wal_unhealthy: bool, pub cancelled: SmallSet<OpId>, pub in_flight: Option<InFlight>,
    pub human_admission_blocked: bool, pub input_epoch: u64, pub replay_auth: Option<u64> /* 07 D-03／D-22 */,
    pub flash_critical: bool /* 09 Task 8：manager 的 flash-critical 標記；不影響 admit */ }
pub enum FenceReject { StaleEpoch, Frozen, Quiet, ReconfirmPending, WalUnhealthy, Flash, OwnerMismatch, Cancelled,
                       HumanAdmissionClosed, InputStale, ReplayRevoked /* 07 D-03 新增 */ }
pub struct Fence(Mutex<FenceState>);
```

三個檢查位置（規格 §5.2.2）：

1. **Admission**：RPC handler 送 `CmdSubmit` 給 actor，`SessionCore` 依 §5.3 表與 SC-01／02／03 檢查狀態、gate、容量（`SC-06`），再加 `_resolve_session_id` 的 Python 順序。
2. **出列**：actor 把命令交給 OpRunner 前重驗 epoch、owner、quiet／reconfirm、release／recovery、cancel。
3. **OS 提交時（授權與提交同一臨界區，R0-F1）**：TxWriter 出列時先以 `Fence::admit` 做一次快速拒絕（被拒者不呼叫 PAL；通過**不算**授權）。真正的授權發生在 PAL 每次 OS 提交的 `SubmitGate::submit`（§4.2）內：`FenceSubmitGate { fence, permit }` 取 `Fence` 鎖 → 重跑 `Fence::admit`（`permit.epoch == active_epoch`、`!frozen`、class 對應的 gate 規則、世代規則（`owner_gen`／`fsm_gen`／`input_epoch`／`replay_auth`）、`op_id ∉ cancelled`）→ 通過才在**仍持鎖**時呼叫非阻塞的 `os_submit`（POSIX 一次 `write(2)`；Windows 發出 overlapped `WriteFile`）→ 提交有交出 bytes（`Accepted(n>0)`／`Pending`）時於同一臨界區設 `in_flight = Some(op_id, len)` → 放鎖。完成等待（POLLOUT、`GetOverlappedResult`）一律在鎖外。POSIX 部分寫入後的下一段再經 gate 重驗；撤銷後的尾段不交 OS（結果 `Completed(k)`＋`cancelled`，k=0 時 `NotSubmitted`，原因寫入 `TxReport.reject`）。寫入結束後取鎖清 `in_flight`，並把 `TxResult` 交給 WalWriter（只記錄確認的 bytes，`SC-07`），最後送出 `UartTxCompleted`。**禁止**「鎖內驗證、放鎖、再呼叫 OS write」的寫法：兩者之間的 Quiet／換手／drain 會讓失效世代的 bytes 被寫出（規格 §5.2.2「讀一次旗標，過一段時間再 write」）。

   actor 的任何失效操作（drain、release、quiet arm、lease close／expiry、soft preempt、flash freeze、`input_epoch++`、`replay_auth` 撤銷）都在**同一把鎖**內修改 `FenceState`，因此與 OS 提交互斥，形成可測試的線性化邊界：
   - 失效先取得鎖 → 之後每一次 `gate.submit` 都看到新狀態，尚未提交的 bytes 一律不交 OS（zero-TX 只對這類操作斷言，規格 §5.2.2 末段）。
   - 提交先取得鎖 → 失效呼叫阻塞到該次**非阻塞**提交返回（微秒級；不等完成），該段 bytes 已交 OS，記為在途（`in_flight`）並照實記錄，不宣稱可撤回。
   - 鎖不跨完成等待：寫入卡在完成等待（D-state、RTS/CTS 卡住）時，失效操作不被阻塞，Phase 1 仍可立即進行並以 `CancelToken` 收斂（§5.5）。

TxClass 與 gate 規則（規格 §5.2.1）：

| class | 擋下條件 |
|---|---|
| `Command`／`FileTransfer` | `quiet_active`、`reconfirm_pending`；source 以 `human:` 開頭時另見 `DF-02`（OD-14 #5 確認）；passthrough 不 arm quiet／reconfirm，兩旗標恆 false（§5.12，SC-35） |
| `LoginProbe`／`ReadyReconfirm`／`SystemRecoverKey`／`SelfTestProbe` | quiet、`wal_unhealthy`（停止自動 TX，規格 §5.4）；`LoginProbe`／`ReadyReconfirm` 另比對 `fsm_gen`（08 Task 7 `fsm_gen_floor`），與 quiet 一樣在每次 `gate.submit` 臨界區內重跑——出列或呼叫端的 quiet 檢查只算 pre-check（R2-F1；Python Stage 0 對應 02 T20 `tx_class="system_probe"`＋`login_gen`、`set_probe_gate`、`system_permit()`）。quiet 的判定：`LoginProbe`／`ReadyReconfirm` 看 `auto_probe_blocked`（console unlock 不擋）；`SystemRecoverKey`／`SelfTestProbe` 看 `quiet_active`。`SelfTestProbe`（R5-F2，DF-19）`fsm_gen: None`、不比對 fsm_gen，只以 `epoch`＋`quiet_active` 在提交點重驗，與 actor 內 self-test pre-check（AUTOBOOT_QUIET 分支）同義；被 `Quiet` 擋下時回 pre-check 同形的 `AUTOBOOT_QUIET`、零 TX（06 Task 14 `OpOutcome::SelfTestRefused`）；Python 對應 02 T20 `tx_class="self_test_probe"`、`_gate_self_test_quiet_until`（含 console unlock profile） |
| `HumanRaw` | 07 D-03：依序比對 `input_epoch`（不符→`InputStale`）、`owner_gen`（不符→`OwnerMismatch`）、`human_admission_blocked`（→`HumanAdmissionClosed`）；被拒 bytes 依 07 D-15 結算（仍有效轉入 deferred，失效丟棄並診斷） |
| `HumanReplay` | 07 D-03／D-22：依序比對 `input_epoch`（不符→`InputStale`）、專屬回放授權 `permit.replay_hold.is_some() && permit.replay_hold == st.replay_auth`（不符→`ReplayRevoked`）；**不**比對 `owner_gen` 與 `human_admission_blocked`（Python `resume_interactive` 的 flush 不帶 raw token，發生在 admission 開放之前）。任何新操作取得 ownership 時於同一次 `Fence::with` 撤銷 `replay_auth`，之後才進 OS 的回放一律 `ReplayRevoked`、零 TX，`restore_front` 回 deferred |
| `LeaseOwner`／`InteractiveOpenCmd` | 不受 quiet 阻擋；`permit.owner_gen != owner_gen`（lease close／expiry／soft preempt／換手後的舊 lease 世代）→ `OwnerMismatch`。此世代檢查在每次 `gate.submit` 臨界區內重跑（R0-F1） |
| `Flash` | 只在 `FlashMode::Flashing` 時放行 |
| `FlashProbe` | 只在對應的 `Probe(probe_id)` 時放行（`permit.probe_id == Some(probe_id)`） |
| 其他所有 class | `flash_mode != Off` |

`flash_mode` × class 的完整判定（09 Task 8；`Fence::admit` 依此順序，`Err` 一律 `FenceReject::Flash`、零 TX、不記 WAL）：

| `flash_mode` | class | 條件 | 結果 |
|---|---|---|---|
| `Probe(id)` | `FlashProbe` | `permit.probe_id == Some(id)` | 放行 |
| `Probe(id)` | `FlashProbe` | `probe_id` 為 `None` 或不等於 `id`（上一個 probe 的 stale permit；`op_id` 數值相同亦不算） | `Err(Flash)` |
| `Probe(_)` | 非 `FlashProbe`（含 `Flash`） | — | `Err(Flash)` |
| `Flashing` | `Flash` | — | 放行 |
| `Flashing` | 非 `Flash`（含 `FlashProbe`） | — | `Err(Flash)` |
| `Off` | `Flash`／`FlashProbe` | — | `Err(Flash)` |
| `Off` | 其他 | — | 依上表其他 gate |

`flash_mode` 由 actor 依 09 Task 8 的 `FlashSyncProbeStart`／`FlashProbeReleased`／`FlashSyncMatched`／`FlashHolderGone` 在 `Fence::with` 內切換（同一 bridge handle 的模式切換，不換 epoch）；所有 flash 結束路徑（未匹配釋放、HolderGone、drain Phase 1 起點含 I/O error 與 shutdown）無條件設回 `Off`（SC-32）。

Python 基線的 gate 順序也須保留：`UARTBridge.send_bytes` 先套用 flash gate；flash 模式不允許該來源時靜默丟棄，之後才檢查 WAL unhealthy 並拒絕自動 TX。這保留 RPC-H-07 的 flash probe timeout 語意。

Python Stage 0 對應：`UARTBridge._submit_guard` 持 `_tx_fence_lock`，在每次 POSIX `os.write`／每段不超過 64 bytes 的 pyserial write 前重驗 `TxPermit`；manager 推送 quiet／lease／probe gate，arbiter cancel 撤銷命令 permit。

TxWriter 的 job queue 容量 64；滿時 OpRunner 阻塞等待（只有 OpRunner 會送 job）。

### 5.5 Two-Phase Drain Barrier（`drain.rs`）

- **觸發**：`DeviceRelease`、`SessionRecover(force)`、`UartIoError`、`DeviceDetached`（裝置移除或改 path）、`clear`／`bind` 的 detach、daemon shutdown。
- **去重**：`pending_stop: Option<StopOp{ id, kind, waiters: Vec<Reply> }>`。重複的 release 或 recover 加入同一個 StopOp 的 waiters，不會再啟動另一組關閉流程。

**Phase 1**（actor 內同步、在 fence 鎖內）：

1. `active_epoch=None`，`frozen=true`。
2. state 設為 `RECOVERING`（release 也一樣）。Python 現況是 DETACHED→ATTACHING；改為 RECOVERING 屬 `SC-04`。
3. 尚未提交的 TX job 標 `NotSubmitted`。
4. arbiter 中 `accepted` 的命令 → `FLUSHED_BY_RECOVERY`（shutdown 用 `FLUSHED_BY_SHUTDOWN`）。
5. `invalidate_human_input(Recovery／Release)`（`input_epoch++`，DeferredBuffer 整段清空，BC-02；07 D-02）；ownership 清空另依 §5.3 遞增 `owner_gen`。
6. 依 Python `_detach_session_locked` 契約關閉 lease 與 capture。
7. 對 reader 呼叫 `IoWaker::wake()`，對 writer 呼叫 `CancelToken::cancel()`。
8. 排定 `WorkerDrainTimeout{epoch, stop_id}`，3000 ms 後觸發。期限以 actor 處理該停止請求的 `now` 起算；Phase 1 取 Fence 鎖最多只等一次非阻塞提交（§5.4 第 3 點：POSIX 一次 `write(2)`、Windows 一次 overlapped `WriteFile` 發出），不等完成，所以不會把完成等待算到期限之外。Python 參考實作的 Windows `_PySerialPort` 會在鎖內阻塞寫入，對應的有上限取鎖與共同期限見 P1 T07／T20（R3-F3）。

**Phase 2**（IoWorker 內）：

1. reader 回傳 `Woken`；Windows 先 CancelIoEx，再 GetOverlappedResult，已讀到的 bytes 照常落 WAL。
2. writer 完成在途寫入，取得 `TxResult`。
3. WalWriter 記錄所有可確認的 TX；記錄失敗的部分收集到 `unrecorded`。
4. `CloseToken::close` → `CloseReceipt`（POSIX 先 `TIOCNXCL` 解除獨占再關 fd，見 §4.2；否則 PTY master 仍開啟時 PROBE→正式 bridge 重開、release 後外部工具開啟都會 EBUSY）。
5. 送出 `WorkerStoppedReceipt { epoch, stop_id, tx_outcomes: Vec<(OpId, TxResult)>, unrecorded: Vec<EvidenceGap>, wal_error: Option<PalError>, handle_closed: bool }`。`tx_outcomes` 只含該 epoch **尚未結算**的 op（§5.7 TX 帳本結算協定；P5 實作為 `TxLedger`），缺項等同未提交；已結算 op 遺留的 WAL 證據缺口仍列入 `unrecorded`（有上限，溢位以合併計數交回，不靜默丟棄）。

規則：

- 未確認 I/O 收斂或 `handle_closed=false` 時**不得**送出成功回條，改送 `handle_closed=false` 並附錯誤，actor 維持 stalled。
- WAL 不可寫**不阻止**關閉 handle（規格 §5.2.4），但回條必須列出未落盤的證據。

**actor 收到回條後**：

1. 驗證 `epoch` 與 `stop_id`。
2. 套用 BC-03 對在途命令的處置（§5.7）。
3. 依 StopOp 種類收尾：
   - release：StateStore 持久化 released（§5.9）；成功才 `RELEASED` 並回覆所有 waiters。
   - recover／io_error：裝置在 → `ATTACHING` 並啟動 attach；不在 → `DETACHED`。
   - shutdown：回報給 daemon_main。

**逾時**（收到 `WorkerDrainTimeout` 時 StopOp 仍未完成）：

- 維持 `RECOVERING`，設 `drain_stalled=true`、`drain_timeout_epoch=<bridge_generation>`。
- release 的 waiters 收到 `{"ok":false,"error_code":"DRAIN_STALLED","drain_stalled":true,"drain_timeout_epoch":N,"session":…}`（`SC-04`，OD-14 #4 新碼 `DRAIN_STALLED` 取代原 `SESSION_RECOVERING`；`retryable:"no"`、`uart_tx:possible`）。回條 `handle_closed:false` 時同樣維持 `RECOVERING`、`drain_stalled=true`，release waiter 收 `DRAIN_STALLED`。
- 回條遲到時仍完成同一個 StopOp（RELEASED＋持久化）。之後再次呼叫 `device release`，依實際結果回 `already_released`；若仍 stalled，回同形 `DRAIN_STALLED`；drain 進行中但尚未逾時的重複 release 加入同一 StopOp、共用同一期限。
- drain 中的 `device.attach`、`clear`、`bind`、`recover` **維持** `SESSION_RECOVERING`＋drain 欄位（不改用 `DRAIN_STALLED`）。
- 回條到達前，**不得**對同一端點再次呼叫 `open_exclusive`；manager 的 attach 路徑會檢查 `drain_in_progress(by_id)`。

### 5.6 過期事件

- 舊 epoch 的 `UartRxChunk` 已經落 WAL，actor 只丟棄其狀態效應：不 fan-out 給登入 FSM，也不更新 RX 計數。
- 舊 epoch 的 `UartTxCompleted`：WAL 已由 TxWriter 寫入，actor 只把結果記到原 op_id 的命令紀錄。
- 舊的 `fsm_gen` 或 `owner_gen` timer：直接丟棄。

### 5.7 TX 結果處置（BC-03）與命令紀錄

- 每個 op 累計 `confirmed_bytes` 與 `unknown: bool`。
- **TX 帳本結算／退休（R1-F8）**：累計放在 TxWriter 的 epoch 帳本，只保留**未結算** op，不得隨連線存活時間無界增長。
  - 只有 actor 能結算：op 到達終態處理點（命令紀錄已 `complete`，或其完成事件已套用：`OpFinished`、`LoginFinished`、lease close／expiry、human TX 結算等）後恰送一次 `SettleTx{epoch, op_id}`；executor 只送給現行 epoch 的 TxWriter（非阻塞 `try_send`，容量 256；滿時該 op 留在帳本，屬過度保留、不失證據）。
  - drain 的 `aborted_op` 與尚未終態的 op **永不結算**，因此 settle 與 drain 不論誰先到達 TxWriter，BC-03 映射所需的在途證據都在 receipt 中；TxWriter 停止前先套用已到達的 settle。帳本缺項的 op 映射同 `confirmed_bytes=0`、非 unknown。
  - 結算時該 op 的 WAL 證據缺口移入有界的未解決集合（256，溢位合併最舊者為 `{gaps, bytes, first_op, last_op}` 計數）；單一 op 的缺口上限 16，溢位同樣合併。
  - 未結算 op 達 256：**不淘汰任何在途項目**；新 op 的 job 不交 OS（`NotSubmitted`＋`Frozen`、不建項目），並以 `UartIoError{reason:"TX_LEDGER_SATURATED"}` 走既有 IoError drain 收斂（新 epoch 帳本歸零）。
- recovery、release、drain 中止在途命令時，命令紀錄依下列規則處置：
  - `confirmed_bytes ≥ 1`（不論最後結果為 `Completed` 或 `Unknown`）→ `status:"error"`、`error_code:"COMMAND_ABORTED_IN_FLIGHT"`（`retryable:false`）。
  - 所有寫入都是 `NotSubmitted` 或 `Completed(0)` → `FLUSHED_BY_RECOVERY`。
  - 有 `Unknown` 且 `confirmed_bytes=0` → `SEND_FAILED`（沿用既有映射，見 `ERR-7.3-9`）。
- 任何情況都不自動重送。
- 其餘命令紀錄規則逐字照 arbiter.py：`ok:true` 回應中的 `error_code` 不寫入紀錄；cancel 只標記，不中止；history 上限 512，依 `done_at` 字串淘汰。pending 計數規則見 `SC-06`。

### 5.8 WAL Writer（BC-01，`wal.rs`＋`WalFs`）

- `WalWriter { inner: Mutex<WalInner> }`。`WalInner` 持有常駐的 `wal: Box<dyn WalFile>`、`mirror: Box<dyn WalFile>`、`seq`、`file_first_seq`、`last_identity_check_mono`、`dirty_tail: [bool; 2]`（WAL／mirror 各一，R2-F3）、health 計數。
- `append(com, dir, source, payload, cmd_id, loss_flag, meta) -> WalAppend{seq, ok}` 的步驟：
  1. 鎖外計算 b64 與 crc32。
  2. 鎖內 `rotate_if_needed`。
  3. `seq += 1`，取 `mono_ns` 與 `wall_us`。
  4. 序列化。
  5. `wal.write_all_flush(line)`，再 `mirror.write_all_flush(printable)`。WAL 先寫，任一失敗**只重試失敗的那個檔**（`DF-17`）。重試依 `WalWriteError.sent` 承接已寫進度（與 P1 T02 第 3 點的 `sent`／`dirty_tail` 協定逐條一致，R2-F3）；同一 seq 最多出現一次，且不得產生「前綴＋完整行」這類被串接的 NDJSON 行：
     - 該檔 `dirty_tail` 為真時，本次實際寫出的資料為 `b"\n" ++ data`（先終結上一筆殘行；位元組結果與 P1「先寫 `\n` 再寫該行」相同），以下 `sent` 以合併後長度計。
     - `sent == 0`（含開檔失敗）：關閉該 handle、`ensure_dir`、重開，**整段**重寫一次。
     - `0 < sent < len`：**不得重寫整段**；在同一 handle 上只補寫 `data[sent..]` 一次（O_APPEND／FILE_APPEND_DATA＋唯一 writer 持鎖，補寫緊接前綴）。
     - 重試（整段重寫或補寫）仍失敗：若最終已確認長度落在新紀錄殘行內（大於終結 `\n` 的長度且小於總長），設 `dirty_tail=true`；若原 `dirty_tail` 為真且合併寫入的最終確認長度為 0，舊殘行仍未終結，也設 `dirty_tail=true`。兩種情況都須在下一次對該檔寫入前先終結殘行，使其成為讀取端判為無效、被略過的獨立行；其餘情況（例如只確認寫出終結 `\n`）設 `dirty_tail=false`。本筆視為該檔寫入失敗。
     - 全部寫出（含補寫成功）→ 清 `dirty_tail`、本筆該檔成功；`write_all_flush` 已回 `Ok` 後的任何後續錯誤都不得觸發重寫。
  6. 失敗時設 `loss_flag`、遞增 `write_failures`、記錄 `last_write_error`；WAL 的「首次嘗試＋重試」皆失敗（含部分寫入後補寫失敗）即本筆寫入失敗：`write_failures` 只 +1（每筆每檔最多計一次，與 P1 T02 相同），`unhealthy_reason="write_failed"`，下一筆完整寫出才恢復。
- **unlink 偵測**：每筆 append 都檢查 WAL 目錄與檔案名稱；identity／DeletePending 比對平時以 50 ms 節流。若本筆大小檢查將輪替 WAL 或 mirror，先完成該 handle 的 identity 分類，再關閉或清除其身分。分類順序為：目錄不存在 → `dir_missing`；路徑 identity 為 `None` 或 `(0,0)` → `external_unlink`；路徑與 handle identity 不同 → `replaced`；兩者相同但 `unlinked()` 為真 → `external_unlink`。identity 查詢擲 `OSError` 時該次證據視為未知，保留現行 handle 繼續 append，不觸發重建；若該路徑也達輪替門檻，該路徑本次略過輪替，避免清除未能判讀的替換證據。
  命中 WAL 失效時：
  1. 保存舊 identity 與 seq 範圍 `[file_first_seq, seq]`；範圍起點未知時寫 `null` 與 `range_known:false`，重試期間新消耗的 seq 併入終點。
  2. 關閉自身 handle；若外部替換檔已達 rotate 門檻，先依 `>= R` 輪替該檔，再在新現行檔重建紀錄。
  3. 每次到期 append 最多嘗試一次開檔；前三次失敗後的間隔為 10／50／200 ms，第四次起為 1／2／5／5…秒，封頂 5 秒。任何路徑都不持鎖睡眠。
  4. 重開後以 `tail_needs_termination` 檢查既存檔尾端；非空且未以換行結尾時先補一個換行，讓殘行與 META 分開。檢查、終結或 META 寫入失敗都維持不健康並依退避重試。
  5. 成功後先寫 META `WAL_RECREATED_AFTER_EXTERNAL_UNLINK`（§3.8），再寫原紀錄；重建成功沿用既有 `_record_recreated` 診斷欄位與日誌。
  6. 重建失敗時 `health.healthy=false`、`unhealthy_reason="recreate_failed"`，fence 設 `wal_unhealthy=true`（停止自動 TX），記錄仍以 `loss_flag` 回傳。
- **rotate／reset**：同一把鎖內依序 flush、`sync()`、關閉自身 handle、rename；成功後 `sync_dir`，下次寫入時再開啟現行路徑。reset 只輪替大小大於 0 的檔案，兩檔共用同一 UTC 時戳，目錄同步成功後才將 seq 歸零。
  - rotate rename 失敗時，下一筆寫入會重開原路徑並繼續附加，該筆紀錄帶 `rotation_failed:true`。
  - 同名歸檔加 `.N` 後綴（`DF-03`）；POSIX 優先使用原子 no-replace 改名，不支援時改以 hard link 後 unlink，若 hard link 也不支援則檢查目的地後降級為一般 rename；Windows 使用不覆蓋既有目的地的改名。
  - reset 用相同機制，條件 `> 0`，seq 歸 0。
- **shutdown**：flush 加 sync 後關閉（`SC-11`）。
- **啟動**：掃描現行檔，取最大合法 `seq`（與 Python 相同），並記下第一筆的 seq 作為 `file_first_seq`。
- **熱路徑**：每筆 2 次 write syscall，無 fsync，對應規格 §1.2 的 p50 目標。

### 5.9 Release／Attach 的持久化順序（規格 §6.2）

- **release**：Phase 1 → Phase 2 回條（`handle_closed=true`）→ `StateStore::commit(released += {sid: {by_id, released_by, released_at, reason}})`。
  - 原子寫加 fsync 成功後，記憶體才轉 `RELEASED`、回覆 ok。
  - 寫入失敗時記憶體仍標 `RELEASED`（阻擋自動 attach 與自動 TX），回 framing 層 `EXCEPTION`（含 message、無 version），與 Python 相同（`RPC-H-11`）。
- **重啟**：以最後有效的 `state.json` 為準。動態 session 的 released 項目在 init 時保留（`DF-04`）。`_mark_missing_devices` 不得把 RELEASED 降成 DETACHED（`DF-04`）。
- **attach**（`SC-05`）：
  1. 確認沒有 drain 在進行。
  2. 非 force 時做 holder 預檢：`pids` 非空 → `DEVICE_STILL_HELD{pids, holder_unknown:false}`。`force` 只略過這個**開檔前**快照，**不得**略過已識別的外部 holder（規格 §6.2、BC-04）：步驟 3 的 `open_exclusive` 鎖後重掃（§4.2）對 force 一樣執行。
  3. **同步** `open_exclusive`：
     - `Held`（含鎖後重掃識別到的外部 holder，例如未取 flock 的 minicom）或 `AccessDenied` → `DEVICE_STILL_HELD{pids, holder_unknown}`，session 維持 `RELEASED`、不啟動 I/O、UART 零 TX；
     - `NotFound` → `DEVICE_NOT_PRESENT`；
     - 其他錯誤 → 照 Python 非同步失敗的結果（session `DETACHED`、`last_error="ATTACH_FAILED:<kind>"`），RPC 回 ok。
  4. 成功時：清除 released、`StateStore::commit`、state `ATTACHING`、回 ok，login 流程非同步進行。
- **issue 300／BC-12（OD-111，Rust-only）**：一般 attach 因精確 `ATTACH_FAILED:FileNotFoundError` 失敗後，只有 session 為 `DETACHED` 且裝置仍在 manager 清單時，actor 才沿用 reprobe 預算最多自動開埠 10 次，退避 2／4／8／15 秒循環且不設獨立 deadline。其他 `ATTACH_FAILED` 類別不符合資格；開埠成功仍須經原有登入與 READY 判定。quiet、RX idle、released、boot evidence 與所有關閉／交接屏障保持有效，阻擋不消耗次數；release、shutdown、拔除、bind 取消等待或在途重試。耗盡保留錯誤與 `reprobe_exhausted`，由人工 attach／recover 接手。只有 READY 或有效的 `session.attach`、`session.recover`、`device.attach` 重置共用預算；Python 基線凍結不變。

### 5.10 有界資源（規格 §5.4；Slice 2.1 前由 P5 實測凍結）

| 資源 | 上限 | 滿載處置 |
|---|---|---|
| control／data lane | 256／1024 chunk | §5.2 |
| TxWriter job queue | 64 | OpRunner 阻塞 |
| TX 帳本未結算 op（§5.7） | 256 | 新 op 不提交、不建項目，`UartIoError{TX_LEDGER_SATURATED}` → IoError drain；不淘汰在途證據 |
| TX 帳本未解決證據缺口／單一 op 缺口 | 256／16 | 合併最舊者為計數（`gaps`、`bytes`），隨 receipt 交回 |
| TX settle 佇列 | 256 | `try_send` 失敗時該 op 留在帳本（`settle_dropped` 計數） |
| arbiter pending（`CMD_PENDING_MAX`） | 256 | `SESSION_QUEUE_FULL`（`SC-06` 計數） |
| arbiter heap | 等於 pending 上限（admission 保證） | — |
| history | 512 | 淘汰最舊已完成者 |
| BackgroundCapture | 4194304 字元×64 | 截頭（至少留 1 段）；淘汰已結束者 |
| RxWindow | 131072 字元 | 截頭，`_rx_trimmed` 累計 |
| RX 速率視窗 | 4096 項 | 丟最舊 |
| DeferredBuffer | 每 client 262144 B | **整段清空**（BC-02），log WARNING |
| console line buffer | 16385 B | 丟棄整行，log WARNING（`SC-16`） |
| console 出向 ring | 每 console 1 MiB | drop-oldest（`SC-15`） |
| WAL 待寫 | 0（同步 append） | 失敗時 `loss_flag`；不可寫時停止自動 TX |
| matcher queue | 1024 | drop-oldest 加 `event_dropped` |
| dispatcher | 8，每條 rule 1 | 丟新加 `event_dropped` |
| RPC 連線 | 128 | 超過時 acceptor 暫停 accept（kernel backlog 承接） |
| RPC 請求行 | 65536 B | 斷線不回應（`RPC-H-02`） |
| client 回應累積 | 256 MiB（**P3 修訂（§0.7）**：原 16 MiB；登記為 Rust-only 非契約差異，見 `spec-reconciliation.md` NC-01） | 視同 `INVALID_RESPONSE`（Python 無限制；Rust 加上限，不影響正常回應；`wal export --limit 50000` 回應可超過 16 MiB） |
| interactive tombstone | 每 session 16 | FIFO |
| console hub RX 佇列（07 D-18） | 256 chunk | 拒收、計數＋WARNING（由未滿轉滿一筆） |
| console hub 控制佇列（07 D-18） | 64 | `Out(Display)` 丟棄並計數；`Close`／`CloseAll`／`Shutdown` 走 `HubCritical` 旁路 |
| console hub→mailbox 暫存（07 D-17） | 64 事件 | 暫停讀取所有 console io（背壓留在 OS buffer） |
| console 出向 ring Control（07 D-05） | 每 console 64 KiB | 關閉該 console 並 WARNING（SC-31(c)） |
| human TX backlog（07 D-15） | 262144 B | 清空該 client 的 backlog 並 WARNING |
| Telnet console（07 D-18） | 每 session 32 | 暫停 accept（listener 不加入 mux 讀取），數量降下即恢復（SC-31(d)） |
| com0com reader channel（07 D-04） | 64 | reader thread 阻塞（block_sender） |
| reprobe／attach thread | 每 session 或 by_id 1 | inflight 去重 |

### 5.11 Quiet Gate、Lease 與 DeferredBuffer

- **Quiet gate**（`quiet_gate.rs`）：逐字照 05 §7，包括 arm／clear 點、只清 quiet 不清 pending、`_boot_quiet_blocks_probe` 等。
  - submit-time 與 execute-time 都回 `retry_after_s`（`SC-03`）：quiet 中為剩餘秒數（1 位小數）；只剩 pending 時為 `5.0`。
  - `READY_UNCONFIRMED` 不帶 `retry_after_s`。
- **Lease**（`lease.rs`）：沿用 Python 規則，加上 actor 每 1s tick 主動處理到期（`SC-13`），到期後保留 tombstone。`interactive_status` 仍會 touch，不在重試白名單內。
- **DeferredBuffer**（`deferred.rs`）：

  ```rust
  struct DeferredEntry { client_lifetime: u64, input_epoch: u64, bytes: Vec<u8> }   // 以 client_id 為 IndexMap key
  ```

  - 回放時只送 `input_epoch` 等於目前值、且 client（`client_id`＋`client_lifetime`）仍存活的項目；`owner_gen` 只供 HumanRaw permit 與 lease timer（07 D-02）。
  - mailbox 中尚未處理、但帶舊 `input_epoch` 的 `ConsoleInputBytes` 一律丟棄（BC-02 測項）。
  - 沒有發生上下文失效時，照 #53 的正常回放流程。
  - `input_epoch` 只在 BC-02 失效事件時遞增（唯一入口 `SessionCore::invalidate_human_input`）；不可用 `owner_gen` 判定 DeferredBuffer，否則 Soft Preempt 的 suspend／resume 會丟棄應正常回放的輸入。
  - **溢位（07 D-07，逐字照 P1 T09 規則 1）**：某 client 的 entry 附加後長度 > 262144 就刪除該 entry（連同本次 bytes）並寫 WARNING；之後同一 client 的 bytes 開新 entry 照常保留（沒有 poison 狀態）。stale prune、detach、drop、reap 一併刪除該 client 的 entry。
  - **Human TX lane（07 D-15）**：每 session 一條，同時最多一筆 human TX（HumanRaw 或 HumanReplay）未結算，後續依序排在 backlog（上限 262144 B，溢位清空該 client 並 WARNING）；同 client 有未結算 job 或 backlog 非空時新輸入一律排到尾端以保持同源順序。結算：`Completed(len)` 送下一筆；部分或 `Unknown` 不重送（BC-03）；`NotSubmitted` 時 epoch 失效就丟棄，否則 HumanRaw 轉入 deferred、HumanReplay（含 `ReplayRevoked`）以 `restore_front` 放回前端。actor 對 per-session pump thread 只 `try_send`（容量 1），pump 可阻塞送 TxWriter，結算以 control lane `HumanTxCompleted` 回 actor，並對其 `op_id` 呼叫 `settle_tx` 恰一次。
  - **回放保留（07 D-22，R2-F4）**：Python 的 resume flush 在 `_foreground_operation` token 釋放前同步寫完（`session_manager.py:3699-3703`、`:1104-1120`）。Rust 回放走非同步 human lane，因此每個回放點建立 `ReplayHold`，在同一次 `Fence::with` 內設 `FenceState.replay_auth = Some(hold_id)`，HumanReplay permit 帶 `replay_hold: Some(hold_id)`。hold 存在期間 `foreground_busy()` 為 true（佇列不出列、`interactive_open`／`send` 回 `SESSION_BUSY`），最後一筆回放結算才釋放並出列。任何不經佇列的新操作取得 ownership 時，先撤銷 `replay_auth`；之後才到 OS 提交點的回放回 `ReplayRevoked`、零 TX，bytes 放回 deferred 前端，等下一個回放點再送。entry 的 `input_epoch` 在入列前核對；HumanReplay permit 不比對 `owner_gen`／admission，只比對 `input_epoch` 與 `replay_auth`。

### 5.12 Passthrough 安靜升 READY（SC-35）

OD-14 #2：`platform == "passthrough"` 的 session（含 others-template fallback、uboot-template 等帶 ready_probe 者、§6.1 注入的 `windows-default-passthrough`）由 serialwrap 只做「安靜偵測」，不做登入或 prompt 介入；UART 由 agent 自行維護。

- **常數**：`sw_proto::constants::PASSTHROUGH_READY_QUIET_S: f64 = 30.0`（Python `sw_core.constants.PASSTHROUGH_READY_QUIET_S`）；L1 以 `FakeClock` 推進。
- **attach**：`choose_login_plan` 對 passthrough 一律 `LoginPlan::None`：不跑 Login FSM、不送 ready_probe（即使 profile 有 ready_probe）、不做 boot quiet gate。bridge 起來即 `ATTACHED`、`last_error:null`、零 TX。
- **安靜視窗**：`SessionCore` 保存 `quiet_since: MonoInstant = max(進入 ATTACHED 的 mono 時刻, 最後一次 UartRxChunk 的 mono 時刻)`。任何 RX chunk（含人類鍵入的回顯）重新起算；TX 不重算。判定只在既有 1 s `ControlEvent::Tick`：state==ATTACHED、bridge 存在、無 drain／`pending_stop`、非 RELEASED、非 flash 臨界（Probe／FLASHING）且 `now - quiet_since >= PASSTHROUGH_READY_QUIET_S` → 轉 `READY`（零 TX、`last_error:null`）。tick 粒度造成 30～31 s 的轉移點，屬預期。
- **READY 之後**：依一般 READY 流程進 Arbiter（DF-02 照樣適用；human console raw ownership 與 agent 命令的 suspend／resume 同一般 READY）。RX 不會使其降級；`quiet_gate` 對 passthrough 不 arm boot-banner quiet、不跑 READY reconfirm，`AUTOBOOT_QUIET`／`READY_UNCONFIRMED` gate 永不觸發。只經 §5.5 drain 路徑（`UartIoError`、`DeviceDetached`、release、clear、bind、recover force）離開 READY，恢復後 ATTACHING → ATTACHED（不 probe）→ 重新累計 30 s。
- **Admission**：ATTACHED 的 passthrough 收到 `CmdSubmit` → `{"ok":false,"error_code":"SESSION_NOT_READY","passthrough_ready_in_s":<f64，round 1 位，≥0>,"session":…}`（鍵序 `ok, error_code, passthrough_ready_in_s, session`），不再回 `PROFILE_NOT_COMMAND_CAPABLE`。`PROFILE_NOT_COMMAND_CAPABLE` 只保留給非 passthrough 且 ready_probe 為空的 profile 在 ATTACHED，以及 `file.push`／`file.pull` 對 passthrough（任何 state）。`command_capable` 定義不變（仍由 ready_probe 推導，flash 偵測候選依賴它）。
- **line／background 完成條件**（只用既有機制）：(1) 有 `completion_regex` → #230 producer 完成；(2) 否則 profile `prompt_regex` 符合 `valid_completion_regex` 規則（可編譯、非空、`search("")` 不命中）→ 既有 prompt 完成；(3) 否則（如 others-template 的 `.*`）→ 沿用既有等待迴圈（有 RX 續等、連續 `min(timeout_s, 30)` 秒無新 RX 或 effective timeout 到即停），回既有 `{"ok":false,"error_code":"PROMPT_TIMEOUT","partial":true,"recovery_action":"NONE"}`，capture chunks＝清理後 RX。passthrough 未命中時 OpRunner **不送** `SystemRecoverKey`（CTRL_C／CTRL_D）、**不**轉 ATTACHED、**不** force recover，session 維持 READY。completion_regex 命中且 prompt_regex 不可用時，stdout＝`clean_text(pre_offset 起至完成標記結尾的 RX)`。reboot 命令特例不套用（當一般 line 命令）；interactive 模式不變。
- **self-test**：passthrough 永不 TX。READY → `classification:"PASSTHROUGH"`、`recommended_action:"none"`；ATTACHED → 既有 PASSTHROUGH 分支（console_attach／fallback suggest）並加 `passthrough_ready_in_s`。
- **recover**：REPROBE 不 probe；未 READY 時依 SC-34 形狀（`error_code:"SESSION_NOT_READY"`、`last_error:null`）；force 走既有 clear＋reattach（10 s 內通常未滿 30 s → 既有 `FORCE_RECOVER_TIMEOUT`）。`session.attach` 對 passthrough ATTACHED 不 probe，回 `{"ok":true,"session":…}`。
- 不新增錯誤碼、不新增 WAL META 事件。

---

## 6. `sw-daemon`：組裝、framing、分派

### 6.1 啟動與停止（`daemon_main.rs`）

順序逐字照 02 §3.2，唯一例外為 SC-19 判定（T13 規格 4，審查修正 2026-10-17）：OD-11 allowlist 判定必須最先執行，早於 `ensure_runtime_dirs` 與 lock，因為 Service 建構內的 `SessionManager.__init__` 會寫入 `state.json`，被拒時不得留下任何副作用。

1. 取得 OD-11 allowlist 判定（`SC-19`）；違規時 stderr `serialwrapd: TEST_DEVICE_ALLOWLIST_REJECTED: <reason>`，exit 2，且不建立任何 runtime 目錄、不取 lock、不建 Service。
2. `ensure_runtime_dirs`。
3. `load_profiles`；結果為空時 stderr 印 `serialwrapd: no profiles loaded`。
4. Windows device backend 時注入 `windows-default-passthrough` template（依 capability 判斷）。此 template 為 `platform=passthrough`，同樣適用 §5.12 的安靜升 READY（`SC-35`）。
5. `instance_lock.acquire`；失敗時 stderr `serialwrapd: DAEMON_ALREADY_RUNNING`（或 `SOCKET_UNAVAILABLE`），exit 2。步驟 3 在前，空 profile dir 時 stderr 先有 `no profiles loaded` 一行（Python 基線實測）。
6. 載入 `state.json`（`StateLoadError` → 釋放鎖、exit 3）→ 建 SessionManager（建構子尾端啟動存檔）→ 建 Service（帶入步驟 1 的 allowlist 判定）。
7. 依序 initial scan → rank（`prepare_dynamic_rank`）→ `update_devices` → bootstrap attach → watcher.start（P1 `DF-14`：`scan → rank → update → bootstrap_attach → watcher.start`，與 Python `test_service_start_scans_before_watcher_thread` 相同；P5-T19 修訂，原「watcher.start 在 bootstrap 之前」為誤植）→ flash endpoint（P8）。
8. 綁定 RPC，再寫入 config.yaml 的 `socket_path`（重新讀取 SC-09 讀取目標、寫入 SC-09 寫入目標）；寫入失敗印 stderr `serialwrapd: 寫入 config.yaml endpoint 失敗（非致命）: <msg>`，視為非致命。
9. `signals.wait_stop`（POSIX SIGINT／SIGTERM、`daemon.stop`；Windows console ctrl 見 NC-07）。

SC-19 判定（步驟 1）讀取 config.yaml 時（P5-T19，parity #46／#47）：缺檔 → 未設定；存在但讀取／UTF-8／YAML 失敗 → 以 Python 對同一輸入的例外類別名（對照表 `contracts/golden/allowlist_unreadable_config.tsv`）走 `decide_on_unreadable_config`：env allowlist 非空依 env、非隔離實例視為未設定、隔離實例 `invalid config.yaml: <類別名>` 拒絕（exit 2）。

Stage 0 測試鉤子（P5-T19，parity #3／#4／#68）：產品 build 亦讀 `SERIALWRAP_TEST_KILL_AFTER_SAVE`／`SERIALWRAP_TEST_PAUSE_BEFORE_RELEASE_SAVE`，經 `SessionManager::set_persist_observer` 掛在 release 持久化 commit 前後；僅 SC-19 隔離判定通過時生效，非隔離實例只寫 `contracts/daemon_logging.yaml` 凍結的 WARNING。test-fakes 的 `DaemonHooks.{before,after}_state_commit` 掛在同一 release 持久化點（非每次 `StateStore` commit：啟動存檔也會 commit）。

停止順序（P8 Task 12；子步驟 1a～1c、5a 屬 1～7 範圍內）：

1. `server.stop_accept()`：停 accept 並 close listener、對全部連線設停止旗標，**不等**進行中的 handler（避免 600 s 的 `file.push` 卡住停止序）；閒置／半行連線 100 ms 內結束，handler 內的連線寫完該筆回應後結束。
   - 1a. `manager.begin_shutdown()`：stopping gate。之後熱插 Delta／Tick reattach、`RequestAttach`、bootstrap、bind／clear／recover／device.attach 重開一律不開 UART、不建 session 或 worker（RPC 路徑回 EXCEPTION `daemon stopping`）；已越過 gate 的在途 attach 納入第 3 步的 drain 集合；也擋住第 2 步 flash 結束時 SC-32 延後的 DeviceDetached reconcile 重開（R1-F2）。
     - issue 282：若 echo-paced 傳輸持有尚未送行尾的命令列，先設待凍結並喚醒該傳輸；持有者最多用 750 ms 完成行尾，否則送 `\x15\n` 清行。所有 session 共用最多 1250 ms；實耗時間自第 3～5 步共用的 5 s drain 預算扣除。其他取消來源不變。
   - 1b. `watcher.stop()`：送停止訊號並最多等待 2 s；thread 收斂則 join，逾時輸出 WARNING 並 detach；channel 殘留的 Delta 由 1a gate 丟棄（gate 先於 watcher.stop，watcher 最後一輪送出的 Delta 也被擋下）。
   - 1c. `engine.close_intake()`：matcher 停止、dispatcher 不再 spawn handler；已在跑的 handler 不中斷，與第 3～5 步並行（P7 Task 15；P1 Python 為 engine.stop → watcher.stop → drain，Rust 把 engine 拆成 1c 關 intake 與 5a 有界收斂，handler 與 drain 並行而不先耗盡 5 s）。
2. `flash_endpoint.stop()`：設 `EndpointShutdown`（唯一設定點）並喚醒本次 `FlashRunCancel`，join 端點 thread 2.0 s（Python `FlashEndpoint.stop` 的 join 值），pump 結束送 `FlashHolderGone`，unlink `/dev/ttyMCU`。位於 drain 之前，避免 pump 與 drain 同時持有 fence。回條 `joined==false` 或 `unlinked==false` → `incomplete` 記 `flash endpoint stop incomplete: <stalled_threads 以 , 串接>`。無端點（Windows）視為收斂。
3. 所有 session drain Phase 1（`SessionManager::shutdown_phase1`）：送 Shutdown（fence 凍結、RunCancel、取消進行中的檔案傳輸、排隊命令 `FLUSHED_BY_SHUTDOWN`），並以同一 control lane 的查詢作屏障，返回時 Phase 1 已在每個存活的 actor 執行過。第 3～5 步與 5a 共用 5 s 期限（`SC-11`）。
4. `server.join_handlers(剩餘期限)`：被第 3 步取消的 handler 寫完回應後結束；期限到仍在執行者不再等待，依 accept 順序回傳其 method，stderr WARNING 並記 `rpc handlers did not converge: <methods 以 , 串接>`。P5 的「先等 handler 自然結束、上限 20 s」（F100 勘誤）屬舊順序，P8 起不再使用。
5. Phase 2 回條（`SessionManager::shutdown_phase2`，TxWriter 先 flush 聚合 TX，P8 Task 5）；未回條的目標記 `drain stalled: <session_id 以 , 串接>`。回條後對每個 session 再以 `FLUSHED_BY_SHUTDOWN` 終結仍為 accepted 的命令（Python `unregister_session`）。
   - 5a. `engine.stop(第 3 步的共用期限)`：等仍在跑的 handler；逾時以 `HandlerSpawner` 終止整個 process group／Job，再最多 100 ms 回收；未回收者記 `event handlers not reaped: <rule_id 以 , 串接>`。必在第 6 步前返回，handler 行程樹不得活過 WAL close 與 lock.release（P7 Task 15／16-wire、P8 Task 12）。
6. WAL flush＋sync＋close；失敗記 `WAL sync failed: <py_message>`。
7. lock.release；Unix socket 檔移除。全部收斂 → exit 0；否則 stderr 一行 `serialwrapd: shutdown incomplete: <incomplete 依停止序以 "; " 串接>`，exit 1，不宣稱優雅停止。各步驟皆有界等待，失敗不阻擋後續步驟（必走完 1～7），只累積到最終 exit code（P5 Task 19、P8 Task 12；SC-11 細化，DF 候選；Python 基線此情境 exit code 不改，不屬 A/B 比較範圍）。

停止序進行中的第二次 SIGTERM／SIGINT 只寫一行 log（POSIX sigwait thread：`serialwrapd: 停止序進行中，忽略重複的停止訊號 <名稱>`），不改變上述步驟與結果。

其他規定：

- 未攔截的 panic：exit 1（P5-T19 panic 政策：`main.rs` 的 panic hook 只把 thread 名、位置與訊息寫 stderr，不 exit；各工作 thread 以 `catch_unwind` 隔離——RPC handler 轉 `EXCEPTION` 回應、actor 事件／RX chunk／watcher tick 記 WARNING；`daemon_main::run` 外層 `catch_unwind` 攔下主流程 panic 回 1）。停機未收斂亦 exit 1（見停止順序第 7 步），讓 `Restart=on-failure`／Task Scheduler RestartOnFailure 能辨識異常停機。由 `daemon.handoff_stop` 觸發的停機同樣可能 exit 1；update／rollback／回退／復原／`supervision-mode set` 的 CLI 在交接前已 `hold_autostart`（§4.8、§10.2，R5-F1），因此不會在切換期間被監管器拉起；daemon 端不為交接改變 exit code。
- logging 輸出到 stderr，格式 `%(message)s`，只輸出 WARNING 以上，訊息模板逐字照 10 §G-01（`GAP-G-01`）。
- 無參數執行時，所有路徑都由 env 決定（regression ThrowawayDaemon 依賴此行為）。
- 執行檔名固定為 `serialwrapd`，以符合 multi_open 的偵測規則。

**Stage 1 launcher 模式**（`launcher.rs`）：`serialwrapd` 啟動時讀 release manifest（§10）。若 `components.daemon.implementation == "python"`：

- POSIX：`execve(daemon.entry + argv)`；entry 指向 `<bundle>/py/serialwrapd.py`，argv 尾段以 `serialwrapd.py` 結尾，符合 multi_open 規則 2。
- Windows：以 Job Object 承載 Python 子行程並等待，exit code 照傳。

這樣同一個執行檔名在 Stage 1（啟動 Python）與 Stage 2（Rust 本體）都成立，不需要任何 cfg。

### 6.2 Framing（`framing.rs`，對應 `serve_connection`）

每條連線一個 thread，在同一連線內逐行依序處理（允許 pipelining）。

1. 讀到 `\n` 為止；內容超過上限時**關閉連線、不回任何 bytes**。上限邊界由 Stage 0 擷取 asyncio `readuntil` 的實測值（`RPC-H-02`）。
2. 以 Python `bytes.strip()` 的字元集 `b" \t\n\r\x0b\x0c"` 去頭尾；空行略過。
3. `decode_utf8_replace` → `pyjson::loads`。失敗回 `{"ok": false, "error_code": "INVALID_JSON"}\n`（`RPC_EARLY`，有空格、無 id、無 version）。深度超過上限時關閉連線。
4. 不是 object → `{"ok": false, "error_code": "INVALID_REQUEST"}\n`。
5. `id` 取原值，缺省為 null；`method` 不是 str → `{"id":…,"ok":false,"error_code":"INVALID_METHOD"}`（compact，無 version）。
6. `params` 不是 object → 當成 `{}`。
7. `method=="daemon.stop"` → `{"id":…,"ok":true,"stopping":true}`，並觸發 stop。
   `method=="daemon.handoff_stop"`（SC-11 交接停止，R1-F1；P8 Task 14 實作，之前的 Rust artifact 落到第 8 步回 `METHOD_NOT_FOUND`，CLI 據此 fail-closed 拒絕更新）→ 呼叫 `sw_core::admission::AdmissionGate::freeze_if_idle(reason)`：閒置 → `{"id":…,"ok":true,"stopping":true,"handoff_token":<32 hex>}`（無 version）寫出後觸發與 `daemon.stop` 相同的 stop；忙碌 → `{"id":…,"ok":false,"error_code":"FLASHING_BUSY"|"SESSION_BUSY","busy":[{com,state,foreground_busy,outstanding_commands,interactive_session_id,recovering,ops}]}`，不凍結、不停止。`AdmissionGate` 是所有新操作的共同 admission 邊界（單一 `Mutex`，葉鎖，持有時不得送 actor 訊息或做 I/O）：service 分派在把任何「`side_effects` 非空且 `retryable_readonly==false`」的方法交給 SessionActor／CommandRegistry 之前 `admit(kind, com)`（ticket 持有到該操作終態：命令紀錄終態、file 傳輸返回、lease close／expire），flash endpoint 在 sync-probe 寫第一個 byte 前 `admit("flash", com)`（被拒則端點沉默、不進 FLASHING），SessionActor 在狀態轉移時同步發布 `recovering`／`flashing`／`lease` 旗標；`freeze_if_idle` 與 `admit` 同鎖，故操作要嘛在凍結前取得 ticket（交接回忙碌），要嘛在凍結後被拒（`FLUSHED_BY_SHUTDOWN`＋`reason:"handoff_frozen"`，零 TX、零狀態改寫）。**TX fence 補充（R1-F1）：** `freeze_if_idle` 成功後，SessionManager 在同一把 manager lock 內重查 session 與 bridge，再凍結背景來源與既有 bridge 的新 TX；已通過提交檢查的 TX fence 必須於有界期限內收斂。任一 fence 逾時回 `SESSION_BUSY` 且 `busy[].ops` 含 `tx.in_flight`，不回成功、不停止 daemon；只撤銷本次新建的 admission／背景／bridge 凍結。shutdown 凍結已接手時，handoff rollback 不得撤銷它。SC-11 停止序 Phase 1 的 `TransferAbort`／撤銷前景命令／flash pump 停止是**中止**，只有經交接 ok 的停止才保證沒有可被中止的不可安全中止操作。
8. 其餘交給 `service.rpc`。
   - handler 回 `Err(PyErr)` 或 panic 時，回 `{"id":…,"ok":false,"error_code":"EXCEPTION","message":…}`，無 version。
   - 正常時 `resp={"id":id}`，再依序併入 result；result 若含 `id` 會覆寫值，但位置仍在第一個。
9. 以 `RPC_WIRE` 序列化。client 斷線不取消 handler；沒有請求逾時。

**保留的 Python quirk**（對照調和表）：

| 行為 | 調和表 ID |
|---|---|
| 超長行斷線不回應 | `RPC-H-02` |
| NaN 接受並回送 | `RPC-H-03` |
| early 回應格式不一致 | `RPC-H-04` |
| params 非 object 時靜默改為 `{}` | `RPC-H-06` |
| `EXCEPTION`、`INVALID_METHOD`、`daemon.stop` 回應無 version | `ERR-7.1-g` |
| result 的 `id` 覆寫 | 本節第 8 步 |
| 重複 key 取後者 | §3.3 |

**修正或改變的行為**：

| 行為 | 調和表 ID | 說明 |
|---|---|---|
| 阻塞 method 拖住所有連線 | `RPC-H-12` | Rust 沒有單一 event loop，屬內部實作差異 |
| 例外訊息文字 | `RPC-H-08` | `EXCEPTION.message` 非契約 |

### 6.3 分派器（`service.rs`）

```rust
pub fn rpc(&self, method: &str, params: &PyDict) -> Result<PyDict, PyErr> {
    let mut r = self.dispatch(method, params)?;
    r.setdefault("version", PyValue::Str(self.version.clone()));
    Ok(r)
}
fn dispatch(&self, method: &str, p: &PyDict) -> Result<PyDict, PyErr> {
    match method {
        "health.ping" => Ok(pydict!{"ok"=>true, "pong"=>true}),
        "health.status" => self.health(),
        "mcu.patterns" => …,
        // … 共 53 個分支，順序與 service.py:705-1174 相同，每個分支內的強制轉型照 02 §7 逐行對照 …
        _ => Ok(pydict!{"ok"=>false, "error_code"=>"METHOD_NOT_FOUND", "method"=>method}),
    }
}
```

- 這是平面 `match`，不使用 registry 或 macro 生成，對應 CLAUDE.md「RPC 路由是平面 if/elif」。
- 所有 session 類 method 經 `SessionManager::route(selector)` 轉成 actor request，並以有界 reply channel 等待。等待上限：一般 method 60 s，`LONG_RPC_METHODS` 與 file 類 600 s。逾時時回 framing `EXCEPTION`（`message="internal timeout"`）。這條路徑在正常情況下不可達，屬防禦用途。
- `health.status` 的 key 順序照 02 §7.1，額外欄位：
  - `test_device_allowlist`：只在啟用時出現（`SC-19`）。
  - Windows 的 `multi_open` 由 `ProcScan` 提供（`SC-17`）。

---

## 7. `sw-cli`

### 7.1 結構與輸出

- `main.rs` 流程：
  1. 取得 `effective_argv`。
  2. argparse 相容層 `parse`。
  3. 處理 JSON 邊界：只對 `connect`／`benches` 生效，`_json_boundary_command_from_argv` 逐字移植，包括 `--socket connect` 的 quirk。
  4. 依 `args.cmd` 平面分派。
  5. 回傳 exit code。exit code 總表逐字照 01 §2.4。
- `output.rs`：`print_json`（`CLI_STDOUT`）與 `format_err_line`，後者格式為 `serialwrap: {ctx }failed: {code|message|UNKNOWN_ERROR}[: msg][（hint: …）]`，用全形括號；另有 `warn_version_mismatch`，訊息與輸出順序照 01 §1.2 與 §6.15。
- stdout、stderr 一律寫 UTF-8 bytes，等同 `force_utf8_stdio`。CLI 不安裝訊號 handler：Ctrl-C 走預設行為（shell 看到 130）；`BrokenPipe` 時 exit 1、不印 traceback（`GAP-G-08`）。
- 20 個頂層群組依 parser 註冊順序：daemon、device、session、alias、cmd、stream、log、file、wal、mcu、remote、connect、benches、event、supervision-mode、service、setup、doctor、profile、skill。子命令、旗標、dest、預設值與 params 組裝逐字照 01 §6，`cli_spec.rs` 以宣告式表格描述。新增的 `daemon restart`、`remote stop`、`supervision-mode set`、`setup --rollback` 見 SC-20～23。

### 7.2 argparse 相容層（`argparse/`）

- 支援的功能：
  - positional、`nargs='*'`；
  - action：store、store_true、count、append、version、help；
  - `type=int` 與 `type=float`，錯誤訊息如 `argument --retries: invalid int value: 'x'`；
  - choices，訊息如 `argument action: invalid choice: 'x' (choose from 'start', 'stop', 'restart', 'status')`；
  - required；mutually exclusive group（含 required）；
  - subparsers：`required=True`、`metavar="<group>"`／`"<command>"`、`title`；
  - `allow_abbrev`：唯一前綴縮寫；有歧義時訊息為 `ambiguous option: --s could match --socket, …`；
  - `--opt=value`、`-vv`、`--` 分隔。
- help 與 usage 移植 CPython 3.12 的 `HelpFormatter` 與 `RawTextHelpFormatter`：
  - 寬度取 `COLUMNS` env，其次 `terminal_columns()`，皆無時用 80，再減 2；
  - `max_help_position=24`；
  - 長度以 code point 計，CJK 也算 1，與 Python `len()` 相同；
  - 段落標題為 `options:`；
  - epilog 原文輸出。
- 錯誤一律走 stderr：`usage: …\n{prog}: error: {msg}\n`，exit 2。
- golden：`scripts/rust/capture_cli_help.py` 以 Python 3.12 對每個 parser 路徑擷取 `--help`（`COLUMNS=80` 與 `120`）以及約 60 個錯誤情境，存入 `contracts/cli_help/`。Rust 單元測試與 `tests/contract_blackbox` 都比對這份 golden。基線 Python 版本固定 3.12（CI 版本）。
- **P3 修訂（§0.7）**：argparse 方言釘 **CPython 3.12.3**（`invalid choice` 引號與 `--help` 子命令欄寬在 3.12.x 間不同，同一 Rust 引擎只能對齊一個方言）。

### 7.3 Endpoint 解析、client、trace

- `endpoint_resolve.rs` 移植 01 §4：解析優先序、dangling fallback 與通知文字、`_EndpointResolutionError` 的 exit 1。
- `client.rs` 移植 01 §3：
  - 每次呼叫開新連線；請求 key 順序為 `id`、`method`、`params`；
  - `recv(65536)` 累積到出現換行；
  - 錯誤分類與 message 照 Python `str(OSError)`，由 PAL `py_message` 提供；
  - 白名單重試、退避、TIMEOUT enrich；
  - 回應不是合法 JSON 時回 `INVALID_RESPONSE`（`DF-06`）。
- `cli_trace.rs` 移植 01 §5：key 依插入序、`endpoint_id` 用 sha256、層級解析與 `SERIALWRAP_LOG_LEVEL`。

### 7.4 Stage 1A 委派（`delegate.rs`）

委派集合（1A 未承接）：`daemon`、`service`、`supervision-mode`、`remote`、`connect`、`benches`、`setup`、`doctor`。

1A 原生承接：其餘 12 個群組全部，包含 `session console-attach/console-detach`（純 RPC，`CLI-11.08`）、`profile test`（用 pyre）、`skill`（內嵌 `SKILL.md` 與 `SKILL_WINDOWS.md`，以 `include_str!` 取得，sha256 golden 照 09 §6），以及 `--bench` 解析（只讀 `benches.state.json`）。

**Python entry 的取得**：

- 只從 release manifest 的 `components.python_cli_delegate.entry` 取得絕對 argv，例如 `["<bundle>/py/bin/python3","-I","-B","-m","sw_core.cli"]`；Windows 為 `["<bundle>\\py\\python.exe","-I","-m","sw_core.cli"]`。
- manifest 的位置：
  - POSIX：`current_exe()` 的 realpath 的上一層目錄中的 `release-manifest.json`；
  - Windows：`bin\current-release.json` 指向 `versions\<v>\release-manifest.json`（§10.2）。
- 找不到 manifest 或 entry 不是絕對路徑時：stdout `{"error_code":"INTERNAL_ERROR","message":"delegation target unavailable: <reason>","ok":false}`，stderr 鏡像，exit 1。
- **絕不搜尋 PATH**。開發與測試以 `scripts/rust/mkbundle.sh --dev` 建立含 manifest 的暫時 bundle。

**遞迴防護**：

- 委派時設 `SERIALWRAP_DELEGATE_DEPTH=<n+1>` 與 `SERIALWRAP_DELEGATE_ARGV_SHA=<sha256(argv)>`。
- Rust CLI 在 depth ≥ 2 或 argv sha 與本次相同時拒絕再委派，錯誤形狀同上，message 為 `delegation recursion detected`。
- 合法的 Rust→Python→Rust 鏈（例如 Python setup 內部執行 `serialwrap daemon stop`）depth 為 1，不受影響。

**保真要求**：

- argv 原樣傳遞（含全域選項）；env 繼承，並加上三個變數（**P3 修訂（§0.7）**）：`SERIALWRAP_DELEGATE_DEPTH`、`SERIALWRAP_DELEGATE_ARGV_SHA`、`SERIALWRAP_RELEASE_MANIFEST=<manifest 絕對路徑>`（Python `python -m sw_core.cli` 下 `find_release_manifest(argv0)` 找不到 bundle manifest；登記為 `spec-reconciliation.md` NC-03）。
- stdin、stdout、stderr 直接繼承，不經 pipe。
- exit code 原樣回傳；POSIX 以 `execve` 取代行程，訊號語意天然一致；Windows 見 §4.9。
- Rust 端不重送、不重試、不自行加逾時。
- 委派前**不做任何輸出**。

### 7.5 重試白名單

`health.ping`、`health.status`、`session.list`、`session.get_state`、`session.activity`、`session.console_list`、`session.log_status`、`device.list`、`alias.list`、`mcu.patterns`、`mcu.status`。

只有這 11 個 method 在 `--retries` 下重試，且只在 transient 錯誤碼 `{TIMEOUT, SOCKET_ERROR, EMPTY_RESPONSE}` 時重試。`session.interactive_status` 與所有 event、file、log 類 method **永不重試**。event dispatch 不轉送 `--retries`，與 Python 相同。

### 7.6 Stage 1B 承接

`doctor_cmd.rs`、`setup_cmd.rs`、`service`、`supervision-mode`、`remote_tunnel.rs`、`connect`、`benches`、`daemon start/stop/restart/status` 全部改為原生，行為逐字照 01 §6.11～6.19、§7 與 07 §5～§9。調和表的 DF 與 SC 項目在 Python Stage 0 先改，Rust 照修正後的基線承接。新增功能：

| 項目 | 內容 | 調和表 |
|---|---|---|
| `windows-task`／`windows-service` 模式 | — | `SC-24` |
| `setup --rollback` 與版本目錄 | — | `SC-23` |
| `supervision-mode set` | — | `SC-22`（交接護欄同 §10.2 update 第 2～3 步、`--force` 不覆寫，R1-F3） |
| `daemon restart` | — | `SC-20` |
| `remote stop` | `close` 的別名 | `SC-21` |
| Windows on-demand 首次需求自動啟動 | — | `SC-18` |
| doctor `version_pairing` 檢查 | — | `SC-25` |
| setup 物化 `serialwrap-minicom` 等 wrapper | 原樣複製 `.sh` 資產，只在 POSIX 物化；Windows 不物化 | — |

### 7.7 remote（BC-05）

POSIX 路徑逐字照 07 §8：argv、identity、registry、`ControlMaster`／`ControlPath`、`ssh -O check`、role probe、`_bind_is_loopback_only`。

Windows（`ProcessTunnel::supports_control_master()==false`）的差異：

- **readiness**：
  - connect：直接對本地 forward 做 `health.ping`（2.0 s）；
  - expose + tcp：另開一條 ssh 連線執行 `ss -ltnH 'sport = :<port>'`，不使用 ControlPath；`BatchMode=yes` 放在使用者 `ssh_opts` 前。rc 非 0、輸出為空或尚未列出該 port 都視為尚未就緒並在期限內輪詢；已列出 listener 但 bind 不是 loopback 時立即以 `REMOTE_BIND_UNVERIFIED` 拒絕並清理；期限內始終未能驗證時也 fail-closed 清理，不回報 `active` 或保留未驗證隧道。
  - expose + `--remote-socket`：以獨立 ssh 執行 `test -S <remote_socket>`；只有 rc 0 才視為 ready，行程存活本身不足以證明 forwarding 已建立。
  - 無 ControlMaster 時，ssh check 只提供行程存活資訊；`active` 必須另有上述 role probe 或 `health.ping` 的正面證據。
- **registry 鎖**：改用 `FsOps::file_lock_exclusive`（LockFileEx）。
- **存活判定**：`ProcessTunnel::alive`，不用 `os.kill`。
- **停止**：先以 registry 的 CreationTime 核對根行程身分，再以 `taskkill /T /F` 終止整棵樹；有界確認同一 CreationTime 已退出，終止失敗時保留 error state 並回報失敗。
- argv 不帶 ControlMaster 相關的 3 個 `-o` 選項；identity 計算仍包含使用者的 `ssh_opts`。

connect 與 benches 一併納入 Windows 支援（`SC-27`，OD-14 #7 確認），移除這兩者在 Windows 上的 `REMOTE_NOT_SUPPORTED`。

---

## 8. 跨 Phase 的 Python 相容要點（實作者常漏）

- regex 一律走 pyre（§3.6），不得直接用 `regex` crate 的語法。
- YAML 一律走 yaml11（§3.7）。
- 時間：WAL 的 `wall_ts` 是 UTC ISO 字串，microsecond 為 0 時省略小數；`wal.reset` 與 rotate 後綴用 UTC `%Y%m%d-%H%M%S`；log capture 檔名用本地時間 `%y%m%d-%H%M%S`；event 的 `ts`、`matched_at`、`last_fire_ts` 用 wall ms。
- 計數單位：字元與 bytes 混用的規則見 09 §9 第 5 點。
- `next_reprobe_at` 輸出 monotonic 原值，Python 也是如此。Rust 0.5.1 的 issue 300 僅對仍在裝置清單中的 DETACHED `ATTACH_FAILED:FileNotFoundError` 使用此欄位排程；三個 reprobe 欄位的 wire 形狀不變，其他開埠錯誤不會因此取得重試資格。
- 集合順序不定的回應（例如 `event.reload`）：契約定為集合，Rust 輸出升冪（`RPC-H-13`），比較器以集合比對。

---

## 9. 測試架構

### 9.1 Rust L1

- 各 crate 的 `#[cfg(test)]` 單元測試與 `tests/` 整合測試。
  - `SessionCore` 以事件序列配合 FakeClock 覆蓋 §5.3 狀態表全部列、BC-02、BC-03、drain、quiet。
  - TxWriter 以 FakeSerial（可注入部分寫入、Unknown、阻塞、取消失敗，以及「授權後、OS 提交前暫停」`PauseBeforeSubmit`、「提交臨界區內暫停」`PauseInsideSubmit`、「部分提交後 EAGAIN 暫停」`AcceptThenWouldBlock`）覆蓋 fence 線性化：在授權通過後、OS 提交前觸發 Quiet／drain／lease 換手（`owner_gen++`）必須零 TX（`os_submits()==0`、`take_tx()` 為空、無 TX WAL）；提交臨界區內的失效呼叫必須阻塞到提交返回；每次 OS 提交時 Fence 鎖必為持有狀態（06 Task 9 `authorized_then_*_before_os_submit_is_zero_tx`、`os_submit_always_inside_fence_critical_section`）。
  - WalWriter 以 FakeWalFs（可注入 unlink、replace、寫入失敗、部分寫入後失敗（`fail_next_write_partial`，回 `WalWriteError{sent>0}`）、rename 失敗）覆蓋；部分寫入後補寫成功／補寫再失敗兩條路徑都須斷言檔案無「前綴＋完整行」、殘行獨立成行且後續紀錄可解析（06 Task 7 `wal_partial_write_*`，R2-F3）。
- PAL conformance suite：`sw_pal::conformance::{serial_suite, wal_fs_suite, lock_suite, rpc_suite, console_suite}`。同一套斷言分別跑在 fakes、POSIX PTY、Windows COM pair 上。在 fakes 上通過**不得**計為原生 gate。
- 資源標記：需要特定資源的測試命名為 `cap_<resource>__<name>` 並加 `#[ignore = "cap:<resource>"]`。resource 取值：`posix_pty`、`windows_com`、`physical_uart`、`supervisor_runtime`、`interactive_desktop`、`process_rpc`。執行時 runner 以 `-- --ignored cap_<resource>__` 選取，被略過的會顯示為 ignored，**不會**算成 pass。`memory_only` 測試不加 ignore。
- 跨 crate 的 Python golden（pyjson、pycompat、pyre、yaml11、argparse）：`contracts/golden/*.ndjson` 由 pytest 以 python3 產生並 check-in；Rust 測試只讀，不呼叫 Python。

### 9.2 黑箱契約：`tests/contract_blackbox/`

- 這是 Python pytest，**不 import `sw_core`**。`conftest.py` 在 sessionfinish 時斷言 `"sw_core" not in sys.modules`，`test_no_product_import.py` 另以 AST 掃描整個目錄。
- 受測 artifact 由 env 選定：

  | env | 預設值（Python 基線） |
  |---|---|
  | `SERIALWRAP_CLI_EXE` | repo 的 `./serialwrap` |
  | `SERIALWRAP_DAEMON_EXE` | `tests/contract_blackbox/bin/py-serialwrapd`（stdlib wrapper，執行 `python3 <repo>/serialwrapd.py "$@"`） |
  | `SERIALWRAP_AB_LABEL` | 報告標籤 |

  兩個 exe 都必須是可執行檔；Rust 端為 `target/<triple>/release/serialwrap{,d}`。產品從不讀這些變數，名稱也已列入 `tests/conftest.py` 的 pop 清單。
- 輔助工具：
  - `stubd.py`：stdlib NDJSON 假 daemon，依腳本回覆並錄下收到的請求，用於驗證 CLI 送出的 params 與 framing。
  - `faketarget.py`：PTY 假 DUT，沿用 func-test 的 FakeTarget 行為模型，不依賴產品碼。
- 每個案例的隔離目錄沿用 conftest 的 9 個 env 加 5 個 pop。
- 斷言範圍：stdout 位元組、stderr 行、exit code、RPC wire、WAL 檔、`state.json`。
- `pytest tests/` 預設對 Python 基線執行，因此 Python 必須先滿足全部絕對契約；改指向 Rust artifact 時執行同一批測試。

### 9.3 既有 pytest 與套件改指 Rust artifact（A/B）

| 套件（盤點 08） | 改法 | 用途 |
|---|---|---|
| `tests/test_multiagent_e2e.py`、`tests/test_human_agent_coexist.py`（BB-proc，共 9 項） | 讀 `SERIALWRAP_CLI_EXE`／`SERIALWRAP_DAEMON_EXE`，預設值不變 | Stage 1A／1B 換 CLI；Slice 2.x 換 daemon |
| `tests/test_bootloader_recovery.py::test_cli_parser_has_allow_attached_flag` | 同上，只換 CLI | help 契約 |
| WB-cli 的 36 檔（01 §1.5 C） | 不改原檔，把其中的 I/O 契約（stdout／stderr／exit／spawn argv）**移植**成 `contract_blackbox/test_cli_*.py`，配 stubd | CLI A/B |
| `func-test/`（DaemonHarness、cli_client） | 讀同兩個 env；補齊 WAL／CONFIG／EVENTS／LOG 隔離（`TST-D-8`） | L1.5 |
| `tools/docker/uart_harness.py`、`remote_lab.py` | 容器內讀同兩個 env（Linux artifact 掛入容器） | remote 拓樸 |
| P2 Task 17 docker 兩容器拓樸（`tools/docker/compose.l15.yaml`：`serialwrap` ⇄ `bridge` ⇄ `dut-sim`，假 COM 為 socat PTY pair）、`scripts/docker/run-l15.sh`、`run-systemd.sh`、`run-longrun.sh`、`run-supervision.sh` | serialwrap 容器以唯讀 bind mount 掛入 bundle，讀同兩個 env；`SERIALWRAP_BY_ID_DIR` 指向只放假 by-id 的 sandbox | **L1.5**（OD-15 docker 優先：新版一律先在 docker 驗證；報告標 `evidence_layer: "L1.5-docker"`，不得計為真板 L2、實機 L3 或 OD-10 bench 長跑） |
| `regression/`（TestPilot） | testbed `serialwrap_exe` 指向 bundle 的 `bin/serialwrap`；sibling `bin/serialwrapd` 為 launcher | L2 |
| `realhw/`、`reliability/` | 新增 `serialwrap_exe` 設定與 #154 版本 gate（`TST-D-10`） | L3 |

A/B 程序照規格 §15.9：先停 A 並確認資源釋放，才啟動 B；兩輪都用新的模擬器實例。比較器只用 `contracts/` 中的正規化規則（例如 `EXCEPTION.message`、集合順序），不得另寫寬鬆比對。

### 9.4 Windows 原生測試：WSL interop

**`scripts/rust/win-runner.sh <exe> [args…]`**：作為 cargo 的 Windows target runner，也供 win-test.sh 使用。

1. 以 `cmd.exe /c echo %LOCALAPPDATA%` 加 `wslpath -u` 求出 `/mnt/c/Users/<u>/AppData/Local`。
2. 建立 staging 目錄 `…/Temp/sw-rust-test/<run_id>/`，`run_id = $(date +%y%m%d-%H%M%S)-$$`。
3. 把 exe 與 `$SW_WIN_EXTRA_FILES` 複製進去。工作目錄**必須**在 Windows 本機磁碟，避免 9P／UNC 改變檔案分享與鎖的語意。
4. `cd` 到 staging 目錄。
5. 匯出 `WSLENV=SW_TEST_CAPS:SW_TEST_COM_PAIR:SW_TEST_CONSOLE_PAIR:SW_TEST_SEED:RUST_BACKTRACE:RUST_TEST_THREADS:SERIALWRAP_*/u`，並把 `TMP` 與 `TEMP` 設為 staging 內的 `tmp`（以 `/p` 轉換）。
6. 以 `timeout ${SW_WIN_TIMEOUT:-900}` 執行 `./<exe>.exe "$@"`，exit code 原樣回傳。
7. `SW_WIN_KEEP=1` 時保留 staging，否則刪除。

**`scripts/rust/win-test.sh [--caps windows_com,…] [--package …] [cargo test args…]`**：

1. 執行 `check_cfg_boundary.py`。
2. `cargo test --target x86_64-pc-windows-gnu --no-run --message-format=json`，從輸出取出所有 `executable`。
3. 逐一以 win-runner.sh 執行：先跑一般測試；`--caps` 指定的資源再以 `-- --ignored cap_<res>__` 跑一次。
4. 彙總為 `target/win-test-report/<run_id>.json`，欄位為 `exe`、`caps`、`passed`、`failed`、`ignored`、`exit`，另以 `scripts/rust/cargo_l1_results.py`（P3 Task 17）寫出逐案的 `l1-results.v1`（`collected` 取自 `<exe> --list`、`results` 取自 libtest 每行結果、`exit_code`、`finished`），報告以 `l1_results` 指向它。計數只作摘要；任何 L1 出口都以 `l1-results.v1` 對 `tests/acceptance/l1_required.lock.json` 事先凍結的 nodeid 清單、經 P2 `tests/acceptance/l1_judge.py` 判定（缺案、重複、必要案例 ignored／skip、未執行、exit 非 0 或未完成一律不是 PASS；不得以 `passed>0` 或 `passed≥N` 判定，R5-F3）。Linux 原生 `cargo test` 與 pytest（`SW_RESOURCE_REPORT` v2）產生同一格式。
5. 任何一個 exe 失敗即 exit 1。

**COM pair**：`SW_TEST_COM_PAIR=COMa:COMb`。OD-15：擁有者 host 已通過 Spike 1 基本資格（com0com 3.0.0.0 簽章套件、HVCI 執行中、Secure Boot 關閉；pair `CNCA0=COM20`（DUT-side A，serialwrap 開）／`CNCB0=COM21`（DUT-side B，bridge／測試端開）；全值域 A→B、B→A、COM20 第二次開啟 `ERROR_ACCESS_DENIED`、關閉後重開皆已驗證；證據在擁有者 host 的 `b-log` 下 `rust-refactor/spike1/`），因此在該 host 一律以 `SW_TEST_COM_PAIR=COM20:COM21` 執行 `windows_com` 測試，原「待 Spike 1」的原生 Windows COM handle 證據（OD-08）改為可執行 gate。daemon 必須以 OD-11 隔離實例啟動（`SERIALWRAP_STATE_DIR`／`_RUN_DIR`／`_CONFIG_DIR` 三者明確設定且非預設）並設 `SERIALWRAP_TEST_DEVICE_ALLOWLIST=COM20`；由 orchestrator 經 WSL interop 代跑，報告附 Windows build、HVCI 狀態與 pair 對應。Spike 1 剩餘三項（控制線隔離、Console-side pair、peer-close 語意）仍待測，相關案例結果未知前不得預標 PASS。只有擁有者 host 不可用（未提供 `SW_TEST_COM_PAIR`）時，`windows_com` 測試保持 ignored，並在報告中標為「證據不足」，不是 PASS。

**Console-side pair（P6 Task 8，OD-01 選配）**：`SW_TEST_CONSOLE_PAIR=COMa:COMb` 是與 DUT-side `SW_TEST_COM_PAIR` 分開的第二組 com0com pair：`COMa` 由 serialwrap 以 `open_com0com_console` 開成 human console（share mode 0），`COMb` 由測試端模擬 TeraTerm／PuTTY。只供 `crates/sw-pal/tests/console_conformance.rs` 的 `cap_windows_com__console_com0com_*` 使用，win-runner 第 5 步一併轉送；未提供時這些案例保持 ignored 並標「證據不足」。

**Windows 黑箱**：Windows Python 3.12 以 `py -3.12 -m pytest tests/contract_blackbox`，搭配 `SERIALWRAP_CLI_EXE=…\serialwrap.exe`、`SERIALWRAP_DAEMON_EXE=…\serialwrapd.exe`，同樣在 Windows 本機目錄執行。入口腳本為 `scripts/rust/win-blackbox.ps1`，由 P3 建立。

**正式 gate**：

- 在 Windows 自架 runner 原生 build。
- Linux 端執行 `cargo test --workspace`、`python3 -m pytest -q tests/`、`check_cfg_boundary.py`。

---

## 10. Release manifest 與版本配對（規格 §9.5、§12.1）

### 10.1 `release-manifest.json`

位於每個 `versions/<bundle_version>/`，以 `DISK_STABLE` 的 Indent(2) 變體輸出（`sort_keys`，尾端換行）。schema 為 `contracts/release_manifest.schema.json`。

```json
{
  "schema_version": 1,
  "bundle_version": "0.4.0",
  "stage": "1A",
  "created_at": "2026-12-01T03:00:00+00:00",
  "target": "x86_64-pc-windows-gnu",
  "git_revision": "<40 hex>",
  "contract_revision": "<git tree sha of contracts/>",
  "components": {
    "cli":    {"implementation": "rust",   "version": "0.4.0", "git_revision": "…", "path": "bin/serialwrap.exe",  "sha256": "…"},
    "daemon": {"implementation": "python", "version": "0.4.0", "git_revision": "…",
               "launcher": {"path": "bin/serialwrapd.exe", "sha256": "…"},
               "entry": ["py/python.exe", "-I", "-B", "py/serialwrapd.py"],
               "runtime": {"path": "py/python.exe", "python_version": "3.12.x", "sha256": "…"},
               "package": {"name": "serialwrap", "version": "0.4.0", "wheel_sha256": "…", "tree_sha256": "…"}},
    "python_cli_delegate": {"entry": ["py/python.exe", "-I", "-B", "-m", "sw_core.cli"], "tree_sha256": "…"},
    "assets": {"skill_sha256": "…", "skill_windows_sha256": "…", "profiles_sha256": "…"},
    "supervisor": {"default_mode": "windows-task", "definition_sha256": "…"},
    "com0com": {"optional": true, "default_selected": false, "requires_elevation": true, "experimental": true,
                "version": "3.0.0.0", "path": "optional/com0com/", "sha256": "…", "tree_sha256": "…",
                "helper": {"path": "bin/sw-com0com-helper.exe", "sha256": "…"},
                "license": "GPL-2.0", "license_file": "optional/com0com/LICENSE-GPLv2.txt",
                "source_offer_file": "optional/com0com/SOURCE.md", "provenance_file": "optional/com0com/PROVENANCE.json"}
  },
  "pairing": {"rule": "exact", "cli_version": "0.4.0", "daemon_version": "0.4.0"}
}
```

- entry 內的相對路徑以 manifest 所在目錄為基準，執行前轉成絕對路徑。
- `tree_sha256` 是 sha256 of sorted `"<relpath>\0<sha256>\n"`，涵蓋所有部署的 Python 檔，以補足單看 `python.exe` hash 的不足（規格 §9.5）。
- Stage 2 起 `daemon.implementation` 改為 `"rust"`，`entry` 移除。
- **Stage 3：Python daemon 退役形狀**（plan Task 16；design-5b3-t16a T16A-4／T16A-5／T16A-8，T16-a1）：
  - 頂層新增 `retirement: {"python_daemon": "removed"}`，只有這一鍵，不夾帶核准欄位。
  - `stage == "3"` 時必須帶 `retirement`。`components.daemon` 為 `implementation:"rust"`，只有 `version`、`git_revision`、`launcher` 與 `code_fingerprint`，不得有 `entry`、`runtime`、`package`，也不得有 `components.python_cli_delegate`。
  - 其他 stage 維持既有必填（`python_cli_delegate`，以及 daemon 的 `entry`／`runtime`／`package`），且不得帶 `retirement`。schema 以 `allOf` 的 if／then／else 表達，`x-catalog-revision` 為 4。
  - `sw-proto` 的 `python_cli_delegate_entry` 改為 `Option`。`ReleaseManifest::parse` 與 `parse_manifest` 解析成功後呼叫 `validate_retirement`；不一致的退役形狀一律是解析錯誤（`RetirementInconsistent`），不降級為「當成未退役」。
  - 退役 bundle 的資產放在版本根的 `assets/skill/SKILL.md`、`assets/skill/SKILL_WINDOWS.md`、`assets/profiles/**`（D4 (a)）。安裝驗證與 `version_pairing` 核對這些實際檔，不核對 runtime、package、delegate。`version_pairing` 以與安裝驗證相同的樹摘要核對 `assets/profiles/**`，不符時列 `profiles_sha256`（位於 `skill_windows_sha256` 之後、`profiles_sha256_format` 之前）；未退役 manifest 維持只驗格式。`components.supervisor.definition_sha256` 的算法不變，但不出貨、不核對該檔。
  - dev 建置另帶選填 `dev_build: true`（D11 (b)），release 建置不帶。Stage 3 A/B（P9 Task 3）拒收帶此鍵的候選 B。
- 同目錄另有 `SHA256SUMS`。
- **選用元件 `components.com0com`**（OD-15、`SC-36`，Rust-only，P4 Task 19；只在 Windows target 的 bundle 出現）：`optional/com0com/` 內含 com0com 3.0.0.0 簽章 driver 套件與 `setupc.exe`、`LICENSE-GPLv2.txt`、`SOURCE.md`（原始碼取得方式與書面提供承諾）、`PROVENANCE.json`（上游檔名、md5 `a07aa80024cca837dacc75d3573285ff`、sha256、Authenticode 簽署者 CyberCircuits／COMODO timestamp）。`verify_bundle` 對元件存在時一律驗 `sha256`／`tree_sha256` 與 helper sha256；元件缺席（Linux bundle 或未打包的 Windows bundle）時 bundle 仍有效，不視為缺件。§10.3 `version_pairing` 的 `components.*.sha256` 比對同樣只對實際存在的選用元件執行。`experimental` 維持 `true`，直到 Spike 1 剩餘項（控制線隔離、Console-side pair、peer-close 語意）在 HVCI 開啟機台全部通過才改 `false`。
- **manifest 是宣告，不是內容證明**（R2-F7）：保留原 manifest、替換 `bin/serialwrapd` 時 `sha256(release-manifest.json)` 不變；`components.assets` 只帶 hash、沒有 path。凡需判定「實際檔案＝受測物」之處（P9 A/B 執行前 `verify_frozen`、Stage 3 `evidence target`、發佈時 `retirement verify --mode release` 與 `retirement verify-archive`），必須以 P9 Task 3 `verify_bundle` 逐一重算帶 `path`＋`sha256`／`tree_sha256` 的 component，並以 `bundle_tree_sha256`（sorted `"<posix relpath>\0<sha256>\n"` 的 sha256，涵蓋 bundle 目錄**全部**一般檔、不排除任何檔、遇 symlink 或非一般檔即拒絕）比對 Stage 3 target 記錄值；發佈只上傳通過 `verify-archive` 的 archive 位元組（P9 Task 14、Task 16）。
- **證據綁定受測內容，不只綁 manifest**（R3-F2）：新增未宣告的旁載檔（例如 `bin/version.dll`）時 manifest 與 `artifact_id` 都不變、`verify_bundle` 照樣通過，若只在 target 記 tree，對同一 manifest 重設 target 就能讓舊 PASS 隨未受測內容發佈。因此：(1) 同一 `artifact_id` 不得以不同 `bundle_tree_sha256` 重設 target（P9 Task 14 `set_target` 回 `HARNESS_ARTIFACT_MISMATCH`），換內容必須重建 bundle；(2) A/B 報告每側記錄實際受測的 `bundle_tree_sha256` 與 `runtime_tree_sha256`（同演算法、只排除 bundle 根的 `release-manifest.json`／`SHA256SUMS`），每筆證據 entry 保存兩者並納入有效性判定，與 target 不符即過期；(3) 跨 Stage 沿用（`reuse_of`）除 `runtime_digest`（只雜湊宣告值）外必須 `runtime_tree_sha256` 相等；(4) 在 target bundle 目錄以外的安裝上產生的證據——Canary 工作站（collector 每次快照對 `versions/<v>/` 部署目錄重算兩個指紋，stdlib 實作、同演算法）與回滾演練（D1 量測 current 部署目錄）——由產生端記錄實際部署內容的指紋，Canary gate 只計指紋與 target 相同的紀錄、不同內容的執行量不合併；ingest 缺指紋即拒收，不得以 target 值回填（R4-F1，規格 §12.2 Stage 3「使用正式 release artifact」「不得直接合併不同版本的執行量」）；(5) 同一規則涵蓋所有執行受測 artifact 的報告（junit、func-test、TestPilot、realhw、`release-gate.json`、手動程序紀錄）：產生端以 P2 Task 10 `realhw/deployed_content.py`（同演算法，依 §10.2 安裝佈局由實際使用的 CLI 定位安裝目錄）在執行前後量測並寫入報告，A/B suite 的量測另須等於該側凍結 tree；target 記有 tree 時缺值、前後不一或不符一律拒收，報告開始時刻不能代替量測（R5-F4，§9.5、§11.4「報告須可追溯至實際受測組合」）。只有不執行 serialwrap artifact 的 OD-09 凍結報告與 bridge 自測不量測。
- 建置由 `scripts/rust/mkbundle.sh --dev|--release-bundle --stage 1|2|3 [--target <triple>] [--version-override <v>]` 負責。
  - `--stage 1`、`2`：組出 Python runtime（Linux 用 venv；Windows 用 embeddable 3.12 加 `pip install --target`），安裝本 repo wheel，產生 manifest。
  - `--stage 3`（P9 Task 16，T16-a2）：建出 Python daemon 已退役形狀的 bundle。版本根只有 `bin/serialwrap`、`bin/serialwrapd`、`assets/skill/*`、`assets/profiles/**`、`release-manifest.json`、`SHA256SUMS`，沒有 `py/`、不建 venv；manifest 為 `stage:"3"` 並帶 `retirement`。`mkbundle.sh` 對任何 Windows target 都拒絕建包（exit 2；Windows 正式 bundle 走 `scripts/rust/mkbundle-windows.ps1`，OD-78），Windows 的 Stage 3 建包屬 T16-b。
  - `--dev` 建出的 Stage 3 manifest 另帶 `dev_build: true`，Stage 3 A/B 拒收它當候選 B；release 建置不帶這個鍵。
  - `--plan-only`：只輸出 bundle_plan JSON（依 `packaging/python_daemon_retirement.json` 與 stage 判定），不呼叫 cargo，也不建立或清除 `--out`。一般建包同樣在 cargo 與寫入輸出前先套用 bundle_plan，不合法的組合回 `HARNESS_RETIREMENT_INCONSISTENT`。
  - 成功時 stdout 只輸出版本根的絕對路徑。

### 10.2 安裝佈局與穩定入口

| 平台 | 版本目錄 | 穩定入口 |
|---|---|---|
| Linux | `${XDG_DATA_HOME:-~/.local/share}/serialwrap/versions/<v>/` | `~/.local/bin/serialwrap`、`~/.local/bin/serialwrapd` 為 symlink，指向 `versions/<v>/bin/*` |
| Windows | `%LOCALAPPDATA%\Programs\serialwrap\versions\<v>\` | `bin\serialwrap.exe`、`bin\serialwrapd.exe` 為**複本**，另有 `bin\current-release.json` 記錄 `{"bundle_version","dir"}`；不依賴 symlink 權限 |

**權限邊界（OD-15、`SC-36`）**：基本安裝、更新、回滾與 `windows-task` 註冊全部以使用者身分在 `%LOCALAPPDATA%` 完成，**不得**要求管理員。只有使用者明確選擇選用元件時（新增的 `serialwrap setup --with-com0com`／`--remove-com0com`，只新增不改既有參數），才以 `ShellExecuteExW(lpVerb="runas")` 啟動 bundle 內 `bin\sw-com0com-helper.exe install|remove --pair CNCA0=COMx,CNCB0=COMy`，由 helper 呼叫 `setupc.exe`；`sw-cli` 主行程永不提權。UAC 被拒或 helper 失敗不影響基本安裝結果：`setup` 回 `ok:true` 並在 `optional_components.com0com` 記 `installed:false` 與 `reason`（`elevation_declined`／`helper_failed`＋`helper_rc`），exit 0，不新增錯誤碼。移除或回滾 serialwrap 本體不呼叫 helper、不移除 driver（輸出 `left_installed:true` 提示）。

切換流程：先把新複本寫成 `*.new`，再把舊檔 rename 成 `*.old.<ts>`（執行中的 exe 允許 rename），最後把 `*.new` rename 成正式名稱。至少保留 Current 與 Previous。rollback 流程依規格 §12.1 七步驟（`SC-23`）。第 2 步的交接安全檢查（Flash、FileTransfer、活躍寫入與其他不可安全中止操作）沒有覆寫：update／rollback 帶 `--force` 時仍拒絕，且不停止監管、不送 `daemon.stop`，因為停止 daemon 會中止傳輸或 flash pump，而 DUT 上已發生的部分燒寫無法撤銷。CLI 端預檢只做提早拒絕；第 3 步停止一律經 daemon 原子交接 `daemon.handoff_stop`（§6.2 第 7 步：busy 判定＋凍結新操作＋token 同一臨界區），update／rollback 路徑不送一般 `daemon.stop`；交接被拒或結果不明時不硬停、不切換（R1-F1，P4 Task 12、P1 T08、P8 Task 14）。第 7 步回退與 `install-journal.json` 中斷復原同樣只經交接（`reason:"revert"`）停止目前在跑的 daemon：第 6 步的新版一啟動就對外服務，驗收期間可能已受理傳輸或燒錄；交接被拒、不支援或結果不明時保留 journal、不硬停、不切換回 Previous，由下一次 `setup` 在 daemon 閒置後完成回退（R2-F6）。第 3 步的「停止該實例的監管拉起能力」適用於**每一種** mode（R5-F1）：既有 systemd unit 為 `Restart=on-failure`，停機未收斂時 daemon exit 1（§6.1 停止順序第 6 步），若只交接不抑制，舊實例結束後會在備份／切換期間被重新拉起（Linux 穩定入口為 symlink，可能指向新版或半切換），開 UART 並受理傳輸，而舊實例的 `handoff_token` 不能授權停止它。故所有交接停止前先 `ServiceCtl::hold_autostart`（§4.8；systemd 持久 drop-in＋disable，windows disable 且 hold 期間重新註冊以停用狀態送出，on-demand 持 `autostart.lock`＋journal 擋 SC-18），原值記入 journal，只在啟動目標版本前、拒絕還原或中斷復原時撤銷；交接只授權發出 token 的實例，等待中、切換前與啟動前偵測到任何其他實例一律重新交接（鏈長上限 3），`hard_stop` 只對取得 grant 的 identity 執行（P4 Task 3／7／12、P8 Task 14）。`supervision-mode set`（`SC-22`，Python 沒有的新命令）同樣停止正在服務的 daemon，故沿用同一組交接護欄而非 `setup` 的 Python 對等行為：同一 fail-closed 安全檢查（探測失敗、逾時、格式異常或身分不明一律拒絕，不視為「未 flashing」）、停止只經 `daemon.handoff_stop{reason:"supervision_set"}`、`--force` 不覆寫；同模式刷新或只列 `pending_sudo` 時不交接，避免只凍結不切換（R1-F3，P4 Task 10 `OldStop::HandedOff`、Task 12 `run_supervision_switch`）。

中斷復原（`install-journal.json`，P4 Task 12）：journal 必須自帶回到完整 Previous 組合所需的原始資料，不依賴行程記憶體或尚未完成的備份。第 3 步停用監管之前，先把原始穩定入口（symlink 目標或複本 sha256）、`current-release.json` 全文、`config.yaml` 複本、監管快照（mode、endpoint、enabled、running、匯出的已註冊內容）與 daemon 快照（是否健康在跑、identity、各 session 的 `attached_real_path`／`com`／`state`、重新啟動路徑）寫入 `install-journal.snapshot/` 與 journal，每次寫入都 fsync 並同步目錄。第 5 步拆成三個持久化階段：`backup_started`（只寫 `*.partial`）→ `backup_complete`（`manifest.json` 最後寫入、目錄改名提交，manifest sha256 記入 journal）→ `entries_switching`。備份提交前不切換任何入口、設定或監管。復原依階段處理：(1) 尚未停用：只刪 journal；(2) 已停用或已停止、尚未切換：不讀備份，依快照還原 enabled 與 running，確認舊行程與 tty holder 已釋放後才重新啟動舊版；(3) 已開始切換：先驗證備份 manifest 與每個檔案，通過後以快照還原入口與 current，再執行第 7 步。任一還原失敗都保留 journal（位元組不變），而且不繼續本次 update 或 rollback。

### 10.3 版本配對 gate

- 同一 bundle 內，CLI 的 `--version` 輸出 `serialwrap <bundle_version>`，daemon 的 `health.status.version` 也等於 `bundle_version`（Python 端讀 bundle 內 wheel 的 VERSION）。兩者是同一個 repo `VERSION`，不得只改字串湊成一致。
- 檢查點：
  1. 既有 L2／L3 preflight 的 #154 exact 比對維持不變，並擴及 realhw 與 reliability（`TST-D-10`）。
  2. CLI 每次 RPC 的 mismatch 警告維持 Python 行為：只警告、不阻擋。
  3. 新增 doctor check `version_pairing`（非 advisory，`SC-25`）：比對 manifest `pairing`、自身 `--version`、`daemon status.version`、manifest 的 `components.*.sha256` 與實際檔案 sha256。不一致時 `ok:false`，detail 列出差異。 Python 端（P1 T18）的限縮：`components.assets.profiles_sha256` 與 `components.supervisor.definition_sha256` 只驗存在且為 64 位小寫 hex（profiles 物化路徑與監管定義由 setup／P4 產生，Python doctor 無穩定的比對來源），實際比對由 P4 Rust doctor 承接；Python 端只在偵測到 manifest 時附加此項。
  4. `setup` 與 `rollback` 在啟動新版本後必須驗證配對；失敗時回到完整的 Previous 組合。
- `binary_sha256` 不出現在 RPC 回應中，只存在於 manifest（規格 §9.5）。
