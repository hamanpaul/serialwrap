---
type: fix
scope: setup
---
`serialwrap setup --rollback` 退回舊版後，minicom wrapper 與 agent skill 不再停留在新版內容（issue 486）。升級時會把這些檔的舊內容放進備份，退回或升級失敗自動還原時一併寫回；升級前不存在且未被改過的 wrapper 會移除，被使用者改過的則保留。profile 的處理不變，備份若由先前版本建立、沒有這些檔，則維持目前內容並在 stderr 提示。
