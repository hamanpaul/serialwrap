## A 前輪 finding 核對

依最後範圍說明，本次只核對 V051-de56290-1，沿用前次程式差異審查結論。

| 編號 | 原嚴重度 | 狀態 | 累計未修輪數 | 說明 |
|---|---|---|---:|---|
| V051-de56290-1 | High | 已修 `de56290f` | 0 | 補交證據已核實，無新增 commit；詳見下列核對結果。 |

- **版本與 sw-core**：[log](~/prj_pri/serialwrap-worktrees/v051-r2f2/target/r2f2/h2k-logs/round2-sw-core.log:1) 的 HEAD、tree、測試檔 SHA 均與目前 checkout 相符；逐項加總為 **2325 passed、0 failed、1 ignored**。
- **4×3**：逐份解析 12 份原始 log，本項 156 個 `bc22_daily_*` 加 `i271_no_newline_stdout_and_nul_are_exact`，共 **1884 passed、0 failed**；完整 binary 合計 **5084 passed、4 failed**，與回報一致。
- **指定三節點對照**：`self_test_during_recover_after_boot_done_is_passive`、`i309_terminal_snapshot_last_seq_excludes_post_snapshot_rx`、`i294_r17_profile_switch_rejects_old_regex_prompt_for_both_timeouts`，在 `debcfd8f` 與修後均各 **12/12 通過**，不能以本次起點對照解釋先前紅燈。
- **稽核與注入**：[稽核 log](~/prj_pri/serialwrap-worktrees/v051-r2f2/target/r2f2/h2k-logs/round2-audit.log:13) 為 435 子例、待核對 0、同源比較 0。我以唯讀方式在記憶體重產，與交付表完全一致；另重現 [注入驗證](~/prj_pri/serialwrap-worktrees/v051-r2f2/target/r2f2/h2k-logs/audit-probes.log:7)，確認同源比較會被抓到並以 exit 1 結束。

## B 新發現

NO FINDINGS。

## 既有碼待辦（不計入結論）

修後四個範圍外失敗已明確記錄：

- `i309_terminal_snapshot_waits_for_rx_publication`：起點對照也失敗。
- `i309_zero_quiet_window_keeps_rx_sequence_issued_before_wal_and_terminal_snapshot`、`i309_prompt_timeout_keeps_first_terminal_receive_snapshot`：internal timeout，起點未重現。
- `wp56_spontaneous_reboot_has_no_evidence_wait`：實際 11 秒，起點未重現。

後三項不能據此宣稱為修前已存在；依本次範圍裁決，不計入結論。

## 對裁決的異議（不計入結論）

無。

全程未修改檔案，工作樹維持乾淨；未重跑完整測試。

結論：可放行