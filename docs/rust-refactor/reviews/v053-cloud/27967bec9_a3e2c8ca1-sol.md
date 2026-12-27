> 審查者：gpt-6.2-astra（pi API，擁有者 2026-12-25 指定）

（pi API 額度用完，本次實際由 codex 訂閱的 gpt-6.2-astra 執行）

## A 前輪 finding 核對

無。

## B 新發現

核對範圍為 `27967bec9..a3e2c8ca1`，共四筆提交，沒有 merge commit。**指定模型的正式審查未完成**。我實際呼叫了 pi API 的 `openai/gpt-6.2-astra` 與 `anthropic/claude-fable-5-2`，兩者都因帳戶額度不足，在產生審查內容前失敗。以下為本次直接取得的程式碼與測試證據。

| 審查項目 | 核對結果 |
|---|---|
| 1. 秘密外流 | CLI 以私有 stdin pipe 傳碼，兩層 helper 的 argv 都只有執行檔名。TTY 關閉回顯以及正常輸入、Ctrl-C 後還原均實測通過。端到端測試也檢查了測試目錄內的檔案。依設計直接執行 `connect 'sw1:…'` 時，碼仍在使用者啟動的 CLI argv；避免這項曝露的入口是 `--code-stdin`。本輪未做跨 UID 的 `/proc` 實測。[CLI 啟動 helper](crates/sw-cli/src/share_client.rs:81)、[檔案檢查](crates/sw-share/tests/client_bench.rs:276) |
| 2. 故障、誤投與重送 | 代理消失及 submit 回覆遺失案例通過。在設為重試三次的案例中，實測只送出一次 submit，回 `SHARE_OUTCOME_UNKNOWN`，本機 daemon 啟動次數為零。正式的 authenticated `ended` 仍缺發送端，接收端映射測試無法證明端到端可達。[故障測試](crates/sw-cli/tests/share_proxy_failure.rs:8)、[閘道關閉通道](crates/sw-share/src/wire.rs:269) |
| 3. 目錄與 socket 權限 | 建立或重用目錄時核對有效 UID 與 `0700`，socket 設為 `0600`，Linux 每次 accept 後再以 `SO_PEERCRED` 核對 UID。這項結論來自程式碼，未以第二個本機帳號實跑。[目錄檢查](crates/sw-pal/src/share_client.rs:21)、[socket 與 peer 檢查](crates/sw-pal/src/share_client.rs:50) |
| 4. 既有 connect／benches／forget | 未修改的 `mgmt_connect` 17 項與 `cov_remote_benches` 7 項均通過，固定 bench 與臨時代號共存的 forget 案例也通過。新入口測試另有一項可重現的跨 crate 建置順序問題，詳見下方 finding。[共存測試](crates/sw-share/tests/client_bench.rs:474) |

**V053-a3e2c8c-1 [Medium]**　`share_connect` 的結果取決於另一個 crate 是否曾在同一個 Cargo target 建出 helper。首跑 `sw-cli` 時，17 項既有測試全綠，但新測試的兩個非法邀請案例都失敗。預期為 `SHARE_INVITE_INVALID`，實際為 `SHARE_TUNNEL_UNREACHABLE`。接著僅執行 `sw-share` 測試以建出相鄰 helper，再用原命令重跑，兩項立即轉綠，工作樹沒有變更。這使單獨執行 `sw-cli` 時的紅燈無法區分「入口退化」與「根本沒執行邀請解析」。修法是讓跨執行檔測試入口明確建置同一提交的 CLI 與 helper，並傳入兩個產物的位置；缺少 helper 的情境另設案例，明確斷言 `SHARE_TUNNEL_UNREACHABLE`。驗收須從沒有這兩支執行檔的 target 開始。[測試只指定 CLI](crates/sw-cli/tests/share_connect.rs:9)、[CLI 依相鄰路徑尋找 helper](crates/sw-cli/src/share_client.rs:60)、[helper 所屬 crate](crates/sw-share/Cargo.toml:15)

**實跑紀錄**　下表的 `light-slot` 均為 `~/b-log/rust-refactor/exec/v053/bin/light-slot`，Cargo 使用指定的 `CARGO_TARGET_DIR=~/.cache/serialwrap-cargo/solrev-v053-v053-share-target`。命令依序執行。

| 命令 | 最後一行 |
|---|---|
| `PYTHONDONTWRITEBYTECODE=1 light-slot python3 -m pytest -q -p no:cacheprovider tests/test_share_client_contract.py tests/test_changelog_fragments.py` | `2 passed in 0.46s` |
| `light-slot cargo test --locked -p sw-cli --features test-fakes --test mgmt_connect --test share_connect --test share_proxy_failure` | `error: test failed, to rerun pass `-p sw-cli --test share_connect``（exit 101，`share_connect` 兩項失敗） |
| `light-slot cargo test --locked -p sw-share --features test-fakes --test client_bench` | `test result: ok. 10 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 2.51s` |
| 原樣重跑上述 `sw-cli` 命令 | `test result: ok. 2 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.00s`（三個 target 分別通過 17、2、2 項） |
| `light-slot cargo test --locked -p sw-pal --test share_client_tty` | `test result: ok. 3 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.06s` |
| `light-slot cargo test --locked -p sw-cli --features test-fakes --test cov_remote_benches` | `test result: ok. 7 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.02s` |

pytest 正常載入專案 `conftest.py`。測試後 `git status --porcelain=v1` 無輸出。

## 既有碼待辦（不計入結論）

W3 撤權後會關閉通道。W4 能辨識 `SHARE_ENDED`，但現有測試仍無法從正式停止入口收到已認證的結束通知。這項跨段 SPEC-GAP 仍待裁決。[停止路徑](crates/sw-share/src/wire.rs:269)、[接收端測試](crates/sw-share/src/client_main.rs:598)

## 對裁決的異議（不計入結論）

無。

結論：需修正