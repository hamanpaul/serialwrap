> 審查者：codex gpt-6.1-terra xhigh（擁有者 2026-11-23 指定）

## A 前輪 finding 核對

以下沿用前輪已核對的修復及裁決狀態；本輪重新檢查受 `ccb35f73..7e714bd4` 影響的項目。

| 編號 | 原嚴重度 | 狀態 | 累計未修輪數 | 說明 |
|---|---|---|---:|---|
| V051-f603610-1 | High | 已修 `f3932f2b` | 0 | 本輪未改相關測試。 |
| V051-f603610-2 | High | 已修 `f3932f2b` | 0 | 本輪未改相關路徑。 |
| V051-f603610-3 | High | 已修 `646c0456` | 0 | 本輪未改 endpoint 接線。 |
| V051-f603610-4 | High | 已修 `f3932f2b` | 0 | 本輪未改巢狀 mapping 處理。 |
| V051-f603610-5 | High | 已修 `646c0456` | 0 | Windows 原生驗證仍待安排。 |
| V051-f603610-6 | Medium | 已修 `f3932f2b` | 0 | 本輪未改原紅燈證據。 |
| V051-646c045-1 | High | 已修 `f3932f2b` | 0 | 本輪未改 YAML 根結構判定。 |
| V051-646c045-2 | High | 已修 `a0b00f28` | 0 | 本輪未改原列回復情境。 |
| V051-646c045-3 | High | 已修 `f3932f2b` | 0 | 本輪未改選埠接線。 |
| V051-646c045-4 | High | 已修 `f3932f2b` | 0 | 本輪未改持鎖及健康檢查測試。 |
| V051-646c045-5 | Medium | 已修 `f3932f2b` | 0 | 本輪未改原紅燈證據。 |
| V051-f3932f2-1 | High | 已修 `a0b00f28` | 0 | 本輪未改無 config 情境。 |
| V051-a0b00f2-1 | High | 已修 `230b138b` | 0 | 本輪未改 ctime 復原判定。 |
| V051-a0b00f2-2 | High | 依裁決不處理 | 0 | ACL 保存排除於 inst4。 |
| V051-774ad4a-1 | High | 已修 `230b138b` | 0 | 本輪未改 ctime 不符的 fail-closed 處理。 |
| V051-774ad4a-2 | High | 依裁決不處理 | 0 | ACL 部分依裁決結案。 |
| V051-24f99c0-1 | High | 已修 `230b138b` | 0 | 本輪未改 ctime 測試。 |
| V051-24f99c0-2 | High | 依裁決不處理 | 0 | ACL／xattr 依裁決列為已知限制。 |
| V051-24f99c0-3 | Medium | 已修 `95b32f65` | 0 | 本輪未改原節點及能力測試。 |
| V051-230b138-1 | High | 已修 `f28c8e59` | 0 | 正式 gate 接線由 `23634574` 補上。 |
| V051-230b138-2 | Medium | 已修 `f28c8e59` | 0 | 本輪未改選埠斷言。 |
| V051-f28c8e5-1 | High | 已修 `95b32f65` | 0 | 能力不足時回報證據不足。 |
| V051-f28c8e5-2 | High | 已修 `23634574` | 0 | 正式 Slice 2.1 gate 已接入能力集合。 |
| V051-95b32f6-1 | High | 已修 `23634574` | 0 | 本輪未改 gate、判定器與 schema。 |
| V051-2363457-1 | High | 已修 `131a0d15` | 0 | 前輪已核對交接及產出 commit。 |
| V051-131a0d1-1 | High | 已修 `1025a1ed` | 0 | `3108aac0` 補回實際 rollback。 |
| V051-131a0d1-2 | High | 已修 `1025a1ed` | 0 | 依裁決移除 PATH 交易狀態。 |
| V051-131a0d1-3 | Medium | 已修 `0eebfb42` | 0 | 本輪未改環境變數別名接線。 |
| V051-131a0d1-4 | High | 已修 `0eebfb42` | 0 | 本輪未改 pyc 判定。 |
| V051-131a0d1-5 | Medium | 已修 `0eebfb42` | 0 | 廣播後重試測試保留。 |
| V051-131a0d1-6 | High | 依裁決不處理 | 0 | Windows 集合待原生收集。 |
| V051-131a0d1-7 | Medium | 已修 `0eebfb42` | 0 | 原生 handle 實跑待安排。 |
| V051-131a0d1-8 | High | 已修 `1025a1ed` | 0 | 原始紅燈來源缺口依後續裁決結案。 |
| V051-0eebfb4-1 | High | 已修 `1025a1ed` | 0 | rollback 不再還原 PATH。 |
| V051-0eebfb4-2 | High | 已修 `1025a1ed` | 0 | rollback 不再處理 PATH；直接重試情境已恢復。 |
| V051-0eebfb4-3 | High | 已修 `1025a1ed` | 0 | 原始紅燈來源缺口依後續裁決結案。 |
| V051-1025a1e-1 | High | 已修 `7e714bd4` | 0 | 五種引號及相鄰不同引號符合收斂裁決。 |
| V051-1025a1e-2 | High | 已修 `3108aac0` | 0 | 原 rollback 節點及斷言已恢復。 |
| V051-1025a1e-3 | Medium | 依裁決不處理 | 0 | 編排者接受替代修前證據。 |
| V051-c906408-1 | High | 已修 `7e714bd4` | 0 | 同一引號缺口依收斂裁決結案。 |
| V051-c906408-2 | High | 已修 `7fd094b0` | 0 | 原直接重試情境及斷言已恢復。 |
| V051-7fd094b-1 | High | 已修 `7e714bd4` | 0 | formatter 與受控解析器共用五字元常數。 |
| V051-7fd094b-2 | High | 已修 `7fd094b0` | 0 | 重試專屬突變使排序斷言轉紅。 |
| V051-7fd094b-3 | Medium | 已修 `ccb35f73` | 0 | 前輪已核對補充紅燈及雜湊。 |
| V051-ccb35f7-1 | High | 已修 `7e714bd4` | 0 | U+201A、U+201B 與兩個失敗出口均已涵蓋。 |

## C 完整性核對

| 項目 | 狀態 | 證據 |
|---|---|---|
| 先提供紅燈，再修正 finding | 完成 `7e714bd4` | [紅燈紀錄](~/.cache/serialwrap-cargo/v051-inst4/inst4-f7-red.log) 為 5 passed、3 failed；產品雜湊可重建為 `ccb35f73` 產品碼加共用常數，測試雜湊與修正 commit 一致。[綠燈紀錄](~/.cache/serialwrap-cargo/v051-inst4/inst4-f7-green-focused.log) 為 8 passed，產品與測試雜湊均對上 `7e714bd4`。 |
| 不放寬既有斷言、不刪除或改名測試 | 完成 `7e714bd4` | 逐檔檢查本輪 diff：既有斷言與 nodeid 保留；測試加入特殊字元路徑。 |
| 回報 finding 對照及可追溯驗收 SHA | 完成 `7e714bd4` | 實作者回報列出 finding、commit 與紅綠燈；雜湊已核對。 |
| 五字元共用常數、相同字元成對跳脫 | 完成 `7e714bd4` | [產品 formatter](crates/sw-cli/src/user_path.rs:18) 與[受控解析器](crates/sw-cli/tests/mgmt_update.rs:35) 共用常數；逐字元成對輸出。 |
| 五種字元、相鄰不同引號及兩個失敗出口 | 完成 `7e714bd4` | 測試路徑含五種字元及相鄰 `‘‚`；[bundle update 失敗出口](crates/sw-cli/tests/mgmt_update.rs:2815)與 [setup 失敗出口](crates/sw-cli/tests/mgmt_update.rs:2902) 均解析並比對完整路徑。 |
| 不改 PATH 重排、rollback、原值紀錄與重試語意 | 完成 `7e714bd4` | 產品 diff 僅改提示 formatter；既有重試測試情境與斷言保留。 |
| 不透過 WSL interop 執行 Windows 程式 | 完成 `7e714bd4` | 本輪以純 Rust 受控解析器驗證，未呼叫 `powershell.exe`。 |

本輪在指定 `CARGO_TARGET_DIR` 執行 `cargo test -p sw-cli --features test-fakes --test mgmt_update inst4_ -- --nocapture`：**8 passed、0 failed**。`git diff --check` 通過，審查後工作樹乾淨。依要求未跑完整 pytest、Docker 或 bundle 測試。

## B 新發現

NO FINDINGS

## 既有碼待辦（不計入結論）

- Windows 原生 User PATH／廣播、daemon handle 與 Windows L1 集合仍待編排者安排；本輪受控解析測試不代表原生驗證完成。
- 實作者回報的既有 R-21 evidence 失敗及 R-19／R-22 warnings 留待其權責範圍處理；本輪未重跑 policy gate。
- 本執行環境未提供核實或切換至指定 `gpt-6.1-terra xhigh` 的方法。

## 對裁決的異議（不計入結論）

無。

結論：可放行