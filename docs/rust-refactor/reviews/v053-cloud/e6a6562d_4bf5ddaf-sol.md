> 審查者：claude-fable-5-2（重型任務或 neon 實作的項目；擁有者 2026-11-07 指定）

## A 前輪 finding 核對

| 編號 | 原嚴重度 | 狀態 | 累計未修輪數 | 說明 |
|---|---|---|---|---|
| V053-e6a6562-1 | Medium | 已修 `4bf5ddaf` | 0 | 路徑置頂移到 `import testpilot` 之前，匯入後模組層斷言兩個 plugin、`realhw` 與 `PluginLoader` 載入的類別都在 `REPO_ROOT` 之下。前輪的失敗情境已在匯出樹重現並轉紅（見 B 段）。 |
| V053-e6a6562-2 | Low | 未修 | 1 | 測試名稱未改，本輪無相關變動。Low 不擋放行。 |
| V053-e6a6562-3 | Low | 未修 | 1 | `regression/`、`reliability/` 零 diff。Low 不擋放行。 |
| V053-e6a6562-4 | Low | 未修 | 1 | 同上。 |
| V053-e6a6562-5 | Low | 未修 | 1 | `tools/` 零 diff。 |
| V053-e6a6562-6 | Low | 未修 | 1 | `openspec/` 零 diff。 |
| V053-e6a6562-7 | Low | 未修 | 1 | `regression/` 零 diff。 |

## B 新發現

### 審查清單逐點結果

**0. 登記**：不列 finding，待登記清單見「既有碼待辦」。

**1. 自行構造情境**：本輪沒有重新構造。`git diff --stat e6a6562d..4bf5ddaf -- regression reliability realhw tools .github sw_core crates contracts tests VERSION openspec docs` 輸出為空，plugin 與 CI 定義和前輪逐位元組相同，沿用前輪情境表。五種情境在這個檔裡的對應測試，本輪在受測樹與匯出樹都通過：

| 情境 | 對應測試 |
|---|---|
| 全部排除 | `test_reliability_cli_n5_all_excluded_exits_nonzero_and_reports_fail`、`test_regression_cli_n5_all_excluded_exits_nonzero_and_reports_fail` |
| 部分排除、執行中 SKIP | `test_reliability_cli_n2_partial_exclusion_and_runtime_skip_exit_codes`、`test_regression_cli_n2_partial_exclusion_and_runtime_skip_exit_codes` |
| preflight 拒跑 | `test_reliability_cli_preflight_refused_and_bad_testbed_refused_before_daemon`、`test_regression_cli_preflight_refused_and_unhandled_teardown_fail` |
| teardown 例外 | `test_reliability_cli_unhandled_teardown_exception_exits_nonzero_and_reports_fail`、`test_regression_cli_preflight_refused_and_unhandled_teardown_fail` |

**2. 真的載入 testpilot 1.0.0**：成立，前輪的本機假綠路徑已封住。
- venv 的 `testpilot-core` 版本為 `1.0.0`。
- 系統 python3（沒有 testpilot）跑同一檔為 `1 error in 0.09s`、rc=2，不會 skip。
- `tests/test_rust_ci_workflow.py` 對該檔的 AST 檢查（頂層 `import testpilot`、沒有 `importorskip`）仍通過。
- `gh run list --commit 4bf5ddaf…` 回空陣列，hosted 的 `testpilot-plugins` job 仍未實證。

**3. 非目標**：沒有越界，本輪只動 `tests_testpilot/test_testpilot_plugins.py` 一檔（+154／−11）。

**4. 實跑**：`tests/` 用系統 python3，每次最多 2 檔，經 `light-slot` 依序執行，都帶 `-p no:cacheprovider`。

| 命令 | 最後一行 |
|---|---|
| `pytest -q tests/test_regression_brcm_reboot.py tests/test_regression_guards.py` | `29 passed in 0.20s` |
| `pytest -q tests/test_regression_harness.py tests/test_regression_legacy_upgrade.py` | `46 passed in 0.22s` |
| `pytest -q tests/test_regression_pluginfiles.py tests/test_regression_preflight.py` | `12 passed in 0.17s` |
| `pytest -q tests/test_regression_sdk2.py tests/test_regression_usb_reattach.py` | `7 passed in 0.30s` |
| `pytest -q tests/test_regression_windows_caps.py tests/test_reliability_core.py` | `47 passed in 0.30s` |
| `pytest -q tests/test_reliability_pin.py tests/test_reliability_pluginfiles.py` | `6 passed in 0.18s` |
| `pytest -q tests/test_reliability_reporter.py tests/test_reliability_sdk2.py` | `8 passed in 0.17s` |
| `pytest -q tests/test_reliability_testbed.py tests/test_packaging_entrypoints.py` | `15 passed in 0.18s` |
| `pytest -q tests/test_stage3_l23_producers.py tests/test_rust_ci_workflow.py` | `219 passed in 12.89s` |
| `pytest -q tests/test_v053_c10_carryover.py` | `49 passed in 3.97s` |
| venv-1.0.0（只加 PATH，沒設 `PYTHONPATH`）：`pytest -q tests_testpilot/test_testpilot_plugins.py`，受測樹 | `23 passed in 1.65s` |
| 系統 python3（沒有 testpilot）跑同一檔 | `1 error in 0.09s`（rc=2） |
| `python3 -m policy_check --repo .` | `pass: 25／fail: 0／warn: 2`，rc=0 |
| `python3 -m tools.contracts check` | `{"findings":[],"ok":true,…}`，rc=0 |
| `python3 tests/acceptance/regen_lock.py --check` | `[regen_lock] OK：L1 必要集合鎖結構正確` |
| `python3 -m tools.stage3.required_cases --check` | `Stage 3 分母鎖、指定 Git 種子與 PR base 只增檢查通過。` |

`policy_check` 的兩個 warn（R-19、R-22）是既有項目。

**修正的獨立覆核**：venv 的 editable `.pth` 指向 `v053-tp`，它也在 `4bf5ddaf`，所以在受測樹跑綠沒有鑑別力。以下都在 `git archive HEAD` 匯出到暫存目錄的副本上做（去掉 `crates`、`docs`、`evidence` 等），用 venv-1.0.0、不設 `PYTHONPATH`、經 `light-slot`。

| 副本 | 命令範圍 | 結果 |
|---|---|---|
| 未突變 | 全檔 | `23 passed in 1.80s` |
| 兩個 plugin 的 `evaluate()` 開頭插入 `return True` | 全檔，不 deselect | `9 failed, 14 passed in 1.94s` |
| 檔頭還原成 e6a6562d 的順序、拿掉模組層守門呼叫 | 只跑三支新測試 | `3 failed, 20 deselected in 0.71s` |
| 同上 | 全檔 | `3 failed, 20 passed in 1.63s` |
| 未突變，外層 `PYTHONPATH` 指向 `evaluate` 突變樹 | 全檔 | `23 passed in 1.55s` |
| 未突變，外層設 `SW_STAGE3_TESTBED`、`SW_RELIABILITY_TESTBED`、`SW_STAGE3_RUN_CONTEXT` 為不存在的路徑 | 全檔 | `23 passed in 1.67s` |
| 未突變，外層設 `SW_STAGE3_TESTBED=<regression 範例檔>` | 全檔 | `23 passed in 1.64s` |

- **前輪情境已轉紅**：`evaluate` 突變的 9 支失敗包含 Stage 3 L2 那支（`assert 0 == 1`，`res.rc`），子行程的 `sitecustomize` 路徑也跟著受測樹走。
- **三支新測試有先紅**：沒有修正時三支都紅，其餘 20 支照舊假綠，和前輪描述一致。
- **置頂壓得過外層 `PYTHONPATH`**：指向突變樹時仍載入受測樹。
- **collection 階段沒有副作用**：模組層新增的 `PluginLoader.for_entry_points().load()` 在 conftest 隔離生效前執行。兩個 plugin 的 `__init__` 只設欄位。我用 `sys.addaudithook` 包住模組載入，記錄家目錄下的開檔、`socket.connect` 與子行程，結果 0 筆；過濾條件排除了 venv 與 `prj_pri` 下的路徑。
- **置頂不會遮蔽 testpilot 的相依**：`REPO_ROOT` 下帶 `__init__.py` 的頂層套件只有 `realhw`、`sw_core`、`tools`，venv 的 site-packages 沒有同名套件。

**未實跑**：hosted 的 `testpilot-plugins` job、容器內的 `remote_tunnel_test.sh`、原生 Windows 的 `core_portable`。

### Finding

**V053-4bf5dda-1 [Low] `tests_testpilot/test_testpilot_plugins.py:1274-1275` — `sitecustomize.py` 裡的兩個來源斷言不會讓子行程停下**

- **問題**：Python 的 `site` 會攔下 `sitecustomize` 的例外，印一行 `Error in sitecustomize…` 後繼續執行。實測放一個 `assert False` 的 `sitecustomize.py`，`python3 -c 'print("alive")'` 仍印出 `alive`、rc=0。
- **影響**：不會假綠。我把斷言改成必定不成立後，L2 測試仍然轉紅（`1 failed, 22 deselected`），但錯誤是 `report.json` 的 `FileNotFoundError`。紅燈來自斷言之後的替身沒套上，看不出真正原因是載錯樹。
- **修法**：讓子行程把 `rplugin.__file__`、`rpf.__file__` 寫進一個標記檔或 stdout，由測試本體斷言路徑位於 `REPO_ROOT` 之下；或在斷言失敗時 `os._exit(97)`，由測試檢查結束碼。

沒有 High／Medium。

## 既有碼待辦（不計入結論）

- **待登記節點**（由編排者整合時一次處理）：
  - `tests/` 下 65 個，本輪未增減：`test_reliability_sdk2.py` 6、`test_regression_sdk2.py` 3、`test_v053_c10_carryover.py` 49、`test_rust_ci_workflow.py` 7。
  - `tests_testpilot/test_testpilot_plugins.py` 由 20 個變 23 個（`--collect-only` 核對為 `23 tests collected`）。新增三個：
    - `test_plugins_loaded_from_tested_tree_not_editable_venv`
    - `test_module_load_fails_closed_when_plugin_preloaded_outside_repo[serialwrap_reliability.plugin]`
    - `test_module_load_fails_closed_when_plugin_preloaded_outside_repo[serialwrap_regression.plugin]`
- **entry point 中繼資料仍來自 venv**：plugin 程式現在一定來自受測樹，但 entry point 的名稱與目標取自 venv 的 dist-info，不是受測樹的 `pyproject.toml`。受測樹改了 entry point 宣告時，本機要重裝 venv 才測得到；hosted CI 每次重新安裝，不受影響。
- **兩支 fails-closed 測試依賴 venv 的 editable 指到一棵存在的外部樹**：`v053-tp` 移除後，預載應會變成 `ModuleNotFoundError`，stderr 沒有 `AssertionError`，測試轉紅而不是假綠。這是推論，沒有實測。
- 前輪的 V053-e6a6562-2～7 仍待收進 low-backlog。
- `expected_total` 由分割結果自己加總，查不出分割本身漏掉案例（前輪已列，本輪無變動）。

## 對裁決的異議（不計入結論）

無。

結論：可放行
