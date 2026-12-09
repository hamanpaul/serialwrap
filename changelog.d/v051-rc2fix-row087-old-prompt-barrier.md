---
type: docs
scope: rust-tests
---
`crates/sw-core/tests/command_exec.rs` 的測試台順序競態修正（純測試，不改產品碼）：推入 RX 後只等 `wait_for_reader_bytes_for_test`（位元組計數），該函式在 reader「已累計位元組、尚未寫 WAL 並追加進 RX 視窗」時就返回；若測試前提是「這段 RX 必須在下一個邊界（命令 TX、human write 返回、重接）之前已進視窗」，reader 被排程延後時這段 RX 就落在邊界之後，被算進命令輸出。

受影響節點與症狀：`bc22_daily_row_087`（`i294_r17_profile_switch_rejects_old_regex_prompt_for_both_timeouts`，nodeid 與同名測試共用同一函式）推入舊 profile prompt 後提交命令，`command.get.stdout` 變成 `root@t:/# R17_HUMAN`（0.5.1 rc.2 共用證據 a1 一次；12-04 h2i 4x3、12-06 r2f2 加壓、12-07 x0-4x 各出現同型紀錄一次）。同檔同型用法依情況表 081／082／083／089 逐一核對，前提都是「RX 先於下一個邊界」（081.01～06：old／new epoch prompt 已結案後才提交命令；082：suffix 先於 agent TX；083.01／089：prompt 在 human write 返回前已追加），一併改成等「位元組計數與視窗結尾都到位」：`i1_r16_reconnect_after_old_human`（081）、`i294_r16_epoch_human_counter_domain_matrix` 的基準 prompt、`i294_r16_unsettled_human_remains_pending_after_reconnect` 的新 epoch prompt、`i294_r17_human_prompt_must_follow_tx_boundary` 的 BEL／ANSI 尾綴（082）、`i294_r18_prompt_received_before_human_os_write_return_is_before_boundary`（083）與 `i294_r19_prime_pending` 的 `PromptBeforeWriteReturn`（089）。

修法：改用既有的 `wait_reader_published`（產品狀態，不是實時延遲），並在 087 取基準前斷言沒有在途 raw 發布（`raw_publication_pending_for_test() == 0`，既有測試 API）。斷言、預期值、情況表不變，不新增、改名或移除任何 nodeid，不加實時 sleep。

驗證（單份循序、PATH 去掉 /mnt/）：以 reader before-WAL 掛鉤把發布延後 150 ms 的強制交錯，修正前 `bc22_daily_row_087`、`bc22_daily_row_081` 各 0/20 通過（20/20 紅）、修正後各 20/20 通過；綁兩核加 3 個忙迴圈時 `--exact bc22_daily_row_087` 修正前 296/300 通過（4 次紅，訊息與 gate 相同）、修正後 300/300。081 的 helper（`i1_r16_reconnect_after_old_human`）與 082、083、089 在強制延遲下修正前也不紅（150 ms 與 1 s 皆然），無法由強制延遲區分，其修正依情況表的前提判定，非由延遲重現驗證；修正後各 100 次一般與 100 次加壓皆通過。
