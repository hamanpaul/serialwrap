# 0.5.3 sw-cli 收尾第 2 輪

起點 `2162e99f5`，分支 `feature/v053-coverage-cli`。本輪只修改三個 Rust 測試檔與本報告；產品行為、契約、豁免、judge、凍結鎖與環境白名單均未修改。未 push、未執行出口證據 driver。

本輪使用 brief 附上的增量審查原文處理八項 High／Medium，前輪缺少報告的輸入缺口已解除。依最後指示「Low 一律不修」，R4 的 V053-1974084-1、-2、-5 留給編排者 low-backlog；-3、-4 維持既有裁決不處理。

## R1：八項 High／Medium

下表各項均為 fixed `056bb9f0a`。修改沒有刪除案例、放寬環境隔離、移除既有逐字比對或變更分母。

| Finding | 修改與驗證 |
|---|---|
| V053-0583a13-4（Medium） | Copied、Symlink 替身成功路徑各固定預期摘要；替身執行真實目錄建立後，先以 `read_link` 核對底層 PAL 回報種類，再注入指定種類，因此也能抓到「實際建立 symlink 卻報 Copied」。不依宿主的 symlink 權限決定摘要斷言。 |
| V053-0583a13-5（Medium） | 解析 staging YAML，完整比對 `profiles.p1` 的 `platform: prpl` 與 `timeout_recovery_keys: [CTRL_C]`；遷移命令完整有序比對 `sudo env SW_INTERNAL_P290_MIGRATE_SYSTEM_PROFILES=1 <current_exe>`，且恰一次。 |
| V053-0583a13-7（Medium） | 保留原本 HOME 缺席的 passwd fallback 檢查；另在 fixture 建構時設定 HOME 與 benches 環境變數，從 `t.run(&["benches"])` 走正式 CLI 分派，精確比對唯一的 `benches[].code`。 |
| V053-0583a13-10（Medium） | datetime、set、bytes 各比對完整 `Object of type … is not JSON serializable` 訊息，不再以子字串判定型別。 |
| V053-04948f9-1（Medium） | 以模擬 POSIX `normpath` 推算 runtime、以 POSIX `join` 組合 lock 路徑，保留完整 argv 相等斷言。合法含 `..` 的 TMPDIR 於起點可重現失敗，修後通過；錯誤 argv 仍失敗。 |
| V053-04948f9-2（High） | 保留兩個平台各自與內嵌資產的逐字比對，加回 `assert_ne!(out_w, out_l)`，防止兩份出貨文件意外相同。 |
| V053-04948f9-3（High） | 恢復無關 `extra` 欄位的 datetime、set、bytes 三例，要求 rc=2、`NO_SYSTEMD`、`mode=on-demand`；原 supervision_mode 型別錯誤三例繼續要求 rc=1、`INTERNAL_ERROR` 與完整訊息。 |
| V053-04948f9-4（Medium） | 指紋相符／不相符兩例均要求完整 `systemctl --user restart serialwrap` 恰一次，並明確拒絕 `systemctl --user start serialwrap`。 |

### 錯誤注入對照

副本位於本 worktree 的 `target/v053-round2/mutant/`，以起點的追蹤檔建立；沒有建立其他 worktree，沒有將任何錯誤改動帶回正式來源。每個錯誤均先以起點的舊測試執行，再以本輪的新斷言執行。表內「紅」皆為測試斷言失敗、rc=101，不是編譯錯誤；「綠」為 rc=0。除 TMPDIR 問題外，共 13 個錯誤變體、26 次定向測試，全部舊綠新紅。

| 對應 finding | 注入錯誤 | 舊斷言 | 新斷言 | 證據前綴 |
|---|---|---|---|---|
| -4 | 真實 PAL symlink 成功卻回 Copied | 綠 | 紅：PAL 回報與 read_link 不符 | `mutations/0583-4-pal` |
| -4 | setup 將 PAL Symlink 轉成 Copied 摘要 | 綠 | 紅：摘要 Copied != Symlink | `mutations/0583-4-summary` |
| -5 | 遷移後移除 `profiles.p1.platform` | 綠 | 紅：解析後 p1 不相等 | `mutations/0583-5-profile` |
| -5 | sudo 遷移 argv 漏掉執行檔 | 綠 | 紅：完整 argv 不相等 | `mutations/0583-5-executable` |
| -7 | CLI benches 分派改送 connect | 綠 | 紅：正式 CLI 結果不符 | `mutations/0583-7-wrong-command` |
| -7 | CLI benches 回傳錯誤退出碼 | 綠 | 紅：rc 不符 | `mutations/0583-7-dispatch` |
| -10 | set 型別誤報 frozenset | 綠 | 紅：完整訊息不相等 | `mutations/0583-10-type` |
| V053-04948f9-2 | 用 Linux 文件覆蓋 Windows 出貨文件 | 綠 | 紅：兩平台輸出相同 | `mutations/04948-2-assets` |
| V053-04948f9-3 | 對無關 extra datetime／set／bytes 誤序列化整份 config，各別啟用 | 三次綠 | 三次紅：rc 1 != 2 | `mutations/04948-3-{datetime,set,bytes}` |
| V053-04948f9-4 | 正式 service action 的 Restart 改成 Start，分別以 match／mismatch 為先執行的情境 | 兩次綠 | 兩次紅：restart 次數 0 != 1 | `mutations/04948-4-{match,mismatch}` |

V053-04948f9-1 的三段對照：起點在合法 `TMPDIR=<既有目錄>/../<同名目錄>` 下紅（`baseline-dotdot.log`）；修後相同路徑形狀綠（`dotdot-fixed.log`）；副本再把 runtime argv 的 `-B` 改為 `-E`，完整 argv 斷言紅（`dotdot-wrong-argv.log`）。這項沒有放寬 argv 比對。

上述證據路徑皆相對 `target/v053-round2/`；錯誤注入定義為 `mutations.py`、`extra_mutations.py`、`path_probe.py`，結果為 `mutations/results.json`、`path-results.json`，各變體的舊／新測試完整輸出為前綴加 `-old.log`／`-new.log`。初次注入腳本因比對到兩處相同來源字句而中止，限定正確的 system profile 區段後續跑，未把工具中止記成紅燈。

## R2：計數檔歸位

already fixed `42350b038`。本輪核對共用 `coverage_env()` 仍只傳遞存在的 `LLVM_PROFILE_FILE`，`daemon_log_cli.rs` 與 `file_pull_wait.rs` 各三處真實 CLI 呼叫沿用；沒有產品修改或環境白名單放寬。本輪三個測試檔使用隔離 TestEnv，未新增 `env_clear()` 子行程。

## R3：乾淨候選 Linux 量測

有效量測候選為 `056bb9f0afeb59d3e964d906c92af10c357ee17d`，執行時工作樹乾淨。命令以指定 heavy-slot 包裝：

```bash
python3 -m scripts.rust.coverage_v053 run --out target/v053-round2/cov-linux --package sw-cli --crate sw-cli --threads 1
```

`dirty=false`、`selfcheck.ok=true`、`run_ok=true`；69 個可用計數檔、0 個空檔、0 個未歸位、0 個失敗 binary，`problems=[]`。一般輪 69 個 binary 共 1,229 passed、0 failed；ignored 前綴輪依量測器既有流程執行，全部 rc=0，未將互動桌面或硬體項目改判為 PASS。量測端 46 份來源雜湊均與目前檔案吻合，且與第 1 輪的產品來源雜湊一致。

| Linux 量測 | 候選 | 分母 | 覆蓋 | 未測 | 豁免 | 淨未測 |
|---|---|---:|---:|---:|---:|---:|
| 第 1 輪（保留原始資料） | `42350b038` | 21,601 | 20,906（96.78%） | 695 | 32 | 663 |
| 第 2 輪 | `056bb9f0a` | 21,601 | 20,906（96.78%） | 695 | 32 | 663 |

兩輪均為完整 sw-cli 的 Linux 量測、各使用獨立計數池；本輪修改測試斷言而不追求新增覆蓋行數，沒有以行數不變判定 R1 未完成。未更動豁免、門檻或分母。Windows 未量，judge 原樣保留 `INSUFFICIENT`／rc=3，不能當雙平台總數或 100% 證據；量測器亦保留既有的三處 `cfg(not(feature = "test-fakes"))` 分母缺口提示（約 9 行）。

證據均位於本 worktree：

- `target/v053-round2/cov-linux/meta.json`、`run.tsv`、`lcov.info`、`logs/`。
- `target/v053-round2/coverage-report/report.json`（完整逐檔統計）、`lines.tsv`（逐行明細）、`report.md`。
- `target/v053-round2/uncovered-files.tsv`（未測檔案清單與各檔未測／豁免／淨未測行數）。
- `target/v053-round2/coverage-driver.log`、`coverage-judge.log`。

第 1 輪原始資料保留於 `target/v053-round1/clean/`；沒有覆寫基準。本報告後續提交只新增文件，不是另一個量測候選。

## R4：Low 處理範圍

依本輪最後指示，V053-1974084-1、-2、-5 不修，交編排者收進 low-backlog；-3、-4 依既有裁決不處理。沒有把它們改記為已修。

## 測試與 gates

| 檢查 | 結果 | 證據（`target/v053-round2/` 下） |
|---|---|---|
| 三個改動檔各連跑 5 次 | 每輪 cov_event_profile_rpc 4、cov_gap_closure 5、cov_setup_cmd 24 passed；合計 165 passed、0 failed | `repeat-1.log` 至 `repeat-5.log` |
| `cargo test -p sw-cli --features test-fakes -- --test-threads=1` | rc=0；1,229 passed、0 failed、4 ignored | `sw-cli-full.log` |
| `cargo test --workspace --features test-fakes -- --test-threads=1` | rc=101；已執行部分共 5,093 passed、2 failed、10 ignored；於 sw-daemon handoff_stop 失敗而停止，後續 binary 未跑，不宣稱 workspace 全綠 | `workspace.log` |
| 兩個 workspace 失敗的起點定向重跑 | 各 rc=101、0 passed、1 failed；同一前置檢查失敗，詳見 SPEC-GAPS；核對起點 3,276 個追蹤檔 | `baseline-copy.json`、`baseline-default-cli.log`、`baseline-successor.log` |
| `cargo check --workspace --target x86_64-pc-windows-gnu` | rc=0；僅交叉編譯，不是原生 Windows 實跑 | `windows-check.log` |
| `python3 scripts/rust/check_cfg_boundary.py` | rc=0，無 finding | `cfg-boundary.log` |
| `python3 -m tools.contracts check` | rc=0 | `contracts.log` |
| `python3 tests/acceptance/regen_lock.py --check` | rc=0；鎖、屬性／統計、L1 結構通過；未修改鎖 | `regen-lock.log` |
| `python3 -m policy_check --repo .` | rc=0；25 pass、0 fail、2 warn（R-19、R-22） | `policy.log`、`policy-final.log`（文件完成後重查） |
| 觸及的 Python 測試 | 不適用：未修改 repository 的 Python 檔案 | — |

所有測試依序在前景完成；指定測試走 light-slot，整包、workspace 與量測走 heavy-slot。排隊器保留原本 HOME／DBus，實際 cargo 子行程才套用拋棄式 HOME／XDG 與監管命令替身；初次將替身套到排隊器本身導致 `systemd-run` 被拒絕，沒有啟動測試，調整隔離層次後通過。沒有執行完整 pytest、禁止清單內的測試、實體序列埠、Windows 程式、Docker 或出口 driver。

## 不成立主張

無；八項 High／Medium 均已處理，沒有自行略過或改判。

## SPEC-GAPS

R1 輸入缺口已由附上的報告補齊。workspace gate 另遇到既有的驗證前置資料缺口：

- `crates/sw-daemon/tests/handoff_stop.rs::default_cli_update_scope_cannot_bypass_foreign_daemon`：缺少 `SW_TEST_SERIALWRAP_NO_FAKES`；`support/handoff_cli.rs:51` 要求獨立 no-fakes Cargo target 的正式 CLI。
- `crates/sw-daemon/tests/handoff_stop.rs::handoff_then_successor_never_double_held`：`support/handoff_cli.rs:101` 找不到 feature CLI 的 release manifest；後續 bundle 前置資料由該 helper 指向 `scripts/rust/gate_prereqs.sh`。

這些都不在本輪 R1～R4 的測試斷言修改內。brief 限定唯一 Cargo target 且不執行出口證據 driver，本輪不自行擴張為建置獨立 no-fakes target／建立出口 bundle，也不改案例或將失敗改判為 PASS。已用與 `2162e99f5` 全部追蹤檔逐一核對的副本定向重跑，兩項均在相同前置檢查轉紅；證據為 `baseline-copy.json`、`baseline-default-cli.log`、`baseline-successor.log`。原 workspace 證據保留 rc=101，不能宣稱全綠。

擁有者／硬體項目維持 BLOCKED-OWNER；L1 鎖登記由編排者處理。

## 既有碼待辦

沿用審查者既有 Low：`cov_setup_cmd.rs` 空 HOMEDRIVE 搭配完整 HOMEPATH 尚不能額外證明非空磁碟代號保留，未處理。其餘 Low 依 R4 最後指示交編排者；本輪沒有新增既有碼修正。

## REMAINING:

workspace 全綠驗收仍待提供上述 no-fakes CLI／feature bundle 前置資料；本輪已證明兩個失敗在起點存在，未改判。R1～R3 無其他缺項。
