---
type: feat
scope: stage3
---

新增 Stage 3 D-PR0「A 側身分基礎」：`realhw.deployed_content.live_daemon` 的量測列新增 `argv`（POSIX 讀 `/proc/<pid>/cmdline` 以 NUL 還原，保留空字串參數；讀不到為 null，且不算量測錯誤；只記 argv、不記環境變數），並新增關鍵字 `proc_root`（POSIX，預設 `/proc`），讓合成的 `/proc` 與實際行程走同一個量測函式。Windows 的 `argv` 暫填 null（待 5B-4）。不升 `deployed-content.v1`，`measure()` 文件欄位不變；`tests/acceptance/l15_manifest.schema.json` 的 `liveDaemon` 新增選填 `argv`（字串陣列或 null）。

新增共用分類器 `tools/stage3/daemon_identity.py`，只做行程實測分類：輸入一筆 live 量測、本側 release manifest 與 bundle 根目錄，先依 manifest 的 `entry[0]` 指向 runtime 或 launcher 只套用該分支（比 realpath、SHA，python 分支再比 argv），輸出 `(implementation, reason)`；缺 argv 時 python 分支 fail-closed。分類器認得 Stage 3 退役形狀（manifest 沒有 entry／runtime，只有 launcher；判別為 stage 為 "3"、退役標記成立且 daemon 不帶 entry 與 runtime，走 rust 分支比對 launcher），其他缺 entry 的情況一律 fail-closed。分類器不讀宣告的 implementation、也不知道啟動 prefix（這兩項守門仍屬 P-11）。本項不改任何呼叫端，也不改 slice21 harness 的 P-11；新增 `tests/test_stage3_daemon_identity.py`。
