---
type: fix
scope: tests
---
BC-22 啟用靜置（測試以 override 注入公式值；0.5.1 產品不啟用）時的 Service／RPC 測試同步修正（rc2fix-1，issue 294）：`bc22_rpc_middle_candidate_meta_matches_rx_wal_range` 在 4 份並行的高負載下偶發失敗（`Armed { at_ns: 55555554 }` ≠ `Deferred`）。

根因在測試、產品行為正確：reader 對同一筆 raw RX 會兩度推進 line 活動世代——讀到時（anchor＝讀到時刻）與發布進視窗時（anchor＝發布時刻，產品依規則以發布時刻重新武裝靜置）。等待者在第一次推進就會發出 `Armed`，此時回覆尚未發布；測試取到該 `Armed` 就把它當成發布點、立刻把時鐘推到 Q−1，reader 在這之後才發布，等到的就成了第二個 `Armed`。

修法只等明確事件、不放寬斷言、不改產品與預期值：`crates/sw-daemon/tests/support/service_rig.rs` 新增 `rx_baseline`／`wait_reply_published`（reader 已計數收齊並把文字追加進視窗，與 sw-core 測試台 `inject_rx_reader_processed` 同一種屏障）；`bc22_line_quiet_rpc.rs` 的 `arm_with_reply`／`arm_drifted_candidate` 與 `bc22_rpc_middle_candidate_meta_matches_rx_wal_range` 先等整段回覆發布才取 `Armed` 並推進時鐘；`file_transfer_rpc.rs` 的 `bc22_rpc_file_transfer_does_not_wait_for_q_under_product_quiet` 對照段有同一缺口，一併修正。`crates/sw-core/tests/command_exec.rs` 的產品 Q 節點逐一核對，回覆皆經 `inject_rx_reader_processed` 或刻意以 hook 暫停發布，無同類缺口。不新增、改名或移除任何 nodeid。
