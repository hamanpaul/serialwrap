> 審查者：gpt-6.2-astra（pi API，擁有者 2026-12-25 指定）

（pi API 額度用完，本次實際由 codex 訂閱的 gpt-6.2-astra 執行）

## A 前輪 finding 核對

無。

## B 新發現

1. **工作沒做完時，仍會產生數字。** 已用本輪驗證器確認三個反例：doctor 漏跑必要檢查、WAL 尾端查詢實際回零筆、兩個 READY session 對調裝置。反方向也有問題：假板完整送出的 1,000,000 bytes 被判截斷，正式 10 MB capture 則會因產品正常執行保留上限而被拒收。
2. **隔離仍有缺口。** HOME、XDG 與服務管理指令有沙箱保護，但 console 只檢查路徑符合 `/dev/pts/<數字>`。同一主機上其他工作的 PTY 也符合，詳見第 7 項。

審查範圍 `8af0f4fc3..dfdfcd53e` 只有 `dfdfcd53e` 一個 commit，沒有 merge。兩個指定模型的 pi API 均因額度不足而失敗，本報告由工作線 fallback 的 Codex `gpt-6.2-astra` 完成。三個變更的 Python 測試檔均已依序實跑，`light-slot` 使用 `~/b-log/rust-refactor/exec/v053/bin/light-slot`。

| 實際測試命令 | 最後一行 |
|---|---|
| `light-slot python3 -m pytest -p no:cacheprovider -q tests/test_bench_v053.py tests/test_bench_v053_rig.py` | `181 passed in 29.22s` |
| `light-slot python3 -m pytest -p no:cacheprovider -q tests/test_rust_bench_v053_verify.py` | `56 passed in 0.66s` |

`python3 -m policy_check --repo .` 完成，R-19、R-22 為 WARN。已讀取實作者的原始量測 JSON，確認兩側 doctor 都沒有數字，四項皆只有一輪。工作樹最後為乾淨狀態。

| 編號 | 嚴重度與位置 | 具體失敗情境 | 確切修法 |
|---|---|---|---|
| V053-dfdfcd5-1 | [High] [verify.py:167](scripts/rust/bench_v053/verify.py#L167) | Linux doctor 漏掉 `dialout`、`wal_writable` 等必要檢查，只回六個列名且 `ok:true`，驗證器仍接受。這正好能掩蓋本機實跑的 `dialout` 失敗。新增測試甚至明確預期這種六列回應產生 `2.0 ms`。[測試斷言](tests/test_rust_bench_v053_verify.py#L305) | 按完整安裝包在 Linux 上應執行的必要檢查逐項核對存在且成功。測試採用完整成功回應，再逐項刪除或改成失敗，斷言不產生 `mgmt.doctor_ms`。 |
| V053-dfdfcd5-2 | [Medium] [scenarios.py:500](scripts/rust/bench_v053/scenarios.py#L500) | 尾端查詢的範圍取自受測 daemon 自報的 `wal.current_seq`。若磁碟最大 seq 為 100，daemon 誤報 1,000,000，量測台便查 `(999980,1000000]`。實測驗證器接受 `ok:true, records:[]`，因此可以把零筆查詢計為尾端查詢耗時。 | 用同一份穩定 WAL 快照決定尾端序號，另驗 `wal.current_seq`。正式樣板的尾端查詢須核對預期的 20 個 seq 及內容，空集合直接拒收。 |
| V053-dfdfcd5-3 | [Medium] [verify.py:26](scripts/rust/bench_v053/verify.py#L26) | COM 與裝置分開比集合。把 `COM0 → usb-fake0`、`COM1 → usb-fake1` 對調後，兩列仍為 READY；實測 `verify.sessions` 接受兩列，startup 可以為錯誤配對產生數字。 | 依 `write_profile` 建立預期的 `(com, device_by_id)` 配對集合，逐對比較。回歸測試只對調裝置，保持數量、狀態及兩個個別集合不變。 |
| V053-dfdfcd5-4 | [Medium] [verify.py:54](scripts/rust/bench_v053/verify.py#L54) | 假板每送 65,536 bytes 就從 `ROW` 開頭重新填充。`ROW` 長 77 bytes，65,536 除以 77 餘 9。驗證器卻預期 `ROW` 全程連續。用正式 `Boards._refill` 在記憶體產生完整 `cat 1000000`，驗證器回覆 `cat 1000000 輸出截斷或不符`。這會擋掉 quick 與 full 的大輸出工作。[假板分塊](scripts/rust/bench_v053/rig.py#L147) | 依既有假板的分塊規則生成預期內容，保留原量測負載。以跨越 65,536 邊界的完整輸出驗綠，再刪除邊界後一個 byte 驗紅。 |
| V053-dfdfcd5-5 | [Medium] [scenarios.py:776](scripts/rust/bench_v053/scenarios.py#L776) | full 的 `memory_capture5` 每次送 10,000,000 bytes，驗證器要求整段可從 capture 讀回，且 `dropped_chunks` 必須為零。產品依契約只保留 4,194,304 個字元，正常淘汰舊段就會增加 `dropped_chunks`。即使完整收完 10 MB，也取不到正式記憶體樣本。[正式參數](scripts/rust/bench_v053/params.py#L13) · [淘汰行為](crates/sw-core/src/capture.rs#L203) | 保留五次 10 MB 工作量，用送端紀錄及 WAL 驗完整傳輸，再依 capture 契約核對終態、保留尾段、游標與淘汰紀錄。補一個超過 4 MiB 且正常淘汰的成功案例。 |
| V053-dfdfcd5-6 | [Medium] [scenarios.py:433](scripts/rust/bench_v053/scenarios.py#L433) | full 的 boot-quiet RX 工作量需要至少 30 秒，但一開始只剩 15 秒靜默窗就能通過 `rem >= rx_seconds * 0.5`。後半段在靜默期外執行，整筆仍被列為「開機靜默期」CPU。 | 記錄觀測靜默窗的單調時刻與最後一個負載 byte 的送達時刻，確認整段傳輸都在期限內。加入「剩 15 秒、傳 30 秒」必須拒收的案例。 |
| V053-dfdfcd5-7 | [High] [scenarios.py:141](scripts/rust/bench_v053/scenarios.py#L141) | 若 `session.console_attach` 回傳過期且已由另一個同帳號工作使用的 PTY 編號，路徑格式仍合法。`Console` 接著會開啟該 PTY 並執行 `tty.setraw`，`command_echo` 還會寫入。此項由正式呼叫路徑確認，未開啟其他工作的 PTY。[開啟位置](scripts/rust/bench_v053/scenarios.py#L150) | 在可證明 PTY 歸屬本 worker 的環境中執行，例如讓假板、daemon 與 console 共用私有 devpts 實例。無法證明歸屬就拒收；測試用替身斷言外部 PTY 不會進入 `setraw` 或寫入。 |
| V053-dfdfcd5-8 | [Medium] [verify.md:6](/tmp/sw.Lmxn0O/mgmt/verify.md:6) | 所附數字與 JSON 相符，但 JSON 的 `meta.commit`、`meta.commit_end` 都是 `8af0f4fc3`、`dirty:true`。沒有該次未提交差異的摘要，無法把實跑使用的量測工具追溯到 `dfdfcd53e`。 | 在乾淨的 `dfdfcd53e` 以相同兩包重跑一次 `mgmt`，保存起訖 SHA 均為該 commit 的 JSON 與報告。一輪即可核對修正效果，效能判定仍維持 `INSUFFICIENT`。 |

## 既有碼待辦（不計入結論）

無。

## 對裁決的異議（不計入結論）

無。

結論：需修正