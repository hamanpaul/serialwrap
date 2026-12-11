---
type: feat
scope: stage3
---

交付 Stage 3 T5B 子 PR 5B-2：contract-blackbox suite adapter（`tools/stage3/suites/contract_blackbox.py`）與 L1 黑箱測試的 CLI 觀測產生端（`stage3-cli-observations.v1`）。

adapter 每案以凍結 `cases.yaml` 的 `source_ref` 啟動一個 pytest session（`-q -p no:cacheprovider --junitxml`，不套 L1 selector、`cwd` 為 repo 根），子程序 env 另帶 `SW_STAGE3_RUN_CONTEXT`、`SW_RESOURCE_REPORT`、`SW_STAGE3_CLI_LOG` 與 `PYTHONDONTWRITEBYTECODE=1`，`inst.env` 本身不變。判定依保存的 `source/l1-results.json`，不依 rc：結果只接受 passed／failed，skipped 記 `required case skipped`，其餘、缺列、未完成、收集到本案以外或被 deselect 的 nodeid 皆判 INFRA；rc 只做一致性檢查。參數化案例以基底 nodeid 執行，變體依收集順序歸同一案（任一可核對 failed → FAIL，skipped 等 → INFRA，全部 passed → PASS），`case_results` 逐變體列出。每案寫出 `<report>/<case>/contract-blackbox/1/` 的五個來源檔與 `runner-observation.json`（`invariants: []`、`case_map` 指向凍結的案例表）；零 CLI 呼叫的案寫出 0 位元組觀測檔，由 T7B 判斷。

身分分兩種視圖：envelope 的 `artifacts` 依 T7B 契約由 release manifest 複本對應；`identity["runs"]` 取自報告 `deployed_content` 起訖量測，供 `verify_run_identity` 核對實際執行的 release。release manifest 只讀一次，SHA 與凍結值不符時整側 INFRA、不啟動 pytest。不支援的平台、`extra_args` 中 `--verbose`／`-v` 以外的 token、`m.tools` 未凍結選定案 pytest session 執行期載入或執行的任一 repo 內測試碼時（`tests/contract_blackbox`、`tools/stage3`、`tools/uart_stdio_bridge` 三棵樹，以及 `tests/conftest.py`、`tests/ab_env.py`、`tests/liveguard.py`、`tests/resource_report_plugin.py`、`tests/resource_report.py`、`tests/windows_home_snapshot.py`、`realhw/deployed_content.py`、`scripts/rust/event_latency_measure.py`、`scripts/rust/p7_ab_report.py`、`scripts/rust/probe_daemon_version.py`；內容偏離由 T3 `verify_frozen` 重驗），在任何呼叫前整側 INFRA。`run_side` 依 bridge → contract-blackbox 的固定順序共用同一個期限，狀態依可核對 FAIL ＞ INFRA ＞ PASS 合併，rc 沿用 5B-1 的彙總規則，各 adapter 各掃一次殘留 daemon；`endpoints.json` 的 `ephemeral.endpoints` 擴及 contract-blackbox 的 CLI 觀測。新 notes 只記例外型別與受控字串。

CLI 觀測寫入端 `tests/contract_blackbox/cli_observations.py`：呼叫開始時取號、完成後依號延後寫出（`call_index` 恆等於行號減 1）；逾時列 `rc:null, stdout:null, timeout:true`，其他例外只記型別名，行程結束仍未完成的呼叫記 `error:"incomplete"`；第一次取號即註冊 `atexit` flush，flush 之後才到的完成事件丟棄。`bb_harness.run_cli`、slice21 `Slice21Daemon.sw`、`bb_p7.cli_json`、`bb_l15.run_cli` 新增 keyword-only `observe`（預設 True），三個輪詢 helper 內部傳 False；凍結契約測試迴圈內的三處呼叫明示 `observe=True`，清單見 `tests/fixtures/cli_observe_loop_sites.json`；經包裝函式、lambda 或巢狀函式的呼叫也一律明示（次數取決於時序的輪詢為 False，固定次數為 True），`P7Rig.cli`、`P7Rig.wal_records`、`SwEnv.cli` 與測試內 `_row` 等包裝新增 keyword-only `observe` 往下傳，清單見 `tests/fixtures/cli_observe_indirect_sites.json`，凍結契約測試只加 `observe` 參數、nodeid 不變。未設 `SW_STAGE3_CLI_LOG` 時行為不變。

`tests/resource_report_plugin.py`：設了 `SW_STAGE3_RUN_CONTEXT` 就驗證（不論有沒有 `SW_RESOURCE_REPORT`），通過時報告多一個選填的 `stage3_context`（`l1_results.schema.json` 同步加入，嚴格度比照 `l15_manifest.schema.json`），不合法則結束碼 2、不寫報告；`SW_STAGE3_CLI_LOG` 已存在時結束碼 2；sessionfinish flush 觀測寫入端，零呼叫時建立 0 位元組檔，寫入失敗使結束碼非 0。raw failure、phase、封存清單仍屬 T14B。

SPEC-GAP：根 conftest 與 live guard 載入的產品碼（`sw_core`）、黑箱 harness 參照的 `serialwrap.py`／`serialwrapd.py`，以及 s24 更新案自 checkout 建置 bundle 的 `scripts/rust/mkbundle.sh` 等建置腳本不在凍結集合內；contract-blackbox 不產生 invariant 證據，`safety_violations` 恆為空，不代表已做安全檢查；只觀測 CLI，以 env 指定、不在 argv 的 socket 不會進入 `ephemeral.endpoints`。N1a（宣告根）、N1b（正規化擴充）、N2（A 側配對包身分）、N3（A 側 NOT_APPLICABLE 與 verdict-only 清單）不在本 PR。
