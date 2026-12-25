---
type: fix
scope: wal
---

WAL 與 mirror 檔改成只有擁有者可讀（issue 444，BC-49）：`raw.wal.ndjson`、`raw.mirror.log` 與輪替、外部刪檔後重建的新檔，POSIX 以 `0600` 建立（不受 umask 與目錄預設 ACL 影響，建檔與收緊之間沒有空窗），Windows 為只含目前使用者、`SYSTEM`、`Administrators` 的受保護 DACL。WAL 會記錄人在登入提示輸入的密碼，之前同機其他帳號可直接讀取。

- **既有檔案**：daemon 開檔時就地收緊（內容與 inode 不變）；收緊失敗（例如擁有者不同、檔案系統不支援）照常寫入，整個 daemon 生命週期只記一筆 WARNING，WAL 不因此停止記錄。
- **非一般檔案**：檔案本身是符號連結、FIFO、目錄或裝置時拒絕，走既有的 WAL 開檔失敗處理並寫明路徑與原因；WAL 目錄是符號連結照常可用。讀取端（啟動掃描、`wal export`）同樣不跟隨檔案本身的符號連結；啟動掃描遇到 FIFO 不再阻塞。
- **收緊結果核對**：POSIX 收緊後在同一個 fd 核對實際權限，檔案系統忽略 `chmod` 時視同收緊失敗（照常寫入並告警一次）；`wal reset` 對尚未開過寫入 handle 的非空現行檔先收緊再歸檔；Windows 沒有 `WRITE_DAC`／讀屬性權限時退到與 0.5.2 相同的最低追加權限照常記錄。
- **共用實作**：與 daemon 記錄檔（`serialwrapd.log`）共用同一套開檔、型別檢查與收緊（`FsOps::open_append_private` 的實作）；寫入熱路徑不增加系統呼叫。
- **行為變更**：其他帳號不能再直接讀 WAL，需要時用 `serialwrap wal export`。WAL 格式、輪替、讀取、`wal export`、`wal reset` 不變；Python 0.4.x 不改。
