> 審查者：gpt-6.2-astra（pi API，擁有者 2026-12-25 指定）

## A 前輪 finding 核對

以下狀態針對前輪列出的具體反例。已核對 `ca8b4bada..ace55039b` 的四個 commit，無 merge commit；五個原反例在 `ace55039b` 均通過。本輪另發現三個不同的失敗情境，列於 B，不重複計數。

| 編號 | 原嚴重度 | 狀態 | 累計未修輪數 | 說明 |
|---|---|---|---:|---|
| V053-ca8b4ba-1 | High | 已修 `87952e26b` | 0 | 首掃離線或失敗、無 binding override、宣告名先於舊列名稱出現時，兩輪掃描後的開埠數均為零，舊列維持 `RELEASED`。 |
| V053-ca8b4ba-2 | High | 已修 `87952e26b` | 0 | 同一名稱出現在兩個不同 `real_path` 時，即使舊名與宣告名字串相等，也不搬移、不開埠、不記搬移 META。 |
| V053-ca8b4ba-3 | High | 已修 `87952e26b` | 0 | 搬移後換板，若在 `device attach` 路由**之前**，掃描已顯示舊名與宣告名分屬兩板，三次重啟均拒絕收回，兩板開埠數均為零。 |
| V053-ca8b4ba-4 | Medium | 已修 `87952e26b` | 0 | 裝置表依持久化 released 列的 sid 找擁有者。原例中 COM0 可明確收回，唯一一次開埠屬於 COM0；有同名 override 的 COM1 前後均為 `DETACHED`。 |
| V053-ca8b4ba-5 | High | 已修 `87952e26b` | 0 | Linux 上 `windows.serial_console: {}` 搭配無效 RPC backend 時回 exit 1；完整 stderr 只有原有的 `unsupported backend` 一行，沒有提前印出的 WARNING。 |

## B 新發現

1. **D1／D2：未通過。** 首掃唯一辨認同板的六個方向均通過；但同 COM 的新 target 帶有同板 binding override 時，仍能自動開啟已釋出的板（B-1）。
2. **D3：未通過。** 靜態拓撲下的歧義與換板反例均通過；但收回請求已路由、尚未登記開埠時，若 watcher 已取得兩名分屬不同板的新快照，仍可能開錯板（B-2）。
3. **單板單一 session 歸屬與收斂：未通過。** 前輪 COM1 冒充擁有者的反例已修；B-1 仍可讓舊 sid 保留釋出列、新 sid 卻開啟同板。反方向也有漏接：已證明是不同板後，合法的新 target 沒有收到補排通知（B-3）。

**實跑驗證。** 使用指定的 `CARGO_TARGET_DIR=~/.cache/serialwrap-cargo/solrev-v053-v053-feat-target`，下表 `$SLOT` 為 `~/b-log/rust-refactor/exec/v053/bin/light-slot`，兩個命令依序執行。

| 實際命令 | 最後一行 |
|---|---|
| `$SLOT cargo test --locked -p sw-daemon --features test-fakes --test i435_released_alias_startup` | `test result: ok. 13 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.74s` |
| `$SLOT cargo test --locked -p sw-core --features test-fakes --test i420_yaml_target_authority` | `test result: ok. 78 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 1.10s` |

本輪沒有新增或修改 Python 測試檔。下列三項依正式呼叫路徑核對，**不是上述測試的實跑紅燈**。另核對了整包原始 `crates.log`：`shutdown_aborts_long_handler_within_budget` 確實因 `event handlers not reaped: o.long` 失敗；未證明由本輪修改造成，不另編 finding，也不以定向測試通過覆蓋該 FAIL。工作樹未修改。

**V053-ace5503-1 [High] `crates/sw-core/src/session_manager.rs:4005` — 同板 override 讓自動開埠跳過 D2 檢查。**  
舊 `old:COM0` 以 by-path `P` 釋出 A；`new:COM0` 宣告 by-id `I`，既有 binding override 是 A 的實體路徑 `R`。首掃離線；A 回來時先掃到 `I`、`R`，尚無 `P`。`device_key_locked()` 依同板 override 規則用宣告值 `I` 登錄裝置，但 `session_by_id(I)` 只查目前有效 binding，因其仍是 `R` 而找不到新 target。第 4005 行因而跳過整個檢查；worker 隨後由 `legacy_alias_target(I)` 找回同一 target，經 `normalize_legacy_override()`、`rebind_detached_with()` 送出 `DeviceAttached`。預期是零自動開埠；實際路徑允許新 sid 開啟 A，而舊 sid 的釋出列仍在。  
**修法：** 自動開埠前，以裝置分類及 worker 最終會採用的 target sid 檢查未解決的 released 列，不只反查目前 binding；在自動正規化 override 或送出 `DeviceAttached` 前完成判定。補 `P` 晚一輪、`I` 與 `R` 先到的案例，斷言每輪 A 都零開埠且未自動改綁。

**V053-ace5503-2 [High] `crates/sw-core/src/session_manager.rs:9278–9283` — 收回授權離開路由層後只剩實體路徑，開埠時不再檢查兩個名稱。**  
搬移後 `I`、`P` 原本都指 A 的實體路徑 `R`。`device attach` 通過同板檢查，將 `R` 送給 actor。若在 `register_plain_open()` **之前**，watcher 已更新為 `I → A/S`、`P → B/R`，manager 此刻已有兩板分歧的正面證據。但第 6525 行只驗 `device_path(P) == R`，仍會通過；B 無其他持有者時，第 7047 行可開啟 B。這不是要求偵測兩次掃描之間無從得知的換板，而是開埠前已收到足以拒絕的快照。  
**修法：** 把 released sid 與列內原名帶到開埠登記點，在 manager 鎖內以最新快照重驗；已登記但尚未接手的收回作業，遇到名稱分歧也應取消。可用既有 `open_bridge_pre_take_hook` 暫停收回、送入上述快照再放行，斷言回 `DEVICE_NOT_PRESENT`、B 零開埠、列仍為 `RELEASED`。

**V053-ace5503-3 [High] `crates/sw-core/src/session_manager.rs:4006–4014` — 因證據不足而暫緩的 target，在證明是不同板後不會補接。**  
舊 `old:COM0` 以 `P` 釋出 A，新 `new:COM0` 宣告 B 的 `I`。首掃離線；第一輪只見 `I → B`，新檢查正確地暫不開埠。第二輪同時看見 `I → B`、`P → A`，已可唯一證明是不同板。此時預期 A 保持釋出、B 由新 target 自動接上一次；實際上第一輪的 `return` 未留下待辦，而第二輪 `I` 的鍵與實體路徑皆未改變，不在 `added`、`changed` 或 `settled_now` 內。正式 watcher 只替新增的 `P` 排程，B 留在 `DETACHED`。測試 helper 每輪額外呼叫 `bootstrap_attach()`，不能代表正式熱插路徑會補排。  
**修法：** 記住僅因 D2 身分未明而暫緩的 target；後續掃描首次唯一證明為不同板時，重新核對該 target，補排恰好一次。測試應只送正式 watcher 等價的掃描，不再呼叫啟動專用的 `bootstrap_attach()`；斷言兩輪後 A 零開埠、B 恰好開埠一次。

## 既有碼待辦（不計入結論）

無。

## 對裁決的異議（不計入結論）

無。

結論：需修正