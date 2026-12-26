---
type: change
scope: tests
---

0.5.3 整包放慢掃描（`SERIALWRAP_TEST_SETTLE_DELAY_MS`）的後續處理：只改測試與 `test-fakes` 下的測試替身，正式產物不變。

- **登記機制**：`sw_pal::fakes::settle::not_applicable_under_injection(&[來源…], 理由)` 與 `has_injection(&[來源…])`。本來就在量延遲或吞吐的測試（按鍵回顯 p99、輸入洪流控制延遲、get_state 回應時限、reader hub 背壓）明列被量測路徑上的注入來源與理由，注入落在其中且非零時印一行略過訊息並 `return`；沒有注入或注入其他來源時完整執行。不使用 `#[ignore]`、不維護全域清單、門檻數字一律不改。
- **等待與交握修正**：`HubHarness::settle` 改以假時鐘靜止追蹤器判定並自最後一次進展起算安全網；新增 `wait_pending_at_least`、`wait_len_drained`、`recv_while_progress`、`wait_lanes_drained`、`ManagerRig::try_session`。`human_tx_ledger_drains_after_1000_keys` 由測試替身記錄最後一筆 `HumanTxCompleted` 與帳本歸零的時間，保留不可重設的 2 秒門檻；`console_echo_sample_rejects_local_echo` 於同一次取樣觀察本地回顯並確認無 UART TX 後拒絕；`stop_during_multi_candidate_probe` 先同步檢查 `!flash_critical` 再等非同步 `flash_mode` 收斂。`console_hub` 兩支測試與 `drain_release_e2e` 兩支筆數優先權閘門移除略過並保留原門檻；`selftest_probe_drain_race_golden` 以交握覆蓋提交前／提交後 drain 雙路徑，另經 daemon framing 核對提交前拒絕的 golden 錯誤碼。其餘 `attach_timeout_rollback_*`、`wp510r_i21／i23`、`bc20_*`、`issue312_*` 等改等明確事件或進展，斷言不變。
- 逐支分類、成因、修正前後結果與查出的產品面觀察見 `docs/rust-refactor/reviews/v053-test-settle.md` 第五、六節。
