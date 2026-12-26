> 審查者：gpt-6.2-astra（pi API，擁有者 2026-12-25 指定）

## A 前輪 finding 核對

無

## B 新發現

審查範圍為 `7bddbfaa..5a2fb63d`，共 21 個 commit，無 merge commit。已逐筆核對 `git show`；審查模型為 `gpt-6.2-astra`，未修改工作樹。

| 審查清單 | 結果 |
|---|---|
| 1. N2：測試是否驗結果 | **部分不通過。** 抽查 5 例，3 例能攔下指定錯誤，2 例在產品行為錯誤時仍會綠，見下表。 |
| 2. N1：是否改變產品行為 | **通過。** `crates/sw-cli/src` 無差異。逐行核對 `sw-pal/src/fakes/{fs,service}.rs`：未設定故障時仍委派原 FS 或回空命令紀錄；其餘掛鉤在 `tests/support/mod.rs`。未發現本輪造成 Python／Rust 對外行為差異。 |
| 3. N4：豁免理由是否成立 | **不通過。** 有些確有前置條件保證，例如 `busy_session` 第二段重複的忙碌判定；但 `236d7ff6` 也把有具體輸入能走到的行登記為不可達。 |
| 4. N5／N6：時間、共用狀態與主機隔離 | **部分不通過。** 未見新增固定 `sleep` 或跨案例修改行程環境；RPC 與監管命令使用替身。但部分案例依賴主機時間、絕對路徑或原生檔案系統能力。 |

**N2 抽查。** 以下是依產品控制流程和斷言推導的突變結果；未修改產品碼做突變實跑。

| 案例 | 假設的錯誤改動 | 案例會不會紅 |
|---|---|---|
| `switch_entries_failure_on_second_entry_restores_the_first_symlink` | 第二個入口切換失敗時，漏還原第一個入口 | 會；逐一 `read_link` 比對舊版本目標。 |
| `migration_appends_newline_before_key_when_file_has_no_trailing_newline` | 漏補欄位前的換行 | 會；同時驗遷移成功及完整輸出位元組。 |
| `journal_whose_config_content_changed_is_refused` | 略過目前 config 與交易記錄的內容比對 | 會；要求拒絕、指定 `reason` 及內容不一致訊息。 |
| `wait_handoff_gone_ignores_a_non_numeric_pid_in_health_status` | 誤把數字字串也當 PID | **不會**；測試提供的是舊 PID 本身。 |
| `update_snapshot_skips_task_export_when_no_task_is_registered` | 遇未註冊 Task 就提前拒絕整個更新，根本不做快照 | **不會**；提前拒絕同樣沒有 `/Query` 和 XML。 |

**定向實跑。** 以下 `light-slot` 均為 `~/b-log/rust-refactor/exec/v053/bin/light-slot`，依序執行，使用指定的 `CARGO_TARGET_DIR`。

| 實際命令 | 最後一行結果 |
|---|---|
| `light-slot cargo test -p sw-cli --features test-fakes --test cov_install_layout --test cov_profile_migration -- --test-threads=1` | `test result: ok. 16 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.11s`（前一個 binary：23 passed） |
| `light-slot cargo test -p sw-cli --features test-fakes --test cov_graceful_stop --test cov_journal_recovery -- --test-threads=1` | `test result: ok. 14 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.98s`（前一個 binary：14 passed） |
| `light-slot python3 -m pytest -q -p no:cacheprovider tests/test_rust_coverage_v053.py -k 'test_k3_exemption_of_a_covered_line_is_expired_and_fails'` | `1 passed, 213 deselected in 0.31s` |

本輪沒有新增或修改 Python 測試檔。上述 pytest 驗的是「已覆蓋的豁免必須失敗」，不是替 31 條豁免背書。未跑全套、建包或原生 Windows；下列 Windows 結果為靜態判讀。

### V053-5a2fb63-1 [High] `scripts/rust/coverage_v053/data/exemptions.json:6,54,102,134` — rollback 的可達行被扣出未覆蓋數

`236d7ff6` 的理由把「一般路徑不會發生」當成「不可能」。至少有以下反例：

| 登記的產品行 | 可達情境與實際分支 |
|---|---|
| `rollback.rs:193` | 對公開的 `safety_check` 傳入 TCP endpoint，其 host 含 argv 的非 UTF-8 跳脫標記。`client.rs:359` 在解析 host 時即回 `ClientCrash::EncodeError`，不需要非法 timeout 或不可編碼的 params；`ping_health` 會回 `INTERNAL_ERROR/client_error`。 |
| `rollback.rs:283` | `health.ping` 成功，`mcu.status` 回 JSON 物件 `{}`。`checked_rpc` 因缺 `ok`、缺錯誤碼而回 `INTERNAL_ERROR`，detail 沒有 `ok`；`safety_rpc` 正好選到 `REASON_CLIENT_ERROR`。這不需要 client 丟例外。 |
| `rollback.rs:1746` | Previous 與 Current 的 manifest 均可讀且 schema 相容，在讀完 Previous manifest 後將其版本目錄移走。後續是另一次 `is_dir`，會回「Previous 版本目錄不存在」。安裝鎖不能保證外部檔案系統不變。 |
| `rollback.rs:4000` | pre-switch journal 保有原 config 的雜湊及完整快照，但 `config_written_existed=false`、written 雜湊及 metadata 皆無，磁碟 config 也不存在。`verify_transaction_config` 驗的是 **written** 狀態，會通過；`original_install_state_matches` 比對的是 **original** 狀態，會走 `_ => Ok(false)`。 |

**修法：**移除這些條目，以腳本化 RPC、journal fixture、兩次 FS 觀察間的確定性事件分別測試。共用同一理由的其他條目應按各自呼叫路徑核對，不宜整組保留或整組刪除。

### V053-5a2fb63-2 [High] `scripts/rust/coverage_v053/data/exemptions.json:190–220,230–242` — profile 遷移的豁免漏看正式入口與合法 YAML

- `contains_timeout_key`：`setup_cmd.rs:1110` 的 system staging **先**呼叫它，`:1119` 才呼叫 `migrate_bytes`。在 staging 放入內容為 `profiles: [` 的既有 `default.yaml`，就會走 `profile_migration.rs:129` 的解析錯誤，而非在前一步被擋下。
- `map_key`：合法文件 `other:\n- name: x\nprofiles:\n  p:\n    platform: prpl\n` 含不再縮排的 YAML 序列。`profiles_line` 掃到第 0 欄的 `- name: x` 時，產生的片段是 `- name: null`；它解析為**序列**，故 `:287` 的 `return Ok(None)` 可達。
- `validate_migrated_document`：在 `profiles` 先用顯式整數鍵 `? 1`、下一行 `: {platform: shell}`，再用字串鍵 `'1':` 宣告 block 形式的 prpl template。文字定位器會在字串鍵下插入；驗證端卻用 `py_str_of(key) == "1"` 取**第一個**符合者，得到沒有新欄位的 shell template，會走 `:90–93` 的不符錯誤。

**修法：**撤下這三組可達行的豁免，分別從 system staging 與 managed-profile 正式入口補測；驗拒絕原因及原檔未改，成功案例則驗遷移後位元組。

### V053-5a2fb63-3 [Medium] `crates/sw-cli/tests/cov_graceful_stop.rs:337–340` — PID 型別錯誤時，正誤兩種實作得到同一結果

舊 identity 是 `4242`，回應是字串 `"4242"`。即使 `int_as_u32` 錯誤接受字串，解析後仍是同一 PID，案例照樣得到 `TimedOut`。**修法：**舊 identity 及掃描結果維持 `4242`，回應改為字串 `"5252"` 並要求 `TimedOut`；再以整數 `5252` 對照應為 `Relaunched`。

### V053-5a2fb63-4 [Medium] `crates/sw-cli/tests/cov_update_flow.rs:1105–1117` — 未註冊 Task 的快照案例可在沒進快照時通過

案例丟棄 `_rc`、`_j`，只驗兩個「沒有」。若更新在快照之前回錯，兩項都成立；正常結案後快照目錄被清掉，也不能用來證明快照當時沒有 XML。**修法：**在快照完成的既有中斷點停住，先驗 journal 步驟與 `original.json` 確實存在，再驗沒有 `registered.task.xml`、沒有匯出命令。

### V053-5a2fb63-5 [Medium] `crates/sw-cli/tests/cov_journal_recovery.rs:240–263` — journal fixture 把主機屬性當成固定值

- Windows 上 `/somewhere/else/config.yaml` 沒有磁碟機前綴，`Path::is_absolute()` 為假；預期 `config_path_mismatch`，實際會先回 `config_path_unknown`。
- Windows 的 `file_metadata_fingerprint` 回 `None`；`"garbage"` 解析也為 `None`。產品將 `(None, None)` 視為相符，不會回測試要求的 metadata 不一致。反之，在 POSIX 上寫死 `uid=0;gid=0;mode=0600` 也不能保證不同於實值。

**修法：**用 `t.home().join("other-config.yaml")` 建立主機原生的不同絕對路徑。有 POSIX metadata 時，從實值翻轉一個 mode 位元；沒有 metadata 時，獨立驗證該平台的比較結果，不把 POSIX 預期套到 Windows。

### V053-5a2fb63-6 [Medium] `crates/sw-cli/tests/cov_system_update.rs:147–149` — 原生 Windows 不會注入指定的 staging 寫入失敗

`FaultFs` 用 `to_string_lossy().ends_with(suffix)`；`stage_system_profiles` 用 `staging.join(name)`。原生 Windows 的最後一個分隔符是 `\`，不會匹配 `"system-profiles/default.yaml"`。即使產品完全正確，案例也得不到預期的 `system profile staging 失敗`。**修法：**以路徑元件比對，或從相同 `Path::join` 構造原生後綴，並驗注入點確實命中一次。

### V053-5a2fb63-7 [Medium] `crates/sw-cli/tests/cov_install_layout.rs:319–322`、`crates/sw-cli/tests/cov_recover_flow.rs:505–507` — PAL 名稱沒有隔離原生 symlink 權限

`5a2fb63d` 改經 `real_fs().symlink_file()`，但 Windows 實作仍直接呼叫 `std::os::windows::fs::symlink_file`。在未啟用開發者模式、無建立 symlink 權限的普通帳號下，fixture 會在 `.expect()` 失敗，根本沒測到入口回復。**修法：**用能記錄及讀回 link target 的測試 FS 驗平台中立的回復邏輯；真正驗 POSIX symlink 的案例保留在 POSIX 能力測試，不以成功建置代替原生執行。

### V053-5a2fb63-8 [Medium] `crates/sw-cli/tests/cov_install_layout.rs:434–444` — 清理測試結果取決於實際 UTC 秒數

若 `switch_entries` 在 `2026-01-01 01:01:01 UTC` 執行，清理會正確移除預置的 `.old.20260101-010101`，接著 `old_path()` 卻會用同一名稱保存這次的舊入口。測試要求該路徑不存在，因而假紅。**修法：**驗舊哨兵內容已清除，並以 `SwitchReport.old_files` 區分本次新建的備份；不要把「相同檔名不存在」當成清理成功的判準。

### V053-5a2fb63-9 [Medium] `crates/sw-cli/tests/cov_install_layout.rs:484`、`crates/sw-cli/tests/cov_update_flow.rs:962–977` — 部分輸入仍來自主機檔案系統

manifest 案例用主機的 `/nonexistent/manifest.json` 表示不存在；該路徑若已有檔案，會選中 override 或報解析失敗，而不是回退到 bundle。兩個 WSL 案例也會經 `EventFs → RealFs` 讀主機的 `/etc/wsl.conf`，使暫存設定內容取決於主機，而非 fixture。這不表示它們真的執行了 `sudo`。**修法：**缺檔路徑改放在該案例的 tempdir；將 `/etc/wsl.conf` 的讀取映射到案例自有內容，並驗合併後的 staging 檔。

### V053-5a2fb63-10 [Medium] `changelog.d/v053-coverage-cli-update.md:6–10`（本包驗收）— 沒有 HEAD 達到 950 行的量測證據

已核對兩份 `meta.json`：第一次是 `55ef5767`，第二次是 `73bee2bc`，都不是 `5a2fb63d`，且均為 `run_ok:false`。第二次的逐檔清單確為 **1290 → 387，差 903 行**；metadata 也記有 `profraw.stray=6`，自檢依工作線命令略過。這是可追溯的中途數字，不是 HEAD 的驗收結果。31 行豁免即使全部有效，也不能加進「實際新覆蓋行數」。

**修法：**下一輪將最後一次允許的同法量測留給修正後的最終 SHA，附五檔未扣豁免的前後數字與 metadata；不足 950 就補測或明列未達。整合 gate 的有效量測另列，不把開發用 `--skip-selfcheck` 結果當成 gate 通過。

## 既有碼待辦（不計入結論）

無。

## 對裁決的異議（不計入結論）

無。

結論：需修正