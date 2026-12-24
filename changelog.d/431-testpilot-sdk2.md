---
type: feat
scope: reliability
---

將 `serialwrap_reliability` TestPilot plugin 遷移至 `testpilot-core` 1.0（SDK 2.0，issue 431，v0.5.3 裁決 N2～N5）。

- 升級 `api_version` 與 `PLUGIN_API_VERSION` 至 `"2.0"`，相依改為 `testpilot-core>=1.0,<2.0`、`requires-python = ">=3.11"`。
- 失敗分類改用 `testpilot.api.fail()`，空 category（含未捕捉例外）明確指定 `Inconclusive`；`execute_step()` 明確標示 `outcome="completed"`，確保實機案例刻意製造的逾時不轉成 `OutcomeUnknown`（N4）。
- 移除 SDK 2.0 已廢止的 `report_formats()`、`capture_dut_firmware_version()`、報告 `meta.fw_ver`，以及 `testbed.yaml.example` 的 `run_backend`／`transport`。
- 於 `prepare_run()` 事先排除缺能力案例（「環境不支援：<能力>」）與預設未解鎖破壞性案例（「未執行：破壞性未解鎖」），執行中 SKIP 維持非 0 結束碼（N2）；結束碼反映實際執行案例、全部被排除時回非 0（N5）；報告與 runner 強制檢查五類加總等於案例總數（N3）。
- 同時修正 `5b177e9-2`（reliability 支援 `SW_RELIABILITY_TESTBED`，缺 `serialwrap_reliability` 區段時於碰觸 daemon 前拒跑）與 `5b177e9-3`（同時缺 `second_board` 與其他能力時，理由與 `reason_code` 取同一能力）。
