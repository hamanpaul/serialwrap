---
type: change
scope: cli
---

`recover_not_ready` 的 action 比對改為直接比對字串常值 `"REATTACH"`，取代為了繞過錯誤碼稽核而寫的 `to_ascii_uppercase` 加 `eq_ignore_ascii_case` 組合；`emitted_codes` 稽核允許清單新增 `REATTACH`（session.recover 回應的 action 值，不是 RPC 錯誤碼）。結束碼行為不變。
