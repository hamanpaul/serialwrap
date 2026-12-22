---
type: feat
scope: stage3
---

交付 Stage 3 T5B 子 PR 5B-3：L2（TestPilot `serialwrap_regression`）與 L3（`python -m realhw`）suite adapter，以及兩個產生端的 Stage 3 輸入與報告欄位。

adapter（`tools/stage3/suites/l2_regression.py`、`l3_realhw.py`，共用 `l23_common.py`）：`run_side` 依凍結 `cases.yaml` 把 regression 案分給 L2、realhw 案分給 L3（順序 bridge → contract-blackbox → regression → realhw，各 runner 只收自己的層）。本側要交給引擎的案例清單集中成單一參數，在執行前檢查之前決定。執行前檢查（任何外部命令之前）：explicit endpoint、凍結模板只讀一次並核對 SHA、模板可解析、`extra_args` 為空；L2 另核對 testbed 模板自帶的 `endpoint` 與 manifest 的 explicit endpoint 逐字相同（adapter 只覆寫 `serialwrap_exe`，plugin 的本側 CLI 由這個鍵帶 `--endpoint`），以及 bench lock、boards、`allow_destructive` 與授權／選案的一致性，L3 另核對 tier（含 `longrun` 拒收，OD-113）、`uart_kind` 必須是 native，並在本行程內載入凍結的 realhw 算出 tier 選案，必須與本側集合精確相等（單一案改用 `--only`）。L3 在 realhw 之前做監管檢查（`supervision-mode` 必須是 on-demand，systemd 兩個 scope 或 Windows 排程工作明確不存在），不成立或無法確認時 notes 以 `HARNESS_FAILURE_RETENTION_UNVERIFIED` 開頭。L2 以 `SW_STAGE3_TESTBED` 傳本側 testbed、只複製新出現且唯一的 `tp-*` 並核對 `report.json` 位元組；L3 的 realhw 報告直接寫到 `report_dir/realhw`，rc 2 為 preflight 拒跑。`regression-run.json`／`realhw-run.json` 在每條路徑都於建立最終結果之前寫出；寫入失敗時保留錯誤 note，原本非 FAIL 的結果改為 INFRA_ERROR、FAIL 保持 FAIL。身分列只取產生端量測（缺值留 None，不從 manifest 回填），daemon implementation 由每筆 live 量測交給共用分類器 `daemon_identity.classify`，全部一致才採用；`verify_run_identity` 的 L2／L3 分支兩側都依本側 manifest 宣告比對 implementation，另檢查 live 量測必須有起訖兩筆且都在安裝內（pid 改變不算違規），L1.5 分支不變。`endpoints.json` 的 L2／L3 持久端點列出 `m.endpoint`。L2 manifest 也要求 explicit endpoint（T3 與 schema）。

產生端：realhw 與 regression plugin 都在選案前驗證 `SW_STAGE3_RUN_CONTEXT`（不合法時 realhw rc 2、plugin `PreflightRefused`，訊息只含型別名）；plugin 設了 `SW_STAGE3_TESTBED` 就只讀該檔，設了 context 卻沒設 testbed 時拒跑；plugin 報告補 `cli_identity`、`started_at_utc`、`daemon_identity`；兩者起訖量測用同一個解析後的 CLI 並補傳宣告的 daemon launcher，`daemon_live` 改為起點、終點各一筆；`realhw.drivers.SwCli` 新增選填 `endpoint`，設定檔有 `endpoint` 鍵時只有本側 CLI 呼叫帶 `--endpoint`（throwaway daemon 不受影響）。未設這些 env 與 `endpoint` 鍵時，選案、判定與 argv 與既往相同。

D1 (a)（擁有者 12-19 裁決）：realhw 設定有 `endpoint` 鍵時，`p1-rst-daemon`、`p1-ho-persist`、`p1-hp-reorder` 的重啟驅動改為新增的 `drivers.EndpointDaemon`，以本側 daemon 的 on-demand `serialwrap --socket <path> daemon restart`（不帶 `--endpoint`、`--force-spawn`）重啟，前後以帶 `--endpoint` 的 `daemon status` 比對 pid，pid 未變或任一步失敗即回非 0；POSIX 上非 Unix endpoint 或起點 pid 取不到時不呼叫重啟。案例程式碼與 reason_code 不改，這是「不得改變判定語意」的例外。已知差異：`p1-rst-daemon` 在「restart 回 0 但 pid 未變」時，原本報 `systemd_restart_ineffective`，改報 `systemd_restart_failed`，兩者都是 FAIL、category 都是 environment。未設 `endpoint` 鍵時照舊使用 `sudo -n systemctl restart serialwrap`。

D7 (a)（擁有者 12-19 裁決）：1.0.0 接受 L2／L3 安全違規「未檢查」。兩個產生端在 `meta.safety` 寫 `{"checked": false, "source": null}`，adapter 據此在 notes 記 `l2 safety not checked (s3:32)`／`l3 safety not checked (s3:32)` 並在身分填 `safety_checked: false`，不因此 INFRA；下游不得把空的 `safety_violations` 當成「已檢查無違規」，來源另案補。

D8 (b)：L3 adapter 對 realhw 子行程設 `SERIALWRAP_CLI_BUNDLE_DIR` 為本側 CLI 的版本根，rm-topo 系列的容器改用本側 bundle 的 CLI；rm-live 的容器端仍使用容器內建的 `serialwrap`（SPEC-GAP，記在 `realhw-run.json`）。

報告結果列的 `verdict` 缺漏、非字串或不在既有集合時，adapter 判 INFRA、不判 PASS；同一份報告另有 FAIL 時仍判 FAIL。

L3 的監管探測與引擎共用同一個 suite 期限：每次探測前重算剩餘時間，用完就停止查詢並判 INFRA。

本 PR 只交付 adapter 與產生端。正式 A/B 執行器（`tools/stage3/ab_runner.py`）的 L2／L3 層別防線仍在，拆除防線、執行 activate／deactivate 與改接 `compare_l2_reports` 屬後續的 T6-2。

真實的 L2／L3 執行在實機進行，替身結果不代表任何實機 PASS；systemd／schtasks 的實際輸出、bench 上 `daemon restart` 的行為等列為實機驗收項（HW-01～HW-06）。
