# p287 審查第二輪證據補件

## Finding：V051-1065532-1（Medium）

處理結果：已補齊修前程式版本與實際 Rust CLI／daemon 產物綁定。修前執行時 HEAD 為 `00472d969360ab9ddc9dc4457e576aaa28423998`，`session_core.rs` 與 `transport_stall.rs` 相對該 HEAD 的 diff 為空。完整 stdout/stderr、命令與檔案雜湊另存於本機 `CARGO_TARGET_DIR/p287-review-round-2/evidence/`。

### 修前紅燈

Rust 單測命令：

```text
heavy-slot serialwrap-v051-p287 nice -n 10 cargo test -p sw-core --features test-fakes --test login_quiet p287_refused_probe_does_not_add_never_rx_detail -- --exact --nocapture --test-threads=1
```

在 HEAD `00472d969360ab9ddc9dc4457e576aaa28423998` 執行結果為 `0 passed, 1 failed`。原始產品碼對被拒絕的 probe 仍回傳 never-RX detail，測試期望值為 `null`。

| 檔案 | SHA-256 |
|---|---|
| `crates/sw-core/src/session_core.rs`（修前） | `efa66a9840806a50f9bdc407a456f4495eeea65b0d6c3cf197647162b2be6c1d` |
| `crates/sw-core/src/transport_stall.rs`（修前） | `59d984a25143eb91a0cf400bfd1fa6aafbeaeb02ed84da6378b1bd1344845c21` |
| `crates/sw-core/tests/login_quiet.rs` | `3ccf10a477e73d691572bfc1f98972d662fe00ca42a95181754103816c502e2e` |
| `crates/sw-core/tests/common/p7.rs` | `2226e82af8ac9000559e44de2d65f365bb3cf174ec8642702c66562de4258b9b` |

黑箱修前命令使用 `p287-baseline-dev-bundle` 的 Rust stage 2 產物：

```text
SW_BUNDLE=<CARGO_TARGET_DIR>/p287-baseline-dev-bundle SERIALWRAP_CLI_EXE=<bundle>/bin/serialwrap SERIALWRAP_DAEMON_EXE=<bundle>/bin/serialwrapd SERIALWRAP_AB_LABEL=rust-p287 heavy-slot serialwrap-v051-p287 nice -n 10 python3 -m pytest -q --confcutdir=tests/contract_blackbox tests/contract_blackbox/test_bb_never_rx.py
```

結果為 `1 failed, 1 passed`；`test_silent_attach_surfaces_direction_detail` 在方向提示斷言失敗，測試實際取得原始 generic detail。

| 檔案／產物 | SHA-256 或 fingerprint |
|---|---|
| `tests/contract_blackbox/test_bb_never_rx.py` | `61289f43d5617b18f0b650ffe0a2bb77eb8e6e6a2913102908dfb44bd70d43b9` |
| `tests/contract_blackbox/p7_profiles/probe_shell.yaml` | `4c0be1d13e44fa8c37337a8e8651905406f6b63323625730539b32df89b6c436` |
| 修前 Rust CLI | `60ce1a775d6c5ad97d0fd9d75a215567def17b429b1d0cb6645c17438b3cb5aa` |
| 修前 Rust daemon | `d321bfb510a30347809b61de41eb46a467028d94585be97d1a602af31fe623e7` |
| bundle manifest `daemon.code_fingerprint` | `d321bfb510a3` |

### 修後綠燈

修後 HEAD 為 `10655328f6ff4567b083c5ff3f6d68c7a636a4e5`。

| 測試 | 結果 |
|---|---|
| 同一 `p287_refused_probe_does_not_add_never_rx_detail`，啟用 `test-fakes` | `1 passed` |
| 同一黑箱檔，以目前 stage 2 Rust CLI／daemon 執行 | `2 passed` |

修後 Rust 來源 SHA-256：`session_core.rs`=`b0042edb9cd9dd405c5f17038d11134ad8af7d9193523d9e7a8c346b9568a588`、`transport_stall.rs`=`73490baac7b8fee26c503eb02a96ae68f055c798da9578cbcdb8a9f6980a9f68`。目前 Rust CLI SHA-256=`ac64a027b134d448d50dfe141d3b3dda7391aa7b13dca63bddb48e3755727faf`，daemon SHA-256=`db411c6f3401e44c838b76d55fca2378e7fba3b5160426ccbd3093940b58c3c7`，manifest fingerprint=`db411c6f3401`。

## 驗收

| 命令 | 結果 |
|---|---|
| `cargo test --workspace` | 189 個 test target 摘要：`1702 passed, 0 failed, 46 ignored`；p287 feature-gated 測試另以 `--features test-fakes` 定向執行並通過 |
| `python3 -m tools.contracts check` | 通過，`ok: true`，無 findings |
| `python3 scripts/rust/check_cfg_boundary.py` | 通過 |
| `python3 tests/acceptance/regen_lock.py --check` | 通過 |
| `python3 -m policy_check --repo .` | `24 pass, 1 fail, 2 warn`；唯一 fail 為 R-21 `structural:314, credential:0, marker:0` |

R-21 結果在本輪起點 HEAD `10655328f6ff4567b083c5ff3f6d68c7a636a4e5`、tracked worktree clean 時取得。policy 輸出的 20 個示例檔案均已在該 HEAD 追蹤且與 HEAD blob 逐 byte 相同，因此此 fail 在本輪前已存在；這些命中是既有 evidence 文字中的個人絕對路徑。第一輪回報記錄的 `25 pass, 0 fail, 2 warn` 與本次同 HEAD 重跑結果不一致，本輪未修改 policy 規則或掃描器。

本輪沒有修改產品碼、契約、lock 或 Python 基線；`contract_revision` 沿用第一輪結果 `20`。沒有需擴大範圍的 SPEC-GAPS，也沒有新增既有碼待辦。
