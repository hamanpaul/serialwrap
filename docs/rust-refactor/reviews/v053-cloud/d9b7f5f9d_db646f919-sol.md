> 審查者：gpt-6.2-astra（pi API，擁有者 2026-12-25 指定）

（pi API 額度用完，本次實際由 codex 訂閱的 gpt-6.2-astra 執行）

## A 前輪 finding 核對

| 編號 | 原嚴重度 | 狀態 | 累計未修輪數 | 說明 |
|---|---|---|---:|---|
| V053-dfdfcd5-1 | High | 已修 `052fd6e6e` | 0 | Linux doctor 缺少必要項目，或將失敗的必要項目自行標為 advisory，均遭拒收。本輪定向測試通過。 |
| V053-dfdfcd5-2 | Medium | 已修 `052fd6e6e` | 0 | 最後 20 筆的範圍仍由磁碟快照決定。虛高的 `current_seq` 與空結果均遭拒收。 |
| V053-dfdfcd5-3 | Medium | 已修 `052fd6e6e` | 0 | 兩個 session 都是 READY、只對調 `device_by_id` 的案例仍遭拒收。 |
| **V053-dfdfcd5-4** | **Medium** | **未修** | **2** | 已修正全量 WAL 核對，但正式入口仍拒收正確的視窗結果。以 0.5.2 daemon 實跑 `cat 1000000`，送端與 WAL 均為 **1,000,028 bytes**，命令回 `done`、`partial=true`、無錯誤碼，stdout 為 129,355 字元。驗證器卻回「大輸出命令未完整完成」。產品契約規定必要的 post-TX RX 被視窗裁掉時應回 `partial=true`。此外，實際 stdout 已裁掉同行的已知 prompt，測試使用的行首 regex 仍會保留它。應同時核對全量傳輸、契約所定的 `partial` 和裁掉 prompt 後的尾段，並以實際命令回應覆蓋成功路徑。[驗證器](scripts/rust/bench_v053/verify.py:90) · [產品契約](contracts/behavior_changes.yaml:589) · [測試寫死 `partial=False` 的位置](tests/test_rust_bench_v053_round2.py:189) |
| V053-dfdfcd5-5 | Medium | 已修 `db646f919` | 0 | 每個 WAL RX 塊各自經 `clean_text`，空塊不推進 `last_seq`。保留與淘汰使用 `BackgroundCapture.add_chunk`，成功頁由基線 `get_background_result()` 產生。10 MB 回歸通過。[驗證器](scripts/rust/bench_v053/verify.py:295) |
| V053-dfdfcd5-6 | Medium | 已修 `052fd6e6e` | 0 | 觀測窗口不足、最後一個 byte 越過期限的案例均遭拒收。 |
| V053-dfdfcd5-7 | High | 已修 `052fd6e6e` | 0 | 三條 console 路徑仍要求私有 devpts。實跑涵蓋正確 master、已失效的 PTY，以及無法建立 namespace 時拒絕啟動。 |
| V053-dfdfcd5-8 | Medium | 已修 `d9b7f5f9d` | 0 | 本輪重讀原始 JSON，起訖均為 `d9b7f5f9d592772a41eb51f36ec132190e3c5abd`、`dirty:false`。兩側各一輪，四項管理指標均為證據不足。[原始 JSON](/tmp/sw.KQEN0u/mgmt-final/verify.json) · [量測報告](/tmp/sw.KQEN0u/mgmt-final/verify.md) |
| V053-d9b7f5f-1 | High | 已修 `db646f919` | 0 | 完整設定要求五個互異 ID，取樣前逐一按原 ID 重新讀完所有頁。重複 ID 或第五次送出後只能讀到最新一份，均無法進入記憶體取樣。[取樣入口](scripts/rust/bench_v053/scenarios.py:839) |
| V053-d9b7f5f-2 | Medium | 已修 `db646f919` | 0 | 現已拒收早於水位的起點與超出實際 RX 的終點。新增判斷還多要求 TX 紀錄先於 RX，這項誤拒另列 B-2。[序號判定](scripts/rust/bench_v053/verify.py:288) |
| V053-d9b7f5f-3 | Medium | 已修 `db646f919` | 0 | worker 先掛私有 `/run`，再建立兩個子目錄。空 `/run` 的 namespace 測試實際通過，外層 sentinel 及 systemd socket 均不可見。[掛載腳本](scripts/rust/bench_v053/runner.py:24) |

## B 新發現

1. **工作沒做完仍會產生數字：有。** 新驗證器和假板共用同一個內容產生函式，假板送錯固定負載時，WAL 與 capture 仍可雙雙通過，見 B-1。反方向也有兩項誤拒，分別見 A-4 與 B-2。
2. **隔離有沒有缺口：本輪變更未發現。** 私有 `/run`、私有 devpts、掛載失敗即中止及 PTY 所有權案例均實跑通過。A-4 的實測使用私有 namespace、拋棄式 daemon 與假板 PTY。

`d9b7f5f9d..db646f919` 只有 `db646f919` 一筆，無 merge。已逐檔檢視該提交，結束時工作樹乾淨。審查由工作線在 pi API 額度用完後切換至 Codex 訂閱的 `gpt-6.2-astra` 執行。

| 實際測試命令 | 最後一行 |
|---|---|
| `~/b-log/rust-refactor/exec/v053/bin/light-slot python3 -m pytest -p no:cacheprovider -q -rs tests/test_rust_bench_v053_round2.py` | `54 passed in 17.03s` |

**V053-db646f9-1 [High]**　`verify.py:65` — `cat_payload()` 現在直接呼叫送端的 `Boards._refill()` 產生預期內容，放寬了原本獨立核對固定負載的判準。我在記憶體內讓 `_refill()` 將每個 `wlan0` 換成等長的 `xxxxx`。10 MB 的 WAL 中有 **129,853 處**內容錯誤，總長仍為 10,000,029 bytes，`cat_transfer()` 與 `capture()` 都接受。若五份 capture 均保留這批錯誤內容，正式路徑可繼續取記憶體數字。應為既定的 1、2、4、10 MB 負載釘住獨立驗證過的內容摘要，在計時後核對 WAL，並加入「長度及傳輸均正確、固定列內容錯誤」時不得取樣的測試。[共用產生器](scripts/rust/bench_v053/verify.py:65) · [正式取樣路徑](scripts/rust/bench_v053/scenarios.py:836)

**V053-db646f9-2 [Medium]**　`verify.py:293` — 新增的 `boundary <= rx[0]['seq']` 把 UART 寫入順序當成 WAL 落筆順序。產品先寫 UART，取得 OS 確認後才追加 TX WAL；快速假板可在此期間回顯，由 reader 先追加 RX。我以送出前水位 99、`from_seq=100`、RX `A` 在 100、相同 `cmd_id` 的 TX 在 101、`last_seq=100` 重播。基線頁完整保留 `A`，正式驗證器卻回「capture 起點超出本次命令範圍」。應分別要求 `watermark < start`、`start <= TX.seq`、`start <= first_RX.seq`，保留精確終點與內容核對，並加入 RX 先落 WAL 的成功案例。[驗證條件](scripts/rust/bench_v053/verify.py:293) · [Rust 確認寫入後追加 TX WAL](crates/sw-core/src/tx_writer.rs:2035) · [Python reader 追加 RX WAL](sw_core/uart_io.py:1685)

## 既有碼待辦（不計入結論）

無。

## 對裁決的異議（不計入結論）

無。

結論：需修正