---
type: feat
scope: stage3
---

交付 Stage 3 子 PR N1b-1b：L1.5 A/B 比較器的欄位層級登記（擁有者 2026-12-11 裁決：absolute_only BC 只登記實際會不同的欄位，同一回應的其他欄位照常比較，整案吸收移除；2026-12-12 裁決第 1 項：不做 drop_elements，只有三種語意）。只交付登記**機制**；`contracts/behavior_changes.yaml` 的實際 `ab_fields` 內容與 revision 前進屬 N1b-3，`verdict_only_observed` 屬 N1b-2，本 PR 都不動。實作者識別：`claude-sonnet-5-5`。

BC 的選填鍵 `ab_fields`（`tools/contracts/catalog.py`）：新增 `_BC_OPTIONAL`，只允許 `ab_participation == absolute_only` 的條目（F-1）；每一項為封閉鍵集 `cases`、`commands`、`match`、`path`、`reason`，`match` 只接受 `any`、`present_only_in_a`、`present_only_in_b`（已撤回的 `drop_elements` 與 `where`、`side`、`element_contract`、`adjust` 一律記問題）；`path` 為回應根起算的點分路徑，物件鍵限 `[A-Za-z0-9_]+`，`*` 只比對清單索引，不接受 `call[i]` 前綴、空段、`**` 或其他字元；路徑首段為 `records` 時記問題（F-13 靜態）。`commands` 有鍵時才限定命令（空清單等於沒有任何前綴可符合，不吸收）。`ab_fields[].cases` 與 `case_ids` 彼此獨立，`case_ids` 全檔唯一的既有檢查不放寬。`BehaviorChange` 新增帶預設值的 `ab_fields` 欄位，`schema_version` 維持 1（舊檔照樣合法）。

載體（`tools/stage3/ab_verdict.py`）：`case_changes()` 回傳 `CaseChanges`（dict 子類，鍵值語意不變：case → 主要 BC），另帶 `field_scopes`（change → `FieldScope` 序列，只含有 `ab_fields` 的條目）；形狀不符、或 `ab_fields` 出現在非 absolute_only 的條目為比較器錯誤。`combine` 判定表不變，只在 diff 帶 `field_scope_notes` 時把它們併入 notes（診斷，不影響判定）。

比較（`tools/stage3/ab_diff.py`）：處理順序為 R-M8 (a) 完整性 → 正規化與 G2 → 欄位範圍遮罩 → 比較（F-3），被遮罩的節點從兩側移除，同一回應的其他葉節點照常比較。`present_only_in_b` 只在 A 缺該節點或為 null、B 有且非 null 時遮罩（`present_only_in_a` 對稱）；範圍只在 `cases` 含該案、且（有 `commands` 時）兩側邏輯 argv 都以其中一個前綴開頭時生效；只有 `kind == "value"` 的差異能被吸收（verdict、call_count、argv、rc 含逾時不能，F-2）；多個 BC 的範圍可同時命中同一路徑（F-7）。F-6：`registered_change` 只指派給 `diff` BC 的案（reason 仍為 `both-scope change differs`），absolute_only BC 的 `case_ids` 不再整案吸收，未被遮罩的差異是未登記差異；N1b-1b 合併到 N1b-3 之間，原本靠整案吸收過關的案會判 FAIL（預期，彩排紀錄註明）。路徑最後一段為 `*`（清單元素）的位置不處理：移除清單元素會移動索引，等於 drop_elements，所以這種範圍不命中、差異保留。F-13 執行期：遮罩的子樹含同時帶 `payload_b64` 與 `crc32` 的 WAL 記錄形狀物件、或路徑穿過這類物件時，該遮罩不生效、差異照常產生。`diff_l15` 只在 `isinstance(case_changes, CaseChanges)` 時讀 `field_scopes`，plain Mapping 視為沒有欄位範圍（fail closed）；`mode="bb"` 且 `case_changes` 帶欄位範圍時 `HarnessError`（NA-13 補半）。輸出新增 `waivers_applied`（逐案 `{"change","scope","matched"}`，只列實際遮罩過節點的範圍）與 `field_scope_notes`（`unused field scope: <BC>[<i>]`、`field scope cannot waive WAL records: <BC>[<i>]`，只作診斷）。

plan 的 T7B 輸出契約、T7 判定表（absolute_only 的整案略過改為欄位範圍命中者略過）與 `case_changes` 介面同步；`tests/fakes_ab_diff.py` 的資料契約說明同步。
