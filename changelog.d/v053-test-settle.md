---
type: chore
scope: tests
---

0.5.3 測試決定性（二）：測試台改以「靜止」推進假時鐘，根治高負載下假時間跑在處理之前的偶發失敗。只改測試、測試替身與 `test-fakes` 下的觀察點，正式產物不變。

- **靜止判定**（`sw_pal::fakes::settle`）：每個 `FakeClock` 帶一個追蹤器。actor、reader、TxWriter、op lane、login、開埠與持久化工作者、drain、state store、ConsoleHub（含 pending 滿載的重試睡眠與真實 poll／WSAPoll 等待）、human TX pump、event matcher 等執行緒登記為單位，只有停在等待點、且喚醒條件（假時鐘期限、世代、待處理輸入）未成立時才算閒；全部閒置才推進假時鐘或注入 RX。忙碌的單位連續 10 秒沒有做完任何一段工作（沒有再停放）才算卡住並失敗、列出尚未處理完的項目；仍有進展時從最後一次進展重算，總等待以 120 秒為限。RX 等待者在呼叫測試鉤子（會放掉鎖）之後，以判定時刻的世代停放，鉤子期間的變更不會被誤判為靜止。
- **測試台**：`ActorRig::advance`／`inject_rx`、`CoreHarness::advance`、新增的 `ManagerRig::settle`／`advance`、`command_exec` 的 `advance_until`／`request_advancing`、`i363` 的 `advance_to`、`ServiceRig::settle` 改用靜止判定；移除 `advance_until` 的 3 ms 與 `inject_rx` 的 30 ms 固定睡眠，以及 `ServiceRig::settle` 的「150 ms 內無新寫入」判定。非 threaded `FakeClock` 的自推等待在每一片推進前同樣等到靜止。各測試檔中「推進後睡一下讓執行緒處理」與受追蹤執行緒的負向等待改為等到靜止；以實時為上限的推進迴圈改為步數上限（步數＝舊實時上限 ÷ 舊每步睡眠）；背景自由推進時鐘的驅動器每步之前先等到靜止。觀察對象含未追蹤執行緒（custody、event dispatcher、真行程等）或量測實時的睡眠保留原寫法。`dispatch` 中三支 issue 281 動態偵測案例（`issue281_rust_alias_list_actual_response_validates_rpc_schema`、`issue281_unassign_re_resolves_live_selector_before_and_after_restart`、`issue281_unassign_same_as_automatic_does_not_reappear_after_restart`）改為等動態偵測建立 session 的明確事件（同檔其他動態偵測案例的寫法），不再依賴建置收尾的靜止時刻。`ActorRig` 的同步請求與 `wait_for`／`wait_running`／`wait_done`／`wait_state` 的 5 秒實時上限改為「自最後一次進展起算」（假時鐘、actor 已分派的事件、RX 交付、op 完成、假裝置 TX／RX、WAL 序號任一變動即重算，總計 120 秒為限），注入延遲下排在積壓事件之後的請求不再被誤判為逾時，真的卡住時仍在 5 秒後失敗。`i363` 的 `advance_to` 送出 Tick 之後也等它處理完。
- **刻意停住**：測試以 stall 宣告刻意停住的執行緒（BatchGate、各種暫停鉤子、`block_open`、FakeDevice 的 `BlockForever`／`hold_rx_reads`、`FakeWalFs` 的寫後暫停、以 `stall_recv_timeout` 扣住的回顯與 reader／writer 屏障、`dispatch` 的開埠閘門等），放行之前不計入、放行之後到接手之前算忙。測試持有 `FakeClock::sleeps` 鎖凍結自推時，等鎖的產品執行緒同樣視為 stall，鎖放開即算待處理。
- **變慢手段**：`SERIALWRAP_TEST_SETTLE_DELAY_MS`（如 `actor=200,reader=200`）讓 actor、reader、TX 寫入、event matcher、ConsoleHub 每次處理前延遲固定毫秒，供重現與驗證（只在 `test-fakes`）。
- **hosted Windows**：`test_native_av_sim_helper_holds_wal_and_writer_completes` 先以 helper 的 go／ack 交握確認持有窗口與輪替重疊，再進入原本的連續寫入。
- **`test_av_sim_write_latency_p99_is_bounded`**：不再於共用機器量實時 p99（負載高時誤紅），改以可計數的事實直接證明「外部程式占用檔案時寫入不被重試或等待拖住」：每筆 append 期間零睡眠、零條件等待；每筆 append 對每個檔案至多嘗試一次 rename；被拒後的下一次嘗試在邏輯時間上不早於最短退避；干擾確實發生且記錄不遺失。nodeid 不變；「被拒後睡眠再重試」「立即原地重試」「忽略退避時間戳」「以條件等待占用者」四種突變皆轉紅。實時延遲（p99 ≤ 100 ms、最大值 ≤ 600 ms）仍由 OD-22 的 Spike 3（`scripts/stage0/spike3_win_wal.py`）在 Windows host 量測。
