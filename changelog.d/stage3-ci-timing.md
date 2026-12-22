---
type: fix
scope: func-test
---

修正四個會讓 CI 誤紅或證據不完整的測試與工具問題：

- **func-test 證據檔漏列**：`parallel` 步驟的子執行緒同時寫 `cli.ndjson`、`correlation.ndjson`、`control.external.ndjson` 時，Windows 的附加寫入不是原子的，後寫的可能蓋掉先寫的整列。三處改經 `func-test/lib/evidence_log.py` 在行程內互斥寫入；correlation 的 `seq` 也在同一個臨界區決定，不會重號。
- **CI 的 L1 鎖只增檢查誤報**：基準改為這次測試的合併提交的第一個 parent。原本在 job 開始時才取 `origin/<base>`，排隊期間別張 PR 合併並新增節點時，測試全過也會紅。
- **密碼外洩測試誤報（issue 368）**：兩支測試的密碼哨兵 `abc`、`def` 全由十六進位字元組成，會撞到隨機的 console 識別碼（實例 `human:e43abc2e3900`）。改用不含十六進位字元的哨兵，斷言不變。
- **契約抽取的時間上限改量 CPU 時間**：`test_many_mutually_recursive_functions_finish_quickly` 原本量牆鐘時間，CI 主機停頓時會超過 2 秒。門檻不變。
