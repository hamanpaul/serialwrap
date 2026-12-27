---
type: perf
scope: idle
---
沒有 console 的 hub 不再排 peer 掃描，首個 console 加入後起算三秒；Linux inotify 只以裝置路徑相關的上層名稱喚醒重掃，裝置目錄、溢位及監看目錄生命週期事件仍完整處理。
