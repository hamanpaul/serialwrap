> 審查者：gpt-6.2-astra（pi API，擁有者 2026-12-25 指定）

（pi API 額度用完，本次實際由 codex 訂閱的 gpt-6.2-astra 執行）

## A 前輪 finding 核對

無。

## B 新發現

1. **YT3／YT4：持有者掃描的範圍與新鮮度維持。** 每次 `health.status` 都重新列舉 daemon、取得本次請求的 tty 身分，再逐一比對每個 daemon 的 fd。空 tty 集合仍會檢查 fd 目錄能否讀取。`same_tty`、逐裝置取最大 PID、目錄權限錯誤優先於其他讀取錯誤，均與 Python 基線相符。安裝驗證、開埠前檢查與 fsync 路徑沒有變更。下方有一項擋放行問題，影響的是既有回歸測試對錯誤優先序的保護。[health.rs:46](crates/sw-daemon/src/health.rs:46) · [posix.rs:675](crates/sw-pal/src/proc_scan/posix.rs:675) · [Python 基線](sw_core/multi_open.py:135)
2. **YT2：`daemon status` 的固定輸入比對通過，`doctor` 完整安裝輸出仍待驗。** 我重新讀取 20 組保存的 stdout、stderr。每組以兩版 CLI 查詢同一個 daemon、指定同一份 manifest，兩個輸出串流均逐位元組相同。這驗到 CLI 序列化；兩版 daemon 各自啟動時，指紋、路徑與啟動時間本來就不同。`doctor` 本輪未改，但正式安裝量測台在執行它之前已因 `KeyError: 'runtime'` 中止，因此不能簽認完整安裝的 `doctor` 輸出相同。[比對程式](/tmp/sw.hz5k3E/primary.py:20) · [最終位元組紀錄](/tmp/sw.hz5k3E/final-bytes.log) · [起點失敗紀錄](/tmp/sw.hz5k3E/profile.log:3)
3. **效能：兩項提速有原始證據，AB／BA 比較公平。** 兩側各 10 次，每次使用獨立 namespace、8 個 PTY 與 1 個拋棄式 daemon。由原始樣本重算，`health.status` 中位數為 **2.804 → 1.268 ms**，CLI `daemon status` 為 **4.372 → 2.655 ms**。由 server trace 重算，單次健康 RPC 的 `statx` 為 **618 → 90**，總 syscall 為 **711 → 151**。CLI 自身兩側均為 103 次。量測候選 `9ce5235a0` 與最終 `e0fec48ec` 的 CLI、daemon 分別有相同 SHA-256，strip 後相對起點各減少 328、248 bytes。這些數字支持隔離情境的改善；`doctor`、`setup` 重跑、`daemon start` 三項仍缺正式量測。[原始樣本](/tmp/sw.hz5k3E/primary-samples.json) · [交錯順序](/tmp/sw.hz5k3E/primary.py:40) · [起點 trace](/tmp/sw.hz5k3E/health3.trace.90) · [候選 trace](/tmp/sw.hz5k3E/health-cand.trace.89)

**V053-e0fec48-1 [High]** `crates/sw-daemon/src/health.rs:30` — `5717d4a6f` 把 `status_rank` 改成僅在 `#[cfg(test)]` 編譯。L1 鎖定的 `holder_scan_status_maps_to_contract_strings_and_priority` 仍對這份函式做優先序斷言，正式批次入口卻使用 PAL 內另一份排序。具體反例是兩個 tty 依序回 `Permission`、`Unknown`，契約要求最後仍為 `permission`。若 PAL 的排序誤讓 `Unknown` 蓋掉 `Permission`，批次入口會回 `unknown`，鎖定節點的優先序斷言仍全綠。候選目前排序正確，但本輪已讓這項既有判準失去偵測能力。**修法**是保留鎖定節點與字串斷言，將優先序斷言接到正式批次入口，用可控制逐路徑結果的輸入驗證正反順序及同順位情況，並刪除僅供測試的 `status_rank` 副本。[測試專用函式](crates/sw-daemon/src/health.rs:30) · [正式合併邏輯](crates/sw-pal/src/proc_scan/mod.rs:514) · [既有斷言](crates/sw-daemon/src/health.rs:177) · [L1 登記](tests/acceptance/l1_required.lock.json:5841)

**定向實跑。** 下表 `light-slot` 的完整路徑為 `~/b-log/rust-refactor/exec/v053/bin/light-slot`，`CARGO_TARGET_DIR` 為 `~/.cache/serialwrap-cargo/solrev-v053-v053-startup-target`。各命令依序執行。本輪沒有新增或修改 Python 測試檔，另實跑了新增 fragment 對應的既有測試。

| 實際命令 | 最後一行 |
|---|---|
| `light-slot cargo test --locked -p sw-pal --features test-fakes --lib c8_batch_checks_each_fd_once_and_keeps_per_path_results` | `test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 174 filtered out; finished in 0.00s` |
| `light-slot cargo test --locked -p sw-daemon --features test-fakes --test c1_console_scan_rpc c8_health_status_scans_daemon_fds_once_per_request -- --exact` | `test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 4 filtered out; finished in 0.65s` |
| `light-slot cargo test --locked -p sw-pal --features test-fakes --test proc_scan posix_multi_open_holders_among_matches_per_tty_rescan -- --exact` | `test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 29 filtered out; finished in 0.00s` |
| `light-slot cargo test --locked -p sw-daemon --features test-fakes --test dispatch health_status_foreign_holders_holder_unknown_object -- --exact` | `test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 254 filtered out; finished in 0.02s` |
| `light-slot cargo test --locked -p sw-daemon --features test-fakes --lib health::tests::holder_scan_status_maps_to_contract_strings_and_priority -- --exact` | `test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 37 filtered out; finished in 0.00s` |
| `PYTHONDONTWRITEBYTECODE=1 light-slot python3 -m pytest -q -p no:cacheprovider tests/test_changelog_fragments.py` | `1 passed in 0.19s` |

已逐筆核對 `0d14e8202..e0fec48ec` 全部五筆提交，無 merge commit。審查工作樹維持乾淨。**指定模型簽核未取得**：本輪 pi 紀錄顯示 `gpt-6.2-astra` 無剩餘額度，另實際呼叫 `claude-fable-5-2` 也因額度不足回 HTTP 400。以上為本次 Codex 唯讀核對與實跑結果。

## 既有碼待辦（不計入結論）

- Stage 3 正式 bundle 已退役 Python runtime，`mgmt_main` 的驗證器仍要求 `components.daemon.runtime`，`doctor` 判準也仍要求 Python／PyYAML 版本。起點即失敗，三項管理命令維持 `BLOCKED-OWNER`。[bundle 判準](scripts/rust/bench_v053/verify.py:158) · [doctor 判準](scripts/rust/bench_v053/verify.py:215)
- 起點紀錄可見 `issue312_parallel_attach_uses_actor_accepted_password_profile` 對 `COM0` 收到 `SESSION_NOT_FOUND`，該次為 43 passed、1 failed。[起點失敗斷言](/tmp/sw.hz5k3E/origin-issue312-8.log:83)

## 對裁決的異議（不計入結論）

無。

結論：需修正