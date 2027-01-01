---
type: fix
scope: setup
---
`serialwrap setup --rollback` 退回舊版後，minicom wrapper 與 agent skill 不再停留在新版內容（issue 486）。升級時會把這些檔的舊內容放進備份，退回或升級失敗自動還原時一併寫回；升級後你改過的檔案保留不動並在 stderr 說明；升級前不存在且未被改過的 wrapper 會移除。`~/.agents/skills/serialwrap` 若原本是你自己的目錄或連結，升級會把它換掉，退回或自動還原時換回來；換不回去只在 stderr 說明，不影響版本退回（目錄內有連結或讀不到的檔案時的限制見 issue 502）。profile 目錄內有檔名含反斜線的檔案時，不再無法退回。profile 的處理不變，備份若由先前版本建立、沒有這些檔，則維持目前內容並在 stderr 提示。
