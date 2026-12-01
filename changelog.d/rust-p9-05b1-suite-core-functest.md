---
type: feat
scope: stage3
---

交付 Stage 3 T5B 子 PR 5B-1 的 suite adapter 核心與 L1.5 func-test adapter，依凍結案例表分派 runner，逐案執行 func-test 並保存 root 報告；報告 PASS 要求 rc=0，FAIL 僅接受 rc=0 或 1 並保全產品 FAIL。另核對 bridge 收尾、依 scenario logical_reboot 推導的 DUT 世代、daemon 洩漏、docker image ID 與整批案例結束後的容器殘留，並提供 artifact、凍結 context、部署樹及 endpoints.json 的共用核對。

T5B 拆為四個子 PR：5B-1 核心與 L1.5 func-test、5B-2 contract-blackbox、5B-3 L2／L3 非長跑、5B-4 Windows。依 2026-12-01 編排者裁決，本次只實作 bridge runner；未交付的 runner fail closed。endpoints.json 每條退出路徑都寫出，三個持久資源清單只收本側可確認的持久資源，每案端點列在 ephemeral。

T4 的 leaked-daemon 掃描新增依啟動時間排除：`not_before` 與 `/proc/<pid>/stat` 第 22 欄都使用 boot-relative clock ticks；啟動時間無法讀取或解析、或不早於 `not_before` 時維持 unknown；每個被排除程序的 pid、comm 與 starttime 寫入釋放證據；exe 可讀的程序照舊比對。Task 4 已登錄此行為變更，並以早於 run 開始可排除、等於或晚於 run 開始及啟動時間不可讀時維持 unknown 的正反例驗證。

將 func-test 的凍結 run context 由 `SW_STAGE3_RUN_CONTEXT` 傳入，在選案前驗證，並把原始檔 SHA-256 與七欄 context 寫入每個 run 的 manifest.json 及 root func-test-report.json；未設定時維持原有報告與選案行為。另修正 T7B bridge run_index 接受 `0`，仍拒絕前導零，其他 runner 的 envelope 規則不變。

SPEC-GAP：5B-1 對 contract-blackbox、windows-native、rust-l1 一律 fail closed，待各自子 PR 交付；ephemeral 目前不含每案 lock 與 device，因 func-test 未提供可核對來源。

第 1 輪審查修正：L1.5 `extra_args` 僅允許 `--verbose`／`-v`；報告不完整或 runner 異常時仍逐筆核對已完成 iteration 的 FAIL 證據，只有 evidence_dir 精確對應該案例且含 manifest 才保全產品 FAIL。suite timeout 同時計入單調時鐘與子程序 elapsed；run context schema 拒絕結尾換行，producer 測試固定未設 env 的惰性與 PASS／FAIL／SKIP 退出碼。

第 2 輪審查修正：PASS 與 FAIL 共用逐筆結果至 run 證據核對，完整報告要求 run index 與實際目錄一對一；case、bridge、run 與 manifest 的 symlink、錯誤身分或非正規項目均判 INFRA。安全驗證 elapsed 並保全已成立的產品 FAIL；suite deadline 從 `run_side` 入口涵蓋 cases 載入至 endpoints.json 寫出後的最終檢查。

第 3 輪審查修正：先驗證每筆 func-test verdict 為合法字串，再進行證據核對；非法值記 INFRA，不能遮蔽同份 repeat 報告中任一已核對 FAIL。逐筆核對後的一般例外也保留此前已核對的 FAIL；KeyboardInterrupt 與 SystemExit 繼續往外傳遞。
