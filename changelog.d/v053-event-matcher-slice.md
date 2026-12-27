---
type: perf
scope: core
---
事件規則比對借用輸入的前綴，省去每條規則重複配置與複製；維持 regex 前 4,096 個 Unicode 字元的限制、擷取群組及 contains 的完整輸入行為。
