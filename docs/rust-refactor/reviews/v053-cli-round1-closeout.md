# 0.5.3 sw-cli 收尾第 1 輪

起點 `04948f932`，分支 `feature/v053-coverage-cli`。本輪僅修改測試輔助與測試子行程環境；沒有產品行為修改，未 push。

## R1：指定報告缺失，尚未處理

本 worktree 的追蹤檔及未忽略／忽略檔清單均找不到指定的 `chain-g2/g2-cli-b/sol-0583a1379_04948f932.md`。已請使用者提供本 worktree 內的位置、報告內容或明確授權唯讀路徑；尚未取得回覆。因此未臆測修法，也未宣稱完成暫存副本的錯誤注入驗證。

| 項目 | 狀態 |
|---|---|
| A：V053-0583a13-4 | 未處理；缺指定報告原文 |
| A：V053-0583a13-5 | 未處理；缺指定報告原文 |
| A：V053-0583a13-7 | 未處理；缺指定報告原文 |
| A：V053-0583a13-10 | 未處理；缺指定報告原文 |
| B：新發現第 1 項 | 未處理；精確 ID、修法與錯誤改動須由指定原文核對 |
| B：新發現第 2 項 | 未處理；精確 ID、修法與錯誤改動須由指定原文核對 |
| B：新發現第 3 項 | 未處理；精確 ID、修法與錯誤改動須由指定原文核對 |
| B：新發現第 4 項 | 未處理；精確 ID、修法與錯誤改動須由指定原文核對 |

## R2：計數檔歸位

fixed `42350b038`（`test(sw-cli): 將隔離子行程計數檔導回量測池`）。

- `crates/sw-cli/tests/support/mod.rs` 新增 `coverage_env()`；只將存在的 `LLVM_PROFILE_FILE` 以 `OsString` 原樣傳遞，缺席時回空 iterator。
- `daemon_log_cli.rs`、`file_pull_wait.rs` 的兩個 `env_clear()` 入口呼叫共用函式，涵蓋各三次、共六次真實 CLI 呼叫。本線新增的 `cov_*.rs` 使用記憶體替身，沒有其他清空 OS 子行程環境的入口。
- 沒有修改產品碼、環境白名單斷言、judge、契約或凍結鎖。測試不用實體序列埠；RPC 僅連接測試自己的不存在 socket 或 loopback endpoint。

## R3：乾淨工作樹 Linux 量測

有效量測候選：`42350b0385411e7d0b44e157f7fea70714570ddf`。命令（以指定 heavy-slot 包裝）：

```bash
python3 -m scripts.rust.coverage_v053 run --out target/v053-round1/clean/cov-linux --package sw-cli --crate sw-cli --threads 1
```

`dirty=false`、`run_ok=true`、子行程 abort 計數自檢通過、69 個可用計數檔、0 個空檔、0 個未歸位、0 個失敗 binary；一般輪 69 個 binary 共 1,229 passed，另逐一執行 ignored 前綴輪，0 failed。執行前後的測試僅使用拋棄式 HOME／XDG、監管命令替身與移除 `/mnt/*` 的 PATH。

Linux 分母 21,601 行、覆蓋 20,906 行（96.78%）、未測 695 行；既有豁免 32 行，淨未測 663 行（扣除後 96.93%）。未變更豁免或門檻。Windows 未量，雙平台 judge 維持「證據不足」（rc=3），不能把這個 Linux 數字當雙平台總數。

證據均位於本 worktree：

- `target/v053-round1/clean/cov-linux/meta.json`、`run.tsv`、`lcov.info`、`logs/`。
- `target/v053-round1/clean/coverage-report/report.json`（完整逐檔清單）、`lines.tsv`（逐行清單）、`report.md`。
- `target/v053-round1/clean/uncovered-files.tsv`（未測檔案與未測／豁免／淨未測行數）。

第一次量測收進 18 個既有未歸位檔，雖然 `run_ok=true`，不作 R3 驗收。18 檔的 mtime 全早於該次自檢開始，保留檔名、大小、mtime 與 SHA-256 清單，移至 `target/v053-round1/preexisting-profraw/`；原始量測保留於 `target/v053-round1/cov-linux/`。排除舊檔後重測的有效證據如上，未覆寫第一次結果。

## R4：指定 Low 報告缺失，尚未處理

| 項目 | 狀態 |
|---|---|
| V053-1974084-1 | 未處理；缺報告原文 |
| V053-1974084-2 | 未處理；缺報告原文 |
| V053-1974084-5 | 未處理；缺報告原文 |

待提供後依本輪明列 R4 範圍處理。-3、-4 不處理。

## 驗證

| 檢查 | 實際結果 | 證據（`target/v053-round1/` 下） |
|---|---|---|
| `cargo test -p sw-cli --features test-fakes` | rc=0；1,229 passed、0 failed、4 ignored；doc tests 0 | `sw-cli-full.log` |
| 兩個改動測試檔各連跑 5 次 | 每次 `daemon_log_cli` 20 passed、`file_pull_wait` 6 passed；合計 130 passed、0 failed | `repeat-1.log` 至 `repeat-5.log` |
| `cargo check --workspace --target x86_64-pc-windows-gnu` | rc=0；僅交叉編譯，非原生 Windows 實跑 | `windows-check.log` |
| `python3 scripts/rust/check_cfg_boundary.py` | rc=0 | `cfg-boundary.log` |
| `python3 -m tools.contracts check` | rc=0；`ok=true`、findings 空 | `contracts.log` |
| `python3 tests/acceptance/regen_lock.py --check` | rc=0；案例鎖、屬性／統計、L1 結構全部通過 | `regen-lock.log` |
| `python3 -m policy_check --repo .` | rc=0；25 pass、0 fail、2 warn（R-19、R-22） | `policy.log` |
| 觸及的 Python 測試 | 不適用：沒有修改 Python 檔案 | — |

產品測試與必要 gates 沒有失敗 ID。既有四個 ignored 保持 ignored，沒有改判為 PASS。雙平台 coverage judge 的 rc=3 如 R3 所述，維持原判。初次 policy 命令因拋棄式 HOME 看不到既有 user-site 套件而無法載入模組，改為只加既有套件路徑到該命令的 PYTHONPATH 後通過；未安裝或變更套件。

測試 binary 入口依序執行，整包與量測走 heavy-slot、指定兩檔重跑走 light-slot；未跑全套 pytest、`cargo test --workspace`、slice gate、Docker 或出口證據 driver。

## 不成立主張

無。未在缺少報告時自行將 finding 判為不成立。

## SPEC-GAPS

缺少 R1 指定報告，以及 V053-1974084 報告。這是執行輸入缺口；尚無證據可以判斷是否另有契約缺口。不擴大讀取範圍、不處理其他分支 finding。

## 既有碼待辦

無新增。沒有修改 production daemon、設定／狀態、實體序列埠、容器、其他 worktree 或主 checkout；沒有實跑 Windows 程式、實機案例或出口 driver。L1 鎖登記交由編排者。

## REMAINING:

- R1：取得指定報告後，處理 A 四項與 B 四項，逐項在暫存副本注入指定錯誤、確認轉紅並記錄。
- R4：取得 V053-1974084 原文後，處理 -1、-2、-5。
