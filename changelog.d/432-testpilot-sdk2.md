---
type: feat
scope: regression
---

將 `serialwrap_regression` TestPilot plugin 遷移至 `testpilot-core` 1.0（SDK 2.0，issue 432，v0.5.3 裁決 N1～N3、N5）。

- 升級 `api_version` 至 `"2.0"`，相依改為 `testpilot-core>=1.0,<2.0`、`requires-python = ">=3.11"`。
- 失敗分類改用 `testpilot.api.fail()`，`execute_step()` 明確標示 `outcome="completed"`；移除 SDK 2.0 已廢止的 `report_formats()`、`capture_dut_firmware_version()` 與報告 `meta.fw_ver`。
- 實作 N1：預設全套執行於 `prepare_run()` 排除未解鎖破壞性案例並逐支列於「未執行：破壞性未解鎖」；以 `--case` 顯式點名未解鎖破壞性案例時拋出例外並放開 benchlock，絕不顯示通過。
- 實作 N2／N3／N5：事先可判定缺能力案例於 `prepare_run()` 排除（「環境不支援：<能力>」），執行中 SKIP 維持非 0 結束碼；結束碼反映實際執行案例、全部被排除時回非 0；runner 與 reporter 強制核對五類加總等於案例總數並同步處理 teardown 中斷狀態。
- 更新 `docs/regression-plugin.md` 的 1.0.0 升級與 `uv pip install` 安裝步驟、openspec 規格及單測基準。
