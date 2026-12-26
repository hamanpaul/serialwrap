> 審查者：gpt-6.2-astra（pi API，擁有者 2026-12-25 指定）

## A 前輪 finding 核對

無

## B 新發現

1. **逐句保留與人工比對：通過。** 實跑 `python3 ~/b-log/rust-refactor/exec/v053/chain-docs/spec-keep.py 112dacb54`，結束碼 `0`，最後一行：`比對 1 檔，缺 0`。另以 `git show` 人工核對唯一變更檔 `openspec/changes/revert-minicom-capture-default/specs/minicom-console-capture/spec.md`；以下五條的前提與結果均未分家：

   | `112dacb54` → `1d8c874ae` 行號 | 保留的前提 → 結果 |
   |---|---|
   | 31–33 → 25–27 | `WRAPPER=1` **且未設 `MODE`** → 解析為 `script`；未變成無條件覆蓋 `MODE`。 |
   | 27–29 → 37–39 | 顯式 `MODE=script` → 以 `script -qef` 包裹 minicom，產生全終端紀錄。 |
   | 47–49 → 41–43 | **已解析為 `script` 且找不到該指令** → 印出警告，不帶 `-C` 直接執行 minicom；未擴及其他模式。 |
   | 39–41 → 48–50 | 使用者自帶 `-C <file>` 或 `--capturefile` → 不重複注入 `-C`，也不建立自動擷取檔。 |
   | 43–45 → 56–58 | `MODE=off` → 不建 log、不用 `script`、不注入 `-C`；三個結果均保留。 |

2. **新增 scenario 是否擴大要求（S2）：沒有。** 原 requirement 的六個 scenario 均逐字保留：兩個 legacy 值留在優先序條文；顯式 `script` 與缺少 `script` 指令時的降級移至明示選擇條文；自帶擷取檔與 `off` 各歸對應條文。新增的是三個 requirement 標題，沒有新增 scenario。

3. **三版本是否均為零失敗（S5）：否。** 在 `1d8c874ae` 逐版實跑 `npx --yes @fission-ai/openspec@<版本> validate --all --strict`，使用指定 npm 快取。**本次修改的 `change/revert-minicom-capture-default` 三版都通過**；整包結果如下：

   | 版本 | 輸出摘要 | 驗證器最後一行 | 結束碼 |
   |---|---|---|---:|
   | 1.4.1 | `Totals: 27 passed, 0 failed (27 items)` | 同摘要 | 0 |
   | 1.15.0 | `Totals: 20 passed, 7 failed (27 items)` | `Details: openspec validate device-handoff --type spec` | 1 |
   | 2.4.2 | `Totals: 20 passed, 7 failed (27 items)` | `Details: openspec validate device-handoff --type spec` | 1 |

   `python3 -m tools.contracts check` 通過（`ok:true`、`findings:[]`）；`python3 -m policy_check --repo .` 為 25 pass、0 fail、2 warn（R-19、R-22）。本輪只有一個文件 commit，沒有新增或修改 Python 測試，未跑 pytest 或 Cargo。

**V053-1d8c874-1 [Medium]** `openspec/specs/device-handoff/spec.md:7`（首個失敗條文）— **本輪指定的拆分工作尚未完成，S5 未達標。** 具體輸入為上述兩個新版的 strict 全量驗證；預期各 `27 passed, 0 failed`，實際各有 7 項因 requirement 超過 500 字元而失敗：`device-handoff`、`minicom-console-lifecycle-robustness`、`realhw-stability-suite`、`reliability-testpilot-plugin`、`session-interactive`、`session-selftest`、`test-live-isolation`。七項與基準的 `git diff` 為空；這是**本輪明列要修而尚未交付的驗收缺口**，不是已提交的 minicom 拆分引入七個回歸。

修法：先按完整原句拆分可處理的條文，讓 scenario 隨所驗證的行為移動；`MODIFIED` 條文與主規格同步對齊標題。已核實 `reliability-testpilot-plugin/spec.md:19`、`realhw-stability-suite/spec.md:84`、`test-live-isolation/spec.md:33` 各有一個以句號為界、長達 **874、555、527** 字元的原句。這三處僅搬整句無法過關，須由編排者明確裁決可用的切點，以及是否允許重述共同前提。裁決前保留失敗，不把逐句比對通過當作 S5 通過。

## 既有碼待辦（不計入結論）

無

## 對裁決的異議（不計入結論）

無

結論：需修正