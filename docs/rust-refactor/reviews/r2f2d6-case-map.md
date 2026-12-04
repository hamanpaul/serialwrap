# r2f2d6 h4a3 情況表對照（h4b／h4c 待交付）

**範圍狀態：**列 151～187 的既有向量與列 169 已逐子例列出；列 188～224 為 h4b 預定子例，列 004、123、124、144 歸 h4c。列 169 目前以屏障安排期限快照，尚不能獨立證明持續輸出期間沒有提前提交；須在後續具靜置事件的測試補足。

符號：`P="root@t:/# "`；`L1="[   12.3] eth0: link up"`；`L2="[   12.4] eth1: link down"`；`RI=(?m)^root@t:.*# `；`RS=.*[$#] $`；`RT=(?m)[>#]\s*$`。`e="printf X\r\n"`；`x="X\r\n"`；`n="\r\n"`。各列模式為 line、無 human、無 trim；命令 TX／echo 分別為 `printf X\n`／`printf X\r\n`，原始刺激為 `echo hi\n`／`echo hi\r\n`。本表的終態是設計預期；目前測試尚無 Q 時間資格斷言。

修前紀錄 `target/r2f2/h4a3-logs/sw-core.log` 在 HEAD `35b4f6d5`、乾淨工作樹執行，檔案 sha256 與命令在 log 開頭；紅燈表示節點 FAIL，首個失敗之後的斷言未執行；修後綠燈待 h4c。META 與 capture 未宣稱；RX／WAL／mirror 未宣稱。Q 時間資格由 h4b／h4c 驗證，不要求逐列重複。

| 列／子例 | 刺激、regex、E、行首來源、human、模式與 fixture | 完整 nodeid | command.get status／stdout／partial／error_code／recovery_action | E 前→後／救援 TX／session | META | RX／WAL／mirror | 修前紅燈 log | 修後綠燈 log |
|---|---|---|---|---|---|---|---|---|
| 151.01 | RI；E=P；echo＋`X\r\n`＋P＋L1＋`\r\n`；TX 邊界；line；無 human；ActorRig | `cargo:sw-core::command_exec::bc22_daily_row_151` | done；stdout=`X\n`＋L1；partial=true；error_code=null；recovery_action=null；完成時刻：最後活動後 Q（尚未驗證） | P→P；救援 TX=0；READY | 不宣稱（h4c 定義） | 不宣稱 | `h4a3-logs/sw-core.log`：修前紅（FAIL，後續斷言未必執行） | 尚未執行 |
| 151.02 原始刺激 | RI；E=P；`echo hi\r\nhi\r\n`＋P＋L1＋`\r\n`；TX 邊界；line；無 human；ActorRig | `cargo:sw-core::command_exec::bc22_daily_row_151_original_echo_hi_kernel_log` | done；stdout=`hi\n`＋L1；partial=true；error_code=null；recovery_action=null；完成時刻：最後活動後 Q（尚未驗證） | P→P；救援 TX=0；READY | 不宣稱（h4c 定義） | 不宣稱 | `h4a3-logs/sw-core.log`：修前紅（FAIL，後續斷言未必執行） | 尚未執行 |
| 152.01 | RI；E=∅；echo＋`X\r\n`＋P＋L1＋`\r\n`；TX 邊界；line；無 human；ActorRig | `cargo:sw-core::command_exec::bc22_daily_row_152` | done；stdout=`X\n`＋P＋L1；partial=true；error_code=null；recovery_action=null；完成時刻：最後活動後 Q（尚未驗證） | ∅→∅；救援 TX=0；READY | 不宣稱（h4c 定義） | 不宣稱 | `h4a3-logs/sw-core.log`：修前紅（FAIL，後續斷言未必執行） | 尚未執行 |
| 152.02 原始刺激 | RI；E=∅；`echo hi\r\nhi\r\n`＋P＋L1＋`\r\n`；TX 邊界；line；無 human；ActorRig | `cargo:sw-core::command_exec::bc22_daily_row_152_original_echo_hi_kernel_log` | done；stdout=`hi\n`＋P＋L1；partial=true；error_code=null；recovery_action=null；完成時刻：最後活動後 Q（尚未驗證） | ∅→∅；救援 TX=0；READY | 不宣稱（h4c 定義） | 不宣稱 | `h4a3-logs/sw-core.log`：修前紅（FAIL，後續斷言未必執行） | 尚未執行 |
| 153.01 | RS；E=P；echo＋`X\r\n`＋P＋L1＋`\r\n`；TX 邊界；line；無 human；ActorRig | `cargo:sw-core::command_exec::bc22_daily_row_153` | done；stdout=`X\n`＋L1；partial=true；error_code=null；recovery_action=null；完成時刻：最後活動後 Q（尚未驗證） | P→P；救援 TX=0；READY | 不宣稱（h4c 定義） | 不宣稱 | `h4a3-logs/sw-core.log`：修前紅（FAIL，後續斷言未必執行） | 尚未執行 |
| 153.02 原始刺激 | RS；E=P；`echo hi\r\nhi\r\n`＋P＋L1＋`\r\n`；TX 邊界；line；無 human；ActorRig | `cargo:sw-core::command_exec::bc22_daily_row_153_original_echo_hi_kernel_log` | done；stdout=`hi\n`＋L1；partial=true；error_code=null；recovery_action=null；完成時刻：最後活動後 Q（尚未驗證） | P→P；救援 TX=0；READY | 不宣稱（h4c 定義） | 不宣稱 | `h4a3-logs/sw-core.log`：修前紅（FAIL，後續斷言未必執行） | 尚未執行 |
| 154.01 | RS；E=∅；echo＋`X\r\n`＋P＋L1＋`\r\n`；TX 邊界；line；無 human；ActorRig | `cargo:sw-core::command_exec::bc22_daily_row_154` | done；stdout=`X\n`＋P＋L1；partial=true；error_code=null；recovery_action=null；完成時刻：最後活動後 Q（尚未驗證） | ∅→∅；救援 TX=0；READY | 不宣稱（h4c 定義） | 不宣稱 | `h4a3-logs/sw-core.log`：修前紅（FAIL，後續斷言未必執行） | 尚未執行 |
| 154.02 原始刺激 | RS；E=∅；`echo hi\r\nhi\r\n`＋P＋L1＋`\r\n`；TX 邊界；line；無 human；ActorRig | `cargo:sw-core::command_exec::bc22_daily_row_154_original_echo_hi_kernel_log` | done；stdout=`hi\n`＋P＋L1；partial=true；error_code=null；recovery_action=null；完成時刻：最後活動後 Q（尚未驗證） | ∅→∅；救援 TX=0；READY | 不宣稱（h4c 定義） | 不宣稱 | `h4a3-logs/sw-core.log`：修前紅（FAIL，後續斷言未必執行） | 尚未執行 |
| 155.01 | RT；E=P（人工注入）；echo＋`X\r\n`＋P＋L1＋`\r\n`；TX 邊界；line；無 human；ActorRig | `cargo:sw-core::command_exec::bc22_daily_row_155` | done；stdout=`X\n`＋L1；partial=true；error_code=null；recovery_action=null；完成時刻：最後活動後 Q（尚未驗證） | P（人工注入）→P（人工注入）；救援 TX=0；READY | 不宣稱（h4c 定義） | 不宣稱 | `h4a3-logs/sw-core.log`：修前紅（FAIL，後續斷言未必執行） | 尚未執行 |
| 156.01 | RT；E=∅；echo＋`X\r\n`＋P＋L1＋`\r\n`；TX 邊界；line；無 human；ActorRig | `cargo:sw-core::command_exec::bc22_daily_row_156` | done；stdout=`X\n`＋P＋L1；partial=true；error_code=null；recovery_action=null；完成時刻：最後活動後 Q（尚未驗證） | ∅→∅；救援 TX=0；READY | 不宣稱（h4c 定義） | 不宣稱 | `h4a3-logs/sw-core.log`：修前紅（FAIL，後續斷言未必執行） | 尚未執行 |
| 156.02 原始刺激 | RT；E=∅；`echo hi\r\nhi\r\n`＋P＋L1＋`\r\n`；TX 邊界；line；無 human；ActorRig | `cargo:sw-core::command_exec::bc22_daily_row_156_original_echo_hi_kernel_log` | done；stdout=`hi\n`＋P＋L1；partial=true；error_code=null；recovery_action=null；完成時刻：最後活動後 Q（尚未驗證） | ∅→∅；救援 TX=0；READY | 不宣稱（h4c 定義） | 不宣稱 | `h4a3-logs/sw-core.log`：修前紅（FAIL，後續斷言未必執行） | 尚未執行 |
| 157.01 | RI；E=P；echo＋`X\r\n`＋P＋L1＋`\r\n`＋L2＋`\r\n`；TX 邊界；line；無 human；ActorRig | `cargo:sw-core::command_exec::bc22_daily_row_157` | done；stdout=`X\n`＋L1＋`\n`＋L2；partial=true；error_code=null；recovery_action=null；完成時刻：最後活動後 Q（尚未驗證） | P→P；救援 TX=0；READY | 不宣稱（h4c 定義） | 不宣稱 | `h4a3-logs/sw-core.log`：修前紅（FAIL，後續斷言未必執行） | 尚未執行 |
| 158.01 | RI；E=∅；echo＋`X\r\n`＋P＋L1＋`\r\n`＋L2＋`\r\n`；TX 邊界；line；無 human；ActorRig | `cargo:sw-core::command_exec::bc22_daily_row_158` | done；stdout=`X\n`＋P＋L1＋`\n`＋L2；partial=true；error_code=null；recovery_action=null；完成時刻：最後活動後 Q（尚未驗證） | ∅→∅；救援 TX=0；READY | 不宣稱（h4c 定義） | 不宣稱 | `h4a3-logs/sw-core.log`：修前紅（FAIL，後續斷言未必執行） | 尚未執行 |
| 159.01 | RS；E=P；echo＋`X\r\n`＋P＋L1＋`\r\n`＋L2＋`\r\n`；TX 邊界；line；無 human；ActorRig | `cargo:sw-core::command_exec::bc22_daily_row_159` | done；stdout=`X\n`＋L1＋`\n`＋L2；partial=true；error_code=null；recovery_action=null；完成時刻：最後活動後 Q（尚未驗證） | P→P；救援 TX=0；READY | 不宣稱（h4c 定義） | 不宣稱 | `h4a3-logs/sw-core.log`：修前紅（FAIL，後續斷言未必執行） | 尚未執行 |
| 160.01 | RS；E=∅；echo＋`X\r\n`＋P＋L1＋`\r\n`＋L2＋`\r\n`；TX 邊界；line；無 human；ActorRig | `cargo:sw-core::command_exec::bc22_daily_row_160` | done；stdout=`X\n`＋P＋L1＋`\n`＋L2；partial=true；error_code=null；recovery_action=null；完成時刻：最後活動後 Q（尚未驗證） | ∅→∅；救援 TX=0；READY | 不宣稱（h4c 定義） | 不宣稱 | `h4a3-logs/sw-core.log`：修前紅（FAIL，後續斷言未必執行） | 尚未執行 |
| 161.01 | RT；E=P（人工注入）；echo＋`X\r\n`＋P＋L1＋`\r\n`＋L2＋`\r\n`；TX 邊界；line；無 human；ActorRig | `cargo:sw-core::command_exec::bc22_daily_row_161` | done；stdout=`X\n`＋L1＋`\n`＋L2；partial=true；error_code=null；recovery_action=null；完成時刻：最後活動後 Q（尚未驗證） | P（人工注入）→P（人工注入）；救援 TX=0；READY | 不宣稱（h4c 定義） | 不宣稱 | `h4a3-logs/sw-core.log`：修前紅（FAIL，後續斷言未必執行） | 尚未執行 |
| 162.01 | RT；E=∅；echo＋`X\r\n`＋P＋L1＋`\r\n`＋L2＋`\r\n`；TX 邊界；line；無 human；ActorRig | `cargo:sw-core::command_exec::bc22_daily_row_162` | done；stdout=`X\n`＋P＋L1＋`\n`＋L2；partial=true；error_code=null；recovery_action=null；完成時刻：最後活動後 Q（尚未驗證） | ∅→∅；救援 TX=0；READY | 不宣稱（h4c 定義） | 不宣稱 | `h4a3-logs/sw-core.log`：修前紅（FAIL，後續斷言未必執行） | 尚未執行 |

| 163.01 | RI；E=P；首批 `e+x+P` 已採用後，注入 `L1+n`；後到資料不回填；TX 邊界；line；無 human；ActorRig | `cargo:sw-core::command_exec::bc22_daily_row_163` | done；stdout=`X`；partial=false；error_code=null；recovery_action=null；最後活動後 Q（尚未驗證） | P→P；救援 TX=0；READY | 不宣稱 | 不宣稱 | `h4a3-logs/sw-core.log`：修前綠（regression） | 尚未執行 |
| 164.01 | RS；E=P；首批 `e+x+P` 已採用後，注入 `L1+n`；後到資料不回填；TX 邊界；line；無 human；ActorRig | `cargo:sw-core::command_exec::bc22_daily_row_164` | done；stdout=`X`；partial=false；error_code=null；recovery_action=null；最後活動後 Q（尚未驗證） | P→P；救援 TX=0；READY | 不宣稱 | 不宣稱 | `h4a3-logs/sw-core.log`：修前綠（regression） | 尚未執行 |
| 165.01 | RT；E=∅；首批 `e+x+P` 已採用後，注入 `L1+n`；後到資料不回填；TX 邊界；line；無 human；ActorRig | `cargo:sw-core::command_exec::bc22_daily_row_165` | done；stdout=`X\n`＋P；partial=true；error_code=null；recovery_action=null；最後活動後 Q（尚未驗證） | ∅→∅；救援 TX=0；READY | 不宣稱 | 不宣稱 | `h4a3-logs/sw-core.log`：修前綠（regression） | 尚未執行 |
| 166.01 | RI；E=P；首批 `e+x+P` 判定後、採用前注入 `L1+n`；舊判定 stale；TX 邊界；line；無 human；ActorRig | `cargo:sw-core::command_exec::bc22_daily_row_166` | done；stdout=`X\n`＋L1；partial=true；error_code=null；recovery_action=null；最後活動後 Q（尚未驗證） | P→P；救援 TX=0；READY | 不宣稱 | 不宣稱 | `h4a3-logs/sw-core.log`：修前紅（FAIL，後續斷言未必執行） | 尚未執行 |
| 167.01 | RS；E=P；首批 `e+x+P` 判定後、採用前注入 `L1+n`；舊判定 stale；TX 邊界；line；無 human；ActorRig | `cargo:sw-core::command_exec::bc22_daily_row_167` | done；stdout=`X\n`＋L1；partial=true；error_code=null；recovery_action=null；最後活動後 Q（尚未驗證） | P→P；救援 TX=0；READY | 不宣稱 | 不宣稱 | `h4a3-logs/sw-core.log`：修前紅（FAIL，後續斷言未必執行） | 尚未執行 |
| 168.01 | RT；E=∅；首批 `e+x+P` 判定後、採用前注入 `L1+n`；舊判定 stale；TX 邊界；line；無 human；ActorRig | `cargo:sw-core::command_exec::bc22_daily_row_168` | done；stdout=`X\n`＋P＋L1；partial=true；error_code=null；recovery_action=null；最後活動後 Q（尚未驗證） | ∅→∅；救援 TX=0；READY | 不宣稱 | 不宣稱 | `h4a3-logs/sw-core.log`：修前紅（FAIL，後續斷言未必執行） | 尚未執行 |
| 170.01 | RI；E=P；單批 `e+x+P+n+L1+n`；TX 邊界；line；無 human；ActorRig | `cargo:sw-core::command_exec::bc22_daily_row_170` | done；stdout=`X\n\n`＋L1；partial=true；error_code=null；recovery_action=null；最後活動後 Q（尚未驗證） | P→P；救援 TX=0；READY | 不宣稱 | 不宣稱 | `h4a3-logs/sw-core.log`：修前紅（FAIL，後續斷言未必執行） | 尚未執行 |
| 171.01 | RS；E=P；單批 `e+x+P+n+L1+n`；TX 邊界；line；無 human；ActorRig | `cargo:sw-core::command_exec::bc22_daily_row_171` | done；stdout=`X\n\n`＋L1；partial=true；error_code=null；recovery_action=null；最後活動後 Q（尚未驗證） | P→P；救援 TX=0；READY | 不宣稱 | 不宣稱 | `h4a3-logs/sw-core.log`：修前紅（FAIL，後續斷言未必執行） | 尚未執行 |
| 172.01 | RT；E=∅；單批 `e+x+P+n+L1+n`；TX 邊界；line；無 human；ActorRig | `cargo:sw-core::command_exec::bc22_daily_row_172` | done；stdout=`X\n`＋P＋`\n`＋L1；partial=true；error_code=null；recovery_action=null；最後活動後 Q（尚未驗證） | ∅→∅；救援 TX=0；READY | 不宣稱 | 不宣稱 | `h4a3-logs/sw-core.log`：修前紅（FAIL，後續斷言未必執行） | 尚未執行 |
| 173.01 | RI；E=P；單批 `e+x+P+L1`、末尾無 LF；line；無 human；ActorRig | `cargo:sw-core::command_exec::bc22_daily_row_173` | error；stdout=`X\n`＋P＋L1；partial=true；error_code=PROMPT_TIMEOUT；recovery_action=NONE；deadline | P→P；救援 TX=0；READY | 不宣稱 | 不宣稱 | `h4a3-logs/sw-core.log`：修前綠（regression） | 尚未執行 |
| 173.02 | RS；E=P；單批 `e+x+P+L1`、末尾無 LF；line；無 human；ActorRig | `cargo:sw-core::command_exec::bc22_daily_row_173` | error；stdout=`空字串`；partial=true；error_code=PROMPT_TIMEOUT；recovery_action=NONE；deadline | P→P；救援 TX=0；ATTACHED | 不宣稱 | 不宣稱 | `h4a3-logs/sw-core.log`：修前綠（regression） | 尚未執行 |
| 173.03 | RT；E=∅；單批 `e+x+P+L1`、末尾無 LF；line；無 human；ActorRig | `cargo:sw-core::command_exec::bc22_daily_row_173` | error；stdout=`空字串`；partial=true；error_code=PROMPT_TIMEOUT；recovery_action=NONE；deadline | ∅→∅；救援 TX=0；ATTACHED | 不宣稱 | 不宣稱 | `h4a3-logs/sw-core.log`：修前綠（regression） | 尚未執行 |

| 174.01 | RI；E=P；RX=`pri`＋L1＋n＋`ntf X`＋n＋x＋P；line；無 human；ActorRig | `cargo:sw-core::command_exec::bc22_daily_row_174` | done；stdout=`pri`＋L1＋`\nntf X\nX`；partial=false；error_code=null；recovery_action=null；最後活動後 Q（尚未驗證） | P→P；救援 TX=0；READY | 不宣稱 | 不宣稱 | `h4a3-logs/sw-core.log`：修前綠（regression） | 尚未執行 |
| 174.02 | RI；E=P；RX=`ec`＋L1＋n＋`ho hi`＋n＋`hi`＋n＋P；line；無 human；ActorRig | `cargo:sw-core::command_exec::bc22_daily_row_174_probe_echo_hi` | done；stdout=`ec`＋L1＋`\nho hi\nhi`；partial=false；error_code=null；recovery_action=null；最後活動後 Q（尚未驗證） | P→P；救援 TX=0；READY | 不宣稱 | 不宣稱 | `h4a3-logs/sw-core.log`：修前綠（regression） | 尚未執行 |
| 175.01 | RS；E=P；RX=`pri`＋L1＋n＋`ntf X`＋n＋x＋P；line；無 human；ActorRig | `cargo:sw-core::command_exec::bc22_daily_row_175` | done；stdout=`pri`＋L1＋`\nntf X\nX`；partial=false；error_code=null；recovery_action=null；最後活動後 Q（尚未驗證） | P→P；救援 TX=0；READY | 不宣稱 | 不宣稱 | `h4a3-logs/sw-core.log`：修前綠（regression） | 尚未執行 |
| 175.02 | RS；E=P；RX=`ec`＋L1＋n＋`ho hi`＋n＋`hi`＋n＋P；line；無 human；ActorRig | `cargo:sw-core::command_exec::bc22_daily_row_175_probe_echo_hi` | done；stdout=`ec`＋L1＋`\nho hi\nhi`；partial=false；error_code=null；recovery_action=null；最後活動後 Q（尚未驗證） | P→P；救援 TX=0；READY | 不宣稱 | 不宣稱 | `h4a3-logs/sw-core.log`：修前綠（regression） | 尚未執行 |
| 176.01 | RT；E=∅；RX=`pri`＋L1＋n＋`ntf X`＋n＋x＋P；line；無 human；ActorRig | `cargo:sw-core::command_exec::bc22_daily_row_176` | done；stdout=`pri`＋L1＋`\nntf X\nX`＋`\n`＋P；partial=true；error_code=null；recovery_action=null；最後活動後 Q（尚未驗證） | ∅→∅；救援 TX=0；READY | 不宣稱 | 不宣稱 | `h4a3-logs/sw-core.log`：修前綠（regression） | 尚未執行 |
| 176.02 | RT；E=∅；RX=`ec`＋L1＋n＋`ho hi`＋n＋`hi`＋n＋P；line；無 human；ActorRig | `cargo:sw-core::command_exec::bc22_daily_row_176_probe_echo_hi` | done；stdout=`ec`＋L1＋`\nho hi\nhi`＋`\n`＋P；partial=true；error_code=null；recovery_action=null；最後活動後 Q（尚未驗證） | ∅→∅；救援 TX=0；READY | 不宣稱 | 不宣稱 | `h4a3-logs/sw-core.log`：修前綠（regression） | 尚未執行 |
| 177.01 | RI；E=P；RX=L1＋n＋e＋x＋P；line；無 human；ActorRig | `cargo:sw-core::command_exec::bc22_daily_row_177` | done；stdout=`X`；partial=false；error_code=null；recovery_action=null；最後活動後 Q（尚未驗證） | P→P；救援 TX=0；READY | 不宣稱 | 不宣稱 | `h4a3-logs/sw-core.log`：修前綠（regression） | 尚未執行 |
| 177.02 | RI；E=P；RX=L1＋n＋`echo hi`＋n＋`hi`＋n＋P；line；無 human；ActorRig | `cargo:sw-core::command_exec::bc22_daily_row_177_probe_echo_hi` | done；stdout=`hi`；partial=false；error_code=null；recovery_action=null；最後活動後 Q（尚未驗證） | P→P；救援 TX=0；READY | 不宣稱 | 不宣稱 | `h4a3-logs/sw-core.log`：修前綠（regression） | 尚未執行 |
| 178.01 | RS；E=P；RX=L1＋n＋e＋x＋P；line；無 human；ActorRig | `cargo:sw-core::command_exec::bc22_daily_row_178` | done；stdout=`X`；partial=false；error_code=null；recovery_action=null；最後活動後 Q（尚未驗證） | P→P；救援 TX=0；READY | 不宣稱 | 不宣稱 | `h4a3-logs/sw-core.log`：修前綠（regression） | 尚未執行 |
| 178.02 | RS；E=P；RX=L1＋n＋`echo hi`＋n＋`hi`＋n＋P；line；無 human；ActorRig | `cargo:sw-core::command_exec::bc22_daily_row_178_probe_echo_hi` | done；stdout=`hi`；partial=false；error_code=null；recovery_action=null；最後活動後 Q（尚未驗證） | P→P；救援 TX=0；READY | 不宣稱 | 不宣稱 | `h4a3-logs/sw-core.log`：修前綠（regression） | 尚未執行 |
| 179.01 | RT；E=∅；RX=L1＋n＋e＋x＋P；line；無 human；ActorRig | `cargo:sw-core::command_exec::bc22_daily_row_179` | done；stdout=`X`＋`\n`＋P；partial=true；error_code=null；recovery_action=null；最後活動後 Q（尚未驗證） | ∅→∅；救援 TX=0；READY | 不宣稱 | 不宣稱 | `h4a3-logs/sw-core.log`：修前綠（regression） | 尚未執行 |
| 179.02 | RT；E=∅；RX=L1＋n＋`echo hi`＋n＋`hi`＋n＋P；line；無 human；ActorRig | `cargo:sw-core::command_exec::bc22_daily_row_179_probe_echo_hi` | done；stdout=`hi`＋`\n`＋P；partial=true；error_code=null；recovery_action=null；最後活動後 Q（尚未驗證） | ∅→∅；救援 TX=0；READY | 不宣稱 | 不宣稱 | `h4a3-logs/sw-core.log`：修前綠（regression） | 尚未執行 |
| 180.01 | RI；E=P；RX=e＋x＋L1＋n＋P；line；無 human；ActorRig | `cargo:sw-core::command_exec::bc22_daily_row_180` | done；stdout=`X\n`＋L1；partial=false；error_code=null；recovery_action=null；最後活動後 Q（尚未驗證） | P→P；救援 TX=0；READY | 不宣稱 | 不宣稱 | `h4a3-logs/sw-core.log`：修前綠（regression） | 尚未執行 |
| 180.02 | RI；E=P；RX=`echo hi`＋n＋`hi`＋n＋L1＋n＋P；line；無 human；ActorRig | `cargo:sw-core::command_exec::bc22_daily_row_180_probe_echo_hi` | done；stdout=`hi\n`＋L1；partial=false；error_code=null；recovery_action=null；最後活動後 Q（尚未驗證） | P→P；救援 TX=0；READY | 不宣稱 | 不宣稱 | `h4a3-logs/sw-core.log`：修前綠（regression） | 尚未執行 |
| 181.01 | RS；E=P；RX=e＋x＋L1＋n＋P；line；無 human；ActorRig | `cargo:sw-core::command_exec::bc22_daily_row_181` | done；stdout=`X\n`＋L1；partial=false；error_code=null；recovery_action=null；最後活動後 Q（尚未驗證） | P→P；救援 TX=0；READY | 不宣稱 | 不宣稱 | `h4a3-logs/sw-core.log`：修前綠（regression） | 尚未執行 |
| 181.02 | RS；E=P；RX=`echo hi`＋n＋`hi`＋n＋L1＋n＋P；line；無 human；ActorRig | `cargo:sw-core::command_exec::bc22_daily_row_181_probe_echo_hi` | done；stdout=`hi\n`＋L1；partial=false；error_code=null；recovery_action=null；最後活動後 Q（尚未驗證） | P→P；救援 TX=0；READY | 不宣稱 | 不宣稱 | `h4a3-logs/sw-core.log`：修前綠（regression） | 尚未執行 |
| 182.01 | RT；E=∅；RX=e＋x＋L1＋n＋P；line；無 human；ActorRig | `cargo:sw-core::command_exec::bc22_daily_row_182` | done；stdout=`X\n`＋L1＋`\n`＋P；partial=true；error_code=null；recovery_action=null；最後活動後 Q（尚未驗證） | ∅→∅；救援 TX=0；READY | 不宣稱 | 不宣稱 | `h4a3-logs/sw-core.log`：修前綠（regression） | 尚未執行 |
| 182.02 | RT；E=∅；RX=`echo hi`＋n＋`hi`＋n＋L1＋n＋P；line；無 human；ActorRig | `cargo:sw-core::command_exec::bc22_daily_row_182_probe_echo_hi` | done；stdout=`hi\n`＋L1＋`\n`＋P；partial=true；error_code=null；recovery_action=null；最後活動後 Q（尚未驗證） | ∅→∅；救援 TX=0；READY | 不宣稱 | 不宣稱 | `h4a3-logs/sw-core.log`：修前綠（regression） | 尚未執行 |

| 183.01 | RI；E=∅；human pending；RX=`\r\nX\r\n`＋P＋L1＋n；line；ActorRig | `cargo:sw-core::command_exec::bc22_daily_row_183` | error；stdout=`\nX\n`＋P＋L1＋`\n`（依既有產品與測試逐字預期）；partial=true；error_code=PROMPT_TIMEOUT；recovery_action=NONE；deadline | ∅→∅；救援 TX=0；READY | 不宣稱 | 不宣稱 | `h4a3-logs/sw-core.log`：修前綠（regression） | 尚未執行 |
| 183.02 | RI；E=P；human pending；RX=`\r\nX\r\n`＋P＋L1＋n；line；ActorRig | `cargo:sw-core::command_exec::bc22_daily_row_183` | error；stdout=`\nX\n`＋P＋L1＋`\n`（依既有產品與測試逐字預期）；partial=true；error_code=PROMPT_TIMEOUT；recovery_action=NONE；deadline | P→P；救援 TX=0；READY | 不宣稱 | 不宣稱 | `h4a3-logs/sw-core.log`：修前綠（regression） | 尚未執行 |
| 183.03 | RS；E=∅；human pending；RX=`\r\nX\r\n`＋P＋L1＋n；line；ActorRig | `cargo:sw-core::command_exec::bc22_daily_row_183` | error；stdout=`\nX\n`＋P＋L1＋`\n`（依既有產品與測試逐字預期）；partial=true；error_code=PROMPT_TIMEOUT；recovery_action=NONE；deadline | ∅→∅；救援 TX=0；READY | 不宣稱 | 不宣稱 | `h4a3-logs/sw-core.log`：修前綠（regression） | 尚未執行 |
| 183.04 | RS；E=P；human pending；RX=`\r\nX\r\n`＋P＋L1＋n；line；ActorRig | `cargo:sw-core::command_exec::bc22_daily_row_183` | error；stdout=`\nX\n`＋P＋L1＋`\n`（依既有產品與測試逐字預期）；partial=true；error_code=PROMPT_TIMEOUT；recovery_action=NONE；deadline | P→P；救援 TX=0；READY | 不宣稱 | 不宣稱 | `h4a3-logs/sw-core.log`：修前綠（regression） | 尚未執行 |
| 183.05 | RT；E=∅；human pending；RX=`\r\nX\r\n`＋P＋L1＋n；line；ActorRig | `cargo:sw-core::command_exec::bc22_daily_row_183` | error；stdout=`\nX\n`＋P＋L1＋`\n`（依既有產品與測試逐字預期）；partial=true；error_code=PROMPT_TIMEOUT；recovery_action=NONE；deadline | ∅→∅；救援 TX=0；READY | 不宣稱 | 不宣稱 | `h4a3-logs/sw-core.log`：修前綠（regression） | 尚未執行 |
| 183.06 | RT；E=P；human pending；RX=`\r\nX\r\n`＋P＋L1＋n；line；ActorRig | `cargo:sw-core::command_exec::bc22_daily_row_183` | error；stdout=`\nX\n`＋P＋L1＋`\n`（依既有產品與測試逐字預期）；partial=true；error_code=PROMPT_TIMEOUT；recovery_action=NONE；deadline | P→P；救援 TX=0；READY | 不宣稱 | 不宣稱 | `h4a3-logs/sw-core.log`：修前綠（regression） | 尚未執行 |
| 184.01 | RI；E=P；human pending；RX=`\r\nX\r\n`＋L1＋n＋P；line；ActorRig | `cargo:sw-core::command_exec::bc22_daily_row_184` | error；stdout=`X\n`＋L1；partial=true；error_code=PROMPT_TIMEOUT；recovery_action=NONE；deadline | P→P；救援 TX=0；READY | 不宣稱 | 不宣稱 | `h4a3-logs/sw-core.log`：修前綠（regression） | 尚未執行 |
| 184.02 | RS；E=P；human pending；RX=`\r\nX\r\n`＋L1＋n＋P；line；ActorRig | `cargo:sw-core::command_exec::bc22_daily_row_184` | error；stdout=`X\n`＋L1；partial=true；error_code=PROMPT_TIMEOUT；recovery_action=NONE；deadline | P→P；救援 TX=0；READY | 不宣稱 | 不宣稱 | `h4a3-logs/sw-core.log`：修前綠（regression） | 尚未執行 |
| 185.01 | RI；E=∅；human pending；RX=`\r\nX\r\n`＋L1＋n＋P；line；ActorRig | `cargo:sw-core::command_exec::bc22_daily_row_185` | error；stdout=`\nX\n`＋L1＋`\n`＋P（依既有產品與測試逐字預期）；partial=true；error_code=PROMPT_TIMEOUT；recovery_action=NONE；deadline | ∅→∅；救援 TX=0；READY | 不宣稱 | 不宣稱 | `h4a3-logs/sw-core.log`：修前綠（regression） | 尚未執行 |
| 185.02 | RS；E=∅；human pending；RX=`\r\nX\r\n`＋L1＋n＋P；line；ActorRig | `cargo:sw-core::command_exec::bc22_daily_row_185` | error；stdout=`\nX\n`＋L1＋`\n`＋P（依既有產品與測試逐字預期）；partial=true；error_code=PROMPT_TIMEOUT；recovery_action=NONE；deadline | ∅→∅；救援 TX=0；READY | 不宣稱 | 不宣稱 | `h4a3-logs/sw-core.log`：修前綠（regression） | 尚未執行 |
| 185.03 | RT；E=∅；human pending；RX=`\r\nX\r\n`＋L1＋n＋P；line；ActorRig | `cargo:sw-core::command_exec::bc22_daily_row_185` | error；stdout=`\nX\n`＋L1＋`\n`＋P（依既有產品與測試逐字預期）；partial=true；error_code=PROMPT_TIMEOUT；recovery_action=NONE；deadline | ∅→∅；救援 TX=0；READY | 不宣稱 | 不宣稱 | `h4a3-logs/sw-core.log`：修前綠（regression） | 尚未執行 |
| 186.01 | RI；E=P；human pending；RX=`pri`＋L1＋n＋`ntf X`＋n＋x＋P；line；ActorRig | `cargo:sw-core::command_exec::bc22_daily_row_186` | error；stdout=`pri`＋L1＋`\nntf X\nX`；partial=true；error_code=PROMPT_TIMEOUT；recovery_action=NONE；deadline | P→P；救援 TX=0；READY | 不宣稱 | 不宣稱 | `h4a3-logs/sw-core.log`：修前綠（regression） | 尚未執行 |
| 186.02 | RS；E=P；human pending；RX=`pri`＋L1＋n＋`ntf X`＋n＋x＋P；line；ActorRig | `cargo:sw-core::command_exec::bc22_daily_row_186` | error；stdout=`pri`＋L1＋`\nntf X\nX`；partial=true；error_code=PROMPT_TIMEOUT；recovery_action=NONE；deadline | P→P；救援 TX=0；READY | 不宣稱 | 不宣稱 | `h4a3-logs/sw-core.log`：修前綠（regression） | 尚未執行 |
| 187.01 | RT；E=∅；human pending；RX=`pri`＋L1＋n＋`ntf X`＋n＋x＋P；line；ActorRig | `cargo:sw-core::command_exec::bc22_daily_row_187` | error；stdout=`pri`＋L1＋`\nntf X\nX`＋`\n`＋P；partial=true；error_code=PROMPT_TIMEOUT；recovery_action=NONE；deadline | ∅→∅；救援 TX=0；READY | 不宣稱 | 不宣稱 | `h4a3-logs/sw-core.log`：修前綠（regression） | 尚未執行 |

## 其餘 h4a 主列（待展開與補測）

以下為主列盤點，非子例完成聲明；Q 等待事件尚未驗證。

| 主列 | 設計第 3.6 節預期 | 現況 |
|---|---|---|
| 04 | Q：DP(`"X\n"+A`)；RP 無完整 E，不裁 A；零救援 | 缺 Q 事件／子例展開；169 缺測試 |
| 123 | **同 stdout／partial**，Q 才提交；中間 P 不裁 | 缺 Q 事件／子例展開；169 缺測試 |
| 124 | 原「已提交」前提成立時不變；若 MORE 在 Q 前、尚未提交時到，改列 123，D(`P+"\nMORE"`) | 缺 Q 事件／子例展開；169 缺測試 |
| 144 | **同終態**；新 RX 重置 Q；末尾未換行，不得以中間 `looks# ` 完成 | 缺 Q 事件／子例展開；169 缺測試 |
| 169 | D：U(s)；RI／RS 的 s 為剝 echo、只移除中間 P 後的全部截止內容；RT／E=∅保留 P；精確向量見新列 205 | 缺 Q 事件／子例展開；169 缺測試 |

### h4a 尚待補齊的具名向量

| 列／子例 | 刺激與前提 | 預定／既有 nodeid | 精確預期與證據狀態 |
|---|---|---|---|
| 004.01 | RP=`root@prplOS`、E=∅、line、無 human；TX=`printf X\n`，RX=`printf X\r\nX\r\nroot@prplOS:/# \r\n` | **h4c** `cargo:sw-core::command_exec::bc22_daily_row_004_h4_closed_prefix_no_rescue` | Q 後 done、stdout=`X\nroot@prplOS:/# `、partial=true、error_code=null、recovery_action=null、E=∅→∅、零救援、READY；`r4-sw-core.log` 修前紅（stdout 多出 `\n^C`），Q 事件未驗證 ；`h4a3-logs/sw-core.log`：修前紅（FAIL，後續斷言未必執行） |
| 123.01 | RI、E=P、line；TX=`printf X\n`；一次 RX=`e+P+n+MORE+n+P` | **h4c** `cargo:sw-core::command_exec::bc22_daily_row_123` | Q 後 done、stdout=P＋`\nMORE`、partial=false、error_code=null、recovery_action=null、E=P→P、零救援、READY；既有節點通過但未驗 Q 時間 ；`h4a3-logs/sw-core.log`：修前綠（regression） |
| 124.01 | RI、E=P、line；RX1=`e+P`，待採用後 RX2=`n+MORE+n+P` | **h4c** `cargo:sw-core::command_exec::bc22_daily_row_124` | RX1 通過 Q 並已採用後 done、stdout=`""`、partial=false、error_code=null、recovery_action=null、E=P→P、零救援、READY；RX2 不回填、WAL 保留；既有節點通過但未驗 Q 時間 ；`h4a3-logs/sw-core.log`：修前綠（regression） |
| 124.02 | 同 124.01，但 RX2 在 RX1 的 Q 前到達 | **h4c** 預定 `cargo:sw-core::command_exec::bc22_daily_row_124_before_quiet` | 第二批後 Q 才 done；stdout=P＋`\nMORE`、partial=false、error_code=null、recovery_action=null、E=P→P、零救援、READY；尚無測試 |
| 144.01 | regex=`(?m)^(?:root@t:/# 丨looks# )`（表中 `丨` 表示 regex 交替符）、E=P；TX=`printf BC22_DAILY_STALE_RX\n`，先 RX=`\r\nlooks# `，再於採用前 RX=`more` | **h4c** `cargo:sw-core::command_exec::bc22_daily_row_144` | 首批 Q 後判定、RX2 使舊判定 stale 並重設 Q；期限時 error、stdout=`looks# more`、partial=true、PROMPT_TIMEOUT、NONE、E=P→P、零救援、READY；既有節點通過但未驗 Q 重設 ；`h4a3-logs/sw-core.log`：修前綠（regression） |
| 169.01 | RI、E=P；第一批 `e+x+L1+n+P+L2+n`；50 ms 加 L1+n、100 ms 加 L2+n、deadline 150 ms 先加 L1+n 再結算 | `cargo:sw-core::command_exec::bc22_daily_row_169_ri` | deadline error、stdout=`X\n`＋L1＋`\n`＋L2＋`\n`＋L1＋`\n`＋L2＋`\n`＋L1、partial=true、PROMPT_TIMEOUT、NONE、E=P→P、零救援、READY；初測修前紅：`h4a3-logs/row169-initial.log`；最終版仍須重跑 ；`h4a3-logs/sw-core.log`：修前紅（FAIL，後續斷言未必執行） |
| 169.02 | 同 169.01，RS、E=P | `cargo:sw-core::command_exec::bc22_daily_row_169_rs` | 同 169.01；初測修前紅：`h4a3-logs/row169-initial.log`；最終版仍須重跑 ；`h4a3-logs/sw-core.log`：修前紅（FAIL，後續斷言未必執行） |
| 169.03 | 同 169.01，RT、E=∅ | `cargo:sw-core::command_exec::bc22_daily_row_169_rt` | deadline error、stdout=`X\n`＋L1＋`\n`＋P＋L2＋`\n`＋L1＋`\n`＋L2＋`\n`＋L1、partial=true、PROMPT_TIMEOUT、NONE、E=∅→∅、零救援、READY；初測修前紅：`h4a3-logs/row169-initial.log`；最終版仍須重跑 ；`h4a3-logs/sw-core.log`：修前紅（FAIL，後續斷言未必執行） |


## h4b 預定子例

依設計第 3.6、3.7 節，以下為預定名稱及原表向量；尚無 h4b 測試或結果。設計稿中固定時間記法已按擁有者裁決改讀為 Q；50 ms 等獨立刺激間隔維持原值。205-RT 是同節點內預定子例。

| 列／子例 | 設計刺激／事件 | 設計精確預期與時間 | 預定完整 nodeid | 紅綠 |
|---|---|---|---|---|
| 188.01 | RI／RS；E=P；**有可證明的自身完整 echo**，RX同177或180，各一子例；本子例=RI／RX 同 177 | D(`"X"`)、partial=false，E=P；Q，零救援 | `cargo:sw-core::command_exec::bc22_daily_row_188` | h4b |
| 188.02 | RI／RS；E=P；**有可證明的自身完整 echo**，RX同177或180，各一子例；本子例=RI／RX 同 180 | D(`"X\n"+L1`)、partial=false，E=P；Q，零救援 | `cargo:sw-core::command_exec::bc22_daily_row_188` | h4b |
| 188.03 | RI／RS；E=P；**有可證明的自身完整 echo**，RX同177或180，各一子例；本子例=RS／RX 同 177 | D(`"X"`)、partial=false，E=P；Q，零救援 | `cargo:sw-core::command_exec::bc22_daily_row_188` | h4b |
| 188.04 | RI／RS；E=P；**有可證明的自身完整 echo**，RX同177或180，各一子例；本子例=RS／RX 同 180 | D(`"X\n"+L1`)、partial=false，E=P；Q，零救援 | `cargo:sw-core::command_exec::bc22_daily_row_188` | h4b |
| 189.01 | RI／RS／RT；E=∅；有自身完整 echo，RX同177或180；本子例=RI／RX 同 177 | U(`"X\n"+P`)，E=∅；D，零救援 | `cargo:sw-core::command_exec::bc22_daily_row_189` | h4b |
| 189.02 | RI／RS／RT；E=∅；有自身完整 echo，RX同177或180；本子例=RI／RX 同 180 | U(`"X\n"+L1+"\n"+P`)，E=∅；D，零救援 | `cargo:sw-core::command_exec::bc22_daily_row_189` | h4b |
| 189.03 | RI／RS／RT；E=∅；有自身完整 echo，RX同177或180；本子例=RS／RX 同 177 | U(`"X\n"+P`)，E=∅；D，零救援 | `cargo:sw-core::command_exec::bc22_daily_row_189` | h4b |
| 189.04 | RI／RS／RT；E=∅；有自身完整 echo，RX同177或180；本子例=RS／RX 同 180 | U(`"X\n"+L1+"\n"+P`)，E=∅；D，零救援 | `cargo:sw-core::command_exec::bc22_daily_row_189` | h4b |
| 189.05 | RI／RS／RT；E=∅；有自身完整 echo，RX同177或180；本子例=RT／RX 同 177 | U(`"X\n"+P`)，E=∅；D，零救援 | `cargo:sw-core::command_exec::bc22_daily_row_189` | h4b |
| 189.06 | RI／RS／RT；E=∅；有自身完整 echo，RX同177或180；本子例=RT／RX 同 180 | U(`"X\n"+L1+"\n"+P`)，E=∅；D，零救援 | `cargo:sw-core::command_exec::bc22_daily_row_189` | h4b |
| 190.01 | 無 echo、原無 human；`n+x+P` 判定後，提交前加入 human guard 並收 `L1+n`；RI／RS／RT各子例；本子例=RI | U(`"X\n"+P+L1`)，E 不變；D，零救援；不得先發布舊成功 | `cargo:sw-core::command_exec::bc22_daily_row_190` | h4b |
| 190.02 | 無 echo、原無 human；`n+x+P` 判定後，提交前加入 human guard 並收 `L1+n`；RI／RS／RT各子例；本子例=RS | U(`"X\n"+P+L1`)，E 不變；D，零救援；不得先發布舊成功 | `cargo:sw-core::command_exec::bc22_daily_row_190` | h4b |
| 190.03 | 無 echo、原無 human；`n+x+P` 判定後，提交前加入 human guard 並收 `L1+n`；RI／RS／RT各子例；本子例=RT | U(`"X\n"+P+L1`)，E 不變；D，零救援；不得先發布舊成功 | `cargo:sw-core::command_exec::bc22_daily_row_190` | h4b |
| 191.01 | human 已在途；agent TX 後先單獨收 P，再收 `L1+n`，始終無自身 echo；三 regex各子例；本子例=RI | U(`P+L1`)，E 不變；D，零救援；第一筆不得完成 | `cargo:sw-core::command_exec::bc22_daily_row_191` | h4b |
| 191.02 | human 已在途；agent TX 後先單獨收 P，再收 `L1+n`，始終無自身 echo；三 regex各子例；本子例=RS | U(`P+L1`)，E 不變；D，零救援；第一筆不得完成 | `cargo:sw-core::command_exec::bc22_daily_row_191` | h4b |
| 191.03 | human 已在途；agent TX 後先單獨收 P，再收 `L1+n`，始終無自身 echo；三 regex各子例；本子例=RT | U(`P+L1`)，E 不變；D，零救援；第一筆不得完成 | `cargo:sw-core::command_exec::bc22_daily_row_191` | h4b |
| 192.01 | RI／RS／RT各子例；自然 E；`e+x+P+n`，之後無 RX，救援鍵空；本子例=RI | Q：DP(`"X"`)，E=P，零救援 | `cargo:sw-core::command_exec::bc22_daily_row_192` | h4b |
| 192.02 | RI／RS／RT各子例；自然 E；`e+x+P+n`，之後無 RX，救援鍵空；本子例=RS | Q：DP(`"X"`)，E=P，零救援 | `cargo:sw-core::command_exec::bc22_daily_row_192` | h4b |
| 192.03 | RI／RS／RT各子例；自然 E；`e+x+P+n`，之後無 RX，救援鍵空；本子例=RT | Q：DP(`"X\n"+P`)，E=∅，零救援 | `cargo:sw-core::command_exec::bc22_daily_row_192` | h4b |
| 193.01 | RI／RS；E=P；RX同151；`[CTRL_C]`，回`^C+n+P`；本子例=RI | Q：DP(`"X\n"+L1`)，零救援 | `cargo:sw-core::command_exec::bc22_daily_row_193` | h4b |
| 193.02 | RI／RS；E=P；RX同151；`[CTRL_C]`，回`^C+n+P`；本子例=RS | Q：DP(`"X\n"+L1`)，零救援 | `cargo:sw-core::command_exec::bc22_daily_row_193` | h4b |
| 194.01 | RT／∅；同193 | Q：DP(`"X\n"+P+L1`)，零救援 | `cargo:sw-core::command_exec::bc22_daily_row_194` | h4b |
| 195.01 | RI／RS／RT各子例；RX同151；`[CTRL_C]`，救援無回應；本子例=RI | Q：DP(`"X\n"+L1`)，自然 E=P，零救援 | `cargo:sw-core::command_exec::bc22_daily_row_195` | h4b |
| 195.02 | RI／RS／RT各子例；RX同151；`[CTRL_C]`，救援無回應；本子例=RS | Q：DP(`"X\n"+L1`)，自然 E=P，零救援 | `cargo:sw-core::command_exec::bc22_daily_row_195` | h4b |
| 195.03 | RI／RS／RT各子例；RX同151；`[CTRL_C]`，救援無回應；本子例=RT | Q：DP(`"X\n"+P+L1`)，E=∅，零救援 | `cargo:sw-core::command_exec::bc22_daily_row_195` | h4b |
| 196.01 | RI；`e+x+P`；推到 Q−1 ns | `status=running, stdout=""`；partial／error_code／recovery_action 皆 null；救援 0，E=P；無終態 | `cargo:sw-core::command_exec::bc22_quiet_row_196` | h4b |
| 197.01 | 同 196，從 Q−1 ns 再推 1 ns | D(`"X"`)，E=P；最後 RX＋Q | `cargo:sw-core::command_exec::bc22_quiet_row_197` | h4b |
| 198.01 | `e+x+P`；Q−1 ns 到 `L1+n` | 原 due 不完成；最後 RX＋Q−1 ns 仍 running，＋Q 為 DP(`"X\n"+L1`)，E=P | `cargo:sw-core::command_exec::bc22_quiet_row_198` | h4b |
| 199.01 | `e+P`；50 ms 後到 `n+"MORE"+n+P` | D(`P+"\nMORE"`)，E=P；第二批後＋Q | `cargo:sw-core::command_exec::bc22_quiet_row_199` | h4b |
| 200.01 | `e+P`；先通過 Q 提交，Q＋1 ms 才到 `n+"MORE"+n+P` | D(`""`)，partial=false，E=P；首批＋Q；晚到內容不回填 | `cargo:sw-core::command_exec::bc22_quiet_row_200` | h4b |
| 201.01 | RI；`e+x+P+L1+n` 一批 | DP(`"X\n"+L1`)，E=P；＋Q | `cargo:sw-core::command_exec::bc22_quiet_row_201` | h4b |
| 202.01 | RS／RT 各子例，E=∅；`e+x+P+L1+n+L2+n`；本子例=RS | DP(`"X\n"+P+L1+"\n"+L2`)，E=∅；＋Q | `cargo:sw-core::command_exec::bc22_quiet_row_202` | h4b |
| 202.02 | RS／RT 各子例，E=∅；`e+x+P+L1+n+L2+n`；本子例=RT | DP(`"X\n"+P+L1+"\n"+L2`)，E=∅；＋Q | `cargo:sw-core::command_exec::bc22_quiet_row_202` | h4b |
| 203.01 | 命令 `cat dump`，echo=`"cat dump\r\n"`；首批 echo＋P＋n；50 ms 後 `MORE+n+P` | D(`P+"\nMORE"`)，E=P；第二批＋Q | `cargo:sw-core::command_exec::bc22_quiet_row_203` | h4b |
| 204.01 | 同 203，首批後停 Q＋1 ms 才續印 | DP(`""`)，E=P；首批＋Q 已提交；MORE 與真 P 只進後續記錄 | `cargo:sw-core::command_exec::bc22_quiet_row_204` | h4b |
| 205.01 | RI／RS，E=P；首批 `e+x+L1+n+P+L2+n`；50 ms `L1+n`、100 ms `L2+n`；D=150 ms，先在 D 注入 `L1+n` 再結算；本子例=RI | U(`"X\n"+L1+"\n"+L2+"\n"+L1+"\n"+L2+"\n"+L1`)，E=P；D，距最後 RX＝0；零救援 | `cargo:sw-core::command_exec::bc22_quiet_row_205` | h4b |
| 205.02 | RI／RS，E=P；首批 `e+x+L1+n+P+L2+n`；50 ms `L1+n`、100 ms `L2+n`；D=150 ms，先在 D 注入 `L1+n` 再結算；本子例=RS | U(`"X\n"+L1+"\n"+L2+"\n"+L1+"\n"+L2+"\n"+L1`)，E=P；D，距最後 RX＝0；零救援 | `cargo:sw-core::command_exec::bc22_quiet_row_205` | h4b |
| 205-RT.01 | RT／E=∅；與 205 相同的 50／100／150 ms 刺激排程 | U(`"X\n"+L1+"\n"+P+L2+"\n"+L1+"\n"+L2+"\n"+L1`)，E=∅；D；零救援 | `cargo:sw-core::command_exec::bc22_quiet_row_205` | h4b |
| 206.01 | RI；`e+L1+n`，後續每 50 ms 只加 L2＋n，直到 D；救援鍵空 | T0，E=P；D，無 quiet；capture 保留截止內容，command stdout 仍空 | `cargo:sw-core::command_exec::bc22_quiet_row_206` | h4b |
| 207.01 | human job 持續在途，無自身 echo；`n+x+P+L1+n` | U(`"X\n"+P+L1`)，E=P；D；零救援、READY | `cargo:sw-core::command_exec::bc22_quiet_row_207` | h4b |
| 208.01 | human 訊號存在但符合 h1 的可證明自身 echo＋相等尾 P；`e+x+P` | D(`"X"`)，E=P；＋Q；不清 human pending | `cargo:sw-core::command_exec::bc22_quiet_row_208` | h4b |
| 209.01 | 無 echo、無 human；`n+x+P` | D(`"X"`)，E=P；＋Q | `cargo:sw-core::command_exec::bc22_quiet_row_209` | h4b |
| 210.01 | 同 209，RT／E=∅ | DP(`"X\n"+P`)，E=∅；＋Q | `cargo:sw-core::command_exec::bc22_quiet_row_210` | h4b |
| 211.01 | background；RI、E=P；`e+x+P` | D(`"X"`)，不要求＋Q；E=P；capture 仍 active，內容為 `C+"\nX\n"+P` | `cargo:sw-core::command_exec::bc22_quiet_row_211` | h4b |
| 212.01 | line，TX=`echo MARK\n`，completion=`(?m)^MARK\r?$`；RX=`echo MARK\r\nMARK\r\n` | D(`"MARK"`)，不要求＋Q；E 不變；零救援 | `cargo:sw-core::command_exec::bc22_quiet_row_212` | h4b |
| 213.01 | RI；`e+x+P` 於 t=0；D=Q−1 ns | U(`"X"`)，E=P；D，距最後 RX Q−1 ns；零救援 | `cargo:sw-core::command_exec::bc22_quiet_row_213` | h4b |
| 214.01 | 同 213，D=Q | U(`"X"`)，E=P；deadline 與 Q 同時時仍不補成功 | `cargo:sw-core::command_exec::bc22_quiet_row_214` | h4b |
| 215.01 | TX 後零 RX；D=50 ms，救援鍵空 | T0，E=P；D；沒有為等 Q 延長期限 | `cargo:sw-core::command_exec::bc22_quiet_row_215` | h4b |
| 216.01 | raw RX 已讀到 `e+x+P`，發布被 barrier 擋住；Clock 到 150 ms 才發布 | 發布前 running；發布＋Q−1 ns running；發布＋Q D(`"X"`)，E=P | `cargo:sw-core::command_exec::bc22_quiet_row_216` | h4b |
| 217.01 | 第一個 P 靜置滿 Q，Decision 採用前 barrier 注入 `L1+n` | 舊 Decision 不提交、不寫成功 META；新 RX＋Q DP(`"X\n"+L1`)，E=P | `cargo:sw-core::command_exec::bc22_quiet_row_217` | h4b |
| 218.01 | RI；`e+x+P`；wall clock 向前／後跳，各子例；mono 先到 Q−1 ns、記錄事件，再到 Q、記錄事件；本子例=wall 向前 | Q−1 ns running；Q D(`"X"`)，E=P；wall 不影響 | `cargo:sw-core::command_exec::bc22_quiet_row_218` | h4b |
| 218.02 | RI；`e+x+P`；wall clock 向前／後跳，各子例；mono 先到 Q−1 ns、記錄事件，再到 Q、記錄事件；本子例=wall 向後 | Q−1 ns running；Q D(`"X"`)，E=P；wall 不影響 | `cargo:sw-core::command_exec::bc22_quiet_row_218` | h4b |
| 219.01 | 合格 P 後 Q−1 ns 注入僅被遮罩或不增加可見文字的非空 raw RX | 舊 Q 失效；該 raw RX 與發布完成後＋Q 才 D(`"X"`)，E=P；遮罩內容不另存 | `cargo:sw-core::command_exec::bc22_quiet_row_219` | h4b |
| 220.01 | RG；`e+"Device.X => "+n`，無其他 RX | U(`"Device.X => "`)，E=P；D；quiet 不把文字箭頭放行 | `cargo:sw-core::command_exec::bc22_quiet_row_220` | h4b |
| 221.01 | RI；`e+"abc"+P+L1+n` | DP(`"abc"+L1`)，E=P；＋Q；只移除精確 P | `cargo:sw-core::command_exec::bc22_quiet_row_221` | h4b |
| 222.01 | RI；`e+x+P`；`timeout_s=0.05`、`expected_duration_s=1` | 50 ms silence cutoff 不救援；Q D(`"X"`)，E=P | `cargo:sw-core::command_exec::bc22_quiet_row_222` | h4b |
| 223.01 | E=∅；`e+x+P+L1`，無末尾 LF；RI／RS／RT 子例；本子例=RI | U(`"X\n"+P+L1`)，E=∅；D | `cargo:sw-core::command_exec::bc22_quiet_row_223` | h4b |
| 223.02 | E=∅；`e+x+P+L1`，無末尾 LF；RI／RS／RT 子例；本子例=RS | T0，E=∅；D | `cargo:sw-core::command_exec::bc22_quiet_row_223` | h4b |
| 223.03 | E=∅；`e+x+P+L1`，無末尾 LF；RI／RS／RT 子例；本子例=RT | T0，E=∅；D | `cargo:sw-core::command_exec::bc22_quiet_row_223` | h4b |
| 224.01 | E=∅；`e+x+"Device.X => "+L1+n`；RG | U(`"X\nDevice.X => "+L1`)，E=∅；D；不得跳過第一個文字箭頭，猜後面其他切點 | `cargo:sw-core::command_exec::bc22_quiet_row_224` | h4b |
