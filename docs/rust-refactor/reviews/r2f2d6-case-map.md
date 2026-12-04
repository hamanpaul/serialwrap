# r2f2d6 h4a 情況表對照（施工中）

**未完成：本表目前只逐項整理列 151～168、170～187 及原始刺激，並列出 h4b 預定主節點。不得作為 78 主列、全部子例、Q 資格或最終驗收已完成的證據。** 列 004、123、124、144、169、188～195 與 196～224 的子例仍待展開；修前紀錄須在最終測試版本重跑。

符號：`P="root@t:/# "`；`L1="[   12.3] eth0: link up"`；`L2="[   12.4] eth1: link down"`；`RI=(?m)^root@t:.*# `；`RS=.*[$#] $`；`RT=(?m)[>#]\s*$`。`e="printf X\r\n"`；`x="X\r\n"`；`n="\r\n"`。各列模式為 line、無 human、無 trim；命令 TX／echo 分別為 `printf X\n`／`printf X\r\n`，原始刺激為 `echo hi\n`／`echo hi\r\n`。本表的終態是設計預期；目前測試尚無 Q 時間資格斷言。

既有修前紀錄 `target/r2f2/h4a-logs/r3-sw-core.log` 於 HEAD `92e3346b` 執行，相關產品及測試檔的 SHA-256 在該 log 開頭；以下紅燈都是節點實測 FAIL，而非所有斷言皆已執行。綠燈尚無：h4c 尚未實作。META 與 capture 由 helper 明確標示不宣稱；RX／WAL／mirror 未宣稱。所有主向量終態設計皆為 `done`、`partial=true`、`error_code=null`、`recovery_action=null`，救援 TX 零、session READY；完成事件應在最後 RX／發布後 Q，目前尚未驗證。

| 列／子例 | 刺激、regex、E、行首來源、human、模式與 fixture | 完整 nodeid | command.get status／stdout／partial／error_code／recovery_action | E 前→後／救援 TX／session | META | RX／WAL／mirror | 修前紅燈 log | 修後綠燈 log |
|---|---|---|---|---|---|---|---|---|
| 151.01 | RI；E=P；echo＋`X\r\n`＋P＋L1＋`\r\n`；TX 邊界；line；無 human；ActorRig | `cargo:sw-core::command_exec::bc22_daily_row_151` | done；stdout=`X\n`＋L1；partial=true；error_code=null；recovery_action=null；完成時刻：最後活動後 Q（尚未驗證） | P→P；救援 TX=0；READY | 不宣稱（h4c 定義） | 不宣稱 | `r3-sw-core.log`：FAIL；首個失敗為 status，後續斷言未取得結果 | 尚未執行 |
| 151.02 原始刺激 | RI；E=P；`echo hi\r\nhi\r\n`＋P＋L1＋`\r\n`；TX 邊界；line；無 human；ActorRig | `cargo:sw-core::command_exec::bc22_daily_row_151_original_echo_hi_kernel_log` | done；stdout=`hi\nL1`；partial=true；error_code=null；recovery_action=null；完成時刻：最後活動後 Q（尚未驗證） | P→P；救援 TX=0；READY | 不宣稱（h4c 定義） | 不宣稱 | `r3-sw-core.log`：FAIL；首個失敗為 status，後續斷言未取得結果 | 尚未執行 |
| 152.01 | RI；E=∅；echo＋`X\r\n`＋P＋L1＋`\r\n`；TX 邊界；line；無 human；ActorRig | `cargo:sw-core::command_exec::bc22_daily_row_152` | done；stdout=`X\n`＋P＋L1；partial=true；error_code=null；recovery_action=null；完成時刻：最後活動後 Q（尚未驗證） | ∅→∅；救援 TX=0；READY | 不宣稱（h4c 定義） | 不宣稱 | `r3-sw-core.log`：FAIL；首個失敗為 status，後續斷言未取得結果 | 尚未執行 |
| 152.02 原始刺激 | RI；E=∅；`echo hi\r\nhi\r\n`＋P＋L1＋`\r\n`；TX 邊界；line；無 human；ActorRig | `cargo:sw-core::command_exec::bc22_daily_row_152_original_echo_hi_kernel_log` | done；stdout=`hi\nP＋L1`；partial=true；error_code=null；recovery_action=null；完成時刻：最後活動後 Q（尚未驗證） | ∅→∅；救援 TX=0；READY | 不宣稱（h4c 定義） | 不宣稱 | `r3-sw-core.log`：FAIL；首個失敗為 status，後續斷言未取得結果 | 尚未執行 |
| 153.01 | RS；E=P；echo＋`X\r\n`＋P＋L1＋`\r\n`；TX 邊界；line；無 human；ActorRig | `cargo:sw-core::command_exec::bc22_daily_row_153` | done；stdout=`X\n`＋L1；partial=true；error_code=null；recovery_action=null；完成時刻：最後活動後 Q（尚未驗證） | P→P；救援 TX=0；READY | 不宣稱（h4c 定義） | 不宣稱 | `r3-sw-core.log`：FAIL；首個失敗為 status，後續斷言未取得結果 | 尚未執行 |
| 153.02 原始刺激 | RS；E=P；`echo hi\r\nhi\r\n`＋P＋L1＋`\r\n`；TX 邊界；line；無 human；ActorRig | `cargo:sw-core::command_exec::bc22_daily_row_153_original_echo_hi_kernel_log` | done；stdout=`hi\nL1`；partial=true；error_code=null；recovery_action=null；完成時刻：最後活動後 Q（尚未驗證） | P→P；救援 TX=0；READY | 不宣稱（h4c 定義） | 不宣稱 | `r3-sw-core.log`：FAIL；首個失敗為 status，後續斷言未取得結果 | 尚未執行 |
| 154.01 | RS；E=∅；echo＋`X\r\n`＋P＋L1＋`\r\n`；TX 邊界；line；無 human；ActorRig | `cargo:sw-core::command_exec::bc22_daily_row_154` | done；stdout=`X\n`＋P＋L1；partial=true；error_code=null；recovery_action=null；完成時刻：最後活動後 Q（尚未驗證） | ∅→∅；救援 TX=0；READY | 不宣稱（h4c 定義） | 不宣稱 | `r3-sw-core.log`：FAIL；首個失敗為 status，後續斷言未取得結果 | 尚未執行 |
| 154.02 原始刺激 | RS；E=∅；`echo hi\r\nhi\r\n`＋P＋L1＋`\r\n`；TX 邊界；line；無 human；ActorRig | `cargo:sw-core::command_exec::bc22_daily_row_154_original_echo_hi_kernel_log` | done；stdout=`hi\nP＋L1`；partial=true；error_code=null；recovery_action=null；完成時刻：最後活動後 Q（尚未驗證） | ∅→∅；救援 TX=0；READY | 不宣稱（h4c 定義） | 不宣稱 | `r3-sw-core.log`：FAIL；首個失敗為 status，後續斷言未取得結果 | 尚未執行 |
| 155.01 | RT；E=P（人工注入）；echo＋`X\r\n`＋P＋L1＋`\r\n`；TX 邊界；line；無 human；ActorRig | `cargo:sw-core::command_exec::bc22_daily_row_155` | done；stdout=`X\n`＋L1；partial=true；error_code=null；recovery_action=null；完成時刻：最後活動後 Q（尚未驗證） | P（人工注入）→P（人工注入）；救援 TX=0；READY | 不宣稱（h4c 定義） | 不宣稱 | `r3-sw-core.log`：FAIL；首個失敗為 status，後續斷言未取得結果 | 尚未執行 |
| 156.01 | RT；E=∅；echo＋`X\r\n`＋P＋L1＋`\r\n`；TX 邊界；line；無 human；ActorRig | `cargo:sw-core::command_exec::bc22_daily_row_156` | done；stdout=`X\n`＋P＋L1；partial=true；error_code=null；recovery_action=null；完成時刻：最後活動後 Q（尚未驗證） | ∅→∅；救援 TX=0；READY | 不宣稱（h4c 定義） | 不宣稱 | `r3-sw-core.log`：FAIL；首個失敗為 status，後續斷言未取得結果 | 尚未執行 |
| 156.02 原始刺激 | RT；E=∅；`echo hi\r\nhi\r\n`＋P＋L1＋`\r\n`；TX 邊界；line；無 human；ActorRig | `cargo:sw-core::command_exec::bc22_daily_row_156_original_echo_hi_kernel_log` | done；stdout=`hi\nP＋L1`；partial=true；error_code=null；recovery_action=null；完成時刻：最後活動後 Q（尚未驗證） | ∅→∅；救援 TX=0；READY | 不宣稱（h4c 定義） | 不宣稱 | `r3-sw-core.log`：FAIL；首個失敗為 status，後續斷言未取得結果 | 尚未執行 |
| 157.01 | RI；E=P；echo＋`X\r\n`＋P＋L1＋`\r\n`＋L2＋`\r\n`；TX 邊界；line；無 human；ActorRig | `cargo:sw-core::command_exec::bc22_daily_row_157` | done；stdout=`X\nL1＋\n＋L2`；partial=true；error_code=null；recovery_action=null；完成時刻：最後活動後 Q（尚未驗證） | P→P；救援 TX=0；READY | 不宣稱（h4c 定義） | 不宣稱 | `r3-sw-core.log`：FAIL；首個失敗為 status，後續斷言未取得結果 | 尚未執行 |
| 158.01 | RI；E=∅；echo＋`X\r\n`＋P＋L1＋`\r\n`＋L2＋`\r\n`；TX 邊界；line；無 human；ActorRig | `cargo:sw-core::command_exec::bc22_daily_row_158` | done；stdout=`X\nP＋L1＋\n＋L2`；partial=true；error_code=null；recovery_action=null；完成時刻：最後活動後 Q（尚未驗證） | ∅→∅；救援 TX=0；READY | 不宣稱（h4c 定義） | 不宣稱 | `r3-sw-core.log`：FAIL；首個失敗為 status，後續斷言未取得結果 | 尚未執行 |
| 159.01 | RS；E=P；echo＋`X\r\n`＋P＋L1＋`\r\n`＋L2＋`\r\n`；TX 邊界；line；無 human；ActorRig | `cargo:sw-core::command_exec::bc22_daily_row_159` | done；stdout=`X\nL1＋\n＋L2`；partial=true；error_code=null；recovery_action=null；完成時刻：最後活動後 Q（尚未驗證） | P→P；救援 TX=0；READY | 不宣稱（h4c 定義） | 不宣稱 | `r3-sw-core.log`：FAIL；首個失敗為 status，後續斷言未取得結果 | 尚未執行 |
| 160.01 | RS；E=∅；echo＋`X\r\n`＋P＋L1＋`\r\n`＋L2＋`\r\n`；TX 邊界；line；無 human；ActorRig | `cargo:sw-core::command_exec::bc22_daily_row_160` | done；stdout=`X\nP＋L1＋\n＋L2`；partial=true；error_code=null；recovery_action=null；完成時刻：最後活動後 Q（尚未驗證） | ∅→∅；救援 TX=0；READY | 不宣稱（h4c 定義） | 不宣稱 | `r3-sw-core.log`：FAIL；首個失敗為 status，後續斷言未取得結果 | 尚未執行 |
| 161.01 | RT；E=P（人工注入）；echo＋`X\r\n`＋P＋L1＋`\r\n`＋L2＋`\r\n`；TX 邊界；line；無 human；ActorRig | `cargo:sw-core::command_exec::bc22_daily_row_161` | done；stdout=`X\nL1＋\n＋L2`；partial=true；error_code=null；recovery_action=null；完成時刻：最後活動後 Q（尚未驗證） | P（人工注入）→P（人工注入）；救援 TX=0；READY | 不宣稱（h4c 定義） | 不宣稱 | `r3-sw-core.log`：FAIL；首個失敗為 status，後續斷言未取得結果 | 尚未執行 |
| 162.01 | RT；E=∅；echo＋`X\r\n`＋P＋L1＋`\r\n`＋L2＋`\r\n`；TX 邊界；line；無 human；ActorRig | `cargo:sw-core::command_exec::bc22_daily_row_162` | done；stdout=`X\nP＋L1＋\n＋L2`；partial=true；error_code=null；recovery_action=null；完成時刻：最後活動後 Q（尚未驗證） | ∅→∅；救援 TX=0；READY | 不宣稱（h4c 定義） | 不宣稱 | `r3-sw-core.log`：FAIL；首個失敗為 status，後續斷言未取得結果 | 尚未執行 |

| 163.01 | RI；E=P；首批 `e+x+P` 已採用後，注入 `L1+n`；後到資料不回填；TX 邊界；line；無 human；ActorRig | `cargo:sw-core::command_exec::bc22_daily_row_163` | done；stdout=`X`；partial=false；error_code=null；recovery_action=null；最後活動後 Q（尚未驗證） | P→P；救援 TX=0；READY | 不宣稱 | 不宣稱 | `r4-sw-core.log`：修前綠（regression）；Q 資格未測 | 尚未執行 |
| 164.01 | RS；E=P；首批 `e+x+P` 已採用後，注入 `L1+n`；後到資料不回填；TX 邊界；line；無 human；ActorRig | `cargo:sw-core::command_exec::bc22_daily_row_164` | done；stdout=`X`；partial=false；error_code=null；recovery_action=null；最後活動後 Q（尚未驗證） | P→P；救援 TX=0；READY | 不宣稱 | 不宣稱 | `r4-sw-core.log`：修前綠（regression）；Q 資格未測 | 尚未執行 |
| 165.01 | RT；E=∅；首批 `e+x+P` 已採用後，注入 `L1+n`；後到資料不回填；TX 邊界；line；無 human；ActorRig | `cargo:sw-core::command_exec::bc22_daily_row_165` | done；stdout=`X\n`＋P；partial=true；error_code=null；recovery_action=null；最後活動後 Q（尚未驗證） | ∅→∅；救援 TX=0；READY | 不宣稱 | 不宣稱 | `r4-sw-core.log`：修前綠（regression）；Q 資格未測 | 尚未執行 |
| 166.01 | RI；E=P；首批 `e+x+P` 判定後、採用前注入 `L1+n`；舊判定 stale；TX 邊界；line；無 human；ActorRig | `cargo:sw-core::command_exec::bc22_daily_row_166` | done；stdout=`X\n`＋L1；partial=true；error_code=null；recovery_action=null；最後活動後 Q（尚未驗證） | P→P；救援 TX=0；READY | 不宣稱 | 不宣稱 | `r4-sw-core.log`：修前紅；首個失敗為 status | 尚未執行 |
| 167.01 | RS；E=P；首批 `e+x+P` 判定後、採用前注入 `L1+n`；舊判定 stale；TX 邊界；line；無 human；ActorRig | `cargo:sw-core::command_exec::bc22_daily_row_167` | done；stdout=`X\n`＋L1；partial=true；error_code=null；recovery_action=null；最後活動後 Q（尚未驗證） | P→P；救援 TX=0；READY | 不宣稱 | 不宣稱 | `r4-sw-core.log`：修前紅；首個失敗為 status | 尚未執行 |
| 168.01 | RT；E=∅；首批 `e+x+P` 判定後、採用前注入 `L1+n`；舊判定 stale；TX 邊界；line；無 human；ActorRig | `cargo:sw-core::command_exec::bc22_daily_row_168` | done；stdout=`X\n`＋P＋L1；partial=true；error_code=null；recovery_action=null；最後活動後 Q（尚未驗證） | ∅→∅；救援 TX=0；READY | 不宣稱 | 不宣稱 | `r4-sw-core.log`：修前紅；首個失敗為 status | 尚未執行 |
| 170.01 | RS；E=P；單批 `e+x+P+n+L1+n`；TX 邊界；line；無 human；ActorRig | `cargo:sw-core::command_exec::bc22_daily_row_170` | done；stdout=`X\n\n`＋L1；partial=true；error_code=null；recovery_action=null；最後活動後 Q（尚未驗證） | P→P；救援 TX=0；READY | 不宣稱 | 不宣稱 | `r4-sw-core.log`：修前紅；首個失敗為 status | 尚未執行 |
| 171.01 | RT；E=∅；單批 `e+x+P+n+L1+n`；TX 邊界；line；無 human；ActorRig | `cargo:sw-core::command_exec::bc22_daily_row_171` | done；stdout=`X\n`＋P＋`\n`＋L1；partial=true；error_code=null；recovery_action=null；最後活動後 Q（尚未驗證） | ∅→∅；救援 TX=0；READY | 不宣稱 | 不宣稱 | `r4-sw-core.log`：修前紅；首個失敗為 status | 尚未執行 |
| 172.01 | RI；E=P；單批 `e+x+P+n+L1+n`；TX 邊界；line；無 human；ActorRig | `cargo:sw-core::command_exec::bc22_daily_row_172` | done；stdout=`X\n\n`＋L1；partial=true；error_code=null；recovery_action=null；最後活動後 Q（尚未驗證） | P→P；救援 TX=0；READY | 不宣稱 | 不宣稱 | `r4-sw-core.log`：修前紅；首個失敗為 status | 尚未執行 |
| 173.01 | RI；E=P；單批 `e+x+P+L1`、末尾無 LF；line；無 human；ActorRig | `cargo:sw-core::command_exec::bc22_daily_row_173` | error；stdout=`X\n`＋P＋L1；partial=true；error_code=PROMPT_TIMEOUT；recovery_action=NONE；deadline | P→P；救援 TX=0；READY | 不宣稱 | 不宣稱 | `r4-sw-core.log`：修前綠（regression）；三子例均已執行 | 尚未執行 |
| 173.02 | RS；E=P；單批 `e+x+P+L1`、末尾無 LF；line；無 human；ActorRig | `cargo:sw-core::command_exec::bc22_daily_row_173` | error；stdout=`空字串`；partial=true；error_code=PROMPT_TIMEOUT；recovery_action=NONE；deadline | P→P；救援 TX=0；ATTACHED | 不宣稱 | 不宣稱 | `r4-sw-core.log`：修前綠（regression）；三子例均已執行 | 尚未執行 |
| 173.03 | RT；E=∅；單批 `e+x+P+L1`、末尾無 LF；line；無 human；ActorRig | `cargo:sw-core::command_exec::bc22_daily_row_173` | error；stdout=`空字串`；partial=true；error_code=PROMPT_TIMEOUT；recovery_action=NONE；deadline | ∅→∅；救援 TX=0；ATTACHED | 不宣稱 | 不宣稱 | `r4-sw-core.log`：修前綠（regression）；三子例均已執行 | 尚未執行 |

| 174.01 | RI；E=P；RX=`pri`＋L1＋n＋`ntf X`＋n＋x＋P；line；無 human；ActorRig | `cargo:sw-core::command_exec::bc22_daily_row_174` | done；stdout=`pri`＋L1＋`\nntf X\nX`；partial=false；error_code=null；recovery_action=null；最後活動後 Q（尚未驗證） | P→P；救援 TX=0；READY | 不宣稱 | 不宣稱 | `r4-sw-core.log`：修前綠（regression）；Q 資格未測 | 尚未執行 |
| 174.02 | RI；E=P；RX=`ec`＋L1＋n＋`ho hi`＋n＋`hi`＋n＋P；line；無 human；ActorRig | `cargo:sw-core::command_exec::bc22_daily_row_174_probe_echo_hi` | done；stdout=`ec`＋L1＋`\nho hi\nhi`；partial=false；error_code=null；recovery_action=null；最後活動後 Q（尚未驗證） | P→P；救援 TX=0；READY | 不宣稱 | 不宣稱 | `r4-sw-core.log`：修前綠（regression）；Q 資格未測 | 尚未執行 |
| 175.01 | RS；E=P；RX=`pri`＋L1＋n＋`ntf X`＋n＋x＋P；line；無 human；ActorRig | `cargo:sw-core::command_exec::bc22_daily_row_175` | done；stdout=`pri`＋L1＋`\nntf X\nX`；partial=false；error_code=null；recovery_action=null；最後活動後 Q（尚未驗證） | P→P；救援 TX=0；READY | 不宣稱 | 不宣稱 | `r4-sw-core.log`：修前綠（regression）；Q 資格未測 | 尚未執行 |
| 175.02 | RS；E=P；RX=`ec`＋L1＋n＋`ho hi`＋n＋`hi`＋n＋P；line；無 human；ActorRig | `cargo:sw-core::command_exec::bc22_daily_row_175_probe_echo_hi` | done；stdout=`ec`＋L1＋`\nho hi\nhi`；partial=false；error_code=null；recovery_action=null；最後活動後 Q（尚未驗證） | P→P；救援 TX=0；READY | 不宣稱 | 不宣稱 | `r4-sw-core.log`：修前綠（regression）；Q 資格未測 | 尚未執行 |
| 176.01 | RT；E=∅；RX=`pri`＋L1＋n＋`ntf X`＋n＋x＋P；line；無 human；ActorRig | `cargo:sw-core::command_exec::bc22_daily_row_176` | done；stdout=`pri`＋L1＋`\nntf X\nX`＋`\n`＋P；partial=true；error_code=null；recovery_action=null；最後活動後 Q（尚未驗證） | ∅→∅；救援 TX=0；READY | 不宣稱 | 不宣稱 | `r4-sw-core.log`：修前綠（regression）；Q 資格未測 | 尚未執行 |
| 176.02 | RT；E=∅；RX=`ec`＋L1＋n＋`ho hi`＋n＋`hi`＋n＋P；line；無 human；ActorRig | `cargo:sw-core::command_exec::bc22_daily_row_176_probe_echo_hi` | done；stdout=`ec`＋L1＋`\nho hi\nhi`＋`\n`＋P；partial=true；error_code=null；recovery_action=null；最後活動後 Q（尚未驗證） | ∅→∅；救援 TX=0；READY | 不宣稱 | 不宣稱 | `r4-sw-core.log`：修前綠（regression）；Q 資格未測 | 尚未執行 |
| 177.01 | RI；E=P；RX=L1＋n＋e＋x＋P；line；無 human；ActorRig | `cargo:sw-core::command_exec::bc22_daily_row_177` | done；stdout=`X`；partial=false；error_code=null；recovery_action=null；最後活動後 Q（尚未驗證） | P→P；救援 TX=0；READY | 不宣稱 | 不宣稱 | `r4-sw-core.log`：修前綠（regression）；Q 資格未測 | 尚未執行 |
| 177.02 | RI；E=P；RX=L1＋n＋`echo hi`＋n＋`hi`＋n＋P；line；無 human；ActorRig | `cargo:sw-core::command_exec::bc22_daily_row_177_probe_echo_hi` | done；stdout=`hi`；partial=false；error_code=null；recovery_action=null；最後活動後 Q（尚未驗證） | P→P；救援 TX=0；READY | 不宣稱 | 不宣稱 | `r4-sw-core.log`：修前綠（regression）；Q 資格未測 | 尚未執行 |
| 178.01 | RS；E=P；RX=L1＋n＋e＋x＋P；line；無 human；ActorRig | `cargo:sw-core::command_exec::bc22_daily_row_178` | done；stdout=`X`；partial=false；error_code=null；recovery_action=null；最後活動後 Q（尚未驗證） | P→P；救援 TX=0；READY | 不宣稱 | 不宣稱 | `r4-sw-core.log`：修前綠（regression）；Q 資格未測 | 尚未執行 |
| 178.02 | RS；E=P；RX=L1＋n＋`echo hi`＋n＋`hi`＋n＋P；line；無 human；ActorRig | `cargo:sw-core::command_exec::bc22_daily_row_178_probe_echo_hi` | done；stdout=`hi`；partial=false；error_code=null；recovery_action=null；最後活動後 Q（尚未驗證） | P→P；救援 TX=0；READY | 不宣稱 | 不宣稱 | `r4-sw-core.log`：修前綠（regression）；Q 資格未測 | 尚未執行 |
| 179.01 | RT；E=∅；RX=L1＋n＋e＋x＋P；line；無 human；ActorRig | `cargo:sw-core::command_exec::bc22_daily_row_179` | done；stdout=`X`＋`\n`＋P；partial=true；error_code=null；recovery_action=null；最後活動後 Q（尚未驗證） | ∅→∅；救援 TX=0；READY | 不宣稱 | 不宣稱 | `r4-sw-core.log`：修前綠（regression）；Q 資格未測 | 尚未執行 |
| 179.02 | RT；E=∅；RX=L1＋n＋`echo hi`＋n＋`hi`＋n＋P；line；無 human；ActorRig | `cargo:sw-core::command_exec::bc22_daily_row_179_probe_echo_hi` | done；stdout=`hi`＋`\n`＋P；partial=true；error_code=null；recovery_action=null；最後活動後 Q（尚未驗證） | ∅→∅；救援 TX=0；READY | 不宣稱 | 不宣稱 | `r4-sw-core.log`：修前綠（regression）；Q 資格未測 | 尚未執行 |
| 180.01 | RI；E=P；RX=e＋x＋L1＋n＋P；line；無 human；ActorRig | `cargo:sw-core::command_exec::bc22_daily_row_180` | done；stdout=`X\n`＋L1；partial=false；error_code=null；recovery_action=null；最後活動後 Q（尚未驗證） | P→P；救援 TX=0；READY | 不宣稱 | 不宣稱 | `r4-sw-core.log`：修前綠（regression）；Q 資格未測 | 尚未執行 |
| 180.02 | RI；E=P；RX=`echo hi`＋n＋`hi`＋n＋L1＋n＋P；line；無 human；ActorRig | `cargo:sw-core::command_exec::bc22_daily_row_180_probe_echo_hi` | done；stdout=`hi\n`＋L1；partial=false；error_code=null；recovery_action=null；最後活動後 Q（尚未驗證） | P→P；救援 TX=0；READY | 不宣稱 | 不宣稱 | `r4-sw-core.log`：修前綠（regression）；Q 資格未測 | 尚未執行 |
| 181.01 | RS；E=P；RX=e＋x＋L1＋n＋P；line；無 human；ActorRig | `cargo:sw-core::command_exec::bc22_daily_row_181` | done；stdout=`X\n`＋L1；partial=false；error_code=null；recovery_action=null；最後活動後 Q（尚未驗證） | P→P；救援 TX=0；READY | 不宣稱 | 不宣稱 | `r4-sw-core.log`：修前綠（regression）；Q 資格未測 | 尚未執行 |
| 181.02 | RS；E=P；RX=`echo hi`＋n＋`hi`＋n＋L1＋n＋P；line；無 human；ActorRig | `cargo:sw-core::command_exec::bc22_daily_row_181_probe_echo_hi` | done；stdout=`hi\n`＋L1；partial=false；error_code=null；recovery_action=null；最後活動後 Q（尚未驗證） | P→P；救援 TX=0；READY | 不宣稱 | 不宣稱 | `r4-sw-core.log`：修前綠（regression）；Q 資格未測 | 尚未執行 |
| 182.01 | RT；E=∅；RX=e＋x＋L1＋n＋P；line；無 human；ActorRig | `cargo:sw-core::command_exec::bc22_daily_row_182` | done；stdout=`X\n`＋L1＋`\n`＋P；partial=true；error_code=null；recovery_action=null；最後活動後 Q（尚未驗證） | ∅→∅；救援 TX=0；READY | 不宣稱 | 不宣稱 | `r4-sw-core.log`：修前綠（regression）；Q 資格未測 | 尚未執行 |
| 182.02 | RT；E=∅；RX=`echo hi`＋n＋`hi`＋n＋L1＋n＋P；line；無 human；ActorRig | `cargo:sw-core::command_exec::bc22_daily_row_182_probe_echo_hi` | done；stdout=`hi\n`＋L1＋`\n`＋P；partial=true；error_code=null；recovery_action=null；最後活動後 Q（尚未驗證） | ∅→∅；救援 TX=0；READY | 不宣稱 | 不宣稱 | `r4-sw-core.log`：修前綠（regression）；Q 資格未測 | 尚未執行 |

| 183.01 | RI；E=∅；human pending；RX=`\r\nX\r\n`＋P＋L1＋n；line；ActorRig | `cargo:sw-core::command_exec::bc22_daily_row_183` | error；stdout=設計 `X\n`＋P＋L1；既有測試 `\nX\n`＋P＋L1＋`\n`（前後換行不一致，待核對）；partial=true；error_code=PROMPT_TIMEOUT；recovery_action=NONE；deadline | ∅→∅；救援 TX=0；READY | 不宣稱 | 不宣稱 | `r4-sw-core.log`：既有斷言通過，但未逐字斷言設計表 stdout | 尚未執行 |
| 183.02 | RI；E=P；human pending；RX=`\r\nX\r\n`＋P＋L1＋n；line；ActorRig | `cargo:sw-core::command_exec::bc22_daily_row_183` | error；stdout=設計 `X\n`＋P＋L1；既有測試 `\nX\n`＋P＋L1＋`\n`（前後換行不一致，待核對）；partial=true；error_code=PROMPT_TIMEOUT；recovery_action=NONE；deadline | P→P；救援 TX=0；READY | 不宣稱 | 不宣稱 | `r4-sw-core.log`：既有斷言通過，但未逐字斷言設計表 stdout | 尚未執行 |
| 183.03 | RS；E=∅；human pending；RX=`\r\nX\r\n`＋P＋L1＋n；line；ActorRig | `cargo:sw-core::command_exec::bc22_daily_row_183` | error；stdout=設計 `X\n`＋P＋L1；既有測試 `\nX\n`＋P＋L1＋`\n`（前後換行不一致，待核對）；partial=true；error_code=PROMPT_TIMEOUT；recovery_action=NONE；deadline | ∅→∅；救援 TX=0；READY | 不宣稱 | 不宣稱 | `r4-sw-core.log`：既有斷言通過，但未逐字斷言設計表 stdout | 尚未執行 |
| 183.04 | RS；E=P；human pending；RX=`\r\nX\r\n`＋P＋L1＋n；line；ActorRig | `cargo:sw-core::command_exec::bc22_daily_row_183` | error；stdout=設計 `X\n`＋P＋L1；既有測試 `\nX\n`＋P＋L1＋`\n`（前後換行不一致，待核對）；partial=true；error_code=PROMPT_TIMEOUT；recovery_action=NONE；deadline | P→P；救援 TX=0；READY | 不宣稱 | 不宣稱 | `r4-sw-core.log`：既有斷言通過，但未逐字斷言設計表 stdout | 尚未執行 |
| 183.05 | RT；E=∅；human pending；RX=`\r\nX\r\n`＋P＋L1＋n；line；ActorRig | `cargo:sw-core::command_exec::bc22_daily_row_183` | error；stdout=設計 `X\n`＋P＋L1；既有測試 `\nX\n`＋P＋L1＋`\n`（前後換行不一致，待核對）；partial=true；error_code=PROMPT_TIMEOUT；recovery_action=NONE；deadline | ∅→∅；救援 TX=0；READY | 不宣稱 | 不宣稱 | `r4-sw-core.log`：既有斷言通過，但未逐字斷言設計表 stdout | 尚未執行 |
| 183.06 | RT；E=P；human pending；RX=`\r\nX\r\n`＋P＋L1＋n；line；ActorRig | `cargo:sw-core::command_exec::bc22_daily_row_183` | error；stdout=設計 `X\n`＋P＋L1；既有測試 `\nX\n`＋P＋L1＋`\n`（前後換行不一致，待核對）；partial=true；error_code=PROMPT_TIMEOUT；recovery_action=NONE；deadline | P→P；救援 TX=0；READY | 不宣稱 | 不宣稱 | `r4-sw-core.log`：既有斷言通過，但未逐字斷言設計表 stdout | 尚未執行 |
| 184.01 | RI；E=P；human pending；RX=`\r\nX\r\n`＋L1＋n＋P；line；ActorRig | `cargo:sw-core::command_exec::bc22_daily_row_184` | error；stdout=`X\n`＋L1；partial=true；error_code=PROMPT_TIMEOUT；recovery_action=NONE；deadline | P→P；救援 TX=0；READY | 不宣稱 | 不宣稱 | `r4-sw-core.log`：修前綠（regression） | 尚未執行 |
| 184.02 | RS；E=P；human pending；RX=`\r\nX\r\n`＋L1＋n＋P；line；ActorRig | `cargo:sw-core::command_exec::bc22_daily_row_184` | error；stdout=`X\n`＋L1；partial=true；error_code=PROMPT_TIMEOUT；recovery_action=NONE；deadline | P→P；救援 TX=0；READY | 不宣稱 | 不宣稱 | `r4-sw-core.log`：修前綠（regression） | 尚未執行 |
| 185.01 | RI；E=∅；human pending；RX=`\r\nX\r\n`＋L1＋n＋P；line；ActorRig | `cargo:sw-core::command_exec::bc22_daily_row_185` | error；stdout=設計 `X\n`＋L1＋`\n`＋P；既有測試 `\nX\n`＋L1＋`\n`＋P（前後換行不一致，待核對）；partial=true；error_code=PROMPT_TIMEOUT；recovery_action=NONE；deadline | ∅→∅；救援 TX=0；READY | 不宣稱 | 不宣稱 | `r4-sw-core.log`：既有斷言通過，但未逐字斷言設計表 stdout | 尚未執行 |
| 185.02 | RS；E=∅；human pending；RX=`\r\nX\r\n`＋L1＋n＋P；line；ActorRig | `cargo:sw-core::command_exec::bc22_daily_row_185` | error；stdout=設計 `X\n`＋L1＋`\n`＋P；既有測試 `\nX\n`＋L1＋`\n`＋P（前後換行不一致，待核對）；partial=true；error_code=PROMPT_TIMEOUT；recovery_action=NONE；deadline | ∅→∅；救援 TX=0；READY | 不宣稱 | 不宣稱 | `r4-sw-core.log`：既有斷言通過，但未逐字斷言設計表 stdout | 尚未執行 |
| 185.03 | RT；E=∅；human pending；RX=`\r\nX\r\n`＋L1＋n＋P；line；ActorRig | `cargo:sw-core::command_exec::bc22_daily_row_185` | error；stdout=設計 `X\n`＋L1＋`\n`＋P；既有測試 `\nX\n`＋L1＋`\n`＋P（前後換行不一致，待核對）；partial=true；error_code=PROMPT_TIMEOUT；recovery_action=NONE；deadline | ∅→∅；救援 TX=0；READY | 不宣稱 | 不宣稱 | `r4-sw-core.log`：既有斷言通過，但未逐字斷言設計表 stdout | 尚未執行 |
| 186.01 | RI；E=P；human pending；RX=`pri`＋L1＋n＋`ntf X`＋n＋x＋P；line；ActorRig | `cargo:sw-core::command_exec::bc22_daily_row_186` | error；stdout=`pri`＋L1＋`\nntf X\nX`；partial=true；error_code=PROMPT_TIMEOUT；recovery_action=NONE；deadline | P→P；救援 TX=0；READY | 不宣稱 | 不宣稱 | `r4-sw-core.log`：修前綠（regression） | 尚未執行 |
| 186.02 | RS；E=P；human pending；RX=`pri`＋L1＋n＋`ntf X`＋n＋x＋P；line；ActorRig | `cargo:sw-core::command_exec::bc22_daily_row_186` | error；stdout=`pri`＋L1＋`\nntf X\nX`；partial=true；error_code=PROMPT_TIMEOUT；recovery_action=NONE；deadline | P→P；救援 TX=0；READY | 不宣稱 | 不宣稱 | `r4-sw-core.log`：修前綠（regression） | 尚未執行 |
| 187.01 | RT；E=∅；human pending；RX=`pri`＋L1＋n＋`ntf X`＋n＋x＋P；line；ActorRig | `cargo:sw-core::command_exec::bc22_daily_row_187` | error；stdout=`pri`＋L1＋`\nntf X\nX`＋`\n`＋P；partial=true；error_code=PROMPT_TIMEOUT；recovery_action=NONE；deadline | ∅→∅；救援 TX=0；READY | 不宣稱 | 不宣稱 | `r4-sw-core.log`：修前綠（regression） | 尚未執行 |

## h4b 主列預定節點（未展開子例）

依設計第 3.6、3.7 節；以下名稱為預定，尚無測試或結果。列 205 的 RT 是同節點內預定子例。

| 主列 | 預定完整 nodeid | 紅綠 |
|---|---|---|
| 188 | `cargo:sw-core::command_exec::bc22_daily_row_188` | h4b |
| 189 | `cargo:sw-core::command_exec::bc22_daily_row_189` | h4b |
| 190 | `cargo:sw-core::command_exec::bc22_daily_row_190` | h4b |
| 191 | `cargo:sw-core::command_exec::bc22_daily_row_191` | h4b |
| 192 | `cargo:sw-core::command_exec::bc22_daily_row_192` | h4b |
| 193 | `cargo:sw-core::command_exec::bc22_daily_row_193` | h4b |
| 194 | `cargo:sw-core::command_exec::bc22_daily_row_194` | h4b |
| 195 | `cargo:sw-core::command_exec::bc22_daily_row_195` | h4b |
| 196 | `cargo:sw-core::command_exec::bc22_quiet_row_196` | h4b |
| 197 | `cargo:sw-core::command_exec::bc22_quiet_row_197` | h4b |
| 198 | `cargo:sw-core::command_exec::bc22_quiet_row_198` | h4b |
| 199 | `cargo:sw-core::command_exec::bc22_quiet_row_199` | h4b |
| 200 | `cargo:sw-core::command_exec::bc22_quiet_row_200` | h4b |
| 201 | `cargo:sw-core::command_exec::bc22_quiet_row_201` | h4b |
| 202 | `cargo:sw-core::command_exec::bc22_quiet_row_202` | h4b |
| 203 | `cargo:sw-core::command_exec::bc22_quiet_row_203` | h4b |
| 204 | `cargo:sw-core::command_exec::bc22_quiet_row_204` | h4b |
| 205（含 205-RT） | `cargo:sw-core::command_exec::bc22_quiet_row_205` | h4b |
| 206 | `cargo:sw-core::command_exec::bc22_quiet_row_206` | h4b |
| 207 | `cargo:sw-core::command_exec::bc22_quiet_row_207` | h4b |
| 208 | `cargo:sw-core::command_exec::bc22_quiet_row_208` | h4b |
| 209 | `cargo:sw-core::command_exec::bc22_quiet_row_209` | h4b |
| 210 | `cargo:sw-core::command_exec::bc22_quiet_row_210` | h4b |
| 211 | `cargo:sw-core::command_exec::bc22_quiet_row_211` | h4b |
| 212 | `cargo:sw-core::command_exec::bc22_quiet_row_212` | h4b |
| 213 | `cargo:sw-core::command_exec::bc22_quiet_row_213` | h4b |
| 214 | `cargo:sw-core::command_exec::bc22_quiet_row_214` | h4b |
| 215 | `cargo:sw-core::command_exec::bc22_quiet_row_215` | h4b |
| 216 | `cargo:sw-core::command_exec::bc22_quiet_row_216` | h4b |
| 217 | `cargo:sw-core::command_exec::bc22_quiet_row_217` | h4b |
| 218 | `cargo:sw-core::command_exec::bc22_quiet_row_218` | h4b |
| 219 | `cargo:sw-core::command_exec::bc22_quiet_row_219` | h4b |
| 220 | `cargo:sw-core::command_exec::bc22_quiet_row_220` | h4b |
| 221 | `cargo:sw-core::command_exec::bc22_quiet_row_221` | h4b |
| 222 | `cargo:sw-core::command_exec::bc22_quiet_row_222` | h4b |
| 223 | `cargo:sw-core::command_exec::bc22_quiet_row_223` | h4b |
| 224 | `cargo:sw-core::command_exec::bc22_quiet_row_224` | h4b |
