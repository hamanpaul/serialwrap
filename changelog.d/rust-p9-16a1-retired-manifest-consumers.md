---
type: feat
scope: stage3
---

Stage 3 T16-a1：Rust 端與契約認得「Python daemon 已退役」的 release manifest，未退役 manifest（Stage 1／2）的行為逐位元組不變。

- 契約：`contracts/release_manifest.schema.json` 新增頂層 `retirement`（只允許 `{"python_daemon":"removed"}`）。stage `"3"` 時必帶標記，daemon 只能是 Rust launcher，不得帶 `python_cli_delegate` 或 daemon 的 `entry`／`runtime`／`package`；其他 stage 維持既有必填，且不得帶標記。另新增選填布林 `dev_build`。`x-catalog-revision` 升為 4。
- `sw-proto`：`python_cli_delegate_entry` 改為 `Option`，新增 `Retirement`、`retirement()`、`python_daemon_retired()`、`validate_retirement` 與 `ManifestError::RetirementInconsistent`。不一致的退役 manifest 一律是解析錯誤，不降級為未退役。頂層 `dev_build` 帶了但不是布林時同樣是解析錯誤。
- `serialwrapd` launcher：退役的 Rust manifest 直接執行 Rust daemon。被竄改成「退役標記加 python」時，stderr 印 `serialwrapd: INTERNAL_ERROR: python daemon retired by release manifest` 並 exit 2，不啟動 Python 子行程。新增 `resolve_launch`／`LaunchPlan`／`LaunchError`。
- CLI：daemon 定位在退役 manifest 下一律跳過 manifest runtime。安裝驗證與 `version_pairing` 不核對 runtime、package、delegate，資產改核對版本根 `assets/skill/…`、`assets/profiles/**`。delegate 缺席時走既有 INTERNAL_ERROR，不新增錯誤碼。
- doctor（BC-29，rust_only）：退役 manifest 下 `python`、`pyyaml` 為 `ok:true`、`advisory:true`，detail 為 `python daemon retired`，不執行 Python runtime 查詢。檢查項目的名稱、數量、順序不變。
- Stage 3 A/B（`tools/stage3/ab_manifest.py`）：候選 B 帶 `dev_build` 鍵時回 `HARNESS_MANIFEST_INVALID`（D11 (b)）。

建出 Stage 3 bundle（`mkbundle.sh --stage 3`）屬 T16-a2，不在本項。
