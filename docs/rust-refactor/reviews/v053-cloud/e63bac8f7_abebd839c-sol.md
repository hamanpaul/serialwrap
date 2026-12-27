> 審查者：gpt-6.2-astra（pi API，擁有者 2026-12-25 指定）

（pi API 額度用完，本次實際由 codex 訂閱的 gpt-6.2-astra 執行）

## A 前輪 finding 核對

| 編號 | 原嚴重度 | 狀態 | 累計未修輪數 | 說明 |
|---|---|---|---:|---|
| V053-e63bac8-1 | Medium | 未修 | 1 | `ae945c647` 修好了直接拔除 DUT 的路徑，新增回歸也通過。但若 `session clear` 已開始排空，這時拔除 DUT，actor 只記下 `post_kind = Removed` 就返回，跳過唯一會送出 `ConsoleStopSerial` 的步驟。排空完成後 session 進入 `DETACHED`，hub 仍可持有或重開 COM22。這是同一個未完全修復的 finding。 [停止中的提前返回](crates/sw-core/src/session_core.rs:2794) · [被跳過的 Phase 1](crates/sw-core/src/session_core.rs:2863) · [serial 撤銷條件](crates/sw-core/src/session_core/console.rs:2432) · [Removed 收尾](crates/sw-core/src/session_core.rs:9303) |
| V053-e63bac8-2 | Medium | 已修 `ae945c647` | 0 | 新 hub 開埠與兩個公開清單共用 `serial_console_for`。定向測試從 `session.bind` 驗到 `COM20` 與 `\\.\COM20` 雙向改綁均重開 COM22，改綁異板則開 COM24；歧義案例沒有開埠。 [解析器](crates/sw-core/src/session_manager.rs:2868) · [公開入口回歸](crates/sw-daemon/tests/i393_lifecycle.rs:68) |
| V053-e63bac8-3 | Low | 未修 | 1 | Linux 仍將原生十秒案例標為 `ignored`，`cargo_ignored.json` 仍缺其 node ID。 [原生案例](crates/sw-pal/tests/i393_native.rs:8) · [CI 登記檔](scripts/ci/cargo_ignored.json) |
| V053-e63bac8-4 | Low | 未修 | 1 | 新測試確認了 hub 收到注入的拒絕原因。原 O5 測試對公開清單仍只要求 `error` 非空，預設的「console 尚未開啟」仍能通過。 [新測試讀取 hub 狀態](crates/sw-daemon/tests/i393_lifecycle.rs:49) · [公開清單斷言](crates/sw-daemon/tests/windows_console_native.rs:719) |

## B 新發現

1. **O2，peer 長時間未開。** 本輪沒有改動顯示資料的排隊與寫入。每個 console 的 ring 上限為 1 MiB，Windows writer 以 `try_send` 投遞，容量為 64 塊、每塊最多 4 KiB。假 serial console 持續寫入逾時時，另一個 TCP console 仍收到完整 1 MiB 輸出。原生 Windows 十秒案例本輪未實跑。 [容量上限](crates/sw-proto/src/constants.rs:145) · [Windows writer](crates/sw-pal/src/console_com0com/windows.rs:35) · [定向案例](crates/sw-core/tests/i393_com0com_keep.rs)
2. **O3、O4，handle 釋放與重開。** 直接拔除、同板改名、異板改綁、明確關閉及 shutdown 的定向測試均通過。阻擋放行的是 A-1 的交錯順序：COM22 首次開啟失敗 → `session clear` 開始排空 → 在 worker 回條前拔除 DUT → 釋出 COM22 → 推進重試期限。依程式路徑，預期開埠零次，實際仍會呼叫 factory。此交錯為靜態核對；新增測試只實跑了直接拔除。修法是在 actor 接受該 DUT 的 `Removed` 時、合併既有 stop 或提前返回之前撤銷 serial 世代，保留既有 flash 延後處理規則。回歸測試應停住 drain 回條，分別斷言已開 handle 關閉、退避中的開埠次數不再增加。 [裝置事件入口](crates/sw-core/src/session_core.rs:1932) · [排空不關 console client](crates/sw-core/src/session_manager.rs:8822) · [直接拔除測試](crates/sw-daemon/tests/i393_lifecycle.rs:44)
3. **重開退避。** 未發現忙迴圈。開埠失敗後依序等待 1、2、4、8、16、30 秒，之後維持 30 秒；成功會清除期限及失敗計數。A-1 影響的是離線後的重開資格。 [退避計算](crates/sw-core/src/human_console/hub.rs:1083) · [期限檢查](crates/sw-core/src/human_console/hub.rs:1098)

**V053-abebd83-1 [Low]** [hub.rs:762](crates/sw-core/src/human_console/hub.rs:762) — **正常拔除 DUT 會把健康的 COM22 記成 I/O 失敗。** 定向實跑中，COM22 成功開啟後只移除 DUT，沒有對 console 注入 I/O 錯誤。實際日誌先印 `serial console 關閉（com=COM0 port=COM22）`，隨即又印 `serial console I/O 失敗（com=COM0 port=COM22）：console I/O 中斷或裝置消失`。原因是 `remove_client(id, true)` 同時表示「通知 actor」與「登記 I/O 失敗」。應分開表達移除原因與通知需求：DUT 移除時關閉 handle、通知 actor、取消退避；只有 console 自身 I/O 失敗才呼叫 `serial_failed`。 [移除分支](crates/sw-core/src/human_console/hub.rs:905) · [WARNING 輸出](crates/sw-core/src/human_console/hub.rs:1094)

**定向驗證。** 以下依序使用指定的 `light-slot` 與 `CARGO_TARGET_DIR=~/.cache/serialwrap-cargo/solrev-v053-v053-feat-target`。本輪沒有新增或修改 Python 測試檔；另實跑了 changelog fragment 測試。

| 實際命令 | 最後一個非空輸出行 |
|---|---|
| `light-slot cargo test -p sw-daemon --features test-fakes --test i393_lifecycle` | `test result: ok. 3 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.32s` |
| `light-slot cargo test -p sw-core --features test-fakes --test i393_com0com_keep --test console_hub` | `test result: ok. 5 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.00s`（同一命令的 `console_hub` 另有 27 passed） |
| `light-slot cargo check -p sw-daemon -p sw-core --tests --target x86_64-pc-windows-gnu` | ``Finished `dev` profile [unoptimized + debuginfo] target(s) in 0.06s`` |
| `light-slot cargo check -p sw-daemon -p sw-core --tests --target x86_64-pc-windows-gnu --features test-fakes` | ``Finished `dev` profile [unoptimized + debuginfo] target(s) in 0.05s`` |
| `PYTHONDONTWRITEBYTECODE=1 light-slot python3 -m pytest -q -p no:cacheprovider tests/test_changelog_fragments.py` | `1 passed in 0.22s` |
| `light-slot cargo test -p sw-daemon --features test-fakes --test i393_lifecycle o3_o4_removed_dut -- --nocapture` | `test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 2 filtered out; finished in 0.32s` |

已逐筆核對 `e63bac8f7..abebd839c` 的四個 commit。範圍內沒有 merge commit 或指定凍結檔變更，工作樹最後乾淨。起點三項回歸皆紅可由實作者的強制重編日誌追溯；本次獨立實跑的是修後版本。完整 crate、release 體積與原生 Windows COM 驗收均未在本輪執行。 [起點重編與三項失敗斷言](~/b-log/rust-refactor/exec/v053/chain-feat/f-393/round-2.log:10083)

**審查者資格未完成。** 已透過 pi 分別呼叫 `openai/gpt-6.2-astra` 與 `anthropic/claude-fable-5-2`，兩者均因 API 額度不足退出。本報告為本機唯讀審查與定向測試結果，未取得指定 pi API 模型簽核。

## 既有碼待辦（不計入結論）

無。

## 對裁決的異議（不計入結論）

無。

結論：需修正