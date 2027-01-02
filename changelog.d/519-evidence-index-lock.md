---
type: fix
scope: stage3
---
修正 Stage 3 證據索引工具在 Windows 上第一次同時寫入時直接失敗（issue 519，不影響產品）：空的鎖檔直接上鎖，後到的會排隊等待。
