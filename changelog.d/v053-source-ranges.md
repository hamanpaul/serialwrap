---
type: perf
scope: proto
---
來源座標清理在完成換行正規化後，若沒有 ANSI、BEL、backspace 或 DEL，直接沿用文字與座標，省去第二輪掃描與配置；原始 UTF-8 範圍及終端控制字元的清理結果不變。
