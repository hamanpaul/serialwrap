---
type: fix
scope: tests
---
0.5.1 rc.2 修正批次的測試、L1 鎖檔登記、fixture 與環境修正。

`contracts/state_file.schema.json` 的 session alias 列改為接受選填的 `source`（automatic／session／yaml，以 Rust 實作寫出的值為準），BC-18 補記 YAML target 列也會記 `source:"yaml"`、alias 行為不變、Python 0.4.x 讀到保留不動。孤立 surrogate 的 fail-closed 黑箱測試改依 BC-18 計算錯誤位置：Python 參考位置加上受測 artifact 在 aliases 區段插入的 `source` 欄位元組數；rc 1、Traceback 首行、原檔不動與不產生 `.corrupt` 的斷言不變。
