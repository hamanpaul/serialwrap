---
type: fix
scope: arbiter
---

修正 issue 415 prompt 身分與結清歷史：同一行 CR 清除後的新 prompt 依原始 RX 位置重新起算半行 200 ms，避免沿用舊判定提早送出 agent 命令；同一 prompt 從暫不可採用恢復時，human 行與 pending_human 結清不得早於恢復當批 RX，保留原發布時刻與半行判定，避免 PromptSettled 與歷史快照倒填。
