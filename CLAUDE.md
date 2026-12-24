<!-- managed-by: hamanpaul/paulsha-conventions@v1.0.19 -->
<!-- CLAUDE.md 為單一事實來源；AGENTS.md / GEMINI.md / .github/copilot-instructions.md 為指向本檔的 symlink，只需維護本檔 -->
policy_version: 1.0.19
<!-- policy_version 為 policy_check R-14 machine-readable marker；需保持裸行格式，請勿移入 frontmatter 或 code block。 -->

# serialwrap — AI Agent Policy Checklist

本文件為所有 AI agent（Claude、GitHub Copilot、Gemini 等）在本 repo 工作時必須遵守的政策清單。

## 分支政策

- **禁止直接 commit 到 `main` 分支**，所有變更必須透過 PR。
- 跨多個子項目或長期功能開發，建議使用 `git worktree` 避免分支污染。
- 分支命名慣例：`feature/<issue-id>-<short-desc>`、`fix/<issue-id>-<short-desc>`。
- `.project-policy.yml` 明確設定 `branch_source.allowed_prefixes: [feature, fix]`，由 v1.0.18 的 R-12 原生驗證兩種分支；不使用自動豁免。若 PR 的 base 本身為這兩種分支，來源必須是同 slug 的 `wt/<slug>/<subtask>`。

## 變更紀錄政策

- 自 policy v1.0.9/v1.0.10 的 **fragment 硬切換**起改採 **per-PR changelog fragment** 模型（消除並行 agent 對 `[Unreleased]` 的衝突）：所有 production code 變更，**必須新增 `changelog.d/<issue>-<slug>.md` fragment**（`changelog.d/` 的 direct child、`.md` 結尾，非巢狀路徑）。R-09 驗本 PR 有無 direct fragment——`code_paths` 有變動而缺 fragment → **FAIL**（純文件／release PR 因不動 `code_paths` 不觸發）；例外走 `skip-changelog` label 並附理由。
- **release 收斂**：以 `python3 -m policy_check.changelog collate --version X.Y.Z --date YYYY-MM-DD` 把 `changelog.d/*.md` 依 type 收斂成 Keep a Changelog dated 段並清空目錄；R-04 於 v1.0.9+ 僅要求 `# Changelog` 標題、不再強制 `[Unreleased]`（本檔仍保留空 `[Unreleased]` 供人閱讀無妨）。
- 版本號更動時，同步更新 `VERSION` 檔案（`pyproject.toml` dynamic version 從 `VERSION` 讀）。

## 測試政策

- **完成任何 code change 前，必須執行**：
  ```bash
  python3 -m pytest -q tests/
  ```
- 亦可執行：
  ```bash
  python3 -m unittest discover -s tests -v
  ```
  （注意：unittest 不載入 `tests/conftest.py` 的強制 env 隔離與 live guard 防線，僅 state/WAL/events 維度有 per-file 隔離（`tests/state_iso.py`）；**有 production daemon 的機器一律以 pytest 為準**，#120。）
- pytest 下的隔離行為（#120）：`tests/conftest.py` 會硬覆寫 9 個 `SERIALWRAP_*` 目錄變數並 pop 8 個高優先變數（含 `SERIALWRAP_CONFIG`、`SERIALWRAP_TEST_DEVICE_ALLOWLIST`、`SERIALWRAP_RELEASE_MANIFEST`；外層 shell export 無效），並於 suite 結束執行 live guard（state/WAL/config/daemon 四維快照比對；逃生閥 `SERIALWRAP_LIVE_GATE=warn`，warn 下結構性破壞仍 FAIL——warn 為明知風險的 opt-in：daemon TX/state 變更僅示警，開發者需自行確認；daemon 維度多層探測 system→user systemd→唯讀 RPC on-demand，全不可達才 SKIP，#121）。
- **目前無已知恆定失敗**（2026-10-16 校正）：本機全套 `python3 -m pytest -q tests/` 實測為 `2451 passed, 16 skipped, 2 failed`（P0-T15 收尾時的單次實測；2 failed 皆為 `tests/test_human_agent_coexist.py` 的 setUp READY 等待逾時，同一測試檔於未改動的 HEAD 亦間歇重現，失敗集合每次不同，未歸因於本次文件變更；系統負載峰值約 27–34／24 cores，未能完全排除飽和）。舊版本檔曾把 `tests/test_multiagent_e2e.py::TestMultiAgentE2E::test_five_agents_three_rounds_no_conflict`（agent TX count mismatch）列為 pre-existing 失敗，該 case 單獨連跑 5/5 通過、全套亦通過，**該註記已過期並移除**；看到它紅燈請當成真實回歸處理，不要當成既有基線。
- **「已知 flaky」不得當作放行理由**：口耳相傳曾把 PTY-heavy 測試（`tests/test_human_agent_coexist.py`、`tests/test_multiagent_e2e.py`、`tests/test_multiagent_stress.py`、`tests/test_flash_pump.py`、`tests/test_flash_service_wiring.py`、`tests/test_agent_defer_tx.py`）在多 suite 併發下的失敗歸因為 `/dev/pts` 競態。2026-08-11 以 host＋worktree 併發度 2／6／12 共 25 次重跑**無法重現**（每次皆 `33 passed`；pty 峰值 63／上限 4096、load 峰值 7.5／20 cores），故此說法**目前無證據支持**。看到這幾支紅燈請**預設當成真實回歸**處理；要主張是環境問題，須提出「同範圍連跑兩次、失敗集合不同」的實測，並先排除洩漏的 throwaway daemon 與系統飽和。
- 不得引入**新的**測試失敗。
- **pytest 平台／資源 marker（Rust 重構 P0 T14）**：每個測試 item 必須恰有一個平台 marker（`core_portable`／`posix_only`／`windows_native`）與至少一個資源 marker（`memory_only`／`process_rpc`／`posix_pty`／`windows_com`／`physical_uart`／`supervisor_runtime`／`interactive_desktop`）；`memory_only` 不得與其他資源 marker 並存。marker 定義唯一位於 `tests/conftest.py` 的 `_MARKERS`；逐檔標註與稽核由 `tests/test_resource_markers.py` 強制（漏標、誤標、`core_portable` 平台 SKIP、模組層與子層混用皆 FAIL）。
  - 選取範例：`python3 -m pytest -q -m "core_portable and memory_only" tests/`、`python3 -m pytest -q -m posix_pty tests/`。
  - `core_portable` 不得有平台條件 SKIP；平台受限的測試須標 `posix_only` 或 `windows_native`，且不得以改標 `posix_only` 縮小 `core_portable` 分母。
  - `core_portable` 的正確性不由稽核單獨保證：`core_portable` 集合須以原生 Windows 實跑（`py -3.12 -m pytest -m core_portable`）確認；稽核只能判定標註是否自洽，無法判定測試是否真的可攜。
  - `windows_com` 只能標在真正以原生 Windows serial backend 開啟 COM 裝置的測試（socket 或記憶體 stream 不算）；`physical_uart` 需實體 USB-UART 與 DUT。本環境不得宣稱任何 `windows_com`／`physical_uart` 證據，P0 稽核斷言兩者使用數為 0。
  - 新增測試檔須依上述規則帶 `pytestmark`、class 或函式 marker；同檔混合平台時平台 marker 放在 class／函式層，不放模組層。
- **Windows 原生 pytest runner（Rust 重構 P1 T01，`scripts/stage0/win-pytest.sh`）**：在 WSL 端執行 `scripts/stage0/win-pytest.sh -m windows_native tests/`（其餘參數原樣傳給 pytest）；它把版本庫已追蹤與未忽略的檔案複製到 Windows 本機 `%LOCALAPPDATA%\Temp\sw-stage0\<run>`，在 staging 建立 `.git` 並 fetch 目前 HEAD 的提交歷史（供歷史相關測試使用），再以 `py -3.12` 執行 pytest；`posix_only` 模組由 `tests/conftest.py` 的 collection hook 排除。結束印 `summary.json` 路徑（`collected`／`passed`／`failed`／`skipped`／`rc`／`pytest_exit`／`finished`／`duplicates`）。環境變數：`SW_WIN_TIMEOUT`（秒，預設 900）、`SW_WIN_KEEP=1`（保留 staging）。exit code：`0` 通過；`3` Windows Python 缺 `pytest`／`PyYAML`／`pyserial`／`jsonschema`（安裝需擁有者同意，結果記「證據不足」）；`4` junit 未完成；`5` 以 `-m windows_native`／`windows_com` 執行時有 item 被 skip（被 skip 的原生測試不得計為 PASS）；`124` 逾時（已終止 Windows 行程樹）；`125` runner 本身失敗（取不到 `LOCALAPPDATA`、無法確認 Windows 行程已終止等）。pytest 原生 exit status（1 失敗、2 中斷等）原樣傳回；`summary.json` 的 `passed` 非空不等於 Stage 0 L1 出口 PASS。

## 回歸 case 政策（#155）

- **修復 bug issue 時必須評估回歸測試歸屬**：
  - pytest／mock 可覆蓋 → 加 pytest（照舊）。
  - **需實機才驗得到**（真板 boot 時序、USB 列舉順序、真實登入、外部工具搶 tty、長時真實負載等）→ 必須在 `regression/`（TestPilot plugin `serialwrap_regression`）新增回歸 case，`issues` 欄掛上對應 issue 編號。
  - **PR 描述須記錄評估結論**（新增了哪個 case，或 pytest 已覆蓋／為何免加）。
- 新增 case 的 SOP 與 family↔issue 對照見 `docs/regression-plugin.md`；執行方式見 README「TestPilot 回歸測試」章。

## 契約治理政策（Rust 重構 P0）

- **`contracts/` 為單一事實來源與權威（ADR-07）**：Python 基線與 Rust 實作皆以此目錄為對外契約進行測試與驗證。
- **錯誤碼輸出同步**：改動 `sw_core` 的錯誤輸出時，必須同步更新 `contracts/error_codes.yaml` 或 `contracts/session_last_errors.yaml`，並重新產生 SKILL 說明區段（執行 `python3 -m tools.contracts skill-section --namespace error_code` 與 `python3 -m tools.contracts skill-section --namespace session_last_error`，將 stdout 貼入 `SKILL.md` 與 `SKILL_WINDOWS.md` 對應的 4 個受管區塊）。
- **驗證命令**：完成任何修改前，必須執行契約檢查器確認全綠：
  ```bash
  python3 -m tools.contracts check
  ```
- **獨立審閱（§10.4）**：修改 `contracts/`、比較器或哨兵的 PR 必須有獨立審閱；產品與契約同時修改（如狀態推進協定的同一 commit）時，PR 描述須分別呈現變更理由及既有基線對照；不得以刪案例、改分母、放寬正規化或把 FAIL 改 SKIP 取得全綠。
- **無硬編碼計數**：所有診斷碼計數由資料動態產生，驗證器與測試嚴格禁止硬編碼任何計數常數（OD-06）。
- **狀態推進協定**：實作行為變更（BC／SC／DF）時，依狀態推進協定在同一 commit 將 `contracts/behavior_changes.yaml` 對應變更項 `status` 改為 `IMPLEMENTED`、將碼狀態改為 `IMPLEMENTED`、`reachable` 設為 `true`、補齊 `contract_tests`，並將 `rpc_schema.json`／`cli_schema.json` 中的 `x-pending` 條目併入正式定義。
- 詳細治理規範、C01～C19 檢查代號與狀態協定見 `docs/contracts-governance.md`。

## Policy Check 政策

- 完成任何 phase 前，必須執行：
  ```bash
  python3 -m policy_check --repo .
  ```
- policy engine pinned SHA：`2dcf2f815afeddc477c1cacc33df9beb06ae14fb`（v1.0.19）。
- 安裝命令：
  ```bash
  python3 -m pip install --user --disable-pip-version-check \
    "git+https://github.com/hamanpaul/paulsha-conventions.git@2dcf2f815afeddc477c1cacc33df9beb06ae14fb"
  ```

## Agent 檔案同步政策

- **`CLAUDE.md` 為唯一事實來源（single source of truth）**；只需維護本檔。
- `AGENTS.md`、`GEMINI.md`、`.github/copilot-instructions.md` 一律為指向 `CLAUDE.md` 的 **symlink**（相對路徑），不再各自維護內容；改 `CLAUDE.md` 即同步生效。
  - 合規性：policy_check R-13（`is_file()`）與 R-14（`read_text()` 找 `policy_version:`）皆會跟隨 symlink 解析到 `CLAUDE.md`，故四檔仍視為存在且版本對齊。
  - 若 symlink 遺失或被取代為一般檔，重建：
    ```bash
    ln -sf CLAUDE.md AGENTS.md
    ln -sf CLAUDE.md GEMINI.md
    ln -sf ../CLAUDE.md .github/copilot-instructions.md
    ```
- 本檔首行保留 `<!-- managed-by: hamanpaul/paulsha-conventions@v1.0.19 -->`，第 3 行保留裸行 `policy_version: 1.0.19`（R-14 machine-readable marker，勿移入 frontmatter 或 code block）。

## PR 政策

- 所有 PR 必須填寫 `.github/pull_request_template.md` 的 Policy Checklist（R-11）。
- Rust 重構（`docs/rust-refactor/`）完成前，改動 Python 基線（`sw_core/`、`serialwrap.py`、`serialwrapd.py`、`sw_core/assets/`）或外部可觀察行為的 PR，須填範本「Rust 重構跟進」段，寫明 Rust 端要跟進的 Phase 與位置；合併後由重構主線 merge main 並依 TDD 承接。
- PR checklist 項目：
  - [ ] 分支不是 `main`
  - [ ] 變更已記錄：新增 `changelog.d/<issue>-<slug>.md` fragment（code 變更必備；純文件／release PR 可改動 `CHANGELOG.md` 或免記）
  - [ ] `VERSION` 已更新（若有版本號變動）
  - [ ] `python3 -m pytest -q tests/` 通過（無新失敗）
  - [ ] `python3 -m policy_check --repo .` 通過
  - [ ] `CLAUDE.md` 已更新（`AGENTS.md` / `GEMINI.md` / `.github/copilot-instructions.md` 為 symlink，自動同步）
  - [ ] 已標記 exemption label（若適用）

## Exemption Label 白名單

以下 label 可豁免特定 policy 規則（需在 PR 標記）：

> 以下為 policy engine 實際認得的豁免 label（對齊 v1.0.10 引擎；名稱需精確，多為 `policy-exempt:*` 冒號式，R-09 為歷史命名 `skip-changelog`）。

| Label | 豁免項目 |
|-------|---------|
| `skip-changelog` | 免記 changelog fragment（R-09；純文件/CI 變更，附理由）|
| `policy-exempt:ci-tests` | 免 CI 執行測試（R-19）|
| `policy-exempt:issue-link` | 免 PR↔issue closing-keyword（R-17）|
| `policy-exempt:docs-sync` | 免 docs/README 對齊（R-18，WARN）|
| `policy-exempt:doc-reference` | 免 doc 懸空引用（R-22）|
| `release:<version>` | 免 VERSION↔最新 tag 一致（R-07；release PR 於 tag 建立前）|

## 語言政策

- 本 repo 文件、註解、docstring、README、規格、commit message 與 AI 回覆**一律使用繁體中文**。
- **例外（雙語／對外發布素材）**：
  - `README.md` 採**中英雙語並存**（`English` 章節 + `繁體中文` 章節；英文段為繁中段的對照翻譯，供非中文操作者閱讀）——兩段內容須保持一致，非以英文取代繁中。
  - `brag-output/**` 為**對外發布素材**（launch video composition brief 等，目標受眾與影片字幕皆為英文），以**英文**撰寫，不受「一律繁中」限制。此為刻意例外，範圍僅限該目錄。

## Commit 政策

- Commit message 使用 Conventional Commits 格式（繁中 subject）。
- 所有 AI-assisted commit 必須包含 trailer：
  ```
  Co-authored-by: Copilot <223556219+Copilot@users.noreply.github.com>
  ```

## 實際命令

> 開發/操作速查（由 `.github/copilot-instructions.md` 併入，並對齊現行 bundle（OD-50）+ systemd + XDG 流程）。

執行期依賴：`PyYAML`；`pyserial` 為 **Windows 序列埠後端**（`sw_core/serial_port.py` 的 `_PySerialPort`，#84 PORT-1）依賴，`pyproject` 以 `sys_platform=='win32'` 條件安裝（Linux/WSL 預設走 termios 後端不需要；亦可手動裝以 `SERIALWRAP_SERIAL_BACKEND=pyserial` 覆寫）。human console 路徑另需 `jq`、`minicom`。套件以 `pyproject.toml`（setuptools）打包，console_scripts `serialwrap` / `serialwrapd`，內嵌資產在 `sw_core/assets/`。

```bash
# 安裝（OD-50：下載 GitHub release bundle＋SHA256SUMS 驗證後執行 <bundle>/bin/serialwrap setup；
#       有 systemd → systemd-user，無 → on-demand 降級；需 x86_64、glibc ≥ 2.39、/usr/bin/python3.12）
./install.sh [--version X.Y.Z] [--] [setup 參數...]
# 離線／開發：--bundle 接 bundle 目錄或 tar.gz（開發者先由 checkout 建 bundle）
scripts/rust/mkbundle.sh --release-bundle --profile release --out /tmp/sw-bundle
./install.sh --bundle /tmp/sw-bundle
serialwrap doctor                 # 驗證環境（python/pyyaml/PATH/dialout/systemd/監管模式/裝置）

# 測試（CI 與政策以 pytest 為準）
python3 -m pytest -q tests/
python3 -m unittest discover -s tests -v   # 亦可

# policy check
python3 -m policy_check --repo .

# 常用 daemon / session smoke
serialwrap service status|start|stop|restart   # systemd 模式的生命週期管理
serialwrap daemon status
serialwrap session list
serialwrap session attach --selector COM0
serialwrap session self-test --selector COM0
```

- 監管模式（`supervision_mode`）為單一事實來源（`~/.config/serialwrap/config.yaml`）。**systemd 模式下建議用 `serialwrap service ...` 管理生命週期**；`serialwrap daemon start` / `daemon stop` 在 systemd 模式皆會自動 route 到 `service start` / `service stop`（#108 #1，對稱；故 `minicom_router` 的 `AUTO_START_DAEMON=1` 在 systemd 模式不再另起非託管 daemon 造成 two-reader）。on-demand 模式 `daemon start` 為冪等（已有健康 daemon 時回 `already_running` no-op）。CLI 解析 endpoint 時若 `config.yaml` 的 `socket_path` 失聯，會依 `supervision_mode` fallback 到 canonical socket（#108 #2，唯讀、不改寫 config）。
- daemon 多開（two-reader）可被動偵測（#101）：`serialwrap doctor` 的 `single_daemon` 檢查與 `serialwrap daemon status` 的 `multi_open`/`foreign_holders` 欄位會掃 `/proc` 報出同機其他 `serialwrapd` 與 tty 持有者（純偵測、不自動 refuse/kill）。`SingletonLock` 僅 per-`(lock_path, socket_path)` flock，擋不到不同 socket／監管模式的第二個 daemon，故需此偵測。
- 既有測試框架同時涵蓋 `pytest` 與 `unittest`；CI（`.github/workflows/tests.yml`）與政策以 `pytest` 為準。

## 高層架構

serialwrap 是讓多個 agent 與多個 human console 共用**同一條 UART** 的 broker 架構，核心不是單一 CLI，而是 daemon + RPC + broker pipeline。

- `serialwrapd`（`sw_core/daemon.py`，`serialwrapd.py` 為薄 shim）：singleton daemon。啟動時載入 profiles、建立 `SerialwrapService`，再以 `sw_core/rpc.py` 提供 JSON-RPC Unix socket server。只有這個 daemon 會直接碰 UART。
- `serialwrap`（`sw_core/cli.py`）：子命令式 CLI。每個子命令都只是 RPC client；帳密為 per-session 在 attach 時解析。

### 主要資料流

`command.submit` 的實際路徑是：

`CLI` → `SerialwrapService.rpc()` → `_resolve_session_id()`（僅 `READY` 可送 agent 命令）→ `CommandArbiter.submit()` → 該 session 的 worker thread → `SessionManager.execute_command()` → `UARTBridge` → `WalWriter`

要理解前景命令、背景命令、interactive lease、human console 為什麼互不打架，至少要一起看這幾個檔案：

- `sw_core/service.py`：整體組裝點，持有 `CommandArbiter`、`SessionManager`、`DeviceWatcher`、`WalWriter`，也是唯一的 RPC 路由層。
- `sw_core/arbiter.py`：每個 session 一條 daemon worker thread + priority queue，保證單 UART 單寫入者。
- `sw_core/session_manager.py`：session 狀態機、裝置 hotplug、binding/alias 持久化、console attach、interactive lease、recover、background capture 全都在這裡。
- `sw_core/uart_io.py`：UART bridge、RX fan-out、human line buffering、本地回顯與 backspace 編輯。序列埠 I/O 透過 `sw_core/serial_port.py` 的 `SerialPort` 抽象（非直接 termios）；human console 在 POSIX 走 PTY、在無 PTY 平台（Windows）改走 `127.0.0.1` TCP listener（#84 PORT-2，TeraTerm/PuTTY 連入即一個 socket-backed `ConsoleClient`）。
- `sw_core/serial_port.py`：`SerialPort` 抽象（#84 PORT-1）——`_PosixSerialPort`（termios，Linux/WSL 生產路徑）與 `_PySerialPort`（pyserial，Windows）雙後端，`open_serial_port()` 依平台或 `SERIALWRAP_SERIAL_BACKEND`（`auto`/`posix`/`pyserial`）選擇；termios import 收在 POSIX 守衛內，使 `import sw_core.uart_io` 在 Windows 不致硬失敗。
- `sw_core/platform_backends.py`：**三個平台 seam 選擇器**（#84 PORT-4）——`select_rpc_backend()` / `select_lock_backend()` / `select_device_backend()` 依 `os.name == "nt"` 或 `sys.platform` 以 `win` 開頭自動選 `"posix"` 或 `"win"` 後端，並接受環境變數 `SERIALWRAP_RPC_BACKEND` / `SERIALWRAP_LOCK_BACKEND` / `SERIALWRAP_DEVICE_BACKEND`（`auto`/`posix`/`win`）覆寫；純函式、無副作用，可在 POSIX 機器 import 後以 env 強制選 win 後端（用於測試）。
- `sw_core/rpc_posix.py` / `sw_core/rpc_win.py`：RPC 後端分檔（#84 PORT-4）——POSIX 走 `JsonRpcUnixServer`（AF_UNIX socket）、Windows 走 `TcpRpcServer`（asyncio TCP loopback，預設 `tcp://127.0.0.1:48700`）；`daemon.py` 的 `_build_server()` 依 `select_rpc_backend()` 延遲 import 選擇，呼叫介面（`start`/`serve_forever`/`stop`）對齊，不改動分派邏輯（`serve_connection` 共用）。
- `sw_core/lock_posix.py` / `sw_core/lock_win.py`：Singleton lock 後端分檔（#84 PORT-4）——POSIX 走 `SingletonLock`（flock + Unix socket probe）、Windows 走 `WindowsSingletonLock`（`msvcrt.locking` LK_NBLCK + TCP connect probe）；語意對齊：endpoint 可連 → `DAEMON_ALREADY_RUNNING`，stale → 取得檔鎖。
- `sw_core/device_source.py`：`DeviceSource` Protocol + 雙後端（#84 PORT-4）——`PosixDeviceSource`（掃 `/dev/serial/by-id`）與 `WindowsDeviceSource`（讀 HKLM `SERIALCOMM` registry、雙重排除藍牙：BTHENUM PortName 掃描 + `bthmodem` device path 啟發式 + `windows.exclude_coms` 手動排除清單）；`service.py` 的 `DeviceWatcher` 依 `select_device_backend()` 注入對應實作。
- `sw_core/multi_open.py`：同機多開（two-reader）被動偵測（#101）——on-demand 掃 `/proc` 找其他 `serialwrapd` 與 tty 持有者，暴露到 `doctor`／`daemon status`，純偵測+回報、不自動動手。
- `sw_core/auth.py`：per-session 帳密解析。`SessionAuth` frozen dataclass 持有已解析的帳密；`resolve_session_auth()` 從 `env_file` → `os.environ` 解析。
- `sw_core/login_fsm.py`：prompt probe、登入流程與 `ready_probe` nonce 驗證。接受 `SessionAuth` 參數，不直接碰 `os.environ`。
- `sw_core/wal.py`：`raw.wal.ndjson` 與 `raw.mirror.log` 的雙軌 append-only 記錄。

### Session 狀態機

基本流轉：`DETACHED -> ATTACHING -> ATTACHED -> READY`，另有 `RECOVERING`；裝置交接/燒錄另有 `RELEASED`(#54) 與 `FLASHING`(#55)（見下方 MCU 段與 `README.md` 狀態機）。

- `ATTACHED`：bridge 已掛上，但 target 還沒確認進入可執行 prompt；這時候 **human console 仍可 attach 進去做手動登入或觀察 boot/log**。
- `READY`：agent 命令可進入 arbiter。
- 非 passthrough 的 session 是否 probe 由 `ready_probe` 決定（SES-16.6-01）：無 `ready_probe` 者不 probe、停在 `ATTACHED`；有 `ready_probe` 者仍會 probe 進 `READY`。`platform=passthrough` 則不論 `ready_probe` 一律不 login、不 probe（SC-35）：經 explicit target／pin／sticky 選定後 attach 零 TX 停在 `ATTACHED`，連續 30 秒無 RX 自動升 `READY`（`PASSTHROUGH_READY_QUIET_S`）；動態偵測與 `fallback` 的 re-attach 仍先由 PROBE bridge 送一個 `\n` 探測。

### WAL 與結果擷取

- 權威記錄為 `raw.wal.ndjson`、人類可讀鏡像為 `raw.mirror.log`，預設落在 XDG state home（`~/.local/state/serialwrap/wal/`，可由 `SERIALWRAP_WAL_DIR` 覆寫；舊版為 `/tmp/serialwrap/wal/`）。
- 每筆 WAL 都有 `seq`、`mono_ts_ns`、`wall_ts`、`source`、`cmd_id`、`crc32`、`payload_b64`。
- `background` 命令不是直接把所有輸出塞回 `command.get`；需要透過 `command.result_tail` 逐段讀取 capture。
- **常駐 handle（BC-01，Rust 重構 P1 T02～T05）**：`WalWriter` 對 WAL 與 mirror 各持一個 binary unbuffered 常駐 handle，每筆 append 寫完即 flush；每個 handle 只關閉一次（先解除所有權再 close，任何例外路徑都不重複關閉），daemon 停止時由 `close()` 收尾。輪替順序固定為「`_close_handle_locked(sync=True)` 關閉並 fsync 舊 handle → `rename_noreplace_or_suffix` 改名為 `<path>.<UTC ts>`（目標已存在時依序加數字後綴、不覆蓋，DF-03）→ `sync_dir` → 下一筆 append 才重開新檔」；不可在 handle 仍開啟時改名或刪檔。輪替失敗為 best-effort（告警後續用既有檔案，不殺 RX reader）。
- **Windows 行尾差異（BC-01 附帶位元組差異）**：舊版 Windows 以文字模式寫入，WAL 行尾與 mirror 換行實際為 `\r\n`；新格式一律只寫 `\n`（POSIX 與現況逐位元組相同）。所有讀取端（`_iter_matching`／`tail_*`、F12／`p0-wal-live` oracle、Rust reader）必須在 `json.loads` 前 `rstrip("\r\n")`，同時接受舊檔的 `\r\n`。

### Agent 日誌 capture

- Agent 可透過 `session.log_start` / `session.log_stop` 對特定 session 啟停純文字 RX capture。
- 日誌寫入 `{log_dir}/{COM}_{YYMMDD}-{HHMMSS}.log`，預設 `~/b-log`。
- `log_dir` 優先序（explicit YAML target）：per-target > per-profile（template）> YAML `defaults.log_dir` > `SERIALWRAP_LOG_DIR` env > `~/b-log`；**動態偵測 session 只用 template `log_dir`，不套用 `defaults.log_dir`**（WAL-D16／EVT-D-D9）。
- session detach 時自動停止 capture。WAL 是 always-on 審計記錄，agent log 是 on-demand focused capture，兩者互補。

## 關鍵慣例

### 設定物件 immutable，執行期狀態 mutable

- `sw_core/config.py` 的 `UartProfile`、`ProfileTemplate`、`SessionProfile` 都是 `@dataclass(frozen=True)`。
- `sw_core/session_manager.py` 的 `SessionRuntime`、`BackgroundCapture`、`InteractiveLease`、`SessionCapture` 則是可變 dataclass。
- 需要更新 session profile（例如 alias、device_by_id）時，慣例是用 `dataclasses.replace(...)` 產生新物件，而不是原地改 frozen config。

### RPC 路由是平面 if/elif，不做動態註冊

- `SerialwrapService.rpc()` 是單一平面分派器；新增 RPC 方法時直接加分支，不要引入 decorator registry 或 metaprogramming。
- 所有 RPC 回應都維持 `dict[str, Any]` + `ok: bool`；失敗時附 `error_code`，例外不要穿越 RPC 邊界。

### JSON 輸出必須維持緊湊且穩定

- CLI 一律用 `json.dumps(..., ensure_ascii=False, sort_keys=True, separators=(",", ":"))`（`_print` 同樣帶 `sort_keys=True`，CLI-11.16）。
- `state.json` 與 WAL 相關輸出會加上 `sort_keys=True`，避免不必要的 diff 與測試波動。

### human console 預設走 raw interactive 模式

> **BC-04（Rust 重構 P1 T10）**：daemon 持有 UART 時**不可再直接開該 tty／COM**（含 `minicom -D /dev/ttyUSBx`、外部腳本 `open()`）。POSIX 以 `flock`＋`TIOCEXCL` 獨占並於任何 I/O 前重掃 holder；Windows 第二次開啟回 `ERROR_ACCESS_DENIED`。衝突一律回 `DEVICE_STILL_HELD{pids, holder_unknown}`，`holder_unknown: true` 不可視為可收回。人類 console 走 `serialwrap session console-attach`／`serialwrap-minicom`，外部工具獨佔走 `device release`／`device attach`。

`console-attach` 在 `ATTACHED` 或 `READY` 狀態下，會自動授予第一個 human console **raw interactive ownership**：所有 console bytes 透過 `UARTBridge.send_bytes()` 即時透傳到 UART（方向鍵/Tab 等特殊按鍵可用）；第二個以後的 console 仍走 line-buffer 路徑。

當 agent 提交命令時，daemon 會暫時 **suspend** human raw mode：`bridge.suspend_interactive()`（切 deferred）→ 執行 agent 命令（human 按鍵累積在 deferred buffer）→ `bridge.resume_interactive()`（flush 回 UART）。Agent 不需等 human 關閉 minicom 才能執行命令。

POSIX 上 human console 走 PTY（minicom 開 `/dev/pts/N`）；無 PTY 的平台（Windows）改走 `127.0.0.1` TCP listener（#84 PORT-2），由 TeraTerm/PuTTY 連入，每條連線即一個 socket-backed console，對端斷線以 socket EOF 偵測（不掃 `/proc`，#84 PORT-5 半切）。

### Alias / binding 是持久化狀態

- `SessionManager` 把 alias 與 binding override 存到 `state.json`；`profiles/*.yaml` 是預設來源，但執行期 `session.bind` / `alias.*` 的結果會覆寫到持久化狀態。
- 裝置綁定用 `/dev/serial/by-id/` 或 `/dev/serial/by-path/`，不要用不穩定的 `/dev/ttyUSB*`。同款晶片（如 CH340）`by-id` 會相同，須改用 `by-path`。
- **COM 編號依 by-id 排序確定性指派（#100）**：dynamic 自動偵測 session 的 COM 號在 startup 由 `prepare_dynamic_rank()` 於 lock 內、spawn attach threads **之前**依 `device_sort_key`（by-id 為主、by-path tiebreak）排序一次配好（存 `_pending_com`，`_session_from_template` 優先消費），消除「並發 attach 完成順序決定 COM0」的 race（restart 後 COM↔板對調根因）。rank 只作用 dynamic session；explicit YAML `targets`/`session.bind`/RELEASED 的 COM 為權威、排除在 pool 外。runtime 熱插沿用既有 DETACHED-rebind（不同 by-id 板繼承**動態 session** 的空槽）。**YAML target 不被占用（Rust 0.5.3 起，BC-34，issue 412／420）**：YAML `targets` 的 `device_by_id` 是真實裝置宣告（位於 by-id／by-path 目錄之下、以 `/dev/` 開頭或形如 `COM<數字>`，以 YAML 原始值判斷）或該 target 已有 binding override 時，離線也不會被別塊板改綁、帳密不會送到別塊板；新板取動態空槽或下一個空 COM。佔位值 target 只在第一次自動綁定。state.json 舊占用紀錄沿用並於啟動時 WARNING 提示還原命令（WARNING 在初次裝置掃描後才依結果發出；舊紀錄只是同一塊板的另一個路徑時不發，照宣告值接上並清掉）；舊 session id 的 RELEASED 列在其裝置由另一個 YAML target 宣告時改歸該 target（WAL META `released_row_migrated`；搬移資格依啟動時的原始 bindings 判定）。同一塊板的其他路徑（by-id、by-path、`/dev/…`，由裝置來源在同一次掃描以 `DeviceInfo.aliases` 帶出，manager 不另外解析檔案系統）視為宣告的裝置、接回宣告它的 target，不寫 override；有離線的宣告 target 時，新出現的未知裝置先等名稱集合連續兩次掃描相同（名稱一直變時最多 3 秒）才走動態偵測，等待中宣告名稱一出現即接回 target，裝置消失即丟棄，等待中的板子由手動 `session clear`／`session bind`／`device attach`／`session attach`／`session recover` 接上即結束等待（後三者開埠失敗則恢復等待），偵測作業進行中才出現宣告名稱時不另開 handle、作業結束後再判斷（H1～H4；沒有這種 target 時不延遲）；板子已由動態 session 接上之後才出現宣告名稱（例如 by-path 連結晚出現）時不交接、不中斷，只記一筆 WARNING，拔插或重啟 daemon 後才回到宣告的 COM（H5，已知限制）；動態 session 只是認領、沒有人持有 handle 也沒有開埠在途時（例如開埠失敗停在 DETACHED），宣告名稱一出現即回宣告的 target，該 session 留在 DETACHED、`last_error` 改為 `DEVICE_REMOVED`（0.5.3 收斂 O4，BC-45），開埠在途則等結果出來再判斷（H9；RELEASED／FLASHING／停止中不適用）；宣告的 target 自己以舊的同板 override 在線時不重新開埠，下次 attach（含 `session clear`、`session recover --force`）或重啟才照宣告值接上並清掉 override，`device release` 後的 `device attach` 維持 RELEASED 保護、不先改綁（H6）；`session bind` 指定別名、而該板由另一個 session 持有時同樣回 `DEVICE_ALREADY_BOUND`（H7）；自動流程不停止、撤銷或改綁另一個在線 session（H8，含宣告的 target 為 RELEASED 而別名晚出現）；兩個 YAML target 宣告同板不同路徑時不在 target 之間轉手。on-demand 強制重排（`session renumber`）defer 至 #103。

### Profile YAML 結構

- 三個頂層區段：`defaults`、`profiles`、`targets`。`defaults` 支援 `log_dir`；`profiles` 定義 template（`platform`、`prompt_regex`、`login_regex`、`password_regex`、`user_env`、`pass_env`、`env_file`、`post_login_cmd`、`ready_probe`、`timeout_s`、`bootloader_prompts`、`boot_done_regex`、`timeout_recovery_keys`、`uart.*` 等）；`targets` 綁定 COM → template → device_by_id（省略則全走動態偵測）。

### Platform 行為差異

- `platform=shell`：generic Linux login，走 prompt → login → ready_probe。
- `platform=bcm`：Broadcom 原生平台，登入後進入 BCM CLI（`>`），需 `post_login_cmd: "sh"` 切到 Linux shell（`#`），`timeout_s` 建議加大（15s+）。
- `platform=prpl`：prplOS，prompt_regex 匹配 prefix，不依賴行尾錨點。
- `platform=passthrough`：經 pin／explicit target 選定後不 login、不 probe（即使設 `ready_probe`），attach 零 TX 停在 `ATTACHED`（動態偵測仍先送一個 `\n` 探測），適合未知設備觀察；連續 30 秒無 RX 後自動升 `READY` 並可下命令（完成條件見 `docs/command-completion.md`，建議帶 `--completion-regex`）。

### 新增能力通常要同步改多個面

新增命令/RPC/工具時，通常至少一起檢查：`sw_core/service.py`（RPC 分派）、`sw_core/cli.py`（subparser 與參數）、`README.md` / `docs/**`（對外契約，R-16/R-18）、`tests/`（代表性 unit 或 E2E）。本 repo 設計是**顯式同步多個表面**，而非自動產生。

### Python 風格慣例

- Python 3.10+；幾乎所有模組以 `from __future__ import annotations` 開頭；函式簽章普遍有完整型別標註。

## 測試與除錯重點

- `tests/test_multiagent_e2e.py` 會啟動真實 daemon，再用 PTY 假 target 驗證 `READY` 流程與多 agent 序列化，任何跨 `service / arbiter / session_manager / uart_io` 的改動都適合先看這個測試。
- `tests/test_wal.py`、`tests/test_login_fsm.py`、`tests/test_session_bind.py` 分別對應 WAL、登入狀態機與綁定/持久化行為。
- 安裝走 `install.sh`（下載 bundle tarball＋`SHA256SUMS` 驗證或 `--bundle` 離線，再執行 `<bundle>/bin/serialwrap setup`；pipx 路徑已退役，OD-50），不是單純複製檔案；setup 會物化資產、reconcile 監管模式（先停舊再起新）、並以 `detect_legacy_install` 偵測舊版 `~/.paul_tools` 安裝給退役指引（只指引不刪除）。

## v1.0.1 新增規則（issue 連結 / docs 對齊 / 語言）
> 本段於 policy 1.0.1 隨 R-17 / R-18 與語言規範新增。

- **R-17（PR↔issue，FAIL gate）**：PR body 引用 issue（`#N`）時必須為 closing-keyword 形式（`Closes` / `Fixes` / `Resolves #N`），merge 由 GitHub 原生自動關閉 issue 並留下 cross-reference；只引用不關閉時上 `policy-exempt:issue-link`。
- **R-18（docs 對齊，WARN，不擋 merge）**：`code_paths` 有變動但 `README.md` / `docs/**` 未同步時提醒；純內部變動可上 `policy-exempt:docs-sync`。
- **語言規範（checklist）**：依 repo 來源決定語言——`github.com/hamanpaul/*`、`github.com/paulc-arc/*` → zh-tw；arcadyan GitLab → en_US。涵蓋 PR 標題／內文與所有 comment。本 repo 屬 `hamanpaul` → zh-tw。
- **動工前（軟性，不打斷流程）**：若任務對應某 issue，`gh issue view <N>` 核對相關性後分支可命名 `feature/<N>-<slug>`，開 PR 於 body 寫 `Closes #N`；查無對應 issue 照常進行，不另開、不停。
- **Exemption 白名單新增**：`policy-exempt:issue-link`（R-17）、`policy-exempt:docs-sync`（R-18）。

## MCU flash 真機驗證手法（#55 `/dev/ttyMCU`，PR #66 實證）

> serialwrap 原生 MCU 韌體升級端點 `/dev/ttyMCU`（daemon 維持 tty 唯一 reader、sync-probe 自動認線、FLASHING 仲裁）的真機驗證程序與已知陷阱。

> **平台範圍（#84）**：`/dev/ttyMCU` PTY-bridge（含 sync-probe、baud 鏡射）為 **POSIX-only**。**Windows 不走此模型也不需要**——Windows 韌體升級工具直接獨佔開啟 UART `COMx` 自行燒錄；serialwrap 在 Windows flash 只需 **detach（release）該 COM port**（關閉自身 handle、燒完 reclaim），對應 **#54 device release/handoff** 語意（非 #55）。底層 `stop()`→`close()` / `start()`→re-open primitive 已可用；完整 `device release`/`attach` 編排待 Windows daemon（#84 PORT-4）。

- **隔離跑法（不動 prod / 人類 minicom）**：prod daemon 不停；用獨立 socket/state/run 的 **throwaway daemon** 跑待測程式碼（`SERIALWRAP_RUN_DIR` / `_STATE_DIR` / `_BY_ID_DIR` 等 env）。關鍵：`SERIALWRAP_BY_ID_DIR` 指向只放「MCU 線（FTDI）by-id symlink」的 sandbox 目錄，否則動態偵測會抓到被人類 minicom 佔住的 DUT console（ttyUSB0）造成 two-reader 衝突。隔離實例必須**同時**設 `SERIALWRAP_BY_ID_DIR` 與 `SERIALWRAP_BY_PATH_DIR`（只設 `BY_ID_DIR` 仍會掃 `/dev/serial/by-path`，PLT-D-02）。
- **進 BSL**：DUT console（如 CH340/ttyUSB0）下 GPIO BSL-invoke（unbind `1fbf0300.serial`、GPIO13/14 設 in、GPIO31/54 reset）。**長指令會在 UART console 被截斷 → 必須逐行短指令送**（`tmux send-keys -l` 每行 +Enter +sleep，勿用 `;` 串長行）。
- **燒錄**：`ocp-mcu-upgrade -d <RUN_DIR>/dev/ttyMCU -b 115200 -t 8 -e -s -i <fw.bin>` → 期望 `Return error code : 0x0`；燒後 session 自動恢復 `ATTACHED`、daemon 不死、其他 COM 不受影響。
- **三個只有實機才現形的坑（皆已修，列為回歸重點）**：
  1. 端點未 bridge 時**一律沉默、不主動寫任何 bytes**（曾於 idle 寫支援清單 → 被 flasher 讀成假回應、汙染 SBL sync）。清單查詢只走 `mcu patterns` / `mcu status`，不經此 PTY。
  2. 認線 probe 必須用 **flasher 自身的 sync bytes** 並把 MCU 的 ACK **回放**給 flasher；若另注入獨立 sync 會吃掉 MCU 的 ACK（double-sync），flasher 隨後自己的 sync 永遠收不到回應。
  3. daemon 同持 PTY master+slave（避免閒置時 master 一直 EOF 空轉）→ flasher 關閉端點時 master 無 EOF；需以 holder-probe（`_probe_external_holder` 掃 pts）偵測 flasher 斷線才能結束 pump、離開 `FLASHING` 自動恢復。
