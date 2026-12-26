---
type: perf
scope: core
---

- 命令輸出及 WAL mirror 的文字清理改為位元組區段處理；不需轉換時可借用原文，維持既有 UTF-8、ANSI、CR、退格及控制字元語意。新增 100,000 組逐批隨機對打、配置次數及 Python golden 防線（計畫 C3）。
