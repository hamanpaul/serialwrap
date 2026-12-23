---
type: feat
scope: stage3
---

案例處置表新增選填欄位 `daemonless: true`（案例處置設計 §ID-4）：標示該案本身不啟動任何 daemon，所以 contract-blackbox 的 daemon 身分檔沒有任何一列是正常的。此前設計已寫明例外，但欄位沒有實作，`s24-xfer-no-retry-side-effect` 只用測試行程內的替身 daemon，A、B 兩側都會被記 `daemon identity missing` 與 `daemon implementation mismatch` 兩條違規。

- **載入器（`tools/stage3/disposition.py`）**：只收布林 `true`（`false`、字串、`1`、空值一律拒收）；必須同時有 `reason` 與 `decision_ref`；只限會執行的處置（FULL、VERDICT_ONLY）與 contract-blackbox 的案。案的 runner 由 `parse_disposition`／`load_disposition` 的 `case_runners` 參數判定，`load_frozen` 讀 manifest 凍結的案例清單（核對 SHA）。表內沒有 `daemonless` 列時完全不讀案例清單，現有處置表的載入結果與 `approved_revision` 不變。`tests/acceptance/stage3_case_disposition.schema.json` 同步加入欄位與條件。
- **身分核對（`tools/stage3/suites`）**：已登記且身分檔零列 → 不記違規，並在該案的身分列註記 `daemonless`；有列時照常核對，登記與否不影響；未登記而零列 → 照舊記 `daemon identity missing`，但不再為同一原因多記 `daemon implementation mismatch`。豁免只依凍結處置，不採信 run 身分列自己帶的註記。
- **`s24-sup-systemd-runtime`**：以 `systemd-run` 起真的 daemon，缺的是身分列而不是 `daemonless`；在 `tests/contract_blackbox/test_s24_supervision_systemd.py` 的 `start()` 通過 `health.ping` 之後補記一列。

本項不修改 `contracts/stage3_case_disposition.yaml`：哪些案登記 `daemonless`、`approved_revision` 前進與審閱，由擁有者裁決後另行處理。
