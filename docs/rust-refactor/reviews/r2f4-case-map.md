# BC-16 r2f4：遮罩窗口情況表列 → 測試

本表依 design-r2f4d.md 第 2.1、2.3、5 節與 orch-decisions.md 的定案整理。C01～C21 與各子情境各一列；每一列寫明事件順序、精確預期、完整 nodeid 與證據。

符號：

- S＝測試用的 secret：純函式與 CoreHarness 的列是 `abc`，ServiceRig 的列是 `r2f4-password`。M(x)＝把 x 的非 CR/LF bytes 逐 byte 換成等長星號。P＝`root@t:/# `。A＝`Access granted`。
- E(x)＝外部出口收到的精確 bytes；R(x)＝內部 RxWindow 的內容。六個外部出口依序是 WAL 解碼後的 RX payload、WAL mirror、EventEngine 的 `match_recorded.matched_text`、human console、agent log、`command.result_tail`。
- EventEngine 記的是規則命中片段，不是原始 chunk：遮罩規則命中精確為 13 個星號，明文規則命中精確為 `NEXT-PLAIN`。agent log 與 `command.result_tail` 依既有的 `clean_text` 把 CRLF 正規化成 LF。mirror 依 WAL 順序串接 RX 與 TX 的 payload。
- 狀態四元組＝`(input_open, writes_in_flight, rx_newlines_pending, prompt_seen)`；Closed＝`(false,0,0,false)`。D＝讀空結算門檻。
- END＝收尾標記 `\r\nR2F4-END\r\n`。ServiceRig 的每個樣本在窗口關閉後送出這一行明文；六個出口都拿「樣本起點到收尾標記」的完整增量做精確序列比較，所以重複、缺漏、順序對調都會讓比較失敗。
- 讀空不得新增 WAL、RX event、console 或 capture 的內容。

ServiceRig 各列的順序都由 barrier 固定：窗口由正式的 Password prompt 與 human console 密碼行建立，不覆寫窗口狀態；reader 先在「門檻前的一次有效讀空之後」停住，停住期間不會再取得讀空結果，資料在這段期間排入 fake UART。ServiceRig 的假時鐘可能被其他等待者推進，所以只用「密碼行前後兩次時鐘讀數」夾住門檻，斷言排入時必在門檻前、放行時必在門檻後，不驗 D−1ns 這種精確邊界（那由 CoreHarness 的列負責）。

### 可測不變式

1. 窗口有效時，外部六出口收到的非 CR/LF bytes 一律換成等長星號。
2. CR/LF 保持原位元組與順序；同 chunk、跨 chunk 的 CRLF 依既有規則只結算一行。
3. 非空 Data(n>0) 不因 deadline 到期而解除窗口。
4. 五秒門檻只允許在同窗口的有效讀空上結算，且比較條件為 mono_now >= D。
5. InputOpen 或 write in-flight 時，時間與讀空均不得結算窗口。
6. Woken、EOF、read error、stop 均不算一般有效讀空。
7. 主 reader 與零期限 drain 呼叫同一 idle 結算判準。
8. 既有 RX 行尾、prompt-seen 完成與 bridge epoch cleanup 語意保持不變。
9. 沒有有效結束邊界的持續資料不設時間或位元組強制放行上限。
10. 六出口共用外部遮罩 bytes；RxWindow 的 prompt 例外不外溢。
11. writer 設 deadline 與 reader 比 deadline 都只使用注入 Clock::mono_ns()。
12. 舊 read 的空結果不能結算新窗口或新 deadline 版本。
13. idle settlement 不製造 RX/WAL/capture、不重播 bytes；未決 prompt candidate 只以遮罩補入 RxWindow。
14. 手動遮罩不保存 secret；延長窗口不讓保護狀態隨 RX 長度增長。

### 情況表

證據欄的寫法：「紅燈（變異）」是對產品變異的紅燈，列出會讓該列節點變紅的變異編號（變異定義、diff 與 log 見 mutation.md；M01～M14 為 i3c 第四輪在既有測試檔上的實測，M06e、M06f 為 i3d 在新增 C19f／C19g 後的實測）；「綠燈 log」是最終測試檔在最終產品上的綠燈，其記錄的測試檔 sha256 與最終提交相同。修前產品上的歷史紅燈另列在表尾，只供追溯。

| 列 | 前置狀態與事件順序 | 精確預期、結束事件與出口 | 完整 nodeid | 紅燈（變異） | 綠燈 log |
|---|---|---|---|---|---|
| C01 | Closed；正式 reader 收到 `A\r\nP`。 | 沒有窗口可結束；E=R=`A\r\nP`，WAL 一筆、payload 相同；狀態維持 Closed。 | cargo:sw-core::bc16_window::r2f4_bc16_closed_window_bytes_are_plain | M02a | final-core-bc16.log |
| C02 | InputOpen（寫出在途、尚未確認行尾、沒有門檻）；FakeClock 先推進 60s；正式 reader 依序取得 Data(0)、TimedOut，再收到 S。 | 時間與兩種讀空都不結束輸入保護：狀態全程 (true,1,0,false)、讀空不產生 RX；E=R=`***`，WAL 一筆。純函式另確認 deadline=None、pending=0。 | cargo:sw-core::bc16_window::r2f4_bc16_open_input_idle_does_not_release；cargo:sw-core::sw_core::uart_bridge::issue311_window_tests::r2f4_bc16_input_open_and_unconfirmed_write_ignore_idle_expiry | M01、M10a、M10d | final-core-bc16.log、final-unit.log |
| C02b | 前一行已確認行尾（待遮一行、門檻 D 已過 60s），下一筆 secret 的寫出仍在途（InputOpen）；主 reader 取得 TimedOut，零期限 drain 取得 Data(0)，再收到 S。 | 寫出在途時，門檻已過的讀空（主 reader 與 drain）都不結算：狀態全程 (true,1,1,false)、RX bytes=0、WAL 無 RX；之後 E=R=`***`。 | cargo:sw-core::bc16_window::r2f4_bc16_open_input_with_expired_deadline_ignores_idle | M01、M05a、M09a、M10a、M10d | final-core-bc16.log |
| C03a | AwaitBoundary；D 前收到 `S\r`。 | E=R=`***\r`、WAL 一筆；CR 原值保留；既有行尾規則結束窗口（狀態 Closed、純函式 deadline=None）。 | cargo:sw-core::bc16_window::r2f4_bc16_reader_newline_ends_window_before_deadline；cargo:sw-core::sw_core::uart_bridge::issue311_window_tests::r2f4_bc16_newline_and_crlf_boundaries | M01、M02a、M02b、M08a、M10a、M10d | final-core-bc16.log、final-unit.log |
| C03b | AwaitBoundary；D 前收到 `S\n`。 | E=R=`***\n`、WAL 一筆；LF 原值保留；窗口結束。 | cargo:sw-core::bc16_window::r2f4_bc16_reader_newline_ends_window_before_deadline；cargo:sw-core::sw_core::uart_bridge::issue311_window_tests::r2f4_bc16_newline_and_crlf_boundaries | M01、M02a、M02b、M08a、M10a、M10d | final-core-bc16.log、final-unit.log |
| C03c | AwaitBoundary；同一次 read 收到 `S\r\nP`。 | E=R=`***\r\nP`、WAL 一筆；CRLF 只消耗一行，P 明文。 | cargo:sw-core::bc16_window::r2f4_bc16_reader_newline_ends_window_before_deadline；cargo:sw-core::sw_core::uart_bridge::issue311_window_tests::r2f4_bc16_newline_and_crlf_boundaries | M01、M02a、M02b、M08a、M10a、M10d | final-core-bc16.log、final-unit.log |
| C03d | AwaitBoundary；先收到 `S\r`，下一次 read 收到 `\nP`。 | 逐段 E=`***\r`、`\nP`；R 合併為 `***\r\nP`；WAL 兩筆與 E 相同；`\r` 之後即 Closed。 | cargo:sw-core::bc16_window::r2f4_bc16_reader_newline_ends_window_before_deadline；cargo:sw-core::sw_core::uart_bridge::issue311_window_tests::r2f4_bc16_newline_and_crlf_boundaries | M01、M02a、M02b、M08a、M10a、M10d | final-core-bc16.log、final-unit.log |
| C03e | AwaitBoundary、待遮兩行；三次 read 依序收到 `abc\r`、`\nfirst\r`、`\nsecond\r\n`（兩個 CRLF 都跨 read）。 | 逐段 E=`***\r`、`\n*****\r`、`\nsecond\r\n`；各段之後的狀態為 AwaitBoundary(1)、Closed、Closed。跨 read 的 LF 沒有多消耗一行，否則 first 會是明文。 | cargo:sw-core::bc16_window::r2f4_bc16_reader_newline_ends_window_before_deadline | M01、M02a、M02b、M08a、M10a、M10d | final-core-bc16.log |
| C04a | AwaitBoundary；FakeClock=D−1ns；主 reader 取得 TimedOut，再收到 S。 | D 前的讀空不結束窗口：狀態 (false,0,1,false)、RX bytes=0；之後 E=R=`***`、WAL 一筆、狀態不變。 | cargo:sw-core::bc16_window::r2f4_bc16_reader_timeout_before_deadline_keeps_window | M01、M04b、M10a、M10d、M11a | final-core-bc16.log |
| C04b | AwaitBoundary；mono=D−1ns；wall clock 前跳 100 年、mono 不變；主 reader 取得 TimedOut，再收到 S。 | wall 前跳不影響門檻：狀態 (false,0,1,false)、RX bytes=0；E=R=`***`、WAL 一筆。 | cargo:sw-core::bc16_window::r2f4_bc16_wall_forward_jump_before_deadline_keeps_mask | M01、M04b、M10a、M10d、M11a | final-core-bc16.log |
| C04c | AwaitBoundary；mono=D−1ns；wall clock 倒退 100 年、mono 不變；主 reader 取得 TimedOut，再收到 S。 | wall 倒退不影響門檻：狀態 (false,0,1,false)、RX bytes=0；E=R=`***`、WAL 一筆。 | cargo:sw-core::bc16_window::r2f4_bc16_wall_backward_jump_before_deadline_keeps_mask | M01、M04b、M10a、M10d | final-core-bc16.log |
| C05a | AwaitBoundary；FakeClock=D；主 reader 取得 TimedOut，之後收到 `A\r\nP`。 | D 的有效讀空結束窗口（Closed）；讀空不產生 RX：RX bytes=0、WAL 無 RX、R 為空、沒有 RX event；之後 E=R=`A\r\nP`、WAL 一筆。 | cargo:sw-core::bc16_window::r2f4_bc16_reader_deadline_timeout_releases_following_data | M02a、M04a、M13b | final-core-bc16.log |
| C05b | AwaitBoundary；FakeClock=D+1ns；主 reader 取得 Data(0)，之後收到 `A\r\nP`。 | Data(0) 結束窗口（Closed）且 RX bytes 增量為 0、WAL 無 RX；reader 進入既有的 200ms idle sleep；之後 E=R=`A\r\nP`、RX bytes=4。 | cargo:sw-core::bc16_window::r2f4_bc16_reader_data_zero_releases_without_rx | M02a、M13b | final-core-bc16.log |
| C05c | AwaitBoundary；mono=D；wall clock 前跳 100 年、mono 不變；主 reader 取得 TimedOut，再收到 A。 | mono 已到 D，有效讀空結束窗口（Closed）、WAL 無 RX、RX bytes=0；之後 E=R=`A`。 | cargo:sw-core::bc16_window::r2f4_bc16_wall_forward_jump_at_deadline_allows_idle_settlement | M04a、M13b | final-core-bc16.log |
| C05d | AwaitBoundary；mono=D；wall clock 倒退 100 年、mono 不變；主 reader 取得 TimedOut，再收到 A。 | mono 已到 D，有效讀空結束窗口（Closed）、WAL 無 RX、RX bytes=0；之後 E=R=`A`。 | cargo:sw-core::bc16_window::r2f4_bc16_wall_backward_jump_at_deadline_allows_idle_settlement | M04a、M11a、M13b | final-core-bc16.log |
| C05e | InputOpen；3 秒後以正式的行尾完成函式確認行尾（門檻由此刻起算）；主 reader 在行尾確認後 5s−1ns 取得 TimedOut，再過 1ns 取得第二次 TimedOut，之後收到 A。 | 門檻＝行尾確認時刻＋5 秒（不含開窗到確認之間的 3 秒）：5s−1ns 的讀空後狀態 (false,0,1,false)；剛好 5s 的讀空後 Closed；RX bytes=0、WAL 無 RX；之後 E=R=`A`。 | cargo:sw-core::bc16_window::r2f4_bc16_finished_line_sets_five_second_idle_threshold | M04a、M04b、M04c、M04d、M11a、M13b | final-core-bc16.log |
| C05f | ServiceRig；mono 從 1000s 起、wall 領先 100 年；正式 raw 密碼行建立窗口後 wall 倒退到落後 100 年；reader 在門檻前的讀空之後停住，mono 推進 6s，放行，reader 取得下一次讀空；之後收到 `Access granted\r\n` 與收尾標記。 | 門檻前的讀空後狀態 (false,0,1,false)；mono 過門檻後的讀空結束窗口（Closed）。WAL、mirror、console 精確為 `Access granted\r\n`+END；EventEngine 精確為 [`R2F4-END`]；agent log 精確為 `Access granted\n\nR2F4-END\n`。讀空結算沒有在任何出口留下內容。 | cargo:sw-daemon::bc16_window::r2f4_bc16_wall_ahead_then_behind_does_not_move_formal_writer_threshold | M02a、M04b、M04d、M07b、M11a、M11b | final-daemon-bc16.log |
| C05g | 同 C05f，但 wall 先落後 100 年，行尾確認後前跳到領先 100 年。 | 同 C05f。 | cargo:sw-daemon::bc16_window::r2f4_bc16_wall_behind_then_ahead_does_not_move_formal_writer_threshold | M02a、M04b、M04d、M07b、M11a、M11b | final-daemon-bc16.log |
| C06a | AwaitBoundary（D=now+5s）；正式 reader 進入 read 後停在 read 入口的 gate；D 前把 `S\r\nP` 排入輸入佇列（佇列長度 1、reader 未讀）；FakeClock 推到 D+6s，窗口狀態不變；放行 gate。 | 停住期間沒有任何讀空結果；排隊的資料以 E=R=`***\r\nP` 發布、WAL 一筆；CRLF 結束窗口（Closed）、P 明文。 | cargo:sw-core::bc16_window::r2f4_bc16_buffered_echo_after_deadline_is_masked | M01、M02a、M03、M08a、M10a、M10d | final-core-bc16.log |
| C06b | ServiceRig；正式 raw 密碼行建立窗口；reader 在門檻前的一次讀空之後停住；提交背景命令，回覆 `S\r\nNEXT-PLAIN\r\nP` 整段排在 fake UART（門檻前、reader 未讀），命令的 TX 列已寫入 mirror；假時鐘推進 6s 越過門檻；放行 reader；命令完成並離開前景後送收尾標記。接著以相同順序送非同步 RX `S\r\nNEXT-PLAIN\r\n`。 | 命令樣本：WAL、console 精確為 `M(S)\r\nNEXT-PLAIN\r\nP`+END；mirror 精確為 `r2f4-bg\n`+同上；EventEngine 精確為 [M(S), `NEXT-PLAIN`, `R2F4-END`]；command.result_tail 精確為 `M(S)\nNEXT-PLAIN\nP\nR2F4-END\n`；agent log 精確為 `\nR2F4-END\n`（命令期間的 RX 歸 capture）。非同步樣本：WAL、mirror、console 精確為 `M(S)\r\nNEXT-PLAIN\r\n`+END；EventEngine 同上三筆；agent log 精確為 `M(S)\nNEXT-PLAIN\n\nR2F4-END\n`；已結案的 result_tail 不變。每個出口各自做重複、缺漏、對調與插入明文的自檢。 | cargo:sw-daemon::bc16_window::r2f4_bc16_six_exit_buffered_echo_after_deadline_is_masked | M01、M02a、M03、M04b、M07b、M08a、M10a、M10b、M10c、M10d | final-daemon-bc16.log |
| C06c | ServiceRig；raw owner 已 detach，由 line-buffer console 送出正式密碼行建立窗口；reader 在門檻前的讀空之後停住；`S\r\nNEXT-PLAIN\r\n` 排入 fake UART（門檻前）；推進 6s；放行；送收尾標記。 | WAL、mirror、console 精確為 `M(S)\r\nNEXT-PLAIN\r\n`+END；EventEngine 精確為 [M(S), `NEXT-PLAIN`, `R2F4-END`]；agent log 精確為空（line-buffer 密碼行是前景 human 命令，前景期間的 RX 不進 agent log）；human 輸入沒有 command id，result_tail 不適用。 | cargo:sw-daemon::bc16_window::r2f4_bc16_six_exit_line_buffered_echo_queued_before_deadline_stays_masked | M01、M02a、M03、M04b、M07b、M08a、M10a、M10b、M10c | final-daemon-bc16.log |
| C07 | AwaitBoundary（D=now+5s）；read 在 D 前返回 Data(S)，reader 停在遮罩前的 barrier；FakeClock 推進 6s 越過 D；放行。 | 這次資料仍 E=R=`***`、WAL 一筆；沒有遇到邊界，狀態維持 (false,0,1,false)。 | cargo:sw-core::bc16_window::r2f4_bc16_reader_data_return_pause_keeps_mask | M01、M03、M10a、M10d | final-core-bc16.log |
| C08a | 純函式：AwaitBoundary、now=D，輸入 `abc`。正式 reader：FakeClock=D+1ns、之前沒有讀空，收到 `Access granted`。 | 純函式輸出 `***`、deadline 仍為 Some(D)、pending=1。正式 reader：14 bytes 全遮，E=R=`**************`、WAL 一筆、狀態 (false,0,1,false)。 | cargo:sw-core::sw_core::uart_bridge::issue311_window_tests::r2f4_bc16_nonempty_at_expired_deadline_stays_masked；cargo:sw-core::bc16_window::r2f4_bc16_reader_nonempty_after_deadline_stays_masked | M01、M03、M10a、M10d | final-unit.log、final-core-bc16.log |
| C08b | ServiceRig；正式 raw 密碼行建立窗口；reader 在門檻前的讀空之後停住（之後沒有任何讀空）；假時鐘先推進 6s 越過門檻，才提交背景命令讓回覆排入 fake UART；放行 reader。非同步樣本同樣先越過門檻才排入。 | 與 C06b 相同的六出口精確值；到達時間無法證明的非空資料一律遮罩，CRLF 才結束窗口。 | cargo:sw-daemon::bc16_window::r2f4_bc16_six_exit_unknown_nonempty_after_deadline_is_masked | M01、M02a、M03、M04b、M07b、M08a、M10a、M10b、M10c、M10d | final-daemon-bc16.log |
| C09a | AwaitBoundary（D=now+5s）；正式 reader 連續收到 9 段共 70KiB 無換行資料，段與段之間沒有讀空，每段之後推進 4s（共 36s）；再取得 TimedOut；最後收到 A。 | 每段都 E=全星號、狀態 (false,0,1,false)；70KiB 的 WAL 與 R 全為星號；D 後的 TimedOut 才結束窗口；之後 E=`A`。純函式另確認 70KiB 單次輸入後 deadline、pending 不變且候選緩衝為空。 | cargo:sw-core::bc16_window::r2f4_bc16_continuous_rx_crosses_time_and_byte_budgets；cargo:sw-core::sw_core::uart_bridge::issue311_window_tests::r2f4_bc16_continuous_data_has_no_forced_cap | M01、M03、M09a、M09b、M10a、M10d | final-core-bc16.log、final-unit.log |
| C09b | ServiceRig；正式 raw 密碼行建立窗口；reader 在門檻前的讀空之後停住；背景回覆 `S+Z^70KiB\r\nNEXT-PLAIN\r\nP` 整段排入（門檻前）；推進 6s 後放行，之後 reader 每發布一段 8KiB 就停住、推進 5s 再放下一段（9 段、累計超過 40s，期間 fake UART 一直有資料）。非同步樣本 `S+Z^70KiB\r\nNEXT-PLAIN\r\n` 走相同順序。 | 命令樣本：WAL、console 精確為 `M(S+Z^70KiB)\r\nNEXT-PLAIN\r\nP`+END；mirror 為 `r2f4-bg\n`+同上；EventEngine 精確為 [M(S)×5, `NEXT-PLAIN`, `R2F4-END`]（71,703 bytes 的一行依 16KiB 切成 5 段）；result_tail 精確為 `M(S+Z^70KiB)\nNEXT-PLAIN\nP\nR2F4-END\n`；agent log 為 `\nR2F4-END\n`。非同步樣本：agent log 精確為 `M(S+Z^70KiB)\nNEXT-PLAIN\n\nR2F4-END\n`，其餘出口同 C06b 的非同步樣本換成 70KiB。沒有 30s／64KiB 的放行上限，mirror 沒有多出任何 TX。 | cargo:sw-daemon::bc16_window::r2f4_bc16_six_exit_continuous_data_has_no_forced_cap | M01、M02a、M03、M04b、M07b、M08a、M09a、M10a、M10b、M10c、M10d | final-daemon-bc16.log |
| C09c | InputOpen；正式 reader 收到早到行尾 `\r`，之後連續 9 段共 70KiB 不成 prompt 的資料。 | 外部逐 byte 遮罩；每一段之後內部 R 都已是 `\r`＋等長星號（未決 prompt 候選有上限，超過後以遮罩追上，不把整段 RX 留在候選緩衝）；WAL 串接相同；狀態維持 (true,1,0,false)。 | cargo:sw-core::bc16_window::r2f4_bc16_unmatched_prompt_candidate_storage_is_bounded | M01、M02a、M09b、M10a、M10d、M14 | final-core-bc16.log |
| C10 | AwaitBoundary、FakeClock=D+1ns；主 reader 先取得 Woken，回到下一次 read 後收到 `S\r\nP`。 | Woken 之後狀態 (false,0,1,false)、RX bytes=0；之後 E=R=`***\r\nP`、WAL 一筆；由 RX 行尾結束（Closed）。 | cargo:sw-core::bc16_window::r2f4_bc16_reader_woken_does_not_settle | M01、M02a、M03、M06a、M08a、M10a、M10d | final-core-bc16.log |
| C10b | AwaitBoundary、FakeClock=D+1ns；零期限 drain 迴圈先取得 Woken，再取得 EOF（drain 結束）。第二次 drain：Woken、`S\r\nP`、TimedOut。 | drain 的 Woken 與 EOF 都不結算：第一次 drain 回報完成後狀態仍 (false,0,1,false)、RX bytes=0、WAL 無 RX。第二次 drain 的資料 E=R=`***\r\nP`，由行尾結束（Closed）。 | cargo:sw-core::bc16_window::r2f4_bc16_drain_woken_and_eof_do_not_settle_idle | M01、M02a、M03、M06a、M06c、M06d、M08a、M10a、M10d | final-core-bc16.log |
| C11a | AwaitBoundary、FakeClock=D；零期限 drain 取得 TimedOut；之後收到 `A\r\nP`。 | drain 與主 reader 用同一個結算：狀態 Closed、RX bytes=0、WAL 無 RX；之後 E=`A\r\nP`。純函式另確認 resync 狀態下同一結算函式的結果。 | cargo:sw-core::bc16_window::r2f4_bc16_zero_timeout_drain_uses_deadline_idle_rule；cargo:sw-core::sw_core::uart_bridge::issue311_window_tests::r2f4_bc16_drain_uses_same_idle_settlement | M02a、M04a、M07a、M13b | final-core-bc16.log、final-unit.log |
| C11b | AwaitBoundary、FakeClock=D+1ns；零期限 drain 取得 Data(0)；之後收到 `A\r\nP`。 | 同 C11a。 | cargo:sw-core::bc16_window::r2f4_bc16_zero_timeout_drain_uses_deadline_idle_rule | M02a、M04a、M07a、M13b | final-core-bc16.log |
| C11c | AwaitBoundary、FakeClock=D−1ns；零期限 drain 取得 TimedOut（另一組為 Data(0)）；收到 S；FakeClock 推進 1ns 到 D；第二次 drain 取得同一種讀空；收到 A。 | D−1ns 的 drain 讀空不結算：狀態 (false,0,1,false)、RX bytes=0，S 為 `***`；D 的 drain 讀空結算（Closed），A 明文；R=`***A`、WAL 兩筆。 | cargo:sw-core::bc16_window::r2f4_bc16_zero_timeout_drain_before_deadline_keeps_window | M01、M04a、M04b、M07a、M07b、M10a、M10d、M11a、M13b | final-core-bc16.log |
| C12a | read 開始時持有窗口 token T1（門檻已到）；之後以新窗口 T2 取代（D2=now+5s）；FakeClock 推進 6s 越過 D2 後，舊 read 才回傳 TimedOut；reader 進入下一次 read，收到 S；新 read 回傳 TimedOut；收到 A。 | 舊空結果不結算 T2：狀態 (false,0,1,false)，S 為 `***`；T2 的新 read 的讀空才結算（Closed），A 明文；WAL 兩筆 [`***`,`A`]。 | cargo:sw-core::bc16_window::r2f4_bc16_stale_idle_cannot_close_new_window | M01、M03、M10a、M10d、M12a、M13b | final-core-bc16.log |
| C12b | 同 C12a，但不換窗口，只把同一窗口的門檻重設為 D2（新的期限版本）。 | 同 C12a：舊期限版本的空結果不結算新門檻。 | cargo:sw-core::bc16_window::r2f4_bc16_stale_idle_cannot_close_new_window | M01、M03、M10a、M10d、M12a、M13b | final-core-bc16.log |
| C12c | InputOpen；正式 reader 已進入 read（token 在行尾確認前取得）；以正式的行尾完成函式確認行尾（設定門檻 D=now+5s）；FakeClock 推進 6s；這次 read 才回傳 TimedOut；reader 進入下一次 read，收到 S；新 read 回傳 TimedOut；收到 A。 | 行尾確認前就開始的 read，其空結果不結算之後才設定的門檻：狀態 (false,0,1,false)、RX bytes=0，S 為 `***`；下一次 read 的讀空才結算（Closed），A 明文；R=`***A`。 | cargo:sw-core::bc16_window::r2f4_bc16_idle_read_started_before_line_finish_cannot_settle | M01、M03、M04d、M10a、M10d、M12a、M12b、M13b | final-core-bc16.log |
| C13a | ServiceRig、raw 入口；Password prompt 已出現；human 密碼行已交給 fake UART，writer 卡在回報前（狀態 (true,1,0,false)）；reader 遮罩並發布 `S\r\nP` 後停在 prompt barrier（狀態 (true,1,0,true)）；假時鐘推進 60s，放行，reader 取得一次有效讀空；之後才放行 writer；窗口關閉、密碼行離開前景後送收尾標記（含 prompt）；reader 再停在一次讀空之後，提交後續背景命令（回覆 `NEXT-PLAIN\r\nP`），命令的 TX 列寫入 mirror 後才放行 reader，完成後送收尾標記；最後跑期限未到的六出口控制樣本。 | writer 未回報期間讀空與時鐘都不改變狀態 (true,1,0,true)；內部 R 精確為 `M(S)\r\nP`（prompt 原文只在內部）。human RX 的外部出口：WAL、mirror、console 精確為 `M(S)\r\nM(P)`+`\r\nR2F4-END\r\nP`；EventEngine 精確為 [M(S), M(P), M(P), `R2F4-END`]（`Password: `＋M(S) 那一行同時命中兩條規則）；raw agent log 精確為 `M(S)\nM(P)\nR2F4-END\nP`。writer 回報後依 prompt-seen 結案（Closed）。後續命令：WAL、console 精確為 `NEXT-PLAIN\r\nP`+END，mirror 前面多 `r2f4-after\n`，EventEngine 精確為 [`NEXT-PLAIN`, `R2F4-END`]，result_tail 精確為 `NEXT-PLAIN\nP\nR2F4-END\n`，agent log 精確為 `\nR2F4-END\n`。控制樣本六出口同 C06b 的精確值。 | cargo:sw-daemon::bc16_window::r2f4_bc16_six_exit_raw_prompt_candidate_stays_internal | M01、M02a、M04b、M07b、M08a、M08b、M10a、M10b、M10c、M10d、M10e | final-daemon-bc16.log |
| C13b | ServiceRig、line-buffer 入口（raw owner 已 detach）；其餘與 C13a 相同。控制樣本另接一組 raw console。 | 與 C13a 相同，差別只有兩處：mirror 在 M(P) 之後多一個 `\n`（line-buffer 密碼行的行尾在 writer 回報時記成一筆 human TX，secret 本身只記 META）；human RX 階段的 agent log 精確為 `\nR2F4-END\nP`（human RX 發生在前景 human 命令期間，不寫入；密碼行依 prompt-seen 完成、離開前景後才送的收尾標記寫入）。 | cargo:sw-daemon::bc16_window::r2f4_bc16_six_exit_line_buffer_prompt_candidate_stays_internal | M01、M02a、M04b、M07b、M08a、M08b、M10a、M10b、M10c、M10d、M10e | final-daemon-bc16.log |
| C13c | CoreHarness；InputOpen；正式 reader 收到 `S\r\nP`；FakeClock 推進 60s；reader 取得 TimedOut；再收到 `NEXT-PLAIN`（仍在 InputOpen）。 | 第一段 E=`***\r\n**********`、R=`***\r\nroot@t:/# `、狀態 (true,1,0,true)；讀空後狀態與 R 都不變；第二段 E=`**********`，R 追加 `**********`；WAL 兩筆。 | cargo:sw-core::bc16_window::r2f4_bc16_early_prompt_survives_idle_and_clock_advance | M01、M02a、M10a、M10d、M10e | final-core-bc16.log |
| C14a | C13a 的 raw 路徑：完整 shell prompt 與 secret echo 在同一段 RX。 | 同 C13a：外部 prompt 精確為 M(P)，內部 R 保留 P，writer 回報後後續命令完成。 | cargo:sw-daemon::bc16_window::r2f4_bc16_six_exit_raw_prompt_candidate_stays_internal | M01、M02a、M04b、M07b、M08a、M08b、M10a、M10b、M10c、M10d、M10e | final-daemon-bc16.log |
| C14b | 純函式；InputOpen；同一段 RX 為 `S\r\nWelcome\r\nP`，shell matcher 接受末段 P。 | 外部精確為 `***\r\n*******\r\n**********`；R 精確為 `***\r\n*******\r\nroot@t:/# `；prompt_seen=true、InputOpen 不結束。 | cargo:sw-core::sw_core::uart_bridge::issue311_window_tests::r2f4_bc16_split_prompt_candidate_stays_internal | M01、M02a、M10e | final-unit.log |
| C14c | 純函式；InputOpen；BCM prompt `router> ` 拆成 `router>` 與後續單一空白兩段。 | 外部分段為 `***\r\n*******` 與 `*`；合併 R=`***\r\nrouter> `；prompt_seen=true。 | cargo:sw-core::sw_core::uart_bridge::issue311_window_tests::r2f4_bc16_split_prompt_candidate_stays_internal | M01、M02a、M10e | final-unit.log |
| C15 | InputOpen；正式 reader 收到 `\rroot@t:/#`（未命中的 prompt 候選）；以正式的行尾完成函式確認行尾；FakeClock 推進 6s；reader 先取得 Woken，再以新的 read 取得 TimedOut。 | 候選的外部 bytes 只發布一次：E=`\r*********`，當下 R=`\r`；Woken 不結算；有效讀空結算後外部沒有新 bytes，R 精確補成 `\r*********`（候選以遮罩補入）；RX bytes=10、WAL 仍只有一筆、沒有新的 RX event；狀態 Closed。純函式另確認候選 `root@t:/# ` 在結算時以十個星號交給 R。 | cargo:sw-core::bc16_window::r2f4_bc16_reader_idle_settles_unmatched_prompt_candidate_without_republication；cargo:sw-core::sw_core::uart_bridge::issue311_window_tests::r2f4_bc16_idle_settles_candidate_without_republication | M01、M02a、M04a、M04d、M10a、M10d、M13a、M13b、M13c | final-core-bc16.log、final-unit.log |
| C16a | 純函式；AwaitBoundary、resync（待遮兩行、多遮一行）；D 已到但沒有讀空；收到 `abc\r\nfirst\r\nsecond\r\n`。 | 輸出精確為 `***\r\n*****\r\nsecond\r\n`；最多多遮一行，第二個有效行尾結束；同一狀態下有效讀空結算後 `A\r\n` 明文。 | cargo:sw-core::sw_core::uart_bridge::issue311_window_tests::r2f4_bc16_resync_line_budget_and_idle_are_distinct | M01、M02a、M02b、M04a、M08a | final-unit.log |
| C16b | AwaitBoundary、resync（待遮兩行、行尾暫不可結算）；FakeClock=D；零期限 drain 取得 TimedOut；之後收到 `A\r\n`。 | drain 的讀空結算整個窗口（Closed），不消耗虛構的 RX 行尾：RX bytes=0、WAL 無 RX；之後 E=`A\r\n`。 | cargo:sw-core::bc16_window::r2f4_bc16_drain_empty_preserves_resync_budget_until_deadline | M02a、M04a、M07a、M13b | final-core-bc16.log |
| C17a | AwaitBoundary、FakeClock=D；主 reader 取得 TimedOut；之後才收到晚到的 echo `S\r\n`。 | 窗口在 TimedOut 結束；晚到的 echo 是明文：E=R=`abc\r\n`、WAL 一筆。這是已知邊界，不宣稱能辨識實際到達時間。 | cargo:sw-core::bc16_window::r2f4_bc16_late_echo_after_deadline_idle_is_plain；cargo:sw-core::sw_core::uart_bridge::issue311_window_tests::r2f4_bc16_late_echo_after_boundary_is_plain | M01、M02a、M04a、M08a、M13b | final-core-bc16.log、final-unit.log |
| C17b | 純函式；AwaitBoundary；D 前先收到非同步 `A\r\n`，之後才收到 S。 | 第一段 E=`*\r\n` 並依既有 RX 行尾結束窗口；第二段 E=`abc` 明文。 | cargo:sw-core::sw_core::uart_bridge::issue311_window_tests::r2f4_bc16_late_echo_after_boundary_is_plain | M01、M02a、M08a | final-unit.log |
| C18a | writer 開始寫 S 行；寫入結果 NotSubmitted（confirmed=0、unknown=false）。 | 回滾為 Closed：input_open=false、input_written=false、in_flight=0、pending=0、deadline=None；之後 `abc` 明文。 | cargo:sw-core::sw_core::uart_bridge::issue311_window_tests::r2f4_bc16_write_outcomes_keep_window_boundaries | M01 | final-unit.log |
| C18b | writer 開始寫 S 行；寫入結果 WouldBlock（confirmed=0、unknown=false）。 | 同 C18a。 | cargo:sw-core::sw_core::uart_bridge::issue311_window_tests::r2f4_bc16_write_outcomes_keep_window_boundaries | M01 | final-unit.log |
| C18c | writer 開始寫 S 行；寫入結果 Unknown（confirmed=0、unknown=true）。 | 保留不確定輸入的保護：input_open=true、input_written=true、deadline=None（門檻不啟動）；之後 `abc` 精確為 `***`。 | cargo:sw-core::sw_core::uart_bridge::issue311_window_tests::r2f4_bc16_write_outcomes_keep_window_boundaries | M01 | final-unit.log |
| C18d | writer 開始寫 S 行；只確認 2 bytes，尚未確認行尾。 | input_open=true、input_written=true、in_flight=0、pending=0、deadline=None；之後 `abc` 精確為 `***`。 | cargo:sw-core::sw_core::uart_bridge::issue311_window_tests::r2f4_bc16_write_outcomes_keep_window_boundaries | M01 | final-unit.log |
| C19a | AwaitBoundary、FakeClock=D；主 reader 取得 EOF；之後停止 reader。 | EOF 處理完、reader 尚未結束時狀態仍 (false,0,1,false)（EOF 不當成讀空）；reader 結束後由既有 exit cleanup 關閉（Closed）；RX bytes=0、WAL 無 RX、ReaderExit.error=None。 | cargo:sw-core::bc16_window::r2f4_bc16_terminal_outcomes_do_not_settle_idle | M06b、M08c | final-core-bc16.log |
| C19b | AwaitBoundary、FakeClock=D；主 reader 取得 ReadError::Read(Io, `scripted read failure`)。 | reader 依既有路徑結束，exit cleanup 後 Closed；RX bytes=0、WAL 無 RX；ReaderExit 的訊息為 `scripted read failure`。 | cargo:sw-core::bc16_window::r2f4_bc16_terminal_outcomes_do_not_settle_idle | M06b、M08c | final-core-bc16.log |
| C19c | AwaitBoundary、FakeClock=D；設定 stop，下一次 read 回 Woken。 | stop 不走讀空結算；exit cleanup 後 Closed；RX bytes=0、WAL 無 RX。 | cargo:sw-core::bc16_window::r2f4_bc16_stop_does_not_settle_idle | M08c | final-core-bc16.log |
| C19d | 純函式；InputOpen、待遮兩行、有門檻；呼叫 bridge epoch cleanup。 | 新 epoch 為 Closed：input_open=false、pending=0、deadline=None、候選為空。 | cargo:sw-core::sw_core::uart_bridge::issue311_window_tests::r2f4_bc16_terminal_events_keep_epoch_cleanup | M08c | final-unit.log |
| C19e | 同 C10b：零期限 drain 迴圈取得 EOF。 | drain 的 EOF 結束 drain 但不結算窗口：狀態仍 (false,0,1,false)。 | cargo:sw-core::bc16_window::r2f4_bc16_drain_woken_and_eof_do_not_settle_idle | M01、M02a、M03、M06a、M06c、M06d、M08a、M10a、M10d | final-core-bc16.log |
| C19f | 照 C15 建立未決 prompt candidate：InputOpen 下正式 reader 收到 `\rroot@t:/#`（外部發布 `\r*********`，內部 R=`\r`，九個位元組留在未決 candidate）；以正式行尾完成函式確認行尾；FakeClock 推進 6s 越過門檻；先經一次 Woken 讓主 reader 以新窗口 token 進入下一次 read；該次 read 回傳 ReadError::Read(Io, `scripted read failure`)。 | read error 不得當成有效讀空結算：exit cleanup 清除未決 candidate 並關閉窗口（Closed），內部 R 維持 `\r`（不得補入九個星號）；RX bytes=10、WAL 維持原先一筆 `\r*********`、沒有新增外部 RX event；ReaderExit 訊息為 `scripted read failure`。 | cargo:sw-core::bc16_window::r2f4_bc16_read_error_with_pending_candidate_does_not_settle | M06e | final-core-bc16.log |
| C19g | 同 C19f 建立未決 prompt candidate、推進 6s 越過門檻並以新窗口 token 進入下一次 read；設定 stop=true 後，該次 read 分別回傳 Woken、TimedOut、Data(0)。 | 三種返回下的 stop 均不得當成有效讀空結算：exit cleanup 清除未決 candidate 並關閉窗口（Closed），內部 R 維持 `\r`（不得補入九個星號）；RX bytes=10、WAL 維持原先一筆 `\r*********`、沒有新增外部 RX event；ReaderExit.error=None。 | cargo:sw-core::bc16_window::r2f4_bc16_stop_with_pending_candidate_does_not_settle | M06f | final-core-bc16.log |
| C20a | ServiceRig、raw 入口；先跑期限未到的六出口控制樣本；正式密碼行建立窗口；`first\r` 卡在 fake writer、`second\r` 已受理進 backlog；窗口仍等待邊界時 detach 輸入 console；之後 reader 在門檻前的讀空之後停住，echo `S\r\nNEXT-PLAIN\r\nP` 排入（門檻前），推進 6s，放行；放行 writer；送收尾標記。 | detach 前後狀態都是 (false,0,1,false)、TX 都是 `first\r`。TX 最終精確為 `first\rsecond\r`。WAL、console 精確為 `M(S)\r\nNEXT-PLAIN\r\nP`+END；mirror 精確為 `M(S)\r\nNEXT-PLAIN\r\nP`+`first\rsecond\r`+END；EventEngine 精確為 [M(S), `NEXT-PLAIN`, `R2F4-END`]；raw agent log 精確為 `M(S)\nNEXT-PLAIN\nP\nR2F4-END\n`；human 輸入沒有 command id，result_tail 不適用（控制樣本已驗該出口）。 | cargo:sw-daemon::bc16_window::r2f4_bc16_raw_disconnect_backlog_survives_window_expiry | M01、M02a、M03、M04b、M07b、M08a、M10a、M10b、M10c、M10d | final-daemon-bc16.log |
| C20b | ServiceRig、line-buffer 入口；先以 raw owner 跑六出口控制樣本，再接 line-buffer console 並 detach raw owner；line-buffer 密碼行建立窗口（前景 human 命令，尚待 DUT 回覆）；`first\r`、`second\r` 都已受理、排在密碼行之後（TX 為空）；窗口仍等待邊界時 detach line-buffer 輸入 console；之後 reader 在門檻前的讀空之後停住，echo `S\r\nNEXT-PLAIN\r\nP` 排入（門檻前），推進 6s，放行；prompt 結束密碼行後 `first\n` 送出；再送一個 P，`second\n` 送出；送收尾標記。 | detach 前後狀態都是 (false,0,1,false)、TX 都為空：窗口跨過 detach 與門檻。TX 最終精確為 `first\nsecond\n`。WAL、console 精確為 `M(S)\r\nNEXT-PLAIN\r\nP`+`P`+END；mirror 精確為 `M(S)\r\nNEXT-PLAIN\r\nP`+`first\n`+`P`+`second\n`+END；EventEngine 精確為 [M(S), `NEXT-PLAIN`, `R2F4-END`]；agent log 精確為空；result_tail 不適用。 | cargo:sw-daemon::bc16_window::r2f4_bc16_line_buffer_disconnect_backlog_survives_window_expiry | M01、M02a、M03、M04b、M07b、M08a、M10a、M10b、M10c、M10d | final-daemon-bc16.log |
| C21 | 自動登入 matcher 已 armed（`secret`）；human AwaitBoundary、FakeClock=D；正式 reader 收到 `sec`（未決前綴，不發布）；FakeClock+1ns，reader 取得 TimedOut；之後收到 `ret`。 | matcher 未決長度 3→3→0；human 的讀空只結算 human 窗口（Closed），不發布 bytes、WAL、event；之後外部 RX 精確為兩筆 `***`，R=`******`，WAL=[`***`,`***`]。純函式另確認 human 結算後 matcher 仍為 3，並完成同一個 secret。 | cargo:sw-core::bc16_window::r2f4_bc16_reader_idle_does_not_disarm_login_matcher_prefix；cargo:sw-core::sw_core::uart_bridge::issue311_window_tests::r2f4_bc16_human_idle_does_not_disarm_login_matcher | M03、M04a、M10a、M10d、M13b | final-core-bc16.log、final-unit.log |

### oracle 自檢與既有守門測試

| 節點 | 內容 | 紅燈證據 | 綠燈 log |
|---|---|---|---|
| cargo:sw-daemon::bc16_window::r2f4_bc16_oracle_exact_sequence_rejects_duplicate_missing_and_swapped_events | 精確序列比較（事件）：任一筆重複、缺漏、相鄰對調、換成明文都回 Err；含 [遮罩, NEXT-PLAIN, NEXT-PLAIN] 這種截在第一筆 NEXT-PLAIN 會漏掉的情形。 | 不適用（測試的對象是比較 helper 本身） | final-daemon-bc16.log |
| cargo:sw-daemon::bc16_window::r2f4_bc16_oracle_exact_sequence_rejects_duplicate_missing_and_swapped_bytes | 精確序列比較（位元組）：任一行重複、缺漏、相鄰對調、尾端多一個 byte、單一 byte 換成明文都回 Err。 | 不適用（測試的對象是比較 helper 本身） | final-daemon-bc16.log |
| cargo:sw-daemon::bc16_window::r2f4_bc16_oracle_audit_rejects_plaintext_missing_mask_and_missing_following_plain | 明文稽核：出現 secret、缺遮罩正例、缺下一段明文正例、空樣本各自回對應的 Err。 | 不適用（測試的對象是比較 helper 本身） | final-daemon-bc16.log |
| cargo:sw-daemon::issue311_window_regression::issue312_manual_window_expires_five_seconds_after_input_newline | 既有守門測試（本包未改名、預期不變）：正式 writer 設門檻後 FakeClock 前進 5.2 秒，等 reader 的有效讀空結算窗口；之後的一般輸出與 prompt 在六出口都是明文。 | M02a、M04b、M04d、M07b | final-five-second.log |

ServiceRig 的每個樣本，六個出口各自做兩種自檢：把該出口實際收到的內容做「尾端重複一筆、缺第一筆、相鄰兩筆對調」，精確比較必須失敗；把 secret 明文接到該出口實際收到的內容後面，稽核必須失敗。預期為空的出口則確認任何多出的內容都會被拒絕。

### 六出口接線

- C06b、C08b、C09b：同一個 rig 上先跑命令樣本（取得 `command.result_tail`），再跑非同步樣本（取得非前景的 agent log）；兩個樣本各自對 WAL、mirror、EventEngine、console、agent log 做精確比較，命令樣本另比 result_tail，非同步樣本另確認已結案的 result_tail 不變。
- C06c、C20b：由 line-buffer console 的正式密碼行建立窗口，精確比較 WAL、mirror、EventEngine、console；agent log 精確為空（前景 human 命令的 RX 不進 agent log），human 輸入沒有 command id，result_tail 不適用。
- C13a、C13b、C14a：human RX 階段精確比較 WAL、mirror、EventEngine、console 與 agent log；後續命令階段另比 result_tail；最後在同一個 rig 跑期限未到的控制樣本（命令＋非同步），六出口都有精確比較。
- C20a、C20b：先在同一個 rig 跑控制樣本，再做 detach 案例；detach 案例精確比較 WAL、mirror、EventEngine、console、agent log。
- C05f、C05g：窗口由讀空結算，之後的明文在 WAL、mirror、EventEngine、console、agent log 都做精確比較。

### 不展開的組合及理由

- 不把 raw／line-buffer × 每種 ReadOutcome 完整展開：兩種入口在 writer 建立窗口後共用同一條 reader 遮罩路徑；ServiceRig 的 C06、C13、C20 各測兩種入口，CoreHarness 專測 read outcome 與狀態。
- 不測真實 UART、COM、Windows 原生讀取：本工作包不得開啟真實序列埠；Linux fakes 驗邏輯，Windows 原生的收集與執行另由編排者安排。
- 不枚舉所有 byte／chunk 切法：遮罩按 byte 執行；本表測 CR、LF、同一次與跨 read 的 CRLF、單段與分段 prompt、長連續 RX。NUL、多位元組、無效 UTF-8 由既有的 byte-wise 測試涵蓋。
- 精確的 D−1ns／D 邊界只在 CoreHarness（FakeClock 完全由測試推進）驗；ServiceRig 只驗「門檻前」與「門檻後」。
- C09 的 70KiB、40s 是有限樣本，不是「永遠不放行」的證明；時間上限與位元組上限各有一個產品變異確認測試會變紅（見 mutation.md）。
- C18 的寫入結果只在純函式層驗窗口邊界；TX／META 的紀錄由 issue 311、issue 312 既有的 ServiceRig 測試涵蓋。
- C19b（read error）與 C19c（stop）只涵蓋無未決 prompt candidate 的基本終止路徑；未決 candidate 存在時「誤走讀空結算（補入九個星號進內部 RxWindow）」與「既有 exit cleanup（清除 candidate、RxWindow 維持 `\r`）」的區分，已由 C19f、C19g 與變異 M06e、M06f 覆蓋。

### 證據位置

- 綠燈與驗收 log：b-log 的 `rust-refactor/exec/v051/r2f4/i3c/logs/`。每份開頭有 HEAD、tree、工作樹狀態、完整命令、Cargo 環境與相關檔案的 sha256。
- 變異紅燈：同目錄下的 `mutation/logs/`，每個變異一份 diff 與兩份 log；彙整在 `mutation.md`。

### 歷史修前紅燈（僅供追溯）

下列 log 是在 commit `06bfe4df`（只有測試、產品尚未修改）取得的修前紅燈，位置在 `~/.cache/serialwrap-cargo/v051-r2f4/evidence/r2f4/`。它們所記的測試檔 sha256 是當時的版本，與最終提交不同；其中 C02、C06a、C06b、C07、C08b、C09b、C13a、C13b、C14a、C19a、C20a 的事件順序或斷言之後改寫過。這些 log 只說明「產品修正前曾有紅燈」，不作為各列現行測試的證據；現行測試的紅燈證據是上表的變異欄。

| 歷史 log | 當時涵蓋的列 |
|---|---|
| red-core-reader.log | C01、C02、C04a、C05a、C05b、C06a、C07、C08a、C09a、C10、C11a、C11b、C13c、C16b、C17a、C19a、C19b、C19c |
| red-daemon-sinks.log | C06b、C08b、C09b、C13a、C13b、C14a |
| red-decisive-u.log | C08a |
| red-disconnect-backlog.log | C20a |
| red-unit.log | C02、C03a、C03b、C03c、C03d、C09a、C14b、C14c、C16a、C17a、C17b、C18a、C18b、C18c、C18d、C19d |

沒有歷史修前紅燈的列（測試在產品修正後才加入）：C02b、C03e、C04b、C04c、C05c、C05d、C05e、C05f、C05g、C06c、C09c、C10b、C11c、C12a、C12b、C12c、C15、C19e、C19f、C19g、C20b、C21。
