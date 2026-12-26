---
type: fix
scope: windows
---
USB 排除反查先核對目前在場的 PnP instance，避免離線 adapter 的歷史 COM 登錄造成誤排除或漏排除；無法核對時依 U4 維持接管。doctor 與 daemon 共用含 console 兩端的有效 COM 排除集合，讀不到 SERIALCOMM 仍保留 USB 設定警告。補強已知 USB adapter 原生案例與雙語交接順序測試；同號 COM 未觀察到消失的換板缺口及原生硬體驗收仍為 BLOCKED-OWNER。
