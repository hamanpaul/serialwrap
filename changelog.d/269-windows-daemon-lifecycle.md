---
type: change
scope: daemon
---

補上 issue 269 的 Windows daemon 生命週期測試：隔離目錄 ACL、endpoint 寫入失敗、WAL 故障、release 提交前後終止與重啟、環境 hook 隔離、控制事件停止、recover 連線中斷與交接凍結。共用測試台使用記憶體 DUT、獨立 TCP endpoint 與測試專屬 console 行程群組；COM 關閉與繼任者獨占另列 `cap:windows_com` 待實機案例。
