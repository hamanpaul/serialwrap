# serialwrap_regression——已修 bug 的實機回歸 TestPilot plugin（#155）

## pytest-bdd 試點（issue 270）

0.5.3 僅新增免實機 Linux 試點，既有測試、nodeid、YAML 與 runner 均保留。
既有測試須等 **1.0.0 之後**才評估轉換；本試點不取代 TestPilot 實機回歸，
也不改變 BLOCKED-OWNER 的擁有者／硬體驗收項目。

- 安裝：`python3 -m pip install ".[test]"`，固定 `pytest-bdd==8.1.0`；
  未安裝時收集會失敗並顯示安裝方式，不以 SKIP 掩蓋。
- 原始情境：`func-test/scenarios/`；白名單在 `tools/bdd_pilot.py` 的 `PILOT_CASES`。
  本輪選 `l15-half-prompt`、`l15-reject-zero-tx`、`l15-dut-silent`，均以
  既有 runner 的 `--mode bridge --scenarios --case <名稱>` 執行。
- 產生物：`tests/bdd/features/*.feature` 必須提交。
  執行 `python3 -m tools.bdd_pilot` 重新產生，
  `python3 -m tools.bdd_pilot --check` 與 `tests/test_bdd_pilot_tools.py` 檢查同步。
  每個 YAML step 的完整參數與 expect 以 JSON docstring 保留，檔首摘要也涵蓋 target、profile、plan、
  pre_daemon_steps 與 metadata；不要手改產生檔。
- 寫法：新增試點時先用既有 runner 確認 PASS，再將情境加入白名單，產生 feature，
  在 `tests/bdd/test_yaml_pilot.py` 以 `@scenario` 綁定明確、穩定的新增函式名稱。
  `Given` 準備 target/profile，`When` 啟動隔離 daemon 並依序執行原 YAML step，
  `Then` 使用原 expect／assert handler，最後核對完整結果。
  共用 step 位於 `tools/bdd_steps.py`；`ScenarioSession` 只在頂層步驟間等待 Gherkin 呼叫，
  不重寫 daemon 管理；pre-daemon、settle、關閉、wire/WAL 比較與 verdict 全交給原 runner。
  測試只接受真正的 PASS，SKIP／INSUFFICIENT_EVIDENCE／FAIL 都會失敗。
- 執行：`python3 -m pytest -q tests/bdd/`，或
  `python3 -m pytest -q tests/bdd/ -m "posix_pty and process_rpc"`。
  能力由 YAML capabilities 轉成 feature tags，另加 `posix_only` 平台 tag；
  Windows 用既有 collection hook 排除試點模組，沒有新增平台 SKIP。
  產生物同步檢查是 `core_portable`，Windows 仍會執行。

本項斷言可由隔離 PTY／process RPC 與既有 bridge 覆蓋，無需新增實機 regression case。

> 定位一句話：**以 TestPilot 為殼，把已 CLOSED 且有實際修正的 issue 寫成實機回歸 case，常跑防回歸。**
> 與 `serialwrap-reliability`（穩定性／soak，#122）刻意分開：那邊問「跑久了會不會壞？」，這邊問「以前修好的，有沒有壞回去？」

## 安裝與執行

需 `testpilot-core` 1.0（SDK 2.0，Python ≥ 3.11）。舊環境（0.x）曾裝過本 plugin 時，1.0.0 的安裝程式會停下來（本套件在子目錄且不發佈，不列進 manifest）；升級請先將舊的 `~/.local/share/testpilot/.venv` 改名備份，執行 1.0.0 安裝程式，再用 `uv pip install` 裝回（新環境沒有 `pip`，原本的 `.venv/bin/pip install` 不能用）：

```bash
# 舊環境升級才需要：先備份舊 venv 再跑 testpilot 1.0.0 安裝程式
mv ~/.local/share/testpilot/.venv ~/.local/share/testpilot/.venv.bak-0x
# （執行 testpilot 1.0.0 安裝程式後）

# 一次性：裝進 TestPilot 1.0 venv（editable、dev-only；release wheel 零改動）
uv pip install --python ~/.local/share/testpilot/.venv/bin/python -e regression/

testpilot list-plugins                    # 零警告列出 serialwrap_regression
testpilot list-cases serialwrap_regression
testpilot run serialwrap_regression                            # 全套（未解鎖破壞性於 prepare_run 排除並逐支列於報告）
testpilot run serialwrap_regression --case f3-fail-error-code  # 單一 case（點名未解鎖破壞性會丟例外拒跑）
```

- **何時跑**：改動 sw_core／daemon 行為後（非破壞集，分鐘級）；發版前（含 destructive 全跑）。
- **排除、執行中略過與結束碼（N1／N2／N3／N5）**：
  - `allow_destructive: false` 預設執行全套時，破壞性案例於 `prepare_run()` 排除並逐支列於報告「未執行：破壞性未解鎖」；以 `--case` 顯式點名未解鎖破壞性案例會丟出例外並以非 0（exit 3）拒跑，絕不顯示通過。
  - 事先可判定的能力缺項（如缺 `human_frontend`、少於兩塊板 `second_board`、Windows 缺 `posix_throwaway_daemon`）於 `prepare_run()` 排除，列於報告「環境不支援：<能力>」（兩塊板為「環境不支援：需要兩塊板」）；執行中才發現的 SKIP（如缺 `base64`、`broken_by`）維持 `FailEnv` 與失敗的結束碼（exit 1）。
  - 結束碼只反映實際執行的案例（實際執行全過 → exit 0）；全部案例都被排除時結束碼為非 0（exit 3）且報告標示 FAIL。
  - 報告總結分開列「通過、失敗、環境不支援、破壞性未解鎖、執行中略過」五類，五類加總必須等於案例總數，否則整場失敗。
- **報告**：`~/b-log/regression-reports/tp-<ts>/report.md`／`report.json`（不再含 `meta.fw_ver`），每條列 family、對應 issues、分類與 evidence 連結。Stage 3 A/B 執行時目錄名另以本側資源標記結尾（`tp-<ts>-<標記>`，見下節）。
- **bench 互斥**：regression、reliability 與 wifi_llapi 共用 `bench_lock_path`。Linux 未設定時使用 `~/.local/state/serialwrap/bench.lock`；Windows 必須設定可由所有測試套件共同開啟的 lock 路徑。若測試跨越 WSL 與 Windows，兩邊檔案鎖互不相通；請在 regression 根組態或 reliability 的 `serialwrap_reliability` 區段設定 `cross_os_probe_argv` 執行另一側唯讀 `serialwrap session list`。probe 回報裝置被持有時 preflight 拒跑；無法確認時記錄 `unknown`，由擁有者排程避免重疊（OD-10）。
- **Windows 能力式執行**：Windows preflight 檢查 pinned CLI、daemon／doctor／WAL／板卡 READY、版本及 bench lock。缺少 `tmux`、`usbipd`、systemd、POSIX throwaway daemon 或 POSIX PTY 孤兒回收能力，會讓相依 case 以 `cap_missing:<capability>` 記為 SKIP；不相依的 case 照常執行。`human_frontend: auto` 在 Windows 選 loopback Telnet frontend，因此一般 F5 console、U-Boot、realhw console 與長跑 human 輸入可使用 Telnet；POSIX PTY 孤兒語意案例會能力式 SKIP。#224 的 WAL range 模式 `truncated=true` 代表**還有下一頁**，不是紀錄遺失。
- **背景啟動注意**：preflight 以平台行程快照掃描 pytest、serialwrapd 與 testpilot；Windows 使用 ToolHelp 與 CIM／WMIC 命令列資料。相關行程的命令列無法取得時會回報證據不足並拒跑；`testpilot.exe run` 也會辨識為進行中的測試。

## 沒有實機時怎麼跑（容器假板）

沒有接上真實板卡，或不想中斷主機正式 `serialwrap` daemon 時，可使用封閉容器假板對任一候選 release bundle（例如 0.5.2＋）重複執行 `serialwrap_regression`、`serialwrap_reliability`（realhw）與 `rm-topo` 全部案例並彙整：

```bash
# 全部案例（自動分片執行容器假板與主機側 rm-topo 五拓樸，產出 JSON 與 Markdown 總報表）
scripts/docker/run-testpilot.sh --bundle <候選包目錄> --suite all --out <報告目錄>

# 只跑單一套件或指定案例（支援重複帶 --case）
scripts/docker/run-testpilot.sh --bundle <候選包目錄> --suite regression --case f1-limits-queryable
scripts/docker/run-testpilot.sh --bundle <候選包目錄> --suite realhw --case p0-console-raw
scripts/docker/run-testpilot.sh --bundle <候選包目錄> --suite rm-topo

# 僅檢查參數、C8 bundle 雜湊與隔離指令而不啟動容器
scripts/docker/run-testpilot.sh --bundle <候選包目錄> --suite all --dry-run
```

- **架構與保真**：
  - 映像 `tools/docker/testpilot.Dockerfile` 以 digest 固定 `ubuntu:24.04` 基底，以 SHA-256 釘住 `testpilot-core` 1.0.0 release wheel，安裝兩個 plugin、busybox-static、tmux、minicom、openssl、jq，且**不預裝 `serialwrap` 主套件**；執行期將候選包以唯讀掛載至 `/opt/sw-bundle`，優先採用候選包內出貨 `profiles/default.yaml` 與 minicom 工具並核對 `assets.profiles_sha256`。
  - 兩塊獨立行程假板（`scripts/docker/fake_board.py`）於容器內建立 `/dev/serial/by-id/` 符號連結，另一端為真實 `busybox ash -i`（COM0 免登入 prpl、COM1 登入型 BDK＋`sh`），雙向 115200 鮑率節流（10 bits/byte = 11,520 B/s），支援動態背景雜訊、Tab 補完與非 root `TIOCEXCL` 獨佔。預設濾掉 Ubuntu `busybox-static` 編譯帶入的 `\x1b[6n` 游標位置查詢（`--cpr-query strip`）。
  - 全量執行依耗時自動切為五個隔離容器分片（`regression`、`regression-f7`、`regression-f7-large`、`regression-f11`、`realhw`，每片各自全新假板與 daemon，單片皆遠低於 20 分鐘上限）加上主機端 `rm-topo`（`tools/docker/remote_tunnel.Dockerfile`、glibc 2.39）。
- **隔離與清理**：
  - 容器採 `--init`、`--network none`、`--pids-limit 2000`、`--memory 8g`，不掛載 `/dev`、`/run/user`、`docker.sock` 或家目錄，不加 `--privileged` 或任何 capability；完全不碰主機 `/dev/tty*`、正式 daemon 或 `~/.config/serialwrap`。
  - 所有映像、容器、網路一律以全小寫 `sw-v053-tp-` 隨機名稱建立並附加精確標籤 `sw.v053.tp.run_id=<run_id>`；`rm-topo` 另自產 16 碼十六進位 `SW_STAGE3_RESOURCE_TAG`。收尾只依確切名稱與本輪精確標籤清理，不影響同機其他容器與網路。
  - 未指定 `--out` 時預設輸出在 `$TMPDIR/sw-v053-tp-out/run-<run_id>`（repo 工作樹外）；輸出目錄只給最小必要權限：新建目錄一律從 0700 建立（不受呼叫者 umask 影響，既有目錄不改權限）；只有會把輸出目錄掛進容器的分片才要求容器內 UID 1000 可寫——本機非 UID 1000 時僅對該 UID 加一筆 ACL（`setfacl -m u:1000:rwx`，做不到就拒跑，exit 3），純 `rm-topo`（log 與子報告由主機端寫入）不要求 ACL；不再使用 0777。輸出目錄已有舊報表或殘留子報告時直接拒跑（exit 2）；彙整器核對每份子報告的 `run_id`、各子步驟結束碼與 C8 live daemon 身分，任何缺漏、重複、未知案例、執行中 `SKIP` 或 0 PASS 皆判 `overall=FAIL`。
- **彙整核對（防「意外」，不防刻意竄改子報告）**：
  - 彙整端以固定的「分片 → 案例」清單核對：每個預定分片恰有一份子報告，宣告的分片必須在清單內，案例集合必須與清單完全相同；放錯分片、多報、少報、重複、未宣告分片名稱一律 `FAIL`。
  - `rm-topo` 每個拓樸各自量測（不借用旁案或其他分片）：候選包出貨 profiles 樹摘要（須等於 manifest 的 `assets.profiles_sha256`），加上該拓樸 daemon 實際使用的測試 profile（`--profile-dir` 內由 `DaemonHarness` 生成的 `func-test.yaml` 的雜湊與生成來源）；量不到就 `FAIL`。
  - 比對 `runtime_sha256`（固定啟動檔）或 `image_sha256`（Rust、Python 直譯器複本）由受測 bundle 的 manifest 決定，子報告的欄位模式不符即 `FAIL`。
  - 候選必須在 manifest 的 `components.assets.profiles_sha256` 宣告 64 碼小寫十六進位的 profiles 樹摘要：`verify-bundle`、`measure-profiles`、容器分片、`rm-topo` 與彙整任一入口發現缺漏或格式不符一律 `FAIL`，核對時預期值為空也不略過。
  - 實機案例：`p1-con-busy` 送出 `echo …` 加 Enter 後，不讀 WAL、不查 profile，只反覆呼叫 `session interactive-open` 由 daemon 的回覆判定（單一 30 秒截止時間，每次呼叫逾時不超過剩餘時間）：`SESSION_INTERACTIVE_BUSY`＝PASS（回覆處理時須仍在截止時間內，逾期才處理到則 FAIL「human 行沒有結束」）；`SESSION_BUSY`（原因 `human_line_in_flight` 或未附原因）每 0.2 秒再問，到期仍如此＝FAIL「human 行沒有結束」；`ok:true`（agent 搶到操作權）＝FAIL 並收回 lease；其他錯誤碼＝FAIL 並附原始回覆。`p1-ho-cycle` 先證明本次 minicom 持有該 tty（`/proc/<pid>/fd`）才開始交接，`DEVICE_STILL_HELD.pids` 必須與已觀測持有者相符，證明不了就 `FAIL` 並寫明。
- **兩種執行方式的結果一致（`--frontend`，issue 431）**：`--frontend plugin|standalone|both`，預設 `plugin`（既有行為與輸出不變），只有 `standalone`／`both` 需要 `--suite realhw`（其他套件或選不到任何 P0＋P1 非破壞性案例時 exit 2）。
  ```bash
  # 同一個容器、同一組假板與設定下，plugin 與 `python3 -m realhw` 各跑一次 P0＋P1 非破壞性案例並逐案比對
  scripts/docker/run-testpilot.sh --bundle <候選包目錄> --suite realhw --frontend both --out <報告目錄>
  ```
  - **執行方式**：`both` 先以 `testpilot run serialwrap_reliability` 跑 P0＋P1 非破壞性案例，接著整組換新（停 daemon 與假板、清空 daemon 狀態／WAL／執行目錄與兩板家目錄（刪不乾淨即視為未恢復）、以 plugin 同一個 `TMUX_TMPDIR` 掃除殘留 tmux 並再列舉確認、確認 bench 鎖已放開，再以同一份設定檔重啟）並核對 session 與設定檔指紋與基準相同，才以 `python3 -m realhw --tier p0,p1 --config <同一份 testbed 導出的 JSON>` 跑同一批案例；其餘（破壞性等）案例在第二次換新後仍由 plugin 執行，每案在總報表恰一列。做不到相同起點就不比對、整體 `FAIL`；`python3 -m realhw` 的結束碼須與逐列結果相符（0＝無 `FAIL`、1＝有 `FAIL`），非零而逐列無 `FAIL`、或被訊號終止，一律整體 `FAIL`（報告 JSON 保留作診斷）。`standalone` 則只讓這批案例走 `python3 -m realhw`。
  - **比對規則**：逐案比對 `verdict`、`category`、`reason_code`；不一致、少一案、多一案、重複列、兩邊受測 daemon 版本或身分不同，都使整體 `FAIL`，報告「雙前端一致性」段列出兩邊的值。兩邊都是環境不支援視為一致並列出數量；容器本來就不執行的環境不支援案例兩邊套用同一條規則。相依與略過規則兩邊相同，差異一律照實列出，不改案例、不放寬判定。
  - **結果位置**：`testpilot-report.json` 的 `frontend`（含逐案兩邊的值與起點核對）與 `testpilot-report.md`；兩邊原始報告在 `<報告目錄>/raw-realhw/realhw-frontend-plugin/` 與 `realhw-frontend-standalone/`。`both` 約多一倍 P0＋P1 的執行時間，單片仍須在 20 分鐘上限內。
- **容器環境先天不支援的 25 支案例**：
  - 需要真實核心重開（`boot_id` 改變，C4 禁止假造）或 U-Boot 提示符（13 支）：`f5-deferred-dropped-after-reboot`、F9 重開機 10 支、`p1-rst-reboot`、`p1-rst-bootwindow`。
  - 需要實體硬體／Windows／舊版 systemd（4 支）：`f4-usb-fast-reattach`（Windows com0com）、`f8-legacy-attached-upgrade`（0.3.x＋真實 `systemd --user`）、`p1-hp-cycle`／`p1-hp-reorder`（USB-UART＋`usbipd`）。
  - 受 `--network none` 與禁掛 `docker.sock` 隔離限制（3 支）：`rm-live-e2e`、`rm-live-orphan`、`rm-live-cycle`。
  - 需要原生 Windows 分享測試台（5 支）：`f10-share-*`（issue 414）。
  - 上述 25 支之外，其餘 68 支皆於容器內實跑；執行中發生的 `SKIP` 維持 `SKIP（未通過）`，絕不改寫成環境不支援。

## testbed 組態

預設讀 `regression/serialwrap_regression/testbed.yaml.example`；同目錄放 `testbed.yaml` 即覆蓋（不入版控）。

| 鍵 | 預設 | 說明 |
|---|---|---|
| `serialwrap_exe` | `~/.local/bin/serialwrap` | **pinned 部署版 CLI**。case 一律走此絕對路徑，不吃 venv PATH（#154 防線） |
| `bench_lock_path` | Linux：`~/.local/state/serialwrap/bench.lock`；Windows：必填 | regression、reliability 與 wifi_llapi 共用的跨工具 bench lock |
| `human_frontend` | `auto` | `auto` 在 POSIX 選 tmux/minicom，在 Windows 選 loopback Telnet；亦可指定 `tmux` 或 `telnet` |
| `com0com_control_argv` | 未設定 | F4 issue 300 的 owner-provided helper argv；須只操作指定 pair，且 `reconnect` 必須冪等，讓 disconnect 逾時／失敗後的 finally 清理可安全重試；缺少時 `f4-usb-fast-reattach` 以 SKIP 結束，不算 PASS |
| `share_bench` | 未設定 | `f10-share-*`（issue 414）的 Windows 分享測試台：`com`、`profile`、`other_com`、`guest_argv`、`helper_argv`、`helper_actions`，見下方「需擁有者實跑的 F10 分享 case」。沒有設定、不是原生 Windows、或 helper 沒有宣告需要的動作時，對應案例歸「環境不支援」（`env_unsupported:share_*`），不算通過 |
| `cross_os_probe_argv` | `[]` | regression 根組態與 reliability 的 `serialwrap_reliability` 區段皆可設定；輸出須有 `sessions` 陣列，依實體 serial／`device_by_id` 比對，不依賴 COM 編號；持有時拒跑，無法確認時記錄守衛狀態（OD-10） |
| `allow_destructive` | `false` | `true` 才實跑 F9（reboot）／F10（throwaway 交接）；否則預設執行於 `prepare_run()` 排除並逐支列於「未執行：破壞性未解鎖」，`--case` 點名則丟例外拒跑 |
| `boards` | COM0=prpl、COM1=bcm | bench 板卡（com／alias／serial／platform） |
| `candidate_bundle` | 未設定 | 候選安裝包目錄。設了就把受測 daemon 的實作、版本、程式碼指紋、執行檔雜湊與它的 `release-manifest.json` 逐項比對，任一項不同或量不到 → 整場拒跑 |
| `reboot_cmd` | `reboot` | 宣稱重開的案例送出的板端指令；第一個字不是 `reboot` 時，daemon 不會預先開啟 boot quiet window |
| `timeouts.ready_wait_s` | 180 | 收尾等 READY 上限 |
| `timeouts.boot_wait_s` | 240 | reboot 後等開機上限（F9） |
| `timeouts.cmd_timeout_s` | 12 | 一般命令逾時 |
| `timeouts.wal_oracle_s` | 10.0 | WAL oracle 判定（F12／`p0-wal-live`）等待 marker 逾時上限 |
| `tmux_prefix` | `swreg` | console case 的 tmux session 前綴（收尾自動掃除） |

### Stage 3 A/B 執行的輸入與報告欄位（5B-3）

Stage 3 的 L2 adapter（`tools/stage3/suites/l2_regression.py`）以下列方式驅動本 plugin；**都沒設時行為與既往相同**（plan:1785-1786）。

| 輸入 | 說明 |
|---|---|
| `SW_STAGE3_RUN_CONTEXT` | 凍結 run-context 檔路徑。設了就在 preflight 與選案之前以 `tools.stage3.candidate_context` 驗證七欄位，通過時報告 `meta.stage3_context` 記 `{"sha256","context"}`；不可讀或格式不符 → `PreflightRefused`（訊息只含例外型別名），不寫報告 |
| `SW_STAGE3_TESTBED` | 本側 testbed 檔的絕對路徑（adapter 寫在 A/B 實例目錄下，只覆寫 `serialwrap_exe`）。設了就只讀這個檔，不退回 plugin 目錄的 `testbed.yaml` 或 example；設了 `SW_STAGE3_RUN_CONTEXT` 卻沒設它 → `PreflightRefused`（A/B 執行不得讀到 repo 內的本機覆寫檔） |
| testbed 鍵 `endpoint` | 本側 daemon 的 explicit endpoint。有值時只有本側 `ctx.sw` 與 preflight 的 CLI 呼叫帶 `--endpoint`；throwaway daemon 仍自行呼叫 CLI 並移除 `SERIALWRAP_ENDPOINT`，不受影響（`--endpoint` 會壓過 `--socket`，不得改成全域 env）。Stage 3 的凍結 testbed 模板**必須自帶**這個鍵，值與 A/B manifest 的 `endpoint` 逐字相同（不做 `unix://` 等形式的正規化）：adapter 只覆寫 `serialwrap_exe`、不覆寫 endpoint，缺值、空白或不符時在啟動 TestPilot 之前判 INFRA（notes 記 `testbed endpoint not configured`／`testbed endpoint differs from the manifest endpoint`） |
| `SW_STAGE3_RESOURCE_TAG` | 本側本輪的隨機標記，16 個小寫十六進位字元（T6-2 RS-2）。有值時報告目錄叫 `tp-<ts>-<標記>`；realhw `remote` 層的容器與網路名稱帶標記、清掃只用標記比對。沒設時名稱與 docker 呼叫照舊。格式不符時不建任何資源：L2／L3 adapter 在任何外部命令之前判 INFRA（`resource tag is invalid`）、plugin `PreflightRefused`、`remote` 各案回 FAIL（`environment`／`resource_tag_invalid`） |
| `SERIALWRAP_PROFILE_DIR` | 有值時 `f10-*` 案只看 `<該目錄>/default.yaml` 找 prod template，`/etc/serialwrap/profiles` 與家目錄都不讀（T6-2 EN-5；受測 daemon 也從這個目錄讀 profile）。空白值視為沒設。**這是一般的 serialwrap 目錄變數，平常就 export 它的環境，f10 的 template 來源也會跟著改** |

`--case` 清單由凍結的案例處置表決定（D-PR1b）：manifest 的 `tools` 凍結了 `contracts/stage3_case_disposition.yaml` 時，adapter 只把本側要跑的案交給 TestPilot；本側不跑的案只在預設地點寫 NA 紀錄 `<報告>/<case_id>/regression/1/runner-observation.json`（`stage3-runner-observation.v2`，帶處置碼與處置檔 SHA256）。執行前檢查（含破壞性案例與 `allow_destructive` 的一致性）只看要跑的案；本側一案都不跑時不呼叫 TestPilot（空的 `--case` 會全跑）。處置表讀不到、SHA 不符或不合規時本側 INFRA，不呼叫任何外部命令。沒有凍結處置表時，清單是 manifest 中的全部 regression 案。

adapter 只收本次唯一新出現的 `tp-*`（本側有資源標記時，目錄名必須以該標記結尾），複製到 `<報告>/testpilot/` 時只帶一般檔與目錄：連結、FIFO、socket、裝置檔與名為 `creds.env` 的檔不複製，逐筆記在 `regression-run.json` 的 `omitted_entries`（`path` 相對路徑、`kind` 種類，不記連結目標；不影響判定）。報告目錄與 `report.json` 本身是連結時判 INFRA。報告的 `meta.plugin_root` 必須解析到凍結 repo 的 `regression/serialwrap_regression`，否則判 INFRA（`testpilot plugin is not the frozen tree`）。

TestPilot 逾時後，adapter 仍照平常方式核對本次新出現的 `tp-*` 報告（複製到 `<報告>/testpilot/`、比對位元組、建身分列）：可核對且含 FAIL → 本側 FAIL，逾時說明照記；其餘本側 INFRA，該報告不列為有效輸入（`report_path` 不填）；沒有唯一的新報告時只記逾時說明。

報告 `meta` 新增或改變的欄位：

- `plugin_root`：plugin 自己所在的目錄（模組檔位置），只在設了 `SW_STAGE3_RUN_CONTEXT` 時寫。
- `cli_identity`：`resolve_serialwrap_exe` 的回傳（`configured`、`resolved`、`sha256`、`pinned`）。
- `started_at_utc`：UTC ISO 8601 開始時間。
- `subject`：受測 daemon 的 `implementation`、`version`、`code_fingerprint`、`image_sha256`（每次執行都寫；`report.md` 有對應的「受測 daemon」行）。實作由執行中行程的映像與安裝內的 manifest 判定，量不出來寫 `unknown` 並附 `reason`。以啟動檔啟動的 Python daemon（0.5.3 起的 Linux 安裝包）映像是主機直譯器，另記 `runtime_sha256`（安裝內啟動檔的雜湊），與 `candidate_bundle` 比對時改用它。
- `daemon_identity`：`{pid, version, image_path, image_sha256}`；`version` 取 preflight 已查到的 daemon 版本，取不到時為 null。
- `deployed_content`：起訖兩次量測都以同一個解析後的 CLI 為對象；manifest 宣告了 daemon launcher 且該檔存在時補傳 `daemon_argv`，`daemon_sha256` 因此有值。`daemon_live` 由只量起點改為起點、終點各一筆，終點 pid 取當下的 `daemon status`，量不到時記 `error: "image_unavailable"`。
- `safety`：固定為 `{"checked": false, "source": null}`。擁有者 12-19 裁決 D7 (a)：1.0.0 接受 L2／L3 安全違規「未檢查」，來源另案補；adapter 據此在 notes 記 `l2 safety not checked (s3:32)`，下游不得把空的 `safety_violations` 當成「已檢查無違規」。

## preflight（suite-refuse 條件）

doctor 全綠、testbed 板卡 READY、無殘留 throwaway daemon、無並行 pytest、state 無污染哨兵、benchlock 取得、無外部 testpilot run，以及——

- **版本 gate（#154）**：pinned CLI `--version` 與 daemon 版本（優先讀 `daemon status` 的 `version` 欄位；欄位缺席才落回讀 daemon pid 的 venv `importlib.metadata`）不一致 → 整場拒跑。
- PATH 上解析到的 serialwrap 若與 pinned 不同版（如 venv stale client），記入 preflight notes（不擋——本 plugin 不使用它）。
- **平台能力**：`platform_missing_caps` 會依目前平台與 pinned tool 路徑，把工具缺項交給 case `requires` 做能力式 SKIP；Windows 不以全域平台條件略過所有 case。選到 `human_frontend: telnet` 時不需要 tmux/minicom。
- **需要兩塊板的案例**：testbed 少於兩塊板時，`f6-two-boards-no-starvation`、`f10-creds-fixed-then-ready`、`f10-unresolved-creds-terminal` 不進案例，理由寫「環境不支援：需要兩塊板」（`env_unsupported:second_board`）；verdict 仍是 SKIP，不算通過。
- `com0com_control_argv` 必須是 argv 字串陣列，不經 shell 執行。helper 介面需接受 `disconnect|reconnect --dut-pair COM20:COM21 --console-pair COM22:COM23`，只切換指定 DUT 虛擬 pair 並保留 console pair。未觀察到同一裝置快照的 `ATTACH_FAILED:FileNotFoundError`、自動 reprobe 嘗試、READY 與後續命令完成時，case 不得回 PASS。

## 宣稱重開、重啟、拔插的案例靠什麼證明

「最後回到 READY」不算證據。重開板子的案例一律用 `realhw/reboot_proof.py`：重開前後各讀一次板端 `boot_id`，值不同才算；沒有 `/proc/sys/kernel/random/boot_id` 的板子改看 `/proc/uptime` 是否變小。每次讀取帶新的隨機標記，舊的 boot log、前一次的回應與命令回顯都不採用；任一次取不到、前後不是同一種證據、或值沒變 → FAIL `reboot_unproven`「無法證明重開」。

| 案例 | 證據 |
|---|---|
| `f5-deferred-dropped-after-reboot`、`f9-attach-during-boot-reprobes`、`f9-brcm-spaced-prompt-reboot-login`、`f9-expect-reboot-chained`、`f9-quiet-window-agent-passthrough`、`f9-reboot-autoboot-unmolested`、`f9-reboot-boot-interrupt-lease`、`f9-reboot-stale-ready`、`f9-spontaneous-reboot-agent-gated`、`f9-uboot-interrupt-not-ready`、`f9-uboot-readonly-and-console-kept` | 板端 `boot_id`（或 uptime）前後不同 |
| `f4-usb-fast-reattach` | 斷線期間觀察到 `DETACHED`／`ATTACH_FAILED:FileNotFoundError` 與自動重試 |
| `f7-push-stop-midline-clean-restart` | throwaway daemon 結束碼 0、行程群無存活成員，之後才重新啟動 |
| `f8-legacy-attached-upgrade` | 舊行程樹結束、只剩一個 `serialwrapd`、新 daemon 為候選版本 |
| `f10-release-*` | 外部 `open(tty)` 成功（handle 真的關閉） |

realhw 的重啟案例以 daemon `MainPID` 前後不同證明，拔插案例以 session 離開 READY 證明，見[檢查清單](func-test/realhw-stability-checklist.md)。

## 分診契約（serialwrap＝受測物）

| CaseResult.category | testpilot 分類 | 意義 |
|---|---|---|
| `test` | FailTest | **回歸破功**：當初 issue 的錯誤行為再現 |
| `environment` | FailEnv | bench／板卡／工具問題（含 SKIP 的映射） |
| `configuration` | FailConfig | testbed 設定錯誤 |

注意與 wifi_llapi 相反（那邊 serialwrap 是環境→FailEnv）。SKIP 在 report.md 仍以 SKIP verdict 呈現；testpilot 分診面因無 Skip 分類而落 FailEnv（沿 reliability 慣例）。

## Family↔issue 對照

| Family | 對應已修 issue | 回歸標的 | 破壞性 |
|---|---|---|---|
| F1 命令契約 | #23 #27 #129 #19 #15 #294 #262 #271 | limits 可查、拒收不卡死、cmd_id 不消失；`f1-prompt-cwd-change-completes` 驗證切換 cwd 後新 prompt 完成、恢復原 cwd 並保存每筆結果及 WAL 範圍 | 否（cwd 案例的實體 UART 驗證為 BLOCKED-OWNER） |
| F2 背壓 | #81 #128 #156 #158 | `SESSION_QUEUE_FULL` backpressure、history/capture 淘汰、recovery flush 佇列、RX 視窗飽和跨界 prompt 不失效 | 否 |
| F3 失敗可觀測性 | #94 #16 #124 | 失敗必有非空 `error_code`＋stderr、log tail 預設取最新、錯誤指名 selector | 否 |
| F4 狀態語義 | #34 #26 #28 #300 | activity 分類可區分、background result-tail 不漏不重、interactive 中 line cmd 行為明確；USB 短暫斷線後精確 FileNotFoundError 可由有界 retry 接回 | 部分（#300 使用 com0com COM20:COM21 DUT pair，需 owner 控制） |
| F5 console 共存 | #78 #7 #8 #42 #11 #53；Stage 0 待補（`f5-deferred-dropped-after-reboot`，見下節） | raw ownership 多輪 suspend/resume 不丟、deferred 不丟鍵、對端消失回收、不掛 stale pts；reboot（上下文失效）後舊按鍵不回放（BC-02） | **部分（reboot case）** |
| F6 RPC 不凍結 | #80 #52 | 長操作中 `daemon status` 往返不凍結、雙板互不餓死 | 否 |
| F7 檔案傳輸 | #21 #32 #161 #166 #282（`f7-push-stop-midline-clean-restart`，見下方需擁有者實跑案例） | binary round-trip md5 一致、不靜默截斷；可用 base64 或 OpenSSL 搭配 md5sum，不因只缺 base64 就 SKIP；明確 `CHECKSUM_MISMATCH` 一律為 `FAIL/test/binary_roundtrip_mismatch`，不受工具探測值影響；`PULL_PARSE_FAILED`、`MOVE_FAILED`、逾時等未完成傳輸維持環境 `SKIP`；push 預設走 #161 echo-ACK 節流（echo 停滯獨立 reason_code `transfer_echo_stall`）；停機切在 echo-paced 半行時 DUT 輸入列清除、重啟不執行殘留命令 | **部分（#282 真板相容性）** |
| F8 daemon 單一性 | #101 #53 #257（`f8-legacy-attached-upgrade`，見下方「需擁有者實跑的 F8 case」） | `multi_open`／`foreign_holders` 正確回報第二 daemon 與 tty 持有者；0.3.x daemon attach 實體 UART 且有 systemd user session 時，0.4.x `setup` 在有界時間內切換、無 two-reader（SC-39 D5.2，PR 250） | **部分（`f8-legacy-attached-upgrade` 替換部署中的安裝）** |
| F9 開機/U-Boot／BRCM 登入 | #69 #130 #139 #44 #14 #20 #224 #242 #243 #308 #325 #326 | autoboot 窗不被 probe 打斷、quiet window 不擋 human／真 READY 後的 agent 命令、自發重開機過渡態 agent 命令被 `AUTOBOOT_QUIET` 攔下（#139）、開機中 attach 自動 reprobe、U-Boot 停留不踢 console；中斷 autoboot 停在 U-Boot 時不判 READY、收斂為 `ATTACHED`＋`BOOTLOADER_STUCK` 且沒有 `sh`／ready probe 打進 U-Boot，`reset` 後自動回 READY（BC-37，`f9-uboot-interrupt-not-ready`，需要可重開的板子）；agent 送 reboot 後立即以 `interactive-open --allow-attached` 取得 `boot_interrupt` lease、banner 與倒數行不撤銷、倒數窗內停在 U-Boot，lease 結束收斂為 `ATTACHED`＋`BOOTLOADER_STUCK`，以救援 lease 送 `reset` 後自動回 READY（BC-38，`f9-reboot-boot-interrupt-lease`，需要可重開的板子；寫成後尚未上板跑過）；BRCM 重開後帶前導空白的 BDK prompt 能自動登入、切 `sh` 並回 READY；passthrough 真板 attach 零 TX、靜默 30 秒升 READY 並以 `--completion-regex` 完成（SC-35，`pt-quiet-ready`）；`cmd submit --expect-reboot` 的串接 reboot（`f9-expect-reboot-chained`）；prpl 命令逾時只送 Ctrl-C、不登出 ash（BC-09，`f9-prpl-timeout-ctrl-c-no-logout`，需 owner 實板驗證） | **是（reboot 與 prpl timeout recovery；需 owner／硬體證據）** |
| F10 登入帳密 | #140 #19 | 帳密解析空→`CREDENTIALS_UNRESOLVED` 終態不送空帳密、補帳密後恢復 | **是（throwaway＋release）** |
| F10 裝置交接（`f10_device_handoff.py`） | Stage 0 待補（`f10-release-drain-receipt`、`f10-release-aborts-inflight-command`，見下節） | release 的 ok 回條只在 handle 關閉後送出（BC-04／SC-04）；在途命令於 release 後 `COMMAND_ABORTED_IN_FLIGHT` 且 TX 不重送（BC-03） | **是（throwaway＋release）** |
| F10 單一 COM 分享（`f10_share.py`） | #414 | 雙 NAT 兩端同畫面、Tera Term 開 `telnet://`、其他 COM 零開啟嘗試、占用者名稱與自動接手、任何時點中斷後都能還原 | 否（只在設定 `share_bench` 後執行；不碰受測 daemon 持有的板子） |
| F11 RX 洪水/傳輸層 | #153 #150 | 洪水下 probe 失敗分類為 `RX_FLOOD`（等排空、排空後自癒回 READY）、`rx_bytes_last_10s`／`last_rx_age_s`／`last_tx_age_s`／`last_error_detail` 觀測面存在且合理（真 usbip stall 需人工操作、排除自動化，heuristic 由 pytest 覆蓋） | **部分（flood case 佔用 COM0 數十秒）** |
| F12 診斷保真 | #154 #148 | `daemon status` 直接帶 `version` 欄位（不靠 `/proc cmdline + importlib.metadata` 繞路）、且與 pinned CLI `--version` 一致——版本欄位悄悄消失時 preflight 的 fallback 會靜默接手掩蓋，僅此 case 斷言快路徑本身；`daemon status` 的 `wal_path` 真實存在且送一筆命令後讀回含 marker 之新增 WAL 紀錄並驗證 CRC 判定活性（非死路徑）、`doctor` 報告含 `wal_dir` 檢查項（#148） | 否 |

**F4／issue 300 判定前提與限制**：`f4-usb-fast-reattach` 只有在專用測試台、持有 bench lease 且測試期間沒有人工介入時，才可把「觀察到自動重試後回到 READY」判為附前提的 PASS；結果 detail 必須帶 `recovery_source: "unverified-exclusive-bench"`。WAL 不記錄人工 `session.attach`、`session.recover`、`device.attach` 等恢復 RPC，因此無法從 WAL 區分自動重試與人工恢復。沒有觀察到自動重試就 READY 時仍不得 PASS；實機 case 維持 BLOCKED-OWNER，直到 owner／硬體實跑完成。

執行順序＝F3→F1→F5→F6→F2→F4→F7→F8→F12→F9→F10→F11（破壞性壓軸；F11 flood 殿後避免殘 log 污染他 family 基線）。

### Stage 0 待補 issue 的 case（`pending_issue`）

Stage 0 行為變更（BC-02、BC-03、BC-04／SC-04、SC-35）的實機 case 已撰寫，但擁有者尚未為它們開立 issue。依 Stage 0 計畫（T21）規定：

- `Case(pending_issue=True)` 且 `issues=()`，待擁有者開立 issue 號後改填 `issues=("#NNN",)` 並把 `pending_issue` 移除。**不得**填假號，**不得**自行開 issue。
- `pending_issue` 與 `issues` 互斥；`register()` 只對 `pending_issue=True` 的 case 接受空 `issues`，其餘 case 仍拒絕空 `issues`（#155）。
- case 中繼資料輸出 `pending_issue` 欄位，報表可辨識待補項目。

| case id | family | 行為 | 實跑入口 | 狀態 |
|---|---|---|---|---|
| `f4-usb-fast-reattach` | F4 | 先以 manager `device.list` 唯一比對 OS COM20 的 `real_path`，再以該裝置唯一對應的 session selector 觀察 `DETACHED`／`ATTACH_FAILED:FileNotFoundError`；斷線及恢復期間保存完整 `(by_id, real_path)` 清單與 session 狀態。只有觀察到自動重試、清單持續相同、沒有取樣空窗且同一 session 回到 READY 並完成 `command.submit` 才能 PASS，結果 detail 帶 `recovery_source: "unverified-exclusive-bench"`；沒有觀察到重試就 READY 不得 PASS。WAL 無法區分人工恢復 RPC 與自動重試，須符合上方專用測試台／bench lease／無人工介入前提 | TestPilot（`allow_destructive: true`，設定 `com0com_control_argv` helper 控制 COM20:COM21，保留 COM22:COM23）；以 `--case` 單獨執行 | BLOCKED-OWNER（需 owner／指定 com0com bench 實跑） |
| `f10-release-drain-receipt` | F10 | `device release` 的 ok 回條只在 handle 關閉後送出（外部 `open(tty)` 成功時間 ≤ 回應時間，否則 FAIL `release_receipt_before_handle_close`） | TestPilot（`allow_destructive: true`）；非 root 執行 | BLOCKED-OWNER（Stage 0 bench） |
| `f10-release-aborts-inflight-command` | F10 | 長命令在途時 release，`COMMAND_ABORTED_IN_FLIGHT`；同 cmd_id 的 TX 重複出現 → FAIL `resend_detected` | 同上 | BLOCKED-OWNER |
| `f5-deferred-dropped-after-reboot` | F5 | agent 命令在途時鍵入的舊按鍵，於 reboot（上下文失效）後不回放；對照組（未 reboot）須回放，否則 SKIP `insufficient_evidence` | tmux＋minicom（`requires: tmux`），`destructive=True` | BLOCKED-OWNER |
| `pt-quiet-ready` | F9 | passthrough（真板 U-Boot／MCU 線）attach 至 READY 全程 WAL 零 TX、READY 不早於靜默 30 秒下限，`cmd submit --completion-regex` 完成（SC-35）；板子最後觀測仍有 RX 時判 SKIP `rx_not_quiet`，WAL 證據缺漏判 SKIP `insufficient_evidence` | throwaway（explicit target 釘定 passthrough profile 綁 COM0，sandbox by-id 只放該線；無動態偵測、無 PROBE）＋prod `device release`／`attach` 收尾，`destructive=True` | BLOCKED-OWNER（bench 實跑；OD-14 對應 issue 待擁有者開立，`issues=()` 於 PR 說明） |

執行順序以 case id 排序（`harness.ordered()`）：`f10-release-*` 落在既有 `f10-creds-*` 之後、`f10-unresolved-*` 之前，屬 F10 family 內的 id 排序結果；破壞性 F10 case 彼此皆以 throwaway＋`device release`／`attach` 收尾。

`f10-release-*`、`f10-creds-fixed-then-ready` 與 `f7-push-stop-midline-clean-restart` 的 sandbox profile 照抄 prod template（`f10-release-*`／`f7` 若 `env_file` 是相對路徑會改寫成絕對路徑，規則同 daemon 載入 profile；`f10-creds-fixed-then-ready` 支援 `user_env`／`username_env`／`login_env`、`pass_env`／`password_env`／`pw_env` 與字面 `username`）。throwaway 的 `creds.env`、WAL 與 `daemon.log` 會有登入內容，因此不論 template 怎麼宣告帳密，workdir 一律放在報告目錄外、只有本人可讀（0700）的暫存目錄，用完即刪，不進報告；啟動失敗時理由亦改記未保留，不指向已刪除的 `daemon.log`。

### 需擁有者實跑的 F7 case（#282）

| case id | family | 行為 | 實跑入口 | 狀態 |
|---|---|---|---|---|
| `f7-push-stop-midline-clean-restart` | F7 | echo-paced push 的半行中止後，DUT 輸入列恰收一組 Ctrl-U＋換行；throwaway daemon 重啟回 READY、self-test 通過，目的檔不存在且 push 暫存檔未增長、沒有額外 chunk | TestPilot（`allow_destructive: true`，以 `--case` 單獨執行）；Linux/WSL 接板 bench；容器假板也能跑（`scripts/docker/run-testpilot.sh --suite regression --case f7-push-stop-midline-clean-restart`） | BLOCKED-OWNER（尚待真板確認 shell 的 Ctrl-U 相容性與線路行收尾時間；PTY／in-process 測試只證明邏輯路徑）。板端停住回顯的做法：DUT 上的 watcher 在暫存檔每長出兩個 chunk 時凍結（SIGSTOP）互動 shell 3 秒，只用 busybox／POSIX sh 的工具；沒落在半行的一輪自動解凍重試（最多 6 輪）。不用 `stty -echo` 單獨關回顯，因為 busybox ash 的行編輯器自己回顯。略過時看 `f7-stop-midline-skip-diagnostics.json`（push 回覆、輪次標記、關回顯後是否仍在回顯、WAL chunk 數） |

### 需擁有者實跑的 F8 case（#257）

| case id | family | 行為 | 實跑入口 | 狀態 |
|---|---|---|---|---|
| `f8-legacy-attached-upgrade` | F8 | 0.3.x daemon 由 systemd --user 監管、attach 實體 UART，且同使用者有真實 `systemd --user` 與 `(sd-pam)` 時，候選 bundle 的 `setup --user` 在 120 s 內成功並帶 `legacy_stop`（不得等滿 330 s 回 `TIMEOUT`／`legacy_stop_pending`）；舊行程樹結束、只剩一個 serialwrapd、新 daemon 為候選版本、原 COM 重新 attach 同一 tty | TestPilot（`allow_destructive: true`，以 `--case` 單獨執行）；前置條件由擁有者備妥：0.3.x pipx 安裝＋`setup --user`、session 已 attach、testbed `legacy_upgrade.bundle` 指向候選 bundle；不符即 SKIP、不改動安裝；case 不還原 0.3.x | BLOCKED-OWNER（接板 Linux／WSL 實跑；issue #257）。Docker `attached-legacy` 情境（PTY 假裝置）是自動化部分，不取代本 case |

### 需擁有者實跑的 F10 分享 case（#414）

以下五支在擁有者備妥測試台之前都是 **BLOCKED-OWNER**；`tests/test_regression_share.py` 只驗判定邏輯，不是實機證據。可在 Linux 驗證的部分見[驗收對照](share-uart.md)。

| case id | 驗收項目 | 需要的能力 | PASS 條件 |
|---|---|---|---|
| `f10-share-two-nat-same-screen` | A2 | `guest_argv`、`nat` | 兩端都不能直接連到對方；受邀端命令的答案同時出現在 `cmd status` 與本機固定 console |
| `f10-share-tera-term-opens-url` | A3 | `tera-term` | 桌面以使用者選配的 Tera Term 5 開啟輸出的 URL，鍵入的命令由板子執行，答案出現在畫面 |
| `f10-share-never-opens-other-com` | A4 | `other_com`、`io-trace` | 追蹤看得到兩個 COM，而分享的行程對另一個 COM 沒有任何開啟嘗試，含失敗的 |
| `f10-share-busy-holder-and-takeover` | A5 | `tera-term`、`other-user` | 占用時不公布連線碼，指出 Tera Term 或說明持有者未知，放開後自動接手。Tera Term 必須被指名，只顯示「持有者未知」是 FAIL `share_holder_unnamed`。請以標準使用者執行 |
| `f10-share-restores-after-any-ending` | A8 | `vm` | 四個啟動階段各以關窗、強制終止、重開 VM 結束，`share stop` 之後 PATH、設定、行程、工作目錄與 COM 都還原 |

執行前：`share_bench.com` 不可由受測 daemon 持有（先 `serialwrap device release`），也不可在 `config.yaml` 的排除清單；`cloudflared.exe` 依[分享說明](share.md)放好。這些案例會使用真公網。

`helper_argv` 是擁有者提供的程式，不經 shell 執行；案例在後面加上動作，讀取 stdout 的一個 JSON 物件，必須含 `"ok":true`。helper 只回報看到的事實，不判斷通過與否。`helper_actions` 列出它提供的類別：

| 類別 | 動作與回覆 |
|---|---|
| `nat` | `reachability` → `host_to_guest`、`guest_to_host`：能不能直接建立連線（布林） |
| `tera-term` | `open-url <url>` 以系統預設程式開啟 → `handler`（實際執行的程式路徑）、`version`；`type <文字>` 鍵入並按 Enter；`screen` → `text`；`open-com <COM>` 直接占用；`close` |
| `other-user` | `open-com <COM>`、`close`：以另一個使用者占用與放開 |
| `io-trace` | `start`；`replug <COM>` 重新插拔；`touch <COM>` 由 helper 自己開一次；`stop` → `opens`：每次開啟嘗試的 `process`、`pid`、`com`、`result`，含失敗的 |
| `vm` | `snapshot` → `user_path`、`config`（檔案與雜湊）、`processes`、`work_root`、`com_openable`；`share-until <COM> <profile> <文字>` 起動分享並等到輸出出現該文字（空字串為行程剛建立）；`close-window`、`kill`、`reboot`（等到可再執行命令）；`share-stop` 執行 `serialwrap share stop --discard-log` → `rc`；`reset` 還原快照 |

Stage 0 實機程序與腳本（非 TestPilot case，手動執行，各檔首段含 `entry`、`revision`、`expected`、`owner`、`evidence_dir`、`rollback`）：

- `realhw/procedures/stage0-release-kill.md`：release 持久化前後 kill（`SERIALWRAP_TEST_KILL_AFTER_SAVE=1` 僅於 release 落盤後、隔離實例生效；`SERIALWRAP_TEST_PAUSE_BEFORE_RELEASE_SAVE=<目錄>` 提供 commit 前的 `arrived` 暫停點）。
- `realhw/procedures/stage0-windows-remote-topologies.md`：Windows remote 三拓樸（BC-05、OD-12 信任範圍）。
- `realhw/procedures/stage0-spike1-win-vcom.md`：Spike 1 Windows 虛擬 COM 資格（需管理員，OD-01／OD-08 退路）。
- `scripts/stage0/spike3_win_wal.py --list`：Spike 3 四個 case（`win-wal-av-rotate`、`win-wal-av-unlink`、`win-wal-av-reader-handle`、`win-wal-f12-progress`）；於 Windows host 以 `py -3.12` 執行，證據 JSON 依 `scripts/stage0/spike3_evidence.schema.json` 驗證（EDR 欄位必填）。非 Windows host 執行只產出 `INSUFFICIENT_EVIDENCE`，不得作為證據。
- `scripts/stage0/drain_timing.py`：Linux 與 Windows 實體 USB-UART 依序量測 release 耗時分佈與 3,000 ms 逾時次數。

### Rust 重構 Slice 2.2（P6，console／lease）#155 評估

本 Phase 修正的行為（human console raw／line 共存、deferred 回放與 BC-02 失效、interactive lease 的 tombstone／soft preempt／
ATTACHED 救援、TCP Telnet console）皆可由 L1（`crates/*/tests/`）與 L1.5 黑箱（`tests/contract_blackbox/slice22/`，PTY
FakeTarget）覆蓋，**不新增 `regression/` case**。需要實機的部分已有既有案例承接：autoboot 倒數中斷與實板 reboot 期間鍵入
不回放由 F5（`f5-deferred-dropped-after-reboot`）、F9 與 realhw `p1_console` 承接；Windows Telnet human frontend
（Tera Term／PuTTY）屬 Stage 0 §15.8.4 交付，程序見 `docs/rust-refactor/procedures/windows-telnet-frontends.md`。

## U-Boot 唯讀護欄（F9 硬約束）

由 `guards.UBootConsole` 在 harness 層強制（單測釘死），case 無法繞過：

- **允許**：中斷 autoboot、白名單唯讀命令（`printenv`、`bdinfo`、`version`、`help`、`echo`）、以 `reset`（預設，完整硬重開）或 `boot` 離開。**脫困與收尾一律優先 `reset`**（operator 裁示 2026-08-01）：`boot` 只從當前 bootloader 狀態續走，做過互動後續走的狀態不保證乾淨。
- **一律拒送（raise）**：`saveenv`、`env save`、`env default`、`setenv`（任何變數）、flash 寫入（`sf`/`nand`/`mmc write`）、`tftpboot`、任何串接（`;`／換行／`&&`／`|`）。
- 每個 F9 case 收尾必經 `guards.ensure_ready`——板子回 READY 才回報 verdict，不得留在 U-Boot prompt。

## 目前已知紅燈／SKIP（2026-07-31 首日三輪實測基準）

以下保留歷史 bench 結果，不是 #166 候選的實機驗收。#166 增加工具 fallback 及
profile 行長預算後，F7 需使用對應版本重新執行；受影響板須先依量測設定
`max_console_line_chars`，不能用舊的「缺 base64」SKIP 證明新 fallback 不可用，
也不能以本地 shell／pytest 結果宣稱真板已轉綠。

| case | 狀態 | 原因 |
|---|---|---|
| `f4-background-result-tail-consistent` | **預期 PASS**（#159 已修，常駐回歸防線；若重現紅燈須經擁有者核准後依 §11.4 登記 XFAIL 哨兵，含 issue、失敗特徵、期限） | #159：background quiet-window 對快速完成命令整段吞輸出且回 `lost: False`；case 曾正確抓到此產品缺陷，**勿改 oracle 遷就**。修復後 case 轉綠並常駐。Stage 0 bench 實跑結果屬 BLOCKED-OWNER（TST-D-6） |
| `f7-binary-roundtrip-md5`／`f7-larger-file-not-truncated` | 逐板嘗試；兩板皆 SKIP `target_tool_missing`（誠實判定） | **#166 根因翻案**：傳輸層無罪（手工 base64 往返 md5 完全一致），**兩塊 bench 板都沒有 `base64`**（PATH 與 busybox applet 皆無；`md5sum`／`openssl` 有）——協定硬依賴 `base64` 才是根因。先前 COM0「工具齊全」是探測 sentinel 誤判（命令本文含 `TOOLS_OK`、回顯即恆真，已改用 `TOOLS_$((6*7))`）。另附帶：prpl console 有 **505 字元單行上限**（超過即靜默截斷、status 仍 done），是 chunk 512 撞 `TRANSFER_ECHO_STALL` 的原因 |
| `f9-spontaneous-reboot-agent-gated` | 常駐防線（#162 已修，預期綠） | 原 #162 紅燈哨兵：連續重開機後延遲 banner 污染後續命令 stdout（quiet 清空判定過早）。#162 修復＝quiet 清空改綁 READY 再確認（`ready_reconfirm_pending`＋reprobe 確認 probe 消耗 askconsole banner），`_wait_quiet_cleared` 已加等 pending 歸 False；本 case 轉為常駐防線，再紅即回歸 |
| `f9-reboot-stale-ready` | 寫成後尚未上板跑過 | #162 延伸（非同步 reboot 的 stale-READY）：單獨 `reboot` 後 prompt 立刻回來但板子 shutdown 很慢（IB8 banner 在 +17～26s），舊 shell 會應答確認 probe 的 nonce。case 於 reboot 後以 1 秒週期送 boot_id 讀取：banner 前須被 `AUTOBOOT_QUIET` 擋下，讀到 reboot 前的 boot_id 即 FAIL（`stale_ready_old_boot_id`），最終 boot_id 改變並回真 READY。|
| （bench 事實）COM1 bcm 板 | — | busybox 映像未編入 `base64` applet——F7 逐板 fallback 的「bcm 實證 #157」客觀上不可行（`target_tool_missing` 為真實板端限制，非探測 bug；`md5sum` 存在）|

#156（recover CTRL_C 路徑不 flush 佇列）已修——根因＝`SessionManager` 無管道通知
`CommandArbiter` flush，新增 `on_command_flush` callback 補上該分支（`session_manager.py`
→ `service.py` → `arbiter.py` `flush_session()`）：`f2-recovery-flushes-queue` 已收緊為嚴格
斷言（10s 有界排空，非原本放寬的 30s）。#158（快速迴圈偶發 PROMPT_TIMEOUT）已修——根因＝
RX 視窗修剪破壞 offset 語意（絕對偏移記帳根治）：`f2-history-bounded-rss` 已收緊為零容忍
（任一輪未 done 即 FAIL），並新增決定性重演 case `f2-rx-window-crossing-prompt`。其餘 issue
修復後可收緊對應 oracle。


## 部署後置檢查（實機環境）

`serialwrap doctor` 的 **`profile_bootloader_prompts`**（advisory）會比對線上 `~/.config/serialwrap/profiles/default.yaml` 與出貨資產 `sw_core/assets/profiles/default.yaml`。**舊部署環境的線上 profile 不會自動跟隨新資產更新**——2026-08-01 實測本 bench 的 `prpl-template` 就缺 `bootloader_prompts`，導致 `BOOTLOADER` 分類、recovery lease 授予、boot-quiet 的 bootloader 守衛整條 no-op（daemon 卡在 bootloader 時給不出任何可行動訊號）。

修法：`serialwrap setup` 重新物化資產，或備份後手動把出貨資產對應 template 的 `bootloader_prompts` 段落補進線上檔，restart daemon 後確認該檢查轉綠。**新部署環境或升級後請一併檢查。**

## 從新修好的 bug 新增 case（SOP）

> CLAUDE.md「回歸 case 政策」：修 bug issue 時必須評估歸屬——pytest 可覆蓋→pytest；需實機才驗得到→本 plugin。PR 描述記錄評估結論。

1. **判定實機-only**：問「pytest／PTY fake target 抓得到嗎？」抓得到就寫 pytest，到此為止。
2. **選 family**：對照上表；同根因歸入既有 family（`cases/fNN_*.py` 內加 case）；新根因類型才開新 family 檔（`fNN_<slug>.py`，family 需先加入 `harness.FAMILY_ORDER`）。
3. **寫 case**：oracle＝「當初的錯誤行為不得再現」。模板：

   ```python
   @_case("fN-short-slug", "一句話標的", issues=("#NNN",))
   def fN_short_slug(ctx):
       r = ctx.sw.run(...)            # pinned CLI；重要觀測 ctx.note() 進 evidence
       if <當初的錯誤行為再現>:
           return CaseResult("FAIL", reason="...（#NNN 回歸）",
                             category="test", reason_code="specific_code")
       return CaseResult("PASS")
   ```

   慣例：FAIL 必帶 `category`＋`reason_code`；能力缺失（板缺工具、無 U-Boot banner）SKIP 非 FAIL；submit 後隔拍再讀 status（line race）；雙板序列化送（foreground busy）；reboot／交接類標 `destructive=True` 並自行還原（`ensure_ready`）。
4. **單測**：`python3 -m pytest -q tests/test_regression_harness.py`（registry 載入、id 唯一自動涵蓋）。
5. **真機跑過**：`testpilot run serialwrap_regression --case <id>` 綠了才進 PR；PR 描述寫「新增回歸 case `<id>`（#NNN）」。
