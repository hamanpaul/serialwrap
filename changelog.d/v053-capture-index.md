---
type: perf
scope: memory
---
背景 capture 結案後歸還環形淘汰留下的索引空槽，保留原有 chunk 內容、cursor、丟棄計數與 quiet window 期限。
