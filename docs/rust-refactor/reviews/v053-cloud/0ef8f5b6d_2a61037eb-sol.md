> 審查者：gpt-6.2-astra（pi API，擁有者 2026-12-25 指定）

（pi API 額度用完，本次實際由 codex 訂閱的 gpt-6.2-astra 執行）

## A 前輪 finding 核對

無。

## B 新發現

1. **T2 事件去重**：假時鐘的三次重探、收到 RX 後再次 STALL，以及重建 Event Engine 後的去重測試都通過。但首次寫入去重檔失敗，會讓整次 STALL 漏報，見第 1 項。
2. **T4／T6／T8 重置安全**：產品碼的重置入口只有明確的 `device.usb_reset` RPC，未發現監測或重探自動重置。仍有三條路徑可能重置錯板或略過使用中的保護，見第 2～4 項。
3. **測試是否碰到真實 `/sys`**：PAL 重置測試寫入臨時目錄，daemon RPC 測試使用記憶體替身。T2 actor 測試則會透過原生 PAL **唯讀查詢**主機 `/sys/class/tty/tty-A/device` 的路徑資訊。未發現測試寫入主機 `/sys`。見第 8 項。

已逐筆核對 `fb70a1d81`、`2a61037eb`，區間內沒有 merge commit。審查後工作樹乾淨。**指定模型的獨立審查仍缺**：本次實際呼叫 pi API，`gpt-6.2-astra` 回覆 `no credits remaining`，`claude-fable-5-2` 回覆 `credit balance is too low`。以下為本次直接核對的原始碼與實跑證據。

所有 pytest、Cargo 命令均依序經 `~/b-log/rust-refactor/exec/v053/bin/light-slot` 執行。Cargo 使用指定的 `CARGO_TARGET_DIR=~/.cache/serialwrap-cargo/solrev-v053-v053-docs-target`。

| 實際命令（省略上述 light-slot 前綴） | 最後結果 |
|---|---|
| `python3 -m pytest -p no:cacheprovider -q tests/test_usb_reset_contract_i233.py`，設 `PYTHONDONTWRITEBYTECODE=1`，正常載入 conftest | `2 passed in 0.29s` |
| `cargo test --locked -p sw-pal --test usb_reset_i233` | `test result: ok. 6 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.01s` |
| `cargo test --locked -p sw-core --features test-fakes --test transport_stall_wiring_p7 --test event_engine t2_` | `event_engine` 1 passed、9 filtered out。最後一行 `test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 7 filtered out; finished in 0.01s` |
| `cargo test --locked -p sw-daemon --features test-fakes --test usb_reset_i233` | `test result: ok. 4 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.03s` |
| `cargo test --locked -p sw-cli --test argparse_golden native_paths_match_python_3_12_golden` | 18 筆差異，1 failed，exit 101。最後一行 ``error: test failed, to rerun pass `-p sw-cli --test argparse_golden` `` |

另執行 `PYTHONDONTWRITEBYTECODE=1 python3 -m tools.contracts check`，輸出 `"ok":false`，六筆均為 C04。未執行完整 pytest、Docker、bundle 或實體 USB 測試。

**V053-2a61037-1 [Medium] 首次保存失敗會漏掉整次 STALL 通知。** Actor 在送出 `SessionEvent` 前已設 `transport_stall_warned=true`。若此時 runtime 目錄暫時寫滿，`atomic_write` 會在通知送入 matcher 前返回錯誤，observer 只記 WARNING。即使空間立刻恢復，後續三次零 RX 重探也不再送出事件。預期是這次 STALL 通知一次，實際為零次。應讓事件交付有獨立的待送狀態，保存失敗後可重試，成功後才去重。以首次寫入失敗、第二次成功且期間沒有 RX 的案例斷言 handler 恰執行一次。[session_core.rs:7666](crates/sw-core/src/session_core.rs#L7666) · [event_engine/mod.rs:423](crates/sw-core/src/event_engine/mod.rs#L423) · [event_engine/mod.rs:715](crates/sw-core/src/event_engine/mod.rs#L715)

**V053-2a61037-2 [High] tty 名稱被重用時，PAL 可能正確鎖住另一塊板的 `authorized`。** 假設 COM0 綁板 A，快照記錄 `/dev/ttyUSB0`。若 A 已拔除、板 B 取得相同 tty 名稱，而 watcher 尚未更新 COM0，對 COM0 下 `usb-reset --force` 時，PAL 會從現在的 tty 解析出 B 的 busid。actor 比較的兩側都是 `/dev/ttyUSB0`，後續 inode 核對也只證明預開的 B 沒被替換。預期應在寫入前拒絕，實際路徑允許切換 B。應將 attach 時取得的裝置身分或列舉世代帶入 reset 預檢，以 PAL 即時解析結果核對；無法證明仍是 A 就中止。用假拓樸在 watcher 更新前重用同一 tty，斷言 B 的寫入數為零。[session_manager.rs:9611](crates/sw-core/src/session_manager.rs#L9611) · [session_core.rs:4115](crates/sw-core/src/session_core.rs#L4115) · [usb_posix.rs:145](crates/sw-pal/src/device_source/usb_posix.rs#L145)

**V053-2a61037-3 [High] RPC 的 `"force":"false"` 會啟用強制重置。** 契約定義 `force` 為布林，但正式入口用 `p.truthy("force")`。對 READY 的 COM0 傳 `{"selector":"COM0","force":"false"}`，非空字串會解成真，因而通過 READY 與共用埠保護。應只接受 JSON 布林，省略時採 `false`，其他型別回 `INVALID_ARGS`。在 daemon RPC 測試斷言字串 `"false"`、`"true"` 與數字 `1` 均不 release、寫入數均為零。[service.rs:929](crates/sw-daemon/src/service.rs#L929) · [rpc_types.rs:372](crates/sw-proto/src/rpc_types.rs#L372) · [rpc_schema.json:8826](contracts/rpc_schema.json#L8826)

**V053-2a61037-4 [High] 權限不足時提供的 sudo 命令可直接略過 T6。** 一般使用者對 READY、有人使用或有第二個序列埠的裝置下不帶 `--force` 的命令時，權限預檢先返回直接寫 `authorized` 的 shell 命令。操作者照輸出執行，就會在未確認共用影響、未排空 session 的情況下重置裝置。若期間已換板，該命令也沒有預開 handle 的身分保障。應先完成 T6 判定，並讓提權入口重新驗證目標身分、相關 session 與明確 force，再由受保護的流程執行切換。補一個「共用裝置＋無寫權限＋無 force」案例，確認回覆不提供可直接切換的命令。[session_manager.rs:9624](crates/sw-core/src/session_manager.rs#L9624) · [session_manager.rs:9638](crates/sw-core/src/session_manager.rs#L9638) · [usb_posix.rs:166](crates/sw-pal/src/device_source/usb_posix.rs#L166)

**V053-2a61037-5 [Medium] 無人使用的 POSIX primary console 會使 STALL 救援一律要求 force。** 在單埠 Linux session 停於 `ATTACHED/TRANSPORT_STALL`、沒有前景命令也沒有人開 console 時，bridge 仍登記 `internal:true` 的 primary。`!self.human.consoles.is_empty()` 因此成立，預期可直接重置，實際回 `USB_RESET_BUSY`。現有 actor fixture 建立 bridge 時給 `sentinel: None`，避開了這個正式狀態。應依外部 holder 與實際 human 使用狀態判定，並分別測「只有未開啟的 primary」及「有人開著 primary」。[session_core.rs:4117](crates/sw-core/src/session_core.rs#L4117) · [console.rs:2226](crates/sw-core/src/session_core/console.rs#L2226) · [測試 fixture:652](crates/sw-core/tests/support/mod.rs#L652)

**V053-2a61037-6 [Medium] 成功回覆沒有證明裝置重新列舉。** reset 後的迴圈只檢查裝置表目前有相同 by-id、busid，未要求觀察到 reset 後的新世代。現有 daemon 成功測試正好提供反例：替身只增加計數、注入 prompt，裝置從未移除或重新出現，呼叫仍回 `recovered:true`。應在切換前記錄列舉基準，等待 PAL 或 watcher 證明目標完成本次重新列舉，再對該世代 attach。測試須控制列舉事件，分別斷言只保留舊快照不能成功、新世代 READY 才成功。[session_manager.rs:9685](crates/sw-core/src/session_manager.rs#L9685) · [usb_reset_i233.rs:13](crates/sw-daemon/tests/usb_reset_i233.rs#L13)

**V053-2a61037-7 [Medium] `SessionEventRule` schema 接受正式 RPC 必定拒絕的規則。** 新增的 Python 測試將只有 `schema_version`、`kind`、`pattern` 的物件判為有效。同一個物件交給 `event.rule_set`，正式驗證器會先因缺少 `owner` 回 `INVALID_RULE_SCHEMA`。應將共用必填欄位與限制納入 schema，以同一份完整規則測 schema 和 RPC，並逐項移除必要欄位，確認兩端一致拒絕。[rpc_schema.json:1294](contracts/rpc_schema.json#L1294) · [schema.rs:268](crates/sw-core/src/event_engine/schema.rs#L268) · [Python 契約測試:35](tests/test_usb_reset_contract_i233.py#L35)

**V053-2a61037-8 [Low] 新增 T2 測試會唯讀查主機 sysfs。** `CoreHarness::new` 保留 `NativeUsbTopology`；測試製造 STALL 時，既有診斷會用假 tty 的 basename 向預設根 `/sys` 查拓樸。這條路徑不呼叫 reset，也不寫入，但不符合文件所稱自動化測試只使用假 sysfs。可在該測試透過既有 `set_usb_topology` 注入替身，保留全部 T2 斷言。[T2 測試:164](crates/sw-core/tests/transport_stall_wiring_p7.rs#L164) · [session_core.rs:1394](crates/sw-core/src/session_core.rs#L1394) · [transport_stall.rs:271](crates/sw-core/src/transport_stall.rs#L271) · [usb_posix.rs:22](crates/sw-pal/src/device_source/usb_posix.rs#L22)

**V053-2a61037-9 [Medium] 六個新增錯誤碼使 C04 驗收失敗。** 現版將六碼宣告為已實作且可達，檢查器實跑卻對六碼全部回 `FAIL`。編排者 M6 已授權 Rust-only 錯誤碼的來源驗證。應依該裁決標記六碼並核對正式 Rust 輸出點，保留既有 Python 擷取判準，補上移除 Rust 引用即失敗的測試。[error_codes.yaml:1352](contracts/error_codes.yaml#L1352)

**V053-2a61037-10 [Medium] `device` 與 `event` 的父層 help 造成 18 筆 golden 失敗。** 兩個新子命令會出現在父層說明，兩群組各九種寬度與現行 Python 基準不同，定向測試 exit 101。應保留凍結的 Python golden，請編排者明確把 M5 的 Rust-only help 比對授權擴及這兩個群組，再對每個寬度比對 Rust 專屬預期。現有 M5 點名的是 `daemon`。[cli_spec.rs:106](crates/sw-cli/src/cli_spec.rs#L106) · [cli_spec.rs:1470](crates/sw-cli/src/cli_spec.rs#L1470) · [argparse_golden.rs:137](crates/sw-cli/tests/argparse_golden.rs#L137)

## 既有碼待辦（不計入結論）

無。

## 對裁決的異議（不計入結論）

無。

結論：需修正