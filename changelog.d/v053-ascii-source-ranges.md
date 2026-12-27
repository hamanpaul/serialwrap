---
type: perf
scope: proto
---
沒有終端控制字元的 ASCII 來源座標改依 CR 邊界分段複製文字與建立位元組範圍，省去逐字元解碼；全部被移除的 CR 不配置輸出空間，Unicode 與終端控制字元維持既有清理流程。
