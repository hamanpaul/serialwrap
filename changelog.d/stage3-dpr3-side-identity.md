---
type: feat
scope: stage3
---

Stage 3 D-PR3「A 側身分」的測試台端（Stage 3 機制設計 r4 §2.③ ID-4、ID-6、ID-7，接縫 S-E、S-G、S-H、S-J）。Stage 3 兩側的 CLI 都是 Rust、label 都是 `rust-*`，所以黑箱測試台改以實測與 adapter 傳入的本側身分辨識 daemon。只有設了對應的 `SW_STAGE3_*` 環境變數才生效；都沒設時行為不變。

- **daemon 身分列（ID-4）**：設了 `SW_STAGE3_DAEMON_ID_LOG` 時，PyDaemon、slice21、slice22 與 P8 `SwEnv` 每次啟動在 `health.ping` 成功後寫一列 `realhw.deployed_content.live_daemon` 的量測，加上 `role`。量測不到或寫不出去時，停掉該 daemon 並讓測試失敗。
- **受測與輔助 daemon（ID-6）**：`start_daemon`／`check_artifact_identity` 新增 `role`，跨行程用 `SW_STAGE3_DAEMON_ROLE`。沒宣告的一律當受測 daemon，不由 prefix 推斷；目前只有 `verify_bundle` 為探測版本而啟動的 daemon 宣告為 `auxiliary`，它不套 A 配對包規則，但仍核對是所選的 artifact。
- **P-11 改成三層**：宣告守門、啟動入口守門留在 harness，行程實測改用共用分類器 `tools/stage3/daemon_identity.py`。既有 6 個向量與未設配對環境變數的 3 個向量結論不變。
- **以 daemon 實作分支（ID-7）**：`bb_harness` 新增 `daemon_is_rust()`，依 `SW_STAGE3_SIDE_ROLE` 與 `SW_STAGE3_DAEMON_IMPLEMENTATION` 判定；處於 Stage 3 卻缺其中之一或值不認得時直接報錯，不退回 CLI label。P7 的 login 不交錯、SC-30 子情境、re2 探測與 login 延遲雜訊四處改用它；`rust_only` 依 side role，`rust_daemon_only`、`needs_py_daemon` 依 daemon 實作。確實以 CLI exit code 分支的三案登記在 `tests/contract_blackbox/stage3_label_branches.yaml`。
- **建置紀錄（S-G）**：設了 `SW_STAGE3_SOURCE_BUILD_LOG` 時，`update_bundles`（元件 `cli`）與 `cross_stage_bundles`（元件 `daemon`）對每個 dev bundle 寫一列 manifest 路徑、SHA 與 `git_revision`。

已知差異（ID-2a）：daemon 的 argv 若以相對路徑帶 `.py` 腳本，P-11 原本以檢查者的工作目錄解析後比對，現在一律判為 cmdline 不符（fail-closed）。配對包的 launcher 以絕對路徑啟動 runtime，不受影響。另外，配對 manifest 的 `entry` 為空串列時由接受改為拒收。
