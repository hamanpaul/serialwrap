---
type: fix
scope: stage3
---

T6-2 前置修正：

- **測試用假 DUT 把 CR 當 Enter**：`uart_stdio_bridge` 的 DUT 模型（bridge 情境與 func-test 的 FakeTarget 共用）改為 CR 或 LF 都結束一行，同一次輸入中相鄰的 CR LF 只算一次，與真實板子的 tty 一致。先前只認 LF，human 以 CR 送出的行在假 DUT 上從未執行。
- **`mkbundle.sh --version-override` 對 Rust daemon 也生效**：CLI 與 daemon 的對外版本改取自 sw-proto 的同一個常數，編譯時有非空的 `SW_BUNDLE_VERSION` 就採用，否則為 repo 的 `VERSION`。先前 daemon 一律回報 repo 的 `VERSION`，以其他版號建出的 bundle 會出現 CLI 與 daemon 版本不一致。沒有覆寫時輸出不變；正式發布路徑仍不得覆寫版本，並以測試守住。
- **bridge 案例的假 DUT 回顯改成和真機相同**：Stage 3 Linux bridge A/B 會執行的 26 個案例，回顯行由 `EXEC:{cmd}` 改為 `{cmd}`（14 個 L1.5 情境的 `revision` 一併前進）。先前的前綴讓 Python（刪掉以命令結尾的首行）與 Rust（只剝除可證明的回顯）的 `stdout` 多出只由測試台造成的差異；命令回應的其他內容與斷言不變。假 DUT 的內建預設值與範圍外的案例（含 Linux 兩側都不跑的 `l15-wal-interference`）不變。
- **`--cmd-id=值` 的辨識兩端一致**：func-test 產生端與 `tools/stage3/ab_diff.py` 比較端都把 `--cmd-id 值` 與 `--cmd-id=值` 視為相同。先前產生端不認得等號寫法，落盤列的 `op_kind` 為 `null`，比較端則判為未標記。`--cmd-id=`（空值）視為有旗標、沒有值，`cmd_ref` 為 `null`。
- **`ha-05`、`hk-03` 的 WAL 斷言改為直接讀檔**：`assert_wal` 新增選填 `source: cli|file`（預設 `cli`，行為不變）。`file` 不呼叫 CLI，直接讀本 run 的 WAL 目錄，以同一套斷言判定；讀不到、壞行或沒有該 COM 的記錄一律失敗。這兩案的 `log tail-raw` 回應不再進 A/B 比較，其他回應照常比較。
