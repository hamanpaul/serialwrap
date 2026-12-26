> 審查者：gpt-6.2-astra（pi API，擁有者 2026-12-25 指定）

## A 前輪 finding 核對

無。

## B 新發現

1. **D1／D2：未通過。** 首掃能唯一辨認同板時，六種路徑方向都通過零自動開埠測試。但若首掃離線，之後上線時先出現 YAML 宣告名、尚未出現舊 RELEASED 列的名稱，新 target 會自動開埠（finding 1）。
2. **D3：未通過。** 不同字串的唯一性檢查有效；兩個字串相同、但掃描已證明該名稱有歧義時，仍會搬移。此外，成功搬移後，兩個名稱若改指不同板，明確收回可能開錯板（finding 2、3）。
3. **單板單一 session 歸屬：未通過。** 一般搬移會移除舊 sid，雙 YAML 宣告者也不會任選其一；但另一個 session 的 binding override 可以讓裝置表選錯擁有者，使真正的 RELEASED target 無法收回在線的板（finding 4）。

**實跑驗證。** 在指定的 detached HEAD `ca8b4bada` 逐一核對了範圍內五個 commit，無 merge commit。以下 `$SLOT` 為 `~/b-log/rust-refactor/exec/v053/bin/light-slot`，`CARGO_TARGET_DIR` 使用指定的審查快取。

| 實際測試命令 | 最後一行 |
|---|---|
| `$SLOT cargo test --locked -p sw-daemon --features test-fakes --test i435_released_alias_startup` | `test result: ok. 8 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.76s` |
| `$SLOT cargo test --locked -p sw-core --features test-fakes --test i420_yaml_target_authority i420_y9` | `test result: ok. 6 passed; 0 failed; 0 ignored; 0 measured; 72 filtered out; finished in 0.94s` |

本輪沒有新增或修改 Python 測試檔。另嘗試以 stdin 編譯四個隔離反例：`light-slot python3 -` 被佇列以 exit 125 拒絕；改用 `heavy-slot serialwrap-v053 nice -n 10 python3 -`，最後一行為 `Command timed out after 180 seconds`，未產生測試執行檔。以下反例是**依正式呼叫路徑的靜態核對**，不把它們列為實跑紅燈。未修改工作樹。

**V053-ca8b4ba-1 [High] `crates/sw-daemon/tests/i435_released_alias_startup.rs:226` — D2 漏掉「舊列名稱晚到」的方向。**  
舊 `old:COM0` 以 by-path `P` 釋出 A，新 `new:COM0` 宣告 A 的 by-id `I`。首掃離線；A 插回時，第一份快照只有 `I` 與實體路徑，下一份才有 `P`。預期從頭到尾零自動開埠。實際上，`released_by_ids()` 此時只有 `P`；`I` 直接命中 YAML target，不進等待名稱穩定的分支，`update_devices()` 對新增的 `I` 呼叫 `spawn_attach()`。等 `P` 出現時，A 已可能由新 session 開啟。現有 `missing_alias` 測試只移除 **target 的別名**，保留了足以阻擋開埠的**舊列名稱**，所以測不到反向失敗。  
**修法：** 對同 COM 改 profile 後仍未解決歸屬的舊 RELEASED 列，在自動開埠前設閘；不能把「本輪尚未看到舊名」當成「已證明是別板」。補上上述兩輪快照，分別等候 attach 作業結算並斷言開埠數為零。

**V053-ca8b4ba-2 [High] `crates/sw-core/src/session_manager.rs:5980` — 字串相等會略過已知的多板歧義。**  
舊列與唯一 YAML target 都寫 `P`，而首掃中 A、B 兩個不同的 `real_path` 都帶 `P`。前面的 `identities` 已把 `P` 標為非唯一，但 `a == b || …` 仍回真。結果是移除舊列、記 `released_row_migrated`；D3 要求保留舊列、不選板。這與離線時接受完全相同字串不同：此例已有明確反證。  
**修法：** 區分「沒有掃描證據」與「已掃到多個實體」。先拒絕已知歧義，再保留原有的離線同字串規則。新增「舊名＝宣告名＝歧義名」案例，斷言舊列仍在且沒有搬移 META。

**V053-ca8b4ba-3 [High] `crates/sw-core/src/session_manager.rs:2606–2610` — 搬移後兩個名稱分屬不同板時，`device attach` 可收回錯板。**  
第一次啟動時，A 的 by-id `I` 與 USB 插槽 by-path `P` 同板，舊列 `I` 正確搬給宣告 `P` 的 target。保持 RELEASED，將 A 移至另一插槽、把 B 插入 `P`，再重啟。此時同一份掃描已能證明 `I→A`、`P→B`。程式仍把 `I`、`P` 都加入 released 名稱集合；`route_inner()` 在 `session_manager.rs:9245–9250` 只按 target 的 `P` 取實體路徑。因此對該 target 下 `device attach` 會以 **B** 為開埠對象，而非拒絕這次收回。既有三次重啟測試每次都用相同拓撲，不能排除這個結果。  
**修法：** 分開記錄「為防自動開埠而封鎖的名稱」與「可由此 RELEASED sid 明確收回的實體」。若最新快照顯示列內名稱與 target 名稱已分屬不同板，保留釋出列並拒絕收回，不對 B 開埠。補搬移後換插槽的雙板重啟測試，直接斷言 B 的開埠數。

**V053-ca8b4ba-4 [Medium] `crates/sw-core/src/session_manager.rs:3691–3696` — 查到使用某名稱的 session，不等於查到 RELEASED 列的擁有者。**  
A 的掃描主鍵是 `I`、別名是 `P`；舊 released 列寫 `I`，`COM0` 是唯一宣告 `P` 的 target。另有一個宣告佔位值的 `COM1`，其既有 binding override 為 `I`。搬移到 `COM0` 合格，但 `find_map(inner.session_by_id)` 先用主鍵 `I` 找到 `DETACHED` 的 `COM1`，就以 `I` 登錄裝置。真正持有 released 列的 `COM0` 依 `P` 查不到裝置；預期明確 `device attach` 成功，實際走 `DEVICE_NOT_PRESENT`。  
**修法：** 以持久化 released 列的 **sid** 找出實體化擁有者，再採用該 session 的有效名稱；不要用所有 session 的第一個名稱命中代替。測試須同時驗證 `COM0` 能收回、`COM1` 不會開埠。

**V053-ca8b4ba-5 [High] `crates/sw-daemon/src/daemon_main.rs:1554` — 提前掃描讓既有啟動錯誤多印一行 WARNING。**  
在 Linux 使用有效 profile、設定 `windows.serial_console: {}` 並設 `SERIALWRAP_RPC_BACKEND=bogus`。起點在驗證 RPC backend 失敗時即退出，不會呼叫 `serial_console_excludes()`。本輪先呼叫該函式，因 Linux 不支援 com0com，預設 stderr 會在原 backend 錯誤前多出 `windows.serial_console 在此平台不支援，已忽略`。退出碼同為 1，但預設錯誤輸出已變；這不屬於 D1 要新增的搬移 WARNING。  
**修法：** 提前計算掃描排除清單時先收集、不發布診斷；只在原本會走到掃描的成功啟動階段輸出。用上述組合比對完整 stderr，而不只驗退出碼。

## 既有碼待辦（不計入結論）

無。

## 對裁決的異議（不計入結論）

無。

結論：需修正