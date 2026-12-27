> 審查者：gpt-6.2-astra（pi API，擁有者 2026-12-25 指定）

（pi API 額度用完，本次實際由 codex 訂閱的 gpt-6.2-astra 執行）

## A 前輪 finding 核對

| 編號 | 原嚴重度 | 狀態 | 累計未修輪數 | 說明 |
|---|---|---|---:|---|
| V053-f12f9a8-1 | Medium | 已修 `44769dbae` | 0 | 正式分類器仍直接使用 `clean_text_cow(input.raw)`。 |
| V053-f12f9a8-2 | Medium | 依裁決不處理 | 0 | X13 將正式 CPU 對照交由編排者統一量測。 |
| V053-f12f9a8-3 | Low | 依裁決不處理 | 0 | 沿用不完整 ANSI 序列的文件措辭裁決。 |
| V053-f12f9a8-4 | Low | 依裁決不處理 | 0 | 沿用 commit trailer 格式裁決。 |
| V053-7e8f922-1 | High | 已修 `87ce7b229` | 0 | 本輪實跑 tracer 的 `SIGTRAP` 傳遞與退出碼測試，通過。 |
| V053-7e8f922-2 | High | 已修 `5247d6779` | 0 | 同次寫入多個標記、跨次寫入半行的 tracer 回歸通過。 |
| V053-7e8f922-3 | Medium | 已修 `5247d6779` | 0 | 本輪實跑 WAL 查詢預算與非 RX 即時檢查，通過。 |
| V053-7e8f922-4 | Medium | 已修 `87ce7b229` | 0 | 四情境仍走 reader、actor、hub。已從兩份 trace 重算 syscall 數，與實作者表格相符。 |
| V053-7e8f922-5 | Medium | 已修 `9ab991b62` | 0 | `x4_trim_rejects_full_window_rescan` 仍在，候選整包紀錄為通過。 |
| V053-87ce7b2-1 | High | 已修 `5247d6779` | 0 | 本輪實跑暖身後注入 WAL 寫入失敗的回歸，通過。 |
| V053-87ce7b2-2 | Medium | 已修 `5247d6779` | 0 | 本輪實跑缺少 `/proc` CPU 資料的回歸，通過。原生 Windows 未重跑。 |
| V053-5247d67-1 | High | 已修 `20db01f00` | 0 | 本輪實跑混合 TX／RX 的 inode 檢查回歸，通過。 |
| V053-5247d67-2 | High | 依裁決不處理 | 0 | 與 V053-20db01f-1 同項，適用 X16。 |
| V053-5247d67-3 | High | 已修 `20db01f00` | 0 | 原單塊 `tail` 在可寫端交付、受阻端清空的回歸通過。跨配額問題列於 V053-8cb89bb-2。 |
| V053-5247d67-4 | High | 已修 `20db01f00` | 0 | `R→C`、`C→R` 與 `AdoptPty` 前後歸屬的測試均通過。 |
| V053-5247d67-5 | Low | 未修 | 3 | WAL 快查期間部分寫入後補寫成功，仍可能略過同筆診斷快照更新。依 X12 留 backlog。 |
| V053-5247d67-6 | Low | 已修 `8cb89bb78` | 0 | 現版零 client 直接返回，RX 快查不呼叫 holder 查詢。 |
| V053-20db01f-1 | High | 依裁決不處理 | 0 | X16 接受最後一次健康刷新至 OS 寫入之間的目錄變化。 |
| V053-20db01f-2 | High | 已修 `8cb89bb78` | 0 | 129 塊 `FF`、控制與後續 RX 的完整位元組、跨輪 FIFO 與配額回歸通過。 |
| V053-20db01f-3 | Low | 已修 `8cb89bb78` | 0 | 依 `rx_consumed` 增量計批，原本高報與漏報的回歸均通過。 |
| V053-8cb89bb-1 | High | 已修 `64c85f39a` | 0 | 實跑第 65 塊跨越 accept 的反例。新 client 只收到 greeting，之後入列的 `after` 正常交付。 |
| **V053-8cb89bb-2** | **High** | **未修** | **1** | 完全受阻的原 fixture 已綠。將 PTY 容量設為剛好 64 bytes，第 65 個舊 `R` 仍逃過清空並實際送出。見 B-1，同一問題只計一次。 |
| V053-8cb89bb-3 | Medium | 已修 `64c85f39a` | 0 | 新交握不經 `HubCmd`，兩個順序的 **producer** wake 增量確實為 0／1。等待觀測者仍能掩蓋錯誤期限，另以突變驗於 B-2。 |
| V053-8cb89bb-4 | Low | 未修 | 1 | mailbox 滿載且有延後控制時，仍可能先睡 10 ms 才續做。 |

## B 新發現

1. **X14**　正式路徑中，成功入列與關閉空視窗共用 `rx_order`。先入列時，到期且佇列非空會取得零等待；先關窗時，下一塊由 producer 喚醒。未找到永久漏尾塊的交錯。10 秒無 RX 測試通過。關窗回歸對錯誤等待時間的辨識仍有缺口，見 B-2。原生 30 秒閒置門檻仍為 FAIL。[入列](crates/sw-core/src/human_console/hub.rs:427) · [關窗與等待](crates/sw-core/src/human_console/hub.rs:727)
2. **X15**　零 client 直接返回；有 client 時，快速 holder 查詢由 `consume_rx` 觸發，每 50 ms 最多一次。無 RX、holder 開啟及 fallback 三種定向測試通過。fallback 維持逐塊喚醒，全機掃描沿用既有週期。[RX 快查](crates/sw-core/src/human_console/hub.rs:784) · [fallback](crates/sw-pal/src/console_pty/scan_gate.rs:299)
3. **X17**　控制前後共用每輪 64 塊配額；延後控制維持隊首。Telnet 跨輪 FIFO、完整線上位元組與新 client 歸屬均通過。PTY 掃描在可寫容量剛好耗盡時仍留下舊 Display。[配額處理](crates/sw-core/src/human_console/hub.rs:745) · [PTY 掃描](crates/sw-core/src/human_console/hub.rs:1465)

**定向實跑。** 下表 `$L` 為 `~/b-log/rust-refactor/exec/v053/bin/light-slot`。Rust 建置產物均位於指定的 `CARGO_TARGET_DIR`。兩支獨立驗證由 `heavy-slot serialwrap-v053 nice -n 10 python3 -` 從標準輸入建置，工作樹沒有寫入測試檔。

| 實際命令或測試執行檔 | 最後一行結果 |
|---|---|
| `$L cargo test --locked -p sw-core --features test-fakes --test console_hub` | `test result: ok. 42 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 2.37s` |
| `PYTHONDONTWRITEBYTECODE=1 $L python3 -m pytest -q -p no:cacheprovider tests/test_changelog_fragments.py tests/test_c6_trace_syscalls.py` | `13 passed in 2.32s` |
| `$L cargo test --locked -p sw-core --features test-fakes --lib wal::c6_health_cost` | `test result: ok. 7 passed; 0 failed; 0 ignored; 0 measured; 160 filtered out; finished in 0.00s` |
| `$L cargo test --locked -p sw-core --features test-fakes --test c6_rx_pipeline_counts -- --skip c6_full_rx_pipeline_counts` | `test result: ok. 2 passed; 0 failed; 0 ignored; 0 measured; 1 filtered out; finished in 1.89s` |
| 候選版容量反例 `review-cap64-e5wu9utj/check --test-threads=1` | `test result: FAILED. 0 passed; 1 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.04s` |
| X14 等待時間突變 `review-x14wait-x5jk88ey/check --test-threads=1` | `test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.04s` |

**V053-d22d3dc-1 [High] `hub.rs:1481` — 第 65 個舊 byte 在 peer scan 後送出。** 這是 V053-8cb89bb-2 尚未修完的邊界。使用已過 grace、沒有 holder 的 PTY，初始容量設為 `FakeIo::accept_n(64)`。在 5,950 ms 暫停 hub，入列 65 個單 byte `R` 及其後的 Control `C`，推進到 6,000 ms 掃描。第一輪剛好寫完 64 bytes，ring 為空，程式便跳過 `rx_after = rx_before`。第二輪把第 65 個 `R` 放回已無容量的端點。**實測掃描後待送 Display 為 1 byte；恢復可寫後收到 `R×65 + C`。預期為 0 byte、`R×64 + C`。** 現有回歸的兩端分別採無限容量與零容量，兩者都無法驗出這個邊界。[清空條件](crates/sw-core/src/human_console/hub.rs:1481) · [現有 fixture](crates/sw-core/tests/console_hub.rs:942) · [反例執行檔](~/.cache/serialwrap-cargo/solrev-v053-v053-rx-target/review-cap64-e5wu9utj/check)

修法是對每個符合清空條件的 PTY 記下掃描序號。跨輪處理界線內的舊 RX 時，保留非阻塞寫出的機會；遇到零進展就丟棄該筆及其後界線內尚未開始寫的 Display，保留 Control、已部分寫出的 front 與界線後的新 RX。以容量 0、64、無上限三端核對掃描後的 ring 與恢復可寫後的完整輸出，可同時守住清空與可寫端交付。

**V053-d22d3dc-2 [Medium] `console_hub.rs:797` — 靜默尾塊被錯排到 200 ms 後，關窗回歸仍通過。** 在候選版 hub 的獨立測試建置中，只將「視窗已到期且佇列非空」的等待值改為 200 ms。原封執行本輪關窗測試，結果仍是 **1 passed**。`c6_wait()` 會觀測已到期的 `wake_at`，由 settle tracker 呼叫 mux waker；這次喚醒不計入 producer 計數。因此「producer 增量為 0」與「最後收到 `tail`」能同時成立，即使 hub 選錯等待時間。首次突變建置因選到不同指紋的 `crossbeam_channel` 得到 `E0308`，改用候選測試記錄的依賴後取得上述結果。[新交握](crates/sw-core/tests/console_hub.rs:797) · [到期提示](crates/sw-core/src/human_console/hub.rs:828) · [mux 喚醒](crates/sw-core/src/human_console/hub.rs:846) · [觀測者執行 poke](crates/sw-pal/src/fakes/settle.rs:448) · [突變執行檔](~/.cache/serialwrap-cargo/solrev-v053-v053-rx-target/review-x14wait-x5jk88ey/check)

修法是在關窗交握放行後，由假 mux 記錄**該輪實際傳入的 timeout**。先入列分支須同時斷言 timeout 為零、producer wake 增量為零、`tail` 完整交付。先關窗分支保留增量為一的斷言。以相同 200 ms 突變確認前者轉紅。

**效能驗收。** 已從既有原始紀錄重算，未重跑 release 量測。以下為 `20db01f00 → 候選`。[起點 trace](/tmp/sw.MWKRTF/proof/trace-20db01f00.log) · [候選 trace](/tmp/sw.MWKRTF/proof/trace-candidate.log)

| 情境 | statx | access | futex 總數 | hub 喚醒 |
|---|---:|---:|---:|---:|
| 小塊／console 關 | 2658→2658 | 61→61 | 24243→22930 | 0→0 |
| 小塊／console 開 | 2658→2658 | 61→61 | 33540→32781 | 1024→1024 |
| 全尺寸／console 關 | 522→522 | 1→1 | **5651→5708，FAIL** | 0→0 |
| 全尺寸／console 開 | 522→522 | 1→1 | **8323→8407，FAIL** | 256→256 |

相對 `87ce7b229`，一個 READY session 閒置 30 秒的 hub 自願切換為 **150→151，FAIL／待裁決**；增加原因未定位。實際檢查剝符號檔案大小為 **6,191,280→6,195,320 bytes，增加 4,040 bytes**，通過 4 KiB 上限。[閒置原始結果](/tmp/sw.MWKRTF/proof/idle-results.json) · [建置與整包紀錄](/tmp/sw.MWKRTF/finish-variants-summary.log)

已逐筆 `git show` 核對 `267679af8`、`64c85f39a`、`d22d3dc6c`。區間沒有 merge、Python 測試檔、契約、oracle 或凍結鎖變更。最終 detached HEAD 為 `d22d3dc6c`，工作樹乾淨。審查者來源依本輪啟動紀錄為 Fable 未產出結論、pi 額度用盡後由 Codex 訂閱接手；指定 pi API 的獨立結論仍缺件。[本輪啟動紀錄](~/b-log/rust-refactor/exec/v053/chain-rx/rx-c6c/sol-8cb89bb78_d22d3dc6c.log:1)

## 既有碼待辦（不計入結論）

- Linux 與 Windows GNU 不帶 `test-fakes` 的 `check --tests` 各有 10 個既有診斷。本輪未重跑跨平台建置。[驗證紀錄](/tmp/sw.MWKRTF/finish-variants-summary.log)
- workspace 的 `default_cli_update_scope_cannot_bypass_foreign_daemon`、`handoff_then_successor_never_double_held` 在起點也失敗。[起點紀錄](/tmp/sw.I8xdGT/base-handoff.log)
- 早期失敗的 `m4_stop_with_running_handler_aborts_and_worker_exits`、`m4_nine_simultaneous_events_cap_at_eight_workers` 在最終整包通過。起點追加 100 次仍未重現這兩支，歸因待 J21 處理。[早期失敗](/tmp/sw.MWKRTF/initial-crates.log:4051) · [起點追加紀錄](/tmp/sw.MWKRTF/base-m4-repeats-summary.log)

## 對裁決的異議（不計入結論）

無。

結論：需修正