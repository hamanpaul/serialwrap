---
type: fix
scope: wal
---

WAL 與 mirror 檔改成只有擁有者可讀（issue 444，BC-49）：`raw.wal.ndjson`、`raw.mirror.log` 與輪替、外部刪檔後重建的新檔，POSIX 以 `0600` 建立（不受 umask 與目錄預設 ACL 影響，建檔與收緊之間沒有空窗），Windows 為只含目前使用者、`SYSTEM`、`Administrators` 的受保護 DACL。WAL 會記錄人在登入提示輸入的密碼，之前同機其他帳號可直接讀取。

- **既有檔案**：daemon 開檔時就地收緊（內容與 inode 不變）；收緊失敗（例如擁有者不同、檔案系統不支援）照常寫入，整個 daemon 生命週期只記一筆 WARNING，WAL 不因此停止記錄。
- **非一般檔案（POSIX）**：檔案本身是符號連結、FIFO、目錄時拒絕，走既有的 WAL 開檔失敗處理；WAL 目錄是符號連結照常可用。
- **Windows 只有兩級**：先以能收緊權限的存取權開檔；被拒絕時改用 0.5.2 原本的開檔參數照常寫入，並記為收緊失敗。
- **已知限制**：升級後尚未追加就執行 `wal reset`，尚未開過的非空現行檔以原權限歸檔；讀取端、`wal reset`、錯誤類別與寫入熱路徑維持 0.5.2 行為。
- **共用實作**：與 daemon 記錄檔（`serialwrapd.log`）共用同一套私有開檔（`FsOps::open_append_private`）。
- **行為變更**：其他帳號不能再直接讀 WAL，需要時用 `serialwrap wal export`。WAL 格式、輪替、讀取、`wal export`、`wal reset` 不變；Python 0.4.x 不改。
