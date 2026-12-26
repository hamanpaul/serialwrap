> 審查者：gpt-6.2-astra（pi API，擁有者 2026-12-25 指定）

（pi API 額度用完，本次實際由 codex 訂閱的 gpt-6.2-astra 執行）

## A 前輪 finding 核對

| 編號 | 原嚴重度 | 狀態 | 累計未修輪數 | 說明 |
|---|---|---|---:|---|
| V053-2a61037-1 | Medium | 已修 `6cae9c3a6` | 0 | 首次保存失敗後，actor 保留隊首，由 tick 重送。定向測試通過。 |
| V053-2a61037-2 | High | 已修 `6cae9c3a6` | 0 | 首次檢查後，同名 tty 的列舉世代若改變，CLI 在寫入前拒絕，含 `--force`。 |
| V053-2a61037-3 | High | 已修 `6cae9c3a6` | 0 | `fc3565f99` 進一步移除重置 RPC。舊 RPC 的參數無法觸發重置。 |
| V053-2a61037-4 | High | 已修 `fc3565f99` | 0 | 共用 USB 在開啟 `authorized` 前即受檢查。寫入權限不足的定向案例保留完整 sudo CLI 命令與原 force 選擇。 |
| V053-2a61037-5 | Medium | 已修 `6cae9c3a6` | 0 | 無人開啟的 internal primary 可通過，有 holder 則拒絕。本輪也涵蓋以另一個名稱開啟的 holder。 |
| V053-2a61037-6 | Medium | 已修 `6cae9c3a6` | 0 | by-id 與世代持續相同且可讀時，回 `reenumerated:false`。中途讀取失敗的情形見 `V053-fc3565f-7`。 |
| V053-2a61037-7 | Medium | 已修 `6cae9c3a6` | 0 | Python 契約與 Rust 引擎沿用共同 fixture，必填欄位反向案例通過。 |
| V053-2a61037-8 | Low | 已修 `fc3565f99` | 0 | 三次重探測試沿用注入 `FakeUsb` 的 harness。該檔 10 項通過。 |
| V053-2a61037-9 | Medium | 依裁決不處理 | 2（裁決前） | 六個 `USB_RESET_*` 均屬 `cli_local`。C04 依 U8 交 `feature/v053-feat` 的 M6 處理。 |
| V053-2a61037-10 | Medium | 已修 `fc3565f99` | 0 | `device`、`event` 的 Rust-only 多寬度 golden 保留，`argparse_golden` 4 項通過。 |
| V053-e0764f6-1 | High | 已修 `fc3565f99` | 0 | 正式 executor 仍把交付回條放進立即回饋佇列。control 信箱滿載的交握測試通過。 |
| V053-e0764f6-2 | High | 已修 `fc3565f99` | 0 | `BridgeOpened` 採用時取得並保存重置用 USB 身分的路徑已移除。 |
| V053-e0764f6-3 | High | 已修 `fc3565f99` | 0 | 重置後由 CLI 等待重新列舉並查詢狀態，沒有依舊裝置表主動 attach 的呼叫。 |
| V053-e0764f6-4 | High | 已修 `fc3565f99` | 0 | holder 由 CLI 本次掃描。原 actor 信箱漏收快照後沿用舊值的路徑已移除。 |
| V053-e0764f6-5 | Medium | 已修 `fc3565f99` | 0 | `"1000"` 等共同案例在 schema 與 `rule_set` 均通過。超長字串見 `V053-fc3565f-8`。 |
| V053-e0764f6-6 | Medium | 已修 `fc3565f99` | 0 | 已送達引擎的事件於保存重試時沿用首次啟停決定，兩種啟停次序均通過。 |
| V053-fc3565f-1 | High | 已修 `c05913763` | 0 | 原反例使用 loopback **TCP** 轉送。現在有無 force 均拒絕且零寫入。新增的 Unix 對端驗證仍可誤認轉送程序，見 B-1。 |
| V053-fc3565f-2 | High | 已修 `c05913763` | 0 | 首次及寫入前均核對 `attached_real_path`。session 穩定指向 A、by-id 穩定指向另一個 tty B 的原反例已擋下。 |
| V053-fc3565f-3 | High | 已修 `c05913763` | 0 | holder 掃描改對目標與 fd 取 metadata，再以 `same_tty` 比對。另一個名稱指向同 inode 時，測試回 `USB_RESET_BUSY` 且零寫入。 |
| V053-fc3565f-4 | High | 已修 `c05913763` | 0 | `FLASHING` 已納入忙碌判定。flasher 只開 `ttyMCU`、實體 tty 只由 daemon 持有時，無 force 仍拒絕且零寫入。 |
| V053-fc3565f-5 | Medium | 已修 `c05913763` | 0 | STALL 保存失敗、恢復事件排在其後時，兩筆各自保留首次決定。新增案例經 actor 佇列，逐一核對兩條規則的 `match_recorded` 與 `fire_completed` 次數。 |
| V053-fc3565f-6 | Low | 未修 | 2 | `/proc/<pid>/fd` 的權限錯誤仍回 `USB_RESET_UNAVAILABLE`，未進入完整 sudo 命令的格式化分支。 |
| V053-fc3565f-7 | Low | 未修 | 2 | 輪詢仍將任何 `inspect` 錯誤設為 `absent=true`。暫時讀不到 `devnum` 後恢復可讀，仍可能誤報重新列舉。 |
| V053-fc3565f-8 | Low | 未修 | 2 | 兩個時間欄位的 schema 仍無 4,300 位上限，Rust 整數解析仍拒絕 4,301 位數字字串。 |

## B 新發現

1. **U1 通過。** 已核對正式 daemon 分派、manager、actor、RPC schema 與錯誤碼。重置只由明確的 CLI 子命令進入。六個保留碼的介面均為 `cli_local`，daemon 定向測試 9 項通過。[錯誤碼契約](contracts/error_codes.yaml:1352)
2. **U2～U4 仍有一項擋放行。** attached tty 矛盾、別名 holder、`FLASHING` 與 TCP 轉送的原反例均已擋住。Unix socket 轉送遇到跨主機 PID 數字相同時，新增的身分核對仍會放行，詳見 B-1。
3. **U7 的回條與排隊決定通過。** 正式 daemon 直接註冊 Event Engine，manager 先送 `prepare_session_event` 固定決定，再經立即回饋佇列確認交付。兩種啟停次序的 handler 次數均通過。時間欄位的共同案例亦通過，保留 A 表所列 4,301 位邊界差異。[正式註冊](crates/sw-daemon/src/daemon_main.rs:1653) · [正式 executor](crates/sw-core/src/session_manager.rs:8058) · [handler 次數斷言](crates/sw-core/tests/event_engine.rs:739)

已逐一核對 `dc272c88e`（回歸測試）、`c05913763`（實作與測試）、`ce2ccb858`（中英文文件與 SKILL）。區間無 merge commit，無新增或修改的 Python 測試檔。審查結束時 detached HEAD 為 `ce2ccb858`，工作樹乾淨。執行紀錄顯示 Fable 未產出結論，pi 額度用完，本輪由 Codex 訂閱的 `gpt-6.2-astra` 執行。

**定向實跑共 66 項 Rust、4 項 Python 通過。** 下表 `light-slot` 的完整路徑為 `~/b-log/rust-refactor/exec/v053/bin/light-slot`。命令依序執行，Cargo 使用指定的 `CARGO_TARGET_DIR=~/.cache/serialwrap-cargo/solrev-v053-v053-docs-target`。pytest 正常載入 `conftest.py`。

| 實際命令 | 最後一行結果 |
|---|---|
| `light-slot cargo test --locked -p sw-cli --features test-fakes --test usb_reset_i233 --test argparse_golden` | `test result: ok. 20 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.04s`（同次 golden 另 4 passed） |
| `light-slot cargo test --locked -p sw-core --features test-fakes --test session_event_feedback_i233 --test event_engine --test transport_stall_wiring_p7` | `test result: ok. 10 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.01s`（同次 Event Engine 另 15 passed、滿載信箱 1 passed） |
| `light-slot cargo test --locked -p sw-pal --test usb_reset_i233` | `test result: ok. 7 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.00s` |
| `light-slot cargo test --locked -p sw-daemon --features test-fakes --test usb_reset_i233` | `test result: ok. 9 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.03s` |
| `PYTHONDONTWRITEBYTECODE=1 light-slot python3 -m pytest -p no:cacheprovider -q tests/test_usb_reset_contract_i233.py` | `4 passed in 0.31s` |

**V053-ce2ccb8-1 [High] `crates/sw-pal/src/usb_reset.rs:53` — Unix socket 轉送程序與遠端 daemon 的 PID 數字相同時，會重置 CLI 主機的板。**

repo 的 `remote --remote-socket` 支援以 Unix socket 作為轉送入口。設兩台主機各有相同 by-id、相同 tty 名稱的轉接器，遠端 COM0 為 `ATTACHED`，本機板空閒。若本機持有轉送 socket 的程序 PID 與遠端 `health.status.pid` 恰好相同，第 53 行的比較就會通過。接下來的 namespace 與 `root/dev/sys` 核對全都讀**本機該 PID**，查到的是轉送程序；它與 CLI 共用這些資源時，各項都相符。後續 `session.get_state` 仍來自遠端，`reset_attached` 卻使用本機 PAL。預期為 `USB_RESET_UNAVAILABLE`、零寫入；依正式分支推演，無 force 即可寫入本機板的 `authorized`。整段期間的端點、裝置與連結都可維持不變。本項為靜態反例，未建立 SSH 隧道或操作實體 USB。[Unix 轉送組裝](crates/sw-cli/src/remote_tunnel.rs:235) · [PID 與 namespace 核對](crates/sw-pal/src/usb_reset.rs:53) · [後續狀態查詢](crates/sw-cli/src/commands/usb_reset_cmd.rs:155) · [本機寫入入口](crates/sw-cli/src/commands/usb_reset_cmd.rs:188)

**確切修法。** 對提供重置判斷資料的 Unix RPC 連線核對核心 peer，並由可信的本機安裝或服務紀錄確認該 peer 確為 `serialwrapd` 實例。現行驗證另開空連線，應將身分核對綁定至實際回傳狀態的連線。無法證明時一律拒絕，含 `--force`。回歸案例應保留「peer PID 等於 health PID、namespace 與掛載全相同、peer 是轉送程序」這組輸入，分別斷言有無 force 都零寫入。現有反向測試只涵蓋 PID 缺失、不相等及 mount namespace 不同。[另開驗證連線](crates/sw-pal/src/usb_reset.rs:51) · [現有反向案例](crates/sw-cli/tests/usb_reset_i233.rs:249)

**V053-ce2ccb8-2 [Low] `crates/sw-cli/src/commands/usb_reset_cmd.rs:128` — 對不支援的 TCP 端點，CLI 可能先提示加 `--force`。** 若遠端回報的 by-id 在本機也存在，且本機對應 USB 有兩個序列埠，無 force 時會先回 `USB_RESET_SHARED`，列出本機埠並提示加 force。照提示重跑才會得到 TCP 不受支援的訊息。兩次都零寫入。將可單從 endpoint 判定的 TCP 拒絕移至解析完成後、本機拓樸查詢前，並測試多埠情境直接回 `USB_RESET_UNAVAILABLE`。[共用埠提前返回](crates/sw-cli/src/commands/usb_reset_cmd.rs:128) · [目前的端點檢查](crates/sw-cli/src/commands/usb_reset_cmd.rs:148)

## 既有碼待辦（不計入結論）

- 六個 Rust-only 錯誤碼的 C04 依 U8 留給 M6。Stage 3 黑箱 `device`／`event` help oracle 未在本輪修改。本次未重跑契約全檢或黑箱套件。
- 實作者回報的整包 Rust 兩項與 Python 七項基線失敗，本次未獨立重跑。實體 USB、真實 sudo 與重新列舉仍為 `BLOCKED-OWNER`。

## 對裁決的異議（不計入結論）

無。

結論：需修正