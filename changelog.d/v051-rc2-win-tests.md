---
type: fix
scope: tests
---
0.5.1 rc.2 修正 Windows 原生 L1 的測試可攜性（不改產品碼）：`cargo_l1_results.py` 只採計 libtest `failures:` 段之前的結果行，父行程 panic 訊息內嵌的子行程輸出不再造成重複 nodeid。
