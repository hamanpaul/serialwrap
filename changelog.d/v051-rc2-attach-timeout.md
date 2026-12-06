---
type: fix
scope: console
---

console attach 的 PTY handoff 與 timeout 現在以單一 token 狀態同步。timeout 勝出時關閉暫存 PTY，並撤回遲到的 console／lease；handoff 勝出時，即使 RPC 等待期限已到，呼叫端仍收到成功回覆。
