## A 前輪 finding 核對

已逐一檢視 `d42dfbf2`、`2e8eadac`，無 merge commit。前輪已修 commit 均為 HEAD 祖先；本輪未修改 Python、契約、凍結鎖或削弱既有斷言。

| 編號 | 原嚴重度 | 狀態 | 累計未修輪數 | 說明 |
|---|---|---|---:|---|
| V051-de56290-1 | High | 已修 `de56290f` | 0 | helper 與 case-map 修正保留。 |
| V051-f49ea9c-1 | Medium | 已修 `8e9a98a4` | 0 | cwd 還原修正保留。 |
| V051-297ce00-1 | High | 依裁決不處理 | — | 拆項裁決第 8 點結案。 |
| V051-92e3346-1 | High | 依裁決不處理 | — | 同上。 |
| V051-a8564f0-1 | High | 依裁決不處理 | — | 同上。 |
| V051-a8564f0-2 | High | 已修 `877bd143` | 0 | 五項錯配修正保留。 |
| V051-cc79a2e-1 | High | 已修 `e5b92c51` | 0 | 188／189 human 在途前提保留。 |
| V051-4d2fdd0-1 | High | 依裁決不處理 | — | 169 逐批事件歸 h4c3。 |
| V051-3c2520f-1 | High | 已修 `dc3f3adf` | 0 | 206 正式 result_tail 比較保留。 |
| V051-3c2520f-2 | Medium | 已修 `a68ae26a` | 0 | 190／191 刺激與換行預期保留。 |
| V051-a68ae26-1 | High | 已修 `2e452cac` | 0 | Q−1 ns 完整 running 斷言保留。 |
| V051-b6874a6-1 | High | 已修 `dc3f3adf` | 0 | 217 META 精確斷言保留。 |
| V051-b6874a6-2 | Medium | 已修 `08ca5e6c` | 0 | 207 換行修正保留。 |
| V051-b6874a6-3 | High | 已修 `dc3f3adf` | 0 | 缺口登記保留；不等於最終驗收完成。 |
| V051-ae24910-1 | High | 依裁決不處理 | — | 依本輪接續說明結案，不再累計。 |
| V051-5284a64-1 | High | 依裁決不處理 | — | 同上。 |
| V051-676fac9-1 | High | 已修 `d42dfbf2` | 0 | 七類非零產品 Q 排除測試均已新增並實跑通過。 |
| V051-676fac9-2 | Medium | 已修 `2e8eadac` | 0 | 鎖內保存採用時間；解鎖後推進 1 ns 的交錯測試通過。 |

## C 完整性核對

| 項目 | 狀態 | 證據 |
|---|---|---|
| 一般 profile-prompt line 等待既有 Q | 完成 `676fac94` | 本輪未改等待策略；列 196／197 與兩鮑率 Q−1／Q 六支測試通過。 |
| D1 排除清單逐類證據 | 完成 `d42dfbf2` | [七類測試](crates/sw-core/tests/command_exec.rs:12013)均通過；background、completion_regex 的列 211／212 亦通過。登入精確比較最後 nonce 回覆至 READY 的時鐘；interactive 依既有 TX／lease 結算。 |
| 產品事件與採用時間 | 完成 `2e8eadac` | [鎖內保存時間](crates/sw-core/src/uart_bridge.rs:3815)；受控交錯確認事件仍為 Q，Clock 已至 Q＋1 ns，結果 tuple 精確通過。 |
| 每實例 override 與產品預設隔離 | 完成 `9fd1f1d7`、`676fac94` | 本輪隔離行為及 override 測試皆通過。 |
| Q 公式與連線世代計算 | 完成 `5284a64b` | 公式測試通過；[runner 建立時計算](crates/sw-core/src/op_runner.rs:189)，本輪未改。 |
| RX 重置／期限同到的四個完整出口 | 部分完成 | [SPEC-GAPS](~/prj_pri/serialwrap-worktrees/v051-r2f2/target/r2f2/h4c1-r2-report.md:113)明列依賴 h4c2；依拆項裁決不阻擋本項。 |
| 每次提交前 sw-core 與具名紅燈登記 | 完成 `d42dfbf2`、`2e8eadac` | 日誌分別為 **2387／66／1**、**2388／65／1**；相關檔案 SHA256 與對應 commit 全部相符，65 個失敗皆已逐名登記。 |
| io_worker 表外失敗處理 | 完成 `d42dfbf2` | 保留原斷言，等待 threaded FakeClock 已建立期限後才推進；本輪定向通過。首次失敗的實際交錯未確證，已明列限制。 |
| Windows GNU、clippy、contracts、lock、cfg、policy | 完成 `2e8eadac` | 已核對最終 HEAD／tree／檔案雜湊及日誌結果。clippy 使用 `--cap-lints warn`；policy 為 **24 pass、0 fail、2 warn、1 exempt**。本輪未重跑這批 gate。 |
| 新節點完整 binary 4×3、L1 登記及後續最終驗收 | 未做 | [SPEC-GAPS](~/prj_pri/serialwrap-worktrees/v051-r2f2/target/r2f2/h4c1-r2-report.md:114)已說明 binary 尚有 65 個後續 h4 紅燈；未冒稱鎖結構檢查等於 L1 通過。 |

本輪使用指定獨立 target，定向測試合計 **20 passed、0 failed**。未修改檔案，工作樹仍乾淨；未跑完整 pytest、workspace、Docker 或 bundle，未接觸正式 daemon、設定／狀態或實體 UART。本結論僅涵蓋本項增量。

## B 新發現

NO FINDINGS。

## 既有碼待辦（不計入結論）

無。

## 對裁決的異議（不計入結論）

無。

結論：可放行