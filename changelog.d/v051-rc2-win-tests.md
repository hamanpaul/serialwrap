---
type: fix
scope: tests
---
0.5.1 rc.2 修正 Windows 原生 L1 的測試可攜性（不改產品碼）：`cargo_l1_results.py` 只採計 libtest `failures:` 段之前的結果行，父行程 panic 訊息內嵌的子行程輸出不再造成重複 nodeid。

`ServiceRig` 新增 `RigPathStyle`：預設仍為 POSIX；把真實暫存路徑寫進 YAML 的 issue 311／312 測試改用 `Native`，在 Windows 依 `ntpath` 解析 `C:\…` 的 agent log 目錄，不再被接到 `/fake/profiles` 之後。
