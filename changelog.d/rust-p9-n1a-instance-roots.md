---
type: feat
scope: stage3
---

交付 Stage 3 子 PR N1a：非 bridge runner（`contract-blackbox`、`windows-native`）的實例根（instance roots）。L1.5 A/B 比較要把兩側 run 各自建立的暫存目錄替換成占位符；現行比較器只能由 socket／endpoint、`wal.wal_dir`、`mirror_path` 推導實例根，黑箱測試實際使用的根（`/tmp/swp7-*`、`/tmp/swp8-*`、`/tmp/sw21-*`、pytest basetemp）推不出來。N1a 讓產生端把這些根宣告在 `source/instance-roots.json`（`stage3-instance-roots.v1`：`{"schema_version","roots":[{"label","path"}…]}`，`roots` 可為空），比較端讀進來替換。

比較端（`tools/stage3/ab_diff.py`）：`contract-blackbox` 與 `windows-native` 的每個 run 必須有 roots 檔，列入 `source_files` 並核對 SHA（缺少 → `missing source file: source/instance-roots.json`；`rust-l1` 不受約束，bridge 行為完全不變）。`label` 須符合 `^[a-z][a-z0-9_-]{0,31}$`，同一 run 內 label 與 path 皆不得重複；path 須為絕對、已正規化、不含 `..`、不以分隔符結尾，並拒收 `/`、`/tmp`、`/var/tmp`、`/dev/shm`、`/home`、`/root`、`/run`、`/var`、只有 1 個路徑段的根，以及該側報告目錄的祖先或等於它的根；違反 → `instance root invalid: <label>`。同一案兩側 label 集合不同 → 兩側都記 `instance root labels differ: <case>`；以上皆為完整性問題，判 INFRA，不判產品 FAIL；證據異常時兩側占位符不對稱，只由根路徑造成的 argv／value 差異（抹除兩側根占位符與絕對路徑後即相同者）不得核實為產品 FAIL，與根路徑無關的獨立差異維持原判。替換範圍是 argv 每個 token（含 `--opt=value`）與回應中所有字串值，物件的鍵不替換；只在路徑段邊界、單次掃描由長到短，占位符為 `<ROOT:label>`；既有推導出的根與 `<ROOT>` 占位符保留，推導根與宣告根同一路徑時以宣告根為準。`normalize_response` 新增 keyword 參數 `roots: Sequence[tuple[str, str]] = ()`（`(label, path)`），原有的 `instance_root` 參數不變。沒有登記到的暫存路徑照原樣比較，比較器不猜測補上。

產生端：`tests/contract_blackbox/instance_roots.py` 為登記表（固定模組名 `sw_stage3_instance_roots`），`bb_harness.register_instance_root(path, kind)` 登記、`isolated_env`（`iso`）、`bb_p7.P7Rig`（`p7`）、`p8_fixtures.SwEnv`（`p8`）、slice21 `start_daemon`（`s21`）建根處呼叫它；label 為 `<種類>-<登記序號>`，同一路徑只登記一次。`tests/resource_report_plugin.py` 於 sessionfinish 把 `--basetemp`（label `basetemp`）與登記的根依序寫入 `SW_STAGE3_INSTANCE_ROOTS` 指向的檔案，寫入失敗使結束碼非 0。**未設 `SW_STAGE3_INSTANCE_ROOTS` 時 `tests/contract_blackbox/**` 的任何行為都不變**（不登記、不載入登記表、不建檔）。adapter（`tools/stage3/suites/contract_blackbox.py`）每案以系統暫存目錄下的短路徑 `--basetemp` 啟動 pytest（案例結束後移除）、設 `SW_STAGE3_INSTANCE_ROOTS=<run>/source/instance-roots.json`，並把 roots 檔列入 `source_files`（由五個來源檔增為六個）。plan 的 `normalize_response` 段註明 `roots` 參數與 `<ROOT:label>`，`test_adapter_reports_follow_t7b_observation_contract` 加「宣告根」情境。

`contracts/**`、`behavior_changes.yaml`、`cases.yaml` 不動；N1b（正規化擴充、欄位層級登記）、N2（同 CLI 的 A 配對包）、N3（NOT_APPLICABLE 與 verdict-only）不在本 PR。
