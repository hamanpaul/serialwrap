---
type: feat
scope: share
---
- `serialwrap share` 公布連線碼時多印一行替代用法：對方的主機有其他使用者時，請改執行 `serialwrap connect --code-stdin` 再貼上連線碼，連線碼就不會出現在行程參數。原本可直接貼上的一行不變（issue 414）。
- `share --json` 新增 `connect_stdin_command` 與 `connection_code`，把指令與連線碼分開提供；既有欄位不變（issue 414）。
