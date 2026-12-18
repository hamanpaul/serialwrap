---
type: feat
scope: stage3
---

交付 Stage 3 子 PR N1b-1a：L1.5 A/B 比較器（`tools/stage3/ab_diff.py`）開始套用 `contracts/ab_normalization.yaml` 的既有正規化規則，並加入「只比通過與否」清單、逾時列，以及比較器端的 NOT_APPLICABLE（NA）規則與 B 對 B（bb）模式。實作者識別：`claude-opus-5-5`（設計 §6.6：`reviewed_by` 追加的審查者不得與此相同）。

正規化（R-M1～R-M7）：順序固定為 R-M8 (a) 完整性 → 實例根替換、`mappings`、`volatile_keys`、`identity_values`、具名轉換 → 比較。`mappings` 的 `apply_to` 為封閉集合（`non_null_string`、`non_null_int`、`non_null_number`、`int_list_elements`、`loopback_endpoint`），型別不符的值原樣比較，null 對值仍是差異；`consistent` 映射以 `:n>` 結尾的占位符依同側首次出現順序編號，保留值之間的關聯；`argv_value_options` 列出的選項值（如 `--cmd-id`）與回應共用同一組編號。`identity_values` 只在值等於該側已核實 release manifest 的宣告值時換成 `<FIELD>`。`value_transforms` 只能選用內建的 4 個具名轉換：`embedded_decimal`（`<NUM>`）、`log_filename_timestamp`（`_<LOG_TS>.log`）、`wal_ready_nonce`（解碼後的 `__READY__<hex>` 換成 `__READY__<NONCE>`；確實替換時 `crc32`、`len` 改為 `<CRC32>`、`<LEN>`）、`human_source_client`（`human:<HUMAN_CLIENT:n>`）。WAL 記錄的 13 個欄位只准既有的 `wall_ts`、`mono_ts_ns`、`cmd_id` 三條映射，`wal_ready_nonce` 只綁 `payload_b64`、`human_source_client` 只綁 `source`（F-14）；規則檔出現未知鍵或違反上述限制時以 `HarnessError` 中止。`normalize_response` 單獨呼叫時不知道命令與 release manifest，只套用不限命令的具名轉換。

WAL 記錄完整性（R-M8 (a)）：`log tail-raw` 回應的每一筆 `records` 都在 nonce 轉換之前驗證 `payload_b64`（嚴格 base64）、`len`、`crc32`；不符 → 該側完整性問題 `wal record integrity: <case> call[i].records[j] <base64|len|crc32>`，該筆記錄原樣保留、不套轉換，它的差異不得核實。U-27（編排者 2026-12-12 裁定第 2 項）：套用 `mono_ts_ns` 映射之前，該值須為非負整數且不是 bool；B 側違反記產品 FAIL `wal record format: <case> call[i].records[j] mono_ts_ns`（來源未核實時為未核實 FAIL），A 側違反記 A 側完整性問題（INFRA）。

只比通過與否（V-1～V-6）：`l15_case_scope.verdict_only` 與 `required_case_ids` 的交集只比 `verdict`，`source/cli-observations.ndjson` 必須存在、0 位元組且 SHA 已核實；清單案有觀測 → `verdict-only case has cli observations: <side> <case>`。0 位元組的 NDJSON 讀為零列（不再記 `empty NDJSON row`），清單外的零觀測案照舊記 `missing required observation`。逾時列（T-1～T-4）：`{"argv","call_index","rc":null,"stdout":null,"timeout":true}` 兩側同為逾時視為相同，逾時對有 rc 為 `kind:"rc"` 差異，形狀不合 → `missing required observation: source cli_observations[i].timeout`；帶 `error` 的列 → `cli observation error: <型別名>`（完整性）。

NOT_APPLICABLE 比較器端（NA-1～NA-9、NA-13）：`l15_case_scope.not_applicable.a_side` 只適用 A 側、`both_sides` 適用兩側；清單案以 `<case>/contract-blackbox/1/runner-observation.json`（`stage3-runner-observation.v1`、`verdict:"NOT_APPLICABLE"`、`not_applicable.{list,l15_case_scope_sha256}`，run 目錄只含此檔）表示未執行，清單 SHA 綁本次規則檔的 `l15_case_scope` 內容；NA 案不配對、不產生差異，記入輸出的 `not_applicable`。非清單案出現 NA 紀錄、清單案有執行結果、紀錄不合法或清單 SHA 不符皆為完整性問題。`diff_l15` 新增 keyword-only 參數 `mode`（`"ab"` 預設、`"bb"` 只供 B 對 B 量測：`a_side` 不適用、`registered` 必須為空），輸出新增 `mode`、`rules_sha256`、`l15_case_scope_sha256`、`verdict_only_cases`、`not_applicable`。`tools/stage3/ab_verdict.py` 的 `combine` 判定表不變，只在 L1.5 diff 的 `mode` 不為 `"ab"` 時一律回 `INFRA_ERROR`（`bb-mode diff is measurement only`）。

`contracts/ab_normalization.yaml` 追加 `l15_case_scope`（`verdict_only` 7 案、`not_applicable.a_side` 8 案、`not_applicable.both_sides` 1 案，皆為擁有者點名；`verdict_only_observed` 隨 N1b-2），`approved_revision` 4 → 5，既有 `mappings` 不變，`reviewed_by` 留非實作者審閱的紀錄位置。plan 的 T7B 段與 T7 `combine` 判定表同步。欄位層級登記（`CaseChanges`、`ab_fields`，N1b-1b）、`verdict_only_observed`（N1b-2）與 adapter 端的 NA 紀錄產生（N3）不在本 PR。
