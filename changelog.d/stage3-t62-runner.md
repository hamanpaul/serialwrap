---
type: feat
scope: stage3
---

A/B 執行器（`python3 -m tools.stage3 ab-run`）接上 Linux 的 L2 與 L3 硬體層，不再一律回「尚未交付」。

**L3 目前還跑不起來**：L3 的案例中只有長跑案登記了 `zero_tx_on_reject` 這項不變量，而長跑不在 Stage 3 的範圍內。
既有的凍結核對因此一定回報「不變量沒有涵蓋」，在取得 bench 鎖、起 daemon 之前就以 INFRA_ERROR 結束。這條核對規則要不要調整待裁決，
這次沒有更動。L2 不受影響。

- **開跑前先擋**：平台、執行地點、reset 與指紋命令、板子對照、鎖檔路徑等設定不合時，在取得 bench 鎖、起 daemon、碰板子之前就停下，結果是 INFRA_ERROR。
- **整場只用一把 bench 鎖**：從第一側建立實例之前取得，到最後一側收尾完成才放開；期間 regression、realhw 等工具不會插進來。引擎沿用同一把鎖。
- **每側自己起、自己停 daemon**：起之前核對沒有別人在用板子，起之後核對監聽者就是本側的程式。停止前也先核對，不是本側的 daemon 不會被停。
- **收尾沒有確認就不起下一側**：停止、釋放驗證、殘留清點任何一項不通過或查不清楚，都記為 INFRA_ERROR，並保留該側的執行目錄供人工處理。中途按 Ctrl-C 也會停掉本側 daemon、放開鎖、寫出報告。
- **B 側的產品失敗不會被收尾問題蓋掉**：整體結果仍是 FAIL。
- 一側沒有任何案例真的執行時，報告不再宣稱該側身分已核實。
- L2／L3 的報告多了 `bench_lock`，每側多了 `activation`、`deactivation`、`dut_clean`、`dut_clean_violations`、`resources`。

L1.5 的流程、報告欄位與結束碼都沒有改變。長跑與 Windows 硬體層不在這次範圍內，仍會在開跑前拒絕。
