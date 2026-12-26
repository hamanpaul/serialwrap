---
type: fix
scope: session
---

Rust session 清單固定本次登記的身分與 alias，避免重物化期間 SID 改名破壞列數與排序；未回應 RELEASED 列保留相符的已提交釋出資料。共用 actor 查詢期限從持有者掃描完成後起算，避免健康 actor 未收到請求就被標為未回應。minicom 選列、等待與重接略過 stale 列；背景結果查詢不再追加等待未回應的非 owner。
