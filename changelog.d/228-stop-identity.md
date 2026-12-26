---
type: fix
scope: cli
---
修正 issue 228 停止診斷的對象辨識：systemd 依實際 unit 與 manager 範圍選取無參數 daemon，不受另一個 socket 影響；保留行程建立時間並在快照前後核對，PID 重用視為原行程已停止，身分無法確認時降級。停止命令、逾時與結束碼不變。
