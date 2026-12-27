> 審查者：gpt-6.2-astra（pi API，擁有者 2026-12-25 指定）

（pi API 額度用完，本次實際由 codex 訂閱的 gpt-6.2-astra 執行）

## A 前輪 finding 核對

| 編號 | 原嚴重度 | 狀態 | 累計未修輪數 | 說明 |
|---|---|---|---:|---|
| V053-cd6cb90-1 | High | 已修 `849002f1f` | 0 | 排除清單、虛擬 console 配對及開埠要求共用 `physical_com()`。`COM5`、`com5`、`\\.\COM5` 的交叉排除測試通過。[名稱比對](crates/sw-pal/src/share_device.rs:17) |
| V053-cd6cb90-2 | High | 已修 `849002f1f` | 0 | 分享入口會拒絕 `exclude_coms: COM5`、`[5]`、`[null]` 及 `windows: []`。定向測試確認回傳 2、未進入初掃、未建立 state 目錄。一般 daemon 沿用既有解析。[分享入口](crates/sw-daemon/src/daemon_main.rs:1507) |
| V053-cd6cb90-3 | High | **未修** | 1 | 已修復「登錄先看到 A，但身分未知」及「登錄先看到 A，來源隨即回空」兩案。反向順序仍有缺口：守衛查登錄時 COM5 尚未出現，緊接的 `inner.scan()` 看到 A 並回傳 COM5，卻未設定 `seen`。若 A 在開埠前拔除，下次兩邊都回空也不會撤銷；其後 B 取得 COM5，守衛可把 B 登記為本世代第一塊板。應讓來源的正向快照也登記「已見」，並測 `僅來源見 A → 空快照 → B`，斷言空快照即通知停止、B 的底層 open 為零。此為靜態核對。[守衛登記位置](crates/sw-pal/src/share_device.rs:69) · [來源快照處理](crates/sw-pal/src/share_device.rs:93) · [Windows 來源的第二次列舉](crates/sw-pal/src/device_source/windows.rs:49) |
| V053-cd6cb90-4 | Medium | 已修 `849002f1f` | 0 | Windows 分支在接管 handle 前查 `GrantedAccess`，缺少 `FILE_WRITE_DATA` 即拒絕。呼叫位置早於初掃。Windows 原生行為尚未實跑，新增 daemon 測試的假綠問題另列 B-1。[權限檢查](crates/sw-pal/src/share_pipe.rs:39) · [啟動順序](crates/sw-daemon/src/daemon_main.rs:1472) |
| V053-cd6cb90-5 | Medium | 已修 `849002f1f` | 0 | manager 將該次開埠作業的取消狀態傳入 backend。分享端在退避期間及登錄查核後重查取消；忙碌時執行 `device.release` 的整合測試通過。測試計數的時序問題另列 B-2。[作業取消判定](crates/sw-core/src/session_manager.rs:4815) · [退避迴圈](crates/sw-pal/src/share_device.rs:117) |
| V053-cd6cb90-6 | High | **未修** | 1 | 原例 `--help -- --share-device` 已修。預掃仍會把 `--help` **之後**、終止符之前的文字當成分享選項，改用乾淨環境解析。實測 `SERIALWRAP_TCP_PORT=bad` 時，普通 `--help` 與 Python 基線都回 1；Rust 的 `--help --share-device COM5` 卻回 0 並輸出 help。應依正式 parser 的順序判定模式，先遇到 help 就沿用一般啟動的環境解析與輸出路徑。[模式預掃](crates/sw-daemon/src/daemon_main.rs:1422) · [一般解析順序](crates/sw-daemon/src/daemon_main.rs:1443) |
| V053-cd6cb90-7 | Medium | 已修 `5585df909` | 0 | 新測試注入含 COM8 的裝置快照，核對 bind、attach、recover、release 與 device.attach 的回覆及錯誤，並在 fake 查找裝置前記錄全部底層 open 要求。本輪整合測試通過。[底層記錄與 RPC 斷言](crates/sw-daemon/tests/share_startup.rs:189) |
| V053-cd6cb90-8 | Medium | 已修 `849002f1f` | 0 | endpoint 契約將十進位 port 限為 `1..65535`。Python 契約測試實跑確認 `65535` 通過、`65536` 和 `0` 被拒絕。[契約](contracts/rpc_schema.json:9177) · [邊界測試](tests/test_share_startup_contract.py:31) |

## B 新發現

1. **單 COM 開埠。** 正式啟動先安裝 `ShareSerial`，再進行初掃並將同一 backend 交給 manager。未發現限制建立前開 UART，或將 COM6、COM7、COM8 送到底層的路徑。指定名稱仍可能在同一分享世代指向替換板，見 A-3。[守衛安裝](crates/sw-daemon/src/daemon_main.rs:1518) · [初掃與 manager 組裝](crates/sw-daemon/src/daemon_main.rs:1712)
2. **無有效分享參數。** 無參數啟動的 endpoint、lock 與正常停止測試通過。help 優先時仍有外部可觀察的差異，見 A-6。以 `SERIALWRAP_TCP_PORT=bad`、隔離的 `HOME` 分別執行 `python3 -B serialwrapd.py` 與本輪建置的 `serialwrapd`，結果如下。

| 實際 argv | Python 基線 | Rust `849002f1f` |
|---|---|---|
| `--help` | rc 1，stdout 空，stderr 為 port 解析錯誤 | rc 1，stdout 空，stderr 為 port 解析錯誤 |
| `--help -- --share-device` | rc 1，stdout 空，stderr 為 port 解析錯誤 | rc 1，stdout 空，stderr 為 port 解析錯誤 |
| `--help --share-device COM5` | rc 1，stdout 空，stderr 為 port 解析錯誤 | **rc 0，stdout 248 bytes，stderr 空** |

已逐筆核對 `75ca4fa93`、`5585df909`、`849002f1f`，區間內無 merge commit。下列 `light-slot` 均為 `~/b-log/rust-refactor/exec/v053/bin/light-slot`，Cargo 使用指定的 `solrev-v053-v053-share-target`，各組依序執行。

| 實際測試命令 | 最後一行結果 |
|---|---|
| `PYTHONDONTWRITEBYTECODE=1 light-slot python3 -m pytest -q -p no:cacheprovider tests/test_share_startup_contract.py tests/test_changelog_fragments.py` | `3 passed in 0.37s` |
| `light-slot cargo test -p sw-daemon --features test-fakes --test share_startup` | `test result: ok. 8 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 1.27s` |
| `light-slot cargo test -p sw-pal --features test-fakes --test share_device` | `test result: ok. 14 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 3.65s` |
| `light-slot cargo test -p sw-daemon --features test-fakes --test daemon_process no_args_uses_env_paths -- --exact` | `test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 56 filtered out; finished in 0.11s` |

**V053-849002f-1 [Medium]** [share_startup.rs:122](crates/sw-daemon/tests/share_startup.rs:122) — daemon 的 pipe 讀端案例使用空的私有根。即使退回舊 Windows 行為、錯誤接管讀端，啟動仍會因缺少 COM5 target 在初掃前回 2。此時 `InitialScan` 未出現、底層 open 為零，三個斷言都會通過；已建立的 `state` 目錄只觸發 `forget(read)`。PAL 單元測試能檢查讀端權限，這支整合測試卻無法證明 daemon 在正確位置拒絕。應提供合法 COM5 target 與裝置快照，以同一 fixture 的寫端證明可到 `InitialScan`，再以讀端斷言 rc 2、未建立 state、零 open。[缺 target 的退出分支](crates/sw-daemon/src/daemon_main.rs:1597) · [目前斷言](crates/sw-daemon/tests/share_startup.rs:133)

**V053-849002f-2 [Medium]** [share_startup.rs:179](crates/sw-daemon/tests/share_startup.rs:179) — 取消測試在**送出** `device.release` 前取樣 open 次數。若此時 `before=1`，測試執行緒或 RPC 處理延後超過首輪 100 ms 退避，backend 可在收到取消前合法重試一次。即使取消生效後完全沒有 open，第 183 行仍會因 `2 != 1` 誤報。本輪實跑通過；這個反例由取樣順序即可確認。應以可控制的時鐘或同步點固定第一次 `Held`，待該次作業登記取消後再推進退避期限，並斷言 release 成功且底層計數維持 1。[首輪退避](crates/sw-pal/src/share_device.rs:115)

兩個指定模型的 pi API 本輪均因額度不足拒絕請求；本報告由工作線啟動的 Codex 訂閱 `gpt-6.2-astra` 完成。原生 Windows、實體 UART 與 Z2 發布門檻未實跑。審查結束時工作樹乾淨。

## 既有碼待辦（不計入結論）

無。

## 對裁決的異議（不計入結論）

無。

結論：需修正