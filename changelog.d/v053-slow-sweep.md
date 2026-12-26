---
type: change
scope: tests
---

0.5.3 整包放慢掃描（`SERIALWRAP_TEST_SETTLE_DELAY_MS`）的後續處理：只改測試與 `test-fakes` 下的測試替身，正式產物不變。

- **登記機制**：`sw_pal::fakes::settle::not_applicable_under_injection(&[來源…], 理由)`。本來就在量延遲或吞吐的測試（按鍵回顯 p99、輸入洪流、get_state 回應時限、洪流類、競態視窗）明列被量測路徑上的注入來源與理由，注入落在其中且非零時印一行略過訊息並 `return`；沒有注入或注入其他來源時完整執行。不使用 `#[ignore]`、不維護全域清單、門檻數字一律不改。
- **等待改為進展式**：`HubHarness::settle` 改以假時鐘靜止追蹤器判定並自最後一次進展起算安全網；新增 `wait_pending_at_least`、`wait_len_drained`、`recv_while_progress`、`wait_lanes_drained`、`ManagerRig::try_session`。`human_tx_ledger_drains_after_1000_keys`、`stop_during_multi_candidate_probe`、`attach_timeout_rollback_*`、`wp510r_i21／i23`、`bc20_*`、`issue312_*` 等改等明確事件或進展，斷言不變。
- 逐支分類、成因、修正前後結果與查出的產品面觀察見 `docs/rust-refactor/reviews/v053-test-settle.md` 第五、六節。
