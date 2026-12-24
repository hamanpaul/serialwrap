> 審查者：codex gpt-6-astra（擁有者 2026-11-08 指定；12-11 起 Opus 實作項目固定由 astra 審查）

> **更正：codex 額度用完，本次實際審查者為 claude-fable-5-2**（2026-12-24 編排者依額度調派）

## A 前輪 finding 核對

無（本輪沒有前輪報告）。

## B 新發現

### 審查清單逐點結果

| 點 | 結果 |
|---|---|
| 0 登記 | 不列 finding。待登記 152 個節點列在「既有碼待辦」。本輪沒有動 `crates/`、`contracts/`、`tests/acceptance/`。 |
| 1 C4 假重開 | 通過。我自造 38 組輸入，全部符合預期：只有真的新 `boot_id` 或 uptime 變小才成立，其餘一律 `FAIL/reboot_unproven`。 |
| 2 是否更容易通過 | 沒有發現。逐支比對後只有變嚴或等價；放寬的只有 C1 advisory、C5 的 FAIL→SKIP、endpoint 時不查 sudo，三者都依裁決。 |
| 3 C6 endpoint | 沒有發現違反。設了 `endpoint` 的 reliability 路徑不碰 sudo、systemctl 與預設 socket。 |
| 4 C3 帳密 | 有一項缺口，見 V053-5b177e9-1。例外訊息與 `ctx.note` 只含路徑，不含帳密內容。 |
| 5 實跑 | 全部通過，見下。 |

第 1 點的假重開輸入包含：
- 前一次 nonce 的回應、標記重複或不完整、標記內夾舊回應、命令回顯。
- 標記外或行內殘留的舊 boot log UUID。
- `boot_id` 讀取失敗加上很小的 uptime（不會退到 uptime 判定）。
- 前後 kind 不同、uptime 相等或變大。
- session 一直 `RECOVERING`、quiet 未解除、`ready_reconfirm_failed`。

第 2 點另確認：`runtime_skip` 重寫後與修改前等價；`tests/test_regression_brcm_reboot.py` 只改假 client 的回應格式，斷言沒變。

第 3 點的讀碼範圍：CLI 一律帶 `--endpoint`、重啟走 `EndpointDaemon`、三處 minicom 走 `minicom_command`（`SERIALWRAP_AUTO_START_DAEMON=0`）、Windows CLI 停用、`_tools_missing` 不呼叫 sudo。

### 實跑命令與最後一行

全部在 HEAD `5b177e9d`，經 `light-slot` 逐檔跑，同時只有一個 pytest，PATH 已去掉 `/mnt/*`。結束時 `git status --short` 為 0 行。

驗收第 2 項，命令為 `light-slot python3 -m pytest -q -p no:cacheprovider <檔>`，43 檔全部 rc=0：

| 檔案 | 最後一行 |
|---|---|
| `test_v053_reboot_proof.py` | `60 passed` |
| `test_v053_testpilot_cases.py` | `26 passed` |
| `test_v053_testpilot_subject.py` | `66 passed` |
| `test_regression_brcm_reboot.py` | `4 passed` |
| `test_realhw_*`（10 檔） | 12、25、7、17、9、17、5、7、25、8 passed |
| `test_regression_*`（其餘 7 檔） | 25、28、18、5、7、4、10 passed |
| `test_reliability_*`（5 檔） | 37、2、4、2、9 passed |
| `test_resource_markers.py` | `9 passed in 157.75s` |
| `test_acceptance_cases.py` | `43 passed` |
| `test_stage0_hw_cases.py` | `15 passed` |
| `test_longrun_gate.py` | `72 passed in 71.09s` |
| `test_docker_upgrade.py`（`-k "realhw or regression or reliability"`） | `3 passed, 161 deselected` |
| `test_stage3_suites_l23.py` | `114 passed in 130.43s` |
| `test_stage3_l23_producers.py` | `39 passed` |
| `test_stage3_bench_guard.py` | `49 passed` |
| `test_stage3_pr_e_inventory.py` | `23 passed` |
| `test_stage3_contracts.py` | `164 passed in 53.84s` |
| `test_stage3_consumes.py` | `6 passed` |
| `test_stage3_daemon_identity.py` | `29 passed` |
| `test_stage3_suites.py` | `164 passed in 264.33s` |
| `test_stage3_suites_producers.py` | `12 passed` |
| `test_p1oc_docs.py` | `6 passed` |
| `test_packaging_entrypoints.py` | `6 passed` |
| `test_minicom_router.py` | `10 passed, 2 subtests passed` |

- 本輪改動的 6 個測試檔全部實跑。`fakes_rebootboard.py` 與 `fakes_usbipd.py` 不是測試檔，由 `test_v053_reboot_proof`、`test_v053_testpilot_cases`、`test_realhw_cases`、`test_realhw_drivers`、`test_stage3_suites_l23` 涵蓋。
- `regression/tests` 只有 `cwd_restore_check.py`，不是 pytest 測試；reliability 沒有自己的 tests 目錄。

驗收第 3 項：
- `python3 -m tools.contracts check` → `"findings":[],"ok":true`，rc=0。
- `python3 -m policy_check --repo .` → 25 pass、0 fail、2 warn（R-19、R-22），rc=0。
- `python3 tests/acceptance/regen_lock.py --check` → `OK：L1 必要集合鎖結構正確`，rc=0。

紅燈證據：
- 在 `git archive c867412d` 的副本（測試已加、產品碼未修）跑三個新檔，結果是 `51 failed, 9 passed`、`19 failed, 7 passed`、`61 failed, 5 passed`。
- 合計 131 紅／152 格，與實作者回報的各規則紅格數總和相符。
- `c867412d..5b177e9d` 之間測試檔只有兩處差異：假 client 的回應加上標記、假 docker 的比對樣式不寫死家目錄。兩處都沒有削弱斷言。

沒有實跑的部分：
- 容器、實機、Windows 原生都沒有跑。
- `tools/docker/remote_tunnel_test.sh` 只做 `bash -n`（rc=0）與讀碼，C7 的容器路徑沒有執行。
- cargo 沒有跑，因為本輪沒有 Rust 變更。

### Finding

**V053-5b177e9-1 [Medium]** `regression/serialwrap_regression/cases/f10_device_handoff.py:135-136`（使用處 280-285）— `_declares_credentials` 只認 `env_file`、`user_env`、`pass_env`、`console_unlock_env`，漏掉 daemon 接受的別名鍵。

- **別名來源**：`sw_core/config.py:182-183` 與 `crates/sw-proto/src/config_types.rs:517-527` 都接受 `username_env`、`login_env`、`password_env`、`pw_env`。
- **失敗情境**：prod template 寫 `username_env: BOARD_USER`、`password_env: BOARD_PASS`，沒有 `env_file`，帳密由執行 TestPilot 的 shell 環境提供。
- **預期**：依 `docs/regression-plugin.md:147` 與本輪 C3 測試（比對字串包含帳號），throwaway 的 WAL 不留在報告目錄。
- **實際**：`_declares_credentials(...)` 回 `False`（已實測），workdir 留在 `<報告>/<case>/ta/`。
- **為何會登入**：sandbox profile 照抄別名鍵（`f10_login_creds.py:122-125`），throwaway 繼承整個 `os.environ`（`guards.py:129`），所以照樣登入。
- **洩漏範圍**：帳號以一般 TX 送出並記入 WAL（`sw_core/login_fsm.py:220`），會留在 `ta/wal/raw.wal.ndjson` 與 `raw.mirror.log`。密碼本身不進 WAL TX（`send_secret` 以 `log=False` 送出，Rust 另有回顯遮罩），所以洩漏的是帳號，不是密碼。
- **影響案例**：`f10-release-drain-receipt`、`f10-release-aborts-inflight-command`、`f7-push-stop-midline-clean-restart`。
- **性質**：這是 C3 修正的缺口，不是相對 `d8bb1bb2` 的退步；修改前所有情況都留在報告目錄。
- **修法**：這三支一律使用私有暫存 workdir，不再依鍵名判斷；或至少把四個別名鍵加入判斷。兩種都要補一格「以別名鍵宣告、帳密來自環境變數」的測試，目前沒有這樣的測試。

**V053-5b177e9-2 [Low]** `reliability/serialwrap_reliability/plugin.py:24, 62-68` — reliability 與 regression 共用 `SW_STAGE3_TESTBED`，但兩者 schema 不同。
- 操作者把它指到 regression 格式的檔時，reliability 的 `endpoint`、`boards` 被無聲忽略。
- 接著會先對預設 daemon 做唯讀的 `session list` 與 `doctor`，再以 `KeyError('usbipd_exe')` 中斷；不會走到 sudo。
- Stage 3 的 L2 adapter 只以這個變數執行 `testpilot run serialwrap_regression`，本 repo 內沒有把它交給 reliability plugin 的呼叫路徑，所以只有指錯檔才會發生。
- 修法：缺 `serialwrap_reliability` 區段時明確拒跑，或改用獨立的變數名稱。

**V053-5b177e9-3 [Low]** `realhw/harness.py:215` — 案例同時缺其他能力與 `second_board` 時，理由寫「需要兩塊板」，`reason_code` 卻取第一個缺的能力（例如 `cap_missing:human_frontend`），兩者不一致。修法：`reason_code` 與理由取同一個能力。

**V053-5b177e9-4 [Low]** `regression/serialwrap_regression/cases/f10_device_handoff.py:286-288` — 私有 workdir 用完即刪，`throwaway_start_failed` 的理由仍指向已刪除的 `daemon.log` 路徑；FAIL 時也沒有 WAL 證據可查。修法：理由改寫「log 因含登入內容未保留」，或保留不含登入內容的摘要。

**V053-5b177e9-5 [Low]** `regression/serialwrap_regression/cases/f09_boot_uboot.py`（`f9_reboot_stale_ready`）— 重開前基準只讀一次，且改為整行比對加標記。console 雜訊剛好夾在標記行時會假 FAIL；只會更嚴，不會假 PASS。修法：基準讀取失敗時重試一次。

**V053-5b177e9-6 [Low]** `tests/acceptance/cases.yaml` 的 `source_ref` 行號 — 本輪改動讓指向 realhw／regression 檔的 48 筆中有 42 筆指到內容已變的行。行號漂移原本就存在，也沒有測試驗證。修法：整合時一併更新，或改成以函式名稱定位。

## 既有碼待辦（不計入結論）

- 待登記節點 152 個：`tests/test_v053_reboot_proof.py` 60、`tests/test_v053_testpilot_cases.py` 26、`tests/test_v053_testpilot_subject.py` 66。
- `f10-creds-fixed-then-ready` 的 throwaway 目錄仍留在報告目錄（實作者自報，C3 只點名交接兩支）。
- rm-live 的容器端仍用映像內建的 serialwrap。
- `openspec/specs/realhw-stability-suite/spec.md` 寫 remote 7 支，實際 8 支。
- `regression/serialwrap_regression/core.py:169` 在設了 endpoint 時仍建立 `Systemd()` 物件；regression 案例沒有使用它。
- C5 的 verdict 仍是 SKIP，靠理由與 `reason_code` 區分「環境不支援」。
- 候選 daemon 能否在容器基底（glibc ≥ 2.39）啟動，沒有實跑證據。

## 對裁決的異議（不計入結論）

C7 要求 rm-topo 五支的 daemon 必須是 Rust，但 `contracts/stage3_case_disposition.yaml:619-623` 把 Linux 的這五支列為 `FULL`（A、B 兩側都跑）。A 側是 Python 基線，現在一律判 `FAIL/candidate_unusable`；`S3-L3-P0P1-REMOTE-LINUX` 出口重跑時 A 側會紅。實作是照裁決做的，衝突在裁決與處置表之間，需要裁決 A 側的處置（例如 C7 只適用 B 側，或處置表改為只跑 B 側）。

結論：需修正
