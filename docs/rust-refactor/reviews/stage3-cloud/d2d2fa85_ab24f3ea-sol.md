## A 前輪 finding 核對

無。

## B 新發現

**STAGE3-ab24f3e-1 [High]** [tools/stage3/ab_manifest.py:1768](tools/stage3/ab_manifest.py:1768) — **L3 涵蓋放寬已生效，但略過紀錄未接入正式報告。**

`verify_case_coverage` 只回傳違規清單，新增的 `excluded_longrun_invariants` 沒有產品呼叫者。以既有 L3 硬體替身 rig 實跑，取得：

```text
skipped: ['zero_tx_on_reject']
verdict: PASS
notes: []
```

預期 notes 必須包含 `invariant only referenced by excluded longrun cases: zero_tx_on_reject`。目前會無聲略過，違反 2026-12-23 裁決；實作者的 SPEC-GAP 與文件註記不構成延後授權。

**確切修法：**在 runner 的 `verify_frozen` 通過後取得略過清單並寫入頂層 notes，同步補登三張封閉稽核表；新增 V7 報告測試，並確認 L2 不新增此 note、L1.5 事件序列不變。

驗證結果：

- 整檔執行 `test_stage3_ab_manifest.py`、`test_stage3_ab_runner_hardware.py`，最後一行：`455 passed in 846.44s (0:14:06)`。
- 以記憶體內 pytest hook 加入上述 notes 斷言，最後一行：`1 failed in 1.91s`，確認缺漏可重現；未修改測試檔。
- 契約檢查通過；policy check 為 25 pass、0 fail、2 warn（R-19、R-22）。
- 已逐筆核對三筆 commit；最終 HEAD 為 `ab24f3ea`，工作樹乾淨。

## 既有碼待辦（不計入結論）

無。

## 對裁決的異議（不計入結論）

無。

結論：需修正