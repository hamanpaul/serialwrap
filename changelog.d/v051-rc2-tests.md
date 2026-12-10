---
type: fix
scope: tests
---
0.5.1 rc.2 修正批次的測試、L1 鎖檔登記、fixture 與環境修正。

`contracts/state_file.schema.json` 的 session alias 列改為接受選填的 `source`（automatic／session／yaml，以 Rust 實作寫出的值為準），BC-18 補記 YAML target 列也會記 `source:"yaml"`、alias 行為不變、Python 0.4.x 讀到保留不動。孤立 surrogate 的 fail-closed 黑箱測試改依 BC-18 計算錯誤位置：Python 參考位置加上受測 artifact 在 aliases 區段插入的 `source` 欄位元組數；rc 1、Traceback 首行、原檔不動與不產生 `.corrupt` 的斷言不變。

L1.5 情境 `l15-dut-reboot-port-alive`：重開機輸出補上產品認得的 boot banner（`U-Boot`／`Hit any key to stop autoboot`），在重開機期間的命令送出後才出現；原 fixture 只有 `boot done`，daemon 認不出重開機，重開機前未換行的 human 輸入會在重開後送上 wire。`no_stale_context_replay` 改在兩筆命令都到終態之後才判定，判定窗口從 DUT 重開那一刻起算；重開機期間送出的命令明確斷言以 `AUTOBOOT_QUIET` 結束且零 TX（Python 與 Rust 相同）；等待命令終態的上限放寬為 30 秒（命令 timeout 10 秒加 banner 延遲 3 秒再加餘裕）。

`crates/sw-cli/tests/mgmt_update.rs` 的 journal recovery 測試改以同行程的 `set_mode`（chmod(2)）變更隔離 config 的權限位，不再 fork `chmod` 子行程。子行程在 exec 前持有測試行程所有 fd 的複本，會讓並行測試剛釋放的 `.install.lock` flock 延後放開，`rollback_twice_rolls_forward` 因而偶發 install_lock TIMEOUT。

`tests/test_rust_win_scripts.py` 的 Windows 執行檔路徑改依 `CARGO_TARGET_DIR`（未設時為 `<repo>/target`），與 `scripts/rust/win-test.sh` 一致；gate 把 target 指到 worktree 外時不再找不到剛建好的執行檔，也不會誤用 worktree 內殘留的舊執行檔而假綠。

L1 鎖檔更正（2026-12-02 編排者裁決，例外於 add-only）：`test_line_overflow_owner_change_keeps_full_diagnostics` 補登 `p7_gate:contract-blackbox-slice22-b` 與 `s22_gate:blackbox_rust`（linux）。

SC-30 比照 OD-115：`p7_gate:contract-blackbox-p7-a` 的 selector、`scripts/rust/run_p7_ab.sh` 的 `P7_A_TESTS` 與 `tests/test_p7_gate_collection.py` 一起精確 `--deselect` `test_rust_quiet_mid_login_aborts_sc30`，Python A 輪 collect-only 不再多出這個 rust_only 節點；`tests/acceptance/regen_lock.py` 只放行這一個精確的 selector 遷移（不移除任何 nodeid）。

p289 的 3 個 rust_only `test_doctor_profile_template_fields_*` 移出 Python 的 `p7_gate:python3-m-pytest-q-tests` 與 `s21_gate:pytest_full`（Python 輪必定 skip），CI 的 `regen_lock --check --base` 逐名核准這 6 筆移除。

i294 登記的 18 個 lib 單元測試 nodeid 少了 `sw_core::`／`sw_proto::` 段，在 `p7_gate:cargo-test-workspace`、`s21_core`、`s22_gate:cargo_workspace`（linux）改為 cargo 測試清單中的真實 nodeid；CI 的 `regen_lock --check --base` 逐名核准舊名移除。

上述 3 個 rust_only doctor 測試改由新的 `p7_gate:rust-only-doctor-profile-template-fields`（linux）承擔：`scripts/rust/p7_gate.sh` 新增「Rust-only doctor profile template fields」列，以 Rust CLI／daemon 執行 `-m rust_only tests/contract_blackbox/test_cli_mgmt_doctor.py -k test_doctor_profile_template_fields`，`p7_gate_report.py` 列為必要列。

`contracts/state_file.schema.json` 再依「契約跟著實作改」補上 Rust 0.5.1（BC-18／i281）實際寫出的其餘 alias 列欄位：session 列的 `device_by_id`、兩種列的 `active:false`、`conflicting_session_ids`、`conflicting_device_by_ids`，以及 by-id 列的 `source:"by_id"`；這些欄位 0.5.0 都還沒有。新增 Rust 測試以 alias set／assign、by-id alias、衝突與舊列停用的情境產生 state.json，逐欄確認有寫出並以 schema 驗證。
