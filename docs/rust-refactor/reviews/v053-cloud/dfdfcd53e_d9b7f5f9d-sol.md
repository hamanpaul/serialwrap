> 審查者：gpt-6.2-astra（pi API，擁有者 2026-12-25 指定）

（pi API 額度用完，本次實際由 codex 訂閱的 gpt-6.2-astra 執行）

## A 前輪 finding 核對

| 編號 | 原嚴重度 | 狀態 | 累計未修輪數 | 說明 |
|---|---|---|---:|---|
| V053-dfdfcd5-1 | High | 已修 `052fd6e6e` | 0 | 已對照 Rust Linux doctor 的檢查清單與 advisory 集合。漏掉 `dialout`、`wal_writable`，或將失敗的必要項目自行標為 advisory，都會被拒收。兩側實跑的 `dialout` 失敗均未產生毫秒數。[驗證器](scripts/rust/bench_v053/verify.py#L164) |
| V053-dfdfcd5-2 | Medium | 已修 `052fd6e6e` | 0 | 尾端範圍由磁碟快照決定，要求最後 20 個 seq 連續，並另驗 `wal.current_seq`。磁碟最大 seq 為 100、daemon 回 1,000,000 的反例會在計時查詢前被擋下；回零筆也無法通過內容比對。[正式路徑](scripts/rust/bench_v053/scenarios.py#L507) |
| V053-dfdfcd5-3 | Medium | 已修 `052fd6e6e` | 0 | `wait_ready()` 傳入依 profile 建立的裝置順序。兩列都維持 READY、只對調 `device_by_id` 的回歸案例已實跑，驗證器會拒收。[正式路徑](scripts/rust/bench_v053/rig.py#L305) |
| V053-dfdfcd5-4 | Medium | 未修 | 1 | 65,536-byte 分塊已修正，但正式 `rx_full` 仍要求從前景 `stdout` 找到全部 1 MB／4 MB。Python 的 RX 視窗只保留 131,072 字元。我以完整假板資料重建飽和視窗，再呼叫基線的 `rx_text_from()` 與 `_extract_command_stdout()`，得到 129,370／129,371 字元；兩筆都被新驗證器判為截斷。應以送端及 WAL 核對全量，再依產品視窗核對 `stdout`。新增測試直接傳入完整輸出，未經此視窗。[量測入口](scripts/rust/bench_v053/scenarios.py#L479) · [Python 視窗](sw_core/uart_io.py#L2625) · [新增測試](tests/test_rust_bench_v053_round2.py#L80) |
| V053-dfdfcd5-5 | Medium | 未修 | 1 | 新 oracle 直接用解碼後的 WAL 原文計算保留字數與 chunks。Python 與 Rust 都先對**每個 RX chunk** 執行 `clean_text`，假板每列的 `\r\n` 因而會縮短。以完整 10 MB、每塊 8,192 bytes 呼叫 Python 基線的 `clean_text`、`BackgroundCapture.add_chunk()` 和 `get_background_result()`，共 1,221 塊、正常淘汰 702 塊，新驗證器卻回 `capture 範圍或淘汰紀錄不符`。應依基線逐塊清理、略過清理後的空塊，再計算淘汰與分頁。回歸的成功頁應由基線產生。[驗證器](scripts/rust/bench_v053/verify.py#L250) · [Python 接收路徑](sw_core/session_manager.py#L4642) · [Rust 接收路徑](crates/sw-core/src/session_core.rs#L8136) |
| V053-dfdfcd5-6 | Medium | 已修 `052fd6e6e` | 0 | 已記錄查詢前的單調時刻與板端最後成功寫入時刻。剩 15 秒而負載需 30 秒，以及剩 31 秒但第 32 秒才寫完，兩個案例都會被拒收。[期限判定](scripts/rust/bench_v053/scenarios.py#L435) |
| V053-dfdfcd5-7 | High | 已修 `052fd6e6e` | 0 | 三個使用 console 的正式情境均強制使用私有 devpts；開啟前後都核對 daemon 的 mount namespace、master 的 mount ID 與 PTY index。本機的真實私有 PTY 測試已執行，涵蓋有效 master 與關閉後的過期路徑。[開啟位置](scripts/rust/bench_v053/scenarios.py#L151) · [所有權核對](scripts/rust/bench_v053/verify.py#L274) |
| V053-dfdfcd5-8 | Medium | 已修 `d9b7f5f9d` | 0 | 已讀原始 JSON。`meta.commit` 與 `meta.commit_end` 均為 `d9b7f5f9d592772a41eb51f36ec132190e3c5abd`，兩者皆 `dirty:false`。兩側各一輪，四項均為 `INSUFFICIENT`，與報告一致。[原始 JSON](/tmp/sw.KQEN0u/mgmt-final/verify.json) · [量測報告](/tmp/sw.KQEN0u/mgmt-final/verify.md) |

## B 新發現

1. **工作沒做完仍會產生數字。** `memory_capture5` 的新增成功測試只提供一個可查詢的 capture ID，仍取得「5 份 capture」的記憶體樣本。此外，capture 回報超出實際 WAL 的序號也能通過。反方向的兩個誤拒見 A-4、A-5。
2. **隔離核對。** 在本輪三個 console 呼叫路徑，未發現能開到其他工作 PTY 的缺口。另實測發現，主機缺少 `/run/user` 時，即使能建立私有 namespace 和 devpts，worker 仍無法啟動，見第 3 項。

本次由工作線的 Codex 訂閱 `gpt-6.2-astra` 執行。已逐一檢視 `052fd6e6e`、`d9b7f5f9d`，區間無 merge。兩個變更的 Python 測試檔均已實跑，工作樹最後乾淨。

| 實際測試命令 | 最後一行 |
|---|---|
| `~/b-log/rust-refactor/exec/v053/bin/light-slot python3 -m pytest -p no:cacheprovider -q tests/test_rust_bench_v053_round2.py tests/test_rust_bench_v053_verify.py` | `97 passed in 1.21s` |

**V053-d9b7f5f-1 [High]**　新增的成功測試把同一份 capture 算了五次。五次 `command.submit` 都回 `cmd_id='x'`，`result_tail` 每次只提供最近一次的資料，測試仍明確斷言取得 `memory.rss_kb.capture5 = 123.0`。若 daemon 每次覆寫上一份 capture，五次傳輸都能完成，量到的卻是只保留一份的記憶體用量。應保存五個互異的 ID 與各自的 WAL 範圍，在 `_mem_values()` 前確認五份結果仍可按原 ID 讀回，並將現有的重複 ID 輸入改為必須拒收的案例。[成功測試](tests/test_rust_bench_v053_round2.py#L172) · [取樣位置](scripts/rust/bench_v053/scenarios.py#L823) · [指標定義](scripts/rust/bench_v053/metrics.json#L934)

**V053-d9b7f5f-2 [Medium]**　capture 的序號核對只要求回報範圍包住 RX。我以唯一一筆 `seq=100`、內容為 `A` 的 RX 呼叫正式驗證器，回應帶 `from_seq=0, last_seq=1000000, chunks=['A']`，驗證成功。產品建立 capture 時記錄 `current_seq + 1`，接收時將 `last_seq` 更新為實際捕獲的 WAL 序號。應以送出前的 watermark 和本次命令的 TX 界線約束 `from_seq`，並要求 `last_seq` 等於最後一個實際納入 capture 的 RX 序號。測試應涵蓋起點過早與終點超出 WAL。[驗證器](scripts/rust/bench_v053/verify.py#L245) · [產品起點](crates/sw-core/src/session_core.rs#L10358) · [產品終點](crates/sw-core/src/session_core.rs#L10490)

**V053-d9b7f5f-3 [Medium]**　新 namespace 腳本要求外層已存在 `/run/user` 和 `/run/systemd` 兩個掛載點。我在拋棄式 namespace 中以空 tmpfs 作為 `/run`，再執行正式 `NS_SCRIPT`。私有 devpts 掛載成功，接著以 `rc=32`、`mount: /run/user: mount point does not exist.` 結束。這會使具備隔離能力的精簡 Linux 環境連 host console 情境也無法量測。應先把 `/run` 掛成 worker 私有的 tmpfs，再於其中建立 `user`、`systemd/system`；保留任一步驟失敗即中止的規則，並加入空 `/run` 的成功測試。[掛載腳本](scripts/rust/bench_v053/runner.py#L24) · [worker 前置判定](scripts/rust/bench_v053/runner.py#L91)

## 既有碼待辦（不計入結論）

完整 workspace gate 的兩項 handoff 前置產物仍待編排者補驗。已核對本輪 `crates/`、`Cargo.toml`、`Cargo.lock` 無差異；本次未重跑完整 workspace。

## 對裁決的異議（不計入結論）

無。

結論：需修正