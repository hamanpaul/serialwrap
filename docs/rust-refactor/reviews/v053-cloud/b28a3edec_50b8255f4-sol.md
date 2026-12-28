> 審查者：gpt-6.2-astra（pi API，擁有者 2026-12-25 指定）

（pi API 額度用完，本次實際由 gpt-6.2-astra 執行）

## A 前輪 finding 核對

| 編號 | 原嚴重度 | 狀態 | 累計未修輪數 | 說明 |
|---|---|---|---:|---|
| V053-283725b-1 | Low | 已修 `0bde4d004` | 0 | 靜態確認 RELEASED 補寫失敗時，仍依 `commit_id` 發出含 session 與失敗原因的 WARNING。[補寫完成路徑](<crates/sw-core/src/session_core.rs:3633>) |
| V053-a5e414f-1 | Low | 已修 `2e0b4db3f`、`baa68bdfe` | 0 | 結果標記之後等待 prompt 的案例在 HEAD 通過，包含 prompt 遲到與被 log 蓋住。 |
| V053-643bfe3-1 | High | 已修 `3b579a016`、`b28a3edec` | 0 | 本次雙標記之外另有同路徑 digest 時，push、pull 均保留標記內的值。B-1 是板端把非 checksum 欄位也加上雙標記所致。 |
| V053-643bfe3-2 | High | 已修 `dba937712` | 0 | chunk 寫入失敗後，互動 shell 開啟 `set -e` 仍能執行下一行。 |
| V053-643bfe3-3 | Medium | 已修 `dba937712` | 0 | 折行回顯前的舊錯誤與回顯後的本次錯誤，HEAD 仍能區分。 |
| V053-643bfe3-4 | High | 已修 `70d705634` | 0 | 斷線不得越過先前輸入的案例通過，`rx_hold` 全檔 45 支通過。 |
| V053-643bfe3-5 | Medium | 已修 `848b90cea` | 0 | Python 假 DUT 實測通過，含引號或結果標記文字的檔名可走完本輪命令解析。 |
| V053-a3c202e-1 | High | 已修 `3b579a016`、`b28a3edec` | 0 | 同路徑 digest 放在命令回顯前或回顯中，HEAD 均通過。 |
| V053-a3c202e-2 | Medium | 已修 `3b579a016` | 0 | 原反例中，診斷引用命令前 32 字元，HEAD 仍回 `TRANSFER_PROBE_FAILED`。B-3 是本輪放寬 prompt 判定後新增的反例。 |
| V053-a3c202e-3 | Medium | 已修 `3b579a016`、`b28a3edec` | 0 | log 未換行就接上合法 checksum 時，HEAD 仍可驗證。 |
| V053-b28a3ed-1 | High | 已修 `3b0637add` | 0 | 真 shell 輸出 `<digest><TAB>-`，經正式 `pull_file` 驗證成功。 |
| V053-b28a3ed-2 | High | 已修 `3b0637add` | 0 | `set -e` 加 `readonly s=keep` 時，checksum 驗證成功，下一行 `ALIVE` 有執行。 |
| V053-b28a3ed-3 | High | 已修 `3b0637add` | 0 | `set -ex` 的真實輸出在結果標記處分批，後段晚 2 秒抵達，`pull_file` 仍成功。 |
| V053-b28a3ed-4 | Medium | 已修 `1feb14521` | 0 | `root@t:/tmp/permission denied# ` 接本次回顯、之後無輸出，HEAD 回 `TRANSFER_TIMEOUT`。 |

## B 新發現

1. **Checksum 取值。** push、pull 共用 `remote_md5`，RX 只接受本次前標記、32 位十六進位字元、後標記緊鄰的值。回顯、一般 RX log、特殊檔名、其他傳輸 ID 與標記遭插斷的案例通過。但板端會替 `md5sum` stdout 的**每一欄**加上本次標記。實測只印工具資訊、完全沒有 checksum 紀錄，`pull_file` 也能回成功，見 B-1。[正式入口](<crates/sw-core/src/file_transfer.rs:349>) · [RX 取值規則](<crates/sw-core/src/file_transfer/rx_match.rs:92>)
2. **三種互動 shell 與 `set -e`。** 在 dash、bash、BusyBox 1.36.1 ash 實跑產品產生的命令。正常檔案三者均印 `SW_XFER_MD5_42`。輸入檔不存在時，dash 印 `_44`，bash、ash 印 `_43`。將 `md5sum` 指向不存在的命令時，三者均印 `_169`，保留工具退出碼 127。九種組合都執行到下一行，該行讀到包裝命令的 `$?` 為 0。
3. **前輪四例與獨立反例。** Tab、`readonly s`、`set -x` 分批 RX、含錯誤關鍵字的 prompt 均已重跑通過。另以相同測試台替換本輪僅有的兩個產品檔，對照 `b28a3edec` 與 `50b8255f4`。下列三項都觀察到不同的正式入口回應。
4. **Actor 順序。** 本輪沒有修改 actor、信箱或 RX 分派路徑。`rx_hold` 全檔通過，未發現本輪新增等待或超車。先前 RPC 排在 console 登記前的問題列在既有碼待辦。

**實測紀錄。** 以下命令均由 `~/b-log/rust-refactor/exec/v053/bin/light-slot` 串行執行，Cargo 使用指定的 `solrev-v053-v053-final-target`。追加案例與起點產品碼透過記憶體唯讀掛載，未寫入工作樹。

| 版本與實際命令（省略共同的 `light-slot` 前綴） | 最後一行結果 |
|---|---|
| HEAD，`python3 -m pytest -q -p no:cacheprovider tests/test_bb_l15_fake_dut.py tests/test_changelog_fragments.py` | `9 passed in 0.23s` |
| 起點兩個產品檔，`cargo test -p sw-core --features test-fakes --test v053_final_bugs2 review_ -- --nocapture --test-threads=1` | `test result: ok. 2 passed; 0 failed; 0 ignored; 0 measured; 37 filtered out; finished in 0.04s` |
| HEAD，同一命令、同一組追加觀測 | `test result: ok. 2 passed; 0 failed; 0 ignored; 0 measured; 37 filtered out; finished in 0.04s`。兩支觀測節點執行成功；產品回應差異列於 B-1～B-3。 |
| Python 基線，`python3 -m pytest -q -p no:cacheprovider tests/test_bb_l15_fake_dut.py::test_review_python_first_column` | `1 passed in 0.19s` |
| 最終 HEAD 原始內容，`cargo test -p sw-core --features test-fakes --test v053_final_bugs2 --test rx_hold --test file_transfer_golden` | golden 4 支、`rx_hold` 45 支通過。最後一檔為 `test result: ok. 37 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 5.15s` |

**V053-50b8255-1 [High] `crates/sw-core/src/file_transfer/templates.rs:137` — 沒有 checksum 紀錄也能通過校驗。** 令板端工具成功退出，stdout 只有 `tool build <32-hex>`，其中 build 值恰與本機資料的 digest 相同。Python `_remote_md5` 實測回 `None`，起點 `pull_file` 回 `CHECKSUM_VERIFY_FAILED`，HEAD 卻回 `ok=true`。另一列先印 `build <其他 32-hex>`，下一行才印真正的 `<digest>  -`，Python 取得真正的 digest，HEAD 卻回 `CHECKSUM_MISMATCH`。兩例都不需要知道傳輸 ID。修法是在板端保留工具輸出的行界，只替**每行第一欄符合 Python checksum 格式**的候選加上本次雙標記；其餘欄位不可取得相同標記。將上述無有效紀錄、有有效紀錄兩列接到正式 `pull_file`，分別斷言校驗失敗與成功。[板端樣板](<crates/sw-core/src/file_transfer/templates.rs:137>) · [Python 第一欄規則](<sw_core/file_transfer.py:644>)

**V053-50b8255-2 [High] `crates/sw-core/src/file_transfer/templates.rs:137` — 唯讀且自訂的 `IFS` 會讓正確檔案校驗失敗。** 在互動 dash 依序執行 `set -e`、`readonly IFS=:`，對相同的正常檔案執行 checksum。起點 `pull_file` 成功，HEAD 回 `CHECKSUM_VERIFY_FAILED`，兩版都能執行下一行。`command unset IFS` 失敗後，未引用的命令替換仍按 `:` 分欄，標準的 `<digest>  -` 整段落入標記中。所附裁決沒有接受這項限制，實作者已寫入文件的 SPEC-GAP 仍須計入結論。修法是以雙引號及子 shell 的位置參數保存工具輸出與退出碼，依明確的行與空白邊界取欄，移除對 `unset IFS` 成功的依賴，並以 `readonly IFS=:` 驗證 digest、結果標記、下一行與既有命令長度門檻。[板端分欄](<crates/sw-core/src/file_transfer/templates.rs:134>) · [正式失敗回應](<crates/sw-core/src/file_transfer.rs:770>)

**V053-50b8255-3 [Medium] `crates/sw-core/src/file_transfer/rx_match.rs:112` — 診斷引用命令前若以 `>` 收尾，shell 錯誤會被報成逾時。** 使用出貨 BRCM prompt 規則，encoder probe 的 RX 為 `sh: syntax error in command> `、本次命令前 32 字元、`\r\n# `，沒有結果標記。起點回 `TRANSFER_PROBE_FAILED`，HEAD 回 `TRANSFER_TIMEOUT`。新條件讓 `command>` 滿足 prompt 規則，隨後把同一行的 `sh: syntax error` 一併切掉。修法是在套用「prompt 目錄含錯誤字樣」例外前，先保留具有明確 shell 診斷前綴的行，例如本例的 `sh: syntax error`。回歸測試應並列本例與 A 表最後一列的真 prompt，分別斷言兩個錯誤碼。[回顯起點判定](<crates/sw-core/src/file_transfer/rx_match.rs:108>) · [錯誤碼選擇](<crates/sw-core/src/file_transfer.rs:373>)

**審查範圍與身分。** 已逐筆 `git show` 核對 `fc8040347`、`1feb14521`、`3b0637add`、`778500aca`、`50b8255f4`，沒有 merge commit。`contracts/` 與 `tests/acceptance/` 無差異，最終 HEAD 與本機 `feature/v053-final` 同為 `50b8255f4`，工作樹乾淨。修改的 `tests/test_bb_l15_fake_dut.py` 已整檔實跑，並執行到 `bb_l15.py` 的新路徑。另一個修改的測試檔 `tests/contract_blackbox/test_bb_daemon_e2e.py` 依本項 brief 明文禁跑，只核對差異。指定的兩個 pi API 均已實際呼叫，OpenAI 回覆額度耗盡，Anthropic 回覆餘額不足，兩者退出碼皆為 1。本報告的獨立讀碼與實測由目前的 Codex 工作階段完成，**指定 pi API 的審查憑證仍缺**。

## 既有碼待辦（不計入結論）

- 沿用前輪已重現的 console 案例：`GetState` 排在 `Connected(c1)` 前，後續首筆 `Input(c1)` 可能因 `unknown_client` 被丟棄。本輪重跑既有 `rx_hold`，未另跑該追加反例或 timer 變體。
- 前輪留下的「輸入後立即斷線時非同步 TX 可能未送達」與「跨 session 的 RELEASED 紀錄歸屬」本輪未重驗。

## 對裁決的異議（不計入結論）

無。

結論：需修正