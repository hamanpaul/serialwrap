---
type: feat
scope: share
---
新增 Windows 分享端 `serialwrap share [COMx]`、`share stop` 與 `share status`（issue 414）。隔離 daemon 只開所選 COM；公開入口連回驗證通過後才印出一次性連線碼；本機 console 在整場分享中固定為同一個 `telnet://127.0.0.1` 入口。Ctrl+C、`share stop` 與到期都先撤銷授權再釋放 COM，RX 紀錄可用 `--keep-log` 保留或 `--discard-log` 丟棄。匯出位置不可在分享的工作目錄內，被拒絕時來源仍保留。supervisor 放在獨立的 `serialwrap-share`，主 CLI 只轉交參數；非 Windows 平台回 `SHARE_UNSUPPORTED`。發行 bundle 尚未包含分享用的檔案。
