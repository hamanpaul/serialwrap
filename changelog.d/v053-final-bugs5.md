---
type: fix
scope: session
---

收尾 0.5.3 傳檔 checksum 與工具探測錯誤的判讀。只影響 Rust daemon；錯誤碼與 RPC 欄位不變。

- **不猜 checksum**：`file push`／`file pull` 校驗時，md5sum 的輸出裡出現兩個不同的 checksum（板子的 log 剛好插進來）時，0.5.2 會取第一個，可能把正確的檔案說成 `CHECKSUM_MISMATCH`。現在回 `CHECKSUM_VERIFY_FAILED`，不任選一個比對。
- **只認 md5sum 結果該有的格式**：與 0.5.2 相同，只看每行的第一欄。md5sum 印出的版本或建置資訊裡剛好有 32 位十六進位字元時不會被當成 checksum，讀不到就回 `CHECKSUM_VERIFY_FAILED`，不會說成功。
- **與板子 shell 的設定無關**：操作者開了 `set -e`、`set -x`，或把 `IFS` 設成唯讀的自訂值，都不影響校驗，也不會因為校驗失敗而退出 shell。
- **工具探測的 shell 錯誤照實回報**：錯誤訊息引用了送出的命令，不論前面剛好以 `>`、`#` 或 `$` 結尾，或命令另起一行，都與 0.5.2 相同回 `TRANSFER_PROBE_FAILED`，不會說成 `TRANSFER_TIMEOUT`。
