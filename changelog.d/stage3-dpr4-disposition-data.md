---
type: feat
scope: stage3
---

案例處置表 `contracts/stage3_case_disposition.yaml` 依擁有者裁決寫入全部非 FULL 列，`approved_revision` 升為 2。280 列的分布：FULL 216、NA_BOTH 34、NA_A 19、VERDICT_ONLY 9、EXTERNAL 2。比較器、判定器與 adapter 的程式未改。

- **Windows gap 批次（OD-123）**：24 列（L1.5 2、L2 8、L3 14）記 NA_BOTH，替代覆蓋指向 Linux 同案或 Windows 承接案；案例不刪、分母不變。
- **逐案暫記（OD-123）**：10 列（3 列 NA_A、7 列 NA_BOTH）在 `reason` 寫明「暫記」，Windows 第一次實跑後逐列定案。
- **G1 未量四案（OD-124）**：
  - `s24-sup-systemd-runtime` 記 VERDICT_ONLY，執行地點 EL-3。
  - `s24-upd-guards` 在 ID-6 合併前暫記 NA_A（cli 用 `source_commit_build`，EL-2）。
  - `s24-upd-rollback-cross-stage` 記 NA_A（daemon 用 `source_commit_build`，EL-2）：只看 B 側結果。
  - `p7-latency-noise-control-latency-under-flood-with-events` 維持 FULL，改在 EL-4 安靜時段執行。
- **EXTERNAL（OD-125）**：Windows 的 `l15-transport-disconnect` 與 `sm-04-device-unplug` 記 EXTERNAL、`post_release`。
- **其他**：cargo 類 5 案與 `ev-01-spawn-handler` 的 Windows 列記 NA_A；`win-task-72h` 記 NA_BOTH（擁有者特批）。
- **coverage_map 多登記節點（DP-11）**：Linux L1.5 出口的 5 列登記 `a02_extra_nodes`，共 11 個 nodeid（含各參數）；同一候選、同一平台的 L1 結果須逐節點 PASS，該列才算覆蓋。
  - `s24-flash-holder-gone`、`s24-mcu-rpc-shapes`、`s24-sup-systemd-runtime`、`s24-upd-rollback-cross-stage` 各 1 個。
  - `s24-upd-guards` 7 個（4 個測試函式，其中兩個有參數）。
- **守門測試**：`tests/test_stage3_ab_contract_scope.py` 新增資料守門測試，逐項釘住上列裁決；另由 `coverage_map.yaml` 與 L1 鎖推導 `a02_extra_nodes`，要求與處置表完全相等。

已知限制（交 T14B）：目前沒有程式核對 `alt_coverage.kind: exit_row` 的替代覆蓋。31 列 NA_BOTH 用這個形式，全在 Windows 出口；在 T14B 完成前一律未解決、出口 INCOMPLETE（fail closed，不會誤判 PASS）：

- **L1.5（6 列）**：`ab_verdict.assemble_exit` 一律記 `NA_UNRESOLVED`，不看被引用列的結果；該出口因此不會判 PASS（其他證據全部通過時為 INCOMPLETE）。
- **L2（8 列）、L3（17 列）**：`assemble_exit` 目前只支援 L1.5 出口，這兩個出口的處置計分尚未實作；替代覆蓋要在實作時一併處理。
