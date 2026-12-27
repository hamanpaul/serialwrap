---
type: perf
scope: sw-core
---
SessionActor 依背景 capture、靜置再確認、boot quiet、重探退避與 STALL 通知重試的實際期限停放，取代每秒 Tick；解除閘門的事件立即重新評估。保留正式版 30 秒保底，若補救逾期工作則記錄 DEBUG，測試中視為失敗。命令與登入等待改由 RX、控制與時鐘通知喚醒，保留命令期限及 issue 363 的靜置／飢餓期限。
