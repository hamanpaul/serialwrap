---
type: fix
scope: session
---

Rust 0.5.1（BC-11）在真正 probe 已送出且失敗、probe 前後 raw RX 計數皆為零，且 session 自 attach 起無 RX 歷史時，維持 `PROMPT_UNAVAILABLE` 並附上收發方向與可能原因的 detail。取消或 TX 拒絕不附提示；Python 0.4.x 基線與既有 Python golden 不變。零 RX 不足以單獨判定接線、鮑率或 USB 原因。
