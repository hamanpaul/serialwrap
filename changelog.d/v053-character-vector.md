---
type: perf
scope: core
---
命令完成判定與輸出擷取共用字元陣列建構：ASCII 依精確長度一次配置，省去重複 UTF-8 解碼與擴容；Unicode 與所有字元座標維持原有行為。
