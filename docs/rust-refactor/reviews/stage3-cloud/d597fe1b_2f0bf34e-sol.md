> 審查者：codex gpt-6-astra（擁有者 2026-11-08 指定；12-11 起 Opus 實作項目固定由 astra 審查）

## A 前輪 finding 核對

無。前輪為 NO FINDINGS，沒有累計未修項目。

## B 新發現

1. **STAGE3-2f0bf34-1 [High]** [tools/stage3/suites/l2_regression.py:141](tools/stage3/suites/l2_regression.py:141) — **L2 的 manifest endpoint 沒有接到實際受測端點，也沒有一致性檢查。**

   具體情境：`m.endpoint="/run/intended.sock"`，合法 testbed 模板未帶 endpoint，或帶 `endpoint="/run/wrong.sock"`。`_testbed_checks()` 兩者都接受；寫出的 testbed 只替換 `serialwrap_exe`。plugin 的 `_side_cli()` 則只讀 testbed endpoint。

   純記憶體替身實測得到：

   - 缺 endpoint：`accepted=True`，實際 argv 為 `[/candidate/bin/serialwrap, daemon, status]`。
   - 錯 endpoint：`accepted=True`，實際 argv 帶 `--endpoint /run/wrong.sock`。

   預期應使用 manifest 指定端點，或在啟動引擎前拒收；目前可能連不到受測 daemon，或對另一個 daemon 執行案例。事後身分檢查不能撤銷已送出的命令。

   **確切修法：**保留「模板只覆寫 CLI」要求，在 L2 preflight 強制模板 endpoint 非空且等於 `m.endpoint`，不符即 INFRA、不得啟動 TestPilot；同步補齊模板及缺值／錯值／相符三組回歸測試，核對產生端實際 argv。

2. **STAGE3-2f0bf34-2 [Medium]** [tools/stage3/suites/l3_realhw.py:346](tools/stage3/suites/l3_realhw.py:346) — **L3 執行紀錄寫入失敗仍回 PASS，錯誤 note 也會遺失。**

   具體情境：realhw 報告通過，但最後寫入 `realhw-run.json` 因磁碟已滿或權限問題拋出 `OSError`。`return finish(status, rc)` 在進入 `finally` 前已建立結果，並把 notes 複製為 tuple；`finally` 新增的錯誤不會進入回傳值。

   純記憶體替身將該次寫入設為 `OSError`，實際回傳 **`status="PASS", notes=()`**。執行紀錄缺失卻沒有失敗或診斷，與 L2 對相同寫入失敗的處理不一致。

   **確切修法：**在紀錄寫入完成後才建立最終 `SuiteRun`；寫入失敗時保留錯誤 note，將非 FAIL 結果改為 INFRA_ERROR，既有 FAIL 保持 FAIL。補上寫入失敗的定向測試。

已逐一審查四個 commit，無 merge commit；三個紅燈測試檔在指定範圍內零 diff。核對既有 `acc1.log`，記載候選完整 SHA、乾淨工作樹及 `408 passed`。本輪僅執行上述無檔案寫入、無外部程序的替身驗證；未跑 pytest，因 conftest 會探測 production daemon。未修改任何檔案。

## 既有碼待辦（不計入結論）

無。

## 對裁決的異議（不計入結論）

無。

結論：需修正