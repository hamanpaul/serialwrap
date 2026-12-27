---
type: fix
scope: daemon
---
修正 issue 269 的 Windows 生命週期測試：正式更新掃描及穩定入口認領、非空佇列沖刷、25 秒停止上限、完整 PID 標記等待、交接窗口同步及 ACL 失敗清理。正式 GUI daemon 於父行程有 console 時附加該 console，讓正式入口也能接收控制事件；無 console 的監管模式維持無視窗。新增正式執行檔停止案例與 Linux 可驗證的接線防線。
