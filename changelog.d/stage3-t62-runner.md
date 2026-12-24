---
type: feat
scope: stage3
---

A/B 執行器（`python3 -m tools.stage3 ab-run`）接上 Linux 的 L2 與 L3 硬體層，不再一律回「尚未交付」。

L3 的凍結核對不再因長跑案而一定失敗：判斷「本層是否有案例引用某不變量」時，L3 中 `family` 為 `longrun` 且不在本次必要集合內的案例不計入
（長跑不在 Stage 3 範圍內）。其他層、其他案例與「已選案例是否涵蓋」的判斷都沒有改變；長跑案在必要集合內卻沒被選到，仍然違規。

- **開跑前先擋**：平台、執行地點、reset 與指紋命令、板子對照、鎖檔路徑等設定不合時，在取得 bench 鎖、起 daemon、碰板子之前就停下，結果是 INFRA_ERROR。
- **整場只用一把 bench 鎖**：從第一側建立實例之前取得，到最後一側收尾完成才放開；期間 regression、realhw 等工具不會插進來。引擎沿用同一把鎖。
- **每側自己起、自己停 daemon**：起之前核對沒有別人在用板子，起之後核對監聽者就是本側的程式。停止前也先核對，不是本側的 daemon 不會被停。
- **收尾沒有確認就不起下一側**：停止、釋放驗證、殘留清點任何一項不通過或查不清楚，都記為 INFRA_ERROR，並保留該側的執行目錄供人工處理。中途按 Ctrl-C 也會停掉本側 daemon、放開鎖、寫出報告。
- **B 側的產品失敗不會被收尾問題蓋掉**：整體結果仍是 FAIL。
- 一側沒有任何案例真的執行時，報告不再宣稱該側身分已核實。
- **L3 涵蓋核對略過的不變量寫進報告**：A/B 報告頂層 notes 對每個因未入選的長跑案而略過的不變量各寫一則 `invariant only referenced by excluded longrun cases: <名稱>`（正式 L3 Linux 必要集合恰為 `zero_tx_on_reject`）；清單由 `load_manifest` 凍結在 `AbManifest.longrun_coverage_skips`，算不出來時 notes 明寫 `longrun coverage skip list unavailable`。`verify_case_coverage` 的回傳型別不變；L1.5、L2 沒有長跑案，結果與報告內容都和放寬前相同。
- L2／L3 的報告多了 `bench_lock`，每側多了 `activation`、`deactivation`、`dut_clean`、`dut_clean_violations`、`resources`。

L1.5 的流程、報告欄位與結束碼都沒有改變。長跑與 Windows 硬體層不在這次範圍內，仍會在開跑前拒絕。
