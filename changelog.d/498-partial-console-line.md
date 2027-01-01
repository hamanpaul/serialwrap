---
type: fix
scope: console
---
在 console 打的一行只剩一部分時，不會再被執行（issue 498）。超過長度上限、已經被丟棄的一行，以前打字的人若剛好取得直接輸入權或離線，剩下的尾段加 Enter 會被當成一行命令執行；現在尾段一起丟棄並留下紀錄（`reason=line_overflow`）。agent lease 期間打的後半行因逾時被丟棄時，打字的 console 會收到說明，提醒板子上可能還留著前半行。
