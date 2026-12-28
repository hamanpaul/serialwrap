---
type: fix
scope: share
---
授權仍有效但分享端的 daemon 暫時沒有回應（例如正在重建）時，遠端命令改回既有的 `SESSION_RECOVERING`，表示稍後可重試、命令沒有送出，不再誤報為 `SHARE_FORBIDDEN`。已確認退出仍回 `SHARE_DAEMON_DOWN`；未授權、已撤銷或逾期的連線不論 daemon 狀況都只會得到 `SHARE_INVITE_INVALID`（issue 414）。
