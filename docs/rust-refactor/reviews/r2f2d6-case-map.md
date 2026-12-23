# r2f2d6 情況表對照（h4 全部節點已交付；最終驗收與 L1 登記見末節 h4d3）

> **0.5.1 產品 Q＝0（擁有者決定，2026-12-08）**：0.5.1 產品不啟用 line 靜置觀察期（`OpRunner::spawn` 取 `line_quiet::product_quiet_ns_for_uart`，值為 0），公式與機制保留給 0.5.2。本表的「Q」列因此改由 override 明確注入公式值驗證機制本身，預期行為不變：sw-core 測試台 `ActorRig::formula_line_quiet`／`formula_line_quiet_controlled` 與 sw-daemon 測試台 `ServiceRig::build_formula_line_quiet*`（以 `set_line_quiet_formula_for_test` 各 session 依自己的 UART 設定注入）。下文出現的 `production_line_quiet*`、`build_product_line_quiet*` 為改名前的名稱，現在分別是 `formula_line_quiet*`、`build_formula_line_quiet*`；「產品值」「產品 Q」一律指該注入的公式值。0.5.1 的產品值（Q＝0）另由 `bc22_q_off_product_noisy_console_completes_without_q`、`bc22_q_off_product_plain_command_completes_at_prompt_batch`（產品 rig，不設 override）與 `line_quiet::tests::bc22_product_line_quiet_is_off_in_0_5_1` 驗證。
>
> **0.5.2 起（BC-30，issue 363）**：產品 Q 恢復為公式值，並加上飢餓上限 C（500 ms，且不小於 2Q）。上述三個 0.5.1 產品值測試沿用原名，預期改為 0.5.2 產品值；「公式 Q」與產品值相同，本表各列的等待不超過 C，預期不變。上限的情況表見 `crates/sw-core/tests/i363_quiet_starvation.rs`。

**範圍狀態：**列 151～187 的既有向量與列 169 已逐子例列出；列 188～224 為 h4b 子例（均已交付；各列「紅綠」欄記錄修前紅燈，最終綠燈見末節 h4d3），列 004、123、124、144 已由 h4c 完成。列 169 的批次 hook 自 h4c6b 起在靜置未滿分支先做一次純分類（只在 test-fakes hook 安裝時執行，不寫 evidence、不觸發 decision／evaluated hook），於「該批分類完成、尚未提交」時發出，三子例逐批斷言已分類出候選且仍 running；Q override 為 55,555,555 ns。

符號：`P="root@t:/# "`；`L1="[   12.3] eth0: link up"`；`L2="[   12.4] eth1: link down"`；`RI=(?m)^root@t:.*# `；`RS=.*[$#] $`；`RT=(?m)[>#]\s*$`。`e="printf X\r\n"`；`x="X\r\n"`；`n="\r\n"`。各列模式為 line、無 human、無 trim；命令 TX／echo 分別為 `printf X\n`／`printf X\r\n`，原始刺激為 `echo hi\n`／`echo hi\r\n`。本表的終態是設計預期；列測試不需逐列 Q 時間資格；由 h4b／h4c 驗證。

修前紀錄 `target/r2f2/h4a3-logs/sw-core-r2.log` 在 HEAD `bce7b267`、乾淨工作樹執行，檔案 sha256 與命令在 log 開頭；紅燈表示節點 FAIL，首個失敗之後的斷言未執行；修後綠燈見末節「h4d3：最終驗收、L1 登記與稽核」。META 與 capture 未宣稱；RX／WAL／mirror 未宣稱。Q 時間資格由 h4b／h4c 驗證，不要求逐列重複。

| 列／子例 | 刺激、regex、E、行首來源、human、模式與 fixture | 完整 nodeid | command.get status／stdout／partial／error_code／recovery_action | E 前→後／救援 TX／session | META | RX／WAL／mirror | 修前紅燈 log | 修後綠燈 log |
|---|---|---|---|---|---|---|---|---|
| 151.01 | RI；E=P；echo＋`X\r\n`＋P＋L1＋`\r\n`；TX 邊界；line；無 human；ActorRig | `cargo:sw-core::command_exec::bc22_daily_row_151` | done；stdout=`X\n`＋L1；partial=true；error_code=null；recovery_action=null；完成時刻：最後活動後 Q（Q 時間資格由列 196、197 與兩鮑率 Q 邊界節點驗證） | P→P；救援 TX=0；READY | 不宣稱（h4c 定義） | 不宣稱 | `h4a3-logs/sw-core-r2.log`：修前紅（FAIL，後續斷言未必執行） | 綠：sw-core 全套 @`ac9e5f39`（`target/r2f2/h4d3-logs/sw-core-full.log`，2464 passed／0 failed） |
| 151.02 原始刺激 | RI；E=P；`echo hi\r\nhi\r\n`＋P＋L1＋`\r\n`；TX 邊界；line；無 human；ActorRig | `cargo:sw-core::command_exec::bc22_daily_row_151_original_echo_hi_kernel_log` | done；stdout=`hi\n`＋L1；partial=true；error_code=null；recovery_action=null；完成時刻：最後活動後 Q（Q 時間資格由列 196、197 與兩鮑率 Q 邊界節點驗證） | P→P；救援 TX=0；READY | 不宣稱（h4c 定義） | 不宣稱 | `h4a3-logs/sw-core-r2.log`：修前紅（FAIL，後續斷言未必執行） | 綠：sw-core 全套 @`ac9e5f39`（`target/r2f2/h4d3-logs/sw-core-full.log`，2464 passed／0 failed） |
| 152.01 | RI；E=∅；echo＋`X\r\n`＋P＋L1＋`\r\n`；TX 邊界；line；無 human；ActorRig | `cargo:sw-core::command_exec::bc22_daily_row_152` | done；stdout=`X\n`＋P＋L1；partial=true；error_code=null；recovery_action=null；完成時刻：最後活動後 Q（Q 時間資格由列 196、197 與兩鮑率 Q 邊界節點驗證） | ∅→∅；救援 TX=0；READY | 不宣稱（h4c 定義） | 不宣稱 | `h4a3-logs/sw-core-r2.log`：修前紅（FAIL，後續斷言未必執行） | 綠：sw-core 全套 @`ac9e5f39`（`target/r2f2/h4d3-logs/sw-core-full.log`，2464 passed／0 failed） |
| 152.02 原始刺激 | RI；E=∅；`echo hi\r\nhi\r\n`＋P＋L1＋`\r\n`；TX 邊界；line；無 human；ActorRig | `cargo:sw-core::command_exec::bc22_daily_row_152_original_echo_hi_kernel_log` | done；stdout=`hi\n`＋P＋L1；partial=true；error_code=null；recovery_action=null；完成時刻：最後活動後 Q（Q 時間資格由列 196、197 與兩鮑率 Q 邊界節點驗證） | ∅→∅；救援 TX=0；READY | 不宣稱（h4c 定義） | 不宣稱 | `h4a3-logs/sw-core-r2.log`：修前紅（FAIL，後續斷言未必執行） | 綠：sw-core 全套 @`ac9e5f39`（`target/r2f2/h4d3-logs/sw-core-full.log`，2464 passed／0 failed） |
| 153.01 | RS；E=P；echo＋`X\r\n`＋P＋L1＋`\r\n`；TX 邊界；line；無 human；ActorRig | `cargo:sw-core::command_exec::bc22_daily_row_153` | done；stdout=`X\n`＋L1；partial=true；error_code=null；recovery_action=null；完成時刻：最後活動後 Q（Q 時間資格由列 196、197 與兩鮑率 Q 邊界節點驗證） | P→P；救援 TX=0；READY | 不宣稱（h4c 定義） | 不宣稱 | `h4a3-logs/sw-core-r2.log`：修前紅（FAIL，後續斷言未必執行） | 綠：sw-core 全套 @`ac9e5f39`（`target/r2f2/h4d3-logs/sw-core-full.log`，2464 passed／0 failed） |
| 153.02 原始刺激 | RS；E=P；`echo hi\r\nhi\r\n`＋P＋L1＋`\r\n`；TX 邊界；line；無 human；ActorRig | `cargo:sw-core::command_exec::bc22_daily_row_153_original_echo_hi_kernel_log` | done；stdout=`hi\n`＋L1；partial=true；error_code=null；recovery_action=null；完成時刻：最後活動後 Q（Q 時間資格由列 196、197 與兩鮑率 Q 邊界節點驗證） | P→P；救援 TX=0；READY | 不宣稱（h4c 定義） | 不宣稱 | `h4a3-logs/sw-core-r2.log`：修前紅（FAIL，後續斷言未必執行） | 綠：sw-core 全套 @`ac9e5f39`（`target/r2f2/h4d3-logs/sw-core-full.log`，2464 passed／0 failed） |
| 154.01 | RS；E=∅；echo＋`X\r\n`＋P＋L1＋`\r\n`；TX 邊界；line；無 human；ActorRig | `cargo:sw-core::command_exec::bc22_daily_row_154` | done；stdout=`X\n`＋P＋L1；partial=true；error_code=null；recovery_action=null；完成時刻：最後活動後 Q（Q 時間資格由列 196、197 與兩鮑率 Q 邊界節點驗證） | ∅→∅；救援 TX=0；READY | 不宣稱（h4c 定義） | 不宣稱 | `h4a3-logs/sw-core-r2.log`：修前紅（FAIL，後續斷言未必執行） | 綠：sw-core 全套 @`ac9e5f39`（`target/r2f2/h4d3-logs/sw-core-full.log`，2464 passed／0 failed） |
| 154.02 原始刺激 | RS；E=∅；`echo hi\r\nhi\r\n`＋P＋L1＋`\r\n`；TX 邊界；line；無 human；ActorRig | `cargo:sw-core::command_exec::bc22_daily_row_154_original_echo_hi_kernel_log` | done；stdout=`hi\n`＋P＋L1；partial=true；error_code=null；recovery_action=null；完成時刻：最後活動後 Q（Q 時間資格由列 196、197 與兩鮑率 Q 邊界節點驗證） | ∅→∅；救援 TX=0；READY | 不宣稱（h4c 定義） | 不宣稱 | `h4a3-logs/sw-core-r2.log`：修前紅（FAIL，後續斷言未必執行） | 綠：sw-core 全套 @`ac9e5f39`（`target/r2f2/h4d3-logs/sw-core-full.log`，2464 passed／0 failed） |
| 155.01 | RT；E=P（人工注入）；echo＋`X\r\n`＋P＋L1＋`\r\n`；TX 邊界；line；無 human；ActorRig | `cargo:sw-core::command_exec::bc22_daily_row_155` | done；stdout=`X\n`＋L1；partial=true；error_code=null；recovery_action=null；完成時刻：最後活動後 Q（Q 時間資格由列 196、197 與兩鮑率 Q 邊界節點驗證） | P（人工注入）→P（人工注入）；救援 TX=0；READY | 不宣稱（h4c 定義） | 不宣稱 | `h4a3-logs/sw-core-r2.log`：修前紅（FAIL，後續斷言未必執行） | 綠：sw-core 全套 @`ac9e5f39`（`target/r2f2/h4d3-logs/sw-core-full.log`，2464 passed／0 failed） |
| 156.01 | RT；E=∅；echo＋`X\r\n`＋P＋L1＋`\r\n`；TX 邊界；line；無 human；ActorRig | `cargo:sw-core::command_exec::bc22_daily_row_156` | done；stdout=`X\n`＋P＋L1；partial=true；error_code=null；recovery_action=null；完成時刻：最後活動後 Q（Q 時間資格由列 196、197 與兩鮑率 Q 邊界節點驗證） | ∅→∅；救援 TX=0；READY | 不宣稱（h4c 定義） | 不宣稱 | `h4a3-logs/sw-core-r2.log`：修前紅（FAIL，後續斷言未必執行） | 綠：sw-core 全套 @`ac9e5f39`（`target/r2f2/h4d3-logs/sw-core-full.log`，2464 passed／0 failed） |
| 156.02 原始刺激 | RT；E=∅；`echo hi\r\nhi\r\n`＋P＋L1＋`\r\n`；TX 邊界；line；無 human；ActorRig | `cargo:sw-core::command_exec::bc22_daily_row_156_original_echo_hi_kernel_log` | done；stdout=`hi\n`＋P＋L1；partial=true；error_code=null；recovery_action=null；完成時刻：最後活動後 Q（Q 時間資格由列 196、197 與兩鮑率 Q 邊界節點驗證） | ∅→∅；救援 TX=0；READY | 不宣稱（h4c 定義） | 不宣稱 | `h4a3-logs/sw-core-r2.log`：修前紅（FAIL，後續斷言未必執行） | 綠：sw-core 全套 @`ac9e5f39`（`target/r2f2/h4d3-logs/sw-core-full.log`，2464 passed／0 failed） |
| 157.01 | RI；E=P；echo＋`X\r\n`＋P＋L1＋`\r\n`＋L2＋`\r\n`；TX 邊界；line；無 human；ActorRig | `cargo:sw-core::command_exec::bc22_daily_row_157` | done；stdout=`X\n`＋L1＋`\n`＋L2；partial=true；error_code=null；recovery_action=null；完成時刻：最後活動後 Q（Q 時間資格由列 196、197 與兩鮑率 Q 邊界節點驗證） | P→P；救援 TX=0；READY | 不宣稱（h4c 定義） | 不宣稱 | `h4a3-logs/sw-core-r2.log`：修前紅（FAIL，後續斷言未必執行） | 綠：sw-core 全套 @`ac9e5f39`（`target/r2f2/h4d3-logs/sw-core-full.log`，2464 passed／0 failed） |
| 158.01 | RI；E=∅；echo＋`X\r\n`＋P＋L1＋`\r\n`＋L2＋`\r\n`；TX 邊界；line；無 human；ActorRig | `cargo:sw-core::command_exec::bc22_daily_row_158` | done；stdout=`X\n`＋P＋L1＋`\n`＋L2；partial=true；error_code=null；recovery_action=null；完成時刻：最後活動後 Q（Q 時間資格由列 196、197 與兩鮑率 Q 邊界節點驗證） | ∅→∅；救援 TX=0；READY | 不宣稱（h4c 定義） | 不宣稱 | `h4a3-logs/sw-core-r2.log`：修前紅（FAIL，後續斷言未必執行） | 綠：sw-core 全套 @`ac9e5f39`（`target/r2f2/h4d3-logs/sw-core-full.log`，2464 passed／0 failed） |
| 159.01 | RS；E=P；echo＋`X\r\n`＋P＋L1＋`\r\n`＋L2＋`\r\n`；TX 邊界；line；無 human；ActorRig | `cargo:sw-core::command_exec::bc22_daily_row_159` | done；stdout=`X\n`＋L1＋`\n`＋L2；partial=true；error_code=null；recovery_action=null；完成時刻：最後活動後 Q（Q 時間資格由列 196、197 與兩鮑率 Q 邊界節點驗證） | P→P；救援 TX=0；READY | 不宣稱（h4c 定義） | 不宣稱 | `h4a3-logs/sw-core-r2.log`：修前紅（FAIL，後續斷言未必執行） | 綠：sw-core 全套 @`ac9e5f39`（`target/r2f2/h4d3-logs/sw-core-full.log`，2464 passed／0 failed） |
| 160.01 | RS；E=∅；echo＋`X\r\n`＋P＋L1＋`\r\n`＋L2＋`\r\n`；TX 邊界；line；無 human；ActorRig | `cargo:sw-core::command_exec::bc22_daily_row_160` | done；stdout=`X\n`＋P＋L1＋`\n`＋L2；partial=true；error_code=null；recovery_action=null；完成時刻：最後活動後 Q（Q 時間資格由列 196、197 與兩鮑率 Q 邊界節點驗證） | ∅→∅；救援 TX=0；READY | 不宣稱（h4c 定義） | 不宣稱 | `h4a3-logs/sw-core-r2.log`：修前紅（FAIL，後續斷言未必執行） | 綠：sw-core 全套 @`ac9e5f39`（`target/r2f2/h4d3-logs/sw-core-full.log`，2464 passed／0 failed） |
| 161.01 | RT；E=P（人工注入）；echo＋`X\r\n`＋P＋L1＋`\r\n`＋L2＋`\r\n`；TX 邊界；line；無 human；ActorRig | `cargo:sw-core::command_exec::bc22_daily_row_161` | done；stdout=`X\n`＋L1＋`\n`＋L2；partial=true；error_code=null；recovery_action=null；完成時刻：最後活動後 Q（Q 時間資格由列 196、197 與兩鮑率 Q 邊界節點驗證） | P（人工注入）→P（人工注入）；救援 TX=0；READY | 不宣稱（h4c 定義） | 不宣稱 | `h4a3-logs/sw-core-r2.log`：修前紅（FAIL，後續斷言未必執行） | 綠：sw-core 全套 @`ac9e5f39`（`target/r2f2/h4d3-logs/sw-core-full.log`，2464 passed／0 failed） |
| 162.01 | RT；E=∅；echo＋`X\r\n`＋P＋L1＋`\r\n`＋L2＋`\r\n`；TX 邊界；line；無 human；ActorRig | `cargo:sw-core::command_exec::bc22_daily_row_162` | done；stdout=`X\n`＋P＋L1＋`\n`＋L2；partial=true；error_code=null；recovery_action=null；完成時刻：最後活動後 Q（Q 時間資格由列 196、197 與兩鮑率 Q 邊界節點驗證） | ∅→∅；救援 TX=0；READY | 不宣稱（h4c 定義） | 不宣稱 | `h4a3-logs/sw-core-r2.log`：修前紅（FAIL，後續斷言未必執行） | 綠：sw-core 全套 @`ac9e5f39`（`target/r2f2/h4d3-logs/sw-core-full.log`，2464 passed／0 failed） |

| 163.01 | RI；E=P；首批 `e+x+P` 已採用後，注入 `L1+n`；後到資料不回填；TX 邊界；line；無 human；ActorRig | `cargo:sw-core::command_exec::bc22_daily_row_163` | done；stdout=`X`；partial=false；error_code=null；recovery_action=null；最後活動後 Q（Q 時間資格由列 196、197 與兩鮑率 Q 邊界節點驗證） | P→P；救援 TX=0；READY | 不宣稱 | 不宣稱 | `h4a3-logs/sw-core-r2.log`：修前綠（regression） | 綠：sw-core 全套 @`ac9e5f39`（`target/r2f2/h4d3-logs/sw-core-full.log`，2464 passed／0 failed） |
| 164.01 | RS；E=P；首批 `e+x+P` 已採用後，注入 `L1+n`；後到資料不回填；TX 邊界；line；無 human；ActorRig | `cargo:sw-core::command_exec::bc22_daily_row_164` | done；stdout=`X`；partial=false；error_code=null；recovery_action=null；最後活動後 Q（Q 時間資格由列 196、197 與兩鮑率 Q 邊界節點驗證） | P→P；救援 TX=0；READY | 不宣稱 | 不宣稱 | `h4a3-logs/sw-core-r2.log`：修前綠（regression） | 綠：sw-core 全套 @`ac9e5f39`（`target/r2f2/h4d3-logs/sw-core-full.log`，2464 passed／0 failed） |
| 165.01 | RT；E=∅；首批 `e+x+P` 已採用後，注入 `L1+n`；後到資料不回填；TX 邊界；line；無 human；ActorRig | `cargo:sw-core::command_exec::bc22_daily_row_165` | done；stdout=`X\n`＋P；partial=true；error_code=null；recovery_action=null；最後活動後 Q（Q 時間資格由列 196、197 與兩鮑率 Q 邊界節點驗證） | ∅→∅；救援 TX=0；READY | 不宣稱 | 不宣稱 | `h4a3-logs/sw-core-r2.log`：修前綠（regression） | 綠：sw-core 全套 @`ac9e5f39`（`target/r2f2/h4d3-logs/sw-core-full.log`，2464 passed／0 failed） |
| 166.01 | RI；E=P；首批 `e+x+P` 判定後、採用前注入 `L1+n`；舊判定 stale；TX 邊界；line；無 human；ActorRig | `cargo:sw-core::command_exec::bc22_daily_row_166` | done；stdout=`X\n`＋L1；partial=true；error_code=null；recovery_action=null；最後活動後 Q（Q 時間資格由列 196、197 與兩鮑率 Q 邊界節點驗證） | P→P；救援 TX=0；READY | 不宣稱 | 不宣稱 | `h4a3-logs/sw-core-r2.log`：修前紅（FAIL，後續斷言未必執行） | 綠：sw-core 全套 @`ac9e5f39`（`target/r2f2/h4d3-logs/sw-core-full.log`，2464 passed／0 failed） |
| 167.01 | RS；E=P；首批 `e+x+P` 判定後、採用前注入 `L1+n`；舊判定 stale；TX 邊界；line；無 human；ActorRig | `cargo:sw-core::command_exec::bc22_daily_row_167` | done；stdout=`X\n`＋L1；partial=true；error_code=null；recovery_action=null；最後活動後 Q（Q 時間資格由列 196、197 與兩鮑率 Q 邊界節點驗證） | P→P；救援 TX=0；READY | 不宣稱 | 不宣稱 | `h4a3-logs/sw-core-r2.log`：修前紅（FAIL，後續斷言未必執行） | 綠：sw-core 全套 @`ac9e5f39`（`target/r2f2/h4d3-logs/sw-core-full.log`，2464 passed／0 failed） |
| 168.01 | RT；E=∅；首批 `e+x+P` 判定後、採用前注入 `L1+n`；舊判定 stale；TX 邊界；line；無 human；ActorRig | `cargo:sw-core::command_exec::bc22_daily_row_168` | done；stdout=`X\n`＋P＋L1；partial=true；error_code=null；recovery_action=null；最後活動後 Q（Q 時間資格由列 196、197 與兩鮑率 Q 邊界節點驗證） | ∅→∅；救援 TX=0；READY | 不宣稱 | 不宣稱 | `h4a3-logs/sw-core-r2.log`：修前紅（FAIL，後續斷言未必執行） | 綠：sw-core 全套 @`ac9e5f39`（`target/r2f2/h4d3-logs/sw-core-full.log`，2464 passed／0 failed） |
| 170.01 | RI；E=P；單批 `e+x+P+n+L1+n`；TX 邊界；line；無 human；ActorRig | `cargo:sw-core::command_exec::bc22_daily_row_170` | done；stdout=`X\n\n`＋L1；partial=true；error_code=null；recovery_action=null；最後活動後 Q（Q 時間資格由列 196、197 與兩鮑率 Q 邊界節點驗證） | P→P；救援 TX=0；READY | 不宣稱 | 不宣稱 | `h4a3-logs/sw-core-r2.log`：修前紅（FAIL，後續斷言未必執行） | 綠：sw-core 全套 @`ac9e5f39`（`target/r2f2/h4d3-logs/sw-core-full.log`，2464 passed／0 failed） |
| 171.01 | RS；E=P；單批 `e+x+P+n+L1+n`；TX 邊界；line；無 human；ActorRig | `cargo:sw-core::command_exec::bc22_daily_row_171` | done；stdout=`X\n\n`＋L1；partial=true；error_code=null；recovery_action=null；最後活動後 Q（Q 時間資格由列 196、197 與兩鮑率 Q 邊界節點驗證） | P→P；救援 TX=0；READY | 不宣稱 | 不宣稱 | `h4a3-logs/sw-core-r2.log`：修前紅（FAIL，後續斷言未必執行） | 綠：sw-core 全套 @`ac9e5f39`（`target/r2f2/h4d3-logs/sw-core-full.log`，2464 passed／0 failed） |
| 172.01 | RT；E=∅；單批 `e+x+P+n+L1+n`；TX 邊界；line；無 human；ActorRig | `cargo:sw-core::command_exec::bc22_daily_row_172` | done；stdout=`X\n`＋P＋`\n`＋L1；partial=true；error_code=null；recovery_action=null；最後活動後 Q（Q 時間資格由列 196、197 與兩鮑率 Q 邊界節點驗證） | ∅→∅；救援 TX=0；READY | 不宣稱 | 不宣稱 | `h4a3-logs/sw-core-r2.log`：修前紅（FAIL，後續斷言未必執行） | 綠：sw-core 全套 @`ac9e5f39`（`target/r2f2/h4d3-logs/sw-core-full.log`，2464 passed／0 failed） |
| 173.01 | RI；E=P；單批 `e+x+P+L1`、末尾無 LF；line；無 human；ActorRig | `cargo:sw-core::command_exec::bc22_daily_row_173` | error；stdout=`X\n`＋P＋L1；partial=true；error_code=PROMPT_TIMEOUT；recovery_action=NONE；deadline | P→P；救援 TX=0；READY | 不宣稱 | 不宣稱 | `h4a3-logs/sw-core-r2.log`：修前綠（regression） | 綠：sw-core 全套 @`ac9e5f39`（`target/r2f2/h4d3-logs/sw-core-full.log`，2464 passed／0 failed） |
| 173.02 | RS；E=P；單批 `e+x+P+L1`、末尾無 LF；line；無 human；ActorRig | `cargo:sw-core::command_exec::bc22_daily_row_173` | error；stdout=`空字串`；partial=true；error_code=PROMPT_TIMEOUT；recovery_action=NONE；deadline | P→P；救援 TX=0；ATTACHED | 不宣稱 | 不宣稱 | `h4a3-logs/sw-core-r2.log`：修前綠（regression） | 綠：sw-core 全套 @`ac9e5f39`（`target/r2f2/h4d3-logs/sw-core-full.log`，2464 passed／0 failed） |
| 173.03 | RT；E=∅；單批 `e+x+P+L1`、末尾無 LF；line；無 human；ActorRig | `cargo:sw-core::command_exec::bc22_daily_row_173` | error；stdout=`空字串`；partial=true；error_code=PROMPT_TIMEOUT；recovery_action=NONE；deadline | ∅→∅；救援 TX=0；ATTACHED | 不宣稱 | 不宣稱 | `h4a3-logs/sw-core-r2.log`：修前綠（regression） | 綠：sw-core 全套 @`ac9e5f39`（`target/r2f2/h4d3-logs/sw-core-full.log`，2464 passed／0 failed） |

| 174.01 | RI；E=P；RX=`pri`＋L1＋n＋`ntf X`＋n＋x＋P；line；無 human；ActorRig | `cargo:sw-core::command_exec::bc22_daily_row_174` | done；stdout=`pri`＋L1＋`\nntf X\nX`；partial=false；error_code=null；recovery_action=null；最後活動後 Q（Q 時間資格由列 196、197 與兩鮑率 Q 邊界節點驗證） | P→P；救援 TX=0；READY | 不宣稱 | 不宣稱 | `h4a3-logs/sw-core-r2.log`：修前綠（regression） | 綠：sw-core 全套 @`ac9e5f39`（`target/r2f2/h4d3-logs/sw-core-full.log`，2464 passed／0 failed） |
| 174.02 | RI；E=P；RX=`ec`＋L1＋n＋`ho hi`＋n＋`hi`＋n＋P；line；無 human；ActorRig | `cargo:sw-core::command_exec::bc22_daily_row_174_probe_echo_hi` | done；stdout=`ec`＋L1＋`\nho hi\nhi`；partial=false；error_code=null；recovery_action=null；最後活動後 Q（Q 時間資格由列 196、197 與兩鮑率 Q 邊界節點驗證） | P→P；救援 TX=0；READY | 不宣稱 | 不宣稱 | `h4a3-logs/sw-core-r2.log`：修前綠（regression） | 綠：sw-core 全套 @`ac9e5f39`（`target/r2f2/h4d3-logs/sw-core-full.log`，2464 passed／0 failed） |
| 175.01 | RS；E=P；RX=`pri`＋L1＋n＋`ntf X`＋n＋x＋P；line；無 human；ActorRig | `cargo:sw-core::command_exec::bc22_daily_row_175` | done；stdout=`pri`＋L1＋`\nntf X\nX`；partial=false；error_code=null；recovery_action=null；最後活動後 Q（Q 時間資格由列 196、197 與兩鮑率 Q 邊界節點驗證） | P→P；救援 TX=0；READY | 不宣稱 | 不宣稱 | `h4a3-logs/sw-core-r2.log`：修前綠（regression） | 綠：sw-core 全套 @`ac9e5f39`（`target/r2f2/h4d3-logs/sw-core-full.log`，2464 passed／0 failed） |
| 175.02 | RS；E=P；RX=`ec`＋L1＋n＋`ho hi`＋n＋`hi`＋n＋P；line；無 human；ActorRig | `cargo:sw-core::command_exec::bc22_daily_row_175_probe_echo_hi` | done；stdout=`ec`＋L1＋`\nho hi\nhi`；partial=false；error_code=null；recovery_action=null；最後活動後 Q（Q 時間資格由列 196、197 與兩鮑率 Q 邊界節點驗證） | P→P；救援 TX=0；READY | 不宣稱 | 不宣稱 | `h4a3-logs/sw-core-r2.log`：修前綠（regression） | 綠：sw-core 全套 @`ac9e5f39`（`target/r2f2/h4d3-logs/sw-core-full.log`，2464 passed／0 failed） |
| 176.01 | RT；E=∅；RX=`pri`＋L1＋n＋`ntf X`＋n＋x＋P；line；無 human；ActorRig | `cargo:sw-core::command_exec::bc22_daily_row_176` | done；stdout=`pri`＋L1＋`\nntf X\nX`＋`\n`＋P；partial=true；error_code=null；recovery_action=null；最後活動後 Q（Q 時間資格由列 196、197 與兩鮑率 Q 邊界節點驗證） | ∅→∅；救援 TX=0；READY | 不宣稱 | 不宣稱 | `h4a3-logs/sw-core-r2.log`：修前綠（regression） | 綠：sw-core 全套 @`ac9e5f39`（`target/r2f2/h4d3-logs/sw-core-full.log`，2464 passed／0 failed） |
| 176.02 | RT；E=∅；RX=`ec`＋L1＋n＋`ho hi`＋n＋`hi`＋n＋P；line；無 human；ActorRig | `cargo:sw-core::command_exec::bc22_daily_row_176_probe_echo_hi` | done；stdout=`ec`＋L1＋`\nho hi\nhi`＋`\n`＋P；partial=true；error_code=null；recovery_action=null；最後活動後 Q（Q 時間資格由列 196、197 與兩鮑率 Q 邊界節點驗證） | ∅→∅；救援 TX=0；READY | 不宣稱 | 不宣稱 | `h4a3-logs/sw-core-r2.log`：修前綠（regression） | 綠：sw-core 全套 @`ac9e5f39`（`target/r2f2/h4d3-logs/sw-core-full.log`，2464 passed／0 failed） |
| 177.01 | RI；E=P；RX=L1＋n＋e＋x＋P；line；無 human；ActorRig | `cargo:sw-core::command_exec::bc22_daily_row_177` | done；stdout=`X`；partial=false；error_code=null；recovery_action=null；最後活動後 Q（Q 時間資格由列 196、197 與兩鮑率 Q 邊界節點驗證） | P→P；救援 TX=0；READY | 不宣稱 | 不宣稱 | `h4a3-logs/sw-core-r2.log`：修前綠（regression） | 綠：sw-core 全套 @`ac9e5f39`（`target/r2f2/h4d3-logs/sw-core-full.log`，2464 passed／0 failed） |
| 177.02 | RI；E=P；RX=L1＋n＋`echo hi`＋n＋`hi`＋n＋P；line；無 human；ActorRig | `cargo:sw-core::command_exec::bc22_daily_row_177_probe_echo_hi` | done；stdout=`hi`；partial=false；error_code=null；recovery_action=null；最後活動後 Q（Q 時間資格由列 196、197 與兩鮑率 Q 邊界節點驗證） | P→P；救援 TX=0；READY | 不宣稱 | 不宣稱 | `h4a3-logs/sw-core-r2.log`：修前綠（regression） | 綠：sw-core 全套 @`ac9e5f39`（`target/r2f2/h4d3-logs/sw-core-full.log`，2464 passed／0 failed） |
| 178.01 | RS；E=P；RX=L1＋n＋e＋x＋P；line；無 human；ActorRig | `cargo:sw-core::command_exec::bc22_daily_row_178` | done；stdout=`X`；partial=false；error_code=null；recovery_action=null；最後活動後 Q（Q 時間資格由列 196、197 與兩鮑率 Q 邊界節點驗證） | P→P；救援 TX=0；READY | 不宣稱 | 不宣稱 | `h4a3-logs/sw-core-r2.log`：修前綠（regression） | 綠：sw-core 全套 @`ac9e5f39`（`target/r2f2/h4d3-logs/sw-core-full.log`，2464 passed／0 failed） |
| 178.02 | RS；E=P；RX=L1＋n＋`echo hi`＋n＋`hi`＋n＋P；line；無 human；ActorRig | `cargo:sw-core::command_exec::bc22_daily_row_178_probe_echo_hi` | done；stdout=`hi`；partial=false；error_code=null；recovery_action=null；最後活動後 Q（Q 時間資格由列 196、197 與兩鮑率 Q 邊界節點驗證） | P→P；救援 TX=0；READY | 不宣稱 | 不宣稱 | `h4a3-logs/sw-core-r2.log`：修前綠（regression） | 綠：sw-core 全套 @`ac9e5f39`（`target/r2f2/h4d3-logs/sw-core-full.log`，2464 passed／0 failed） |
| 179.01 | RT；E=∅；RX=L1＋n＋e＋x＋P；line；無 human；ActorRig | `cargo:sw-core::command_exec::bc22_daily_row_179` | done；stdout=`X`＋`\n`＋P；partial=true；error_code=null；recovery_action=null；最後活動後 Q（Q 時間資格由列 196、197 與兩鮑率 Q 邊界節點驗證） | ∅→∅；救援 TX=0；READY | 不宣稱 | 不宣稱 | `h4a3-logs/sw-core-r2.log`：修前綠（regression） | 綠：sw-core 全套 @`ac9e5f39`（`target/r2f2/h4d3-logs/sw-core-full.log`，2464 passed／0 failed） |
| 179.02 | RT；E=∅；RX=L1＋n＋`echo hi`＋n＋`hi`＋n＋P；line；無 human；ActorRig | `cargo:sw-core::command_exec::bc22_daily_row_179_probe_echo_hi` | done；stdout=`hi`＋`\n`＋P；partial=true；error_code=null；recovery_action=null；最後活動後 Q（Q 時間資格由列 196、197 與兩鮑率 Q 邊界節點驗證） | ∅→∅；救援 TX=0；READY | 不宣稱 | 不宣稱 | `h4a3-logs/sw-core-r2.log`：修前綠（regression） | 綠：sw-core 全套 @`ac9e5f39`（`target/r2f2/h4d3-logs/sw-core-full.log`，2464 passed／0 failed） |
| 180.01 | RI；E=P；RX=e＋x＋L1＋n＋P；line；無 human；ActorRig | `cargo:sw-core::command_exec::bc22_daily_row_180` | done；stdout=`X\n`＋L1；partial=false；error_code=null；recovery_action=null；最後活動後 Q（Q 時間資格由列 196、197 與兩鮑率 Q 邊界節點驗證） | P→P；救援 TX=0；READY | 不宣稱 | 不宣稱 | `h4a3-logs/sw-core-r2.log`：修前綠（regression） | 綠：sw-core 全套 @`ac9e5f39`（`target/r2f2/h4d3-logs/sw-core-full.log`，2464 passed／0 failed） |
| 180.02 | RI；E=P；RX=`echo hi`＋n＋`hi`＋n＋L1＋n＋P；line；無 human；ActorRig | `cargo:sw-core::command_exec::bc22_daily_row_180_probe_echo_hi` | done；stdout=`hi\n`＋L1；partial=false；error_code=null；recovery_action=null；最後活動後 Q（Q 時間資格由列 196、197 與兩鮑率 Q 邊界節點驗證） | P→P；救援 TX=0；READY | 不宣稱 | 不宣稱 | `h4a3-logs/sw-core-r2.log`：修前綠（regression） | 綠：sw-core 全套 @`ac9e5f39`（`target/r2f2/h4d3-logs/sw-core-full.log`，2464 passed／0 failed） |
| 181.01 | RS；E=P；RX=e＋x＋L1＋n＋P；line；無 human；ActorRig | `cargo:sw-core::command_exec::bc22_daily_row_181` | done；stdout=`X\n`＋L1；partial=false；error_code=null；recovery_action=null；最後活動後 Q（Q 時間資格由列 196、197 與兩鮑率 Q 邊界節點驗證） | P→P；救援 TX=0；READY | 不宣稱 | 不宣稱 | `h4a3-logs/sw-core-r2.log`：修前綠（regression） | 綠：sw-core 全套 @`ac9e5f39`（`target/r2f2/h4d3-logs/sw-core-full.log`，2464 passed／0 failed） |
| 181.02 | RS；E=P；RX=`echo hi`＋n＋`hi`＋n＋L1＋n＋P；line；無 human；ActorRig | `cargo:sw-core::command_exec::bc22_daily_row_181_probe_echo_hi` | done；stdout=`hi\n`＋L1；partial=false；error_code=null；recovery_action=null；最後活動後 Q（Q 時間資格由列 196、197 與兩鮑率 Q 邊界節點驗證） | P→P；救援 TX=0；READY | 不宣稱 | 不宣稱 | `h4a3-logs/sw-core-r2.log`：修前綠（regression） | 綠：sw-core 全套 @`ac9e5f39`（`target/r2f2/h4d3-logs/sw-core-full.log`，2464 passed／0 failed） |
| 182.01 | RT；E=∅；RX=e＋x＋L1＋n＋P；line；無 human；ActorRig | `cargo:sw-core::command_exec::bc22_daily_row_182` | done；stdout=`X\n`＋L1＋`\n`＋P；partial=true；error_code=null；recovery_action=null；最後活動後 Q（Q 時間資格由列 196、197 與兩鮑率 Q 邊界節點驗證） | ∅→∅；救援 TX=0；READY | 不宣稱 | 不宣稱 | `h4a3-logs/sw-core-r2.log`：修前綠（regression） | 綠：sw-core 全套 @`ac9e5f39`（`target/r2f2/h4d3-logs/sw-core-full.log`，2464 passed／0 failed） |
| 182.02 | RT；E=∅；RX=`echo hi`＋n＋`hi`＋n＋L1＋n＋P；line；無 human；ActorRig | `cargo:sw-core::command_exec::bc22_daily_row_182_probe_echo_hi` | done；stdout=`hi\n`＋L1＋`\n`＋P；partial=true；error_code=null；recovery_action=null；最後活動後 Q（Q 時間資格由列 196、197 與兩鮑率 Q 邊界節點驗證） | ∅→∅；救援 TX=0；READY | 不宣稱 | 不宣稱 | `h4a3-logs/sw-core-r2.log`：修前綠（regression） | 綠：sw-core 全套 @`ac9e5f39`（`target/r2f2/h4d3-logs/sw-core-full.log`，2464 passed／0 failed） |

| 183.01 | RI；E=∅；human pending；RX=`\r\nX\r\n`＋P＋L1＋n；line；ActorRig | `cargo:sw-core::command_exec::bc22_daily_row_183` | error；stdout=`\nX\n`＋P＋L1＋`\n`（依既有產品與測試逐字預期）；partial=true；error_code=PROMPT_TIMEOUT；recovery_action=NONE；deadline | ∅→∅；救援 TX=0；READY | 不宣稱 | 不宣稱 | `h4a3-logs/sw-core-r2.log`：修前綠（regression） | 綠：sw-core 全套 @`ac9e5f39`（`target/r2f2/h4d3-logs/sw-core-full.log`，2464 passed／0 failed） |
| 183.02 | RI；E=P；human pending；RX=`\r\nX\r\n`＋P＋L1＋n；line；ActorRig | `cargo:sw-core::command_exec::bc22_daily_row_183` | error；stdout=`\nX\n`＋P＋L1＋`\n`（依既有產品與測試逐字預期）；partial=true；error_code=PROMPT_TIMEOUT；recovery_action=NONE；deadline | P→P；救援 TX=0；READY | 不宣稱 | 不宣稱 | `h4a3-logs/sw-core-r2.log`：修前綠（regression） | 綠：sw-core 全套 @`ac9e5f39`（`target/r2f2/h4d3-logs/sw-core-full.log`，2464 passed／0 failed） |
| 183.03 | RS；E=∅；human pending；RX=`\r\nX\r\n`＋P＋L1＋n；line；ActorRig | `cargo:sw-core::command_exec::bc22_daily_row_183` | error；stdout=`\nX\n`＋P＋L1＋`\n`（依既有產品與測試逐字預期）；partial=true；error_code=PROMPT_TIMEOUT；recovery_action=NONE；deadline | ∅→∅；救援 TX=0；READY | 不宣稱 | 不宣稱 | `h4a3-logs/sw-core-r2.log`：修前綠（regression） | 綠：sw-core 全套 @`ac9e5f39`（`target/r2f2/h4d3-logs/sw-core-full.log`，2464 passed／0 failed） |
| 183.04 | RS；E=P；human pending；RX=`\r\nX\r\n`＋P＋L1＋n；line；ActorRig | `cargo:sw-core::command_exec::bc22_daily_row_183` | error；stdout=`\nX\n`＋P＋L1＋`\n`（依既有產品與測試逐字預期）；partial=true；error_code=PROMPT_TIMEOUT；recovery_action=NONE；deadline | P→P；救援 TX=0；READY | 不宣稱 | 不宣稱 | `h4a3-logs/sw-core-r2.log`：修前綠（regression） | 綠：sw-core 全套 @`ac9e5f39`（`target/r2f2/h4d3-logs/sw-core-full.log`，2464 passed／0 failed） |
| 183.05 | RT；E=∅；human pending；RX=`\r\nX\r\n`＋P＋L1＋n；line；ActorRig | `cargo:sw-core::command_exec::bc22_daily_row_183` | error；stdout=`\nX\n`＋P＋L1＋`\n`（依既有產品與測試逐字預期）；partial=true；error_code=PROMPT_TIMEOUT；recovery_action=NONE；deadline | ∅→∅；救援 TX=0；READY | 不宣稱 | 不宣稱 | `h4a3-logs/sw-core-r2.log`：修前綠（regression） | 綠：sw-core 全套 @`ac9e5f39`（`target/r2f2/h4d3-logs/sw-core-full.log`，2464 passed／0 failed） |
| 183.06 | RT；E=P；human pending；RX=`\r\nX\r\n`＋P＋L1＋n；line；ActorRig | `cargo:sw-core::command_exec::bc22_daily_row_183` | error；stdout=`\nX\n`＋P＋L1＋`\n`（依既有產品與測試逐字預期）；partial=true；error_code=PROMPT_TIMEOUT；recovery_action=NONE；deadline | P→P；救援 TX=0；READY | 不宣稱 | 不宣稱 | `h4a3-logs/sw-core-r2.log`：修前綠（regression） | 綠：sw-core 全套 @`ac9e5f39`（`target/r2f2/h4d3-logs/sw-core-full.log`，2464 passed／0 failed） |
| 184.01 | RI；E=P；human pending；RX=`\r\nX\r\n`＋L1＋n＋P；line；ActorRig | `cargo:sw-core::command_exec::bc22_daily_row_184` | error；stdout=`X\n`＋L1；partial=true；error_code=PROMPT_TIMEOUT；recovery_action=NONE；deadline | P→P；救援 TX=0；READY | 不宣稱 | 不宣稱 | `h4a3-logs/sw-core-r2.log`：修前綠（regression） | 綠：sw-core 全套 @`ac9e5f39`（`target/r2f2/h4d3-logs/sw-core-full.log`，2464 passed／0 failed） |
| 184.02 | RS；E=P；human pending；RX=`\r\nX\r\n`＋L1＋n＋P；line；ActorRig | `cargo:sw-core::command_exec::bc22_daily_row_184` | error；stdout=`X\n`＋L1；partial=true；error_code=PROMPT_TIMEOUT；recovery_action=NONE；deadline | P→P；救援 TX=0；READY | 不宣稱 | 不宣稱 | `h4a3-logs/sw-core-r2.log`：修前綠（regression） | 綠：sw-core 全套 @`ac9e5f39`（`target/r2f2/h4d3-logs/sw-core-full.log`，2464 passed／0 failed） |
| 185.01 | RI；E=∅；human pending；RX=`\r\nX\r\n`＋L1＋n＋P；line；ActorRig | `cargo:sw-core::command_exec::bc22_daily_row_185` | error；stdout=`\nX\n`＋L1＋`\n`＋P（依既有產品與測試逐字預期）；partial=true；error_code=PROMPT_TIMEOUT；recovery_action=NONE；deadline | ∅→∅；救援 TX=0；READY | 不宣稱 | 不宣稱 | `h4a3-logs/sw-core-r2.log`：修前綠（regression） | 綠：sw-core 全套 @`ac9e5f39`（`target/r2f2/h4d3-logs/sw-core-full.log`，2464 passed／0 failed） |
| 185.02 | RS；E=∅；human pending；RX=`\r\nX\r\n`＋L1＋n＋P；line；ActorRig | `cargo:sw-core::command_exec::bc22_daily_row_185` | error；stdout=`\nX\n`＋L1＋`\n`＋P（依既有產品與測試逐字預期）；partial=true；error_code=PROMPT_TIMEOUT；recovery_action=NONE；deadline | ∅→∅；救援 TX=0；READY | 不宣稱 | 不宣稱 | `h4a3-logs/sw-core-r2.log`：修前綠（regression） | 綠：sw-core 全套 @`ac9e5f39`（`target/r2f2/h4d3-logs/sw-core-full.log`，2464 passed／0 failed） |
| 185.03 | RT；E=∅；human pending；RX=`\r\nX\r\n`＋L1＋n＋P；line；ActorRig | `cargo:sw-core::command_exec::bc22_daily_row_185` | error；stdout=`\nX\n`＋L1＋`\n`＋P（依既有產品與測試逐字預期）；partial=true；error_code=PROMPT_TIMEOUT；recovery_action=NONE；deadline | ∅→∅；救援 TX=0；READY | 不宣稱 | 不宣稱 | `h4a3-logs/sw-core-r2.log`：修前綠（regression） | 綠：sw-core 全套 @`ac9e5f39`（`target/r2f2/h4d3-logs/sw-core-full.log`，2464 passed／0 failed） |
| 186.01 | RI；E=P；human pending；RX=`pri`＋L1＋n＋`ntf X`＋n＋x＋P；line；ActorRig | `cargo:sw-core::command_exec::bc22_daily_row_186` | error；stdout=`pri`＋L1＋`\nntf X\nX`；partial=true；error_code=PROMPT_TIMEOUT；recovery_action=NONE；deadline | P→P；救援 TX=0；READY | 不宣稱 | 不宣稱 | `h4a3-logs/sw-core-r2.log`：修前綠（regression） | 綠：sw-core 全套 @`ac9e5f39`（`target/r2f2/h4d3-logs/sw-core-full.log`，2464 passed／0 failed） |
| 186.02 | RS；E=P；human pending；RX=`pri`＋L1＋n＋`ntf X`＋n＋x＋P；line；ActorRig | `cargo:sw-core::command_exec::bc22_daily_row_186` | error；stdout=`pri`＋L1＋`\nntf X\nX`；partial=true；error_code=PROMPT_TIMEOUT；recovery_action=NONE；deadline | P→P；救援 TX=0；READY | 不宣稱 | 不宣稱 | `h4a3-logs/sw-core-r2.log`：修前綠（regression） | 綠：sw-core 全套 @`ac9e5f39`（`target/r2f2/h4d3-logs/sw-core-full.log`，2464 passed／0 failed） |
| 187.01 | RT；E=∅；human pending；RX=`pri`＋L1＋n＋`ntf X`＋n＋x＋P；line；ActorRig | `cargo:sw-core::command_exec::bc22_daily_row_187` | error；stdout=`pri`＋L1＋`\nntf X\nX`＋`\n`＋P；partial=true；error_code=PROMPT_TIMEOUT；recovery_action=NONE；deadline | ∅→∅；救援 TX=0；READY | 不宣稱 | 不宣稱 | `h4a3-logs/sw-core-r2.log`：修前綠（regression） | 綠：sw-core 全套 @`ac9e5f39`（`target/r2f2/h4d3-logs/sw-core-full.log`，2464 passed／0 failed） |

## h4c 既有列與 h4a 列 169

### 逐子例與交付項目（均已交付）

| 列／子例 | 刺激與前提 | nodeid（原預定／既有） | 精確預期與證據狀態 |
|---|---|---|---|
| 004.01 | RP=`root@prplOS`、E=∅、line、無 human；TX=`printf X\n`，RX=`printf X\r\nX\r\nroot@prplOS:/# \r\n` | **h4c** `cargo:sw-core::command_exec::bc22_daily_row_004_h4_closed_prefix_no_rescue` | Q 後 done、stdout=`X\nroot@prplOS:/# `、partial=true、error_code=null、recovery_action=null、E=∅→∅、零救援、READY；`r4-sw-core.log` 修前紅（stdout 多出 `\n^C`），產品 Q＝55,555,555 ns，Q−1 ns 為 running、Q 後採用，定向通過 `h4c5-logs/r2-row004.log`；`h4a3-logs/sw-core-r2.log`：修前紅（FAIL，後續斷言未必執行） |
| 123.01 | RI、E=P、line；TX=`printf X\n`；一次 RX=`e+P+n+MORE+n+P` | **h4c** `cargo:sw-core::command_exec::bc22_daily_row_123` | Q 後 done、stdout=P＋`\nMORE`、partial=false、error_code=null、recovery_action=null、E=P→P、零救援、READY；產品 Q 配對通過：`h4c5-logs/focused-bc22_daily_row_123.log`；`h4a3-logs/sw-core-r2.log`：修前綠（regression） |
| 124.01 | RI、E=P、line；RX1=`e+P`，待採用後 RX2=`n+MORE+n+P` | **h4c** `cargo:sw-core::command_exec::bc22_daily_row_124` | RX1 通過 Q 並已採用後 done、stdout=`""`、partial=false、error_code=null、recovery_action=null、E=P→P、零救援、READY；RX2 不回填、WAL 保留；產品 Q 採用後續印配對通過：`h4c5-logs/focused-bc22_daily_row_124.log`；`h4a3-logs/sw-core-r2.log`：修前綠（regression） |
| 124.02 | 同 124.01，但 RX2 在 RX1 的 Q 前到達 | `cargo:sw-core::command_exec::bc22_daily_row_124_before_quiet` | 第二批後 Q 才 done；stdout=P＋`\nMORE`、partial=false、error_code=null、recovery_action=null、E=P→P、零救援、READY；產品 Q−1 續印、第二批 Q 採用：`h4c5-logs/focused-bc22_daily_row_124.log`；新節點已於 h4d3 登記 L1（三個 Linux 集合） |
| 144.01 | regex=`(?m)^(?:root@t:/# 丨looks# )`（表中 `丨` 表示 regex 交替符）、E=P；TX=`printf BC22_DAILY_STALE_RX\n`，先 RX=`\r\nlooks# `，再於採用前 RX=`more` | **h4c** `cargo:sw-core::command_exec::bc22_daily_row_144` | 首批 Q 後判定、RX2 使舊判定 stale 並重設 Q；期限時 error、stdout=`looks# more`、partial=true、PROMPT_TIMEOUT、NONE、E=P→P、零救援、READY；產品 Q 重設配對通過：`h4c5-logs/focused-bc22_daily_row_144.log`；`h4a3-logs/sw-core-r2.log`：修前綠（regression） |
| 169.01 | RI、E=P；第一批 `e+x+L1+n+P+L2+n`；50、100、150 ms 分別加入 L1、L2、L1 完整行；150 ms 在 deadline 當下注入後才結算；每批 hook 於該批純分類完成、尚未提交時發出，斷言 classified=true（已有候選）且 status=running；150 ms deadline 結算 | `cargo:sw-core::command_exec::bc22_daily_row_169_ri` | deadline error、stdout=`X\n`＋L1＋`\n`＋L2＋`\n`＋L1＋`\n`＋L2＋`\n`＋L1、partial=true、PROMPT_TIMEOUT、NONE、E=P→P、零救援、READY ；`h4b-logs/row-169.log`：deadline 當下注入後修前紅（FAIL，後續斷言未必執行）；h4c6b 分類後 hook：`h4c6b-logs/c-row169-green.log` |
| 169.02 | 同 169.01，RS、E=P | `cargo:sw-core::command_exec::bc22_daily_row_169_rs` | 同 169.01（含 h4c6b 分類後 hook）；`h4b-logs/row-169.log`：deadline 當下注入後修前紅（FAIL，後續斷言未必執行） |
| 169.03 | 同 169.01，RT、E=∅ | `cargo:sw-core::command_exec::bc22_daily_row_169_rt` | deadline error、stdout=`X\n`＋L1＋`\n`＋P＋L2＋`\n`＋L1＋`\n`＋L2＋`\n`＋L1、partial=true、PROMPT_TIMEOUT、NONE、E=∅→∅、零救援、READY ；`h4b-logs/row-169.log`：deadline 當下注入後修前紅（FAIL，後續斷言未必執行）；h4c6b 分類後 hook：`h4c6b-logs/c-row169-green.log` |


## h4b 子例（原預定，均已交付）

依設計第 3.6、3.7 節，以下為原表向量與測試名稱；「紅綠」欄記錄修前紅燈或既有綠（regression），h4b／h4c 後續已將全部節點轉綠，最終綠燈見末節 h4d3。設計稿中固定時間記法已按擁有者裁決改讀為 Q；50 ms 等獨立刺激間隔維持原值。205-RT 是同節點內預定子例。

| 列／子例 | 設計刺激／事件 | 設計精確預期與時間 | 完整 nodeid | 紅綠 |
|---|---|---|---|---|
| 188.01 | RI／RS；E=P；**有可證明的自身完整 echo**，RX同177或180，各一子例；human job 持續在途、raw_half_line=false，guard 保持至判定／timeout reservation；本子例=RI／RX 同 177 | D(`"X"`)、partial=false，E=P；Q，零救援 | `cargo:sw-core::command_exec::bc22_daily_row_188` | 修前綠：`h4b-logs/daily-188-189.log` |
| 188.02 | RI／RS；E=P；**有可證明的自身完整 echo**，RX同177或180，各一子例；human job 持續在途、raw_half_line=false，guard 保持至判定／timeout reservation；本子例=RI／RX 同 180 | D(`"X\n"+L1`)、partial=false，E=P；Q，零救援 | `cargo:sw-core::command_exec::bc22_daily_row_188` | 修前綠：`h4b-logs/daily-188-189.log` |
| 188.03 | RI／RS；E=P；**有可證明的自身完整 echo**，RX同177或180，各一子例；human job 持續在途、raw_half_line=false，guard 保持至判定／timeout reservation；本子例=RS／RX 同 177 | D(`"X"`)、partial=false，E=P；Q，零救援 | `cargo:sw-core::command_exec::bc22_daily_row_188` | 修前綠：`h4b-logs/daily-188-189.log` |
| 188.04 | RI／RS；E=P；**有可證明的自身完整 echo**，RX同177或180，各一子例；human job 持續在途、raw_half_line=false，guard 保持至判定／timeout reservation；本子例=RS／RX 同 180 | D(`"X\n"+L1`)、partial=false，E=P；Q，零救援 | `cargo:sw-core::command_exec::bc22_daily_row_188` | 修前綠：`h4b-logs/daily-188-189.log` |
| 189.01 | RI／RS／RT；E=∅；有自身完整 echo，RX同177或180；human job 持續在途、raw_half_line=false，guard 保持至判定／timeout reservation；本子例=RI／RX 同 177 | U(`"X\n"+P`)，E=∅；D，零救援 | `cargo:sw-core::command_exec::bc22_daily_row_189` | 修前綠：`h4b-logs/daily-188-189.log` |
| 189.02 | RI／RS／RT；E=∅；有自身完整 echo，RX同177或180；human job 持續在途、raw_half_line=false，guard 保持至判定／timeout reservation；本子例=RI／RX 同 180 | U(`"X\n"+L1+"\n"+P`)，E=∅；D，零救援 | `cargo:sw-core::command_exec::bc22_daily_row_189` | 修前綠：`h4b-logs/daily-188-189.log` |
| 189.03 | RI／RS／RT；E=∅；有自身完整 echo，RX同177或180；human job 持續在途、raw_half_line=false，guard 保持至判定／timeout reservation；本子例=RS／RX 同 177 | U(`"X\n"+P`)，E=∅；D，零救援 | `cargo:sw-core::command_exec::bc22_daily_row_189` | 修前綠：`h4b-logs/daily-188-189.log` |
| 189.04 | RI／RS／RT；E=∅；有自身完整 echo，RX同177或180；human job 持續在途、raw_half_line=false，guard 保持至判定／timeout reservation；本子例=RS／RX 同 180 | U(`"X\n"+L1+"\n"+P`)，E=∅；D，零救援 | `cargo:sw-core::command_exec::bc22_daily_row_189` | 修前綠：`h4b-logs/daily-188-189.log` |
| 189.05 | RI／RS／RT；E=∅；有自身完整 echo，RX同177或180；human job 持續在途、raw_half_line=false，guard 保持至判定／timeout reservation；本子例=RT／RX 同 177 | U(`"X\n"+P`)，E=∅；D，零救援 | `cargo:sw-core::command_exec::bc22_daily_row_189` | 修前綠：`h4b-logs/daily-188-189.log` |
| 189.06 | RI／RS／RT；E=∅；有自身完整 echo，RX同177或180；human job 持續在途、raw_half_line=false，guard 保持至判定／timeout reservation；本子例=RT／RX 同 180 | U(`"X\n"+L1+"\n"+P`)，E=∅；D，零救援 | `cargo:sw-core::command_exec::bc22_daily_row_189` | 修前綠：`h4b-logs/daily-188-189.log` |
| 190.01 | 無 echo、原無 human；`n+x+P` 判定後，提交前加入 human guard 並收 `L1+n`；RI／RS／RT各子例；本子例=RI | U(`"\nX\n"+P+L1+"\n"`)，E 不變；D，零救援；不得先發布舊成功 | `cargo:sw-core::command_exec::bc22_daily_row_190` | 修前綠，三 regex 子例均通過；`h4b-logs/r2-sw-core.log` |
| 190.02 | 無 echo、原無 human；`n+x+P` 判定後，提交前加入 human guard 並收 `L1+n`；RI／RS／RT各子例；本子例=RS | U(`"\nX\n"+P+L1+"\n"`)，E 不變；D，零救援；不得先發布舊成功 | `cargo:sw-core::command_exec::bc22_daily_row_190` | 修前綠，三 regex 子例均通過；`h4b-logs/r2-sw-core.log` |
| 190.03 | 無 echo、原無 human；`n+x+P` 判定後，提交前加入 human guard 並收 `L1+n`；RI／RS／RT各子例；本子例=RT | U(`"\nX\n"+P+L1+"\n"`)，E 不變；D，零救援；不得先發布舊成功 | `cargo:sw-core::command_exec::bc22_daily_row_190` | 修前綠，三 regex 子例均通過；`h4b-logs/r2-sw-core.log` |
| 191.01 | human 已在途；agent TX 後先單獨收 P，再收 `L1+n`，始終無自身 echo；三 regex各子例；本子例=RI | U(`P+L1+"\n"`)，E 不變；D，零救援；第一筆不得完成 | `cargo:sw-core::command_exec::bc22_daily_row_191` | 修前綠，三 regex 子例均通過；`h4b-logs/r2-sw-core.log` |
| 191.02 | human 已在途；agent TX 後先單獨收 P，再收 `L1+n`，始終無自身 echo；三 regex各子例；本子例=RS | U(`P+L1+"\n"`)，E 不變；D，零救援；第一筆不得完成 | `cargo:sw-core::command_exec::bc22_daily_row_191` | 修前綠，三 regex 子例均通過；`h4b-logs/r2-sw-core.log` |
| 191.03 | human 已在途；agent TX 後先單獨收 P，再收 `L1+n`，始終無自身 echo；三 regex各子例；本子例=RT | U(`P+L1+"\n"`)，E 不變；D，零救援；第一筆不得完成 | `cargo:sw-core::command_exec::bc22_daily_row_191` | 修前綠，三 regex 子例均通過；`h4b-logs/r2-sw-core.log` |
| 192.01 | RI／RS／RT各子例；自然 E；`e+x+P+n`，之後無 RX，救援鍵空；本子例=RI | Q：DP(`"X"`)，E=P，零救援 | `cargo:sw-core::command_exec::bc22_daily_row_192` | 節點修前紅：`h4b-logs/daily-190-195.log` |
| 192.02 | RI／RS／RT各子例；自然 E；`e+x+P+n`，之後無 RX，救援鍵空；本子例=RS | Q：DP(`"X"`)，E=P，零救援 | `cargo:sw-core::command_exec::bc22_h4b2_row_192_rs` | 修前紅：status error，預期 done；`h4b-logs/h4b2-separated-subcases.log` |
| 192.03 | RI／RS／RT各子例；自然 E；`e+x+P+n`，之後無 RX，救援鍵空；本子例=RT | Q：DP(`"X\n"+P`)，E=∅，零救援 | `cargo:sw-core::command_exec::bc22_h4b2_row_192_rt` | 修前紅：status error，預期 done；`h4b-logs/h4b2-separated-subcases.log` |
| 193.01 | RI／RS；E=P；RX同151；`[CTRL_C]`，回`^C+n+P`；本子例=RI | Q：DP(`"X\n"+L1`)，零救援 | `cargo:sw-core::command_exec::bc22_daily_row_193` | 節點修前紅：`h4b-logs/daily-190-195.log` |
| 193.02 | RI／RS；E=P；RX同151；`[CTRL_C]`，回`^C+n+P`；本子例=RS | Q：DP(`"X\n"+L1`)，零救援 | `cargo:sw-core::command_exec::bc22_h4b2_row_193_rs` | 修前紅：stdout 含 prompt 與救援回應；`h4b-logs/h4b2-separated-subcases.log` |
| 194.01 | RT／∅；同193 | Q：DP(`"X\n"+P+L1`)，零救援 | `cargo:sw-core::command_exec::bc22_daily_row_194` | 節點修前紅：`h4b-logs/daily-190-195.log` |
| 195.01 | RI／RS／RT各子例；RX同151；`[CTRL_C]`，救援無回應；本子例=RI | Q：DP(`"X\n"+L1`)，自然 E=P，零救援 | `cargo:sw-core::command_exec::bc22_daily_row_195` | 節點修前紅：`h4b-logs/daily-190-195.log` |
| 195.02 | RI／RS／RT各子例；RX同151；`[CTRL_C]`，救援無回應；本子例=RS | Q：DP(`"X\n"+L1`)，自然 E=P，零救援 | `cargo:sw-core::command_exec::bc22_h4b2_row_195_rs` | 修前紅：等待終態安全網，後續出口未到達；`h4b-logs/h4b2-separated-subcases.log` |
| 195.03 | RI／RS／RT各子例；RX同151；`[CTRL_C]`，救援無回應；本子例=RT | Q：DP(`"X\n"+P+L1`)，E=∅，零救援 | `cargo:sw-core::command_exec::bc22_h4b2_row_195_rt` | 修前紅：等待終態安全網，後續出口未到達；`h4b-logs/h4b2-separated-subcases.log` |
| 196.01 | RI；`e+x+P`；推到 Q−1 ns | `status=running, stdout=""`；partial=false（裁決第 10 點）；error_code／recovery_action 為 null；救援 0，E=P；無終態 | `cargo:sw-core::command_exec::bc22_quiet_row_196` | 紅：等待 QuietArmed 安全網；後續斷言未到達；`h4b-logs/r2-quiet-rows-final.log` |
| 197.01 | 同 196，從 Q−1 ns 再推 1 ns | D(`"X"`)，E=P；最後 RX＋Q | `cargo:sw-core::command_exec::bc22_quiet_row_197` | 紅：等待 QuietArmed 安全網；後續斷言未到達；`h4b-logs/r2-quiet-rows-final.log` |
| 198.01 | `e+x+P`；Q−1 ns 到 `L1+n` | 原 due 不完成；最後 RX＋Q−1 ns 仍 running，＋Q 為 DP(`"X\n"+L1`)，E=P | `cargo:sw-core::command_exec::bc22_quiet_row_198` | 紅：等待 QuietArmed 安全網；後續斷言未到達；`h4b-logs/r2-quiet-rows-final.log` |
| 199.01 | `e+P`；50 ms 後到 `n+"MORE"+n+P` | D(`P+"\nMORE"`)，E=P；第二批後＋Q | `cargo:sw-core::command_exec::bc22_quiet_row_199` | 紅：等待 QuietArmed 安全網；後續斷言未到達；`h4b-logs/r2-quiet-rows-final.log` |
| 200.01 | `e+P`；先通過 Q 提交，Q＋1 ms 才到 `n+"MORE"+n+P` | D(`""`)，partial=false，E=P；首批＋Q；晚到內容不回填 | `cargo:sw-core::command_exec::bc22_quiet_row_200` | 紅：等待 QuietArmed 安全網；後續斷言未到達；`h4b-logs/r2-quiet-rows-final.log` |
| 201.01 | RI；`e+x+P+L1+n` 一批 | DP(`"X\n"+L1`)，E=P；＋Q | `cargo:sw-core::command_exec::bc22_quiet_row_201`；`cargo:sw-core::command_exec::bc22_h4b2_timed_201` | 內容語意修前紅；產品 Q 節點修前紅於 QuietArmed 安全網，後續未到達；`h4b-logs/r2-quiet-rows-final.log`；時間節點 `h4b-logs/h4b2-timed-rows.log` |
| 202.01 | RS／RT 各子例，E=∅；`e+x+P+L1+n+L2+n`；本子例=RS | DP(`"X\n"+P+L1+"\n"+L2`)，E=∅；＋Q | `cargo:sw-core::command_exec::bc22_quiet_row_202_rs`；`cargo:sw-core::command_exec::bc22_h4b2_timed_202_rs` | 內容語意修前紅；產品 Q 節點修前紅於 QuietArmed 安全網，後續未到達；`h4b-logs/r2-quiet-rows-final.log`；時間節點 `h4b-logs/h4b2-timed-rows.log` |
| 202.02 | RS／RT 各子例，E=∅；`e+x+P+L1+n+L2+n`；本子例=RT | DP(`"X\n"+P+L1+"\n"+L2`)，E=∅；＋Q | `cargo:sw-core::command_exec::bc22_quiet_row_202_rt`；`cargo:sw-core::command_exec::bc22_h4b2_timed_202_rt` | 內容語意修前紅；產品 Q 節點修前紅於 QuietArmed 安全網，後續未到達；`h4b-logs/r2-quiet-rows-final.log`；時間節點 `h4b-logs/h4b2-timed-rows.log` |
| 203.01 | 命令 `cat dump`，echo=`"cat dump\r\n"`；首批 echo＋P＋n；50 ms 後 `MORE+n+P` | D(`P+"\nMORE"`)，E=P；第二批＋Q | `cargo:sw-core::command_exec::bc22_quiet_row_203` | 紅：等待 QuietArmed 安全網；後續斷言未到達；`h4b-logs/r2-quiet-rows-final.log` |
| 204.01 | 同 203，首批後停 Q＋1 ms 才續印 | DP(`""`)，E=P；首批＋Q 已提交；MORE 與真 P 只進後續記錄 | `cargo:sw-core::command_exec::bc22_quiet_row_204` | 紅：等待 QuietArmed 安全網；後續斷言未到達；`h4b-logs/r2-quiet-rows-final.log` |
| 205.01 | RI／RS，E=P；首批 `e+x+L1+n+P+L2+n`；50 ms `L1+n`、100 ms `L2+n`；D=150 ms，先在 D 注入 `L1+n` 再結算；本子例=RI | U(`"X\n"+L1+"\n"+L2+"\n"+L1+"\n"+L2+"\n"+L1`)，E=P；D，距最後 RX＝0；零救援 | `cargo:sw-core::command_exec::bc22_quiet_row_205` | 修前紅：`h4b-logs/quiet-205-223.log` |
| 205.02 | RI／RS，E=P；首批 `e+x+L1+n+P+L2+n`；50 ms `L1+n`、100 ms `L2+n`；D=150 ms，先在 D 注入 `L1+n` 再結算；本子例=RS | U(`"X\n"+L1+"\n"+L2+"\n"+L1+"\n"+L2+"\n"+L1`)，E=P；D，距最後 RX＝0；零救援 | `cargo:sw-core::command_exec::bc22_h4b2_row_205_rs` | 修前紅：stdout 空字串，預期保留內容；`h4b-logs/h4b2-separated-subcases.log` |
| 205-RT.01 | RT／E=∅；與 205 相同的 50／100／150 ms 刺激排程 | U(`"X\n"+L1+"\n"+P+L2+"\n"+L1+"\n"+L2+"\n"+L1`)，E=∅；D；零救援 | `cargo:sw-core::command_exec::bc22_h4b2_row_205_rt` | 修前紅：stdout 空字串，預期保留內容；`h4b-logs/h4b2-separated-subcases.log` |
| 206.01 | RI；`e+L1+n`，後續每 50 ms 只加 L2＋n，直到 D；救援鍵空 | T0，E=P；D，無 quiet；capture 保留截止內容，command stdout 仍空 | `cargo:sw-core::command_exec::bc22_quiet_row_206` | 修前綠：T0、RX snapshot 與命令 result_tail 完整 capture；`h4b-logs/h4b3-row206.log` |
| 207.01 | human job 持續在途，無自身 echo；`n+x+P+L1+n` | U(`"\nX\n"+P+L1+"\n"`)，E=P；D；零救援、READY；依既有 human guard 出口保留換行 | `cargo:sw-core::command_exec::bc22_quiet_row_207` | 修前綠：`h4b-logs/h4b3-row207-rebuild.log`；舊預期錯誤見 `h4b-logs/h4b2-row-207.log` |
| 208.01 | human 訊號存在但符合 h1 的可證明自身 echo＋相等尾 P；`e+x+P` | D(`"X"`)，E=P；＋Q；不清 human pending | `cargo:sw-core::command_exec::bc22_quiet_row_208` | 修前紅：等待 QuietArmed 安全網；後續斷言未到達；`h4b-logs/r2-sw-core.log` |
| 209.01 | 無 echo、無 human；`n+x+P` | D(`"X"`)，E=P；＋Q | `cargo:sw-core::command_exec::bc22_quiet_row_209`；`cargo:sw-core::command_exec::bc22_h4b2_timed_209` | 內容語意修前綠；產品 Q 節點修前紅於 QuietArmed 安全網，後續未到達；`h4b-logs/r2-quiet-rows-final.log`；時間節點 `h4b-logs/h4b2-timed-rows.log` |
| 210.01 | 同 209，RT／E=∅ | DP(`"X\n"+P`)，E=∅；＋Q | `cargo:sw-core::command_exec::bc22_quiet_row_210`；`cargo:sw-core::command_exec::bc22_h4b2_timed_210` | 內容語意修前綠；產品 Q 節點修前紅於 QuietArmed 安全網，後續未到達；`h4b-logs/r2-quiet-rows-final.log`；時間節點 `h4b-logs/h4b2-timed-rows.log` |
| 211.01 | background；RI、E=P；`e+x+P` | D(`"X"`)，不要求＋Q；E=P；capture 仍 active，內容為 `C+"\nX\n"+P` | `cargo:sw-core::command_exec::bc22_quiet_row_211` | 修前綠：background、Clock 不推進及 capture |
| 212.01 | line，TX=`echo MARK\n`，completion=`(?m)^MARK\r?$`；RX=`echo MARK\r\nMARK\r\n` | D(`"MARK"`)，不要求＋Q；E 不變；零救援 | `cargo:sw-core::command_exec::bc22_quiet_row_212` | 修前綠：明示 regex、Clock 不推進；`h4b-logs/r2-quiet-rows-final.log` |
| 213.01 | RI；`e+x+P` 於 t=0；D=Q−1 ns | U(`"X"`)，E=P；D，距最後 RX Q−1 ns；零救援 | `cargo:sw-core::command_exec::bc22_quiet_row_213` | 紅：等待 QuietArmed 安全網；後續斷言未到達；`h4b-logs/r2-quiet-rows-final.log` |
| 214.01 | 同 213，D=Q | U(`"X"`)，E=P；deadline 與 Q 同時時仍不補成功 | `cargo:sw-core::command_exec::bc22_quiet_row_214` | 紅：等待 QuietArmed 安全網；後續斷言未到達；`h4b-logs/r2-quiet-rows-final.log` |
| 215.01 | TX 後零 RX；D=50 ms，救援鍵空 | T0，E=P；D；沒有為等 Q 延長期限 | `cargo:sw-core::command_exec::bc22_quiet_row_215` | 修前綠：50 ms Clock 期限事件 |
| 216.01 | raw RX 已讀到 `e+x+P`，發布被 barrier 擋住；Clock 到 150 ms 才發布 | 發布前 running；發布＋Q−1 ns running；發布＋Q D(`"X"`)，E=P | `cargo:sw-core::command_exec::bc22_quiet_row_216` | 修前紅：發布後 QuietArmed 安全網；後續未到達；`h4b-logs/h4b2-row-216-217.log` |
| 217.01 | 第一個 P 靜置滿 Q，Decision 採用前 barrier 注入 `L1+n` | 舊 Decision 釋放並重新等待後零 META；新 RX＋Q DP(`"X\n"+L1`)，E=P；終態恰一筆決策 META，需記錄實際 Q、anchor、decision 時刻、活動世代、middle／completed、字面候選與裁切座標 11..21 及原因 | `cargo:sw-core::command_exec::bc22_quiet_row_217` | `f030d526` 轉綠：實際 Q、anchor、decision 時刻、活動世代與 middle／completed 欄位精確斷言通過；起點紅燈保留於 `h4c5-logs/r2-row217-red.log` |
| 218.01 | RI；`e+x+P`；wall clock 向前／後跳，各子例；mono 先到 Q−1 ns、記錄事件，再到 Q、記錄事件；本子例=wall 向前 | Q−1 ns running；Q D(`"X"`)，E=P；wall 不影響 | `cargo:sw-core::command_exec::bc22_quiet_row_218_forward` | 紅：等待 QuietArmed 安全網；後續斷言未到達；`h4b-logs/r2-quiet-rows-final.log` |
| 218.02 | RI；`e+x+P`；wall clock 向前／後跳，各子例；mono 先到 Q−1 ns、記錄事件，再到 Q、記錄事件；本子例=wall 向後 | Q−1 ns running；Q D(`"X"`)，E=P；wall 不影響 | `cargo:sw-core::command_exec::bc22_quiet_row_218_backward` | 紅：等待 QuietArmed 安全網；後續斷言未到達；`h4b-logs/r2-quiet-rows-final.log` |
| 219.01 | 合格 P 後 Q−1 ns 注入 ANSI CSI、BEL；另以 NUL 驗證活動事件 | ANSI／BEL：舊 Q 失效，發布後＋Q 才 D(`"X"`)，E=P；NUL：新的 QuietArmed 到期時間晚於舊值，終態不宣稱（裁決第 15 點） | `cargo:sw-core::command_exec::bc22_quiet_row_219` | 裁決修正刺激後基準通過：`h4c2-logs/r3-row219-baseline-published.log`；工作稿通過：`h4c2-logs/r3-sw-core.log`；舊 NUL 刺激修前紅見 `h4b-logs/h4b2-row-219-final.log` |
| 220.01 | RG；`e+"Device.X => "+n`，無其他 RX | U(`"Device.X => "`)，E=P；D；quiet 不把文字箭頭放行 | `cargo:sw-core::command_exec::bc22_quiet_row_220` | 修前紅：stdout 實際空字串；裁決第 11 點保留表列 U，由 h4c2 轉綠；修前紅 `h4b-logs/r2-quiet-rows-final.log`，最終綠燈 `h4d3-logs/sw-core-full.log` |
| 221.01 | RI；`e+"abc"+P+L1+n` | DP(`"abc"+L1`)，E=P；＋Q；只移除精確 P | `cargo:sw-core::command_exec::bc22_quiet_row_221`；`cargo:sw-core::command_exec::bc22_h4b2_timed_221` | 內容語意修前紅；產品 Q 節點修前紅於 QuietArmed 安全網，後續未到達；`h4b-logs/r2-quiet-rows-final.log`；時間節點 `h4b-logs/h4b2-timed-rows.log` |
| 222.01 | RI；`e+x+P`；`timeout_s=0.05`、`expected_duration_s=1` | 50 ms silence cutoff 不救援；Q D(`"X"`)，E=P | `cargo:sw-core::command_exec::bc22_quiet_row_222` | 修前紅：等待 QuietArmed 安全網；後續斷言未到達；`h4b-logs/r2-sw-core.log` |
| 223.01 | E=∅；`e+x+P+L1`，無末尾 LF；RI／RS／RT 子例；本子例=RI | U(`"X\n"+P+L1`)，E=∅；D | `cargo:sw-core::command_exec::bc22_quiet_row_223`；`cargo:sw-core::command_exec::bc22_h4b2_timed_223_ri` | 出口修前綠：`h4b-logs/quiet-205-223.log`；產品 Q 節點修前紅於 QuietArmed 安全網，後續未到達：`h4b-logs/h4b2-timed-223.log` |
| 223.02 | E=∅；`e+x+P+L1`，無末尾 LF；RI／RS／RT 子例；本子例=RS | T0，E=∅；D | `cargo:sw-core::command_exec::bc22_quiet_row_223`；`cargo:sw-core::command_exec::bc22_h4b2_timed_223_rs` | 出口修前綠：`h4b-logs/quiet-205-223.log`；產品 Q 節點修前紅於 QuietArmed 安全網，後續未到達：`h4b-logs/h4b2-timed-223.log` |
| 223.03 | E=∅；`e+x+P+L1`，無末尾 LF；RI／RS／RT 子例；本子例=RT | T0，E=∅；D | `cargo:sw-core::command_exec::bc22_quiet_row_223`；`cargo:sw-core::command_exec::bc22_h4b2_timed_223_rt` | 出口修前綠：`h4b-logs/quiet-205-223.log`；產品 Q 節點修前紅於 QuietArmed 安全網，後續未到達：`h4b-logs/h4b2-timed-223.log` |
| 224.01 | E=∅；`e+x+"Device.X => "+L1+n`；RG | U(`"X\nDevice.X => "+L1`)，E=∅；D；不得跳過第一個文字箭頭，猜後面其他切點 | `cargo:sw-core::command_exec::bc22_quiet_row_224` | 修前紅：stdout 實際空字串；裁決第 11 點保留表列 U，由 h4c2 轉綠；修前紅 `h4b-logs/r2-quiet-rows-final.log`，最終綠燈 `h4d3-logs/sw-core-full.log` |

### h4c1 審查補充：採用時間與發布交錯

不變式：`Committed` 的時間是持鎖完成期限與 stale 檢查時的注入時鐘值，解鎖後即使時鐘變動也不得改寫。

| 輸入／時機／狀態／順序 | 精確預期 | 測試 | 修前證據 |
|---|---|---|---|
| 115200、一般 line、回覆已發布；Q 採用，解鎖後發布前推進 1 ns | 事件時間為 55,555,555 ns，Clock 為 55,555,556 ns；狀態 done、stdout `X` | `cargo:sw-core::command_exec::bc22_h4_commit_event_keeps_acceptance_time_after_unlock` | `target/r2f2/h4c1-logs/r2-commit-event-archive-red.log`：實際事件 55,555,556 ns |

### h4c1 審查補充：D1 排除類別

不變式：以下協定的完成回覆到達後，即使產品 Q 為非零、注入時鐘不前進，也按既有協定出口完成。

| 類別與刺激 | 精確預期 | 測試 |
|---|---|---|
| 完整 login／password、ready nonce 回覆 | 各帳密 TX 一次、nonce 回覆時間至 READY 不變、READY | `cargo:sw-core::command_exec::bc22_h4_excluded_login_does_not_wait_for_q` |
| self-test，nonce 與 prompt 回覆 | `ok=true, classification=OK, probe_ok=true`，時鐘不變 | `cargo:sw-core::command_exec::bc22_h4_excluded_self_test_does_not_wait_for_q` |
| recover，Ctrl-C 回覆 prompt | `ok=true, error_code=PROMPT_TIMEOUT_RECOVERED, stdout=^C, partial=true, recovery_action=CTRL_C`，READY，時鐘不變 | `cargo:sw-core::command_exec::bc22_h4_excluded_recover_does_not_wait_for_q` |
| 檔案傳輸，push 假 shell 收妥 | `ok=true`、12 bytes、1 chunk、MD5 與遠端內容精確相符，時鐘不變 | `cargo:sw-core::command_exec::bc22_h4_excluded_file_transfer_does_not_wait_for_q` |
| passthrough，`printenv` 回覆 | `done, stdout=bootcmd=x, partial=false`，時鐘不變 | `cargo:sw-core::command_exec::bc22_h4_excluded_passthrough_does_not_wait_for_q` |
| interactive，命令 TX 後注入回覆 | `status=interactive, error_code=null`，時鐘不變 | `cargo:sw-core::command_exec::bc22_h4_excluded_interactive_does_not_wait_for_q` |
| reboot，prompt 回覆 | `done, partial=false, recovery_action=null`，READY，時鐘不變 | `cargo:sw-core::command_exec::bc22_h4_excluded_reboot_does_not_wait_for_q` |

登入的原有初始 probe 會推進 FakeClock；上表比較的是最後 nonce 回覆送出至 READY，並非整個登入期間的時鐘不變。interactive 本來以 TX／lease 結算，不以收到回覆作為完成條件；測試在觀察終態前明確注入並確認 reader 處理回覆。

### 審查 V051-9f88923-1：TX 邊界 echo 與期限中間候選

不變式：TX 邊界可剝除的完整 echo 不得先被 prompt 字面裁切；候選分類與救援決策維持原規則。

| echo 內 evidence 位置 | 時機 | 前置狀態／順序 | 精確預期 | 測試 |
|---|---|---|---|---|
| 中間 | D < Q | TX 前修剪；echo、輸出已發布 | error／`X`／partial true／PROMPT_TIMEOUT／NONE；救援 0、READY | `bc22_review_echo_literal_deadline_matrix` 中間、deadline |
| 尾端 | D < Q | TX 前修剪；echo、輸出已發布 | error／`X`／partial true／PROMPT_TIMEOUT／NONE；救援 0、READY | 同上，尾端、deadline |
| 中間 | 新 RX 重置 Q | TX 前修剪；echo、輸出後續印；D 先於新 Q | error／`X\nY`／partial true／PROMPT_TIMEOUT／NONE；救援 0、READY | 同上，中間、reset |
| 尾端 | 新 RX 重置 Q | TX 前修剪；echo、輸出後續印；D 先於新 Q | error／`X\nY`／partial true／PROMPT_TIMEOUT／NONE；救援 0、READY | 同上，尾端、reset |

#### h4c5d：assumed-echo META 四路矩陣

測試台在 command TX boundary 建立當下以 test-fakes 標記 RX 行首來源未證明，讓 OpRunner 與 snapshot 持有同一份不可變 boundary；注入為 `C+X+P+LOG`，故已知字面與 regex-only 都明確使用 TX 邊界 echo 假設。

| 判定方法 | 結算點 | 精確 META 斷言 | 測試 |
|---|---|---|---|
| 已知字面 | completed | `exact_literal`、`heuristic=true`、`boundary_proven=false`、`partial=true`、middle；理由 `tx_boundary_echo_assumed, quiet_settled, middle_prompt, post_prompt_lines` | `bc22_review_echo_literal_deadline_matrix` |
| 已知字面 | deadline | 同上，理由改為 `quiet_not_reached`、`decision_kind=deadline`、stdout=`X\n\nLOG`、U／零救援 | 同上 |
| regex-only | completed | `regex_tail`、`heuristic=true`、`boundary_proven=false`、`partial=true`、middle；理由 `regex_only, tx_boundary_echo_assumed, quiet_settled, middle_prompt, post_prompt_lines` | 同上 |
| regex-only | deadline | 同上，理由改為 `quiet_not_reached`、stdout=`X\nP\nLOG`、U／零救援 | 同上 |

起點紅燈為 `boundary_proven=true`，見 `h4c5d-logs/r2-assumed-echo-final-test-red-f030-r3.log`；現 HEAD 四路矩陣 6/6、整個 `command_exec` 並行 binary 553/553，見 `h4c5d-logs/r2-assumed-echo-boundary-persistent.log`、`h4c5d-logs/r2-command-exec-final-r2.log`。


### h4c6 第 2 輪：未交付證據的具體位置

（h4c6 第 2 輪當時的狀態；下表缺口已由 h4c6b、h4c6c 補齊，見其後各節，保留作歷史對照。）

| 項目 | 目前證據與具體缺口 | 尚未完成原因 |
|---|---|---|
| generation／revision／epoch／profile／human／發布狀態／期限 | **h4c6b 已交付**，見下方「h4c6b：採用前重驗逐欄與發布在途」。 | — |
| 列 169 三個子例 | **h4c6b 已交付**，見下方「h4c6b：列 169 批次 hook」。 | — |
| 控制事件與 §5.3 Service／RPC 五點 | **h4c6c 已交付**，見下方「h4c6c：控制事件不被阻塞與 §5.3 Service／RPC 接線」；`bc22_quiet_row_216`（ActorRig）仍只證明 actor 層，不取代之。 | — |
| 產品預設與排除路徑 | **h4c6c 已交付**：逐路徑 Service／RPC 證據，以及 `bc22_h4_excluded_self_test_does_not_wait_for_q` 的歸因（測試同步問題，非產品）與修正，見下方 h4c6c 一節。 | — |

本輪以已明確重新編譯的 binary 執行 `h4c6-logs/r2-rebuilt-4x3-{1..3}-{1..4}.log`：列 216 為 12／12 通過；全部 binary 仍失敗，不能作為整體 4×3 通過或發布在途重驗的證據。前輪測試檔雜湊雖與提交一致，但其 log 未記錄 binary 重編譯，故不單靠前輪結果判斷。

#### 採用前重驗：逐欄證據邊界

（h4c6b 前的靜態定位，已由下方「h4c6b：採用前重驗逐欄與發布在途」的逐欄紅綠與停用矩陣取代，保留作歷史對照。）

下列均為靜態定位，沒有宣稱逐欄紅綠測試或完整正確性：

| 欄位 | 目前可定位的檢查 | 未交付原因 |
|---|---|---|
| generation | `stale_snapshot` 比較 `line_activity_generation`。 | 未以決策後單獨變更 generation 的測試證明舊結果失效。 |
| revision | `stale_snapshot` 比較擷取前後的 window／snapshot revision。 | 未有只改 revision 的獨立紅燈測試。 |
| epoch | evaluator 比較 `snapshot.watermark.0` 與命令完成身分的 epoch；另檢查 active RX。 | 尚未證明採用臨界點的 epoch 接管與在途發布交錯。 |
| profile | evaluator 與採用前分別比較 prompt revision。 | 尚未以 profile 切換及舊判定同時在途的紅燈證明。 |
| human | `stale_snapshot` 比較 human TX、提交計數及 in-flight 狀態。 | 個別 human 狀態在 Q 邊界的變動未逐欄建立紅燈。 |
| 發布狀態 | reader 先記錄 raw 活動，再經 WAL 與視窗發布。 | 已記錄的 raw 在尚未發布時持續超過 Q，尚無可審核的在途狀態重驗及測試。 |
| 期限 | 採用鎖內再次讀取 clock 並與 deadline 比較。 | 既有邊界測試不等於決策後、採用前期限單獨到達的完整回歸。 |

#### §5.3 接線：逐項證據邊界

（h4c6c 前的缺口登記，已由下方「h4c6c」一節的 12 個 Service／RPC 節點補齊，保留作歷史對照。）

| 要求 | 目前缺口與未完成原因 |
|---|---|
| submit → 真發布 → Q → get | 列 216 是 ActorRig，缺真 Service／RPC 完整鏈與對應 Clock／發布事件。 |
| 等待中 list、取消、停機 | 尚無真 Service／RPC 在靜置等待中的各項完成事件；不能用 ActorRig 控制訊號代替。 |
| 產品預設不受 rig 污染 | 既有隔離測試存在，但缺從真 Service／RPC 入口驗證產品預設 Q 的接線證據。 |
| 中間候選 META 與 RX／WAL 範圍 | `f030d526` 的列 217 已寫入唯一 META，並精確驗證 snapshot 座標、活動世代與靜置觀測；h4c5d 再驗證 assumed-echo 的已知字面／regex-only × completed／deadline 四路旗標與原因。 |
| 排除路徑 | 已有 ActorRig 排除測試，但缺真 Service／RPC 分類入口及完整排除清單的接線證據；self-test 曾失敗尚未歸因。 |

（h4c6c 前的狀態，保留作歷史對照）human 輸入、detach、release、stop 四種控制事件當時尚無靜置等待期間經真 Service／RPC 路徑完成的獨立證據；h4c6c 已逐項補齊，見下方。

### h4c6b：採用前重驗逐欄與發布在途

規則（每條一句、可測）：

1. 決策（分類命中）之後、採用之前，generation、revision、epoch、profile、human、raw 發布狀態、期限任一改變，舊判定不提交、不寫 META、不學 evidence，之後照新狀態重新判定。
2. prompt evidence 只在採用重驗通過的同一臨界區寫入；evaluator 為純分類，判定只帶「提議學習的字面」。
3. 已讀到非空 raw RX、尚未完成視窗發布時（含遮罩暫緩），line 靜置等待已有候選也不以舊快照採用；該筆發布在同一視窗鎖內結清在途並以發布時間重新武裝 Q。一般阻塞中的 read 不算在途。
4. 未滿 Q 的批次 hook 在該批純分類完成、尚未提交時發出；這次分類只在 test-fakes hook 安裝時存在，不寫 evidence、不觸發 decision／evaluated hook。
5. （第 2 輪）每個逐欄子例在改欄前後各讀一次七欄（活動世代、視窗 revision、watermark epoch、prompt revision、human 狀態四元組〔human TX 狀態、submit 起點計數、human 在途數、OS submit 在途〕、raw 發布在途數、FakeClock），斷言恰只有目標欄改變。
6. （第 2 輪）raw 在途一路持續到 D 時，期限優先：不採用舊快照、不卡在在途等待，以 D 分類出口；命令結算後才完成的發布結清在途，不改已結算結果與 META。

逐欄向量（共用）：沿用列 045，regex=RB、READY 後 E=P、先 RX=`\r\n`；TX=`cd /new\n`，RX=`root@new:/# cd /new\r\nroot@new:/# `；產品 Q＝55,555,555 ns、timeout 2.0 s（D＝start＋2 s）。滿 Q 時 decision hook 停在「分類命中、尚未採用」，此時只改下表一欄；P'＝`root@new:/# `。正常採用會把 E 由 P 學成 P'，故「不學 evidence」有鑑別力。單欄變更以 test-fakes 輔助達成；產品的 epoch 接管、profile 切換與 human 在途登記（`register_human_in_flight`）都會同時推進視窗 revision（前兩者由既有 `i294_r1_prompt_evidence_barrier`、`i294_r3_*`、列 135 以真實轉換涵蓋），本表只證明各欄本身也被重驗；「恰只改一欄」由規則 5 的七欄比對斷言在每個子例執行。

| 欄位 | 只改的狀態 | 重新判定（事件） | 精確出口 | 修前紅點（`2c615dc7` 產品＋最終測試） | nodeid |
|---|---|---|---|---|---|
| generation | `bump_line_activity_generation_only_for_test`：活動世代＋1；時間、revision、epoch、在途不變 | 重新分類命中 → `Committed{start+Q}` | done、stdout=`""`、partial=false、error_code=null、recovery_action=null、E=P→P'、零救援、READY；META mutual_echo（heuristic=false、boundary_proven=true、reasons=[]、partial=false），anchor=start、decision=start+Q、`rx_activity_generation`＝變更後世代 | 提交面為 regression（既有 generation 重驗已使舊判定重新分類）；紅：重新分類時 E 已被舊判定學成 P' | `cargo:sw-core::command_exec::bc22_h4c6_revalidate_generation` |
| revision | `bump_rx_revision_only_for_test`：視窗 revision＋1 | 同 generation | 同 generation | 提交面 regression；紅：E 已學成 P' | `...::bc22_h4c6_revalidate_revision` |
| epoch | `set_watermark_epoch_only_for_test`：watermark epoch＋1；revision、序號、evidence、active RX 不變 | 完成身分不符 → 重新分類無候選 `NoCandidate{start+Q}`；D 時 `DeadlineClassified{D}` | error、stdout=P'、partial=true、PROMPT_TIMEOUT、NONE、E=P→P、零救援、READY、META 0（身分失效不寫 deadline META；U 保留未採用尾端，同列 207 形式） | **紅（提交面）**：舊判定被直接採用、未重新分類（等待重新分類逾時）；產品修正新增 watermark 重驗 | `...::bc22_h4c6_revalidate_epoch` |
| profile | `bump_prompt_revision_only_for_test`：prompt revision＋1；regex、視窗 revision、evidence 不變 | 同 epoch | 同 epoch | 提交面 regression（既有 prompt revision 重驗）；紅：E 已學成 P' | `...::bc22_h4c6_revalidate_profile` |
| human | 第 2 輪起改用 `begin_human_in_flight_only_for_test`：human_in_flight 0→1；視窗 revision、世代、epoch、在途不變（第 1 輪的 `begin_human_submit` 會同時推進 revision，見下方停用矩陣） | human 在途且尾端 P'≠E=P，不得沿原尾端完成 → `NoCandidate{start+Q}`；D 時 U | 同 epoch | 提交面 regression（既有 human_in_flight 重驗）；紅：E 已學成 P' | `...::bc22_h4c6_revalidate_human` |
| 發布狀態 | `begin_raw_publication_only_for_test`：raw 在途 0→1；世代、時間、視窗不變 | `PublicationPending{start+Q}`（running、META 0、E=P）；釋放後 `Committed{start+Q}` | 同 generation（META 世代不變） | **紅（提交面）**：以舊快照 `Committed{start+Q}`，無 PublicationPending | `...::bc22_h4c6_revalidate_publication` |
| 期限 | FakeClock 推到 D | 不再分類 → `DeadlineClassified{D}` | error、stdout=`""`、partial=true、PROMPT_TIMEOUT、NONE、E=P→P、零救援、READY；META mutual_echo（reasons=[quiet_not_reached]、partial=true），decision=D | 提交面 regression（既有期限重驗）；紅：期限出口後 E 被未採用判定改成 P' | `...::bc22_h4c6_revalidate_deadline` |

發布在途專測：

| 刺激與時機 | 精確預期 | 修前紅點 | nodeid |
|---|---|---|---|
| RI、E=P、TX=`printf X\n`；RX1=`printf X\r\nX\r\nroot@t:/# ` 已發布（已有可提交候選）；RX2=L1＋n 已讀、已寫 WAL、卡在視窗發布前（`before_watermark` hook）；推到 Q、再推到 2Q | Q、2Q 各一個 `PublicationPending`，running、META 0、在途筆數 1；放行後 `Armed{2Q, 3Q}`、在途 0，Q−1 ns `Deferred`、Q `Committed{3Q}`；done、stdout=`X\n[   12.3] eth0: link up`、partial=true、error_code=null、recovery_action=null、E=P→P、零救援、READY；META 1 筆：anchor=2Q、decision=3Q、middle、completed、世代＝最終世代 | **紅**：Q 時以舊快照 `Committed{Q}` | `...::bc22_h4c6_publication_inflight_rearms_after_publish` |
| （第 2 輪）同上向量與 timeout 2.0 s（D＝start＋2 s）；RX2 卡在視窗發布前一路到 D；命令結算後才放行 RX2 | Q 時 `PublicationPending{Q}`、running、META 0、在途 1；推到 D：`DeadlineClassified{D}`（等待器若正好在期限檢查與在途檢查之間，先多一個 `PublicationPending{D}`，兩種順序都斷言）；U：error、stdout=`X`、partial=true、PROMPT_TIMEOUT、NONE、E=P→P、零救援、READY；結算時在途仍為 1；META 1 筆：line_quiet、Q、anchor=start、decision=D、`rx_activity_generation`＝RX2 讀到時的世代、tail、deadline、partial=true、reasons=[quiet_not_reached]（依契約，deadline 必含此原因）；放行 RX2 後在途 0、RX2 進視窗、`command.get` 仍為 error／`X`、META 仍 1 筆 | **紅**：Q 時以舊快照 `Committed{Q}`（與上列同點；期限出口為新增覆蓋） | `...::bc22_h4c6_publication_inflight_until_deadline` |

#### h4c6b 第 2 輪：逐欄停用矩陣

在 scratch 副本（`~/.cache/serialwrap-cargo/v051-r2f2/h4c6b-base/src-mut`，worktree 不動）逐一停用採用前重驗的比較，每格建置後執行全部 `bc22_h4c6_` 節點（腳本 `h4c6b-logs/r2-mut.{sh,py}`：替換須恰命中一處；每份 log 記突變後 `uart_bridge.rs` 的 sha256、與原文的 diff、test binary 的 sha256；前後各一次未突變對照）。期限停用只移除採用臨界區內的期限檢查，迴圈頂端的期限檢查保留；revision 由兩個等價比較守住、human 由四個比較守住，皆整組停用（human 另做只停 `human_in_flight` 一格）。

第 1 輪測試（`h4c6b-logs/r2-muta-*.log`）：停用整組 human 比較後 9/9 仍綠——`begin_human_submit` 經 `register_human_in_flight` 同時推進視窗 revision，revision 比較代為使舊判定失效，human 子例不符「只改那一欄」。依此改用只動 human 在途的輔助並加規則 5 的七欄比對（`4cffc8d9`）。

修正後（`h4c6b-logs/r2-mut-*.log`，測試檔 sha256 `d6b55f6c…`、pristine `uart_bridge.rs` sha256 `669f9575…`，皆與 `4cffc8d9` 相同）：

| 停用的比較 | 轉紅節點（其餘全綠） | 紅點 |
|---|---|---|
| 無（前、後對照） | 無，9/9 綠；兩次 binary sha256 相同 `8a1a5d5c…` | — |
| 期限（採用臨界區） | `bc22_h4c6_revalidate_deadline` | 期待 `DeadlineClassified{D}`，實際 `Committed{D}` |
| generation | `bc22_h4c6_revalidate_generation` | 「舊判定失效後依新狀態重新分類」逾時（舊判定被直接採用） |
| revision（兩個比較） | `bc22_h4c6_revalidate_revision` | 同上 |
| epoch（watermark） | `bc22_h4c6_revalidate_epoch` | 同上 |
| profile（prompt revision） | `bc22_h4c6_revalidate_profile` | 同上 |
| human：只 `human_in_flight` | `bc22_h4c6_revalidate_human` | 同上 |
| human：四個比較 | `bc22_h4c6_revalidate_human` | 同上 |
| 發布在途 | `bc22_h4c6_revalidate_publication`、`bc22_h4c6_publication_inflight_rearms_after_publish`、`bc22_h4c6_publication_inflight_until_deadline` | 期待 `PublicationPending`，實際 `Committed` |

矩陣為對角線：每欄的比較各自是使該子例舊判定失效的唯一原因，且沒有子例連帶改到其他欄。第 1 輪「generation、revision、profile、human、期限的欄位比較會被測到」原為讀碼結論，至此以實驗取代。

#### h4c6b：列 169 批次 hook

`line_quiet_batch_hook` 型別改為（是否有候選, 快照）。未滿 Q 分支在 hook 已安裝時先以 `matches` 做一次純分類，再呼叫 hook、繼續等待；`matches` 自 h4c6b 起無副作用（evidence 移到採用臨界區），故沒有為產生 hook 提前執行有副作用的步驟。169.01～169.03 逐批斷言 classified=true 與 running，最終出口預期不變；列 205、206、207 只改 hook 型別。

#### h4c6b 證據

- 紅燈：`h4c6b-logs/a-red-new-tests.log`、`a-sw-core.log`（commit A，2455 passed、8 failed＝新節點）；最終測試在修前產品重建：`red-final-tests-prefix-product.log`（8/8 紅，紅點同上表）。
- 綠燈：`b-sw-core.log`、`c-sw-core.log`、`d-sw-core-r2.log`（皆 2463 passed、0 failed、1 ignored）、`c-row169-green.log`；`d-sw-core.log` 首次另有 `console_keystroke_echo_p99_under_10ms`（p99 12.69 ms）與 `echo_out_escaped_for_telnet`（等待 ConsoleConnected 逾時）兩個實時門檻失敗，單獨各 5／5 通過（`d-rerun-latency-telnet.log`）、整套重跑 0 失敗。
- `command_exec` 同時 4 份 × 3 輪，最終 HEAD `10c034bc`（`final-4x3-*.log`；binary mtime 晚於來源、sha256 記於各 log 開頭）：本項 11 個節點（7 欄、發布在途、169×3）與列 216、217 共 156／156 通過；唯一表外失敗 `bc22_h4_excluded_login_does_not_wait_for_q` 4／12（`wait_state("READY")` 實時 5 s 逾時、停在 ATTACHING）。起點 `3a1d81ac` 同條件（`base-4x3-*.log`）：同節點 4／12，另 `i309_background_capture_waits_for_rx_inflight_before_finalizing`、`self_test_during_recover_stays_busy_when_wal_health_recovers` 各 1／12，屬既有。`0099ed62` 的前一次 4×3（`4x3-*.log`）另見 `self_test_during_recover_after_boot_done_is_passive`、`bc22_h4_excluded_self_test_does_not_wait_for_q`、`i309_terminal_snapshot_waits_for_rx_publication` 各 1／12（均為實時逾時或 rig 時鐘多推 10 ms），皆曾在本項修改前的 `h4c6-logs`（`4x3-*.log`、`precommit-sw-core.log`）出現，`0099ed62` 單獨連跑 20 次 20／20 通過（`singletons-x20-head.log`），最終 4×3 未再出現。4×3 期間 load 59～82／24 cores，無法排除系統飽和。
- 第 2 輪（`4cffc8d9`）：
  - 修前紅燈重建：`r2-red-prefix-product.log`（`2c615dc7` 產品＋只屬 test-fakes 的 `begin_human_in_flight_only_for_test`＋第 2 輪測試本體），9/9 紅：generation、revision、profile、human 紅在「重新分類時 E 已學成 P'」；epoch 紅在「重新分類逾時」；期限紅在出口 E 被改成 P'；三支發布測試紅在 Q 時 `Committed`。新節點單獨的修前紅燈另見 `r2-red-deadline-prefix-product.log`。
  - `evaluate_snapshot_with_decision` 的提議字面（`learned_prompt`）只在 `exact_boundary` 分支、且結果為 Complete／Partial 時為 `Some`，`strip_assumed_tx_echo` 不改變結果種類；故第 1 輪把學習移到採用時，`Pending`／`Uncertain` 兩臂回 `None` 不是行為變更。
  - `cargo test -p sw-core --features test-fakes --no-fail-fast`：2464 passed、0 failed、1 ignored（`r2-a-sw-core.log`）。
  - `command_exec` 同時 4 份 × 3 輪（`r2-4x3-*.log`，binary sha256 `0c8bf0a1…`、mtime 晚於來源）：本項 12 個節點（7 欄、兩支發布在途、169×3）144／144 通過，列 216、217 各 12／12；唯一表外失敗 `bc22_h4_excluded_login_does_not_wait_for_q` 2／12（同第 1 輪訊息：`wait_state("READY")` 實時 5 s 逾時、停在 ATTACHING；起點 `3a1d81ac` 同條件 4／12，屬既有）。load 開始 5.4、結束 88.4／24 cores。
  - gate（`r2-final-gate-*.log`，全部 exit 0）：sw-daemon 安全範圍 604 passed、0 failed、8 ignored（排除 `handoff_then_successor_never_double_held`、`default_cli_update_scope_cannot_bypass_foreign_daemon`）；Windows GNU check；clippy（本輪新增程式碼無警告）；`tools.contracts check`；`regen_lock.py --check`；cfg 邊界；policy 24 pass、R-07 skip、R-19／R-22 warn（既有）。sw-core 不帶 features 的 check 警告集合與第 1 輪相同（`r2-final-check-no-features.log`）。

### h4c6c：控制事件不被阻塞與 §5.3 Service／RPC 接線

**測試檔與測試台**：`crates/sw-daemon/tests/bc22_line_quiet_rpc.rs`（12 個節點，nodeid 前綴 `cargo:sw-daemon::bc22_line_quiet_rpc::`）。全部經真 `Service::rpc`、真 `SessionManager` actor、真 reader 發布與 WAL（`wal.range` RPC），不使用 ActorRig。測試台 `ServiceRig::build_product_line_quiet`（`tests/support/service_rig.rs`）：manager **不設** Q 測試覆寫（Q 取自 session 的 `UartProfile` 公式值，115200→55,555,555 ns、9600→116,666,666 ns）；時鐘為只由測試推進的 threaded `FakeClock::at(0, 0)`（非 threaded 的 `FakeClock::new()` 會在等待時自行推進，見下方 self-test 歸因）。既有 `ServiceRig` 建構路徑不變（`ServiceRigBuildOptions::legacy` 保留原覆寫 Some(0) 與非 threaded 時鐘）。

同步方式：只等明確事件（`LineQuietEvent::{Armed,Deferred,Committed}`、`command.get` 狀態、RPC 回覆、`foreground_busy`）；10 s 實時上限只是安全網。「控制事件在 Q 之前被處理」的證據＝時鐘凍結在 due 之前、RPC 已回覆且效果已可觀測、且沒有任何 Deferred／Committed 事件。

| nodeid（`bc22_rpc_…`） | 範圍 | 精確預期 |
|---|---|---|
| `quiet_submit_publish_get_115200`、`quiet_submit_publish_get_9600` | §5.3 第 1 點 | submit → reader 發布 → `Armed{at, at+Q}`（Q 為各 profile 的公式值）；Q−1 ns `Deferred`、`command.get` 仍 running（partial=false）；Q `Committed`、done、stdout=`X`、partial=false、error_code/recovery_action=null；WAL：TX 一筆、唯一 `command_prompt_decision`（line_quiet、quiet_required_ns=Q、anchor=at、decision=at+Q、completed、tail） |
| `control_human_input_during_quiet` | 控制事件：human 輸入 | 第一個 console 為 raw owner；等待中輸入 `y`：hub 取走（`input_pending==0`）、actor／human lane 結算、`session.console_list` 有回覆、UART 只有命令 TX（按鍵暫存 deferred buffer）、無靜置事件；Q 採用後命令 done/`X`；按鍵在命令結束後才回放（UART 恰為 `printf X\ny`） |
| `control_detach_during_quiet` | 控制事件：detach（裝置移除，DeviceWatcher→`update_devices`） | DETACHED 在 Q 前達成、時鐘不動、無靜置事件；紀錄 error/`""`/partial=false/`COMMAND_ABORTED_IN_FLIGHT`/recovery_action=null，且恰一筆 `command_aborted_in_flight` META；時鐘推過 Q 與期限後紀錄不變；重插後新命令走完整 Q 週期（done/`Y`） |
| `control_release_during_quiet` | 控制事件：release（`device.release` RPC） | RPC 在 Q 前回覆 ok、`aborted_cmd=true`、session=RELEASED；同上紀錄終態與 META；`device.attach` 後新命令走完整 Q 週期 |
| `control_stop_during_quiet` | 控制事件：stop（`shutdown_freeze`→`mgr.shutdown`，daemon 停止序的 manager 部分） | 排空在 Q 前收斂（`[("t:COM0", true)]`）；執行中命令＝`COMMAND_ABORTED_IN_FLIGHT`、排隊命令＝`FLUSHED_BY_SHUTDOWN` 且未送出（UART 只含 `printf X`）；越過 Q 與期限後兩筆紀錄不變 |
| `quiet_wait_session_list_and_cancel` | §5.3 第 2 點（list／cancel；stop 見上列） | 等待中 `session.list` 有回覆（READY、`foreground_busy=true`）；`command.cancel` 排隊中命令與執行中命令皆在 Q 前回覆、紀錄立即 canceled（partial=false）；Q 後兩筆紀錄不變、被取消的排隊命令不送出 |
| `product_quiet_not_polluted_by_zero_rig` | §5.3 第 3 點 | 同一行程內並存既有測試台（覆寫 Some(0)）與兩個產品值 session（115200／9600）：三者覆寫各自獨立（Some(0)／None／None）；既有測試台立即完成且不發靜置事件；兩個產品值 session 各自等自己的 Q 且互不影響 |
| `middle_candidate_meta_matches_rx_wal_range` | §5.3 第 4 點 | 回覆＝命令回顯＋輸出＋prompt＋完整 log 行；中間成功 partial=true、stdout=`X\n[   12.3] eth0: link up`；唯一 META：middle、completed、partial=true；candidate_start／end、cut_start 與獨立算出的 snapshot 座標相同；`wal_after_seq`～`wal_through_seq` 之間的 RX 位元組逐位元組等於本次回覆，`rx_from`／`rx_through` 等於 WAL 累積字元數；`wal_through_seq`＝最後一筆 RX 列 |
| `excluded_paths_do_not_wait_for_q` | §5.3 第 5 點 | 產品值＋凍結時鐘：background、明示 `completion_regex`、self-test、recover、interactive 皆立即完成（`wait_status` 在時鐘不動下通過＝沒有 Q 等待）、無任何靜置事件、時鐘全程為 0（bootstrap 的登入與 ready probe 亦為 0） |
| `excluded_reboot_does_not_wait_for_q` | 同上（reboot） | 同上；partial=false、error_code/recovery_action=null |
| `excluded_passthrough_does_not_wait_for_q` | 同上（passthrough） | attach 零 TX 停 ATTACHED，推 30 s 後 READY；之後命令以可用 prompt 完成、時鐘不動、無靜置事件 |

**鑑別力（突變實驗）**：把 `build_product_line_quiet` 的 Q 覆寫臨時改為 `Some(0)`（rig 層，之後以備份還原，sha256 與突變前相同），12 個節點中 9 個轉紅（第一個靜置事件 `Armed` 等不到）；其餘 3 個為 `excluded_*`，其判定依賴「時鐘只由測試推進、命令仍能 done」——若排除路徑真的進入 Q 等待，threaded 時鐘不會自行前進，`wait_status(done)` 會在安全網逾時，故不受該突變影響屬預期。

**self-test 失敗歸因（`bc22_h4_excluded_self_test_does_not_wait_for_q`）：測試同步問題，非產品**（證據 `h4c6c-logs/selftest-root-cause.md`、`selftest-repro-head.log`、`selftest-repro-fixed.log`）：
- 失敗斷言 `assert_eq!(h.clock.mono_ns(), start)`：原 log left=20000000、right=0。起點 HEAD `0d3d1059` 24 並行 × 150 次單跑 14／3600 失敗，left 只出現 10000000（11 次）與 20000000（3 次），**從未出現 Q（55,555,555 ns）**。
- 機制：`ActorRig::production_line_quiet` 以非 threaded `FakeClock::new()` 建構；其 `wait_until_or_cancel` 在 RX 於 5 ms 實時內未到時每片自行推進 10 ms。self-test 的 probe 回覆由 reader thread 非同步交付，高負載時晚於 5 ms 就讓時鐘多走 1～2 片。
- 產品不涉入：self-test 走 `run_self_test_probe`→`wait_for_regex_end_*`，不經 line 靜置等待，也不讀 `line_quiet_ns`。
- 修正（針對性，未放寬任何期限、未改時間推進語意、斷言原樣）：新增 `ActorRig::production_line_quiet_controlled`（threaded `FakeClock::at(0, 0)`＋產品 Q，時鐘只由測試推進），該節點改用之。修正後同條件 0／3600。
- 同型風險：其餘以 `production_line_quiet` 建構、且斷言「時鐘不動」的 sw-core 排除測試（login／recover／interactive／reboot 等）有相同的非 threaded 時鐘暴露面；本項未改（h4c7b 範圍），列為 SPEC-GAP 供編排者決定。

**證據與 gate**：
- 新節點：`h4c6c-logs/stress-bc22_line_quiet_rpc.log`（及 `stress-r{1..3}-p{1..4}.log`）：同一 binary 4 並行 × 3 輪，12／12 次執行全數 12 passed、0 failed（測試檔 sha256 與 binary 路徑記於 log 開頭；clippy 修正前版本另存 `stress-bc22_line_quiet_rpc.v1-pre-clippyfix.log`，同為 12／12）。
- `cargo test -p sw-core --features test-fakes --no-fail-fast`：2464 passed、0 failed、1 ignored（`h4c6c-logs/sw-core-full-pre-commit.log`）；失敗節點：無。
- sw-daemon 安全範圍（排除 `handoff_then_successor_never_double_held`、`default_cli_update_scope_cannot_bypass_foreign_daemon`，兩者會查正式 `serialwrap.service`）：616 passed、0 failed、8 ignored（`sw-daemon-safe-pre-commit.log`；較 h4c6b 的 604 多出 12 個新節點）。
- Windows GNU target check、`clippy -p sw-core --tests`／`-p sw-daemon --tests`（本項新增程式碼無警告；`service_rig.rs` 的 `too_many_arguments`、`type_complexity` 在起點即存在）：見 `windows-gnu-check.log`、`clippy.log`、`clippy-sw-daemon.log`。

**未涵蓋與 SPEC-GAP（如實）**：
1. **舊等待者在中止後仍寫決策 META**：release／detach／stop／cancel 使命令中止後，op-runner 上的舊靜置等待者在時鐘越過 Q 或期限時仍會發 `Committed`／期限事件，並多寫一筆 `command_prompt_decision` META（completed／deadline），即使該命令紀錄已是終態（使用者可見的 `command.get` 紀錄不受影響，本項測試已斷言紀錄在越過 Q 與期限後不變）。稽核軌跡因此對同一命令同時有「已中止」與「completed／deadline」兩種說法，是 h4 的 Q 等待引入的行為。本項不修產品，測試只斷言「紀錄不變＋恰一筆中止 META」，不斷言該多餘 META 的有無；需要編排者裁決規則（候選：紀錄已終態時略過決策 META）。
2. **檔案傳輸**未經 Service／RPC 驗證（`file.push` 路徑）；僅有 sw-core `XferRig` 測試涵蓋「檔案傳輸不等 Q」。
3. **detach**解讀為裝置移除（DeviceWatcher 入口 `update_devices`）；console 端 detach 不另設測試（console 斷線不經過 Q 等待路徑）。
4. **stop** 為 manager 停止序（`shutdown_freeze`＋`shutdown`），不是行程級 daemon 停止（in-process daemon 使用實時時鐘，無法在 Q 前凍結時間）。

### §5.2 既有節點產品 Q 配對進度

以下均保留原 Q＝0 向量及原斷言，並於既有 nodeid 增加產品 Q 向量；不新增鎖檔節點。Q＝55,555,555 ns 的完成採用以事件與 FakeClock 驗證。

| 既有節點 | 本輪產品 Q 配對 | 定向紀錄 |
|---|---|---|
| `bc22_prefix_stale_snapshot_rechecks_suffix_boundary` | 首批 Q 後進 evaluator 屏障，新 RX 使舊快照失效，再滿 Q 採用；原 stdout 不變 | `h4c5-logs/h4c5c-r2-stale.log` |
| `i294_completion_snapshot_ignores_later_rx` | Q 後採用快照，後到 RX 不回填 | `h4c5-logs/h4c5c-r2-snapshot.log` |
| `i294_r8_completion_decided_before_deadline_remains_done` | Q 後、期限前採用，跨期限後維持 done | `h4c5-logs/h4c5c-r2-snapshot.log` |
| `i294_background_uses_command_echo_boundary` | 保留產品 Q 設定，時鐘不推進即可完成 background 命令 | `h4c5-logs/h4c5c-r2-background.log` |
| `bc22_prefix_greedy_arrow_value_split_and_co_packed` | 保留原 Q＝0 split／co-packed；產品 Q 下 Q−1 仍 running，Q 後補 `b` 不回填；Q 前補 `b` 重設 Q，期限前為 U（完整 stdout、partial=true、零救援、READY） | `h4c5d-logs/r2-greedy-product-q-valid.log` |
| `i271_speedport_prompt_text_and_diagnostic_precede_true_prompt` | 保留原 Q＝0；產品 Q 下首個 prompt 在 Q−1 仍 running，診斷與真 prompt 先使舊候選失效，再滿 Q 後採用完整期望 stdout 與已證字面 META | `h4c5d-logs/r2-i271-product-q.log` |

上表 §5.2 既有 nodeid 的產品 Q 配對均已逐名完成；原 Q＝0 斷言未刪除或放寬。列 217 已由 `f030d526` 轉綠，assumed-echo 的四條 META 路徑另以 `h4c5d-logs/r2-command-exec-final-r2.log` 驗證。

## h4d3：最終驗收、L1 登記與稽核（HEAD `ac9e5f39`）

本節為 h4d3 的文件對照與證據索引；h4 的產品行為在 h4c5d、h4c6b、h4c6c 定案，h4t 只改測試支援碼，下表的文件敘述（README 中英、`docs/command-completion.md`、`stage2-release-install.md`、BC-22、changelog fragment）逐項對照實作與測試。

### 文件敘述 → 實作與測試對照

| 文件敘述 | 實作位置 | 測試 |
|---|---|---|
| Q 公式、對照值（115200／38400／9600＝55,555,555／66,666,666／116,666,666 ns）、鮑率 0＝50 ms、7E2＠9600＝123,333,333 ns、飽和 | `crates/sw-core/src/line_quiet.rs`：`quiet_ns`、`quiet_ns_for_uart` | `cargo:sw-core::sw_core::line_quiet::tests::bc22_line_quiet_formula` |
| Q 在每個連線世代建立命令執行器時依當時 UART profile 計算一次並沿用；換 profile 與重新 attach 都經新世代重算 | `op_runner.rs`：`OpRunner::spawn` 取 `ctx.profile.template.uart` 計算；`session_manager.rs`：`start_op` 於每個 epoch 第一次 op 建立 runner、`Effect::BeginDrain` 移除；`session_core.rs`：`SetProfile` 於有 `conn_epoch`／排空／開埠中回 `SESSION_RECOVERING`，故 profile 只在無連線世代時套用 | 無「換 profile／重新 attach 後 Q 重算」的專屬測試（讀碼結論，列為測試缺口，見回報 SPEC-GAPS）；兩鮑率產品值由 `bc22_quiet_{115200,9600}_*`、`bc22_rpc_quiet_submit_publish_get_*` 驗證 |
| 起算點＝TX 送完或最後一次非空 raw RX／發布（取較晚者）；Q−1 ns 仍 running、Q 採用；新 RX 重置 | `op_runner.rs`：`line_quiet=(mode=="line"&&Q≠0)` 帶 `tx_settled_at`；`uart_bridge.rs`：`wait_for_command_snapshot_until_from`、`record_rx_activity` | 列 196～199、`bc22_quiet_{115200,9600}_{q_minus_one_running,q_commit,rx_resets_q,deadline_equals_q}` |
| 適用範圍與排除清單 | `op_runner.rs`：`echo_evaluator`（一般 agent、非 passthrough、無 `completion_regex`、非 reboot）內且 `mode=="line"` 才帶 `line_quiet` | ActorRig：`bc22_h4_excluded_{login,self_test,recover,file_transfer,passthrough,interactive,reboot}_does_not_wait_for_q`、列 211、212；Service／RPC：`bc22_rpc_excluded_{paths,reboot,passthrough}_does_not_wait_for_q` |
| 期限優先、未滿 Q 有合格候選回 U（`PROMPT_TIMEOUT`／`partial=true`／`NONE`／零救援／READY） | `op_runner.rs` 期限分支：`DeadlineClassified`、`CommandPromptDecisionCommit{kind: Deadline}` | 列 213、214、220、222（silence cutoff）、223、224；`bc22_quiet_*_deadline_equals_q` |
| silence cutoff 不得提前結束觀察 | `op_runner.rs`：`chunk_ns = chunk_ns.max(quiet.0 + 1)` | 列 222 |
| 採用前重驗七欄、發布在途、不學 evidence | `uart_bridge.rs`：採用臨界區 `stale_snapshot` 比較、`RawPublicationToken`、`store_prompt_evidence_locked` | `bc22_h4c6_revalidate_{generation,revision,epoch,profile,human,publication,deadline}`、`bc22_h4c6_publication_inflight_{rearms_after_publish,until_deadline}`、列 216、217；逐欄停用矩陣見 h4c6b 第 2 輪 |
| 中間候選（已知字面只移除字面；regex-only 保留候選行與後續）、`partial=true`、不學 evidence | `command_completion.rs`：`intermediate_candidate`、`IntermediateCandidate::decision` | 列 198、201、202、203、209、210、221；`bc22_review_echo_literal_deadline_matrix`；`cargo:sw-core::sw_core::command_completion::tests::*` |
| 控制事件（human 輸入、detach、release、stop、list、cancel）不被阻塞 | 無額外產品碼（等待在 op lane 內，actor 控制路徑獨立） | `cargo:sw-daemon::bc22_line_quiet_rpc::bc22_rpc_control_{human_input,detach,release,stop}_during_quiet`、`bc22_rpc_quiet_wait_session_list_and_cancel`（真 Service／RPC） |
| 產品預設不受 rig 的 0 ms 覆寫污染 | `session_manager.rs`：`line_quiet_override_ns` 僅 `test-fakes`，預設 `None` | `bc22_h4_product_quiet_is_not_polluted_by_zero_rig`、`bc22_h4_actor_rig_quiet_override_is_per_instance`、`bc22_rpc_product_quiet_not_polluted_by_zero_rig` |
| decision META 七個靜置欄位、四個新 reason、寫前跨欄位檢查 | `wal.rs`：`validate_command_prompt_decision_meta_dict`；`op_runner.rs`：`append_command_prompt_decision_meta`；`contracts/wal_meta_events.schema.json`（`x-catalog-revision`＝11） | 列 217、`bc22_rpc_middle_candidate_meta_matches_rx_wal_range`、`wal_writer::command_prompt_decision_meta_*` |
| 1.5 stop bits 無法表示（YAML 載入時截斷，Q 用整數值） | `UartProfile.stop_bits` 為整數（`sw_proto::config_types`）；`line_quiet.rs` 不做小數進位 | 無（記為已知限制；裁決第 12 點） |

### 最終驗收證據（全部在 HEAD `ac9e5f39`、tree `98304d99c6ff3475bdd2d7153245639c28011c2d`）

1. **L1 登記前置（編排者親自執行，裁決第 23 點；本項不重跑）**：編排者證據目錄 `b-log/rust-refactor/exec/v051/r2f2/final-4x3-ac9e5f39/`（位於擁有者主機 `b-log`，不隨 repo 發布；`header.txt` 記 HEAD／tree／dirty=0）。本項以 log 重新統計：
   - `command_exec`（562 tests／份）同時 4 份×3 輪＝12 份：0 失敗（6,744 次通過）；
   - `bc22_line_quiet_rpc`（12 tests／份）4 份×3 輪＝12 份：0 失敗（144 次通過）；追加 4×12＝48 份：0 失敗（576 次通過）；
   - sw-core lib 單元測試（含 `line_quiet::tests::bc22_line_quiet_formula`）`cmp-base-35d276bd/headlib-sw_core-r*-c*.log` 12 份：0 失敗（480 次通過）；
   - `command_exec` 追加 4×12＝48 份：6 份有失敗，失敗節點全為既有觀察節點（`i309_*` 5 支各 1 次、`self_test_during_recover_after_boot_done_is_passive` 2 次、`i294_r17_profile_switch_rejects_old_regex_prompt_for_both_timeouts` 1 次、`i309_background_capture_waits_for_rx_inflight_before_finalizing` 1 次），本包 151 個新節點在 60 份（12＋48）0 失敗；
   - 全部 log 無 `os error 11`。
2. **L1 登記**：只登記「HEAD collect（`target/r2f2/h4d3-logs/head-collect.json`）減原鎖」中、於 merge-base 與 `origin/main` 的測試原始碼皆不存在者，共 151 個（`command_exec` 138＋sw-daemon `bc22_line_quiet_rpc` 12＋sw-core lib `line_quiet` 1），分別以 `regen_lock.py --l1-add-only --set <set> --platform linux` 登記到 `p7_gate:cargo-test-workspace`、`s21_core`、`s22_gate:cargo_workspace`（既有 305 個 BC-22 節點所在的三個 Linux 集合）；Windows 集合不登記。HEAD collect 另有 54 個既有未鎖節點（`cap_*`、`windows_native`、`mgmt_layout` 等，main 早已存在），依共同規則第 4 點不補登。
3. 稽核表：`target/r2f2/h4d3-logs/audit.log`（`h2-audit-gen.py`：435 子例＋h4 列 196～224 共 35 子例，待核對 0、同源比較 0、exit 0）。
4. **最終 gate（單份、一次一個行程，皆在 HEAD `ac9e5f39`，log 開頭記命令／HEAD／tree／環境／來源 sha256）**：
   - `cargo test -p sw-core --features test-fakes --no-fail-fast`：**2464 passed、0 failed、1 ignored**（`sw-core-full.log`）；本案例表引用的 122 個 `command_exec` nodeid 全數 `ok`。
   - `cargo test -p sw-daemon --features test-fakes --no-fail-fast -- --skip handoff_then_successor_never_double_held --skip default_cli_update_scope_cannot_bypass_foreign_daemon`（排除兩個會查正式 `serialwrap.service` 的 handoff 節點）：**616 passed、0 failed、8 ignored**（`sw-daemon-safe.log`）。同一命令的第一次執行有 1 個表外失敗 `login_retention_rpc::bc20_rpc_tcp_accept_replacement_during_probe_defers_and_replays_current_owner`（「在途 TX 應是實際 ready nonce probe：[]」，`sw-daemon-safe-run1-1fail.log`）；該測試檔本分支未修改，但它使用的 `crates/sw-daemon/tests/support/service_rig.rs` 在本包（h4c6c、h4t）改過，故不能僅憑「檔案未改」排除；同一 binary 單一行程序列連跑 20 次（整個 binary，`login-retention-bin-loop20.log`）與該節點單獨序列連跑 20 次（`login-retention-loop20.log`）皆 0 失敗，之後整套重跑 0 失敗，本項未改任何 Rust 碼，起點（`ac9e5f39`）即含此間歇；記為負載下的間歇，是否為 rc.2 回歸待編排者以起點與 rc.1 基準同條件對照（比照 `sticky_retarget_*` 等既有觀察節點）。
   - `cargo check --workspace --tests --features test-fakes --target x86_64-pc-windows-gnu`：exit 0（`windows-gnu-check.log`）。
   - `cargo clippy -p sw-core --tests --features test-fakes -- --cap-lints warn`、`-p sw-daemon`：exit 0；`line_quiet.rs`、`bc22_line_quiet_rpc.rs` 無警告（其餘警告為既有；`clippy-sw-core.log`、`clippy-sw-daemon.log`）。
   - `python3 -m tools.contracts check`、`regen_lock.py --check`、`scripts/rust/gen_error_codes.py --check`、`scripts/rust/check_cfg_boundary.py`：皆 exit 0（`gate-*.log`）。
   - `python3 -m pytest -q tests/test_s22_l1_lock_rust.py tests/test_l1_judge.py tests/test_slice21_case_freeze.py tests/test_slice24_cases.py`（單一行程）：132 passed（`pytest-lock.log`）。

## h4c9：命令已中止後不寫決策記號、不學 evidence；Q 重算與檔案傳輸的 RPC 測試（裁決第 24 點）

本節為 h4c9 的規則、情況表與「情況表列 → 測試」對照；產品修正與綠燈證據在同一節後段補記。

### 規則（不變式）

1. **R1**：命令已中止（`command.cancel`、detach、`device.release`、stop 任一）後，該命令的舊等待者越過 Q 或期限結案時，不寫 `command_prompt_decision`。
2. **R2**：同上情況，舊等待者不學 prompt evidence（不改變該 RX 的 evidence 字面）。
3. **R3**：同上情況，命令紀錄維持中止終態（`canceled`，或 `error`＋`COMMAND_ABORTED_IN_FLIGHT`），前景槽釋放時機不變（cancel 於 Q 或期限後釋放；其餘於中止當下已清）。
4. **R4**：未中止的命令不變：越過 Q 寫恰 1 筆 `decision_kind=completed`，並學到邊界可證明的新 evidence；越過期限寫恰 1 筆 `decision_kind=deadline`，期限路徑不學 evidence。
5. **R5**：中止與採用的先後以「採用重驗的線性化點」為準：中止先到（fence 已撤銷、epoch 已失效、或命令紀錄已非執行中）→ 無 META、無 evidence；判定已採用之後才中止 → 照既有行為，META 與 evidence 保留，終態為中止終態，不新增規則。
6. **R6**：Q 在每個連線世代建立命令執行器時計算一次；經裝置移除、`session.pin` 換 profile、裝置插回重新 attach 後，下一筆命令的 `Armed.due` 使用新鮑率的 Q。
7. **R7**：`file.push`／`file.pull` 經真 Service／RPC 在產品 Q 下不等 Q（時鐘凍結下仍回覆成功，且沒有靜置事件）。
8. **R8**（第 2 輪，審查 V051-a36e623-1）：單純的停機凍結（`frozen`，停止序步驟 1a 的 `begin_shutdown`；只凍結 fence、沖刷尚未啟動的命令，不終止目前前景工作）**不是中止**：凍結之後、排空之前越過 Q 或期限的命令，照 R4 結案——越過 Q 寫恰 1 筆 `completed` 並學新 evidence；越過期限寫恰 1 筆 `deadline`、不學 evidence。真正的中止由排空（phase1／drain）把 `active_epoch` 設為 `None`，在設 `frozen` 的同一個 fence 臨界區生效，所以仍由 R1～R3 涵蓋。

### 情況表（維度：中止種類 × 越過的時機 × 先後順序）

預設前提：產品 Q rig（115200，Q＝55,555,555 ns；超時 2.0 s）、COM0 READY、evidence＝`root@t:/# `（READY 時學到）。候選＝畫面 prompt 先漂移到 `root@t:/new# `，再送 `pwd`、回覆 `pwd\r\n/new\r\nroot@t:/new# `（mutual echo，邊界可證明，採用時會把 evidence 學成 `root@t:/new# `）。中止都發生在 Q 之前（時鐘凍結在 `Armed.at`）。「越過 Q」＝時鐘只推進 Q；「越過期限」＝時鐘一次推進 3 s。

| 列 | 中止 | 先後／時機 | 預期（精確） | 不測的理由 |
|---|---|---|---|---|
| H9-01 | cancel（執行中） | 中止先到；越過 Q | `command_prompt_decision`＝0 筆；evidence 仍 `root@t:/# `；`command.get`＝`canceled`／`""`／`partial=false`／`error_code=null`／`recovery_action=null` | |
| H9-02 | cancel | 中止先到；越過期限 | 同 H9-01 | |
| H9-03 | detach（裝置移除） | 中止先到；越過 Q | `command_prompt_decision`＝0 筆；evidence 不變；`error`／`COMMAND_ABORTED_IN_FLIGHT`／`partial=false`／`recovery_action=null` | |
| H9-04 | detach | 中止先到；越過期限 | 同 H9-03 | |
| H9-05 | release（`device.release`） | 中止先到；越過 Q | 同 H9-03 | |
| H9-06 | release | 中止先到；越過期限 | 同 H9-03 | |
| H9-07 | stop（`shutdown_freeze`→`shutdown`） | 中止先到；越過 Q | 同 H9-03 | |
| H9-08 | stop | 中止先到；越過期限 | 同 H9-03 | |
| H9-09 | 無（對照） | 越過 Q | META 恰 1 筆：`decision_kind=completed`、`partial=false`、`decision_mono_ns`＝`Armed.at`＋Q；evidence＝`root@t:/new# ` | |
| H9-10 | 無（對照） | 越過期限 | `command.get`＝`error`／`PROMPT_TIMEOUT`／`partial=true`；META 恰 1 筆 `decision_kind=deadline`；evidence 不變 | |
| H9-11 | cancel | **採用先於中止**（match hook：採用之後、META 之前發出 cancel） | META 恰 1 筆 `completed`（`decision_mono_ns`＝`Armed.at`＋Q）；evidence＝`root@t:/new# `；`command.get` 仍為 `canceled` | |
| H9-12 | cancel（registry 先 canceled、fence 尚未撤銷） | **中止先於採用**（RPC 內部窗口：decision hook 於提議之後、重驗之前取消 registry 紀錄） | META＝0 筆；evidence 不變；`command.get`＝`canceled` | |
| H9-13 | 既有四支控制事件測試補斷言 | detach／release／stop 越過 Q＋期限、cancel 越過 Q | 各 `assert_no_decision_meta`＝0 筆；以 op lane 返回屏障取代單靠 `settle()` | |
| H9-14 | detach／release 之後的下一筆命令 | 重新 attach 後 | 走完整 Q 週期（既有 `second_command_completes_after_q`），舊命令紀錄不變 | 沿用既有測試，不重複 |
| H9-15 | profile 換鮑率重新 attach | 裝置移除→pin→插回 | 舊世代 `Armed.due`＝`at`＋55,555,555；新世代 `Armed.due`＝`at`＋116,666,666；`session.list` 的 profile 由 `t` 變 `slow` | |
| H9-16 | 檔案傳輸 | `file.push`、`file.pull` 於產品 Q | 兩個 RPC 於時鐘 0 ns 回 `ok=true`、DUT 檔案內容與回拉內容＝原資料；COM0 無靜置事件；對照 `command.submit` 的 line 命令收到 `Armed`（`due`＝`at`＋Q） | |
| H9-17 | 停機凍結（`begin_shutdown`，不是中止） | 凍結之後、排空之前；越過 Q | `command.get`＝`done`／`/new`／`partial=false`；META 恰 1 筆 `decision_kind=completed`、`partial=false`、`decision_mono_ns`＝`Armed.at`＋Q；evidence＝`root@t:/new# `；之後 `shutdown` 排空不改紀錄、不補寫記號 | |
| H9-18 | 停機凍結（`begin_shutdown`，不是中止） | 凍結之後、排空之前；越過期限 | `command.get`＝`error`／`PROMPT_TIMEOUT`／`partial=true`；META 恰 1 筆 `decision_kind=deadline`；evidence 不變；之後 `shutdown` 排空不補寫記號 | |
| — | human 輸入 | 靜置期間 | 不是中止（命令不受影響） | 既有 `bc22_rpc_control_human_input_during_quiet` 已覆蓋，不屬本項 |
| — | 中止之後、Q 之前的決策記號 | 中止當下 | META＝0 筆 | 由 H9-01～08 在「中止之後、Q 之前」同樣斷言，不另列 |

### 情況表列 → 測試

| 列 | 測試（`crates/sw-daemon/tests/bc22_line_quiet_rpc.rs`，另註者除外） | 斷言（精確值） |
|---|---|---|
| H9-01 | `bc22_rpc_abort_cancel_past_q_writes_no_decision` | decisions＝0 且 evidence＝`Some("root@t:/# ")`；record＝`("canceled","",false,None,None)` |
| H9-02 | `bc22_rpc_abort_cancel_past_deadline_writes_no_decision` | 同上 |
| H9-03 | `bc22_rpc_abort_detach_past_q_writes_no_decision` | decisions＝0 且 evidence 不變；record＝`("error","",false,Some("COMMAND_ABORTED_IN_FLIGHT"),None)` |
| H9-04 | `bc22_rpc_abort_detach_past_deadline_writes_no_decision` | 同上 |
| H9-05 | `bc22_rpc_abort_release_past_q_writes_no_decision` | 同上 |
| H9-06 | `bc22_rpc_abort_release_past_deadline_writes_no_decision` | 同上 |
| H9-07 | `bc22_rpc_abort_stop_past_q_writes_no_decision` | 同上 |
| H9-08 | `bc22_rpc_abort_stop_past_deadline_writes_no_decision` | 同上 |
| H9-09 | `bc22_rpc_not_aborted_past_q_commits_decision_and_learns_evidence` | decisions＝1、`decision_kind="completed"`、`partial=false`、`decision_mono_ns=at+55555555`；evidence＝`Some("root@t:/new# ")` |
| H9-10 | `bc22_rpc_not_aborted_past_deadline_writes_deadline_decision` | `error_code="PROMPT_TIMEOUT"`、`partial=true`；decisions＝1、`decision_kind="deadline"`；evidence 不變 |
| H9-11 | `bc22_rpc_cancel_after_adoption_keeps_decision_and_stays_canceled` | decisions＝1（`completed`、`decision_mono_ns=at+55555555`）；evidence＝`Some("root@t:/new# ")`；record＝canceled tuple |
| H9-12 | `bc22_rpc_registry_canceled_before_fence_revoked_writes_no_decision` | decisions＝0 且 evidence 不變；record＝canceled tuple |
| H9-13 | `bc22_rpc_control_{detach,release,stop}_during_quiet`、`bc22_rpc_quiet_wait_session_list_and_cancel`（既有名稱，只加斷言） | `assert_no_decision_meta`（0 筆）；既有 record／`command_aborted_in_flight` 斷言不變 |
| H9-14 | 既有 `bc22_rpc_control_{detach,release}_during_quiet` | 沿用，未改 |
| H9-15 | `bc22_rpc_quiet_recomputed_after_reattach_with_other_baud_profile` | 舊世代 `due==at+55555555`；新世代 `due==at+116666666`；profile 由 `"t"` 變 `"slow"`；兩筆命令終態 `("done","X"/"Z",false,None,None)` |
| H9-16 | `bc22_rpc_file_transfer_does_not_wait_for_q_under_product_quiet`（`file_transfer_rpc.rs`） | push／pull `ok=true`、`bytes=700`、`chunks=2`、DUT 檔案＝原資料、回拉檔案＝原資料、時鐘＝0 ns、`events.try_recv()＝None`；對照命令 `due==at+55555555` |
| H9-17 | `bc22_rpc_shutdown_gate_window_past_q_still_commits_decision` | begin_shutdown 後 record＝`("running","",false,None,None)`；越過 Q 後 record＝`("done","/new",false,None,None)`；decisions＝1、`decision_kind="completed"`、`partial=false`、`decision_mono_ns=at+55555555`；evidence＝`Some("root@t:/new# ")`；`shutdown` 後 record 不變、decisions 仍為 1 |
| H9-18 | `bc22_rpc_shutdown_gate_window_past_deadline_still_writes_deadline_decision` | 越過期限後 `error_code="PROMPT_TIMEOUT"`、`partial=true`；decisions＝1、`decision_kind="deadline"`；evidence 不變；`shutdown` 後 decisions 仍為 1 |

### 修前紅燈

修前紅燈綁定測試 commit `dc8f35e6`（tree `1566609f9454374194bc6a67395d8cf6744bfa64`，工作樹 clean，產品碼尚未修改）。log 為 `target/r2f2/h4c9-logs/red-bc22_line_quiet_rpc.log`（本機證據，不入版控）；log 開頭記錄 HEAD、tree、工作樹狀態、環境變數與下列檔案的 sha256：

| 檔案 | sha256（修前） |
|---|---|
| `crates/sw-core/src/op_runner.rs` | `14d4496c4e4d6fce7e3b80530de077fa9a58b54609084093890c163e13621ae4` |
| `crates/sw-core/src/uart_bridge.rs` | `669f9575e80f09587e66deae9a18abd3c3317c2e4741eb439e9f97110ea28171` |
| `crates/sw-core/src/arbiter.rs` | `5071c18a2bdfa5edcddbb82f148f0fe73745867821ce71d88568485997bad957` |
| `crates/sw-core/src/tx_writer.rs` | `d6c08500d04a4d59040699e2c6374c2483519c053e5ddfb571852bd8319ca107` |
| `crates/sw-daemon/tests/bc22_line_quiet_rpc.rs` | `df179bc7ec1bf145ab1b7304fa3db0be844d4eb82b19b0b0b357b1985b18e668` |
| `crates/sw-daemon/tests/file_transfer_rpc.rs` | `aeebc0e114ed3061578455ea0d1dffe0caf91d06432c63ae39a207609e5918b7` |

命令（單一行程）：`cargo test -p sw-daemon --features test-fakes --test bc22_line_quiet_rpc --no-fail-fast`；結果：`12 passed; 13 failed`。

| 列 | 修前結果 | 紅燈內容（log 內的失敗訊息） | 標記 |
|---|---|---|---|
| H9-01、H9-02（cancel 越過 Q／期限） | 紅 | Q：寫出 1 筆 `completed` META，且 evidence 由 `root@t:/# ` 被學成 `root@t:/new# `；期限：寫出 1 筆 `decision_kind=deadline` META | 修前即有缺陷 |
| H9-03～H9-08（detach／release／stop 越過 Q／期限） | 紅 | 同上（Q 列 META＋evidence 外洩；期限列 META 外洩） | 修前即有缺陷 |
| H9-12（registry 先 canceled、fence 尚未撤銷） | 紅 | 寫出 1 筆 META，且 evidence 由 `root@t:/# ` 被學成 `root@t:/new# ` | 修前即有缺陷 |
| H9-13（既有 4 支控制事件測試補 `assert_no_decision_meta`） | 紅 | `bc22_rpc_control_{detach,release,stop}_during_quiet`、`bc22_rpc_quiet_wait_session_list_and_cancel` 各在新斷言處失敗（既有斷言原本即綠） | 修前即有缺陷 |
| H9-09、H9-10（未中止對照） | 綠 | — | regression（刻畫既有行為，修前即 0 缺陷；修後仍須綠，證明正常路徑的 META 與 evidence 沒有被丟） |
| H9-11（採用先於中止） | 綠 | — | regression（既有語意：已採用後才中止，META 與 evidence 保留） |
| H9-15（Q 重算） | 綠 | — | regression（`OpRunner::spawn` 於每個連線世代計算一次，本來就正確；補測試鎖定） |
| H9-16（檔案傳輸） | 綠（另一個測試二進位 `file_transfer_rpc`） | — | regression（排除清單本來就生效；補真 Service／RPC 測試鎖定） |

「修前即為 0」的列（上表標 regression 者）不是紅燈證據，只用來鎖定既有行為；紅燈只由前四列所列的 13 個節點提供。

### 修後綠燈

產品修正 commit `9e2c02ac`（各 log 標頭記錄當次 HEAD 與 tree；其後只有文件、coverage_map 與 L1 鎖檔變更，產品檔 sha256 不變）：以既有的撤銷訊號（`Fence.cancelled`、`active_epoch` 失效；第 2 輪起不含 `frozen`，見末段「第 2 輪」）加上命令紀錄是否已為終態，作為採用重驗的第八欄；中止的命令仍於原時間點（Q 或期限）返回，前景槽釋放時機不變，但不寫決策記號、不學 evidence、不觸發採用／比對 hook。修後 `crates/sw-core/src/op_runner.rs` sha256＝`b2abe866edc2cc2627292ab6dadb0201341119c42c09e535f96b2eadd50b8040`、`uart_bridge.rs`＝`e6968b1bedd97ad016112b294d555539e12c12a324802f148441034374450316`、`arbiter.rs`＝`42c2107ada331330dc52731c974f565ede0cd6eaae5bb3c271226693bc49af04`、`tx_writer.rs`＝`32f9ec498d3fabc9997601c4646a0754d4109b895119a088c1c26f8fbb7d1bb2`。

| 驗收 | 命令（皆單一行程） | 結果 | log（`target/r2f2/h4c9-logs/`） |
|---|---|---|---|
| sw-core 全套 | `cargo test -p sw-core --features test-fakes --no-fail-fast` | 78 個二進位，2,464 passed、0 failed、1 ignored；無 `os error 11` | `green-sw-core-full.log` |
| sw-daemon 全套 | `cargo test -p sw-daemon --features test-fakes --no-fail-fast -- --skip handoff_then_successor_never_double_held --skip default_cli_update_scope_cannot_bypass_foreign_daemon` | 630 passed、0 failed、8 ignored；無 `os error 11`；`bc22_line_quiet_rpc` 25 passed（含 13 個新節點）、`file_transfer_rpc` 新節點 passed | `green-sw-daemon-safe.log` |
| 整個 workspace | `cargo test --workspace --features test-fakes --no-fail-fast -- --skip <上列兩支>` | 222 個二進位，4,613 passed、0 failed、54 ignored；無 `os error 11` | `green-workspace.log` |
| 產品組態編譯（不帶 `test-fakes`） | `cargo check --workspace --all-targets` | exit 0；本項改動的四個產品檔無錯誤，警告皆為既有（行號不在改動區段） | `green-check-no-features.log` |
| 整個 workspace（字面，不帶 feature） | `cargo test --workspace --no-fail-fast` | 207 個二進位，1,840 passed、0 failed、47 ignored；無 `os error 11`（`test-fakes` 專屬測試在此組態不編譯，兩支被 `--skip` 的測試也不存在） | `green-workspace-literal.log` |
| Windows GNU 編譯 | `cargo check --workspace --tests --features test-fakes --target x86_64-pc-windows-gnu` | exit 0 | `green-win-gnu-check.log` |
| clippy | `cargo clippy -p sw-core --tests --features test-fakes -- --cap-lints warn`、`-p sw-daemon` 同 | exit 0；本項改動行與新測試檔無任何警告（既有警告行號皆在未改動區段） | `green-clippy-sw-core.log`、`green-clippy-sw-daemon.log` |
| 契約、政策、鎖檔 | `tools.contracts check`、`regen_lock.py --check`、`gen_error_codes.py --check`、`check_cfg_boundary.py`、`policy_check --repo . --pr-base-ref origin/main --pr-labels release:0.5.1` | 全綠（policy：24 pass、0 fail、2 warn〔R-19、R-22 既有〕、1 skip〔R-07，release label〕） | `gate-*.log` |
| pytest（lock／case freeze／slice24／契約文件） | 單一行程，20 個檔，`tests/test_slice21_case_freeze.py`、`tests/test_slice24_cases.py` 整檔；collect-only 確認未收到 s24 systemd 黑箱 | 642 passed、1 xfailed、0 failed（xfail 為 `tests/test_rust_readme_trust_scope.py::test_no_same_user_isolation_claim_in_docs_and_help`，既有的 strict xfail〔P3-T18 紅燈，待擁有者裁決〕；h4d3 同組檔案亦為 1 xfailed） | `green-pytest-gates.log`、`pytest-files.txt` |

L1 登記：14 個新節點（`bc22_line_quiet_rpc` 13＋`file_transfer_rpc` 1）以 `regen_lock.py --l1-add-only --platform linux` 登記到 `p7_gate:cargo-test-workspace`、`s21_core`、`s22_gate:cargo_workspace`，各新增 14 筆、核准移除 0 筆；Windows 集合不登記，待發布前以原生 Windows 收集補齊。

### 第 2 輪：審查 V051-a36e623-1（停機凍結不算中止；規則 R8、情況表 H9-17／H9-18）

**缺陷**：第 1 輪的 `Fence::op_revoked` 含 `st.frozen`。daemon 停止序步驟 1a 的 `begin_shutdown`（`freeze_for_shutdown_settling`）只凍結 fence、沖刷尚未啟動的命令，`ShutdownGate` 不終止目前前景工作；真正中止前景命令的是之後的 phase1／drain（`session_core.rs` 各 drain 路徑在設 `frozen` 的同一個 fence 臨界區把 `active_epoch` 設為 `None`）。凍結之後、排空之前越過 Q 或期限的命令會正常結案（`done`／`PROMPT_TIMEOUT`），卻因 `frozen` 被誤判為已中止而漏寫決策記號、漏學 evidence，與 `docs/command-completion.md`「WAL 查證」節的敘述相矛盾。第 1 輪的情況表把 stop 當成不可分的單一事件，漏了這個維度（H9-07／08 與 `bc22_rpc_control_stop_during_quiet` 都在同一次呼叫內完成 begin_shutdown 與 phase1，從未在兩者之間越過 Q）。

**修前紅燈**：log `target/r2f2/h4c9-logs/r2-red-bc22_line_quiet_rpc.log`（本機證據，不入版控），標頭記錄 HEAD `a36e623ebd6bab832213a407ba87bbcd5f697179`、tree `47c7a71c4b47c2ba437b647b057005d75f0152d5`、工作樹只有測試檔有未提交變更（產品碼＝HEAD）、環境變數與下列 sha256。命令（單一行程）：`cargo test -p sw-daemon --features test-fakes --test bc22_line_quiet_rpc -- bc22_rpc_shutdown_gate_window bc22_rpc_abort_stop`；結果 `2 passed; 2 failed`。

| 檔案 | sha256（修前） |
|---|---|
| `crates/sw-core/src/tx_writer.rs` | `32f9ec498d3fabc9997601c4646a0754d4109b895119a088c1c26f8fbb7d1bb2` |
| `crates/sw-core/src/op_runner.rs` | `b2abe866edc2cc2627292ab6dadb0201341119c42c09e535f96b2eadd50b8040` |
| `crates/sw-core/src/uart_bridge.rs` | `e6968b1bedd97ad016112b294d555539e12c12a324802f148441034374450316` |
| `crates/sw-daemon/tests/bc22_line_quiet_rpc.rs` | `6bc72921851c765299af44d5e8b5cc6e27007e73ab3d3c1b3b97b97542cca04a` |

| 列 | 修前結果 | 紅燈內容 | 標記 |
|---|---|---|---|
| H9-17 | 紅 | `assertion left == right failed: 停止序前段不是中止：決策記號恰 1 筆 []`（left 0、right 1）：命令 `done`、`stdout=/new` 正確，但決策記號 0 筆 | 修前即有缺陷 |
| H9-18 | 紅 | `assertion left == right failed: 停止序前段不是中止：期限記號恰 1 筆 []`（left 0、right 1）：命令 `PROMPT_TIMEOUT`／`partial=true` 正確，但期限記號 0 筆 | 修前即有缺陷 |
| H9-07、H9-08（stop 排空之後越過 Q／期限） | 綠 | — | regression（修前即綠；修後仍須綠，證明拿掉 `frozen` 後排空路徑仍由 `active_epoch` 失效判定） |

**修法**：`Fence::op_revoked` 拿掉 `st.frozen`，只認 `active_epoch != Some(epoch)` 與 `cancelled.contains(&op)`；同步更新 `op_revoked`、`command_op_aborted` 與 `OpAuthority::Revoked` 的註解，以及 `docs/command-completion.md`、changelog fragment、BC-22 條文（catalog revision 56→57、BC-22 `approved_at_revision` 同步）。檢查過所有設 `frozen` 的位置：`session_core.rs` 的 drain／phase1／release 各路徑與 `login_fsm.rs` 都在同一臨界區同時把 `active_epoch` 設為 `None`；只有停止序步驟 1a 的 `freeze_for_shutdown`／`freeze_for_shutdown_settling`／`force_shutdown_freeze` 單獨設 `frozen`，那正是不該算中止的窗口。

**交錯語意（與既有 cancel 一致，不新增規則）**：中止先到（`active_epoch` 已失效、op 已撤銷或命令紀錄已終結）→ 無 META、不學 evidence；判定已採用並寫出 META 之後才中止 → 記號保留、終態為中止終態（H9-11）；停止序只凍結、尚未排空 → 不是中止（H9-17／18）。

**修後綠燈**（log 標頭記錄當次 HEAD、tree、工作樹與 sha256；測試 commit `15774556`、修正 commit `8d472472`，其後 commit 只有文件、coverage_map 與 L1 鎖檔，產品檔 sha256 不變）：修後 `tx_writer.rs`＝`321197a219fc2d97209b9c7727f2633f12426b82da937deacf4e57e12bcdf40b`、`op_runner.rs`＝`6f0a062b041eaaf01fb9b53de25a3324e069e38e3878c07cc228ea3e3bdb1f31`、`uart_bridge.rs`＝`7025e30eda638bb68cc3dbe3ff14f2b4f148376fb4c2c0c1500e8f9da4410f29`；測試檔 sha256 與紅燈相同。

| 驗收 | 命令（皆單一行程） | 結果 | log（`target/r2f2/h4c9-logs/`） |
|---|---|---|---|
| `bc22_line_quiet_rpc` | `cargo test -p sw-daemon --features test-fakes --test bc22_line_quiet_rpc` | 27 passed、0 failed；H9-01～08、H9-09～12、H9-17／18 全綠 | `r2-green-bc22_line_quiet_rpc.log`（HEAD `a36e623e`＋未提交修正） |
| sw-core 全套 | `cargo test -p sw-core --features test-fakes --no-fail-fast` | 第一次：78 個二進位，2,463 passed、1 failed（`command_exec::i309_background_capture_waits_for_rx_inflight_before_finalizing`，斷言 `late RX 必須把 quiet window 延長至其接收時間後 1 秒`，無 `os error 11`，load 約 15～18；非本輪改動所致，見下方「i309 紅燈歸因」），log `r2-green-sw-core-full.log`；之後單檔 `command_exec` 重跑 562 passed、該測試單獨連跑 10 次 10／10 通過、整套重跑 2,464 passed、0 failed、1 ignored | `r2-green-sw-core-full.log`、`r2-rerun-command_exec-1.log`、`r2-rerun-i309-bg-capture-10x.log`、`r2-green-sw-core-full-rerun.log` |
| sw-daemon 全套 | `cargo test -p sw-daemon --features test-fakes --no-fail-fast -- --skip handoff_then_successor_never_double_held --skip default_cli_update_scope_cannot_bypass_foreign_daemon` | 34 個二進位，632 passed、0 failed、8 ignored（630＋2 個新節點）；無 `os error 11` | `r2-green-sw-daemon-safe.log` |
| 整個 workspace | `cargo test --workspace --features test-fakes --no-fail-fast -- --skip <上列兩支>` | 222 個二進位，4,615 passed、0 failed、54 ignored；無 `os error 11` | `r2-green-workspace.log` |
| 整個 workspace（字面，不帶 feature） | `cargo test --workspace --no-fail-fast` | 207 個二進位，1,840 passed、0 failed、47 ignored；無 `os error 11` | `r2-green-workspace-literal.log` |
| Windows GNU 編譯 | `cargo check --workspace --tests --features test-fakes --target x86_64-pc-windows-gnu` | exit 0 | `r2-green-win-gnu-check.log` |
| clippy | `cargo clippy -p sw-core --tests --features test-fakes -- --cap-lints warn`、`-p sw-daemon` 同 | exit 0；警告行號皆在未改動區段（本輪改動：`tx_writer.rs` `op_revoked`、`op_runner.rs` `command_op_aborted` 註解、`uart_bridge.rs` 註解、新測試） | `r2-green-clippy-sw-core.log`、`r2-green-clippy-sw-daemon.log` |
| 契約、鎖檔、政策 | `tools.contracts check`、`regen_lock.py --check`（含 `--base 117f7876`）、`gen_error_codes.py --check`、`check_cfg_boundary.py`、`policy_check --repo . --pr-base-ref origin/main --pr-labels release:0.5.1` | 全綠（policy：24 pass、0 fail、2 warn〔R-19、R-22 既有〕、1 skip〔R-07〕） | `r2-gate-*.log` |
| pytest（lock／case freeze／slice24／契約文件） | 單一行程，20 個檔（與第 1 輪相同）；`--collect-only` 確認 643 個、未收到 s24 systemd 黑箱 | 642 passed、1 xfailed（既有 strict xfail，P3-T18）、0 failed | `r2-green-pytest-gates.log` |

**i309 紅燈歸因**（`i309_background_capture_waits_for_rx_inflight_before_finalizing`，sw-core 第一次全套單次紅燈）：
1. **本輪改動不在此測試的執行路徑上**：這支測試用 `ActorRig`，直接送 `ControlEvent::ShutdownGate`；actor 對它的處理只有 `flush_shutdown_queue`（沖刷佇列、中止停泊命令、`registry.flush_session`，`session_core.rs:1562`），**不動 fence**。`frozen` 只由 `SessionManager::begin_shutdown`／drain 設定，`ActorRig` 不呼叫；測試本體（`command_exec.rs:25221` 起）從未設 `frozen`。因此 `Fence::op_revoked` 拿掉 `frozen` 對這支測試是恆等變更（epoch 有效、未撤銷、`frozen=false`，修前修後皆回 `false`）。另外，`command_op_authority` 只在命令完成等待者內呼叫，而此測試的命令在 `ShutdownGate` 之前已 `wait_done`；失敗的斷言是 actor 的背景 capture 結算狀態（`active` 應維持到 late RX 之後 1 秒），與完成等待者無關。
2. **同一失敗訊息在基準版本就出現過**（早於本輪任何 h4c9 變更，皆為同一斷言 `late RX 必須把 quiet window 延長至其接收時間後 1 秒`）：`target/r2f2/h2f-logs/baseline-1-2.log`（基準 `978642d6`）、`target/r2f2/h4c3-logs/r1-baseline-sw-core-3.log`（基準 `0e4f8d3f`）、`target/r2f2/h4c6b-logs/base-4x3-1-3.log`（基準 `3a1d81ac`）；h4c7 的 `ab-ce10-base-*`／`r3-ab8-ce-base-*` 基準份數也有同一測試紅燈（裁決第 22 點所述 i309 一族高負載偶發）。
3. 單次紅燈後，整個 `command_exec` binary 單一行程重跑 562／0、該測試單獨連跑 10／10、sw-core 整套重跑 2,464／0。

L1 登記：2 個新節點（`bc22_rpc_shutdown_gate_window_past_q_still_commits_decision`、`bc22_rpc_shutdown_gate_window_past_deadline_still_writes_deadline_decision`）以 `regen_lock.py --l1-add-only --platform linux` 登記到 `p7_gate:cargo-test-workspace`、`s21_core`、`s22_gate:cargo_workspace`，各新增 2 筆、核准移除 0 筆；`coverage_map` 同步登記；Windows 集合不登記，待發布前以原生 Windows 收集補齊。

**待編排者 4×3 驗證的 binary**：`bc22_line_quiet_rpc`（現為 27 個測試，含新增 H9-17／18；兩者在 `begin_shutdown` 與時鐘推進之間只等 op 返回屏障與 `command.get` 狀態，不用實時上限）與 `file_transfer_rpc`。
