> 審查者：gpt-6.2-astra（pi API，擁有者 2026-12-25 指定）

（pi API 額度用完，本次實際由 gpt-6.2-astra 執行）

## A 前輪 finding 核對

已核對下表所列修正 commit 均為 `ddb3a7e89` 的祖先。前輪唯一仍開啟的 High `V053-d35caa1-1`，本輪以同一組測試在修正前重現、在修正後通過。

| 編號 | 原嚴重度 | 狀態 | 累計未修輪數 | 說明 |
|---|---|---|---:|---|
| V053-283725b-1 | Low | 已修 `0bde4d004` | 0 | RELEASED 紀錄補寫失敗的告警測試通過，含 session 與底層錯誤。 |
| V053-a5e414f-1 | Low | 已修 `2e0b4db3f`、`baa68bdfe` | 0 | 結果先到、prompt 遲到或被 log 蓋住的案例通過。 |
| V053-643bfe3-1 | High | 已修 `3b579a016`、`b28a3edec` | 0 | 段外 digest 不影響取值，段內兩個不同 digest 仍被拒絕。 |
| V053-643bfe3-2 | High | 已修 `dba937712` | 0 | `set -e` 下 chunk 失敗後，互動 shell 仍執行下一行。 |
| V053-643bfe3-3 | Medium | 已修 `dba937712` | 0 | 折行回顯之前的舊錯誤與本次命令診斷可區分。 |
| V053-643bfe3-4 | High | 已修 `70d705634` | 0 | `disconnect_does_not_overtake_the_input_before_it` 通過，`rx_hold` 共 45 支通過。 |
| V053-643bfe3-5 | Medium | 已修 `848b90cea` | 0 | Python 假 DUT 整檔通過，含標記文字、引號與特殊字元的檔名仍受測。 |
| V053-a3c202e-1 | High | 已修 `3b579a016`、`b28a3edec` | 0 | 回顯之前或之中的同路徑 digest 均被排除。 |
| V053-a3c202e-2 | Medium | 已修 `3b579a016` | 0 | shell 診斷引用命令片段時，仍回 `TRANSFER_PROBE_FAILED`。 |
| V053-a3c202e-3 | Medium | 已修 `3b579a016`、`b28a3edec` | 0 | 未換行的 log 緊接本次起始標記與合法 digest，傳檔成功。 |
| V053-b28a3ed-1 | High | 已修 `3b0637add` | 0 | 真 shell 印出 `<digest><TAB>-`，正式 `pull_file` 成功。 |
| V053-b28a3ed-2 | High | 已修 `3b0637add` | 0 | `set -e` 加 `readonly s=keep` 時，checksum 與後續命令均成功。 |
| V053-b28a3ed-3 | High | 已修 `3b0637add` | 0 | `set -ex` 且後段輸出晚兩秒的案例通過。 |
| V053-b28a3ed-4 | Medium | 已修 `1feb14521` | 0 | prompt 目錄含 `permission denied`、之後無結果，仍回 `TRANSFER_TIMEOUT`。 |
| V053-50b8255-1 | High | 已修 `66a4cc1b6` | 0 | 單有 `tool build <digest>` 時拒絕，另有合法 checksum 行時成功。 |
| V053-50b8255-2 | High | 已修 `66a4cc1b6` | 0 | `readonly IFS=:` 加 `set -e` 的三種輸入，在 dash、bash、ash 均執行到下一行。 |
| V053-50b8255-3 | Medium | 已修 `7395d1055` | 0 | `sh:` 診斷含 prompt 字元及命令片段時，push、pull 均回 `TRANSFER_PROBE_FAILED`。 |
| V053-ebec37d-1 | High | 已修 `02200733b` | 0 | `SW_XFER_MD5_MODE=stdin` 後的合法 digest 可讀取。 |
| V053-ebec37d-2 | Medium | 已修 `02200733b` | 0 | 檔名含舊標記、digest 無尾端換行時，真正的結果到達即完成。 |
| V053-0220073-1 | High | 已修 `27ef65aee` | 0 | `SW_XFER_MD5_64BIT` 檔名與工具尾註的正式入口案例通過，也重跑了 Python `_remote_md5` 對照。 |
| **V053-d35caa1-1** | **High** | **已修 `ddb3a7e89`** | **0** | 同一個 `/etc/SW_XFER_MD5_42`、兩段 UART log、真正結果延至第 3 秒的 `pull_file` 案例，在 `518a79c38` 失敗；HEAD 傳檔成功，且假時鐘恰為第 3 秒。 |

## B 新發現

1. **起始與結果標記均使用本次隨機值。** 正式 push、pull 各取一次 `ids.hex(8)`。板端輸出 `SW_ft-<hex>=` 與 `SW_<hex>_<狀態值>`；完成判定與 digest 取值共用 `checksum_output`。`ANY_STATUS` 只喚醒等待者，舊固定文字 `SW_XFER_MD5_42` 無法單獨完成正式 checksum。[push 入口](crates/sw-core/src/file_transfer.rs:423) · [pull 入口](crates/sw-core/src/file_transfer.rs:716) · [完成判定](crates/sw-core/src/file_transfer.rs:280) · [取值](crates/sw-core/src/file_transfer/rx_match.rs:99)
2. **一般回顯、折行及前輪兩段 log 的反例均通過。** 兩處引號都移到八位隨機值正中間。shell 執行後會串回完整標記，命令回顯則保留中間的引號。逐字比較樣板，移動引號沒有增加命令長度。正式入口的兩支回歸與列舉插入點的單元測試，在修正前共三支紅燈，HEAD 共三支綠燈。[板端樣板](crates/sw-core/src/file_transfer/templates.rs:133) · [push／pull 插入點測試](crates/sw-core/tests/v053_final_bugs2.rs:1172) · [第 3 秒反例](crates/sw-core/tests/v053_final_bugs2.rs:1199)
3. **checksum 的固定標記特例已移除。** `ResultMarks::checksum` 只接收傳輸 ID，`checksum_output` 已刪除「候選前一個非空白字元是雙引號」的判斷。其他階段仍使用原有規則。區間內 `contracts/` 與 `tests/acceptance/` 均無差異。[標記解析與分派](crates/sw-core/src/file_transfer/result_mark.rs:93)
4. **前輪案例已在 HEAD 重跑。** 涵蓋 RELEASED 告警、斷線順序、正式傳檔入口、Python 假 DUT、golden 與三種互動 shell。逐筆 `git show` 核對 `518a79c38`、`ddb3a7e89`，區間無 merge commit。審查結束時 `git status --short` 無輸出。

**NO FINDINGS**

下表 Cargo 與 pytest 均依序經指定 `light-slot` 執行，Cargo 使用指定的 `solrev-v053-v053-final-target`。表中 `core` 代表命令前綴 `cargo test --locked -p sw-core --features test-fakes`。修正前後對照以唯讀記憶體掛載切換來源，保留同一份回歸測試。

| 版本 | 實際命令（省略 `light-slot`） | 最後一行結果 |
|---|---|---|
| HEAD | `python3 -m pytest -q -p no:cacheprovider tests/test_bb_l15_fake_dut.py tests/test_changelog_fragments.py` | `9 passed in 0.16s` |
| HEAD | `core --test rx_hold --test v053_final_bugs2 --test file_transfer_golden` | golden 4 支、`rx_hold` 45 支通過。末行 `test result: ok. 43 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 5.11s` |
| HEAD | `core --test v053_final_bugs g6_failed_release_row_restore_warns` | `test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 40 filtered out; finished in 0.03s` |
| HEAD | `core --lib file_transfer::` | `test result: ok. 9 passed; 0 failed; 0 ignored; 0 measured; 332 filtered out; finished in 0.25s` |
| `518a79c38` → HEAD | `core --test v053_final_bugs2 j5_echo_broken` | 修正前兩支均失敗，末行 ``error: test failed, to rerun pass `-p sw-core --test v053_final_bugs2` ``。HEAD 為 `test result: ok. 2 passed; 0 failed; 0 ignored; 0 measured; 41 filtered out; finished in 1.11s` |
| `518a79c38` → HEAD | `core --lib echo_never_contains_the_checksum_marks` | 修正前一支失敗，末行 ``error: test failed, to rerun pass `-p sw-core --lib` ``。HEAD 為 `test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 340 filtered out; finished in 0.25s` |
| HEAD | `cargo test --locked -p sw-daemon --features test-fakes --test c2_regex_compile_once c2_file_transfer_reuses_profile_prompt` | `test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 9 filtered out; finished in 0.03s` |

另以 `python3 -B -` 驅動 dash、bash、BusyBox ash。依可讀檔、缺檔、工具回 127 的順序，dash 的結果標記為 `42／44／169`，bash 與 ash 均為 `42／43／169`，九次下一行均印出 `ALIVE 0`。同次執行的 Python 基線末行為 `Python _remote_md5 62d25eccbf6cbccf192409ac2e2f1829`。

**驗證限制。** `tests/contract_blackbox/test_bb_daemon_e2e.py` 的整檔 pytest 受完整 brief 明文禁止。本輪直接呼叫改到的 `DaemonAttachableTarget._execute_target_command`，普通路徑及含空白路徑的回應均逐位元組符合預期（2/2）。此項僅驗證假板函式，daemon E2E 未實跑。[變更函式](tests/contract_blackbox/test_bb_daemon_e2e.py:157)

**審查身分。** 本輪 pi 呼叫紀錄顯示 `openai/gpt-6.2-astra` 回覆 `no credits remaining`；另行呼叫 `anthropic/claude-fable-5-2` 也收到 `credit balance is too low`。本報告的讀碼與實測由編排器轉接的 Codex 工作階段完成，未取得指定模型經 pi API 出具的獨立審查結果。

## 既有碼待辦（不計入結論）

沿用前輪的首筆 console 輸入、立即斷線時的非同步 TX、跨 session 的 RELEASED 歸屬，以及 `mv`／chunk 固定標記遭回顯干擾的疑慮。本輪未另行判定這些項目。

## 對裁決的異議（不計入結論）

無。

結論：可放行