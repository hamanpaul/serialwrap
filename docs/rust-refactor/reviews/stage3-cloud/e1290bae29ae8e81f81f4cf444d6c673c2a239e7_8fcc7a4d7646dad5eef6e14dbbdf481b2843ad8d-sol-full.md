> 審查者：codex gpt-6-astra（擁有者 2026-11-08 指定；12-11 起 Opus 實作項目固定由 astra 審查）

## A 前輪 finding 核對

無（本次為整包審查）。

## B 新發現

逐點核對結果：

1. **48 列名稱齊全。** 在 `d597fe1b` 暫存複本實跑：`92 failed, 5 passed in 42.51s`。五個綠燈是刻意保留的舊行為對照：context unset、testbed neither、endpoint unset、未設環境變數、重啟驅動 endpoint unset。因此不能宣稱所有參數都紅。
2. **沒有修改原紅燈斷言取得綠燈。** 三個原紅燈檔在 `d597fe1b..HEAD` 為零 diff。替身 endpoint／tier、DUT 測試載入後清空 endpoint，均符合裁決；例外文字守門清單只增加涵蓋範圍。candidate 批次記錄 429 個通過項後逾時；最後一檔另跑通過，不能把原批次記為正常完成。
3. **指定規則核對符合，另有下述期限缺陷。** L3 選案精確比對、監管判讀、不回填身分、允許 pid 改變、throwaway endpoint 隔離、P-8 重啟 argv 與失敗條件皆符合。未設 endpoint 時 `Systemd` argv 與實作不變。
4. **禁止修改清單零 diff。** 引擎與服務操作由替身攔截，未執行真實 testpilot、realhw、systemctl、sudo 或 git fetch。
5. **文件與 changelog 已涵蓋 D1 (a)、reason_code 差異及 D7 (a)。**
6. **candidate 工作樹維持乾淨、HEAD 未變。** 測試串行、使用 nice、保留 conftest；未執行完整 pytest、cargo、Docker、bundle 或實機驗收。

實際測試命令如下；皆在對應 SHA 的 `git archive` 暫存複本執行，移除 PATH 的 `/mnt/*`、取消 `SERIALWRAP_LIVE_GATE`，並停用 bytecode。`R` 為[本次測試紀錄目錄](~/.cache/serialwrap-cargo/review-8fcc7a4-i076g8qv)。

```bash
# d597fe1b
nice -n 10 python3 -m pytest -q -rA --tb=line -p no:cacheprovider \
  --basetemp "$R/red-final-tmp" \
  tests/test_stage3_suites_l23.py tests/test_stage3_l23_producers.py \
  tests/test_stage3_ab_manifest.py::test_l2_manifest_requires_endpoint
# 最後一行：92 failed, 5 passed in 42.51s

# 8fcc7a4d
nice -n 10 python3 -m pytest -q -p no:cacheprovider \
  --basetemp "$R/candidate-tmp" \
  tests/test_stage3_suites_l23.py tests/test_stage3_l23_producers.py \
  tests/test_stage3_ab_manifest.py::test_l2_manifest_requires_endpoint \
  tests/test_stage3_suites_l23_endpoint_record.py \
  tests/test_stage3_dut_state.py tests/test_stage3_no_exception_text.py
# 無 pytest 結尾摘要：外層 450 秒 TimeoutExpired；停止前 429 個通過項。

# 8fcc7a4d，補跑最後一檔
nice -n 10 python3 -m pytest -q -rA --tb=line -p no:cacheprovider \
  --basetemp "$R/no-exception-final-tmp" tests/test_stage3_no_exception_text.py
# 最後一行：161 passed in 201.39s (0:03:21)
```

首次紅燈執行包含 AM 整檔，為控制時間主動中止；其後以以上精確範圍重跑。C-32 另一次單獨執行結果為 `1 failed in 1.44s`。本包修改的測試檔均已實跑；輔助替身由相關測試實際使用。HW-01～HW-06 未驗證。

**STAGE3-8fcc7a4-1 [Medium]** — [tools/stage3/suites/l3_realhw.py:184](tools/stage3/suites/l3_realhw.py:184)

**監管探測重複使用初始剩餘時間，suite 期限耗盡後仍啟動外部查詢。** 第 290 行只計算一次 timeout，`_supervision_checks` 將它重複交給五次探測，期間不重新檢查 deadline。

純替身經正式 `run_side` 重現：suite 預算 **10 秒**，每次成功探測消耗模擬時間 **9 秒**。實際五次探測分別在 **0、9、18、27、36 秒**啟動，timeout 全為 **10 秒**，直到 **45 秒**才回 INFRA。預期第二次最多只獲得剩餘 **1 秒**，期限耗盡後不得再啟動查詢。現有 C-31 沒有模擬監管探測耗時，無法抓到此錯誤。

**確切修法：** 將共用 deadline／clock 傳入監管檢查；每次 `_probe` 前重新計算剩餘時間，timeout 取 `min(30, remaining)`。剩餘時間非正或無效時立即停止並回報 suite timeout。補上上述耗時替身回歸，斷言期限後零新增呼叫。

## 既有碼待辦（不計入結論）

無。

## 對裁決的異議（不計入結論）

無。

結論：需修正