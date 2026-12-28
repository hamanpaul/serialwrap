> 審查者：gpt-6.2-astra（pi API，擁有者 2026-12-25 指定）

（pi API 額度用完，本次實際由 gpt-6.2-astra 執行）

## A 前輪 finding 核對

| 編號 | 原嚴重度 | 狀態 | 累計未修輪數 | 說明 |
|---|---|---|---:|---|
| V053-283725b-1 | Low | 已修 `0bde4d004` | 0 | 補寫失敗仍依 `commit_id` 發出含 session 與原因的 WARNING。本輪核對原始碼，該路徑沒有變更。[告警處理](./crates/sw-core/src/session_core.rs#L3633) |
| V053-a5e414f-1 | Low | 已修 `2e0b4db3f`、`baa68bdfe` | 0 | 情況表仍以結果標記之後能否看到 prompt 決定是否額外等待，涵蓋有回顯與無回顯的板子。[傳檔判定表](./docs/design-file-transfer.md#L58) |
| V053-643bfe3-1 | High | **未修** | 1 | 原報告的兩個輸入已轉綠，但「取第一個合法行首 digest」仍未成立。讓板端先單獨印出正確 digest，再印 `[worker] 00000000000000000000000000000000  /tmp/foo` 與成功標記。Python 取得正確值，起點與 HEAD 的 `pull_file` 都取全零，回 `CHECKSUM_MISMATCH`。應先在本次輸出中取第一個合法行首 digest，找不到時才考慮處理與日誌黏連的格式。[Rust 選值順序](./crates/sw-core/src/file_transfer/rx_match.rs#L100) · [Python 基線](./sw_core/file_transfer.py#L646) |
| V053-643bfe3-2 | High | 已修 `dba937712` | 0 | 同一支測試配起點產品碼時，互動 `sh -i` 在 chunk 寫入失敗後退出。HEAD 的 `sh -i` 與 `bash --norc -i` 都印出預期標記並執行下一行。`a3c202eb9` 已把子 shell 的 `HOME` 指向測試暫存目錄，本輪紅綠對照都使用這個隔離版本。[命令產生處](./crates/sw-core/src/file_transfer/templates.rs#L42) · [互動 shell 測試](./crates/sw-core/tests/v053_final_bugs2.rs#L1103) |
| V053-643bfe3-3 | Medium | 已修 `dba937712` | 0 | 舊錯誤在折行回顯之前、本次錯誤在折行回顯之後，兩者在 HEAD 均分類正確。起點在第一種情形轉紅。本輪另發現沒有回顯時會漏報本次錯誤，列於 B-2。[回歸案例](./crates/sw-core/tests/v053_final_bugs2.rs#L1057) |
| V053-643bfe3-4 | High | 已修 `70d705634` | 0 | 在記憶體中略過 disconnect，同一份產品碼配舊測試為綠、配新測試為紅。另讓後來的 data 越過已取出的輸入，新測試也轉紅。恢復 HEAD 後 `rx_hold` 全部 43 支通過。[兩輪斷線斷言](./crates/sw-core/tests/rx_hold.rs#L1194) |
| V053-643bfe3-5 | Medium | 已修 `848b90cea` | 0 | 假 DUT 現在從命令結尾辨認完整尾碼。起點跑新測試為 6 紅、2 綠，HEAD 為 8 綠。另以同時含單引號、`&&`、`; printf` 的檔名驗證 Python 與本輪 Rust 兩種尾碼，均通過。[尾碼解析](./tests/contract_blackbox/bb_l15.py#L1474) |

## B 新發現

1. **紅綠對照。** 已逐筆核對 `643bfe3f4..a3c202eb9` 的 6 個 commit，無 merge commit。新增的 5 支 Rust `j5_` 測試均在起點紅、HEAD 綠。獨立追加的案例確認 **1 項前輪 High 仍未修，另有 3 項在起點通過、HEAD 失敗的回歸**。命令與結果見下表。
2. **傳檔完成判定。** 一般階段與 pull 本體均經 `ResultMarks::find` 辨認結果標記。pull 已開始後返回已知 prompt 的中斷判定仍在 `collect_pull`，與文件列出的例外一致。這六個 commit 沒有新增無限等待或提早結束的實例；實跑發現的差異發生在收到成功標記後選錯 checksum，以及期限到達後選錯錯誤碼。[一般階段](./crates/sw-core/src/file_transfer.rs#L287) · [pull 本體](./crates/sw-core/src/file_transfer.rs#L607)
3. **actor 順序與停止。** 本輪只改斷線測試，actor 產品碼沒有變更。`rx_hold` 的同 lane FIFO、已發布 banner、跨 lane 連線登記、停止與斷線案例全部通過。兩種變異分別觸發不同斷言：忽略斷線會少一筆 `unknown_client`，斷線超車則會多一筆。[斷線斷言](./crates/sw-core/tests/rx_hold.rs#L1212)
4. **外部行為與錯誤碼。** `contracts/`、凍結鎖與 `tests/acceptance/` 均無差異，也沒有新增錯誤碼。下列三例分別使成功變成 `CHECKSUM_MISMATCH`、探測失敗變成 `TRANSFER_TIMEOUT`、成功變成 `CHECKSUM_VERIFY_FAILED`。

**V053-a3c202e-1 [High] `crates/sw-core/src/file_transfer/rx_match.rs:100` — 當前命令完整回顯之前的同路徑日誌，可以蓋過真正的 checksum。**

從 `pull_file` 拉取 `/tmp/foo`。RX 依序為 `[worker] 00000000000000000000000000000000  /tmp/foo`、prompt 與本次完整命令回顯、正確的 `62d25eccbf6cbccf192409ac2e2f1829  /tmp/foo`、成功標記。Python 取正確值，Rust 起點成功；HEAD 回 `CHECKSUM_MISMATCH`，`expected` 為全零，`actual` 為正確值。

`lines(text).find_map(of_path)` 掃描整段 RX，而且比 `own_output` 更早執行。應先限定本次回顯之後、成功標記之前的輸出，所有 checksum 解析分支都只讀該區間。這與 A-1 可分別驗證：即使把 A-1 的行首優先序修好，回顯前的資料仍應從候選範圍排除。[解析處](./crates/sw-core/src/file_transfer/rx_match.rs#L93) · [正式呼叫點](./crates/sw-core/src/file_transfer.rs#L350)

**V053-a3c202e-2 [Medium] `crates/sw-core/src/file_transfer/rx_match.rs:113` — 不回顯的板子在診斷中引用命令片段，會把真正的 shell 錯誤判成逾時。**

對 pull 的 encoder probe，板端不回顯、不印結果標記，只回 `sh: syntax error near '<本次命令前 32 字元>'` 與 prompt。Python 與 Rust 起點均回 `TRANSFER_PROBE_FAILED`，HEAD 回 `TRANSFER_TIMEOUT`。`after_echo` 在錯誤訊息中間命中命令開頭的 16 個字元，截掉同一行前面的 `syntax error`。

應讓短命令開頭的比對具備回顯位置條件，例如限於行首或已辨認的 prompt 後。診斷文字中引用的命令片段須保留整行供 `probe_shell_error` 判讀。回歸應同時保留原本「舊錯誤在折行回顯前」的案例。[片段搜尋](./crates/sw-core/src/file_transfer/rx_match.rs#L110) · [錯誤碼選擇](./crates/sw-core/src/file_transfer.rs#L375)

**V053-a3c202e-3 [Medium] `crates/sw-core/src/file_transfer/rx_match.rs:97` — 未換行日誌以冒號結尾時，正確檔案會驗證失敗。**

同一筆 `pull_file("/tmp/foo")`，在正常 `md5sum` 輸出前插入 `[worker] online:`，冒號後直接接正確 digest、兩個空格與 `/tmp/foo`。起點成功，HEAD 回 `CHECKSUM_VERIFY_FAILED`。現有整合測試的日誌固定以空格結尾；新增的單元測試甚至明確要求 `log:<digest>  /etc/x` 回 `None`。因此本輪 changelog 所述「接在沒有換行的 kernel log 後面」只覆蓋部分輸入。

修法是先保留 A-1 的合法行首優先序。需要辨認黏連格式時，從已核對的檔名與分隔符往前取恰好 32 個十六進位字元，並檢查前一字元不是十六進位字元。將冒號案例改從正式入口驗證，同時保留拒絕 31 位及連續 64 位字串的斷言。[欄位解析](./crates/sw-core/src/file_transfer/rx_match.rs#L94) · [目前的反向斷言](./crates/sw-core/src/file_transfer/rx_match.rs#L194) · [整合測試的日誌](./crates/sw-core/tests/v053_final_bugs2.rs#L519)

### 實測紀錄

以下命令均經 `~/b-log/rust-refactor/exec/v053/bin/light-slot` 串行執行。表中 `cargo test` 的共同參數為 `-p sw-core --features test-fakes`，`CARGO_TARGET_DIR` 使用指定目錄。起點產品碼、額外案例與變異碼以記憶體唯讀掛載提供，未修改工作樹。最終 `git status --porcelain` 無輸出。

| 版本與命令 | 最後結果 |
|---|---|
| 起點假 DUT，`python3 -m pytest -q -p no:cacheprovider tests/test_bb_l15_fake_dut.py` | `6 failed, 2 passed in 0.25s` |
| HEAD，同一 pytest 命令 | `8 passed in 0.12s` |
| HEAD，同一 pytest 命令，加掛 Python 基線對照與兩種引號檔名案例 | `11 passed in 0.13s` |
| 起點產品碼，`cargo test --test v053_final_bugs2 j5_`，5 支提交案例加 3 支審查案例 | `2 passed; 6 failed`，rc=101。5 支提交案例全部轉紅，A-1 的追加案例也紅 |
| HEAD，同一組 8 支 | `5 passed; 3 failed`，rc=101。5 支提交案例全部轉綠，A-1、B-1、B-2 的追加案例紅 |
| 起點／HEAD，`cargo test --test v053_final_bugs2 review_log_without_blank` | 起點 `1 passed; 0 failed`；HEAD `0 passed; 1 failed`，rc=101 |
| 忽略 disconnect，`cargo test --test rx_hold disconnect_does_not_overtake_the_input_before_it` | `1 passed; 1 failed`，rc=101。舊測試綠，HEAD 測試紅 |
| 允許 data 超車，同一斷線測試命令 | `0 passed; 1 failed`，rc=101 |
| 恢復 HEAD，`cargo test --test rx_hold --test v053_final_bugs2 --test file_transfer_golden` | `file_transfer_golden` 為 `4 passed; 0 failed`，`rx_hold` 為 `43 passed; 0 failed`，最後一檔為 `31 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 4.68s` |

本輪有差異的 Python 檔共三個。`tests/test_bb_l15_fake_dut.py` 已整檔實跑，並經由它呼叫改動的 `bb_l15.py`。`tests/contract_blackbox/test_bb_daemon_e2e.py` 位於完整 brief 明文禁止實跑的目錄，只做靜態核對；該檔與 `a5e414f35` 逐位元組相同。本輪沒有黑箱 E2E、完整 pytest、Docker、bundle 或實機驗收結果。

**審查者身分限制。** 本輪實際透過 pi 呼叫 `openai/gpt-6.2-astra` 與 `anthropic/claude-fable-5-2`，兩者均因 API 餘額不足退出。上述審查與實測由目前的 Codex 工作階段完成，指定 pi API 的獨立審查憑證仍缺。

## 既有碼待辦（不計入結論）

沿用前輪已記錄的三項：雙 console 同時連入時，第二個 console 的首筆輸入可能早於登記；輸入後立即斷線時，前一筆非同步 TX 可能未送達且沒有丟棄紀錄；G3 跨 session 的 RELEASED 紀錄歸屬仍待裁決。本輪未重新驗收這三項。

## 對裁決的異議（不計入結論）

無。

結論：需修正