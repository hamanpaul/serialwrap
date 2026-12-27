---
type: fix
scope: rx
---
修正 C6 syscall 計數器的 SIGTRAP 傳遞與完整標記驗證，納入工作執行緒的 syscall，新增正式 reader／actor／hub 的四情境配置與喚醒計數，以及 X2 預算與 X4 整窗掃描的獨立回歸防線。X2 超額仍如實失敗，未放寬觀測時點或驗收上限。
