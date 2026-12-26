# reliability-testpilot-plugin Specification

## Purpose
定義 reliability 引擎與 TestPilot plugin 的整合、設定來源、執行策略及結果報告，讓不同前端沿用相同的案例與判定。

## Requirements
### Requirement: plugin 註冊與 dev-only 安裝
plugin SHALL 以 `reliability/pyproject.toml` 為獨立發行單位（dist 名 `serialwrap-reliability`），宣告 `requires-python=">=3.11"`、`dependencies=["testpilot-core>=1.0,<2.0"]` 與 entry point `[project.entry-points."testpilot.plugins"] serialwrap_reliability = "serialwrap_reliability.plugin:Plugin"`，`api_version` SHALL 為 `"2.0"`。

#### Scenario: testpilot 發現 plugin
- **WHEN** 於 testpilot 1.0 venv 安裝 `-e <repo>/reliability` 後執行 `testpilot list-plugins`
- **THEN** 零警告列出 `serialwrap_reliability`；`testpilot list-cases serialwrap_reliability` 列出全部 case（含 tier/destructive metadata）

### Requirement: plugin 發行與安裝限制
此 dist MUST NOT 進 release wheel、MUST NOT 上傳任何 index；唯一支援的安裝方式為 editable install（`uv pip install --python ~/.local/share/testpilot/.venv/bin/python -e <repo>/reliability`）。主 `pyproject.toml` 與 release wheel MUST 零改動。

#### Scenario: release wheel 不受影響
- **WHEN** 以主 pyproject 建 wheel
- **THEN** wheel 內容與本 change 之前相同（不含 realhw 與 serialwrap_reliability）

### Requirement: editable 環境載入 realhw
plugin SHALL 於 editable 環境下以 repo 相對位置（`__file__` 上溯至 repo root 後插入 `sys.path`）import `realhw`，MUST NOT 要求 realhw 被打包。

#### Scenario: editable 環境匯入 realhw
- **WHEN** plugin 於 editable 環境下 import `realhw`
- **THEN** 以 repo 相對位置（`__file__` 上溯至 repo root 後插入 `sys.path`）載入，MUST NOT 要求 realhw 被打包

### Requirement: 生命週期映射（Thin Adapter）

plugin SHALL 將 testpilot SDK 2.0 生命週期映射到 realhw 引擎：`prepare_run()` 驗證 testbed（缺 `serialwrap_reliability` 區段時於碰觸 daemon 前整場拒跑）並執行 realhw preflight 當 gate（任一 suite-refuse 缺項 → 放開 benchlock 並拋出終止整場，仿 PreflightGate），同時依預設破壞性門檻與事先可判定能力缺項排除不執行案例（缺能力者列為「環境不支援：<能力>」、預設未解鎖破壞性列為「未執行：破壞性未解鎖」）；

#### Scenario: 破壞性 case 選擇期排除
- **WHEN** 未帶 `--case` 直接 `testpilot run serialwrap_reliability`
- **THEN** destructive case 不進執行佇列、逐支列於報告的「未執行：破壞性未解鎖」；`--case p1-rst-daemon` 顯式點名時才執行

#### Scenario: 事先可判定缺能力排除與執行中略過
- **WHEN** preflight 偵測缺少 `docker` 或 `second_board` 等能力
- **THEN** 宣告對應 `requires` 的 case 於 `prepare_run()` 排除並列為「環境不支援：<能力>」，exit code 只反映實際執行的案例（全部被排除時 exit code 非 0）；執行中才發現的 SKIP 維持 `FailEnv` 與非 0 exit code

### Requirement: 生命週期映射的案例探索

plugin SHALL 將 testpilot SDK 2.0 生命週期映射到 realhw 引擎：`discover_cases()` 自 realhw REGISTRY 產出全部 case dicts（tier/destructive/requires 進 metadata；預設破壞性排除與顯式 `--case` 納管在 `prepare_run()` 進行）；

#### Scenario: 探索產出全部案例與 metadata

- **WHEN** 呼叫 `discover_cases()`
- **THEN** 自 realhw REGISTRY 產出全部 case dicts，tier/destructive/requires 進 metadata；預設破壞性排除與顯式 `--case` 納管在 `prepare_run()` 進行

### Requirement: 生命週期映射的案例執行

plugin SHALL 將 testpilot SDK 2.0 生命週期映射到 realhw 引擎：`execute_step()` black-box 呼叫 realhw `case.run(ctx)` 並顯式宣告 `outcome="completed"`（realhw 刻意製造的逾時不得轉成 `OutcomeUnknown`）；

#### Scenario: 刻意逾時仍回報執行完成

- **WHEN** `execute_step()` black-box 呼叫 realhw `case.run(ctx)`，且 realhw 刻意製造逾時
- **THEN** 顯式宣告 `outcome="completed"`，不得轉成 `OutcomeUnknown`

### Requirement: 生命週期映射的結果分類

plugin SHALL 將 testpilot SDK 2.0 生命週期映射到 realhw 引擎：`evaluate()` 依 CaseResult verdict 回傳布林並於 FAIL/SKIP 時透過 `testpilot.api.fail()` 回報結果類型（`FailTest`/`FailEnv`/`FailConfig`/`Inconclusive`，無 category 者明確指定 `Inconclusive`）與 `reason_code`（`evidence` 與額外 `metadata` 留在 plugin 報告，不寫入 `agent_trace`）；

#### Scenario: 分類抄寫落桶
- **WHEN** 某 case 回 `CaseResult("FAIL", category="environment", reason_code="docker_unavailable")`
- **THEN** `evaluate()` 呼叫 `fail(case, "FailEnv", ..., reason_code="docker_unavailable")` 回 False，core 產 `diagnostic_status=="FailEnv"`，trace 含 `reason_code`

### Requirement: 生命週期映射的例外清掃

plugin SHALL 將 testpilot SDK 2.0 生命週期映射到 realhw 引擎：`teardown()` 自行處理例外（找不到 `tmux` 略過清掃、`recover_boards()` 失敗設 `_broken_by` 讓後續相依 case 執行期 SKIP，不中斷整場）。

#### Scenario: 清掃例外不中斷整場

- **WHEN** `teardown()` 找不到 `tmux` 或 `recover_boards()` 失敗
- **THEN** 找不到 `tmux` 略過清掃；`recover_boards()` 失敗設 `_broken_by` 讓後續相依 case 執行期 SKIP，不中斷整場

### Requirement: 案例動作由 realhw drivers 執行

plugin MUST NOT 以 testpilot transport 執行 case 動作（tmux/usbipd/systemd/CLI 皆由 realhw drivers 自理）。

#### Scenario: 案例動作不經 testpilot transport

- **WHEN** 執行 case 的 tmux/usbipd/systemd/CLI 動作
- **THEN** 由 realhw drivers 自理，不以 testpilot transport 執行

### Requirement: 核心邏輯與 PluginBase glue 分離

核心邏輯 SHALL 位於不 import testpilot 的模組（`core.py`），`plugin.py` 僅做 PluginBase glue。

#### Scenario: 核心模組不匯入 testpilot

- **WHEN** 載入核心邏輯模組 `core.py`
- **THEN** 不 import testpilot，`plugin.py` 僅做 PluginBase glue

### Requirement: 組態來源與雙來源等價
plugin SHALL 自 testpilot `testbed.yaml` 讀 bench 事實（boards 的 com/serial/busid/platform/profile、`usbipd_exe`、Windows 端 serialwrap.exe 路徑、timeouts、longrun 參數）並合成 realhw cfg dict；realhw SHALL 提供單一 loader 介面使 config.json（standalone）與 testbed.yaml（plugin）兩來源對同一 bench 事實產出等價 cfg。

#### Scenario: 雙來源等價
- **WHEN** 同一組 bench 事實分別寫入 config.json 與 testbed.yaml
- **THEN** 兩條路合成的 cfg dict 相等（單測斷言）

### Requirement: 執行策略與 longrun checkpoint 模型
plugin SHALL 宣告 `execution_policy` 為 `{mode: "sequential", max_concurrency: 1}`；`agent-config.yaml` SHALL 顯式設 `retry.max_attempts: 1`（core 預設 2，缺省即真機重跑）。

#### Scenario: 長跑不被 retry 重跑
- **WHEN** longrun case 收尾判 FAIL
- **THEN** 不觸發第二次 attempt（max_attempts=1），diagnostic_status 依收尾分類

### Requirement: remediation 僅作 failure_snapshot 擷取通道
remediation SHALL 設 `enabled: true` **僅作 failure_snapshot 擷取通道**（core 於 disabled 時不寫 snapshot，所有 FAIL 會退化 Inconclusive），並鎖死實際修復動作：`max_attempts: 1` 使 on_retry 永不 dispatch；plugin MUST NOT 覆寫 remediation decision hooks（預設回 None——decision 恆 None 為**唯一真正生效的阻擋點**；實地考證：core 對空 `allowed_actions` 集合為 falsy、白名單檢查被短路不攔截，故 MUST NOT 依賴空白名單當防線）；`hooks.enabled_hooks` MUST 含 `on_failure`（漏列同樣導致 snapshot 不落地）。

#### Scenario: remediation 擷取 failure_snapshot
- **WHEN** 設定 remediation
- **THEN** 設 `enabled: true` 僅作 failure_snapshot 擷取通道，`max_attempts: 1` 使 on_retry 永不 dispatch，`hooks.enabled_hooks` 含 `on_failure`

### Requirement: longrun checkpoint 與收尾判決
longrun SHALL 為單一 case、於 `discover_cases()` 依 duration/interval 合成 N 個 checkpoint step，step 判準 always-pass（不讓 core 中斷長跑），最終判決集中於收尾（讀 longrun-analysis：daemon 死亡→`test/daemon_died`、RSS 超閾→`test/rss_leak`、快照斷流→`environment/snapshot_gap`、乾淨→Pass）；長跑進度監控來源為 realhw 增量寫出的 `snapshots.ndjson`（testpilot agent_trace 於 case 結束才落盤）。

#### Scenario: longrun checkpoint 與判決
- **WHEN** 在 `discover_cases()` 建立 longrun case
- **THEN** 依 duration/interval 合成 N 個 checkpoint step，step 判準 always-pass，最終判決集中於收尾

### Requirement: 報表與報告身分
plugin SHALL 覆寫 `create_runner()` 與 `create_reporter()`（不實作 SDK 2.0 已移除的 `report_formats()`／`capture_dut_firmware_version()`），報表重用 realhw 產出（report.md/report.json，長跑另含 longrun-analysis.md），報告不再含 `meta.fw_ver`。報告身分 SHALL 以 deployed serialwrap 版本為準（preflight 自 `serialwrap --version`／daemon status 取得並烙進 run meta）。報告總結 SHALL 分開列「通過、失敗、環境不支援、破壞性未解鎖、執行中略過」五類，五類加總必須等於案例總數，否則中止並令整場失敗。

#### Scenario: 報告身分烙印
- **WHEN** 任一 run 完成
- **THEN** run meta 含 deployed serialwrap 版本、repo HEAD sha 與五類總結（不含 `fw_ver`）；報表內容以 deployed 版本與受測 daemon 識別

#### Scenario: 五類加總不符即失敗
- **WHEN** 五類加總不等於本次應處理的案例總數
- **THEN** runner 以 `summary_count_mismatch` 中止執行（exit code 非 0、報告標示 `overall=FAIL` 與 `run_status=aborted`）；於非中斷狀態（或重複／超額）呼叫 reporter 時則直接拋出 `SummaryCountMismatchError`

### Requirement: 雙前端一致性
同一部署上，standalone `python3 -m realhw` 與 plugin 對同一批非破壞性 case 的逐案 verdict SHALL 一致；不一致 SHALL 先歸因（adapter 缺陷 vs 真機偶發）並重跑確認，無法歸因者視為 adapter 缺陷。

#### Scenario: 一致性驗收
- **WHEN** 於同一部署先後以兩前端各跑 P0＋P1 非破壞性
- **THEN** 逐案 verdict 相同；差異需附歸因紀錄

