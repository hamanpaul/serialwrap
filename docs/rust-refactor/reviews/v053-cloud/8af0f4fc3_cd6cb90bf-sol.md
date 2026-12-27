> 審查者：gpt-6.2-astra（pi API，擁有者 2026-12-25 指定）

（pi API 額度用完，本次實際由 codex 訂閱的 gpt-6.2-astra 執行）

## A 前輪 finding 核對

無。

## B 新發現

1. **單 COM 開埠。** 正式啟動先安裝 `ShareSerial`，再執行初掃並建立 manager。初掃、重掃、忙碌重試與手動 RPC 都沿用受限的 serial backend。未發現把 `COM6` 傳到 Windows serial backend 的路徑，也未發現建立守衛前就開啟 UART。但守衛可能開到原應排除的 `COM5`，或把同號替換板納入原分享世代。見第 1～3 項。[守衛安裝](crates/sw-daemon/src/daemon_main.rs:1515) · [初掃與 manager 組裝](crates/sw-daemon/src/daemon_main.rs:1709)
2. **未指定分享參數。** 一般無參數啟動的實際程序測試通過，使用原環境指定的 endpoint 與 lock，正常停止時回傳 0。參數解析仍有一個可觀察的相容性反例，見第 6 項。

已逐筆核對 `1205fb193`、`861336497`、`9d3fba9c2`、`cd6cb90bf`，範圍內沒有 merge commit。下表為本輪實跑。命令中的 `light-slot` 均使用 `~/b-log/rust-refactor/exec/v053/bin/light-slot`，`CARGO_TARGET_DIR` 均為 `~/.cache/serialwrap-cargo/solrev-v053-v053-share-target`。

| 實際測試命令 | 最後一行結果 |
|---|---|
| `PYTHONDONTWRITEBYTECODE=1 light-slot python3 -m pytest -q -p no:cacheprovider tests/test_share_startup_contract.py tests/test_changelog_fragments.py` | `3 passed in 0.39s` |
| `light-slot cargo test -p sw-daemon --features test-fakes --test share_startup` | `test result: ok. 5 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.02s` |
| `light-slot cargo test -p sw-pal --features test-fakes --test share_device` | `test result: ok. 9 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 3.65s` |
| `light-slot cargo test -p sw-daemon --features test-fakes --lib share_startup::tests::private_root_discards_general_daemon_environment` | `test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 38 filtered out; finished in 0.00s` |
| `light-slot cargo test -p sw-daemon --features test-fakes --test daemon_process no_args_uses_env_paths -- --exact` | `test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 56 filtered out; finished in 0.11s` |

本輪唯一新增的 Python 測試檔已完整執行，使用原有 conftest。以下 Windows 行為依 `cd6cb90bf` 原始碼判定，原生 Windows、實體 UART 與 Z2 發布門檻均未實跑。兩個指定模型的 pi API 均因額度不足拒絕請求，本報告由工作線啟動的 Codex `gpt-6.2-astra` 完成。審查結束時工作樹乾淨。

**V053-cd6cb90-1 [High]** [share_device.rs:31](crates/sw-pal/src/share_device.rs:31) — 虛擬 console 保留埠與開埠要求使用不同的名稱比對。既有 Windows console 接受 `\\.\COM5`；若私有設定以此名稱宣告配對埠，分享端選 `COM5`，排除集合保留前綴，查找鍵卻是 `COM5`。預期初掃前拒絕、零 open，實際可通過守衛並嘗試開啟保留埠。應讓 `exclude_coms`、配對兩端及開埠要求共用同一套實體 COM 正規化，並以兩種名稱交叉驗證。[既有 console 名稱解析](crates/sw-pal/src/console_com0com/windows.rs:540)

**V053-cd6cb90-2 [High]** [daemon_main.rs:1507](crates/sw-daemon/src/daemon_main.rs:1507) — 分享啟動以「沒有 warning」判定排除設定已完整驗證，但既有 `windows_exclude_coms()` 遇到錯誤型別會無聲回傳空清單。例如 `windows: {exclude_coms: COM5}` 少了一層清單，選 `COM5` 時仍可開埠。依本輪私有 CLI 契約，應在初掃前以 rc 2 拒絕。應在分享入口驗證已出現的排除鍵及元素型別，並保留一般 daemon 原有的寬鬆解析。[既有設定載入器](crates/sw-proto/src/config_types.rs:1069)

**V053-cd6cb90-3 [High]** [share_device.rs:65](crates/sw-pal/src/share_device.rs:65) — `identity == None` 同時代表「尚未見過板子」與「已見過板子，但身分查不到」。例如 A 板的 COM5 正忙，首次 PnP 查詢失敗且未設定 USB 排除；在兩次退避檢查之間，B 板取得 COM5。下次檢查會把 B 的身分當成首次識別結果，並沿用 A 的分享世代開埠。另有一個可直接判定的遺漏：若守衛查詢時 COM5 還在，緊接的 `inner.scan()` 已觀察到它消失，該空快照也不會撤銷世代。應區分首次識別與已見但身分未知，將裝置來源觀察到的移除納入同一個撤銷判定；重新開埠時若無法證明仍是原板，就要求重開分享。[掃描結果處理](crates/sw-pal/src/share_device.rs:74) · [核可的換板規則](docs/share-uart.md:178)

**V053-cd6cb90-4 [Medium]** [share_pipe.rs:30](crates/sw-pal/src/share_pipe.rs:30) — Windows 只核對 `FILE_TYPE_PIPE`，誤傳匿名 pipe 的**讀端**也會通過。daemon 隨後初掃並啟動 attach，到寫 endpoint 時才發現回報失敗。預期非法回報 handle 在初掃前以 rc 2 退出，其他 COM 或選定 COM 都沒有開埠嘗試。應在接管 handle 前驗證寫入權限，並以傳入讀端的 Windows 案例斷言 rc、`InitialScan` 與底層 open 次數。[bootstrap attach](crates/sw-daemon/src/daemon_main.rs:1837) · [實際寫入時點](crates/sw-daemon/src/daemon_main.rs:1912)

**V053-cd6cb90-5 [Medium]** [share_device.rs:95](crates/sw-pal/src/share_device.rs:95) — 忙碌重試只監聽整個 daemon 的取消通道。若 Tera Term 持有 COM5，分享 attach 進入退避，此時私有 RPC 執行 `device.release`，session 已開始取消並等待在途開埠結案，底層仍會定期重試。Tera Term 放開後，已取消的作業甚至會先成功開埠，才由上層發現取消並關閉。應讓退避也監聽該次 attach 的取消，或把重試移到持有作業生命週期的一層。測試應在第一次忙碌後送 release，驗證後續底層 open 次數不再增加。[release 等待在途開埠](crates/sw-core/src/session_core.rs:2912) · [成功開埠後才處理取消](crates/sw-core/src/session_manager.rs:7313)

**V053-cd6cb90-6 [High]** [daemon_main.rs:1422](crates/sw-daemon/src/daemon_main.rs:1422) — 分享模式先搜尋整個 argv，會把 `--` 之後的文字也當成啟用條件。具體反例是 `serialwrapd --help -- --share-device`。這次呼叫沒有有效的分享選項；Python 與前版 Rust 均以 rc 0 將 help 寫入 stdout。本版提早進入第一次解析，在第 1429 行把同一份 help 寫入 stderr，擷取 stdout 的呼叫者得到空內容。應按正式 parser 的選項、終止符及 help 順序辨識分享模式，並共用既有的 help 輸出分支。回歸測試須分別比對 rc、stdout 與 stderr。[一般 help 輸出分支](crates/sw-daemon/src/daemon_main.rs:1449)

**V053-cd6cb90-7 [Medium]** [share_startup.rs:132](crates/sw-daemon/tests/share_startup.rs:132) — 手動 RPC 回歸測試丟棄四個回覆。COM6 已由 `ShareSource` 從裝置表排除，`session.attach` 和 `session.recover` 又只使用 selector；COM5 的正向計數可由 bootstrap 提供。因此只拔掉正式組裝點的 `ShareSerial` 包裝、保留掃描過濾，這組零次斷言仍可全綠。應在組裝測試中觀察手動請求確實抵達守衛並遭拒，核對 RPC 結果，再以記錄**所有要求路徑**的底層替身確認零開埠。現有 fake 對未登記的路徑會在增加計數前返回。[RPC 分派](crates/sw-daemon/src/service.rs:1011) · [fake 計數位置](crates/sw-pal/src/fakes/serial.rs:591)

**V053-cd6cb90-8 [Medium]** [rpc_schema.json:9177](contracts/rpc_schema.json:9177) — 私有 pipe 的契約接受 `tcp://127.0.0.1:65536`。搭配合法世代時，這筆回報符合目前的五位數規則，但不可能是 listener 已綁定的 TCP endpoint。應將契約的 port 範圍限定為 `1..65535`，並在新增的 Python 契約測試分別斷言 `65535` 通過、`65536` 拒絕。

## 既有碼待辦（不計入結論）

無。

## 對裁決的異議（不計入結論）

無。

結論：需修正