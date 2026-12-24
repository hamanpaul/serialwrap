---
type: feat
scope: stage3
---

Stage 3 L2／L3 接線的命令列、引擎收尾、殘留清點（T6-2 PR E）與守門、本側 daemon 起停模組（T6-2 PR D1）：

- **`python3 -m tools.stage3 ab-run`**：`--manifest`、`--out-dir`、`--repo-root`，各層共用。stdout 只有一行 JSON（`verdict`、`reason_code`、`report`、`manifest_sha256`），stderr 只有原因碼與受控文字。結束碼：`run_ab` 返回且 PASS 為 0、其他判定為 3、`HarnessError` 為 2、被中斷為 130、其他例外（含 `SystemExit(0)`）為 1；磁碟上已有 PASS 報告但 `run_ab` 之後才拋例外，結束碼仍不為 0。
- **重複的 OS 訊號只送達一次**：處理器在呼叫 `run_ab` 之前裝好，SIGINT、SIGTERM、SIGHUP 的第一個轉成 `KeyboardInterrupt`，之後的只計數、不打斷收尾，返回前還原；啟動時 SIGHUP 已被忽略就維持忽略。「第一個」由一次不可分割的領號決定，第二個訊號重入處理器的任何位置都吞不掉第一個中斷；安裝、執行、解除武裝在同一個受保護區間，收尾不會被處理器再打斷；還原逐項冪等、被中斷就重做同一項，SIGINT 最後還原，因此第一個訊號落在任何一行、第二個訊號落在還原的兩個動作之間，三個處理器都會還原。保證範圍只有經過這個命令列的執行與重複的 OS 訊號；被中斷的執行不是 PASS，但不代表硬體已收回，要看報告的釋放與清點欄位。
- **`proc.run_cmd` 新增 `stop_grace_s` 與 `pass_fds`**（預設行為不變）：`stop_grace_s` 大於 0 時子行程自成 session，逾時或被中斷時只對它送一次 SIGINT，等它結束或寬限到期才殺整個行程群組，逾時仍回 `timed_out=True`、被中斷則在收尾後重拋；`pass_fds` 只交給呼叫端明確指定的檔案描述子。L2／L3 兩個 adapter 的引擎呼叫帶 120 秒寬限，並在實例環境有 `SW_STAGE3_BENCH_LOCK_FD` 時傳入該描述子；監管探測等其他命令一律不帶。
- **殘留清點 `tools/stage3/side_resources.py`**：以每側的隨機標記（不用名稱或前綴）列出本側留下的行程、tmux 伺服器、容器與網路、來源報告目錄與帳密檔，只列清單、不刪除、不送訊號。有殘留記 `side resources left behind (<種類>:<數量>)`，查不清楚（docker 失敗、本側開始後才啟動且環境讀不到的行程、主執行緒殭屍但仍有執行緒存活的行程）記 `side resource scan unavailable (<種類>)`，兩者都不是乾淨。報告目錄與帳密檔的清點以 `lstat` 區分「確認不是目錄／已消失」與「權限或 I/O 錯誤」，後者與目錄內分不出是不是目錄的項目一律記為查不清楚，不再被當成沒有帳密檔。另有唯讀命令 `python3 -m tools.stage3.side_resources --tag <標記> --instance <實例根>` 印出同一份清單。
- **起 daemon 前的動態守門 `tools/stage3/bench_guard.py`**：只做唯讀查詢，確認沒有其他 pytest／testpilot run、沒有任何 serialwrapd、（只有 L3）沒有 systemd 監管、另一個作業系統沒有持有板子、endpoint 沒人用、主機上的序列裝置恰好是宣告的那幾個，L3 另核對 USB 身分。任何一項不成立或查不清楚都拒絕，跨 OS 探測的輸出自己說失敗（有 `ok` 而不是 `true`）也算查不清楚；L2 沒設跨 OS 檢查時只記一筆 note。
- **起停本側 daemon `tools/stage3/side_daemon.py`**：起動後以核心提供的 `SO_PEERCRED` 確認監聽者就是命令回報的行程，而且 uid、啟動時間、映像與命令列都是本側宣告的實作，才算成功。停止前一定重新核對當下的監聽者，核對為本側才送一次 stop；是別人或查不清楚就不送，並記為釋放未確認。沒有人在聽時同樣不送：起動失敗且確定沒有留下行程才算乾淨，其餘記為釋放未確認。不送訊號、不呼叫 systemctl、不執行 `setup`。這兩個模組目前只有測試使用，尚未接進執行器。

`ab-run` 對 L2／L3 目前仍會得到執行器的拒跑結果（接線在後續 PR）。沒有 `SW_STAGE3_BENCH_LOCK_FD` 時 adapter 只帶寬限、不傳描述子；`proc.run_cmd` 在不帶新參數時行為與先前相同。
