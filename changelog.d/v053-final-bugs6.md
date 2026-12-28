---
type: fix
scope: session
---

`file push`／`file pull` 校驗時，板子印出的文字剛好像 serialwrap 的結束標記，也不會誤判。只影響 Rust daemon；錯誤碼與 RPC 欄位不變。

- **標記每次傳輸都不同**：0.5.2 以固定的一行 `SW_XFER_MD5_42` 判斷校驗做完了。md5sum 的包裝程式若在 checksum 之前印出同樣的一行，正確的檔案會回 `CHECKSUM_VERIFY_FAILED`。現在標記帶有這次傳輸的隨機值，工具的說明、板子的 log 與檔名都不會剛好相同；板子回顯命令時被 log 打斷，也不會誤判。`max_console_line_chars` 的門檻與往返次數不變。
