---
type: fix
scope: stage3
---

T6-2 前置修正：

- **測試用假 DUT 把 CR 當 Enter**：`uart_stdio_bridge` 的 DUT 模型（bridge 情境與 func-test 的 FakeTarget 共用）改為 CR 或 LF 都結束一行，同一次輸入中相鄰的 CR LF 只算一次，與真實板子的 tty 一致。先前只認 LF，human 以 CR 送出的行在假 DUT 上從未執行。
- **`mkbundle.sh --version-override` 對 Rust daemon 也生效**：CLI 與 daemon 的對外版本改取自 sw-proto 的同一個常數，編譯時有非空的 `SW_BUNDLE_VERSION` 就採用，否則為 repo 的 `VERSION`。先前 daemon 一律回報 repo 的 `VERSION`，以其他版號建出的 bundle 會出現 CLI 與 daemon 版本不一致。沒有覆寫時輸出不變；正式發布路徑仍不得覆寫版本，並以測試守住。
- **`--cmd-id=值` 的辨識兩端一致**：func-test 產生端與 `tools/stage3/ab_diff.py` 比較端都把 `--cmd-id 值` 與 `--cmd-id=值` 視為相同。先前產生端不認得等號寫法，落盤列的 `op_kind` 為 `null`，比較端則判為未標記。`--cmd-id=`（空值）視為有旗標、沒有值，`cmd_ref` 為 `null`。
