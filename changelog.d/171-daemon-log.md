---
type: feat
scope: log
---

daemon 新增控制平面記錄（issue 171）：啟停、endpoint、取鎖、監管模式、session 狀態轉移與原因、quiet／reconfirm／bootloader 閘門進出、裝置出現與消失寫到 stderr 與 `<STATE_DIR>/serialwrapd.log`；DEBUG 另記每個 RPC 的 method、耗時、結果與 error_code、連線開關與 reprobe 排程。

- **等級**：`SERIALWRAP_LOG_LEVEL`＝`ERROR`／`WARNING`（預設）／`INFO`／`DEBUG`，不分大小寫；無效值退回 `WARNING` 並只記一筆警告、不轉述原值。`serialwrap -v daemon start`（`-vv`）以 `INFO`（`DEBUG`）啟動 on-demand daemon；`-v` 對其他命令（含其觸發的自動啟動）與 `daemon restart` 仍只影響 CLI。
- **記錄檔**：權限 0600，超過 4 MiB 改名為 `serialwrapd.log.1`、只留一代，取得實例鎖之前不輪替。寫檔由獨立執行緒處理，磁碟停住時 RPC、RX 與 session 事件不等待；寫入失敗或佇列滿不影響服務，stderr 只提示一次，約 5 秒後再試。on-demand 背景 daemon 的 stderr 丟棄，WARNING 以上改由記錄檔保留；systemd 模式的 stderr 仍進 journal。
- **相容**：預設等級下 stderr 與改版前逐位元組相同，CLI 的 JSON 輸出不變。停用的等級不格式化也不配置；預設等級下 RX 熱路徑不多讀等級，RPC 每條連線只讀一次。
- **隱私**：記錄不含帳密、命令內容、completion_regex、UART 資料與環境變數值（執行期路徑與生效的 endpoint 除外）；會轉述原值的後端、endpoint 與 YAML 解析錯誤，stderr 照舊，記錄檔只留變數或來源名稱與錯誤類別。
- **啟動前失敗**：`serialwrap -v daemon start` 啟動的 daemon 若在就緒前結束（參數錯誤、allowlist 拒絕、狀態目錄建不出來），在錯誤行之後多印一行結束碼，並提示加上 `--foreground` 查看原因；預設輸出不變。
- **CLI 連線失敗**：`-v` 時在錯誤行之後多印一行 endpoint（家目錄以 `~` 表示，TCP 為 `host:port`）、來源與 errno。
- 契約 `contracts/daemon_logging.yaml` 前進到 revision 2，新增 `rust_records` 區段列出全部記錄。
