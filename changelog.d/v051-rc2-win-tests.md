---
type: fix
scope: tests
---
0.5.1 rc.2 修正 Windows 原生 L1 的測試可攜性（不改產品碼）：`cargo_l1_results.py` 只採計 libtest `failures:` 段之前的結果行，父行程 panic 訊息內嵌的子行程輸出不再造成重複 nodeid。

`ServiceRig` 新增 `RigPathStyle`：預設仍為 POSIX；把真實暫存路徑寫進 YAML 的 issue 311／312 測試改用 `Native`，在 Windows 依 `ntpath` 解析 `C:\…` 的 agent log 目錄，不再被接到 `/fake/profiles` 之後。

issue 311／312 視窗回歸測試在 Windows 原生的第二層修正：agent log 預期內容改依 Python 文字模式（Windows `\r\n`）比對；事件規則完成的同步點另等 counter 寫回，避免下一筆 match 遇到同規則仍 busy 而被丟棄；over-1024 逐 byte echo 驗證依擁有者 2026-12-02 裁決改為結尾比對：逐 byte 只以不 sleep 的輪詢等 fake reader 恰讀出一 byte、EventEngine 之後的 observer 收到該次遮罩 chunk，console、WAL、mirror、agent log 與 event.tail 在整行結束後一次比對完整內容，不再因測試逐 byte 讀檔把 echo 拖過產品實時 5 秒的手動窗口（產品面加固另案處理）。

`issue312_unfinished_wal_record_survives_abrupt_process_exit` 依 `session.console_attach` 回應的 `transport` 選擇 console 連線：Windows 原生（`tcp`）以 loopback TCP 連線並先讀掉 Telnet greeting，POSIX 照舊開 PTY。

`daemon_process` 7 個依賴 PTY 假 DUT 的 wal_dir 測試依 OD-95 只在 POSIX 執行；另以 in-process daemon（FakeSerial）新增 4 個跨平台測試，在子行程以指定工作目錄啟動，涵蓋相對 `SERIALWRAP_WAL_DIR`、config 相對路徑的 `..`、system config 複製固化與重啟、config 目錄 symlink 後的 `..`。

handoff 證據目錄改在執行期決定基底：執行期 `CARGO_TARGET_TMPDIR`（本平台絕對路徑）優先，其次為本平台是絕對路徑的編譯期值，否則改用 `std::env::temp_dir()`；交叉建置的 Windows 執行檔不再在 `C:\home\…` 留下目錄。

issue 281 的 alias.list JSON Schema 驗證器改由 `SW_TEST_PYTHON` 指定直譯器（預設 `python3`），先探測能否匯入 jsonschema；不可用時回報「直譯器不可用」，不再誤報為 schema 不符。`win-runner.sh` 轉送 `SW_TEST_PYTHON`（WSL 路徑轉成 Windows 路徑）。

`i294_r7_absolute_deadline_is_not_restarted_before_snapshot_wait` 與 `self_test_during_recover_after_boot_done_is_passive` 推進 FakeClock 前，改以 regex 等待已起算期限（`regex_wait_checks`）為同步點，不再於救援等待起算前推進而永不到期；判準與實時逾時不變。`self_test_during_recover_after_boot_done_is_passive` 另有一個成因：ActorRig 的非 threaded FakeClock 會在 regex 等待內自行推進（約 1 s 實時就耗盡 2 s 首鍵等待），測試執行緒在注入 boot_done 前被搶占時首鍵等待在 U-Boot quiet 解除前到期、Ctrl-D 被拒而 Recover 不回覆；改為情境期間持有 `FakeClock::sleeps` 鎖凍結自行推進，到測試自己推進時鐘前才釋放，self-test 被動回覆的 1 s 實時上限改為安全網。推進時 actor Tick 觸發的 READY 再確認 reprobe 若晚於 Ctrl-D 才清 RX 視窗，Recover 仍會看不到 prompt；此交錯涉及產品 reprobe 與 READY recover 並行，未以測試修正，轉觀察。

rc.2 第 2 類偶發失敗（測試時序問題、產品行為正確）只改測試的等待時機與條件，判準不變：`issue312_f7_partial_echo_line_end_masks_prefix_in_rx_order` 釋放 writer 前改等 reader 已把部分 echo 後的 RX 行尾發布到 WAL 與 human console，不再以 fake 讀取計數當作 daemon 已處理。`i294_r19_timeout_submit_interleavings_preserve_pending` 的「決策後新 human submit 可在 timeout hook 釋放前入列」改為在 hook 仍卡住時等待入列事件（10 s 安全網，短於 hook 自身 30 s 的自行釋放），不再以 100 ms 實時上限判定。`issue311_secret_split_across_one_byte_rx_chunks_is_masked` 每個 byte 改等該次 read 的 RX WAL row 寫出後再檢查列數與遮罩內容（fake 讀取計數在 reader 寫 WAL 前就遞增）；逐 byte 迴圈期間持有 ServiceRig 的 `FakeClock::sleeps` 鎖凍結登入等待的自行推進，避免測試的實時延遲被換成假時間、使登入在 echo 送完前逾時。

`bc16_window` 的 agent log 預期內容改依 Python 文字模式比對（Windows `\r\n`，與 issue 311／312 相同的 `text_mode_bytes` 作法）：新增 `agent_log_text`，`close_sample` 的 `EndsWith` 收尾標記與六出口／async／C13／C20a／wall skew 的 agent log 精確比對都先轉成本平台的文字模式位元組；WAL、mirror、console、result_tail 與空出口檢查不變。POSIX 行為不變。

Windows gate 腳本對 WSL interop 的暫時性失敗（hv_sock 配置失敗導致 `cmd.exe` 偶發無法啟動）加有界重試：`win-runner.sh` 的 `cmd.exe /c exit 0` preflight 與 `%LOCALAPPDATA%` 讀取、`win-stage-lib.sh` 的 `%LOCALAPPDATA%` 讀取，最多 4 次、間隔 2／5／10 s；全失敗時印出最後一次的 rc 與 stderr，之後的訊息與結束碼不變（fail-closed）。測試執行檔的啟動與有副作用的呼叫不重試。新增 `tests/test_rust_win_probe_retry.py`。
