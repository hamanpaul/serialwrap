---
type: fix
scope: console
---
板子重開（reboot 命令、開機 banner）或命令逾時之後，在主控台接著打的第一段字不再被無聲丟掉（issue 484）。原因是 console hub 停在世代改變之前的快照，之後的第一段字被當成舊輸入丟棄，板子沒有輸出時最長約 3 秒；現在世代改變之後 daemon 會立刻喚醒 hub 重取快照，之後打的字照常送出或暫存。世代改變之前打的字仍然丟棄，但在線 console 的每一筆丟棄都會寫一筆 `console_input_rejected` 紀錄（不含輸入內容）。
