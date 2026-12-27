---
type: fix
scope: console
---
Windows 的 com0com console（`windows.serial_console`）不再因為對端沒人開而消失：

- session 有連線期間一直持有 console 埠；對端沒開或中途關閉時只丟棄那段畫面，之後再開就會繼續顯示，UART、WAL 與其他 console 不受影響。
- 埠真的出錯才關閉，並以 1～30 秒遞增的間隔自動重開；同樣的錯誤只記一次。
- 拔掉板子（包括清除 session 途中拔掉）會放開埠，重新接上後再開。
- `session list` 與 `console-list` 會顯示 com0com console、對端埠名與開不成的原因；設定有歧義時不開啟並警告。
- `sw-com0com-helper` 失敗時會帶出 setupc 的原因，`install --physical-port` 可替兩端設定容易辨認的名稱（需要系統管理員權限）。
