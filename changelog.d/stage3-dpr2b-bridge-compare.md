---
type: feat
scope: stage3
---

Stage 3 L1.5 A/B 的 bridge（func-test）比較端改依產生端標記的 op 脈絡比較，並由逐案報告決定每側的 PASS／FAIL（Stage 3 機制設計 r5 §2.②、DP-9）。

- **輪詢折疊**：只折疊 `cli.ndjson` 中宣告了 `poll` 的呼叫，每個 `(op_id, poll.key)` 留最後一次。沒有宣告的呼叫逐筆計數，數量不同記 `call_count`；只有一側輪詢記 `poll_presence`。
- **配對**：依 `op_id` 配對，parallel 子步驟不受完成順序影響。argv 比代入前的 `argv_template`。差異路徑由 `call[i]` 改為 `op[<op_id>].call[k]`／`op[<op_id>].poll[<key>]`（只限 bridge，其他 runner 不變）。
- **命令關聯與 parallel 終態**：以 `cmd_origin`／`cmd_ref` 關聯 submit 與查詢，parallel 內各命令的終態五欄（`status`、`error_code`、`partial`、`recovery_action`、`exit_code`）改以 parent 為單位比無序集合，記 `outcome_multiset`。終態取最後一筆有效觀測，之後的查詢失敗不覆蓋它，查詢失敗本身仍在自己的 op 比較。
- **fail-closed**：缺標記、標記互相矛盾、孤兒查詢、重複來源、關聯欄位不合格、與同一列的 argv 或回應矛盾，或 `annotate_error`，一律令該側 `integrity=false`，不猜歸屬。
- **身分核對**：adapter 在每個 bridge run 目錄寫入本側 `release-manifest.json` 副本。比較端核對它與 manifest 宣告的 SHA、CLI SHA、起訖兩棵部署樹，並以 `tools/stage3/daemon_identity.py` 分類每一筆 `daemon_live`；func-test 自報的 `implementation` 標籤不參與判定。身分值遮罩因此對 bridge 生效。
- **PASS／FAIL 來源**：可核對的 FAIL 即使沒有 `comparison.json`，也歸為 B 側產品失敗或 A 側基線失敗，不再降成 INFRA；比較檔寫 PASS、損壞，或 case／run 身分不符時也一樣（後兩者另記為該側完整性問題）。VERDICT_ONLY 案須有可核對且 `gate_eligible` 的 PASS，比較檔可以不存在。其他情形記 `bridge verdict evidence insufficient`，該側 `integrity=false`。
- **「可核對」規則只留一份**：由 L1.5 adapter 抽成 `tools/stage3/functest_evidence.py`，adapter 與比較端共用。
