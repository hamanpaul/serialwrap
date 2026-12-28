> 審查者：gpt-6.2-astra（pi API，擁有者 2026-12-25 指定）

（pi API 額度用完，本次實際由 gpt-6.2-astra 執行）

## A 前輪 finding 核對

| 編號 | 原嚴重度 | 狀態 | 累計未修輪數 | 說明 |
|---|---|---|---:|---|
| V053-283725b-1 | Low | 已修 `0bde4d004` | 0 | 靜態核對確認，RELEASED 補寫失敗仍按 `commit_id` 發出含 session 與原因的 WARNING。本輪未改該路徑。 |
| V053-a5e414f-1 | Low | 已修 `2e0b4db3f`、`baa68bdfe` | 0 | 情況表仍以結果標記之後是否看得到 prompt 決定額外等待。HEAD 的有回顯、無回顯與 prompt 被蓋住案例通過。 |
| V053-643bfe3-1 | High | 已修 `3b579a016`、`b28a3edec` | 0 | 正確 digest 之後出現另一筆同路徑 checksum，push、pull 都保留本次標記內的值。只印 digest 的板端格式也通過。 |
| V053-643bfe3-2 | High | 已修 `dba937712` | 0 | 原反例是 chunk 寫入失敗。HEAD 上的互動 dash、bash 開啟 `set -e` 後均能繼續執行下一行。B-2 是本輪 checksum 命令新引入的退出路徑。 |
| V053-643bfe3-3 | Medium | 已修 `dba937712` | 0 | 舊錯誤在折行回顯前、本次錯誤在折行回顯後，兩種輸入均得到預期錯誤碼。 |
| V053-643bfe3-4 | High | 已修 `70d705634` | 0 | HEAD 的斷線不得越過先前輸入案例通過，`rx_hold` 整檔 45 支通過。 |
| V053-643bfe3-5 | Medium | 已修 `848b90cea` | 0 | 實跑 Python 假 DUT 測試，含引號與結果標記文字的檔名可通過既有尾碼及本輪 checksum 命令。 |
| V053-a3c202e-1 | High | 已修 `3b579a016`、`b28a3edec` | 0 | 將另一筆同路徑 digest 放在完整回顯前，或插在回顯中，HEAD 的 push、pull 均成功。 |
| V053-a3c202e-2 | Medium | 已修 `3b579a016` | 0 | 無回顯、無結果標記，診斷引用命令前 32 字元時，HEAD 回 `TRANSFER_PROBE_FAILED`。引用尾段或整筆命令的提交案例也通過。 |
| V053-a3c202e-3 | Medium | 已修 `3b579a016`、`b28a3edec` | 0 | `[worker] online:` 不換行，直接接上本次 checksum 輸出，HEAD 仍可驗證成功。 |

## B 新發現

1. **Checksum 取值。** 正式 push、pull 共用 `remote_md5`。RX 只接受「本次前標記、32 個十六進位字元、本次後標記」緊鄰的值。回顯、一般 log、特殊檔名、不同傳輸 ID，以及標記中途被插斷的提交案例均通過。但板端組裝標記時漏掉了凍結 golden 已涵蓋的 Tab 分隔格式，見 B-1。[正式入口](./crates/sw-core/src/file_transfer.rs#L349) · [唯一取值規則](./crates/sw-core/src/file_transfer/rx_match.rs#L92)
2. **三種互動 shell 與 `set -e`。** 實跑 BusyBox 1.36.1 ash、dash、bash。正常檔案都印 `SW_XFER_MD5_42` 並執行下一行。檔案不存在時，ash、bash 印 `_43`，dash 的輸入重導向失敗印 `_44`，三者都繼續執行。找不到工具時印 `_169`，保留了退出碼 127。ash 內建 `md5sum`，清空 PATH 仍會成功，因此 ash 的 127 案例用 alias 指向確實不存在的命令。三種 shell 都重現了 B-2。
3. **前輪四例與獨立反例。** 前輪四個未結反例在 HEAD 均通過。另以相同斷言，經正式 `pull_file` 入口比較 `a3c202eb9` 與 `b28a3edec`。下列四個新反例在起點全部通過，在 HEAD 全部失敗。
4. **Actor 順序。** `61a7eff36` 讓已取出的 `ConsoleConnected` 先於 data lane 分派，連續連上的 console 因此能先登記。已取出的 data 仍維持 FIFO，尚在保留中的 RX 仍優先發布。將登記刻意移到收回保留 RX 之前，新增測試按預期轉紅。未發現本輪另加等待或造成新的輸入超車。RPC 排在登記前的既有缺口已在 HEAD 重現，列於待辦。[分派順序](./crates/sw-core/src/actor.rs#L987) · [登記前 RX 斷言](./crates/sw-core/tests/rx_hold.rs#L1326)

**V053-b28a3ed-1 [High] `crates/sw-core/src/file_transfer/templates.rs:133` — 板端用 Tab 分隔 checksum 欄位時，正確檔案會被拒絕。**

令 `md5sum` 成功輸出 `<正確 digest><TAB>-`。起點的 `pull_file` 成功，HEAD 回 `CHECKSUM_VERIFY_FAILED`。`${s%% *}` 只認 ASCII 空格，因此把 Tab 和 `-` 一起印進雙標記。Python 凍結 golden 明確接受 Tab 分隔，現有 golden 測試全綠也未涵蓋這段新板端轉換。修法是在板端依空白欄位邊界擷取 digest，保留 RX 端嚴格的雙標記規則，並把 Tab 案例從真 shell 接到 `pull_file` 驗證。[命令樣板](./crates/sw-core/src/file_transfer/templates.rs#L133) · [凍結 golden 第 1432 行](./contracts/golden/file_transfer.ndjson#L1432) · [Python 基線](./sw_core/file_transfer.py#L646)

**V053-b28a3ed-2 [High] `crates/sw-core/src/file_transfer/templates.rs:133` — 操作者已宣告 `readonly s` 時，校驗會結束互動 shell。**

依序執行 `set -e`、`readonly s=keep`、產品產生的 checksum 命令，再執行 `echo STILL_RUNNING`。起點在三種 shell 都校驗成功並印出下一行。HEAD 的子 shell 繼承 `s` 的唯讀屬性，賦值失敗，沒有結果標記，也沒有下一行。ash、dash 退出碼為 2，bash 為 1。正式 `pull_file` 同時由成功變為 `CHECKSUM_VERIFY_FAILED`。修法是用子 shell 自己的位置參數承接工具輸出與狀態，避免對繼承的具名變數賦值。回歸測試須同時斷言 digest、結果標記與下一行確實執行。[命令樣板](./crates/sw-core/src/file_transfer/templates.rs#L131)

**V053-b28a3ed-3 [High] `crates/sw-core/src/file_transfer/templates.rs:133` — `set -x` 的追蹤行能在 digest 到達前宣告成功。**

實際 dash 會先追蹤展開後的 `printf` 參數，該行已含完整 `SW_XFER_MD5_42`。將真實追蹤輸出在該行結尾切成兩批，第二批晚 2 秒抵達，仍在 10 秒傳輸期限內。起點成功，因為 digest 在追蹤 `echo` 成功標記前已經送出。HEAD 先認到追蹤行裡的成功標記，等 prompt 的 1 秒用完時仍沒有雙標記 digest，回 `CHECKSUM_VERIFY_FAILED`。這個輸入由 shell 自行產生，無須猜測隨機值。修法是在 checksum 子 shell 內、展開結果標記之前關閉 xtrace，保留父 shell 的設定，並以分批 RX 驗證。[命令樣板](./crates/sw-core/src/file_transfer/templates.rs#L133) · [結果標記判定](./crates/sw-core/src/file_transfer/result_mark.rs#L81) · [額外等待上限](./crates/sw-core/src/file_transfer.rs#L313)

**V053-b28a3ed-4 [Medium] `crates/sw-core/src/file_transfer/rx_match.rs:108` — prompt 的目錄名稱含錯誤關鍵字時，單純逾時會被報成 shell 錯誤。**

使用出貨的 BRCM prompt 規則，RX 只有 `root@dut:/tmp/permission denied# `、本次完整 encoder probe 回顯與換行，之後沒有輸出。起點回 `TRANSFER_TIMEOUT`；HEAD 回 `TRANSFER_PROBE_FAILED`。`line_before` 先在整段 prompt 內搜尋 `permission denied`，因而排除真正的回顯，隨後又把目錄名稱當成診斷。修法是先辨認緊接完整命令回顯的 prompt 範圍，將該範圍排除於診斷搜尋之外，並保留前輪「診斷引用命令」案例。[回顯判定](./crates/sw-core/src/file_transfer/rx_match.rs#L108) · [錯誤碼選擇](./crates/sw-core/src/file_transfer.rs#L373)

### 實測紀錄

已逐筆 `git show` 核對 `a3c202eb9..b28a3edec` 的 8 個提交，無 merge commit。`contracts/` 與 `tests/acceptance/` 無差異。下表命令均由指定的 `light-slot` 串行執行，Cargo 使用指定 target 目錄。追加案例與變異只作記憶體唯讀掛載。

| 版本與命令 | 最後結果 |
|---|---|
| HEAD，`python3 -m pytest -q -p no:cacheprovider tests/test_bb_l15_fake_dut.py tests/test_changelog_fragments.py` | `9 passed in 0.22s` |
| 三種 shell 觀測，`python3 -m pytest -s -q -p no:cacheprovider tests/test_bb_l15_fake_dut.py::test_review_shell` | `1 passed in 2.97s`。此節點核對正常與找不到工具的標記，並記錄各 shell 的 stdout、退出碼及下一行是否執行。 |
| 起點，`cargo test -p sw-core --features test-fakes --test v053_final_bugs2 review_ -- --nocapture` | `4 passed; 0 failed` |
| HEAD，同一組四個斷言 | `0 passed; 4 failed; 0 ignored; 0 measured; 34 filtered out; finished in 0.00s`，rc=101 |
| 登記超前變異，`cargo test -p sw-core --features test-fakes --test rx_hold held_rx_is_handled_before_a_console_is_registered` | `0 passed; 1 failed; 0 ignored; 0 measured; 44 filtered out; finished in 0.01s`。預期已發布 `abc`，實際為空。 |
| HEAD，`cargo test -p sw-core --features test-fakes --test rx_hold review_rpc_before_connected` | `0 passed; 1 failed; 0 ignored; 0 measured; 45 filtered out; finished in 0.01s`。丟棄原因為 `c1:unknown_client`。 |
| 還原 HEAD 內容，`cargo test -p sw-core --features test-fakes --test rx_hold --test v053_final_bugs2 --test file_transfer_golden` | golden 4 綠、`rx_hold` 45 綠。最後一檔為 `test result: ok. 34 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 4.92s`。 |

本輪修改的 `tests/test_bb_l15_fake_dut.py` 已整檔實跑，也執行到 `bb_l15.py` 的新解析路徑。`tests/contract_blackbox/test_bb_daemon_e2e.py` 依完整 brief 的明文禁跑範圍，只作靜態核對。最終 HEAD 為 `b28a3edec`，`git status --porcelain` 無輸出。

**審查者身分限制。** 本輪實際呼叫了 pi 的 `openai/gpt-6.2-astra` 與 `anthropic/claude-fable-5-2`，兩者均因 API 餘額不足退出。以上讀碼、測試與報告由目前的 Codex 工作階段完成，指定 pi API 的獨立審查憑證仍缺。

## 既有碼待辦（不計入結論）

- 合併 RX 正在發布時，依序排入 `GetState`、`Connected(c1)`、`Input(c1)`，HEAD 仍丟棄首筆輸入並記 `c1:unknown_client`。本輪已獨立重現。timer 到期的變體沒有實跑。
- 沿用前輪紀錄：輸入後立即斷線時，前一筆非同步 TX 可能未送達且無丟棄紀錄；跨 session 的 RELEASED 紀錄歸屬仍待裁決。兩者本輪均未重新驗收。

## 對裁決的異議（不計入結論）

無。

結論：需修正