---
type: feat
scope: ci
---

新增 Thala worktree-exec gate `pytest-memory`（`.thala/gates/pytest-memory.json`、`.thala/gates/pytest_memory/`）：在同一行程內以 `pytest.main` 執行 `memory_only` 測試子集（由 marker 選取，並排除 `process_rpc`、`posix_pty`、`windows_native`、`windows_com`、`physical_uart`、`supervisor_runtime`、`interactive_desktop`；另有擁有者 2026-12-15 裁定的唯一路徑排除 `--ignore-glob=tests/test_stage3_*.py`，寫成單一具名常數 `IGNORE_GLOB`，Stage 3 A/B 工具測試由每張 PR 的 GitHub CI 全套 pytest 補驗），整段不啟動 python 或 shell 子行程；pytest exit 5（子集為空）判失敗，basetemp 建在 worktree 外。說明與本機重現步驟見 `docs/thala-gate.md`，契約測試見 `tests/test_thala_gate.py`（含以 gate 的真實參數對真實 `tests/` 做行程內 `--collect-only` 的檔案層級檢查，與拿掉該參數的對照組）。

測試基礎設施：`tests/liveguard.py` 的 `snap_daemon()` 在探測 systemd 前先以 `shutil.which("systemctl")` 判斷，找不到 `systemctl`（例如 Thala 容器）時把 system／user 兩個 scope 視為不可達、不啟動子行程；有 `systemctl` 的主機行為與 argv、例外處理完全不變。`tests/test_liveguard.py` 新增三個案例（無 systemctl 不得呼叫 `subprocess.run`、無 systemctl 時 RPC 探測照舊、有 systemctl 時兩個 scope 的呼叫不變），並讓既有四個 `snap_daemon` 測試明確宣告「systemctl 存在」，使其不依賴執行主機是否安裝 systemctl（斷言未改）。

子集內的 marker 修正（斷言與測試本體不動）：實跑發現 59 支「標 `memory_only` 卻啟動子行程」的測試與 `test_slice21_wal_s1w_import.py` 整檔（模組層 import 時就執行 `git rev-parse HEAD`，整檔依賴 git 歷史）會讓 gate 判失敗或在容器內因沒有可解析的 `.git` 而失敗，已改標 `process_rpc`：`test_docker_upgrade.py`（21 支，以 python 直譯器執行 YAML 探測）、`test_p7_gate_report.py`（14 支，`git`／`bash p7_gate.sh --dry-run`）、`test_functest_harness.py`（7 支，`serialwrap --version`、`regen_lock.py`）、`test_event_latency_measure.py`（3 支）、`test_check_p4_cases.py`（2 支，`python -m pytest --collect-only`）、`test_functest_oracles.py`（2 支，`regen_lock.py`、`git ls-tree`）、`test_p7_ab_report.py`（2 支）、`test_stage0_wal_av_sim.py`（2 支）、`test_rust_ab_blackbox_1b_identity.py`（4 支）、`tests/contract_blackbox/test_mcu_flash_parity.py`（2 支）。模組層原本帶 `memory_only` 的檔案改為模組層只留平台 marker、逐支標註（資源 marker 不得模組層與函式層混用）；`test_p7_gate_report.py` 同時移除已不需要的 `RESOURCE_AUDIT_WAIVERS`。

另外：`test_state_path_injection.py::test_empty_state_path_does_not_fallback` 改在 `tmp_path` 下的專用目錄當 cwd 執行（產品對空 `state_path` 以 cwd 建暫存檔；原本在唯讀 cwd 會拋 `OSError` 而非預期的 `FileNotFoundError`，可寫 cwd 時則會在 repo 根目錄建立再刪除暫存檔），斷言不降低並加驗 cwd 無殘留。`test_file_transfer.py::test_pull_default_local_path` 改在暫存目錄內執行（原本會把 `config.txt` 寫進 repo 根目錄，唯讀 worktree 會 `OSError`），並加驗檔案內容。`test_changelog_fragments.py` 維持對 policy engine（`policy_check`）的硬匯入：它屬於 p7_gate／s21_gate 凍結必要集合，缺必要依賴必須是收集錯誤，不得轉成 skip；`tests/test_thala_gate.py` 新增回歸測試鎖住這點。因此 gate 的 Python 環境必須安裝與 CI 相同的 policy engine（見 `.github/workflows/tests.yml` 的安裝步驟）。

不動 `sw_core/`、`crates/` 與外部可觀察行為。
