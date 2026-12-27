> 審查者：gpt-6.2-astra（pi API，擁有者 2026-12-25 指定）

（pi API 額度用完，本次實際由 codex 訂閱的 gpt-6.2-astra 執行）

## A 前輪 finding 核對

| 編號 | 原嚴重度 | 狀態 | 累計未修輪數 | 說明 |
|---|---|---|---:|---|
| V053-a3e2c8c-1 | Medium | 已修 `6ff8520bd` | 0 | 實跑前確認配對建置目錄 `share-e2e` 不存在。先單獨執行 `sw-cli`，兩個非法邀請案例均得到 `SHARE_INVITE_INVALID`，刻意只複製 CLI 的缺件案例得到 `SHARE_TUNNEL_UNREACHABLE`。原先對 crate 測試順序的依賴已消除。指定 Cargo target 時的另一項路徑錯誤見 B-2。 |

## B 新發現

| 審查清單 | 核對結果 |
|---|---|
| 1．秘密外流 | 本輪新增的停止通知只含 `ok` 與 `error_code`。兩層 helper 以私有 stdin 接收資料，argv 只有執行檔名。假 provider、helper stderr、CLI 錯誤輸出及測試目錄檔案的定向案例均通過。使用者直接執行 `connect 'sw1:…'` 時，原始 CLI argv 仍含碼，`--code-stdin` 可避免；本輪未做跨 UID 的 `/proc` 實測。[CLI 啟動 helper](crates/sw-cli/src/share_client.rs:81)、[代理啟動](crates/sw-share/src/client_main.rs:515)、[檔案檢查](crates/sw-share/tests/client_bench.rs:276) |
| 2．故障、誤投與重送 | 代理失聯與 submit 回覆遺失案例均通過。設 `--retries 3` 仍只送一次，啟動本機 daemon 次數為零。正式停止、單獨撤權、網路中斷與 helper 被殺的定向案例也通過。**正式停止恰好撞上已派送的 submit 時，仍會丟失該次命令結果**，見 B-1。[故障測試](crates/sw-cli/tests/share_proxy_failure.rs:8)、[停止與行程終止測試](crates/sw-share/tests/transport.rs:482) |
| 3．目錄、socket 與其他本機使用者 | 實測確認目錄 `0700`、socket `0600`、同 UID 可連線，並拒絕不合規目錄。Linux 的 accept 路徑另以 `SO_PEERCRED` 比對有效 UID。跨 UID 拒絕屬原始碼核對，本輪未以第二個帳號實跑。[權限與 peer 檢查](crates/sw-pal/src/share_client.rs:21)、[權限測試](crates/sw-pal/src/share_client.rs:210) |
| 4．既有 connect／benches／forget | 本輪未改固定 bench 的正式 CLI 路徑。既有 `mgmt_connect` 17 項、`cov_remote_benches` 7 項及固定 bench 與臨時代號共存的 forget 案例均通過。[共存測試](crates/sw-share/tests/client_bench.rs:474) |

逐筆核對了 `1f8b907c1`、`6ff8520bd`、`b3b045ef8`，範圍內沒有 merge commit。指定 pi API 的 `openai/gpt-6.2-astra` 與 `anthropic/claude-fable-5-2` 均因帳戶額度不足，在產生審查內容前退出。**指定模型的正式審查未完成**。以下區分本機實跑與靜態反例。測試後 `git status --porcelain=v1` 無輸出。

**實跑紀錄。** 表中 `light-slot` 為 `~/b-log/rust-refactor/exec/v053/bin/light-slot`。Cargo 均使用指定的 `CARGO_TARGET_DIR=~/.cache/serialwrap-cargo/solrev-v053-v053-share-target`。pytest 正常載入專案 `conftest.py`。

| 實際命令 | 最後一行 |
|---|---|
| `PYTHONDONTWRITEBYTECODE=1 light-slot python3 -m pytest -q -p no:cacheprovider tests/test_share_client_contract.py tests/test_share_gateway_contract.py` | `8 passed in 0.59s` |
| `light-slot cargo test --locked -p sw-cli --features test-fakes --test mgmt_connect --test share_connect --test share_proxy_failure` | `test result: ok. 2 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.00s`（三個 target 分別通過 17、3、2 項） |
| `light-slot cargo test --locked -p sw-share --features test-fakes --lib --test client_bench --test transport` | `test result: ok. 8 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 6.20s`（分別通過 1、11、8 項） |
| `CARGO_BUILD_TARGET=x86_64-unknown-linux-gnu light-slot cargo test --locked -p sw-cli --features test-fakes --test share_connect` | ``error: test failed, to rerun pass `-p sw-cli --test share_connect` ``（exit 101，1 passed、2 failed） |
| `light-slot cargo test --locked -p sw-pal --lib private_socket_and_directory_reject_shared_mode_and_symlink` | `test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 133 filtered out; finished in 0.00s` |
| `light-slot cargo test --locked -p sw-cli --features test-fakes --test cov_remote_benches` | `test result: ok. 7 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.01s` |
| `PYTHONDONTWRITEBYTECODE=1 light-slot python3 -m pytest -q -p no:cacheprovider tests/test_changelog_fragments.py` | `1 passed in 0.21s` |

**V053-b3b045e-1 [High]** `crates/sw-share/src/wire.rs:443` — 正式停止可以覆寫已派送 submit 的結果。具體交錯是私有 daemon 已接受命令並回 `cmd_id`，`gateway.handle()` 釋放派送鎖，停止執行緒隨即撤權並設 `run=false`，接著 worker 把已取得的成功回覆改成 `SHARE_ENDED`。代理會原樣交給 CLI，呼叫者既拿不到 ticket，也看不到 `SHARE_OUTCOME_UNKNOWN`。同一分支也能覆寫閘道已判定的「結果未知」。這是靜態可達交錯，現有綠燈案例是在沒有在途 submit 時停止。修法是保留鎖內已完成的逐請求結果，將停止通知另送一次；代理若在 submit 尚無可確認結果時只收到停止通知，應將 bench 設為 `ended`，對該次 submit 回 `SHARE_OUTCOME_UNKNOWN`。用同步點固定「已派送、尚未寫回、此時 stop」，斷言派送一次且 CLI 收到 ticket 或結果未知。[派送與 ticket](crates/sw-share/src/gateway.rs:443)、[覆寫位置](crates/sw-share/src/wire.rs:442)、[代理回傳](crates/sw-share/src/client_main.rs:459)

**V053-b3b045e-2 [Medium]** `crates/sw-share/tests/support/binaries.rs:18` — 指定本機 target triple 即可使兩個邀請解析案例在啟動 CLI 前失敗。上述 `CARGO_BUILD_TARGET=x86_64-unknown-linux-gnu` 實跑中，Cargo 成功把兩支執行檔建在 `share-e2e/x86_64-unknown-linux-gnu/debug/`，測試卻固定查 `share-e2e/debug/`，兩項都在第 20 行 assertion 失敗。此外，專案 WSL→Windows runner 會切到 staging 目錄執行測試，測試內啟動建置也依賴當地有可執行的 Cargo 和 workspace。修法是由建置端讀 Cargo `compiler-artifact.executable` 取得兩個實際路徑，將配對產物交給測試；Windows runner 一併 staging 兩支執行檔。保留只複製 CLI 的獨立缺件案例。[建置及路徑推算](crates/sw-share/tests/support/binaries.rs:9)、[Windows 執行目錄](scripts/rust/win-runner.sh:258)

**V053-b3b045e-3 [Medium]** `crates/sw-share/src/gateway.rs:284` — 停止通知取用 `s.peer` 時漏查八小時授權期限。靜態反例是 peer 仍連線、時間剛到八小時，監管迴圈尚未關 socket，也沒有新請求觸發 `clear()`，此時 owner 停止分享。同一刻 `active(id)` 已是 `false`，`revoke_peer()` 卻仍選中該 id，worker 可以向已到期連線送 `SHARE_ENDED`，與契約的「僅對當時已認證的連線」不符。修法是在同一把鎖內共用 `active` 的期限判定，僅保存仍有效的 peer，再清除狀態。用假時鐘核對八小時前一刻與恰好到期兩個邊界。[停止時取 peer](crates/sw-share/src/gateway.rs:282)、[有效期限判定](crates/sw-share/src/gateway.rs:300)、[通知發送](crates/sw-share/src/wire.rs:434)

**V053-b3b045e-4 [Medium]** `crates/sw-share/tests/client_bench.rs:162` — 新增的冷建置發生在測試邀請公布之後。`Fixture::new()` 先用真實單調時鐘公布五分鐘有效的邀請，第一次執行 CLI 才編譯兩個 crate。若慢速 runner 的乾淨建置耗時 301 秒，合法邀請在送出 claim 前已過期，預期成功的 connect 會得到 `SHARE_INVITE_INVALID`。本機未達該時長，這是依兩處呼叫順序與明確期限核對的反例。修法是在建立 gateway、公布邀請之前取得配對執行檔，再把其路徑交給 fixture。[公布邀請](crates/sw-share/tests/client_bench.rs:101)、[首次建置](crates/sw-share/tests/client_bench.rs:162)、[300 秒判定](crates/sw-share/src/gateway.rs:381)

**V053-b3b045e-5 [Medium]** `crates/sw-share/tests/client_bench.rs:526` — 正式停止測試在取得 daemon 呼叫次數後才呼叫 `stop()`。若測試執行緒在兩者之間被暫停，代理每秒一次的合法 `session.list` 可以在撤權前完成；最後的總數斷言就會把這筆呼叫誤算為撤權後派送。本輪一般排程下該測試通過。修法是在 `stop()` 返回後取基準，再執行 `benches` 與 `--bench … session list` 並核對零新增；如需驗證撤權瞬間，以派送鎖內的同步點記錄基準。[測試取樣](crates/sw-share/tests/client_bench.rs:526)、[代理健康查詢](crates/sw-share/src/client_main.rs:400)

**V053-b3b045e-6 [Low]** `docs/share-uart.md:34` — 操作者讀到 `benches` 狀態說明時，仍會看到「現有 W3 只關閉撤權 stream，沒有 `ended` 通知」，與本輪正式停止實作及同頁末段矛盾。將該句改成「正式停止可送出已認證的 `ended`；單獨撤權或傳輸失聯不能據此判定分享已停止」即可。[操作說明](docs/share-uart.md:34)、[本輪更新的停止說明](docs/share-uart.md:272)

## 既有碼待辦（不計入結論）

無。

## 對裁決的異議（不計入結論）

無。

結論：需修正