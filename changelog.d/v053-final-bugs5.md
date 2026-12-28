---
type: fix
scope: session
---

修正 0.5.3 候選凍結前傳檔 checksum 與錯誤判讀的殘留缺陷。只影響 Rust daemon；錯誤碼與 RPC 欄位不變。

- **沒有 checksum 時不會說成功**：板子上的 md5sum 只印出版本或建置資訊、裡面剛好有一串相同的 32 位十六進位字元時，`file push` 與 `file pull` 原本會說校驗通過。現在只認 md5sum 結果該有的格式（每行的第一欄），讀不到就回 `CHECKSUM_VERIFY_FAILED`；md5sum 先印別的資訊、下一行才是 checksum 時也讀得到正確的那一個。
- **改過 shell 設定的板子也能校驗**：操作者把 shell 的 `IFS` 設成唯讀的自訂值時，正確的檔案原本會回 `CHECKSUM_VERIFY_FAILED`，現在照常成功。
- **不猜 checksum**：同一段輸出裡出現兩個不同的 checksum（板子的 log 剛好插進來）時，回 `CHECKSUM_VERIFY_FAILED`，不任選一個比對。
- **工具探測的 shell 錯誤不會被說成逾時**：錯誤訊息在引用命令之前剛好以 `>`、`#` 或 `$` 結尾，或命令另起一行而沒有引號時，原本回 `TRANSFER_TIMEOUT`，現在照實回 `TRANSFER_PROBE_FAILED`。
