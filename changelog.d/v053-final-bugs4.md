---
type: fix
scope: session
---

修正 0.5.3 候選凍結前傳檔判讀與 console 輸入的殘留缺陷。只影響 Rust daemon；錯誤碼與 RPC 欄位不變。

- **log 裡的 checksum 不會被當成這次傳輸的**：板子上別的程式剛好印出同一個檔案路徑的 md5（例如背景的檢查程式），或 log 沒換行就接上 checksum 時，正確的檔案會被說成 `CHECKSUM_MISMATCH` 或 `CHECKSUM_VERIFY_FAILED`。現在 `file push` 與 `file pull` 都讓板子把 checksum 印在這次傳輸專屬的兩個標記中間，只讀那一個；標記或 checksum 本身被 log 從中間切斷時，照舊回 `CHECKSUM_VERIFY_FAILED`。檔名含有引號、空白、反斜線或換行時也讀得到。
- **工具探測的 shell 錯誤不會被說成逾時**：板子的 shell 回報語法錯誤、訊息裡又引用了送出的命令時，原本回 `TRANSFER_TIMEOUT`，現在照實回 `TRANSFER_PROBE_FAILED`。
- **兩個 console 接連連上時，第二個打的第一筆字不會不見**：daemon 正在合併處理 RX 時，若兩個 console 幾乎同時連上、第二個馬上送字，那一筆會被丟棄並記一行 `unknown_client` 警告。現在先登記完接連連上的 console，才處理它們的輸入。
