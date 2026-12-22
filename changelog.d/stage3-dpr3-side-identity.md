---
type: feat
scope: stage3
---

Stage 3 D-PR3「A 側身分」（Stage 3 機制設計 r4 §2.① DP-10、DP-12 與 §2.③ ID-2、ID-3、ID-4、ID-6、ID-7，接縫 S-E、S-G、S-H、S-I、S-J）。Stage 3 兩側的 CLI 都是 Rust、label 都是 `rust-*`，光看 label 分不出 A 側跑的是不是 Python daemon，所以改以每次啟動的實測身分逐筆核對兩側。

測試台端（只有設了對應的 `SW_STAGE3_*` 環境變數才生效；都沒設時行為不變）：

- **daemon 身分列（ID-4）**：設了 `SW_STAGE3_DAEMON_ID_LOG` 時，PyDaemon、slice21、slice22 與 P8 `SwEnv` 每次啟動在 `health.ping` 成功後寫一列 `realhw.deployed_content.live_daemon` 的量測，加上 `role`。量測不到或寫不出去時，停掉該 daemon 並讓測試失敗。
- **受測與輔助 daemon（ID-6）**：`start_daemon`／`check_artifact_identity` 新增 `role`，跨行程用 `SW_STAGE3_DAEMON_ROLE`。沒宣告的一律當受測 daemon，不由 prefix 推斷；目前只有 `verify_bundle` 為探測版本而啟動的 daemon 宣告為 `auxiliary`，它不套 A 配對包規則，但仍核對是所選的 artifact。
- **P-11 改成三層**：宣告守門、啟動入口守門留在 harness，行程實測改用共用分類器 `tools/stage3/daemon_identity.py`。既有 6 個向量與未設配對環境變數的 3 個向量結論不變。
- **以 daemon 實作分支（ID-7）**：`bb_harness` 新增 `daemon_is_rust()`，依 `SW_STAGE3_SIDE_ROLE` 與 `SW_STAGE3_DAEMON_IMPLEMENTATION` 判定；處於 Stage 3 卻缺其中之一或值不認得時直接報錯，不退回 CLI label。P7 的 login 不交錯、SC-30 子情境、re2 探測與 login 延遲雜訊四處改用它；`rust_only` 依 side role，`rust_daemon_only`、`needs_py_daemon` 依 daemon 實作。確實以 CLI exit code 分支的三案登記在 `tests/contract_blackbox/stage3_label_branches.yaml`。
- **建置紀錄（S-G）**：設了 `SW_STAGE3_SOURCE_BUILD_LOG` 時，`update_bundles`（元件 `cli`）與 `cross_stage_bundles`（元件 `daemon`）對每個 dev bundle 寫一列 manifest 路徑、SHA 與 `git_revision`。

比較與判定端：

- **兩側都核對實測身分（ID-3、ID-4）**：L1.5 不再「只在預期 Rust 時才比」。contract-blackbox 讀每案的 `source/daemon-identity.ndjson`，bridge 讀 `deployed_content.daemon_live`；每一筆受測 daemon 都要經共用分類器判為本側 manifest 宣告的實作，否則記 `daemon implementation mismatch: <case>`。已執行的 blackbox 案沒有受測 daemon 的身分列時記 `daemon identity missing: <case>`，bridge 沒有量測時記 `deployed daemon unmeasured: <case>`（L2／L3 沒有逐案列，字串不帶案例）。runner 自報的標籤不再用來判定 daemon 是哪一種實作（同側各 run 的標籤仍須一致）；`auxiliary` 列不判定。
- **受測物是來源 commit 建置的案（DP-12）**：處置登記 `daemon: source_commit_build` 的案改核對 daemon 位於本次建置目錄內。adapter 把建置紀錄收成 `source/source-build.json`；同一元件可有多筆，每一筆的 `git_revision` 都要等於 B 的 revision，`manifest_path` 重複時拒收。
- **NA 側不得有執行證據（DP-10）**：不執行的一側出現 daemon 身分列時，記 `disposition violated: <side> <case> executed`。
- **執行地點的環境佐證（S-I）**：非預設地點的 L1.5 段必須由 `SW_STAGE3_EXECUTION_EVIDENCE` 提供佐證檔（`stage3-execution-evidence.v1`：地點、映像 ID 或 VM ID、旗標摘要）。缺漏或與 manifest 宣告不符時整側 INFRA，不啟動任何子行程。EL-4（本機靜默窗）沒有映像或 VM，佐證改為 `cpu_count` 與 `loadavg_1m_start`，起始 1 分鐘負載不得高於 CPU 數；出現映像、VM 或旗標欄位時拒收。
- **單案身分缺漏不影響其他案**：某一案缺身分列、缺量測或實作不符時，只有該案的 FAIL 與安全違規列入 `unverified_failures`；同側其他已核實的 FAIL 照常登記（B 側為產品 FAIL，A 側為 baseline）。CLI／daemon SHA、release、context、部署樹等整側級違規，認不得的違規，以及核對沒完成時，仍是整側全部未核實。不論哪一種，該側都不算通過核對，仍記 INFRA 並停止後續側別；中斷後的補登用同一個判斷。
- **L2／L3 本側沒有案要執行時不要求身分列**：依凍結的處置表判斷，不是依「身分列是空的」。
- **`s24-upd-guards` 由 NA_A 改為 VERDICT_ONLY（OD-124）**：前提 ID-6 已交付，A 側開始執行這一案。處置表 `approved_revision` 前進為 3，分布為 FULL 216、NA_BOTH 34、NA_A 18、VERDICT_ONLY 10、EXTERNAL 2。

已知限制：

- `s24-upd-rollback-cross-stage` 的 A 側仍不執行（NA_A）：該案兩側受測的都是測試自建的 Rust daemon。
- 「依 label 分支須登記」的靜態守門只掃同一模組，跨模組 helper 不在範圍內。
- Windows 的行程身分（ID-5）屬 5B-4。
- daemon 啟動即崩潰的案留不下身分列，它自己的 FAIL 列為未核實；若同側沒有其他已核實的 FAIL，該輪判 INFRA（不會是 PASS）。

已知差異（ID-2a）：daemon 的 argv 若以相對路徑帶 `.py` 腳本，P-11 原本以檢查者的工作目錄解析後比對，現在一律判為 cmdline 不符（fail-closed）。配對包的 launcher 以絕對路徑啟動 runtime，不受影響。另外，配對 manifest 的 `entry` 為空串列時由接受改為拒收。
