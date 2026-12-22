> 審查者：codex gpt-6-astra（擁有者 2026-11-08 指定；12-11 起 Opus 實作項目固定由 astra 審查）

## A 前輪 finding 核對

無。

## B 新發現

**NO FINDINGS。**

審查範圍為 `82c86dd4..cb3eb805`；已逐一核對 `8c02e9ad`、`ecd8dc91`、`cdc34e3c`、`cb3eb805`，沒有 merge commit。

### 審查清單逐點結果

1. **規則 E：通過。**

   | 回報路徑 | 同世代 | 舊世代 |
   |---|---|---|
   | human raw：結果不明／已確認，含一般字元、終止符、Ctrl-C | 保留既有處理 | 不改 human 行、半行、最後 human TX |
   | interactive_send：CR／LF／Ctrl-U／Ctrl-C | 保留既有清行與候選處理 | 不清半行、不登記 Ctrl-C 邊界 |
   | agent 命令換行 | 確認送出後清半行 | 不清新世代半行 |
   | BC-22 歷史 | 保留既有更新 | 保留登記時紀錄，不改寫成新世代現況 |

   E1～E6 已實跑。另自行構造兩次世代切換、每次切換後插入新 human 輸入、最後釋放舊回報的反例，通過。同一 op 分段跨重連由 E2 實測：後續分段遭 Fence 拒絕，最後回報不改新狀態。

   換埠反例使用 `/fake/tty-A → /fake/tty-B`，涵蓋結果不明、已確認及 submit 未返回三格，均通過。正式路徑先收完舊 writer，才允許新連線；依據為 [finish_async](crates/sw-core/src/uart_bridge.rs:7666) 與 `SessionCore::worker_stopped`／`device_attached`。

2. **送出世代擷取：通過。**

   human raw 與命令回報直接帶 `job.permit.epoch`；lease 在送出前存入 `LeaseTxSubmit.writer_epoch`，沒有從回報時的 `human_tx_epoch` 推得。[正式接線](crates/sw-core/src/tx_writer.rs:1878)

   共用判斷使用 `<`。正式流程的世代單調遞增、先接管再送出，因此可排除舊回報；測試台的「writer 較新」情況不能視為正式路徑反例。

3. **同世代、BC-22、鎖序：通過。**

   同世代分支保留原處理；沒有修改完成分類器、stdout 裁切或 prompt evidence。新增判斷在既有 gate 鎖內完成，沒有引入反向取鎖。`observe_tx_submit` 的整段提交仍受 Fence 保護；正式接管先更新 Fence，之後才 `activate_epoch`。

4. **指定測試：全部完成。**

   環境：指定的 `CARGO_TARGET_DIR`，`CARGO_BUILD_JOBS=6`、`CARGO_INCREMENTAL=0`；各 binary 依序執行，未跑完整 pytest、workspace、docker 或 bundle。

   實際命令如下，`<binary>` 分別代入表內各名稱：

   ```bash
   heavy-slot serialwrap-v052 nice -n 10 cargo test --locked -p sw-core --features test-fakes --lib uart_bridge
   heavy-slot serialwrap-v052 nice -n 10 cargo test --locked -p sw-core --features test-fakes --test <binary>
   heavy-slot serialwrap-v052 nice -n 10 cargo test --locked -p sw-daemon --all-features --test <binary>
   ```

   各測試最後結果行摘要如下，省略耗時、measured 與 filtered 欄位：

   | crate／選取項目 | 最後結果 |
   |---|---|
   | sw-core `--lib uart_bridge` | `ok. 38 passed; 0 failed; 0 ignored` |
   | `i264_half_line` | `ok. 42 passed; 0 failed; 0 ignored` |
   | `i364_gate` | `ok. 34 passed; 0 failed; 0 ignored` |
   | `i364_pending` | `ok. 15 passed; 0 failed; 0 ignored` |
   | `i363_364_guards` | `ok. 6 passed; 0 failed; 0 ignored` |
   | `command_exec` | `ok. 564 passed; 0 failed; 0 ignored` |
   | `session_core` | `ok. 90 passed; 0 failed; 0 ignored` |
   | `session_core_console` | `ok. 37 passed; 0 failed; 0 ignored` |
   | `lease_selftest` | `ok. 34 passed; 0 failed; 0 ignored` |
   | `file_transfer_session` | `ok. 23 passed; 0 failed; 0 ignored` |
   | `transport_health_i267` | `ok. 18 passed; 0 failed; 0 ignored` |
   | sw-daemon `i264_half_line_rpc` | `ok. 1 passed; 0 failed; 0 ignored` |
   | `i364_gate_rpc` | `ok. 2 passed; 0 failed; 0 ignored` |
   | `i364_pending_rpc` | `ok. 1 passed; 0 failed; 0 ignored` |
   | `rpc_console` | `ok. 55 passed; 0 failed; 0 ignored` |
   | `tcp_console_lease` | `ok. 4 passed; 0 failed; 0 ignored` |
   | `dispatch` | `ok. 242 passed; 0 failed; 1 ignored` |
   | `bc16_window` | `ok. 13 passed; 0 failed; 0 ignored` |

   自行構造的反例以 stdin 提供 Rust 測試來源，未寫入原始檔；編譯產物位於指定 target。執行命令：

   ```bash
   heavy-slot serialwrap-v052 nice -n 10 ~/.cache/serialwrap-cargo/solrev-v052-264-half-line-gate-target/review_epoch review_ --test-threads=1
   ```

   最後一行：

   ```text
   test result: ok. 2 passed; 0 failed; 0 ignored; 0 measured; 42 filtered out; finished in 0.24s
   ```

   換埠反例初次因自建假裝置缺少 READY nonce 回應而失敗；補齊記憶體測試台後通過，未修改產品碼。本輪沒有新增或修改 Python 測試檔。

5. **不得修改清單：通過。**

   diff 僅四個申報檔案；禁止修改的 contracts、鎖檔、Python 產品碼、golden、VERSION 與守門測試均無變更。既有測試期望未削弱。審查結束工作樹乾淨，未修改來源檔、未 commit、未 push。

## 既有碼待辦（不計入結論）

無。

## 對裁決的異議（不計入結論）

無。

結論：可放行