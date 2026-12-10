---
type: fix
scope: tools
---
`scripts/rust/cargo_l1_results.py` 對測試執行檔的清單探測（`--list`、`--ignored --list`；不執行任何測試、無副作用）加有界重試，消除 WSL interop 偶發啟動失敗使整份 L1 報告 `finished=false` 的基礎設施中斷（rc.2 共用證據第 2 輪 `test_win_test_report_schema`：25 支 exe 只收集到 2 支、0 個測試失敗）。

- 重試條件：該次探測無任何 stdout，且結束碼屬啟動失敗類（1、126、127）才重試；有輸出的非 0（清單探測回報的真實錯誤）、`win-runner.sh` 自身的 `exit 2`、libtest panic（101）、逾時（124）、訊號結束一律不重試。
- 次數與間隔比照 `win-runner.sh` 的 `probe_retry`：最多 4 次，次間 2／5／10 s（`SW_WIN_PROBE_DELAYS` 可覆寫，僅供測試）；`--list` 與 `--ignored --list` 各自獨立重試。用盡仍失敗維持原行為（`finished=false`、非 0 結束碼、不執行任何測試）。
- 稽核：每次失敗（含最後一次與重試成功者）寫入報告 `provenance.list_probe_failures`（crate、target、probe、attempt、rc、complete、stdout_empty、stderr 末 2000 字元、是否重試）並印到 stderr；`--list-only` 輸出鍵集合不變，只印 stderr。順手補上 list 階段 stderr 未留存的觀測缺口。
- 實際執行測試的啟動（含 cap run）仍不重試。Linux 與 Windows 共用同一收集器，同樣受益。

新增 `tests/test_rust_cargo_l1_results.py` 的 9 個案例（假 runner，不呼叫任何 Windows 程式）並登記於 L1 鎖。
