---
type: change
scope: tests
---

0.5.3 A4 覆蓋率補測、Windows CI 插樁量測基礎設施與 Linux 門檻下調（規則 K1～K7；不改產品碼）：

- **補測與 Linux 門檻下調**：補強 `sw-core` 的 WAL 邊界讀取、`daemon_log`、`event_matcher`、`mailbox` 與 `session_manager` 覆蓋率，並依 CI 實測（run 51724412772）將 `scripts/rust/coverage_v053/data/thresholds.json` 的 Linux 淨未覆蓋門檻由 `973/1532/2875/366/2694` 全面下調至 `937/1529/2852/354/2513`（`sw-proto`/`sw-pal`/`sw-cli`/`sw-daemon`/`sw-core`）。
- **工作區專用插樁與 Windows 4 批分片**：`scripts/rust/coverage_v053/runner.py` 改以 `RUSTC_WORKSPACE_WRAPPER` 原生包裝程式（旗標自 `rustflags()` 單一事實來源產生）對工作區五個 crate 維持 `opt-level=0` 插樁，並對非 K1 分母的外部相依啟用 `opt-level=3`；抽出 `build_invocation` 與 `binary_env` 驗證接線、於建置前驗證 `--shard`、以 run 51724412772 校正分批權重並將 `v053_convergence` 逾時移回預設 900 秒，且 `merge-shards` 嚴格比對各批 `target`/`toolchain`/`rustflags` 與全部 binary 涵蓋完整度。
- **Windows 測試前置與跨平台測試修正**：新增 `scripts/rust/gate_prereqs_windows.py` 並重用 `scripts/rust/mkbundle_windows.py` 的 `build_stage_manifest` 產出與 Linux 對齊的 Stage 2 Windows dev bundle；修正 `mgmt_graceful_stop`、`daemon_process`、`daemon_log`、`file_transfer_rpc`、`i363_quiet_starvation`、`io_worker`、`bc16_window` 與 `lease_selftest` 在 Windows 與插樁建置下的路徑、UTF-8 語系比對與決定性等待。
- **裁決 1（T9）與裁決 3**：`console_echo_latency::console_input_flood_keeps_control_latency` 一般建置維持 20 ms p99 門檻不變，僅於量測工具設定 `SW_COVERAGE_INSTRUMENTED=1` 時改判可計數產品不變量（全數回應、零逾時、滿載背壓上限與控制優先權）並照印延遲數字，另附回歸測試驗證未設變數時門檻設 0 必紅；`handoff_cli.rs` 的 Windows 排程查詢重試依 2026-12-25 裁決 3 收緊為僅限純逾時無輸出（`rc=-1 stderr=TIMEOUT`）、最多 3 次並印出原因。
- **文件與待收斂項**：更新 `.github/workflows/coverage.yml` 註解與 `docs/rust-coverage-v053.md` 為現行做法；`union` 基準登記、移除 `--allow-missing windows` 與加回 `pull_request` 觸發留待 `sw-daemon::framing` Windows 停止路徑產品問題修復並取得兩平台 `run_ok=true` 後收斂。
- **審查收尾（a4 最後一段）**：`runner.py` 的顯式 `--shard ''`（含只有空白）一律報錯、不再視為未指定；`console_echo_latency` 洪流負對照改在同一個已 READY、已進入洪流迴圈的測試台丟棄按鍵並要求取樣為零，`console_keystroke_echo_p99_under_10ms` 比照 T9 只在 `SW_COVERAGE_INSTRUMENTED=1` 時改判「穿插的控制要求未被卡住」並印出實測毫秒（一般 CI 的 10 ms 門檻不變）；Windows 寫入「送一次→等待→交回」抽成可注入接點（`sw-pal::rpc_transport::write_once_then_hand_back`），以替身明確證明因可寫或逾時而返回時只送一次；`handoff_cli` 探測測試改用專屬閘門目錄並於分類前釘住實際結果（真逾時、讀管線失敗且退出碼 0），後代行程持有 stderr 直到測試端明確釋放；`session_manager` 的 post-login attach 還原 `timeout_s: 2.0` 與 5 秒期限原組合。
- `console_echo_latency` 審查收尾（第 2 輪）：洪流負對照新增「已入列、未送抵 UART」情境（假裝置 `FakeDevice::drop_tx_byte` 於 `Accept` 寫入丟棄指定 byte，入列計數非零而送達取樣為零，量測模式判紅）；按鍵測試於插樁模式改以假 UART 寫入同步點扣住一個在途按鍵寫入，在放行前送 `GetState` 並要求回 `READY`（事件證明與在途寫入重疊），另立一般與插樁模式都跑的 `console_control_not_blocked_by_inflight_keystroke_write` 及控制路徑卡住時必報失敗的負對照；一般 CI 的 10 ms／20 ms 門檻不變。
