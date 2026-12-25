---
type: fix
scope: io
---

修正 0.5.3 整包審查（io 份）的 8 項問題（FR-io-01～08）：

- **F1（FR-io-01）**：`FileSink` 改以單一步驟 `open_append_private` 開啟記錄檔（POSIX `O_CREAT | O_APPEND | O_NOFOLLOW | O_CLOEXEC | O_NONBLOCK`、Windows `OPEN_ALWAYS | FILE_FLAG_OPEN_REPARSE_POINT`），消除首次建檔時競爭行程覆蓋現役 log 的競態，並拒絕符號連結與非一般檔案，既有檔內容保留、輪替照舊。
- **F2（FR-io-02）**：POSIX 開檔時在同一個 fd 上收緊為 `0600` 並於 Linux 清除繼承／既有的 `system.posix_acl_access`；Windows 建檔時即以 `SECURITY_ATTRIBUTES` 套用受保護（`SE_DACL_PROTECTED`）且僅含目前使用者、`SYSTEM`、`Administrators` 的 DACL，既有檔於同一 handle 以 `SetSecurityInfo` 收緊（開檔權限含 `READ_CONTROL` 與 `WRITE_DAC`；缺 `READ_CONTROL` 時 Windows 一律拒絕收緊、記錄檔完全不寫），收緊失敗即拒絕寫入並依契約提示一次。
- **F3（FR-io-03）**：op 執行緒 panic 的結算警告改帶固定 op 類別（`command`／`interactive_command`／`recover`／`self_test`／`interactive_send`／`interactive_open`／`file_transfer`／`other`）與結果狀態，不再將 panic 本文寫入記錄檔；panic 本文仍只印到 stderr（panic hook 抽成 `daemon_main::install_panic_hook`，行為不變）。
- **F4（FR-io-04）**：daemon 控制平面診斷行的 stderr 輸出改由獨立、有界的非同步 `StderrSink`（256 KiB）處理，與檔案 sink 隔離；管線塞滿時 `command.submit` 與 `daemon.stop` 不再被反壓阻塞，佇列滿時捨棄並計數，恢復後補出一行丟棄計數（寫在第一筆被捨棄的行原本的位置：之前已入佇的行先寫完，之後入佇的行排在提示之後）；啟動失敗的致命訊息維持先有界沖刷前置訊息再同步輸出的原順序。
- **F5（FR-io-05）**：WAL 啟動掃描與正／反向讀取改採固定緩衝與串流分類，消除單列無換行時無界配置記憶體的問題；合法超長列（如 1 MiB）照常回傳且損壞列不影響鄰近正常列。
- **F6（FR-io-06）**：取消 WAL 首列錨點 64 KiB 上限，改為只保存長度、seq 與摘要並以分塊串流雜湊驗證，首列超過 64 KiB 時檔尾查詢仍走稀疏索引。
- **F7（FR-io-07）**：`available_with` 與相關回報路徑將讀取首列的 I/O 錯誤以 `Err` 傳回 RPC，不再偽裝為 `available_from_seq: null`；從檔頭掃描時順記第一個可見 seq，空檔仍維持 `null`。
- **F8（FR-io-08）**：CLI 在 `-v` 下的失敗提示改依最後一次嘗試的型別化失敗階段決定（涵蓋一般 RPC、event RPC 與 on-demand 自動啟動後的重試）；僅解析端點或連線階段失敗（含 connect 逾時）才印連線提示，送出後（send／recv）失敗明確標示「請求可能已送達」。失敗階段只給提示用：端點無法解析、AF_UNIX 不可用各有獨立的階段值、不併入連線失敗，型別化失敗資訊（`RpcFailure`）與修正前相同，rollback 健康判定原因、`windows-task` 停止序、自動啟動與重試、結束碼與 stdout JSON 皆不變。
