---
type: feat
scope: stage3
---

Stage 3 A/B 改以逐列的案例處置表 `contracts/stage3_case_disposition.yaml`（`approved_revision: 1`，schema 在 `tests/acceptance/stage3_case_disposition.schema.json`）決定每個（出口, 平台, 案）的處置：FULL、VERDICT_ONLY、NA_A、NA_BOTH、EXTERNAL。

- **取代 `l15_case_scope`**：處置表取代 `contracts/ab_normalization.yaml` 的 `l15_case_scope`。原 16 列遷移為 Linux L1.5 的 VERDICT_ONLY／NA_A／NA_BOTH 列；規則檔移除該節，`approved_revision` 升為 6，再帶這一節即以未知鍵拒收。
- **分母不縮**：處置檔逐列明列分母鎖的全部 280 個三元組。缺列、鎖外列、重複列一律拒收整個檔，不補 FULL。
- **非 FULL 列的必填欄**：缺 `reason`／`decision_ref`／`alt_coverage`，或 EXTERNAL 缺地點與計分模式，一律拒收。
- **唯一 loader**：比較器、判定器與 L1.5 adapter 都經 `tools/stage3/disposition.py` 讀 `m.tools` 凍結的處置檔。A/B runner 不直接呼叫處置模組，而是把 run manifest 與凍結的 case 列交給比較器（`diff_l15` 的 `frozen_manifest`、`frozen_cases`），由比較器在 `round.diff_l15` 依賴內讀取；manifest 沒有凍結處置檔時不授予任何 NA／VERDICT_ONLY 例外。
- **執行前選案**：處置在選案、preflight 與 spawn 之前生效。
  - 不交給引擎的（側, 案）不呼叫引擎、不選節點或情境、不啟動子行程，改寫 NA 紀錄。
  - 反向守門：處置規定不跑的案出現執行證據時，記 `disposition violated: <side> <case> executed`，該側 integrity 失敗。
- **NA 紀錄 v2**：NA 紀錄改為 `stage3-runner-observation.v2`，帶處置碼與處置檔 SHA，任何 runner 都適用；v1 NA 紀錄不再接受。
- **計分**：
  - NA_BOTH 缺替代證據、EXTERNAL `pre_release` 時出口 INCOMPLETE。
  - EXTERNAL `post_release` 該列永遠 `EXTERNAL_PENDING`。無證據、有效且地點相符的 PASS 不擋出口；有效且地點與 bundle 都相符的 FAIL 使出口 FAIL；地點不符的 PASS 只留 note；地點不符的 FAIL 與任何格式不合的證據（含 bundle 不符、`bundle_sha256` 不是 64 碼小寫 hex）使出口 INCOMPLETE。外部 FAIL 由結構化旗標判定，不比對 note 文字。
  - `external_evidence` 的鍵不是本出口的 EXTERNAL 列時，出口 INCOMPLETE。
  - `a02_extra_nodes` 未證明時一律擋出口，不論該列處置。
  - L1 結果摘要必須帶 `platform`，只採等於本出口平台者。
  - NA_A 的 B 側 FAIL 即 FAIL；B 側 SKIP／ERROR 不解決該列。
  - `artifact_under_test.daemon=source_commit_build` 只能 NA_A。任一側有 `source_commit_build` 元件時，dev bundle manifest 的 `git_revision` 必須等於 B 側已核實 release manifest 的 `git_revision`（兩側都與 B 比）；B 側沒有已核實的 release manifest，或其 `git_revision` 不是 40 碼小寫 hex 字串（含 `[]`、`{}` 等非字串值），即判不符，比較器不拋例外。
- **`execution_location` 與分段組合**：run manifest 新增選填 `execution_location`（缺值為 EL-1）。
  - 單段比較只輸出各（列, 側）結果與「不屬本段」清單，`combine` 不以單段判出口 PASS；該段 runner 報告為 INFRA_ERROR／`HARNESS_CASE_SET_INCOMPLETE`（待組合，不是比較器錯誤）。
  - `ab-report.json` 新增 `exit_item_id`、`execution_location`，側別列新增 B 候選的 `git_revision`。
  - 出口組合函式 `ab_verdict.assemble_exit` 只接受呼叫端組好的記憶體內分段；四個條件全部成立才組合，否則記 `segment assembly: <原因>`，出口 INCOMPLETE。讀段報告、證據索引收錄與 L1 結果帶 commit 的正式轉接留給後續項目。單段執行永遠不判出口 PASS。
  - 每段比較輸出自帶的地點、出口與平台必須與外層宣告及本出口相同；採用的 VERDICT_ONLY 例外必須恰為處置表在該地點授予的集合，否則記段組合問題。`diff_l15` 輸出新增 `exit_item_id`、`platform`（未凍結的嚴格模式為 `null`）。
  - 選填段輸入 `run_status`（該段 runner 在比較之外的判定）依 runner 優先序只會讓該段更嚴重；形狀不合即段組合問題。
  - 逐列 FAIL 只採該段 `combine` 核實的 B 側產品失敗；未核實的 FAIL 保留該段 INFRA，A 側 FAIL 為基線無效。出口優先序與 runner 相同，FAIL 最優先。
