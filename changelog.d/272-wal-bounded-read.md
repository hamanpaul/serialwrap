---
type: feat
scope: wal
---

WAL 查詢與 daemon 啟動不再把整個 WAL 讀進記憶體（issue 272）。對外結果與 0.5.2 相同，只多了下面第一項的兩個欄位。

- **範圍模式的輪替欄位（BC-36，只適用 Rust）**：`log.tail_raw`、`log.tail_text` 帶 `from_seq` 時，回應在 `wal_file_exists` 之後多 `available_from_seq` 與 `rotated_out`，語意同 `wal.range`。`rotated_out:true` 表示 `from_seq` 之後有記錄已輪替到歸檔檔、這次沒有回傳。latest 模式不加這兩欄。
- **最新 N 筆**：由檔尾往前分塊讀，湊滿 N 筆就停，讀取量不隨檔案大小成長。
- **範圍查詢**：寫入端維護稀疏位移索引（上限 64 KiB），查詢由索引定位後循序讀，`limit` 滿就停。
- **`available_from_seq`**：寫入端記住現行檔第一列；檔案沒被外部改過時不讀檔，改過時只讀第一列比對，不符才由檔頭掃描。
- **daemon 啟動**：以固定大小緩衝串流掃描取得 seq 範圍，不建 JSON 物件；損壞列、seq 溢位、結尾半列的判斷與 0.5.2 相同。
- **外部變動**：寫入端每次寫入前確認、寫入後在自己的 handle 上記錄檔案的長度與內容變更時間（寫入前的確認在 POSIX 沿用既有的路徑 `stat`，Windows 在 handle 上取），查詢時比對；檔案被外部截斷、改寫（含保留第一列與尾端的同一檔案覆寫）、替換，或內容與索引不符時，放棄索引、從檔頭掃描，結果仍與 0.5.2 相同。
- **查詢期間持續寫入**：查詢只讀到開始時的檔案長度，讀檔期間不持有 WAL 寫入鎖，不延遲寫入。
- `WalFs` 新增帶位移讀取的 `open_read`（POSIX 用 `pread`；Windows 用 `seek_read`，以讀、寫、刪除共用模式開檔）；`WalFile`、`WalReadFile` 新增內容世代戳記 `stamp`（POSIX 為 `st_size` 與 `st_mtime`／`st_ctime`；Windows 為 `EndOfFile` 與 `LastWriteTime`／`ChangeTime`）。
- WAL 寫入格式、fsync 時機、輪替與自我修復（BC-01）不變。
