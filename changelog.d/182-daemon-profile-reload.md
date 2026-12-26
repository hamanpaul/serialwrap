---
type: feat
scope: daemon
---

新增 `serialwrap daemon reload`（RPC `daemon.reload`，issue 182）：改完 profile YAML 不必再重啟 daemon。

- 整批讀取並驗證後一次套用；任何一個檔有誤或與現有裝置衝突時，全部保留舊設定並說明是哪個 COM、要改哪個檔（只列有關的檔）。
- 重讀本身不送任何資料到板子，既有連線、lease、console、擷取與背景命令都不受影響。各 session 在下一次 `session clear` 或沒有連線時的 attach 才套用新設定。
- 新增 target 只在板子還沒插上，而且裝置、COM 與 alias 都沒有被占用時接受。板子已經在線時，請用 session pin 加 `session clear` 套用，或重啟 daemon。
- 有 session 正在自動偵測 profile 時會請你稍後重試，並列出是哪個 COM。
- `daemon status` 多了設定的世代、載入時間與來源檔摘要。`config.yaml` 不在重讀範圍。
