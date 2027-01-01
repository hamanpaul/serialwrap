---
type: fix
scope: console
---
在第二個（行模式）主控台輸入密碼時，密碼不再出現在命令紀錄（issue 497）。以前板子等密碼時，從沒有直接輸入權的主控台打的密碼會以明文留在命令紀錄的 `command` 欄（`serialwrap cmd status` 看得到）；現在顯示 `<redacted>`，板子照樣收到原本的內容，一般命令的紀錄不變。
