---
type: fix
scope: ci
---

修正 Thala worktree-exec gate `pytest-memory` 在 Thala 容器部署下必紅的問題，`revision` 由 1 升為 2：容器內 gate job 的 `TMPDIR` 形如 `/claim/candidate-test/j-<16 位 hex>@<n>/tmp`（46 bytes），舊版 `make_basetemp()` 在它底下建 basetemp（約 69 bytes），pytest 的 `tmp_path` 約 101 bytes，使 `tests/test_stage0_handoff_stop.py::test_pytest_tmp_path_stays_short_for_unix_socket_children`（`tmp_path` 須小於 64 bytes，Unix socket 的 `sun_path` 上限）判失敗。

`.thala/gates/pytest_memory/serialwrap_thala_gate.py` 的 `make_basetemp()` 改為：優先建在模組層具名常數 `SHORT_TEMP_ROOTS`（`("/tmp",)`；需為目錄、非 symlink、可寫可進入）之下，都不可用才退回 `tempfile.gettempdir()`；目錄前綴縮短為 `swg-`（約 17 bytes）；新增具名常數 `BASETEMP_MAX_BYTES`（24），僅在 POSIX 檢查，超過時先刪除已建目錄再以 `GateError` 失敗並寫明實際長度與上限（Windows 不檢查）；位於 worktree 內仍先刪除再失敗。`.thala/gates/pytest-memory.json` 只有 `revision` 改變。

測試：`tests/test_thala_gate.py` 的 revision 斷言改為 2，並新增以注入點驅動的可攜案例；新增 `tests/test_thala_gate_basetemp.py`（`posix_only`），以真實 `/tmp` 與 Thala 形狀的長 `TMPDIR` 驗證 basetemp 短、不在長路徑下、模擬 `tmp_path` 小於 64 bytes，並含「清空 `SHORT_TEMP_ROOTS` 時抓得到」的反例自測。既有「basetemp 位於 worktree 內即拒絕並清除」測試只改前置設定，斷言不變。`tests/test_stage0_handoff_stop.py` 不修改。說明見 `docs/thala-gate.md`。

不動 `sw_core/`、`crates/` 與外部可觀察行為。
