> 審查者：gpt-6.2-astra（pi API，擁有者 2026-12-25 指定）

（pi API 額度用完，本次實際由 codex 訂閱的 gpt-6.2-astra 執行）

## A 前輪 finding 核對

| 編號 | 原嚴重度 | 狀態 | 累計未修輪數 | 說明 |
|---|---|---|---:|---|
| V053-2a61037-1 | Medium | 已修 `6cae9c3a6` | 0 | 首次保存失敗後保留隊首，由 tick 重送。本輪未改 actor。 |
| V053-2a61037-2 | High | 已修 `6cae9c3a6` | 0 | 同名 tty 在寫入前換了列舉世代時仍拒絕，含 `--force`。本輪 CLI 案例通過。 |
| V053-2a61037-3 | High | 已修 `6cae9c3a6` | 0 | `fc3565f99` 後續移除重置 RPC。本輪 daemon 定向測試 9 項通過。 |
| V053-2a61037-4 | High | 已修 `fc3565f99` | 0 | 共用埠先於寫入檢查，權限錯誤保留完整 sudo 命令與原 force 選擇。 |
| V053-2a61037-5 | Medium | 已修 `6cae9c3a6` | 0 | 空 primary 可通過，有 holder 會拒絕。本輪 CLI 案例通過。 |
| V053-2a61037-6 | Medium | 已修 `6cae9c3a6` | 0 | by-id 與列舉身分維持相同且可讀時，回 `reenumerated:false`。 |
| V053-2a61037-7 | Medium | 已修 `6cae9c3a6` | 0 | Rust 與 Python 沿用共同 fixture。本輪 Python 契約測試 4 項通過。 |
| V053-2a61037-8 | Low | 已修 `fc3565f99` | 0 | 三次重探沿用注入 `FakeUsb` 的測試，本輪未改。 |
| V053-2a61037-9 | Medium | 依裁決不處理 | 2（裁決前） | 六個 `USB_RESET_*` 為 `cli_local`，C04 依 U8 交 M6。 |
| V053-2a61037-10 | Medium | 已修 `fc3565f99` | 0 | `device`、`event` 的 Rust-only 多寬度 golden 與比較測試均未變。 |
| V053-e0764f6-1 | High | 已修 `fc3565f99` | 0 | 正式 executor 的交付回條仍走立即回饋佇列。 |
| V053-e0764f6-2 | High | 已修 `fc3565f99` | 0 | `BridgeOpened` 已移除保存重置用 USB 身分的流程。 |
| V053-e0764f6-3 | High | 已修 `fc3565f99` | 0 | 重置後只輪詢與查詢 session 狀態。CLI 測試保留禁止送出 attach RPC 的斷言。 |
| V053-e0764f6-4 | High | 已修 `fc3565f99` | 0 | CLI 在本次執行中掃描 holder。 |
| V053-e0764f6-5 | Medium | 已修 `fc3565f99` | 0 | 一般數字字串沿用 schema 與 `rule_set` 共同案例。超長字串另見 `V053-fc3565f-8`。 |
| V053-e0764f6-6 | Medium | 已修 `fc3565f99` | 0 | 保存重試沿用事件首次啟停決定，相關實作與測試均未變。 |
| V053-fc3565f-1 | High | 已修 `c05913763` | 0 | loopback TCP 仍拒絕。本輪進一步把拒絕移到 `session.list` 之前。 |
| V053-fc3565f-2 | High | 已修 `c05913763` | 0 | 初次及寫入前均核對 attached tty。兩個 tty 不同的 CLI 案例通過。 |
| V053-fc3565f-3 | High | 已修 `c05913763` | 0 | 以另一個路徑開啟同一 tty 的 holder 仍被辨識，測試確認零寫入。 |
| V053-fc3565f-4 | High | 已修 `c05913763` | 0 | `FLASHING` 且實體 tty 只由 daemon 持有時，無 force 仍拒絕，測試確認零寫入。 |
| V053-fc3565f-5 | Medium | 已修 `c05913763` | 0 | 排隊的 STALL 與恢復事件各自保留首次決定，兩條規則的 handler 次數斷言均未變。 |
| V053-fc3565f-6 | Low | 已修 `6512bc83a` | 0 | 掃描 fd 確實收到 `PermissionDenied` 時，兩種 force 選擇均回完整 sudo 命令並零寫入。 |
| V053-fc3565f-7 | Low | 已修 `6512bc83a` | 0 | 原反例中 `devnum` 暫時讀取失敗再恢復，本輪實跑回 `reenumerated:false`。選填 `serial` 的另一條路徑列於既有碼待辦。 |
| V053-fc3565f-8 | Low | 未修 | 3 | schema 未限制 4,301 位數字字串，Rust 整數解析仍拒絕。依 U13 列 Low。 |
| V053-ce2ccb8-1 | High | 已修 `6512bc83a` | 0 | peer 與 health PID 相同、namespace 與掛載皆相同，但 exe 為 `ssh` 或 `socat` 時，有無 force 均零寫入。首次通過後換成 `socat` 也被第二次核對擋下。 |
| V053-ce2ccb8-2 | Low | 已修 `6512bc83a` | 0 | TCP 加本機雙埠的原反例直接回 `USB_RESET_UNAVAILABLE`，輸出不含 `--force`，零寫入。 |

## B 新發現

1. **U10 通過。** 正式 `device usb-reset` 路徑在取得 health PID 後、以及 holder 掃描後呼叫同一個 `verify_local_daemon`。兩處失敗都會在 `reset_attached` 前返回，`--force` 無法略過。PAL 核對核心 peer PID、exe 的完整檔名、三個 namespace 與三組掛載身分。exe 讀不到時拒絕，`serialwrapd (deleted)` 的正向案例通過。依 U10，另開身分驗證連線符合裁決。[首次核對](crates/sw-cli/src/commands/usb_reset_cmd.rs:154) · [寫入前核對](crates/sw-cli/src/commands/usb_reset_cmd.rs:190) · [PAL 身分判定](crates/sw-pal/src/usb_reset.rs:49)
2. **U11 與 U12 指定反例通過。** TCP 在第一筆 session RPC 與本機 USB 查詢之前返回。fd 掃描收到權限錯誤時，CLI 回 `USB_RESET_PERMISSION_DENIED`、非零結束碼及含絕對路徑、endpoint、selector 的 sudo 命令，僅在原命令有 force 時保留 `--force`。兩種拒絕都保留假 `authorized` 的原值。輪詢發生在寫入後，`devnum` 暫時不可讀再恢復時，回 `USB_RESET_NOT_RECOVERED` 與 `reenumerated:false`。[TCP 拒絕](crates/sw-cli/src/commands/usb_reset_cmd.rs:86) · [fd 錯誤分類](crates/sw-pal/src/usb_reset.rs:175) · [輪詢判定](crates/sw-pal/src/usb_reset.rs:266)

下表 `light-slot` 為 `~/b-log/rust-refactor/exec/v053/bin/light-slot`。Cargo 均使用指定的 `CARGO_TARGET_DIR=~/.cache/serialwrap-cargo/solrev-v053-v053-docs-target`，各命令依序執行。

| 實際命令 | 最後一行結果 |
|---|---|
| `light-slot cargo test --locked -p sw-cli --features test-fakes --test usb_reset_i233` | `test result: ok. 27 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.05s` |
| `light-slot cargo test --locked -p sw-pal --test usb_reset_i233` | `test result: ok. 7 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.00s` |
| `light-slot cargo test --locked -p sw-daemon --features test-fakes --test usb_reset_i233` | `test result: ok. 9 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.03s` |
| `PYTHONDONTWRITEBYTECODE=1 light-slot python3 -m pytest -p no:cacheprovider -q tests/test_usb_reset_contract_i233.py` | `4 passed in 0.31s`，正常載入 `conftest.py` |
| `CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_RUNNER='unshare -Ur --' light-slot cargo test --locked -p sw-cli --features test-fakes --test usb_reset_i233 u12_fd_permission_denied_gives_full_sudo_command_and_zero_write -- --exact` | `error: test failed, to rerun pass `-p sw-cli --test usb_reset_i233``。測試摘要為 `0 passed; 1 failed; 26 filtered out`，Cargo 結束碼 101。 |

**V053-6512bc8-1 [Low] `crates/sw-cli/tests/usb_reset_i233.rs:631` — 新增的 fd 權限測試在具有讀取權限的 runner 上假紅。** 測試以 `chmod 000` 製造預期的 `PermissionDenied`。一般帳號實跑通過，但同一測試在 user namespace 的 root 身分下可讀取該空目錄，CLI 對假裝置完成重置並回 0，第 636 行預期非零的斷言失敗。此例影響測試可攜性，依 U13 列 Low。修法是在測試用的 fd 列舉操作明確注入 `ErrorKind::PermissionDenied`，保留有無 force、完整 sudo 命令及零寫入的所有斷言，並以兩種身分執行同一案例。[失敗位置](crates/sw-cli/tests/usb_reset_i233.rs:631)

已逐一核對 `c5c7f837a` 與 `6512bc83a`。區間內無 merge、無 Python 測試檔變更。實作者的紅燈紀錄列出 6 個失敗案例，本輪獨立實跑候選版。審查結束時 detached HEAD 為 `6512bc83a`，工作樹乾淨。編排紀錄顯示 Fable 未產出結論，pi API 額度用完後由 Codex 訂閱的 `gpt-6.2-astra` 接手。[紅燈紀錄](~/b-log/rust-refactor/exec/v053/chain-docs/u-233c/round-1.log:3695) · [審查執行紀錄](~/b-log/rust-refactor/exec/v053/chain-docs/u-233c/sol-ce2ccb858_6512bc83a.log:1)

## 既有碼待辦（不計入結論）

- `usb_identity` 對選填 `serial` 的讀取錯誤使用空字串。若初次成功讀到非空序號，輪詢時只有 `serial` 暫時讀取失敗，`inspect` 仍能成功，但身分字串會改變，因而可能回 `reenumerated:true`。此路徑在 `ce2ccb858` 已存在。本輪 `devnum` 的實測結果不能外推到所有 sysfs 欄位。[序號讀取](crates/sw-pal/src/device_source/usb_posix.rs:150) · [身分比較](crates/sw-pal/src/usb_reset.rs:267)
- wheel 的 `serialwrapd` 指向 Python 入口，舊 Python bundle 也可由 launcher 轉入 Python。U10 會拒絕這兩種 daemon；是否明訂只支援 Rust daemon，或調整舊安裝方式，仍待擁有者裁決。實體 USB、真實 sudo 與重新列舉維持 `BLOCKED-OWNER`。[wheel 入口](pyproject.toml:33) · [bundle 分派](crates/sw-daemon/src/main.rs:17)
- 六個 Rust-only 錯誤碼的 C04 依 U8 交 M6。本輪未重跑契約全檢、整包或硬體驗收。

## 對裁決的異議（不計入結論）

無。

結論：可放行