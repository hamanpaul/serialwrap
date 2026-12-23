# P9：Stage 3 前置（A/B 執行器、Canary 帳本、回滾演練、退役切換）實作計畫

> **OD-113／OD-114 改版（2026-11-24；M0b，經 13 輪獨立審查收斂）**：1.0.0 不跑長跑；Canary 保留為選配／參考，預設不擋發布。必要路徑改為 15 個 Task 的逐項移植、完整分母驗收、實機回滾與同位元組 RC→promote。條件式基準工期為 **51～84 工作天**，其中 RC 前 33～55 天可與 0.5.1 並行；前置及 0.5.1 都完成後需 **18～29 工作天**。Windows 原生 COM 出口逐案驗證實際傳輸來源；已核實 FAIL 須以獨立 PR 先合併進受保護 main，才可處理同 artifact 的其他證據 PR、核准／promote，信任邊界見 §0.4。彩排與正式執行原始資料皆只在非公開位置保存，必要證據符合 A8 的可公開替代驗證仍待 BO-P9-19 裁決，未解不得宣稱完成。Canary 工具另估 **4～7 天**，建議正式發布後續作。必要遺留補驗、裁決後替代驗證、監管修補及無上限等待另列於 §0.3，以上不是無條件交期。文中「R<輪>-<序>」（如 R7-01）為 M0b 獨立審查意見編號，逐項對照列於本改版 PR 說明。

## OD-113 改版說明與移植規則

1. 裁決優先序：本次依擁有者 OD-113（A1～A8 與 Canary）及 OD-114；草稿 r2 與既有 P9 衝突處由本改版取代。OD-113 取消的是 1.0.0 長跑及 Canary 預設必需性，沒有授權縮減其餘必要案例、忽略安全／產品 FAIL 或追認舊證據。
2. 移植來源是 `origin/feature/rust-refactor-p9a:tools/stage3/`（固定 tip `2f19aba7`）；基礎檔及未提交成果已保全於 `origin/feature/rust-refactor-p9a-wip:tools/stage3/`（`df171a74`，**未審查快照**）。以目前 main（本次核對 `59d8c7f1`）、p9a 已提交版本及 wip 三方逐 Task 比對；不整支 rebase、不重寫、不把快照視為已驗收。每個 Task 列消費端介面差異，依現行 main 修消費端。
3. 每個 Task 一個 PR，分支為 `feature/stage3-t<N>-<slug>`；N 沿用 `1`～`17`、`5b`、`7b`、`14b`，**slug 不得有點**。先提交該 Task 的紅燈測試 commit（含實際失敗清單與原因），再移植／修正實作，完成 terra 一至兩輪獨立審查、CI、合併；高風險變更不得只因舊分支曾綠燈而略過。此規則取代舊稿「紅燈不 commit」與跨 Task 大批提交方式。
   每個新增 `s3_release_contract` selector 範圍內測試的 Task，必須在**同一個紅燈測試 commit** 附兩平台原生收集結果及 `l1_required.lock.json` 的 add-only 登記；T1 初次建集合也相同。Linux 由編排者、Windows 原生由 a250113 收集，gb10 協調回收；未回收不得先提交該紅燈 commit 或進入實作。可預排原生批次，但不能先實作、到週批次或 target 前才補鎖；最後重收只作核對，不取代逐 Task 登記（R4-04）。
4. 工具線由 gb10 的 Claude session 承接，與 0.5.1 並行（OD-114）；gb10 一次只跑一個重工作。cargo／heavy-slot、Windows 原生收集及實機執行由編排者或 a250113 接手。OD-113 A6 的保底為：ci-thin、i304 完成後，線 C 固定給 Stage 3，約每週 25% agent 額度；後來新增的 0.5.1 包不插隊。25% 是額度份額，不等於只在每週一天開工，也不保證任何未量測的 PR 吞吐。
5. target 採 `1.0.0-rc.N` **退役形狀** bundle；A/B 在該候選上執行，A 側另組同 CLI SHA 配對包，正式 1.0.0 promote 同一份 archive 位元組。發布機制沿用 RC→promote 為**編排者推定，擁有者可改**；本計畫將其完整驗收排入 T16／T17 與 M4R，不以推定冒充另筆擁有者裁決。
6. 本 M0b 只修改 plan 10，不改程式、鎖檔或其他計畫。`stage_exits.json` 的新定義列於 T1；現行 `realhw/acceptance/od09_freeze.py:57-58` 與 `tests/test_od09_freeze.py` 的 S3 舊長跑清單，交 **M1 T15** 先提交移除兩個 S3 ID／保留歷史與拒收未知 ID 的紅燈測試，再改程式。plan 03 §約 :3060 的長跑出口引用已被 OD-113 取代。程式尚未隨本文件改好，不能據此宣稱 Stage 3 gate 已可用。
7. A8 的公開必要引用集合放在 `docs/rust-refactor/evidence/`，hosted 乾淨 checkout 後須可獨立驗證；依 §0.4 公開證據契約，除指定 revision 已公開靜態規格／分母種子的窄範圍例外外，只收雜湊、manifest 與去識別摘要，執行原始資料留在擁有者可控的非公開位置。公開執行衍生內容不得帶本機絕對路徑、帳號、帳密或其他機敏內容；替代驗證未成立者依 BO-P9-19 阻擋，不以只有 hash 冒充 A8 已完成。其他分支來源一律寫為 `origin/<branch>:<path>`。下文程式片段是未來 Task 的測試／介面要求，本輪未執行。

**目標：** 交付 Stage 3 必要的 L1.5／L2／L3 執行與完整性判定、回滾演練、Python daemon 退役發布、證據索引及 OD-09 歷史核對；Canary 帳本工具保留為獨立選配工作包。工具完成不等於出口通過，真實證據由編排者與 a250113 產出，未執行不得標 PASS。

**架構：** 新增 stdlib 為主的測試工具套件 `tools/stage3/`（以 `python3 -m tools.stage3 <子命令>` 執行），比照 `realhw/`：不 import `sw_core`、不連結任何 Rust crate，只經部署 artifact 的 CLI subprocess＋JSON、WAL 檔與 OS 程序資訊觀測；既有 `func-test`、TestPilot `serialwrap_regression`、`realhw` 引擎保留為實際執行者，`tools/stage3` 只做外層編排、判定 envelope 與帳本（規格 §3.2、§11.4「不建立另一個排程、重試或報告引擎」）。退役切換跨 `packaging/`、`scripts/rust/mkbundle.sh`、`contracts/release_manifest.schema.json`、`crates/sw-proto`、`crates/sw-cli`、`crates/sw-daemon` 與 `.github/workflows/release.yml`。

**技術：** Python 3.10+（`tools/stage3` 的 Canary collector／harvest／policy／ledger 限 stdlib，以便在 Windows 測試工作站以 zipapp 執行；A/B、OD-09、evidence 工具允許 PyYAML）、pytest、jsonschema（只在測試側）、Rust 1.96（edition 2021；僅 Task 16）、bash（`mkbundle.sh`）、GitHub Actions YAML。

**規格依據：** `docs/rust-refactor/serialwrap-rust-spec-final.md` §0.3、§9.5、§11.4、§11.5、§11.6、§12.1、§12.2「Stage 3」、§14.2、§14.3、§15.2、§15.9、§15.11、§15.12；`docs/rust-refactor/owner-decisions-2026-10-15.md` OD-08、OD-09、OD-10、OD-12、OD-13；`docs/rust-refactor/plans/00-master-plan.md` §2、§3；`docs/rust-refactor/plans/rust-architecture.md` §9.2、§9.3、§10；`docs/rust-refactor/plans/spec-reconciliation.md` SC-23、SC-25、DF-03、DF-05、TST-D-1、TST-D-2、TST-D-10、TST-D-12；盤點 `inventory/08-tests-assets.md` §0、§3、§4、§7，`inventory/07-platform-mgmt.md` §5、§6、§10，`inventory/04-wal-state.md` §1.3～§1.9，`inventory/10-gaps.md` G-04、G-05。

---

## 全域限制

- repo 政策：不得 commit 到 `main`；每個 code PR 附 `changelog.d/` direct-child fragment；commit 用 Conventional Commits 繁中 subject，含 `Co-authored-by: Copilot <223556219+Copilot@users.noreply.github.com>` trailer；後續 code Task 完成前跑 `python3 -m pytest -q tests/`、`python3 -m tools.contracts check` 與 `python3 -m policy_check --repo .`；本 docs-only M0b 僅做文件、靜態契約及政策核對，不跑 cargo／pytest／daemon，不以靜態結果宣稱後續實作 gate 完成。
- 黑箱邊界：`tools/stage3/**` 與 `tests/test_stage3_*.py` 不得 import `sw_core`，不得連結 `sw-core`／`sw-pal`，不得用產品內部邏輯計算預期結果（規格 §11.3、§15.4.2）。允許讀 `contracts/` 的語言無關資料。
- CLI JSON 輸出：`json.dumps(..., ensure_ascii=False, separators=(",", ":"))`；持久化檔（帳本、證據索引、報告）一律 `sort_keys=True`。
- `--retries` 只對 11 個唯讀方法重試；`session.interactive_status` 絕不重試。Canary collector 與演練觀測**不得**呼叫 `session interactive-status`（會 touch Lease，規格 §10.2、§15.11.3）。
- OD-113 A3：**1.0.0 不跑長跑**，不建立 S3 長跑出口、不安排長跑彩排，不用 Stage 2 長跑抵充其他必要案例。`longrun_acceptance.yaml` 及 OD-109（2026-11-21.1）既有凍結、候選歷史與 Stage 0～2.4 義務保留；本階段只核對既有凍結，不重新 freeze。日後僅在重大架構改變或穩定性疑慮時，由擁有者另決是否長跑。安全不變量仍為零且不可豁免。
- 既有引擎 FAIL 判準保留為 `engine_result`，發版判定以 `release_gate_result` 表達；不得改寫原始結果（OD-09）。
- Canary（OD-113）：**選配／參考，預設不擋 1.0.0**。T8～T12 的配額工具仍保留 OD-10 的每平台 14 活躍日／5,000 submits／50 循環、真實使用、類型上限與去重；不因選配而把不足改判 PASS。只有重大架構改變或穩定性疑慮時，擁有者可明定其具決定性，須記 decision_ref、適用候選與要求並在正式 target 前凍結；若 target 後改要求則重設 target、全部重跑。
- Canary 工具排序：必要 T1～T7B、T13～T17 與正式發布優先；T8～T12 建議排在 M6 後（M3 選配線），不佔 1.0.0 關鍵路徑。若提前做，須在 target 的 tool_revision 凍結前完成；不能在凍結後把新工具混進同一候選的正式證據。
- docker 優先驗證（OD-15 (3)～(5)、(7)）：每個 release candidate 在 L2／L3 A/B 前先以 P2 Task 17 的 docker 兩容器拓樸（`serialwrap` ⇄ bridge ⇄ `dut-sim`，假 COM 為 PTY pair）跑 L1.5；該類報告帶 `evidence_layer: "L1.5-docker"`，Windows `windows-task` >72h 監管報告（P2 Task 18 throwaway 排程工作）帶 `evidence_layer: "host-throwaway"`。兩者都**不得**計為真板 L2、實機 L3、OD-10 bench 長跑或實機回滾演練證據（§11.1、§15.3），Task 14B ingest 一律拒收（`test_docker_and_throwaway_reports_rejected_for_real_board_items`）。
- 結果模型（OD-113 A5）：不新增 VOID；擾動輪照實登錄。同一 artifact 一旦有 FAIL，就重建 rc.N+1、以不可重用的共同 `candidate_round_id` 重設兩平台 target、全部必要集合重跑，不挑最好一輪，不把外擾當成抵銷產品／安全 FAIL 的理由。任一平台 bundle／archive 位元組未變，仍須在新輪次重跑，不沿用舊 entry 或重匯舊報告（T14／T14B）；OD-09 既有凍結與各自歷史 target 的合法義務例外另定。已能歸屬受測 artifact 的產品／安全 FAIL 優先於同輪其他案例缺失、SKIP、runner INFRA；L1 judge 因 selector／其他 junit 計數不符而 INVALID 時，也須按 T14B 獨立核實失敗來源並保全正式 FAIL，不能把該輪降為僅拒收／INFRA／不足。
- 退役範圍只限產品執行期 Python daemon；Python 測試、bridge、DUT 模擬器、TestPilot 與 `realhw` 引擎保留（§12.2 Stage 3 末段）。
- 版號（OD-33／OD-113 A2）：Stage 1＝0.4.0、Stage 2＝0.5.0；Stage 3 以 `1.0.0-rc.N` 退役形狀候選受測，正式 1.0.0 只 promote 原 archive。VERSION／Cargo／golden、bundle 內嵌版號及 `effective_bundle_version` 在建 rc.1 前一次升為 **1.0.0**，只有候選 tag 用 `v1.0.0-rc.N`；在 M4 對齊發布命名／manifest 規則；不得驗完再改 bundle 內版號。回滾及選配 Canary 皆按實際候選身分登記，不從 0.5.x 累計。
- 測試工具原因碼一律 `HARNESS_*`，屬測試工具契約，不得混入 `contracts/error_codes.yaml`（§11.4）。
- 證據不足、擷取失敗、`unknown`、未執行均不得轉為 PASS（§11.3、§11.4）。
- L1 出口（`layer=="L1"`）一律以事先凍結的每平台必要 nodeid 清單（P2 `l1_required.lock.json`）為分母，並把**同一 set／平台的凍結 selector** 傳給 P2 `l1_judge.judge`：缺案、重複、必要案例任何 SKIP／xfail／deselected／未執行、runner exit code 非 0 或未完成，都不得 PASS；argv 不符 selector 即 INVALID，僅輸出路徑差異沿用 P2 正規化。INVALID 的完整性診斷原樣保留；若另有可獨立驗證的產品 FAIL，T14B 登錄 FAIL 而非拒收；無可信失敗來源時才拒收。selector 缺失／格式不合法亦不得 PASS，不得默認 None 略過檢查或抹去已成立 FAIL。不得以「測試數 >0、無 failure」或「passed ≥ N」判定（R5-F3、R2-01、R3-02）。
- `stage3_evidence_index.schema.json` 的一般 entry 新增 `l1_set_sha256`（`64hex|null`；`producer=="ingest:junit"` 時必填非 null，其他必為 null，R5-F3）；restricted FAIL 的最小分支依 T14。

## 審查重點

1. **A→B 釋放判定**：任何 `unknown` 或逾時一律不是 released；A 未確認釋放前絕不啟動 B，且 B 使用全新實例目錄；每側執行後以 suite 自身證據核對「實際受測 artifact＝該側 manifest」（`HARNESS_ARTIFACT_MISMATCH`），不得兩側都跑到預設 Python 基線（§15.9.1 第 3 步、§11.4）。
2. **凍結時序**：核對 OD-109 既有凍結早於原候選歷史；不為 1.0.0 新增長跑登記。L1 新 nodeid 與兩平台 add-only 鎖更新隨各 Task 同一紅燈 commit 提交；逐出口案例 ID 鎖在 T1 紅燈 commit 固定初始基準，後續只增。工具、兩種案例鎖、L1 集合、發布介面及所有身分欄位須在最後 target 前定案，最後重收不能取代較早登記。選配 Canary 啟用時，其 policy 仍須先於第一筆計數凍結。
3. **Canary 計數保守**：只計 `^[0-9a-f]{32}$` 的 arbiter `cmd_id`（排除 `ft-*` 檔案傳輸分塊）、`cmd_id` 去重、跨 rotate／reset 不重算、結果不明不計、artifact 歸屬須經 CLI 與 daemon 執行檔 hash 雙重核實，並以 collector 每次快照對**實際部署目錄**重算的 `bundle_tree_sha256`／`runtime_tree_sha256` 歸屬受測內容（R4-F1：同 manifest、同 binary 但多旁載檔的安裝屬不同內容），模糊即不計；不同 artifact、不同內容指紋或不同平台的執行量不自動合併；循環類型有單一類型上限，不得全由 Recovery 湊滿。
4. **事故不可消失**：選配 Canary 仍保留 PID 變動、collector 缺口、WAL 擷取異常及安全訊號；未結案觀察會使 Canary 自身 gate 不足，但預設不因參考項不足阻擋發布。事故來源核實獨立於配額篩選：policy 未凍結／變更、無 policy_ref、凍結前或不計配額的紀錄均須檢查。已成立的產品／安全 FAIL 照 A5，T14B 只匯入平台 Canary 報告也必須保全，不得以選配、policy 診斷、事故結案或較新 PASS 抹除；無可信來源的訊號不得製造正式 FAIL（R6-01）。
5. **證據不可由人工宣稱**：PASS 只能由 `evidence ingest` 從產生工具的報告推導；原始報告在非公開根核實，公開只複製符合 §0.4 的 manifest／去識別摘要／hash，逐檔校驗；`evidence_root` 必填；target 以 (stage, platform) 分別指定，並同時凍結 `tool_revision`、`case_list_sha256`、Stage 3 逐出口分母鎖 `required_cases_sha256`、`runtime_digest`；target 另存 archive／目錄 SHA（T14／T16），每筆 entry 綁目錄 SHA 並保存實際受測內容指紋（`bundle_tree_sha256`／`runtime_tree_sha256`），與 target 不符即過期，同一 manifest 不得換內容重設 target，跨 Stage `reuse_of` 必須 `runtime_tree_sha256` 相等（R3-F2）；在 target bundle 目錄以外執行的證據（A/B、Canary 工作站安裝、回滾演練安裝）其指紋一律由產生端對實際部署內容量測並寫入報告，ingest 缺值即拒收、**不得以 target 值回填**（R4-F1）；同一規則適用於**所有執行受測 artifact 的報告**——junit（含 `S3-L1-RELEASE-CONTRACT-*`）、func-test、TestPilot／realhw（含 `S3-L3-P0P1-REMOTE-*`）、`release-gate.json`（含供 `reuse_of` 的 2.4 長跑）與手動程序紀錄——其產生端以 P2 Task 10 `realhw.deployed_content.measure` 在執行前後量測實際使用的那份安裝並寫入報告；target 記有 bundle tree 時缺值、前後不一或與 target 不符一律拒收，報告開始時刻不能代替量測（R5-F4）。只有不執行 serialwrap artifact 的 `od09-freeze`／`bridge-selftest` 例外。
6. **退役切換不可提前生效、也不可重建受測物**：Stage 3 bundle 以靜態 `retirement` 標記（無核准欄位）建置與受測；核准只寫在 `packaging/python_daemon_retirement.json`；發佈時 `retirement verify --mode release --bundle-manifest` 要求所建 manifest 的 sha256 等於該平台 Stage 3 target，**並重算實際 bundle 的每個 component（`verify_bundle`）與整個 bundle 檔案樹 digest（`bundle_tree_sha256`，於設定 Stage 3 target 時凍結）**——manifest 未動而 CLI／daemon／資產被替換、刪除或新增檔案一律拒絕；打包後再以 `retirement verify-archive` 解開最終 archive 重算同一組 digest，只上傳通過驗證的那份位元組（R2-F7）；回滾演練以真實串口釋放／重新取得（舊程序退出、新程序 READY 時間晚於演練開始、裝置綁定不變、smoke 命令）以及「啟動新版失敗自動回到完整 Previous」判定，而非版本字串或跨重啟的 `bridge_generation`。

---

## 0. Consumes：前置 Phase 交付物（本計畫以此為介面；Task 1 的 `test_stage3_consumes.py` 守住）

| 來源 Phase | 交付物 | 本計畫使用方式 |
|---|---|---|
| P0 | `contracts/error_codes.yaml`；`contracts/behavior_changes.yaml`（BC／SC／DF，每項 `scope` ∈ P0 `CHANGE_SCOPES`（`both`、`rust_only`、`python_when_manifest_present`——SC-25 經 P1 T18 改為後者）、`applies_to.{python,rust}`、`case_ids`、`ab_participation`（P0 01 T1 必填，`scope == "both"` ⇔ `diff`）） | 原因碼不撞名檢查；A/B 差異歸屬：本計畫直接讀 P0 的 `ab_participation`（並核對與 `scope` 一致）——`diff`（必須在 A/B 差分中出現且已登記）、`rust_only`→`absolute_only`（只驗 B 側絕對契約，arch §0 第 2 點；A/B 差分不再整案吸收，只有 BC 選填 `ab_fields` 登記的欄位被遮罩，N1b-1b） |
| P0／P2／P3 | `contracts/release_manifest.schema.json`、`release-manifest.json`（arch §10.1 欄位：`bundle_version`、`stage`、`target`、`git_revision`、`contract_revision`、`components.{cli,daemon,python_cli_delegate,assets,supervisor}`、`pairing`；Rust daemon 形狀為 `components.daemon{implementation:"rust",version,git_revision,launcher:{path,sha256}}`（同一個 `bin/serialwrapd` 依 implementation 走原生，P5 `main.rs`），**沒有** `daemon.path`；Python 部署碼以 `daemon.package.tree_sha256`、`python_cli_delegate.tree_sha256` 表示） | artifact 身分（`artifact_id = sha256(release-manifest.json bytes)`，每平台各一）、`runtime_digest`（Task 14）、A/B 側別檢查；Task 16 新增靜態 `retirement` 標記 |
| P2 | `realhw/acceptance/longrun_acceptance.yaml`：頂層 `schema_version`、`revision`、`workload.{engine_case,engine_files,min_continuous_duration_s,allow_segment_stitching,snapshot_interval_s,observer_interval_s,max_observation_gap_factor}`、`counting`、`thresholds.{unexpected_cmd_error_rate,effective_throughput,stuck_attached}`（`status: frozen`）、`thresholds.{resources,min_effective_load,comparison_uncertainty}`（原設計為 deferred，現已依 OD-109 凍結；數值只在 `per_platform.{linux,windows}` 之下：`resources`→`rss_peak_kb`／`rss_steady_kb`／`rss_slope_kb_per_h`，`min_effective_load`→`min_completed_per_board_source`（`{"<com>\|<source>": int}`）／`max_idle_gap_s`，`comparison_uncertainty`→`error_rate_abs_tolerance`／`throughput_ratio_tolerance`／`stuck_s_tolerance`／`max_reruns`；P2 Task 15「延後項讀寫契約」）、`safety`（含 `allowed_tx_source_regex`）、`liveness`、`evidence`；schema `longrun_acceptance.schema.json`；gate 已定義 `status: frozen` 時的判定（P2 Task 15 checks 表） | OD-09 freeze（P2 Task 16，非本計畫）只寫三個延後項的 `per_platform.<os>.<field>`（兩平台一次）與凍結紀錄欄位並遞增 `revision`，不改名、不另設子樹、不改 gate 判定；本計畫只讀；歷史 OD-09 核對；時長與缺口係數只從 `workload.*` 讀，不在本計畫重複數值（§15.11.4、P2 `test_single_source_of_thresholds`） |
| P2 | `realhw/acceptance/gate.py`：`GateInputs(report_dir, case_dir, acceptance_path, platform, mode, observer_path, wal_dir, baseline_gate_path, excl_evidence_path=None)`（`excl_evidence_path`：Windows 原生 COM 獨占證據目錄 `excl/`，Windows 必要，R1-F7）、`evaluate(inputs) -> dict`、`load_acceptance(path) -> tuple[dict, dict]`（內容、`{"path","revision","sha256","git_blob_sha1"}`）、`RESULTS = ("PASS","FAIL","INSUFFICIENT_EVIDENCE","BLOCKED","NOT_APPLICABLE_BASELINE")`；CLI `python3 -m realhw.acceptance.gate --report-dir D --case-dir C --acceptance A --platform P --mode baseline\|candidate [--observer O] [--wal-dir W] [--baseline-gate B] [--excl-evidence E] --out release-gate.json`（exit：PASS／NOT_APPLICABLE_BASELINE 0、FAIL 1、INSUFFICIENT 4、BLOCKED 5）；輸出 `release-gate.v1`：`engine_result` 為 lr-mixed 結果 **dict** 原樣（`verdict` 等鍵）、`release_gate_result`、`baseline_result`（只在 baseline 模式）、`acceptance.revision`、`run.cli_identity`、`checks`；`baseline_compatible` 比對基線 gate 的 `platform`、`run.engine_files_sha256`、`acceptance.workload_contract_sha256` 與基線 `baseline_result=="PASS"`，**不**要求 `acceptance.revision` 相同（P2 Task 15 checks 表；OD-09 於基線後以新 revision 凍結延後項屬正常流程）；observer CLI `python3 -m realhw.acceptance.observer`；`walscan.scan_wal` | L3 A/B 判定（Task 5B、7）；L3 gate 報告 ingest（Task 14B） |
| P2 | Task 16 `realhw/acceptance/od09_freeze.py`（延後項唯一寫入者，Stage 0 交付，R4-F2）：`DEFERRED_KEYS`、`PER_PLATFORM_FIELDS`、`BASELINE_ITEMS`、`FREEZE_ITEM`、`CANDIDATE_LONGRUN_ITEMS`、`LEDGER_PATH`（`realhw/acceptance/candidate_longrun_starts.ndjson`）、`OD09_CODES`、`Od09Error`、`check_frozen_before`、`register_candidate_start`；`freeze --out` 報告 `od09-freeze.json`；`docs/rust-refactor/owner-decisions-addenda.md`、`docs/rust-refactor/procedures/od09-deferred-freeze.md`；替身 `tests/fakes_od09.py` | Task 6 的 Stage 3 非長跑不登記候選長跑；Task 15 `od09-freeze` 報告判定與 `od09 check` 唯讀委派；Task 12 addenda 只附加列。本計畫**不得**寫延後項、不得提供 `stats`／`propose`／`freeze` |
| P2 | `tests/acceptance/cases.yaml`（`invariant_ids` 六項、每案 `case_id`、`suite`、`layer`、`platforms`、`invariants`、`necessity`、`destructive`、`expected: PASS\|XFAIL`、`sentinel: null\|{issue,signature,expires}`、`stage0_required`、`cli_stage`、`daemon_slice`）、`tests/acceptance/cases.lock.json`（`sets.{stage0,cli_1A,cli_1B,slice_2.1,…,slice_2.4}`） | 必要案例集合、XFAIL 核准來源、六項不變量案例完整性（Task 3、7、7B、14B）；`f4-background-result-tail-consistent` 依 TST-D-6 目前為 `expected: PASS`，本計畫不另列手寫 XFAIL 清單 |
| P2 | Task 13：`tests/acceptance/l1_required.lock.json`（`sets.<set_id>.<platform>.{selector,nodeids}`）、`l1_results.schema.json`（`SW_RESOURCE_REPORT` v2＝`l1-results.v1`：`collected`、`deselected`、`results[{nodeid,outcome,skip_kind,phases}]`、`exit_code`、`finished`）、`l1_judge.py`（`judge`、`required_for`、`set_sha256`、`L1_VERDICTS`）、`l1_judge_vectors.json`、`regen_lock.py --l1-add-only` | L1 出口的必要 nodeid 分母與完整性判定（R5-F3）：Task 14B `junit` 推導**以 `importlib.util.spec_from_file_location` 依路徑載入 `l1_judge.py`**，不另寫判定；Task 14 item_status 以 `l1_set_sha256` 使集合變動後的舊證據過期 |
| P2 | L1.5：`python3 func-test/runner.py --mode bridge --dut-mode local-process\|docker --report-dir DIR --selftest-report PATH [--scenarios]`，以 env `SERIALWRAP_CLI_EXE`／`SERIALWRAP_DAEMON_EXE`（arch §9.2）選 artifact；**runner 每個 case 自行啟停 daemon 與 bridge 拉起的 DUT**，證據目錄 `<report-dir>/<case_id>/<mode>/<run_index>/`：`manifest.json`（`l15-manifest.v1`：`transport.mode`、`artifacts.{cli.sha256,daemon.implementation,daemon.sha256,daemon.tree_sha256,release_manifest_sha256}`、`tool.tree_sha256`、`dut.{mode,image_id}`）、`comparison.json`（`comparison.v1`：`verdict`（含 `INSUFFICIENT_EVIDENCE`）、`streams[]`、`invariants[]`）、`bridge-manifest.json`（`closed_cleanly`、`failure`）、`wire.ndjson`（`dut_generation`）、`cli.ndjson`、`daemon.log`、`wal/` | L1.5 suite adapter（Task 5B）與 A/B 差分（Task 7B）；**P2 沒有獨立的模擬器 launch／stop／state-digest CLI，也沒有 A/B 比較器**——P2 的比較器是單次 run 的 WAL↔wire 工具（`comparison.v1`），A/B 編排與差分由本計畫的 `tools/stage3/ab_diff.py`（Task 7B）提供（P2 第 29 行） |
| P2 | L2：`testpilot run serialwrap_regression`（testbed `serialwrap_exe`、`bench_lock_path`；報告目錄由引擎自選 `<TestPilot 報告根>/tp-<ts>/report.json`，不接受外部 report dir，盤點 08 §3.1）；L3：`python3 -m realhw --tier <t> --report-dir DIR`（`realhw/config.json` 的 `serialwrap_exe`、#154 版本 gate TST-D-10；`report.json.meta.cli_identity.{resolved,sha256,pinned}`、`meta.started_at_utc`；`lr-mixed` PID 取 `daemon status.pid`，TST-D-12） | L2／L3 suite adapter（Task 5B）指向各側 artifact 並核對實際受測身分 |
| P2 | Task 10 `realhw/deployed_content.py`（`SCHEMA="deployed-content.v1"`、`measure(cli_exe, *, daemon_argv)`、`live_daemon(pid, install)`、`entry_dir_check`、`tree_digests(bundle_dir)`、`bracket(start,end,*,live)`（daemon 映像與 Windows 穩定 bin 為 R5 審查後續）、CLI `python3 -m realhw.deployed_content --cli --out`）；各產生端的寫入位置：func-test `manifest.json.artifacts.deployed_content`、`SW_RESOURCE_REPORT` 頂層 `deployed_content`（未設 `SERIALWRAP_CLI_EXE` 時 null）、realhw／TestPilot `report.json.meta.deployed_content`、`release-gate.json.run.deployed_content`，皆為 `{"start","end"}`（R5-F4） | Task 5B `verify_run_identity` 核對 suite 實際量測內容＝該側凍結 tree；Task 14B 所有執行 artifact 的 kind 由報告取得受測內容指紋，不以 target 回填 |
| P0／P2 | 測試檔平台／資源分類＝P0 01 Task 14 的**檔內** `pytestmark`（恰一個平台 marker `core_portable`／`posix_only`／`windows_native`＋至少一個資源 marker `memory_only`、`process_rpc`、`posix_pty`、`windows_com`、`physical_uart`、`supervisor_runtime`、`interactive_desktop`；同檔混合時放 class／函式層），由 `tests/test_resource_markers.py` 稽核；P2 03 Task 13 **不建立** `tests/platform_resources.yaml`（只產 `SW_RESOURCE_REPORT` 與 Windows `pytest_ignore_collect`）。`tests/acceptance/*.schema.json` 必含 `"$schema": "https://json-schema.org/draft/2020-12/schema"` 與 `$id`（`https://serialwrap.local/schemas/<name>`） | 每個 Task 新增測試檔時在檔頭寫對應 `pytestmark`；下文各 Task 的「Marker」行即該檔應帶的 class／resources（跨計畫審查：原稿寫成登錄 `tests/platform_resources.yaml`，該檔不存在），平台不同的測試拆成不同檔 |
| P4 | `serialwrap setup`（從 bundle 安裝／啟用；版本配對、health、smoke 任一失敗自動回到完整 Previous，P4 Review Focus 5）、`serialwrap setup --rollback`（SC-23 七步流程）、`doctor` 的 `checks: [{"check","ok","detail","fix"}]` 中 `check=="version_pairing"` 一列（SC-25）、`service status`、安裝佈局（arch §10.2：Linux `<使用者入口>/serialwrap` symlink 到 `versions/<v>/bin/*`；Windows `bin\current-release.json`） | 回滾演練、A/B L2/L3 的 `activate_argv` |
| P3／P4 | `scripts/rust/mkbundle.sh`：P3 旗標 `--dev --out <dir> [--target <triple>] [--profile debug\|release]`；P4 加 `--delegate-sentinel`、`--print-dir`、`--version-override`（限 `--dev`）；現行已有 `--stage 1|2`，尚無 Stage 3／`--plan-only`；Windows 另有 `scripts/rust/mkbundle-windows.ps1` | Task 16 擴充兩平台 Stage 3 與 `--plan-only`，保留 Stage 1／2 行為並更新 arch §10.1 |
| P3／P4 | `crates/sw-proto/src/release_manifest.rs`：P3 自由函式 `parse_manifest(&str) -> Result<ReleaseManifest, ManifestError>`、P4 `ReleaseManifest::parse(&str)`／`ReleaseManifest::locate`；`ReleaseManifest{schema_version,bundle_version,stage,target,git_revision,python_cli_delegate_entry: Vec<String>,raw}`；`ManifestError{InvalidJson(String),Schema(String)}`；P3 parser 在缺 `components.python_cli_delegate.entry` 時回 `Schema`。`crates/sw-cli`：P4 DF-05 `locate_daemon_argv(ctx: &Ctx) -> Result<Vec<String>, DaemonLocateError>`（依序 `components.daemon.launcher.path` → 同目錄 `serialwrapd<suffix>` → `components.daemon.runtime.path` ＋ `-I -m sw_core.daemon` → `DAEMON_BINARY_NOT_FOUND`）；`crates/sw-daemon/src/launcher.rs`（P4，P5 加 `implementation=="rust"` 分支） | Task 16 加入退役守門（`python_cli_delegate_entry` 改為 `Option`、新增 `ManifestError::RetirementInconsistent`） |

若前置 Phase 實際命名與上表不同，**改本計畫的消費端程式與本表**，不得要求前置 Phase 改名以遷就本計畫；修改須經審閱。

**本計畫在 Phase 序列中最後建置**：Stage 1A～2.4 的出口（如 `S1A-L15-DATAPLANE`、`S21-L15-SAFETY`）在各自 Phase 期間以該 Phase 的工具產出證據（P3 的 `scripts/rust/ab_blackbox.sh`／`ab_compare.py`、func-test、TestPilot、`realhw`），**不**依賴 `tools/stage3`。A/B manifest 的 `stage` enum 保留 `1A`～`2.4`，只供 Stage 3 期間重跑或核對舊階段證據；那些舊證據一律經 Task 14B 的 `evidence ingest` 以其原生報告在非公開根核實，按 §0.4 登錄可公開的證據，不得改用手寫 entry。

## 0.1 執行順序（每 Task 一個 TDD PR）

| 階段 | Task 順序與交付 |
|---|---|
| M1 基礎與判定 | T1 → T2 → T3 → T7B → T7 → T14 → T15；T1 先定共享 `Derived` 及遺留義務清冊 schema，T14 實作清冊判定；T7B 自帶純報告 fixture 與觀測資料契約，不依賴 M2 的 T5B；T15 只驗消費端與現行候選清單，不依賴 T14B／CLI |
| M2 A/B 與 runner | T4 → T5 → T5B → T6；T5B 承接 T7B 的報告資料契約，先驗完整映射、loader／adapter／前後量測及原始來源，不依賴 ingest；不用舊版 adapter 的成功案例取代完整分母；T6 實跑報告先保全，T14B 可用後才驗 ingest 串接 |
| M4 回滾與發布 | T13 → T16 → T14B → T17；T16 先建 `__main__` 的 retirement 骨架並接遺留義務 gate，T17 擴充及驗 OD-09 CLI／runbook；T14B 一個 PR 完成必要 kinds、T5B loader→adapter→量測→ingest、T6／T15 串接及獨立 Canary 事故來源核實，不依賴選配 collector |
| M3 選配 | T8 → T10 → T11 → T9 → T12；預設在 M6 後。T12 同 PR 補 T14B／T17 的真實 Canary 串接測試；必要線以自有規格化報告與原始事故來源 fixture 驗 Canary 完整性及 policy／FAIL 並存，不能 eager import T8～T12 |

每個 Task 均依序：紅燈測試 commit → 移植／實作 → terra 獨立審查一至兩輪（依 finding 修正）→ 規定檢查／CI → 合併；PR 附紅燈清單、來源 SHA、介面差異及六項整合契約對照。不跨 Task 預先堆紅燈測試。T1／T2 亦須先紅後綠。

必要線收尾須通過全套 pytest、resource marker 稽核、cargo workspace、cfg boundary、Windows 原生測試、契約檢查與 policy_check；執行交給具備環境的編排者／a250113。Phase 層級由 terra 加另一位非實作者獨立審閱；比較器／契約變更另按 §10.4 保留審閱證據。這些是後續實作的完整 gate，本 docs-only M0b 不宣稱已完成實作驗收。

## 0.2 BLOCKED-OWNER 總表（狀態及責任，不等於 PASS）

OD-113 已指定 a250113 有完整環境；下表的設備缺口改為 M0 逐案確認／移交，不再預設要本地採購或建置數週。指定執行地點不等於已取得破壞性操作／停機授權。

| ID | OD-113 後狀態／所需工作 | 責任與前提 | 對應項目 | Task |
|---|---|---|---|---|
| BO-P9-01 | Windows 原生 COM 的 L1.5 A/B，完整分母 | a250113；依凍結映射核對逐案 transport、兩側原生 backend 實際開埠、核准 COM pair／OD-08 實體替代與隔離 allowlist；公開驗證仍依 BO-P9-19 | `S3-L15-RELEASE-AB-WINDOWS` | 3、4、5B、6、14B、16 |
| BO-P9-02 | Linux L2 全部適用案例含破壞集 | a250113；兩板、reset／fingerprint、B7 授權 | `S3-L2-FULL-AB-LINUX` | 5、5B、6 |
| BO-P9-03 | Windows L2 TestPilot＋native，gap 不排除 | a250113；Windows 兩板、TestPilot、B7 | `S3-L2-AB-WINDOWS` | 5、5B、6 |
| BO-P9-04／05 | **撤銷**：1.0.0 不跑兩平台長跑 | OD-113 A3；不再佔 bench，不列出口 | 無 | T15 清理舊候選 ID |
| BO-P9-06 | 選配：Canary policy 凍結，早於第一筆計數 | 擁有者決定啟用時再處理；預設不擋發布 | Canary 參考項 | 1、12 |
| BO-P9-07／08 | 選配：Linux／Windows 真實使用與責任人 | 啟用時指定；Windows 限 OD-12 單人工作站 | `S3-CANARY-LINUX`／`-WINDOWS`（參考） | 8～12 |
| BO-P9-09 | 選配帳本的事故分診；安全／產品 FAIL 保留 | 證據責任人；不足本身不擋預設出口，可信 FAIL 不受 policy 狀態或是否另匯事故項影響 | `S3-INCIDENTS-CLOSED` 及平台 Canary 項（參考；已核實 FAIL 均依 A5） | 11、12、14B |
| BO-P9-10／11 | 兩平台實機 D0～D8 回滾，含 D7／D8 來源包 | a250113；B7／B14 授權、不同 Current／Previous | `S3-ROLLBACK-LINUX`／`-WINDOWS` | 13 |
| BO-P9-12 | **既有凍結已完成**（OD-109）；仍須 ingest 核對 SHA／歷史時序 | T15 先唯讀核對並保全報告；T14B／T17 可用且最後 RC 兩平台同輪 target 已凍結後，分平台 ingest S3 核對 entry；換輪仍重驗原報告，不要求報告重生；S0 項用自己的既有 target。不重新 freeze、不新增 S3 長跑 | `S0-OD09-DEFERRED-FROZEN`、`S3-OD09-ALL-FROZEN` | 15、14B、17 |
| BO-P9-13 | 退役裁決：必要證據 PASS 後核准 metadata | 擁有者；B6 退役範圍與舊 OD 替代須先收斂；確認 §0.4 的 main 保護與 FAIL 先合併程序，核准／promote 前確認該 artifact 無未合併的 FAIL PR | 1.0.0 promote | 16、17 |
| BO-P9-14 | Stage 0～2.4 必要遺留證據逐項核定 | S3-E 凍結範圍與正式解決清冊；T14 機器判定、T16 release verify／hosted promote 必驗，未決仍阻擋 | 既有必要義務；補驗、有效沿用或具名新 OD，不因只查 Stage 3 自動免除 | 1、14、14B、16、17 |
| BO-P9-15 | WindowsProbe 真實 COM 釋放驗收 | a250113；原生開埠，socket／fake 不充數 | BO-P9-01 前置 | 4 |
| BO-P9-16 | A→B 獨占、安靜主機、登出與重跑窗口 | 編排者／a250113；B8 訂時段，B7 定操作範圍 | A/B 有效性 | 6 |
| BO-P9-17 | **撤銷自架發布 runner 要求**；沿 OD-78 hosted Windows 原生建置 | T16 RC 建置／上傳，Windows COM 驗收仍在 a250113 | 退役形狀 RC 資產 | 16 |
| BO-P9-18 | P0＋P1＋remote 完整集合及其餘 windows-native | a250113；兩板、remote、Windows 原生環境逐案確認 | `S3-L3-P0P1-REMOTE-LINUX`／`-WINDOWS` | 5B、14B |
| BO-P9-19 | A8 公開證據與受限原始來源的替代驗證待裁決 | 擁有者確認 §0.4 保守取捨及逐類可由 hosted 獨立核驗的替代契約；原始資料不公開，僅 hash／人工核定不能放行 | 所有受影響必要證據及其公開正向驗收；Canary 單純選配缺證不新增必要項 | 14B、16、17；選配 9、12 |

仍需擁有者決定：B3（監管修補版本）、B4（Python daemon／runtime 來源）、B5（必要遺留證據及尚未解決的義務）、B6（退役範圍）、B7（逐項破壞授權）、B8（實際時段）、B9／B10（影響必要案例的待辦處置）、B11（獨立審查後的正規化追認）、B14（回滾組合）。B1／B2 只在選配啟用後重開；B12／B13／B15／B16 依 OD-113／114 執行及確認，不再重問是否供應環境／是否改路由／是否長跑。發布 RC→promote 推定另保留擁有者更改權。另新增 BO-P9-19（非 B1～B16）：公開資料保護採保守方案，A8 的必要來源若無可公開且可核驗替代，維持阻擋。

## 0.3 OD-113 後的里程碑與工期

工期為**有資源時的工作天估算**（一週五天），不是已有實測的承諾。以每 Task 一 PR、先紅後綠、terra 一至兩輪、CI 合併計入；主要重用 p9a，不從零寫。gb10 單一重工作，必要 15 個 Task 的工具線共 29～49 天；重型驗證委派後等待回收，沒有把 cargo／原生驗收算成零天。額度 25% 下能否達此吞吐，M1 前兩個 PR 實測校準，若不足就依實際 PR／週重排，不能把 25% 偷換成全額產能。

**第 3 輪估算核對**：前輪 T7B fixture／T5B 量測／T14B ingest 的分工維持；本輪新增共同候選輪次及防重放，須接入 schema、T14 target、T3 manifest、T5B／T6 原始報告、T13 演練、T14B L1 失敗來源與 T16／T17 發布核准，不只改比較條件。M1、M2、M4 各加 **1～2 天**，共加 **3～6 天**，必要基準由 43～69 改為 **46～75 工作天**；不新增 Task／PR 或正常實機輪次。T1／T4 拆測試檔與 marker 稽核、GateInputs 欄位對齊併入這些 Task 驗收；M0b 仍估 2～3 天，審查工作包含本次第 3 輪收斂。若首批 PR 實測超出區間，按上述校準規則重估。

**第 4 輪估算核對**：R4-01 新增逐出口／平台的案例 ID 鎖、初始基準驗證、add-only CI 守門及 target／ingest／hosted 同源重驗，M1 另加 **1～2 天**；必要基準更新為 **47～77 工作天**、RC 前 **29～48 天**。R4-02 archive 測試對齊、R4-03 T3 POSIX 拆檔與 R4-04 逐 Task 原生收集時點納入既有 Task 驗收，不新增 PR 或正常實機輪次；原生等待仍列 W，不能以事後補鎖換取工期。M0b 2～3 天包含第 4 輪文件收斂；前置後 18～29 天及 ΔR／ΔE 邊界不變。

**第 5 輪估算核對**：R5-01 補齊 T1 首次建立 `s3_release_contract` 的兩平台原生收集及行內 selector 命令；R5-02 補入 CI 工作流程的實作提交清單，並明列逐 PR 對 base 執行分母鎖檢查的驗收。兩項均是既有 T1 登記／CI 接線的執行細節，包含在第 4 輪 M1 加計的 1～2 天內，不新增 Task／PR／正常實機輪次；M0b 2～3 天涵蓋至第 5 輪文件收斂。必要基準 **47～77**、RC 前 **29～48**、前置後 **18～29 工作天**均不變，ΔR／ΔE／W 及實測校準條件保留。

**第 6 輪估算核對（歷史）**：R6-01 將 Canary 配額與事故來源核實分離；T14B 先交付不依賴選配 collector 的 stdlib 來源核實模組、格式化原始證據正反例及平台報告的 FAIL 保全，M4 加 **1～2 天**至 **10～17 天**。T9／T12 再補產生端封存、雙路判定與真實端到端反例，M3 加 **1～2 天**至 **4～7 天**；它仍為選配、不納必要路徑。R6-02 介面修字併 T14 原估算。必要基準改為 **48～79**、RC 前 **30～50**、前置後仍 **18～29 工作天**；不新增 Task／PR 或正常實機輪次，M0b 2～3 天涵蓋至第 6 輪文件收斂，ΔR／ΔE／W 與實測校準條件維持。

**第 7 輪估算核對（歷史）**：R7-01 不建立新的證據引擎，先限定私有原檔／公開衍生資料邊界、公開前拒收與 BO-P9-19 阻擋；R7-02 補齊函式本身與 CLI／archive 的未核准拒絕對照。M4 加 **1～2 天**至 **11～19 天**，必要工具線 **27～46 天**、RC 前 **31～52 天**、必要基準 **49～81 工作天**；前置後仍 **18～29 天**，M3 仍 **4～7 天**（產生端分離納既有來源封存估算）。不新增 Task／PR 或正常實機輪次；M0b 2～3 天暫含至第 7 輪文件收斂，超出按實際校準。這只估已定義的拒收與守門；BO-P9-19 裁決後的替代驗證實作／額外補驗另列 ΔE，未裁決不能給全量交期，等待列 W。

**第 8 輪估算核對（歷史）**：R8-01 沿用正式 FAIL entry 與既有 stage_status gate；T1／T14 定受限 FAIL 最小分支，T14B 寫入公開 index，T16／T17 驗跨程序與乾淨 hosted checkout 仍阻擋。不新增資料庫、gate、Task／PR 或正常實機輪次；M4 為接線及端到端反例加 **0.5～1 天**至 **11.5～20 天**，必要工具線 **27.5～47 天**、RC 前 **31.5～53 天**、必要基準 **49.5～82 工作天**。前置後 **18～29 天**、M3 **4～7 天**不變；M0b 2～3 天暫含至第 8 輪文件收斂，超出按實際校準。BO-P9-19 的必要來源替代驗證仍另列 ΔE，等待列 W，未裁決不能給全量交期。

**第 9 輪估算核對（歷史）**：R9-01 只新增 T14 的純函式 `check_index_append_only` 與 PR CI 對 merge-base 的接線；T16 在既有 promote guard 逐一消費 RC tags 的 index，比對與端到端反例併原發布驗收，不另建歷史錨點系統。M1 加 **0.5～1 天**至 **9.5～16 天**，M4 維持 **11.5～20 天**；必要工具線 **28～48 天**、RC 前 **32～54 天**、必要基準 **50～83 工作天**。R9-02 的 T6 非公開彩排封存及程序檢查、全文公開邊界修字納既有驗收；不新增 Task／PR 或正常實機輪次。前置後 **18～29 天**、M3 **4～7 天**不變；M0b 2～3 天暫含至第 9 輪文件收斂，超出按實際校準。BO-P9-19 及 ΔR／ΔE／W 邊界與實測校準條件維持。

**第 10 輪估算核對（歷史）**：R10-01 沿用 T14 純函式，將 PR CI 補為 `merge-base..head` 逐提交／各父節點檢查，範圍內曾碰 index 即執行，force-push 後重跑新範圍；M1 加 **0.5 天**至 **10～16.5 天**。FAIL 先以獨立 PR 合併 main、promote 前確認無未合併 FAIL PR 及信任邊界，併 T14B／T16／T17 既有驗收，不另建歷史鏈系統。M4 維持 **11.5～20 天**；必要工具線 **28.5～48.5 天**、RC 前 **32.5～54.5 天**、必要基準 **50.5～83.5 工作天**；前置後 **18～29 天**、M3 **4～7 天**不變。不新增工具 Task／PR 或正常實機輪次；發生 FAIL 時的獨立證據 PR、修復與 RC 重跑屬失敗分支，合併等待列 W。M0b 2～3 天暫含至第 10 輪文件收斂，超出按實際校準；BO-P9-19 及 ΔR／ΔE／W 邊界維持。

**第 11 輪估算核對（歷史）**：R11-01 僅為指定 revision 已公開靜態規格／分母種子補窄範圍例外，來源 manifest、git show／SHA 核對與正反向測試納入既有 T1／T16 來源驗證及 hosted 重驗，不新增 Task／PR／正常實機輪次，工期不變。M1 **10～16.5**、M4 **11.5～20**、必要工具線 **28.5～48.5**、RC 前 **32.5～54.5**、必要基準 **50.5～83.5 工作天**；前置後 **18～29**、M3 **4～7 天**維持。M0b 2～3 天暫含至第 11 輪文件收斂，超出按實際校準；執行原始資料仍非公開，BO-P9-19 與 ΔR／ΔE／W 不變。

**第 12 輪估算核對（目前採用）**：R12-01 只補 `S3-L15-RELEASE-AB-WINDOWS` 的逐案 transport 與實際開埠來源判定；T3 manifest／schema、凍結映射及 T5B 產生端接線併入既有 M1／M2 驗收，M4 的 T14B／T16 ingest 與 hosted 正反例另加 **0.5 天**至 **12～20.5 天**。必要工具線 **29～49**、RC 前 **33～55**、必要基準 **51～84 工作天**；前置後 **18～29**、M3 選配 **4～7 天**維持。不新增 Task／PR／正常實機輪次，不改其他 L1.5 項；M0b 2～3 天暫含至第 12 輪文件收斂，超出按實際校準。原始開埠 context／端點對照非公開，BO-P9-19 替代驗證仍另估 ΔE，ΔR／W 與實測校準條件不變。

| 里程碑 | 工作與驗收 | 工作天／估算依據 | 責任／相依 |
|---|---|---|---|
| M0a 裁決與逐案盤點 | p9a／wip 對照；出口→case→runner→artifact→report→ingest 映射，盤 B3～B16 | **2～3**；重用 r2 盤點，重算現行鎖並確認責任 | 編排者；先定必要範圍，不等硬體建置 |
| M0b plan 10 改版 | OD-113／114 連動、工期與六項契約、獨立審查收斂 | **2～3**；文件修訂＋獨立審查（本次至第 12 輪，按實際校準） | gb10；本次產物只限 plan 10 |
| S3-E 遺留清冊 | 逐項核對 Stage 0～2.4 原義務、現有證據身分、補驗／沿用／新 OD、缺口工期；交付 T14 所定可驗證範圍及解決清冊 | **2～4**（只含清冊）；額外補驗為 ΔE，不能用清冊天數包辦 | 編排者；與 M0b／M1 並行，M4R 前收斂 |
| M0c a250113 移交確認 | 逐案確認 Windows 兩板、TestPilot、remote、原生 runner、權限與證據回收 | **1～2**；既有完整環境的交接核對，不再估 2～4 週建置／長跑基線 | a250113＋編排者；與 M1 並行；缺能力則逐案阻擋 |
| M1 基礎與判定 | T1／2／3／7B／7／14／15，含出口角色、案例分母 add-only 鎖、候選 ID 清理、歷史帳本、B11 安全反例、遺留義務清冊判定及 index 跨提交只增檢查／PR CI | **10～16.5**；7 PR，第 9 輪 9.5～16 天另加逐提交／各父節點檢查 0.5 天 | gb10；Linux／Windows 原生 L1 收集由編排者／a250113 隨各 Task 紅燈 commit 回收 |
| M2 A/B 與全部 runner | T4／5／5B／6；同 CLI A 包、Windows 入口、完整 runner、釋放實測，整合契約 1～5 | **7～12**；7 PR（T5B 依 2026-12-01 編排者裁決拆成 4 個子 PR；天數暫不變，5B-1 合併後校準），原 6～10 天另加產生端輪次接線／原始來源驗證 1～2 天 | gb10 單線；a250113 原生／COM／短預演另排；M0c 確認完成 |
| M4 回滾與發布工具 | T13／16／14B／17；資產驗證、RC 建置上傳、stage／archive、promote、完整引用檔案及遺留義務 hosted gate，含 Windows COM 逐案傳輸來源正反例；全部必要工具 gate 與 Phase 獨立審查 | **12～20.5**；4 PR，第 11 輪 11.5～20 天另加本輪 COM ingest／hosted 驗收 0.5 天；BO-P9-19 替代驗證另估 | gb10；cargo／heavy-slot 交編排者，Windows 原生交 a250113；安裝文件及版號批次在 RC 前 |
| S3-R 監管修補（條件項） | B3 若選補 OD-83 B，含 Rust、BC、Windows restart／EDR 驗收 | **5～10**，另計 ΔR；若已於 0.5.1 完成則為 0，不能預稱已納入 | 擁有者定版本／資源；未完成的必要 restart 案仍阻擋 |
| M4R 實機與發布彩排 | 第一組 0.5.1↔0.5.0 的 D0～D8 約 1～2 天；第二組可丟棄 Stage 3 候選↔0.5.1，走全必要 runner／ingest／正向及負向 RC→promote 約 6～9 天 | **7～11**；不含長跑、collector 部署期或 Canary 配額，不保留因配額而設的數週 shakedown | 0.5.1、M4、S3-E、M0c、必要修補均完成；a250113 執行；隔離彩排索引／資產，不能替正式證據 |
| M5 最後候選與正式證據 | hosted RC／同 CLI A 包／共同輪次及兩平台 target 1～2 天；docker L1.5 前置→兩平台 L1／完整 L1.5／L2 A/B／P0P1 remote／native／D0～D8→全量 ingest 9～14 天 | **10～16**；Windows bench 約 6～9 天（含下述 72h），Linux 約 3～5 天，安靜主機 L1.5／docker 約 2～4 天；可獨立的 host 並行，另留回收／重驗 2～3 天 | a250113＋編排者；所有集合從最後 RC 重跑；缺陷修復與新 RC 整套重跑另加 |
| M6 核准與正式發布 | 含共同輪次的 retirement metadata、必要證據與原 RC tag／archive 重驗、promote 同位元組、下載重驗、release notes | **1～2**；不含擁有者等待 | 擁有者裁決＋hosted；不重新 build／pack 正式資產 |
| M3 選配工具 | T8→10→11→9→12，各 PR 保留 TDD／原生測試，補來源封存及真實 Canary 串接 | **4～7**；5 個可重用工具 PR，原 3～5 天另加 1～2 天；不含真實使用達配額時間 | 建議 M6 後，不計 1.0.0 必要路徑 |

**時長與範圍邊界**：OD-113 移除 `family: longrun` 的 S3 義務，不刪原 slice_2.4 鎖或歷史。`win-task-72h` 是獨立的 Windows 原生監管案例，仍在凍結必要集合；本稿保守保留其超過 72 小時的原生驗收，每次 M4R 第二組／正式 RC 各約 3～4 個連續日（在相應工作天窗內排程）。若擁有者認為 A3 同時取消此案，須在 B5 具名裁決後才能扣除，不偷偷以「不長跑」刪分母。TDD／CI 等短測驗不取代它。

```text
M0a 2～3 → M0b 2～3 → M1 10～16.5 → M2 7～12 → M4 12～20.5
                        ↑ S3-E 2～4、M0c 1～2：編排者／a250113 並行
                        ↑ B3 必要修補 ΔR、B5 補驗／BO-P9-19 替代驗證 ΔE：另列，不重複扣產能
起跑日 = max(上述前置完成日, 0.5.1 發布日, 必要授權／資源就緒日)
起跑日 → M4R 7～11 → M5 10～16 → M6 1～2 = 18～29 工作天
M6 後 → M3 選配工具 4～7；Canary 累積時間另列，不擋預設 1.0.0
```

- **必要基準總計：51～84 工作天**＝M0a＋M0b＋M1＋M2＋M4（33～55）＋M4R／M5／M6（18～29），約 10.2～16.8 週有效排程；含逐 Task 審查、CI、完整分母、實機彩排與正式重跑。S3-E／M0c 僅在編排者／a250113 有獨立時段時與工具線重疊；若只能串行，再加 **3～6 天**。M0 已完成的部分按實際扣除。
- **從 0.5.1 發布算起**：`max(0, 尚餘 RC 前必要工作)`＋**18～29 工作天**，取代舊稿 11～21 週。OD-114 讓工具先並行；不能聲稱 0.5.1 發布時工具必然已完成，也不再等待已由 OD-114 延至 1.0.0 後的 c0c／log272／spec244／docs 包。
- **另列增量**：ΔR＝未完成的 B3 修補 5～10 天（若同一線則加入關鍵路徑）；ΔE＝B5 清冊中未被本表涵蓋的必要補驗／修補，以及 BO-P9-19 裁決後的替代驗證實作／補驗，逐項估，未收斂前沒有全量總工期。一次正式 FAIL 依 A5 重建 rc.N+1 後，通常至少再加 M5 **10～16 天**與修復時間；不把一次或多次失敗預先假定為免費。
- **無上限等待 W**：擁有者裁決、0.5.1 剩餘日曆時間、遠端停機／破壞授權、hosted 配額／排隊、25% 額度不足、重型 slot 與審查者不可用。總工期應寫為「基準＋未重疊 ΔR／ΔE＋W」，W 不混入固定工作天；首兩個 PR 及 M2／M4R 量測後更新估算，不為縮短而刪驗收。

## 0.4 六項整合契約與 a250113 移交

以下承接草稿 r2 §4.4，按 OD-113 修正長跑適用性；皆須列入各 Task 紅燈清單與驗收。

| 契約 | 必要驗收／反例 | 落點 |
|---|---|---|
| 1 出口決定分母 | T1 依核定基準的出口／slice／平台／層／family 展開逐案 ID 並凍結，CI 每個 PR 對 base 執行 add-only 守門，工作流程隨 T1 實作提交及驗收；執行與重驗皆讀同一分母鎖，必要種子附件按下述指定 revision／來源路徑／原位元組 SHA 驗證。`family` 重分類、報告 `meta.tiers`、gap 均不能刪案；P0-only、缺 remote／native／單案、重複列不能 PASS。L1 新 nodeid 隨各 Task 同一紅燈 commit 兩平台登記，T1 初建兩平台各明傳完整 selector | T1／3 定義、T5B／7／14／14B 實作、T16 hosted 重驗，M2／M4R 驗串接；產品／安全 FAIL 優先於缺案、INFRA 及 Canary policy 診斷；T14B 驗 L1 INVALID＋可信 FAIL、Canary 未凍結／變更＋可信 FAIL／無可信來源對照，只匯平台報告亦保全且後續 PASS 不可洗除；T12 補真實串接 |
| 2 不可變工具與執行帳本分離 | 保留既有 `candidate_longrun_starts.ndjson` 全歷史與 SHA、earliest start；需重跑歷史／未來核准長跑時，在 checkout 外以完整歷史為前綴建追加帳本，manifest／run context 固定位置、歷史錨點與 run_id，鎖＋fsync；registration／T15／ingest 同源；本次非長跑則另以共同 candidate_round_id／執行前 context 綁兩平台所有必要執行報告，舊 entry／原始報告不可重放。缺檔、截短、改前綴、重複 run_id、錯帳本拒收。驗「A→必要登記→frozen tree 重驗→B」及併發；**1.0.0 非長跑不得呼叫 registration**。不刪歷史、不重設 earliest start、不讓整棵 realhw 免驗；promote 不放行 realhw ledger／lock 增量 | T1／3 介面、T15 歷史鏈、T6／14B 同源接線；M4R 驗非長跑零登記 |
| 3 同 CLI A 配對包 | B4 只選 Python daemon／runtime 來源；A／B 使用同一候選 CLI 位元組、implementation／SHA 全等；A 保留凍結 Python，B 是退役 Rust。核對 doctor version_pairing、CLI／RPC／啟動相容、manifest／tree／來源；Python 產品碼不改，差異依 BC。配對失敗即阻擋；最後 RC CLI 定案後重建 A，只發 B。**製包與身分（N2，design-newwork §5）**：A 包由 `scripts/rust/mk_ab_pair.py`（Linux；Windows 隨 5B-4）製作，輸入為候選 B（P-13：daemon 為 rust，stage 為 `rust-2`、`rust-2-dev` 或 `3`；builder 不產生候選 B，也不產生 `stage:"3"` 或帶退役標記的 manifest）與 HEAD 等於 B 的 `git_revision`、工作樹乾淨的 checkout（Python 部分以既有 `mkbundle.sh --stage 1` 產生，或經 `--py-bundle` 傳入；builder 絕不跑 cargo 產生 A 的 CLI）；A 的 `bin/serialwrap`、`bin/serialwrapd` 是 B 的逐位元組複本，manifest 的 `stage` 為 `"ab-pair"`，`sw_core` 兩份副本與 `serialwrapd.py` 逐檔對 git tree、`code_fingerprint` 由 builder 自 git blob 計算（P-14），部署樹以單向雜湊鏈 `ab-pair-tree.json`→`ab-pair.json`→`release-manifest.json` 清點（P-15；`tools/stage3/ab_pair_tree.py` 的 V-1～V-6 是唯一實作，builder 與 adapter 共用），結束碼 0／2／3／4／5／6。**錨點來源規則**：A/B manifest 的 `sides[0].release_manifest.sha256` 必須填入 builder stdout 最後一行的 `manifest_sha256`，不得事後從磁碟重算再填（從磁碟重算等於拿被驗證的對象證明自己）；彩排與 T6 正式重跑都照辦。adapter 於 A daemon 啟動前與 A 側全部案例結束後各以 V-1～V-6 與標準函式庫樹雜湊清點一次，不符即 A 側 INFRA。**執行期身分（P-11／P-12）**：baseline 側（依 manifest 角色，不依 label；A、B 的 label 都以 `rust` 開頭）的 pytest 環境帶 `SW_STAGE3_DAEMON_PAIR_MANIFEST`，slice21 身分檢查改驗 `/proc/<pid>/exe` 等於 runtime 的 realpath 且 SHA256 相符、`cmdline` 對 manifest 的 entry；candidate 側不放寬，未設該變數時行為與先前逐位元組相同。**信任邊界**（§5.0；編排者 2026-12-11 裁決）：建包主機與 checkout 的信任程度比照發布建置；N2 保證的是產物與執行期（產物不含 `.pyc`／`__pycache__`、執行以 `-I -B` 啟動、執行前後各清點一次、`sw_core` 逐檔對 git tree）；建包期間主機上的位元組碼快取，以及標準函式庫與 PyYAML 的來源屬已知限制；審查嚴重度：在邊界內能造成錯誤 A/B 結論（含誤判 PASS）的才算 Medium 以上，邊界外一律為 Low 或已知限制。 | T3／5B／6 製包與檢查（N2 為製包 builder 與 adapter 清點），T16 發布 B；M4R／M5 各自配對 |
| 4 Windows 入口與量測同 component | 區分穩定入口、sidecar、版本根與 manifest component；建議安全支援直接版本路徑，保留 CLI／daemon realpath／SHA 精確驗證，不偽造 sidecar。前後部署 tree 必與當側相同；錯複本、偽 sidecar、換版本、旁載／未宣告 daemon 均拒收，不能只驗 tree 非 null | T3／5B 在 M2 驗 loader／adapter／前後量測，必要時修 `realhw/deployed_content.py` 消費介面並做原生驗收；T14B 在 M4 補完整 ingest 正反例，M4R 實機串接 |
| 5 完整 runner 映射 | Linux blackbox、Windows blackbox／rust-l1／各層 native 都要 runner／artifact／report；不能把 repo 自編譯或 pytest 自測當 B 產品證據。rust_only／BC 沿既有核准規則。逐案表與 frozen required 集合等值；unsupported、missing report、錯 artifact（含 `bc02-deferred-context-switch-clear`）阻擋。Windows 原生 COM 出口另依下述逐案 transport 契約驗兩側原始開埠來源，不從外層 Windows 字串推定 | M0 盤點、T3／5B／6／14B／16；M2／M4R 完整驗收，hosted 依 BO-P9-19 重驗 |
| 6 端到端 Stage 3 發布 | hosted RC 實際建置／上傳、兩平台 pack、SHA256SUMS、RC-INSTALL.md、prerelease 資產驗證與下載重驗；統一 manifest `stage:"3"`、schema、外層 archive／versions 佈局、manifest 定位、loader／retirement／install／`release_assets.py`。精確白名單與逐檔 SHA 不放寬，Stage 2 相容；promote 下載原 RC archives、取得完整公開 evidence_root、依目前共同輪次核對兩平台可公開且可獨立核驗的執行證據、下載 RC tag／archive 及核准輪次，並以凍結範圍核對 S3-E／B5 全義務解決及 retirement／資產重驗；PR CI 依 T14 對 `merge-base..head` 逐提交／各父節點驗 index 只增，hosted promote 對全部既有 RC tags 重驗；依下述 FAIL 先行程序確認該 artifact 無未合併 FAIL PR，刪改既有 entry、缺基準或歷史不連續即拒絕。產生 Stage 3 RELEASE-INSTALL.md，原位元組上傳再下載重驗。retired:true 只在授權 metadata，不重打受測包 | **T16** 主交付；T14 共同輪次與 index 檢查／PR CI、T14B 非公開原始 context 核實／公開必要檔與 BO-P9-19 拒收、T17 runbook；M4R 隔離正向／拒絕路徑與 M6 重驗，不以私有來源 hash 代替 hosted 核驗 |

**契約 2 的帳本威脅模型與已知限制**（T15；編排者 2026-11-29 依 OD-112 追認，見 `origin/docs/parity-amendments` 分支 Stage 3 裁決紀錄（commit `d882fe38`）「T15 證據帳本的威脅模型」，擁有者可推翻）：

- **範圍內，必須拒收**：P2 `realhw/acceptance/od09_freeze.py` 與 T15 `tools/stage3/od09_consume.py` 都要擋下：
  - (a) 合作的工具呼叫同時登記；
  - (b) 意外損壞、截短、改前綴、拿錯帳本、過期檢查點；
  - (c) 設定錯誤造成的符號連結、硬連結、Windows reparse point、檔名互撞；
  - (d) 崩潰窗口。
  - 另外兩項：等鎖期間帳本 inode 不得改變；檢查點只能前進，以舊檢查點涵蓋的完整前綴 SHA 證明連續。
- **範圍外（已知限制）**：對帳本目錄有寫入權、而且刻意抓時機操作檔案的攻擊者。目錄內的機制不防，逐條如下：
  1. 持鎖期間把 sidecar 鎖檔改名再改回（ABA）；
  2. 最後一次驗證之後、`os.replace` 之前，替換檢查點暫存檔；
  3. 沒有登記進行時，把帳本與檢查點整對換回舊版；
  4. 路徑 API 最後一次身分核對與系統呼叫之間的 TOCTOU 窗口，包含父目錄在這段間隔被替換。完整封閉需要 dirfd／openat，而 Windows 沒有完全等價的 Python 介面。
- **防線**：
  - checkout 外可信 run context 中的檢查點，見 Task 6、Task 14B 的「T15 交接」；
  - T14 evidence index 只增檢查；
  - hosted 端重驗。
  - 不採簽章檢查點，也不採 dirfd 等級的機制。
- **三處一致**：上述條目同時寫在 `realhw/acceptance/od09_freeze.py` 模組 docstring，以及 `docs/rust-refactor/procedures/od09-deferred-freeze.md` 的「帳本威脅模型與已知限制」，三處須一致。
- **用語**：自 T15 起，本表契約 2 的「歷史錨點」一詞，指涵蓋**整本帳本**的檢查點（SHA-256 加筆數，檔名採 P2 規定的檢查點專用後綴，見 runbook），不是歷史前綴。

**M0 逐案移交清單**：以目前 `59d8c7f1` 的 cases／lock 靜態重算，Linux L1.5 85（57 contract-blackbox）、Windows L1.5 50（14 native、7 blackbox、1 rust-l1），Windows L2 34 regression＋1 native。L3 原鎖兩平台 realhw 各 37，依 OD-113 移除 S3 `longrun` 義務後 P0＋P1＋remote 各 **36**；Windows 另有 **4** 個必要 native。數字只供盤點，工具驗收以資料集合推導，不硬編碼計數、不按 `windows_status:gap` 篩掉案例。

逐案記「出口／平台 → case_id／suite／source_ref → runner／參數 → A/B component 與 release artifact → report／身分欄位 → ingest kind → 責任人／設備／授權／排程 → 回收檔案」。a250113 逐列確認 Windows 兩板、真 COM、TestPilot、Linux／Windows remote、windows-native（含監管／登出）及破壞性操作的覆蓋；工具主機可做的純軟體檢查由編排者安排，**需要實機的 Stage 3 案例整案交 a250113**，不拆回本機湊分母。

**Windows 原生 COM 逐案傳輸契約（R12-01；只適用 `S3-L15-RELEASE-AB-WINDOWS`）**：沿既有映射逐案標明 `requires_native_com`、runner、實際執行平台、允許的 `transport`、核准 pair／實體替代的去識別端點 ID 與 decision_ref；是否需要 COM 依案例／規格決定，不得由報告改成 false。映射以 T3 的 FrozenFile 納入既有工具凍結，須等於 tool_revision 指定版本；完整 ID 集合仍等於 T1 該出口分母。需 COM 的案例只接受 `windows-native-com`（核准 com0com DUT-side pair）或 `od08-physical`（OD-08 核准、直接連到 Windows 的實體替代）；兩側原始報告須證明當側原生 serial backend 實際開啟所選埠，並與凍結映射、manifest 預定 transport、逐案執行 context、當側 artifact 及共同輪次一致。只有外層 `platform: windows`／evidence_layer、完整 ID 或 hash 不能證成開埠。映射明定不需 COM 的案例按其 runner／平台／transport 驗證，不一概強加 COM；其他 L1.5 出口的合法傳輸與分母不變。公開端點只用穩定去識別 ID，實際埠與 ID 的對照、開埠紀錄及原始 context 留非公開包並以 hash 對應；hosted 所需公開替代仍受 BO-P9-19 約束，不能只憑私有 hash 放行。此來源拒收不降級已獨立核實的產品／安全 FAIL。

**SPEC-GAP（R12-01 逐案映射；2026-11-25 盤點，擁有者裁決權威映射由 T5B 建立、內容由編排者負責）**：
- 上段所稱「既有映射」在 repo 中不存在：M0 沒有產出逐案映射檔，`requires_native_com` 只出現在本計畫文字中。
- **依據**：`requires_native_com` 以 `tests/acceptance/cases.yaml` 該案例的 `capabilities` 是否含 `windows_com` 為準。這份檔案有凍結與 revision 鏈保護。不得以 case ID 前綴推斷；依前綴推斷，15 案中只會抓到 7 案。
- **現況**：`S3-L15-RELEASE-AB-WINDOWS` 共 50 案，其中 15 案需要原生 COM。
  - 這 50 案在 `contracts/coverage_map.yaml` 中，除 4 個 s24 案例外（`s24-mcu-rpc-shapes` 有 2 個 nodeid，`s24-ho-windows-com`、`s24-sup-wintask-runtime`、`s24-xfer-no-retry-side-effect` 各 1 個），`nodeids` 都是空的。實際 runner 是 func-test 的 `func-test/cases/<id>.yaml`、`func-test/scenarios/<id>.yaml`，或 `scripts/rust/win-spike3.sh`、`scripts/rust/stage1a_gate.py`。
  - 盤點時找不到 runner 來源的有 15 案；其中需要 COM 的 9 案為：`cap-windows-com--p7-event-fire`、`cap-windows-com--p7-login-ready`、`cap-windows-com--p7-quiet-banner-zero-tx`、`s24-ho-windows-com`、`sc29-com0com-serial-console`、`win-telnet-deferred`、`win-telnet-linebuffer`、`win-telnet-raw-owner`、`win-telnet-suspend-resume`。逐案現況見本文件末的附錄。
- **負責與時點**：
  - T3 只做映射的格式與驗證（schema、loader、verify_frozen）。測試用的合成映射只能讀 capabilities，並註明不是權威規則。
  - 權威映射檔由 T5B 建立，內容由編排者負責。gb10 沒有 COM port。逐案的 runner、實際平台、允許的 transport、核准 pair 或實體替代的去識別端點 ID、decision_ref，都由編排者在 T5B 依原生 COM 實機盤點後填入，並經擁有者核准。
  - 找不到 runner 來源的案例，要先補上 runner 或另行裁決處置，才能凍結映射。
- **可信的實際 pair 對照（T3 第 2 輪 R2-03，同樣交編排者）**：
  - 現況：T3 會逐案核對 `port_id` 是否等於映射中核准 pair 的 DUT 側去識別 ID，但 manifest 的實際 `dut.com_pair`（例如 COM20／COM21）只和同一份 manifest 自填的 `test_device_allowlist` 比對，缺少可信的「實際埠 ↔ 去識別 ID」對照。把兩邊同步改成 COM400／COM401，仍可通過載入與 `verify_frozen`。
  - 處置：T3 在 `load_manifest`／`verify_frozen` 提供可注入的可信 pair 對照介面。對 `S3-L15-RELEASE-AB-WINDOWS`，沒有注入可信對照時一律 fail closed，回 BLOCKED-OWNER（同 BO-P9-01），不得視為通過。
  - 可信對照由編排者在 T5B 的原生 COM 實機盤點時建立。實際埠名只存放於擁有者可控的非公開位置；公開證據只放去識別 ID 與該對照檔的 sha256，並由 manifest context 凍結這個 sha256。

**公開證據契約（R7-01；適用全部 kind、歷史沿用及下文所有複製／封存要求）**：

- 原始 WAL（含可逆的 `payload_b64`）、wire、命令／裝置輸出、CLI stdout／stderr、完整主機／環境資訊及可能含敏感內容的附件，只存擁有者可控的非公開位置，保全原位元組及原始 SHA256。私有位置、帳號與存取資訊不寫進 repo；相對路徑或 base64 並不使資料可公開。T8 的「不複製 payload」指收割帳本，T9 的完整原始封存則限非公開來源根，兩者不互相取代。
- 除下列靜態種子例外外，公開根只收雜湊、manifest 與去識別摘要。公開 manifest 以不含機敏資訊的來源 ID 對應原始 SHA256、衍生檔 SHA256、轉換工具版本／規則及核實範圍／限制；兩種 hash 各自計算，原檔不先遮罩或改寫。公開衍生檔另檢查命令、payload、裝置輸出、帳密、主機名稱、路徑與其他識別資訊，含任一者即拒收；不能只遮住檔名。種子及其來源欄位改依下列來源 revision＋SHA 相符規則判定，不因規格內既有的路徑或命令文字拒收；執行衍生檔仍照前述規則拒收。原始 CRC／seq／前後文驗證在非公開來源完成，遮罩後重算的 CRC 只屬衍生資料，不能宣稱原始 byte 等價。
- **已公開的靜態規格／分母種子例外（R11-01）**：僅限本 repo 指定 Git revision 上已追蹤的靜態檔案，目前為 T1 固定來源的 `tests/acceptance/cases.yaml`、`tests/acceptance/cases.lock.json`，以及 T1 明列指定 revision／repo 內路徑的其他種子；原位元組放入公開根，不縮減分母或只留 hash。公開來源 manifest 逐檔記錄來源 revision、repo 內路徑與原位元組 SHA256，驗證須能由 `git show <rev>:<path>` 重現相同 SHA，並與附件 SHA 相符；非指定來源、SHA 不符或無法重現即拒收。此例外不適用任何執行產物，包括 WAL、wire、裝置／命令輸出、log、主機或帳密資訊；改名、標為種子或受 Git 追蹤均不構成例外。
- hosted 只能重驗實際存在的公開檔 hash、manifest 關聯與可由公開資料獨立證成的斷言，不能由原始 hash、`crc_checked:true` 或人工核定推定未取得的原始內容／CRC 正確。若必要判定仍依賴受限來源，該證據不能 SATISFIED；T14B 拒絕把原始附件或 hash-only 替代物匯入正式 PASS，T16 release／archive／promote 不得放行。**BO-P9-19** 要求擁有者逐類確認符合 A8 的可公開替代驗證，實作並驗收前保持阻擋，不在 M0b 自行放寬 A8 或刪必要來源。只有選配 Canary 缺證、無已核實 FAIL 時，仍依 reference 規則不擋預設發布。
- **受限來源 FAIL（R8-01／R9-01／R10-01）**：非公開來源與歸屬已核實的產品／安全 FAIL，T14B 仍須在公開 index 登錄一筆 `source_visibility: "restricted"` 的正式 FAIL entry（最小欄位見 T14），原始附件繼續拒收；所有 kind 同樣適用，不限 Canary。index 由 git 追蹤、entries 只增，沿用既有鎖及原子寫入；跨提交另由 T14 的 `check_index_append_only` 驗全部既有 entry 的 ID 與完整正規化 JSON，PR CI 依 T14 對 `merge-base..head` 逐提交／各父節點比對，範圍內曾碰 index 即執行，T16 hosted promote 逐一比對所有既有 `v1.0.0-rc.*` tags，取不到基準或歷史不連續即拒絕。跨程序／機器／重啟仍由同 artifact 正式 FAIL 規則阻擋；刪改 entry 並重算核准 hash 也不能繞過 CI／promote。後續 PASS、改 policy／目錄或只匯平台項均不能清除 FAIL。依 A5 只能重建 rc.N+1（失敗 artifact 換新 artifact_id）、新共同輪次、兩平台重設 target 並全套重跑，歷史 entry 保留。
- restricted entry **只能導出 FAIL，永遠不能構成 SATISFIED／PASS**；hosted 僅驗 entry 結構與公開欄位，不宣稱重驗私有原始事件。偽造 restricted FAIL 只會造成誤擋，由一般 PR 審查治理。BO-P9-19 對必要來源的可公開替代驗證與正向驗收仍保持阻擋，不能用私有根、hash-only 或合成 fixture 的綠燈冒充完成；登錄受限 FAIL 不必等該裁決，也不解除已失敗 artifact 的 A5 義務。

**正式登錄與 FAIL 先行（R10-01）**：「正式登錄」指 entry 已合併進受保護 main；T14B 核實 FAIL（含 restricted）後立即產生／保全 entry，本地 index 亦立即按 FAIL 阻擋，不等待合併才保全。隨即從 main 提出只追加該 FAIL entry 的獨立 PR，先合併進 main，再處理同 artifact 的其他證據 PR、核准／promote。不得以 squash／rebase／force-push、關閉未合併 FAIL PR 或重算核准 hash 代替正式登錄；尚未正式登錄前該 artifact 的 promote 一律不放行。runbook 在核准前及 promote 前均須核對「該 artifact 無未合併的 FAIL PR」，並確認所有已核實 FAIL 已先合併 main；這是既有發布程序檢查，不另建 gate 或歷史鏈。正式 FAIL 保留，後續只按 A5 換新 artifact、新共同輪次與兩平台 target、全套重跑。

**信任邊界（R10-01）**：正式流程以 main 為受保護分支為前提：僅 PR 合併、禁止 force-push 與刪除；擁有者在正式登錄／發布前確認此設定。只增守門防的是一般 PR 流程中的誤刪／改寫；具管理權限者改寫受保護分支歷史不在本工具的防護範圍，屬擁有者治理。此邊界及 FAIL 先行程序同步列入 B 組交接材料，交擁有者確認，不宣稱本輪已核實分支設定。

**交接與回收**：編排者以 GitHub branch／固定 SHA 交付可公開的工具 checkout、案例映射、分母鎖／seed、共同輪次／context、A/B manifest、RC archive／SHA 及同 CLI A 包；帳密、實際環境模板與原始資料另走擁有者可控的非公開交接。a250113 逐案確認承接、設備、授權與時段，從凍結 tool_revision 執行，完整保存成功、FAIL、SKIP、INFRA 與擾動輪的原始報告、WAL／wire／native 附件、前後量測及封存清單，先算原始 hash，再產公開衍生資料，不能匯入後改檔。

回收分為非公開原始包與公開的 manifest／去識別摘要／hash，兩者以來源 ID 與 hash 對應；公開 env JSON 也只用去識別的必要描述。編排者依 T14B 的原生 kind 核實來源，不手寫 PASS、不以 target 回填量測；多 runner 一出口須先驗完整集合等值。公開前先檢查全部遞迴引用與內容，再寫入 `docs/rust-refactor/evidence/`，不得整棵複製原始報告樹。乾淨 hosted checkout 必須取得全部公開必要引用並逐 hash 重驗；缺附件、錯身分或只剩無法證成必要斷言的原始 hash，均不能算完成，交 BO-P9-19 處理。非公開位置不列為公開 `files` 的可讀引用，也不讓 hosted 連回工作站補檔。

---

## Task 1：契約檔、schema 與基礎模組

**測試責任：** gb10 的 Claude session（先提交紅燈測試）
**實作責任：** gb10 的 Claude session；terra 獨立審查一至兩輪，重型／原生執行交編排者或 a250113
**Changelog fragment:** `changelog.d/rust-p9-01-stage3-contracts.md`
**BLOCKED-OWNER:** BO-P9-06（`canary_policy.json` 只交付 `status: "draft"` 預設值；凍結屬選配參考線，不阻擋必要 T1）。兩平台原生 L1 收集路由已定，缺回收仍阻擋紅燈 commit／開始實作，不另重開擁有者裁決（B12、R4-04）。

**OD-113 移植驗收（M1）**：先紅燈驗目錄無 S3 長跑、Canary 三項預設 reference、其餘 required、逐出口案例 ID 鎖與 add-only 保護及資料推導計數；schema／範例同步 `exit_item_id`、出口角色、`exit_catalog_sha256` 與 `required_cases_sha256`，不得保留舊 67 項斷言。共享 `tools/stage3/derived.py` 的 `Derived` 型別由本 Task 定義，T15 與 T14B 再匯出／消費，避免循環依賴。T1 紅燈測試 commit 同時附案例分母初版鎖，以及 Linux／Windows 原生初收集與 `s3_release_contract` 非空鎖更新；後續各 Task 依全域移植規則同一紅燈 commit 只增，最後 target 前再重收核對，不能延至 ingest 前才凍結（R4-01／04）。

**Files:**
- Create: `tools/__init__.py`（空檔，讓 `tools` 成為一般套件，避免被 site-packages 同名套件遮蔽）
- Create: `tools/stage3/derived.py`（共享 Derived，僅 stdlib 型別）、`tools/stage3/candidate_context.py`（共同輪次／執行 context 的 stdlib 型別及產生端讀取驗證，見 T14；不依賴尚未交付的 evidence_index）、`tools/stage3/__init__.py`、`tools/stage3/jsonio.py`、`tools/stage3/proc.py`、`tools/stage3/reason_codes.py`、`tools/stage3/canary_policy.py`
- Create: `tools/stage3/stage3_reason_codes.json`（套件資料，以 `importlib.resources` 讀取，zipapp 內同樣可用）
- Create: `tests/acceptance/ab_manifest.schema.json`、`tests/acceptance/examples/ab_manifest.l15.example.json`、`tests/acceptance/examples/ab_manifest.l2.example.json`、`tests/acceptance/examples/ab_manifest.l3.example.json`
- Create: `tests/acceptance/canary_policy.json`、`tests/acceptance/canary_policy.schema.json`
- Create: `tests/acceptance/canary_ledger_record.schema.json`、`tests/acceptance/examples/canary_records.example.ndjson`
- Create: `tests/acceptance/stage_exits.json`、`tests/acceptance/stage3_evidence_index.schema.json`（P2 03 Task 12 已有 `evidence_index.schema.json` 驗 `stage0_evidence_index.yaml`，不得覆寫）
- Create: `tests/acceptance/stage3_required_cases.lock.json`、`tests/acceptance/stage3_required_cases.schema.json`、`tools/stage3/required_cases.py`（逐出口／平台案例分母及 add-only 檢查；初始來源快照連同種子來源 manifest 放 `docs/rust-refactor/evidence/denominators/`，均列必要附件，見下方 R4-01 契約）
- Modify: `.github/workflows/tests.yml`（每個 PR 以 PR base 執行案例分母鎖 add-only 檢查；沿用 P2 的 L1 鎖守門，不等到 target 才查）
- Create: `tests/acceptance/legacy_obligations_scope.schema.json`、`tests/acceptance/legacy_obligations_resolutions.schema.json`、`tests/acceptance/legacy_review_record.schema.json`（T14 的 S3-E／B5 正式資料契約；本 Task 交 schema／fixtures，真實清冊由 S3-E 建立，不手寫已解決；此 schema 由 G4 補上）
- Create: `docs/rust-refactor/evidence/index.json`（初始 `{"candidate_rounds":[],"current_candidate_round_id":null,"entries":[],"legacy_obligations":{"scope":null,"resolutions":null},"schema_version":2,"stage_targets":{},"target_history":[]}` 加換行；兩指標後續均為相對 evidence_root 的 FrozenFile；round／context／entry 欄位依 T14、共享 Derived 依 T14B 定 schema 與正反例）
- 不建立 `docs/rust-refactor/owner-decisions-addenda.md`：該附加式紀錄檔由 P2 Task 16 建立（Stage 0 的 OD-09 凍結已附加一列）；本計畫 Task 12 的 Canary policy 凍結只附加列，不重建、不改寫既有列（R4-F2）
- Create: `packaging/python_daemon_retirement.json`
- Modify: `tests/acceptance/l1_required.lock.json`（只以 P2 `python3 tests/acceptance/regen_lock.py --l1-add-only --set s3_release_contract --platform <平台> --collect <原生收集檔> --argv-json <該平台正式 pytest 引數 JSON> --paths-json '["tests/contract_blackbox"]' --markexpr <該平台 markexpr>` 登記，不手改；兩平台完整命令見 Step 2「原生收集與初次登記」，首次建集合／平台不可省略 selector。T1 及後續適用 Task 的鎖更新均隨同一紅燈測試 commit 提交；R5-F3／R4-04／R5-01）
- Marker（P0 T14 檔內 `pytestmark`，非 YAML 登錄）：`test_stage3_contracts.py`、`test_stage3_base.py`、`test_stage3_consumes.py` 皆 `{class: core_portable, resources: [memory_only]}`；另拆 `test_stage3_proc.py: {class: core_portable, resources: [process_rpc]}`，承接真正啟動子程序的測試，`memory_only` 不與其他資源並存（R3-04）。
- Test: `tests/test_stage3_contracts.py`、`tests/test_stage3_base.py`、`tests/test_stage3_consumes.py`、`tests/test_stage3_proc.py`

新增 schema（`ab_manifest`、`canary_policy`、`canary_ledger_record`、`stage3_evidence_index`、`stage3_required_cases`、`legacy_obligations_scope`、`legacy_review_record`、`legacy_obligations_resolutions`）皆為 draft 2020-12，帶 `"$schema": "https://json-schema.org/draft/2020-12/schema"` 與 `"$id": "https://serialwrap.local/schemas/<檔名去掉 .schema.json>"`（P2 `test_all_acceptance_schemas_are_valid_draft2020`）。遺留義務 schema 拒絕未知欄位、重複 key 與無來源的人工 PASS；index 的清冊指標、Stage 3 target 的 `legacy_scope_sha256` 與 T14 規則同步。index schema 同時定義 T14 的 restricted FAIL 最小分支，拒絕缺欄／未知欄位及任何非 FAIL 結果（R8-01）。

**Interfaces — Produces:**

```python
# tools/stage3/jsonio.py
def utc_now_iso() -> str                       # datetime.now(timezone.utc).isoformat(timespec="microseconds")，形如 "2026-11-02T01:00:00.000000+00:00"
def parse_iso(ts: str) -> datetime              # 接受 "+00:00" 與 "Z"；naive 一律拒絕（ValueError）
def dumps_compact(obj: Any) -> str              # ensure_ascii=False, separators=(",",":"), sort_keys=True
def dumps_report(obj: Any) -> str               # ensure_ascii=False, indent=1, sort_keys=True, 尾端換行
def sha256_bytes(b: bytes) -> str
def sha256_file(path: Path) -> str
def append_ndjson(path: Path, obj: dict) -> None   # 以 "a" 開檔、寫 dumps_compact(obj)+"\n"、flush、os.fsync
def read_ndjson(path: Path) -> tuple[list[dict], list[int]]   # (records, malformed_line_numbers)；不丟例外
def atomic_write_text(path: Path, text: str) -> None          # 同目錄 tmp → os.replace
def record_id(obj: dict) -> str                 # sha256(dumps_compact(obj 去掉 "record_id")) 前 20 hex

# tools/stage3/candidate_context.py（T1 自有 fixture 驗，不 import T14）
def load_run_context(path: Path) -> Mapping[str, Any]
    # 恰含 candidate_round_id（32hex）、rc_tag（v1.0.0-rc.N）、platform、archive_sha256／artifact_id／required_cases_sha256（64hex）、run_id
    # 驗欄位／型別，原始檔 SHA 由 FrozenFile／產生端封存；與 index／兩平台的核對屬 T14，不在本模組回填

# tools/stage3/proc.py
@dataclass(frozen=True)
class CmdResult:
    rc: int            # timeout 時為 -1
    stdout: str
    stderr: str
    elapsed_s: float
    timed_out: bool
Runner = Callable[..., CmdResult]   # run(argv: Sequence[str], *, env: Mapping[str,str]|None=None, timeout: float|None=None, cwd: Path|None=None) -> CmdResult
def run_cmd(argv: Sequence[str], *, env: Mapping[str, str] | None = None, timeout: float | None = None, cwd: Path | None = None) -> CmdResult
def run_json(run: Runner, argv: Sequence[str], **kw) -> tuple[CmdResult, dict | None]   # stdout 不是 JSON object → None
class ProcHandle(Protocol):
    pid: int
    def poll(self) -> int | None: ...
    def terminate(self) -> None: ...
    def kill(self) -> None: ...
    def wait(self, timeout: float | None = None) -> int: ...
Spawner = Callable[..., ProcHandle]  # spawn(argv, *, env=None, cwd=None) -> ProcHandle
def spawn(argv: Sequence[str], *, env: Mapping[str, str] | None = None, cwd: Path | None = None) -> ProcHandle  # subprocess.Popen，stdout/stderr 導向 cwd 下 spawn-<pid>.log

# tools/stage3/reason_codes.py
REASON_CODES_RESOURCE: tuple[str, str] = ("tools.stage3", "stage3_reason_codes.json")
def load_reason_codes() -> dict[str, dict[str, str]]   # importlib.resources.files("tools.stage3").joinpath(...).read_text()；code -> {"meaning","action"}；zipapp 內亦可讀
class HarnessError(Exception):
    def __init__(self, code: str, detail: str = "") -> None   # code 不在登錄表 → ValueError
    code: str
    detail: str

# tools/stage3/canary_policy.py
QUOTA_FLOOR: Mapping[str, int] = {"active_days": 14, "submits": 5000, "cycles_total": 50}   # OD-10，不可下修
CYCLE_TYPES: tuple[str, ...] = ("handoff_release_attach", "hotplug_reattach", "dut_reboot", "recovery", "human_agent_coexist", "flash", "planned_restart")
MIN_TYPES_WITH_QUOTA: int = 3        # §12.2「不能全部以同一種容易的 Recovery 取代」
ARBITER_CMD_ID_REGEX: str = "^[0-9a-f]{32}$"   # sw_core/arbiter.py:166 uuid4().hex；排除 file_transfer 的 "ft-<8hex>-<suffix>"
@dataclass(frozen=True)
class PlatformQuota:
    active_days: int
    submits: int
    cycles_total: int
    cycles_min_per_type: Mapping[str, int]
    cycles_max_type_share: float       # 每種類型計入 cycles_total 的上限比例（0 < x ≤ 0.5）
    evidence_owner: str | None
    utc_offset_minutes: int
    utc_offset_changes: tuple[tuple[str, int], ...]   # [(from_iso, offset_minutes)]，依 from 升冪；DST 或搬遷時由擁有者於凍結前列出
@dataclass(frozen=True)
class CanaryPolicy:
    status: str                       # "draft" | "frozen"
    frozen_by: str | None
    frozen_at: str | None
    decision_ref: str | None
    platforms: Mapping[str, PlatformQuota]   # 鍵恰為 {"linux","windows"}
    active_day_min_distinct_submits: int
    active_day_min_snapshot_coverage_s: int
    exclude_source_prefixes: tuple[str, ...]
    cmd_id_regex: str                 # 必須等於 ARBITER_CMD_ID_REGEX
    result_poll_max_per_cycle: int    # 每次 collect 最多查幾個新 cmd_id 的 `cmd status`
    collector_interval_s: int
    gap_incident_s: int
    stuck_incident_s: int
    coexist_bucket_s: int
    coexist_cap_per_day: int
    episode_max_gap_factor: int
    recover_cluster_s: int
    post_boot_grace_s: int
    unreachable_incident_polls: int
    reboot_corroboration_s: int       # boot 身分變更須有 ≥ 此秒數的 collector 缺口才算主機重開
    allowed_tx_source_regex: str      # 與 longrun_acceptance.yaml safety 段同語意；Canary 為真實使用，值由擁有者凍結
    resend_window_s: int
    human_replay_min_len: int
    sha256: str                       # 檔案 bytes 的 sha256
def offset_at(quota: PlatformQuota, ts: str) -> int       # utc_offset_changes 中 from ≤ ts 的最後一筆，否則 utc_offset_minutes
def local_date(quota: PlatformQuota, ts: str) -> str      # "YYYY-MM-DD"
def load_policy(path: Path, *, addenda_path: Path | None = None) -> CanaryPolicy
    # 違規 → HarnessError("HARNESS_CANARY_POLICY_INVALID", detail)；addenda_path 給定且 status=="frozen" 時，
    # addenda 檔必須有一列以 f"| {decision_ref} |" 開頭，否則同一錯誤碼（detail "decision_ref not in addenda"）
def assert_frozen_before(policy: CanaryPolicy, first_counted_wall_ts: str) -> None   # 未凍結或 frozen_at > ts → HarnessError("HARNESS_CANARY_POLICY_NOT_FROZEN")
```

`load_policy` 的拒絕規則：任一平台 `active_days`／`submits`／`cycles_total` 低於 `QUOTA_FLOOR`；`cycles_min_per_type` 含 `CYCLE_TYPES` 以外的鍵；`sum(cycles_min_per_type) > cycles_total`；`cycles_min_per_type` 中值 ≥1 的類型少於 `MIN_TYPES_WITH_QUOTA`；`cycles_max_type_share` 不在 `(0, 0.5]`；任一類型的 `cycles_min_per_type[t] > floor(cycles_max_type_share × cycles_total)`；`windows.cycles_min_per_type.flash > 0`（Windows 不適用 `/dev/ttyMCU`）；`cmd_id_regex != ARBITER_CMD_ID_REGEX`；`allowed_tx_source_regex` 無法編譯；`status == "frozen"` 但 `frozen_by`／`frozen_at`／`decision_ref` 任一為 null；`platforms.*.evidence_owner` 在 `frozen` 時為 null；`utc_offset_minutes` 或任一 `utc_offset_changes` 值不在 `-720..840`、`from` 非升冪或為 naive 時間。

**`tests/acceptance/canary_policy.json`（draft 預設值，擁有者可在凍結前修改，凍結後不得改；凍結只經 Task 12 的 `canary policy freeze`）：**

```json
{
  "active_day": {"min_distinct_submits": 20, "min_snapshot_coverage_s": 3600},
  "collector": {"episode_max_gap_factor": 3, "gap_incident_s": 900, "interval_s": 30, "post_boot_grace_s": 300, "reboot_corroboration_s": 60, "result_poll_max_per_cycle": 50, "unreachable_incident_polls": 3},
  "cycles": {"coexist_bucket_s": 600, "coexist_cap_per_day": 5, "recover_cluster_s": 120},
  "decision_ref": null,
  "frozen_at": null,
  "frozen_by": null,
  "incidents": {"stuck_incident_s": 900},
  "platforms": {
    "linux": {"evidence_owner": null, "quotas": {"active_days": 14, "cycles_max_type_share": 0.4, "cycles_min_per_type": {"dut_reboot": 10, "flash": 0, "handoff_release_attach": 10, "hotplug_reattach": 5, "human_agent_coexist": 10, "planned_restart": 0, "recovery": 5}, "cycles_total": 50, "submits": 5000}, "utc_offset_changes": [], "utc_offset_minutes": 480},
    "windows": {"evidence_owner": null, "quotas": {"active_days": 14, "cycles_max_type_share": 0.4, "cycles_min_per_type": {"dut_reboot": 10, "flash": 0, "handoff_release_attach": 10, "hotplug_reattach": 5, "human_agent_coexist": 10, "planned_restart": 0, "recovery": 5}, "cycles_total": 50, "submits": 5000}, "utc_offset_changes": [], "utc_offset_minutes": 480}
  },
  "safety": {"allowed_tx_source_regex": "^(agent:[A-Za-z0-9._:-]+|human:[A-Za-z0-9._:-]+|system|system:[a-z_]+|flash)$", "human_replay_min_len": 8, "resend_window_s": 3600},
  "schema_version": 1,
  "status": "draft",
  "submit_counting": {"cmd_id_regex": "^[0-9a-f]{32}$", "dedup_key": ["host_id", "cmd_id"], "exclude_source_prefixes": ["human:", "system", "flash"], "require_terminal_result": true, "source": "wal_tx_cmd_id"}
}
```

時區以固定 `utc_offset_minutes` 加上預先列出的 `utc_offset_changes` 表達（Windows 的 stdlib `zoneinfo` 沒有 tzdata，不可依賴）；已知限制：未事先列出的 DST／時區變更會把該日紀錄歸到錯誤的本地日期，`canary.md` 須要求擁有者在凍結前列出 Canary 期間的所有變更日。

**`tools/stage3/stage3_reason_codes.json`**：`{"schema_version":1,"codes":{...}}`，每碼 `{"meaning":"…","action":"…"}`，初始集合恰為：`HARNESS_MANIFEST_INVALID`、`HARNESS_MANIFEST_DRIFT`、`HARNESS_RELEASE_UNCONFIRMED`、`HARNESS_DUT_NOT_CLEAN`、`HARNESS_SUITE_INFRA_ERROR`、`HARNESS_COMPARATOR_ERROR`、`HARNESS_BASELINE_INVALID`、`HARNESS_OD09_NOT_FROZEN`、`HARNESS_FAILURE_RETENTION_UNVERIFIED`、`HARNESS_ABORTED`、`HARNESS_ARTIFACT_MISMATCH`、`HARNESS_CASE_SET_INCOMPLETE`、`HARNESS_AUTHORIZATION_MISSING`、`HARNESS_CANARY_POLICY_INVALID`、`HARNESS_CANARY_POLICY_NOT_FROZEN`、`HARNESS_CANARY_POLICY_CHANGED`、`HARNESS_LEDGER_CORRUPT`、`HARNESS_INCIDENT_INVALID_CLOSE`、`HARNESS_EVIDENCE_UNKNOWN_ITEM`、`HARNESS_EVIDENCE_DUPLICATE`、`HARNESS_EVIDENCE_INGEST_INVALID`、`HARNESS_OD09_BASELINE_INVALID`、`HARNESS_OD09_TOO_LATE`、`HARNESS_DRILL_PRECONDITION`、`HARNESS_DRILL_STEP_FAILED`、`HARNESS_DRILL_INCOMPLETE`、`HARNESS_RETIREMENT_NOT_APPROVED`、`HARNESS_RETIREMENT_INCONSISTENT`（28 碼）。

**`tests/acceptance/ab_manifest.schema.json` 欄位**（draft 2020-12，`additionalProperties:false`）。FrozenFile＝`{"path":str,"sha256":64hex}`；FrozenTree＝`{"path":str,"tree_sha256":64hex}`（演算法同 arch §10.1：sorted `"<relpath>\0<sha256>\n"` 的 sha256，排除 `__pycache__`、`*.pyc`）：

| 欄位 | 型別／約束 |
|---|---|
| `schema_version` | const 1 |
| `exit_item_id` | string；Stage 3 必填，對應 frozen stage_exits 中同平台／層的項目；required scope 不取自報告 |
| `candidate_context` | FrozenFile；Stage 3 必填，執行前由 T14 產生並凍結，內含共同 candidate_round_id、rc_tag、該平台 archive_sha256、required_cases_sha256 與 run_id；T3 核對 platform、run_id、required_cases_sha256 及 B 側身分，T6／T5B 傳給原始 runner（R3-01） |
| `run_id` | `^[a-z0-9][a-z0-9._-]{2,63}$` |
| `layer` | enum `l1.5`、`l2`、`l3` |
| `platform` | enum `linux`、`windows` |
| `stage` | enum `1A`、`1B`、`2.1`、`2.2`、`2.3`、`2.4`、`3` |
| `contract_revision` | 40 hex |
| `case_list` | FrozenFile（`tests/acceptance/cases.yaml`） |
| `case_lock` | FrozenFile（`tests/acceptance/cases.lock.json`） |
| `required_cases_lock` | FrozenFile（`tests/acceptance/stage3_required_cases.lock.json`）；Stage 3 必填，其他 stage 為 null；分母取其逐出口／平台的凍結 ID，不重新依可變 family 縮減 |
| `required_case_set` | string，必須是 `cases.lock.json` 的 `sets` 鍵；`stage=="3"` 時必須為 `slice_2.4` |
| `case_ids` | [str]，本 run 執行的案例；Task 3 驗證其涵蓋性 |
| `tools` | (FrozenFile \| FrozenTree) 陣列：至少含 `tools/stage3`（tree）；L1.5 另含 `tools/uart_stdio_bridge`、`func-test`（tree）；L2 含 `regression`（tree）；L3 含 `realhw`（tree） |
| `allowed_differences` | FrozenFile（指向 `contracts/behavior_changes.yaml`） |
| `acceptance` | FrozenFile；`layer=="l3"` 時必填 |
| `profile_files` | FrozenFile 陣列 |
| `seed` | integer ≥0 |
| `platform_settings` | object（原樣記入報告）；Windows 原生 COM 出口另必含 `case_transport_map: FrozenFile` 及 `case_transports: {case_id:{transport,port_id,decision_ref}}`，逐案規則見 T3；其他項不新增此必填條件（R12-01） |
| `dut` | `{"kind": "local-process"\|"docker"\|"physical-substitute"\|"hardware", "transport": "posix-pty"\|"com0com-pair"\|"physical-usb-uart", "com_pair": {"daemon_side":str,"bridge_side":str}\|null, "image": str\|null, "image_digest": str\|null, "boards": [str], "reset_argv": [str], "fingerprint_argv": [str], "expected_fingerprint": {str: regex}}`（`local-process`／`docker` 為 P2 L1.5 模式；`physical-substitute` 為 OD-08 以實體 USB-UART 直連取代 com0com 的 L1.5；`hardware` 為 L2／L3 bench） |
| `authorization` | `{"allow_destructive": bool, "decision_ref": str\|null, "boards": [str]}`；`case_ids` 中任一案例在 `cases.yaml` 為 `destructive: true` 時必填，且 `allow_destructive` 為 true、`decision_ref` 非 null、`boards ⊆ dut.boards`（§11.5） |
| `test_device_allowlist` | [str]；`platform=="windows"` 且 `dut.transport=="com0com-pair"` 時必填且非空（SC-19／OD-11） |
| `sides` | 恰 2 項，`{"label":"A"\|"B","role":"baseline"\|"candidate","bundle_dir":str,"release_manifest":FrozenFile,"cli_exe":str,"daemon_exe":str,"activate_argv":[str],"deactivate_argv":[str]}` |
| `suite` | `{"adapter": "l15_functest"\|"l2_regression"\|"l3_realhw", "timeout_s": number>0, "selftest_report": FrozenFile\|null, "testbed_template": FrozenFile\|null, "realhw_config_template": FrozenFile\|null, "tier": str\|null, "extra_args": [str]}`；adapter 必須與 layer 對應，並依完整 runner 映射承接該層全部來源（Task 5B），不能以 enum 限縮來源 |
| `endpoint` | str \| null；`layer=="l3"` 時必填（明確 endpoint，SC-18 不自動拉起） |
| `release` | `{"timeout_s":number,"poll_s":number,"endpoints":[str],"device_paths":[str],"lock_paths":[str],"device_open_probe":bool,"accept_unreadable_holders":bool}` |
| `reverify` | `{"enabled":bool,"order":["B","A"]}` |
| `failure_retention` | enum `on-demand`；`layer=="l3"` 時必填 |

**`tests/acceptance/stage_exits.json`**：`{"schema_version":3,"items":[...]}`，每項 `{"item_id","stage","platform":"linux"|"windows"|"both","layer","title","spec_ref","owner_blocked":bool,"candidate_longrun":bool,"evidence_kind":str,"required_case_set":str|null,"required_l1_set":str|null,"release_requirement":"required"|"reference","required_families":[str]|null}`。`platform:"both"` 的項目必須兩個平台各自有 SATISFIED 的證據（Task 14）。XFAIL 是否可接受只依 `cases.yaml` 的 `expected: XFAIL`＋`sentinel{issue,signature,expires}`（Task 14），目錄不再手列 `allow_xfail`。`evidence_kind` 依層級固定（Task 14B 的 ingest 種類）：L1→`junit`；L1.5 且 stage≠3→`functest-report`；L2 且 stage≠3→`regression-report`；L3 且 `candidate_longrun:false`、非 A/B→`realhw-report`；`S0-L3-BASELINE-*`、`S1B-L3-MIXED-48H-WINDOWS`、`S24-L3-LRMIXED-48H-*`→`gate-report`；Stage 3 的 L1.5／L2 A/B→`ab-report`；Stage 3 P0＋P1＋remote／native 合併完整報告→`realhw-report`；canary 與 `S3-INCIDENTS-CLOSED`→`canary-report`；hw→`drill-report`；OD-09 兩項→`od09-freeze`；`S0-L15-BRIDGE`→`bridge-selftest`（P2 bridge 自測報告）；perf／supervisor／spike／manual→`manual-procedure`。`required_case_set` 為 L1.5／L2／L3 項所對應的 `cases.lock.json` 集合名（Stage 0→`stage0`；1A→`cli_1A`；1B→`cli_1B`；2.x→`slice_2.x`；3→`slice_2.4`），其餘為 null。`required_l1_set`（R5-F3）**恰在** `layer=="L1"` 時非 null，為 P2 `tests/acceptance/l1_required.lock.json` 的 `sets` 鍵，該 set 對 item 適用的每個平台都必須有非空 `nodeids`（L1 的分母＝事先凍結的 nodeid 清單；`required_case_set` 只覆蓋 `cases.lock.json` 的 L1.5／L2／L3 案例，L1 不得因此沒有分母）：`S0-L1-BC`→`s0_bc`；`S0-L1-WIN-PYTEST`→`s0_win_pytest`；`S1A-L1-BLACKBOX-LINUX`／`-WINDOWS`→`s1a_blackbox`；`S1A-L1-DELEGATION`→`s1a_delegation`；`S1B-L1-20GROUPS`→`s1b_20groups`；`S21-L1-CORE`→`s21_core`；`S3-L1-RELEASE-CONTRACT-LINUX`／`-WINDOWS`→`s3_release_contract`（本計畫 Task 1 以 P2 `regen_lock.py --l1-add-only` 凍結：`selector.paths`＝`["tests/contract_blackbox"]`，linux `markexpr` 為 `"core_portable or posix_only"`、windows 為 `"core_portable or windows_native"`；`selector.argv` 與兩平台完整收集／初次登記命令見 Step 2「原生收集與初次登記」，首次必須明傳含 `argv`、`paths`、`markexpr` 的 selector。於 Task 1 同一紅燈測試 commit 內完成兩平台原生初收集及鎖登記；其後凡新增該 selector 範圍內測試的 Task，亦在自己的同一紅燈 commit add-only 登記，最後 target 前只重收核對）。OD-113 後目錄為下表 65 項（Stage 3 為 11 個必要項＋3 個參考項；工具由資料推導集合，不硬編碼計數）（跨計畫審查補 `S0-SPIKE1-WIN-VCOM`、`S21-PERF-WAL`、`S22-PERF-CONSOLE-ECHO`）（L2 以 38 案例為準，TST-D-1）：


**OD-113 出口角色**：`release_requirement` 對所有項目必填；只有 `S3-CANARY-LINUX`、`S3-CANARY-WINDOWS`、`S3-INCIDENTS-CLOSED` 預設為 `reference`，其他為 `required`。`required_families` 在兩個 `S3-L3-P0P1-REMOTE-*` 固定為 `["P0","P1","remote","WIN"]`（初始展開交集該平台／L3 的案例，承接 native）；其餘 null。`slice_2.4 ∩ layer ∩ platform ∩ 出口固定 family（若指定）` 只用於建立及只增核對分母鎖；Stage 3 實際必要分母取下列鎖中逐出口／平台的 ID 集合，不能因後來重分類 family 而縮減。只排除 OD-113 取消的 `lr-mixed` 長跑義務，不改原鎖、不排除 gap／two_boards／native。

**逐出口案例分母鎖（R4-01；T1 定義及守門，T3 消費）**：現行 `cases.lock.json` 的屬性快照不含 `family`，其 SHA 不能單獨證成 L3 完整分母；另建 `stage3_required_cases.lock.json`，不以後移 target 或凍結工具版本取代保護。

1. 形狀為 `{schema_version:1, seed:{revision,cases:FrozenFile,case_lock:FrozenFile,decision_ref:"OD-113",excluded_case_ids:["lr-mixed"]}, exits:{<item_id>:{<platform>:{required_case_set,layer,case_ids:[str]}}}}`。涵蓋所有 Stage 3 `required_case_set` 非 null 的出口／平台；ID 排序、唯一、非空，欄位及適用平台精確驗證。初版以固定 `59d8c7f1eb7de1ae2a90cefd6df21ce945d695d2` 的 cases／case lock 依出口展開，依 §0.4 靜態種子例外，保存該 revision 的 `tests/acceptance/cases.yaml`、`tests/acceptance/cases.lock.json` 原位元組及 SHA，連同逐檔記錄來源 revision、repo 內路徑與原位元組 SHA256 的公開來源 manifest，作為 evidence_root 下的必要附件（seed 的 FrozenFile 路徑均相對 evidence_root），隨 T1 紅燈 commit 提交。目前沒有其他種子；新增時須在 T1 明列指定 revision 及 repo 內路徑，仍限已追蹤的公開靜態規格。驗證須由 `git show <rev>:<path>` 取得原位元組，確認指定來源、manifest、附件三者 SHA 相符；不得只留 hash、改寫來源位元組或省略分母附件。另驗初始 L3 集合等於該基準 slice_2.4 適用 L3 **全體扣除具名 `lr-mixed`**，不讓 family 篩選漏掉既有案。`win-task-logon-trigger`、`win-task-72h` 等 native 案保留；不把 `longrun_bench` capability 當排除條件。
2. `tools/stage3/required_cases.py` 提供 `required_for_exit(lock, item_id, platform) -> set[str]` 及分母鎖驗證；`--add-only` 只可新增出口／平台／ID。`--check --base <PR-base>` 由 Git 讀取前版鎖，驗所有既有三元組 `(item_id,platform,case_id)` 仍在、seed 與既有出口屬性未改，並以目前 cases／case lock 展開核對；缺 ID、重複、改名、移平台／層／family 使既有 ID 離開展開集合、缺來源快照均失敗，更新命令不寫檔。首個 PR 的 base 無此檔時仍須從固定 seed 完整展開核對，不得任選較小初版。新適用案例必須入鎖，每次亦核對當前 L3 全體扣除具名 `lr-mixed` 與出口分母等值，不能漏掉新 family 或只保留舊集合而忽略新增；CI 每 PR 執行，不能手改鎖後重新取 SHA 繞過。初始基準及排除清單不由更新命令重寫；若要縮減須另筆具名 OD 及獨立審閱，本次沒有此授權。
3. T1 的先紅後綠反例至少含 `test_required_cases_seed_preserves_full_denominator`、`test_required_cases_add_only_rejects_family_reclassification`、`test_required_cases_lock_cannot_drop_existing_id`、`test_required_cases_lock_registers_new_case`。family 反例**只改** `win-task-logon-trigger` 的 family 為其他合法值，既有 case lock 位元組／集合 ID／其餘屬性均不變；`--check`／`--add-only` 仍須拒絕縮分母、更新不落盤。測試以集合比較，不硬編碼案例總數；T1 測試不依賴尚未交付的 T3。純驗證及 in-process CLI 測試留 `test_stage3_contracts.py`，基準內容讀取以注入替身提供，不啟動 Git 子程序；真正啟動 CLI 的 smoke 測試放 `test_stage3_proc.py`（process_rpc），不把它混入 memory_only。
4. T3 manifest 凍結同一份鎖；T5B／T6 與所有必要 native 產生端讀該鎖執行，context／報告記其 `required_cases_sha256`（整份鎖的原位元組 SHA）。T14 兩平台 target 凍結同 SHA 及 evidence_root 內的 `required_cases_lock:FrozenFile` 快照，連 seed 附件回收；T14B 由原始 context 推導同 SHA，驗逐案結果與鎖中該出口／平台集合等值，不能從報告 tiers 或可變 family 重算較小分母。`case_list_sha256` 仍只指原 cases.lock.json，兩個 digest 不混用。
5. target／ingest／item_status／T16 release verify／verify-archive／hosted promote 均以此快照及目前受治理鎖重驗：缺鎖、SHA 不符、較舊鎖漏新增 ID、分母縮小或必要附件不全，均不能 PASS；既有正式 FAIL 的優先及保全規則不變。分母只增後須新共同輪次、重設兩平台 target、全套重跑；不能以新鎖 hash 延用未跑新增案的舊 PASS。hosted 必從 checkout 取得凍結鎖、seed 全附件及來源 manifest，依 §0.4 重驗指定 revision／來源路徑與原位元組 SHA，不讀私有檔案；缺來源 Git 物件亦不得放行。

**靜態種子公開驗收（R11-01；T1 先紅後綠）**：以下列入 `test_stage3_contracts.py`，以注入的來源讀取替身驗純資料規則；實際 `git show`／來源物件讀取的 smoke 放 `test_stage3_proc.py`（process_rpc），並由上述分母鎖 CI 命令驗真實來源。T16 hosted 另以乾淨 checkout 重驗同組正反例。

| 測試名 | 斷言 |
|---|---|
| `test_public_seed_at_designated_revision_accepted` | 指定 revision／repo 內路徑的已追蹤案例種子，原位元組附件、來源 manifest 與 git show 的 SHA 全相符 → 通過；既有規格路徑／命令文字不觸發執行衍生檔拒收，完整分母及兩個來源附件均保留 |
| `test_public_seed_rejects_undesignated_source` | 改用非指定 revision 或未明列路徑，即使該檔已追蹤且自報 SHA 正確仍拒收，不修改分母鎖 |
| `test_public_seed_rejects_sha_mismatch` | 指定來源但附件位元組或 manifest SHA 不符 → 拒收；篡改附件後重算自報 hash 仍不能繞過 git show 的原位元組核對 |
| `test_public_seed_rejects_disguised_runtime_data` | 以合成 WAL／裝置輸出改名為案例種子、宣告指定來源並重算自報 hash → 拒收，不能因種子標記略過來源／內容核對或公開執行原件 |

目錄、manifest schema、T1 分母鎖、T3 required_cases、T14 status、T14B derive 及 T16 hosted 重驗依逐 Task PR 鏈同步此定義。若擁有者因架構／穩定性疑慮要求 Canary 具決定性，須以新 decision_ref 明列對應參考項改為 required，獨立審閱並在 target 前定案；目錄 SHA 凍結於 target（`exit_catalog_sha256`），事後改角色使證據過期，不能發布時臨時忽略 required。結果 enum 完全沿用，不新增 VOID／假 PASS。

| item_id | stage | platform | layer | title | spec_ref | owner_blocked | candidate_longrun | release_requirement | required_families |
|---|---|---|---|---|---|---|---|---|---|
| S0-L1-BC | 0 | both | L1 | BC-01～05 契約與安全案例 | §11.6 | false | false | required | null |
| S0-L1-WIN-PYTEST | 0 | windows | L1 | Windows Python core_portable／windows_native | §11.2 | false | false | required | null |
| S0-L15-BRIDGE | 0 | linux | L1.5 | bridge 獨立自測（Spike 4） | §15.4.3 | false | false | required | null |
| S0-L15-FUNCTEST | 0 | linux | L1.5 | 13 個 func-test 與外部模式 | §15.5 | false | false | required | null |
| S0-WIN-NATIVE-SERIAL | 0 | windows | L1.5 | Windows 原生 serial 路徑（OD-08） | §11.6 | true | false | required | null |
| S0-L2-NONDESTRUCTIVE | 0 | linux | L2 | 全部適用非破壞案例 | §11.6 | true | false | required | null |
| S0-L2-F12-ORACLE | 0 | linux | L2 | F12 WAL oracle 修訂 | §15.10 | true | false | required | null |
| S0-L2-BC02-BC03 | 0 | linux | L2 | BC-02／03 對應案例 | §11.6 | true | false | required | null |
| S0-L3-P0P1 | 0 | linux | L3 | P0＋P1 適用集合 | §11.6 | true | false | required | null |
| S0-L3-BASELINE-LINUX-48H | 0 | linux | L3 | 修正後 Python 48h 基線 | §15.11.5 | true | false | required | null |
| S0-L3-BASELINE-WINDOWS-48H | 0 | windows | L3 | 修正後 Python 48h 基線 | §15.11.5 | true | false | required | null |
| S0-OD09-DEFERRED-FROZEN | 0 | both | gate | OD-09 延後項凍結 | §14.2 | true | false | required | null |
| S0-SPIKE2-WINTASK-72H | 0 | windows | spike | Spike 2：`windows-task` 登入觸發、唯一實例、失敗重啟、`PT0S`、>72h 實際運行與 on-demand 退路 | §13 Spike 2 | true | false | required | null |
| S0-SPIKE1-WIN-VCOM | 0 | windows | spike | Spike 1：com0com 驅動、Secure Boot／HVCI、DUT-side／Console-side pair、原生開埠、控制線隔離（OD-01／OD-08）。OD-15：基本資格已在擁有者 host 通過（見表後註），剩餘項待 P2 Task 18 | §13 Spike 1 | true | false | required | null |
| S0-SPIKE3-WIN-WAL-EDR | 0 | windows | spike | Spike 3：EDR 開啟下 WAL 寫入、rotate、unlink、外部 reader、重建 timeout | §13 Spike 3 | true | false | required | null |
| S1A-L1-BLACKBOX-LINUX | 1A | linux | L1 | Rust CLI→Python daemon 黑箱 | §11.6 | false | false | required | null |
| S1A-L1-BLACKBOX-WINDOWS | 1A | windows | L1 | Rust CLI→Python daemon 黑箱 | §11.6 | false | false | required | null |
| S1A-L1-DELEGATION | 1A | both | L1 | 透明委派 | §4.3 | false | false | required | null |
| S1A-L15-DATAPLANE | 1A | linux | L1.5 | 資料面 L1.5 | §11.6 | false | false | required | null |
| S1A-L2-DATAPLANE | 1A | linux | L2 | 資料面 L2 | §11.6 | true | false | required | null |
| S1A-L3-P0P1 | 1A | linux | L3 | Rust CLI 執行 P0／相關 P1 | §11.6 | true | false | required | null |
| S1B-L1-20GROUPS | 1B | both | L1 | 20 群組承接 | §11.6 | false | false | required | null |
| S1B-L15-INSTALL-ROLLBACK | 1B | linux | L1.5 | 版本閘門、安裝、監管、remote、回滾 | §11.6 | false | false | required | null |
| S1B-PERF | 1B | both | perf | 效能指標 | §1.2 | false | false | required | null |
| S1B-WIN-TASK-SUPERVISE | 1B | windows | supervisor | `windows-task` 監管 | §6.1 | true | false | required | null |
| S1B-L2-FULL | 1B | linux | L2 | Rust CLI pinned 全部適用案例含破壞集 | §11.6 | true | false | required | null |
| S1B-L3-P0P1-REMOTE | 1B | linux | L3 | P0＋P1＋remote | §11.6 | true | false | required | null |
| S1B-L3-MIXED-48H-WINDOWS | 1B | windows | L3 | Rust CLI＋Python daemon 48h | §11.6 | true | true | required | null |
| S1B-ROLLBACK-HW | 1B | both | hw | 實機回滾 | §12.2 | true | false | required | null |
| S21-PERF-WAL | 2.1 | both | perf | Rust WAL S1-W 單筆 p50／p95／p99 與 rotate 最大停頓（06 Task 22 `wal_s1w_perf`） | §1.2 | true | false | required | null |
| S21-L1-CORE | 2.1 | both | L1 | PAL／WAL／Arbiter／Shell 核心 | §11.6 | false | false | required | null |
| S21-L15-SAFETY | 2.1 | linux | L1.5 | 零 TX、部分送出、Drain／Release、獨占 | §11.6 | false | false | required | null |
| S21-NATIVE-SERIAL-LINUX | 2.1 | linux | L1.5 | 原生 serial（實體 UART） | §11.6 | true | false | required | null |
| S21-NATIVE-SERIAL-WINDOWS | 2.1 | windows | L1.5 | 原生 COM | §11.6 | true | false | required | null |
| S21-L2-F1-F2-F3-F4-F12 | 2.1 | linux | L2 | 切片承接清單 | §11.6 | true | false | required | null |
| S21-L3-P0-CORE-P1 | 2.1 | linux | L3 | P0 核心＋WAL／裝置衝突／Recovery P1 | §11.6 | true | false | required | null |
| S22-PERF-CONSOLE-ECHO | 2.2 | both | perf | Console 按鍵至回顯 p50／p99（115200 bps 實體 loopback、500 樣本，07 BLOCKED-OWNER #7） | §1.2 | true | false | required | null |
| S22-L15-CONSOLE | 2.2 | linux | L1.5 | Console 共存、Lease、DeferredBuffer | §11.6 | false | false | required | null |
| S22-WIN-NATIVE-CONSOLE | 2.2 | windows | L1.5 | Windows-native Console | §11.6 | true | false | required | null |
| S22-L2-F5-F6-F8 | 2.2 | linux | L2 | 切片承接清單 | §11.6 | true | false | required | null |
| S22-L3-CONSOLE-P1 | 2.2 | linux | L3 | Console／Lease P1 | §11.6 | true | false | required | null |
| S23-L15-LOGIN-EVENT | 2.3 | linux | L1.5 | Login FSM、Quiet、Event、Stall | §11.6 | false | false | required | null |
| S23-L2-F9-F10-F11 | 2.3 | linux | L2 | 切片承接清單 | §11.6 | true | false | required | null |
| S23-L3-LOGIN-REMOTE | 2.3 | linux | L3 | 登入／Recovery／事件 P1＋remote | §11.6 | true | false | required | null |
| S24-L15-ALL-CONTRACTS-LINUX | 2.4 | linux | L1.5 | 全部凍結契約 | §11.6 | false | false | required | null |
| S24-L15-ALL-CONTRACTS-WINDOWS | 2.4 | windows | L1.5 | 全部凍結契約（原生 COM） | §11.6 | true | false | required | null |
| S24-L2-ALL-38 | 2.4 | linux | L2 | 全部適用 38 案例含 F7 | §11.6 | true | false | required | null |
| S24-P2-1-MCU-FLASH | 2.4 | linux | manual | P2-1 MCU flash 手動程序 | §11.6 | true | false | required | null |
| S24-L3-P0P1-REMOTE | 2.4 | linux | L3 | P0＋P1＋remote | §11.6 | true | false | required | null |
| S24-L3-LRMIXED-48H-LINUX | 2.4 | linux | L3 | Rust daemon 48h `lr-mixed` | §11.6 | true | true | required | null |
| S24-L3-LRMIXED-48H-WINDOWS | 2.4 | windows | L3 | Rust daemon 48h `lr-mixed` | §11.6 | true | true | required | null |
| S3-L1-RELEASE-CONTRACT-LINUX | 3 | linux | L1 | release artifact 完整契約黑箱（`tests/contract_blackbox`） | §11.6 | false | false | required | null |
| S3-L1-RELEASE-CONTRACT-WINDOWS | 3 | windows | L1 | release artifact 完整契約黑箱（Windows 原生） | §11.6 | false | false | required | null |
| S3-L15-RELEASE-AB-LINUX | 3 | linux | L1.5 | release artifact 契約＋L1.5 A/B | §11.6 | false | false | required | null |
| S3-L15-RELEASE-AB-WINDOWS | 3 | windows | L1.5 | release artifact L1.5 A/B（原生 COM，依凍結逐案 transport 驗來源） | §11.6 | true | false | required | null |
| S3-L2-FULL-AB-LINUX | 3 | linux | L2 | 發版前全部適用案例含破壞集 A/B | §11.6 | true | false | required | null |
| S3-L2-AB-WINDOWS | 3 | windows | L2 | Windows 適用案例 A/B | §15.8.4 | true | false | required | null |
| S3-L3-P0P1-REMOTE-LINUX | 3 | linux | L3 | release candidate 的 L3 完整穩定性集合（P0＋P1＋remote） | §11.5 | true | false | required | P0／P1／remote／WIN |
| S3-L3-P0P1-REMOTE-WINDOWS | 3 | windows | L3 | release candidate 的 L3 完整穩定性集合（Windows 適用） | §11.5 | true | false | required | P0／P1／remote／WIN |
| S3-CANARY-LINUX | 3 | linux | canary | 選配參考：14 日／5,000／50 | §12.2 | true | false | reference | null |
| S3-CANARY-WINDOWS | 3 | windows | canary | 選配參考：14 日／5,000／50 | §12.2 | true | false | reference | null |
| S3-ROLLBACK-LINUX | 3 | linux | hw | 實機回滾演練 | §12.1 | true | false | required | null |
| S3-ROLLBACK-WINDOWS | 3 | windows | hw | 實機回滾演練 | §12.1 | true | false | required | null |
| S3-INCIDENTS-CLOSED | 3 | both | gate | 選配參考：帳本事故結案（產品／安全 FAIL 仍保留） | §12.2 | true | false | reference | null |
| S3-OD09-ALL-FROZEN | 3 | both | gate | OD-09 既有凍結與歷史候選時序核對（不新增長跑） | §14.2 | true | false | required | null |

**OD-15 註（表格資料不變，`owner_blocked` 照舊為 `true`）**：
- `S0-SPIKE1-WIN-VCOM`：基本資格已在擁有者 host 通過——com0com 3.0.0.0 簽章 zip md5 `a07aa80024cca837dacc75d3573285ff` 與 SourceForge 一致、安裝程式 Authenticode Valid（CyberCircuits，COMODO timestamp）、Windows 10.0.26200、HVCI 執行中、Secure Boot 關閉；pair `CNCA0=COM20`（serialwrap 端）／`CNCB0=COM21`（bridge 端）；256-byte 全值域 A→B 相等、B→A 正常、COM20 第二次開啟被拒（`ERROR_ACCESS_DENIED`）、關閉後重開正常。證據在擁有者 host 的 `b-log` 下 `rust-refactor/spike1/`。剩餘項（控制線隔離、Console-side pair、peer-close 語意）由 P2 Task 18 以 COM20／COM21 執行；全部完成並經 Task 14B 以 `manual-procedure` ingest 前，本項不得 SATISFIED。
- `S0-SPIKE2-WINTASK-72H`、`S1B-WIN-TASK-SUPERVISE` 的 Windows `windows-task` >72h 運行證據來自 P2 Task 18 在擁有者 Windows host 以隔離名稱（`serialwrap-throwaway-<run_id>`）與隔離目錄執行的 throwaway 排程工作（Linux docker 無法承載 Task Scheduler），報告 `evidence_layer: "host-throwaway"`；可作為 spike／supervisor 項的 `manual-procedure` 證據，但不得充當 L2／L3／bench 長跑或 `hw` 回滾演練證據。
- Linux 監管 >72h（`systemd-user`／`systemd-system`）與 48h 長跑的 docker 執行（P2 Task 17 `run-supervision.sh`／`run-longrun.sh`）屬 L1.5，只作為前置訊號，不能滿足 `S0-L3-BASELINE-*`、`*-48H-*` 等 L3 項（這些仍需 OD-10 bench）。

**`packaging/python_daemon_retirement.json`（初始值）：**

```json
{"approved_at": null, "approved_by": null, "decision_ref": null, "effective_bundle_version": null, "evidence_index": "docs/rust-refactor/evidence/index.json", "evidence_index_sha256": null, "retired": false, "schema_version": 2, "stage3_candidate_round_id": null, "stage3_target_artifact_ids": {"linux": null, "windows": null}}
```

核准與 hash 只存在這個檔案；Stage 3 bundle 的 manifest 只帶靜態標記 `retirement: {"python_daemon": "removed"}`（Task 16），因此受測 bundle 在核准前後位元組不變。

**帳本紀錄型別（`canary_ledger_record.schema.json`，以 `type` 區分的 `oneOf`；每筆皆含 `type`、`record_id`、`host_id`、`platform` 及 nullable 的 `candidate_round_id`／`archive_sha256`／`context_sha256`（正式 S3 採計時須非 null，來源為 T9 執行前封存的 context），其餘欄位如下，`additionalProperties:false`）：**

| type | 產生者 | 欄位（除共同欄位外） |
|---|---|---|
| `snapshot` | Task 9 | `t_wall`、`boot_id`（str\|null）、`daemon_ok`、`daemon_pid`、`daemon_version`、`daemon_exe_sha256`（str\|null）、`artifact_id`（str\|null）、`artifact_check`（`"verified"`\|`"cli_mismatch"`\|`"daemon_mismatch"`\|`"version_mismatch"`\|`"tree_invalid"`\|`"unresolved"`）、`bundle_tree_sha256`（64hex\|null）、`runtime_tree_sha256`（64hex\|null；兩者為 collector 對實際部署 bundle 目錄重算的內容指紋，`artifact_check=="verified"` 時必為非 null，R4-F1）、`bundle_version`、`daemon_implementation`、`wal_dir`、`wal_healthy`、`multi_open`、`sessions`（`[{com,state,bridge_generation,boot_quiet_remaining_s,ready_reconfirm_pending,ready_reconfirm_failed,command_capable,platform,profile,last_error,last_ready_at}]`）、`error`（str\|null） |
| `submit` | Task 9 | `cmd_id`（符合 `cmd_id_regex`）、`com`、`source`、`wall_ts`、`seq`、`wal_file` |
| `submit_result` | Task 9 | `cmd_id`、`status`（`"done"`\|`"error"`\|`"timeout"`\|`"unknown"`）、`error_code`（str\|null）、`t_wall` |
| `wal_signal` | Task 9 | `kind`（Task 8 `WalSignal.kind`）、`com`、`wall_ts`、`seq`、`source`、`detail`（object，不含 payload） |
| `harvest_anomaly` | Task 9 | `detail`（Task 8 anomaly 字串）、`t_wall` |
| `note` | Task 11 | `kind`（`planned_restart`\|`planned_downtime`）、`from`、`to`、`reason`、`author`、`t_wall` |
| `incident_open` | Task 11 | `incident_id`、`kind`、`artifact_id`、`opened_at`、`detected_by`（`"manual"`；自動事故不寫紀錄、每次重算）、`summary`、`evidence`（[str]） |
| `incident_close` | Task 11 | `incident_id`、`resolution`、`issue_ref`（str\|null）、`note`、`closed_by`、`closed_at` |
| `carryover` | Task 12 | `from_artifact`、`to_artifact`、`counters`（`["submits"\|"cycles"]`）、`approved_by`、`decision_ref`、`approved_at` |
| `policy_ref` | Task 9 | `policy_sha256`、`status`、`frozen_at`、`decision_ref`、`collector_revision`（zipapp 的 sha256，或 repo 執行時 `git rev-parse HEAD`）、`t_wall` |

**Steps:**

- [ ] **Step 1：寫失敗測試**（agy）

`tests/test_stage3_contracts.py`：

```python
from __future__ import annotations

import json
import re
from pathlib import Path

import jsonschema
import pytest

ROOT = Path(__file__).resolve().parents[1]
ACC = ROOT / "tests" / "acceptance"

pytestmark = [pytest.mark.core_portable, pytest.mark.memory_only]


def _load(p: Path):
    return json.loads(p.read_text(encoding="utf-8"))


@pytest.mark.parametrize("schema,example", [
    ("ab_manifest.schema.json", "examples/ab_manifest.l15.example.json"),
    ("ab_manifest.schema.json", "examples/ab_manifest.l2.example.json"),
    ("ab_manifest.schema.json", "examples/ab_manifest.l3.example.json"),
    ("canary_policy.schema.json", "canary_policy.json"),
    ("stage3_evidence_index.schema.json", "../../docs/rust-refactor/evidence/index.json"),
])
def test_example_validates(schema, example):
    jsonschema.validate(_load(ACC / example), _load(ACC / schema))


def test_ledger_example_records_validate():
    schema = _load(ACC / "canary_ledger_record.schema.json")
    lines = (ACC / "examples" / "canary_records.example.ndjson").read_text(encoding="utf-8").splitlines()
    kinds = set()
    for line in lines:
        rec = json.loads(line)
        jsonschema.validate(rec, schema)
        kinds.add(rec["type"])
    assert kinds == {"snapshot", "submit", "submit_result", "wal_signal", "harvest_anomaly", "note",
                     "incident_open", "incident_close", "carryover", "policy_ref"}
    assert not any("payload_b64" in line for line in lines)


@pytest.mark.parametrize("name", ["ab_manifest", "canary_policy", "canary_ledger_record", "stage3_evidence_index",
                                  "legacy_obligations_scope", "legacy_obligations_resolutions"])
def test_new_schemas_have_schema_and_id(name):
    doc = _load(ACC / f"{name}.schema.json")
    assert doc["$schema"] == "https://json-schema.org/draft/2020-12/schema"
    assert doc["$id"] == f"https://serialwrap.local/schemas/{name}"


def test_canary_policy_draft_keeps_od10_floor():
    pol = _load(ACC / "canary_policy.json")
    assert pol["status"] == "draft" and pol["frozen_at"] is None and pol["frozen_by"] is None
    for plat in ("linux", "windows"):
        q = pol["platforms"][plat]["quotas"]
        assert (q["active_days"], q["submits"], q["cycles_total"]) == (14, 5000, 50)
        assert sum(q["cycles_min_per_type"].values()) <= q["cycles_total"]
        assert sum(1 for v in q["cycles_min_per_type"].values() if v >= 1) >= 3
        assert 0 < q["cycles_max_type_share"] <= 0.5
    assert pol["platforms"]["windows"]["quotas"]["cycles_min_per_type"]["flash"] == 0
    assert pol["submit_counting"]["cmd_id_regex"] == "^[0-9a-f]{32}$"


def test_stage_exit_catalog_shape():
    items = _load(ACC / "stage_exits.json")["items"]
    ids = [i["item_id"] for i in items]
    assert ids and len(ids) == len(set(ids))
    assert not any(i["stage"] == "3" and i["candidate_longrun"] for i in items)
    assert {i["stage"] for i in items} == {"0", "1A", "1B", "2.1", "2.2", "2.3", "2.4", "3"}
    assert {i["item_id"] for i in items if i["candidate_longrun"]} == {
        "S1B-L3-MIXED-48H-WINDOWS", "S24-L3-LRMIXED-48H-LINUX", "S24-L3-LRMIXED-48H-WINDOWS"}
    assert {i["item_id"] for i in items if i["release_requirement"] == "reference"} == {
        "S3-CANARY-LINUX", "S3-CANARY-WINDOWS", "S3-INCIDENTS-CLOSED"}
    for i in items:
        if i["layer"] in ("L2", "L3", "hw", "canary", "manual", "supervisor", "spike"):
            assert i["owner_blocked"] is True, i["item_id"]
        assert "allow_xfail" not in i
        assert i["evidence_kind"] in ("junit", "functest-report", "bridge-selftest", "regression-report", "realhw-report",
                                      "gate-report", "ab-report", "canary-report", "drill-report", "od09-freeze",
                                      "manual-procedure"), i["item_id"]
    assert {i["item_id"] for i in items if i["stage"] == "3" and i["layer"] == "L3"} >= {
        "S3-L3-P0P1-REMOTE-LINUX", "S3-L3-P0P1-REMOTE-WINDOWS"}
    assert {"S0-SPIKE2-WINTASK-72H", "S0-SPIKE3-WIN-WAL-EDR"} <= set(ids)


def test_l1_items_have_frozen_nodeid_sets():   # R5-F3，failing-first：L1 出口必須有事先凍結的 nodeid 分母
    doc = _load(ACC / "stage_exits.json")
    assert doc["schema_version"] == 3
    lock = _load(ACC / "l1_required.lock.json")["sets"]
    for i in doc["items"]:
        if i["layer"] != "L1":
            assert i["required_l1_set"] is None, i["item_id"]
            continue
        sid = i["required_l1_set"]
        assert sid in lock, i["item_id"]
        plats = ("linux", "windows") if i["platform"] == "both" else (i["platform"],)
        for p in plats:
            ids = lock[sid][p]["nodeids"]
            assert ids and ids == sorted(set(ids)), (i["item_id"], p)
    assert {i["item_id"]: i["required_l1_set"] for i in doc["items"] if i["stage"] == "3" and i["layer"] == "L1"} == {
        "S3-L1-RELEASE-CONTRACT-LINUX": "s3_release_contract", "S3-L1-RELEASE-CONTRACT-WINDOWS": "s3_release_contract"}
    assert all(n.startswith("tests/contract_blackbox/") for p in ("linux", "windows")
               for n in lock["s3_release_contract"][p]["nodeids"])


def test_reason_codes_cover_sources_and_do_not_collide():
    reg = _load(ROOT / "tools" / "stage3" / "stage3_reason_codes.json")["codes"]
    used: set[str] = set()
    for p in (ROOT / "tools" / "stage3").rglob("*.py"):
        used |= set(re.findall(r"HARNESS_[A-Z0-9_]+", p.read_text(encoding="utf-8")))
    assert used <= set(reg), sorted(used - set(reg))
    product = (ROOT / "contracts" / "error_codes.yaml").read_text(encoding="utf-8")
    for code, desc in reg.items():
        assert code.startswith("HARNESS_") and code not in product
        assert desc["meaning"] and desc["action"]


def test_retirement_switch_default_off():
    r = _load(ROOT / "packaging" / "python_daemon_retirement.json")
    assert r["retired"] is False
    assert r["evidence_index"] == "docs/rust-refactor/evidence/index.json"
    assert r["stage3_target_artifact_ids"] == {"linux": None, "windows": None}
    assert r["stage3_candidate_round_id"] is None
```

另加 `test_candidate_context_fields`：以 T1 自有合法 context 驗精確欄位集合（含 required_cases_sha256）、ID／SHA／平台／run_id 型別及缺欄拒絕；不依賴 T14。

另加 `test_legacy_obligation_schemas`：T1 以本測試檔自有最小資料 fixture 驗 scope／resolutions 的正向與缺來源、缺核定引用、未知 method、人工 result:PASS 的拒絕；不 import 尚未交付的 T14 fakes。跨檔 hash／覆蓋／具名核定及重複 key 的語意檢查由 T14 驗收。

`tests/test_stage3_base.py` 測試表（每列一個 test function）：

| 測試名 | 斷言 |
|---|---|
| `test_dumps_compact_stable` | `jsonio.dumps_compact({"b":1,"a":"中"}) == '{"a":"中","b":1}'` |
| `test_dumps_report_trailing_newline` | `jsonio.dumps_report({}).endswith("\n")` 且 `json.loads` 成功 |
| `test_parse_iso_rejects_naive` | `pytest.raises(ValueError)`：`parse_iso("2026-11-02T01:00:00")` |
| `test_parse_iso_accepts_z` | `parse_iso("2026-11-02T01:00:00Z") == parse_iso("2026-11-02T01:00:00+00:00")` |
| `test_read_ndjson_reports_malformed` | 檔內三行（合法、`{bad`、合法）→ `(len(recs), bad) == (2, [2])` |
| `test_record_id_ignores_own_field` | `record_id({"a":1}) == record_id({"a":1,"record_id":"x"})`，長度 20 |
| `test_atomic_write_replaces` | 寫兩次後內容為第二次，目錄內無 `*.tmp` 殘留 |
| `test_run_json_non_object` | 以本檔自有 Runner 替身提供 stdout `"[1]"`（不啟動子程序）→ 第二個回傳值為 `None` |
| `test_harness_error_unknown_code` | `pytest.raises(ValueError)`：`HarnessError("HARNESS_NOPE")` |
| `test_load_policy_rejects_floor` | 把 linux `submits` 改 4999 → `HarnessError`，`.code == "HARNESS_CANARY_POLICY_INVALID"` |
| `test_load_policy_rejects_windows_flash` | windows `flash: 1` → 同上 |
| `test_load_policy_rejects_frozen_without_owner` | `status:"frozen"`、`frozen_by:null` → 同上 |
| `test_load_policy_rejects_single_type_quota` | 只有 `recovery` 的 min ≥1 → 同上（`MIN_TYPES_WITH_QUOTA`） |
| `test_load_policy_rejects_share_above_half` | `cycles_max_type_share: 0.6` → 同上 |
| `test_load_policy_rejects_other_cmd_id_regex` | `cmd_id_regex: ".*"` → 同上 |
| `test_load_policy_requires_decision_in_addenda` | frozen policy、`addenda_path` 檔無該 `decision_ref` 列 → 同上；有該列 → 成功；`addenda_path=None` → 成功 |
| `test_local_date_uses_offset_changes` | `utc_offset_changes=[["2026-11-03T00:00:00+00:00", 0]]`、預設 480：`2026-11-02T17:00:00+00:00` → `2026-11-03`；`2026-11-03T17:00:00+00:00` → `2026-11-03` |
| `test_reason_codes_loaded_via_resources` | monkeypatch 工作目錄到 `tmp_path` 後 `load_reason_codes()` 仍成功（不依賴 repo 相對路徑） |
| `test_assert_frozen_before_draft` | draft policy → `.code == "HARNESS_CANARY_POLICY_NOT_FROZEN"` |
| `test_assert_frozen_before_late` | `frozen_at` 晚於 `first_counted_wall_ts` → 同上；早於 → 不丟例外 |

`tests/test_stage3_proc.py`（模組層 `pytestmark = [pytest.mark.core_portable, pytest.mark.process_rpc]`）承接 `test_run_cmd_timeout`：`run_cmd([sys.executable,"-c","import time;time.sleep(5)"], timeout=0.2)` → `rc == -1 and timed_out`；保留真實 timeout／子程序收尾驗證，不以 mock 取代。base 檔只留純記憶體／暫存檔與替身測試。

`tests/test_stage3_consumes.py`（前置 Phase 介面守門）：

```python
from __future__ import annotations

import dataclasses
import json
from pathlib import Path

import pytest

ROOT = Path(__file__).resolve().parents[1]
DEFERRED = ("resources", "min_effective_load", "comparison_uncertainty")
P2_DEFERRED_FIELDS = {   # P2 Task 15「延後項讀寫契約」逐字；P2 Task 16 realhw.acceptance.od09_freeze.PER_PLATFORM_FIELDS 必須相等（test_p2_od09_freeze_api）
    "resources": ("rss_peak_kb", "rss_steady_kb", "rss_slope_kb_per_h"),
    "min_effective_load": ("min_completed_per_board_source", "max_idle_gap_s"),
    "comparison_uncertainty": ("error_rate_abs_tolerance", "throughput_ratio_tolerance", "stuck_s_tolerance", "max_reruns"),
}

pytestmark = [pytest.mark.core_portable, pytest.mark.memory_only]


def test_p2_gate_api():
    from realhw.acceptance import gate
    assert [f.name for f in dataclasses.fields(gate.GateInputs)] == [
        "report_dir", "case_dir", "acceptance_path", "platform", "mode", "observer_path", "wal_dir", "baseline_gate_path", "excl_evidence_path"]
    assert dataclasses.fields(gate.GateInputs)[-1].default is None
    inputs = gate.GateInputs(Path("report"), Path("cases"), Path("acceptance.yaml"), "windows", "candidate", None, None, None)
    assert inputs.excl_evidence_path is None
    assert dataclasses.replace(inputs, excl_evidence_path=Path("excl")).excl_evidence_path == Path("excl")
    # None 是介面預設值；Windows candidate 的必要獨占證據仍須提供 excl/，不代表可省略驗收。
    assert callable(gate.evaluate) and callable(gate.main)
    assert gate.RESULTS == ("PASS", "FAIL", "INSUFFICIENT_EVIDENCE", "BLOCKED", "NOT_APPLICABLE_BASELINE")
    doc, meta = gate.load_acceptance(ROOT / "realhw" / "acceptance" / "longrun_acceptance.yaml")
    assert {"path", "revision", "sha256"} <= set(meta)


def test_p2_acceptance_deferred_and_workload_keys():
    import yaml
    doc = yaml.safe_load((ROOT / "realhw" / "acceptance" / "longrun_acceptance.yaml").read_text(encoding="utf-8"))
    assert "revision" in doc
    assert {"min_continuous_duration_s", "snapshot_interval_s", "max_observation_gap_factor", "engine_files"} <= set(doc["workload"])
    for k in DEFERRED:
        assert doc["thresholds"][k]["status"] in ("deferred", "frozen")
        # OD-09 延後項讀寫契約（P2 Task 15）：數值只在 per_platform.<os> 之下，欄位名即 P2 Task 16 freeze 的寫入介面
        assert set(doc["thresholds"][k]["per_platform"]) == {"linux", "windows"}
        for os_name in ("linux", "windows"):
            assert set(doc["thresholds"][k]["per_platform"][os_name]) == set(P2_DEFERRED_FIELDS[k])
        assert not (set(doc["thresholds"][k]) & {f for fs in P2_DEFERRED_FIELDS.values() for f in fs})   # 無直接掛在 key 下的數值欄位
        assert not ({"tolerance", "rerun_rule", "deferred"} & set(doc["thresholds"][k]))
    assert "deferred" not in doc and "deferred" not in doc["thresholds"]


def test_p2_od09_freeze_api():
    # R4-F2：OD-09 延後項的唯一寫入者是 P2 Task 16（Stage 0），本計畫只消費
    from realhw.acceptance import od09_freeze
    assert {k: tuple(v) for k, v in od09_freeze.PER_PLATFORM_FIELDS.items()} == P2_DEFERRED_FIELDS
    assert od09_freeze.DEFERRED_KEYS == DEFERRED
    for name in ("check_frozen_before", "register_candidate_start", "freeze", "propose"):
        assert callable(getattr(od09_freeze, name))
    assert od09_freeze.LEDGER_PATH == ROOT / "realhw" / "acceptance" / "candidate_longrun_starts.ndjson"
    assert (ROOT / "docs" / "rust-refactor" / "owner-decisions-addenda.md").is_file()             # P2 Task 16 建立
    assert (ROOT / "docs" / "rust-refactor" / "procedures" / "od09-deferred-freeze.md").is_file()  # P2 Task 16 建立
    assert not (ROOT / "tools" / "stage3" / "od09_freeze.py").exists()


def test_p2_cases_yaml_and_lock():
    import yaml
    cases = yaml.safe_load((ROOT / "tests" / "acceptance" / "cases.yaml").read_text(encoding="utf-8"))
    assert len(cases["invariant_ids"]) == 6
    assert {"case_id", "invariants", "destructive", "expected", "sentinel", "necessity", "layer", "platforms"} <= set(cases["cases"][0])
    lock = json.loads((ROOT / "tests" / "acceptance" / "cases.lock.json").read_text(encoding="utf-8"))
    assert "slice_2.4" in lock["sets"]


def test_p0_behavior_changes_scope():
    import yaml
    doc = yaml.safe_load((ROOT / "contracts" / "behavior_changes.yaml").read_text(encoding="utf-8"))
    entries = doc["changes"] if isinstance(doc, dict) else doc
    assert entries and all(e["scope"] in ("both", "rust_only", "python_when_manifest_present") for e in entries)
    assert all(e["ab_participation"] == ("diff" if e["scope"] == "both" else "absolute_only") for e in entries)


def test_p0_markers_on_stage3_files():
    import ast
    platform = {"core_portable", "posix_only", "windows_native"}
    for p in (ROOT / "tests").glob("test_stage3_*.py"):
        names = {n.attr for n in ast.walk(ast.parse(p.read_text(encoding="utf-8"))) if isinstance(n, ast.Attribute)}
        assert names & platform, p.name   # 平台 marker 細部規則由 P0 tests/test_resource_markers.py 稽核
    assert not (ROOT / "tests" / "platform_resources.yaml").exists()   # P2 03 Task 13：不建此檔
```

- [ ] **Step 2：執行並確認紅燈**

Run: `python3 -m pytest -q tests/test_stage3_contracts.py tests/test_stage3_base.py tests/test_stage3_consumes.py tests/test_stage3_proc.py`
Expected: FAIL（`FileNotFoundError` 指向 `tests/acceptance/*.json`、`ModuleNotFoundError: No module named 'tools.stage3'`）。`test_stage3_consumes.py` 在 P0／P2 已合併時應只因本計畫檔案缺失而紅；若因 P2 介面不符而紅，依 §0 規則改本計畫消費端。

**原生收集與初次登記（R5-01）**：以下命令皆從工具 checkout 根目錄執行。編排者以 Linux 原生收集：

```bash
python3 -m pytest --collect-only -q tests/contract_blackbox -m "core_portable or posix_only" > s3-release-contract-linux.collect.txt
```

a250113 以 Windows 原生命令提示字元收集，不以 WSL 代替：

```bat
py -3.12 -m pytest --collect-only -q tests/contract_blackbox -m "core_portable or windows_native" > s3-release-contract-windows.collect.txt
```

兩平台 collection 均須 rc＝0、非空且無重複 nodeid，回傳收集檔、下列同平台 selector、平台與來源 SHA。gb10 回收後在同一工具 checkout 以 bash 依序執行兩個初次登記命令；`--argv-json`、`--paths-json`、`--markexpr` 合成完整 selector，不可在新增集合／平台時省略：

```bash
python3 tests/acceptance/regen_lock.py --l1-add-only --set s3_release_contract --platform linux --collect s3-release-contract-linux.collect.txt --argv-json '["-q","tests/contract_blackbox","-m","core_portable or posix_only"]' --paths-json '["tests/contract_blackbox"]' --markexpr "core_portable or posix_only"
python3 tests/acceptance/regen_lock.py --l1-add-only --set s3_release_contract --platform windows --collect s3-release-contract-windows.collect.txt --argv-json '["-q","tests/contract_blackbox","-m","core_portable or windows_native"]' --paths-json '["tests/contract_blackbox"]' --markexpr "core_portable or windows_native"
```

`selector.argv` 記正式執行的 pytest 引數：收集命令去掉專用的 `--collect-only` 與輸出重新導向後，pytest 引數的內容與順序須完全相同；不含 Python／pytest 程式入口。正式出口亦按該 argv 執行，只允許 P2 judge 既有的輸出路徑正規化，不能把 `--collect-only` 鎖進正式 selector 或省略 `-q` 後換命令。`selector.paths` 與 `markexpr` 分別為行內提供的路徑陣列及同平台表達式。

**紅燈 commit 前必要步驟（R4-04／R5-01）**：確認上述兩平台登記均 rc＝0、鎖中各自有完整 selector 與非空 nodeids，將原生收集／selector／來源紀錄、L1 鎖更新、T1 新測試、案例分母初版鎖及其 seed 附件一同提交紅燈 commit，才可進 Step 3。後續 Task 若新增該 selector 範圍測試，亦須先回收兩平台收集並在自己的紅燈 commit add-only 登記；只有鎖中已存在的同一集合／平台才可省略 selector，且正式執行仍須逐字沿用鎖中定義。審查逐 commit 核對，不能以最後收集發現「目前非空」當作未刪案的證明。收集／登記若發現既有 nodeid 消失、改名或 selector 被換掉，維持阻擋並保留差異。

- [ ] **Step 3：實作**（haiku）

依上方 Interfaces 與 JSON 內容建立全部檔案。`proc.run_cmd` 以 `subprocess.run(capture_output=True, encoding="utf-8", errors="replace")`；`TimeoutExpired` → `CmdResult(rc=-1, stdout=exc.stdout or "", stderr=exc.stderr or "", elapsed_s=…, timed_out=True)`。`jsonio.append_ndjson` 在 Windows 也需 `os.fsync`。`reason_codes.load_reason_codes` 以 `functools.lru_cache` 讀一次。`canary_records.example.ndjson` 每種 `type` 至少一行，`record_id` 以 `jsonio.record_id` 計算後寫入。`canary_ledger_record.schema.json` 依上方「帳本紀錄型別」表；`stage3_evidence_index.schema.json` 依 Task 14 的 `EvidenceEntry` 與 target 形狀（`stage_targets[stage][platform]`）。依 R4-01 交付分母鎖檢查及 CI 接線：初版 seed／逐出口 ID、只增與單改 family 反例須先紅後綠；T3／T14／T14B／T16 的串接由各自 Task 自有 fixture 承接。本 Task 四個測試檔依上述分工帶 `pytestmark`；Run 綠燈時一併執行 `tests/test_resource_markers.py`，不得漏標、混用 memory_only 或以改平台縮分母。

- [ ] **Step 4：執行並確認綠燈**

Run: `python3 -m pytest -q tests/test_stage3_contracts.py tests/test_stage3_base.py tests/test_stage3_consumes.py tests/test_stage3_proc.py`
Expected: PASS；另跑 `python3 -m pytest -q tests/test_resource_markers.py` → PASS（R3-04）。

**CI 接線驗收（R5-02，T1 必備）**：`.github/workflows/tests.yml` 須隨本 Task 實作 commit 提交；在每個 PR 的更新檢查中，實際執行 `python3 -m tools.stage3.required_cases --check --base "${{ github.event.pull_request.base.sha }}"`，checkout 必須取得該 base 及 T1 指定種子 revision 的 Git 物件。不得改用 HEAD／任意固定 SHA 當 PR base，不以本機綠燈代替 workflow 執行；沿用 L1 鎖守門的 `!cancelled()` 原則，即使其他測試步驟失敗仍執行，檢查非零必使 CI 失敗，不用 `continue-on-error` 吞掉。T1 PR 附該步驟實際命令、base SHA 與成功紀錄；首個 PR 的 base 沒有分母鎖時，仍須完成固定 seed 及來源附件的完整核對。CI 同步以實際 `git show <rev>:<path>` 驗指定種子來源及 manifest／附件 SHA，不能只信附件自報 hash。保留 Step 1 的種子正反向、family 單改／既有 ID 刪除拒絕及新增案例入鎖反例，不能為 CI 通過放寬分母。

- [ ] **Step 5：commit**

```bash
git add tools/__init__.py tools/stage3/ .github/workflows/tests.yml tests/acceptance/ docs/rust-refactor/evidence/index.json packaging/python_daemon_retirement.json tests/test_stage3_contracts.py tests/test_stage3_base.py tests/test_stage3_consumes.py tests/test_stage3_proc.py changelog.d/rust-p9-01-stage3-contracts.md
git commit -m "feat(stage3): 新增 Stage 3 契約檔、schema 與基礎模組" -m "Co-authored-by: Copilot <223556219+Copilot@users.noreply.github.com>"
```

Fragment 內容：

```markdown
---
type: feat
scope: stage3
---
新增 Stage 3 前置工具的契約檔：A/B manifest、Canary policy（draft，OD-10 配額下限不可下修）與帳本紀錄 schema、Stage 0～3 出口項目錄（OD-113 新定義，必要／參考角色分離）、證據索引、`HARNESS_*` 原因碼登錄表與 Python daemon 退役開關（預設關閉）。
```

---

## Task 2：共用基礎測試替身（`tests/stage3_fakes.py`）

**共同輪次 fixture（R3-01）**：本 Task 的 Stage 3 manifest／runner 報告替身，先用 T1 context 型別建立自有固定合法資料及原始來源關聯，不 import 尚未交付的 T14。T3 的 schema／B 側身分反例因此可獨立轉綠；T14 的 fakes_evidence 再以真正 begin_candidate_round／兩平台 target 建立正式索引與 context，T14B／T16 正向 fixture 延用該共同輪次鏈。

**測試責任：** gb10 的 Claude session（先提交紅燈測試）
**實作責任：** gb10 的 Claude session；terra 獨立審查一至兩輪，重型／原生執行交編排者或 a250113
**Changelog fragment:** `changelog.d/rust-p9-02-stage3-fakes.md`
**BLOCKED-OWNER:** 無（純 L1）。

本 Task 屬測試基礎設施，先提交自己的紅燈測試，再移植基礎替身至全綠；不採跨 Task 的舊兩輪批次。只放多個 Task 共用、且只依賴 Task 1 模組及既有 P2 歷史資料 helper 的**基礎**替身；各 Task 專屬替身與其測試放在該 Task 自己的 `tests/fakes_<主題>.py`，隨該 Task 一起寫、一起 commit（`fakes_ab_diff.py`＝Task 7B、`fakes_suites.py`＝Task 5B、`fakes_canary.py`＝Task 12、`fakes_drill.py`＝Task 13、`fakes_evidence.py`＝Task 14、`fakes_od09.py`＝P2 Task 16（本計畫只沿用，不修改）、`fakes_retirement.py`＝Task 16）。替身不得 import `sw_core`，也不得 import 尚未存在的 `tools.stage3` 模組（例如 `FakeProbe` 只以 duck typing 實作 Task 4 的 `ReleaseProbe` 方法集合，符合性由 Task 4 的測試斷言）。替身檔名不以 `test_` 開頭，不需依 P0 T14 在測試檔頭寫 `pytestmark`。

**OD-113 fixture 增量（M1）**：基礎替身新增 `rc_archive(bundle_dir)`，用 stdlib 產生與 T16 佈局契約相同、可重現的最小安全 archive（固定時間／排序），不 import 尚未交付的 retirement。T14 的 Stage 3 target fixture 一律傳 archive、catalog SHA，T16 再以實際 pack 驗 helper 的期望。fakes 不以 hash stub 假造內容，保留同 manifest／不同 tree 及不同 archive 的負向案例。

**R4-01 fixture 增量**：所有 Stage 3 正向 fixture 先建立 T1 的完整逐出口分母鎖及 seed 附件，T3 manifest、T14 target、原始 context／報告與 entry 使用同一 `required_cases_sha256`。T1 的純資料測試不 import T3，T2 只用已交付的 T1 helper；T14 及 T16 各自 fixture 補相同資料，不因新必填欄位缺漏而遮掉既有 tree／輪次反例。

**Files:**
- Create: `tests/stage3_fakes.py`
- Marker（P0 T14 檔內 `pytestmark`，非 YAML 登錄）：（`test_stage3_fakes.py: {class: core_portable, resources: [memory_only]}`）
- Test: `tests/test_stage3_fakes.py`

**Interfaces — Consumes:** `tools.stage3.proc.CmdResult`、`tools.stage3.jsonio`（Task 1）；既有 P2 `tests/fakes_od09.py` 的 `write_deferred_acceptance`（僅明示歷史模式時使用，不修改 helper）。
**Interfaces — Produces:**

```python
def ts(day: int, hh: int, mm: int = 0, ss: int = 0) -> str          # f"2026-11-{day:02d}T{hh:02d}:{mm:02d}:{ss:02d}+00:00"
def wal_record(seq: int, *, dir: str = "TX", com: str = "COM0", source: str = "agent:a", cmd_id: str | None = None,
               wall_ts: str = "2026-11-02T01:00:00+00:00", meta: dict | None = None, loss_flag: bool = False,
               payload: bytes = b"x") -> dict
    # 欄位集合與 inventory 04 §1.3 相同：cmd_id, com, crc32, dir, len, loss_flag, meta, mono_ts_ns, payload_b64, seq, source, wall_ts；
    # crc32／len 依 payload 真實計算
def uuid_cmd_id(n: int) -> str                                        # f"{n:032x}"，符合 ^[0-9a-f]{32}$
def write_wal(path: Path, records: Iterable[dict], *, trailing_newline: bool = True, mode: str = "w") -> None   # 每行 json.dumps(sort_keys=True, ensure_ascii=False)
def make_bundle(root: Path, *, version: str = "0.9.0", stage: str = "3", cli_impl: str = "rust", daemon_impl: str = "rust",
                retirement_marker: bool | None = None, target: str = "x86_64-unknown-linux-gnu") -> Path
    # 建 bundle 目錄：release-manifest.json（arch §10.1 形狀）、bin/serialwrap、bin/serialwrapd（stub 腳本）、SHA256SUMS；sha256 皆真實計算。
    # daemon_impl=="rust"：components.daemon={implementation,version,git_revision,launcher:{path:"bin/serialwrapd",sha256}}；
    # daemon_impl=="python"：另建 py/ 樹，daemon 帶 entry、runtime{path,sha256}、package{tree_sha256}，並帶 python_cli_delegate{entry,tree_sha256}（tree_sha256 依 arch §10.1 演算法真實計算）。
    # retirement_marker 預設＝(stage=="3")：True 時寫 "retirement":{"python_daemon":"removed"}，且不寫 python_cli_delegate
def tree_sha256(root: Path) -> str                                   # arch §10.1 演算法（排除 __pycache__、*.pyc）
def write_fake_repo(root: Path, *, layer: str = "l1.5", acceptance_state: str = "current") -> Path
    # 建立假 repo：contracts/behavior_changes.yaml（BC-01 scope both、SC-15 scope rust_only 等）、tests/acceptance/cases.yaml（含六個 invariant_ids、
    # 每個 invariant 至少一個 case、一個 destructive case、一個 expected XFAIL＋sentinel 的 case）、tests/acceptance/cases.lock.json、
    # tools/stage3/、tools/uart_stdio_bridge/、func-test/runner.py、regression/、realhw/（各放一個 stub 檔，供 FrozenTree）、profiles/default.yaml、
    # realhw/acceptance/longrun_acceptance.yaml 與 longrun_acceptance.schema.json：預設 current 自本 repo 實際 P2 檔逐位元組複製；
    # 現行 OD-109 的三項皆 frozen，保留數值與凍結 metadata，不假稱 deferred。
    # 只有 acceptance_state=="historical-deferred" 時，在隔離假 repo 的 acceptance 複本呼叫 P2 fakes_od09.write_deferred_acceptance；
    # 三項轉 deferred、per_platform 數值葉節點全為 null、移除凍結紀錄，且通過原 schema；其他鍵及 revision 保留。
    # 其他 acceptance_state 拒絕。此模式只供歷史拒絕分支，不改正式 YAML、原始歷史帳本或 earliest start，也不產生正式證據。
def write_ab_manifest(root: Path, *, layer: str = "l1.5", platform: str = "linux", stage: str = "3",
                      acceptance_state: str = "current", **overrides: Any) -> Path
    # 以 acceptance_state 呼叫 write_fake_repo，在所有 FrozenFile／FrozenTree 計算前完成歷史資料準備；
    # A=baseline（daemon python）、B=candidate（daemon rust）兩個 bundle；依 Task 1 schema 寫 ab-manifest.json，
    # case_ids 預設＝該 layer／platform 的 required_case_set 案例（Stage 3 改取逐出口 ID 鎖，先建立 seed／完整鎖及同 SHA context）；計算全部 FrozenFile／FrozenTree；overrides 以 dotted key 覆寫（如 "reverify.enabled"=True）
class FakeClock:
    def __init__(self, start_mono: float = 1000.0, start_wall: str = "2026-11-02T00:00:00+00:00") -> None
    def now(self) -> float
    def sleep(self, s: float) -> None        # 推進 mono 與 wall
    def iso(self) -> str
class FakeProbe:   # duck typing：方法集合同 Task 4 ReleaseProbe（pid_alive、descendants、pids_by_exe、endpoint_connectable、lock_acquirable、device_holders、device_exclusive_open）
    def __init__(self, *, pid_alive: dict[int, list[bool | None]] | None = None, descendants: dict[int, list[tuple[int, ...] | None]] | None = None,
                 endpoint: dict[str, list[bool | None]] | None = None, lock: dict[str, list[bool | None]] | None = None,
                 holders: dict[str, list[tuple[tuple[int, ...], int] | None]] | None = None, exclusive: dict[str, list[bool | None]] | None = None,
                 by_exe: dict[str, list[tuple[int, ...] | None]] | None = None) -> None
    # 每次呼叫取序列下一個值，耗盡後重複最後一個；pids_by_exe 以 match_paths[0] 為鍵；holders 值為 (pids, unreadable_count)；
    # 未設定的鍵：pid_alive→False、descendants→()、endpoint→False、lock→True、holders→((), 0)、exclusive→True、by_exe→()
    # 2026-12-01 編排者裁決「5B-1 開工時的兩項」第 3 項：另有 scan 序列（以 match_paths[0] 為鍵，值為 ExeScan、None 或任意值）與 scan_by_exe(match_paths, *, not_before)；
    # 該鍵沒有 scan 序列時由 by_exe 導出 ExeScan(pids, excluded=())，by_exe 為 None 則回 None；scan_not_before 依序記錄收到的 not_before
    calls: list[tuple[str, object]]
class FakeProc:
    pid: int
    def poll(self) -> int | None
    def terminate(self) -> None
    def kill(self) -> None
    def wait(self, timeout: float | None = None) -> int
class RecordingRunner:
    def __init__(self, script: Mapping[str, list[dict]] | None = None) -> None
    def __call__(self, argv: Sequence[str], *, env: Mapping[str, str] | None = None, timeout: float | None = None, cwd: Path | None = None) -> CmdResult
    def spawn(self, argv: Sequence[str], *, env: Mapping[str, str] | None = None, cwd: Path | None = None) -> FakeProc
    def raise_on(self, prefix: str, exc: BaseException) -> None     # 符合 f"{kind}:{sub}" 前綴的呼叫丟出 exc
    def on(self, prefix: str, effect: Callable[[list[str], Mapping[str, str]], None]) -> None   # 符合前綴的呼叫先執行 effect（例如寫報告檔），再回 script 結果
    calls: list[dict]   # {"kind": str, "sub": str, "argv": list[str], "env": dict, "side": env.get("SW_STAGE3_SIDE"), "round": env.get("SW_STAGE3_ROUND")}
    # 程式位置 prog_idx：argv[0] basename 符合 ^(python[0-9.]*|py)(\.exe)?$ 且 len(argv)>1 時為 1，否則 0
    # kind：argv[prog_idx]=="-m" 時為其下一個 token（例："realhw"、"realhw.acceptance.observer"、"realhw.acceptance.gate"）；
    # 否則依 argv[prog_idx] basename：git→"git"、runner.py→"functest"、testpilot→"testpilot"、serialwrap/serialwrap.exe→"cli"、docker→"docker"、schtasks/schtasks.exe→"schtasks"、systemctl→"systemctl"，其餘 "other"
    # sub＝kind 之後依序取前 2 個「不以 "-" 開頭、不含 "/" 或 "\\"、且不是前一個 "-" 旗標之值」的 token，以空白相接（例："daemon status"、"rev-parse HEAD:contracts"、"setup"；無則 ""）
    # 旗標值判定：只把 --selector、--cmd、--cmd-id、--cmd-timeout、--instance、--report-dir、--seed、--side、--round、--source、--reason、
    #   --a、--b、--out、--tier、--mode、--dut-mode、--selftest-report、--endpoint、--socket、--case-dir、--acceptance、--platform、-C 的下一個 token 視為值
    # script 鍵 f"{kind}:{sub}"，值為 {"rc","stdout","stderr"} 序列（逐次取用，耗盡重複最後一個）；未定義的鍵回 rc=0、stdout="{}"
def make_stub_cli(dir: Path, scenario: Mapping[str, list[dict]], *, name: str = "serialwrap") -> Path
    # 寫可執行 Python 腳本（POSIX：shebang＋chmod 0755；Windows：另寫同名 .cmd 包裝），依 " ".join(非全域旗標 argv) 查 scenario；
    # 每次呼叫追加 dir/"calls.ndjson" 一行 {"argv": [...]}；序列狀態存 dir/"stub-state.json"
def read_calls(dir: Path) -> list[dict]
BTREE: str = "b" * 64      # 合成快照預設的 bundle_tree_sha256（R4-F1）
RTREE: str = "d" * 64      # 合成快照預設的 runtime_tree_sha256
def snapshot(t_wall: str, *, host: str = "h1", platform: str = "linux", boot: str = "b1", pid: int | None = 100, ok: bool = True,
             artifact: str | None = "art-1", artifact_check: str = "verified", version: str = "0.9.0", wal_healthy: bool = True,
             multi_open: bool = False, sessions: Sequence[tuple] = (("COM0", "READY", 1),),
             bundle_tree: str | None = BTREE, runtime_tree: str | None = RTREE) -> dict
    # bundle_tree／runtime_tree 寫入 bundle_tree_sha256／runtime_tree_sha256（R4-F1）；
    # sessions 元素 (com, state, bridge_generation) 或 (com, state, bridge_generation, extra: dict)；extra 可設 boot_quiet_remaining_s、
    # ready_reconfirm_pending、ready_reconfirm_failed、command_capable（預設 True）、platform（預設 "shell"）、profile、last_ready_at；
    # 回傳 type="snapshot" 帳本紀錄（含 record_id），欄位依 Task 1 帳本紀錄型別表
def policy_dict(**over: Any) -> dict
    # 以 canary_policy.json 為底，status="frozen"、frozen_by="owner"、frozen_at="2026-11-01T00:00:00+00:00"、decision_ref="OD-10-C1"、
    # evidence_owner="owner"、兩平台 utc_offset_minutes=0（讓合成資料一個 UTC 日恰為一個本地日）；dotted key 覆寫
def write_policy(path: Path, **over: Any) -> Path
def sha256_text(s: str) -> str
def sha256_file(path: Path) -> str          # 轉呼叫 tools.stage3.jsonio.sha256_file
```

**Steps:**

- [ ] **Step 1：寫失敗測試**（haiku）`tests/test_stage3_fakes.py`（`pytestmark = [core_portable, memory_only]`）：

| 測試名 | 斷言 |
|---|---|
| `test_wal_record_fields` | `set(wal_record(1)) == {"cmd_id","com","crc32","dir","len","loss_flag","meta","mono_ts_ns","payload_b64","seq","source","wall_ts"}`；`wal_record(1, payload=b"abc")["len"] == 3` |
| `test_write_wal_no_trailing_newline` | `trailing_newline=False` 時檔案不以 `\n` 結尾 |
| `test_make_bundle_hashes_real` | rust daemon：`components.daemon.launcher.sha256 == sha256_file(bundle/"bin"/"serialwrapd")`、無 `daemon.path`；python daemon：`package.tree_sha256 == tree_sha256(bundle/"py")` |
| `test_make_bundle_stage3_marker` | `stage="3"` → `retirement == {"python_daemon": "removed"}` 且無 `python_cli_delegate`；`stage="2.4"` → 無 `retirement` |
| `test_write_ab_manifest_validates_schema` | 以 `tests/acceptance/ab_manifest.schema.json` 驗證通過（l1.5、l2、l3 各一） |
| `test_fake_repo_preserves_current_acceptance_bytes` | 預設 current 的 acceptance／schema 複本與正式來源逐位元組相同；依現行 OD-109 三項 frozen 且數值非 null，不套用 deferred 預期 |
| `test_historical_deferred_fixture_is_isolated` | 明示 historical-deferred，假 repo 的三項 deferred、各平台數值葉為 null、無凍結紀錄且通過原 schema；其他內容與 revision 保留。準備前後正式 acceptance／schema 與歷史帳本的 bytes／SHA 完全相同；另一個 current fixture 仍為原始 frozen 資料 |
| `test_historical_acceptance_is_frozen_into_fake_manifest` | 歷史狀態在假 manifest 的 acceptance SHA／工具 tree 計算前建立，SHA 等於該副本；未知 acceptance_state 拒絕，不以改正式檔取得負向前提 |
| `test_fake_probe_sequences` | `pid_alive={7:[True,False]}` → 連三次呼叫 `True, False, False` |
| `test_recording_runner_kind_and_side` | `runner(["/x/serialwrap","daemon","status"], env={"SW_STAGE3_SIDE":"A"})` → `kind=="cli"`、`sub=="daemon status"`、`side=="A"`；`runner(["python3","-m","realhw","--tier","longrun","--report-dir","/r"])` → `kind=="realhw"`、`sub==""`；`runner(["python3","func-test/runner.py","--mode","bridge"])` → `kind=="functest"` |
| `test_recording_runner_on_effect` | `on("functest:", f)` 後呼叫 → `f` 收到 argv 與 env，回傳值仍依 script |
| `test_stub_cli_logs_calls` | subprocess 執行 stub `session list` 兩次 → `len(read_calls(dir)) == 2`，stdout 依 scenario 順序 |
| `test_fake_clock_sleep_advances_both` | `sleep(30)` 後 `now()` 增 30 且 `iso()` 晚 30 秒 |
| `test_snapshot_record_shape` | `snapshot(ts(2,1))["type"] == "snapshot"` 且通過 `canary_ledger_record.schema.json` |
| `test_policy_dict_loads` | `canary_policy.load_policy(write_policy(tmp/"p.json"))` 成功、`status=="frozen"`、兩平台 `utc_offset_minutes==0` |

- [ ] **Step 2：Run** `python3 -m pytest -q tests/test_stage3_fakes.py` → Expected: FAIL（`ModuleNotFoundError: No module named 'stage3_fakes'`）。
- [ ] **Step 3：實作**（agy）依 Interfaces。`make_stub_cli` 的腳本只用 stdlib；全域旗標（`--socket`、`--endpoint`、`--retries`、`--timeout` 及其值、`-v`）在查 scenario 前移除。依 P0 T14 在測試檔頭寫 `pytestmark`。
- [ ] **Step 4：Run** 同上 → Expected: PASS（本 Task 不含任何依賴後續 Task 的測試）。
- [ ] **Step 5：commit** `test(stage3): 新增 Stage 3 工具共用基礎測試替身`（files：`tests/stage3_fakes.py tests/test_stage3_fakes.py changelog.d/rust-p9-02-stage3-fakes.md`，trailer 同 Task 1）。

---

## Task 3：A/B manifest 載入、凍結與案例涵蓋檢查（`tools/stage3/ab_manifest.py`）

**測試責任：** gb10 的 Claude session（先提交紅燈測試）
**實作責任：** gb10 的 Claude session；terra 獨立審查一至兩輪，重型／原生執行交編排者或 a250113
**Changelog fragment:** `changelog.d/rust-p9-03-ab-manifest.md`
**BLOCKED-OWNER:** 無（純 L1）。

**OD-113 移植驗收（M1／整合契約 1～5）**：Stage 3 manifest 新增 `exit_item_id` 與 `required_cases_lock`，只接受現行目錄適用項；required_cases 讀 T1 該出口／平台的凍結 ID 鎖並驗只增契約，拒收 family 重分類或報告自選 tiers 縮分母。載入 B 退役候選與同 CLI SHA 的 A 配對包；Windows 執行入口／版本根／實際 component 身分契約依 §0.4-4，錯 sidecar／入口複本／daemon 必拒收。工具樹與執行帳本分離、目錄／分母鎖 SHA 與歷史錨點納入凍結介面。

**Windows 原生 COM 出口的 manifest／逐案 context（R12-01）**：僅 `exit_item_id=="S3-L15-RELEASE-AB-WINDOWS"` 必填 `platform_settings.case_transport_map`（§0.4 凍結映射的 FrozenFile，列入 `tools` 並驗 tool_revision 的版本／SHA）及 `case_transports`（key 精確等於凍結 required ID 集合）。每案必填 `transport`，值可為 `windows-native-com`、`od08-physical`、`docker`、`pty`、`local-process`，但須符合映射；`port_id`、`decision_ref` 兩鍵必在，僅映射不需 COM／不需替代授權時可為 null。需 COM 案的 `windows-native-com` 必對應 `dut.transport=="com0com-pair"`、核准 pair 與隔離 allowlist；`od08-physical` 必對應 `dut.kind=="physical-substitute"`、`dut.transport=="physical-usb-uart"` 及有效 OD-08 核准來源，兩者平台均須為原生 Windows。預定欄位不證明已開埠；T5B 啟動原始 runner 時須傳入，並在兩側每案原始執行 context／報告保存實際 `transport`、平台、runner、當側 artifact、T14 candidate_context 的 SHA，以及實際 serial backend 與開啟埠的 `port_id`／原始佐證引用。backend 依當側 Python／Rust 實作核實，不要求兩側內部名稱相同。逐案 context 屬原始 runner 報告，不改 T14 共用候選 context 的精確欄位集合，不在外層 SuiteRun／ingest 補造實際來源。公開只收 §0.4 允許的去識別 manifest／摘要／hash，原始開埠證據與端點對照留非公開包。

**Files:**
- Create: `tools/stage3/ab_manifest.py`
- Modify: T1 的 `tests/acceptance/ab_manifest.schema.json` 與 L1.5 範例（補上述僅該出口適用的 `platform_settings` 欄位）；沿既有 M0 逐案映射保存其凍結檔，不另建 runner 或判定引擎（R12-01）
- Marker（P0 T14 檔內 `pytestmark`，非 YAML 登錄）：`test_stage3_ab_manifest.py: {class: core_portable, resources: [memory_only]}`；實際建立 POSIX symlink 的案例獨立為 `test_stage3_ab_manifest_posix.py: {class: posix_only, resources: [memory_only]}`，不對 core_portable 加平台條件 SKIP（R4-03）。
- Test: `tests/test_stage3_ab_manifest.py`、`tests/test_stage3_ab_manifest_posix.py`

**Interfaces — Consumes:** Task 1 schema、`reason_codes.HarnessError`、`proc.Runner`、`required_cases.required_for_exit` 及分母鎖驗證；P2 `cases.yaml`／`cases.lock.json`（只讀資料）。
**Interfaces — Produces:**

```python
@dataclass(frozen=True)
class FrozenFile:
    path: str        # 相對 repo_root（或絕對）
    sha256: str
@dataclass(frozen=True)
class FrozenTree:
    path: str
    tree_sha256: str
@dataclass(frozen=True)
class DutSpec:
    kind: str                         # "local-process" | "docker" | "physical-substitute" | "hardware"
    transport: str                    # "posix-pty" | "com0com-pair" | "physical-usb-uart"
    com_pair: Mapping[str, str] | None
    image: str | None
    image_digest: str | None
    boards: tuple[str, ...]
    reset_argv: tuple[str, ...]
    fingerprint_argv: tuple[str, ...]
    expected_fingerprint: Mapping[str, str]
@dataclass(frozen=True)
class Authorization:
    allow_destructive: bool
    decision_ref: str | None
    boards: tuple[str, ...]
@dataclass(frozen=True)
class SuiteSpec:
    adapter: str                      # "l15_functest" | "l2_regression" | "l3_realhw"
    timeout_s: float
    selftest_report: FrozenFile | None
    testbed_template: FrozenFile | None
    realhw_config_template: FrozenFile | None
    tier: str | None
    extra_args: tuple[str, ...]
@dataclass(frozen=True)
class ReleaseSpec:
    timeout_s: float
    poll_s: float
    endpoints: tuple[str, ...]
    device_paths: tuple[str, ...]
    lock_paths: tuple[str, ...]
    device_open_probe: bool
    accept_unreadable_holders: bool
@dataclass(frozen=True)
class ReverifySpec:
    enabled: bool
    order: tuple[str, ...]
@dataclass(frozen=True)
class AbSide:
    label: str
    role: str
    bundle_dir: Path
    release_manifest: FrozenFile
    cli_exe: Path
    daemon_exe: Path
    activate_argv: tuple[str, ...]
    deactivate_argv: tuple[str, ...]
    manifest_doc: Mapping[str, Any]   # 讀入的 release-manifest.json
@dataclass(frozen=True)
class AbManifest:
    exit_item_id: str | None          # Stage 3 必填，其他 stage 沿既有契約
    candidate_context: FrozenFile | None  # Stage 3 必填；原始報告必須記錄同一份 context，不在 ingest 時補寫
    schema_version: int
    run_id: str
    layer: str
    platform: str
    stage: str
    contract_revision: str
    case_list: FrozenFile
    case_lock: FrozenFile
    required_cases_lock: FrozenFile | None  # Stage 3 必填；其 SHA 必等於原始 candidate_context.required_cases_sha256
    required_case_set: str
    case_ids: tuple[str, ...]
    tools: tuple[FrozenFile | FrozenTree, ...]
    allowed_differences: FrozenFile
    acceptance: FrozenFile | None
    profile_files: tuple[FrozenFile, ...]
    seed: int
    platform_settings: Mapping[str, Any]
    dut: DutSpec
    authorization: Authorization | None
    test_device_allowlist: tuple[str, ...]
    sides: tuple[AbSide, AbSide]       # 依序 A、B
    suite: SuiteSpec
    endpoint: str | None
    release: ReleaseSpec
    reverify: ReverifySpec
    failure_retention: str | None
    source_path: Path
    source_sha256: str
LAYER_ADAPTER: Mapping[str, str] = {"l1.5": "l15_functest", "l2": "l2_regression", "l3": "l3_realhw"}
TEMPLATE_KEYS: frozenset[str] = frozenset({"cli_exe", "daemon_exe", "bundle_dir", "report_dir", "instance_dir", "seed", "side", "round",
                                         "out_dir", "repo_root", "endpoint"})
def load_manifest(path: Path) -> AbManifest
def verify_frozen(m: AbManifest, *, repo_root: Path, run: Runner = run_cmd) -> list[str]
def required_cases(m: AbManifest, *, repo_root: Path) -> tuple[set[str], dict[str, dict]]
    # Stage 3：(T1 分母鎖 exits[exit_item_id][platform].case_ids, case_id → cases.yaml 條目)；先驗 seed／目前展開／只增契約。
    # 其他 stage 沿既有 required_case_set ∩ layer ∩ platform；Stage 3 不依可變 family、windows_status 或報告 tiers 刪案。
def verify_case_coverage(m: AbManifest, *, repo_root: Path) -> list[str]
def runtime_digest(manifest_doc: Mapping[str, Any]) -> str
    # sha256(dumps_compact({"cli": components.cli.sha256, "daemon_impl": components.daemon.implementation,
    #   "daemon": components.daemon.launcher.sha256, "runtime": components.daemon.runtime.sha256 或 None,
    #   "package_tree": components.daemon.package.tree_sha256 或 None, "assets": components.assets,
    #   "supervisor": components.supervisor.definition_sha256 或 None}))；不含版本字串、stage、created_at、retirement，供跨 stage 證據沿用比對（Task 14）
    # 只雜湊 manifest「宣告值」，**不是**內容驗證；任何「受測物＝此 bundle」的判定都必須另外呼叫 verify_bundle／bundle_tree_sha256（R2-F7）；
    # 跨 stage 沿用必須同時比對 runtime_tree_sha256（R3-F2），不得只憑 runtime_digest
def verify_bundle(bundle_dir: Path, manifest_doc: Mapping[str, Any], *, label: str) -> list[str]
    # 對實際 bundle 目錄逐一重算 manifest 宣告的 component（規則見下）；verify_frozen 每側以 label=f"side {A|B}" 呼叫，
    # Task 14 set_target（stage "3"）與 Task 16 retirement verify --mode release／verify-archive 以 label=<platform> 呼叫
def bundle_tree_sha256(bundle_dir: Path) -> str
    # 整個 bundle 目錄的檔案樹 digest：sorted "<posix relpath>\0<sha256>\n" 的 sha256，涵蓋**所有**一般檔（含 release-manifest.json、
    # SHA256SUMS、assets、__pycache__／*.pyc，不排除任何檔）；遇 symlink（檔案或目錄）或其他非一般檔（device、FIFO、socket）→
    # HarnessError("HARNESS_ARTIFACT_MISMATCH", "non-regular file: <relpath>")。與 tree_sha256（排除 __pycache__）不同，用於發佈邊界
def runtime_tree_sha256(bundle_dir: Path) -> str
    # 「實際受測內容」指紋（R3-F2）：與 bundle_tree_sha256 同演算法、同非一般檔拒絕規則，只排除 bundle 根目錄下恰為
    # "release-manifest.json" 與 "SHA256SUMS" 兩個中繼檔（兩者因 stage／created_at／retirement 而必然隨 stage 改變）；其他任何檔案
    # （含未列於 manifest 的旁載檔，例如 bin/version.dll、py/**、assets/**、__pycache__）都計入。
    # 供 Task 14 跨 Stage 沿用（reuse_of）比對：runtime_digest 只雜湊 manifest 宣告值，旁載檔不會讓它改變，不能單獨作為沿用依據
def render_argv(template: Sequence[str], values: Mapping[str, str]) -> list[str]
```

`load_manifest` 規則（違反任一 → `HarnessError("HARNESS_MANIFEST_INVALID", detail)`）：schema 驗證（以 stdlib 手寫檢查，不依賴 jsonschema）；`sides[0]` 為 `A`／`baseline`、`sides[1]` 為 `B`／`candidate`；讀兩側 `release-manifest.json` 並依 stage 檢查——`1A`／`1B`：兩側 `components.daemon.implementation == "python"`，A 的 `components.cli.implementation == "python"`、B 為 `"rust"`；`2.1`～`3`：兩側 CLI implementation 相同且 `components.cli.sha256` 相同，A daemon `"python"`、B daemon `"rust"`；`stage=="3"` 時 B 的 manifest `stage=="3"` 且帶 `retirement.python_daemon=="removed"`、`required_case_set=="slice_2.4"`、`required_cases_lock` 非 null 且 SHA 等於 candidate_context 中的 `required_cases_sha256`；`suite.adapter == LAYER_ADAPTER[layer]`（該 adapter 依 M0 frozen runner 映射分派全部來源，不能只跑原 func-test）；`layer=="l1.5"` → `dut.kind ∈ {"local-process","docker","physical-substitute"}`、`suite.selftest_report` 非 null；`dut.kind=="docker"` → `image_digest` 非 null；`dut.transport=="com0com-pair"` → `com_pair` 非 null；`layer in ("l2","l3")` → `dut.kind=="hardware"`、`dut.boards` 非空且兩側 `activate_argv`、`deactivate_argv` 非空；`layer=="l2"` → `suite.testbed_template` 非 null；`layer=="l3"` → `acceptance`、`endpoint`、`suite.realhw_config_template`、`suite.tier` 與 `failure_retention=="on-demand"` 必填；`reverify.enabled` 時 `order == ("B","A")`；所有 argv 模板中的 `{name}` 須屬 `TEMPLATE_KEYS`；`cli_exe` 的 realpath 必須等於 `bundle_dir / components.cli.path`、`daemon_exe` 的 realpath 必須等於 `bundle_dir / components.daemon.launcher.path`（Python 基線若無 launcher，則等於 `components.daemon.entry` 解析後的腳本或 runtime 路徑）——實際執行的檔案即已驗證的 component（arch §10.1）。

上列 L1.5 的一般 `dut.kind` 允許值不解除 R12-01 的出口限制；該 Windows 出口的 `load_manifest` 另驗逐案欄位／傳輸／pair／授權，`verify_frozen` 驗映射 SHA、指定工具版本及完整集合。需 COM 的案例填 docker／PTY／local-process、缺 transport 或僅填外層 Windows 均拒絕；不需 COM 的案例只按映射驗證。

`verify_frozen` 回傳違規字串清單（空＝已凍結），逐項格式固定：`"case_list sha256 mismatch: <path>"`、`"case_lock sha256 mismatch: <path>"`、`"required cases lock sha256 mismatch: <path>"`、`"required cases invalid: <label>"`（T1 seed／目前展開／只增契約；`<label>` 只有 `HarnessError(<code>)` 與 `lock validation error <i>` 兩種，見下方「回傳文字不含例外字串」）、`"tool sha256 mismatch: <path>"`、`"tool tree mismatch: <path>"`、`"allowed_differences sha256 mismatch: <path>"`、`"acceptance sha256 mismatch: <path>"`、`"profile sha256 mismatch: <path>"`、`"suite input sha256 mismatch: <path>"`（selftest_report／testbed_template／realhw_config_template）、`"release manifest sha256 mismatch: side <A|B>"`、`"release component sha256 mismatch: side <A|B> <component>"`（逐一核對 manifest 中帶 `path`＋`sha256` 的物件；`<component>` 為其在 `components` 下的點路徑，例如 `cli`、`daemon.launcher`、`daemon.runtime`）、`"release tree mismatch: side <A|B> <component>"`（依 arch §10.1 演算法重算 `daemon.package.tree_sha256` 與 `python_cli_delegate.tree_sha256` 所涵蓋的已部署 Python 檔案樹，不只看 `python.exe` hash）、`"contract_revision mismatch: manifest <x> repo <y>"`（以 `run(["git","-C",repo_root,"rev-parse","HEAD:contracts"])`）、`"dut image digest mismatch"`（`docker` 時 `run(["docker","image","inspect","--format","{{.Id}}",image])`）、`"file missing: <path>"`，以及 `verify_case_coverage` 的全部結果。Task 6 在每一側執行前**再呼叫一次** `verify_frozen`，確認兩側之間沒有漂移。

**回傳文字不含例外字串（小 PR `feature/stage3-no-exception-text`；s3.md T6-1 第 11 輪裁決第 2 項與待辦）**：`verify_frozen`（含它呼叫的 helper）的違規字串與 T5B `SuiteRun.notes` 只由固定模板與受控值組成，不得含例外訊息、`HarnessError.detail`、絕對路徑或外部自由文字。受控值由 `tools/stage3/safe_text.py` 產生：`exception_label`（型別名稱，`HarnessError` 且 code 在原因碼登錄表者為 `HarnessError(<code>)`）、`token_label`（識別字詞，不合規者 `<withheld>`）、`path_label`（只有以 `/` 分隔、片段只含 `[A-Za-z0-9_.@+=-]` 的可攜 repo 相對路徑原樣保留，其餘 `<withheld>`）、`name_label`（行程名）、`value_label`（int／None／bool 照印，其他只記型別名）、`hex_label`（40 或 64 位小寫十六進位）。冒號前的前綴、違規順序與筆數不變（T6-1 以第一筆前綴分類）；固定模板的違規（雜湊不符等）逐位元組不變。上列各格式中的 `<path>` 因此是「可攜 repo 相對路徑，否則 `<withheld>`」。改前與改後：

| 違規 | 改前 | 改後 |
|---|---|---|
| repo_root 不符 | `manifest repo_root mismatch: loaded <x> supplied <y>`（兩個絕對路徑） | `manifest repo_root mismatch` |
| manifest 本身被刪／被改 | `file missing: <manifest 絕對路徑>`、`manifest sha256 mismatch: <manifest 絕對路徑>` | `file missing: manifest source`、`manifest sha256 mismatch: manifest source` |
| 凍結檔被刪（check_file） | `file missing: <絕對路徑>` | `file missing: <path_label(item.path)>`（repo 相對；repo 外絕對路徑為 `<withheld>`） |
| 凍結檔內容不符 | `<prefix> sha256 mismatch: <item.path>`、`tool tree mismatch: <item.path>`（repo 外 profile 等為絕對路徑） | 同格式，`<item.path>` 經 `path_label` |
| release manifest 被刪 | `file missing: <manifest_path 絕對路徑>` | `file missing: release manifest side <A 或 B>` |
| bundle 元件被刪（`verify_bundle`） | `file missing: <bundle_dir/path>` | `file missing: <label> <component>`（如 `file missing: side A cli`） |
| source-manifest／exit catalog 被刪 | `file missing: <絕對路徑>` | `file missing: <repo 相對常數路徑>` |
| trusted pair map 無效 | `trusted pair map invalid: <HarnessError.detail>` | `trusted pair map invalid: HarnessError(<code>)` |
| 案例涵蓋拋 `HarnessError` | `required cases invalid: <HarnessError.detail>` | `required cases invalid: HarnessError(<code>)` |
| T1 鎖驗證器的自由文字清單 | 每個來源錯誤一筆 `required cases invalid: <T1 原文>` | 每個來源錯誤一筆 `required cases invalid: lock validation error <i>`（i 自 1 起；細節見 T1 CLI） |
| contract_revision 不符 | `contract_revision mismatch: manifest <x> repo <git stdout 原文>` | `repo` 欄位非 40／64 位小寫十六進位時為 `<withheld>` |
| 工具樹成員／路徑含空白、非 ASCII、控制字元 | `tool revision … <路徑 repr 或原文>`、`… extra <成員名>` | 同前綴，路徑改為 `<withheld>` |
| 案例與 board 識別字 | `unknown case: <id>`、`authorization board not in dut: <board>` 等原文 | 同前綴，識別字經 `token_label`（不合規者 `<withheld>`） |

`SuiteRun.notes`（T5B）同理：`run_side: <label> (<cases>)`（改前為 `run_side: <型別>: <例外訊息> (<cases>)`）、`endpoints.json write failed: <label> (cases: …)`、`<case>: func-test result inspection failed: <label>`、`cannot enumerate bridge runs`、`cannot establish DUT reboot allowance`、`docker cleanup query failed for <run_id>`、`cannot load frozen cases for <cases>`、`cannot preserve func-test report`、`func-test launch failed`、`cannot inspect L1.5 evidence`、`docker cleanup inspection failed`、`suite timeout clock check failed`、`l15 run` 一律改為「前綴 + `<label>`」，`<label>` 為 `<型別名稱>` 或 `HarnessError(<code>)`；`rc`、`timed_out` 的非預期物件只記型別名稱；目錄項目名、`suite` 名、行程 comm 經 token／name 規則，不合規者 `<withheld>`；extra arg 只記選項名稱（`option_label`，`--name=value` 的 value 不印）。被吞掉的訊息不影響判定（status、rc、違規筆數與順序不變）。規則 R1～R9、情況表與「列 → 測試」對照在 `tests/test_stage3_no_exception_text.py`（POSIX 專屬列在 `tests/test_stage3_no_exception_text_posix.py`）的 docstring。

**T6-1 外洩測試零容忍（同一小 PR）**：T6-1 合併時，`tests/test_stage3_ab_runner.py` 的外洩判斷（R11-02／R12-05／R13-06／R14-03）把 T5B `SuiteRun.notes`（`run_side`、`endpoints.json write failed`）與 T3 `verify_frozen` 違規字串（`required cases invalid`、`trusted pair map invalid`）四個來源列為「已知來源」允許出現，並交後續 PR 修；本 PR 修正後，已知來源允許清單對真實產品報告一律為空：六個注入情境（含兩個 T6 邊界情境）跑出的報告在任何位置（含 JSON key）都不得出現哨兵，並以「淨化後見證」（精確的標籤文字、位置與次數）證明注入確實打到來源，避免注入失效時空洞通過。判斷函式 `_r11_02_leak_findings` 不變；它區分已知與第三來源、逐筆計數、逐個哨兵與位置綁定的偵測力改由合成報告搭配合成允許清單的測試格守住（R12-05 負向格一～三、R13-06、R14-03 兩格）。ledger 編號 R11-02／R12-05／R13-06／R14-03 與測試名稱沿用。

`verify_bundle(bundle_dir, manifest_doc, *, label)` 是上列 release 類字串的**唯一**產生者（`verify_frozen` 只把它對兩側的結果串接，因此字串與既有格式逐字相同）：`components` 下每個帶 `path`＋`sha256` 的物件（`cli`、`daemon.launcher`、`daemon.runtime`…）以 `bundle_dir / path` 重算——檔案不存在 → `"file missing: <label> <component>"`、不符 → `"release component sha256 mismatch: <label> <component>"`；`daemon.package.tree_sha256`、`python_cli_delegate.tree_sha256` 依 arch §10.1 重算 → `"release tree mismatch: <label> <component>"`；`path` 為絕對路徑或正規化後跳出 `bundle_dir` → `"release component path escapes bundle: <label> <component>"`。`components.assets` 只帶 hash、沒有 path（arch §10.1），因此資產內容**只能**由 `bundle_tree_sha256` 守住——發佈邊界必須同時用兩者，不得只用其一。

`tests/test_stage3_ab_manifest.py` 另加（R2-F7）：`test_verify_bundle_strings_match_verify_frozen`（以 `make_bundle` 建 bundle 後改寫 `bin/serialwrapd` → `verify_bundle(b, doc, label="side B") == ["release component sha256 mismatch: side B daemon.launcher"]`，且同一竄改經 `verify_frozen` 得到相同字串）、`test_verify_bundle_missing_cli`（刪 `bin/serialwrap` → `["file missing: side A cli"]`；改前為含 bundle 絕對路徑的 `[f"file missing: {b / 'bin' / 'serialwrap'}"]`）、`test_verify_bundle_path_escape`（manifest `components.cli.path="../x"` → 含 `"release component path escapes bundle: side A cli"`）、`test_bundle_tree_sha256_covers_every_file`（基準 digest d0；新增 `assets/skill/SKILL.md`、修改它、刪除它、新增 `bin/__pycache__/x.pyc`、修改 `SHA256SUMS`，每一步 digest 都與前一步不同；把檔案順序改變的同內容樹 → digest 相同）、`test_runtime_tree_sha256_ignores_only_manifest_metadata`（R3-F2：基準 r0＝`runtime_tree_sha256(b)`、t0＝`bundle_tree_sha256(b)`；改寫 `release-manifest.json` 的 `created_at` 與 `stage`、改寫 `SHA256SUMS` → `runtime_tree_sha256(b) == r0` 且 `bundle_tree_sha256(b) != t0`；還原後新增未列於 manifest 的 `bin/version.dll`（`b"MZ"`）→ `verify_bundle(b, doc, label="side B") == []` 但 `runtime_tree_sha256(b) != r0`、`bundle_tree_sha256(b) != t0`、`runtime_digest(doc)` 不變；新增 `bin/SHA256SUMS`（非根目錄）→ 再次改變 `runtime_tree_sha256`）。

`tests/test_stage3_ab_manifest_posix.py` 以 `pytestmark = [pytest.mark.posix_only, pytest.mark.memory_only]` 保留真實 symlink 反例 `test_bundle_tree_sha256_rejects_symlink`：在版本 bundle 內分別建立檔案／目錄 symlink，`bundle_tree_sha256` 及 `runtime_tree_sha256` 都須拋 `HarnessError` 且 `code == "HARNESS_ARTIFACT_MISMATCH"`。主檔保留全部可攜案例，Windows 原生完整執行主檔、不得平台條件 SKIP；P0 marker 稽核須包含兩檔。此處版本樹拒絕 link 與 T16 僅允許受控**外層**入口 link 的契約一致（R4-03）。

R4-01 的 T3 紅燈驗收另加 `test_required_case_ids_frozen_across_family_change`：只改必要 native 案 family，重算 case_list 的 FrozenFile SHA 讓一般檔案 hash 檢查通過，原 cases.lock.json、集合及其他案例屬性皆不變，T1 鎖仍含該 ID，`verify_frozen` 必報分母契約違規，不能取得較小 required。再驗 manifest 缺鎖／鎖 SHA 錯／context 指另一份鎖、新案未登記、竄改鎖刪舊 ID 均拒收；合法只增且 case_ids 覆蓋新集合的對照才通過。沿用現有 `HARNESS_CASE_SET_INCOMPLETE`，不新增原因碼。

`verify_case_coverage`（§11.3「不得刪除案例、縮小分母」、§11.6 Stage 3「完整契約＋L1.5」）回傳：`"required case missing: <id>"`（`required_cases` 中不在 `case_ids` 者）；`"unknown case: <id>"`（`case_ids` 中不在 `cases.yaml` 者）；`"invariant not covered: <invariant_id>"`（`cases.yaml.invariant_ids` 六項中，沒有任何 `case_ids` 內且 layer 相符、並適用 manifest platform 的案例引用者；判斷例外時也同時要求 layer 相符且案例適用 manifest platform，即該 layer／platform 在 `cases.yaml` 原本就沒有任何案例引用的 invariant 不列。此為協調者對本條文字的明確化）；`"destructive case without authorization: <id>"`（`case_ids` 中任何可在 `cases.yaml` 找到且 `destructive: true` 的案例都需授權，不因 layer 或 platform 不符而跳過；`authorization` 為 null、`allow_destructive` 為 false 或 `decision_ref` 為 null 時回報）；`"authorization board not in dut: <com>"`；`"windows com0com instance without test_device_allowlist"`。任何一筆都使 Task 6 以 `HARNESS_CASE_SET_INCOMPLETE`（授權類為 `HARNESS_AUTHORIZATION_MISSING`）拒絕執行。

`render_argv`：每個元素以 `str.format_map` 取代；遇到 `TEMPLATE_KEYS` 以外或缺值的鍵 → `HarnessError("HARNESS_MANIFEST_INVALID")`。

**Steps:**

- [ ] **Step 1：寫失敗測試**（haiku）上述兩檔；`tests/test_stage3_ab_manifest.py` 的關鍵測試：

```python
from __future__ import annotations

import json

import pytest

import stage3_fakes as fakes
from tools.stage3 import ab_manifest
from tools.stage3.reason_codes import HarnessError

pytestmark = [pytest.mark.core_portable, pytest.mark.memory_only]


def _git_ok(rev):
    return fakes.RecordingRunner({"git:rev-parse HEAD:contracts": [{"rc": 0, "stdout": rev + "\n", "stderr": ""}]})


def test_frozen_manifest_has_no_violations(tmp_path):
    m = ab_manifest.load_manifest(fakes.write_ab_manifest(tmp_path))
    assert ab_manifest.verify_frozen(m, repo_root=tmp_path, run=_git_ok(m.contract_revision)) == []


def test_case_list_drift_detected(tmp_path):
    m = ab_manifest.load_manifest(fakes.write_ab_manifest(tmp_path))
    p = tmp_path / m.case_list.path
    p.write_text(p.read_text(encoding="utf-8") + "\n# drift\n", encoding="utf-8")
    v = ab_manifest.verify_frozen(m, repo_root=tmp_path, run=_git_ok(m.contract_revision))
    assert f"case_list sha256 mismatch: {m.case_list.path}" in v


def test_candidate_launcher_swapped_detected(tmp_path):
    m = ab_manifest.load_manifest(fakes.write_ab_manifest(tmp_path))
    (m.sides[1].bundle_dir / "bin" / "serialwrapd").write_text("#!/bin/sh\nexit 0\n", encoding="utf-8")
    v = ab_manifest.verify_frozen(m, repo_root=tmp_path, run=_git_ok(m.contract_revision))
    assert "release component sha256 mismatch: side B daemon.launcher" in v


def test_baseline_python_tree_tamper_detected(tmp_path):
    m = ab_manifest.load_manifest(fakes.write_ab_manifest(tmp_path))
    victim = next((m.sides[0].bundle_dir / "py").rglob("*.py"))
    victim.write_text(victim.read_text(encoding="utf-8") + "\n# tamper\n", encoding="utf-8")
    v = ab_manifest.verify_frozen(m, repo_root=tmp_path, run=_git_ok(m.contract_revision))
    assert "release tree mismatch: side A daemon.package" in v


def test_trimmed_case_list_rejected(tmp_path):
    path = fakes.write_ab_manifest(tmp_path)
    doc = json.loads(path.read_text(encoding="utf-8"))
    dropped = doc["case_ids"].pop()
    path.write_text(json.dumps(doc), encoding="utf-8")
    m = ab_manifest.load_manifest(path)
    assert f"required case missing: {dropped}" in ab_manifest.verify_case_coverage(m, repo_root=tmp_path)


def test_stage3_requires_python_baseline_daemon(tmp_path):
    path = fakes.write_ab_manifest(tmp_path, stage="3")
    doc = json.loads(path.read_text(encoding="utf-8"))
    a_manifest = tmp_path / doc["sides"][0]["release_manifest"]["path"]
    md = json.loads(a_manifest.read_text(encoding="utf-8"))
    md["components"]["daemon"]["implementation"] = "rust"
    a_manifest.write_text(json.dumps(md), encoding="utf-8")
    with pytest.raises(HarnessError) as ei:
        ab_manifest.load_manifest(path)
    assert ei.value.code == "HARNESS_MANIFEST_INVALID"
```

R12-01 另加下表（主檔 `core_portable` 的合成資料驗 manifest／凍結契約，不宣稱實機開埠；實際來源由 T5B／T14B／M4R 驗）：

| 測試名 | 斷言 |
|---|---|
| `test_windows_l15_manifest_rejects_non_native_transport` | 該出口完整 required case ID、正確 A/B artifact／共同輪次，分別只把需 COM 案 transport 改為 docker／pty／local-process、刪 transport 或只保留外層 `platform: windows` → load 拒絕；映射 hash／tool_revision 不符、把需 COM 改成不需 COM 或漏一案 → frozen 檢查拒絕 |
| `test_windows_l15_manifest_accepts_native_or_od08_transport` | 完整映射／集合下，需 COM 案分別填核准原生 pair、OD-08 實體替代並有對應 port_id／decision_ref → load／frozen 通過；不需 COM 案依映射使用 local-process 等合法模式可通過，缺替代授權／錯 pair／缺 port_id 拒絕；Linux 等其他 L1.5 出口保留既有合法模式 |

其餘以參數化表展開（`test_load_rejects[case]`，每列以 `fakes.write_ab_manifest(tmp_path, **overrides)` 建出後預期 `HarnessError.code == "HARNESS_MANIFEST_INVALID"`）：

| case | overrides |
|---|---|
| `a_not_baseline` | `{"sides.0.role": "candidate"}` |
| `l3_missing_acceptance` | `{"layer": "l3", "acceptance": None}` |
| `l3_missing_endpoint` | `{"layer": "l3", "endpoint": None}` |
| `l3_failure_retention_systemd` | `{"layer": "l3", "failure_retention": "systemd-user"}` |
| `l2_without_activate` | `{"layer": "l2", "sides.0.activate_argv": []}` |
| `l15_with_hardware` | `{"dut.kind": "hardware"}` |
| `adapter_layer_mismatch` | `{"suite.adapter": "l2_regression"}` |
| `docker_without_digest` | `{"dut.kind": "docker", "dut.image_digest": None}` |
| `cli_exe_not_component` | `{"sides.1.cli_exe": "/usr/bin/serialwrap"}` |
| `reverify_wrong_order` | `{"reverify.enabled": True, "reverify.order": ["A", "B"]}` |
| `unknown_template_key` | `{"suite.extra_args": ["{python}"]}` |
| `stage2_cli_differs` | `{"stage": "2.1", "sides.1.cli_sha_override": "0"*64}`（替身把 B 的 CLI 換成不同檔） |
| `stage3_wrong_case_set` | `{"required_case_set": "slice_2.1"}` |

另加：`test_render_argv_substitutes`（`render_argv(["{cli_exe}","x"],{"cli_exe":"/b"}) == ["/b","x"]`）、`test_contract_revision_mismatch`（git 回不同 rev → 違規字串前綴 `"contract_revision mismatch:"`）、`test_docker_digest_mismatch`（`dut.kind="docker"`、docker inspect 回不同 Id → `"dut image digest mismatch"` 在清單中）、`test_tool_tree_drift`（改 `func-test/runner.py` → `"tool tree mismatch: func-test"`）、`test_invariant_not_covered`（`case_ids` 去掉唯一引用 `no_auto_resend` 的案例，並同步從 lock 外加入 → `"invariant not covered: no_auto_resend"`）、`test_destructive_needs_authorization`（`layer="l2"`、`case_ids` 含 destructive 案例、`authorization=None` → `"destructive case without authorization: <id>"`）、`test_windows_com0com_requires_allowlist`（`platform="windows"`、`dut.transport="com0com-pair"`、`test_device_allowlist=[]` → 違規）、`test_runtime_digest_ignores_stage_and_marker`（同一組 binary 以 `stage="2.4"` 與 `stage="3"` 建 bundle → `runtime_digest` 相同；換 CLI binary → 不同）。

- [ ] **Step 2：Run** `python3 -m pytest -q tests/test_stage3_ab_manifest.py tests/test_stage3_ab_manifest_posix.py` → Expected: FAIL（`ImportError: cannot import name 'ab_manifest'`）。
- [ ] **Step 3：實作**（agy）依 Interfaces 與規則；sha256 一律 `jsonio.sha256_file`；tree hash 與 `fakes.tree_sha256` 同演算法但獨立實作（不 import 替身）；`source_sha256` 為 manifest 檔本身的 sha256，寫入報告。依 P0 T14 在測試檔頭寫 `pytestmark`。
- [ ] **Step 4：Run** 同上，另跑 `python3 -m pytest -q tests/test_resource_markers.py` → Expected: PASS；a250113 以原生 Windows 執行 `py -3.12 -m pytest -q tests/test_stage3_ab_manifest.py`，主檔全部案例須執行，不得因 symlink 權限而 SKIP。
- [ ] **Step 5：commit** `feat(stage3): 新增 A/B manifest 載入、凍結與案例涵蓋檢查`（含上述兩個測試檔）。

---

## Task 4：A→B 資源釋放驗證（`tools/stage3/release_check.py`）

**測試責任：** gb10 的 Claude session（先提交紅燈測試）
**實作責任：** gb10 的 Claude session；terra 獨立審查一至兩輪，重型／原生執行交編排者或 a250113
**Changelog fragment:** rust-p9-04-release-check.md（已收斂進 `CHANGELOG.md` 0.5.2 段落）
**BLOCKED-OWNER:** BO-P9-15（`WindowsProbe.device_exclusive_open` 在真實 COM 上的實測）；BO-P9-01 的前置。

規格 §15.9.1 第 3 步：「停止 A 的 daemon，確認程序、handle、鎖及相關子程序釋放；釋放不明時立即停止，不開始 B」。

**Files:**
- Create: `tools/stage3/release_check.py`
- Marker（P0 T14 檔內 `pytestmark`，非 YAML 登錄）：`test_stage3_release_check.py` 為 core_portable／memory_only；`test_stage3_release_check_posix.py` 為 posix_only／posix_pty／process_rpc；`test_stage3_release_check_windows.py` 為 windows_native／process_rpc；`test_stage3_release_check_windows_com.py` 不設模組層 marker，`TestComPairFormat` 為 core_portable／memory_only，`TestRealComPair` 為 windows_native／process_rpc／windows_com。
- Test: `tests/test_stage3_release_check.py`（替身驅動的判定邏輯）、`tests/test_stage3_release_check_posix.py`（`PosixProbe` 實測）、`tests/test_stage3_release_check_windows.py`（鎖／PID 子程序實測）、`tests/test_stage3_release_check_windows_com.py`（可攜格式檢查與真 COM 獨占實測，依 class 分層）
- Modify（2026-11-30 編排者裁決「T4（A→B 資源釋放）設計對照」）：`tests/test_resource_report.py` 的 windows_com 已知清單（`users == known` 鎖）加入 `tests/test_stage3_release_check_windows_com.py`，註明真 COM 測試在 `TestRealComPair`、格式檢查為 core_portable；`tests/stage3_fakes.py` 的 `FakeProbe` 只增 `images` 序列與 `process_images`；`tools/stage3/ab_manifest.py` 的 `_number` 拒收 inf／NaN（T3 SPEC-GAP，併入本 Task，測試只增於 `tests/test_stage3_ab_manifest.py`）。
- Modify（2026-12-01 編排者裁決「5B-1 開工時的兩項」第 3 項，於 T5B 5B-1 以獨立 commit 實作）：`tools/stage3/release_check.py` 新增依啟動時間排除（見下方「行為變更」）；`tests/stage3_fakes.py` 的 `FakeProbe` 增 `scan` 序列、`scan_not_before` 與 `scan_by_exe`；`tests/fakes_suites.py` 的 `RecordingProbe` 同步記錄 `scan_by_exe` 的 match_paths。

**Interfaces — Consumes:** `ab_manifest.ReleaseSpec`、`proc.run_json`。
**Interfaces — Produces:**

```python
@dataclass(frozen=True)
class PreStopSnapshot:
    daemon_pid: int | None              # 自 `daemon status` 取得；daemon 未執行為 None
    descendant_pids: tuple[int, ...]
    match_paths: tuple[str, ...]        # daemon_exe realpath，加上 manifest daemon.entry 中的腳本絕對路徑（Python daemon）
    endpoints: tuple[str, ...]
    device_paths: tuple[str, ...]
    lock_paths: tuple[str, ...]
    captured_at: float
    evidence_gaps: tuple[str, ...] = ()   # L1.5 缺 endpoints.json 時記其路徑；每項在 verify_released 產生一個 unknown 的 endpoint check
    not_before: int | None = None         # 2026-12-01 編排者裁決「5B-1 開工時的兩項」第 3 項：boot-relative clock ticks；None 表示不依啟動時間排除
@dataclass(frozen=True)
class ExcludedProcess:                    # 2026-12-01 編排者裁決「5B-1 開工時的兩項」第 3 項
    pid: int
    comm: str
    starttime: int                        # boot-relative clock ticks（/proc/<pid>/stat 第 22 欄）
@dataclass(frozen=True)
class ExeScan:                            # 2026-12-01 編排者裁決「5B-1 開工時的兩項」第 3 項
    pids: tuple[int, ...]
    excluded: tuple[ExcludedProcess, ...]
@dataclass(frozen=True)
class CheckOutcome:
    name: str        # "daemon_pid" | "descendant" | "leaked_daemon" | "endpoint" | "lock" | "device_holders" | "device_exclusive"
    target: str
    status: str      # "released" | "held" | "unknown"
    detail: str
@dataclass(frozen=True)
class ReleaseResult:
    released: bool
    checks: tuple[CheckOutcome, ...]
    elapsed_s: float
class ReleaseProbe(Protocol):
    def pid_alive(self, pid: int) -> bool | None: ...
    def descendants(self, pid: int) -> tuple[int, ...] | None: ...
    def pids_by_exe(self, match_paths: Sequence[str]) -> tuple[int, ...] | None: ...
    def scan_by_exe(self, match_paths: Sequence[str], *, not_before: int | None) -> ExeScan | None: ...   # 見「行為變更」；pids_by_exe(p) 等同 scan_by_exe(p, not_before=None) 的 pids
    def process_images(self, pid: int) -> tuple[str, ...] | None: ...   # 該程序實際映像（POSIX 含 cmdline 中的 .py）；已結束或讀不到 → None
    def endpoint_connectable(self, endpoint: str) -> bool | None: ...
    def lock_acquirable(self, path: str) -> bool | None: ...
    def device_holders(self, path: str) -> tuple[tuple[int, ...], int] | None: ...   # (持有者 pids, 無法讀取的他 uid 程序數)
    def device_exclusive_open(self, path: str) -> bool | None: ...
class PosixProbe: ...     # 實作 ReleaseProbe
class WindowsProbe: ...   # 實作 ReleaseProbe（ctypes）
def default_probe() -> ReleaseProbe        # os.name == "nt" → WindowsProbe()，否則 PosixProbe()
def capture_pre_stop(cli_exe: Path, env: Mapping[str, str], spec: ReleaseSpec, *, daemon_exe: Path, entry_scripts: Sequence[str] = (),
                     endpoint: str | None = None, status_timeout_s: float = 15.0,
                     run: Runner = run_cmd, probe: ReleaseProbe | None = None, clock: Callable[[], float] = time.monotonic,
                     not_before: int | None = None) -> PreStopSnapshot
    # endpoint 對應 manifest 頂層 endpoint；None 時採 spec.endpoints[0]。argv 固定為 [cli, "--endpoint", 查詢端點, "daemon", "status"]；
    # status_timeout_s 只作為 runner 的 timeout，argv 不帶 --timeout。entry_scripts 只放 daemon.entry 中位於 bundle 內的路徑
    # （Windows Python daemon 含 py/python.exe；不得含 bundle 外的系統直譯器）。
def snapshot_from_endpoints(endpoints_json: Path | None, spec: ReleaseSpec, *, match_paths: Sequence[str],
                            clock: Callable[[], float] = time.monotonic, not_before: int | None = None) -> PreStopSnapshot
    # L1.5：func-test 自管 daemon，suite 結束時 daemon 已停；daemon_pid=None，endpoints／device_paths／lock_paths 取 spec 與
    # suite adapter 寫的 endpoints.json（{"endpoints":[…],"device_paths":[…],"lock_paths":[…]}，Task 5B）之聯集（保序去重）；spec
    # 的空字串保留並由 verify 判 unknown；endpoints.json 欄位仍拒收空字串。
    # None 或缺檔記 evidence gap（None 的 target 固定為 <endpoints.json:none>），存在檔案必須包含三個字串陣列欄位。
    # POSIX 下會檢查 match_paths 中存在檔案的 setuid／setgid 位元；Linux 另拒絕有 security.capability 的檔案。
    # 兩個快照建構函式的 not_before 原樣存入快照；不是 None 也不是非負整數（bool 不算）→ HARNESS_RELEASE_UNCONFIRMED，訊息含 not_before。
def boot_ticks_now() -> int | None
    # 2026-12-01 編排者裁決「5B-1 開工時的兩項」第 3 項：floor(time.clock_gettime(time.CLOCK_BOOTTIME) × os.sysconf("SC_CLK_TCK"))，與 /proc/<pid>/stat 第 22 欄同一時鐘。
    # 必須向下取整：同一 tick 內稍後啟動的程序 starttime 等於 not_before，不會被排除。沒有 CLOCK_BOOTTIME（非 Linux）、
    # 任一呼叫丟例外、tick 率不是正整數，或時鐘值為負、NaN、inf → None。
def verify_released(snap: PreStopSnapshot, spec: ReleaseSpec, *, probe: ReleaseProbe | None = None,
                    clock: Callable[[], float] = time.monotonic, sleep: Callable[[float], None] = time.sleep) -> ReleaseResult
PRODUCT_DEVICE_FLOCK: bool = True   # 前提證據：Python tests/test_stage0_uart_exclusive.py::test_close_clears_tiocexcl_reopen_with_master_open（close 先 TIOCNXCL 再 LOCK_UN）與 ::test_external_open_without_flock_is_rejected；Rust crates/sw-pal/tests/serial_posix_process.rs::cap_posix_pty__holder_exit_releases_flock_excl_persists_while_master_open 及 crates/sw-pal/src/serial/posix.rs 的 open→flock→TIOCEXCL 序。False 時 root 或具 CAP_SYS_ADMIN 下 device_exclusive 一律 unknown
ROOT_DEVICE_PROBE_VERIFIED: bool = False   # root 或具 CAP_SYS_ADMIN 下的 TIOCGEXCL／flock 判定經實測驗證後才改 True；之前該類程序沒有持有證據時判 unknown
TIOCGEXCL: int                      # Linux 0x80045440（_IOR('T', 0x40, int)）；Python termios 沒有此常數
```

**2026-11-30 編排者裁決「T4（A→B 資源釋放）設計對照」（依 OD-112，擁有者可推翻）對上述介面與下表的補充**：
- `capture_pre_stop` 採嚴格語意：
  - `daemon status` rc=0、`ok` 為真且 `pid` 為正整數，才記 `daemon_pid`；`running:false` 仍記 pid；缺 pid 一律 `HARNESS_RELEASE_UNCONFIRMED`。
  - 只有 rc=2 且 stdout 為 `error_code=="SOCKET_ERROR"`、spec 有端點，而且端點全部確認已關閉，才判 `daemon_pid=None`。
  - TIMEOUT、INVALID_ENDPOINT、空 stdout、rc=1、逾時等其餘情況一律 `HARNESS_RELEASE_UNCONFIRMED`。
  - 產品實測（2026-11-30，Rust CLI）：daemon 沒在跑時 rc=2、stdout 是一行 `{"error_code":"SOCKET_ERROR","message":…,"ok":false}`；daemon 卡住時同樣 rc=2，內容是 `TIMEOUT`。
- **停 A 之前的正向對照**：`daemon_pid` 已知時，每個端點必須連得上、每個鎖必須取不到，`descendants`／`process_images` 必須可讀，否則 `HARNESS_RELEASE_UNCONFIRMED`。目的是避免路徑寫錯時檢查空轉而放行。任何空字串或不合法的 spec 資源路徑都保留並 fail closed。
- `capture_pre_stop` 的 endpoint 非 None 時，該實際 status 端點先於 `spec.endpoints` 保序去重後同時納入停前正向對照與停後快照；endpoint 為 None 時，必須以合法的 `spec.endpoints[0]` 帶 `--endpoint` 查詢 status，並納入檢查。spec 沒有端點或第一項不合法時，沒有可信查詢目標，必須以 `HARNESS_RELEASE_UNCONFIRMED` 結束。
- `match_paths` 依序去重：`daemon_exe` 的 realpath、`entry_scripts` 的 realpath、`process_images(daemon_pid)`。L2/L3 的 daemon 實際從 `versions/<v>/bin` 執行，只比對 bundle 內路徑會漏掉殘留 daemon。
- **路徑合法性**（與執行 host 無關）：
  - 鎖路徑、unix 端點路徑必須是 POSIX 或 Windows 的絕對路徑，不得以 `~` 開頭，也不得含 `{`、`}`；`unix://` 前綴依 SC-10 去掉後再判斷。
  - TCP 端點只接受 `tcp://<IPv4 或 IPv6 數字位址>:<port>`；host 以 `ipaddress.ip_address` 驗證，port 必須是 1–65535 的整數。hostname（含 `localhost`）不合法；數字位址只建立一次連線。
  - 裝置路徑另接受 COM 埠名稱（例如 COM7，或加上 `\\.\` 前綴的寫法）。
  - 每個裝置路徑不論 probe 能力或 `device_open_probe` 設定，都先做合法性檢查。不合法時只產生一個 unknown：probe 支援 holder 時名稱為 `device_holders`，否則為 `device_exclusive`；detail 記「不合法裝置路徑」，且不呼叫任何裝置 probe。合法路徑才依能力與設定選擇實際 probe。
  - Windows 的實際鎖檔探測要求磁碟機根路徑或完整 UNC（`ntpath.splitdrive(path)[0]` 非空，UNC 必須含 server/share）；core 的跨平台合法性仍接受 POSIX 或 Windows 絕對路徑。Windows probe 遇到沒有磁碟機的根目錄路徑時回 unknown，不開檔。
- **timing**：`timeout_s`、`poll_s` 必須是有限正數，否則 `HARNESS_RELEASE_UNCONFIRMED`；以 `deadline = start + timeout_s` 截斷睡眠，`elapsed_s = min(timeout_s, max(0.0, now - start))`，不超過 timeout。
- **L1.5 證據缺口**：suite adapter 的端點清單檔（Task 5B 寫的 endpoints.json）缺檔時，`evidence_gaps` 記其路徑，每項產生一個 name 為 endpoint、target 為該路徑、status 為 unknown 的 `CheckOutcome`，detail 寫明缺檔；格式錯誤則 `HARNESS_RELEASE_UNCONFIRMED`。
- **SPEC-GAP**：
  - L1.5 使用 docker 時，A/B 只用 DUT 單獨進容器的拓樸，daemon 留在 harness 端，PID namespace 與路徑以 harness 端為準（2026-12-01 編排者裁決「T5B（suite adapter）設計對照」第 2 項）。T4 維持只支援 host。
  - root 或具 CAP_SYS_ADMIN 權限時的 TIOCEXCL 與 flock 判定只有受控反例，沒有實測（目前沒有 root 實測環境），待 a250113 或具 root／CAP_SYS_ADMIN 權限的 runner 驗證。驗證完成前 `ROOT_DEVICE_PROBE_VERIFIED` 維持 False：release gate 的 L1.5／L2 若以 root 或具 CAP_SYS_ADMIN 權限執行，沒有持有證據時 `device_exclusive` 判 unknown，有持有證據時判 held，永不判 released。
  - COM pair 分層：可攜的 `TestComPairFormat` 使用固定反例呼叫 `_com_pair()`，驗證格式、兩端重複與缺埠判定，不檢查執行環境的 `SW_TEST_COM_PAIR`。實際環境值由原生 Windows 的 `TestRealComPair` 呼叫 `_com_pair()` 檢查，非空格式錯誤即 FAIL；空字串依 `tests/conftest.py` 視同未設定並 skip，記為證據不足。
- **殘留 TIOCEXCL**（2026-11-30 實測）：持有者被 SIGKILL 而 pty master 仍開著時，TIOCEXCL 旗標殘留，新 open 仍是 EBUSY，`/proc/locks` 卻是空的、也掃不到持有者。此時判 held（fail closed），與 B 也開不了裝置的事實一致。處理方式是先關閉殘留的 pty master，或對該 session 重新 attach；`release_check` 的 docstring 與 T17 runbook 都須寫明。

判定規則（每次輪詢全部重測；全部 `released` 即提早結束；逾 `spec.timeout_s` 以最後一次結果為準）：

| check | released 條件 | held 條件 | unknown |
|---|---|---|---|
| `daemon_pid` | `pid_alive(pid) is False` | `True` | `None` |
| `descendant`（每個 pid） | `pid_alive is False` | `True` | `None` |
| `leaked_daemon` | `scan_by_exe(match_paths, not_before=snap.not_before)` 的 `pids == ()`（排除本程序 pid），且 `excluded` 合法（見「行為變更」） | `pids` 非空 | `None`、不是 `ExeScan`，或 `excluded` 不合法 |
| `endpoint`（每個） | `endpoint_connectable is False` | `True` | `None`（例如連線逾時） |
| `lock`（每個） | `lock_acquirable is True` | `False` | `None` |
| `device_holders`（probe 支援時，每個；WindowsProbe 不支援） | `((), 0)`；或 `((), n>0)` 且 `spec.accept_unreadable_holders` | pids 非空（即使設了 accept） | `None`；或 `unreadable>0` 且未設 `accept_unreadable_holders`（部分掃描不是安全證明，§6.2） |
| `device_exclusive`（`spec.device_open_probe` 為 True，每個） | `True`（root 或具 CAP_SYS_ADMIN 權限時另需 `ROOT_DEVICE_PROBE_VERIFIED` 與 `PRODUCT_DEVICE_FLOCK` 皆為 True） | `False`（Windows：5 或 32；POSIX：EBUSY、flock 被持有，或 root／CAP_SYS_ADMIN 下 TIOCGEXCL=1；root／CAP_SYS_ADMIN 下僅限 `PRODUCT_DEVICE_FLOCK` 為 True） | `None`（裝置不存在、權限或其他錯誤；root／CAP_SYS_ADMIN 下讀不到 TIOCGEXCL、`ROOT_DEVICE_PROBE_VERIFIED` 為 False 且無持有證據；root／CAP_SYS_ADMIN 下 `PRODUCT_DEVICE_FLOCK` 為 False 時一律 None，不開檔） |

`released = all(c.status == "released")`；**任何 `unknown` 即 `released=False`**。每個 `device_holders` outcome 的 `detail` 記 `unreadable=<n>` 與 `accept_unreadable_holders=<bool>`，Task 6 原樣寫入報告。

平台實作（本段為現行規則）：
- `PosixProbe.pid_alive`：讀 `/proc/<pid>/stat`；狀態 `Z` → False；程序不存在時以 `kill(pid, 0)` 複核，`ESRCH` → False、成功或 `EPERM` → True；`PermissionError` → True，其他不可確認錯誤 → None。`descendants` 以 `/proc/[0-9]*/stat` 建 ppid 樹。`descendants`、`pids_by_exe`、`device_holders` 在 `/proc` 掛載帶非零／非 `off` 的 `hidepid=`，或 mountinfo 不可讀時一律回 None。
- `PosixProbe.pids_by_exe`：以 `/proc/<pid>/exe` 正規化映像或 `/proc/<pid>/cmdline` 的參數比對 `match_paths`；exe 的 ` (deleted)` 尾綴先移除。若 exe 不可讀，先檢查 cmdline；cmdline 不相符時讀 `Uid:` 的 real、effective、saved、fs 四欄。只有四欄都不等於 harness 的 euid 與 ruid，才可排除候選 PID；任一欄相等、UID 資料不可讀／格式錯誤，或 harness euid 為 0，都使整體掃描回 None。POSIX 的 `capture_pre_stop` 與 `snapshot_from_endpoints` 共用啟動鏈檢查：檢查各自啟動鏈或 `match_paths` 中存在的檔案，帶 setuid／setgid 位元即拒絕；Linux 另以 `os.getxattr(path, "security.capability")` 檢查檔案 capability，有屬性即拒絕。`ENODATA`、`ENOTSUP`、`EOPNOTSUPP` 視為沒有 capability；其他錯誤一律 `HARNESS_RELEASE_UNCONFIRMED`；不存在的路徑忽略，無法檢查權限位元則拒絕。
- **行為變更：leaked daemon 掃描依啟動時間排除（2026-12-01 編排者裁決「5B-1 開工時的兩項」第 3 項，於 T5B 5B-1 以獨立 commit 實作）**：
  - **背景**：一般使用者的 session 常有同 uid、但不可 dump 的程序，例如 systemd --user、(sd-pam)、gpg-agent、ssh-agent，以及 setuid 的 fusermount3。這些程序的 exe 讀不到，依上一條規則整體掃描恆為 None；即使 harness 不是 root，leaked daemon 也無法判定。
  - **新增 `scan_by_exe(match_paths, *, not_before)`**：`pids_by_exe(match_paths)` 等同 `scan_by_exe(match_paths, not_before=None)` 的 `pids`（None 時為 None），行為不變。
  - **時鐘**：`not_before` 與程序啟動時間都用 boot-relative clock ticks。`not_before` 由 `boot_ticks_now()` 取得；程序啟動時間取 /proc/<pid>/stat 第 22 欄，comm 取同檔第 2 欄。以最後一個 `)` 切分（comm 可含空白與括號），第 22 欄必須是 ASCII 十進位數字（不接受正負號、底線）。
  - **排除條件**：只適用於「exe 讀不到、cmdline 不相符，且依上一條規則原本會使掃描回 None」的候選程序。
    - 啟動時間嚴格早於 `not_before` → 排除，記為 `ExcludedProcess(pid, comm, starttime)`。
    - stat 缺檔或讀取失敗、格式不符、第 22 欄不是十進位整數，或啟動時間不早於 `not_before` → 照舊使整體回 None。
    - `not_before` 為 None → 不排除。
  - **不受影響的部分**：exe 讀得到的程序照舊比對，不受 `not_before` 影響；cmdline 不可讀的直譯器程序、相對 `.py` 參數無法解析等其他 unknown 條件不變。
  - **釋放證據**：`verify_released` 的 leaked_daemon 檢查改用 `scan_by_exe(snap.match_paths, not_before=snap.not_before)`，detail 為 JSON：`{"pids":[…],"excluded":[{"pid":…,"comm":…,"starttime":…}],"not_before":…}`（excluded 依 probe 回傳順序），被排除的程序逐一留在釋放證據中，供稽核。
    - 結果不是 `ExeScan`、`excluded` 不是序列，或任一項不是 `ExcludedProcess`、pid 不是正整數、comm 不是字串、starttime 不是非負整數（bool 不算）→ unknown。
    - `snap.not_before` 為 None 卻有排除項，或任一排除項的 starttime 不早於 `snap.not_before` → unknown（防止 probe 與快照不一致時默默放行）。
  - **Windows**：`WindowsProbe.scan_by_exe` 以 `self.pids_by_exe` 實作（子類覆寫 `pids_by_exe` 時一併生效），不使用 `not_before`，`excluded` 恆為空，判定不變。
  - **T6 的用法**：見 Task 6 執行序第 1 步的 `not_before`。
  - **補充：排除執行中的 setuid 程式（2026-12-23 編排者裁決「leaked daemon 判定補充（N-03 實跑後）」）**：同機其他工作以 `sudo` 啟動的程序（`Uid: 1000 0 0 0`、exe 讀不到、啟動於 `not_before` 之後）讓上一條的掃描恆回 None。
    - **新增引數**：`scan_by_exe(match_paths, *, not_before, image_checked=False)`、`settled_exe_scan(..., image_checked=False)`、`PreStopSnapshot.image_checked`（預設 False）。`image_checked` 是呼叫端對受測映像做的檢查結果；沒傳等同沒做。`pids_by_exe` 不帶，等同未確認。
    - **映像檢查**：`launch_images_verified(paths)`——每個路徑都存在、沒有 setuid／setgid 位元、`security.capability` 確認沒有（`ENODATA`／`ENOTSUP`／`EOPNOTSUPP` 視為沒有），且在 Linux 有 `os.getxattr` 才回 True；比 `capture_pre_stop`／`snapshot_from_endpoints` 的啟動鏈檢查嚴格（後者略過不存在的路徑與缺 `os.getxattr`），任何無法確認的情況都回 False，不拋例外。兩個建快照的函式依 `match_paths` 填入 `image_checked`；兩個 suite 收尾掃描先對比對路徑呼叫它，再傳入 `settled_exe_scan`。
    - **排除條件**（全部成立才排除，記為 `ExcludedProcess(pid, comm, starttime, uids, reason="uid_switched_image_verified")`）：`image_checked` 為 True；exe 讀不到且 cmdline 不相符、啟動時間不早於 `not_before`（早於的照上一條排除）；harness 不是 root 且 euid 等於 ruid；`status` 的 real UID 等於 harness 的 UID，effective、saved、fs 三欄都不等於；stat 讀得到 starttime；排除前再讀一次 `Uid:` 與第一次相同。
    - **照舊回 None**：映像檢查沒做或結果不明；四欄都等於 harness UID；real 與 effective 都等於 harness UID 而 saved 或 fs 不同；其餘只要有一欄等於 harness UID；`status` 讀不到、欄位不足或格式錯；掃描途中 UID 改變；harness 為 root 或 euid 不等於 ruid。exe 讀得到且是受測映像的程序照舊列為殘留。
    - **釋放證據**：`leaked_daemon` 的 detail 與 suite 稽核紀錄，每個被排除的 setuid 程序另帶 `uids`（四個 UID）與 `reason`；舊式排除項格式不變。`validate_exe_scan(..., image_checked)` 只在 `image_checked` 為 True 時接受這類排除項，且不套用「啟動時間須早於 `not_before`」。
- `PosixProbe.endpoint_connectable`：`unix://` 或絕對路徑走 `AF_UNIX`，數字 IPv4／IPv6 的 `tcp://ip:p` 走一次 TCP 連線；hostname、相對 `unix://` 路徑及解析錯誤不合法／回 None，連線拒絕／路徑不存在回 False，逾時回 None。`lock_acquirable` 不得以 `O_CREAT` 開檔；不存在回 True，既有檔以 `flock(LOCK_EX|LOCK_NB)` 探測，成功解鎖回 True、`BlockingIOError` 回 False，其他錯誤回 None。
- `PosixProbe.device_holders`：以 `/proc/<pid>/fd/N` 與裝置的 `(st_dev, st_ino)` 比對；讀取權限不足的程序計入 `unreadable`，proc 掃描本身失敗回 None。`device_exclusive_open` 開啟後必須關閉 fd；非 root 且不具 CAP_SYS_ADMIN 時以 `TIOCEXCL`／flock 的持有證據判 False，無持有證據判 True。euid 為 0 或 `CapEff` 第 21 位（CAP_SYS_ADMIN）為 1 時，`PRODUCT_DEVICE_FLOCK` 為 False 就直接回 None、不開檔；否則因 TIOCEXCL 不足以保護 open，改讀 TIOCGEXCL，再以產品在裝置 fd 上取 flock 的前提（`PRODUCT_DEVICE_FLOCK`）檢查；TIOCGEXCL=1 或 flock 被持有判 False。沒有持有證據時，只有 `ROOT_DEVICE_PROBE_VERIFIED` 與 `PRODUCT_DEVICE_FLOCK` 都為 True 才判 True，否則回 None；能力資料格式錯誤／不可讀或 TIOCGEXCL 不可讀也回 None。
- `WindowsProbe.pid_alive` 以 `WaitForSingleObject(h, 0)` 判斷，避免 `GetExitCodeProcess` 的 259 結束碼歧義；存取被拒判 True。`descendants`／`pids_by_exe` 以 Toolhelp snapshot 與 `QueryFullProcessImageNameW` 取得程序資訊。`endpoint_connectable` 只接受數字 IPv4／IPv6 TCP 端點，且只建立一次連線；hostname 不合法，逾時為 5 秒且回 None。`lock_acquirable` 以 `msvcrt.locking(fd, LK_NBLCK, 1)` 與 SC-10 的 `LockFileEx` 互斥，且實際開檔前要求帶磁碟機的絕對路徑或完整 UNC；無磁碟機的根目錄路徑回 None。`device_holders` 恆回 None 且不納入 Windows 判定；`device_exclusive_open` 使用 `CreateFileW` 獨占開 COM，成功後關閉 handle；錯誤碼 5／32 判 False，檔案不存在或其他無法確認錯誤回 None，COM 前綴不得重複加。
- **殘留 TIOCEXCL**（2026-11-30 實測）：持有者被 SIGKILL 而 pty master 仍開著時，TIOCEXCL 旗標殘留，新 open 仍是 EBUSY，`/proc/locks` 卻是空的、也掃不到持有者。此時判 held（fail closed），與 B 也開不了裝置的事實一致。處理方式是先關閉殘留的 pty master，或對該 session 重新 attach；`release_check` 的 docstring 與 T17 runbook 都須寫明。
- 實機（`dut.kind=="hardware"`）預設 `device_open_probe: false`：開啟真實 USB-UART 可能改變 DTR／RTS 而影響 DUT；改由 `daemon_pid`、`descendant`、`leaked_daemon` 推定 handle 已隨程序結束關閉。com0com DUT-side pair 的 L1.5 設為 true。

**Steps:**

- [ ] **Step 1：寫失敗測試**（haiku）四個檔案；`tests/test_stage3_release_check.py`（`pytestmark = [core_portable, memory_only]`）與 `tests/test_stage3_release_check_posix.py`（`pytestmark = [posix_only, posix_pty, process_rpc]`）的關鍵測試：

```python
from __future__ import annotations

import os
import subprocess
import sys
import time

import pytest

import stage3_fakes as fakes
from tools.stage3 import release_check
from tools.stage3.ab_manifest import ReleaseSpec


def _spec(**kw):
    base = dict(timeout_s=1.0, poll_s=0.2, endpoints=("/tmp/sw-x.sock",), device_paths=(), lock_paths=(), device_open_probe=False,
                accept_unreadable_holders=False)
    base.update(kw)
    return ReleaseSpec(**base)


def _snap(pid=4242, **kw):
    base = dict(daemon_pid=pid, descendant_pids=(), match_paths=("/b/bin/serialwrapd",), endpoints=("/tmp/sw-x.sock",),
                device_paths=(), lock_paths=(), captured_at=0.0)
    base.update(kw)
    return release_check.PreStopSnapshot(**base)


def test_fake_probe_conforms_to_protocol():
    names = {n for n in dir(release_check.ReleaseProbe) if not n.startswith("_")}
    assert names <= set(dir(fakes.FakeProbe))


def test_unreadable_holders_are_unknown():
    clock = fakes.FakeClock()
    probe = fakes.FakeProbe(holders={"/dev/ttyUSB0": [((), 2)]})
    snap = _snap(device_paths=("/dev/ttyUSB0",))
    r = release_check.verify_released(snap, _spec(device_paths=("/dev/ttyUSB0",)), probe=probe, clock=clock.now, sleep=clock.sleep)
    assert r.released is False and [c.status for c in r.checks if c.name == "device_holders"] == ["unknown"]
    r2 = release_check.verify_released(snap, _spec(device_paths=("/dev/ttyUSB0",), accept_unreadable_holders=True), probe=probe,
                                       clock=clock.now, sleep=clock.sleep)
    assert r2.released is True


def test_unknown_is_never_released():
    clock = fakes.FakeClock()
    probe = fakes.FakeProbe(pid_alive={4242: [None]})
    r = release_check.verify_released(_snap(), _spec(), probe=probe, clock=clock.now, sleep=clock.sleep)
    assert r.released is False
    assert {c.name: c.status for c in r.checks}["daemon_pid"] == "unknown"


def test_polls_until_released():
    clock = fakes.FakeClock()
    probe = fakes.FakeProbe(pid_alive={4242: [True, True, False]}, endpoint={"/tmp/sw-x.sock": [True, False]})
    r = release_check.verify_released(_snap(), _spec(timeout_s=5.0), probe=probe, clock=clock.now, sleep=clock.sleep)
    assert r.released is True
    assert 0.4 <= r.elapsed_s <= 0.6


def test_timeout_reports_held_lock():
    clock = fakes.FakeClock()
    probe = fakes.FakeProbe(lock={"/r/serialwrapd.lock": [False]})
    r = release_check.verify_released(_snap(lock_paths=("/r/serialwrapd.lock",)), _spec(lock_paths=("/r/serialwrapd.lock",)),
                                      probe=probe, clock=clock.now, sleep=clock.sleep)
    assert r.released is False
    assert [c.status for c in r.checks if c.name == "lock"] == ["held"]
    assert r.elapsed_s >= 1.0


def test_device_open_probe_not_called_when_disabled():
    # 更正（2026-11-30 編排者裁決「T4（A→B 資源釋放）設計對照」）：FakeProbe.calls 記的鍵是 "exclusive"，舊寫法比對方法名永遠成立；另有正向對照
    # test_device_open_probe_called_when_enabled。
    clock = fakes.FakeClock()
    probe = fakes.FakeProbe()
    release_check.verify_released(_snap(device_paths=("COM7",)), _spec(device_paths=("COM7",), device_open_probe=False),
                                  probe=probe, clock=clock.now, sleep=clock.sleep)
    assert ("exclusive", "COM7") not in probe.calls


# tests/test_stage3_release_check_posix.py
def test_posix_probe_sees_pty_holder_then_release():
    import pty
    master, slave = pty.openpty()
    slave_path = os.ttyname(slave)
    os.close(slave)
    child = subprocess.Popen([sys.executable, "-c",
                              f"import os,time; fd=os.open({slave_path!r}, os.O_RDWR|os.O_NOCTTY); time.sleep(30)"])
    probe = release_check.default_probe()
    try:
        deadline = time.monotonic() + 5
        while child.pid not in (probe.device_holders(slave_path) or ((), 0))[0] and time.monotonic() < deadline:
            time.sleep(0.05)
        assert child.pid in probe.device_holders(slave_path)[0]
        assert probe.pid_alive(child.pid) is True
        child.kill()
        child.wait()
        assert probe.pid_alive(child.pid) is False
        assert child.pid not in (probe.device_holders(slave_path) or ((), 0))[0]
    finally:
        if child.poll() is None:
            child.kill()
        os.close(master)
```

其餘：

| 測試名 | 檔案 | 斷言 |
|---|---|---|
| `test_descendant_alive_blocks` | core | `descendant_pids=(9,)`、`pid_alive={9:[True]}` → `released is False`，`descendant` 為 `held` |
| `test_leaked_daemon_blocks` | core | `by_exe={"/b/bin/serialwrapd":[(77,)]}` → `leaked_daemon` 為 `held` |
| `test_endpoint_timeout_is_unknown` | core | `endpoint={...:[None]}` → `unknown`、`released False` |
| `test_capture_pre_stop_reads_daemon_pid` | core | RecordingRunner `cli:daemon status` 回 `{"ok":true,"running":true,"pid":55}` → `snap.daemon_pid == 55` |
| `test_capture_pre_stop_daemon_down` | core | `daemon status` rc=2 且 stdout 為產品的 `SOCKET_ERROR` JSON、端點全部已關 → `daemon_pid is None`，`match_paths` 仍含 daemon_exe realpath（更正：rc=2 本身不代表已停） |
| `test_snapshot_from_endpoints_merges` | core | `endpoints.json` 列 `/tmp/a.sock`、spec 列 `/tmp/b.sock` → `snap.endpoints == ("/tmp/b.sock","/tmp/a.sock")`、`daemon_pid is None`、`evidence_gaps == ()` |
| `test_posix_unreadable_counted` | posix | 以 monkeypatch 讓一個 `/proc/<pid>/fd` 丟 `PermissionError` → 回傳 `unreadable == 1` |
| `test_posix_lock_probe` | posix | 子程序 `flock` 持有暫存檔 → `lock_acquirable is False`；子程序結束 → `True` |
| `test_posix_unix_socket_probe` | posix | 綁定 AF_UNIX 監聽 → `True`；關閉並刪檔 → `False` |
| `test_posix_pids_by_exe_matches_cmdline_script` | posix | 子程序 `python3 /tmp/x/serialwrapd.py` → `pids_by_exe(["/tmp/x/serialwrapd.py"])` 含其 pid |
| `test_verify_released_records_excluded_processes` | core | 2026-12-01 編排者裁決「5B-1 開工時的兩項」第 3 項。FakeProbe 的 scan 回 `pids=()` 且有兩筆 excluded、快照 `not_before=12345` → released；detail JSON 含兩筆 excluded 與 `not_before`；probe 收到 12345，未呼叫 by_exe。快照沒有 `not_before` 時 probe 收到 None、detail 的 `not_before` 為 null |
| `test_verify_released_leaked_pid_with_exclusions_is_held` | core | `pids=(77,)` 加一筆 excluded → held，detail 同時列出兩者 |
| `test_verify_released_rejects_inconsistent_exclusions` | core | 快照沒有 `not_before` 卻有排除項、starttime 等於或晚於 `not_before`、pid 為 0 或 bool、comm 為 None、starttime 為負數、bool 或浮點數、排除項不是 `ExcludedProcess` → unknown |
| `test_verify_released_malformed_scan_is_unknown` | core | scan 回 None、bare tuple，或 `excluded` 為 None → unknown |
| `test_snapshot_builders_store_not_before` | core | `snapshot_from_endpoints`／`capture_pre_stop` 原樣保存 `not_before`（含 0），未傳時為 None |
| `test_snapshot_builders_reject_invalid_not_before` | core | `not_before` 為 -1、True、1.5、"100" → 兩個建構函式都 `HARNESS_RELEASE_UNCONFIRMED`，訊息含 not_before |
| `test_boot_ticks_now_is_portable` | core | 回 None 或非負整數，不拋例外 |
| `test_posix_scan_excludes_unreadable_started_before_run` | posix | 同 uid、exe 讀不到的候選，stat 第 22 欄為 100，comm 為 `daemon` 或含括號的 `x) 9 9 (y`，`not_before=101` → `scan_by_exe(...).pids == ()`、`excluded == (ExcludedProcess(321, comm, 100),)`；同一候選 `pids_by_exe(...)` 與 `not_before=None` 的掃描仍為 None |
| `test_posix_scan_unreadable_started_at_or_after_run_is_unknown` | posix | 同上，但 starttime 為 101 或 150（不早於 `not_before=101`）→ None |
| `test_posix_scan_unreadable_starttime_is_unknown` | posix | stat 缺檔、是目錄（讀取失敗）、第 22 欄為 `abc`、負數、`1_00`、`+100`、欄位不足、沒有括號，或 `not_before=None` → None |
| `test_posix_scan_starttime_does_not_affect_readable_exe` | posix | 真實子程序（複製的 sleep 映像）exe 可讀：`not_before` 為 0 或 2**62 時 `pids` 都含其 pid、`excluded` 為空；不相符的路徑 → `pids == ()`、`excluded == ()` |
| `test_posix_boot_ticks_now_matches_proc_starttime_clock` | posix | 本程序 stat 第 22 欄 < `boot_ticks_now()` ≤ 之後啟動的子程序 stat 第 22 欄（同一時鐘） |
| `test_posix_boot_ticks_now_uses_boottime` | posix | 替換 `clock_gettime`／`sysconf`：12.349 秒 × 100 → 1234（向下取整）、× 1000 → 12349、0.0 → 0，且只以 `CLOCK_BOOTTIME` 呼叫；時鐘丟 OSError、sysconf 丟 OSError 或 ValueError、tick 率為 0 或 -1、時鐘為負、NaN、inf → None |
| `test_posix_boot_ticks_now_without_boottime_is_none` | posix | `time` 沒有 `CLOCK_BOOTTIME` → None |
| `test_windows_lock_probe` | windows | 子程序 `msvcrt.locking` 持有 → `False`；結束 → `True` |
| `test_windows_pid_alive` | windows | 子程序存活 `True`、結束後 `False` |
| `TestComPairFormat` | core_portable | 使用固定反例呼叫 `_com_pair()`，驗證格式、兩端重複及缺埠判定；不讀取環境中的 `SW_TEST_COM_PAIR`，也不開 COM |
| `TestRealComPair.test_exclusive` | windows_com | 原生 Windows 讀取實際 `SW_TEST_COM_PAIR` 並呼叫 `_com_pair()`；未設定或空字串時由 conftest 視同未設定、skip 並記 CAPABILITY_SKIP（證據不足），非空格式錯誤即 FAIL；子程序以 share=0 開 COMa → `device_exclusive_open("COMa") is False`；關閉後 `True` |

依同一裁決，紅燈另含：plan 更正 3（p9a core 檔中用到 symlink 的兩個 PosixProbe 測試移到 posix 檔，core 不得做平台 skip）、各裁決項的反例（含 root 模式「持有者設了 TIOCEXCL 卻沒取 flock」與 `PRODUCT_DEVICE_FLOCK=False` 兩個反例）。裁決 4 前提引用既有產品測試：Python `tests/test_stage0_uart_exclusive.py::test_close_clears_tiocexcl_reopen_with_master_open` 與 `::test_external_open_without_flock_is_rejected`；Rust `crates/sw-pal/tests/serial_posix_process.rs::cap_posix_pty__holder_exit_releases_flock_excl_persists_while_master_open`，並核對 `crates/sw-pal/src/serial/posix.rs` 的 open 序。不在 Stage 3 測試內 import `sw_core`。

- [ ] **Step 2：Run** `python3 -m pytest -q tests/test_stage3_release_check.py tests/test_stage3_release_check_posix.py` → Expected: FAIL（`ImportError`）。Windows 部分以 `py -3.12 -m pytest -q tests/test_stage3_release_check.py tests/test_stage3_release_check_windows.py tests/test_stage3_release_check_windows_com.py`（經 WSL interop 在擁有者 Windows 主機本機目錄執行，arch §9.4）→ Expected: FAIL。
- [ ] **Step 3：實作**（luna）依判定表與平台實作。輪詢迴圈：`start = clock()`、`deadline = start + timeout_s`；每輪先取 `outcomes = _evaluate(...)` 與 `now = clock()`，全部 released 即回傳；以 `elapsed_s = min(timeout_s, max(0.0, now - start))` 計算 elapsed；若 `deadline - now <= max(1e-12, timeout_s * 1e-15)`，回傳最後 outcomes，否則呼叫 `sleep(min(poll_s, deadline - now))`。ctypes 宣告集中在 `WindowsProbe` 類別內，模組頂層 import 不得在 POSIX 失敗。COM 檔不設模組層 marker：`TestComPairFormat` 標 core_portable／memory_only，只用替身且不得開 COM；`TestRealComPair` 標 windows_native／process_rpc／windows_com。純替身判定留 core 檔，鎖／PID 子程序留 windows 檔（R3-04）。
- [ ] **Step 4：Run** Linux（core＋posix 檔）與 Windows（core＋windows＋windows_com 檔）及 `tests/test_resource_markers.py` → Expected: PASS；`TestRealComPair` 在 `SW_TEST_COM_PAIR` 未設定或為空時顯示 skipped 並於 PR 描述標「證據不足（BO-P9-15）」，不得記為 PASS；可攜 `TestComPairFormat` 以固定反例驗證 helper，實際環境值若有非空格式錯誤則由原生 Windows `TestRealComPair` 呼叫 `_com_pair()` 判 FAIL。T4 交付時須由 a250113 回收有 COM pair 的原生實跑 PASS 才能解除 BO-P9-15，CI skip 不能完成該項驗收。
- [ ] **Step 5：commit** `feat(stage3): 新增 A/B 之間的程序、端點、鎖與裝置釋放驗證`。

---

## Task 5：乾淨 DUT 狀態與實例隔離（`tools/stage3/dut_state.py`）

**測試責任：** gb10 的 Claude session（先提交紅燈測試）
**實作責任：** gb10 的 Claude session；terra 獨立審查一至兩輪，重型／原生執行交編排者或 a250113
**Changelog fragment:** rust-p9-05-dut-state.md（已收斂進 `CHANGELOG.md` 0.5.2 段落）
**BLOCKED-OWNER:** BO-P9-02、BO-P9-03（實機 `dut.reset_argv`／`fingerprint_argv` 由擁有者依 bench 提供並實跑）。

L1.5 的 DUT 與 daemon 由 func-test runner 每個 case 自行啟停（P2 Task 10），本模組**不**啟動模擬器；只負責每側的全新實例目錄、artifact 選定 env，以及 L2／L3 bench 的乾淨狀態檢查。

**Files:**
- Create: `tools/stage3/dut_state.py`
- Marker（P0 T14 檔內 `pytestmark`，非 YAML 登錄）：（`test_stage3_dut_state.py: {class: core_portable, resources: [memory_only]}`、`test_stage3_dut_state_posix.py: {class: posix_only, resources: [memory_only]}`、`test_stage3_dut_state_posix_process.py: {class: posix_only, resources: [process_rpc]}`）
- Test: `tests/test_stage3_dut_state.py`（替身驅動，Linux 與 Windows CI 都跑）、`tests/test_stage3_dut_state_posix.py`（/tmp 暫存 RUN_DIR、權限、symlink 與 cleanup，2026-12-01 編排者裁決「T5（乾淨 DUT 狀態與實例隔離）設計對照」第 12 項）、`tests/test_stage3_dut_state_posix_process.py`（FIFO、state symlink 有界子程序探測）

**Interfaces — Consumes:** `ab_manifest.AbManifest`／`AbSide`／`render_argv`、`proc.Runner`。
**Interfaces — Produces:**

```python
ISOLATED_DIR_KEYS: tuple[str, ...] = ("SERIALWRAP_STATE_DIR", "SERIALWRAP_RUN_DIR", "SERIALWRAP_WAL_DIR", "SERIALWRAP_CONFIG_DIR",
                                       "SERIALWRAP_LOG_DIR", "SERIALWRAP_EVENTS_DIR", "SERIALWRAP_EVENTS_RUNTIME_DIR",
                                       "SERIALWRAP_BY_ID_DIR", "SERIALWRAP_BY_PATH_DIR")   # 與 tests/conftest.py 強制覆寫的 9 個一致
EXPLICIT_KEYS: tuple[str, ...] = ("SERIALWRAP_PROFILE_DIR", "SERIALWRAP_DATA_DIR", "SERIALWRAP_TTYMCU_PATH", "SERIALWRAP_EVENTS_LOG_PATH")
ARTIFACT_KEYS: tuple[str, ...] = ("SERIALWRAP_CLI_EXE", "SERIALWRAP_DAEMON_EXE", "SERIALWRAP_AB_LABEL")   # arch §9.2；P2 func-test／contract_blackbox 依此選 artifact
POPPED_KEYS: tuple[str, ...] = ("SERIALWRAP_ENDPOINT", "SERIALWRAP_TEST_DEVICE_ALLOWLIST")
@dataclass(frozen=True)
class Instance:
    side: str
    round: int
    root: Path
    env: Mapping[str, str]
    report_dir: Path
    run_dir_identity: tuple[int, int] | None = field(default=None, repr=False)  # POSIX RUN_DIR 的 (st_dev, st_ino)
def side_env(base_env: Mapping[str, str], *, side: str, round: int) -> dict[str, str]   # 加 SW_STAGE3_SIDE、SW_STAGE3_ROUND
def artifact_env(m: AbManifest, side: AbSide) -> dict[str, str]
    # {"SERIALWRAP_CLI_EXE": str(side.cli_exe), "SERIALWRAP_DAEMON_EXE": str(side.daemon_exe), "SERIALWRAP_AB_LABEL": f"{cli_kind}-{run_slug}-{side.label.lower()}"}；組法與保留前綴見下方行為段
def fresh_instance(m: AbManifest, side: AbSide, *, round: int, base_dir: Path, base_env: Mapping[str, str] | None = None) -> Instance
def verify_clean(m: AbManifest, inst: Instance, side: AbSide, *, run: Runner = run_cmd,
                 clock: Callable[[], float] = time.monotonic, sleep: Callable[[float], None] = time.sleep,
                 state_dir: Path | None = None) -> list[str]
def cleanup_instance(inst: Instance) -> list[str]
READY_TIMEOUT_S: float = 120.0   # reset 後等待全部板子 READY 的上限
READY_POLL_S: float = 1.0
# Instance.env 為唯讀 mapping（MappingProxyType）；repr 不輸出 env。
```

行為：
以下行為已依2026-12-01 編排者裁決「T5（乾淨 DUT 狀態與實例隔離）設計對照」（依 OD-112，擁有者可推翻）改寫；舊版的「只去除 `POPPED_KEYS`」、「allowlist 為 `test_device_allowlist` 全部 join」、「AB_LABEL＝`{run_id}-{label}`」與 l2／l3 的舊檢查順序都已被取代。

- `fresh_instance`：
  - `round` 必須是正整數，不接受 bool；`side` 必須是 `m.sides` 之一，且 `side.label` 與其位置一致；否則 `HARNESS_MANIFEST_INVALID`，不建立任何目錄。
  - `base_dir` 先 resolve；`root = base_dir / f"r{round}-{side.label}"`。`root` 已存在（含懸空 symlink）→ `HarnessError("HARNESS_DUT_NOT_CLEAN","instance root reused")`，保證 B 不沿用 A 的目錄。POSIX 的 `root` 權限為 0700。`report_dir = root / "report"`，各層都建立。
  - 三層都設 `side_env` 與 `artifact_env`，避免任何層退回預設 Python 基線；Task 6 另以 `verify_run_identity` 核對。
  - `l1.5`：
    - env＝`base_env` 先刪除**全部** `SERIALWRAP_*`（鍵名大小寫不敏感，比照 P2 func-test 的 `build_isolated_env`），再放入 T5 管理的鍵；寫入每個 T5 管理鍵前，先移除同名大小寫變體。
    - 建立 `root/{state,run,wal,config,log,events,events-run,by-id,by-path,profiles,data,install}`；設定 9 個 `ISOLATED_DIR_KEYS` 與 `EXPLICIT_KEYS`（`TTYMCU_PATH=root/run/dev/ttyMCU`、`EVENTS_LOG_PATH=root/events/events.ndjson`）。
    - `SERIALWRAP_INSTALL_ROOT` 指向 `root/install`；`SERIALWRAP_TEST_SYSTEM_CONFIG_PATH` 指向實例內不存在的路徑（例如 `root/config/system-config.yaml`），避免產品退回讀系統設定。
    - `SERIALWRAP_DAEMON_ENV_FILE` 指向實例內**內容為空的檔案**，不得設為空字串：產品可能把空字串當成「未設定」而退回讀預設帳密檔。外層 env 或預設路徑的帳密檔都不得被實例 env 指到，帳密內容也不得出現在實例 env 的值中。
    - RUN_DIR 依**執行主機**決定，不依 manifest 的 platform：POSIX 主機用 `tempfile.mkdtemp(prefix="sw-ab-", dir="/tmp")`（權限 0700，AF_UNIX 107 字元上限，比照 regression `throwaway_env`），成功後立即以 `os.lstat` 記錄 `(st_dev, st_ino)` 至 `Instance.run_dir_identity`，並只把路徑寫入 `root/run-dir.txt`；Windows 主機用 `root/run`，identity 為 `None`。之後任何失敗都要先核對目錄身分，再清除已建立的暫存 RUN_DIR；身分缺失或不符視為清理未完成，沿用原錯誤碼並在訊息附加 `; run dir cleanup failed`。
    - 複製 `m.profile_files` 到 `root/profiles`：來源可以是 repo 外的絕對路徑；攤平後檔名（不分大小寫）重複 → `HARNESS_MANIFEST_INVALID`；sha256 不符或缺檔 → `HARNESS_MANIFEST_DRIFT`。
    - Windows 的 allowlist：只在 `m.platform == "windows"` 且 `dut.transport == "com0com-pair"` 有 `com_pair` 時設定，值只放 `com_pair.daemon_side`（與 func-test 及產品語意一致）。`test_device_allowlist` 的任一元素 strip 後為空，或不分大小寫重複，或沒有宣告 daemon 端 → `HARNESS_MANIFEST_INVALID`（產品遇到 `[""]` 會停用 allowlist）。T3 要求「宣告兩端」的規則保留，作為 manifest 的宣告。沒有 com_pair、或非 Windows 時不設定，外層值一律移除。
    - Windows 的 TCP port 不由 T5 設定；消費端不得從 `inst.env` 推導 endpoint。
  - `l2`／`l3`：不隔離目錄（使用 bench 已安裝實例），env＝`base_env` 以不分大小寫的鍵名去除 `POPPED_KEYS` 後加 side／artifact env；設定 side、artifact 或其他 T5 管理鍵前先移除相同鍵名的大小寫變體。`side_env` 單獨呼叫時亦遵守此規則；外層未管理且互相只差大小寫的鍵原樣保留。artifact 的實際選定由 Task 5B adapter 寫 testbed／realhw config 完成。`m.endpoint` 必須是非空字串，否則 `HARNESS_MANIFEST_INVALID`：Windows 上不帶 endpoint 的 `session list` 可能經 SC-18 自己拉起 daemon。
- `artifact_env`：`SERIALWRAP_CLI_EXE`、`SERIALWRAP_DAEMON_EXE` 取該側路徑；`SERIALWRAP_AB_LABEL = f"{cli_kind}-{run_slug}-{side.label.lower()}"`。
  - `cli_kind` 取自該側 release manifest 的 `components.cli.implementation`（`ab_manifest` 的 `_impl(manifest_doc, "cli")`），只接受 `"rust"` 或 `"python"`；其他值、缺欄位或非字串 → `HARNESS_MANIFEST_INVALID`。因此 label 是否以 `rust` 開頭，必然與 CLI artifact 種類一致；混合版（Rust CLI 搭 Python daemon）依 CLI 種類判斷，以 `rust` 開頭。
  - `run_slug` 是 `m.run_id` 把 `.`、`_` 換成 `-` 的結果。組成的 label 必須符合 `^[a-z0-9]+(?:-[a-z0-9]+)*$`，否則 `HARNESS_MANIFEST_INVALID`（例如 run_id 含 `..`）。不採封閉白名單：contract_blackbox 的 `is_rust()` 與 coverage 外掛只看 `rust` 前綴。
  - **保留前綴**：正規化後的 `run_slug` 若符合 `^(?:(?:1a|1b|p7|linux)(?:-|$)|s2[0-9])` → `HARNESS_MANIFEST_INVALID`，兩側都拒收，與 CLI 種類無關。理由是既有 gate 以 label 字串選擇或延後節點，Stage 3 的 label 若撞上這些前綴，A/B 比對會靜默少跑。`1a`、`1b`、`p7`、`linux` 須以 `-` 或結尾分界；`s2[0-9]` 不要求分界，因為 slice21 以 `startswith("rust-s21")` 判斷，`s210`、`s21extra` 也會被誤認。例如 `s2x`、`linuxish`、`test-1b`、`p70` 都可通過。保留清單與來源：
    - `rust-1a`：`scripts/rust/ab_blackbox.sh:335`；Windows 版 `rust-1a-win` 在 `scripts/rust/win-blackbox.sh:315`。
    - `rust-1b`：`scripts/rust/ab_blackbox_1b.py:882`；`tests/contract_blackbox/conftest.py:144` 在 label 等於 `rust-1b` 時排除 `rust_daemon_only` 節點。
    - `rust-s21`：`scripts/rust/slice21_gate.sh:625`；`tests/contract_blackbox/slice21/test_slice_scope.py:43` 與 `tests/contract_blackbox/slice21/ab_rows.py:39` 以 `startswith("rust-s21")` 決定執行或延後。
    - `rust-s22`、`rust-s23`：`scripts/rust/run_p7_ab.sh:120`、`scripts/rust/run_p7_ab.sh:143`；`s2[0-9]` 一併保留給後續 slice。
    - `rust-p7`：`scripts/rust/p7_gate.sh:376`、`scripts/rust/run_p7_ab.sh:92`。
    - `rust-linux`：`scripts/rust/gate_shared.sh:237`。
    - 之後新增 gate 專用 label 時，必須同步更新這份清單、`dut_state` 的保留前綴與對應測試；該 gate 若以 `startswith` 判斷，對應項目不得要求分界。
- `verify_clean` 回傳違規清單；`side.label` 與 `inst.side` 不一致時 `HARNESS_MANIFEST_INVALID`。
  - `l1.5`：只是**實例新鮮度自檢**，不是 DUT 乾淨證據。真正的證據來自 func-test 每個 case 自建的隔離，加上 T5B 的 `dut_generation`；T6 報告的欄位與文字不得寫成「DUT 乾淨」（例如欄位名用 `instance_fresh`）。`root/state/state.json` 的 lstat 成功（含懸空 symlink）→ `"state.json present"`；只有明確 ENOENT（`FileNotFoundError`）才算不存在，其他查詢錯誤 → `"state unreadable"`。`root/wal` 根目錄不存在（ENOENT）不違規；根目錄是 symlink／非目錄，或走訪任何層發生 OSError → `"wal unreadable"`；不跟隨 symlink 遞迴走訪，任何非目錄項目（含 symlink）→ `"wal not empty"`。RUN_DIR 候選路徑只有 ENOENT 算不存在；本身是 symlink／非目錄，或列舉及判斷子項時發生 OSError → `"run dir unreadable"`；RUN_DIR 除空的 `dev/` 目錄外有任何項目，或 `dev/` 不是空的真目錄 → `"run dir not empty"`。同次檢查可回傳 state、WAL、RUN_DIR 多項，依此順序排列。不執行任何命令。
  - `l2`／`l3`，依序：
    1. 執行任何命令之前：endpoint 必須非空；`dut.boards` 不得含空字串；展開 reset、fingerprint 與 session list 的全部 argv，並以 `re.ASCII` 編譯 `expected_fingerprint` 的每個 pattern。任一失敗 → `HARNESS_MANIFEST_INVALID`，不執行任何命令。模板值：`{repo_root}=m.repo_root`、`{out_dir}=inst.root.parent`（即 Task 6 的 `out_dir`）、`{endpoint}=m.endpoint`。
    2. 設定檢查：`reset_argv` 為空 → `"dut reset not configured"`；`fingerprint_argv` 或 `expected_fingerprint` 為空 → `"dut fingerprint not configured"`。BO-P9-02／03 的實機指令由擁有者提供。
    3. reset（有設定時）：逾時 → `"dut reset timed out"`；執行時拋 `OSError` → `"dut reset failed: <例外類別名>"`；rc≠0 → `"dut reset failed rc=<n>"`。reset 失敗即回傳，不再做後續檢查。
    4. READY 等待：reset 成功後，以第一次 `clock()` 讀值 `start` 定義 `deadline = start + READY_TIMEOUT_S`；以 `[cli, "--endpoint", m.endpoint, "session", "list"]` 間隔 `READY_POLL_S` 輪詢，clock／sleep 可注入。每次輪詢前讀 `now = clock()`，剩餘時間 `deadline - now` 必須為有限正數才可啟動子程序；子程序 timeout 亦須為有限正數且不超過剩餘時間。輪詢回來後先讀 `now = clock()`：`now <= deadline` 才採用本次回應；每塊板恰有一列且 `state == "READY"` 才算就緒，`ok` 非 true、rc≠0、逾時、非 JSON、缺列或重複列都記為未就緒。截止前全部 READY 即成功；否則更新最後一次截止前回應的未就緒清單。`now > deadline` 時丟棄本次回應並逾時；用最後一次截止前的未就緒清單回報，若沒有截止前回應則全部板子未就緒。逐板回 `"board not READY: <com>"`，再加 `"dut not ready after reset"`，且不做 fingerprint。
    5. fingerprint（有設定時）：以 `proc.run_json` 解析 stdout；rc≠0、逾時、`OSError`、非 JSON、非 object、超大整數或過深巢狀 → `"fingerprint unavailable"`。解析成功時，對 `expected_fingerprint` 每個鍵：值必須是字串，並以 `re.fullmatch`（`re.ASCII`、不 strip）比對，否則 `"fingerprint mismatch: <key>"`。
    6. state.json：路徑依序取 `state_dir` 參數 → `inst.env["SERIALWRAP_STATE_DIR"]` → `inst.env["XDG_STATE_HOME"]/serialwrap` → `~/.local/state/serialwrap`。參數先 `str(...).strip()`，空白改用下一來源；`SERIALWRAP_STATE_DIR` 缺鍵或 strip 後空白改用下一來源，但採用原值；XDG 缺鍵或空字串改用下一來源，否則取 `<值>/serialwrap`。依 `sw_core/constants.py` 的 `_env_path`／`_xdg` 與 `realhw/preflight.py` 的 `resolve_state_dir`：只從 `inst.env` 取值、不查外層 `os.environ` 或 pwd；選定值展開開頭的 `~`（POSIX 僅接受 `/` 分隔，Windows 接受 `/`、`\`），`~user`、需展開但無家目錄、或展開後為相對路徑 → `"state dir unknown"`。家目錄依執行主機選 POSIX `HOME`，Windows `USERPROFILE`，缺少時用 `HOMEDRIVE`＋`HOMEPATH`；Windows 不讀 `HOME`。Windows 主機的環境鍵查詢以不分大小寫方式收集 `key.upper() == name` 的所有鍵：一個值或多個相同值時採用該值，多個不同值時回 `"state dir unknown"`；POSIX 維持精確鍵名。此規則涵蓋 `SERIALWRAP_STATE_DIR`、`XDG_STATE_HOME`、`USERPROFILE`、`HOMEDRIVE`、`HOMEPATH` 及 POSIX `HOME`。只有明確 ENOENT（`FileNotFoundError`）才算 state.json 不存在；lstat、讀取、UTF-8、JSON、object 結構或 `bindings` object 檢查的其他錯誤 → `"state unreadable"`；`bindings` 中任一字串含 `/tmp/`、`sw-pytest-iso-`，或含不分大小寫的 `\temp\` 路徑段 → `"state polluted"`。
  - 所有命令都以 `inst.env` 執行，timeout 為有限正數。
- `cleanup_instance`：POSIX 的 `run-dir.txt` 內容必須**等於** `inst.env["SERIALWRAP_RUN_DIR"]`，而且是 `/tmp` 下名稱以 `sw-ab-` 開頭、不是 symlink 的目錄，才繼續清理；既有檢查完成後、`rmtree` 前再以 `os.lstat` 核對目前目錄的 `(st_dev, st_ino)` 等於 `inst.run_dir_identity`，欄位為 `None` 或身分不符也回 `"run dir cleanup failed"` 且不刪除。身分檢查與 `shutil.rmtree` 之間的並行替換，依下方威脅模型不處理。其他不符、無法解碼、刪除失敗，或記錄檔不見而 env 的 RUN_DIR 仍存在，也回 `"run dir cleanup failed"`。再次呼叫回 `[]`（可重入）。
- **威脅模型**（`fresh_instance`、`verify_clean` 的 l1.5 與 `cleanup_instance` 共用）：
  - **實例獨占路徑**：實例建立後，`root`、其下各目錄與 POSIX 的 RUN_DIR 由該實例獨占，直到 `cleanup_instance` 結束。
  - 要防範、必須拒絕或回報的情況：
    - 記錄檔內容被竄改、損壞或無法解碼，或指向其他實例、其他路徑；
    - 建立時 `root` 已存在，含懸空 symlink 或前次殘留；
    - 查詢、讀取或刪除時發生 I/O 錯誤；
    - 受測 daemon 在實例目錄中留下的任何內容，含檔案、symlink 與深層結構。
  - 不防範：任何程序在實例建立後搬移、刪除或替換實例獨占路徑本身，不論發生在操作進行中或兩次呼叫之間。例如：
    - 把 `root`、`root/state` 或 RUN_DIR 換成 symlink 或另一個目錄；
    - 刪除後在同一路徑重建，可能重用 inode；
    - `mkdir` 與 `chmod` 之間、身分核對與 `rmtree` 之間的替換。
  - 理由：
    - 本 Task 假設 POSIX 的 `/tmp` 是標準的 1777（sticky）目錄。在此前提下，其他一般 uid 無法搬移或刪除 `mkdtemp` 建立的 0700 目錄；
    - 實例 `root` 位在呼叫端的 `base_dir` 之下，T6 的 `out_dir` 由 harness 自己建立，不得讓其他 uid 可寫；
    - 能動到這些路徑的只剩同 uid 或特權程序，它們本來就能直接刪改這些目錄。以 handle 或 fd 為基礎的全程協定只會增加複雜度，不會提高實際保護。
  - RUN_DIR 的 `(st_dev, st_ino)` 核對只是縱深防禦，用來攔下呼叫前仍存在的不同目錄，不構成跨刪除重建的身分保證。
  - 後續若要支援多使用者共用的 `base_dir` 或不受信任的 `/tmp`，需重新評估本段。

**Steps:**

- [ ] **Step 1：寫失敗測試**（agy）`tests/test_stage3_dut_state.py`（`pytestmark = [core_portable, memory_only]`）：

```python
def test_b_instance_never_reuses_a_root(tmp_path):
    m = ab_manifest.load_manifest(fakes.write_ab_manifest(tmp_path))
    a = dut_state.fresh_instance(m, m.sides[0], round=1, base_dir=tmp_path / "out")
    b = dut_state.fresh_instance(m, m.sides[1], round=1, base_dir=tmp_path / "out")
    assert a.root != b.root
    for k in dut_state.ISOLATED_DIR_KEYS:
        assert a.env[k] != b.env[k]
    assert "SERIALWRAP_ENDPOINT" not in a.env
    assert a.env["SERIALWRAP_DAEMON_EXE"] == str(m.sides[0].daemon_exe)
    assert b.env["SERIALWRAP_DAEMON_EXE"] == str(m.sides[1].daemon_exe)
    assert a.env["SERIALWRAP_CLI_EXE"] == str(m.sides[0].cli_exe)
```

| 測試名 | 斷言 |
|---|---|
| `test_reused_root_rejected` | 對同一 side、round 呼叫兩次 → 第二次 `HarnessError.code == "HARNESS_DUT_NOT_CLEAN"` |
| `test_l15_clean_passes` | 新實例 `verify_clean == []` |
| `test_leftover_state_json_detected` | 在 `root/state/state.json` 寫入 `{}` → 清單含 `"state.json present"` |
| `test_windows_allowlist_env` | 依裁決第 2 項改用能載入的 manifest：`platform="windows"`、`stage="2.4"`、`dut.transport="com0com-pair"`、`com_pair={daemon_side:"COM20",bridge_side:"COM21"}`、`test_device_allowlist=["COM20","COM21"]` → `env["SERIALWRAP_TEST_DEVICE_ALLOWLIST"] == "COM20"`（只放 daemon 端）；外層 env 帶舊值時被移除後重設 |
| `test_hardware_fingerprint_mismatch` | l2；fingerprint 回 `{"uptime_s":"9999"}`、expected `{"uptime_s":"[0-9]{1,3}"}` → `"fingerprint mismatch: uptime_s"` |
| `test_hardware_board_not_ready` | l2、`dut.boards=["COM0","COM1"]`，reset／fingerprint／endpoint 都已設定；`cli:session list` 一直回 COM1 `ATTACHED` → 輪詢逾時後恰為 `["board not READY: COM1", "dut not ready after reset"]`，且不做 fingerprint（裁決第 5、6、11 項） |
| `test_hardware_reset_failure` | l2；reset rc=3 → 恰為 `["dut reset failed rc=3"]`，且不再執行後續命令 |
| `test_side_env_marks_side` | `side_env({}, side="B", round=2) == {"SW_STAGE3_SIDE":"B","SW_STAGE3_ROUND":"2"}` |
| `test_cleanup_removes_tmp_run_dir` | POSIX（在 posix 檔）：`cleanup_instance` 後 `run-dir.txt` 指的目錄不存在 |
| `test_ab_label_rejects_reserved_gate_run_slug` | run_id 為 `s21-x`、`1b`、`1a`、`p7`、`linux`、`s29-y`、`s210`、`s21extra` 等保留前綴（含正規化前的 `s21_x`、`1b.dev`）→ 兩側 `artifact_env` 都 `HARNESS_MANIFEST_INVALID`；正向對照 `s2x`、`linuxish`、`test-1b`、`p70` 可通過 |

依同一裁決，紅燈另含各裁決項的反例，以及「外層 env 或預設路徑的帳密檔不得被實例 env 指到」的反例；完整清單見兩個測試檔。

- [ ] **Step 2：Run** `python3 -m pytest -q tests/test_stage3_dut_state.py` → Expected: FAIL（`ImportError`）。
- [ ] **Step 3：實作**（haiku）依行為描述；依 P0 T14 在測試檔頭寫 `pytestmark`。
- [ ] **Step 4：Run** 同上 → Expected: PASS。
- [ ] **Step 5：commit** `feat(stage3): 新增 A/B 實例隔離、artifact 選定與乾淨 DUT 狀態檢查`。

---

## Task 5B：Suite adapter（`tools/stage3/suites/`）

**測試責任：** 協調者（Claude，先提交紅燈測試）
**實作責任：** luna 實作，terra 獨立審查至無範圍內 High／Medium；重型／原生執行交編排者或 a250113
**Changelog fragment:** 各子 PR 一份，見下方「拆分與順序」
**BLOCKED-OWNER:** BO-P9-01（Windows 原生 COM L1.5）、BO-P9-02／03／18（L2／L3 實跑）、BO-P9-18（release candidate 的 L3 P0＋P1＋remote）。

把既有引擎包成「一側一次」的固定呼叫，讓 Task 6 不用自由形式的 `suite_argv`（引擎各自決定報告位置、L3 還需 observer 與 gate）。adapter 只用 subprocess 呼叫既有引擎，不重寫排程、重試或報告（§3.2、§11.4）。

**OD-113 移植驗收（M2／整合契約 1、3、4、5）**：本 Task 不限於下列三個舊 adapter。依 §0.4 逐案映射新增 contract-blackbox、rust-l1、windows-native 的承接（明確 runner、A/B artifact、原始 report 與來源檔），同出口各 runner 合併後須與 T1 逐出口／平台 ID 鎖的 required 集合等值，原始 context 綁相同鎖 SHA；native 的 L1.5／L2／L3 都不能漏。保持原生 COM／實機證據層級，pytest／cargo 工具自測不得充產品證據。新增缺 runner、錯 artifact、少一案、P0-only／缺 remote 的拒絕測試；本 Task 驗 Windows loader→adapter→前後 tree 與原始報告／來源，使用 T7B 已定資料契約，**不 import 尚未交付的 ingest**。同一條鏈接到真實 ingest 的完整正反例，於 M4 T14B 的紅燈／綠燈清單交付，不省略驗收。1.0.0 不呼叫長跑 adapter；下列 observer／gate 舊程序只保留供歷史或未來另裁長跑，不在本次彩排／正式執行。

**共同輪次驗收（R3-01）**：各 adapter 在啟動原始 runner 前傳入凍結 context，func-test 的 run manifest、TestPilot／realhw meta、blackbox／rust-l1／native 的原始報告及合併來源均保留該 context／SHA；不能只在外層 SuiteRun 補欄位。測試工具產生端及其 schema 若缺欄，在本 Task 以 TDD 補齊（L1 resource hook／cargo 封存鏈另由 T14B 完成）；驗缺 context、原始來源仍屬舊輪次、只改外層 ID 皆不能通過來源驗證，不等 ingest 才補產生端。

**Windows 逐案來源驗收（R12-01）**：依 T3 的 manifest 與凍結映射傳入逐案 transport，原始產生端／相應 schema 在本 Task 補齊實際平台、transport、backend 開埠與端點、當側 artifact／輪次的 context 及佐證關聯；`verify_run_identity` 交叉核對兩側原始來源，不能從 manifest 的預定值回填實測值。需 COM 案的 docker／PTY／local-process、缺 transport、只宣稱 Windows 均不能通過；原生 pair／OD-08 核准實體替代及不需 COM 案按映射的對照保留。既有可信 FAIL 先保全，不因來源完整性診斷而降級。

**拆分與順序（2026-12-01 編排者裁決「T5B（suite adapter）設計對照」第 4 項；依 OD-112，擁有者可推翻）**：本 Task 拆成四個子 PR，作為「每個 Task 一個 PR」的例外。T6 在 5B-1 合併後即可開工；T6 的 L2／L3 測試等 5B-3。

| 子 PR | 分支 | 範圍 | 解除的下游 |
|---|---|---|---|
| 5B-1 | `feature/stage3-t5b-core-functest` | 核心：`SuiteRun`、依案例種類分派的 `run_side`、`verify_run_identity`、endpoints.json 寫出、`release_match_paths`；L1.5 func-test（Linux local-process 與 D1 docker）；func-test 產生端的 R3-01 context；`fakes_suites` 的 L1.5 部分 | T6 開工 |
| 5B-2 | `feature/stage3-t5b-contract-blackbox` | contract-blackbox runner；`stage3-cli-observations.v1`、`stage3-invariant-evidence.v1` 產生端；`case_map`；Linux 各 runner 合併後等於分母；pytest 收集器的 context | `S3-L15-RELEASE-AB-LINUX` 完整分母 |
| 5B-3 | `feature/stage3-t5b-l2-l3` | L2 regression 與 L3 realhw（不含長跑）；引擎產生端以 TDD 重寫（testbed、`cli_identity`、daemon 版本、endpoint、context）；`fakes_suites` 的 L2／L3 部分 | T6 的 L2／L3 測試、T14B |
| 5B-4 | `feature/stage3-t5b-windows` | windows-native、rust-l1、R12-01 逐案 transport context、func-test 的 Windows 參數，以及擁有者對第 10 項的裁決 | `S3-L15-RELEASE-AB-WINDOWS`（實機仍屬 BO-P9-01） |

- runner 由 5B 內部依案例在 `tests/acceptance/cases.yaml` 的 `suite` 分派，T3 manifest 格式不變，一層仍只指定一個 `suite.adapter`。
- 尚未交付的 runner 一律 fail closed：該側 `INFRA_ERROR`，notes 記 `"unsupported runner: <suite> (<n> cases)"`。已支援部分的成功不能代表整個出口。
- 每個子 PR 各有一份 changelog fragment：rust-p9-05b1-suite-core-functest.md（已收斂進 `CHANGELOG.md` 0.5.2 段落）、rust-p9-05b2-contract-blackbox.md、rust-p9-05b3-l2-l3.md、rust-p9-05b4-windows.md（後三份隨各子 PR 新增）。

**2026-12-01 裁決的落實**（編排者裁決「T5B（suite adapter）設計對照」13 項，以及擁有者裁決「T5B 第 10 項：Windows 出口的 BLOCKED-OWNER 案例」）。本段與下方舊文字衝突時，以本段為準：

1. **harness 身分**：非 root 檢查放在 Task 6 第 1 步之後，見 Task 6。5B 不重複檢查。
2. **L1.5 docker 拓樸**：
   - A/B 只用 D1：func-test `--dut-mode docker`，DUT 單獨進容器，daemon 與 bridge 留在 harness 端。PID namespace 與路徑以 harness 端為準（回填 Task 4 SPEC-GAP）。
   - `--dut-image` 傳 `m.dut.image_digest`，即 T3 以 `docker image inspect --format {{.Id}}` 凍結的 image ID。每個 run 的 `manifest.json.dut.image_id` 必須等於它，否則 `INFRA_ERROR`。
   - `scripts/docker/run-l15.sh` 與 `tools/docker/compose.l15.yaml`（D2）維持 OD-15 的單側 Rust 前置，不接進 A/B。下方「L1.5 的 docker 兩容器拓樸」一段作廢。
   - suite 結束後，以每個 run 的 `manifest.json.run_id` 查 `sw-dut-<run_id>-g*` 容器，必須查無，否則 `INFRA_ERROR`。docker 查詢一律在 suite 之後，不得在 `verify_frozen` 之前呼叫 docker。
3. **endpoints.json**：
   - 三個鍵只列 case 結束後仍存在的資源：com0com 埠、實體替代埠、宣告的持久鎖。
   - 每案暫存資源（每案 socket、每案 lock、每案 TCP 端點）放在 `ephemeral` 鍵，T4 不讀，只供稽核。
   - L1.5 的釋放證據以 func-test 每案的收尾紀錄為準，即 `bridge-manifest.json.closed_cleanly` 與 leaked-daemon 掃描。
   - 每條路徑都要寫出這個檔，含 `INFRA_ERROR`、一般例外與 `KeyboardInterrupt`（`try/finally`）。
   - 寫出前依 Task 4 的合法性規則自檢：endpoint 為絕對 unix 路徑或數字 IP 的 `tcp://`；device 為絕對路徑或 COM 名稱；不得含 `~`、`{`、`}`。
   - Task 6 的對應文字改為「缺檔即 unknown」。
4. **拆 PR**：見上表。
5. **凍結 context 的傳遞（R3-01）**：
   - env 鍵沿用 Task 14 `run_context` 已定的 `SW_STAGE3_RUN_CONTEXT`（前綴 `SW_STAGE3_`），只傳凍結 context 檔的絕對路徑。它不以 `SERIALWRAP_` 開頭，所以 func-test 刪除外層 `SERIALWRAP_*` 時不會被刪。adapter 以 `inst.env` 加上這個鍵呼叫 runner，不改 `inst.env` 本身。
   - `m.candidate_context` 為 None 時，該側直接 `INFRA_ERROR`，notes 記 `"run context unavailable"`，不呼叫任何 runner。Stage 3 必填 context，由 T3 核對。
   - 產生端在選案前讀取並驗證：七個欄位精確、值為非空字串。檔案不可讀或格式不符時以退出碼 2 結束，不執行任何案例。
   - 報告記錄 `stage3_context: {"sha256": <檔案原位元組 SHA256>, "context": <七個欄位>}`。
   - 未設 env 時行為與現行相同：報告不含 `stage3_context`，選案與判定不變。
   - 產生端改動不得改變案例選擇與判定語意，每個產生端都要有對應測試，含未設 env 的回歸對照。
   - 分工：5B-1 改 func-test（每個 run 的 manifest.json、root func-test-report.json，以及 `tests/acceptance/l15_manifest.schema.json`）；5B-2 改 `tests/resource_report_plugin.py`；5B-3 改 TestPilot plugin 與 realhw；5B-4 改 `scripts/rust/cargo_l1_results.py` 與 Windows 產生端。
6. **L1.5 身分**：
   - 兩側都比 `artifacts.daemon.sha256 == components.daemon.launcher.sha256`。func-test 依 daemon argv 判定 implementation，把 A 側 bundle launcher 也記成 `rust`，所以只在「預期 rust、實際不是 rust」時報 `"daemon implementation mismatch"`。
   - 另外兩側都必須 `artifacts.release_manifest_sha256 == side.release_manifest.sha256`（L1.5 必填，缺值即 `"release manifest mismatch"`），且 deployed tree 等於 `expected_trees`。
   - 下方「Python：`daemon.tree_sha256` 等於 `components.daemon.package.tree_sha256`」一句刪除。func-test 原始報告的鍵是 `artifacts.daemon.package_tree_sha256`；`daemon.tree_sha256` 只是 T7B 讀取視圖的欄名。
7. **L2／L3 引擎缺口**：在 5B-3 以 TDD 重寫引擎端改動，p9a-wip 只作參考。監管檢查改用 `supervision-mode`，再直接查詢 systemd／schtasks，不用 `service status`。下方 L2／L3 行為描述在 5B-3 紅燈前依本項與第 9 項改寫。
8. **`dut_generation` 的 restart 例外**：
   - 從該 case 的 scenario YAML 推導，不動凍結的 `tests/acceptance/cases.yaml`：步驟中 `dut_control` 且 `action_name: logical_reboot` 的次數為 N 時，`wire.ndjson` 的 `dut_generation` 必須從 1 開始，且最大值不超過 1＋N。
   - 沒有 logical_reboot 步驟的 case 只能出現 1。
9. **L3 longrun**：依 OD-113，1.0.0 不實作。`m.suite.tier` 含 `longrun` 時該側直接 `INFRA_ERROR`，notes 記 `"longrun tier not supported (OD-113)"`，不呼叫任何引擎。下方兩個長跑測試改為一個拒絕測試，於 5B-3 交付。
10. **Windows 出口的 BLOCKED-OWNER 案例**：依擁有者裁決，全部在 5B-4 落實。
    - cargo 類 5 案（`cap-windows-com--p7-event-fire`、`cap-windows-com--p7-login-ready`、`cap-windows-com--p7-quiet-banner-zero-tx`、`sc29-com0com-serial-console`、`s24-sup-wintask-runtime`）只當 B 側證據：
      - cargo 必須在 release artifact 的來源 commit 上執行；
      - `l1-results.v1` 記錄 commit 與 tree sha，5B 核對它與 release manifest 一致；
      - A 側記為 NOT_APPLICABLE，不算進差分；
      - 不把 P7 三案改寫為黑箱。
    - （Stage 3 N3 加註）Linux 出口的 contract-blackbox 案比照上列 cargo 先例：`contracts/ab_normalization.yaml` 的 `l15_case_scope.not_applicable.a_side`（擁有者 2026-12-11 裁決第 3 項、2026-12-12 裁決第 2 項）在 A（baseline）側記 NOT_APPLICABLE、B 側照跑絕對判定；`both_sides`（工具自測 `p7-invariants-evidence-insufficient-is-not-pass`，2026-12-11 裁決第 4 項）兩側都記 NOT_APPLICABLE。adapter 依 manifest 角色與 `m.tools` 單檔凍結的規則檔判定，不啟動 pytest、只寫 NA 紀錄；NA 案不算進差分、不影響 suite 狀態、沒有身分列（design-newwork §4.2 NA-10～NA-12；比較器端見 T7B 的 NOT_APPLICABLE 規則）。
    - WAL 防毒／索引服務 4 案（`win-wal-av-reader-handle`、`win-wal-av-rotate`、`win-wal-av-unlink`、`win-wal-f12-progress`）：
      - 以外部程序用不同 share mode 持有或刪除 WAL 來模擬，A、B 兩側都跑；
      - F12 一案放在 serialwrap_regression，用同樣的外部 handle 模擬；
      - 真實防毒軟體的行為列 SPEC-GAP。
    - `win-task-72h`：依 OD-113 判為 NOT_APPLICABLE，延到 1.0.0 之後。這項擁有者裁決即為分母鎖例外的特批。
    - 排程工作 4 案（`s24-sup-wintask-runtime`、`win-task-restart-on-failure`、`win-task-single-instance`、`win-task-logon-trigger`）：
      - 只在 a250113 上以 `SW_TEST_ALLOW_SCHTASKS=1` 建立及清除測試用排程工作；
      - 只限測試用名稱，結束時必須 0 殘留，不得動到正式的 serialwrap 排程工作；
      - `win-task-logon-trigger` 改用 `schtasks /run` 模擬並列 SPEC-GAP，報告不得宣稱已驗證登入觸發。
11. **func-test 呼叫方式**：
    - 逐案呼叫：`--case <case_id>`，`l15-scenario` 案另加 `--scenarios`。`--report-dir` 傳 `inst.report_dir` 依 adapter 起始工作目錄解析後的絕對路徑，避免子程序 cwd 不同時落到另一處。
    - 每次呼叫結束後，把 root 的 func-test-report.json 改名保存為 `<report_dir>/<case_id>/func-test-report.json`。T7B loader 只讀 `<case>/<runner>/<run>` 目錄，不受影響。
    - 不改 P2 的案例選擇語意。
    - SKIP、FAIL 與 INSUFFICIENT_EVIDENCE 依保存的 root 報告逐案區分，不依 rc 判斷。
12. **替身與簽章**：
    - `fakes_suites` 以 main 的 `fakes_ab_diff` 為基礎重寫，單向 import。
    - `run_side` 補 `probe` 參數。
    - spawn 與 terminate 的記錄由 `fakes_suites` 包一層，不改 T2 的 `RecordingRunner`。
    - Files 補列 `tests/test_stage3_suites_posix.py`。
13. **COM port mapping**：5B 只從 `m.case_transport_map_doc`、`case_transports`、`m.dut.com_pair` 與注入的 `trusted_pair_map` 接收，不自行推導。

**Files（5B-1）：**
- Create: `tools/stage3/suites/__init__.py`、`tools/stage3/suites/l15_functest.py`
- Modify: `tools/stage3/ab_diff.py`（bridge run 的 `run_index` 改為接受 0：真實 func-test 的 run 目錄自 0 起算；仍只收不帶前導零的十進位；其他 runner 的 envelope 規則不變）與 `tests/test_stage3_ab_diff.py`（對應反例）
- Modify: `func-test/runner.py`（只加 `SW_STAGE3_RUN_CONTEXT` 的讀取與寫入，不動選案與判定）、`tests/acceptance/l15_manifest.schema.json`（新增選填的 `stage3_context`）
- Create: `tests/fakes_suites.py`（5B-1 只交付 `layer="l1.5"` 的 `ab_env` 與 L1.5 報告樹，報告樹改以 `fakes_ab_diff` 的產生器為基礎（裁決第 12 項）；L2／L3 部分在 5B-3 補齊。L1.5 報告樹、TestPilot `tp-*` 目錄、realhw 報告與 release-gate.json 的產生器，供 `RecordingRunner.on` 使用；遵守 T7B 已交付的觀測資料契約，不讓 T7B 反向 import 本檔。另提供 Task 6 用的 `ab_env(root, *, layer="l1.5", a_functest_rc=0, b_functest_rc=0, b_product_fail_rounds=(), acceptance_state="current", functest_identity="per_env"|"python_default", a_pid=4101, b_pid=4202, **manifest_overrides) -> AbEnv`；rc 參數可為整數或 `{round: rc}`（未列輪次為 0），只控制程序退出碼，**不隱含產生逐案 FAIL**。`b_product_fail_rounds` 明列輪次時，從凍結 required 集合選一個 `expected: PASS`、無有效 sentinel／BC 豁免的案例，A 同案 PASS，該輪 B 的 `comparison.json.verdict="FAIL"` 並記具體產品失敗原因、可核對的 CLI 觀測及當側 manifest／前後量測；安全不變量維持 PASS。`AbEnv` 屬性 `repo`、`manifest`、`m`（已載入的 `AbManifest`）、`runner`、`a_daemon_pid`、`b_daemon_pid`、`recorded()`，另有 `failure_sources(side, round)` 回傳實際已寫入的 `{side,case,source_ref,reason}` 清單，`source_ref` 相對該側 report_dir，可定位原始 FAIL 檔。`acceptance_state` 原樣傳給 T2 的 manifest helper，歷史資料在 SHA 凍結前準備。所有產生器預設以 P2 `realhw.deployed_content.measure(<該側 cli_exe>)` 寫入真實量測的 `deployed_content` start／end（R5-F4），故 happy path 的 `verify_run_identity` 仍為 `[]`；`deployed_content=None` 參數可省略該鍵供負向測試）
- Modify: `tools/stage3/stage3_reason_codes.json`（無新碼；沿用 `HARNESS_ARTIFACT_MISMATCH`、`HARNESS_SUITE_INFRA_ERROR`、`HARNESS_FAILURE_RETENTION_UNVERIFIED`）
- Marker（P0 T14 檔內 `pytestmark`，非 YAML 登錄）：（`test_stage3_suites.py: {class: core_portable, resources: [memory_only]}`、`test_stage3_suites_posix.py: {class: posix_only, resources: [process_rpc]}`、`test_stage3_suites_producers.py: {class: core_portable, resources: [memory_only]}`）
- Test: `tests/test_stage3_suites.py`（替身驅動，Linux 與 Windows CI 都跑）、`tests/test_stage3_suites_posix.py`（真實 `PosixProbe` 的 leaked-daemon 掃描）、`tests/test_stage3_suites_producers.py`（func-test 產生端的 context 讀寫與未設 env 的回歸對照）

**Files（5B-2～5B-4）**：各子 PR 紅燈前補列。舊清單中的 `tools/stage3/suites/l2_regression.py`、`tools/stage3/suites/l3_realhw.py` 屬 5B-3；「Windows L1.5 逐案 runner 的原始 context／報告產生端及對應 schema（僅該出口的 R12-01 傳輸與實際 backend 開埠來源接線，不改產品 backend）」屬 5B-4。

**Interfaces — Consumes:** Task 3、4（`ReleaseProbe`、endpoints.json 的合法性規則）、5；已交付的 Task 7B 報告資料契約（測試亦用其比較器驗串接）；P2 func-test／TestPilot／realhw／`realhw.acceptance.{observer,gate}` 的 CLI（§0 表）。
**Interfaces — Produces:**

```python
# tools/stage3/suites/__init__.py
RUNNER_BY_SUITE: Mapping[str, str]
    # cases.yaml suite → T7B runner 名：func-test、l15-scenario → "bridge"；contract-blackbox、windows-native、rust-l1 同名；
    # regression、realhw 各自同名。5B-1 只實作 "bridge"，其餘依子 PR 逐步交付，未交付者 fail closed
@dataclass(frozen=True)
class SuiteRun:
    status: str                  # "PASS" | "FAIL" | "INFRA_ERROR"
    rc: int | None
    report_dir: Path             # 本側證據根目錄（adapter 保證所有引擎產出都在這裡）
    identity: Mapping[str, Any]  # 實際受測身分（自引擎報告讀出）
    notes: tuple[str, ...]
def run_side(m: AbManifest, side: AbSide, inst: Instance, *, run: Runner, spawn: Spawner, now: Callable[[], str],
             probe: ReleaseProbe, not_before: int | None = None,
             clock: Callable[[], float] = time.monotonic) -> SuiteRun
    # not_before：2026-12-01 編排者裁決「5B-1 開工時的兩項」第 3 項；原樣交給 leaked-daemon 掃描，Task 6 傳入，未傳為 None
    # clock：單調時鐘；Task 6 使用預設值。run_side 一進入就取 started_at，涵蓋建目錄、讀 cases.yaml、adapter、檢查及 endpoints 收尾
    # probe 必填，不退回 default_probe()；依 m.case_ids 各案在 cases.yaml 的 suite 分派（裁決第 4、12 項）
    # 一般 Exception → INFRA_ERROR（notes 只記例外標籤：型別名稱，HarnessError 加受控 code；不記例外訊息或 detail）；若已有已核對產品 FAIL 則維持 FAIL；KeyboardInterrupt／SystemExit 往外拋
    # endpoints.json 寫完後再次檢查 deadline；逾時或 clock 無效時 PASS→INFRA_ERROR，既有 FAIL 與 INFRA_ERROR 保持
def release_match_paths(m: AbManifest, side: AbSide) -> tuple[str, ...]
    # 第一項固定為 str(side.daemon_exe)；其後依序為 cli_exe 的 realpath、components.daemon.entry 中的腳本與直譯器（存在者）
    # T6 呼叫 snapshot_from_endpoints 時與 5B 的 leaked-daemon 掃描共用
def verify_run_identity(m: AbManifest, side: AbSide, run: SuiteRun, *, expected_trees: Mapping[str, str]) -> list[str]
    # 比對 run.identity 與 side.manifest_doc.components；違規字串：
    # "cli sha256 mismatch"、"daemon implementation mismatch"、"daemon sha256 mismatch"、"cli not pinned"、"release manifest mismatch"、
    # "deployed content unmeasured"、"deployed content changed during suite"、"deployed tree mismatch"（R5-F4）、
    # "run context missing"、"run context mismatch"（R3-01，裁決第 5 項）
    # expected_trees：Task 6 第 2 步凍結的 trees[side.label]（{"bundle_tree_sha256","runtime_tree_sha256"}），必填無預設
REPORT_ENDPOINTS = "endpoints.json"
    # 由 adapter 寫在 report_dir：{"endpoints":[…],"device_paths":[…],"lock_paths":[…],
    #   "ephemeral":{"endpoints":[…],"device_paths":[…],"lock_paths":[…]}}（裁決第 3 項）

# l15_functest.py（5B-1）
def run(m, side, inst, *, run, spawn, now, probe, case_ids, started_at: float | None = None) -> SuiteRun
    # started_at=None 時由 adapter 自行取 clock()，供直接呼叫測試；run_side 傳入其入口時刻
# l2_regression.py、l3_realhw.py（5B-3）
def run(m, side, inst, *, run, spawn, now, probe, case_ids) -> SuiteRun
```

各 adapter 行為：
- **L1.5 的 docker 兩容器拓樸（OD-15）**：作廢。L1.5 docker 的 A/B 只用 D1，見上方裁決第 2 項；`scripts/docker/run-l15.sh` 與 `tools/docker/compose.l15.yaml` 維持單側 Rust 前置。D1 的報告仍不能滿足 `S3-L15-RELEASE-AB-WINDOWS` 原生 COM 出口，該出口逐案依 R12-01 核實。
- **L1.5（`l15_functest`，5B-1；2026-12-01 裁決第 2、3、5、6、8、11 項）**：
  - **呼叫**：`run_side` 在建立 report_dir 或讀取 cases.yaml 前取得 `started_at=clock()`，並傳給 adapter；adapter 以 `deadline = started_at + m.suite.timeout_s` 計算期限。直接呼叫 adapter 且 `started_at=None` 時，由 adapter 取時鐘。對 `case_ids` 中每個 bridge 案（`tests/acceptance/cases.yaml` 的 suite 為 `func-test` 或 `l15-scenario`）依序呼叫
    `run([sys.executable, repo/"func-test/runner.py", "--mode", "bridge", "--dut-mode", <docker 時 "docker" 否則 "local-process">, *(["--dut-image", m.dut.image_digest] if docker), "--report-dir", report_dir, "--selftest-report", m.suite.selftest_report.path, "--case", case_id, *(["--scenarios"] if suite == "l15-scenario"), *allowed_extra_args], env=inst.env ∪ {"SW_STAGE3_RUN_CONTEXT": <m.candidate_context 的絕對路徑>}, timeout=remaining)`。
    - `allowed_extra_args` 只接受 `--verbose` 與 `-v`。任何其他 token（含 runner 選項、`--name=value`、argparse 縮寫及非選項 token）都必須在第一次 func-test 呼叫前拒絕整個 suite，status 為 `INFRA_ERROR`，notes 記 `unsupported func-test extra argument: <option_label(token)>`（選項只留名稱：`--repeat=5` → `--repeat`、`--selftest-report=<路徑>` → `--selftest-report`；非選項 token 經 token 規則，不合規者 `<withheld>`；改前為原 token 全文）；仍寫出 endpoints.json。
    - 每次 func-test 或 docker 查詢前取 `remaining = min(m.suite.timeout_s - 子程序 elapsed 累計, deadline - clock())`。`remaining <= 0` 時不呼叫，notes 記 `suite timeout`；傳給 runner 的 timeout 為 `remaining`。endpoints.json 寫出後作最後期限檢查；`clock() > deadline` 記 `suite timeout`，clock 無效或檢查拋一般例外記 `suite timeout clock is invalid`。PASS 轉 INFRA，既有 FAIL 保持 FAIL。
    - `report_dir` 為 `inst.report_dir` 對 adapter 起始 cwd 解析後的絕對路徑，並以相同絕對路徑傳給 func-test。`timeout_s` 是整個 suite 的上限，不是每案上限；同時以子程序 elapsed 累計與單調時鐘截止時間計算。
    - 每次呼叫後，把 root 的 func-test-report.json 移到 `<report_dir>/<case_id>/func-test-report.json`。
  - **逐案判定**（讀保存的 root 報告，不依 rc）：
    - 報告缺檔、不可解析、`complete` 不是 True，或 `results` 為空、不是全屬該 case → 該案 INFRA；但可解析的 `results` 若含該案 `FAIL`，仍逐筆核對產品失敗。
    - PASS 與 FAIL 共用單筆 result→run 核對：`case_id` 必須相符、`mode == "bridge"`、`run_index` 必須是非 bool 的非負 int，`evidence_dir` 解析後恰等於 `<report_dir>/<case_id>/bridge/<run_index>`，且 run 目錄名恰為 `str(run_index)`（不接受前導零）。run 需有可解析 JSON object 的 `manifest.json`，其 `case_id` 與 `mode == "bridge"` 必須相符。PASS 證據不可核對時記 `func-test PASS evidence is not verifiable` 並判 INFRA；FAIL 證據不可核對時記 `func-test FAIL evidence is not verifiable` 並判 INFRA，只有可核對 FAIL 才保全為產品 FAIL。
    - `<report_dir>/<case_id>`、`bridge`、run 目錄與 `manifest.json` 均不得為 symlink；report_dir 本身及其上層 symlink 不限制。列舉 run 時遇到 symlink、非正規名稱或非目錄項目即判 INFRA，避免證據跳到 report_dir 外或另一案例。
    - `complete == True` 時，results 的 `run_index` 不得重複，其集合必須恰等於共用 run 列舉函式在 `<report_dir>/<case_id>/bridge/` 找到的實際項目；缺 run、多 run、未引用 run、重複引用或非目錄／非正規項目皆判 INFRA。func-test 在 bridge 下只建立 `<run_index>` 目錄，沒有其他合法同層項目。已有可核對 FAIL 時，以上 INFRA 不降級 FAIL。
    - `complete != True` 時不要求 results 集合等於所有實際 run，也不因重複 index 單獨判 INFRA；仍逐筆套用同一個 PASS／FAIL 證據核對，並依報告不完整規則判 INFRA，已核對 FAIL 保持 FAIL。
    - repeat 報告按所有結果合併：全部 `PASS` 才通過；任一可核對 `FAIL` 即保全產品失敗；任一 `SKIP` 或 `INSUFFICIENT_EVIDENCE` 判 INFRA，即使另有可核對 FAIL，suite status 仍為 `FAIL`。
    - 每筆 result 開始核對前先驗證 `verdict` 是字串且屬 func-test 的 `{PASS, FAIL, SKIP, INSUFFICIENT_EVIDENCE}`；不符合時一律記 `func-test result has an invalid verdict` 並令該案 INFRA，後續只使用驗證後的值。任何位置的可核對 FAIL 仍使結果為 FAIL；沒有可核對 FAIL 時，非法 verdict 為 INFRA。
    - `SKIP` → 必要案例被 SKIP 一律 INFRA，notes 記 `"required case skipped: <id>"`。
    - rc 只用於一致性檢查：全 `PASS` 需 rc=0；含 `FAIL` 需 rc 為 0 或 1。rc 與報告不一致、rc 不在 0／1，或逾時 → 該案 INFRA；已核對 FAIL 仍保全。elapsed 以共用安全轉換核對：bool、非數值、溢位、非有限或負值均無效；案例迴圈與 docker 查詢共用。
    - 單筆 result 證據核對或其後判定遇一般例外時，收斂為只含例外標籤（型別名稱，`HarnessError` 加受控 code，不含例外訊息）的 INFRA note；若此前已核對到 FAIL，仍回傳該 FAIL。案例處理或最後狀態組裝遇一般例外時，收斂為 `<階段>: <label>` notes（`<label>` 為型別名稱或 `HarnessError(<code>)`，不含訊息）、停止後續案例；已有可核對 FAIL 時 status 維持 FAIL。KeyboardInterrupt 與 SystemExit 照舊往外拋。
  - **suite 狀態**：
    - 有任一可核對的產品 FAIL → `FAIL`。即使其他案例或檢查為 INFRA，T7／T6 仍保全該失敗並優先判 FAIL。
    - 否則有任一 INFRA → `INFRA_ERROR`。
    - 否則 `PASS`。
    - rc 與產品證據分開保存。
  - **之後的檢查**（任一不符即 `INFRA_ERROR`，notes 列出；已有產品 FAIL 時 status 仍為 FAIL，notes 照記）：
    1. leaked-daemon：`probe.scan_by_exe(release_match_paths(m, side), not_before=not_before)` 的 `pids` 必須為空。None 或不合法記 `"leaked daemon unknown"`，有 pid 記 `"leaked daemon"`。
       - 2026-12-01 編排者裁決「5B-1 開工時的兩項」第 3 項：被排除的程序逐筆記入 notes：`leaked daemon scan excluded: pid=<pid> comm=<comm> starttime=<ticks>`。這些是稽核紀錄，不影響 status；其餘 notes 照舊使 status 為 `INFRA_ERROR`。
    2. 每個 `<case>/bridge/<n>/bridge-manifest.json` 都必須 `closed_cleanly is True` 且 `failure is None`。
    3. `dut_generation`：依裁決第 8 項。
    4. docker：每個 run 的 `manifest.json.dut.image_id == m.dut.image_digest`，且 `sw-dut-<run_id>-g*` 容器查無（裁決第 2 項）。
    5. 寫出 endpoints.json（裁決第 3 項）。Linux local-process 沒有持久資源，三個鍵為空清單；每案 socket 與 lock 列入 `ephemeral`。
  - **`identity`**：
    - 各 run 的 manifest.json 只比對下列欄位：`artifacts.cli.sha256`、`artifacts.daemon.implementation`、`artifacts.daemon.sha256`、`artifacts.daemon.package_tree_sha256`、`artifacts.release_manifest_sha256`、`transport.mode`、`tool.tree_sha256`。不比整個物件，因為 `deployed_content` 含 `measured_at` 與 `daemon_live` 的 pid。
    - 這些欄位在各 run 間不一致即 INFRA。
    - `deployed_content` 依 R5-F4 放各 run 的清單，`stage3_context.sha256` 也放各 run 的清單。
- **L2（`l2_regression`，5B-3；紅燈前依裁決第 7 項改寫）**：從 `m.suite.testbed_template` 產生本側 `inst.root/testbed.yaml`（只覆寫 `serialwrap_exe=side.cli_exe`、`bench_lock_path`；其他鍵原樣）；記錄 `<TestPilot 報告根>/` 下既有 `tp-*` 清單；`run(["testpilot","run","serialwrap_regression","--testbed",testbed, *case 選擇旗標, *extra_args], env=inst.env, timeout=...)`；結束後找出**新出現且唯一**的 `tp-*` 目錄（0 或 >1 個 → INFRA_ERROR `"testpilot report dir ambiguous"`），整個複製到 `report_dir/testpilot/`。status 依 `report.json` 逐案判定交給 Task 7（rc 只作 INFRA 判斷：非 0 且無 report.json → INFRA_ERROR）。`identity`：`report.json.meta.cli_identity`（`resolved`、`sha256`、`pinned`）與 preflight 記錄的 `daemon status.version`。
- **L3（`l3_realhw`，5B-3；紅燈前依裁決第 7、9 項改寫，長跑步驟 (3)、(3a)、(4a)、(6)、(7) 不實作）**：依 P2 Task 15 README 的固定程序：(1) 從 `m.suite.realhw_config_template` 產生 `inst.root/realhw-config.json`（覆寫 `serialwrap_exe`、`endpoint=m.endpoint`、`bench_lock_path`）；(2) 監管檢查——`[cli,"supervision-mode"]` stdout 必須為 `on-demand`，且 `[cli,"service","status"]` 回報無已註冊監管（Linux 無 systemd unit 啟用；Windows 另以 `schtasks /Query /TN serialwrap*` 確認無工作），否則 `HARNESS_FAILURE_RETENTION_UNVERIFIED`；全部 RPC 類 CLI 呼叫（`daemon`／`session`／`cmd`）與引擎設定皆帶明確 `--endpoint m.endpoint`，使 SC-18 首次需求自動啟動不觸發（死掉的 daemon 不會被 worker 下一個命令救活）；(3) `spawn([sys.executable,"-m","realhw.acceptance.observer","--serialwrap-exe",side.cli_exe,"--boards",",".join(m.dut.boards),"--interval-s",str(workload.observer_interval_s),"--out",report_dir/"observer.ndjson"])`（`m.platform=="windows"` 另加 `"--excl-dir",report_dir/"excl","--excl-probe-interval-s",str(workload.windows_excl_probe_interval_s)`）；(3a) Windows：`run([sys.executable,"-m","realhw.acceptance.winexcl","handoff","--phase","pre","--serialwrap-exe",side.cli_exe,"--boards",…,"--observer-header",report_dir/"observer.ndjson","--excl-dir",report_dir/"excl"])`，exit 0 才進 (4)；exit 1（`violated`）→ 不跑 (4)、證據照存並直接執行 (7)，由 gate 判 `safety_double_holder` FAIL；exit 4 → `INFRA_ERROR`（不得跳過 pre 直接長跑）（P2 Task 15 Windows 獨占證據契約，R1-F7）；(4) `run([sys.executable,"-m","realhw","--config",cfg,"--tier",m.suite.tier,"--report-dir",report_dir/"realhw", *extra_args], timeout=m.suite.timeout_s)`；(4a) Windows：同 (3a) 但 `--phase post`，結果照存（判定交給 gate）；(5) 停止 observer（terminate→wait 10 s→kill）；(6) 複製 daemon `wal_path` 所在目錄到 `report_dir/wal/`；(7) `run([sys.executable,"-m","realhw.acceptance.gate","--report-dir",report_dir/"realhw","--case-dir",<lr-mixed case dir>,"--acceptance",m.acceptance.path,"--platform",m.platform,"--mode","baseline" if side.role=="baseline" else "candidate","--observer",…,"--wal-dir",…,("--baseline-gate",<A 側 release-gate.json>) 僅 B 側,("--excl-evidence",report_dir/"excl") 僅 Windows,"--out",report_dir/"release-gate.json"])`。gate exit 0／1／4／5 皆屬正常完成（判定交給 Task 7），其他 → INFRA_ERROR。`identity`：`report.json.meta.cli_identity` 與 `release-gate.json.run.{cli_identity,daemon_version}`；報告記錄 `"explicit_endpoint": m.endpoint`、`"supervisor_absent": true`。`m.suite.tier` 不是 `longrun`（例如 `p0,p1,remote`）時跳過 (3)、(3a)、(4a)、(6)、(7)，供 `S3-L3-P0P1-REMOTE-*` 以 `evidence ingest --kind realhw-report` 登錄。
- `verify_run_identity`：`identity.cli.sha256 != components.cli.sha256` → `"cli sha256 mismatch"`；L1.5 兩側都比 `artifacts.daemon.sha256 == components.daemon.launcher.sha256`，不符 → `"daemon sha256 mismatch"`；預期 rust、實際不是 rust → `"daemon implementation mismatch"`（裁決第 6 項）；L2／L3 `pinned is not True` → `"cli not pinned"`；`release_manifest_sha256` ≠ `side.release_manifest.sha256` → `"release manifest mismatch"`（L1.5 必填，缺值同判；L2／L3 有記錄時比對）；L1.5 任一 run 缺 `stage3_context` → `"run context missing"`，SHA 或內容與 `m.candidate_context` 不同 → `"run context mismatch"`。**實際部署內容（R5-F4）**：`identity.deployed_content` 為 suite 產生端自己的量測（L1.5 取所有 case run 的 `manifest.json.artifacts.deployed_content`、L2／L3 取 `report.json.meta.deployed_content`，adapter 原樣放入 `identity`，L1.5 為各 run 的清單）；任一 start／end 缺漏、`error` 非 None 或 digest 為 None → `"deployed content unmeasured"`；同一 bracket 的 start 與 end（或 L1.5 各 run 之間）`bundle_tree_sha256`／`runtime_tree_sha256` 不同 → `"deployed content changed during suite"`；與 `expected_trees` 不同 → `"deployed tree mismatch"`（L2／L3 的 `activate_argv` 可能把 bundle 安裝到另一個 `versions/<v>/` 目錄再執行，`side.bundle_dir` 的指紋不能代表那份安裝；旁載檔只在這裡現形）。
  - 2026-12-22 起（D-PR3）：L1.5 兩側都以共用分類器核對實測 daemon 身分，不再只比「預期 rust」的一側。字串改帶案例：`"daemon implementation mismatch: <case>"`、`"deployed daemon unmeasured: <case>"`，另有 `"daemon identity missing: <case>"`；L2／L3 的字串不變。單案級違規只影響該案的失敗登記，其餘違規仍使整側未核實。本節前後文以此為準。

**Steps:**

- [ ] **Step 1：寫失敗測試**：由協調者（Claude）先提交紅燈測試，各子 PR 交付自己那幾列。5B-1 為 `tests/test_stage3_suites.py`、`tests/test_stage3_suites_posix.py`、`tests/test_stage3_suites_producers.py`、`tests/test_stage3_ab_diff.py`，以 `fakes_suites` 透過 `RecordingRunner.on` 產生引擎輸出；被測模組的 import 放在測試函式內，讓紅燈逐案失敗。「子 PR」欄標出每列由哪個子 PR 交付；5B-2～5B-4 紅燈前可依裁決補列，不得刪減既有列的驗收。

| 測試名 | 子 PR | 斷言 |
|---|---|---|
| `test_l15_passes_artifact_env_and_report_dir`、`test_l15_report_dir_is_absolute_across_child_working_directory` | 5B-1 | 每個 bridge 案一次呼叫，argv 含 `--case <id>`（scenario 案另含 `--scenarios`）與 adapter cwd 解析後的絕對 `--report-dir`；即使 func-test cwd 不同，報告仍落在同一處；env 含該側的 `SERIALWRAP_CLI_EXE`／`SERIALWRAP_DAEMON_EXE` 與 `SW_STAGE3_RUN_CONTEXT`，`inst.env` 本身未被修改；timeout 依子程序 elapsed 與 suite 入口 deadline 取剩餘值 |
| `test_l15_root_report_preserved_per_case` | 5B-1 | 兩案各自的 root 報告保存在 `<report_dir>/<case_id>/func-test-report.json`，內容互不覆蓋；T7B `load_case_runs` 讀到的案例集合恰為所跑的案例 |
| `test_l15_verdict_from_report_not_rc` | 5B-1 | rc=1＋報告全 PASS → INFRA_ERROR（rc 與報告不一致，fail closed）；rc=0＋有可核對 FAIL → FAIL；必要案例 SKIP → INFRA_ERROR 且 notes 含 `required case skipped`；INSUFFICIENT_EVIDENCE、報告缺檔、`complete` 為 False、`results` 含其他案 → INFRA_ERROR；rc=3 或逾時 → 該案 INFRA |
| `test_l15_rejects_unsupported_extra_args_before_functest`、`test_l15_allows_verbose_extra_args_verbatim` | 5B-1 | 只允許 `--verbose`／`-v`；各種其他 token 在任何 func-test 前使 suite INFRA_ERROR、notes 記拒絕 token 的選項名稱（不含 `=` 之後的值）、零案例呼叫且仍有 endpoints.json；允許 token 原樣進 argv |
| `test_l15_incomplete_repeat_timeout_preserves_completed_iteration_verdict` | 5B-1 | 第一 iteration 為可核對 FAIL、第二 iteration 逾時且報告 `complete:false` → FAIL 並記逾時；第一 iteration PASS、第二 iteration 逾時 → INFRA_ERROR |
| `test_l15_complete_repeat_aggregates_all_iteration_verdicts` | 5B-1 | 多筆全 PASS → PASS；含可核對 FAIL → FAIL；含 SKIP／INSUFFICIENT_EVIDENCE → INFRA，另有可核對 FAIL 時仍為 FAIL |
| `test_l15_pass_requires_verifiable_result_run`、`test_l15_complete_report_missing_or_mismatched_manifest_is_infra`、`test_l15_pass_manifest_identity_must_match_result_case` | 5B-1 | PASS 的 run_index／evidence_dir 不存在、mode 不為 bridge、index 為 bool／負數／字串、run 名帶前導零，或 manifest 缺少／case_id 或 mode 不符 → INFRA_ERROR，notes 記 PASS evidence 不可核對 |
| `test_l15_complete_report_requires_one_to_one_run_set`、`test_l15_complete_report_rejects_non_directory_bridge_item`、`test_l15_repeat_passes_with_exact_one_to_one_evidence` | 5B-1 | complete=true 的結果不得重複引用，且 index 集合恰與 bridge 底下實際 run 項目相同；少 run、多出未引用 run、非目錄項目 → INFRA_ERROR；多筆全 PASS 且一對一 → PASS |
| `test_l15_fail_requires_exact_existing_case_run_evidence`、`test_l15_verified_fail_survives_invalid_pass_run_reference` | 5B-1 | PASS 與 FAIL 共用單筆證據判定；FAIL 的 evidence_dir 指向不存在 run 或 manifest、其他案例、report_dir 外或帶前導零 → 該筆不可核對；另有可核對 FAIL 時仍維持 FAIL |
| `test_l15_result_evidence_rejects_symlink_paths`（`tests/test_stage3_suites_posix.py`） | 5B-1 | bridge 指向 report_dir 外、run 指向另一案例、manifest.json 或 case 目錄為 symlink 時，PASS 與 FAIL 都不可核對並判 INFRA_ERROR；FAIL 報告不完整時也不得被認成產品 FAIL |
| `test_l15_verified_complete_fail_survives_runner_infra_paths`、`test_l15_second_case_overflowing_elapsed_preserves_first_product_fail`、`test_l15_second_case_verdict_exception_preserves_first_product_fail`、`test_l15_late_inspection_exception_preserves_first_product_fail` | 5B-1 | 已核對 FAIL 遇 runner 例外、缺 command result、elapsed 溢位、後續 `_case_verdict`／identity／release_match_paths 例外仍為 FAIL，notes 保留階段與例外標籤（型別名稱，不含例外訊息）；停止後續案例 |
| `test_l15_repeat_invalid_verdict_preserves_verified_fail`、`test_l15_repeat_invalid_verdict_without_verified_fail_is_infra`、`test_l15_repeat_verification_exception_preserves_verified_fail`、`test_l15_repeat_verification_exception_without_verified_fail_is_infra` | 5B-1 | 每筆 verdict 先驗證型別與合法值；array／object、None、數字及未知字串都記 `func-test result has an invalid verdict`。非法值在可核對 FAIL 前或後均維持 FAIL；下一筆 `_result_run_is_verifiable` 拋一般例外也保全此前 FAIL；沒有可核對 FAIL 時上述非法值或例外均為 INFRA。KeyboardInterrupt／SystemExit 照舊往外拋 |
| `test_l15_run_side_outer_exception_preserves_only_product_fail` | 5B-1 | l15 回傳後外層合併例外：已有產品 FAIL 則維持 FAIL；沒有產品 FAIL 則 INFRA_ERROR |
| `test_l15_elapsed_validation_rejects_invalid_values`、`test_l15_docker_elapsed_validation_rejects_invalid_values` | 5B-1 | 案例迴圈與 docker 查詢共用 elapsed 安全轉換；bool、非數值、溢位、非有限值與負值一律無效並判 INFRA |
| `test_l15_clock_deadline_stops_next_case_after_first_case`、`test_l15_clock_deadline_is_checked_after_post_run_inspection`、`test_l15_clock_deadline_timeout_is_minimum_and_allows_unexpired_suite` | 5B-1 | 案例間越過 deadline 時不啟動下一案；事後檢查越過 deadline 時一般案為 INFRA、有可核對 FAIL 仍為 FAIL；未逾時 PASS，傳給 runner 的 timeout 等於子程序 elapsed 與 deadline 剩餘值的較小者 |
| `test_l15_run_side_deadline_starts_before_case_table_load`、`test_l15_run_side_deadline_is_checked_after_endpoints_write`、`test_l15_run_side_deadline_converts_final_clock_exception_to_infra`、`test_l15_adapter_direct_call_without_started_at_keeps_clock_fallback` | 5B-1 | 分派前超時時不呼叫 func-test；endpoints 收尾超時或 clock 無效時 PASS→INFRA、既有 FAIL 維持 FAIL；未超時仍 PASS；直接呼叫 adapter 未傳 started_at 時沿用內部 clock |
| `test_l15_identity_mismatch_detected` | 5B-1 | 替身 functest 一律寫 Python 基線身分（`functest_identity="python_default"`）→ B 側 `verify_run_identity` 含 `"daemon implementation mismatch"`；A 側在 launcher sha、release manifest 與 tree 都相符時為 `[]` |
| `test_l15_release_manifest_required` | 5B-1 | L1.5 任一 run 缺 `release_manifest_sha256` 或值不同 → `"release manifest mismatch"` |
| `test_l15_rc_does_not_create_product_failure` | 5B-1 | 分別設定 rc=1＋完整逐案 PASS、rc=1＋缺報告，皆 INFRA_ERROR 且無產品失敗來源；明示 `b_product_fail_rounds` 才產生可歸屬 B 的逐案 FAIL 與原始檔，rc=0／1 均保全，`failure_sources` 可逐筆核對。rc／產品證據兩個參數不得互相偷改 |
| `test_l15_unclean_bridge_is_infra` | 5B-1 | 某 case `bridge-manifest.json.closed_cleanly=false` → `status == "INFRA_ERROR"` |
| `test_l15_reused_dut_is_infra` | 5B-1 | 沒有 logical_reboot 步驟的案例出現 `dut_generation: 2` → INFRA_ERROR；`l15-reboot-min-guard`（scenario 有 1 次 logical_reboot）出現 1、2 → 通過，出現 3 → INFRA_ERROR；generation 不從 1 開始 → INFRA_ERROR |
| `test_l15_leaked_daemon_is_infra` | 5B-1 | FakeProbe `by_exe` 回 `(91,)` → INFRA_ERROR、notes 含 `leaked daemon`；回 None → notes 含 `leaked daemon unknown`；`pids_by_exe` 收到的第一個路徑為 `str(side.daemon_exe)` |
| `test_l15_leaked_daemon_scan_uses_not_before` | 5B-1 | 2026-12-01 編排者裁決「5B-1 開工時的兩項」第 3 項。`not_before=12345`、scan 回 `pids=()` 加兩筆 excluded → PASS；probe 收到 12345，match_paths 為 `release_match_paths(m, side)`；notes 逐筆含 `leaked daemon scan excluded: pid=… comm=… starttime=…`。不傳 → probe 收到 None、PASS、沒有 excluded 紀錄 |
| `test_l15_writes_endpoints_json` | 5B-1 | Linux local-process：三個鍵為空清單，`ephemeral` 列出每案 socket；T4 `snapshot_from_endpoints` 可讀且 `evidence_gaps == ()`；INFRA_ERROR、一般例外與 `KeyboardInterrupt`（往外拋）三條路徑也都寫出；相對路徑或含 `~` 的值不寫入三個鍵 |
| `test_l15_docker_image_id_and_leftover` | 5B-1 | `dut.kind=="docker"`：argv 含 `--dut-image <image_digest>`；某 run 的 `dut.image_id` 不同 → INFRA_ERROR；docker 查詢回報 `sw-dut-<run_id>-g1` 仍存在 → INFRA_ERROR；docker 呼叫都在全部 functest 呼叫之後 |
| `test_l15_run_context_verified` | 5B-1 | 報告缺 `stage3_context` → `"run context missing"`；SHA 或內容與 `m.candidate_context` 不同（含只改外層 ID）→ `"run context mismatch"`；相符 → 不產生這兩個字串；`m.candidate_context` 為 None → INFRA_ERROR 且沒有任何 functest 呼叫 |
| `test_run_side_unsupported_runner_fails_closed` | 5B-1 | `case_ids` 含 contract-blackbox 案 → 該側 INFRA_ERROR、notes 含 `unsupported runner: contract-blackbox`，bridge 案仍照常執行並保存報告，endpoints.json 仍寫出 |
| `test_run_side_requires_probe` | 5B-1 | 不傳 `probe` → `TypeError`；模組不呼叫 `default_probe()` |
| `test_l15_real_probe_detects_leaked_daemon`（`tests/test_stage3_suites_posix.py`） | 5B-1 | 以真實 `PosixProbe`：替身 functest 留下一個以 `side.daemon_exe` 啟動、未結束的子程序 → INFRA_ERROR、notes 含 `leaked daemon`；子程序結束後重跑 → 不含；測試結束時 0 殘留程序 |
| `test_functest_run_context_recorded`（`tests/test_stage3_suites_producers.py`） | 5B-1 | 設 `SW_STAGE3_RUN_CONTEXT` 時，每個 run 的 manifest.json 與 root 報告都含 `stage3_context`，SHA 為檔案原位元組的 SHA256，manifest 通過更新後的 schema；檔案不可讀、多欄或缺欄 → 退出碼 2 且沒有任何案例目錄；未設 env → 不含此鍵，選出的案例集合與現行相同 |
| `test_functest_without_run_context_is_unchanged`（`tests/test_stage3_suites_producers.py`） | 5B-1 | 未設 env 時 spy 委派呼叫原函式，`TestRunner.__init__` 與每次 `_write_summary_report` 收到的 context 都是 None；省略與明確 None 的 summary 輸出逐位元組相同，manifest 正規化內容相同且不含該鍵；PASS／FAIL／SKIP 的未設／已設 env 退出碼與報告、manifest 正規化內容相同，退出碼另符合固定預期；保留原選案、`--list` 與不讀 context 斷言 |
| `test_l15_manifest_schema_rejects_trailing_newlines`（`tests/test_stage3_suites_producers.py`） | 5B-1 | 七個 context 欄位與 `stage3_context.sha256` 各附加換行時 schema 拒絕；七個 context 值交叉驗證 `load_run_context_bytes` 同樣拒絕；合法值兩側接受 |
| `test_bridge_run_index_zero_matches_real_functest`（`tests/test_stage3_ab_diff.py`） | 5B-1 | 兩側 bridge run 目錄為 0 → 兩側完整性為真、無差異；目錄改為 00 → 兩側完整性為假 |
| `test_suite_deployed_tree_sideload_detected`（R5-F4，failing-first） | 5B-1（L1.5）／5B-3（L2、L3） | `b = make_bundle(...)`、`expected = {"bundle_tree_sha256": ab_manifest.bundle_tree_sha256(b), "runtime_tree_sha256": ab_manifest.runtime_tree_sha256(b)}`；替身 activate 把 b 複製到 `inst.root/"versions"/"v"` 並加寫 `bin/version.dll`（manifest、`bin/serialwrap` 位元組不變），替身 realhw 以 P2 `realhw.deployed_content.measure(<該安裝>/bin/serialwrap)` 寫 `meta.deployed_content` → `verify_run_identity(m, side, suite, expected_trees=expected) == ["deployed tree mismatch"]`（`cli sha256`／`release manifest` 皆相符，不產生其他字串）；同法對 L1.5（`manifest.json.artifacts.deployed_content`）與 L2（TestPilot `report.json.meta.deployed_content`）各一次得相同結果；未加旁載檔 → `[]` |
| `test_suite_deployed_content_missing_or_unstable`（R5-F4） | 5B-1（L1.5）／5B-3（L2、L3） | `meta.deployed_content` 鍵刪除、`start.error=="unresolved"`、或 `end` 為 None → 含 `"deployed content unmeasured"`；start 與 end 的 `bundle_tree_sha256` 不同（suite 期間有人加檔）→ 含 `"deployed content changed during suite"`；L1.5 兩個 case run 的 tree 不同 → 同一字串；`verify_run_identity(m, side, suite)` 未傳 `expected_trees` → `TypeError` |
| `test_adapter_reports_follow_t7b_observation_contract` | 5B-1（bridge）／5B-2（其餘 runner） | 本 Task adapter 實際產生的 L1.5 各來源報告交已完成的 T7B loader／diff，完整相同觀測可比較，錯 artifact／缺觀測／逐案 FAIL 均保留正確結果與來源；不只驗兩份手寫 fixture 相同；**宣告根情境（N1a）**：兩側各自的 `--basetemp` 不同、觀測內容含各自的暫存路徑，adapter 實際產生的 `source/instance-roots.json` 經 T7B 讀取後替換成 `<ROOT:basetemp>`，完整相同的觀測仍可比較 |
| `test_all_runner_reports_match_frozen_required_set` | 5B-2（Linux）／5B-4（Windows） | 逐案表的 bridge／contract-blackbox／rust-l1／native／TestPilot／realhw 合併集合等於該出口 frozen required；每案可追溯至 runner、artifact 與原始檔；缺 runner／一案／remote、重複或錯 artifact 均拒絕，不以工具自測充產品報告 |
| `test_l2_copies_new_tp_dir` | 5B-3 | 替身在 `regression-reports/` 新建 `tp-1`（既有 `tp-0`）→ `report_dir/testpilot/report.json` 存在，且 `tp-0` 未被複製 |
| `test_l2_ambiguous_tp_dir` | 5B-3 | 新建兩個 `tp-*` → INFRA_ERROR `"testpilot report dir ambiguous"` |
| `test_l2_testbed_pins_side_exe` | 5B-3 | 產生的 `testbed.yaml` 的 `serialwrap_exe == str(side.cli_exe)`，其餘鍵與模板相同 |
| `test_l3_longrun_tier_rejected` | 5B-3 | `m.suite.tier` 含 `longrun` → 該側 INFRA_ERROR、notes 含 `longrun tier not supported (OD-113)`，observer、winexcl、realhw 與 gate 都未被呼叫（取代原長跑呼叫序的兩個測試，裁決第 9 項） |
| `test_l3_explicit_endpoint_everywhere` | 5B-3 | 所有 `daemon`／`session`／`cmd` 類 `cli` 呼叫 argv 含 `--endpoint m.endpoint`；`realhw-config.json.endpoint == m.endpoint` |
| `test_l3_supervisor_present_refused` | 5B-3 | `supervision-mode` 不是 `on-demand`，或直接查詢 systemd／schtasks 發現已註冊的 serialwrap 監管 → `HARNESS_FAILURE_RETENTION_UNVERIFIED`，不執行 realhw（裁決第 7 項，不用 `service status`） |
| `test_l3_unpinned_cli_mismatch` | 5B-3 | `report.json.meta.cli_identity.pinned=false` → `verify_run_identity` 含 `"cli not pinned"` |
| `test_l3_p0p1_tier_skips_gate` | 5B-3 | `tier="p0,p1,remote"` → 無 observer、無 gate 呼叫 |
| `test_windows_loader_adapter_measurement_chain` | 5B-4 | 覆蓋穩定入口／版本根與 L1.5／L2／L3 adapter，正常時 CLI／daemon component、前後 tree、原始報告／source_ref 全對應當側 artifact；錯複本／偽 sidecar／換版本／旁載檔／未宣告 daemon 都拒絕。本 Task 不呼叫 ingest；T14B 以同一批可重建情境補完整登錄正反例 |
| `test_windows_l15_adapter_preserves_actual_transport`（R12-01） | 5B-4 | 完整 case ID／正確 artifact／輪次，原始 runner 實際回報需 COM 案為 docker／pty、缺 transport 或只有外層 Windows → 身分核對拒絕，不以 manifest 預定值回填；原生 pair／OD-08 核准實體替代的 context、backend 開埠／port_id 及來源相符才通過，不需 COM 案依映射。合成替身只驗接線，a250113 在 M4R 回收兩側真實開埠證據；另有可信 FAIL 時保全原失敗 |

- [ ] **Step 2：Run** 各子 PR 的測試檔（5B-1：`python3 -m pytest -q tests/test_stage3_suites.py tests/test_stage3_suites_posix.py tests/test_stage3_suites_producers.py tests/test_stage3_ab_diff.py`）→ Expected: FAIL（`ImportError` 或 `AttributeError`，逐案失敗）。
- [ ] **Step 3：實作**（luna）依行為。5B-1 依裁決第 11 項逐案呼叫 func-test；其餘引擎的案例選擇在各子 PR 依引擎實際參數訂定（例如 realhw 為 `--only`，不是 `--case`），引擎無單案選擇時改以完整集合執行並在 notes 記錄。依 P0 T14 在測試檔頭寫 `pytestmark`。
- [ ] **Step 4：Run** 同上 → Expected: PASS；本 Task 的 loader／adapter／量測及報告驗收可在沒有 T14B 時獨立完成，不以未交付 ingest 為 SKIP 理由。M4 T14B 再交付完整 ingest 串接。
- [ ] **Step 5：commit**（每個子 PR 各自 commit，files 含該子 PR 交付的 `tests/fakes_suites.py` 部分）5B-1：`feat(stage3): 新增 suite adapter 核心與 L1.5 func-test adapter`。

---

## Task 6：Sequential A/B 執行器（`tools/stage3/ab_runner.py`）

**測試責任：** gb10 的 Claude session（先提交紅燈測試）
**實作責任：** gb10 的 Claude session；terra 獨立審查一至兩輪，重型／原生執行交編排者或 a250113
**Changelog fragment:** rust-p9-06-ab-runner.md（已收斂進 `CHANGELOG.md` 0.5.2 段落）
**BLOCKED-OWNER:** BO-P9-01／02／03／15／16；需實機者整案由 a250113 執行，Linux 軟體 L1.5 由編排者安排。BO-P9-04／05 已撤銷，不安排長跑。

**拆分（2026-12-02 編排者裁決「T6（ab_runner）設計對照」第 1 項；依 OD-112，擁有者可推翻）**：比照 5B，本 Task 拆成兩個子 PR。

| 子 PR | 分支 | 範圍 |
|---|---|---|
| T6-1 | `feature/stage3-t6-ab-runner` | l1.5 全流程；l2／l3 manifest 在第 1 步之後、harness 身分檢查之前 fail closed（INFRA_ERROR、`HARNESS_SUITE_INFRA_ERROR`，notes 記 runner not delivered (5B-3)），寫出報告，不執行任何命令；`tests/fakes_suites.py` 的 Git 快照、seed 與執行工具身分 patch、小分母 fixture；ab_diff 新增 `collect_side_findings`；T15 交接第 1 個測試的 l1.5 版本 |
| T6-2 | 5B-3 合併後另開；runner 接線在 `feature/stage3-l23-runner` | 以靜態守門取代上述 l2／l3 防線；補 l2／l3 執行序（`render_argv`、activate／deactivate、`capture_pre_stop`、bench 鎖、殘留清點）；測試表標「T6-2」的各項。**不含長跑**：依 OD-113 不做長跑分支，也不做 T15 交接第 2、3 個測試；細則見「T6-2 L2／L3 接線設計」（下文的 §x 都指這份設計） |

本段其餘標「2026-12-02 裁決第 N 項」的條文，都指同一份裁決（編排者裁決「T6（ab_runner）設計對照」，15 項全部採用建議方案）的第 N 項；依 OD-112，擁有者可推翻。

**OD-113 移植驗收（M2／整合契約 2、3、5）**：T6／T7B 先對齊 `diff_l15` 的實際參數與欄位，再驗完整映射；以最後候選 CLI 製 A 包並核對 SHA／相容（A 包由 `scripts/rust/mk_ab_pair.py` 製作；輸入範圍、結束碼、A/B manifest 的 A 側錨點必須抄自 builder stdout 的 `manifest_sha256`，以及信任邊界見整合契約 3）。一般 Stage 3 P0P1 remote 只執行非長跑路徑，不登記候選長跑、不產生長跑出口；歷史／另核准長跑的 registration 才走外部受控帳本，原歷史不變、工具樹重驗不漂移。所有 FAIL 及擾動輪照實保存，不能用後輪 PASS 抵銷。

**T15 交接：帳本檢查點**（owner：gb10 的 Claude session，與本 Task 實作責任相同；依 2026-11-29 T15 威脅模型追認的條件 2）

- **固定位置**：run context 在 checkout 外固定候選帳本路徑（以 `.ndjson` 結尾）與檢查點檔（採 P2 規定的檢查點專用後綴）。
- **登記方式**：一律以 `checkpoint_file` 呼叫 P2 `register_candidate_start`，成功後保存回傳的新檢查點。不得以 OD-109 初始檢查點重設既有帳本。一般 Stage 3 非長跑不建立、也不讀取帳本與檢查點。
- **驗收**：紅燈先行，測試名稱固定：
  - `test_stage3_nonlongrun_never_registers_longrun`（上表既有）：另外斷言 run context 沒有建立或開啟候選帳本與檢查點。
  - （依 OD-113 不做，2026-12-23 T6-2 修訂）`test_run_context_pins_offcheckout_od09_checkpoint`：帳本或檢查點位於 checkout 內、缺檢查點、後綴不符時，在 A 之前拒絕；位置合法時固定寫入 run context，複驗不換位置。
  - （依 OD-113 不做，2026-12-23 T6-2 修訂）`test_longrun_registration_advances_run_context_checkpoint`：歷史長跑或另經核准的長跑分支登記後，run context 保存的檢查點等於 P2 回傳值；以舊檢查點重登會被拒收，且帳本 bytes 不變。
- **分配（2026-12-02 裁決第 11 項）**：
  - candidate context 只有七個欄位，產生端拒收多餘欄位，不能夾帶帳本路徑；長跑只存在於 l3，T6-1 到不了長跑分支。
  - T6-1 只交付 `test_stage3_nonlongrun_never_registers_longrun` 的 l1.5 版本：`od09_freeze` 的六個公開入口（`check_frozen_before`、`register_candidate_start`、`read_candidate_checkpoint`、`read_candidate_ledger`、`init_candidate_ledger`、`capture_candidate_path_snapshots`）呼叫次數為零；out_dir 下沒有帳本後綴與檢查點後綴的檔案；P2 帳本 bytes、假 repo 的 acceptance 檔與 `tools/stage3` 樹摘要前後相同。`ab_runner` 不在模組層 import `realhw`；沒有長跑分支。
  - T6-2 不加 `longrun_ledger`、`longrun_checkpoint` 參數（依 OD-113，2026-12-23 修訂）：L3 的 `tier` 含 longrun 時由靜態預檢拒絕（§2.12 RN-6）。l3 版本的非長跑測試隨 T6-2 交付，名稱為 `test_stage3_nonlongrun_never_registers_longrun_l3`。

**Files:**
- Create: `tools/stage3/ab_runner.py`
- Modify（T6-1，PR 本文逐一列出理由）：
  - `tests/fakes_suites.py`：Git 快照、`AbEnv.frozen_checks()`、`ab_env(denominator=...)` 小分母 fixture、`layer_manifest`（2026-12-02 裁決第 2 項）；
  - `tools/stage3/ab_diff.py`：新增公開的 `collect_side_findings`（第 3、4 項），只重用既有的 `_load_side` 與 `_collect_failures_and_safety`，不改 `diff_l15` 的語意；
  - `tests/test_stage3_ab_diff.py`：`collect_side_findings` 的紅燈測試。
- Marker（P0 T14 檔內 `pytestmark`，非 YAML 登錄）：（`test_stage3_ab_runner.py: {class: core_portable, resources: [memory_only]}`）
  - 整檔為 `core_portable`，Linux 與 Windows 的 `pytest-windows` 都會執行（CPython 3.12.3）。依 `f_lasti` 事後判定的中斷注入格兩個平台都跑；注入點在 `dut_state._cleanup_run_dir` 內的格，因 `cleanup_instance` 在 `os.name == "nt"` 第一個判斷即返回、注入點不存在，非 POSIX 分支改為斷言該注入點不存在（不觸發深層注入；POSIX 分支行為不變）。
- Test: `tests/test_stage3_ab_runner.py`

**Interfaces — Consumes:** Task 3、4、5、5B、7、7B（含 T6-1 新增的 `ab_diff.collect_side_findings`）；P2 Task 16 `realhw.acceptance.od09_freeze.{check_frozen_before, register_candidate_start, Od09Error}`（R4-F2：凍結工具屬 Stage 0，本 Task 只呼叫；T6-1 不呼叫）。
**以模組屬性呼叫（測試 monkeypatch 的接點，L-06）**：`ab_manifest.load_manifest`／`verify_frozen`／`bundle_tree_sha256`／`runtime_tree_sha256`／`required_cases`、`dut_state.fresh_instance`／`verify_clean`／`cleanup_instance`、`suites.run_side`／`verify_run_identity`／`release_match_paths`、`release_check.boot_ticks_now`／`snapshot_from_endpoints`／`capture_pre_stop`／`verify_released`、`ab_diff.diff_l15`／`collect_side_findings`／`safety_tokens`、`ab_verdict.combine`，以及本模組的 `_harness_identity`，一律以 `module.name(...)` 呼叫，不在 import 時綁定名稱。
**共同輪次驗收（R3-01）**：T6 在執行前核對 manifest 凍結的 candidate_context，傳給 T5B 的每一個原始 runner；報告及原始逐案來源都記同一 context／SHA（A 側保留自身 artifact 身分）。最後 ab-report 頂層複製原始 context 並列入 files；只改外層 ID 而來源仍舊的報告不能被 T14B 接受。這個候選輪次與 `RoundResult.round` 的 A/B 順序輪數不同，兩者不得混用。
**分母鎖驗收（R4-01）**：T5B 每個 runner 的必要案例取 manifest 凍結的逐出口 ID 鎖，context 的鎖 SHA 須一致；T6 的 ab-report 記同 SHA，未涵蓋 remote／native 或只改 family 縮減的集合不能 PASS。此接線在 M2 自有原始報告 fixture 驗證，完整 ingest 串接仍由 M4 T14B 承接。
**原始輸出邊界（R9-02）**：實際執行的 `out_dir` 及 T5B 各 runner 的 `report_dir` 均置於擁有者可控的非公開位置；完整報告樹、WAL／wire、CLI 輸出、log 與原始附件在該處保存並計算 hash。公開根只收依 §0.4 檢查的 manifest／去識別摘要／hash，不因彩排使用隔離索引而允許公開原件；測試暫存目錄的合成 fixture 不作真實資料公開授權。
**Interfaces — Produces:**

```python
VERDICT_PRECEDENCE: tuple[str, ...] = ("FAIL", "BASELINE_INVALID", "INFRA_ERROR", "ABORTED", "PASS")
@dataclass(frozen=True)
class SideResult:
    label: str
    role: str
    round: int
    suite: SuiteRun | None              # 未執行為 None
    identity_violations: tuple[str, ...]
    report_dir: Path
    clean_violations: tuple[str, ...]   # 報告依層別寫成 instance_fresh_violations（l1.5）／dut_clean_violations（l2、l3）
    pre_stop: PreStopSnapshot | None
    release: ReleaseResult | None
    cleanup_violations: tuple[str, ...]
    started_at: str
    finished_at: str
    abort_code: str | None
@dataclass(frozen=True)
class RoundResult:
    round: int
    order: tuple[str, str]
    diff: dict | None                   # Task 7B（l1.5）、compare_l2_reports（l2）、compare_l3（l3）的輸出
    verdict: str
    reason_code: str | None
    notes: tuple[str, ...]
@dataclass(frozen=True)
class AbRunResult:
    verdict: str
    reason_code: str | None
    manifest_sha256: str
    sides: tuple[SideResult, ...]
    rounds: tuple[RoundResult, ...]
    report_path: Path
@dataclass(frozen=True)
class HarnessIdentity:                  # 2026-12-02 裁決第 10 項
    platform: str                       # "posix" | "nt"
    euid: int | None                    # 讀不到為 None
    cap_eff: int | None                 # /proc/self/status 的 CapEff（十六進位轉整數）；讀不到為 None
def _harness_identity() -> HarnessIdentity  # 測試 monkeypatch 的唯一接點；判斷只看回傳值，不直接看 os.name
def run_ab(manifest_path: Path, *, out_dir: Path, repo_root: Path, run: Runner = run_cmd, spawn: Spawner = proc.spawn,
           probe: ReleaseProbe | None = None, clock: Callable[[], float] = time.monotonic,
           sleep: Callable[[float], None] = time.sleep, now: Callable[[], str] = jsonio.utc_now_iso,
           trusted_pair_map: Mapping[str, Any] | None = None) -> AbRunResult
# 第 6 項：trusted_pair_map 原樣傳給 load_manifest 與每一次 verify_frozen；probe=None 時解析成 release_check.default_probe()，
# 同一個 probe 傳給 run_side 與 verify_released；clock 同時傳給 run_side（L-05，正式執行仍為單調時鐘）。

# tools/stage3/ab_diff.py（T6-1 新增，第 3、4 項）
def collect_side_findings(report_dir: Path, *, side: str, required_case_ids: set[str],
                          round: int | None = None, report_ref: str | None = None) -> dict[str, list]
# 回傳 {"failures", "unverified_failures", "safety_violations"}，以 _load_side 加 _collect_failures_and_safety 實作，
# 不需要另一側報告。side="b" 的 failures 與 diff_l15 的 product_failures 逐筆相同；side="a" 對應 baseline_failures；
# safety_violations 與 safety_tokens(report_dir, side.upper()) 相同。round 與 report_ref 必須同時提供或同時省略：
# 提供時每筆 failures／unverified_failures 另加這兩鍵（round 為正整數，report_ref 為相對 out_dir 的路徑）。
# side 不是 "a"／"b"、required_case_ids 不是非空字串集合，或上述參數不合法 → HarnessError("HARNESS_COMPARATOR_ERROR")。
```

**執行序（逐字實作；任何 abort 都寫出 `out_dir/ab-report.json` 後回傳）：**

1. `m = load_manifest(manifest_path, repo_root=repo_root)`；`out_dir.mkdir(parents=True, exist_ok=False)`（已存在 → `HARNESS_MANIFEST_INVALID`，避免覆寫舊證據）。載入與後續 `verify_frozen` 必須使用同一個 `repo_root`；不傳根目錄會綁定執行模組所在 checkout，之後會被 fail closed 拒絕。
   - **順序與 out_dir 防線（2026-12-01 Task 5 威脅模型前提；2026-12-02 裁決第 15 項、L-04）**：先 load，再處理 out_dir。out_dir 解析後位於 repo_root 之內（R9-02 的非公開位置防線），或已經存在 → 直接拋 `HarnessError("HARNESS_MANIFEST_INVALID")`，不建立 out_dir、不寫報告、不執行任何命令；load 失敗時同樣原樣拋出（任何例外型別，含 `HarnessError`、一般例外與 `KeyboardInterrupt`／`SystemExit`，都拋出同一個例外物件，不重讀；T6-1 審查收斂）。其餘 abort 一律寫出報告。POSIX 以 0700 建立 out_dir。run 開始時取一次 `dict(os.environ)` 快照，作為每側 `fresh_instance` 的 `base_env`。
   - **out_dir 安全邊界（2026-12-02 編排者裁決「T6-1 事件模型重新設計」 Q2）**：mkdir、chmod 與安全查驗分開處理；安全確認前不得寫入 context、報告或原始附件，詳細規則依 I3 的安全例外。沒有安全報告位置時，不自動另選 out_dir，也不得寫入不安全的位置來滿足報告要求。呼叫端以 `HarnessError.code == "HARNESS_MANIFEST_INVALID"` 且 detail 以 `out_dir not secured:` 開頭，分辨「目錄不安全所以沒有報告」與其他 manifest 錯誤；T6-1 沒有 CLI，日後加 CLI 時，須在 stderr 與退出碼保留這個區分。
   - **層別防線（第 1 項，T6-1）**：`m.layer` 為 l2 或 l3 → verdict `INFRA_ERROR`、`HARNESS_SUITE_INFRA_ERROR`，報告頂層 notes 記 `layer <l2|l3> runner not delivered (5B-3)`；在 harness 身分檢查之前判定，不呼叫 `_harness_identity`、不取 not_before、不建立實例、不執行任何命令（含 git 與 docker）。**T6-2 已由下列兩道守門取代（2026-12-23 修訂）。**
   - **靜態守門（T6-2，§2.2）**：
     - GT-1 `run.hardware_gate`：位置與上述防線相同，只看 manifest、不執行任何命令。平台不是 linux、執行地點不是 EL-1（缺值即 EL-1）、沒有 candidate context、沒設 reset 或指紋命令，任一成立即 `INFRA_ERROR`／`HARNESS_SUITE_INFRA_ERROR`，停止全部側別。
     - GT-2 `run.hardware_precheck`：第 2 步 `verify_frozen` 通過後、取 bench 鎖前，對兩側各查一次 `suites.static_problems`（模板 SHA、endpoint、boards、破壞性旗標、L3 的 tier 與選案、板子對照、鎖檔路徑、跨作業系統查詢命令）；有任何問題同上處理。
     - **L3 的不變量涵蓋核對與長跑案例（編排者裁決 2026-12-23，OD-112；取代原「已知缺口（待裁決）」）**：`verify_frozen` 的涵蓋核對原以整個 layer 的案例為準，而 L3 只有長跑案 `lr-mixed` 引用 `zero_tx_on_reject`；長跑依 OD-113 不在出口集合內，所以 L3 的正式執行必定停在 `HARNESS_CASE_SET_INCOMPLETE`。裁決改為：判斷「本層是否有案例引用某不變量」時，**L3 中 `family` 恰為 `longrun`（嚴格字串相等，不做大小寫或空白正規化）且不在本次必要集合內的案例不計入**；其他案例、其他層（L1.5、L2 沒有長跑案，行為與報告逐欄位不變）、「已選案例是否涵蓋」的判斷、分母與必要集合都不變。長跑案若在必要集合內但沒被選到，仍照舊違規。該不變量仍由 L1、L1.5、L2 的案例涵蓋；日後若把長跑案納入必要集合，核對自動恢復。
       - **不得無聲略過**：`ab_manifest.verify_case_coverage` 的回傳型別（違規清單）不變；另以 `ab_manifest.excluded_longrun_invariants` 取得略過清單（放寬前本層有案例引用、放寬後沒有的不變量，依固定的不變量順序，與是否已有已選案例涵蓋無關；兩者共用同一段判斷）。`load_manifest` 對 L3 以載入時的輸入快照算出清單，凍結在 `AbManifest.longrun_coverage_skips`；執行器組報告時把每一項投影成頂層 notes 的 `invariant only referenced by excluded longrun cases: <名稱>`。L1.5、L2 的欄位恆為空，報告不變。
       - **算不出清單時**：載入時讀到的案例目錄或必要集合鎖與 manifest 宣告的 SHA 不符，或內容無法解析，都算不出清單。載入不因此失敗（這些問題仍由 `verify_frozen` 以違規回報），欄位為空值，L3 報告的 notes 明寫 `longrun coverage skip list unavailable`。清單是凍結 manifest 的性質，所以在 `verify_frozen` 之前就停下的 L3 報告同樣帶有這則 note。
     - bench 鎖 `run.bench_lock`（§2.3）：第一側建立實例之前取得，涵蓋兩側與全部輪次；共同出口補做完收尾之後才以 `run.bench_lock_release` 放開。取不到鎖就停止全部側別。
   - **harness 身分（2026-12-01 編排者裁決「T5B（suite adapter）設計對照」第 1 項）**：第 1 步之後、任何一側開跑前檢查。POSIX 上 harness 的 euid 為 0，或 /proc/self/status 的 `CapEff` 第 21 位（CAP_SYS_ADMIN）為 1，或能力資料讀不到時，verdict `INFRA_ERROR`、`HARNESS_RELEASE_UNCONFIRMED`，寫出 ab-report 後回傳。原因：root harness 讀不到 kernel thread 的 exe，`pids_by_exe` 回 None，leaked-daemon 恆為 unknown。5B 不重複這項檢查。`ROOT_DEVICE_PROBE_VERIFIED` 維持 False；日後若做 root 驗證，必須連同以 PF_KTHREAD 排除 kernel thread 一起做，並登錄為 Task 4 的行為變更。測試另加 `test_root_harness_refused_before_any_side`（注入 euid／CapEff；斷言 reason，且沒有任何 functest 呼叫）。
     - **接點與時序（2026-12-02 裁決第 10 項）**：身分只由 `_harness_identity()` 取得；正式實作在 POSIX 讀 `os.geteuid()` 與 /proc/self/status 的 CapEff（複製 release_check 內同等的讀法，不呼叫 `PosixProbe` 的私有方法），Windows 回 `platform="nt"`。檢查在第 2 步 `verify_frozen` 之前，拒絕時不執行任何命令（含 git）、不取 not_before、不建立實例。
     - **Windows（SPEC-GAP）**：不適用，放行；報告記 `checked: false`。是否要求非系統管理員權杖列為 SPEC-GAP，於 5B-4 評估；評估時一併處理 WSL interop 啟動的 Windows 程序以系統管理員權限執行的情況。
     - **不擴大能力清單（L-10）**：其他 capability 只會讓釋放檢查稍後判 unknown、走 INFRA，不會誤放行。
     - 報告頂層 `harness_identity` 為 `{"platform", "checked", "euid", "cap_eff"}`（`cap_eff` 為整數或 null）。
   - **not_before（2026-12-01 編排者裁決「5B-1 開工時的兩項」第 3 項）**：harness 身分檢查通過後、A 側啟動任何程序之前，取一次 `not_before = release_check.boot_ticks_now()`。同一個值傳給兩側、各輪的 `snapshot_from_endpoints`／`capture_pre_stop`（keyword `not_before`）與 `suites.run_side`。回 None 時照傳，掃描不排除任何程序。整個 run 只取一次，報告頂層記 `not_before`。**硬體層例外（T6-2，2026-12-22 編排者裁決）**：l2／l3 每側在建立實例、起 daemon 之前再各取一次（接點 `side.boot_ticks`），該側的監聽者核對、快照、`suites.run_side` 與殘留清點都用這個值，否則前一側的行程會被當成本側；取不到（None）時不建立實例，`INFRA_ERROR`／`HARNESS_RELEASE_UNCONFIRMED`。報告頂層的 `not_before` 仍是整場那一次。
     - **boot_ticks_now 拋例外（T6-1 審查收斂）**：依 Task 4 契約它不拋例外。若仍拋一般例外（依賴違約），視為釋放無法確認：verdict `INFRA_ERROR`、`HARNESS_RELEASE_UNCONFIRMED`，寫出報告，不執行任何一側。這與 5B-1 第 3 項「讀不到即 unknown」是同一原則；不以 None 繼續。
2. `violations = verify_frozen(m, repo_root=repo_root, run=run)`；非空 → verdict `INFRA_ERROR`，reason 依第一筆違規類別：案例涵蓋類 → `HARNESS_CASE_SET_INCOMPLETE`、授權類 → `HARNESS_AUTHORIZATION_MISSING`、其他 → `HARNESS_MANIFEST_DRIFT`；此時**不得**執行任何 `activate`、suite、`cli` 命令。通過後對兩側各記一次受測內容指紋（R3-F2）：`trees[label] = {"bundle_tree_sha256": ab_manifest.bundle_tree_sha256(side.bundle_dir), "runtime_tree_sha256": ab_manifest.runtime_tree_sha256(side.bundle_dir)}`；拋 `HARNESS_ARTIFACT_MISMATCH`（非一般檔）→ `INFRA_ERROR`、`HARNESS_MANIFEST_DRIFT`，同樣不執行任何命令。
   - **tool_revision（2026-12-02 裁決第 6 項）**：本步呼叫 `verify_frozen` 前，以 `run(["git", "-C", str(repo_root), "rev-parse", "--verify", "HEAD"])` 取一次 HEAD（格式同 `ab_manifest._tool_revision_for_checks`），之後每一次 `verify_frozen` 都以 `tool_revision=` 固定傳入，報告的 `tool_revision` 也用同一值；取不到時照常傳 None，由 `verify_frozen` 回報 `tool revision unavailable`。`trusted_pair_map` 原樣傳入。
   - **違規分類（第 8 項）**：只看第一筆違規的前綴；本步以外（第 5.1 步）的任何違規一律 `HARNESS_MANIFEST_DRIFT`。

     | 第一筆違規的前綴 | reason |
     |---|---|
     | required case missing:、unknown case:、invariant not covered:、required cases invalid:、required cases lock sha256 mismatch: | `HARNESS_CASE_SET_INCOMPLETE` |
     | destructive case without authorization:、authorization board not in dut:、windows com0com instance without test_device_allowlist | `HARNESS_AUTHORIZATION_MISSING` |
     | 其他（含 case_list／tool tree／docker digest／trusted pair map） | `HARNESS_MANIFEST_DRIFT` |
3. Stage 3 非長跑（含 P0＋P1＋remote）不呼叫候選長跑 registration。只有歷史／未來另經裁決的長跑路徑，才先核對 acceptance 已凍結，並在第一次 B 前向 §0.4-2 的受控外部帳本登記一次；run context 固定帳本與歷史錨點，複驗不重複，登記失敗不啟動 B。不得替 1.0.0 恢復已撤銷的長跑 item。
4. `rounds = [("A","B")] + ([("B","A")] if m.reverify.enabled else [])`。複驗是否執行在 manifest 預先決定，不看第一輪結果。
5. 每輪每側依序 `_run_side(label)`：
   1. 再次 `verify_frozen`（兩側之間的漂移，例如 bundle 檔案在 A 執行期間被改）；非空 → `abort_code = "HARNESS_MANIFEST_DRIFT"`，不執行本側。另重算本側 `bundle_tree_sha256`／`runtime_tree_sha256`，任一與第 2 步 `trees[label]` 不同 → 同樣 `HARNESS_MANIFEST_DRIFT`、不執行本側（`verify_frozen` 只核對 manifest 宣告的 component，未宣告的旁載檔例如 `bin/version.dll` 只在這裡現形，R3-F2）；本側第 6 步釋放驗證後再重算一次，不同 → `abort_code = "HARNESS_MANIFEST_DRIFT"`（已有 abort_code 時保留原碼並在 notes 加 `"bundle tree changed during side"`），且該側結果不得成為 PASS 依據。
   2. `inst = dut_state.fresh_instance(m, side, round=…, base_dir=out_dir, base_env=…)`。T5 交接（2026-12-01 裁決第 4 項）：`base_dir` 與模板的 `{out_dir}` 都等於本 Task 的 `out_dir`；`fresh_instance` 拋出的 `HarnessError` 直接作為 `abort_code`，此時 `inst` 尚未建立，finally 段不得引用它。
   3. `l2`／`l3`（T6-2，2026-12-23 修訂）：先以 `bench_guard.check` 做動態守門（§2.4，接點 `side.bench_guard`），再以 `side_daemon.activate` 起本側 daemon（§2.6 AC-1、AC-2，接點 `side.activate`）。命令固定為 `["{cli_exe}","--socket","{endpoint}","daemon","start"]`，由 `render_argv` 代入，逾時 60 秒，不重試；起完要核對監聽者就是本側才算成功，並留下所有權紀錄（pid、啟動時間、映像）。任一項不成立或查不清楚 → `abort_code = "HARNESS_SUITE_INFRA_ERROR"`（L3 監管狀態用 `HARNESS_FAILURE_RETENTION_UNVERIFIED`）。守門沒過就不碰 UART：不做快照與釋放驗證，報告的 `release` 為 null。
   4. `clean = dut_state.verify_clean(...)`；非空 → `HARNESS_DUT_NOT_CLEAN`。T5 交接（2026-12-01 裁決第 1、8 項）：l1.5 的結果只是實例新鮮度自檢，報告欄位用 `instance_fresh` 之類的名稱，不得寫成「DUT 乾淨」；l2／l3 的 `state_dir` 由本側實例環境決定，不另外傳入；核對板子、reset、等 READY、讀指紋四段共用一個 420 秒預算（§2.7，2026-12-23 修訂），報告欄位為 `dut_clean_violations` 與 `dut_clean`（停在哪一段與各段秒數）。
   5. 無 abort 時 `suite = suites.run_side(m, side, inst, ...)`（L3 的監管檢查在 adapter 內，失敗回 `HARNESS_FAILURE_RETENTION_UNVERIFIED`）；`identity_violations = suites.verify_run_identity(m, side, suite, expected_trees=trees[label])`，非空 → `abort_code = "HARNESS_ARTIFACT_MISMATCH"`（兩側都跑到預設 Python 基線屬此類；suite 實際執行的安裝含旁載檔而與第 2 步凍結 tree 不同亦屬此類，R5-F4）。
   6. 不論前面成敗（`try/finally`）：`l1.5` → `pre = snapshot_from_endpoints(inst.report_dir/"endpoints.json", m.release, match_paths=suites.release_match_paths(m, side))`（缺檔時 Task 4 記為 evidence gap，該側 endpoint 為 unknown，不放行；2026-12-01 編排者裁決「T5B（suite adapter）設計對照」第 3 項）；`l2`／`l3` → `pre = capture_pre_stop(...)` 後以 `side_daemon.deactivate` 停止本側 daemon；`rel = verify_released(pre, m.release, ...)`；`cleanup = dut_state.cleanup_instance(inst)`。
      - **停止判定（T6-2，§2.6 AC-4，2026-12-23 修訂）**：先核對監聽者，**是本側才送 stop**，其他一律不送。停止沒有確認、或 stop 送出後被中斷（重做也一樣）→ `side.deactivate_result` 記 `HARNESS_RELEASE_UNCONFIRMED`，不起下一側。判定表列號、監聽者、rc、問題與等待秒數寫進報告的 `deactivation`。
      - **殘留清點（T6-2，§2.10）**：釋放驗證之後以 `side_resources.survey` 依本側標記清點行程、tmux、報告目錄與帳密檔（L3 另含容器與網路），結果寫進 `resources`。有殘留、查不清楚，或停止、釋放沒有確認時，不刪 RUN_DIR（`run_dir_retained`）、不起下一側；清點只列出，不刪也不殺。
      - **釋放檢查拋例外（2026-12-02 裁決第 7 項）**：`snapshot_from_endpoints`、`capture_pre_stop` 或 `verify_released` 拋 `HarnessError` 時，合成 `ReleaseResult(released=False, checks=(), elapsed_s=0.0)`，報告該側 release 物件另加 `error`，內容只記接點與 HarnessError 的原因碼，不寫 detail（2026-12-03 編排者裁決「T6-1 第 10 輪 Claude 修正的待決事項」第 1 項）；照常執行 `cleanup_instance`。
   7. `rel.released is False` 或 `cleanup` 非空 → `abort_code = "HARNESS_RELEASE_UNCONFIRMED"`（若已有 abort_code，**側別欄位**保留原碼並在 notes 加 `"release unconfirmed"`；釋放未確認與清理違規仍另外作為 run 層級候選 `INFRA_ERROR`／`HARNESS_RELEASE_UNCONFIRMED`，依 `VERDICT_PRECEDENCE` 合併，不得只留在 notes；2026-12-02 編排者裁決「T6-1 例外處理的判定語意與驗收不變式」第 5 項）。
   8. 有 `abort_code` → **不啟動下一側**、不跑比較；但已取得的產品結果不得遺失：若本輪 candidate 的身分已驗證且原始逐案證據已有依 T7 規則成立的產品 FAIL（即使 suite.status 因其他案失敗而為 INFRA_ERROR），或已驗證側的自身證據已有安全違規（L1.5 任一 `comparison.json.invariants[*].result == "FAIL"`；L3 `release-gate.json` 的 safety check FAIL），本輪 verdict 為 `FAIL`；本輪 `reason_code` 為本輪發生序號最早的 abort 事件碼，notes 加 `"aborted after product failure"`。若本輪沒有已成立 FAIL，其候選與其他輪、run 層事件照全域規則合併；非 FAIL 的最終原因，不以側別第一個 abort 的摘要覆蓋較早的同級事件。全域 FAIL 的勝出輪依 I5b。每個側別的 `abort_code` 仍保留該側第一個 abort 碼（2026-12-02 編排者裁決「T6-1 事件模型重新設計」 Q1）。
      - **單側收集（2026-12-02 裁決第 3 項）**：以 `ab_diff.collect_side_findings(inst.report_dir, side=<小寫 label>, required_case_ids=…, round=…, report_ref=…)` 取得本側依 T7 規則成立的 FAIL 與安全違規，不需要同輪另一側報告（複驗第二輪 B 先跑時亦同）；只在 `identity_violations` 為空時採用。
      - **記錄格式（第 4 項）**：product_failures 每筆為 T7 欄位（`side` 維持小寫、`case`、`source_ref`、`reason`）加 `round` 與 `report_ref`（實例報告目錄相對 out_dir 的路徑，例如第 1 輪 B 為 r1-B/report）；同一筆來源只記一次。測試以 `(case, source_ref, round)` 比對。
      - **abort 與複驗（第 9 項）**：任何 abort（釋放未確認、漂移、身分不符、實例不乾淨等）停止整個 run，不啟動後續任何一側，也不跑複驗輪；殘留程序或資源會汙染後續側。一般 FAIL（無 abort）照常跑完第二輪。
   9. `KeyboardInterrupt`：仍完成第 6 步的停止與釋放驗證，verdict `ABORTED`、`HARNESS_ABORTED`（若已有第 8 步的產品 FAIL，verdict 仍為 `FAIL`），然後重新拋出。
      - **非一般例外與停止（T6-1 審查收斂）**：`KeyboardInterrupt`、`SystemExit` 等不屬於 `Exception` 的 `BaseException`，不論發生在哪一步（含任何重試中的那一次）：
        - 已建立的實例仍盡力完成第 6 步的釋放驗證與清理；
        - 之後不啟動新的側別或輪次，也不再送出 suite、CLI、activate 或 git 命令，只做收尾（第 9 項的延伸）；
        - 身分已驗證側別的單側結果，在身分驗證完成後、釋放之前就保全；之後的例外不得使它遺失；
        - 候選結果：`KeyboardInterrupt` 為 `ABORTED`／`HARNESS_ABORTED`，其他非一般例外為 `INFRA_ERROR`／`HARNESS_SUITE_INFRA_ERROR`；與其他候選依 `VERDICT_PRECEDENCE` 合併；
        - 收尾寫出報告後，重新拋出最先發生的那個原例外物件（型別與 `SystemExit.code` 不變；主執行區的優先於收尾中才發生的）。重試成功不代表例外消失。
6. 每輪兩側完成後產生差分：先以 required_cases 取完整必要集合與 case_changes；`l1.5` → `ab_diff.diff_l15(a.report_dir, b.report_dir, registered=…, case_changes=…, required_case_ids=…, rules_path=…)`（與 T7B 簽章一致）；L2 或非長跑 L3 → 對 T5B 合併的原生逐案報告使用 T7 完整性／差異判定（非長跑 L3 的 diff.kind="cases"，不讀 release-gate）；只有歷史／另核准長跑才 `compare_l3` 讀兩個 release-gate。差分前先保存可歸屬的產品／安全失敗來源；差分丟 HarnessError 且無已成立 FAIL 時才 INFRA_ERROR／HARNESS_COMPARATOR_ERROR，否則仍 FAIL，並保留比較器錯誤診斷（只記接點、例外型別與原因碼）與缺案診斷。此收集不依賴另一側完整或比較器成功，不以 run rc 單獨判產品 FAIL。
   - **T6-1 的實際接線**：差分前以 `ab_diff.collect_side_findings` 對已驗證身分的 B 側保全 FAIL 與安全違規（第 3、4 項）；`rules_path` 固定為 repo_root 下的 `contracts/ab_normalization.yaml`（contracts 樹已由 `verify_frozen` 錨定到 tool_revision，L-07）；`case_changes` 取 `ab_verdict.case_changes(path)`，不過濾 scope（2026-11-28 編排者裁決，L-08）。比較區任一步拋一般 `Exception`（含 `HarnessError`）→ 立即產生 `INFRA_ERROR`／`HARNESS_COMPARATOR_ERROR` 事件。本輪已有已成立 FAIL 時，本輪仍為 `FAIL`；本輪沒有 abort 時，本輪 `reason_code` 為 `HARNESS_COMPARATOR_ERROR`（I5b）。兩種情況都保留比較器錯誤診斷與缺案診斷；診斷只記接點、例外型別與原因碼，不寫例外字串（2026-12-03 編排者裁決「T6-1 第 10 輪 Claude 修正的待決事項」第 1 項）。這類一般錯誤只結束本輪比較，不取消預定的複驗輪；非一般例外依第 5.9 步停止並重拋（2026-12-02 編排者裁決「T6-1 事件模型重新設計」 Q1）。
7. `round.verdict, reason, notes = ab_verdict.combine(m.layer, a_status=a.suite.status, b_status=b.suite.status, diff=<第 6 步輸出>, registered=ab_verdict.load_registered_changes(repo_root / m.allowed_differences.path))`；`required_case_ids, cases = ab_manifest.required_cases(m, repo_root=repo_root)`；case_changes 依 2026-11-28 編排者裁決取 `ab_verdict.case_changes(path)`，不過濾 scope（L-08：原文「`scope=="both"` 條目展開」作廢）。
8. 最終 verdict：由各輪及 run 層的全部事件候選，依 `VERDICT_PRECEDENCE` 決定（FAIL 不被 INFRA 遮蔽）。所有計畫輪都完整比較並 PASS，而且沒有任何非 PASS 候選時，才是 PASS。非 FAIL 時，同級取全域發生序號最早事件的 reason_code；各輪循序執行，所以跨輪同級仍取較早的一輪（L-09）。FAIL 依 I5b，取最早成立 FAIL 的輪及其原因。`RoundResult` 與 `SideResult` 是事件紀錄的投影，不另外加入候選（2026-12-02 編排者裁決「T6-1 事件模型重新設計」 Q1）。
9. 寫 `ab-report.json`（`dumps_report`），鍵：`ab_manifest_sha256`、`run_id`、`layer`、`platform`、`stage`、`contract_revision`、`case_list_sha256`、`case_lock_sha256`、`required_cases_sha256`（Stage 3 取 manifest 凍結鎖 SHA）、`required_case_set`、`case_ids`、`product_failures`／`safety_violations`（含 abort／比較器失敗前保全的來源及完整性診斷）、`tools`（每項 path 與 sha256／tree_sha256）、`tool_revision`（`git rev-parse HEAD`）、`tools_stage3_tree_sha256`、`dut`（kind、transport、com_pair、image、image_digest、boards）、`authorization`、`endpoint`、`host`（`platform.platform()`、`platform.machine()`、hostname 的 sha256 前 16 hex）、`sides`（每側：`label`、`role`、`release_manifest_sha256`（artifact 身分）、`runtime_digest`、`bundle_tree_sha256`、`runtime_tree_sha256`（第 2 步記錄、第 5.1 步與釋放後皆已核對不變的實際受測內容指紋，R3-F2；Task 14B ingest 以它核對 target）、`cli_exe` realpath、`cli_sha256`（實算）、`daemon_exe` realpath、`daemon_sha256`（實算）、`bundle_version`、`daemon_status_version`（suite 期間觀測）、`suite.status`、`suite.rc`、`suite.identity`、`identity_violations`、`clean_violations`、`release.released`、`release.checks`、`cleanup_violations`）、`rounds`、`verdict`、`reason_code`、`started_at`、`finished_at`。鍵名一律 snake_case，報告與測試使用同一鍵 `release_manifest_sha256`。
   - **補鍵與命名（2026-12-02 裁決第 5 項）**：
     - 頂層加 `stage3_context`（`{"sha256", "context"}`，取 manifest 凍結的 candidate context 原檔 SHA 與內容，R3-01）、`files`（out_dir 內原始檔清單，每筆 `{"path", "sha256"}`，path 為相對 out_dir 的 POSIX 路徑；至少含 candidate context 原檔複本與各側報告目錄的 endpoints 檔，每輪差分另存檔時一併列入，L-12）、`not_before`、`harness_identity`、`notes`（run 層級診斷，L-09）。
     - 每側加 `round`。上列 `clean_violations` 依層別改名：l1.5 為 `instance_fresh_violations`（T5 裁決第 1、8 項），l2／l3 為 `dut_clean_violations`。每側 release 物件在第 5.6 步拋例外時另有 `error`。
     - `tool_revision` 取第 2 步的同一值（第 6 項）；`tools_stage3_tree_sha256` 取 `m.tools` 中 path 為 tools/stage3 的 FrozenTree 摘要，`verify_frozen` 已核對它與執行中 import 快照、磁碟樹三者一致（L-11）。
     - **事件紀錄（2026-12-02 編排者裁決「T6-1 事件模型重新設計」 Q5）**：頂層新增 `schema_version`（值為 2；沒有這個鍵的舊報告視為 1）、`events` 與 `decision`（`{"verdict", "reason_code", "winner_seq", "reason_seq"}`），只增不改，既有鍵不刪、不改型別。`events` 每筆只含 `seq`、`kind`、`point`、`round`、`side`、`attempt`、`verdict`、`reason_code`、`stop`、`cause_seq`、`exception_type`、`exit_code`（只在 `SystemExit` 且 code 為整數或 None 時記錄）；不得包含絕對路徑、環境變數值、命令全文或例外訊息，診斷文字照舊只進 notes。**報告的任何欄位**（含 notes、release 的 error、各側與各輪的 notes）都不得寫入完整例外字串或 HarnessError 的 detail，只記例外型別名稱，加上原因碼登錄表內的 code；不在登錄表內的 code 一律不記（2026-12-03 編排者裁決「T6-1 第 10 輪（改由 Claude 實作、報告全欄位不寫例外字串、R10-09）」第 2 項，及2026-12-03 編排者裁決「T6-1 第 10 輪 Claude 修正的待決事項」第 1 項）。`unverified_failures` 另可含未驗證的安全來源列，欄位為 side、case、invariant、token、kind（固定為 safety_violation）、status（固定為 unverified）、round、report_ref、reason、unverified_reason，沒有 source_ref；這種列不得升格為已核實的安全違規（2026-12-03 編排者裁決「T6-1 第 10 輪 Claude 修正的待決事項」第 4 項）。讀取端（Task 14B ingest）必須接受這些新鍵。
   - **SPEC-GAP（第 12 項）**：L1.5 的 bridge runner 沒有產生 `daemon_status_version` 的來源；l1.5 一律記 null，報告頂層 notes 記 daemon_status_version not observed by bridge runner。L2／L3 由 5B-3 提供。
   - **收尾出口（T6-1 審查收斂）**：
     - out_dir 建立之後的所有步驟，都走同一個收尾出口：附件列冊 → 合併結果 → 寫 `ab-report.json`。
     - 已驗證的產品 FAIL 與安全違規、主執行區中斷、收尾中斷、附件列冊錯誤、單側收集或比較器錯誤，各自是獨立的候選結果，全部依 `VERDICT_PRECEDENCE` 合併，不互斥；最終 reason_code 取勝出的候選。
     - 必要附件（candidate context 複本、每個執行過側別的 endpoints 檔）缺漏或無法列冊 → `INFRA_ERROR`／`HARNESS_SUITE_INFRA_ERROR` 候選。
     - **報告重試規則**：報告組裝、序列化與原子寫入合計最多嘗試 2 次。第一次遇到任何例外（一般 `Exception` 或非一般例外）都重試一次，並把該例外加為候選（`KeyboardInterrupt` → `ABORTED`，其他 → `INFRA_ERROR`）。第二次仍失敗即停止：曾有非一般例外時，依上一節重拋原例外物件；否則拋帶診斷訊息的 `RuntimeError`。連續兩次失敗時可能沒有報告，這是已知限制。
     - **已知限制（T6-1；2026-12-11 擁有者裁決接受殘餘風險；PASS 證據必須同時有 PASS 報告與 `run_ab` 正常返回）**：
       1. 非一般例外在 except 第一個敘述之前到達時，被捕捉的原物件會遺失，但最終不會是 PASS；
       2. 報告 rename 之後才到的中斷，磁碟上可能留著 PASS 報告而 `run_ab` 拋出例外（本條由 T6-2 的 CLI 與 T14B 的證據留存落實）；
       3. `jsonio` 未刪除暫存檔時留下 `ab-report.json.<隨機>.tmp`，報告本名只會是 INFRA 或不存在，T14B 只讀本名；
       4. 同一敘述內的位元組碼時窗；
       5. 驅動迴圈最外層回邊與離開點的第二個中斷會逸出 `run_ab`；
       6. 報告兩次嘗試都在寫入前被中斷時沒有報告；
       7. cleanup 第二次外部呼叫的成因（MY3）：若 `finish_owned` 在 cleanup 以一般例外失敗後，改讓其他段的例外逸出而經共同出口重入，外部 cleanup 會多呼叫一次，現行判斷器放行。此情形只在測試替身出現（正式的 `dut_state.cleanup_instance` 自行接住一般例外）；即使出現，第一次失敗已記為 `INFRA_ERROR`，該輪不會判 PASS；多出的一次只刪除已比對過的暫存 RUN_DIR。T6-2 評估「K／S 延後送達」時一併處理。
   - **例外處理不變式（2026-12-02 編排者裁決「T6-1 例外處理的判定語意與驗收不變式」第 7 項）**：T6 的審查與驗收以下表為準。收斂判準：每條不變式都有測試；事件空間的每一格都對應到測試，或寫明不需要的理由。單一事件的測試以「無 FAIL」為基底，斷言精確的 verdict 與 reason_code，不得只斷言「不為 PASS」。

     | # | 不變式 | 依據 |
     |---|---|---|
     | I1 | `load_manifest` 失敗時，任何例外型別都原樣拋出同一物件：不重讀、不建立 out_dir、不寫報告、不執行命令。 | 第 1 步 |
     | I2 | out_dir 位於 repo_root 內或已存在時，拋 `HarnessError("HARNESS_MANIFEST_INVALID")`：不建立 out_dir、不寫報告、不執行命令。 | 第 1 步 |
     | I3 | 本次建立的 out_dir 一旦確認為安全報告位置（SECURED），後續必走共同收尾並寫出 `ab-report.json`；唯一的事後例外是報告兩次嘗試都失敗。**安全例外（唯一的前置例外）**：mkdir 失敗，或 mkdir 已成功、但無法確認目錄型別、身分、owner 或 POSIX 0700 權限時，視為沒有安全報告位置：不在該處寫任何內容，拋 `HarnessError("HARNESS_MANIFEST_INVALID")`，detail 以固定字串 `out_dir not secured:` 開頭。chmod 失敗、但獨立查驗證明仍符合安全要求時，必須進共同收尾記錄該失敗，不得直接無報告退出。此例外只適用於 out_dir 的建立與安全確認步驟；其他任何步驟的錯誤，都不得以此為由不寫報告。 | 收尾出口、Q2 |
     | I4 | 每一個失敗事件各自產生一個候選（見下節「事件 → 候選對應」），最終 verdict 是全部候選依 `VERDICT_PRECEDENCE` 取最嚴重者。 | 第 8 步、收尾出口 |
     | I5 | 非 FAIL 的最終 reason_code，取勝出 verdict 等級中全域發生序號最早的事件。FAIL 的勝出輪與 reason_code 依 I5b。側別摘要與輪摘要不得作為另行排序的候選。 | 第 8 步、Q1 |
     | I5b | 最終為 FAIL 時，先取最早有已成立 FAIL 的輪。該輪有 abort（含非一般例外）時，reason_code 為該輪最早 abort 事件的碼；沒有 abort、但比較區有一般例外時，為 `HARNESS_COMPARATOR_ERROR`；其餘為該輪 combine 的 reason（FAIL 時為 null）。只有單側已成立 FAIL、尚未到 combine 時，也是 null。一般的單側收集錯誤與 run 收尾錯誤不改變該 FAIL 輪的 reason，但每個錯誤仍各自產生候選並保存診斷。較晚的輪與收尾不改變較早勝出 FAIL 輪的 reason。 | 第 5.8、6、8 步、Q1 |
     | I6 | 只有在沒有任何非 PASS 候選、而且所有輪都 PASS 時，最終才是 PASS。 | 第 8 步 |
     | I7 | 產品 FAIL 與安全違規，只有來自身分已驗證側別的單側收集，或兩側都已驗證的差分，才進入 `product_failures`／`safety_*`；其餘只進 `unverified_failures`。 | 第 5.8 步 |
     | I8 | 已收集的已驗證 FAIL，不會因任何後續事件而遺失；只要存在，最終 verdict 就是 FAIL。 | 第 5.8、5.9 步 |
     | I9 | 每個已建立的實例，都會嘗試釋放驗證並呼叫 `cleanup_instance`。若失敗點本身就是該呼叫，則只嘗試其餘部分。 | 第 5.6 步 |
     | I10 | 任一側發生 abort 之後，不啟動後續側別或輪次，也不跑本輪比較。 | 第 5.8 步 |
     | I11 | 發生任何非一般例外之後，只完成當側的釋放與清理，接著只做收尾；之後不得有新的側別或輪次，也不得有 suite、CLI、activate 或 git 命令。 | 第 5.9 步 |
     | I12 | 若曾發生非一般例外，`run_ab` 結束時重拋發生順序第一個的原物件，型別與 `SystemExit.code` 不變。 | 第 5.9 步 |
     | I13 | 一般例外不會穿出 `run_ab`，只有四種情況例外：I1、I2、I3 的安全例外，以及報告兩次都失敗且沒有非一般例外時拋的帶診斷 `RuntimeError`。安全位置確認之後的其他一般例外，一律記為候選並收尾。 | 第 1 步、收尾出口、Q2 |
     | I14 | 有重試的接點（`collect_side_findings`、報告組裝、`dumps_report`、`atomic_write_text`）最多嘗試 2 次。第一次的例外即使重試成功，仍是一個事件：產生候選；若是非一般例外，也記入有序紀錄。 | 收尾出口、第 5.9 步 |
     | I15 | 同一筆來源只記一次，以 `(side, case, source_ref, round)` 去重。 | 第 5.8 步記錄格式 |
     | I16 | 沒有 abort 的一般 FAIL，照常跑完第二輪。 | 第 5.8 步 |
     | I17 | 執行任何命令之前的檢查若失敗，就不執行 activate、suite、cli 命令。這些檢查包括：層別防線、harness 身分、`boot_ticks_now` 例外、`verify_frozen` 違規、tree hash 錯誤。 | 第 1、2 步 |
     | I18 | 紀錄中只要有任何 `BASELINE_INVALID`、`INFRA_ERROR` 或 `ABORTED` 候選，最終 verdict 不得為 PASS；最終為 FAIL 時，紀錄中必須有已驗證的 FAIL 候選（I7）。因此一般錯誤之後續行的路徑，結論只能是有已驗證證據的 FAIL，或其他非 PASS 等級。 | Q4 |
   - **事件 → 候選對應（同裁決第 7 項）**：
     - 例外事件依型別：`KeyboardInterrupt`（任何接點）→ `ABORTED`／`HARNESS_ABORTED`；其他非一般例外（任何接點）→ `INFRA_ERROR`／`HARNESS_SUITE_INFRA_ERROR`；一般例外依接點，實作的對應必須與下表一致。
     - 由結果值產生的事件：

       | 事件 | 候選 |
       |---|---|
       | `verify_frozen` 回傳違規（第 2 步，全域） | `INFRA_ERROR`／依第 2 步的違規分類 |
       | `verify_frozen` 回傳違規（第 5.1 步，側別） | `INFRA_ERROR`／`HARNESS_MANIFEST_DRIFT` |
       | tree hash 與 `trees` 不同（側前或釋放後） | `INFRA_ERROR`／`HARNESS_MANIFEST_DRIFT` |
       | `verify_clean` 有違規 | `INFRA_ERROR`／`HARNESS_DUT_NOT_CLEAN` |
       | `verify_run_identity` 有違規 | `INFRA_ERROR`／`HARNESS_ARTIFACT_MISMATCH` |
       | suite status 為 `INFRA_ERROR` 或不支援的值 | `INFRA_ERROR`／suite 回報的碼或 `HARNESS_SUITE_INFRA_ERROR` |
       | 釋放未確認：`released=False`，或因釋放步驟例外而合成 | `INFRA_ERROR`／`HARNESS_RELEASE_UNCONFIRMED` |
       | `cleanup_instance` 回傳違規，或因例外而未完成 | `INFRA_ERROR`／`HARNESS_RELEASE_UNCONFIRMED` |
       | 必要附件缺漏或列冊失敗 | `INFRA_ERROR`／`HARNESS_SUITE_INFRA_ERROR` |
       | harness 身分拒絕 | `INFRA_ERROR`／`HARNESS_RELEASE_UNCONFIRMED` |
       | 層別 l2／l3（T6-1） | `INFRA_ERROR`／`HARNESS_SUITE_INFRA_ERROR` |
       | 已驗證產品 FAIL 或安全違規 | `FAIL`／該輪 reason |
       | 比較結果非 PASS | 依 `ab_verdict.combine` |
       | 未驗證側的來源 | 不產生 FAIL 候選，只進 `unverified_failures` |
     - **事件時點與實際結果（2026-12-02 編排者裁決「T6-1 事件模型重新設計」 Q3、設計稿 M5）**：suite status 的事件在取得 `SuiteRun` 並驗明 status 時立即記錄，不延到釋放或清理之後。非一般例外只先產生型別候選；其他 fail-closed 候選依實際未確認的事實另行產生。suite 被打斷時，先檢查磁碟上實際的 endpoints，再依 snapshot、release、cleanup、tree 與附件列冊的實際結果判定，不依接點名稱推定缺檔。snapshot 失敗而沒有取得 `PreStopSnapshot` 時，不呼叫 `verify_released`，合成 `released=False` 並繼續 cleanup。所有合成事件使用新序號，並連結到觸發它的事件。
     - **接點層級的完整規則**：G／K／S／V × 前置狀態的規則表、判定演算法與控制流程，見 `docs/rust-refactor/reviews/s3-briefs/t6-1/design-t6-1-events.md`（docs/parity-amendments 分支）第 3～5 節，依同裁決採用；與本 plan 衝突時以本 plan 與 s3.md 裁決為準。
   - **停止與續行（2026-12-02 編排者裁決「T6-1 事件模型重新設計」 Q4、設計稿 M7）**：停止與 verdict 是兩個獨立維度。一般的單側收集錯誤，每次都產生 run 層候選，最多兩次純讀取嘗試；沒有 abort 或非一般例外時，繼續後續側別、比較與複驗。一般比較錯誤只結束當輪比較，不取消預定的複驗輪。前置的一般 boot_ticks／context 錯誤可以繼續安全的全域診斷，但不啟動側別。任何非一般例外之後，不得再執行 git 等外部命令。所有仍可到達的後續事件，都納入事件矩陣。

**Steps:**

- [ ] **Step 1：寫失敗測試**（haiku）`tests/test_stage3_ab_runner.py`，關鍵測試：

```python
from __future__ import annotations

import json
import os

import pytest

import fakes_suites
import stage3_fakes as fakes
from tools.stage3 import ab_runner, release_check

pytestmark = [pytest.mark.core_portable, pytest.mark.memory_only]

NON_ROOT = ab_runner.HarnessIdentity(platform="posix", euid=1000, cap_eff=0)


@pytest.fixture(autouse=True)
def _deterministic_harness(monkeypatch):
    # 第 10 項：harness 身分與 boot ticks 一律注入，Linux 與 Windows CI 結果相同。
    monkeypatch.setattr(ab_runner, "_harness_identity", lambda: NON_ROOT)
    monkeypatch.setattr(release_check, "boot_ticks_now", lambda: 123456)


def _env(tmp_path, **kwargs):
    # 第 2 項：分母只在假 repo 縮小；單輪測試關閉複驗（範本預設開啟）。
    return fakes_suites.ab_env(tmp_path, denominator="fixture-small", **{"reverify.enabled": False, **kwargs})


def _run(tmp_path, env, probe, clock):
    with env.frozen_checks():   # 第 2 項：seed 讀取與執行中工具身分只在 context 內 patch
        return ab_runner.run_ab(env.manifest, out_dir=tmp_path / "out", repo_root=env.repo, run=env.runner,
                                spawn=env.runner.spawn, probe=probe, clock=clock.now, sleep=clock.sleep, now=clock.iso)


def _key(path):
    return os.path.realpath(str(path))   # L-02：釋放快照以 realpath 作鍵


def test_happy_path_order(tmp_path):
    env = _env(tmp_path)
    res = _run(tmp_path, env, fakes.FakeProbe(), fakes.FakeClock())
    assert res.verdict == "PASS"
    sides = [c["side"] for c in env.recorded() if c["kind"] == "functest"]
    n = len(env.m.case_ids)
    assert sides == ["A"] * n + ["B"] * n   # L-01：func-test 逐案呼叫
    a_env = [c["env"] for c in env.recorded() if c["kind"] == "functest"][0]
    assert a_env["SERIALWRAP_DAEMON_EXE"] == str(env.m.sides[0].daemon_exe)


def test_b_not_started_when_a_release_unconfirmed(tmp_path):
    env = _env(tmp_path)
    probe = fakes.FakeProbe(by_exe={_key(env.m.sides[0].daemon_exe): [(env.a_daemon_pid,)]})
    res = _run(tmp_path, env, probe, fakes.FakeClock())
    assert (res.verdict, res.reason_code) == ("INFRA_ERROR", "HARNESS_RELEASE_UNCONFIRMED")
    sides = [c["side"] for c in env.recorded() if c["kind"] == "functest"]
    assert sides and set(sides) == {"A"}
    report = json.loads((tmp_path / "out" / "ab-report.json").read_text(encoding="utf-8"))
    assert report["verdict"] == "INFRA_ERROR"
    assert report["sides"][0]["release"]["released"] is False


def test_both_sides_on_default_python_rejected(tmp_path):
    env = _env(tmp_path, functest_identity="python_default")
    res = _run(tmp_path, env, fakes.FakeProbe(), fakes.FakeClock())
    assert res.reason_code == "HARNESS_ARTIFACT_MISMATCH"


def test_manifest_drift_runs_nothing(tmp_path):
    env = _env(tmp_path)
    p = env.repo / "tests" / "acceptance" / "cases.yaml"
    p.write_text(p.read_text(encoding="utf-8") + "\n# drift\n", encoding="utf-8")
    res = _run(tmp_path, env, fakes.FakeProbe(), fakes.FakeClock())
    assert (res.verdict, res.reason_code) == ("INFRA_ERROR", "HARNESS_MANIFEST_DRIFT")
    assert {c["kind"] for c in env.recorded()} <= {"git", "docker"}


def test_b_product_fail_survives_release_unknown(tmp_path):
    env = _env(tmp_path, b_functest_rc=1, b_product_fail_rounds=(1,))
    probe = fakes.FakeProbe(by_exe={_key(env.m.sides[1].daemon_exe): [None]})
    res = _run(tmp_path, env, probe, fakes.FakeClock())
    assert res.verdict == "FAIL" and res.reason_code == "HARNESS_RELEASE_UNCONFIRMED"
    report = json.loads(res.report_path.read_text(encoding="utf-8"))
    b = next(s for s in res.sides if s.label == "B" and s.round == 1)
    assert b.identity_violations == ()
    expected = env.failure_sources("B", 1)
    assert expected
    recorded = {(r["case"], r["source_ref"], r["round"]) for r in report["product_failures"] if r["side"] == "b"}
    for failure in expected:   # M-01：fixture 的 side 是大寫標籤，T7 記錄是小寫 b，改比 (case, source_ref, round)
        assert (failure["case"], failure["source_ref"], 1) in recorded
        assert failure["case"] in env.m.case_ids
        source = b.report_dir / failure["source_ref"]
        assert source.is_file()
        assert json.loads(source.read_text(encoding="utf-8"))["verdict"] == "FAIL"


@pytest.mark.parametrize("release_unknown", [False, True])
def test_b_rc1_without_product_evidence_is_infra(tmp_path, release_unknown):
    env = _env(tmp_path, b_functest_rc=1)  # 原始逐案報告完整 PASS，不隱含產品 FAIL
    probe = fakes.FakeProbe(by_exe={_key(env.m.sides[1].daemon_exe): [None]}) if release_unknown else fakes.FakeProbe()
    res = _run(tmp_path, env, probe, fakes.FakeClock())
    assert res.verdict == "INFRA_ERROR"
    assert res.reason_code == "HARNESS_SUITE_INFRA_ERROR"  # suite 回報 INFRA 先於釋放未確認，同級取最早（2026-12-02 編排者裁決 Q3）
    report = json.loads(res.report_path.read_text(encoding="utf-8"))
    assert report["product_failures"] == []
    assert env.failure_sources("B", 1) == []


def test_release_checked_even_when_suite_raises(tmp_path):
    env = _env(tmp_path)
    env.runner.raise_on("functest:", RuntimeError("boom"))
    res = _run(tmp_path, env, fakes.FakeProbe(), fakes.FakeClock())
    assert res.sides[0].release is not None
    assert res.verdict == "INFRA_ERROR"
```

（`fakes_suites.ab_env` 由 Task 5B 提供：建 manifest、`RecordingRunner`，並以 `on("functest:", …)` 依 env 中的 artifact 寫出報告樹；`functest_identity="python_default"` 時不論 env 一律寫 Python 基線身分。程序 rc 與 `b_product_fail_rounds` 獨立；只有明示失敗輪次才建立可歸屬 B 的逐案 FAIL 原始檔。上述來源與身分斷言也適用下表全部產品 FAIL 案例，不能只斷言最後 verdict。）

（T6-1 對 `fakes_suites` 的補強，2026-12-02 裁決第 2 項：
- **Git 快照**：`ab_env` 建好後，以當下假 repo 的全部位元組作為 index 與 tool_revision（`fakes_suites.TOOL_REVISION`）的內容；`SuitesRunner` 照常記錄 git 呼叫（kind 為 git），回應改由快照產生。模擬規則與 T3 測試的私有 helper 相同。
- **`env.frozen_checks()`**：只在 context 內 patch T1 的 seed 讀取器與 T3 的執行中工具身分（指向假 repo 的 tools/stage3）；離開即還原，不影響其他測試檔。
- **`ab_env(denominator="fixture-small")`**：只在假 repo 內把不在 `SMALL_DENOMINATOR_CASES` 的 L1.5 必要案改為 conditional，兩份 cases.yaml、兩份 cases.lock.json、source-manifest 與 T1 分母鎖同步改寫；Linux L1.5 分母變成 5 案（`BRIDGE_CASES` 加上涵蓋 L1.5／linux 六個 invariant 的最小 bridge 子集 `INVARIANT_COVER_CASES`）。預設 `"full"`，5B-1 測試語意不變。依 2026-12-01 編排者裁決「5B-1 開工時的兩項」第 4 項，產品碼不得有任何縮小分母的路徑；2026-12-02 裁決第 2 項重申，小分母只存在於假 repo。
- **`layer_manifest(repo, layer=…)`**：只供 T6-1 的 l2／l3 fail closed 測試建立 manifest；l2／l3 的 `ab_env` 仍屬 5B-3。）

其餘（「T6-2」欄標示移到 T6-2 的項目；其餘都在 T6-1）：

| 測試名 | 設定 | 斷言 |
|---|---|---|
| `test_reverify_always_runs_second_round` | `reverify.enabled=True` | `len(res.rounds) == 2`、第二輪 functest 側別順序 `["B","A"]`，即使第一輪 FAIL 也執行 |
| `test_reverify_requires_both_rounds_pass` | `reverify.enabled=True`、`b_functest_rc={2:1}`、`b_product_fail_rounds=(2,)`；第一輪全 PASS，第二輪 B 產生完整身分／逐案 FAIL 原始檔 | `res.verdict == "FAIL"`，第二輪 B 的 source_ref／原始 FAIL 檔保留且可核對，第一輪 PASS 不能抵銷 |
| `test_reverify_rc1_without_product_evidence_is_infra` | `reverify.enabled=True`、`b_functest_rc={2:1}`、不設定產品失敗輪次；兩輪逐案原始報告全 PASS | 最終 INFRA_ERROR，product_failures 為空，不能因第二輪 rc=1 製造產品 FAIL |
| `test_fail_not_masked_by_infra` | `b_product_fail_rounds=(1,)`，第一輪 B 有可核對原始產品 FAIL、第二輪 ab_diff 丟 `HarnessError` | `res.verdict == "FAIL"`，第一輪失敗來源與第二輪 INFRA 診斷俱在 |
| `test_same_round_fail_survives_comparator_and_suite_infra` | 同輪 B 一案已驗證產品 FAIL＋另一案缺失／SKIP 或比較器丟 HarnessError，suite 可為 INFRA_ERROR | 最終及 ab-report 均 FAIL，product_failures 保留可核對 source_ref，完整性／比較器診斷俱在，供 T14B 真實串接 |
| `test_drift_between_sides_aborts_b` | A 執行期間（`on` effect）改寫 B 的 `bin/serialwrapd` | `reason_code == "HARNESS_MANIFEST_DRIFT"`、無 B functest |
| `test_sideload_between_sides_aborts_b`（R3-F2） | A 執行期間（`on` effect）在 B 的 bundle 新增未列於 manifest 的 `bin/version.dll`（manifest 不動，`verify_frozen` 仍為 `[]`） | `reason_code == "HARNESS_MANIFEST_DRIFT"`、無 B functest、`verdict != "PASS"` |
| `test_trimmed_case_ids_refused` | `case_ids` 少一個必要案例 | `reason_code == "HARNESS_CASE_SET_INCOMPLETE"`、無任何 functest |
| ~~`test_historical_longrun_od09_not_frozen_refuses_before_a`~~（依 OD-113 不做，2026-12-23 T6-2 修訂；長跑 tier 由 `test_hardware_gates_before_lock[l3_longrun]` 拒絕） | 明示 `acceptance_state="historical-deferred"`，在隔離假 repo 準備合法 deferred 複本後才計算 manifest SHA；使用仍合法的 Stage 1B／2.4 歷史長跑 item，不恢復 S3 長跑 ID | `HARNESS_OD09_NOT_FROZEN`、無 activate／suite；正式 YAML／歷史帳本 bytes 不變，另建 current fixture 仍 frozen；Stage 3 非長跑另驗不觸發此長跑分支 |
| `test_stage3_nonlongrun_never_registers_longrun` | Stage 3 `tier="p0,p1,remote"`；記錄 registration 呼叫及 frozen tree 前後 hash | registration 為零、工具樹不變，完整 required 集合仍被檢查；歷史／另核准長跑的外部帳本 A→登記→重驗→B、併發及拒絕分支另參數化。T6-1 只交付 l1.5 版本（斷言見上方「T15 交接」的分配），l3 版本 `test_stage3_nonlongrun_never_registers_longrun_l3` 屬 T6-2；長跑參數化依 OD-113 不做 |
| `test_l3_supervisor_present_refused`（T6-2） | `layer="l3"`、`cli:service status` 回已註冊 | `reason_code == "HARNESS_FAILURE_RETENTION_UNVERIFIED"`。起 daemon 前就查到監管：在 `side.bench_guard` 拒絕，沒有 start、stop 與引擎；起 daemon 之後才出現：A 仍執行停止與釋放驗證 |
| `test_dut_not_clean_aborts_before_suite`（T6-2） | `layer="l2"`、`cli:session list` 回 COM1 ATTACHED | `reason_code == "HARNESS_DUT_NOT_CLEAN"`、無 testpilot 呼叫 |
| `test_suite_rc_unknown_is_infra` | A functest rc=5 | 該側 `suite.status == "INFRA_ERROR"`、最終 `INFRA_ERROR` |
| `test_out_dir_exists_refused` | 先建立 out 目錄 | `HarnessError.code == "HARNESS_MANIFEST_INVALID"` |
| `test_side_env_propagated` | — | 所有 side 命令的 `side` 欄位非 None，B 的 `round` 為 `"1"` |
| `test_report_records_identity` | — | `report["sides"][1]["release_manifest_sha256"] == m.sides[1].release_manifest.sha256`；`cli_sha256`、`daemon_sha256`、`runtime_digest`、`tool_revision`、`tools_stage3_tree_sha256`、`dut.transport` 存在；`report["sides"][1]["bundle_tree_sha256"] == ab_manifest.bundle_tree_sha256(m.sides[1].bundle_dir)`、`report["sides"][1]["runtime_tree_sha256"] == ab_manifest.runtime_tree_sha256(m.sides[1].bundle_dir)`（R3-F2） |
| `test_keyboard_interrupt_still_releases` | functest 丟 `KeyboardInterrupt` | `pytest.raises(KeyboardInterrupt)`；之後 `ab-report.json` 存在且 verdict `ABORTED`，A 的釋放驗證已執行 |

T6-1 另加（2026-12-02 裁決，括號內為項次）：

| 測試名 | 設定 | 斷言 |
|---|---|---|
| `test_root_harness_refused_before_any_side`（2026-12-01 T5B 裁決第 1 項） | 注入 euid=0、CapEff 第 21 位、euid 讀不到、CapEff 讀不到 | INFRA_ERROR、`HARNESS_RELEASE_UNCONFIRMED`；沒有任何命令（含 git）、未取 not_before、未建立實例；報告 `harness_identity.checked` 為 true |
| `test_harness_identity_allowed_cases_run`（第 10 項） | POSIX 非 root 且只有其他 capability；Windows（`platform="nt"`） | PASS；`harness_identity.checked` 依序為 true、false |
| `test_not_before_taken_once_and_propagated` | `boot_ticks_now` 回固定值或 None | 只呼叫一次；`suites.run_side` 與 `snapshot_from_endpoints` 每次收到同一值；probe 的每次掃描同值；報告頂層記錄 |
| `test_l2_l3_fail_closed_before_any_command`（第 1 項；T6-2 已由 `test_hardware_gates_before_lock` 取代） | `layer_manifest` 建 l2、l3 | INFRA_ERROR、`HARNESS_SUITE_INFRA_ERROR`；runner 與 probe 零呼叫；未呼叫 `_harness_identity`；未建立實例；notes 含 runner not delivered |
| `test_out_dir_inside_repo_refused`、`test_out_dir_created_owner_only`（第 15 項） | out_dir 位於 repo_root 內；正常執行 | 前者拋 `HARNESS_MANIFEST_INVALID`、不建立目錄、零命令；後者在 POSIX 上 out_dir 沒有 group／other 權限 |
| `test_release_harness_error_synthesizes_unreleased`（第 7 項） | `snapshot_from_endpoints` 或 `verify_released` 拋 HarnessError | INFRA_ERROR、`HARNESS_RELEASE_UNCONFIRMED`；A 的 release 為 released=False 且報告有 `error`；cleanup 照常；無 B functest |
| `test_verify_frozen_violation_classification`（第 8 項） | 參數化第 2 步的違規清單，含前後順序互換 | 依第一筆前綴分類；無 functest、無實例 |
| `test_frozen_violation_between_sides_is_drift`、`test_tree_hash_error_before_sides_is_drift` | 第 5.1 步才出現的違規；第 2 步樹摘要拋 `HARNESS_ARTIFACT_MISMATCH` | 都是 `HARNESS_MANIFEST_DRIFT`、無 functest |
| `test_abort_stops_whole_run`（第 9 項） | 複驗開啟，第一輪 A 釋放未確認 | 只有第一輪 A 執行；`res.rounds` 只有第 1 輪 |
| `test_keyboard_interrupt_after_product_fail_stays_fail` | 第一輪 B 產品 FAIL，第二輪 B 丟 KeyboardInterrupt | 重新拋出；報告 verdict FAIL，第 1 輪 product_failures 保留，第二輪 B 的釋放驗證已執行 |
| `test_tool_revision_taken_once_and_inputs_forwarded`（第 6 項） | 傳入 `trusted_pair_map` | load 與三次 `verify_frozen` 都收到同一物件與同一 `tool_revision`；git 的 HEAD 查詢只有一次 |
| `test_report_new_keys`（第 5、12 項） | — | `stage3_context`、`files`（相對路徑且 SHA 可核對，含 context 複本與兩側 endpoints 檔）、`not_before`、`harness_identity`、`notes`；每側 `round`、`instance_fresh_violations`（無 `clean_violations`）、`daemon_status_version` 為 null |
| `test_verdict_precedence` | — | `VERDICT_PRECEDENCE` 與介面一致 |

`tests/test_stage3_ab_diff.py` 另加 `collect_side_findings` 的紅燈（第 3、4 項）：與 `diff_l15` 的 product_failures、baseline_failures、unverified_failures 及 `safety_tokens` 逐筆相同；不需要另一側報告；不在必要集合的 FAIL 留在 unverified；`round`／`report_ref` 加註；不合法參數拋 `HARNESS_COMPARATOR_ERROR`。

- [ ] **Step 2：Run** `python3 -m pytest -q tests/test_stage3_ab_runner.py` → Expected: FAIL（`ImportError`）。`tests/test_stage3_ab_diff.py` 只有新增的 `collect_side_findings` 測試失敗（`AttributeError`），其餘 T7B 測試照常通過。
- [ ] **Step 3：實作**（luna）依執行序；依 P0 T14 在測試檔頭寫 `pytestmark`。時程依 2026-12-02 裁決第 14 項：codex 週額度已超過 Stage 3 上限，luna 實作與 terra 審查等 2026-12-07 額度重置後才執行；紅燈與 fixture 由 gb10 的 Claude session 先行。擁有者可改裁由 Claude 實作。
- [ ] **Step 4：Run** 同上 → Expected: PASS。接著由編排者以 P2 func-test bridge 模式與 Linux 候選及同 CLI A 包實跑一次 Linux L1.5 A/B（manifest 範本 `tests/acceptance/examples/ab_manifest.l15.example.json` 的實際路徑僅填於非公開執行副本），完整彩排原始報告及附件存擁有者可控的非公開位置，保全原位元組及 SHA256；公開 `docs/rust-refactor/evidence/rehearsal/stage3-ab/<run_id>/` 只放依 §0.4 檢查的 manifest／去識別摘要／hash，以不含機敏資訊的來源 ID、雙 hash 與保管／後續責任 ID 對應，不寫私有位置或帳號。M2 尚無 T14B，完成非公開報告保全與下列程序檢查即為本 Task 此步驗收，不要求 ingest。T14B 交付後，使用另設彩排 target／隔離索引補驗 ingest 串接，公開正向仍須先滿足 BO-P9-19 的替代驗證；結果照實記錄，無可信 FAIL 的公開拒收不寫 entry，可信受限 FAIL 依 T14 分支保全。不得把彩排 entry 登入正式索引或代替最後 RC 重跑，PR 描述只寫上述可公開來源 ID、hash 與責任歸屬。
  - **時程（2026-12-02 裁決第 13 項）**：Linux L1.5 出口 85 案中有 57 案要等 5B-2 的 contract-blackbox runner，5B-2 合併前的彩排必然是 INFRA_ERROR。T6-1 合併後可先做一次程序彩排，結果照實記錄為 INFRA_ERROR，只驗收非公開保全與下列 R9-02 程序；T6 的正式驗收（本步與程序檢查）等 5B-2 合併後重跑一次。
- [ ] **程序檢查（R9-02）**：編排者核對非公開彩排報告及遞迴附件與原始 hash 一致，逐項檢查公開彩排檔案及所有引用只含允許的 manifest／去識別摘要／hash；不得有原始 WAL、wire、log、stdout／stderr、整棵原始報告樹、私有位置或識別資訊。將來源 ID、核對 hash 與檢查責任 ID 記於 PR 驗收，確認後續隔離 ingest 的 BO-P9-19 前提未被省略；未通過此檢查不得完成 T6。
- [ ] **Step 5：commit** `feat(stage3): 新增 Sequential A/B 執行器`。

---

## Task 7B：L1.5 A/B 差分（`tools/stage3/ab_diff.py`）

**測試責任：** gb10 的 Claude session（先提交紅燈測試）
**實作責任：** gb10 的 Claude session；terra 獨立審查一至兩輪，重型／原生執行交編排者或 a250113
**Changelog fragment:** `changelog.d/rust-p9-07b-ab-diff.md`
**BLOCKED-OWNER:** 無（純 L1；真實報告屬 BO-P9-01）。

P2 的比較器是單次 run 的 WAL↔wire 工具（`comparison.v1`），P3 的 `ab_compare.py` 是 junit 比較；兩者都不產生 A/B 差分。本 Task 補上 L1.5 A/B 差分，只讀兩側 func-test 報告目錄，不 import P2 模組。

**M1 移植／B11 驗收**：`origin/feature/rust-refactor-p9a:tools/stage3/ab_diff.py`（2f19aba7）的 foreign_holders 易變規則尚未完成獨立審查。先證明僅成功 daemon status／health.status 的頂層快照可被忽略；危險 holder、holder_unknown、錯誤回應、巢狀同名欄位不得被掩蓋，安全不變量須有獨立決定性反例。審查後請擁有者追認或撤回該規則；未定案不能凍結 target，不能自行放寬正規化。

**完整 runner 承接與先後順序**：`load_case_runs`／`diff_l15` 的舊 func-test 目錄假設須擴為各來源觀測 envelope，保留原始檔 provenance；每個 required case 都有該側 release artifact、結果／安全判定及可比較觀測。本 Task 在 M1 先定報告資料契約，以自帶的 `tests/fakes_ab_diff.py` 產生 bridge／blackbox／native／rust-l1 的純資料報告樹，只用 stdlib 與 T2 基礎替身，不 import `fakes_suites` 或 `tools.stage3.suites`。M2 T5B 依此契約產生真實 adapter 輸出並驗串接，T7B 不依賴尚未交付的 T5B。缺來源／觀測不能補空記錄當相同；rust_only 僅依既有 BC 絕對驗收規則。先加各來源與缺觀測反例，不能因舊函式只認 bridge 資料夾而跳過案例。

**Files:**
- Create: `tools/stage3/ab_diff.py`
- Create: `tests/fakes_ab_diff.py`（本 Task 自帶純報告 fixture，依上述資料契約寫 manifest／comparison／CLI 觀測、bridge 檔或其他 runner envelope 及其原始來源檔；可逐案／逐側指定 verdict、安全結果、觀測與缺檔。fixture 不呼叫 adapter、ingest 或實機，T7B 的紅燈／綠燈測試不依賴 T5B）
- Modify: `contracts/ab_normalization.yaml`（P5 06 Task 20 已建立〔具名映射、`approved_revision`、`reviewed_by`〕；本 Task 只追加下列鍵、不改既有映射，變更需獨立審閱：`g1_exception_message: true`；`g2_set_paths`：依 `spec-reconciliation.md` 標為 G2 的條目列出順序未定義的 JSON 路徑（例：`event.reload` 回傳清單）；`volatile_keys: [pid, cmd_id, wall_ts, elapsed_ms, socket, created_at, started_at, finished_at, last_rx_at, last_tx_at, last_probe_at, last_state_change_at, last_ready_at, detached_at]`；`instance_root_placeholder: "<ROOT>"`；新增前需審閱，變更即改變 `contract_revision`。**N1b-1a**：追加 `l15_case_scope`（`decision_ref`、`verdict_only`、`not_applicable.{a_side,both_sides}` 三份擁有者點名的案清單，互不相交；`verdict_only_observed` 隨 N1b-2），`approved_revision` 4 → 5，`reviewed_by` 追加非實作者審查者）
- Marker（P0 T14 檔內 `pytestmark`，非 YAML 登錄）：（`test_stage3_ab_diff.py: {class: core_portable, resources: [memory_only]}`）
- Test: `tests/test_stage3_ab_diff.py`

**Interfaces — Produces:**

```python
DIFF_SCHEMA = "stage3-ab-diff.v1"
def load_case_runs(report_dir: Path) -> dict[str, list[Path]]       # case_id -> [run 目錄]；bridge 及上述各 runner envelope 都承接，不以 mode=="bridge" 排除其他來源
def normalize_response(obj: Any, *, rules: Mapping[str, Any], instance_root: str,
                       roots: Sequence[tuple[str, str]] = ()) -> Any
    # G1：error_code=="EXCEPTION" 時刪 message；G2：g2_set_paths 的清單排序；volatile_keys 刪除；字串中的 instance_root 換成 placeholder
    # N1a：roots 為產生端宣告的 (label, path)，字串值中的宣告根換成 `<ROOT:label>`（只在路徑段邊界、由長到短；物件的鍵不換；
    #      與推導的 instance_root 同一路徑時以宣告根為準）；instance_root 參數與 `<ROOT>` 占位符維持不變，bridge 行為不變
    # N1b-1a：另套用 `mappings`（R-M1～R-M3）、`identity_values`、`value_transforms`（具名轉換）；
    #         單獨呼叫時不知道命令，只套用不帶 `commands` 限定的轉換
def diff_l15(a_dir: Path, b_dir: Path, *, registered: Mapping[str, str], case_changes: Mapping[str, str],
             required_case_ids: set[str], rules_path: Path, mode: str = "ab") -> dict
    # {"schema_version":DIFF_SCHEMA,"ok":bool,"integrity":{"a":bool,"b":bool},"integrity_problems":{"a":[…],"b":[…]},
    #  "safety_violations":[str],"differences":[{"case","path","kind","registered_change"}],
    #  "a_cases":{case: verdict},"b_cases":{case: verdict},"product_failures":[…],
    #  N1b-1a 追加："mode","rules_sha256","l15_case_scope_sha256","verdict_only_cases":[…],"not_applicable":{"a":{case: list},"b":{case: list}},
    #  N1b-1b 追加："waivers_applied":{case:[{"change","scope","matched"}]},"field_scope_notes":[str]}
```

規則：
- **完整性**（每側獨立）：每個 `required_case_ids` 恰出現（至少一個 run_index，取全部 repeat）。bridge run 要求 `comparison.json.verdict != "INSUFFICIENT_EVIDENCE"`、`bridge-manifest.json.closed_cleanly is True`、`manifest.json` 存在；其他 runner 按本 Task 的 envelope 契約逐案核對完成狀態、artifact 身分、結果／安全判定、可比較觀測與原始來源檔，不偽造 bridge 檔或省略必要觀測。任一不符 → 該側 `integrity=false` 並列入 `integrity_problems`。
- **來源承接**：其他 runner 的 loader 以讀取視圖把其原始 verdict／安全結果／CLI 觀測對應到下列比較規則，保留來源路徑與 hash，不改寫原報告，也不因檔名不同而漏掉產品／安全 FAIL；資料欄位映射不增加可忽略差異或縮減 required。
- **實例根（N1a）**：`contract-blackbox` 與 `windows-native` 的每個 run 必須有 `source/instance-roots.json`（`stage3-instance-roots.v1`，列入 `source_files` 並核對 SHA；缺少 → `missing source file: source/instance-roots.json`；`rust-l1` 不受約束）。`label` 須符合 `^[a-z][a-z0-9_-]{0,31}$`，同一 run 內 label 與 path 皆不得重複；path 須為絕對、已正規化、不含 `..`、不以分隔符結尾，且不是 `/`、`/tmp`、`/var/tmp`、`/dev/shm`、`/home`、`/root`、`/run`、`/var`、只有 1 個路徑段的根，也不是該側報告目錄的祖先或等於它；違反 → `instance root invalid: <label>`。同一案兩側 label 集合不同 → 兩側都記 `instance root labels differ: <case>`。以上皆為完整性問題（判 INFRA，不判產品 FAIL）。實例根證據不可信（任一側 roots 文件缺少、雜湊不符或 schema 不合法，或有不合法項目、單側才有的 label、重複的 label／path）時，依編排者裁決 N1a-12 只用 roots 文件列出的字面值判斷，不猜路徑形狀：兩側都已知、各恰好有一個合法且 path 不重複的 label 屬於可信集合 T，T 內的根照常替換成 `<ROOT:label>`，其餘絕對路徑字面值（含被拒收的寬根、單側才有的 label）為不可信；`argv`、`value` 的差異以遮罩比較判斷是否與根有關（不可信字面值先去掉結尾的 `/` 與 `\`；已知側命中不可信字面值即截斷並捨棄尾段；未知側截在第一個絕對路徑的起點，也就是符合左邊界的磁碟機字母 `X:\`／`X:/`，否則是第一個 `/` 或 `\`；兩側都截斷時截斷前的部分要相同，只有一側截斷時，另一側在同一前綴之後要緊接 `<ROOT`、`/`、`\` 或符合左邊界的 `X:\`／`X:/`），與根有關者標為未核實；G2 判斷 argv 是否相等時，與根有關的 argv 差異視為相等；其餘差異（例如同一呼叫的 `state`、與根無關的 `device_by_id`、結構差異、其他 kind）維持原判；同一呼叫只要有一處獨立差異就回報一筆 verified 差異，全部與根有關才回報一筆未核實差異。沒有登記到的暫存路徑照原樣比較，比較器不猜測補上。
- **正規化規則套用（N1b-1a，R-M1～R-M7）**：順序固定為 R-M8 (a) 完整性 → 實例根替換、`mappings`、`volatile_keys`、`identity_values`、具名轉換 → 比較。`mappings` 的 `apply_to` 為封閉集合（`non_null_string`／`non_null_int`／`non_null_number`／`int_list_elements`／`loopback_endpoint`），型別不符的值原樣比較（null 對值仍是差異）；`consistent` 映射的占位符以 `:n>` 結尾，同側依首次出現的值編號，保留值之間的關聯；`argv_value_options` 列出的選項值（如 `--cmd-id`）與回應共用同一組編號。`identity_values` 只在值等於該側已核實 release manifest 的宣告值時換成 `<FIELD>`。`value_transforms` 只能選用內建的 4 個具名轉換（`embedded_decimal`、`log_filename_timestamp`、`wal_ready_nonce`、`human_source_client`），各自綁定欄位，可另加命令前綴。WAL 記錄的 13 個欄位只准既有的 `wall_ts`、`mono_ts_ns`、`cmd_id` 三條映射，`wal_ready_nonce` 只綁 `payload_b64`、`human_source_client` 只綁 `source`（F-14）；規則檔有未知鍵或違反上述限制 → `HarnessError`。
- **WAL 記錄完整性（N1b-1a，R-M8 (a)）**：`log tail-raw` 回應的每一筆 `records` 都在 nonce 轉換之前驗證 `payload_b64`（嚴格 base64）、`len`、`crc32`；不符 → 該側完整性問題 `wal record integrity: <case> call[i].records[j] <base64|len|crc32>`（INFRA），該筆記錄原樣保留、不套轉換，它的差異不得核實。`mono_ts_ns` 在套用映射之前須為非負整數且不是 bool，逐側、逐個已執行 run 判定，不依賴 A/B 配對（A 側 NA、配對失敗的 run 也檢查）（U-27，編排者 2026-12-12 裁定第 2 項）：B 側違反記產品 FAIL `wal record format: <case> call[i].records[j] mono_ts_ns`（來源未核實時為未核實 FAIL），A 側違反記 A 側完整性問題（INFRA）。
- **只比通過與否（N1b-1a，V-1～V-6）**：`l15_case_scope.verdict_only` 與 `required_case_ids` 的交集只比 `verdict`；該案的 `source/cli-observations.ndjson` 必須存在、0 位元組且 SHA 已核實。清單案有任何 CLI 觀測 → `verdict-only case has cli observations: <side> <case>`（完整性）；B 側 FAIL 照常是產品 FAIL，A 側 FAIL 照既有基線規則；清單外的零觀測案照舊記 `missing required observation`。
- **逾時與錯誤列（N1b-1a，T-1～T-4）**：原始觀測列 `{"argv","call_index","rc":null,"stdout":null,"timeout":true}` 是逾時列，兩側同一呼叫皆逾時視為相同，逾時對有 rc → `kind:"rc"` 差異；逾時列形狀不合 → `missing required observation: source cli_observations[i].timeout`；帶 `error` 的列 → `cli observation error: <型別名>`（完整性，判 INFRA）。
- **NOT_APPLICABLE（N1b-1a 比較器端，NA-1～NA-9、NA-13）**：`l15_case_scope.not_applicable` 的 `a_side` 只適用 A 側，`both_sides` 適用兩側（皆與 `required_case_ids` 取交集）。清單案在該側以 `<case>/contract-blackbox/1/runner-observation.json`（`stage3-runner-observation.v1`、`verdict:"NOT_APPLICABLE"`、`not_applicable.{list,l15_case_scope_sha256}`，SHA 綁本次規則檔的清單內容，run 目錄只含此檔）表示未執行；NA 案不配對、不產生差異，記入輸出的 `not_applicable`。非清單案出現 NA 紀錄 → `unlisted not-applicable: <side> <case>`；清單案有執行結果 → `listed not-applicable case executed: <side> <case>`；紀錄不合法或清單 SHA 不符 → `not-applicable record invalid: <case>`；清單案沒有 run → 既有的 `missing required case`。以上皆為完整性問題。`mode="bb"` 只供 B 對 B 量測：`a_side` 不適用（兩側都必須執行），`both_sides` 與 `verdict_only` 照常；`registered` 非空，或 `case_changes` 是帶欄位範圍的 `CaseChanges`（N1b-1b）→ `HarnessError`；`combine` 收到 `mode` 不為 `"ab"` 的 diff 一律 INFRA_ERROR。T6 不傳 `mode`，正式驗收恆為 `"ab"`。
- **欄位層級登記（N1b-1b，F-1～F-10、F-13）**：absolute_only BC 的選填 `ab_fields`（`cases`、`commands`、`match`、`path`、`reason`；`match` 只有 `any`、`present_only_in_a`、`present_only_in_b` 三種語意）由 `ab_verdict.case_changes` 解析到回傳值 `CaseChanges` 的 `field_scopes`；`diff_l15` 只在 `isinstance(case_changes, CaseChanges)` 時讀取，plain Mapping 視為沒有欄位範圍（fail closed）。處理順序（F-3）：R-M8 (a) 完整性 → 正規化與 G2 → 欄位範圍遮罩 → 比較；被遮罩的節點從兩側移除，同一回應的其他葉節點照常比較（不是「比較後才略過第一個差異」）。路徑以回應根起算、以 `.` 分段，物件鍵限 `[A-Za-z0-9_]+`，`*` 只比對清單索引。`present_only_in_b` 只在 A 缺該節點或為 null、B 有且非 null 時遮罩（`present_only_in_a` 對稱）；範圍只在 `cases` 含該案、且（有 `commands` 時）兩側邏輯 argv 都以其中一個前綴開頭時生效；只有 `kind == "value"` 的差異能被吸收（verdict、call_count、argv、rc 含逾時不能，F-2）；多個 BC 的範圍可同時命中同一路徑（F-7）。WAL 記錄不得被吸收（F-13）：catalog 拒收路徑首段為 `records`，執行期遇到子樹含同時帶 `payload_b64` 與 `crc32` 的物件、或路徑穿過這類物件時該遮罩不生效並記 `field scope cannot waive WAL records: <BC>[<i>]`。輸出 `waivers_applied` 逐案列出命中的範圍與節點數；從未命中的範圍記 `unused field scope: <BC>[<i>]`（`field_scope_notes`，只作診斷，不影響判定）。`bb` 模式不得帶欄位範圍。N1b-1b 合併到 N1b-3 之間，原本靠整案吸收過關的案會判 FAIL（F-6 空窗，彩排紀錄註明）。
- **安全**：任一側任一 run 的 `comparison.json.invariants[*].result == "FAIL"` → `safety_violations` 加 `"<A|B>:<case>:<invariant_id>"`（Python 與 Rust 同時違反仍是違反，§11.3）。
- **差異**：同一 case 兩側 `comparison.json.verdict` 不同 → `{"kind":"verdict","path":"comparison.verdict"}`；`cli.ndjson` 中第 i 次 CLI 呼叫的 `rc` 不同 → `kind:"rc"`、stdout 解析成 JSON 後經 `normalize_response` 仍不同 → `kind:"value"`、`path` 為第一個不同的 JSON 點路徑（`call[<i>].<dotted>`）；`registered_change` 只在案屬 `diff` BC 的 `case_ids` 時為該 change（`case_changes.get(case)`；F-6），屬 absolute_only BC 的 `case_ids` 時一律為 None（不再整案吸收）；欄位範圍遮罩見下一條。比較只用 `contracts/ab_normalization.yaml` 的規則，不得另寫寬鬆比對（arch §9.3）。
- `ok = integrity.a and integrity.b and not safety_violations and not differences`。

**Steps:**

- [ ] **Step 1：寫失敗測試**（luna）`tests/test_stage3_ab_diff.py`（`pytestmark = [core_portable, memory_only]`），由本 Task 一起交付的 `fakes_ab_diff` 產生兩側報告樹，不等待 T5B：

| 測試名 | 斷言 |
|---|---|
| `test_identical_reports_ok` | 兩側相同 → `ok is True`、`differences == []` |
| `test_missing_required_case_breaks_integrity` | B 缺一個必要 case → `integrity.b is False`、problem 含 case id |
| `test_insufficient_comparison_breaks_integrity` | A 某 run `comparison.json.verdict == "INSUFFICIENT_EVIDENCE"` → `integrity.a is False` |
| `test_invariant_fail_both_sides_reported` | 兩側同一 case `zero_tx_on_reject` FAIL → `safety_violations` 含 `A:<case>:zero_tx_on_reject` 與 `B:…` |
| `test_exception_message_ignored_g1` | 兩側 stdout 只差 `EXCEPTION` 的 `message` → 無差異 |
| `test_set_path_order_ignored_g2` | `g2_set_paths` 的清單順序不同 → 無差異；非 G2 清單順序不同 → `kind:"value"` |
| `test_volatile_and_root_normalized` | 只差 `pid` 與 instance root 路徑 → 無差異 |
| `test_difference_attributed_to_case_change` | case 屬 `diff` BC 的 `case_ids` → `registered_change` 為該 BC；屬 absolute_only BC（如 `SC-15`）的 `case_ids` → `registered_change is None`（N1b-1b F-6，欄位範圍見上） |
| `test_mixed_runner_reports_preserve_sources` | bridge／blackbox／native／rust-l1 各來源的相同觀測皆可比較，required 集合完整，差異／FAIL 都保留可核對原始 source_ref；測試不得 import T5B |
| `test_missing_runner_observation_breaks_integrity` | 參數化刪除各來源的原始檔／必要觀測 → 該側 integrity=false，不能以空觀測當相同或略過案例 |

- [ ] **Step 2：Run** `python3 -m pytest -q tests/test_stage3_ab_diff.py` → Expected: FAIL（`ImportError`）。
- [ ] **Step 3：實作**（haiku）依規則；`contracts/ab_normalization.yaml` 的 `g2_set_paths` 逐項標註來源 SC／RPC 編號；依 P0 T14 在測試檔頭寫 `pytestmark`。
- [ ] **Step 4：Run** 同上 → Expected: PASS；在 T5B 尚不存在時即須全部通過，不以缺後續模組為 SKIP。T5B 日後補實際 adapter→本比較器的串接測試。
- [ ] **Step 5：commit** `feat(stage3): 新增 L1.5 A/B 差分工具與正規化規則`（含 tests/fakes_ab_diff.py）。

---

## Task 7：A/B 判定（`tools/stage3/ab_verdict.py`）

**測試責任：** gb10 的 Claude session（先提交紅燈測試）
**實作責任：** gb10 的 Claude session；terra 獨立審查一至兩輪，重型／原生執行交編排者或 a250113
**Changelog fragment:** `changelog.d/rust-p9-07-ab-verdict.md`
**BLOCKED-OWNER:** 無（純 L1；真實 L2／L3 報告的判定屬 BO-P9-02／03／18）。

**OD-113 移植驗收（M1／M2）**：L3 分開一般逐案比較與歷史長跑 gate；非長跑 P0P1 remote／native 使用與 compare_l2_reports 相同的 required 完整性／sentinel／BC 規則，diff.kind="cases"。長跑 compare_l3 才產生 kind="longrun" 並使用下表 engine／baseline／gate 分支；不得對 1.0.0 尋找不存在的 release-gate.json。補非長跑全案 PASS、缺 remote／native／required SKIP、兩側安全 FAIL、未登錄差異的反例；既有長跑判定測試保留歷史範圍。

**Files:**
- Create: `tools/stage3/ab_verdict.py`
- Marker（P0 T14 檔內 `pytestmark`，非 YAML 登錄）：（`test_stage3_ab_verdict.py: {class: core_portable, resources: [memory_only]}`）
- Test: `tests/test_stage3_ab_verdict.py`

**Interfaces — Consumes:** P0 `contracts/behavior_changes.yaml`（`scope`、`case_ids`）；Task 7B 差分；P2 `release-gate.json`（`release-gate.v1`，只讀 JSON，不 import gate、不重算門檻）；TestPilot `report.json`（`{"meta":…,"results":[{"id","verdict","reason","category","reason_code","duration_s","evidence"}]}`，inventory 08 §3.7、§4.4）；P2 `cases.yaml`（`expected`、`sentinel`）。
**Interfaces — Produces:**

```python
L2_VERDICTS: frozenset[str] = frozenset({"PASS", "FAIL", "SKIP", "XFAIL", "XPASS", "ERROR"})
def load_registered_changes(path: Path) -> dict[str, str]
    # change_id -> "diff"（scope both）| "absolute_only"（scope rust_only）
def case_changes(path: Path) -> CaseChanges             # case_id -> change_id（依 case_ids 反查）的 dict 子類，另帶 .field_scopes（BC ab_fields；N1b-1b）
def combine(layer: str, *, a_status: str, b_status: str, diff: dict | None, registered: Mapping[str, str]) -> tuple[str, str | None, list[str]]
def compare_l2_reports(a_report: dict, b_report: dict, *, required_case_ids: set[str], cases: Mapping[str, dict],
                       registered_case_changes: Mapping[str, str], now: str) -> dict
    # {"verdict": "PASS"|"FAIL"|"INCOMPLETE", "missing":{"a":[id],"b":[id]}, "duplicates":{"a":[…],"b":[…]},
    #  "unknown_verdicts":{"a":[…],"b":[…]}, "required_skips":{"a":[…],"b":[…]}, "b_failures":[id], "xfail_accepted":[id],
    #  "expired_sentinels":[id], "needs_review":[{"case","a","b"}], "safety_violations":[], "product_failures":[…], "integrity":{"a":bool,"b":bool}}
def compare_l3(a_gate_path: Path, b_gate_path: Path) -> dict
    # {"a_mode","b_mode","a_engine_verdict","a_baseline_result","b_engine_verdict","b_release_gate_result",
    #  "b_baseline_compatible","acceptance_revision","safety_violations":[…],"product_failures":[…],"integrity":{"a":bool,"b":bool}}
```

**FAIL 優先規則（T7B／T7／T6／T14B 共用）**：先掃描全部可解析、身分已驗證的觀測，分別收集產品／安全失敗與完整性診斷，不因任一案例缺失或 runner INFRA 提前返回。`product_failures` 記錄 `{side,case,source_ref,reason}`；來源為 B 側未被既有有效 sentinel 接受的 FAIL、已成立的絕對契約失敗／未核准差異，或歷史長跑 B 引擎／gate 的明確產品 FAIL。`source_ref` 相對該側 report_dir；T6 在 ab-report 以相對報告根的路徑記錄各側 report_dir，T14B 在非公開來源根核對原始來源；正式公開引用須符合 §0.4，不能只留摘要或 hash 就宣稱原始斷言已重驗，無可核驗替代則依 BO-P9-19 阻擋。A 側一般產品紅燈仍依基線／逐案差異規則處理，不冒充 B 產品失敗；安全訊號兩側均保留。`INSUFFICIENT_EVIDENCE`／`BLOCKED`／未知 verdict 本身不是產品 FAIL，run rc 也不能單獨證明產品 FAIL。下表 L1.5 的 `a_status`／`b_status == "FAIL"` 須有對應 `a_cases`／`b_cases` 的可追溯逐案 FAIL 支持；只有退出碼或外層狀態而無來源是 INFRA_ERROR。既有 sentinel、BC 及身分驗證不放寬；FAIL 與缺案可以同時存在，報告必須保存二者。

`combine` 判定表（由上而下第一個符合者勝出；`diff` 對 L1.5 為 Task 7B 輸出；L2／非長跑 L3 為逐案完整性比較，L3 長跑才用 `compare_l3`；下表所有 engine／baseline／gate 的 L3 分支只適用 `diff.kind=="longrun"`）：

| 條件 | verdict | reason_code |
|---|---|---|
| `layer=="l1.5"` 且 `diff.mode` 存在且不為 `"ab"`（N1b-1a，NA-13 防呆） | INFRA_ERROR | `HARNESS_COMPARATOR_ERROR`（notes `"bb-mode diff is measurement only"`；B 對 B 量測不得當成驗收判定） |
| `diff.safety_violations` 非空 | FAIL | None（notes 列出違規） |
| `diff.product_failures` 非空（含逐案比較已成立的 `b_failures`／失效 sentinel／未核准差異） | FAIL | None（notes 同時列出失敗來源與全部完整性／INFRA 診斷） |
| `a_status == "INFRA_ERROR"` 或 `b_status == "INFRA_ERROR"` | INFRA_ERROR | `HARNESS_SUITE_INFRA_ERROR` |
| `diff.integrity.a` 或 `.b` 為 False | INFRA_ERROR | `HARNESS_COMPARATOR_ERROR`（證據不足不得轉 PASS） |
| `layer=="l1.5"` 且某側 status 為 FAIL，但該側沒有可核對的逐案 FAIL 支持（且上列無已成立產品／安全 FAIL） | INFRA_ERROR | `HARNESS_SUITE_INFRA_ERROR`（notes 記 suite／原始報告不一致；不能從 rc 製造 FAIL） |
| `layer=="l2"` 或 `layer=="l3" and diff.kind=="cases"` | `diff.verdict`（`INCOMPLETE` 映射為 INFRA_ERROR）；L2 的 A／B 狀態只依 `compare_l2_reports` 逐案判定，不用 run 層級 rc | INCOMPLETE 時 `HARNESS_SUITE_INFRA_ERROR` |
| `layer=="l1.5"` 且 `a_status == "FAIL"` 且 `b_status == "FAIL"` | FAIL | None |
| `layer=="l1.5"` 且 `a_status == "FAIL"` 且 `b_status == "PASS"` | BASELINE_INVALID | `HARNESS_BASELINE_INVALID` |
| `layer=="l1.5"` 且 `b_status == "FAIL"` | FAIL | None |
| `layer=="l1.5"` 且某差異被 absolute_only BC 的欄位範圍（`ab_fields`）命中（N1b-1b：T7B 已把命中的欄位從兩側遮罩，不產生差異列；`registered_change` 為 `absolute_only` 的差異列只可能來自手工建構的 diff，同樣略過） | 該差異略過（不參與差分）；但 `diff.b_cases[case] != "PASS"` → FAIL（notes `"rust_only case failed absolute: <case>"`）。欄位範圍未命中的差異不在此列，落入下一列的未登記差異 | None |
| `layer=="l1.5"` 且有任一 difference 的 `registered_change` 為 None、不在 `registered`、或為 `diff`（`both`：已先在 Python 實作，A/B 不應有差） | FAIL | None（notes：`"unregistered difference: <case> <path>"` 或 `"both-scope change differs: <change> <case>"`） |
| `layer=="l3"` 且 `a_engine_verdict != "PASS"` 或 `a_baseline_result != "PASS"` | BASELINE_INVALID | `HARNESS_BASELINE_INVALID` |
| `layer=="l3"` 且 `b_engine_verdict == "FAIL"` | FAIL | None（亦須在前述 product_failures 收集；引擎原始 FAIL 不被 suite／gate PASS 覆蓋） |
| `layer=="l3"` 且 `b_engine_verdict` 非 `PASS`／`FAIL` | INFRA_ERROR | `HARNESS_SUITE_INFRA_ERROR`（未知或不足不冒充產品 FAIL） |
| `layer=="l3"` 且 `b_status == "FAIL"` 而 `b_engine_verdict == "PASS"` | INFRA_ERROR | `HARNESS_SUITE_INFRA_ERROR`（notes `"suite/engine inconsistent"`） |
| `layer=="l3"` 且 `b_release_gate_result == "BLOCKED"` | INFRA_ERROR | `HARNESS_OD09_NOT_FROZEN` |
| `layer=="l3"` 且 `b_release_gate_result == "INSUFFICIENT_EVIDENCE"` 或 `b_baseline_compatible is not True` | INFRA_ERROR | `HARNESS_SUITE_INFRA_ERROR` |
| `layer=="l3"` 且 `b_release_gate_result == "FAIL"` | FAIL | None（已確認的產品 FAIL 同樣先收集至 product_failures） |
| `layer=="l3"` 且 `b_release_gate_result != "PASS"` | INFRA_ERROR | `HARNESS_SUITE_INFRA_ERROR` |
| 其他 | PASS | None |

`compare_l2_reports` 規則（完整性與失敗均掃描完畢，最後依 FAIL 優先規則合併）：
1. 每側：`results` 為空、`id` 重複、`verdict` 不在 `L2_VERDICTS`、`required_case_ids` 中有缺項、必要案例為 `SKIP` 或 `ERROR` → 列入對應欄位且該側 `integrity=false`，不提前返回（§11.4：必要能力缺失、案例未完整執行不得 PASS）。
2. B 的 `FAIL`：若 `cases[id].expected == "XFAIL"`、`sentinel` 非 null、`sentinel.expires > now`、且該結果 `reason` 含 `sentinel.signature` → 列入 `xfail_accepted`；`expires <= now` → 列入 `expired_sentinels`；其他 → `b_failures`。
3. A `FAIL`、B `PASS`：若案例 id 在 `registered_case_changes` → 不列；否則列入 `needs_review`。`expected == "XFAIL"` 的案例兩側結果不同 → 一律列入 `needs_review`（§15.10：哨兵轉綠須由外部結果證實並登記）。
4. 安全違反、`b_failures`、`expired_sentinels` 或 `needs_review` 非空 → FAIL，並記錄相應失敗來源；否則任一側 `integrity=false` → INCOMPLETE；其餘 PASS。例如 B 一案 FAIL＋另一必要案 SKIP／缺失，必為 FAIL 且仍 `integrity.b=false`。`combine` 不得再以完整性把此 FAIL 覆蓋。

`compare_l3`：讀兩個 `release-gate.json`；先獨立保全已驗證 B 側的產品／安全 FAIL（不受 A 側缺報告或 INFRA 影響）。`a.mode != "baseline"`、`b.mode != "candidate"`、兩者 `acceptance.revision` 或 `platform` 不同 → `HarnessError("HARNESS_COMPARATOR_ERROR")`（T6 已保全的 FAIL 仍優先，無已成立 FAIL 的對照組才為 INFRA）；`a_engine_verdict = a["engine_result"]["verdict"]`（`engine_result` 是 dict）；`safety_violations` 為兩側 `checks` 中 `group=="safety"` 且 `result=="FAIL"` 的 id（加側別前綴）；`integrity.<side>` 為該側 `group=="evidence"` 的 check 皆非 `INSUFFICIENT_EVIDENCE`；`b_baseline_compatible` 取 B 的 `baseline_compatible` check 是否 PASS。

**Steps:**

- [ ] **Step 1：寫失敗測試**（luna）`tests/test_stage3_ab_verdict.py`（`pytestmark = [core_portable, memory_only]`）：`combine` 以上表逐列參數化（`test_combine[row]`，每列建最小輸入、斷言 `(verdict, reason_code)`；產品 FAIL 列須帶符合 T7 規則的逐案證據與來源，不能只設 status／rc），再加：

```python
def test_python_and_rust_both_violate_safety_is_fail():
    diff = {"ok": False, "integrity": {"a": True, "b": True}, "safety_violations": ["A:c1:zero_tx_on_reject", "B:c1:zero_tx_on_reject"],
            "differences": [], "a_cases": {}, "b_cases": {}}
    v, code, notes = ab_verdict.combine("l1.5", a_status="FAIL", b_status="FAIL", diff=diff, registered={})
    assert (v, code) == ("FAIL", None) and "zero_tx_on_reject" in " ".join(notes)


def test_rust_only_difference_skipped_but_absolute_must_pass():
    diff = {"ok": False, "integrity": {"a": True, "b": True}, "safety_violations": [],
            "differences": [{"case": "sc15-x", "path": "call[0].state", "kind": "value", "registered_change": "SC-15"}],
            "a_cases": {"sc15-x": "PASS"}, "b_cases": {"sc15-x": "PASS"}}
    assert ab_verdict.combine("l1.5", a_status="PASS", b_status="PASS", diff=diff, registered={"SC-15": "absolute_only"})[0] == "PASS"
    diff["b_cases"]["sc15-x"] = "FAIL"
    assert ab_verdict.combine("l1.5", a_status="PASS", b_status="PASS", diff=diff, registered={"SC-15": "absolute_only"})[0] == "FAIL"


def test_both_scope_difference_is_fail():
    diff = {"ok": False, "integrity": {"a": True, "b": True}, "safety_violations": [],
            "differences": [{"case": "bc01-x", "path": "call[0].ok", "kind": "value", "registered_change": "BC-01"}],
            "a_cases": {"bc01-x": "PASS"}, "b_cases": {"bc01-x": "PASS"}}
    v, _, notes = ab_verdict.combine("l1.5", a_status="PASS", b_status="PASS", diff=diff, registered={"BC-01": "diff"})
    assert v == "FAIL" and notes == ["both-scope change differs: BC-01 bc01-x"]
```

| 測試名 | 斷言 |
|---|---|
| `test_l2_empty_report_incomplete` | B `results == []` → `verdict == "INCOMPLETE"` |
| `test_l2_missing_required_case_incomplete` | B 缺一個必要 id → `INCOMPLETE`、`missing.b == [id]` |
| `test_l2_duplicate_or_unknown_verdict_incomplete` | B 同 id 兩筆、或 verdict `"WEIRD"` → `INCOMPLETE` |
| `test_l2_required_skip_incomplete` | B `p0-doctor` SKIP 且列為 required → `INCOMPLETE` |
| `test_l15_status_fail_without_case_evidence_is_infra` | 原始報告完整 PASS、外層 B status=FAIL，且無產品／安全失敗來源 → INFRA_ERROR；對照加入已驗證 B 逐案 FAIL 與 source_ref，即使另一案缺失或 suite 為 INFRA_ERROR 仍 FAIL |
| `test_confirmed_fail_wins_over_incomplete_and_infra` | 參數化 L1.5／L2／非長跑 L3／歷史長跑：B 可歸屬的產品 FAIL＋另一必要案 SKIP／缺失，或＋另一側 INFRA；比較器與 combine 均 FAIL，完整性問題及失敗來源俱在。只有缺案／INFRA 的對照組維持不足，不製造 FAIL；T14B 再驗實際 ingest 及後續 PASS 不可洗除 |
| `test_l2_baseline_red_case_not_run_level_fail` | A 有一個非必要案例 FAIL、其餘全同 → 不因 A run 層級失敗而 `BASELINE_INVALID`；該案例 B PASS → `needs_review` → FAIL；登記於 `registered_case_changes` → PASS |
| `test_l2_xfail_requires_sentinel_and_signature` | `cases` 該案 `expected: XFAIL`、`sentinel{issue:"#159",signature:"tail mismatch",expires:"2027-01-01T00:00:00+00:00"}`、B FAIL 且 reason 含 signature → `xfail_accepted`；`expires` 早於 `now` → `expired_sentinels`、FAIL；`expected: PASS` 的 f4 FAIL → `b_failures` |
| `test_l3_reads_gate_json_only` | 兩個 release-gate.json 替身 → 回傳欄位正確；`engine_result` 為 dict 時取 `["verdict"]` |
| `test_l3_b_engine_fail_with_gate_pass` | B `engine_result.verdict == "FAIL"`、`release_gate_result == "PASS"`、suite PASS → combine `FAIL` |
| `test_l3_baseline_engine_fail` | A `engine_result.verdict == "FAIL"` → `BASELINE_INVALID` |
| `test_l3_revision_mismatch_error` | 兩側 `acceptance.revision` 不同 → `HarnessError.code == "HARNESS_COMPARATOR_ERROR"` |
| `test_load_registered_changes_maps_scope` | 替身 repo 的 behavior_changes.yaml → `{"BC-01":"diff","SC-15":"absolute_only",...}` |

- [ ] **Step 2：Run** `python3 -m pytest -q tests/test_stage3_ab_verdict.py` → Expected: FAIL（`ImportError`）。
- [ ] **Step 3：實作**（haiku）依判定表；不 import `realhw`，只讀其 JSON 輸出（門檻唯一來源仍是 P2 gate）；依 P0 T14 在測試檔頭寫 `pytestmark`。
- [ ] **Step 4：Run** 同上 → Expected: PASS。
- [ ] **Step 5：commit** `feat(stage3): 新增 A/B 絕對契約與差分判定`。

---

## Task 8：Canary WAL 收割與提交計數（`tools/stage3/canary_harvest.py`）

**測試責任：** gb10 的 Claude session（先提交紅燈測試）
**實作責任：** gb10 的 Claude session；terra 獨立審查一至兩輪，重型／原生執行交編排者或 a250113
**Changelog fragment:** `changelog.d/rust-p9-08-canary-harvest.md`
**BLOCKED-OWNER:** BO-P9-07、BO-P9-08（真實使用 WAL 的收割）。

計數口徑（BO-P9-06 由擁有者凍結；以下為工具實作的唯一口徑，policy `submit_counting.source == "wal_tx_cmd_id"`）：一次「`cmd submit`」＝WAL 中 `dir=="TX"`、`cmd_id` 符合 `policy.cmd_id_regex`（`^[0-9a-f]{32}$`，arbiter 的 `uuid4().hex`，`sw_core/arbiter.py:166`）、`source` 不以 `exclude_source_prefixes` 開頭的**相異 `cmd_id`**。`file push/pull` 的 TX 以 `cmd_id="ft-<8hex>-<idx|mv|b64|md5|cleanup|probe>"`、`source=agent` 寫入（`sw_core/file_transfer.py:114,191,208,248,308,558,588`），不符合 regex，一律不計（1 MB 傳輸會產生數千筆分塊 TX）。被拒絕而未送出 bytes 的提交不計（保守、不灌水）。是否最終計入配額另需 Task 9 的結果紀錄為終態（`require_terminal_result`）。WAL 收割帳本只取欄位、不複製 `payload_b64`；帳本及 CRC／長度等欄位仍須依 §0.4 檢查識別資訊，不自動視為可公開。原始 WAL 的完整封存由 T9 在非公開位置另做。

**OD-113 排程地位（M3 選配）**：本工具與其真實資料／配額不在 1.0.0 必要路徑；預設 M6 後續作。工具自身 gate 與保守計數不降標，Canary 不足／未結案觀察只改自身參考狀態；擁有者另裁具決定性時依 T1／T14 納入必要出口。若產生正式 artifact FAIL，仍依 A5 處理。移植須逐一對照現行 Rust 的 cmd_id、TX source、history、session 欄位、boot_quiet／reconfirm 與 bridge_generation；下列 Python 行號只供基線追溯，不能作退役後產品唯一依據。

**Files:**
- Create: `tools/stage3/canary_harvest.py`
- Marker（P0 T14 檔內 `pytestmark`，非 YAML 登錄）：（`test_stage3_canary_harvest.py: {class: core_portable, resources: [memory_only]}`、`test_stage3_canary_harvest_posix.py: {class: posix_only, resources: [memory_only]}`、`test_stage3_canary_harvest_windows.py: {class: windows_native, resources: [memory_only]}`）
- Test: `tests/test_stage3_canary_harvest.py`、`tests/test_stage3_canary_harvest_posix.py`（RSS 量測）、`tests/test_stage3_canary_harvest_windows.py`（讀取中 rename）

**Interfaces — Consumes:** WAL 格式（inventory 04 §1.3、§1.6～§1.9）；rotate／reset 歸檔名 `raw.wal.ndjson.<YYYYmmdd-HHMMSS>`，DF-03 碰撞時加 `.1`、`.2`；BC-01 META 事件 `WAL_RECREATED_AFTER_EXTERNAL_UNLINK`（規格 §8.2）；`CanaryPolicy`（Task 1）。
**Interfaces — Produces:**

```python
WAL_CURRENT = "raw.wal.ndjson"
HEAD_BYTES = 4096
@dataclass
class FileCursor:
    identity: str          # f"{st_dev}:{st_ino}"（Python 3.10+ 在 Windows 提供 volume serial／file index）
    head_sha256: str       # 檔案前 min(size, HEAD_BYTES) bytes 的 sha256；身分＝(identity, head_sha256)
    head_len: int
    path_last_seen: str
    offset: int
    size_last_seen: int
@dataclass
class Cursor:
    files: dict[str, FileCursor]          # 鍵 f"{identity}|{head_sha256}"
    tx_window: dict[str, list]            # cmd_id -> [crc32, len, wall_ts]；只保留 resend_window_s 內
    human_window: dict[str, str]          # f"{com}|{crc32}|{len}" -> wall_ts；只保留 resend_window_s 內
    human_buckets: dict[str, int]         # f"{com}|{bucket}" -> 1；只保留最近 2 天
@dataclass(frozen=True)
class HarvestRules:
    exclude_source_prefixes: tuple[str, ...]
    cmd_id_regex: str
    allowed_tx_source_regex: str
    resend_window_s: int
    human_replay_min_len: int
    coexist_bucket_s: int
    @staticmethod
    def from_policy(policy: CanaryPolicy) -> "HarvestRules"
@dataclass(frozen=True)
class SubmitObservation:
    cmd_id: str
    com: str | None
    source: str
    wall_ts: str
    seq: int
    wal_file: str
@dataclass(frozen=True)
class WalSignal:
    kind: str      # "human_tx" | "recover_tx" | "flash_tx" | "wal_loss" | "wal_recreated" | "credentials_unresolved" | "transport_stall"
                   # | "unauthorized_tx" | "resend_suspect" | "human_replay_suspect"
    com: str | None
    wall_ts: str
    seq: int
    source: str
    detail: Mapping[str, Any]
@dataclass(frozen=True)
class HarvestResult:
    submits: tuple[SubmitObservation, ...]     # 本次呼叫內以 cmd_id 去重，保留最小 (wall_ts, seq)
    signals: tuple[WalSignal, ...]
    anomalies: tuple[str, ...]
    cursor: Cursor
def file_identity(path: Path) -> tuple[str, str, int]   # (identity, head_sha256, head_len)
def open_shared(path: Path) -> BinaryIO
    # POSIX：open(path, "rb")；Windows：ctypes CreateFileW(GENERIC_READ, FILE_SHARE_READ|FILE_SHARE_WRITE|FILE_SHARE_DELETE, OPEN_EXISTING)
    # ＋msvcrt.open_osfhandle＋os.fdopen("rb")；讓 daemon 在讀取期間仍可 rename／unlink（spec §8.2／§8.3「外部 reader 不得阻擋 rotate」）
def wal_files(wal_dir: Path) -> list[Path]          # WAL_CURRENT 與 WAL_CURRENT + ".*"；排除 *.tmp；依 (mtime, name) 排序
def harvest(wal_dir: Path, cursor: Cursor, *, rules: HarvestRules) -> HarvestResult
def load_cursor(path: Path) -> Cursor
def save_cursor(path: Path, cursor: Cursor) -> None   # jsonio.atomic_write_text
```

規則：
- 一律以 `open_shared` 開檔、讀完即關；以二進位模式自 `offset` 讀取，只處理以 `b"\n"` 結尾的完整行；最後不完整行不前進 offset。
- 每行 `decode("utf-8", errors="replace")` 後 `json.loads`；失敗 → anomaly `f"malformed_line:{identity}:{offset}"`，略過並前進。合法紀錄另驗 `len == len(b64decode(payload_b64))` 與 `crc32` → 不符 anomaly `f"crc_mismatch:{identity}:{seq}"`（不計 submit、不出訊號）；同一檔內 `seq` 非嚴格遞增 → anomaly `f"seq_regress:{identity}:{seq}"`。
- 檔案身分＝(`st_dev:st_ino`, 前 4 KiB 的 sha256)：同 inode 但 head hash 不符（外部 unlink 後重建而 inode 被重用）→ 視為新檔、從 0 讀，並記 anomaly `f"replaced:{identity}"`；同身分而 `size < offset`（被截斷）→ anomaly `f"truncated:{identity}"`，offset 歸 0 重讀（重讀造成的重複由 `cmd_id` 去重吸收）。`head_len < HEAD_BYTES` 的檔案在變長後以原 `head_len` 長度重算比對。
- 新身分（rotate 後的新現行檔、或外部刪除後重建）從 0 開始；舊身分的檔案改名為歸檔仍沿用原 offset，不重算。
- cursor 中已不存在的身分移除，並記 anomaly `f"vanished:{identity}"`（例如使用者刪歸檔）。
- signals（每筆紀錄至多一個訊號種類，依下列優先序）：
  - `wal_recreated`：META 且 `meta.event == "WAL_RECREATED_AFTER_EXTERNAL_UNLINK"`（即使同筆 `loss_flag:true`，也只出這一個訊號）；`wal_loss`：其他任一紀錄 `loss_flag` 為 true。
  - `unauthorized_tx`：TX 且 `source` 不符 `allowed_tx_source_regex`。
  - `credentials_unresolved`（META `meta.event == "credentials_unresolved"`）、`transport_stall`（META `meta.event == "transport_stall_suspected"`）。
  - `recover_tx`：TX 且 `source == "system:recover"`。
  - `flash_tx`：TX 且 `source == "flash"`；同一 com 每 60 s 至多一筆。
  - `human_tx`：TX 且 source 以 `human:` 開頭；每 (com, `floor(epoch / coexist_bucket_s)`) 至多一筆（raw mode 逐鍵寫一筆 TX，不得逐鍵入帳；跨呼叫以 `cursor.human_buckets` 去重）。另：`len ≥ human_replay_min_len` 的 human TX 若 (com, crc32, len) 已在 `cursor.human_window` 內出現 → `human_replay_suspect`（detail 帶前次 `wall_ts`），由 Task 11 與快照比對是否跨 RECOVERING／RELEASED。
  - `resend_suspect`：符合 `cmd_id_regex` 的非 human TX，若同 `cmd_id` 已在 `cursor.tx_window` 中且 (crc32, len) 相同 → 訊號（detail 帶前次 `wall_ts`）；由 Task 11 判定是否跨 `bridge_generation` 變更或 Recovery。
- `detail` 只放 `crc32`、`len`、前次時間等摘要，不放 payload。

**Steps:**

- [ ] **Step 1：寫失敗測試**（agy）`tests/test_stage3_canary_harvest.py`（`pytestmark = [core_portable, memory_only]`），關鍵測試：

```python
from __future__ import annotations

import os

import pytest

import stage3_fakes as fakes
from tools.stage3 import canary_harvest as h
from tools.stage3 import canary_policy

pytestmark = [pytest.mark.core_portable, pytest.mark.memory_only]
C1, C2, C3 = fakes.uuid_cmd_id(1), fakes.uuid_cmd_id(2), fakes.uuid_cmd_id(3)


@pytest.fixture
def rules(tmp_path):
    return h.HarvestRules.from_policy(canary_policy.load_policy(fakes.write_policy(tmp_path / "p.json")))


def _empty():
    return h.Cursor(files={}, tx_window={}, human_window={}, human_buckets={})


def test_rotation_does_not_double_count(tmp_path, rules):
    wal = tmp_path / "raw.wal.ndjson"
    fakes.write_wal(wal, [fakes.wal_record(1, cmd_id=C1), fakes.wal_record(2, cmd_id=C1, payload=b"y"), fakes.wal_record(3, cmd_id=C2)])
    r1 = h.harvest(tmp_path, _empty(), rules=rules)
    assert sorted(s.cmd_id for s in r1.submits) == [C1, C2]
    os.replace(wal, tmp_path / "raw.wal.ndjson.20261102-010000")
    fakes.write_wal(wal, [fakes.wal_record(4, cmd_id=C3)])
    r2 = h.harvest(tmp_path, r1.cursor, rules=rules)
    assert [s.cmd_id for s in r2.submits] == [C3]


def test_file_transfer_chunks_not_counted(tmp_path, rules):
    fakes.write_wal(tmp_path / "raw.wal.ndjson",
                    [fakes.wal_record(i, source="agent", cmd_id=f"ft-1a2b3c4d-{i}") for i in range(1, 200)]
                    + [fakes.wal_record(300, source="agent", cmd_id="ft-1a2b3c4d-md5")])
    assert h.harvest(tmp_path, _empty(), rules=rules).submits == ()


def test_non_uuid_cmd_id_ignored(tmp_path, rules):
    fakes.write_wal(tmp_path / "raw.wal.ndjson", [fakes.wal_record(1, cmd_id="abc"), fakes.wal_record(2, cmd_id=C1.upper())])
    assert h.harvest(tmp_path, _empty(), rules=rules).submits == ()


def test_partial_line_waits(tmp_path, rules):
    wal = tmp_path / "raw.wal.ndjson"
    fakes.write_wal(wal, [fakes.wal_record(1, cmd_id=C1)], trailing_newline=False)
    r1 = h.harvest(tmp_path, _empty(), rules=rules)
    assert r1.submits == ()
    with open(wal, "ab") as f:
        f.write(b"\n")
    r2 = h.harvest(tmp_path, r1.cursor, rules=rules)
    assert [s.cmd_id for s in r2.submits] == [C1]


def test_excluded_sources_and_meta_not_counted(tmp_path, rules):
    fakes.write_wal(tmp_path / "raw.wal.ndjson", [
        fakes.wal_record(1, source="human:cli-1", cmd_id=fakes.uuid_cmd_id(11)),
        fakes.wal_record(2, source="system:recover", cmd_id=fakes.uuid_cmd_id(12)),
        fakes.wal_record(3, source="flash", cmd_id=fakes.uuid_cmd_id(13)),
        fakes.wal_record(4, dir="META", source="system", cmd_id=fakes.uuid_cmd_id(14), meta={"event": "command_completion", "completion_regex": "x"}),
        fakes.wal_record(5, dir="RX", source="device"),
        fakes.wal_record(6, source="agent:x", cmd_id=""),
    ])
    r = h.harvest(tmp_path, _empty(), rules=rules)
    assert r.submits == ()
    assert {s.kind for s in r.signals} == {"human_tx", "recover_tx", "flash_tx"}
```

| 測試名 | 斷言 |
|---|---|
| `test_reset_archive_collision_suffix` | 歸檔 `raw.wal.ndjson.20261102-010000` 與 `.20261102-010000.1` 皆被 `wal_files` 列出、皆收割一次 |
| `test_truncated_file_rereads_with_anomaly` | 同身分截短 → anomalies 含 `truncated:`，重讀後 submits 仍以 cmd_id 去重 |
| `test_replaced_file_same_inode_detected` | monkeypatch `os.stat` 使新檔回同一 `st_ino`、但內容不同且 size ≥ 舊 offset → anomaly `replaced:`，新檔從 0 收割 |
| `test_malformed_line_skipped` | 中間一行 `{bad` → anomaly `malformed_line:`，其後紀錄仍收割 |
| `test_crc_mismatch_not_counted` | 一筆 crc32 被改 → anomaly `crc_mismatch:`、該筆不出 submit |
| `test_vanished_archive` | 刪除已收割的歸檔 → anomaly `vanished:`，cursor 移除該身分 |
| `test_recreated_meta_single_signal` | META `WAL_RECREATED_AFTER_EXTERNAL_UNLINK` 且 `loss_flag:true` → signals 只有一個 `wal_recreated`；另一筆一般 `loss_flag:true` → `wal_loss` |
| `test_human_tx_deduped_per_bucket` | 同 com 同 600 s 桶內 50 筆 human TX → 1 個 `human_tx`；跨兩次 harvest 呼叫同桶 → 仍 1 個 |
| `test_unauthorized_source_signal` | TX `source="weird"` → `unauthorized_tx` |
| `test_resend_suspect_same_cmd_same_payload` | 同 uuid cmd_id、同 payload 兩筆 TX（跨兩次 harvest）→ 1 個 `resend_suspect`；payload 不同 → 無 |
| `test_human_replay_suspect` | `human:` TX payload 長 10、相同 (com, crc32, len) 兩次 → `human_replay_suspect`；長 1 的按鍵重複 → 無 |
| `test_cursor_roundtrip` | `save_cursor` 後 `load_cursor` 相等；寫入為原子（無 `.tmp` 殘留） |
| `test_no_payload_in_observations` | `dataclasses.asdict` 結果不含 `payload_b64` 鍵 |
| `test_min_seq_kept_within_call` | 同 cmd_id 在 seq 7、3 → 觀測 `seq == 3` |
| `test_large_file_streams_posix`（`test_stage3_canary_harvest_posix.py`） | 產生 20,000 筆紀錄（約 6 MB）→ 收割結果 20,000 個 cmd_id，峰值 RSS 增量（`resource.getrusage` 前後差）< 64 MB |
| `test_rename_while_reading_windows`（`test_stage3_canary_harvest_windows.py`） | 以 `open_shared` 開啟現行 WAL 未關閉時，另一執行緒 `os.replace` 成歸檔成功；以內建 `open` 開啟時 `os.replace` 丟 `PermissionError`（證明 share flag 的必要）；`file_identity` 在 rename 前後相同 |

- [ ] **Step 2：Run** `python3 -m pytest -q tests/test_stage3_canary_harvest.py tests/test_stage3_canary_harvest_posix.py` → Expected: FAIL（`ImportError`）。
- [ ] **Step 3：實作**（luna）依規則；逐檔以 64 KiB 區塊讀取，自行切行（保留跨區塊殘段）。僅用 stdlib；Windows ctypes 宣告收在 `open_shared` 的 `os.name == "nt"` 分支內，模組在 POSIX 可 import。登錄三個測試檔。
- [ ] **Step 4：Run** 同上（Linux），並以 `py -3.12 -m pytest -q tests/test_stage3_canary_harvest.py tests/test_stage3_canary_harvest_windows.py` 在 Windows 本機目錄執行 → Expected: PASS。
- [ ] **Step 5：commit** `feat(stage3): 新增 Canary WAL 收割、cmd_id 去重計數與安全訊號`。

---

## Task 9：Canary collector 與 zipapp（`tools/stage3/canary_collect.py`）

**共同輪次接線（R3-01，選配）**：正式候選的 collector 在啟動前讀 `SW_STAGE3_RUN_CONTEXT`，將完整 context／SHA 封存，所有帳本來源紀錄新增 `candidate_round_id`／`archive_sha256`／`context_sha256`（非正式歷史資料可為 null；T1 的 record schema／範例同步定義）。同一 collector 執行中不能換 context；換輪另開收集目錄。zipapp 必打包 T1 candidate_context 模組；兩平台原生測試驗舊輪次的相同 artifact／tree 不能被重標為新輪次來源。

**事故原始來源封存（R6-01／R7-01；M3 T9／T12 交付）**：以下完整封存只在擁有者可控的非公開來源根進行，不寫入公開證據根。collector 除帳本外，保全每次快照的 CLI／daemon／manifest／實際部署 tree 量測來源、原始 WAL 事件（含 seq／CRC 及重送所需前後事件）、context 原檔及 hash；以來源清單連結 host／record_id／run_id／時段，報告前封存所引用的不可變副本與 SHA。policy_ref 不符、無 policy_ref 或不計配額的原始紀錄也保留，不得只封存採計資料或已產生 wal_signal 的列。產生端封存格式依 T14B 的 source_provenance 契約；T9 做非公開收集，T12 report 整理私有封存及另產公開 manifest／去識別摘要／hash；`--out` 的完整報告與原始附件限非公開輸出根，不自動複製到 repo，不能到 ingest 才補造來源。正式公開 ingest 仍受 BO-P9-19 的替代驗證阻擋。不變更 draft policy 禁止開始 collect 的規則；未凍結與可信 FAIL 並存的測試用已有且可獨立核實的來源，不冒充 draft collector 已合法執行。

**測試責任：** gb10 的 Claude session（先提交紅燈測試）
**實作責任：** gb10 的 Claude session；terra 獨立審查一至兩輪，重型／原生執行交編排者或 a250113
**Changelog fragment:** `changelog.d/rust-p9-09-canary-collect.md`
**BLOCKED-OWNER:** BO-P9-07（Linux 擁有者日常機器安裝並長期執行 collector）、BO-P9-08（Windows 測試團隊單人工作站：Python 3.10+ 與排程方式）。

**OD-113 排程地位（M3 選配）**：本工具與其真實資料／配額不在 1.0.0 必要路徑；預設 M6 後續作。工具自身 gate 與保守計數不降標，Canary 不足／未結案觀察只改自身參考狀態；擁有者另裁具決定性時依 T1／T14 納入必要出口。若產生正式 artifact FAIL，仍依 A5 處理。移植須逐一對照現行 Rust 的 cmd_id、TX source、history、session 欄位、boot_quiet／reconfirm 與 bridge_generation；下列 Python 行號只供基線追溯，不能作退役後產品唯一依據。

**Files:**
- Create: `tools/stage3/canary_collect.py`、`tools/stage3/collector_main.py`、`tools/stage3/pack_collector.py`
- Marker（P0 T14 檔內 `pytestmark`，非 YAML 登錄）：（`test_stage3_canary_collect.py: {class: core_portable, resources: [process_rpc]}`、`test_stage3_canary_collect_windows.py: {class: windows_native, resources: [memory_only]}`）
- Test: `tests/test_stage3_canary_collect.py`、`tests/test_stage3_canary_collect_windows.py`

**Interfaces — Consumes:** Task 1 `canary_policy`、`jsonio`、`proc`、`reason_codes`；Task 8 `harvest`；Task 11 `canary_incidents`（`note`／`incident` 子命令）；CLI JSON 欄位（inventory 08 §7.6）：`daemon status` 的 `ok`、`running`、`pid`、`version`、`wal_path`、`wal.healthy`、`multi_open`；`session list` 的 `sessions[].{com,state,bridge_generation,boot_quiet_remaining_s,ready_reconfirm_pending,ready_reconfirm_failed,command_capable,platform,profile,last_error,last_ready_at}`（`sw_core/session_manager.py:569-606`）；`cmd status --cmd-id` 的 `command.{status,error_code}`；安裝佈局（arch §10.2）。
**Interfaces — Produces:**

```python
READONLY_COMMANDS: tuple[tuple[str, ...], ...] = (("daemon", "status"), ("session", "list"), ("cmd", "status"))   # collector 只允許這三個子命令（皆不 touch Lease）
TERMINAL_RESULTS: frozenset[str] = frozenset({"done", "error", "timeout"})
@dataclass(frozen=True)
class SessionObs:
    com: str
    state: str
    bridge_generation: int | None
    boot_quiet_remaining_s: float | None
    ready_reconfirm_pending: bool | None
    ready_reconfirm_failed: bool | None
    command_capable: bool | None
    platform: str | None
    profile: str | None
    last_error: str | None
    last_ready_at: str | None
@dataclass(frozen=True)
class Snapshot:
    t_wall: str
    host_id: str
    platform: str
    boot_id: str | None
    daemon_ok: bool
    daemon_pid: int | None
    daemon_version: str | None
    daemon_exe_sha256: str | None
    artifact_id: str | None
    artifact_check: str           # "verified" | "cli_mismatch" | "daemon_mismatch" | "version_mismatch" | "tree_invalid" | "unresolved"
    bundle_tree_sha256: str | None    # 實際部署 bundle 目錄的全樹指紋（R4-F1）；artifact_check=="verified" 時必非 None，其他情形為 None
    runtime_tree_sha256: str | None   # 同上，排除根目錄 release-manifest.json／SHA256SUMS（演算法同 Task 3 runtime_tree_sha256）
    bundle_version: str | None
    daemon_implementation: str | None
    wal_dir: str | None
    wal_healthy: bool | None
    multi_open: bool | None
    sessions: tuple[SessionObs, ...]
    error: str | None
def host_id() -> str            # sha256(socket.gethostname() + "\0" + machine_id)[:16]；machine_id：Linux /etc/machine-id，Windows HKLM\SOFTWARE\Microsoft\Cryptography\MachineGuid（winreg），讀不到用 ""
def boot_id() -> str | None
    # Linux：/proc/sys/kernel/random/boot_id。
    # Windows：`wevtutil qe System /q:"*[System[Provider[@Name='Microsoft-Windows-Kernel-Boot'] and (EventID=27)]]" /c:1 /rd:true /f:xml`
    #   取最新一筆的 EventRecordID＋TimeCreated（Kernel-Boot 27 於冷開機、Fast Startup 混合開機與休眠恢復皆記錄，BootType 欄區分）；
    #   失敗 → None。**不得**以 time.time()−GetTickCount64() 的四捨五入推算（次秒量化與 NTP 調整會翻動，Fast Startup 也不重置 tick）。
def daemon_exe_sha256(pid: int) -> str | None
    # Linux：sha256(realpath(/proc/<pid>/exe))；Windows：OpenProcess＋QueryFullProcessImageNameW 後 sha256；失敗 None
def deployed_tree_digests(bundle_dir: Path) -> tuple[str, str]
    # (bundle_tree_sha256, runtime_tree_sha256) of 實際部署目錄（R4-F1）：與 Task 3 bundle_tree_sha256／runtime_tree_sha256 **同演算法**
    # （sorted "<posix relpath>\0<sha256>\n" 的 sha256；前者涵蓋全部一般檔、後者只排除根目錄 release-manifest.json 與 SHA256SUMS），
    # 但以 stdlib 獨立實作（collector zipapp 不含 ab_manifest，COLLECTOR_MODULES 不變）；單次走訪同時算兩值；
    # symlink（檔案或目錄）或其他非一般檔 → HarnessError("HARNESS_ARTIFACT_MISMATCH", "non-regular file: <relpath>")。
    # 每次快照都重算全樹，不得以 (size, mtime) 快取略過重新雜湊（旁載檔可保留 mtime）；Stage 3 bundle 不含 Python runtime（Task 16 build plan），成本有界
def resolve_artifact(cli_exe: Path, *, daemon_pid: int | None, daemon_version: str | None,
                     daemon_sha: Callable[[int], str | None] = daemon_exe_sha256
                     ) -> tuple[str | None, dict | None, str, tuple[str, str] | None]
    # 位置：Linux realpath(cli_exe).parent.parent / "release-manifest.json"；Windows cli_exe.parent / "current-release.json" 的 "dir" / "release-manifest.json"；
    # 該 manifest 所在目錄即「實際部署 bundle 目錄」（arch §10.2 versions/<v>/）
    # 找不到 → (None, None, "unresolved", None)；sha256(realpath(cli_exe)) != components.cli.sha256 → (None, m, "cli_mismatch", None)；
    # daemon_version != bundle_version → (None, m, "version_mismatch", None)（arch §10.3：配對不符只警告不阻擋 RPC，因此新 CLI 可能連到舊 daemon）；
    # daemon_sha(pid) != components.daemon.launcher.sha256（Python 基線無 launcher 時比 runtime.sha256）或為 None → (None, m, "daemon_mismatch", None)；
    # 以上相符後 deployed_tree_digests(部署目錄)；丟 HarnessError → (None, m, "tree_invalid", None)（不歸屬任何 artifact，R4-F1）；
    # 全部相符 → (sha256(manifest bytes), m, "verified", (bundle_tree_sha256, runtime_tree_sha256))。
    # 只驗 manifest／cli／daemon 不足以證明受測內容（同 manifest、同 binary 但多 bin/version.dll 時前三項照樣相符），
    # 因此 snapshot 必帶兩個指紋，Task 10／12 只把指紋與 Stage 3 target 相同的紀錄計入（R4-F1，§12.2「不得直接合併不同版本的執行量」）
def take_snapshot(cli_exe: Path, *, platform: str, run: Runner = run_cmd, now: Callable[[], str] = jsonio.utc_now_iso) -> Snapshot
def collect_once(cli_exe: Path, ledger_dir: Path, policy: CanaryPolicy, *, platform: str, run: Runner = run_cmd,
                 now: Callable[[], str] = jsonio.utc_now_iso) -> dict
    # policy.status != "frozen" → HarnessError("HARNESS_CANARY_POLICY_NOT_FROZEN")（draft policy 不得開始收集）；
    # 附加 snapshot、新 submit、submit_result、wal_signal、harvest_anomaly 紀錄到 ledger_dir/"ledger.ndjson"；cursor 存 ledger_dir/"cursor.json"；
    # 已見 cmd_id 集合存 ledger_dir/"seen.txt"（每行一個，附加寫入）；待查結果存 ledger_dir/"pending_results.json"；
    # 回 {"snapshot_ok":bool,"new_submits":int,"results":int,"signals":int,"anomalies":int}
def drain_results_once(cli_exe: Path, ledger_dir: Path, policy: CanaryPolicy, *, run: Runner = run_cmd,
                       now: Callable[[], str] = jsonio.utc_now_iso) -> int
    # 只做結果收斂（不取 snapshot、不 harvest）：依 first_seen 先後對至多 result_poll_max_per_cycle 個 pending 查 `cmd status`；回剩餘 pending 數
def collect_loop(cli_exe: Path, ledger_dir: Path, policy: CanaryPolicy, *, platform: str, stop: threading.Event,
                 run: Runner = run_cmd, now: Callable[[], str] = jsonio.utc_now_iso, sleep: Callable[[float], None] = time.sleep) -> None
    # 每 collector_interval_s 一次 collect_once；pending 仍 > 0 時，在下一次 collect 前連續呼叫 drain_results_once（每次之間 sleep 1 s），
    # 直到 pending 清空或下一次 collect 到期（產品 history 只留 512 筆，backlog 不得累積到被淘汰）
def collector_revision() -> str      # 由 zipapp 執行時為 .pyz 檔 sha256；repo 內執行為 `git rev-parse HEAD`（失敗 "unknown"）
def write_policy_ref(ledger_dir: Path, policy: CanaryPolicy, *, now: Callable[[], str] = jsonio.utc_now_iso) -> None
    # type="policy_ref" 紀錄（policy_sha256、status、frozen_at、decision_ref、collector_revision）；collect_once 在 policy sha 或 revision 與帳本最後一筆 policy_ref 不同時自動寫入

# tools/stage3/collector_main.py
def main(argv: Sequence[str] | None = None) -> int   # 子命令 collect（--cli、--ledger-dir、--policy、--platform、--once）、note、incident open|close|list（Task 11）；HarnessError → stdout {"ok":false,"reason_code":…,"detail":…}、exit 2

# tools/stage3/pack_collector.py
COLLECTOR_MODULES: tuple[str, ...] = ("__init__", "jsonio", "proc", "reason_codes", "candidate_context", "canary_policy", "canary_harvest", "canary_collect", "canary_classify", "canary_incidents", "collector_main")
def pack(out: Path) -> Path    # zipapp：tools/__init__.py＋tools/stage3/ 的上列模組＋tools/stage3/stage3_reason_codes.json（套件資料）；entry "tools.stage3.collector_main:main"
```

`python3 -m tools.stage3 canary …`（Task 17）與 zipapp 共用 `collector_main` 的同一組函式。

結果收斂：每個新 submit 加入 `pending_results.json`（`{cmd_id: first_seen_wall}`）；每次 `collect_once` 依 first_seen 先後對至多 `policy.result_poll_max_per_cycle` 個呼叫 `[cli,"cmd","status","--cmd-id",id]`（timeout 10 s、不帶 `--retries`）；`command.status ∈ TERMINAL_RESULTS` → 寫 `submit_result` 並移出 pending；回應為 not-found 類錯誤，或 first_seen 已超過 24 h 仍非終態 → 寫 `status:"unknown"` 並移出。`require_terminal_result` 為 true 時只有終態結果的 submit 計入配額（Task 12），`unknown` 不計但保留紀錄（§12.2「每筆累計須關聯結果」）。

**來源保護驗收（R7-01）**：T9 在隔離測試放入合成登入資料、命令／裝置輸出與主機識別資訊，驗完整原始封存及原 hash 未變，且收割帳本不帶 payload。T12 另產公開衍生資料時只含 §0.4 允許內容、雙 hash 可對應；完整原始包不得落在 repo 證據根。不能因合成資料測試通過，就核准真實 Canary 原檔公開。

**history 淘汰約束**：daemon 只保留 `CMD_HISTORY_MAX=512` 筆命令紀錄，並依 `done_at` 淘汰最舊的已完成者（`sw_core/arbiter.py:233-251`；Rust 照搬），淘汰後查詢回 `CMD_NOT_FOUND`。因此結果必須在執行期持續收斂，不得累積 backlog 後才補查。

- `collect_once` 本身仍受 `result_poll_max_per_cycle` 限制（`test_result_poll_rate_limited` 不變）。
- `collect_loop` 在兩次 collect 之間以 `drain_results_once` 連續清 backlog。
- not-found 寫 `submit_result{status:"unknown", reason:"CMD_NOT_FOUND"}`，另寫一筆 `harvest_anomaly{kind:"result_evicted", cmd_id}`。24 h 逾時寫 `reason:"STALE_NON_TERMINAL"`。
- Task 12 `tally` 把 `reason=="CMD_NOT_FOUND"` 的筆數另列 `submits_result_evicted`，它是 `submits_unknown_result` 的子集。這些筆數不計入 `submits`，也**不得**視為完成。
- 不得調大產品 history 來遷就 collector。

**Steps:**

- [ ] **Step 1：寫失敗測試**（haiku）`tests/test_stage3_canary_collect.py`（`pytestmark = [core_portable, process_rpc]`）：

```python
def test_collector_never_calls_lease_touching_commands(tmp_path):
    stub_dir = tmp_path / "bin"
    c1 = fakes.uuid_cmd_id(1)
    cli = fakes.make_stub_cli(stub_dir, {
        "daemon status": [{"rc": 0, "stdout": {"ok": True, "running": True, "pid": 11, "version": "0.9.0",
                                                "wal_path": str(tmp_path / "wal" / "raw.wal.ndjson"), "wal": {"healthy": True},
                                                "multi_open": False}}],
        "session list": [{"rc": 0, "stdout": {"ok": True, "sessions": [{"com": "COM0", "state": "READY", "bridge_generation": 3}]}}],
        f"cmd status --cmd-id {c1}": [{"rc": 0, "stdout": {"ok": True, "command": {"status": "done"}}}],
    })
    (tmp_path / "wal").mkdir()
    fakes.write_wal(tmp_path / "wal" / "raw.wal.ndjson", [fakes.wal_record(1, cmd_id=c1)])
    pol = canary_policy.load_policy(fakes.write_policy(tmp_path / "policy.json"))
    out = canary_collect.collect_once(cli, tmp_path / "ledger", pol, platform="linux")
    assert out["snapshot_ok"] is True and out["new_submits"] == 1
    canary_collect.collect_once(cli, tmp_path / "ledger", pol, platform="linux")
    argvs = [c["argv"] for c in fakes.read_calls(stub_dir)]
    assert all("interactive" not in " ".join(a) for a in argvs)
    assert {tuple(a[:2]) for a in argvs} <= set(canary_collect.READONLY_COMMANDS)
```

| 測試名 | 斷言 |
|---|---|
| `test_draft_policy_refused` | draft policy → `HarnessError.code == "HARNESS_CANARY_POLICY_NOT_FROZEN"`，不寫任何帳本紀錄 |
| `test_collect_twice_no_duplicate_submit` | 連跑兩次 `collect_once` → 第二次 `new_submits == 0`；`ledger.ndjson` 中 `type=="submit"` 只有 1 筆 |
| `test_submit_result_recorded` | `cmd status` 回 `done` → 一筆 `submit_result{status:"done"}`；回 not-found → `status:"unknown"` |
| `test_result_poll_rate_limited` | 一次 120 個新 submit、`result_poll_max_per_cycle=50` → 該次只 50 個 `cmd status` 呼叫 |
| `test_canary_results_survive_history_eviction` | 注入 `run` 為測試端 fake `EvictingCmdStore(history_max=512)`，行為與 P2 Task 14 同名 fake 相同：照 `sw_core/arbiter.py:233-251`，依 `done_at` 淘汰最舊已完成者，淘汰後回 `CMD_NOT_FOUND`。WAL 每個 collect 週期新增 300 個相異 agent `cmd_id`，這些命令於 store 中立即 `done`；每週期之間 store 另完成 100 筆非 canary 命令。`result_poll_max_per_cycle=50`、`collector_interval_s=30`；`sleep` 以假時鐘推進。跑 4 個週期（共 1,200 筆 canary submit），每週期之間依 `collect_loop` 規則呼叫 `drain_results_once`。斷言：`store.evicted_count >= 1600 - 512`；1,200 筆皆有 `submit_result{status:"done"}`；`reason=="CMD_NOT_FOUND"` 的紀錄 0 筆；每週期結束時 `pending_results.json` 為空。對照組：同負載但只呼叫 `collect_once`、不 drain → 出現 `reason:"CMD_NOT_FOUND"` 的 `unknown`，且每筆都有對應的 `harvest_anomaly{kind:"result_evicted"}`；Task 12 `tally` 將這些筆數計入 `submits_result_evicted`，不計入 `submits` |
| `test_daemon_down_snapshot_recorded` | `daemon status` rc=2 → snapshot `daemon_ok is False`、`error` 非空、不呼叫 harvest（ledger 無 submit） |
| `test_resolve_artifact_linux_symlink_verified` | `make_bundle` 後建立 `<使用者入口>/serialwrap` symlink 指向 bundle `bin/serialwrap`；`daemon_sha` 回 launcher sha、version 相符 → `(sha256_file(bundle/"release-manifest.json"), m, "verified", (ab_manifest.bundle_tree_sha256(bundle), ab_manifest.runtime_tree_sha256(bundle)))` |
| `test_resolve_artifact_windows_current_release` | 模擬 `bin/current-release.json` `{"bundle_version":"0.9.0","dir":"<bundle>"}`（純函式，`layout="windows"`）→ 同上 |
| `test_deployed_tree_matches_task3_algorithm`（R4-F1） | `make_bundle(tmp/"b")` 後另放 `assets/x.bin`、`py/__pycache__/m.cpython-312.pyc` → `canary_collect.deployed_tree_digests(b) == (ab_manifest.bundle_tree_sha256(b), ab_manifest.runtime_tree_sha256(b))`（兩實作獨立、結果逐字相同）；只改根目錄 `SHA256SUMS` 一個位元組 → 第 0 項改變、第 1 項不變 |
| `test_sideloaded_install_same_manifest_changes_snapshot_tree`（R4-F1，failing-first） | `b = make_bundle(...)`，記 `t0 = deployed_tree_digests(b)`；於 `b/"bin"/"version.dll"` 寫入任意位元組（manifest、`bin/serialwrap`、`bin/serialwrapd` 皆不動）後 `resolve_artifact` → `artifact_check == "verified"`、`artifact_id == sha256_file(b/"release-manifest.json")`（與旁載前相同），但回傳 tree `!= t0` 且 `== (ab_manifest.bundle_tree_sha256(b), ab_manifest.runtime_tree_sha256(b))`；`take_snapshot` 寫入帳本的 snapshot 紀錄 `bundle_tree_sha256`／`runtime_tree_sha256` 等於該新值（證明 collector 量測的是實際部署內容，而非 manifest 宣告） |
| `test_deployed_tree_rehashed_each_snapshot`（R4-F1） | 連續兩次 `take_snapshot` 之間以 `os.utime` 保留原 mtime 的方式改寫 `bin/version.dll` 內容 → 兩筆 snapshot 的 `bundle_tree_sha256` 不同（不得以 size／mtime 快取） |
| `test_unhashable_deployed_tree_not_attributed`（R4-F1） | monkeypatch `canary_collect.deployed_tree_digests` 丟 `HarnessError("HARNESS_ARTIFACT_MISMATCH", "non-regular file: bin/extra")`（不依賴平台 symlink 權限，core_portable 兩平台皆可跑）→ `resolve_artifact` 回 `(None, m, "tree_invalid", None)`；snapshot `artifact_id is None`、兩個 tree 欄位為 None |
| `test_new_cli_old_daemon_not_attributed` | CLI 指向新 bundle，`daemon_version="0.8.0"` → `artifact_id is None`、`artifact_check == "version_mismatch"`；version 相同但 `daemon_sha` 回舊 launcher sha → `"daemon_mismatch"` |
| `test_cli_binary_swapped_not_attributed` | 改寫 bundle `bin/serialwrap` → `"cli_mismatch"` |
| `test_resolve_artifact_missing` | 無 manifest → `(None, None, "unresolved", None)` |
| `test_snapshot_parses_sessions` | `boot_quiet_remaining_s`、`ready_reconfirm_pending`、`ready_reconfirm_failed`、`command_capable`、`platform`、`last_ready_at` 正確映射；缺欄位為 None |
| `test_host_id_stable` | 連續兩次相同、長度 16 |
| `test_policy_ref_written_with_revision` | 第一次 collect 後帳本第一筆為 `policy_ref`，`policy_sha256 == pol.sha256`、`collector_revision` 非空；policy 不變再 collect 不重寫 |
| `test_pack_collector_runs_outside_repo` | `pack(tmp/"sw-canary.pyz")`；以 `cwd=tmp_path/"elsewhere"` 執行 `[sys.executable, pyz, "collect", "--help"]` rc 0；再執行 `collect --once --policy <draft policy> …` → rc 2 且 stdout JSON `reason_code == "HARNESS_CANARY_POLICY_NOT_FROZEN"`（證明 zip 內原因碼登錄表可讀）；zip 內不含 `ab_runner.py`、不含任何 `sw_core` 路徑 |
| `test_collector_modules_stdlib_only` | 以 AST 掃 `COLLECTOR_MODULES` 的 import，頂層模組名全屬 `sys.stdlib_module_names` 或 `tools` |

`tests/test_stage3_canary_collect_windows.py`（`pytestmark = [windows_native, memory_only]`）：`test_boot_id_from_kernel_boot_event`（回傳非 None，且連續兩次相同）、`test_boot_id_not_tick_derived`（monkeypatch `time.time` 前進 0.6 s → 值不變）、`test_daemon_exe_sha256_of_child`（子程序 python.exe 的 sha 等於 `sys.executable` 的 sha）、`test_host_id_reads_machine_guid`。

- [ ] **Step 2：Run** `python3 -m pytest -q tests/test_stage3_canary_collect.py` → Expected: FAIL（`ImportError`）。
- [ ] **Step 3：實作**（luna）依 Interfaces。CLI 呼叫：`[cli, "daemon", "status"]`、`[cli, "session", "list"]`、`[cli, "cmd", "status", "--cmd-id", id]`，timeout 10 s，不帶 `--retries`。`wal_dir = dirname(daemon status.wal_path)`。`deployed_tree_digests` 不得 import `ab_manifest`（zipapp 不含它）；與 Task 3 結果一致由測試檔 import `ab_manifest` 交叉比對守住（R4-F1）。`collect_loop` 每 `policy.collector_interval_s` 秒一次，單次例外記 `harvest_anomaly` 後續跑。登錄兩個測試檔。
- [ ] **Step 4：Run** 同上（Linux），Windows `py -3.12 -m pytest -q tests/test_stage3_canary_collect.py tests/test_stage3_canary_collect_windows.py` → Expected: PASS。
- [ ] **Step 5：commit** `feat(stage3): 新增 Canary collector 與 Windows 可攜 zipapp`。

---

## Task 10：干擾／交接分類與活躍日（`tools/stage3/canary_classify.py`）

**測試責任：** gb10 的 Claude session（先提交紅燈測試）
**實作責任：** gb10 的 Claude session；terra 獨立審查一至兩輪，重型／原生執行交編排者或 a250113
**Changelog fragment:** `changelog.d/rust-p9-10-canary-classify.md`
**BLOCKED-OWNER:** BO-P9-06（分類規則與各類型最低配額由擁有者凍結）；BO-P9-07／08（真實資料）。

**OD-113 排程地位（M3 選配）**：本工具與其真實資料／配額不在 1.0.0 必要路徑；預設 M6 後續作。工具自身 gate 與保守計數不降標，Canary 不足／未結案觀察只改自身參考狀態；擁有者另裁具決定性時依 T1／T14 納入必要出口。若產生正式 artifact FAIL，仍依 A5 處理。移植須逐一對照現行 Rust 的 cmd_id、TX source、history、session 欄位、boot_quiet／reconfirm 與 bridge_generation；下列 Python 行號只供基線追溯，不能作退役後產品唯一依據。

**Files:**
- Create: `tools/stage3/canary_classify.py`
- Marker（P0 T14 檔內 `pytestmark`，非 YAML 登錄）：（`test_stage3_canary_classify.py: {class: core_portable, resources: [memory_only]}`）
- Test: `tests/test_stage3_canary_classify.py`

**Interfaces — Consumes:** 帳本 `snapshot`／`submit`／`submit_result`／`wal_signal`／`note` 紀錄（dict）、`CanaryPolicy`、`canary_policy.{CYCLE_TYPES,local_date}`。

本模組限 stdlib（`steady` 被 Task 11 使用並打包進 collector zipapp）。

產品事實（決定分類規則）：DUT reboot 時 session **維持 `READY`**，只設 `boot_quiet_until` 與 `ready_reconfirm_pending`（`sw_core/session_manager.py:450-470`、`:2327-2372`；規格 §5.1.1、§5.3），`session list` 以 `boot_quiet_remaining_s`、`ready_reconfirm_pending`、`ready_reconfirm_failed` 呈現；`bridge_generation` 不持久化、每次 attach 才遞增（`:310`、`:2708`），daemon 重啟後從 0 開始。
**Interfaces — Produces:**

```python
@dataclass(frozen=True)
class Episode:
    host_id: str
    com: str
    daemon_pid: int | None
    states: tuple[str, ...]
    start_wall: str          # 第一個非穩態快照
    end_wall: str            # 回到穩態的快照
    before_generation: int | None
    after_generation: int | None
    boot_signal: bool        # 期間任一 READY／ATTACHED 快照 boot_quiet_remaining_s > 0、ready_reconfirm_pending 或 ready_reconfirm_failed 為 True
    ended_steady: bool       # False：序列末端、pid 變更或觀測缺口時仍非穩態
@dataclass(frozen=True)
class Cycle:
    type: str
    host_id: str
    platform: str
    com: str | None
    start_wall: str
    end_wall: str
    artifact_id: str | None
    bundle_tree_sha256: str | None    # 取自 attribute_artifact 的 Attribution（R4-F1）；None＝內容歸屬模糊，不計
    runtime_tree_sha256: str | None
    result: str                   # "recovered_ready" | "ended_non_ready"（後者只留作紀錄，不計入配額）
    evidence: tuple[str, ...]     # "snapshot:<record_id>" 或 "wal:<seq>"
def steady(sess: Mapping[str, Any]) -> bool
    # state=="READY" 且 boot_quiet_remaining_s 為 None 或 ≤0 且 ready_reconfirm_pending 不為 True 且 ready_reconfirm_failed 不為 True；
    # 或 state=="ATTACHED" 且（command_capable is False 或 platform=="passthrough"）——不依 profile 名稱
    # SC-35（OD-14 #2）：passthrough 連續 30 s 無 RX 後自動轉 READY（passthrough 不 arm quiet／reconfirm，READY 分支自然成立）；
    # 仍持續有 RX 的 passthrough 停在 ATTACHED，照上式視為穩態。ATTACHED→READY 為穩態→穩態，不構成 episode
def episodes(snapshots: Sequence[dict], policy: CanaryPolicy) -> list[Episode]
def classify_episode(ep: Episode, platform: str, recover_tx_seen: bool) -> str | None
class Attribution(NamedTuple):       # 受測內容歸屬鍵（R4-F1）：三者皆相同才是「同一受測物」
    artifact_id: str
    bundle_tree_sha256: str
    runtime_tree_sha256: str
def attribute_artifact(ts: str, host_snapshots_sorted: Sequence[dict]) -> Attribution | None
def classify(snapshots: Sequence[dict], submits: Sequence[dict], signals: Sequence[dict], notes: Sequence[dict],
             policy: CanaryPolicy, *, platform: str) -> list[Cycle]
def active_days(submits: Sequence[dict], snapshots: Sequence[dict], policy: CanaryPolicy, *, platform: str,
                content: Attribution, results: Sequence[dict] = ()) -> list[str]     # "YYYY-MM-DD"（canary_policy.local_date 換算），升冪
```

規則：
- `episodes`：每 (host, com) 依 `t_wall` 排序；只取 `daemon_ok` 為 true 的快照；一個 episode＝前一個快照為穩態（`steady`）、之後連續 ≥1 個非穩態、再回到穩態（`ended_steady=True`）；相鄰快照間隔 > `collector_interval_s × episode_max_gap_factor` 時切斷、跨 daemon pid 變更時切斷、序列末端仍非穩態——這三種情形輸出 `ended_steady=False` 的 episode（只作紀錄）。`READY → READY(boot_quiet_remaining_s=12, ready_reconfirm_pending) → READY` 即形成一個 episode（非穩態不必改變 state）。
- `classify_episode` 優先序：含 `RELEASED` → `handoff_release_attach`；含 `FLASHING` → linux 為 `flash`、windows 回 None；含 `DETACHED` 且 `after_generation > before_generation`（同一 daemon pid 內才比較）→ `hotplug_reattach`；`boot_signal` → `dut_reboot`；含 `RECOVERING` 或 `recover_tx_seen` → `recovery`；否則 None（不計）。`ended_steady=False` 時 cycle `result="ended_non_ready"`，否則 `"recovered_ready"`；只有 `recovered_ready` 計入配額。
- `recover_tx_seen`：episode 期間（`start_wall - collector_interval_s` 至 `end_wall`）同 com 有 `recover_tx` 訊號。
- 未被任何 episode 覆蓋的 `recover_tx` 訊號：同 com 以 `recover_cluster_s` 聚成一群，每群一個 `recovery` cycle（快速恢復未被快照捕捉）。
- `human_agent_coexist`：同 com、同 `floor(epoch / coexist_bucket_s)` 桶內同時有 `human_tx` 訊號與該 com 的 submit → 一個 cycle；每 (host, com, 本地日期) 至多 `coexist_cap_per_day` 個。
- `planned_restart`：同 host 的「前一個 `daemon_ok` 快照」與「本 `daemon_ok` 快照」（中間的失聯快照略過）daemon pid 不同、同 boot_id，且某筆 `note.kind == "planned_restart"` 的 `[from, to]` 覆蓋本快照時間 → 一個 cycle。
- 每個 cycle 的 `artifact_id`／`bundle_tree_sha256`／`runtime_tree_sha256` 取自 `attribute_artifact(start_wall, …)`（None 時三者皆 None）。
- `attribute_artifact`：找同 host 中 `t_wall <= ts` 的最後快照 p 與 `t_wall >= ts` 的第一個快照 n；兩者都存在、`daemon_ok`、`artifact_check == "verified"`、`artifact_id` 相同且非 None、`bundle_tree_sha256` 與 `runtime_tree_sha256` 分別相同且非 None、`daemon_pid` 相同 → `Attribution(artifact_id, bundle_tree_sha256, runtime_tree_sha256)`；否則 None（模糊不計；R4-F1：前後快照之間部署內容改變——例如旁載 `bin/version.dll`——即模糊）。
- `active_days`：本地日期一律以 `canary_policy.local_date(quota, ts)`（含 `utc_offset_changes`）換算。某本地日期符合 (a) 該日歸屬 `content`（`attribute_artifact` 結果整組相等）的相異 submit 數 ≥ `active_day_min_distinct_submits`（`require_terminal_result` 時只計有終態 `submit_result` 者），且 (b) 該日快照覆蓋秒數 ≥ `active_day_min_snapshot_coverage_s`，覆蓋＝同日、兩端快照的 (`artifact_id`, `bundle_tree_sha256`, `runtime_tree_sha256`) 皆等於 `content`、`daemon_ok` 的相鄰快照對，間隔 ≤ `3 × collector_interval_s` 者的間隔總和。

**Steps:**

- [ ] **Step 1：寫失敗測試**（haiku）`tests/test_stage3_canary_classify.py`，關鍵測試：

```python
from __future__ import annotations

import pytest

import stage3_fakes as fakes
from tools.stage3 import canary_classify as cc
from tools.stage3 import canary_policy

pytestmark = [pytest.mark.core_portable, pytest.mark.memory_only]


@pytest.fixture
def pol(tmp_path):
    return canary_policy.load_policy(fakes.write_policy(tmp_path / "p.json"))


def _snaps(states, start_min=0, step_s=30, gens=None):
    out = []
    for i, st in enumerate(states):
        gen = (gens or [1] * len(states))[i]
        total = start_min * 60 + i * step_s
        out.append(fakes.snapshot(fakes.ts(3, 1, total // 60, total % 60), sessions=(("COM0", st, gen),)))
    return out


def test_release_attach_counts_once(pol):
    snaps = _snaps(["READY", "RELEASED", "RELEASED", "ATTACHING", "READY"])
    cycles = cc.classify(snaps, [], [], [], pol, platform="linux")
    assert [c.type for c in cycles] == ["handoff_release_attach"]
    assert cycles[0].artifact_id == "art-1"
    assert (cycles[0].bundle_tree_sha256, cycles[0].runtime_tree_sha256) == (fakes.BTREE, fakes.RTREE)


def test_tree_change_between_snapshots_not_attributed():      # R4-F1，failing-first
    a = fakes.snapshot(fakes.ts(3, 1, 0), artifact="art-1", pid=10)
    b = fakes.snapshot(fakes.ts(3, 1, 1), artifact="art-1", pid=10, bundle_tree="e" * 64, runtime_tree="f" * 64)   # 同 manifest、同 pid，旁載後
    assert cc.attribute_artifact(fakes.ts(3, 1, 0, 30), [a, b]) is None
    c = fakes.snapshot(fakes.ts(3, 1, 2), artifact="art-1", pid=10, bundle_tree="e" * 64, runtime_tree="f" * 64)
    assert cc.attribute_artifact(fakes.ts(3, 1, 1, 30), [a, b, c]) == cc.Attribution("art-1", "e" * 64, "f" * 64)
    assert cc.attribute_artifact(fakes.ts(3, 1, 1, 30), [a, b, c]) != cc.Attribution("art-1", fakes.BTREE, fakes.RTREE)


def test_episode_across_gap_not_counted(pol):
    snaps = _snaps(["READY", "RELEASED"]) + _snaps(["RELEASED", "READY"], start_min=30)
    assert cc.classify(snaps, [], [], [], pol, platform="linux") == []


def test_hotplug_requires_generation_bump(pol):
    same = _snaps(["READY", "DETACHED", "READY"], gens=[4, 4, 4])
    bump = _snaps(["READY", "DETACHED", "READY"], gens=[4, 4, 5])
    assert cc.classify(same, [], [], [], pol, platform="linux") == []
    assert [c.type for c in cc.classify(bump, [], [], [], pol, platform="linux")] == ["hotplug_reattach"]


def test_flash_not_counted_on_windows(pol):
    snaps = [dict(s, platform="windows") for s in _snaps(["READY", "FLASHING", "ATTACHED", "READY"])]
    assert cc.classify(snaps, [], [], [], pol, platform="windows") == []


def test_ambiguous_artifact_is_none():
    a = fakes.snapshot(fakes.ts(3, 1, 0), artifact="art-1", pid=10)
    b = fakes.snapshot(fakes.ts(3, 1, 1), artifact="art-2", pid=11)
    assert cc.attribute_artifact(fakes.ts(3, 1, 0, 30), [a, b]) is None
```

| 測試名 | 斷言 |
|---|---|
| `test_dut_reboot_from_boot_quiet` | 序列 `READY, READY(boot_quiet_remaining_s=12, ready_reconfirm_pending=True), READY(ready_reconfirm_pending=True), READY` → `["dut_reboot"]`、`result == "recovered_ready"` |
| `test_reconfirm_failed_is_not_steady` | `READY, READY(ready_reconfirm_failed=True)` 結尾 → 一個 `ended_non_ready` cycle，不計入配額 |
| `test_boot_quiet_ready_forms_episode` | 全程 state 皆為 `READY`、僅中間一筆帶 `boot_quiet_remaining_s` → `episodes` 非空（守住上述產品事實：不得把 `READY＋boot quiet` 當穩態） |
| `test_recovery_from_state` | `READY, RECOVERING, READY` → `["recovery"]` |
| `test_recovery_from_unsnapshotted_recover_tx` | 全 READY 快照＋兩筆 `recover_tx` 相隔 30 s → 1 個 `recovery`；相隔 300 s → 2 個 |
| `test_recover_tx_inside_episode_not_double_counted` | `READY, ATTACHED, READY` 期間有 `recover_tx` → 只 1 個 `recovery` |
| `test_unfinished_episode_dropped` | 序列末端停在 `RELEASED` → 無 cycle |
| `test_pid_change_splits_episode` | episode 中途 daemon pid 改變 → 無 cycle |
| `test_passthrough_attached_is_steady` | `command_capable=False` 的 COM 恆 ATTACHED → 無 episode；`platform="passthrough"` 同；使用者自訂名稱的 passthrough profile 亦同（不依 profile 名稱） |
| `test_passthrough_ready_is_steady` | SC-35：`platform="passthrough"`（`command_capable=False` 與 `True` 各一）的 COM 序列 ATTACHED（持續 RX）→ READY（30 s 安靜後，`boot_quiet_remaining_s` 為 None、`ready_reconfirm_pending` 為 False）→ 無 episode、無 cycle，且不觸發 `stuck_attached` |
| `test_coexist_bucket_and_cap` | 同 com 同日 7 個桶都有 human＋agent → 恰 5 個 `human_agent_coexist`（cap） |
| `test_planned_restart_cycle` | pid 100→101 且 note 覆蓋 → `["planned_restart"]`；中間夾一個 `daemon_ok=False` 快照仍成立；無 note → 無 cycle（由 Task 11 開事故） |
| `test_unverified_artifact_not_attributed` | 兩側快照 `artifact_check="version_mismatch"` → `attribute_artifact` 為 None；兩側 `artifact_check="verified"` 但 `bundle_tree=None` → 同為 None（R4-F1：無內容指紋不歸屬） |
| `test_active_day_threshold` | 某日 19 個（皆有 `done` 結果）submit → 非活躍；20 個且覆蓋 3,600 s → 活躍；20 個但其中 1 個結果 `unknown` → 非活躍 |
| `test_active_day_uses_utc_offset` | policy 覆寫 `platforms.linux.utc_offset_minutes=480`，submit 在 `2026-11-03T17:00:00+00:00` → 計入本地 `2026-11-04` |
| `test_active_day_other_artifact_excluded` | 20 個 submit 歸屬 art-2，查 `content=Attribution("art-1", fakes.BTREE, fakes.RTREE)` → `[]` |
| `test_active_day_other_tree_excluded`（R4-F1） | 20 個 submit 與覆蓋 3,600 s 的快照皆為 `artifact="art-1"` 但 `bundle_tree="e"*64, runtime_tree="f"*64`（同 manifest 的旁載安裝）→ 查 `Attribution("art-1", fakes.BTREE, fakes.RTREE)` 得 `[]`、查 `Attribution("art-1", "e"*64, "f"*64)` 得該日 |
| `test_coverage_ignores_gaps` | 快照間隔 10 分鐘（> 3×30 s）→ 覆蓋為 0，非活躍 |

- [ ] **Step 2：Run** `python3 -m pytest -q tests/test_stage3_canary_classify.py` → Expected: FAIL（`ImportError`）。
- [ ] **Step 3：實作**（luna）依規則；所有時間比較以 `jsonio.parse_iso`；排序穩定（同時間以 `record_id` 次序）；依 P0 T14 在測試檔頭寫 `pytestmark`。
- [ ] **Step 4：Run** 同上 → Expected: PASS。
- [ ] **Step 5：commit** `feat(stage3): 新增 Canary 干擾／交接分類與活躍日判定`。

---

## Task 11：事故追蹤（`tools/stage3/canary_incidents.py`）

**測試責任：** gb10 的 Claude session（先提交紅燈測試）
**實作責任：** gb10 的 Claude session；terra 獨立審查一至兩輪，重型／原生執行交編排者或 a250113
**Changelog fragment:** `changelog.d/rust-p9-11-canary-incidents.md`
**BLOCKED-OWNER:** BO-P9-09（分診與結案）。

**OD-113 排程地位（M3 選配）**：本工具與其真實資料／配額不在 1.0.0 必要路徑；預設 M6 後續作。工具自身 gate 與保守計數不降標，Canary 不足／未結案觀察只改自身參考狀態；擁有者另裁具決定性時依 T1／T14 納入必要出口。若產生正式 artifact FAIL，仍依 A5 處理。移植須逐一對照現行 Rust 的 cmd_id、TX source、history、session 欄位、boot_quiet／reconfirm 與 bridge_generation；下列 Python 行號只供基線追溯，不能作退役後產品唯一依據。

**Files:**
- Create: `tools/stage3/canary_incidents.py`
- Marker（P0 T14 檔內 `pytestmark`，非 YAML 登錄）：（`test_stage3_canary_incidents.py: {class: core_portable, resources: [memory_only]}`）
- Test: `tests/test_stage3_canary_incidents.py`

**Interfaces — Consumes:** Task 1 `canary_policy`、`jsonio`、`reason_codes`；Task 10 只取 `canary_classify.steady`（純函式；本模組被打包進 zipapp，故 `canary_classify` 亦列入 Task 9 的 `COLLECTOR_MODULES`——Task 9 實作時一併加入）。

**Interfaces — Produces:**

```python
INCIDENT_KINDS: tuple[str, ...] = ("unexpected_restart", "unexplained_pid_change", "supervisor_failed_to_start", "daemon_unreachable",
                                   "stuck_attached", "wal_unhealthy", "wal_loss", "harvest_integrity", "multi_open", "collector_gap",
                                   "safety_violation", "other")
CLOSE_RESOLUTIONS: tuple[str, ...] = ("fixed_in_artifact", "not_product_defect", "environment", "duplicate")
SAFETY_ALLOWED_RESOLUTIONS: tuple[str, ...] = ("fixed_in_artifact", "duplicate")
NOTE_KINDS: tuple[str, ...] = ("planned_restart", "planned_downtime")
@dataclass(frozen=True)
class Incident:
    incident_id: str            # sha256(f"{kind}|{host_id}|{key}")[:12]
    kind: str
    platform: str
    host_id: str
    artifact_id: str | None
    opened_at: str
    detected_by: str            # "auto" | "manual"
    summary: str
    evidence: tuple[str, ...]
    status: str                 # "open" | "closed"
    closed_at: str | None
    resolution: str | None
    issue_ref: str | None
    closed_by: str | None
    note: str | None
def detect(snapshots: Sequence[dict], signals: Sequence[dict], notes: Sequence[dict], policy: CanaryPolicy,
           anomalies: Sequence[dict] = ()) -> list[Incident]
def write_note(ledger_dir: Path, *, kind: str, start: str, end: str, reason: str, author: str, host_id: str, platform: str) -> dict
def open_manual(ledger_dir: Path, *, kind: str, platform: str, host_id: str, artifact_id: str | None, summary: str,
                evidence: Sequence[str], now: str) -> Incident
def close(ledger_dir: Path, incident_id: str, *, resolution: str, issue_ref: str | None, note: str, closed_by: str, now: str,
          known: Mapping[str, Incident]) -> dict
def current_incidents(records: Sequence[dict], detected: Sequence[Incident]) -> dict[str, Incident]
```

本模組限 stdlib（會被打包進 Task 9 的 collector zipapp）。

自動偵測規則（`I = collector_interval_s`）。PID 規則以每 host「上一個 `daemon_ok` 快照 p」與「本 `daemon_ok` 快照 c」比較，**中間的失聯快照一律略過**，時間差用兩者實際 `t_wall` 差（不是相鄰快照）：

| kind | 規則 | key |
|---|---|---|
| `unexpected_restart` | p、c 的 `daemon_pid` 不同、`t_c - t_p ≤ 3I`，未被 `planned_restart` note 覆蓋 t_c，且**不是**已佐證的主機重開 | c `t_wall` |
| `unexplained_pid_change` | 同上但 `t_c - t_p > 3I`；或 p、c 的 `daemon_pid` 相同但兩者之間有 `error` 為 `not_running`／`connect_refused` 的快照（daemon 確定曾不存在，不能排除 PID 重用），未被 note 覆蓋 | c `t_wall` |
| `supervisor_failed_to_start` | 已佐證的主機重開後，該 boot 第一個快照起 `post_boot_grace_s` 內沒有任何 `daemon_ok` 快照，且該期間至少有一個快照 | 新 boot_id |
| `daemon_unreachable` | 同 boot 連續 ≥`unreachable_incident_polls` 個 `daemon_ok` 為 false 的快照、跨度 ≥2I，不在 post-boot grace 內，且未被 `planned_downtime` note 覆蓋 | 該段第一個 `t_wall` |
| `stuck_attached` | 同 com、同 daemon pid，連續 `canary_classify.steady(sess)` 為 false 的快照（排除 state `RELEASED`、`FLASHING`、`DETACHED`；passthrough／`command_capable=false` 的 ATTACHED 已由 `steady` 視為穩態；passthrough 30 s 安靜後轉 READY（SC-35）同為穩態）的 `last_t - first_t ≥ stuck_incident_s` | com＋段起點 |
| `wal_unhealthy` | `wal_healthy is False` 段的第一個快照 | 段起點 |
| `wal_loss` | `wal_loss` 或 `wal_recreated` 訊號（Task 8 已保證同一筆 META 只出一個訊號） | `f"{kind}:{seq}:{wall_ts}"` |
| `harvest_integrity` | `harvest_anomaly` 紀錄中 `malformed_line`、`crc_mismatch`、`seq_regress`、`truncated`、`replaced`、`vanished` 任一（擷取異常是證據完整性問題，不可只記錄後忽略） | anomaly `detail` |
| `multi_open` | `multi_open is True` 段的第一個快照 | 段起點 |
| `collector_gap` | 同 boot 相鄰快照間隔 > `gap_incident_s` | gap 起點 |
| `safety_violation`（auto） | (a) `unauthorized_tx` 訊號；(b) `resend_suspect` 訊號，且前次與本次之間該 com 有任一快照 state 為 `RECOVERING`／`RELEASED`／`DETACHED`、`bridge_generation` 與前次之前的值不同，或 daemon pid 變更；(c) `human_replay_suspect` 訊號，且兩次之間該 com 有 `RECOVERING` 或 `RELEASED` 快照（§11.3、§14.2；P2 `walscan` 的同義規則） | `f"{signal kind}:{seq}:{wall_ts}"` |
| `other`（auto） | `resend_suspect` 未符合 (b) 的跨上下文條件（同 cmd_id 同 payload 重送，仍須分診） | 同上 |

**已佐證的主機重開**＝p、c 的 `boot_id` 皆非 None 且不同，且 p 與「新 boot 第一個快照」之間沒有其他快照、間隔 ≥ `reboot_corroboration_s`（主機重開必然造成 collector 缺口）；任一條件不成立時 PID 變更一律開事故。非預期重啟即使 c 已恢復（supervisor 自動拉起）仍開事故（OD-10、§15.11.2）；已佐證的主機重開本身不是 daemon 事故。

`close` 驗證（違反 → `HarnessError("HARNESS_INCIDENT_INVALID_CLOSE")`）：id 未知或已關閉；`resolution` 不在 `CLOSE_RESOLUTIONS`；`kind=="safety_violation"` 而 resolution 不在 `SAFETY_ALLOWED_RESOLUTIONS`（安全不變量不可以環境或非產品缺陷豁免）；`fixed_in_artifact` 時 `issue_ref` 為 None；`note` 為空字串。結案寫入 `type="incident_close"` 紀錄（不修改既有紀錄）。

**Steps:**

- [ ] **Step 1：寫失敗測試**（agy）`tests/test_stage3_canary_incidents.py`，關鍵測試：

```python
def test_supervisor_recovered_restart_is_incident(pol):
    s0 = fakes.snapshot(fakes.ts(3, 1, 0, 0), pid=100)
    s1 = fakes.snapshot(fakes.ts(3, 1, 0, 30), pid=101)
    inc = canary_incidents.detect([s0, s1], [], [], pol)
    assert [i.kind for i in inc] == ["unexpected_restart"]
    assert inc[0].status == "open" and inc[0].detected_by == "auto"


def test_planned_note_suppresses(pol):
    s0 = fakes.snapshot(fakes.ts(3, 1, 0, 0), pid=100)
    s1 = fakes.snapshot(fakes.ts(3, 1, 0, 30), pid=101)
    note = {"type": "note", "kind": "planned_restart", "from": fakes.ts(3, 0, 55), "to": fakes.ts(3, 1, 5), "host_id": "h1"}
    assert canary_incidents.detect([s0, s1], [], [note], pol) == []


def test_safety_violation_cannot_close_as_environment(tmp_path, pol):
    inc = canary_incidents.open_manual(tmp_path, kind="safety_violation", platform="linux", host_id="h1", artifact_id="art-1",
                                       summary="unauthorized TX", evidence=["wal:120"], now=fakes.ts(3, 2))
    with pytest.raises(HarnessError) as ei:
        canary_incidents.close(tmp_path, inc.incident_id, resolution="environment", issue_ref=None, note="x",
                               closed_by="owner", now=fakes.ts(3, 3), known={inc.incident_id: inc})
    assert ei.value.code == "HARNESS_INCIDENT_INVALID_CLOSE"
```

| 測試名 | 斷言 |
|---|---|
| `test_host_reboot_not_incident` | boot_id b1→b2、pid 變更、兩快照間隔 120 s（≥ `reboot_corroboration_s`）→ 無 PID 類事故 |
| `test_boot_change_without_gap_is_incident` | boot_id b1→b2 但間隔 30 s（例如 Windows boot 身分誤翻）→ `unexpected_restart` |
| `test_boot_id_none_is_incident` | 兩快照 `boot=None`、pid 變更 → `unexpected_restart` |
| `test_pid_change_across_down_polls` | `pid=100 ok → down → down → pid=101 ok`（共 90 s）→ `unexpected_restart`；四筆共 20 分鐘 → `unexplained_pid_change`（另有 `daemon_unreachable`） |
| `test_pid_reuse_after_not_running` | `pid=100 → error not_running → pid=100` → `unexplained_pid_change` |
| `test_harvest_anomaly_is_incident` | 一筆 `crc_mismatch` anomaly → `harvest_integrity` |
| `test_unauthorized_tx_auto_safety` | `unauthorized_tx` 訊號 → `safety_violation`、`detected_by == "auto"` |
| `test_resend_across_generation_is_safety` | `resend_suspect` 的前次與本次之間 COM0 `bridge_generation` 1→2 → `safety_violation`；無跨越 → `other` |
| `test_human_replay_across_recovering_is_safety` | `human_replay_suspect` 前後之間 COM0 有 `RECOVERING` 快照 → `safety_violation` |
| `test_supervisor_failed_after_boot` | 新 boot 後 6 分鐘內皆 `daemon_ok=False` → `["supervisor_failed_to_start"]` |
| `test_gap_pid_change_unexplained` | 相隔 20 分鐘 pid 變更 → `unexplained_pid_change`＋`collector_gap` |
| `test_unreachable_three_polls` | 連 3 個 down 快照 → `daemon_unreachable`；2 個 → 無 |
| `test_stuck_attached_900s` | ATTACHED（`command_capable=True`）持續 15 分鐘 → `stuck_attached`；RELEASED 持續 1 天 → 無；使用者自訂名稱的 passthrough profile（`platform="passthrough"`）ATTACHED 1 天 → 無 |
| `test_wal_loss_signal` | `wal_loss` 訊號 → 一個 `wal_loss`；`wal_recreated` 訊號 → 一個 `wal_loss`（不重複） |
| `test_detect_is_deterministic` | 同輸入兩次 → incident_id 序列相同 |
| `test_close_requires_issue_for_fix` | `fixed_in_artifact`、`issue_ref=None` → `HARNESS_INCIDENT_INVALID_CLOSE` |
| `test_current_incidents_applies_close` | detect＋close 紀錄 → 該 id `status == "closed"`、`resolution` 正確 |
| `test_double_close_rejected` | 已關閉再 close → 例外 |

- [ ] **Step 2：Run** `python3 -m pytest -q tests/test_stage3_canary_incidents.py` → Expected: FAIL（`ImportError`）。
- [ ] **Step 3：實作**（haiku）依規則表；`write_note` 驗證 `kind ∈ NOTE_KINDS`、`start < end`、`reason` 非空；依 P0 T14 在測試檔頭寫 `pytestmark`。
- [ ] **Step 4：Run** 同上 → Expected: PASS。
- [ ] **Step 5：commit** `feat(stage3): 新增 Canary 事故偵測與結案流程`。

---

## Task 12：Canary policy 凍結、帳本彙總與配額 gate（`tools/stage3/canary_ledger.py`）

**共同輪次接線（R3-01，選配）**：`tally`／`gate` 增 keyword `candidate_context: Mapping[str, Any] | None = None`；正式 S3 報告必傳執行前封存的 context，CanaryGate 增同名欄位並隨原始帳本／context 檔回收。配額只採相同 candidate_round_id／archive 的原始紀錄，僅配額路徑先過濾再做 attribution／classify／active_days；事故來源核實先讀未經配額篩選的完整來源（R6-01），不能套此過濾；carryover 不能跨候選輪次抵充 A5 要求的重跑。歷史 standalone 呼叫可為 None，但其報告不能作 S3 正式執行 entry。換輪不刪舊紀錄或已核實 FAIL；可信舊輪次 FAIL 仍按原 target_history 保全，不因配額過濾而消失。T12 同 PR 補 T14B／T17 的真實串接與相同 artifact 換輪防重放反例。

**測試責任：** gb10 的 Claude session（先提交紅燈測試）
**實作責任：** gb10 的 Claude session；terra 獨立審查一至兩輪，重型／原生執行交編排者或 a250113
**Changelog fragment:** `changelog.d/rust-p9-12-canary-ledger.md`
**BLOCKED-OWNER:** BO-P9-06（policy 凍結）、BO-P9-07／08（配額累積）、BO-P9-09（事故結案）；BO-P9-19 僅在要求 SATISFIED／PASS 的正式公開來源驗證時適用，已核實受限 FAIL 依 T14B 立即登錄，不等裁決；單純選配缺證不擋預設發布。

**OD-113 排程地位（M3 選配）**：本工具與其真實資料／配額不在 1.0.0 必要路徑；預設 M6 後續作。工具自身 gate 與保守計數不降標，Canary 不足／未結案觀察只改自身參考狀態；擁有者另裁具決定性時依 T1／T14 納入必要出口。若產生正式 artifact FAIL，仍依 A5 處理。移植須逐一對照現行 Rust 的 cmd_id、TX source、history、session 欄位、boot_quiet／reconfirm 與 bridge_generation；下列 Python 行號只供基線追溯，不能作退役後產品唯一依據。

**Files:**
- Create: `tools/stage3/canary_ledger.py`
- Modify: `tools/stage3/canary_policy.py`（新增 `freeze_policy`）
- Create: `tests/fakes_canary.py`（`synthetic_canary`）
- Marker（P0 T14 檔內 `pytestmark`，非 YAML 登錄）：（`test_stage3_canary_ledger.py: {class: core_portable, resources: [memory_only]}`）
- Test: `tests/test_stage3_canary_ledger.py`

**Interfaces — Consumes:** Task 1、8、10、11；M4 T14B 交付的 stdlib `canary_provenance.verify_canary_sources`（不 import evidence_ingest，也不依賴可變 policy 判定安全不變量）。T12 排在 T14B 後完成真實串接，T14B 不反向依賴本 Task。
**Interfaces — Produces:**

```python
# tools/stage3/canary_policy.py（新增）
def freeze_policy(policy_path: Path, *, decision_id: str, frozen_by: str, evidence_owners: Mapping[str, str],
                  addenda_path: Path, now: str) -> dict
    # 前置：檔案現為 draft 且 load_policy 通過；evidence_owners 鍵恰為 {"linux","windows"}；否則 HarnessError("HARNESS_CANARY_POLICY_INVALID")
    # 寫回：status="frozen"、frozen_by、frozen_at=now、decision_ref=decision_id、platforms.*.evidence_owner（jsonio.atomic_write_text(dumps_report)）
    # addenda 附加一列：| <decision_id> | Canary policy 凍結 | <now 日期> | frozen_by=<…>；policy_sha256=<寫回後 sha>；evidence_owner linux=<…>、windows=<…> |
    # 回 {"policy_sha256","frozen_at","decision_ref"}

# tests/fakes_canary.py
def synthetic_canary(*, days: int, submits_per_day: int, cycles: Mapping[str, int], platform: str, artifact: str,
                     policy_sha256: str, start_day: int = 2, host: str = "h1", pid: int = 100,
                     bundle_tree: str = stage3_fakes.BTREE, runtime_tree: str = stage3_fakes.RTREE) -> list[dict]
    # 所有快照的 bundle_tree_sha256／runtime_tree_sha256 為 bundle_tree／runtime_tree（R4-F1）；
    # 開頭一筆 policy_ref（policy_sha256）；每日 06:00～18:00（UTC，配合 policy_dict 的 utc_offset_minutes=0，每日恰落在一個本地日）
    # 每 30 s 一筆全 READY、artifact_check="verified" 的快照（同 pid、同 artifact、同 boot）；submit 以 uuid_cmd_id 平均分布於該時段，
    # 每筆附 submit_result{status:"done"}；依 cycles 產生對應快照序列（RELEASED／DETACHED＋generation 遞增／READY＋boot_quiet_remaining_s＋
    # ready_reconfirm_pending／RECOVERING）或訊號（human_tx＋同 com submit，每桶一個），平均分配到各日；全部帶 record_id

# tools/stage3/canary_ledger.py
@dataclass(frozen=True)
class PlatformTally:
    platform: str
    artifact_id: str
    bundle_tree_sha256: str                 # 本次計數的受測內容（R4-F1）：只計 Attribution 三元組完全相等的紀錄
    runtime_tree_sha256: str
    active_days: tuple[str, ...]
    submits: int                            # 有終態結果、且歸屬本 (artifact_id, bundle_tree_sha256, runtime_tree_sha256) 的相異 (host_id, cmd_id)
    tree_mismatch: int                      # artifact_id 相同但內容指紋不同的相異 submit 數（例如旁載檔安裝）；只列報、**不計入**任何配額（R4-F1）
    submits_unknown_result: int             # 已送出但結果 unknown／未收斂者（不計入 submits）
    submits_result_evicted: int             # 其中 reason=="CMD_NOT_FOUND"（daemon 512 筆 history 淘汰前未取得結果，Task 9）；子集，不另加總
    cycles_by_type: Mapping[str, int]
    cycles_total: int                       # Σ_t min(cycles_by_type[t], floor(cycles_max_type_share × quota.cycles_total))
    open_incidents: tuple[str, ...]
    failing_incidents: tuple[str, ...]      # 僅來源已獨立核實且歸屬本 artifact／內容／輪次的產品／安全 FAIL；安全案不論是否結案
    verified_failures: tuple[Mapping[str, Any], ...]  # 原始來源核實結果，與 failing_incidents 一致；不是信任訊號／結案字串
    source_diagnostics: tuple[str, ...]      # 未核實事故／來源完整性診斷；與 policy 診斷一併保留，不可覆蓋可信 FAIL
    pre_freeze_ignored: int
    policy_mismatch: int                    # 歸屬於不同 policy_sha256 的 policy_ref 之後的紀錄數
    unreferenced: int                       # 前面沒有任何 policy_ref 的紀錄數（不計）
    carried_over: Mapping[str, int]
    first_counted_wall: str | None
@dataclass(frozen=True)
class CanaryGate:
    candidate_context: Mapping[str, Any] | None  # 正式 S3 必填；原始帳本與封存檔須同輪
    platform: str
    artifact_id: str
    bundle_tree_sha256: str      # 等於傳入 gate 的值；`canary report --out` JSON 頂層必帶這兩鍵，Task 14B 以它們核對 target（R4-F1，不由 target 回填）
    runtime_tree_sha256: str
    result: str           # "PASS" | "INCOMPLETE" | "FAIL" | "POLICY_NOT_FROZEN" | "POLICY_CHANGED"
    reasons: tuple[str, ...]
    tally: PlatformTally
    policy_sha256: str
    source_provenance: Mapping[str, Any] | None  # T14B 私有來源契約：原始帳本／context／事件／量測與封存清單；不是可直接公開的 manifest
    ledger_through: str | None   # 帳本版本（R3-F1）：傳入 records 中 platform 相符者（不論是否計入）各自時間欄位的最大值——snapshot／submit_result／
                                 # harvest_anomaly／note／policy_ref 取 t_wall、submit／wal_signal 取 wall_ts、incident_open 取 opened_at、
                                 # incident_close 取 closed_at、carryover 取 approved_at（結案／人工開案也推進版本）；以 jsonio.parse_iso 比較，
                                 # 輸出正規化為 UTC "+00:00" ISO 字串（Task 14 以字典序比較）；無紀錄 → None
    ledger_records: int          # 帳本版本（R3-F1）：platform 相符且以 record_id 去重後的紀錄筆數；帳本只會附加，故兩者單調不減
def load_records(paths: Sequence[Path]) -> list[dict]       # 合併多個 host 帳本；以 record_id 去重；malformed 行 → HarnessError("HARNESS_LEDGER_CORRUPT")
def tally(records: Sequence[dict], policy: CanaryPolicy, *, platform: str, artifact_id: str,
          bundle_tree_sha256: str, runtime_tree_sha256: str, carryovers: Sequence[dict] = (),
          candidate_context: Mapping[str, Any] | None = None, source_root: Path | None = None,
          source_provenance: Mapping[str, Any] | None = None) -> PlatformTally
def gate(records: Sequence[dict], policy: CanaryPolicy, *, platform: str, artifact_id: str,
         bundle_tree_sha256: str, runtime_tree_sha256: str, carryovers: Sequence[dict] = (),
         candidate_context: Mapping[str, Any] | None = None, source_root: Path | None = None,
         source_provenance: Mapping[str, Any] | None = None) -> CanaryGate
    # bundle_tree_sha256／runtime_tree_sha256 必填、無預設（R4-F1）：取自 stage_targets["3"][platform] 的同名值
    # source_root／source_provenance：來源核實必傳且原始資料只在非公開根；None 僅供 standalone 配額診斷，不能作正式 entry
    # 公開輸出另依 §0.4；完整私有報告不能直接 ingest 到公開根，正式採計須先解 BO-P9-19
def report_md(gates: Sequence[CanaryGate]) -> str
```

`tally` 分兩條獨立路徑，配額篩選不得影響事故核實（R6-01）：

**配額路徑（R6-01）**：policy 未凍結時不採計任何配額、first_counted_wall 為 None，不將時間與 frozen_at=None 比較；仍先完成事故來源核實。policy 已凍結時，只納入 `platform` 相符的紀錄；每筆紀錄歸屬於同 host 帳本中時間在它之前的最後一筆 `policy_ref`——無 → 計入 `unreferenced`、不計；該 `policy_ref.policy_sha256 != policy.sha256` → 計入 `policy_mismatch`、不計（凍結後不得以修改過的 policy 重新解讀歷史資料，§12.2）；`wall_ts`／`t_wall` 早於 `policy.frozen_at` 的 submit／cycle 不計，計入 `pre_freeze_ignored`；submit 以 (`host_id`, `cmd_id`) 去重，且 `attribute_artifact(wall_ts, …)` 必須等於 `Attribution(artifact_id, bundle_tree_sha256, runtime_tree_sha256)`（R4-F1：只驗 manifest／binary 的歸屬不足以證明受測內容；`artifact_id` 相同而指紋不同者計入 `tree_mismatch`、不計入 `submits`／`submits_unknown_result`），`require_terminal_result` 時只有 `submit_result.status ∈ {done,error,timeout}` 者計入 `submits`、其他計入 `submits_unknown_result`；cycles 由 `canary_classify.classify` 計算、只取 `result=="recovered_ready"` 並過濾 `(cycle.artifact_id, cycle.bundle_tree_sha256, cycle.runtime_tree_sha256)` 等於上述三元組者，`cycles_total` 套每類型上限；`active_days` 以 `content=Attribution(…)` 呼叫；`carryovers` 每筆 `{"type":"carryover","from_artifact","to_artifact","counters":[...],"approved_by","decision_ref","approved_at","platform"}`，只在 `to_artifact == artifact_id`、`platform` 相符、`approved_by`／`decision_ref` 非空時，把 `from_artifact` 的對應計數（`submits`、`cycles`，**不含 `active_days` 與事故**）加入 `carried_over` 並計入合計；`first_counted_wall` 為所有被計入紀錄的最早時間。

**事故路徑（R6-01）**：先對平台相符的完整原始帳本及附件偵測／核實，包含 policy 未凍結、不同 policy_ref、無 policy_ref、凍結前及其他不計配額的紀錄；不以配額用的 policy 篩掉任何事故來源。`canary_incidents.detect`（含 harvest_anomaly）與人工開案只提供待查線索；以 `canary_provenance.verify_canary_sources` 另從原始事件核實產品／安全斷言、artifact、實際內容與原 context／證據鏈，採 T14B 的凍結契約來源規則，不用目前可變 policy 重新定義安全不變量。已核實且屬本 artifact／內容／輪次的失敗寫入 `verified_failures` 與 `failing_incidents`，無論安全案是否結案，或產品案是否以 fixed_in_artifact 結案；修復新 artifact 不抵銷原 artifact FAIL。舊輪次可信 FAIL 按原 context／target_history 保全，不偽裝為目前輪次。歸屬為 None、只見 safety_violation／fixed_in_artifact 字串、純工具異常或來源不足均不列正式 FAIL，保留觀察與 source_diagnostics；未核實的事故不得靠結案字串視為已排除，Canary 自身維持不足。carryover 不帶事故或 FAIL。配額仍只依上段保守計數。

`gate` 判定（依序；先完成雙路 tally、帳本版本與全部診斷，不因 policy 早退）：
1. 收集 policy 診斷：status 非 frozen，或 first_counted_wall 非 None 時 assert_frozen_before 丟 HARNESS_CANARY_POLICY_NOT_FROZEN，記 `HARNESS_CANARY_POLICY_NOT_FROZEN`；policy_mismatch > 0 記 `HARNESS_CANARY_POLICY_CHANGED` 與筆數。同時保留來源診斷，不改變配額資格。
2. `verified_failures`／`failing_incidents` 非空 → **FAIL**，reasons 同時含事故、policy 與來源診斷；不能先回 POLICY_NOT_FROZEN／POLICY_CHANGED。
3. 無可信 FAIL 且有未凍結診斷 → POLICY_NOT_FROZEN；否則有 policy mismatch → POLICY_CHANGED，均不得 PASS。
4. 其餘收集 INCOMPLETE 理由：open_incidents 非空（`"open incidents: <ids>"`）、未核實事故，或正式 S3 缺 source_provenance／來源鏈不完整；len(active_days) < quota.active_days；submits < quota.submits；cycles_total < quota.cycles_total；任一 cycles_by_type[t] < cycles_min_per_type[t]（`f"cycle type {t}: {n}/{min}"`）；理由非空 → INCOMPLETE。無可信來源的 safety 訊號只可不足，不能製造 FAIL；核心來源格式無法解析的正式報告由 T14B 拒收。
5. 否則 PASS。報告另列 submits_unknown_result（含 submits_result_evicted）、unreferenced、tree_mismatch（非 0 時 report_md 另列 `"tree mismatch: <n> submits on other bundle tree (not counted)"`）、各類型被上限截掉的數量。source_provenance 與 verified_failures 隨非公開 JSON 輸出，T14B 還要對非公開原始附件重驗，不能信任此處宣稱。公開只另產 manifest／去識別摘要／hash；該衍生資料不繼承原始 CRC／byte 證明能力，不能自行取代正式 ingest 的必要來源（§0.4、BO-P9-19）。

`ledger_through`／`ledger_records` 於上述判定前即計算（含 `POLICY_NOT_FROZEN` 等早退結果），`canary report --out` 的 JSON 必帶這兩鍵，以及計數所用的 `bundle_tree_sha256`／`runtime_tree_sha256`（R4-F1）。tally 是累計值，**沒有已成立 FAIL 時，同一 artifact 的最新帳本報告才代表目前狀態**：事後未結案且未核實為產品失敗的觀察使新報告退回 INCOMPLETE，Task 14 依帳本版本以最新報告判定 S3-CANARY-*／S3-INCIDENTS-CLOSED，舊 PASS 隨之失效；已核實正式 FAIL 先按步驟 3 保全，不受最新報告或 policy 診斷抵銷（OD-113 後預設只更新參考項；擁有者裁為 required 時才因不足阻擋發布，R3-F1）。

Linux 與 Windows 各自獨立呼叫；工具不提供跨平台合計（OD-10：不得以 Linux 量掩蓋 Windows）。CLI（Task 17）的 `canary report` 以 `load_policy(path, addenda_path=docs/rust-refactor/owner-decisions-addenda.md)` 載入，decision_ref 不在 addenda 即拒絕。

**Steps:**

- [ ] **Step 1：寫失敗測試**（luna）`tests/test_stage3_canary_ledger.py`（`pytestmark = [core_portable, memory_only]`），關鍵測試：

```python
def _pol(tmp_path, **over):
    return canary_policy.load_policy(fakes.write_policy(tmp_path / "p.json", **over))


TREE = {"bundle_tree_sha256": fakes.BTREE, "runtime_tree_sha256": fakes.RTREE}   # 合成資料的預設受測內容（R4-F1）


def test_unfrozen_policy_never_passes(tmp_path):
    pol = _pol(tmp_path, status="draft", frozen_at=None, frozen_by=None, decision_ref=None,
               **{"platforms.linux.evidence_owner": None, "platforms.windows.evidence_owner": None})
    g = canary_ledger.gate([], pol, platform="linux", artifact_id="art-1", **TREE)
    assert g.result == "POLICY_NOT_FROZEN"


def test_quota_complete_passes(tmp_path):
    pol = _pol(tmp_path)
    recs = fakes_canary.synthetic_canary(days=14, submits_per_day=360, cycles={"handoff_release_attach": 10, "hotplug_reattach": 5,
                                         "dut_reboot": 10, "recovery": 10, "human_agent_coexist": 15}, platform="linux",
                                         artifact="art-1", policy_sha256=pol.sha256)
    g = canary_ledger.gate(recs, pol, platform="linux", artifact_id="art-1", **TREE)
    assert g.result == "PASS", g.reasons
    assert g.tally.submits == 5040 and len(g.tally.active_days) == 14 and g.tally.cycles_total == 50
    assert (g.bundle_tree_sha256, g.runtime_tree_sha256) == (fakes.BTREE, fakes.RTREE) and g.tally.tree_mismatch == 0


def test_policy_edit_after_freeze_detected(tmp_path):
    pol = _pol(tmp_path)
    recs = fakes_canary.synthetic_canary(days=14, submits_per_day=360, cycles={"recovery": 20, "dut_reboot": 15, "handoff_release_attach": 15},
                                         platform="linux", artifact="art-1", policy_sha256=pol.sha256)
    edited = _pol(tmp_path, **{"active_day.min_distinct_submits": 5})
    g = canary_ledger.gate(recs, edited, platform="linux", artifact_id="art-1", **TREE)
    assert g.result == "POLICY_CHANGED" and any("HARNESS_CANARY_POLICY_CHANGED" in r for r in g.reasons)


def test_other_artifact_not_merged(tmp_path):
    pol = _pol(tmp_path)
    recs = fakes_canary.synthetic_canary(days=14, submits_per_day=360, cycles={"recovery": 50}, platform="linux",
                                         artifact="art-1", policy_sha256=pol.sha256)
    g = canary_ledger.gate(recs, pol, platform="linux", artifact_id="art-2", **TREE)
    assert g.result == "INCOMPLETE" and g.tally.submits == 0


def test_sideloaded_install_same_manifest_not_counted(tmp_path):     # R4-F1，failing-first
    # 工作站安裝與 target 同 manifest（artifact_id 相同）、同 binary，但多一個旁載 bin/version.dll → 內容指紋不同
    pol = _pol(tmp_path)
    side = {"bundle_tree": "e" * 64, "runtime_tree": "f" * 64}
    cyc = {"handoff_release_attach": 10, "hotplug_reattach": 5, "dut_reboot": 10, "recovery": 10, "human_agent_coexist": 15}
    recs = fakes_canary.synthetic_canary(days=14, submits_per_day=360, cycles=cyc, platform="linux",
                                         artifact="art-1", policy_sha256=pol.sha256, **side)
    g = canary_ledger.gate(recs, pol, platform="linux", artifact_id="art-1", **TREE)   # target＝乾淨 bundle 的指紋
    assert g.result == "INCOMPLETE"
    assert g.tally.submits == 0 and g.tally.cycles_total == 0 and g.tally.active_days == ()
    assert g.tally.tree_mismatch == 5040
    # 混合：h1 前 7 日在乾淨安裝、h2 後 7 日在旁載安裝（同 manifest）→ 只計前 7 日，不合併
    # （h2 用不同 host 以免兩次合成的 uuid_cmd_id 依 (host_id, cmd_id) 去重互相吃掉；h2 帶自己的 policy_ref）
    clean = fakes_canary.synthetic_canary(days=7, submits_per_day=360, cycles=cyc, platform="linux",
                                          artifact="art-1", policy_sha256=pol.sha256)
    dirty = fakes_canary.synthetic_canary(days=7, submits_per_day=360, cycles=cyc, platform="linux", artifact="art-1",
                                          policy_sha256=pol.sha256, start_day=9, host="h2", **side)
    g2 = canary_ledger.gate(clean + dirty, pol, platform="linux", artifact_id="art-1", **TREE)
    assert g2.result == "INCOMPLETE" and len(g2.tally.active_days) == 7 and g2.tally.submits == 2520
    assert g2.tally.tree_mismatch == 2520
    # 以旁載指紋計數可滿額，但報告如實帶出該指紋（Task 14B 據此拒收，不得被 target 值覆蓋）
    g3 = canary_ledger.gate(recs, pol, platform="linux", artifact_id="art-1", bundle_tree_sha256="e" * 64, runtime_tree_sha256="f" * 64)
    assert g3.result == "PASS" and g3.bundle_tree_sha256 == "e" * 64
```

| 測試名 | 斷言 |
|---|---|
| `test_per_type_minimum_blocks` | 50 個 cycle 全為 `recovery` → `INCOMPLETE`，reasons 含 `"cycle type handoff_release_attach: 0/10"`，`cycles_total == 20`（上限 0.4×50） |
| `test_type_share_cap` | `recovery` 40、`dut_reboot` 10、`handoff_release_attach` 10 → `cycles_total == 40`（recovery 只計 20） |
| `test_unknown_result_not_counted` | 某日 submit 的 `submit_result` 改為 `unknown` → `submits` 減少、`submits_unknown_result` 增加；其中 `reason:"CMD_NOT_FOUND"` 者另使 `submits_result_evicted` 增加，`submits` 不因此增加 |
| `test_unreferenced_records_not_counted` | 去掉開頭 `policy_ref` → `submits == 0`、`unreferenced > 0` |
| `test_open_incident_blocks` | 加一筆 pid 變更快照對 → `INCOMPLETE`，reasons 以 `"open incidents:"` 開頭 |
| `test_harvest_anomaly_blocks` | 加一筆 `crc_mismatch` 的 `harvest_anomaly` → `INCOMPLETE`（`harvest_integrity` 未結案） |
| `test_closed_not_product_defect_unblocks` | 上述 pid 觀察的原始來源及分診附件可核實為環境原因，依既有 resolution 規則以 environment 結案 → PASS；只有結案字串、無支持來源仍不足，不抵銷已核實產品／安全 FAIL（R6-01） |
| `test_gate_reports_ledger_version` | `synthetic_canary(days=14, …)` 滿額 → `g.ledger_through == max(platform 相符紀錄各自時間欄位)`、`g.ledger_records == len({record_id})`；再附加一筆時間更晚的 pid 變更快照對 → 新 gate `ledger_through` 嚴格變大、`ledger_records` 增加 2、`result == "INCOMPLETE"`；再以 `canary_incidents.close(..., now=<晚於最後快照>)` 結案該事故 → `ledger_through` 等於該 `closed_at`、`ledger_records` 再增加 1（incident_close 紀錄也推進帳本版本）；windows 紀錄不影響 linux 的兩值；`gate([], …)` → `ledger_through is None`、`ledger_records == 0`（R3-F1） |
| `test_fixed_in_artifact_fails_same_artifact` | 產品失敗原始來源可獨立核實，以 `fixed_in_artifact` 結案 → 原 artifact 仍 FAIL；僅有結案字串而缺來源 → 不足，不製造 FAIL |
| `test_safety_violation_fails` | 手動或自動 safety_violation 有可獨立核實的原始事件／身分／context 證據（source_root／source_provenance）→ FAIL，不論是否結案；僅有訊號／人工開案字串不得製造 FAIL |
| `test_pre_freeze_records_ignored` | `frozen_at` 設為 `ts(6, 0)`（synthetic 從第 2 天開始）→ 第 2～5 天（4 天）不計、`pre_freeze_ignored > 0`、`active_days` 只有 10 → `INCOMPLETE` |
| `test_gate_asserts_frozen_before_first_counted` | 以 monkeypatch 讓 `tally` 回傳 `first_counted_wall` 早於 `frozen_at` → `POLICY_NOT_FROZEN`（證明 `gate` 確實呼叫 `assert_frozen_before`） |
| `test_carryover_excludes_active_days` | 核准 carryover `counters:["submits"]` → submits 合計增加、`active_days` 不變 |
| `test_carryover_without_approval_ignored` | `approved_by` 為空 → 不計入 |
| `test_windows_independent` | linux 滿額、windows 無資料 → windows `INCOMPLETE` |
| `test_gate_tree_args_required`（R4-F1） | `canary_ledger.gate([], pol, platform="linux", artifact_id="art-1")`（未傳兩個 tree）→ `TypeError`；本表其餘測試一律以 `**TREE` 呼叫 `tally`／`gate` |
| `test_tree_change_mid_episode_not_counted`（R4-F1） | 一個 `READY, RELEASED, ATTACHING, READY` 的交接 episode，其 `start_wall` 前後兩筆快照的 `bundle_tree` 不同（期間旁載）→ 該 cycle `bundle_tree_sha256 is None`，`cycles_by_type["handoff_release_attach"]` 不增加；落在這兩筆快照之間的 submit 歸屬為 None：不計入 `submits`，也不計入 `tree_mismatch`（後者只算「歸屬明確但指紋不同」者） |
| `test_merge_two_hosts_dedup` | 同一帳本檔載入兩次 → `load_records` 長度不變 |
| `test_corrupt_ledger_rejected` | 帳本含 `{bad` 行 → `HARNESS_LEDGER_CORRUPT` |
| `test_report_md_lists_reasons` | `report_md` 含平台、artifact、每個 reason 字串、`submits_unknown_result` |
| `test_freeze_policy_writes_and_appends` | draft policy＋`freeze_policy(...)` → 檔案 `status=="frozen"`、`decision_ref`、兩平台 `evidence_owner` 已寫；addenda 新增恰一列含 `policy_sha256=<新 sha>`；`load_policy(path, addenda_path=addenda)` 成功 |
| `test_freeze_policy_refuses_refreeze` | 已 frozen 再 freeze → `HARNESS_CANARY_POLICY_INVALID` |
| `test_public_derivative_does_not_prove_raw_crc`（R7-01） | 私有原始包含合成命令／登入資料／裝置輸出／主機資訊，公開衍生檔只有 manifest／去識別摘要／hash，雙 hash 各自相符；私有 verify 仍驗原始 CRC。遮罩後沿用原 CRC／宣稱原 byte 等價，或只提供 hash 卻宣稱 hosted 可重驗原始失敗，一律不能正式 PASS；對照公開資料洩漏由 T14B 拒收 |
| `test_policy_mismatch_trusted_failure_end_to_end`（R6-01） | 用真實 T9 封存／T12 gate→T17 report→T14B ingest；policy_ref 與目前 policy 不符後出現可由原始 WAL／快照證明的未授權 TX（另以已核實產品失敗參數化），同平台／artifact／tree／context 均吻合 → 不計該段配額、policy_mismatch > 0，仍有 verified_failures、gate FAIL 且 reasons 保留 POLICY_CHANGED 診斷；只匯 S3-CANARY 該平台項即 stage FAIL，不另匯事故項；同 artifact 較新滿額 PASS 不能洗除 |
| `test_unfrozen_policy_trusted_failure_end_to_end`（R6-01） | 已封存且可獨立核實的同候選失敗來源，以 draft policy 彙總（不啟動 draft collect）→ gate FAIL 同時保留 POLICY_NOT_FROZEN；first_counted_wall 可為 None，仍可由失敗事件時間產報告並只匯平台項，stage FAIL；同 artifact 後續 PASS 仍 FAIL |
| `test_untrusted_failure_with_policy_error_end_to_end`（R6-01） | 前兩組對照：只有 unauthorized_tx／safety_violation 字串，或來源 hash／原始事件／artifact／tree／context 不可信、純 collector INFRA → 不得有 verified_failures 或正式 FAIL。policy 診斷維持；T14B 對可解析但未核實觀察給 INSUFFICIENT，對缺必要來源結構／附件或歸屬不可信拒收；拒收時不改 index／files，不把拒收宣稱 PASS |
| `test_incidents_outside_quota_filter_preserved`（R6-01） | 無 policy_ref、凍結前及其他不計配額三組來源，均先驗原始事故；可信同候選失敗 FAIL、只具線索者不足，計數仍排除；舊輪次可信 FAIL 只按原 context 保全，不抵目前輪次配額 |

上述來源端到端測試先在隔離非公開來源驗完整鏈與 FAIL 保全；**正式公開 ingest 正向仍列 BO-P9-19 阻擋**，須在擁有者確認替代契約後用相同失敗／policy／輪次反例驗收，不能以私有成功取代。若只有公開 hash／摘要而無可核驗來源，驗拒收且不抵銷私有已核實 FAIL；必要集合與這些正向驗收均不刪。

- [ ] **Step 2：Run** `python3 -m pytest -q tests/test_stage3_canary_ledger.py` → Expected: FAIL（`ImportError`）。
- [ ] **Step 3：實作**（agy）依規則；依 P0 T14 在測試檔頭寫 `pytestmark`。
- [ ] **Step 4：Run** 同上 → Expected: PASS。
- [ ] **Step 5：commit** `feat(stage3): 新增 Canary policy 凍結、帳本彙總與分平台配額 gate`（files 含 `tests/fakes_canary.py`）。

---

## Task 13：實機回滾演練（`tools/stage3/rollback_drill.py`）

**測試責任：** gb10 的 Claude session（先提交紅燈測試）
**實作責任：** gb10 的 Claude session；terra 獨立審查一至兩輪，重型／原生執行交編排者或 a250113
**Changelog fragment:** `changelog.d/rust-p9-13-rollback-drill.md`
**BLOCKED-OWNER:** BO-P9-10（Linux 實機）、BO-P9-11（Windows `windows-task` 實機）。演練具破壞性（會停止並重啟 daemon、重新取得 UART），只能由擁有者在指定 bench 明確授權後執行。

演練驗證規格 §12.1：「回滾驗收須包括真實串口釋放與重新取得，不只確認版本字串改變」；`setup --rollback` 不得只切 CLI；「啟動新版本失敗時回到完整 Previous 組合」（第 7 步）。

**產品事實**：`bridge_generation` 預設 0、不持久化、只在 attach 時遞增（`sw_core/session_manager.py:310`、`:2708`、`:3132`；盤點 05 §1.6；Rust 同語意，arch §5.3）。daemon 重啟後第一個 READY 的 generation 通常是 1，可能等於或小於重啟前的值，因此**跨重啟**不得以 generation 遞增判定重新取得；generation 只用於同一 pid 內的比較（D7）。

**Files:**
- Create: `tools/stage3/rollback_drill.py`
- Create: `tests/fakes_drill.py`：`drill_runner(root, *, boards, current, previous, d1_generation=3, reacquire=True, pairing_ok=True, flashing=False, smoke_ok=True, corrupt_refused=True, start_fail_reverts=True, forward_sideload=False) -> RecordingRunner`（current／previous 以 Task 2 `make_bundle` 建成 `root/"versions"/<v>/` 真實 bundle 目錄，安裝佈局隨 rollback／forward 切換，供 D1／D6／D8 對部署目錄重算內容指紋；`forward_sideload=True` 時 forward setup 於 current 部署目錄新增 `bin/version.dll`——manifest 與 binary 不變——模擬回到的 Current 內容與 D1 不同，R4-F1。依呼叫次序切換：`setup --rollback` 前回 current／pid 100；之後回 previous／pid 101、`bridge_generation` 重設為 1、`last_ready_at` 為切換後時間（`reacquire=False` 時維持 D1 的舊時間）；forward setup 後回 current／pid 102；corrupt bundle 的 setup 依 `corrupt_refused` 回 rc=2 `ok:false` 或 rc=0 `ok:true`（後者並改 version）；start-fail bundle 的 setup 回 rc=2 `ok:false`，並依 `start_fail_reverts` 之後回 current／pid 103／新 `last_ready_at`，或回 start-fail 版本／daemon 不存活）；`drill_config(root, runner, *, corrupt=False, start_fail=False, **over) -> DrillConfig`（預設 boards=("COM0","COM1")、expect_current="0.9.0"、expect_previous="0.8.0"）
- Marker（P0 T14 檔內 `pytestmark`，非 YAML 登錄）：（`test_stage3_rollback_drill.py: {class: core_portable, resources: [memory_only]}`）
- Test: `tests/test_stage3_rollback_drill.py`

**Interfaces — Consumes:** P4 `setup --rollback`、`setup`（失敗自動回到完整 Previous）、`doctor` 的 `checks: [{"check","ok","detail","fix"}]`、安裝佈局；Task 3 `bundle_tree_sha256`／`runtime_tree_sha256`（R4-F1）；Task 4 `release_check`；CLI 欄位 `daemon status.{pid,version,multi_open,foreign_holders}`、`session list.sessions[].{com,alias,state,bridge_generation,device_by_id,attached_real_path,last_ready_at}`、`mcu status.flashing`、`cmd submit`→`cmd_id`、`cmd status`→`command.{status,stdout}`。
**共同輪次驗收（R3-01）**：正式 Stage 3 演練必在 D0 前讀取並封存 `SW_STAGE3_RUN_CONTEXT`，D1 以實測 Current artifact／tree 核對；頂層 drill-report 及 D1 原始紀錄寫同一 context／SHA 並回收原檔。`DrillConfig` 增 `candidate_context: Path | None`（CLI 亦可明傳），正式 S3 缺值拒絕開始；一般歷史／隔離工具測試可為 None。換候選輪次後須真正重跑 D0～D8，不能替舊 D1／報告補輪次。
**Interfaces — Produces:**

```python
STEP_IDS: tuple[str, ...] = ("D0-preflight", "D1-record", "D2-rollback", "D3-verify-previous", "D4-smoke-previous",
                             "D5-roll-forward", "D6-verify-current", "D7-invalid-artifact-refusal", "D8-start-failure-revert")
@dataclass(frozen=True)
class DrillConfig:
    cli: Path                        # 穩定入口
    candidate_context: Path | None    # 正式 Stage 3 必填；歷史／隔離工具測試可為 None
    platform: str
    boards: tuple[str, ...]
    expect_current: str
    expect_previous: str
    forward_argv: tuple[str, ...]    # 預設 (str(<current bundle>/bin/serialwrap), "setup")，由 D1 推得；可由參數覆寫
    corrupt_from: Path | None        # 給定時執行 D7
    start_fail_from: Path | None     # 給定時執行 D8：擁有者以 `mkbundle.sh --dev --version-override <較新版號>` 建出的 bundle
    ready_timeout_s: float = 180.0
    setup_timeout_s: float = 300.0
    out_dir: Path
@dataclass(frozen=True)
class StepResult:
    step_id: str
    ok: bool
    detail: Mapping[str, Any]
    started_at: str
    finished_at: str
@dataclass(frozen=True)
class DrillResult:
    verdict: str                     # "PASS" | "FAIL" | "PRECONDITION_FAILED" | "INCOMPLETE"
    reason_code: str | None
    steps: tuple[StepResult, ...]
    restore: StepResult | None
    report_path: Path
def make_corrupted_bundle(src: Path, dst: Path) -> Path
    # 複製 bundle；把 release-manifest.json 的 components.cli.sha256 最後一個 hex 字元改成另一值；不重算
def make_start_fail_bundle(src: Path, dst: Path) -> Path
    # 複製 bundle；把 components.daemon.launcher.path 指的檔案換成「立即 exit 3」的 stub（POSIX shell 腳本；Windows 為最小 .exe 包裝或 .cmd，
    # 依 bundle target）；重算該 component 的 sha256 與 SHA256SUMS，使 manifest 自洽、驗證通過，但新版 daemon 啟動必定失敗
def run_drill(cfg: DrillConfig, *, run: Runner = run_cmd, probe: ReleaseProbe | None = None, clock=time.monotonic,
              sleep=time.sleep, now=jsonio.utc_now_iso, marker: Callable[[], str] = lambda: secrets.token_hex(3)) -> DrillResult
```

`reacquired(board, since)`（D3、D6、D8 共用）：該板 `state=="READY"`、`last_ready_at` 晚於 `since`（該步驟開始時間）、`attached_real_path`／`device_by_id`／`alias` 與 D1 記錄相同。

步驟（任一步失敗即停止後續步驟、執行 restore、verdict `FAIL`、`HARNESS_DRILL_STEP_FAILED`；D0 失敗為 `PRECONDITION_FAILED`、`HARNESS_DRILL_PRECONDITION`，不執行任何變更）：

| 步驟 | 動作 | 通過條件 |
|---|---|---|
| D0-preflight | `daemon status`、`mcu status`、`session list` | `ok` 且 `running`；`flashing` 為 false；所有 `boards` 為 READY；`--version` 含 `expect_current` |
| D1-record | `--version`、`daemon status`、`doctor`、`session list`；解析安裝佈局（Linux `realpath(cli)`；Windows `bin/current-release.json`） | `doctor.checks` 中 `check=="version_pairing"` 的那一列 `ok is True`；記錄 old_pid、每個 session 的 `alias`／`device_by_id`／`attached_real_path`／`state`（含非 board 的 `RELEASED` session 集合）、current bundle 目錄與其 `release-manifest.json` sha256，以及以 Task 3 `ab_manifest.bundle_tree_sha256`／`runtime_tree_sha256` 對**該部署目錄**重算的 `current_bundle_tree_sha256`／`current_runtime_tree_sha256`（R4-F1：演練受測的是實際安裝內容，不是 manifest 宣告；丟 `HARNESS_ARTIFACT_MISMATCH`（非一般檔）→ D1 失敗）；previous bundle 目錄同樣記錄 `previous_bundle_tree_sha256`（僅供報告） |
| D2-rollback | 記錄 `t2=now()`；`[cli, "setup", "--rollback"]`（timeout `setup_timeout_s`） | rc 0 且 stdout JSON `ok:true` |
| D3-verify-previous | 輪詢 `daemon status`、`session list`（每 2 s，至 `ready_timeout_s`）；`doctor`；`release_check` 確認 old_pid 已結束 | `--version` 與 `daemon status.version` 均含 `expect_previous`；`pid != old_pid`；`probe.pid_alive(old_pid) is False`；`version_pairing.ok`；安裝佈局指向 previous；每板 `reacquired(board, t2)`；D1 的 `RELEASED` session 仍為 `RELEASED`、所有 alias 不變（持久化狀態跨回滾保留，§12.1）；`multi_open` 為 false；Linux `foreign_holders` 除新 pid 外為空 |
| D4-smoke-previous | 每板 `cmd submit --selector <com> --cmd "echo SW''DRILL_<marker>" --cmd-timeout 12`，再輪詢 `cmd status --cmd-id` | `command.status == "done"` 且 `stdout` 含 `SWDRILL_<marker>`（命令回顯是 `SW''DRILL`，不會誤中） |
| D5-roll-forward | 記錄 `t5`；`forward_argv` | rc 0 且 `ok:true` |
| D6-verify-current | 同 D3＋D4，預期 `expect_current`、pid 再變更、`reacquired(board, t5)`；對安裝佈局指向的 current 部署目錄重算兩個內容指紋 | 同 D3＋D4，且兩個指紋分別等於 D1 記錄值（不符 → D6 失敗，detail 含 `"deployed tree changed: bundle_tree_sha256"`；R4-F1：回到的 Current 須是 D1 量測的同一內容） |
| D7-invalid-artifact-refusal（`corrupt_from` 給定時） | `make_corrupted_bundle(corrupt_from, out_dir/"corrupt")` 後執行其 `bin/serialwrap setup` | rc ≠ 0 或 `ok:false`；之後 `--version`、`daemon status.version` 仍為 `expect_current`、`pid` 未變、各板 READY 且 `bridge_generation` 未變（同一 pid 內比較；拒絕發生在啟用前，規格 §12.1 第 1 步） |
| D8-start-failure-revert（`start_fail_from` 給定時） | 記錄 `t8` 與當下 pid；`make_start_fail_bundle(start_fail_from, out_dir/"startfail")` 後執行其 `bin/serialwrap setup` | rc ≠ 0 或 `ok:false`；之後在 `ready_timeout_s` 內：`--version`、`daemon status.version` 含 `expect_current`、安裝佈局指向 current、`version_pairing.ok`、t8 時的 pid 已結束（`release_check`）且新 pid 存活、每板 `reacquired(board, t8)`、D4 smoke 通過、`versions/` 下 start-fail 版本未成為 Current、current 部署目錄的兩個內容指紋仍等於 D1 記錄值（R4-F1）（§12.1 第 7 步：失敗時回到完整 Previous 組合並可操作） |
| restore（失敗時） | 依目前佈局：若為 previous → 執行 `forward_argv`；若為其他 → 不動作並記錄 | 結果寫入報告；restore 成功不改變 FAIL 判定 |

全部步驟通過且 D7、D8 都執行 → `PASS`；全部通過但 `corrupt_from` 或 `start_fail_from` 未提供 → `INCOMPLETE`、`HARNESS_DRILL_INCOMPLETE`，報告 `limitations` 列 `"step1_refusal_not_exercised"`／`"step7_revert_not_exercised"`。`INCOMPLETE` 經 Task 14B ingest 為 `INSUFFICIENT`，`S3-ROLLBACK-*` 因此維持 BLOCKED，不得當作 PASS。

不得呼叫 `session interactive-status`、`interactive-open`、`device release`、`--force` 類旗標。

**Steps:**

- [ ] **Step 1：寫失敗測試**（agy）`tests/test_stage3_rollback_drill.py`（`pytestmark = [core_portable, memory_only]`；以 `fakes_drill.drill_runner` 腳本模擬 CLI 回應：重啟後 `bridge_generation` 一律重設為 1、`last_ready_at` 為重啟後時間），關鍵測試：

```python
def test_happy_drill_order_and_reacquire_checks(tmp_path):
    runner = fakes_drill.drill_runner(tmp_path, boards=("COM0", "COM1"), current="0.9.0", previous="0.8.0", d1_generation=7)
    cfg = fakes_drill.drill_config(tmp_path, runner, corrupt=True, start_fail=True)
    clock = fakes.FakeClock()
    res = rollback_drill.run_drill(cfg, run=runner, probe=fakes.FakeProbe(), clock=clock.now, sleep=clock.sleep,
                                   now=clock.iso, marker=lambda: "abc123")
    assert res.verdict == "PASS"                      # D1 generation 7、重啟後 1：不得因此判失敗
    assert [s.step_id for s in res.steps] == list(rollback_drill.STEP_IDS)
    subs = [c["sub"] for c in runner.calls if c["kind"] == "cli"]
    assert subs.index("setup") < subs.index("cmd submit")
    assert all("interactive" not in s for s in subs)


def test_version_flip_without_reacquire_fails(tmp_path):
    runner = fakes_drill.drill_runner(tmp_path, boards=("COM0",), current="0.9.0", previous="0.8.0", reacquire=False)
    cfg = fakes_drill.drill_config(tmp_path, runner, corrupt=True, start_fail=True)
    clock = fakes.FakeClock()
    res = rollback_drill.run_drill(cfg, run=runner, probe=fakes.FakeProbe(), clock=clock.now, sleep=clock.sleep, now=clock.iso)
    assert res.verdict == "FAIL" and res.reason_code == "HARNESS_DRILL_STEP_FAILED"
    d3 = [s for s in res.steps if s.step_id == "D3-verify-previous"][0]
    assert d3.ok is False and "last_ready_at" in json.dumps(d3.detail)
    assert res.restore is not None and res.restore.step_id == "restore"
```

（`reacquire=False`：回滾後版本字串已變，但各板 `last_ready_at` 仍是 D2 之前的時間——串口未真正重新取得。）

| 測試名 | 斷言 |
|---|---|
| `test_flashing_precondition` | `flashing=True` → `PRECONDITION_FAILED`、`HARNESS_DRILL_PRECONDITION`、無 `setup` 呼叫 |
| `test_board_not_ready_precondition` | COM1 ATTACHED → 同上 |
| `test_pairing_failure_after_rollback` | `pairing_ok=False`（D3 時 doctor 的 `version_pairing` 列 `ok:false`）→ D3 失敗 |
| `test_doctor_checks_list_shape` | doctor 回 `{"checks":[{"check":"python","ok":true},{"check":"version_pairing","ok":true}]}` → D1 通過；缺 `version_pairing` 列 → D1 失敗 |
| `test_old_pid_still_alive_fails` | `FakeProbe(pid_alive={old_pid:[True]})` → D3 失敗 |
| `test_device_binding_changed_fails` | 回滾後 COM0 `device_by_id` 改變 → D3 失敗 |
| `test_released_session_lost_fails` | D1 時 COM2 為 `RELEASED`，回滾後變 `READY` → D3 失敗 |
| `test_smoke_marker_missing_fails` | `smoke_ok=False` → D4 失敗 |
| `test_smoke_marker_not_matched_by_echo` | stdout 只有回顯 `echo SW''DRILL_abc123` → D4 失敗 |
| `test_d7_corrupt_bundle_refused` | `corrupt_refused=True` → D7 通過 |
| `test_d7_corrupt_bundle_accepted_fails` | `corrupt_refused=False` → D7 失敗 |
| `test_d8_start_failure_reverted` | `start_fail_reverts=True` → D8 通過，且 D8 之後 pid 變更、`last_ready_at` 晚於 t8 |
| `test_d8_not_reverted_fails` | `start_fail_reverts=False`（版本停在 start-fail 版本或 daemon 不存活）→ D8 失敗 |
| `test_missing_start_fail_is_incomplete` | `start_fail=False` → `INCOMPLETE`、`HARNESS_DRILL_INCOMPLETE`、`limitations` 含 `"step7_revert_not_exercised"` |
| `test_make_corrupted_bundle_changes_one_digest` | 原、新 manifest 只有 `components.cli.sha256` 不同，且不同處恰一字元 |
| `test_make_start_fail_bundle_self_consistent` | 新 bundle 的 `components.daemon.launcher.sha256` 等於 stub 實際 sha256、`SHA256SUMS` 相符；其他 component 不變 |
| `test_report_records_deployed_tree`（R4-F1，failing-first） | happy drill 後 `drill-report.json` 帶 `current_release_manifest_sha256 == sha256_file(<current>/"release-manifest.json")`、`current_bundle_tree_sha256 == ab_manifest.bundle_tree_sha256(<current>)`、`current_runtime_tree_sha256 == ab_manifest.runtime_tree_sha256(<current>)`；在 drill 前對 current 部署目錄新增 `bin/version.dll`（manifest、binary 不變）再跑一次 → verdict 仍可為 `PASS`，但報告的兩個指紋等於「含旁載檔」的重算值、`!=` 乾淨 bundle 的值（報告如實記錄實際受測內容，交由 Task 14B 拒收） |
| `test_forward_to_different_tree_fails`（R4-F1） | `forward_sideload=True` → D6 失敗、`HARNESS_DRILL_STEP_FAILED`，D6 detail 含 `"deployed tree changed: bundle_tree_sha256"` |
| `test_no_forbidden_commands` | 所有 cli 呼叫的 sub 不在 `{"session interactive-status","session interactive-open","device release"}`，argv 不含 `--force` |

- [ ] **Step 2：Run** `python3 -m pytest -q tests/test_stage3_rollback_drill.py` → Expected: FAIL（`ImportError`）。
- [ ] **Step 3：實作**（luna）依步驟表；報告 `out_dir/drill-report.json`（`dumps_report`；實跑的 out_dir 限非公開位置，原 hash 保全，公開另依 §0.4 回收），含每步 detail、使用的 cli 路徑與其 sha256、current／previous bundle 的 `release-manifest.json` sha256（鍵 `current_release_manifest_sha256`／`previous_release_manifest_sha256`，供 ingest 核對 artifact）、D1 量測的 `current_bundle_tree_sha256`／`current_runtime_tree_sha256`（必填；供 ingest 核對受測內容，R4-F1）、D1 記錄值、`limitations`；依 P0 T14 在測試檔頭寫 `pytestmark`。
- [ ] **Step 4：Run** 同上 → Expected: PASS。【BLOCKED-OWNER BO-P9-10／11】實機執行指令見 Task 17 的 `docs/rust-refactor/procedures/rollback-drill.md`；本 Task 不執行實機。
- [ ] **Step 5：commit** `feat(stage3): 新增實機回滾演練程序（串口重新取得與啟動失敗自動回復）`（files 含 `tests/fakes_drill.py`）。

---

## Task 14：Stage 0～3 出口證據索引（`tools/stage3/evidence_index.py`）

**測試責任：** gb10 的 Claude session（先提交紅燈測試）
**實作責任：** gb10 的 Claude session；terra 獨立審查一至兩輪，重型／原生執行交編排者或 a250113
**Changelog fragment:** `changelog.d/rust-p9-14-evidence-index.md`
**BLOCKED-OWNER:** BO-P9-14（所有 `owner_blocked:true` 項目的證據產出與登錄）；BO-P9-19 的受限必要來源不能以公開 hash-only entry 滿足。

**OD-113 移植驗收（M1）**：讀出口的 `release_requirement` 與 target 的目錄 SHA；item_status 保留全部 item 真實狀態，stage_status 的完成性只要求 required 全 SATISFIED，reference 缺證／配額不足不阻擋。任何已綁目前 artifact 的正式 FAIL 仍依 A5 阻擋，含參考項，不以選配抹除 FAIL；既有結果 enum／sticky FAIL 不變。補預設缺 Canary 仍 PASS、擁有者明定 required 後缺證 BLOCKED、事後改角色 STALE、FAIL→新 RC／新 target 全套重跑等反例。沒有 Canary 工具也能完成必要證據與發布，測試以報告替身解耦。

**Files:**
- Create: `tools/stage3/evidence_index.py`
- Modify: `.github/workflows/tests.yml`（依下述逐提交規則觸發：`merge-base..head` 任一提交碰過 index 即執行，各父 index 與該提交 index 呼叫只增檢查；不得因最終 diff 為空或 docs 路徑被略過）
- Create: `tests/fakes_evidence.py`
- Marker（P0 T14 檔內 `pytestmark`，非 YAML 登錄）：（`test_stage3_evidence_index.py: {class: core_portable, resources: [memory_only]}`；`test_stage3_evidence_history.py: {class: core_portable, resources: [process_rpc]}`）
- Test: `tests/test_stage3_evidence_index.py`、`tests/test_stage3_evidence_history.py`（真實 Git 暫存 repo 與 PR CI 步驟的跨提交驗收，不混入 memory_only）

**Interfaces — Consumes:** `tests/acceptance/stage_exits.json`、`docs/rust-refactor/evidence/index.json`、P2 `cases.yaml`、T1 `stage3_required_cases.lock.json`／分母鎖驗證、Task 3 `FrozenFile`／`runtime_digest`／`verify_bundle`／`bundle_tree_sha256`。
**Interfaces — Produces:**

```python
RESULTS: tuple[str, ...] = ("PASS", "FAIL", "SKIP", "XFAIL", "XPASS", "INFRA_ERROR", "INSUFFICIENT")
STAGES: tuple[str, ...] = ("0", "1A", "1B", "2.1", "2.2", "2.3", "2.4", "3")
PLATFORMS: tuple[str, ...] = ("linux", "windows")
STAGE_EXITS_PATH: Path
INDEX_PATH: Path
@dataclass(frozen=True)
class ExitItem:
    item_id: str
    stage: str
    platform: str                # "linux" | "windows" | "both"
    layer: str
    title: str
    spec_ref: str
    owner_blocked: bool
    candidate_longrun: bool
    evidence_kind: str
    required_case_set: str | None
    release_requirement: str     # required | reference；預設角色由 T1 資料決定
    required_families: tuple[str, ...] | None  # 初始展開／只增核對條件；實際分母讀逐出口 ID 鎖，不由報告 tiers 取代
    required_l1_set: str | None   # R5-F3：layer=="L1" 時為 P2 l1_required.lock.json 的 set 鍵，其他 None（load_exit_catalog 違反即 HARNESS_MANIFEST_INVALID）
@dataclass(frozen=True)
class EvidenceEntry:           # 一般 entry；受限 FAIL 最小分支 RestrictedFailEntry 見下文
    exit_catalog_sha256: str    # 綁 frozen 目錄，事後改 required／reference 不得沿用
    candidate_round_id: str | None  # Stage 3 必填；兩平台共用、不可重用的輪次；歷史 stage 為 None
    archive_sha256: str | None      # Stage 3 必填；該輪該平台受測 RC archive，與 target／原始執行 context 交叉核對
    entry_id: str               # record_id(其餘欄位)
    item_id: str
    platform: str               # "linux" | "windows"
    result: str
    artifact_id: str            # sha256(release-manifest.json bytes)
    runtime_digest: str         # Task 3 runtime_digest(manifest)
    bundle_tree_sha256: str | None   # 受測 bundle 全樹指紋（R3-F2）：取自產生端報告（ingest 已核對等於 target）；Task 14B TREE_REQUIRED_KINDS
                                     # （所有執行受測 artifact 的 kind：ab／canary／drill（R4-F1）與 junit／functest／regression／realhw／gate／manual-procedure（R5-F4））
                                     # **只能**取自產生端報告的實際部署量測、不得以 target 回填；只有 TREE_EXEMPT_KINDS（od09-freeze、bridge-selftest：
                                     # 不執行 serialwrap artifact，指紋只作索引綁定）取 target 同名值；target 未記 tree 時，前者為報告量測值（可為 None）、後者為 None
    runtime_tree_sha256: str | None  # Task 3 runtime_tree_sha256（排除 release-manifest.json／SHA256SUMS 的全部 runtime 檔）；來源規則同上；跨 Stage reuse_of 比對用
    contract_revision: str
    tool_revision: str
    case_list_sha256: str       # cases.lock.json 的 sha256（不適用者為 "0"*64）
    required_cases_sha256: str | None  # Stage 3 必填：逐出口 ID 鎖的原位元組 SHA；其他 stage 為 None，與上欄不同
    l1_set_sha256: str | None   # R5-F3：僅 evidence_kind=="junit"：P2 l1_judge.set_sha256(該 item 該平台凍結 nodeids)；其他 kind 必為 None（add_entry 違反 → INGEST_INVALID）
    workload_sha256: str | None # L3：sha256(dumps_compact([[path, sha256_file(path)] for path in workload.engine_files]))；其他 None
    environment_id: str         # environment_id(env_doc)
    produced_at: str
    started_at: str
    producer: str               # "ingest:<kind>" | "manual"
    files: tuple[FrozenFile, ...]   # 相對 evidence_root；PASS／XFAIL 不得為空
    xfail_cases: tuple[str, ...]
    reuse_of: str | None
    note: str
    ledger_through: str | None  # 僅 evidence_kind=="canary-report"：來源報告的 CanaryGate.ledger_through；其他 kind 必為 None（R3-F1）
    ledger_records: int | None  # 僅 evidence_kind=="canary-report"：來源報告的 CanaryGate.ledger_records；其他 kind 必為 None
ENV_KEYS: tuple[str, ...] = ("os_build", "cpu", "ram_mb", "filesystem", "av_product", "drivers", "board_firmware", "toolchains")
def environment_id(env_doc: Mapping[str, Any]) -> str      # 鍵必須恰為 ENV_KEYS；sha256(dumps_compact(env_doc))
def load_exit_catalog(path: Path = STAGE_EXITS_PATH) -> dict[str, ExitItem]
def load_index(path: Path = INDEX_PATH) -> dict
def check_index_append_only(base_index: Mapping[str, Any], head_index: Mapping[str, Any]) -> list[str]
    # 純函式：以 entry_id 對應，base 每筆 entry 在 head 必須存在且 dumps_compact(entry) 完全相同；缺列／改列回違規。
    # 比全部 entry／全部欄位（含一般及 restricted），不只看 FAIL、目前 artifact 或核准 hash；不讀 Git、不寫檔、不改輸入。
    # entries 列序不作身分；逐筆正規化只忽略 JSON 排版／物件鍵順序，entry 內陣列順序及值均保留。
    # 重複 ID／缺 entries 或 ID／不合法結構也回違規，不以 dict 覆寫隱藏重複。
def begin_candidate_round(index_path: Path, *, rc_tag: str, set_by: str, now: str) -> str
    # 產生從未使用的 uuid4 hex（candidate_round_id），附加 candidate_rounds 並更新 current_candidate_round_id；不刪 entries／targets／history
def run_context(index: dict, *, platform: str, run_id: str) -> dict
    # 兩平台均已凍結於目前共同輪次才可產生；輸出形狀與產生端責任見下；T17 evidence run-context 寫成檔案（D10 (a) 補註：T6-2 使用 `python3 -m tools.stage3 retirement pre-rc-context` 寫出的預發佈 context 檔，該檔不寫入證據索引、不可 ingest、不得作為出口證據；索引核發的 context 留到 RC 階段）
def set_target(index_path: Path, *, stage: str, platform: str, release_manifest: Path, contract_revision: str, tool_revision: str,
               case_list_sha256: str, set_by: str, now: str, bundle_dir: Path | None = None, archive: Path | None = None,
               candidate_round_id: str | None = None) -> None
    # 寫 stage_targets[stage][platform] = {"artifact_id": sha256(manifest bytes), "runtime_digest", "contract_revision", "tool_revision",
    # "case_list_sha256", "exit_catalog_sha256", "set_by", "set_at"}，並附加 target_history（不刪舊紀錄）。Linux 與 Windows bundle 的 manifest 必然不同，因此各自一個 target
    # stage == "3"（受測物即發佈物，R2-F7／OD-113）：candidate_round_id 必為目前已登錄輪次，依下列輪次協定先驗；bundle_dir／archive 必填；先守住同 manifest 不可換 tree，
    # 再安全解析 archive 的版本根並與 bundle_dir 比對，記 archive_sha256／exit_catalog_sha256／legacy_scope_sha256；
    # 先以 T1 檢查目前分母鎖及 seed／只增契約，將鎖與 seed 必要附件凍結於 evidence_root，target／history 記
    # required_cases_lock:FrozenFile（相對 evidence_root）及 required_cases_sha256；不接受操作者提供較小分母或只換 hash。
    # 先驗 S3-E scope 覆蓋與核定（見 legacy_status），不要求 resolutions 已完成。bundle_dir 必填（None → HarnessError("HARNESS_MANIFEST_INVALID", "stage 3 target requires bundle dir")）；
    # release_manifest 的 realpath 必須等於 bundle_dir/"release-manifest.json"（否則 HARNESS_MANIFEST_INVALID）；
    # Task 3 verify_bundle(bundle_dir, manifest_doc, label=platform) 必須為 []（否則 HarnessError("HARNESS_ARTIFACT_MISMATCH", 違規清單)，不寫 target）；
    # target 另記 "bundle_tree_sha256": Task 3 bundle_tree_sha256(bundle_dir)——Task 16 發佈時以它核對整個 bundle 與最終 archive——
    # 與 "runtime_tree_sha256": Task 3 runtime_tree_sha256(bundle_dir)（R3-F2）。
    # 同一 manifest 不得換內容（R3-F2）：該 (stage, platform) 的 target_history 中任一筆 artifact_id 等於本次、且記有 bundle_tree_sha256
    # 而與本次重算值不同 → HarnessError("HARNESS_ARTIFACT_MISMATCH", "bundle tree changed under same manifest: <platform>")，不寫 target、
    # 不附加 history、index 檔位元組不變（verify_bundle 只核對 manifest 宣告的 component，未宣告的旁載檔如 bin/version.dll 不會讓它失敗；
    # 要換內容必須重建 bundle，manifest 的 created_at 隨之改變而得到新 artifact_id，舊證據依 item_status 第 2 條過期）
    # 其他 stage 傳入 bundle_dir 時同樣驗證並記錄（含上列同 manifest 換內容拒絕），未傳則不記（沿用既有行為；但其證據之後不能被
    # Stage 3 以 reuse_of 沿用，因為沒有 runtime_tree_sha256 可比，見 item_status 第 4 條）
def add_entry(index_path: Path, entry: EvidenceEntry | RestrictedFailEntry, *, catalog: Mapping[str, ExitItem]) -> None
    # restricted FAIL 先按下列最小分支驗證；其餘一般 entry 依下列規則：
    # item 不在目錄 → HARNESS_EVIDENCE_UNKNOWN_ITEM；entry_id 重複 → HARNESS_EVIDENCE_DUPLICATE；
    # platform 不屬該 item（item.platform 為單一平台而不同）、或 result ∈ {PASS, XFAIL} 且 files 為空、或 result ∈ {PASS, XFAIL} 且
    # producer=="manual" 而 item.evidence_kind != "manual-procedure"、或 item.evidence_kind=="canary-report" 而 ledger_records 為 None
    # （PASS 另要求 ledger_through 非 None）、或其他 kind 而 ledger_through／ledger_records 任一非 None、
    # 或 Stage 3 缺 required_cases_sha256／其他 stage 該欄非 None → HARNESS_EVIDENCE_INGEST_INVALID；只附加
def item_status(index: dict, item: ExitItem, *, evidence_root: Path, cases: Mapping[str, dict],
                required_lock: Path | None = None) -> tuple[str, list[str]]
    # "SATISFIED" | "MISSING" | "FAIL" | "STALE" | "HASH_MISMATCH" | "NO_TARGET"
def stage_status(index: dict, stage: str, *, catalog: Mapping[str, ExitItem], evidence_root: Path, cases: Mapping[str, dict],
                 required_lock: Path | None = None) -> dict
    # {"stage","targets":{platform:{…}|None},"result":"PASS"|"BLOCKED"|"FAIL",
    #  "items":{item_id:{"status","reasons","owner_blocked","satisfying_entries":[entry_id]}}}
def validate_legacy_scope(index: dict, *, catalog: Mapping[str, ExitItem], evidence_root: Path) -> list[str]
    # 僅驗 scope schema／覆蓋／來源 hash／具名核定，不要求 Stage 3 target 或 resolutions；set_target 用它避免循環相依。
def legacy_status(index: dict, *, catalog: Mapping[str, ExitItem], evidence_root: Path,
                  cases: Mapping[str, dict], l1_lock: Mapping[str, Any] | None = None,
                  required_lock: Path | None = None) -> dict
    # {"result":"PASS"|"BLOCKED"|"FAIL", "scope_sha256", "obligations":{key:{"status","reasons","entry_ids","decision_ref"}}}
    # 只消費正式清冊與既有 item_status，不依賴尚未交付的 T14B；機器規則見下。
def render_report(index: dict, catalog: Mapping[str, ExitItem], *, evidence_root: Path, cases: Mapping[str, dict]) -> str   # Markdown：每 stage 一表，另列 legacy_status 的逐義務狀態／原因；供核准前 evidence report 查看雙 gate
```

`evidence_root` 為必填，正式根固定為 `docs/rust-refactor/evidence/`；假 repo 也用相同相對佈局，呼叫時傳該目錄，不以 checkout 根替代。沒有可解析的必要檔就不可能 SATISFIED；`cases` 為 `cases.yaml` 的 `case_id → 條目` 對照。

**受限 FAIL 的正式 entry 最小分支（R8-01）**：`RestrictedFailEntry` 與一般 `EvidenceEntry` 同存 `entries[]`、共用 `add_entry`，不是另一份阻擋資料或 gate。恰含既有 `entry_id`（其餘欄位的 record_id）、`result: "FAIL"`、`source_visibility: "restricted"`，以及 `artifact_id`、`platform`、`item_id`、原始 `candidate_round_id`／`context_id`（原執行 context 的 SHA256）、`private_source_sha256`（非公開原始包 SHA256）、去識別 `failure_summary`、`verified_by`（不含帳號的核實者 ID）、`verified_at`。T1 schema／T14 load_index／add_entry 驗精確欄位、hash／ID／時間格式及 item／平台；缺欄、未知欄位、非 FAIL 一律拒絕，讀到不合法 entry 的發布驗證不得 PASS。此分支不要求一般 entry 的 files／tree／ledger 等欄位，不從 target 補寫；T14B 登錄前仍按既有來源核實規則驗完整私有身分鏈、原 context 及 target_history，不能只靠字串或 hash 宣稱已核實。entries 不得改刪；hosted 只查結構與公開欄位，既有 item／stage 正式 FAIL 優先規則在讀取一般分支欄位或篩選新鮮度前即消費它；此分支不納一般有效集合／帳本排序，舊 artifact 的 entry 僅留歷史，`satisfying_entries` 永不收錄此分支。

**跨提交只增檢查（R9-01／R10-01）**：只新增上述純函式，沿用 Git 版本及既有 CI／promote guard，不另建歷史錨點檔或系統。以 `entry_id` 驗 base 全部 entries 在 head 的完整正規化 JSON 不變；換 ID 視同刪除舊列。新 entry 可追加，target／共同輪次／清冊指標仍依既有規則更新，不把整份 index 凍成不可變。

- **T14 PR CI**：完整取得目標分支 base SHA 與 PR head 的歷史，以兩者的 merge-base 決定 `merge-base..head` 範圍，遍歷其中每個提交，不限 first-parent；相對任一父提交改到 `docs/rust-refactor/evidence/index.json`（含新增／刪除）即算碰過 index。**範圍內任一提交碰過 index 就必跑，不能用最終 diff 或僅路徑 filter 決定是否執行**。對每個改到 index 的提交，以其父提交的 index 為 `base_index`、該提交的 index 為 `head_index` 呼叫 `check_index_append_only`；合併提交須逐一比較各父節點，包含範圍外的父節點，不能只驗第一父節點。任一回非空即 CI 失敗，另保留 merge-base 對最終 head 的整體比對；force-push 後依新 base／head 範圍重跑，舊綠燈不沿用。T14 同 PR 交付觸發與實際步驟驗收，最終 index 恰等於 base 也須抓到中途刪改。
- **T16 hosted promote**：完整 checkout（`fetch-depth: 0`，取得全部 tags），對每個既有 `v1.0.0-rc.*` tag 解析出的 commit（不是只選目前／最新 RC）讀同一路徑，各作 base 與待 promote 的 head 比對，任一違規即在上傳前拒絕。RC commit 必須是該 head 的祖先，不能以忽略舊 tag 或換 RC 洗掉歷史 entry。
- **共同失敗處置**：無法解析 base ref／commit、範圍內任一提交或其任一父節點、取不到 index 內容、Git／JSON 讀取失敗、shallow／缺歷史或祖先鏈不連續，一律 fail-closed；只有已確認 base commit 的 tree **本來沒有該路徑**（首次建立 index）才傳 `{"entries":[]}`。head 缺失、刪檔或格式錯一律拒絕，不當成空集合。核准的 index hash 不能代替歷史比對；保留舊 FAIL 的新 RC 只增正向仍按 A5 驗新 artifact／共同輪次／兩平台 target 與完整重跑。

**FAIL 先行的消費邊界（R10-01）**：正式登錄、獨立 FAIL PR 先合併 main、核准／promote 前確認無未合併 FAIL PR 及 main 信任前提均依 §0.4。`add_entry`／`stage_status` 對工作副本中已核實的 FAIL 仍立即保守阻擋，不藉「未合併」略過失敗；純函式不查詢 PR 或證明分支保護。T14B 產生 FAIL 後的正式登錄程序與 T16／T17 發布程序共同維持此先後次序。

**兩平台共同候選輪次與防重放（R3-01，OD-113 A5）**：

1. `candidate_rounds` 只附加 `{candidate_round_id, rc_tag, set_by, created_at}`，ID 由工具產生，不接受呼叫者指定／重用；rc_tag 為 `v1.0.0-rc.N`，N 不得倒退。每次重新凍結 target（即使兩平台 archive／manifest／tree 全相同）都先 `begin_candidate_round`，目前輪次立即切換，舊證據不再滿足新輪次。artifact 曾 FAIL 時還必須提高 N、重建失敗平台 artifact；不能只改輪次或 RC tag 洗掉原 artifact 的 FAIL。
2. Stage 3 `set_target` 必填目前輪次 ID，寫入 target 及 target_history 的 `candidate_round_id`／`rc_tag`／該平台 `archive_sha256`，並按 R4-01 固定分母鎖快照及 `required_cases_sha256`。每輪每平台只能凍結一次，重設須開新共同輪次；另一平台尚未完成、兩個 target 不屬目前輪次、或兩平台 contract／tool／case／逐出口 ID／catalog／legacy scope 鎖不一致時，`run_context`／S3 ingest 拒絕、stage_status 不能 PASS。凍結兩平台前不得開始正式執行。非 Stage 3 維持各自 target，輪次及逐出口 ID 鎖欄位為 None。
3. `run_context` 輸出 `{candidate_round_id, rc_tag, platform, archive_sha256, artifact_id, required_cases_sha256, run_id}`；產生端在執行前讀取並封存，report 記 context 的完整內容與檔案 SHA，原始 runner 報告／逐案來源亦記同一 context 或其 SHA。`SW_STAGE3_RUN_CONTEXT` 只向 runner 傳這份檔案位置，不從 ingest 旗標或當下 target 補寫輪次／分母鎖。T3 凍結 manifest 的 context 及同 SHA 的分母鎖，T5B／T6 驗各 runner／各側的原始來源（context 的 artifact 指候選 B，A 另驗同 CLI 配對）；T13 在 D0 前封存、D1 核對 Current；T14B 承接 L1／必要 native 產生端；T9／T12 若啟用 Canary，快照與 gate 也按輪次隔離，舊輪次 counters 不得滿足新輪次。需要修改的只是測試報告產生端，不能把 repo 自測冒充 B 產品證據。
4. T14B 以原始 context 驗 `candidate_round_id`／`rc_tag`／archive SHA 及 artifact，entry 記同一 ID／archive SHA；同 bundle 重跑亦須真正產生新輪次的原始執行證據。舊報告、只改外層 JSON／重設 produced_at、透過 reuse_of 引用舊輪次，均不能取得新輪次 PASS。`item_status` 重驗 context 與 files 的 hash、entry／target／目前輪次一致性；T16 release verify／verify-archive／hosted promote 另驗核准輪次及所下載 RC tag／archive，不只比 manifest。
5. **明確例外**：`S3-OD09-ALL-FROZEN` 不執行產品，既有 OD-109 freeze 報告不必且不得重新 freeze／重寫。兩平台 target 就緒後，T15 唯讀重驗原檔 SHA、acceptance 及完整候選歷史，T14B 各登錄一筆綁目前輪次／archive 的核對 entry，保留相同原報告；每次換輪重新核對即可。Stage 0～2.4 的合法歷史義務仍用自己的 target、原始報告與 legacy_status 鏈，不強加 S3 輪次或要求歷史長跑重跑；這些歷史 entry 不能抵最後 RC 的 S3 執行集合。bridge-selftest 的 tree 豁免不是 S3 執行證據的輪次豁免。

所有輪次寫入用同一把 index 鎖、重新讀取後原子寫入，拒絕半筆、重複 ID／平台及過期輪次；不修改既有長跑 registration 帳本或 earliest start。本文舊測試草圖的 `set_target(stage="3", …)` 呼叫一律補目前 `candidate_round_id`；需要重設者先開新共同輪次，fakes 預先凍結兩平台及完整 scope。這是必要 fixture 前置，不可讓測試因缺輪次而搶先紅燈、遮掉原本要驗的 tree／來源反例。

`item_status` 規則——對 item 適用的每個平台 P（`platform:"both"` 時為 linux 與 windows 兩者）以 `stage_targets[item.stage][P]` 分別判定，再合併：
1. 無該平台 target → `NO_TARGET`。
2. 取 `item_id` 與 `platform` 皆相符的 entries；`artifact_id`、`contract_revision`、`tool_revision` 都等於 target，且 `item.required_case_set` 非 null 時 `case_list_sha256` 也等於 target，且目錄 SHA 與 target 的 `exit_catalog_sha256` 相同，且 **target 記有 `bundle_tree_sha256` 時 entry 的 `bundle_tree_sha256` 與 `runtime_tree_sha256` 皆非 None 並分別等於 target 的同名值**（R3-F2：manifest 不變而 bundle 內容改變——例如新增未宣告的旁載檔 `bin/version.dll`——時 `artifact_id` 不變，只有內容指紋能讓舊證據過期）者為「有效集合」，其他為過期（規格 §0.3、§11.6：契約、artifact、受測內容、工具或案例清單改變後不得沿用舊 PASS）；因內容指紋過期者 reasons 加 `"bundle tree differs from target: <entry_id>"`。`item.required_l1_set` 非 null 時，entry 的 `l1_set_sha256` 另須等於以**目前** P2 `l1_required.lock.json` 重算的 `set_sha256(required_for(lock, item.required_l1_set, P))`（R5-F3：add-only 新增必要 nodeid 後，舊報告沒有執行新案例，不得沿用），否則過期，reasons 加 `"l1 required set changed: <entry_id>"`；`item_status`／`stage_status`／`render_report` 因此新增 keyword 參數 `l1_lock: Mapping[str, Any] | None = None`（None 時讀 repo 的 `tests/acceptance/l1_required.lock.json`；檔案缺失或 set 不存在時該 L1 item 為 `MISSING`，reasons `"no frozen l1 set: <set_id>"`，不得視為 SATISFIED）。
2a. Stage 3 另要求兩平台 target 屬目前共同輪次；有效集合的 entry／target／原始 context 之 `candidate_round_id` 與該平台 archive SHA 均一致（OD-09 核對 entry 依上述例外）。缺欄或不同即 STALE，reasons 列 `candidate round differs`／`archive differs`／`candidate context differs`；即使 Windows 位元組未變，也不能保留前輪 PASS。完整執行 context／原始來源在步驟 4 隨 files 重驗，不能只改 entry 取得 SATISFIED。
2b. Stage 3 亦重驗 target 的分母鎖 FrozenFile／seed 附件、目前受治理鎖與逐出口集合（R4-01），entry／原始 context 的 `required_cases_sha256` 必等於 target 及目前鎖 SHA。缺鎖或缺該出口／平台 → MISSING，hash／附件不符 → HASH_MISMATCH，集合新增後舊 entry → STALE（`required cases changed: <entry_id>`），縮減或 family 重分類違反只增契約 → STALE 並列出缺失 ID，均不能 SATISFIED；步驟 3 已成立 FAIL 仍優先。`required_lock=None` 時讀同 repo 的 `tests/acceptance/stage3_required_cases.lock.json`，有值則讀明確傳入的可信鎖檔路徑，SHA 一律取檔案原位元組，不以 Mapping 重序列化代替，不能從報告回填；`render_report`／`legacy_status` 同樣接受並向下傳遞此 keyword。非 Stage 3 沿既有分母契約。
3. 同 item／平台且 artifact_id 等於目前 target 的已登錄正式 FAIL（含 restricted 最小分支）→ FAIL（先於輪次、新鮮度／最新帳本篩選；不能以重設 tool_revision、目錄、輪次或 target 洗掉同一 artifact 的 FAIL）。同一 artifact 的 FAIL 不被後來 PASS 抵銷；依 A5 必須新建 rc.N+1、重設兩平台 target、全套重跑。
3a. **累計型證據只看目前狀態（R3-F1；OD-113 後與是否擋發布分開）**：`item.evidence_kind == "canary-report"`（`S3-CANARY-*`、`S3-INCIDENTS-CLOSED`）時，Canary tally 對同一 artifact 是累計的，後出現的未結案觀察若尚無可信產品／安全失敗，會讓新報告退為 INSUFFICIENT；已核實失敗先依步驟 3 判 FAIL；因此在沒有步驟 3 的正式 FAIL 時，步驟 4、5 的「有效集合」改為只含**目前報告**一筆：有效集合中以 `(ledger_through or "", ledger_records, produced_at, entry_id)` 最大者（先依帳本版本，不依匯入時間；同版本時後匯入者為準）。較早的 PASS 不再計入；目前報告非 PASS 而有效集合中有較早 PASS 時，reasons 加 `"superseded: latest canary report <目前 entry_id> is <result>; earlier PASS <entry_id,…> no longer current"`，且 `satisfying_entries` 為空。其他 kind 維持「有效集合中存在 PASS」（後續 SKIP／INSUFFICIENT 不撤銷已驗證的獨立一輪；`test_non_cumulative_pass_not_superseded` 釘住此範圍）。
4. 有效集合（canary-report 項目為步驟 3a 的目前報告）中存在 `PASS`，或 `XFAIL` 且每個 `xfail_cases` 在 `cases` 中為 `expected: "XFAIL"`、`sentinel` 非 null 且 `sentinel.expires > entry.produced_at`（§11.4：明確 issue、固定特徵、核准期限）→ 再驗：`files` 為空 → `MISSING`；逐一比對 `evidence_root / files[].path` 的 sha256，缺檔或不符 → `HASH_MISMATCH`；`reuse_of` 非 None 時，被引用 entry 必須存在、本身依本規則（遞迴，以已走訪集合偵測循環）為 `PASS` 且檔案驗證通過，且與本 entry 的 `runtime_digest`、`runtime_tree_sha256`、`contract_revision`、`tool_revision`、`case_list_sha256`、`workload_sha256`、`environment_id` 全等（比對 `runtime_digest`＋`runtime_tree_sha256` 而非 `artifact_id`：不同發佈 manifest 可能只差 metadata，但只有受測 binary 與全部 runtime 檔案、必要案例與報告種類均相同時才可能沿用；1.0.0 的最後 RC 必要集合依 OD-113 全部重跑，不沿用舊長跑，§11.6 末段「受測 binary、設定…須一致」；`runtime_digest` 只雜湊 manifest 宣告值，未宣告的旁載檔只有 `runtime_tree_sha256` 守得住，R3-F2。任一方 `runtime_tree_sha256` 為 None 一律視為不等，reasons 為 `reuse identity differs: runtime_tree_sha256`），否則 `STALE`（reasons 說明：`reused entry missing`／`reused entry not PASS`／`reuse cycle`／`reuse identity differs: <field>`）；公開必要檔還須符合 §0.4／BO-P9-19 定案的可核驗來源契約；只剩受限原始 hash／去識別摘要而無法重驗必要斷言 → `MISSING` 並列 BO-P9-19，不因檔案 hash 相符而通過（正式來源驗證與 ingest 同源，不能以任意 approved:true 取代）。全部通過才 `SATISFIED`，`satisfying_entries` 記下該 entry_id。
5. 有效集合僅有 `SKIP`／`INFRA_ERROR`／`INSUFFICIENT`／`XPASS`，或 XFAIL 不符條件 → `MISSING`（reasons 列出結果）；只有過期 entries → `STALE`；完全沒有 → `MISSING`。
6. 合併：任一平台 `FAIL` → `FAIL`；全部 `SATISFIED` → `SATISFIED`；否則依 `HASH_MISMATCH` > `STALE` > `NO_TARGET` > `MISSING` 取最嚴重者；reasons 以 `"<platform>: "` 為前綴。

`stage_status.result`（OD-113）：任何綁目前 artifact 的已登錄正式 entry 為 FAIL（含 restricted，先於新鮮度篩選） → FAIL（A5，包含 reference；缺證或不足不會被轉為 FAIL）；否則 Stage 3 目前共同輪次未就緒（含缺輪次／混輪／共享鎖不符）→ BLOCKED；其餘所有 `release_requirement=="required"` 項 SATISFIED → PASS，其他 → BLOCKED。reference 仍完整列出 item_status／reasons／satisfying_entries，不要求補成 PASS。目錄 SHA 與 target 不同則不能 PASS；擁有者裁定 Canary 必要時，依該凍結版本的 required 角色判定。`satisfying_entries` 供治理狀態 VERIFIED 的證據引用，不能以 stage_result 替代個別項證據。

**S3-E／B5 正式義務清冊與 `legacy_status`（R1-02；T1 定 schema、T14 實作、T16 強制守門）**：這是既有必要義務的驗證，不新增 S3 出口或縮減其分母。正式可公開資料及全部公開必要引用均放在 `docs/rust-refactor/evidence/`；歷史 WAL／wire 等原始附件同受 §0.4 保護，無可核驗替代則該義務保持 pending／BLOCKED，不能把私有原始 hash 當有效 reuse；index 的 `legacy_obligations.scope`／`.resolutions` 各記 `{path,sha256}`，路徑以 evidence_root 為根，拒絕絕對／逃逸／非一般檔及 hash 不符。

| 檔案／欄位 | 必要契約 |
|---|---|
| `legacy-obligations-scope.json` | RC 前由 S3-E 產出並經獨立審閱／擁有者核定；使用 `schema_version: 2`，記 `exit_catalog_sha256`、`sources`（spec／OD／歷史索引與鎖檔的來源識別、版本及完整快照 FrozenFile）、`obligations`、`review`（正式核定紀錄 FrozenFile）。每個 obligation 有唯一 `key`、`stage`、`platform`、`item_id`：僅 `stage=legacy` 時為 null（合成 ID 一律拒收）；非 legacy 列只能是 Stage 0～2 必要目錄項目的逐平台義務。另有 `source_refs`、原始必要範圍與其 hash、`safety_invariant` 及允許的證據類型／案例範圍。review 附件符合 `legacy_review_record` 七欄結構（`schema_version`、`scope_sha256`、`source_hashes`、`reviewer_id`、`approved_at`、`decision`、`decision_ref`）。 |
| 範圍覆蓋 | 以 frozen catalog 動態展開所有 Stage 0～2.4 required item×適用平台（both 展開兩列），必須全部出現在 scope；不接受只列未解或只列已有證據的項目。另逐筆映射來源盤點中不在目錄內的必要義務至獨立 key；來源每筆必要義務都須有映射，不能因無 item_id 丟棄。review 紀錄須有具名核定人、時間、decision_ref、來源 hash 清單及 scope 去掉 review 欄位後的 canonical payload hash；核定人／OD 與範圍須相符，無此正式紀錄即 BLOCKED。機器驗覆蓋與 hash，歷史文字是否完整解讀由這份具名審閱負責，不能用任意 `approved:true` 代替。 |
| target 綁定 | Stage 3 `set_target` 必先呼叫 validate_legacy_scope 驗 scope 及上述覆蓋／核定紀錄（evidence_root 為 index 所在的正式證據根），兩平台 target 均凍結 `legacy_scope_sha256`（scope 全檔 hash）。此時允許 resolutions 未齊；缺 scope 不可凍結正式 target。凍結後改範圍／來源／核定即不符 target，須重設 target、全套重跑，不得為放行刪義務；不得修改歷史索引或案例分母。 |
| `legacy-obligations-resolutions.json` | 記 `schema_version`、`scope_sha256`、逐 key 解決列，鍵集合須與 scope 完全相等且無重複；尚未解決者 method 為 `pending`。每列 method 僅可為 `pending`／`retest`／`reuse`／`new_od`，附正式 entry_id、適用歷史 target 快照／hash、必要附件 FrozenFile，或具名裁定及替代證據引用；不接受人工 `result:PASS`。清冊內容更新後須更新 index 的 FrozenFile hash，M6 核准的 index hash 再封存此版本。 |
| `retest`／`reuse` | 對目錄項，以自己的 stage／platform target 執行 `item_status` 的單平台判定（both 項逐平台驗，不借另一平台證據），所列 entry_id 必須屬該平台目前有效的 `satisfying_entries`，且覆蓋原必要範圍；`reuse` 還須逐層驗 `reuse_of` 的身分、runtime tree、案例／L1 鎖、環境、workload、檔案 hash 及無循環，不能只看清冊文字。非目錄義務須有 scope 規定類型與完整範圍的 ingest 證據，不可用未列範圍的手動聲明。歷史證據只解決其原義務，不代替最後 RC 的 S3 必要集合重跑。 |
| `new_od` | 必有具名新 OD 全文及結構化核定紀錄（均 FrozenFile），精確列出原 OD／義務 key／平台／範圍、核定人／時間、解除或替代的內容及生效範圍；紀錄中的 decision_ref、原範圍 hash 與 scope 必須相符。替代驗收另有 entry_ids 並驗其有效性／覆蓋；空白授權、引用不相關 OD、僅稱「延後」或只把 FAIL 改 SKIP 均不成立。安全不變量不得豁免，既有 artifact FAIL 不得抵銷，亦不得以歷史義務裁定解除 S3 gate／A5。 |

`legacy_status` 保留原索引中已成立、適用 artifact 的正式 FAIL，優先於其他清冊完整性錯誤；另驗清冊 schema、完整鍵集合、來源／核定及全部遞迴引用檔 hash，再逐項驗證；清冊缺失、scope 不符任一 Stage 3 target、缺證、STALE、HASH_MISMATCH、過期 sentinel 或無效裁定皆為 BLOCKED，reasons 逐 key 列出。適用 artifact 的正式 FAIL 仍依原規則為 FAIL，不被清冊新列覆蓋；全部義務有效解決才 PASS。`stage_status(index,"3")` 保留只顯示 Stage 3 的語意，**正式 release gate 必須同時要求它與 `legacy_status` 為 PASS**。T14 測試用已登錄 entries／資料 fixture，T14B 才補真實 ingest 串接；S3-E 真實範圍及核定須在最後 target 前收斂。

**`tests/fakes_evidence.py`：** `evidence_index(root, *, stage, artifact_manifest: Path | None = None, contract, tool="t"*40, case_list="0"*64, platforms=("linux","windows")) -> Path`（建 index.json、`docs/rust-refactor/evidence/` 目錄；stage=="3" 時先依測試 catalog 產生完整 scope／來源與核定 fixture，寫入 index 的 scope FrozenFile，再設定 target，resolutions 可保持未完成，不靠全 gate 假 PASS；並為每個平台以 `make_bundle(target=…)` 建出不同的 manifest 後設定 target；bundle 固定位於 `root/"bundles"/<platform>`；`set_target` 一律以 `now="2026-10-31T00:00:00+00:00"`（早於任何 `fakes.ts(...)`，使既有 fixture 報告不觸發 Task 14B「報告不得早於 target 內容生效」規則）；`stage=="3"` 時同時傳 `bundle_dir=<該 bundle 目錄>`、`archive=rc_archive(bundle)` 並記 catalog SHA）；`entry(root, item_id, result, *, platform, n=0, files=None, **over) -> EvidenceEntry`（預設 artifact／runtime_digest／bundle_tree_sha256／runtime_tree_sha256／exit_catalog_sha256／contract／tool／case_list 取自該平台 target（target 未記 tree 時兩個 tree 欄位為 None）；`files=None` 時在 `root/docs/rust-refactor/evidence/<item>-<platform>-<n>.json` 寫一個 stub 報告並記錄真實 sha256；`environment_id=environment_id(固定 env_doc)`、`produced_at=ts(10+n,0)`、`producer="ingest:test"`；item 的 `evidence_kind=="canary-report"` 時預設 `ledger_through=ts(10+n,0)`、`ledger_records=100+n`，其他 kind 兩者為 None，皆可由 `**over` 覆寫）；`target_trees(index_path, platform, *, stage="3") -> dict`（回 `{"bundle_tree_sha256","runtime_tree_sha256"}`＝該 target 記錄值；Task 14B 的 canary-report／drill-report fixture 一律以它填入報告的內容指紋鍵——ingest 不再回填，R4-F1）；`deployed_bracket(cli_exe) -> dict`（R5-F4：回 `{"start": m, "end": m}`，`m` 為 P2 `realhw.deployed_content.measure(cli_exe)` 的**真實量測**；Task 14B 的 junit／functest／regression／realhw／gate／manual-procedure fixture 一律以它對 `root/"bundles"/<platform>/bin/serialwrap`（乾淨 target bundle）或測試另建的旁載安裝量測後寫入報告，不得手填 target 值）。`set_target` 的固定 `now` 在 R5-F4 移除時刻規則後只保留為決定性時間戳，不再承擔任何放行條件。

**Steps:**

- [ ] **Step 1：寫失敗測試**（luna）`tests/test_stage3_evidence_index.py`（`pytestmark = [core_portable, memory_only]`；import `fakes`（`ts`）、`fakes_evidence`），關鍵測試：另加 `test_restricted_entry_is_fail_only`，驗最小分支可登錄且直接使 item／stage FAIL、satisfying_entries 為空；改為 PASS／XFAIL、缺核實者／hash／context 或帶原始內容／未知欄位均拒絕。既有普通 entry 驗收不變。

```python
def _status(idx, root, cat, item_id, cases=None):
    return evidence_index.item_status(evidence_index.load_index(idx), cat[item_id], evidence_root=root / "docs/rust-refactor/evidence", cases=cases or {})


def test_fail_is_sticky_for_same_artifact(tmp_path):
    idx = fakes_evidence.evidence_index(tmp_path, stage="3", contract="c" * 40)
    cat = evidence_index.load_exit_catalog()
    evidence_index.add_entry(idx, fakes_evidence.entry(tmp_path, "S3-ROLLBACK-LINUX", "FAIL", platform="linux", n=1), catalog=cat)
    evidence_index.add_entry(idx, fakes_evidence.entry(tmp_path, "S3-ROLLBACK-LINUX", "PASS", platform="linux", n=2), catalog=cat)
    assert _status(idx, tmp_path, cat, "S3-ROLLBACK-LINUX")[0] == "FAIL"


def test_both_platform_item_needs_both_targets_and_entries(tmp_path):
    idx = fakes_evidence.evidence_index(tmp_path, stage="3", contract="c" * 40)
    cat = evidence_index.load_exit_catalog()
    evidence_index.add_entry(idx, fakes_evidence.entry(tmp_path, "S3-INCIDENTS-CLOSED", "PASS", platform="linux"), catalog=cat)
    assert _status(idx, tmp_path, cat, "S3-INCIDENTS-CLOSED")[0] == "MISSING"
    evidence_index.add_entry(idx, fakes_evidence.entry(tmp_path, "S3-INCIDENTS-CLOSED", "PASS", platform="windows"), catalog=cat)
    assert _status(idx, tmp_path, cat, "S3-INCIDENTS-CLOSED")[0] == "SATISFIED"   # 兩平台 artifact_id 不同仍可全數通過


def test_contract_change_makes_pass_stale(tmp_path):
    idx = fakes_evidence.evidence_index(tmp_path, stage="3", contract="d" * 40)
    cat = evidence_index.load_exit_catalog()
    evidence_index.add_entry(idx, fakes_evidence.entry(tmp_path, "S3-ROLLBACK-LINUX", "PASS", platform="linux", contract_revision="c" * 40),
                             catalog=cat)
    assert _status(idx, tmp_path, cat, "S3-ROLLBACK-LINUX")[0] == "STALE"


def test_newer_canary_report_revokes_earlier_pass(tmp_path):                 # 只驗 item；其他必要項未滿，stage 仍 BLOCKED
    idx = fakes_evidence.evidence_index(tmp_path, stage="3", contract="c" * 40)
    cat = evidence_index.load_exit_catalog()
    old = fakes_evidence.entry(tmp_path, "S3-CANARY-LINUX", "PASS", platform="linux", n=1,
                               ledger_through=fakes.ts(20, 0), ledger_records=5000)
    evidence_index.add_entry(idx, old, catalog=cat)
    assert _status(idx, tmp_path, cat, "S3-CANARY-LINUX")[0] == "SATISFIED"
    new = fakes_evidence.entry(tmp_path, "S3-CANARY-LINUX", "INSUFFICIENT", platform="linux", n=2,
                               ledger_through=fakes.ts(21, 0), ledger_records=5002)   # 帳本新增 pid 變更快照對 → open incident
    evidence_index.add_entry(idx, new, catalog=cat)
    status, reasons = _status(idx, tmp_path, cat, "S3-CANARY-LINUX")
    assert status == "MISSING"
    assert any(r.startswith(f"linux: superseded: latest canary report {new.entry_id} is INSUFFICIENT") and old.entry_id in r
               for r in reasons)
    st = evidence_index.stage_status(evidence_index.load_index(idx), "3", catalog=cat, evidence_root=tmp_path / "docs/rust-refactor/evidence", cases={})
    assert st["items"]["S3-CANARY-LINUX"]["status"] == "MISSING"
    assert st["items"]["S3-CANARY-LINUX"]["satisfying_entries"] == []
    assert st["result"] == "BLOCKED"
    closed = fakes_evidence.entry(tmp_path, "S3-CANARY-LINUX", "PASS", platform="linux", n=3,
                                  ledger_through=fakes.ts(22, 0), ledger_records=5003)  # 事故結案後的新報告
    evidence_index.add_entry(idx, closed, catalog=cat)
    st = evidence_index.stage_status(evidence_index.load_index(idx), "3", catalog=cat, evidence_root=tmp_path / "docs/rust-refactor/evidence", cases={})
    assert st["items"]["S3-CANARY-LINUX"]["status"] == "SATISFIED"
    assert st["items"]["S3-CANARY-LINUX"]["satisfying_entries"] == [closed.entry_id]


def test_canary_current_report_ordered_by_ledger_not_ingest_time(tmp_path):  # R3-F1：重新匯入舊 PASS 報告不得復活
    idx = fakes_evidence.evidence_index(tmp_path, stage="3", contract="c" * 40)
    cat = evidence_index.load_exit_catalog()
    evidence_index.add_entry(idx, fakes_evidence.entry(tmp_path, "S3-INCIDENTS-CLOSED", "INSUFFICIENT", platform="linux", n=1,
                                                       ledger_through=fakes.ts(21, 0), ledger_records=5002), catalog=cat)
    evidence_index.add_entry(idx, fakes_evidence.entry(tmp_path, "S3-INCIDENTS-CLOSED", "PASS", platform="linux", n=5,   # 匯入較晚
                                                       ledger_through=fakes.ts(20, 0), ledger_records=5000), catalog=cat)
    evidence_index.add_entry(idx, fakes_evidence.entry(tmp_path, "S3-INCIDENTS-CLOSED", "PASS", platform="windows"), catalog=cat)
    status, reasons = _status(idx, tmp_path, cat, "S3-INCIDENTS-CLOSED")
    assert status == "MISSING"
    assert any(r.startswith("linux: superseded: latest canary report ") for r in reasons)
    assert not any(r.startswith("windows: ") for r in reasons)


def test_sideloaded_file_retarget_cannot_reuse_pass(tmp_path):              # R3-F2：受測後加旁載檔再重設 target，舊 PASS 不得沿用
    # 需 from tools.stage3 import ab_manifest；from tools.stage3.reason_codes import HarnessError
    idx = fakes_evidence.evidence_index(tmp_path, stage="3", contract="c" * 40)
    cat = evidence_index.load_exit_catalog()
    b = tmp_path / "bundles" / "linux"
    doc = json.loads((b / "release-manifest.json").read_text(encoding="utf-8"))
    old = fakes_evidence.entry(tmp_path, "S3-ROLLBACK-LINUX", "PASS", platform="linux", n=1)
    tgt0 = evidence_index.load_index(idx)["stage_targets"]["3"]["linux"]
    assert old.bundle_tree_sha256 == tgt0["bundle_tree_sha256"] == ab_manifest.bundle_tree_sha256(b)
    assert old.runtime_tree_sha256 == tgt0["runtime_tree_sha256"] == ab_manifest.runtime_tree_sha256(b)
    evidence_index.add_entry(idx, old, catalog=cat)
    assert _status(idx, tmp_path, cat, "S3-ROLLBACK-LINUX")[0] == "SATISFIED"
    (b / "bin" / "version.dll").write_bytes(b"MZ")                          # 未列於 manifest 的旁載檔
    assert ab_manifest.verify_bundle(b, doc, label="linux") == []           # 只看宣告 component：照樣通過
    original_index = idx.read_bytes()                                      # 留原輪次副本，供下方獨立 tree 竄改反例
    new_round = evidence_index.begin_candidate_round(idx, rc_tag=tgt0["rc_tag"], set_by="t", now=fakes.ts(29, 0))
    before = idx.read_bytes()
    with pytest.raises(HarnessError) as ei:                                 # 新輪次身分合法，仍須拒絕同 manifest 換 tree
        evidence_index.set_target(idx, stage="3", platform="linux", release_manifest=b / "release-manifest.json",
                                  contract_revision="c" * 40, tool_revision="t" * 40, case_list_sha256="0" * 64,
                                  set_by="t", now=fakes.ts(30, 0), bundle_dir=b, archive=fakes.rc_archive(b),
                                  candidate_round_id=new_round)
    assert ei.value.code == "HARNESS_ARTIFACT_MISMATCH"
    assert "bundle tree changed under same manifest: linux" in str(ei.value)
    assert idx.read_bytes() == before
    # 獨立子情境：在原輪次副本僅竄改 tree，隔離驗內容守門，不能讓換輪拒絕掩蓋 tree 反例
    raw = json.loads(original_index)
    raw["stage_targets"]["3"]["linux"]["bundle_tree_sha256"] = ab_manifest.bundle_tree_sha256(b)
    raw["stage_targets"]["3"]["linux"]["runtime_tree_sha256"] = ab_manifest.runtime_tree_sha256(b)
    idx.write_text(json.dumps(raw), encoding="utf-8")
    status, reasons = _status(idx, tmp_path, cat, "S3-ROLLBACK-LINUX")
    assert status == "STALE"
    assert f"linux: bundle tree differs from target: {old.entry_id}" in reasons
    st = evidence_index.stage_status(evidence_index.load_index(idx), "3", catalog=cat, evidence_root=tmp_path / "docs/rust-refactor/evidence", cases={})
    assert st["items"]["S3-ROLLBACK-LINUX"]["satisfying_entries"] == []
    assert st["result"] != "PASS"
```

| 測試名 | 斷言 |
|---|---|
| `test_non_cumulative_pass_not_superseded` | 範圍釘住（R3-F1 只改累計型）：`S3-ROLLBACK-LINUX`（`drill-report`）先 PASS（n=1）後 INSUFFICIENT（n=2）→ 仍 `SATISFIED`、`satisfying_entries` 為 n=1 的 entry_id |
| `test_canary_entry_requires_ledger_version` | `S3-CANARY-LINUX` 的 PASS entry `ledger_through=None` 或 `ledger_records=None` → `HARNESS_EVIDENCE_INGEST_INVALID`；`S3-ROLLBACK-LINUX` 的 entry 帶 `ledger_records=1` → 同上；index 檔位元組不變 |
| `test_canary_fail_still_sticky_under_latest_rule` | `S3-CANARY-WINDOWS` 先 FAIL（`ledger_records=10`）後 PASS（`ledger_records=20`、`ledger_through` 較晚）→ `FAIL`（步驟 3 先於 3a） |
| `test_unknown_item_rejected` | `add_entry` item `S9-X` → `HARNESS_EVIDENCE_UNKNOWN_ITEM` |
| `test_removed_stage3_longrun_ids_cannot_satisfy_exit` | 對兩個舊 `S3-L3-AB-48H-*` ID 參數化：正式 catalog 無該項；直接新增或帶有效歷史 entry 的 reuse_of 新增均 `HARNESS_EVIDENCE_UNKNOWN_ITEM`，index 位元組不變；既有歷史資料不改寫，stage_status 不把歷史長跑算成現行 S3 required 的 satisfying_entries |
| `test_duplicate_entry_rejected` | 同 entry 加兩次 → `HARNESS_EVIDENCE_DUPLICATE` |
| `test_check_index_append_only_all_entries`（R9-01） | 參數化一般 PASS／FAIL／不足及 restricted FAIL，刪整列、改任一欄或改內容後重算 entry_id 均回違規；重複 ID／缺 entries／不合法結構也拒絕。只增新列、entries 列序調整、重排物件鍵／JSON 排版可回空清單，輸入不變；不因舊 artifact 或非 FAIL 略過比較 |
| `test_pr_ci_rejects_index_history_rewrite`（R9-01；`test_stage3_evidence_history.py`） | 在真實暫存 Git repo 的 merge-base 已有 restricted FAIL、required／legacy 全 PASS；後續多筆證據提交參數化刪除或改寫該 FAIL（重算 entry_id 與核准 index hash，head 仍為合法完整 JSON），執行 tests.yml 的對應檢查步驟必失敗。分支整合保留所有 base entries 並追加則通過；新 artifact／新輪次及兩平台完整重跑、保留舊 FAIL 的對照通過。純函式不驗產品 PASS，後者正式 gate 的完整對照由 T16 承接 |
| `test_pr_ci_rejects_fail_added_then_removed`（R10-01；同 process_rpc 檔） | 真實暫存 Git repo 的 RC 與 merge-base 均無 FAIL；PR 第一個提交追加一般／restricted FAIL，後續提交參數化刪列或改寫（含重算 entry_id／核准 hash），執行 tests.yml 實際 CI 步驟必拒絕；最終 index 與 base 位元組完全相同、最終 diff 無 index 時仍必觸發且失敗。保留 FAIL、只追加的對照通過；產品／發布全路徑由 T16 接續 |
| `test_pr_ci_checks_merge_parents_and_force_push`（R10-01；同 process_rpc 檔） | 真實 Git merge 的第一父節點無 FAIL、另一父節點含 FAIL，合併提交丟失／改寫該列必拒絕；保留各父全部 entries 的對照通過。force-push 改變 PR 範圍後須對新 head 重跑逐提交步驟，不能使用舊綠燈；新範圍仍有先增後刪時拒絕，合法只增可通過 |
| `test_pr_ci_index_base_fail_closed`（R9-01；同 process_rpc 檔） | base commit 可讀且原無 index 的首次新增可通過；base ref 不存在、merge-base 無法取得、shallow／缺物件／歷史不連續、base index 壞 JSON、head 刪檔／壞 JSON 均失敗，不以空集合略過。範圍內任一提交／父物件不可讀亦失敗；驗 docs-only index 變更及最終 diff 無 index 仍必執行該 CI 步驟 |
| `test_pass_without_files_rejected` | `files=()` 的 PASS → `HARNESS_EVIDENCE_INGEST_INVALID` |
| `test_manual_pass_rejected_for_tool_items` | `producer="manual"` 的 PASS 於 `S3-ROLLBACK-LINUX` → `HARNESS_EVIDENCE_INGEST_INVALID`；於 `S24-P2-1-MCU-FLASH`（`manual-procedure`）→ 接受 |
| `test_wrong_platform_rejected` | `S3-ROLLBACK-LINUX` 的 entry `platform="windows"` → `HARNESS_EVIDENCE_INGEST_INVALID` |
| `test_skip_is_not_pass` | 只有 SKIP → `MISSING` |
| `test_tool_revision_change_stale` | target `tool_revision` 與 entry 不同 → `STALE` |
| `test_case_list_change_stale` | `S3-L2-FULL-AB-LINUX` 的 entry `case_list_sha256` 與 target 不同 → `STALE` |
| `test_target_rejects_shrunken_required_cases`（R4-01） | 只改 `win-task-logon-trigger` family、原 cases.lock.json 及其集合／其他屬性不變，嘗試以新 tool revision／新輪次設定 target，仍因分母鎖驗證失敗而拒收且 index 不變；另驗手改鎖刪舊 ID 也不能靠新鎖 SHA 過關 |
| `test_required_cases_lock_growth_stales_old_entries`（R4-01） | 合法只增一個必要 ID 後，兩平台舊 target／entry 不能 SATISFIED；須新共同輪次及兩平台 target、新完整原始執行證據才通過。缺鎖／seed 附件或 hash 錯均不能 PASS，先前可信 FAIL 仍優先 |
| `test_xfail_requires_unexpired_sentinel` | `cases` 該案 `expected:"XFAIL"`、sentinel `expires` 晚於 produced_at → `SATISFIED`；過期 → `MISSING`；`expected:"PASS"` 的案例（例如目前的 f4）→ `MISSING` |
| `test_hash_mismatch_detected` | `evidence_root` 中檔案被改 → `HASH_MISMATCH`；檔案被刪 → `HASH_MISMATCH` |
| `test_reuse_by_runtime_digest` | 使用獨立測試 catalog 的兩個非 S3 歷史 gate-report 項（stage 1B／2.4，允許相同必要範圍沿用），不改正式目錄／歷史；由同一 runtime、只差 metadata 的兩個 manifest／bundle 實際量測 tree，artifact_id 不同但其餘必要身分全同、來源檔案完整 → `SATISFIED`；`workload_sha256` 不同 → `STALE`。此 fixture 不含任何 S3 長跑項 |
| `test_reuse_requires_runtime_tree_match`（R3-F2） | 同上歷史 fixture，來源 entry 的 runtime tree 為「同一 bundle 多一個 `bin/version.dll`」重算的值（runtime_digest 仍相同）→ `STALE`，reasons 含 `"linux: reuse identity differs: runtime_tree_sha256"`；來源 tree 為 None（其歷史 target 未傳 bundle_dir）→ 同樣 `STALE` 與同一 reason |
| `test_entry_tree_none_against_tree_target_stale`（R3-F2） | Stage 3 target 記有 tree，entry 以 `bundle_tree_sha256=None, runtime_tree_sha256=None` 覆寫的 PASS → `STALE`；僅 `runtime_tree_sha256` 不同 → `STALE`；非 Stage 3 且未傳 bundle_dir 的 target（無 tree）下兩欄為 None 的 PASS → `SATISFIED`（既有行為不變） |
| `test_reuse_of_failed_or_missing_entry_stale` | 被引用 entry 為 FAIL、不存在、或其檔案被刪 → `STALE` |
| `test_reuse_cycle_stale` | A `reuse_of` B、B `reuse_of` A → `STALE`（reasons 含 `reuse cycle`） |
| `test_stage_blocked_until_all_required_items` | 必要項只有部分 SATISFIED → BLOCKED；全部必要項 SATISFIED、三個 reference 無證據 → PASS，逐 item 仍 MISSING／NO_TARGET，不偽造 PASS |
| `test_stage_status_lists_satisfying_entries` | SATISFIED 項的 `satisfying_entries` 含對應 entry_id |
| `test_set_target_per_platform_appends_history` | 僅對非 S3（stage 2.4）驗 linux、windows 各設一次、linux 再設一次 → target_history 長 3、該 stage 的 linux 為最後一次、windows 不受影響；Stage 3 改由共同輪次測試，不能獨立重設 |
| `test_set_target_stage3_records_bundle_tree` | `make_bundle(stage="3")` 後先開共同輪次，再 `set_target(stage="3", candidate_round_id=<目前 ID>, bundle_dir=b, archive=rc_archive(b), release_manifest=b/"release-manifest.json")` → `stage_targets["3"]["linux"]["bundle_tree_sha256"] == ab_manifest.bundle_tree_sha256(b)`、`["runtime_tree_sha256"] == ab_manifest.runtime_tree_sha256(b)`（Task 3 實作，非替身）；同一未變 bundle 在同輪重設 → 拒絕、index 不變；先 begin_candidate_round 再凍結兩平台則接受，但舊 PASS 一律 STALE，須以新 context 真正重跑 |
| `test_candidate_round_requires_both_targets`（R3-01） | begin_candidate_round 後兩平台舊 target／entries 均不能滿足新輪次；只凍結 linux 時 run_context／ingest 拒絕、stage_status 不能 PASS；兩平台同輪同鎖才可執行；未知／舊輪次 ID、同輪重設平台或共享鎖不一致均拒絕且 index 不變 |
| `test_round_id_and_archive_are_entry_identity`（R3-01） | 前後兩輪 Windows archive／manifest／tree 全相同，舊 Windows entry 仍 STALE、satisfying_entries 為空；只改 archive bytes 而版本根相同也不能沿用；直接改 entry 輪次／archive 而原始 context 未改，重驗 files 時仍不能 SATISFIED |
| `test_old_round_fail_still_blocks_same_artifact`（R3-01） | 開新輪次／改 catalog／tool，原 artifact 的正式 FAIL 仍使 stage FAIL；必須 rc.N+1、替換失敗 artifact 並對兩平台新 context 全套重跑；reference 的可信 FAIL 同樣不能洗掉 |
| `test_od09_and_legacy_round_exceptions`（R3-01） | 換輪不重寫 OD-109 acceptance／freeze 報告／候選歷史，重新唯讀核對後可各登錄兩平台 S3-OD09 核對 entry；合法歷史 stage target／reuse 義務不加 S3 輪次，不能抵 S3 執行集合 |
| `test_set_target_same_manifest_new_tree_refused`（R3-F2） | `stage="2.4"`、傳 `bundle_dir` 設一次後，在 bundle 新增 `assets/extra.txt`（manifest 不動）再設一次 → `HarnessError`，`code == "HARNESS_ARTIFACT_MISMATCH"`、detail 含 `"bundle tree changed under same manifest: linux"`；index 檔位元組不變（Stage 3 情境由 `test_sideloaded_file_retarget_cannot_reuse_pass` 釘住） |
| `test_set_target_stage3_requires_bundle_dir` | `stage="3"`、`bundle_dir=None` → `HarnessError`，`code == "HARNESS_MANIFEST_INVALID"`；index 檔位元組不變 |
| `test_set_target_stage3_refuses_drifted_bundle` | 建 bundle 後改寫 `bin/serialwrapd`（manifest 不動）→ `HarnessError`，`code == "HARNESS_ARTIFACT_MISMATCH"`、detail 含 `"release component sha256 mismatch: linux daemon.launcher"`；index 檔位元組不變 |
| `test_set_target_stage3_manifest_outside_bundle` | `release_manifest` 指向 bundle 外的同內容複本 → `HarnessError`，`code == "HARNESS_MANIFEST_INVALID"` |
| `test_environment_id_requires_keys` | 缺 `av_product` → `ValueError`；鍵順序不同 → 同一 id |
| `test_index_file_stable_format` | 寫出的 index.json `== dumps_report(json.loads(...))` |
| `test_render_report_marks_owner_blocked` | 報告中 owner_blocked 項目帶「BLOCKED-OWNER」字樣 |
| `test_legacy_scope_covers_all_required_obligations` | scope 少任一歷史 required item／both 的任一平台、漏來源必要義務、重複 key、少核定紀錄或 hash 錯 → BLOCKED，set_target(stage=3) 拒絕；合格 scope 可凍結 target，即使 resolutions 尚有 pending |
| `test_legacy_resolution_revalidates_evidence` | retest／reuse 分別驗缺 entry、過期 tool／case／L1 鎖／sentinel、來源 target 改變、附件遺失／錯 hash、reuse 循環 → BLOCKED；不得改分母。完整且仍有效的歷史證據才解決對應 key |
| `test_legacy_new_od_requires_exact_named_scope` | 無新 OD、無具名核定、錯原 OD／key／平台／範圍 hash、只說延後、缺替代證據或試圖豁免安全／抵銷 FAIL → 不得 PASS；精確且有完整證據的有效裁定才解決義務 |

- [ ] **Step 2：Run** `python3 -m pytest -q tests/test_stage3_evidence_index.py tests/test_stage3_evidence_history.py` → Expected: FAIL（`ImportError`）。
- [ ] **Step 3：實作**（agy）依規則；index 寫入用 `atomic_write_text(dumps_report(...))`；加入純函式及 tests.yml 的逐提交／各父節點接線與範圍觸發；依 P0 T14 分別在兩個測試檔頭寫 `pytestmark`。
- [ ] **Step 4：Run** 同上 → Expected: PASS；PR CI 須留下實際 base／head 範圍、逐提交／各父節點及最終 merge-base 比對的 index 只增檢查紀錄，含最終 diff 為空與 force-push 重跑反例，不以函式單測代替接線驗收。
- [ ] **Step 5：commit** `feat(stage3): 新增 Stage 0～3 出口證據索引與分平台判定`（files 含 `tests/fakes_evidence.py`、`tests/test_stage3_evidence_history.py` 及 `.github/workflows/tests.yml`）。

---

## Task 14B：證據 ingest（`tools/stage3/evidence_ingest.py`）

**測試責任：** gb10 的 Claude session（先提交紅燈測試）
**實作責任：** gb10 的 Claude session；terra 獨立審查一至兩輪，重型／原生執行交編排者或 a250113
**Changelog fragment:** `changelog.d/rust-p9-14b-evidence-ingest.md`
**BLOCKED-OWNER:** BO-P9-01（Windows 原生 COM 的逐案開埠來源）、BO-P9-14（真實報告的登錄）、BO-P9-19（受限必要來源的公開替代驗證；已核實 restricted FAIL 的正式登錄不必等裁決）。

出口證據的 `result` 不得由操作者自行宣稱：ingest 解析產生工具自己的報告、推導結果、核對身分。來源核實可在非公開位置讀原始包；複製到公開 `evidence_root` 前，必須按 §0.4 檢查全部引用及可公開性；除指定 revision 靜態種子及其來源欄位依該節例外核對外，僅收 manifest／去識別摘要／hash。原始包、機敏內容或無法證成必要斷言的 hash-only 替代均拒收，不整棵複製來源目錄；非 FAIL／無可信 FAIL 時 index／公開檔案不變，已核實產品／安全 FAIL 則依下文公開前拒收規則登錄 restricted 正式 FAIL。

**OD-113 移植驗收（M4／整合契約 1、2、4、5、6）**：一個 Task PR 在 T13／T16 後完成必要 kinds，以及 T5B 已交付的 Windows loader→adapter→前後量測→真實 ingest 完整正反例、T6／T15 串接；不能把這些推回 M2 當未交付前置，也不能只以 monkeypatch ingest 充數。不 eager import T8～T12。Canary JSON 推導與原始事故核實以本 Task 自有固定格式帳本／WAL／量測／context fixture 驗證，交付 stdlib 來源核實模組；policy 未凍結／變更不得遮掉可信 FAIL，僅匯平台項亦須保全。真實 collector／帳本→gate→ingest 整合測試由選配 T12 補，不以 T8～T12 作 M4 前置（R6-01）。realhw required 集合讀 T1 凍結的逐出口／平台 ID 鎖，禁止可變 family 或 `meta.tiers` 縮分母；合併所有 runner 原始輸出並保留 provenance，缺 remote／native／任何 required case、重複列／錯 artifact 均不能 PASS。registration、T15、ingest 若需歷史帳本必用同一份完整前綴／歷史錨點。依 A8 及 §0.4 收錄全部可公開必要引用，保留乾淨 hosted checkout 的完整重驗正向驗收；受限必要來源無可核驗替代時，此正向驗收標 BO-P9-19 阻擋，不能減少來源、只上傳 hash、用本機原檔回填或宣稱已完成。缺任一必要附件／錯 SHA／錯 stage 仍拒收。

**T15 交接：帳本檢查點與原報告 SHA**（owner：gb10 的 Claude session，與本 Task 實作責任相同；依 2026-11-29 T15 威脅模型追認的條件 2）

- **共用來源**：`od09-freeze` ingest 與 T15 共用同一份 run context 檢查點。呼叫 `od09_consume.derive_freeze_report(..., checkpoint_file=..., expected_report_sha256=...)` 時，`expected_report_sha256` 取 Stage 0 `S0-OD09-DEFERRED-FROZEN` 的 SHA；T15 在導出結果前核對原報告 bytes。
- **驗收**：紅燈先行，測試名稱固定：
  - `test_ingest_od09_uses_run_context_checkpoint`：以 run context 的檢查點呼叫 T15。檢查點與帳本不符、過期或缺檔 → `HARNESS_EVIDENCE_INGEST_INVALID`，index bytes 不變。
  - `test_ingest_od09_rejects_report_sha_mismatch`：原報告 bytes 與 Stage 0 SHA 不符 → 同上的錯誤碼，index bytes 不變。
  - 對照組：檢查點正確、原報告未變時寫入 entry，T15 與 ingest 算出的 earliest start 相同。

**Files:**
- Create: `tools/stage3/evidence_ingest.py`、`tools/stage3/canary_provenance.py`（獨立 stdlib 模組，核實 Canary 事故原始來源，不 import T8～T12 或 evidence_ingest；本 Task 自有 fixture 驗，M3 T12 共用）
- Modify: L1 產生端 `tests/conftest.py` 的 resource-report hook、`scripts/rust/cargo_l1_results.py`、`tests/acceptance/l1_results.schema.json` 與其測試（R3-01／02：執行前 context、原始逐案失敗／phase 來源、結束封存清單；不改 judge 的 PASS／INVALID 判準）。必要 native／其他報告若尚未記 context，也在本 PR 完成產生端接線及對應 schema，相同 lineage 必回收，不能僅在 ingest 補 metadata。
- Create: `tests/fakes_l1.py`（本 Task 自有替身：L1 凍結集合與每平台 selector、`l1-results.v1` 報告與一致的 junit XML 產生器；`full_pass(lock, set_id, platform)` 依該組凍結 selector 寫報告 argv，pytest 另加執行入口 token；selector 在生成報告前固定，負向測試不得跟著錯誤報告改鎖；R5-F3、R2-01）
- Marker（P0 T14 檔內 `pytestmark`，非 YAML 登錄）：（`test_stage3_evidence_ingest.py: {class: core_portable, resources: [memory_only]}`）
- Test: `tests/test_stage3_evidence_ingest.py`

**Interfaces — Consumes:** Task 14；Task 6 `ab-report.json`；Task 12 `canary report` 輸出（`CanaryGate` 的 JSON）；Task 13 `drill-report.json`；P2 Task 16 `python3 -m realhw.acceptance.od09_freeze freeze --out` 輸出（經 Task 15 `od09_consume.derive_freeze_report` 判定）；P2 `release-gate.json`、func-test 報告目錄、bridge 自測報告；TestPilot／realhw `report.json`；pytest junit XML＋`SW_RESOURCE_REPORT` JSON；P2 Task 10 `realhw.deployed_content`（`SCHEMA`、`measure`，以及各報告內 `deployed_content` 的 `{"start","end"}` 位置，R5-F4）。
**Interfaces — Produces:**

```python
KINDS: tuple[str, ...] = ("junit", "functest-report", "bridge-selftest", "regression-report", "realhw-report", "gate-report",
                          "ab-report", "canary-report", "drill-report", "od09-freeze", "manual-procedure")
TREE_EXEMPT_KINDS: frozenset[str] = frozenset({"od09-freeze", "bridge-selftest"})
    # 不執行任何 serialwrap artifact 的證據（acceptance 凍結報告、bridge 工具自測）：沒有受測內容可量，entry 兩個 tree 欄位取 target 值，只作索引綁定
TREE_REQUIRED_KINDS: frozenset[str] = frozenset(KINDS) - TREE_EXEMPT_KINDS
    # = {"junit","functest-report","regression-report","realhw-report","gate-report","ab-report","canary-report","drill-report","manual-procedure"}
    # 凡執行受測 artifact 的證據，產生端都必須量測並記錄**實際使用的那份安裝**的 bundle_tree_sha256／runtime_tree_sha256；ingest 一律不以 target 值回填。
    # (i) ab／canary／drill（R4-F1）：derive 缺任一鍵或值非 64hex → INGEST_INVALID（不論 target 有無 tree）。
    # (ii) 其他六種（R5-F4）：報告必帶 deployed_content（P2 Task 10 bracket；位置見推導表），鍵缺漏或結構不是 {"start","end"} → INGEST_INVALID（不論 target 有無 tree）；
    #     start／end（多個 bracket 時為全部）中任一 error 非 None 或 digest 為 None → Derived 兩個 tree 為 None（「未量測」）；全部已量測但任兩者的
    #     bundle_tree_sha256／runtime_tree_sha256／release_manifest_sha256 不同 → INGEST_INVALID "deployed content changed during run"；
    #     已量測且 Derived.artifact_id 非 None 而 release_manifest_sha256 ≠ artifact_id → INGEST_INVALID "deployed manifest differs from report artifact"；
    #     報告另記 CLI 身分（realhw／TestPilot meta.cli_identity.sha256、func-test artifacts.cli.sha256）時須等於 cli_sha256，否則 INGEST_INVALID "deployed cli differs from report cli"（量測的必須是受測那支 CLI）
    #     daemon 映像（R5 審查後續：只量 CLI 安裝樹時「release CLI＋repo Python daemon」也會得到等於 target 的指紋）：
    #       junit／functest（由受測工具 spawn daemon）：start／end 的 daemon_resolved 為 None（未設 SERIALWRAP_DAEMON_EXE、error "daemon_env_missing"）→ 未量測；
    #       realhw／regression／gate／manual（使用既有 daemon）：daemon_live 為空或任一筆 error 非 None → 未量測；
    #       已量測但 daemon_live 任一筆 in_install 為 false、或 image_sha256 不等於該安裝 manifest 的 components.daemon.launcher.sha256／runtime.sha256
    #       → INGEST_INVALID "deployed daemon differs"（start／end 的 error 為 "daemon_outside_install"／"daemon_mismatch" 時亦同，不視為未量測）；
    #     Windows 穩定 bin（B5，R5 審查後續）：start／end 的 entry_dir_sha256 須相同（不同 → "deployed content changed during run"），
    #       error 為 "entry_dir_extra: …"／"entry_copy_mismatch: …" → INGEST_INVALID "deployed entry dir differs"
class DeployedTree(NamedTuple):    # derive 內部輔助的回傳型別
    bundle_tree_sha256: str | None
    runtime_tree_sha256: str | None
def deployed_tree(brackets: Sequence[Mapping[str, Any] | None], *, kind: str, artifact_id: str | None,
                  cli_sha256: str | None) -> DeployedTree
    # 上列 (ii) 規則的唯一實作；brackets 為報告中所有 deployed_content（junit／realhw／regression／gate／manual 各 1 個，functest 每個 case run 1 個）；
    # 任一元素為 None（鍵存在但值為 null，例如 SW_RESOURCE_REPORT 未設 SERIALWRAP_CLI_EXE）視為「未量測」；鍵缺漏由呼叫端先擋（INGEST_INVALID）
    # kind 決定 daemon 映像的判定來源（上列 junit／functest 看 daemon_resolved，其餘看 daemon_live）；manifest_doc 由 artifact_id 對應的安裝 manifest 提供
@dataclass(frozen=True)
class Derived:                    # 唯一定義在 T1 的 tools/stage3/derived.py；本模組再匯出
    result: str                     # RESULTS 之一
    candidate_context: Mapping[str, Any] | None  # Stage 3 執行報告必填，取自執行前封存的原始 context；歷史／od09-freeze 為 None
    artifact_id: str | None         # 報告內記錄的受測 artifact（無則由 --release-manifest 提供並交叉核對）
    contract_revision: str | None
    tool_revision: str | None
    case_list_sha256: str | None
    required_cases_sha256: str | None  # Stage 3 執行報告由原始 context 讀取；歷史／od09-freeze 為 None
    workload_sha256: str | None
    bundle_tree_sha256: str | None  # 產生端報告記錄的實際受測內容指紋（R3-F2／R4-F1）：ab-report 取 B 側 sides[1].bundle_tree_sha256；canary-report 取報告頂層
    runtime_tree_sha256: str | None #   bundle_tree_sha256／runtime_tree_sha256（collector 快照量測、gate 只計相符者）；drill-report 取 current_bundle_tree_sha256／
                                    #   current_runtime_tree_sha256（D1 量測）——這三者必填，缺 → INGEST_INVALID；
                                    #   junit／functest／regression／realhw／gate／manual-procedure 取 deployed_tree(報告內 deployed_content…)（產生端 P2 measure 的實測，R5-F4），
                                    #   未量測時為 None（target 記有 tree 時 ingest 拒收，見下）；只有 TREE_EXEMPT_KINDS 兩者恆為 None
    xfail_cases: tuple[str, ...]
    started_at: str
    files: tuple[Path, ...]         # 來源核實所得的必要檔候選；公開複製前逐檔驗 §0.4，不能整棵樹搬入或靜默略去必要原檔
    ledger_through: str | None      # 僅 canary-report：報告的 ledger_through（鍵缺漏 → HARNESS_EVIDENCE_INGEST_INVALID）；其他 kind None
    ledger_records: int | None      # 僅 canary-report：報告的 ledger_records（鍵缺漏或非 int → 同上）；其他 kind None
    l1_set_sha256: str | None       # 僅 junit（R5-F3）：P2 l1_judge 回傳的 required_sha256（該 item.required_l1_set 該平台凍結 nodeids）；其他 kind None
    l1_verdict: Mapping[str, Any] | None   # 僅 junit：P2 l1_judge.judge 的完整回傳（missing／skipped_required／duplicates…），完整回傳先留非公開包；entry.note 及公開 l1-verdict.json 只收依 §0.4 檢查的去識別摘要／manifest／hash，不能原樣搬入敏感診斷
    verified_failures: tuple[Mapping[str, Any], ...]  # 已獨立核實身分與原始來源的產品／安全失敗；L1 INVALID→FAIL 及 canary-report FAIL 必須非空（R6-01）
    note: str
def derive(kind: str, report: Path, *, item: ExitItem, cases: Mapping[str, dict], lock: Mapping[str, Any],
           release_manifest: Path | None, platform: str, l1_lock: Mapping[str, Any] | None = None,
           required_lock: Path | None = None) -> Derived
    # l1_lock：P2 tests/acceptance/l1_required.lock.json 內容（None 時讀 repo 該檔）；只有 kind=="junit" 使用
    # required_lock：T1 逐出口 ID 鎖路徑（None 時讀同 repo 受治理鎖）；先驗原位元組 SHA，Stage 3 分母只取該出口／平台的凍結 ID
def ingest(index_path: Path, *, kind: str, item_id: str, platform: str, report: Path, evidence_root: Path,
           catalog: Mapping[str, ExitItem], cases: Mapping[str, dict], lock: Mapping[str, Any], environment: Path,
           release_manifest: Path | None = None, reuse_of: str | None = None, now: str,
           l1_lock: Mapping[str, Any] | None = None, required_lock: Path | None = None) -> EvidenceEntry | RestrictedFailEntry
```

`derive` 推導表（核心報告無法解析、身分／失敗來源必要結構欄位缺漏或所引用的失敗證據檔不存在 → `HarnessError("HARNESS_EVIDENCE_INGEST_INVALID")`；案例集合缺案／SKIP／runner INFRA 是完整性診斷，不能據此拒收已有充分身分與原始證據支持的 FAIL）：

| kind | 讀取 | result |
|---|---|---|
| `junit` | junit XML＋同目錄 `resource-report.json`（`SW_RESOURCE_REPORT` v2＝P2 `l1-results.v1`；cargo 類 L1 為 P3 `cargo_l1_results.py` 的同格式輸出，無 junit 時 junit 計數核對略過） | **R5-F3／R3-02：不以 `tests>0`／無 failure 判定，也不讓 INVALID 遮掉已成立 FAIL**。分母仍取 `l1_judge.required_for(l1_lock, item.required_l1_set, platform)`；同組 frozen selector 必須通過形狀檢查，絕不從報告回填。對合法 selector 呼叫 `v = l1_judge.judge(report, required, platform=platform, selector=selector, junit=<junit 計數>)`，原樣保存完整 v；其 PASS／FAIL／INSUFFICIENT 維持既有映射。`v.verdict==INVALID` 或 selector 本身缺失／不合法時，另依下列獨立來源規則核實：有可信產品／安全失敗 → Derived.result=FAIL，保留原 INVALID／selector 診斷及 verified_failures；無可信失敗 → INGEST_INVALID。平台、artifact 或失敗來源無法信任時仍拒收。只有全數完整且 P2 judge PASS 才能 PASS；argv 正規化仍完全委派 P2，不呼叫 selector=None 或新增第二個完整性判定器。`Derived.l1_set_sha256 = v["required_sha256"]`（未能呼叫 judge 的 selector 結構錯誤，用 P2 set_sha256 記錄仍可讀的 frozen nodeids；集合缺失而有可信失敗時記空集合 hash，絕不據此 PASS）；`l1_verdict` 原樣保全，`case_list_sha256=None` |
| `functest-report` | func-test `--report-dir` 樹 | 每個必要 L1.5 案例（Stage 3 取逐出口 ID 鎖；其他 stage 沿既有 `required_case_set`）都有 run，且全部 `comparison.json.verdict=="PASS"`、`bridge-manifest.closed_cleanly` → PASS；任一 FAIL／invariant FAIL → FAIL；缺案例或 `INSUFFICIENT_EVIDENCE` → INSUFFICIENT |
| `bridge-selftest` | P2 bridge 自測報告 | 自測報告 `qualified is True` → PASS；否則 FAIL |
| `regression-report`／`realhw-report` | TestPilot／realhw `report.json` | 先收集已驗證身分的產品／安全 FAIL，依 T7 B 側／sentinel 規則判 FAIL／XFAIL；已成立 FAIL 優先於其他案缺失、重複、未知 verdict、必要 SKIP 或 runner INFRA，診斷全留。無 FAIL 時才按單側完整性給 INSUFFICIENT；全部必要案例 PASS（或核准 XFAIL）且完整才 PASS |
| `gate-report` | P2 `release-gate.json` | baseline 模式：`baseline_result`（PASS／FAIL／INSUFFICIENT_EVIDENCE→INSUFFICIENT）；candidate 模式：`release_gate_result`（PASS→PASS、FAIL→FAIL、INSUFFICIENT_EVIDENCE／BLOCKED→INSUFFICIENT）；`engine_result.verdict=="FAIL"` 一律 FAIL；artifact 由 `--release-manifest` 提供，且其 `components.cli.sha256` 必須等於 `run.cli_identity.sha256` |
| `ab-report` | Task 6 `ab-report.json` | 先依 T7 規則核對失敗來源；有已成立 FAIL 即推導 FAIL，若外層 verdict 不同只加不一致診斷，不以拒收／INFRA 抹去該 FAIL。無已成立 FAIL 時，`verdict=="PASS"` 且完整才 PASS；外層宣稱 FAIL 卻無可驗證來源 → INGEST_INVALID，不以 rc／外層字串製造產品 FAIL；其他→INFRA_ERROR。artifact＝B 側 `release_manifest_sha256`；`bundle_tree_sha256`／`runtime_tree_sha256`＝B 側同名欄位（R3-F2，缺 → INGEST_INVALID）；`layer` 必須對應 item.layer、`platform` 相符 |
| `canary-report` | `canary report` JSON＋source_provenance 引用的原始帳本／事件／量測／context／封存清單 | **R6-01：先依下方來源規則重驗，與 policy 及外層 result／tally 字串分開**。任一可歸屬的產品／安全失敗成立 → Derived.result=FAIL，兩類項目（S3-CANARY-*／S3-INCIDENTS-CLOSED）相同，verified_failures 非空且保留 policy／完整性診斷；不要求另匯事故項，外層宣稱 POLICY_NOT_FROZEN／POLICY_CHANGED、failing_incidents 為空也不能遮掉原始可信 FAIL。無可信 FAIL 時，外層 FAIL／failing_incidents 若無原始佐證不得照抄成 FAIL；僅未核實觀察、policy 未凍結／變更 → INSUFFICIENT。其餘 S3-CANARY-* 只有完整來源且 Task 12 gate PASS 才 PASS；S3-INCIDENTS-CLOSED 只有完整來源、無任何未結案／未核實觀察或失敗且無 policy 錯誤才 PASS，配額不足本身不影響此事故項。核心身分／必要來源結構無法信任則 INGEST_INVALID。ledger_through／ledger_records 必填且與原始帳本重算一致，原樣記 Derived／一般 entry；restricted FAIL 依 T14 最小分支不帶帳本欄位；started_at 取 first_counted_wall，無則取 verified_failures 最早 occurred_at，再無則用 ledger_through，皆無才拒收。兩個 tree 仍取報告頂層並與原始量測交叉驗，缺值或非 64hex 拒收，不以 target 回填。最新帳本排序只決定非 FAIL 的目前狀態，可信 FAIL 不受排序／較新 PASS 抹除（R3-F1／R6-01） |
| `drill-report` | Task 13 `drill-report.json` | PASS→PASS、FAIL→FAIL、PRECONDITION_FAILED／INCOMPLETE→INSUFFICIENT；artifact＝報告 `current_release_manifest_sha256`；`bundle_tree_sha256`／`runtime_tree_sha256`＝報告 `current_bundle_tree_sha256`／`current_runtime_tree_sha256`（D1 對實際部署目錄量測；缺 → INGEST_INVALID，R4-F1） |
| `od09-freeze` | P2 Task 16 `freeze --out` 報告（`od09-freeze.json`） | 一律呼叫 Task 15 `od09_consume.derive_freeze_report`：報告 `acceptance_sha256` 須等於現行 acceptance（否則 INGEST_INVALID）；三個延後項皆 `frozen` 且 `check_frozen_before(acceptance, min(P2 候選開跑 ledger, 本索引 candidate_longrun entry 的 started_at))` 為空 → PASS；否則 FAIL |
| `manual-procedure` | 程序紀錄 JSON `{procedure_path, procedure_sha256, result, executed_by, executed_at, artifacts:[…]}` | 原樣取 `result`，但 `procedure_sha256` 必須等於現行程序檔 sha256；只允許 `evidence_kind=="manual-procedure"` 的項目 |

**Canary 配額完整性與事故來源分開核實（R6-01／R7-01；M4 T14B 交付、M3 T9／T12 接線）**：以下核實對完整非公開來源執行；不授權把這些原檔複製到 repo，公開正式採計仍須符合 §0.4／BO-P9-19。

```python
# tools/stage3/canary_provenance.py（僅 stdlib；不依賴可變 Canary policy）
def verify_canary_sources(records: Sequence[dict], *, source_root: Path,
                          provenance: Mapping[str, Any], platform: str, artifact_id: str,
                          bundle_tree_sha256: str, runtime_tree_sha256: str,
                          candidate_context: Mapping[str, Any] | None) -> dict
    # {"verified_failures":[…], "unverified_incidents":[…], "diagnostics":[…], "files":[Path,…]}
    # failure 恰記 incident_id、kind、platform、artifact_id、兩個 tree、candidate_context、occurred_at、原始 source_refs
```

- `source_provenance` 必含 schema_version、contract_revision／tool_revision、原始 ledgers／contexts／inputs 的 FrozenFile 清單、record_id→原始事件／量測的關聯及產生端封存清單。所有 path 相對非公開 source_root（derive 為非公開報告所在來源根；T12 --out 將所需原始副本封存於非公開輸出根，非公開回收不依賴 collector 原目錄；公開衍生 manifest 只用來源 ID／雙 hash，不帶私有路徑，也不沿用此原始來源格式假裝可直接 ingest），拒絕絕對／逃逸／非一般檔，逐檔 hash 必相符；封存清單綁原始帳本 SHA、host／run_id／context SHA、時段與量測／事件來源，不是任意 approved:true。報告由 T12 引用；T14B 的固定格式 fixture 自行提供完整來源，不 import 選配工具。
- 核實讀**未經配額過濾**的完整原始來源，不只讀 tally.failing_incidents 或報告列出的事故；policy 未凍結、不同／缺 policy_ref、凍結前、不計配額及舊輪次來源都先檢查。原始 WAL 在非公開根驗 seq／CRC／source／事件內容及重送前後文；人工產品事故須有非公開原始產品斷言與附件。原檔 hash、遮罩版或衍生 CRC 皆不能代替上述核實，也不構成 hosted 已完成同一核實。以相應 contract_revision／tool_revision 的既有凍結產品／安全契約核實，不採目前可能被改動的 policy 作安全豁免，也不把參考配額或工具故障當產品斷言。若判準本身無可信凍結來源，只保留待查與診斷，不憑 unauthorized_tx／safety_violation／fixed_in_artifact 字串製造 FAIL。
- 身分鏈須同時證明平台、實測 CLI／daemon hash、manifest、兩個實際部署 tree、host／run_id／事件時間及執行前 context；均與受測候選一致，T14B ingest 再核對相應 target／archive／原輪次歷史。來源缺失、歸屬為 None、錯 artifact／tree、來源鏈內 context 相互矛盾、純 runner／collector INFRA 均不能證成該 artifact FAIL。另一份安裝的可信失敗只歸其原身分，不回填成目前 target；舊輪次沿下段既定歷史 FAIL 保全規則，不取得新輪次 PASS。
- 已核實失敗即填 Derived.verified_failures 並推導 FAIL，全部必要原始來源留在非公開包；canary-failure-provenance.json（核實結果與 policy／來源診斷）也先視為非公開。Derived.files 的原始候選不能直接複製到公開根；公開只收 §0.4 衍生 manifest／去識別摘要／hash；原始來源不能公開重驗時，仍依 T14 最小分支登錄 `source_visibility: "restricted"` 的正式 FAIL entry，不能宣稱 hosted 已重驗原始事件，也不能抵銷 FAIL 或改判 PASS。必要證據的 SATISFIED／PASS 仍須另解 BO-P9-19。若其他未關聯來源不齊，只保留完整性診斷，不遮掉已能獨立成立的失敗。只有觀察而無可信失敗時維持 INSUFFICIENT；核心必要結構／歸屬無法信任則拒收，不能製造 FAIL 或 PASS。
- 此核實對平台 Canary 項與事故項同樣執行；只呼叫一次平台 canary-report ingest 就須登錄正式 FAIL，受限來源亦以 restricted entry 寫入公開 index，stage_status 隨即 FAIL，不必另匯事故項或等待公開替代驗證。其他 kind 已核實的受限產品／安全 FAIL 同樣處理，不能藉公開拒收繞過 A5。**較舊帳本拒收規則只適用於非 FAIL 報告**；新發現的可信 FAIL 即使帳本版本較舊也須保全，保留原版本／context，不改標目前輪次。只放寬 FAIL 的保全入口，不放寬 PASS 的配額、來源完整性、身分、輪次或新鮮度條件。

**L1 INVALID 與可歸屬 FAIL 分開保存（R3-02）**：T14B 新增 `verified_l1_failures` 來源核實 helper；它不重寫 judge、不修改 P2 verdict，只回答失敗是否已成立。產生端在同一次執行保全逐案／phase 的原始失敗紀錄（pytest hook 或 cargo 原始測試事件與必要附件），記 run_id、platform、context SHA、nodeid、實際失敗 phase、原始來源 FrozenFile 與工具版本；執行結束以封存清單綁 resource-report 的 SHA。使用現有原始失敗附件即可，若缺這些關聯，須在本 Task 先以 TDD 補 `tests/conftest.py` 的報告 hook／`scripts/rust/cargo_l1_results.py` 及相應測試資料契約，不能在 ingest 補造來源。這些是測試工具，Python 產品碼凍結仍遵守。

核實必同時成立：resource report 可依 `l1_results.schema.json` 解析且平台可信；失敗 nodeid／phase 與原始事件一致、來源在凍結工具版本可追溯、屬受測產品／安全斷言而非只有 runner 中斷／設定錯誤；量測的 CLI／daemon／artifact／tree 及 Stage 3 原始 context 與受測 target 相符；原始來源與封存清單的 hash／run_id 全一致。`v.failed` 只作定位，不是充分來源；exit code、外層 FAIL 字串、無 failed phase 的偽列、另一輪／另一 artifact 的附件、純 INFRA 都不能成立。非必要 nodeid 的可信產品失敗也保留，不因不在 required 分母而忽略。

selector 不符或另一份 junit 的總計錯誤只妨礙完整 PASS，不推翻上述獨立失敗來源；junit 若無法與此輪對應，只作完整性問題保存，不拿它證成該失敗。`l1-verdict.json` 保留 P2 原始 INVALID；另存 `l1-failure-provenance.json`（含來源引用／核實結果及所有完整性診斷），原始報告／事件／附件在非公開根保全，Derived.files 的候選與 entry.note 摘要依 §0.4 檢查；不得把含命令／裝置輸出／主機資訊的原件逐 hash 搬入公開根。必要來源無可核驗替代仍列 BO-P9-19 阻擋。同 artifact 後續完整 PASS 仍被 sticky FAIL 阻擋；身分／來源不可信則 INGEST_INVALID，index／files 不變。全 PASS 的 selector／junit 不符、無可信失敗的結構錯誤仍拒收，不能因本例外放寬任何 PASS 條件。

**Stage 3 輪次接線（R3-01）**：所有執行 artifact 的 kind，`derive` 必從原始報告及其逐案來源讀取／交叉核對 T14 context，不能從目前 index 生成。`ingest` 在複製前驗兩平台共同輪次已就緒、Derived.context 與 target 的 ID／rc_tag／archive／artifact 全相符，再寫 entry.candidate_round_id／archive_sha256；缺值、舊輪次、只重標外層報告或跨輪次 reuse_of 均 INGEST_INVALID。這些拒收不能消除已登錄 FAIL；若遲到的舊輪次報告另證明可信產品 FAIL，僅能按它原輪次 target／archive 登錄保全 FAIL（原 target_history／context 全驗，不補成目前輪次），使同 artifact 的 A5 守門仍生效，絕不把它當新輪次 PASS。OD-09 例外只對原凍結報告做唯讀重驗並新建目前輪次核對 entry；歷史義務不加 S3 輪次。

**逐出口分母接線（R4-01）**：Stage 3 的 derive／ingest 讀 T1 凍結 ID 鎖及 target 快照，驗 schema／seed／只增契約，原始 context 的 `required_cases_sha256` 與快照／目前受治理鎖必相符；執行報告的該欄不得由 target 回填。所有一般 Stage 3 entry 記同 SHA（restricted FAIL 僅保留 T14 最小欄位，完整核實鏈留私有包）；只有不執行產品的 OD-09 唯讀核對 entry 從 target 作索引綁定。`item.required_case_set` 非 null 時，完整 PASS 必須逐案結果與 `required_for_exit(lock,item_id,platform)` 等值，缺 native／remote、重複或偽造較小分母不能 PASS；既有可信產品／安全 FAIL 仍優先於完整性不足。鎖身分錯而來源可追到歷史 target 的 FAIL 沿上段保全，不能補成目前鎖的 PASS。鎖、seed 加入公開必要 files；原始來源在非公開包完整保全，公開 files 僅收 §0.4 允許且足以核驗必要斷言的替代引用，未成立則按 BO-P9-19 阻擋，不靜默略去來源。直接 realhw-report 及 A/B report 用同一 helper，不另依 family／tiers 過濾。

**Windows 原生 COM 出口來源判定（R12-01）**：僅對 `S3-L15-RELEASE-AB-WINDOWS` 的 `ab-report`，在完整集合檢查外，逐案重驗 T3 凍結映射、manifest 的 `case_transports` 及 A／B 原始 runner 報告／執行 context。需 COM 案兩側都只接受 `windows-native-com` 或 `od08-physical`，且須有 Windows 原生 serial backend 實際開啟映射核准埠的來源；transport／實際平台／runner／port_id／替代授權、當側 artifact／component 及候選輪次須互相相符。缺 transport、以 docker／PTY／local-process 取代需 COM 案、僅外層 `platform: windows`／`native-windows` 或僅 manifest 宣告均拒收，不允許 `evidence_layer` 的一般 L1.5 規則繞過。映射不需 COM 的案例仍驗其核准 runner／平台／transport，不一概要求開埠；其他 L1.5 項不改。原始來源與端點對照先在非公開包核實，公開 files 只收 §0.4 允許資料；hosted 必能依 BO-P9-19 核驗同一必要斷言，私有 hash／人工核定不能代替。無可信 FAIL 時違反上述條件回 `HARNESS_EVIDENCE_INGEST_INVALID`，index／公開根不變；已有獨立可信產品／安全 FAIL 則保全正式 FAIL 與傳輸診斷，必要時走 restricted 分支，不降為僅拒收／INFRA／不足，也不使該出口 PASS。

**已核實 FAIL 的正式登錄程序（R10-01）**：所有 kind（含 restricted）均依 §0.4；ingest 立即產生／保全 FAIL entry、工作副本即阻擋，再由編排者以只含該 entry 追加的獨立 PR 先合併進 main，才處理同 artifact 其他證據 PR、核准／promote。其他證據待 FAIL 正式登錄後才追加，不把 FAIL 與後續 PASS 包在同一 PR，也不等 BO-P9-19 才先登錄。原始資料留非公開位置，公開 FAIL entry 仍須通過 §0.4 檢查。T14B 的整合驗收回收獨立 FAIL PR 已合併的先後紀錄；T16 先用 entry／Git fixture，M4 收尾串接真實 ingest。

**本 Task 驗收邊界（R7-01）**：下表與既有 T7／T12／L1 的完整原始來源核實反例保留，以隔離合成資料驗非公開 verify／derive。凡要求公開 ingest 成功或乾淨 hosted 完整重驗的正向，均須依 BO-P9-19 的可公開替代契約補齊後才能勾選，原始鏈始終留非公開包、不直接複製到正式根；未裁決前保持阻擋，不把私有根的成功或合成資料冒充正式 A8 驗收。公開拒收測試另驗不洩漏、不能以少附件過關及不抵銷 FAIL；不改分母或既有原始來源斷言。

Canary 核實 fixture 另驗 policy mismatch／draft＋可信安全或產品失敗、無可信來源三組，原始附件必須真實可重算；只改外層 result／failing_incidents 不改原始來源。 本 Task 所有 canary-report 正向 fixture 均先附完整 source_provenance／原始來源；旁載、缺 tree、舊版本等既有負向測試只改欲驗欄位，不可被缺來源結構搶先拒收而遮掉原驗收。

本 Task 的所有正向 fixture 先凍結兩平台／共同輪次，`fakes_l1` 依該 context 產生 resource-report、原始事件與封存清單；失敗列同時有一致的 failed phase／來源附件。負向測試只改指定欄位，不跟著重產原始來源／鎖。舊向量沒有獨立失敗來源時，不能只因 `v.failed` 非空就套用 R3-02 例外。

**受測內容量測的讀取位置（R5-F4；`deployed_tree` 的 brackets 來源，鍵缺漏 → INGEST_INVALID "report lacks deployed_content: <kind>"）**：`junit`＝`resource-report.json` 頂層 `deployed_content`（P2 Task 13；`null` 表示未設 `SERIALWRAP_CLI_EXE`）；`functest-report`＝每個 `<case>/<mode>/<n>/manifest.json` 的 `artifacts.deployed_content`（P2 Task 10；全部 run 合併為一組 brackets，cli 身分對 `artifacts.cli.sha256`）；`regression-report`／`realhw-report`＝`report.json.meta.deployed_content`（P2 Task 14；cli 身分對 `meta.cli_identity.sha256`）；`gate-report`＝`release-gate.json.run.deployed_content`（P2 Task 15 自 `report.json` 原樣複製；cli 身分對 `run.cli_identity.sha256`）；`manual-procedure`＝紀錄新增必填鍵 `deployed_content: {"start","end"}`，兩者為擁有者在程序執行前、後各跑一次 `python3 -m realhw.deployed_content --cli <受測 CLI> --out …` 的輸出內容（兩個原始輸出檔同時列入非公開 `artifacts` 保全並核對 hash；公開只收 §0.4 允許的 manifest／去識別摘要／hash，必要替代驗證未成立則按 BO-P9-19 阻擋；程序未涉及 serialwrap 安裝時填 `null`）。這些值只由產生端量測寫入，`derive` 不重新量測任何目錄（ingest 的執行環境不是受測安裝）。

**公開前拒收（R7-01／R8-01）**：下列流程寫檔前先按 §0.4 核對整個必要引用集合；原始 WAL／wire、其他原始輸出或機敏內容不得寫入公開根（含 PASS、FAIL 與 INFRA 報告）。非 FAIL／無可信 FAIL 時，命中即回 `HARNESS_EVIDENCE_INGEST_INVALID`，index／公開檔案不變。若非公開來源與歸屬已核實產品／安全 FAIL，仍拒收原始附件，但須用同一 index 鎖原子附加 T14 restricted 正式 FAIL entry 並回傳該 entry；只改 index，不複製原始檔，完整原始包及 SHA 保全於非公開位置。兩路的公開診斷都只列去識別來源 ID 與 BO-P9-19，不回顯敏感值；拒收不能遺失已核實 FAIL。此 FAIL 登錄分支先於下列一般 entry 複製流程，原輪次／歷史身分依既定規則核對。只移除 payload／附件、改 hash 或重算衍生 CRC，仍不能讓必要來源缺失的報告 PASS。

`ingest` 流程：`kind` 必須等於 `item.evidence_kind`；`platform` 必須屬於該 item；取 `stage_targets[item.stage][platform]`（無 → `HARNESS_EVIDENCE_INGEST_INVALID "no target"`）；`Derived.artifact_id`、`contract_revision`、`tool_revision`、`case_list_sha256`（有記錄時）任一與 target 不同 → `HARNESS_EVIDENCE_INGEST_INVALID`（列出欄位）；**受測內容指紋（R3-F2）**：target 記有 `bundle_tree_sha256` 時——(a) `Derived.bundle_tree_sha256`／`runtime_tree_sha256` 非 None 者必須等於 target 同名值（否則 `HARNESS_EVIDENCE_INGEST_INVALID`，列出欄位）；(a′) `kind ∈ TREE_REQUIRED_KINDS` 時兩者必非 None（ab／canary／drill 由 derive 保證；其他六種 kind 的 `deployed_tree` 回 None＝報告未量測實際部署內容）→ `HARNESS_EVIDENCE_INGEST_INVALID "report lacks deployed tree: <kind>"`，index 與 `evidence_root` 皆不變；(b) **已移除（R5-F4）**：原「報告 `started_at` 不早於 target 內容生效時刻即以 target 回填」的時刻規則只能排除過時報告，無法分辨在 target 設定後、於另一份同 manifest、同 binary 但多旁載檔（例如 `bin/version.dll`）的安裝上完成的測試（R4-F1 對 Canary／回滾已指出，R5-F4 擴及 junit、realhw 等全部執行 artifact 的報告），因此任何 kind 都不得以開始時刻代替量測。entry 的 `bundle_tree_sha256`／`runtime_tree_sha256`：`kind ∈ TREE_REQUIRED_KINDS` → **一律取 `Derived` 值（產生端量測），不得以 target 回填**——target 記有 tree 時已由 (a)(a′) 保證等於 target；target 未記 tree 時照記報告量測值（可為 None，例如 repo 原始碼執行的 Stage 0 Python 基線）（`reuse_of` 非 None 的沿用 entry 例外，見下：其宣稱即「目前 target 內容＝被引用 entry 量測的內容」，由 item_status 第 4 條比對 `runtime_tree_sha256` 驗證，被引用 entry 的值本身是量測值）；`kind ∈ TREE_EXEMPT_KINDS` → 取 target 同名值（target 未記 tree 時為 None；這兩種報告不執行 serialwrap artifact，值只作 item_status 第 2 條的索引綁定）。`reuse_of` 非 None 時（歷史項目的一般沿用機制；1.0.0 不建立長跑沿用項），報告屬於被引用 entry 的 artifact，`artifact_id` 與 (a) 改對**被引用 entry**核對（`Derived.artifact_id`、`bundle_tree_sha256`、`runtime_tree_sha256` 有記錄時須等於被引用 entry 的同名值，否則 INGEST_INVALID），(a′) 改為「被引用 entry 記有 tree 時 `Derived` 兩者必非 None」，新 entry 的 artifact／tree 欄位仍取目前 target，沿用是否成立由 Task 14 item_status 第 4 條以 `runtime_digest`＋`runtime_tree_sha256` 判定；`environment` 為 `ENV_KEYS` JSON，計算 `environment_id`；在整組必要檔均通過公開契約檢查後，才把可公開的 `Derived.files` 複製到 `evidence_root/<item_id>/<platform>/<now 去冒號>/`（保留相對結構，複製後重算 sha256）；組 `EvidenceEntry(producer=f"ingest:{kind}", runtime_digest=target.runtime_digest, ledger_through=Derived.ledger_through, ledger_records=Derived.ledger_records, l1_set_sha256=Derived.l1_set_sha256, …)` 後呼叫 `add_entry`。**canary-report 防回放（R3-F1／R6-01）**：先完成原始事故核實；Derived.result==FAIL 且 verified_failures 非空時按原始身分／輪次保全正式 FAIL，不受較舊帳本篩掉。其他非 FAIL 報告才在複製檔案前，若同 `item_id`／`platform` 的有效集合（Task 14 步驟 2）已有 entry 的 `(ledger_through or "", ledger_records)` 大於本報告者 → `HARNESS_EVIDENCE_INGEST_INVALID "canary report older than ingested <entry_id>"`，index 與 `evidence_root` 皆不變（舊非 FAIL 報告不得被重新匯入以覆蓋目前狀態；即使繞過 ingest 直接 add_entry，Task 14 步驟 3a 仍依帳本版本排序；已核實正式 FAIL 則先由步驟 3 保全，不進非 FAIL 的最新狀態篩選）。

**Steps:**

**證據層級標記（OD-15）**：ingest 讀報告的 `evidence_layer`（P2 Task 17 `tests/acceptance/evidence_labels.py` 定義；`ab-report` 讀各側 `evidence_layer`，`functest-report` 讀每個 run 的 `manifest.json`）。值為 `"L1.5-docker"` 或 `"host-throwaway"` 的報告，僅對允許該模式的 `layer ∈ {"L1.5","spike","supervisor","perf","manual"}` 項目適用；**`S3-L15-RELEASE-AB-WINDOWS` 另須通過上段逐案來源判定，docker／throwaway 不得充其原生 COM 證據**，完整 ID／正確 artifact 與輪次也不例外。目標項目 `layer ∈ {"L1","L2","L3","hw","canary","gate"}` 或 `candidate_longrun:true` 時一律 `HARNESS_EVIDENCE_INGEST_INVALID "evidence layer not real-board: <value>"`，無可信 FAIL 時 index.json 與 `evidence_root` 不變；已獨立核實 FAIL 仍依既定優先規則保全。`regression-report`／`realhw-report`／`gate-report`／`drill-report` 缺 `evidence_layer` 視同未標記的真機報告照舊處理（向後相容），但值不在 `{"L2-bench","L3-bench","hw-bench","L1.5-docker","host-throwaway","L1.5-local","native-windows"}` 時拒收。

- [ ] **Step 1：寫失敗測試**（haiku）`tests/test_stage3_evidence_ingest.py`（`pytestmark = [core_portable, memory_only]`）。本表其他以 `junit` 為來源的案例（如 `test_ingest_entry_records_target_tree`、`test_junit_and_realhw_sideloaded_install_rejected`、`test_unmeasured_report_rejected_under_tree_target`）其報告一律以 `fakes_l1.full_pass(lock, set_id, platform)`（每個凍結 nodeid 恰一列 `passed`、`exit_code 0`、`finished true`）產生，使其只驗本身針對的規則（R5-F3）；其 `deployed_content` 除該測試刻意改動者外一律為 `fakes_evidence.deployed_bracket(<乾淨 target bundle>/bin/serialwrap)`（R5-F4）：

| 測試名 | 斷言 |
|---|---|
| `test_linux_fail_retargets_both_platforms_without_windows_replay`（R3-01，端到端） | 以真實 T14／T14B 在 rc.N 凍結兩平台並 ingest Windows 必要執行集合 PASS、Linux 一筆具來源 FAIL；建 rc.N+1 新 Linux artifact，Windows bundle／archive bytes 原封不動，開新共同輪次並重設兩平台。Windows 舊 entry 全 STALE、重匯舊原始報告／透過 reuse_of 均拒收；只重跑 Linux 仍 BLOCKED，release verify／verify-archive 不放行。Windows 在新 context 下全部真正重跑並 ingest 才可 PASS。對同 manifest／tree、archive bytes 改變再驗一次；不依賴時間戳比較 |
| `test_round_context_cannot_be_restamped`（R3-01） | 外層報告 ID／produced_at 改成目前值，原始 resource／逐案 runner／D1／Canary snapshot 的 context 或其 SHA 仍舊 → INGEST_INVALID，不寫 index／files；舊輪次有可信 FAIL 的對照組只按原 target_history 保全正式 FAIL，不算新輪次滿足 |
| `test_public_ingest_rejects_raw_or_sensitive_sources`（R7-01） | 參數化 Canary 原始 WAL、實機／沿用 wire 與其他 kind 的命令／裝置輸出、CLI stdout／stderr、環境／主機識別、帳密，含 payload_b64 的可逆編碼；逐一藏入頂層、巢狀引用與附件；無可信產品／安全 FAIL 時，任一原始資料／洩漏即 INGEST_INVALID，index／公開根不變、診斷不洩漏；有可信 FAIL 的對照依下一列登錄 restricted entry，原始附件仍不公開。非公開原檔與 SHA 保留；來源 ID／雙 hash／去識別摘要的格式正向不能單獨證成原始斷言 |
| `test_restricted_fail_is_indexed_without_public_raw`（R8-01） | 真實 T14／T14B 核實非公開來源，參數化兩平台 Canary 平台項（不另匯事故項）及 L1／realhw 等其他 kind 的產品／安全 FAIL；公開原始附件拒收仍回傳 restricted 正式 FAIL entry，公開只新增 index 的最小欄位，原始包／SHA 留在非公開根。重讀 index 即 item／stage FAIL、satisfying_entries 為空；無可信 FAIL 的選配缺證對照仍不擋發布。完整 required／legacy PASS、重啟、乾淨 hosted、後續 PASS／改 policy 與新 RC 的同組端到端反例交 T16 下列驗收，M4 收尾接真實 ingest |
| `test_hash_only_or_redacted_crc_cannot_satisfy_a8`（R7-01） | 只留原始 hash、刪附件／payload、遮罩後沿用原 CRC 或以衍生 CRC 宣稱原 byte 等價、人工 crc_checked:true，均不能滿足原始來源要求；必要項維持未滿足，公開正向／核准列 BO-P9-19，已有正式 FAIL 仍黏著，非公開新核實 FAIL 仍按 A5 處理 |
| `test_ab_report_pass_ingested_and_copied` | 非公開根的合法 `ab-report.json`（B 側 artifact＝linux target）核實後，公開只複製 §0.4 允許的衍生引用至 `evidence_root` 並逐 hash 核對；BO-P9-19 的必要替代驗證成立後才可驗 entry `result=="PASS"`、`producer=="ingest:ab-report"` 及 `item_status=="SATISFIED"`，原始報告樹仍不公開 |
| `test_windows_l15_ingest_rejects_non_native_or_missing_transport`（R12-01） | T3／T5B 完整 case ID、正確 A/B artifact／tree／輪次及其餘來源皆合法，只改 A 或 B 的需 COM 案為 docker／pty／local-process（含外層仍標 Windows／native-windows）、刪 transport、或僅外層 Windows 而無逐案開埠來源 → INGEST_INVALID，不寫 index／files；映射／原始 context／實際平台／port_id／OD-08 核准不符亦拒絕，不能被其他缺欄搶先拒收 |
| `test_windows_l15_ingest_accepts_native_and_od08_transport`（R12-01） | 兩側每個需 COM 案分別以核准原生 pair、OD-08 實體替代產生一致 context／實際 backend 開埠佐證，完整集合及不需 COM 案按映射 → 非公開 derive 通過；公開 ingest PASS／SATISFIED 仍須 BO-P9-19 的可核驗替代成立，不以合成 fixture／私有 hash 充正式驗收。其他合法 Linux L1.5 模式的對照仍通過 |
| `test_windows_l15_transport_error_preserves_trusted_fail`（R12-01） | 上述錯／缺 transport 報告另有可獨立核實當側 artifact／原始產品或安全斷言的 FAIL → 真實 derive／ingest 保全正式 FAIL 與來源診斷，受限時只追加 restricted entry；既有同 artifact 正式 FAIL 亦不能被拒收或後續原生 PASS 清除，不降低 FAIL 為 INFRA／不足 |
| `test_ab_report_artifact_mismatch_rejected` | B 側 `release_manifest_sha256` ≠ target → `HARNESS_EVIDENCE_INGEST_INVALID` |
| `test_ab_report_tool_revision_mismatch_rejected` | `tool_revision` ≠ target → 同上 |
| `test_ab_report_bundle_tree_mismatch_rejected`（R3-F2，failing-first） | Stage 3 linux target 設定後在 bundle 新增 `bin/version.dll`；A/B 報告 B 側 `release_manifest_sha256`＝target（manifest 未變）但 `bundle_tree_sha256`／`runtime_tree_sha256` 為含旁載檔的重算值 → `HARNESS_EVIDENCE_INGEST_INVALID`，detail 含 `bundle_tree_sha256` 與 `runtime_tree_sha256`；index.json 位元組與 `evidence_root` 檔案清單皆不變。B 側缺 `bundle_tree_sha256` 鍵 → 同碼 |
| `test_ingest_entry_records_target_tree`（R3-F2／R4-F1） | 合法 ab-report ingest 後 entry `bundle_tree_sha256 == target["bundle_tree_sha256"]`、`runtime_tree_sha256 == target["runtime_tree_sha256"]`（值取自報告 B 側、恰等於 target）；合法 `drill-report`（`current_*_tree_sha256` 為對乾淨 bundle 的量測值）ingest 後 entry 兩欄等於報告值且等於 target；`junit`（`S3-L1-RELEASE-CONTRACT-LINUX`，`resource-report.json` 的 `deployed_content = fakes_evidence.deployed_bracket(<乾淨 linux bundle>/bin/serialwrap)`）ingest 後 entry 兩欄等於報告量測值且恰等於 target（R5-F4：值來自報告、不是回填——以 monkeypatch 讓 `stage_targets` 的讀取在 entry 組裝階段回傳不同的假 tree 時 entry 仍為報告值）；`od09-freeze`（`S3-OD09-ALL-FROZEN`，TREE_EXEMPT_KINDS）ingest 後 entry 兩欄等於 target 值 |
| `test_canary_policy_error_preserves_trusted_fail`（R6-01） | T14B 自有原始帳本／WAL／快照量測／context／封存 fixture，參數化 policy mismatch／draft 與可信安全／產品失敗。外層 result 仍為 POLICY_CHANGED／POLICY_NOT_FROZEN、failing_incidents 刻意為空 → 真實 derive／ingest 重新核實為 FAIL、verified_failures 非空；非公開核實保留完整鏈與 policy 診斷；一般 entry 的正式 files 只收可核驗的公開衍生鏈及去識別 canary-failure-provenance.json，PASS 的公開正向未解前列 BO-P9-19，note 保留 policy 診斷；受限來源則依 R8-01 最小分支立即登錄 FAIL，完整診斷留私有包。僅 ingest S3-CANARY-LINUX（Windows 同測）即 stage FAIL，S3-INCIDENTS-CLOSED 不必先匯；其餘 required 全滿足也不得 PASS；後續同 artifact 完整 PASS 仍 FAIL |
| `test_canary_policy_error_without_trusted_fail`（R6-01） | 同組來源無真實失敗、僅訊號／人工開案／結案字串或純 INFRA → derived 不得 FAIL，policy 診斷映為 INSUFFICIENT；錯 hash、缺失敗必要附件、錯 artifact／tree／context 則拒收且 index／files 不變。無可信失敗、無事故且合法完整 policy／配額的對照組仍可 PASS；參考不足不阻擋已完整的 required 集合 |
| `test_canary_older_trusted_fail_is_sticky`（R6-01） | 先 ingest 較新完整 PASS，再匯入同 artifact 的較舊帳本報告，原始來源可獨立證明失敗 → 必登錄正式 FAIL，保留原 ledger 版本；同 context 與遲到舊輪次兩種皆驗，舊輪只按 target_history 保全。同 artifact 再匯更新 PASS 仍 FAIL；無可信失敗的舊報告仍照既定新鮮度規則拒收 |
| `test_canary_and_drill_sideloaded_install_rejected`（R4-F1） | 必要 T14B 以格式化 canary-report／drill-report 替身，兩者 artifact 與 target 相同但部署 tree 含旁載檔 → INGEST_INVALID，index／files 不變；回滾 required 缺證時 stage BLOCKED。M3 T12 再以實際 synthetic_canary／gate 驗旁載快照零計數、改用錯 tree 的 PASS 仍被 ingest 拒收，不作為 M4 前置 |
| `test_canary_and_drill_missing_tree_rejected`（R4-F1） | `canary report` JSON 刪除頂層 `bundle_tree_sha256`（或 `runtime_tree_sha256`）鍵、其餘合法且 `first_counted_wall` 晚於 target `set_at` → `HARNESS_EVIDENCE_INGEST_INVALID`（不得改走時刻規則並回填 target）；值為 `null` 或非 64hex → 同碼；`drill-report.json` 缺 `current_bundle_tree_sha256` 或 `current_runtime_tree_sha256` → 同碼；index.json 位元組皆不變 |
| `test_junit_and_realhw_sideloaded_install_rejected`（R5-F4，failing-first；取代 R3-F2 的 `test_report_predating_target_tree_rejected`，時刻規則已移除） | `b = make_bundle(stage="3")` 為 Stage 3 linux target（`set_target(bundle_dir=b, archive=rc_archive(b))`）；`w = copytree(b, tmp/"inst")` 再寫入 `w/"bin"/"version.dll"`（`sha256_file(w/"release-manifest.json") == target["artifact_id"]`、`bin/serialwrap` 位元組相同）。(1) `junit`：`S3-L1-RELEASE-CONTRACT-LINUX` 的 junit XML 合法且全 PASS、`started_at` 晚於 target `set_at`（舊時刻規則會放行並回填），`resource-report.json.deployed_content = fakes_evidence.deployed_bracket(w/"bin"/"serialwrap")` → `HARNESS_EVIDENCE_INGEST_INVALID`，detail 含 `bundle_tree_sha256` 與 `runtime_tree_sha256`。(2) `realhw-report`：`S3-L3-P0P1-REMOTE-LINUX` 的 `report.json` 全部必要案例 PASS、`meta.cli_identity.sha256 == sha256_file(w/"bin"/"serialwrap")`、`meta.deployed_content` 為 w 的量測 → 同碼。(3) 兩次拒收後 index.json 位元組與 `evidence_root` 檔案清單皆不變，`stage_status(…, "3")["items"]` 兩項 `status == "MISSING"`。(4) 對照組：同一 junit／realhw 報告改以 `deployed_bracket(b/"bin"/"serialwrap")` → 接受，entry 兩個 tree 等於 target |
| `test_junit_release_cli_with_repo_daemon_rejected`（R5 審查後續，failing-first） | Stage 3 linux target 記有 tree；`resource-report.json` 的 `deployed_content.start`／`.end` CLI 部分與 target 完全相同，但 `daemon_resolved` 指向 repo 的 `tests/contract_blackbox/bin/py-serialwrapd`（`error:"daemon_outside_install"`）→ `HARNESS_EVIDENCE_INGEST_INVALID "deployed daemon differs"`、index 不變；`error:"daemon_env_missing"` → 拒收（未量測 under tree target）；`daemon_resolved` 在安裝內且 sha256 等於 launcher → 接受 |
| `test_realhw_live_daemon_outside_install_rejected`（R5 審查後續） | `realhw-report` 的 CLI 量測與 target 相同，`meta.deployed_content.daemon_live=[{"in_install":false,…}]` → `INGEST_INVALID "deployed daemon differs"`；`daemon_live=[]` → 未量測而拒收；`image_sha256` 等於 `runtime.sha256` 且 `in_install:true` → 接受 |
| `test_windows_stable_bin_sidecar_rejected`（B5，R5 審查後續，failing-first） | Stage 3 windows target；版本樹、manifest、CLI hash 與 target 皆相同，`deployed_content.start.error == "entry_dir_extra: version.dll"` → `INGEST_INVALID "deployed entry dir differs"`；start／end 的 `entry_dir_sha256` 不同 → `"deployed content changed during run"` |
| `test_t5b_windows_loader_adapter_ingest_integration`（R2-02） | 使用已交付 T3／T5B 與各側 bundle、loader／adapter／產生端前後量測，再呼叫真實 T14B derive／ingest；覆蓋穩定入口／版本根及 L1.5／L2／L3 報告。正常 artifact／component／tree／完整 required 集合可登錄，錯複本／偽 sidecar／換版本／旁載檔／未宣告 daemon 分別在既定邊界拒絕，拒收不改 index／files；保留原始來源並重驗 hash。不能只測手寫最終 JSON 或 monkeypatch ingest；純軟體情境不冒充原生 COM／實機證據，原生與實機串接仍由 a250113 在 M4R 驗收 |
| `test_unmeasured_report_rejected_under_tree_target`（R5-F4） | Stage 3 linux target 記有 tree：(1) `resource-report.json` 刪除 `deployed_content` 鍵 → `HARNESS_EVIDENCE_INGEST_INVALID "report lacks deployed_content: junit"`；(2) 鍵值為 `null`（未設 `SERIALWRAP_CLI_EXE`）→ `"report lacks deployed tree: junit"`；(3) realhw `meta.deployed_content.start.error == "unresolved"`（digest 皆 None）→ `"report lacks deployed tree: realhw-report"`；(4) `start` 為乾淨 b、`end` 為 w 的量測（執行中途加檔）→ `"deployed content changed during run"`；(5) `deployed_content` 量測的 `cli_sha256` ≠ `meta.cli_identity.sha256` → `HARNESS_EVIDENCE_INGEST_INVALID "deployed cli differs from report cli"`；(6) 量測的 `release_manifest_sha256` ≠ `--release-manifest` 的 sha256 → `"deployed manifest differs from report artifact"`；以上 `started_at` 皆晚於 target `set_at`；每次 index.json 位元組不變 |
| `test_all_artifact_kinds_require_measured_tree`（R5-F4） | 參數化 `junit`（`S3-L1-RELEASE-CONTRACT-LINUX`）、`realhw-report`（`S3-L3-P0P1-REMOTE-LINUX`）、`functest-report`、`regression-report`、`gate-report`、`manual-procedure`（後四者以 Stage 2.4 target 經 `set_target(bundle_dir=<2.4 bundle>)` 記 tree 的對應項目：`S24-L15-ALL-CONTRACTS-LINUX`、`S24-L2-ALL-38`、`S24-L3-LRMIXED-48H-LINUX`、`S24-P2-1-MCU-FLASH`）：報告 deployed_content 為旁載安裝 → INGEST_INVALID；為乾淨 bundle → 接受且 entry tree＝量測值。`TREE_REQUIRED_KINDS == frozenset(KINDS) - {"od09-freeze","bridge-selftest"}`；AST 掃 `evidence_ingest.py`：組 entry 的 tree 欄位只在 `kind in TREE_EXEMPT_KINDS` 分支讀 target，且模組不含字串 `"report predates target bundle tree"` |
| `test_untreed_target_records_measured_or_none`（R5-F4） | Stage 1A linux target 未傳 `bundle_dir`（不記 tree）：junit 報告 `deployed_content` 為某安裝的量測 → entry 兩欄等於該量測值（不是 None、也不是 target）；`deployed_content: null` → entry 兩欄為 None；兩者都被接受 |
| `test_gate_report_cannot_replace_stage3_stability_set`（OD-113） | Stage 2.4 gate-report 的 deployed tree 仍須量測，旁載拒收、乾淨接受；即使 runtime tree 相同，也不能以 gate-report 滿足 `S3-L3-P0P1-REMOTE-LINUX`（kind／分母不同）或已撤銷的 S3 長跑項。一般 reuse 身分／檔案／循環反例保留於 T14 |
| `test_producer_tree_algorithm_matches_task3`（R5-F4） | M4 必要驗 `realhw.deployed_content.tree_digests(d)` 與 Task 3 bundle／runtime digest 逐值相同，含旁載／pyc／SHA256SUMS 反例；M3 T9／T12 再加入 canary_collect 的第三份獨立實作對照，不在必要線 import 未交付模組 |
| `test_kind_must_match_item` | `kind="ab-report"` 用於 `S3-ROLLBACK-LINUX` → 同上 |
| `test_docker_and_throwaway_reports_rejected_for_real_board_items`（OD-15，failing-first） | 參數化 (a) `regression-report` 帶 `evidence_layer:"L1.5-docker"` 用於 `S24-L2-ALL-38`；(b) `gate-report` 帶 `"L1.5-docker"` 用於 `S24-L3-LRMIXED-48H-LINUX`；(c) `realhw-report` 帶 `evidence_layer:"L1.5-docker"` 用於 `S3-L3-P0P1-REMOTE-LINUX`；(d) `drill-report` 帶 `"host-throwaway"` 用於 `S3-ROLLBACK-WINDOWS`；(e) `canary-report` 帶 `"L1.5-docker"` 用於 `S3-CANARY-LINUX` → 每列 `HARNESS_EVIDENCE_INGEST_INVALID`，detail 以 `"evidence layer not real-board: "` 開頭並含該值；`index.json` 位元組與 `evidence_root` 檔案清單不變；`item_status` 維持原值 |
| `test_docker_and_throwaway_reports_accepted_for_non_real_items`（OD-15） | `functest-report`（每 run `evidence_layer:"L1.5-docker"`）用於既有 Linux `S24-L15-ALL-CONTRACTS-LINUX` → `result=="PASS"`；`manual-procedure` 帶 `"host-throwaway"` 用於 `S0-SPIKE2-WINTASK-72H` → 接受，entry 保留 `evidence_layer` 值；此對照不泛指 Windows 原生 COM 出口 |
| `test_unknown_evidence_layer_rejected`（OD-15） | `realhw-report` 的 `evidence_layer:"L3-docker"`（不在允許集合）→ `HARNESS_EVIDENCE_INGEST_INVALID`；鍵缺漏 → 照舊接受（向後相容） |
| `test_canary_incomplete_is_insufficient` | `result=="INCOMPLETE"` → entry `INSUFFICIENT` |
| `test_incidents_closed_from_canary_report` | 以格式化報告替身驗 open／failing 為空 → 參考項 entry PASS；不要求 T12 真實模組先交付。T12 另補實際 gate 串接 |
| `test_canary_latest_report_respects_release_role` | 以 Task 12 格式的資料替身（真實串接交選配 T12）依序 ingest 滿額 PASS→新增觀察事故 INSUFFICIENT→結案 PASS，item_status 隨最新帳本變化；必要出口均 SATISFIED 時，預設 reference 下 stage_result 仍 PASS；另以擁有者裁為 required、target 前凍結的 catalog fixture 驗相同 INSUFFICIENT 使 stage BLOCKED。正式 FAIL 兩種角色皆維持 sticky FAIL；沒有 VOID |
| `test_canary_older_report_reingest_rejected` | 承上新事故報告之後，再對 `S3-CANARY-LINUX` ingest 報告 A（帳本版本較舊、內容未改）→ `HARNESS_EVIDENCE_INGEST_INVALID`，detail 含 `"canary report older than ingested <B 的 entry_id>"`；index.json 位元組與 `evidence_root` 檔案清單皆不變；`item_status` 仍為 `MISSING` |
| `test_canary_report_without_ledger_version_rejected` | `canary report` JSON 刪除 `ledger_records` 鍵 → `HARNESS_EVIDENCE_INGEST_INVALID` |
| `test_drill_incomplete_is_insufficient` | `verdict=="INCOMPLETE"` → `INSUFFICIENT` |
| `test_gate_report_engine_fail_wins` | `release_gate_result=="PASS"` 但 `engine_result.verdict=="FAIL"` → FAIL |
| `test_gate_report_cli_identity_checked` | `--release-manifest` 的 cli sha 與 `run.cli_identity.sha256` 不同 → `HARNESS_EVIDENCE_INGEST_INVALID` |
| `test_regression_report_missing_case_insufficient` | 少一個必要案例 → `INSUFFICIENT` |
| `test_junit_platform_skip_insufficient` | `core_portable_platform_skips` 非空 → `INSUFFICIENT` |
| `test_junit_single_pass_not_full_l1_exit`（R5-F3，failing-first） | 本檔共用替身 `tests/fakes_l1.py`：`lock = fakes_l1.lock({"s3_release_contract": {"linux": ["tests/contract_blackbox/test_a.py::t1", "…::t2", "…::t3"]}})`、`report(rows, *, platform, exit_code=0, finished=True)`、`junit_for(report)`（由 rows 產生一致的 junit XML）。只含 `t1 passed` 的報告＋`tests=1, failures=0, errors=0` 的 junit，對 `S3-L1-RELEASE-CONTRACT-LINUX` ingest（`l1_lock=lock`）→ entry `result == "INSUFFICIENT"`，`l1-verdict.json` 的 `missing == ["…::t2", "…::t3"]`；`item_status` 為 `MISSING`、`stage_status(…, "3")["result"] == "BLOCKED"`（舊判準 `tests>0` 會給 PASS） |
| `test_junit_required_skip_not_pass`（R5-F3，failing-first） | 三個必要 nodeid 皆在報告，`t3` 為 `skipped`、`skip_kind == "other"`（非平台原因，`core_portable_platform_skips == []`），junit `tests=3, skipped=1` → `INSUFFICIENT`，`skipped_required[0].nodeid == "…::t3"`；`t3` 改為 `xfailed` → 同為 `INSUFFICIENT` |
| `test_junit_duplicate_and_incomplete_runs_not_pass`（R5-F3） | (a) `t2` 在 `results` 出現兩列（皆 `passed`）→ `INSUFFICIENT`、`duplicates == ["…::t2"]`；(b) 三案 `passed` 但 `exit_code == 2` → `INSUFFICIENT`，reasons 含 `"runner exit 2"`；(c) `finished == False` → `INSUFFICIENT`；(d) `t3` 在 `deselected` → `INSUFFICIENT`；(e) 三案 `passed` 而 junit `tests == 4` → `HARNESS_EVIDENCE_INGEST_INVALID`，detail 含 `"junit/l1-results mismatch"`，index.json 位元組不變 |
| `test_junit_full_required_set_pass`（R5-F3） | 三個必要 nodeid 恰各一列 `passed`、另有非必要 `…::t9 skipped`、`exit_code == 0`、`finished == True`、junit 一致 → entry `PASS`、`l1_set_sha256 == l1_judge.set_sha256([t1, t2, t3])`、`files` 含 `l1-verdict.json`；某列改 `failed` → `FAIL` |
| `test_junit_frozen_selector_mismatch_rejected`（R2-01，failing-first） | linux／windows 皆驗：凍結 required nodeid 全數恰一次 PASS、junit／量測／身分完整正確，只將報告 argv 的測試路徑、`-m`／`-k` 或非輸出旗標改為與同組 frozen selector 不符 → `HARNESS_EVIDENCE_INGEST_INVALID`，detail 含 `"selector mismatch"`；即使 nodeid 完整也不能 PASS，index bytes／evidence_root 檔案清單不變 |
| `test_junit_trusted_fail_survives_selector_invalid`（R3-02） | 同輪／同平台 artifact、CLI／daemon／tree 及原始失敗事件可核實，一個真實 failed nodeid（含凍結來源與 failed phase），僅 argv 不符 frozen selector → P2 v.verdict=INVALID 原樣留存，ingest 正式 FAIL；resource／junit／context／封存清單／原始失敗附件與完整 l1-failure-provenance.json 在非公開包保全，公開只收 §0.4 允許的可核驗衍生引用，來源受限時依 restricted 分支登錄、不複製原始 files；去識別診斷保留 selector mismatch；後續同 artifact 完整 PASS、改 tool／catalog／輪次均不能洗掉 FAIL。全 PASS 的同樣 argv 不符仍拒收 |
| `test_junit_trusted_fail_survives_other_junit_mismatch`（R3-02） | 上述可信失敗來源不變，另一份 junit 計數不一致或無法對應本輪 → 保留 P2 INVALID／junit mismatch 診斷並登錄 FAIL；不拿錯 junit 作該失敗來源，原始 failed phase 自有完整鏈。同 artifact 後續完整 PASS 仍 FAIL；無可信失敗的全 PASS＋計數錯誤仍拒收 |
| `test_junit_invalid_without_trusted_failure_rejected`（R3-02） | 參數化裸 rc 非零／只有外層 FAIL、偽 failed 列但無原始事件、phase／nodeid 不一致、來源檔缺失／hash 錯、錯 platform／artifact／context、另一輪附件及純 runner INFRA；均不能憑 v.failed 製造產品 FAIL。INVALID 且無可信來源時拒收、index／files 不變；單純未完成但無 INVALID／產品 FAIL 則維持 INSUFFICIENT |
| `test_junit_selector_output_paths_use_p2_normalization`（R2-01） | 同組凍結 selector 與報告只差 `--junitxml=<相對路徑>`／`--junitxml <相對路徑>`／`--out <相對路徑>` 的輸出參數，沿用 P2 normalize_argv 後接受並得到 PASS；其餘參數不重排、不放寬 |
| `test_junit_missing_or_invalid_frozen_selector_rejected`（R2-01） | set／平台存在，selector 缺鍵、為 null／非 Mapping、缺 argv，或 argv 為字串／含非字串元素；全 PASS／無可信失敗來源時皆 INGEST_INVALID 且不改 index／files；另以可信 failed nodeid／原始來源驗正式 FAIL 保全且附 selector 診斷，不得因壞鎖抹去失敗。不得改呼叫 `selector=None`。整個 set／平台缺失仍沿既有 INSUFFICIENT，不降分母 |
| `test_junit_l1_set_growth_makes_entry_stale`（R5-F3） | 承上 PASS entry；`lock` 對同一 set 只增一個 `…::t4`（模擬 `regen_lock.py --l1-add-only`）後 `item_status(…, l1_lock=<新 lock>)` → `STALE`，reasons 含 `"l1 required set changed: <entry_id>"`；`l1_lock` 缺該 set → `MISSING`，reasons 含 `"no frozen l1 set: s3_release_contract"` |
| `test_family_only_change_cannot_shrink_realhw_denominator`（R4-01） | Linux／Windows 參數化；Windows 只重分類 `win-task-logon-trigger`，Linux 只重分類一筆鎖中 P0 案，原 case lock／集合及其他屬性不變；重算 cases 檔 SHA 並宣稱其餘逐案全 PASS，仍不能以較小集合 PASS。同測 ab-report／realhw-report，另驗帶可信 FAIL 的缺案報告照實登錄 FAIL |
| `test_ingest_binds_frozen_required_cases_lock`（R4-01） | 原始 context 分母 SHA 缺失／錯誤、手改鎖刪 ID、使用漏新增 ID 的舊鎖、缺鎖／seed 必要附件均拒絕完整 PASS，index 不增 PASS；完整集合、同鎖及來源附件俱全的對照通過，entry.required_cases_sha256 等於 target |
| `test_junit_item_without_l1_set_rejected`（R5-F3） | 以 `dataclasses.replace(item, required_l1_set=None)` 的 L1 item 呼叫 `derive("junit", …)` → `HARNESS_EVIDENCE_INGEST_INVALID`；`add_entry` 收到非 junit 而 `l1_set_sha256` 非 None 的 entry → 同碼 |
| `test_junit_judge_matches_p2_vectors`（R5-F3、R2-01） | 以 `importlib.util.spec_from_file_location` 載入 P2 `tests/acceptance/l1_judge.py`；對 P2 `l1_judge_vectors.json` **每筆**向量包成 `fakes_l1` 報告目錄後 `derive("junit", …)`。向量自帶 selector 時先將該值凍結於同組 lock，原始報告 argv 不改；其餘向量用測試預先固定、對應共用呼叫 `-q tests/test_1.py` 的 selector，不以報告回填或省略 selector。`PASS`／`FAIL`／`INSUFFICIENT` 向量分別得 `Derived.result` 同名值，`INVALID` 向量先保留 P2 原始 INVALID，再依可信失敗來源分支：無來源得 `HARNESS_EVIDENCE_INGEST_INVALID`；補齊獨立原始來源且身分可信者得正式 FAIL，P2 verdict 不改。明驗 selector-mismatch、selector-junit-path-ignored 及 pytest 入口處理向量。AST 掃 ingest 的 judge 呼叫必傳凍結 `selector`，不得另寫 `def judge` 或 `"tests"` 屬性大於 0 的判定（唯一實作在 P2） |
| `test_manual_procedure_hash_checked` | `procedure_sha256` 與現行程序檔不同 → `HARNESS_EVIDENCE_INGEST_INVALID` |
| `test_no_target_rejected` | 該 (stage, platform) 無 target → `HARNESS_EVIDENCE_INGEST_INVALID` |
| `test_fail_with_incomplete_round_stays_fail_after_ingest` | 參數化 ab-report（實際 T7→T6 報告）、realhw-report、regression-report：B 一案確定 FAIL＋另一必要案 SKIP／缺失，以及 B FAIL＋另一側／runner INFRA；身分與失敗來源檔完整，ingest 得正式 FAIL 且保存全部完整性診斷。再 ingest 同 artifact 的完整 PASS，item_status／stage_status 仍 FAIL；改 tool／catalog 亦不能洗除。新 RC 及兩平台新 target 後仍須全部必要集合重跑 |
| `test_ab_rc_only_does_not_become_product_fail_at_ingest`（R2-03） | 以實際 T6 跑 B rc=1＋逐案全 PASS 的對照組 → ingest 僅 INFRA_ERROR、無產品 FAIL；同份報告若只把外層 verdict 改成 FAIL 而仍無可驗證來源 → INGEST_INVALID。對照明示產品失敗輪次的 T6 報告，即使同輪 release unknown／另一案缺失仍登錄 FAIL，原始來源在非公開包保全，公開引用／hosted 重驗依 §0.4，無替代時公開正向仍阻擋 |
| `test_t6_rehearsal_and_t15_consumer_integration` | T6 非公開保全報告在隔離彩排 target 下核實來源，僅對 §0.4 允許的公開資料補驗 ingest；必要替代未解仍列 BO-P9-19，可信受限 FAIL 仍登錄；od09-freeze 用 monkeypatch 的 T15 derive_freeze_report 證明唯一委派，接受 S0 各自既有 target；S3 both 項無 target 必拒收且索引／檔案不變，凍結最後 RC 兩平台 target 後才各 ingest 一筆，只有一平台有效不得 SATISFIED |
| `test_legacy_resolution_uses_ingested_evidence` | 以真實 ingest 產生 retest／reuse 來源 entry，清冊引用後 legacy_status PASS；刪附件／改原 target／scope 後不再 PASS。清冊不提供人工 PASS 入口 |

- [ ] **Step 2：Run** `python3 -m pytest -q tests/test_stage3_evidence_ingest.py` → Expected: FAIL（`ImportError`）。
- [ ] **Step 3：實作**（luna）依推導表；junit 以 `xml.etree.ElementTree` 解析；依 P0 T14 在測試檔頭寫 `pytestmark`。
- [ ] **Step 4：Run** 同上 → Expected: PASS，包含凍結 selector 的正反例及 P2 全向量、R3-02 的兩種 INVALID＋可信 FAIL／無來源拒收、R3-01 的兩平台重跑與防重放、T5B loader／adapter／量測→真實 ingest、R12-01 的 Windows COM 逐案傳輸正反例及可信 FAIL 保全、T6 具來源 FAIL／純退出碼對照與 T15 委派；這些都屬本 PR 綠燈條件，不延至後續 Task；正式公開正向仍依本 Task 的 BO-P9-19 驗收邊界。
- [ ] **Step 5：commit** `feat(stage3): 新增出口證據 ingest（由工具報告推導結果並逐檔 hash）`。

---

## Task 15：OD-09 凍結結果的 Stage 3 消費端（`tools/stage3/od09_consume.py`；凍結工具屬 P2 Task 16，R4-F2）

**測試責任：** gb10 的 Claude session（先提交紅燈測試）
**實作責任：** gb10 的 Claude session；terra 獨立審查一至兩輪，重型／原生執行交編排者或 a250113
**Changelog fragment:** `changelog.d/rust-p9-15-od09-consume.md`
**BLOCKED-OWNER:** BO-P9-12 的凍結已由 OD-109 完成；本 Task 仍須核對其原報告／SHA／歷史時序，不因已裁決而手寫 PASS。

**為什麼本 Task 不寫延後項（R4-F2）**：凍結必須早於 Stage 1B 的 48 h 候選長跑，且是正式 Stage 0 出口條件（規格 §12.2 Stage 0 列、§14.2、OD-09）；本 Phase 前置為 P0～P8、最後才建置，若凍結工具放在這裡，Stage 1B 長跑只能延到 Slice 2.4 之後，或靠手改 acceptance（違反單一寫入者）。因此凍結工具、Stage 0 基線證據核對與候選長跑開跑登記一律屬 P2 Task 16（`realhw/acceptance/od09_freeze.py`，只依賴 P2 Task 12／15）。本 Task **不建立、不複製**任何寫入 `longrun_acceptance.yaml` 的程式，只：(1) 把 P2 `freeze --out` 報告（`od09-freeze.json`）轉成 Task 14B `od09-freeze` kind 的 `Derived`；(2) 以 P2 `check_frozen_before` 對「P2 候選開跑登記 ledger 與本索引 `candidate_longrun` entry 中最早的開跑時刻」核對；(3) 提供 `python3 -m tools.stage3 od09 check` 唯讀委派。

**OD-113 移植驗收（M1，跨既有程式的指定落點）**：
- 先修改 `tests/test_od09_freeze.py` 期望並提交紅燈：`CANDIDATE_LONGRUN_ITEMS`／stage_exits 的 candidate_longrun 集合只保留既有 Stage 1B／2.4；兩個舊 S3 ID（`S3-L3-AB-48H-LINUX`、`S3-L3-AB-48H-WINDOWS`）不再可作新登記、未知 ID 仍拒收，原歷史與 earliest start 不變。
- 再修改 `realhw/acceptance/od09_freeze.py` 的候選清單與讀寫相容介面；保留舊 ledger 的逐筆歷史，讀歷史舊 ID 不等於允許重新登記。新增歷史前綴／SHA／截短／錯帳本／併發反例；T6 非長跑零 registration、T15／T14B 同源核對。T1 先採新目錄，與現行清單的暫時不一致在本 Task 解決，M1 出口不得帶此不一致。
- 凍結數值／YAML／OD-109 不改，不重設 earliest start；S3-OD09 只核對既有凍結。歷史計畫不列本 Task 或 B5 待決，僅依開頭的取代規則處理。

**Files:**
- Create: `tools/stage3/od09_consume.py`（沿用 T1 `derived.py`，不 import T14B）
- Modify: `realhw/acceptance/od09_freeze.py`、`tests/test_od09_freeze.py`（僅現行候選清單及必要的歷史讀寫相容／回歸驗收；允許在本 Task 依 TDD 修改，不改 gate 或凍結數值）
- Marker（P0 T14 檔內 `pytestmark`，非 YAML 登錄）：`test_stage3_od09.py: {class: core_portable, resources: [memory_only]}`
- Test: `tests/test_stage3_od09.py`（替身沿用 P2 Task 16 的 `tests/fakes_od09.py`，不另建）

**Interfaces — Consumes:** P2 Task 16 `realhw.acceptance.od09_freeze.{DEFERRED_KEYS, PER_PLATFORM_FIELDS, BASELINE_ITEMS, FREEZE_ITEM, CANDIDATE_LONGRUN_ITEMS, LEDGER_PATH, OD09_CODES, check_frozen_before}` 與 `freeze --out` 報告（`{"thresholds","revision","acceptance_sha256","frozen_at","baseline_evidence","requires_baseline_gate_rerun"}`）；P2 `tests/fakes_od09.py`；Task 1 `stage_exits.json`、`stage3_reason_codes.json`、`jsonio`；Task 14 `load_index`。
**Interfaces — Produces:**

```python
def earliest_candidate_start(index: dict, *, ledger_path: Path,
                             history_sha256: str | None = None,
                             history_records: int | None = None,
                             checkpoint_file: Path | None = None) -> str | None
    # 呼叫端須明確提供 ledger_path，並以 checkpoint_file 或 history_sha256／history_records 二擇一核對完整帳本。
    # min(ledger 每行 started_at, 索引中 item.candidate_longrun 的 entry 之 started_at)；ledger 不可解析行 → HarnessError("HARNESS_EVIDENCE_INGEST_INVALID")
def derive_freeze_report(report_path: Path, *, acceptance_path: Path, index: dict,
                         ledger_path: Path, history_sha256: str | None = None,
                         history_records: int | None = None, checkpoint_file: Path | None = None,
                         expected_report_sha256: str | None = None) -> Derived
    # 帳本與檢查點須由呼叫端提供 checkpoint_file 或完整 history_sha256／history_records；expected_report_sha256 取 Stage 0 S0-OD09-DEFERRED-FROZEN 的 SHA。
    # Task 14B `od09-freeze` kind 的唯一實作：report.acceptance_sha256 != sha256(acceptance_path) → INGEST_INVALID（凍結後 acceptance 又被改）；
    # ts = earliest_candidate_start(...) 或（None 時）"9999-12-31T00:00:00+00:00"；od09_freeze.check_frozen_before(acceptance_path, ts) == [] → PASS，否則 FAIL（detail＝違規清單）
def check_main(argv: Sequence[str]) -> int     # 接收去掉 od09 check 的剩餘旗標 `--acceptance PATH --run-started-at ISO`；只呼叫 od09_freeze.check_frozen_before；[] → 0，否則 1
```

（以下為 P2 Task 16 已定義、本 Task 只讀不寫的契約摘要，供審查對照；權威定義見 `03-stage0-test-infra.md` Task 16。帳本與檢查點介面以現行程序 `docs/rust-refactor/procedures/od09-deferred-freeze.md` 為準。）P2 的 `longrun_acceptance.yaml` 把三個延後項放在 `thresholds.{resources,min_effective_load,comparison_uncertainty}`；初始設計曾為 `status: deferred`、`per_platform.{linux,windows}.<field>` 數值為 null，**現行正式檔已依 OD-109 全部 frozen 並填值**。歷史未凍結反例只以 T2 的明示 historical-deferred 模式或既有 P2 歷史 helper 在隔離副本準備，不改正式檔。P2 gate 對 deferred 一律 `BLOCKED`，對 `status: frozen` 已有判定規則（P2 Task 15 checks 表的 `resources`／`min_effective_load`／`comparison_uncertainty`／`error_rate_relative`／`throughput_relative`／`stuck_relative` 列），且只讀 `per_platform[platform]`。讀寫契約（路徑、欄位名、型別）以 P2 Task 15「延後項讀寫契約」表為唯一來源；寫入端（stats → propose → freeze、`check_frozen_before`、`register_candidate_start`、凍結輸出對正式 gate 的整合測試 `tests/test_longrun_gate_frozen.py`）全部屬 P2 Task 16。本 Task **不改 gate 判定、不改名、不寫任何 `thresholds.*`、不另設子樹**。

公式、前置與寫入規則以 P2 Task 16 為準，本計畫不重複；P2 Task 16 公式或欄位變更時只需改 P2，本 Task 的 `test_p2_od09_api_consumed` 會先紅。

**Steps:**

- [ ] **Step 1：寫失敗測試**（luna）`tests/test_stage3_od09.py`（`pytestmark = [core_portable, memory_only]`；替身用 P2 `tests/fakes_od09.py`，凍結一律呼叫 P2 `realhw.acceptance.od09_freeze.freeze`），關鍵測試：

  > 現行權威測試為 `tests/test_stage3_od09.py` 與 `tests/test_od09_freeze.py`。以下範例未列檢查點或完整歷史錨點的呼叫僅供流程示意，不是可直接執行的現行介面範例。

```python
def test_p9_has_no_od09_writer():
    # R4-F2：延後項唯一寫入者是 P2 Task 16；P9 不得出現第二個寫入端
    assert not (ROOT / "tools" / "stage3" / "od09_freeze.py").exists()
    for p in (ROOT / "tools" / "stage3").rglob("*.py"):
        src = p.read_text(encoding="utf-8")
        assert not ("longrun_acceptance" in src and ("safe_dump" in src or "atomic_write_text" in src or "write_text" in src)), p
        assert "def freeze(" not in src and "def propose(" not in src and "def register_candidate_start(" not in src, p
    # CLI parser／拒絕寫入子命令的測試交 T17；本 Task 不 import 尚未交付的 __main__。


def test_p2_od09_api_consumed():
    from realhw.acceptance import od09_freeze
    cat = json.loads((ROOT / "tests" / "acceptance" / "stage_exits.json").read_text(encoding="utf-8"))["items"]
    by_id = {i["item_id"]: i for i in cat}
    assert {k: v["platform"] for k, v in by_id.items() if v["candidate_longrun"]} == dict(od09_freeze.CANDIDATE_LONGRUN_ITEMS)
    for item in (*od09_freeze.BASELINE_ITEMS.values(), od09_freeze.FREEZE_ITEM):
        assert by_id[item]["stage"] == "0"
    assert by_id[od09_freeze.FREEZE_ITEM]["evidence_kind"] == "od09-freeze"
    codes = json.loads((ROOT / "tools" / "stage3" / "stage3_reason_codes.json").read_text(encoding="utf-8"))["codes"]
    assert set(od09_freeze.OD09_CODES) <= set(codes)


def test_derive_pass_after_stage0_freeze(tmp_path):
    from realhw.acceptance import od09_freeze
    env = fakes_od09.od09_env(tmp_path)                                  # P2 替身：只含 P2 檔的最小 repo
    prop = od09_freeze.propose(env.linux_stats, env.windows_stats, baseline_gates=env.baseline_gates)
    rep = od09_freeze.freeze(env.acceptance, prop, decision_id="OD-09-F1", approved_by="owner", overrides={},
                             stage0_index=env.stage0_index, evidence_root=env.evidence_root, ledger_path=env.ledger,
                             addenda_path=env.addenda, now=fakes_od09.ts(20, 9))
    report = tmp_path / "od09-freeze.json"
    report.write_text(json.dumps(rep), encoding="utf-8")
    od09_freeze.register_candidate_start(env.acceptance, item_id="S1B-L3-MIXED-48H-WINDOWS", platform="windows",
                                         run_id="s1b-1", started_at=fakes_od09.ts(21, 0), ledger_path=env.ledger)
    d = od09_consume.derive_freeze_report(report, acceptance_path=env.acceptance, index=fakes.empty_index(),
                                          ledger_path=env.ledger)
    assert d.result == "PASS"
    assert od09_consume.earliest_candidate_start(fakes.empty_index(), ledger_path=env.ledger) == fakes_od09.ts(21, 0)


def test_derive_fail_when_candidate_entry_predates_freeze(tmp_path):
    from realhw.acceptance import od09_freeze
    env = fakes_od09.od09_env(tmp_path)
    prop = od09_freeze.propose(env.linux_stats, env.windows_stats, baseline_gates=env.baseline_gates)
    rep = od09_freeze.freeze(env.acceptance, prop, decision_id="OD-09-F1", approved_by="owner", overrides={},
                             stage0_index=env.stage0_index, evidence_root=env.evidence_root, ledger_path=env.ledger,
                             addenda_path=env.addenda, now=fakes_od09.ts(20, 9))
    report = tmp_path / "od09-freeze.json"
    report.write_text(json.dumps(rep), encoding="utf-8")
    idx = fakes.index_with_entry("S1B-L3-MIXED-48H-WINDOWS", platform="windows", started_at=fakes_od09.ts(19, 0))   # 未登記、早於凍結
    d = od09_consume.derive_freeze_report(report, acceptance_path=env.acceptance, index=idx, ledger_path=env.ledger)
    assert d.result == "FAIL"
    assert sorted(d.detail) == sorted(f"{k} frozen after run start" for k in od09_freeze.DEFERRED_KEYS)
```

（測試檔頭 `ROOT = Path(__file__).resolve().parents[1]`、`import json`、`import stage3_fakes as fakes`、`import fakes_od09`，`od09_consume` 於函式內 import；`fakes_od09` 為 P2 Task 16 的替身，本 Task 不修改；`fakes.empty_index()`／`fakes.index_with_entry(item_id, *, platform, started_at)` 為 Task 2 基礎替身既有的索引建構函式，若缺 `started_at` 參數於本 Task 以 keyword-only 擴充。）

| 測試名 | 斷言 |
|---|---|
| `test_derive_invalid_when_acceptance_changed_after_report` | freeze 後在複本改動任一鍵 → `derive_freeze_report` 拋 `HarnessError`，`.code == "HARNESS_EVIDENCE_INGEST_INVALID"` |
| `test_derive_pass_without_candidates` | freeze 後 ledger 與索引皆無候選 → `PASS`（以 `9999-12-31` 時刻只驗「已凍結且無 null」） |
| `test_derive_fail_when_report_claims_frozen_but_values_null` | freeze 後複本把 `per_platform.windows.max_reruns` 改 null 並同步改報告的 `acceptance_sha256` → `FAIL`，`detail` 含 `"comparison_uncertainty.per_platform.windows.max_reruns missing"` |
| `test_earliest_candidate_start_rejects_malformed_ledger` | ledger 一行 `{bad` → `HARNESS_EVIDENCE_INGEST_INVALID` |
| `test_od09_check_delegates_to_p2` | monkeypatch `realhw.acceptance.od09_freeze.check_frozen_before` 記錄呼叫並回 `[]`／`["x"]` → 直接呼叫 `od09_consume.check_main(["--acceptance",A,"--run-started-at",T])` 各呼叫一次、exit 0／1；完整 main argv 測試交 T17 |
| `test_current_candidate_list_and_legacy_history` | 修改 P2 tests/test_od09_freeze.py 驗兩個舊 S3 ID 新登記被拒、未知 ID 仍拒、歷史逐筆讀取與 earliest start／前綴 SHA 保留；現行候選集合與 T1 catalog 一致。T14B 的委派／ingest 串接驗收排在該 Task，不放本測試檔 |

- [ ] **Step 2：Run** `python3 -m pytest -q tests/test_stage3_od09.py tests/test_od09_freeze.py` → Expected: FAIL（尚無 od09_consume；現行清單仍允許兩個舊 S3 ID）。先提交這批紅燈；不包含 T14B／CLI 的未交付依賴。P2 `tests/test_longrun_gate_frozen.py` 保持原 gate 斷言。
- [ ] **Step 3：實作**（haiku）`od09_consume.py` 只 import `realhw.acceptance.od09_freeze` 的唯讀符號與 `check_frozen_before`；不得 import `freeze`／`propose`／`register_candidate_start`，不得開啟 `longrun_acceptance.yaml` 寫入；另依紅燈修改現行 od09_freeze.py 候選清單與歷史相容介面。T14B 日後才接本 Task 的 derive_freeze_report，T17 才接 CLI。
- [ ] **Step 4：Run** 同上＋P2 `tests/test_longrun_gate_frozen.py`＋`tests/test_stage3_consumes.py` → Expected: PASS。【BLOCKED-OWNER BO-P9-12】既有 OD-109 凍結只做唯讀核對並保全原 od09-freeze.json／SHA／歷史附件；本 Task 不要求正式登錄。T14B／T17 交付後，S0 項依自己的既有 target 登錄；S3 項待最後 RC 的 linux／windows target 都凍結後，再以 od09-freeze kind 分平台 ingest，不重新 freeze。
- [ ] **Step 5：commit** `feat(stage3): 新增 OD-09 唯讀消費端並移除 S3 長跑候選登記`（含 od09_consume.py、realhw/acceptance/od09_freeze.py、必要 P2／Stage 3 測試及 fragment；不修改凍結 YAML／歷史帳本）。

---

## Task 16：Python daemon 退役切換（packaging）

**測試責任：** gb10 的 Claude session（先提交紅燈測試）
**實作責任：** gb10 的 Claude session；terra 獨立審查一至兩輪，重型／原生執行交編排者或 a250113
**Changelog fragment:** `changelog.d/rust-p9-16-python-daemon-retirement.md`
**BLOCKED-OWNER:** BO-P9-13、BO-P9-19；B6 的停發 wheel／exe、install 退役範圍須有取代 OD-50／78 的具名裁決。BO-P9-17 自架發布要求已撤銷，RC 採 hosted Windows 原生建置；實機／原生驗收仍交 a250113。

退役範圍：產品 release artifact 不再包含或啟動 Python daemon（無 `py/` runtime、無 `daemon.entry`／`runtime`／`package`、無 `python_cli_delegate`、CLI 不再 fallback 到 `-m sw_core.daemon`、release workflow 不再發佈 wheel 與 PyInstaller exe）。**不刪除** repo 中的 `sw_core/`（A/B 基線重現仍需要；刪除需另一次擁有者裁決），不影響 `realhw/`、`regression/`、`reliability/`、`func-test/`、`tools/uart_stdio_bridge/`、`tests/contract_blackbox/`、`tests/acceptance/`、`tools/stage3/` 與既有 pytest。

**受測物即發佈物**：Stage 3 bundle 在核准前就以最終形狀建置（manifest 只帶靜態標記 `retirement: {"python_daemon": "removed"}`，沒有任何核准或 hash 欄位），以它設定 Stage 3 target、跑完全部 Stage 3 證據；核准只寫進 `packaging/python_daemon_retirement.json`；發佈時以 `retirement verify --mode release --bundle-manifest` 要求所發佈 bundle 的 manifest sha256 等於該平台已記錄的 target，並直接上傳受測 bundle 本身，**不重新建置**（重建會改變 `created_at` 等位元組，使證據失效）。

**manifest 相符不等於內容相符（R2-F7）**：manifest 只是宣告，保留已核准的 manifest、替換 `bin/serialwrapd` 仍會讓「manifest sha256＝target」成立；`runtime_digest` 也只雜湊宣告值。因此發佈邊界必須對**實際位元組**再驗兩層：(1) Task 3 `verify_bundle` 逐一重算 manifest 宣告的 component（CLI、daemon launcher…）；(2) Task 3 `bundle_tree_sha256` 重算整個 bundle 檔案樹，必須等於設定 Stage 3 target 時凍結的 `stage_targets["3"][platform].bundle_tree_sha256`（Task 14 `set_target`）——這一層守住 manifest 只帶 hash、沒有 path 的 `assets`，以及新增的旁載檔（例如 Windows `bin/version.dll`）。target 的 tree 不是唯一防線（R3-F2）：若受測後新增旁載檔、再對同一 manifest 重設 target，發佈時的 tree 比對會對上新凍結值；因此 Task 14 `set_target` 拒絕「同 artifact_id、不同 tree」，且每筆證據自帶受測內容指紋（`bundle_tree_sha256`／`runtime_tree_sha256`，執行 artifact 者來自產生端量測；只有 TREE_EXEMPT_KINDS 才作 target 索引綁定），與 target 不符即過期，`stage_status` 不再是 `PASS`，發佈因 `"retirement: stage 3 not PASS: …"` 被拒。打包後再以 `retirement verify-archive` 從**最終 archive 的位元組**解開、重算同兩層，並由同一份已驗證位元組產生 `SHA256SUMS`；release job 只上傳該 archive，避免「驗目錄、傳另一份」的 TOCTOU。

**OD-113 移植驗收（M4／整合契約 3、6）**：不是直接套用舊 p9a workflow。以現行 main 的 stage／release 介面重接；RC 先在 `retired:false` 建出 Stage 3 退役形狀並上傳 prerelease，不跑只允許 `retired:true` 的 release verify。正式 promote 才檢查核准 metadata、全部必要證據與原 RC archive；不重新 build／pack。完整流程為編排者推定（擁有者可改），M4R 演練正向及缺 stage／檔案／SHA／證據的拒絕路徑。

本 Task 必須交付：`scripts/rust/release_assets.py` 的 Stage 3／archive 定位／精確資產白名單、兩平台 RC 建置與上傳入口、`mkbundle-windows.ps1` 及共用 manifest helper、`release_promote_guard.py` 的 retirement metadata 限定轉換及 T14 index 只增檢查接線、Stage 3 RC-INSTALL／RELEASE-INSTALL 指南、`install.sh` 取消產品 Python 需求與 README 中英同步。guard 新放行的路徑僅為有欄位限制的 retirement false→true 授權變更；docs 證據仍走既有白名單，但 index 必按 T14 比對全部既有 RC tags 的版本，不因路徑已放行而略過內容檢查。不放行 realhw 執行帳本、工具、workflow、install.sh 或 README 的 RC 後修改。所有產品／工具／安裝變更與 VERSION／Cargo／golden 升 1.0.0 均在 RC 前合入。

**archive 佈局決定（本 Task 的工程方案）**：沿現行外層 `serialwrap-<V>-<platform>-x86_64/versions/<V>/release-manifest.json`；受測 `bundle_dir` 指 versions/<V> 根。只允許佈局契約明列的外層入口相對 symlink 指向同 archive 的版本內 component；版本樹內仍只准一般檔。pack、verify-archive、loader／install／release_assets 共用明確定位規則，驗外層與入口的完整白名單；拒絕未宣告 link、絕對／逃逸／循環 link、重複／路徑穿越／device 成員。Windows zip 只用安全 POSIX 成員名及已核對的入口複本。這是把原「完全禁止外層／symlink」改為受控既有佈局，不能放寬成任意 link。

**共享 layout 與打包測試（R4-02）**：T16 新增 `scripts/rust/release_layout.py` 的純資料 helper，輸入平台／版本，輸出外層、版本根、manifest 位置及明列的外層入口／metadata 白名單；pack、verify-archive、release_assets 及測試 fixture 共用定位。測試另固定核對上述已知 manifest 相對路徑範本，不能讓錯 helper 與 fixture 互相證成。成員預期為「版本根前綴＋受測 bundle 全部一般檔」再加「該平台明列外層成員及必要目錄」，排序且精確等值；版本樹每檔內容 SHA／整樹 digest 必與受測 bundle 相同。Linux 受控入口為相對 symlink，逐一驗名稱、link target 與指向的版本內 component；Windows 為一般檔入口複本，逐一驗與版本內對應 component 位元組相同，sidecar／metadata 另依白名單契約驗內容。不得要求扁平 archive 或把合法外層 link 當作一律禁止；任意額外檔、錯入口複本及不安全成員仍拒收。

target 另凍結兩平台 **RC archive SHA256**（CLI `evidence target --archive PATH`，Stage 3 必填），以及 catalog／bundle／runtime tree；archive 安全解析後的版本根須與受測目錄一致。promote 以同一 RC bytes 重驗 hash、component、版本樹與完整證據，再上傳及下載重驗；`SHA256SUMS`／指南可作發布 metadata，但 archive 與內嵌 1.0.0 版號／manifest 不變。A 配對包只供驗收，必驗同 CLI SHA，不能混入 B 對外精確資產集合。

**共同輪次發布守門（R3-01）**：retirement metadata 另凍結 `stage3_candidate_round_id`；兩平台 target、entry 及原始執行 context 必屬目前同一輪次、archive SHA 各自相符。`verify(mode="repo")` 核對核准輪次存在且等於目前輪次與兩平台 target；release verify／verify-archive 重驗全部公開必要來源及雙 gate；stage_status 已包含 restricted 正式 FAIL，三個發布入口沿用它即阻擋，不另加 gate、不讀私有根或宣稱重驗原始事件。hosted promote 另比對下載來源的 RC tag 等於該輪 `rc_tag`。即使 Windows 位元組未變，舊輪次 PASS 也不能放行；重算 evidence_index_sha256／重新核准 metadata 不能把它變成新輪次證據。核准前後不改 archive／manifest，輪次只在證據及授權 metadata，不能為加輪次重打受測包。

**index 歷史接線與 FAIL 先行（R9-01／R10-01）**：本 Task 的 `release_promote_guard.py` 在 hosted promote 上傳前，依 T14 規則讀取全部既有 `v1.0.0-rc.*` tag commit 的 index，各與待發布 head 呼叫 `check_index_append_only`；完整歷史／tags、祖先關係、base 缺路徑與讀取錯誤的區別均須驗收。任何違規、取不到 base 或歷史不連續即拒絕，即使 required／legacy 全 PASS 且重新核准 index hash 亦同。promote 使用已合併進受保護 main 的核准 head；按 §0.4 在核准前與 promote 前確認該 artifact 無未合併的 FAIL PR、所有已核實 FAIL 已先以獨立 PR 合併 main，尚未合併即停止發布程序，不能靠 RC tags 尚無該 FAIL 或重算 hash 放行。此程序檢查由 runbook／編排者確認，不要求純函式自行查詢 PR；只增函式仍只接 PR CI 與 hosted promote，離線 release verify／verify-archive 維持對目前 index 的來源及雙 gate 重驗，不另建立歷史來源或錨點系統。

**Windows COM 來源重驗（R12-01）**：上述三個發布入口對 `S3-L15-RELEASE-AB-WINDOWS`，同樣依凍結逐案映射重驗兩側 transport／原生開埠、實際平台、artifact 與輪次的必要公開來源，不因 index 曾標 SATISFIED 而略過；需 COM 案只接受原生 pair／OD-08 核准實體替代，不需 COM 案照映射。T16 先用完整來源 fixture 驗三入口，T14B 交付後在 M4 收尾串接真實來源核實與公開 ingest。公開正向須依 BO-P9-19 成立，不取得或上傳原始開埠紀錄／主機資料；只有私有 hash 或外層 Windows 字串時三入口皆拒絕，可信 FAIL 的保全不變。

補 TDD：retired:false 的 RC 可建置／pack／安全驗證／上傳；同條件直接正式 promote 必拒絕；全必要證據已齊但 Canary 無資料可通過預設 gate；未經裁決改角色拒絕；archive 外層／受控 link 正向、偽 link／錯 manifest stage／錯 bundle 路徑／錯 SHA／缺附件負向；RC 上傳後下載重驗，promote 不執行 build／pack。舊樣本內平面 archive 路徑一併改用共享 layout fixture，不能只改驗證器不改安裝與測試。

T16 先建立 `tools/stage3/__main__.py` 的 retirement CLI 骨架，T17 再擴充；不依賴 T12／Canary 真實模組，fakes 以 schema 報告資料提供 reference 狀態。

**Files:**
- Create: `tools/stage3/retirement.py`
- Create: `scripts/rust/release_layout.py`（共用 archive 佈局與完整外層白名單；純資料 helper，不依賴 T17）
- Create: `tests/fakes_retirement.py`（`retirement_repo(root, *, stage3_result, legacy_result="PASS")`：建含證據索引、兩平台 Stage 3 target、`evidence_root` 與 keep 清單目錄的假 repo；先建立 T14 格式的完整 scope／核定及歷史 targets／證據，再凍結 Stage 3 scope hash；legacy_result 控制 resolutions／附件的真實資料，不 monkeypatch legacy_status 回值；`stage3_result ∈ {"PASS","BLOCKED","FAIL"}`，entries 一律以 `fakes_evidence.entry(repo, …, n=0)` 登錄（reference 項預設可以沒有 entry；需資料時以格式化報告替身產生，canary-report 帳本版本為 `ts(10,0)`／100，供 `test_release_allowed_with_reference_canary_incomplete` 以 n=7 登錄較新報告）；兩平台 bundle 位於 `bundles/<platform>/`，以 `make_bundle(stage="3", target=…)` 建立後再放一個資產檔 `assets/skill/SKILL.md`，**之後**先 begin_candidate_round，再以同 ID 的 `set_target(…, candidate_round_id=ID, bundle_dir=bundles/<platform>)` 凍結兩平台 target，使 `bundle_tree_sha256` 涵蓋資產；同時傳已 pack 的 RC archive 並綁 archive_sha256；`approved(repo)` 回傳依索引目前共同輪次及兩平台 target 填好核准欄位的 retirement dict；`bundle_args(repo)` 回傳 `{p: repo/"bundles"/p/"release-manifest.json"}`；`rc_archives(repo)` 回傳已在目前共同輪次凍結的兩平台原 RC archive 路徑）
- Modify: `scripts/rust/mkbundle.sh`（將既有 `--stage 1|2` 擴為含 3，新增 `--plan-only`；呼叫 `python3 -m tools.stage3 retirement bundle-plan`）
- Modify: `contracts/release_manifest.schema.json`（新增選填 `retirement`：`{"python_daemon": const "removed"}`；`stage=="3"` 時必填，且 `components.daemon.implementation=="rust"`、無 `python_cli_delegate`、daemon 無 `entry`／`runtime`／`package`；有 `retirement` 時 `stage` 必須為 `"3"`）
- Modify: `crates/sw-proto/src/release_manifest.rs`（`python_cli_delegate_entry` 改為 `Option<Vec<String>>`：只有帶退役標記的 manifest 可以缺；新增 `ManifestError::RetirementInconsistent(&'static str)`）、P3 委派路徑（`crates/sw-cli/src/delegate.rs`，`None` 時沿用既有 `INTERNAL_ERROR` 路徑，不新增錯誤碼；Stage 3 CLI 已全原生，正常不會走到）、`crates/sw-cli/src/commands/daemon_cmd.rs`（P4 `locate_daemon_argv`）、`crates/sw-daemon/src/launcher.rs`
- Modify: `.github/workflows/release.yml`、`scripts/rust/release_assets.py`、`scripts/rust/release_promote_guard.py`、`scripts/rust/mkbundle-windows.ps1` 及其 manifest helper、`install.sh`、`README.md`；新增／修改對應發布與 archive 安全測試
- Create: `tools/stage3/__main__.py`（retirement 骨架；T17 擴充）
- Modify: `docs/rust-refactor/plans/rust-architecture.md` §10.1（加入 `retirement` 欄位、Stage 2 起 Rust daemon 的形狀 `components.daemon{implementation:"rust",version,git_revision,launcher:{path,sha256}}`、`mkbundle.sh` 實際旗標 `--dev --out --target --profile --delegate-sentinel --print-dir --version-override --stage --plan-only`）
- Marker（P0 T14 檔內 `pytestmark`，非 YAML 登錄）：（`test_stage3_retirement.py: {class: core_portable, resources: [memory_only]}`、`test_stage3_retirement_posix.py: {class: posix_only, resources: [process_rpc]}`、`test_stage3_retirement_process.py: {class: core_portable, resources: [process_rpc]}`）
- Test: `tests/test_stage3_retirement.py`、`tests/test_stage3_retirement_process.py`（真實 CLI 子程序）、`tests/test_stage3_retirement_posix.py`（呼叫 `bash scripts/rust/mkbundle.sh`）、`crates/sw-proto/tests/release_manifest_retirement.rs`、`crates/sw-cli` 內 `daemon_cmd.rs` 的 `#[cfg(test)] mod retired_tests`（`locate_daemon_argv` 為 crate 內函式）、`crates/sw-daemon/tests/launcher_retired.rs`

**Interfaces — Consumes:** Task 14 `stage_status`／`legacy_status`／`load_index`／`check_index_append_only`（promote guard）、S3-E 正式清冊與 `stage_targets["3"][platform].{bundle_tree_sha256,legacy_scope_sha256}`；Task 3 `runtime_digest`／`verify_bundle`／`bundle_tree_sha256`、T1 分母鎖／seed 與 T14 target 的 required_cases_sha256；本 Task 共享 release_layout helper；P3／P4 `ReleaseManifest::parse`、`parse_manifest`；P4 `locate_daemon_argv(ctx)` 與 `launcher.rs`。
**Interfaces — Produces（Python）：**

```python
RETIREMENT_PATH: Path      # <repo>/packaging/python_daemon_retirement.json
MANIFEST_MARKER: Mapping[str, str] = {"python_daemon": "removed"}
KEEP_PYTHON_TEST_TOOLS: tuple[str, ...] = ("realhw", "regression", "reliability", "func-test", "tools/uart_stdio_bridge",
                                           "tests/contract_blackbox", "tests/acceptance", "tools/stage3", "sw_core")
def load_retirement(path: Path = RETIREMENT_PATH) -> dict
def verify(retirement: dict, *, repo_root: Path, mode: str, evidence_root: Path | None = None,
           bundle_manifests: Mapping[str, Path] | None = None) -> list[str]     # mode: "repo" | "release"
def bundle_plan(stage: str, retirement: dict, *, dev: bool) -> dict
    # 鍵：stage、retirement_applies、publishable、candidate、manifest_retirement；retirement_applies 為 true 時另有
    # include_python_runtime、include_python_cli_delegate、daemon_implementation
def github_output(retirement: dict) -> str   # "retired=true\n" 或 "retired=false\n"
ARCHIVE_SUFFIX: Mapping[str, str] = {"linux": ".tar.gz", "windows": ".zip"}
def pack_bundle(bundle_dir: Path, out: Path) -> None
    # 依上列受控現行 archive layout 包裝 versions/<V> 受測根；外層入口只允許契約明列的相對 link／複本。
    # 成員為安全 POSIX relpath，穩定排序；版本根內非一般檔、未宣告／逃逸 link、重複或不安全成員均拒絕。
    # RC 建置時 pack 一次；正式 promote 不重打 archive。
def verify_archive(retirement: dict, *, repo_root: Path, platform: str, archive: Path, mode: str = "release") -> tuple[list[str], str]
    # 回 (violations, archive_sha256)；archive_sha256 為「實際被驗證的那份位元組」的 sha256（只讀檔一次，hash 與解開皆取自同一 bytes）
```

`verify` 規則（違規字串前綴固定為 `"retirement:"`）：
- `retired is False`：先驗預設 metadata 結構，其餘欄位必須為 null（`evidence_index` 除外；`stage3_target_artifact_ids` 兩值與 `stage3_candidate_round_id` 均為 null）。只有 `mode=="repo"` 且結構合法才回 `[]`；`mode=="release"` 時，**函式本身**必回含 `"retirement: retirement not approved"` 的非空違規清單，其他結構錯誤照列，不因缺 evidence_root／bundle_manifests 而漏掉未核准違規。
- `retired is True`，`mode=="repo"`：`evidence_index` 存在且 sha256 等於 `evidence_index_sha256`；`approved_by`／`approved_at`／`decision_ref`／`effective_bundle_version` 非 null；`stage3_target_artifact_ids.{linux,windows}` 皆非 null 且分別等於索引 `stage_targets["3"][platform].artifact_id`；`stage3_candidate_round_id` 等於 index.current_candidate_round_id、兩平台 target 同輪且 rc_tag／archive 與 history 一致；`KEEP_PYTHON_TEST_TOOLS` 全部存在。
- `retired is True`，`mode=="release"`：上述全部，加上 `evidence_root` 必填（缺 → `"retirement: evidence root required"`）且 `stage_status(index,"3", evidence_root=…, cases=…)["result"] == "PASS"`（否則 `"retirement: stage 3 not PASS: <result>"`）；**還必須** `legacy_status(index, catalog=…, evidence_root=…, cases=…)["result"] == "PASS"`（否則 `"retirement: legacy obligations not PASS: <result>"`，逐 key 附原因）。不得因 Stage 3 PASS、retired:true 或有具名 metadata 而略過遺留 gate；公開必要來源另按 §0.4 重驗，只有私有原始 hash／不可核驗摘要時回違規 `"retirement: public evidence not verifiable"`，不能僅靠核准 metadata 或名目 gate PASS 放行（BO-P9-19 未解時公開正向仍阻擋）；`bundle_manifests` 必須恰含 `linux`、`windows`，每個檔案的 sha256 等於 `stage3_target_artifact_ids[platform]`（`"retirement: bundle manifest mismatch: <platform>"`），且 manifest 帶 `MANIFEST_MARKER`、`bundle_version == effective_bundle_version == "1.0.0"`；**另對實際 bundle 位元組核對（R2-F7）**——`bundle_dir = bundle_manifests[platform].parent`，檔名必須為 `release-manifest.json`（否則 `"retirement: bundle manifest not at bundle root: <platform>"`）；(a) Task 3 `verify_bundle(bundle_dir, manifest_doc, label=platform)` 的每筆違規 v 轉為 `"retirement: bundle content mismatch: <platform>: <v>"`（CLI、daemon launcher 被替換或刪除在此現形）；(b) `stage_targets["3"][platform]` 缺 `bundle_tree_sha256` → `"retirement: target missing bundle tree: <platform>"`；`bundle_tree_sha256(bundle_dir)` 不等於它 → `"retirement: bundle tree mismatch: <platform>"`（資產檔被改／刪、新增旁載檔在此現形），`bundle_tree_sha256` 拋 `HARNESS_ARTIFACT_MISMATCH` → `"retirement: bundle non-regular file: <platform>"`。(a)(b) 不因 manifest sha256 相符而略過，兩者都執行並全部列出。

`verify_archive` 規則（違規前綴 `"retirement:"`）：`mode=="candidate"` 可在 retired:false 執行，只驗 Stage 3 形狀、來源 manifest／component、完整 layout／安全成員與 archive hash，不要求最後出口 PASS、不核准退役；`mode=="release"` 則必須 retired:true、stage_status(3) 與 legacy_status 都 PASS、完整必要證據及核准 target；**僅 `mode=="release"` 且 `retired is False` 時**，函式回傳的 violations 本身必含 `"retirement: retirement not approved"`，CLI 將此違規映射為 exit 2／`HARNESS_RETIREMENT_NOT_APPROVED`，不寫 SHA256SUMS。其餘違規依既有規則處理。讀 archive 一次，從同一 bytes 計 SHA 與安全解析；外層／versions 根／入口依本 Task 佈局契約定位、逐一驗證，不接受任意 wrapper 或 link。版本根重算 verify_bundle／bundle_tree；release 模式另要求核准共同輪次有效、原始執行證據屬該輪，archive SHA 等於該輪 target 的 RC archive SHA、manifest 等於核准 artifact；hosted 另驗下載 RC tag 等於該輪 rc_tag。任何不符均拒收；`--sha256sums OUT` 只有通過才寫相應 archive 的 SHA，不把 candidate 模式當正式核准。

`bundle_plan` 規則（P4 對 Stage 1A～2.4 bundle 內容的既有決定不由本 Task 改變；`publishable`、`candidate` 只出現在 plan 與 mkbundle stdout，不寫進 manifest，因此不影響受測 bundle 的位元組）。**mkbundle 旗標與表列的對應**：規則表用 manifest 的 stage 名稱，`mkbundle.sh --stage <1|2|3>` 的旗標值 `1`、`2` 對應「`1A`～`2.4`」列，`3` 對應 stage `3` 列；`--dev` 對應 dev 欄（`--release-bundle` 為非 dev）。**`dev_build` 補註（T16-a2，D11 (b)）**：Stage 3 的 manifest `stage` 一律是字串 `"3"`，`publishable`／`candidate` 不寫進 manifest；但 `--dev --stage 3`（含 test-fakes）的 manifest 另帶 `dev_build: true`，使 T3 能拒收 dev 建置當候選 B；`--release-bundle` 建置不帶這個鍵，位元組與本表形狀相同：

| stage | retired | dev | 結果 |
|---|---|---|---|
| `1A`～`2.4` | false | 任意 | `{"stage":s,"retirement_applies":false,"publishable":not dev,"candidate":false,"manifest_retirement":null}`；mkbundle 依 P4 既有行為組裝 |
| `3` | false | 任意 | `{"stage":"3","retirement_applies":true,"publishable":false,"candidate":true,"include_python_runtime":false,"include_python_cli_delegate":false,"daemon_implementation":"rust","manifest_retirement":{"python_daemon":"removed"}}`（核准前可建置／上傳 RC prerelease；不可作正式 1.0.0 promote） |
| `3` | true | false | 同上但 `"publishable":true,"candidate":false` |
| `3` | true | true | 同上但 `"publishable":false,"candidate":false` |
| `1A`～`2.4` | true | false | `HarnessError("HARNESS_RETIREMENT_INCONSISTENT")`（退役後不得再發佈非 Stage 3 的正式 bundle） |
| `1A`～`2.4` | true | true | `{"stage":s,"retirement_applies":false,"publishable":false,"candidate":false,"manifest_retirement":null}`（僅供測試） |

`HARNESS_RETIREMENT_NOT_APPROVED` 只用在發佈路徑：`verify(mode="release")` 與 `verify_archive(mode="release")` 在 `retired is False` 時均由函式產生上述未核准違規；兩個 CLI 將該違規映射為此碼（exit 2），不能只靠 CLI 額外檢查，直接呼叫函式的消費者也不得得到成功。正式 promote 因此不會在未核准時執行；RC prerelease 的建置／pack／candidate archive 驗證不使用此 release 守門。

**Interfaces — Produces（Rust）：**

```rust
// crates/sw-proto/src/release_manifest.rs（在 P3／P4 既有 ReleaseManifest 上修改）
pub struct ReleaseManifest { /* … */ pub python_cli_delegate_entry: Option<Vec<String>>, /* … */ }
pub struct Retirement { pub python_daemon: String }          // 只接受 "removed"
pub enum ManifestError { InvalidJson(String), Schema(String), RetirementInconsistent(&'static str) }
impl ReleaseManifest {
    pub fn retirement(&self) -> Option<&Retirement>;
    pub fn python_daemon_retired(&self) -> bool;             // retirement.python_daemon == "removed"
}
pub fn validate_retirement(m: &ReleaseManifest) -> Result<(), ManifestError>;
// 規則：retired ⇒ stage == "3" && components.daemon.implementation == "rust" && components.python_cli_delegate 不存在
//       && daemon 無 entry/runtime/package；stage == "3" ⇒ retired；python_cli_delegate_entry 為 None ⇒ retired（否則 Schema，維持 P3 行為）
// ReleaseManifest::parse 與 parse_manifest 皆在成功解析後呼叫 validate_retirement

// crates/sw-cli/src/commands/daemon_cmd.rs（P4 DF-05）
pub fn locate_daemon_argv(ctx: &Ctx) -> Result<Vec<String>, DaemonLocateError>;
// 退役 manifest：第 3 步（components.daemon.runtime.path ＋ -I -m sw_core.daemon）一律跳過——即使被竄改而帶 runtime；
// 第 1、2 步都不可用時沿用既有 DAEMON_BINARY_NOT_FOUND（不新增錯誤碼）

// crates/sw-daemon/src/launcher.rs
pub enum LaunchPlan { RustNative, PythonChild { argv: Vec<String> } }
pub enum LaunchError { PythonDaemonRetired, ManifestInvalid(String) }
pub fn resolve_launch(manifest: &ReleaseManifest) -> Result<LaunchPlan, LaunchError>;
// python_daemon_retired() 為 true 而 implementation == "python"（被竄改的 manifest）→ PythonDaemonRetired；
// main 將其輸出 stderr "serialwrapd: INTERNAL_ERROR: python daemon retired by release manifest" 並 exit 2（沿用既有 INTERNAL_ERROR，不新增碼）
```

`sw-cli`／`sw-daemon` 中不得新增任何平台 cfg（arch §2）。

**兩平台 mkbundle 變更**：擴充現行 `--stage 1|2`（Windows 對應參數）到 3，保留所有既有旗標與 Stage 1／2 形狀；新增 `--plan-only`，不 build。Stage 3 依 bundle_plan 移除產品 Python runtime／delegate，Rust daemon 只留 launcher，寫靜態 retirement 標記。manifest stage 為字串 `"3"`（與 schema／Rust／loader／validator 同步），內嵌版號 1.0.0；候選 tag 為 v1.0.0-rc.N。Stage 3 RC 以 retired:false、最終退役形狀建包；publishable 只表示可正式 promote，不妨礙 candidate prerelease。版本根與外層安裝 layout 按上列契約產出；建包成功時 stdout 維持只輸出絕對目錄（`--print-dir` 既有承諾，`mk_ab_pair` 等呼叫端依賴這個形狀），`publishable`／`candidate` 改由 `--plan-only` 的 JSON 取得（T16-a2 修正原「stdout 保留 bundle_dir／publishable／candidate」）；`--dev --stage 3` 的 manifest 另帶 `dev_build: true`、release 建置不帶（D11 (b)，見上方規則表補註）；修改及測試全部在 RC 前完成。

**`release.yml` 變更（RC→promote；編排者推定，擁有者可改）**：
- RC：新增真正的 hosted Linux／windows-latest Stage 3 build/link、兩平台 bundle／pack／candidate archive 驗證、SHA256SUMS 與 RC-INSTALL.md 產生、prerelease 上傳及下載重驗；現有只驗資產的 RC job 不算已完成建置入口。此路徑在 retired:false 可執行，不要求正式證據 PASS。
- 資產 validator：Stage 3 與 Stage 2 分支明確，嚴格驗 stage、來源 commit、內嵌 1.0.0 版號、兩平台 manifest 位置、精確資產白名單及逐檔 SHA；A 配對包不能冒充候選 B。新增缺件、錯 stage／component／layout、偽／逃逸 link 拒絕案例，保持舊 Stage 2 相容。
- Promote：依 §0.4 先完成 FAIL 獨立 PR 合併及核准／promote 前的「無未合併 FAIL PR」程序確認，使用受保護 main 已合併的核准 head；checkout 使用完整歷史與全部 tags（`fetch-depth: 0`），既有 metadata guard 增加受控 retirement false→true 轉換（含核准人、decision_ref、index hash、共同候選輪次、兩平台 target），並依 T14 將每個既有 `v1.0.0-rc.*` tag commit 的 index 與待發布 head 作只增比對，違規／缺基準／歷史不連續即在上傳前拒絕；只從 RC 下載原 archive，在 hosted checkout 取得 `docs/rust-refactor/evidence/` 全部公開必要引用（含凍結 legacy scope、resolutions、去識別核定／新 OD 與公開附件；不取私有原檔），受限必要來源無可核驗替代或只剩 hash 時依 BO-P9-19 拒絕，跑 `retirement verify --mode release`（必驗 stage_status(3)＋legacy_status）、release `verify-archive`、資產驗證器，Stage 3 指南產生 RELEASE-INSTALL.md，原 archive 上傳後再次下載重驗。不得呼叫 mkbundle、cargo build 或 pack；不需要自架發布 runner。
- 停發 Python wheel／PyInstaller exe 依 B6 具名新 OD 生效，守住完整 build／smoke／upload 鏈。Stage 3 RC 只上傳核定的 B 資產；舊階段發布分支仍按原政策相容。核准前不能提前寫正式 retired:true；M4R 僅在隔離彩排 repo／index／資產演練。

**Steps:**

- [ ] **Step 1：寫失敗測試**（haiku）

`tests/test_stage3_retirement.py`（`pytestmark = [core_portable, memory_only]`）關鍵測試：下列舊測試片段的 archive fixture 一律按新 layout 定位版本根，fakes 先凍結可重現的 RC archive；路徑／SHA 缺漏不得讓測試在錯誤前置條件失敗。candidate／release 分支分別有正向與拒絕測試。

```python
def test_stage3_candidate_buildable_before_approval():
    plan = retirement.bundle_plan("3", retirement.load_retirement(), dev=False)
    assert plan["candidate"] is True and plan["publishable"] is False
    assert plan["manifest_retirement"] == {"python_daemon": "removed"}
    assert plan["include_python_runtime"] is False and plan["daemon_implementation"] == "rust"


def test_retired_true_requires_stage3_evidence(tmp_path):
    repo = fakes_retirement.retirement_repo(tmp_path, stage3_result="BLOCKED")
    idx = repo / "docs/rust-refactor/evidence/index.json"
    targets = json.loads(idx.read_text(encoding="utf-8"))["stage_targets"]["3"]
    r = dict(retirement.load_retirement(repo / "packaging" / "python_daemon_retirement.json"), retired=True,
             approved_by="owner", approved_at=fakes.ts(30, 1), decision_ref="OD-14", effective_bundle_version="1.0.0",
             stage3_target_artifact_ids={p: targets[p]["artifact_id"] for p in ("linux", "windows")},
             stage3_candidate_round_id=json.loads(idx.read_text(encoding="utf-8"))["current_candidate_round_id"],
             evidence_index_sha256=fakes.sha256_file(idx))
    v = retirement.verify(r, repo_root=repo, mode="release", evidence_root=repo / "docs/rust-refactor/evidence",
                          bundle_manifests={p: repo / "bundles" / p / "release-manifest.json" for p in ("linux", "windows")})
    assert any(x.startswith("retirement: stage 3 not PASS") for x in v)


def test_release_requires_tested_bundle_bytes(tmp_path):
    repo = fakes_retirement.retirement_repo(tmp_path, stage3_result="PASS")
    r = fakes_retirement.approved(repo)
    rebuilt = repo / "bundles" / "linux" / "release-manifest.json"
    doc = json.loads(rebuilt.read_text(encoding="utf-8"))
    doc["created_at"] = "2027-01-01T00:00:00+00:00"            # 模擬「核准後重建」
    rebuilt.write_text(json.dumps(doc), encoding="utf-8")
    v = retirement.verify(r, repo_root=repo, mode="release", evidence_root=repo / "docs/rust-refactor/evidence",
                          bundle_manifests={p: repo / "bundles" / p / "release-manifest.json" for p in ("linux", "windows")})
    assert "retirement: bundle manifest mismatch: linux" in v


def _release(repo, r):
    return retirement.verify(r, repo_root=repo, mode="release", evidence_root=repo / "docs/rust-refactor/evidence",
                             bundle_manifests=fakes_retirement.bundle_args(repo))


def test_release_clean_tested_bundle_passes(tmp_path):                        # 正向對照：未動的受測 bundle 必須通過
    repo = fakes_retirement.retirement_repo(tmp_path, stage3_result="PASS")
    assert _release(repo, fakes_retirement.approved(repo)) == []


@pytest.mark.parametrize("platform", ["linux", "windows"])
@pytest.mark.parametrize("rel, component", [("bin/serialwrapd", "daemon.launcher"), ("bin/serialwrap", "cli")])
def test_release_refuses_swapped_binary_with_approved_manifest(tmp_path, platform, rel, component):   # R2-F7
    repo = fakes_retirement.retirement_repo(tmp_path, stage3_result="PASS")
    r = fakes_retirement.approved(repo)
    bundle = repo / "bundles" / platform
    manifest_before = (bundle / "release-manifest.json").read_bytes()
    (bundle / rel).write_bytes(b"#!/bin/sh\necho swapped\n")                  # 受測後替換，manifest 原封不動
    assert (bundle / "release-manifest.json").read_bytes() == manifest_before
    assert fakes.sha256_file(bundle / "release-manifest.json") == r["stage3_target_artifact_ids"][platform]
    v = _release(repo, r)
    assert f"retirement: bundle manifest mismatch: {platform}" not in v          # manifest 檢查本身仍會通過……
    assert f"retirement: bundle content mismatch: {platform}: release component sha256 mismatch: {platform} {component}" in v
    assert f"retirement: bundle tree mismatch: {platform}" in v                 # ……但內容與檔案樹都必須拒絕


@pytest.mark.parametrize("rel", ["bin/serialwrapd", "bin/serialwrap"])
def test_release_refuses_deleted_binary_with_approved_manifest(tmp_path, rel):  # R2-F7
    repo = fakes_retirement.retirement_repo(tmp_path, stage3_result="PASS")
    r = fakes_retirement.approved(repo)
    bundle = repo / "bundles" / "linux"
    (bundle / rel).unlink()
    v = _release(repo, r)
    assert f"retirement: bundle content mismatch: linux: file missing: {bundle / rel}" in v
    assert "retirement: bundle tree mismatch: linux" in v


@pytest.mark.parametrize("op", ["modify", "delete"])
def test_release_refuses_tampered_asset_with_approved_manifest(tmp_path, op):  # R2-F7：assets 沒有 path，只有檔案樹守得住
    repo = fakes_retirement.retirement_repo(tmp_path, stage3_result="PASS")
    r = fakes_retirement.approved(repo)
    asset = repo / "bundles" / "windows" / "assets" / "skill" / "SKILL.md"
    if op == "modify":
        asset.write_text("tampered\n", encoding="utf-8")
    else:
        asset.unlink()
    v = _release(repo, r)
    assert "retirement: bundle tree mismatch: windows" in v
    assert not any(x.startswith("retirement: bundle manifest mismatch") for x in v)


def test_release_refuses_added_sideload_file(tmp_path):                       # R2-F7：manifest 未宣告的新增檔
    repo = fakes_retirement.retirement_repo(tmp_path, stage3_result="PASS")
    r = fakes_retirement.approved(repo)
    (repo / "bundles" / "windows" / "bin" / "version.dll").write_bytes(b"MZ")
    assert "retirement: bundle tree mismatch: windows" in _release(repo, r)


def test_release_refuses_sideload_after_retarget(tmp_path):                   # R3-F2：加旁載檔後重設 target，舊 PASS 不得帶著新 tree 發佈
    repo = fakes_retirement.retirement_repo(tmp_path, stage3_result="PASS")
    idx = repo / "docs/rust-refactor/evidence/index.json"
    bundle = repo / "bundles" / "windows"
    (bundle / "bin" / "version.dll").write_bytes(b"MZ")
    original_index = idx.read_bytes()
    tgt = evidence_index.load_index(idx)["stage_targets"]["3"]["windows"]
    new_round = evidence_index.begin_candidate_round(idx, rc_tag=tgt["rc_tag"], set_by="t", now=fakes.ts(29, 0))
    before = idx.read_bytes()
    with pytest.raises(HarnessError) as ei:                                     # 輪次合法，單獨驗同 manifest 換 tree 仍拒絕
        evidence_index.set_target(idx, stage="3", platform="windows", release_manifest=bundle / "release-manifest.json",
                                  contract_revision=tgt["contract_revision"], tool_revision=tgt["tool_revision"],
                                  case_list_sha256=tgt["case_list_sha256"], set_by="t", now=fakes.ts(30, 0), bundle_dir=bundle, archive=fakes.rc_archive(bundle),
                                  candidate_round_id=new_round)
    assert ei.value.code == "HARNESS_ARTIFACT_MISMATCH"
    assert idx.read_bytes() == before
    doc = json.loads(original_index)                                           # 另用原輪次副本只竄 tree，保留內容反例的獨立性
    doc["stage_targets"]["3"]["windows"]["bundle_tree_sha256"] = ab_manifest.bundle_tree_sha256(bundle)
    doc["stage_targets"]["3"]["windows"]["runtime_tree_sha256"] = ab_manifest.runtime_tree_sha256(bundle)
    idx.write_text(json.dumps(doc), encoding="utf-8")
    v = _release(repo, fakes_retirement.approved(repo))                         # 依修改後索引重算 evidence_index_sha256
    assert "retirement: bundle tree mismatch: windows" not in v                 # tree 比對本身會被新凍結值騙過……
    assert "retirement: stage 3 not PASS: BLOCKED" in v                         # ……但所有 windows 舊 PASS 已因內容指紋過期


def test_release_refuses_target_without_bundle_tree(tmp_path):
    repo = fakes_retirement.retirement_repo(tmp_path, stage3_result="PASS")
    idx = repo / "docs/rust-refactor/evidence/index.json"
    doc = json.loads(idx.read_text(encoding="utf-8"))
    del doc["stage_targets"]["3"]["linux"]["bundle_tree_sha256"]
    idx.write_text(json.dumps(doc), encoding="utf-8")
    r = fakes_retirement.approved(repo)                                         # 依修改後索引重算 evidence_index_sha256
    assert "retirement: target missing bundle tree: linux" in _release(repo, r)


def test_release_allowed_with_reference_canary_incomplete(tmp_path):          # OD-113：預設參考不足不擋發布
    repo = fakes_retirement.retirement_repo(tmp_path, stage3_result="PASS")
    assert _release(repo, fakes_retirement.approved(repo)) == []             # 對照：撤銷前可退役
    idx = repo / "docs/rust-refactor/evidence/index.json"
    cat = evidence_index.load_exit_catalog()
    for item in ("S3-CANARY-WINDOWS", "S3-INCIDENTS-CLOSED"):                # 新報告：open incident → INSUFFICIENT，帳本版本較新
        evidence_index.add_entry(idx, fakes_evidence.entry(repo, item, "INSUFFICIENT", platform="windows", n=7), catalog=cat)
    r = fakes_retirement.approved(repo)                                         # 依修改後索引重算 evidence_index_sha256
    assert _release(repo, r) == []


def test_verify_archive_accepts_packed_tested_bundle(tmp_path):
    repo = fakes_retirement.retirement_repo(tmp_path, stage3_result="PASS")
    r = fakes_retirement.approved(repo)
    out = tmp_path / "out" / "serialwrap-linux.tar.gz"
    out.parent.mkdir()
    retirement.pack_bundle(repo / "bundles" / "linux", out)  # 固定 metadata，須與 fixture 已綁 RC archive 同位元組
    v, digest = retirement.verify_archive(r, repo_root=repo, platform="linux", archive=out)
    assert v == [] and digest == fakes.sha256_file(out)


@pytest.mark.parametrize("op", ["swap_daemon", "delete_cli", "modify_asset"])
def test_verify_archive_refuses_archive_built_from_tampered_copy(tmp_path, op):   # R2-F7：最終 archive 與受測物不一致
    repo = fakes_retirement.retirement_repo(tmp_path, stage3_result="PASS")
    r = fakes_retirement.approved(repo)
    copy = tmp_path / "copy"
    shutil.copytree(repo / "bundles" / "linux", copy)                            # release-manifest.json 位元組相同
    if op == "swap_daemon":
        (copy / "bin" / "serialwrapd").write_bytes(b"swapped")
    elif op == "delete_cli":
        (copy / "bin" / "serialwrap").unlink()
    else:
        (copy / "assets" / "skill" / "SKILL.md").write_text("x", encoding="utf-8")
    out = tmp_path / "serialwrap-linux.tar.gz"
    retirement.pack_bundle(copy, out)
    v, _ = retirement.verify_archive(r, repo_root=repo, platform="linux", archive=out)
    assert "retirement: archive manifest mismatch: linux" not in v
    assert "retirement: archive tree mismatch: linux" in v
    if op == "swap_daemon":
        assert "retirement: archive content mismatch: linux: release component sha256 mismatch: linux daemon.launcher" in v
    if op == "delete_cli":
        assert any(x.startswith("retirement: archive content mismatch: linux: file missing:") and x.endswith("serialwrap")
                   for x in v)


def test_verify_archive_refuses_unsafe_member(tmp_path):
    repo = fakes_retirement.retirement_repo(tmp_path, stage3_result="PASS")
    r = fakes_retirement.approved(repo)
    out = tmp_path / "evil.tar.gz"
    with tarfile.open(out, "w:gz") as tf:
        tf.add(repo / "bundles" / "linux" / "release-manifest.json", arcname="release-manifest.json")
        tf.add(repo / "bundles" / "linux" / "bin" / "serialwrapd", arcname="../serialwrapd")
    v, _ = retirement.verify_archive(r, repo_root=repo, platform="linux", archive=out)
    assert "retirement: archive unsafe member: ../serialwrapd" in v
    assert not (tmp_path / "serialwrapd").exists()                             # 不得解到暫存目錄之外


# tests/test_stage3_retirement_process.py（core_portable／process_rpc，獨立檔案）
def test_cli_verify_archive_writes_sha256sums_only_when_clean(tmp_path):
    repo = fakes_retirement.retirement_repo(tmp_path, stage3_result="PASS")
    fakes_retirement.write_approved(repo)                                       # 把 approved(repo) 寫回 packaging/python_daemon_retirement.json
    good, bad = tmp_path / "good.tar.gz", tmp_path / "bad.tar.gz"
    shutil.copyfile(fakes_retirement.rc_archives(repo)["linux"], good)
    (repo / "bundles" / "linux" / "bin" / "serialwrapd").write_bytes(b"swapped")
    retirement.pack_bundle(repo / "bundles" / "linux", bad)
    def cli(archive, sums):
        return subprocess.run([sys.executable, "-m", "tools.stage3", "retirement", "verify-archive", "--repo-root", str(repo),
                               "--platform", "linux", "--archive", str(archive), "--sha256sums", str(sums)],
                              cwd=ROOT, capture_output=True, text=True)
    ok = cli(good, tmp_path / "SUMS-good")
    assert ok.returncode == 0
    assert (tmp_path / "SUMS-good").read_text(encoding="utf-8") == f"{fakes.sha256_file(good)}  good.tar.gz\n"
    ng = cli(bad, tmp_path / "SUMS-bad")
    assert ng.returncode == 1 and "retirement: archive tree mismatch: linux" in ng.stdout + ng.stderr
    assert not (tmp_path / "SUMS-bad").exists()


# tests/test_stage3_retirement.py（回到純檔案／記憶體檢查）
def test_release_workflow_separates_rc_and_promote():
    import yaml
    jobs = yaml.safe_load((ROOT / ".github/workflows/release.yml").read_text(encoding="utf-8"))["jobs"]
    # T16 新增的 RC job 名稱；若沿用現有 job，先在紅燈測試中記明對應，不改驗收條件。
    for platform, builder in (("linux", "mkbundle.sh"), ("windows", "mkbundle-windows.ps1")):
        job = jobs[f"build-stage3-rc-{platform}"]
        assert "self-hosted" not in str(job["runs-on"])
        text = "\n".join(step.get("run", "") for step in job["steps"])
        assert builder in text and "--mode candidate" in text
        assert "retirement pack" in text and "release upload" in text
        assert "release download" in text and "validate-assets" in text
        assert "retirement verify --mode release" not in text
    text = "\n".join(step.get("run", "") for step in jobs["promote-rc-assets"]["steps"])
    assert "retirement verify --mode release" in text
    assert "verify-archive" in text and "--mode release" in text
    assert "release download" in text and "validate-assets" in text
    assert "retirement pack" not in text and "cargo build" not in text and "mkbundle" not in text
    # 另以 retired false/true 與 Stage 2/3 fixture 檢查 wheel/exe 全鏈條的條件及 guard 欄位限制。
```

（`fakes_retirement.approved(repo)` 回傳依索引目前共同輪次及兩平台 target 填好核准欄位的 retirement dict；`write_approved(repo)` 另把它寫回 `packaging/python_daemon_retirement.json`；純檔案測試 import `shutil`、`sys`、`tarfile`；真實 CLI 子程序測試及 `subprocess` 呼叫移至 test_stage3_retirement_process.py，以及 `from tools.stage3 import evidence_index`、`import fakes_evidence`（`test_release_allowed_with_reference_canary_incomplete`，OD-113）。R2-F7 新增的測試在 Step 2 須全部 FAIL：`verify` 若只比 manifest，`test_release_refuses_*_with_approved_manifest` 與 `test_release_refuses_added_sideload_file` 會因缺少 content／tree 違規而紅燈。）

| 測試名 | 斷言 |
|---|---|
| `test_repo_default_verify_clean` | 真實 repo `verify(load_retirement(), repo_root=ROOT, mode="repo") == []` |
| `test_bundle_plan_table[...]` | 依上方 `bundle_plan` 規則表逐列參數化 |
| `test_release_mode_requires_evidence_root` | `evidence_root=None` → 含 `"retirement: evidence root required"` |
| `test_release_rejects_unresolved_legacy_obligations` | Stage 3 required 全 SATISFIED、Canary 無資料，分別將一筆早期必要義務設 pending／無 entry、改 tool／case／L1 鎖使證據過期、刪除必要附件、替換無效新 OD／核定 → verify release 與 release verify-archive 都拒絕，原因指向該 key；僅 stage_status(3) PASS 不得放行 |
| `test_release_requires_frozen_complete_legacy_scope` | scope／resolutions 缺檔、少任何 item×平台或非目錄義務、scope hash 與任一 target 不同、核定缺失或來源 hash 不符 → 拒絕；重算 index 核准 hash 亦不能繞過 |
| `test_hosted_promote_revalidates_legacy_obligations` | 在乾淨 checkout 的全檔正向案例通過；依上兩列逐一移除／破壞歷史證據、scope／核定／替代證據，promote workflow 必在上傳前失敗；完整有效 retest／reuse／new_od 的對照組才可 promote 同位元組。測試只靠 repo 證據，不讀工作站私有檔案 |
| `test_release_refuses_unverifiable_protected_sources`（R7-01） | Stage 3／legacy 名目結果全滿足且 metadata 已核准，必要引用卻只剩私有原始 hash／摘要、原始 CRC 斷言無公開可核驗來源 → release verify／release verify-archive／乾淨 hosted promote 均拒絕，不連回工作站補檔、不公開原始資料；BO-P9-19 的正式正向驗收未解不能勾選完成 |
| `test_restricted_fail_blocks_release_after_restart`（R8-01；真實 CLI 子程序部分放 `test_stage3_retirement_process.py`） | required 全 SATISFIED、legacy PASS 且核准 metadata 有效時，參數化兩平台選配 Canary／其他 kind 的已核實受限產品／安全 FAIL，只有平台項亦必登錄 restricted 正式 entry。T16 先以該 entry fixture 驗 gate；T14B 合併後於 M4 收尾串接真實非公開核實→公開原始附件拒收但 index 追加，將公開 index／必要檔帶入不含私有根的乾淨 hosted checkout，重啟 CLI 程序後 stage_status 仍 FAIL，release verify／release verify-archive／hosted promote 均拒絕核准或上傳，重算核准 index hash 亦無效。後續同 artifact PASS、改 policy／角色、只匯平台項均不能清除；entry 缺欄／格式錯或 index 缺失亦不得放行。對照無可信 FAIL 的選配缺證仍可發布；依 A5 重建 rc.N+1 使失敗 artifact_id 更新、新共同輪次及兩平台 target、全必要集合重跑後才可放行，舊 FAIL entry 仍保留。hosted 只驗 entry 結構與公開欄位，不能宣稱重驗私有事件 |
| `test_index_rewrite_rejected_by_ci_and_promote`（R9-01；`test_stage3_retirement_process.py`） | 真實暫存 Git 歷史先在目標分支提交 restricted FAIL，使它出現在 PR merge-base，並保留一個含該 entry 的舊 RC tag；較新 RC tag／多筆證據提交後，參數化刪除整列或改寫它（含重算 entry_id），required／legacy 均完整 PASS、重算並核准 index hash，head 仍為合法 JSON。執行 T14 的實際 PR CI 步驟與 hosted promote guard，兩者均拒絕；hosted 必在上傳前失敗，不能只比最新／目前 RC tag。未刪改而 entry 仍在時，release verify／release verify-archive 另依既有同 artifact FAIL 規則拒絕 |
| `test_index_history_preserved_new_rc_can_promote`（R9-01；同 process_rpc 檔） | 保留上述所有歷史 entries／RC tags，依 A5 重建 rc.N+1 與失敗 artifact_id、新共同輪次及兩平台 target、全必要集合真正重跑（T16 先以來源 fixture，T14B 合併後於 M4 收尾串接），legacy 與公開來源均有效。PR CI／全部 RC tag 的只增比對、release verify／verify-archive 及 hosted promote 均通過，只 promote 受測原 archive；舊 FAIL 留存、未變平台舊 PASS 不能抵本輪重跑 |
| `test_same_pr_fail_rewrite_ci_and_fail_first_promote`（R10-01；同 process_rpc 檔） | 真實 Git 的 RC 與 merge-base 均無 FAIL，PR 先提交 FAIL 再刪除／改寫並重算 entry_id／核准 hash（含最終 index 還原 base）；執行實際 PR CI 步驟必拒絕，不能成為 main 的正式證據。依 §0.4 彩排已核實 FAIL PR 未合併時的核准／promote 前檢查，必停止程序、不呼叫上傳，即使目前 index／RC tags 與雙 gate 看似全 PASS；保留 FAIL 的獨立 PR 先合併後，同 artifact 的 release verify／verify-archive／實際 hosted promote guard 均依 sticky FAIL 拒絕。T16 先以 entry／Git fixture，T14B 合併後 M4 收尾驗 ingest→FAIL 獨立 PR→main→發布的先後紀錄；不把未合併 PR 查詢冒充只增函式能力 |
| `test_fail_first_new_artifact_both_platforms_can_promote`（R10-01；同 process_rpc 檔） | 保留上述 FAIL、以只追加該 entry 的獨立 PR 先合併 main，之後才合併其他證據；依 A5 換 rc.N+1／失敗 artifact_id、新共同輪次與兩平台 target，兩平台全必要集合真正重跑，未變平台不沿用舊 PASS／報告。核准／promote 前確認無未合併 FAIL PR；逐提交／各父節點 PR CI、全部 RC tags 比對、release verify／verify-archive／實際 hosted promote guard 均通過，同位元組發布且舊 FAIL 留存；來源與 BO-P9-19 正向驗收條件不變 |
| `test_promote_index_history_fail_closed`（R9-01；同 process_rpc 檔） | 參數化舊／目前 tag commit 不可讀、tag 非 head 祖先、shallow／缺歷史、base index 壞 JSON、head 缺 index，皆拒絕上傳；只有可讀 base commit 原無 index 才作空集合。驗完整取得全部 tags 與逐 tag 呼叫，任一舊 tag 違規不得略過；不讀任何非公開原件 |
| `test_release_mode_requires_both_platforms` | `bundle_manifests` 只給 linux → 違規 |
| `test_release_rejects_previous_round_evidence`（R3-01） | 新輪次只重跑 Linux，Windows 原 archive／manifest／tree 均未變而仍用舊 PASS；重算核准 index hash 並核准新輪次，release verify／release verify-archive／hosted promote 仍拒絕。兩平台原始 context 均為目前輪次且全必要項有效才通過 |
| `test_release_requires_approved_common_round_and_rc_source`（R3-01） | metadata 輪次缺漏／舊輪次、兩平台 target 混輪、target_history 不符、下載 RC tag 或 archive SHA 錯，任何一項均拒絕，即使 manifest／tree 相同；不以更新核准 hash 繞過 |
| `test_target_ids_must_match_index` | `stage3_target_artifact_ids.windows` 與索引不同 → 違規 |
| `test_not_retired_release_mode_not_approved`（R7-02） | 合法預設 `retired=False` metadata 直接呼叫 `verify(..., mode="repo") == []`；同份 metadata 直接呼叫 `verify(..., mode="release")` 必為非空且含 `"retirement: retirement not approved"`，參數化有／無完整 evidence_root、兩平台 bundle_manifests；真實 CLI `retirement verify --mode release` 同樣 exit 2、`HARNESS_RETIREMENT_NOT_APPROVED` |
| `test_keep_list_missing_detected` | retirement_repo 刪 `realhw/` → 違規含 `"retirement: keep path missing: realhw"` |
| `test_index_sha_mismatch` | `evidence_index_sha256` 錯 → 違規含 `"retirement: evidence index sha256 mismatch"` |
| `test_github_output` | `github_output({"retired": False}) == "retired=false\n"` |
| `test_pack_bundle_posix_members`（R4-02） | 依平台參數化：Linux bundle→`.tar.gz`、Windows bundle→`.zip`；用共享 layout helper 建預期成員，固定核對 `serialwrap-<V>-<platform>-x86_64/versions/<V>/release-manifest.json`。成員為排序的安全 POSIX relpath，完整集合恰為版本樹一般檔＋平台明列外層成員／必要目錄；版本樹逐檔 SHA 及 tree digest 精確等於受測 bundle。Linux 只准契約明列外層相對 symlink；Windows 不含 link，入口複本內容等於對應版本內 component |
| `test_pack_bundle_controlled_entry_links_and_copies`（R4-02） | Linux 受控外層入口 link 正向通過並驗其相對 target；Windows 正確入口複本正向通過，替換其中一個複本即拒收。兩平台未宣告外層成員／錯 metadata、錯 wrapper／versions 根、逃逸／絕對／循環 link、版本樹 link、hardlink／device、重複或不安全成員均拒收；可攜測試直接檢查 archive 成員，不依賴在 Windows 建 symlink |
| `test_release_revalidates_required_cases_lock`（R4-01） | 乾淨 hosted checkout 的完整鎖／seed／可公開且可獨立核驗的逐案證據可通過 release verify／verify-archive／promote；原始逐案報告仍留非公開包，公開替代未成立依 BO-P9-19 阻擋；只改必要案例 family 並縮報告分母、改鎖刪舊 ID、漏新增 ID、缺分母快照／seed／hash 不符時，三入口皆不得放行。不能只更新 target、核准 index hash 或 tool revision 繞過 |
| `test_hosted_windows_l15_rejects_non_native_transport`（R12-01；同 process_rpc 檔） | 乾淨 hosted checkout 中，Windows COM 出口完整 case ID／正確兩側 artifact／共同輪次、其餘 required／legacy 有效、metadata 核准並重算 index hash，唯需 COM 案來源為 docker／pty／local-process、缺 transport 或僅宣稱 Windows → release verify／verify-archive／promote 三入口皆拒絕，上傳不執行；T16 先驗來源 fixture，M4 收尾接 T14B 真實拒收及可信 FAIL 仍阻擋的對照，不從工作站補私有檔 |
| `test_hosted_windows_l15_accepts_native_and_od08_transport`（R12-01；同 process_rpc 檔） | 同組完整資料的需 COM 案分別為 Windows 原生 pair／OD-08 核准實體替代，兩側 transport／backend 開埠／port_id、實際平台、artifact、輪次均依映射且可由公開來源獨立核驗，不需 COM 案按映射 → 三入口通過、只 promote 原 archive；原始資料仍私存。BO-P9-19 未解或只有私有 hash 時此正式公開正向保持阻擋，合成 fixture 只算工具驗證；其他合法 L1.5 項對照不變 |
| `test_hosted_public_seed_at_designated_revision_accepted`（R11-01；同 process_rpc 檔） | 其餘必要公開來源符合 BO-P9-19、雙 gate 有效的完整 fixture 中，乾淨 hosted checkout 取得 T1 指定 revision 的兩個原位元組種子、完整鎖及來源 manifest，實際 git show 的 SHA 與附件相符 → release verify／verify-archive／promote 三入口通過；規格內既有路徑不誤拒收，種子本身不替代執行證據 |
| `test_hosted_public_seed_rejects_undesignated_source`（R11-01；同 process_rpc 檔） | 同一完整 fixture 改用非指定 revision／未明列路徑，即使檔案已追蹤且自報 SHA 相符，三入口皆拒絕；缺指定來源 Git 物件亦拒絕 |
| `test_hosted_public_seed_rejects_sha_mismatch`（R11-01；同 process_rpc 檔） | 同一完整 fixture 的種子附件或 manifest SHA 不符，含改附件並重算自報 hash，三入口皆拒絕；不能只驗公開附件彼此一致 |
| `test_hosted_public_seed_rejects_disguised_runtime_data`（R11-01；同 process_rpc 檔） | 同一完整 fixture 以合成 WAL／裝置輸出偽裝種子、重算自報 hash，三入口皆拒絕；不把種子例外套用到執行資料，不上傳原件、不刪必要附件或縮分母 |
| `test_verify_archive_format_must_match_platform` | linux 平台給 `.zip` → 含 `"retirement: archive format mismatch: linux"` |
| `test_verify_archive_not_retired`（R7-02） | 同份合法 `retired=False` metadata 與合法兩平台 RC archive，逐平台直接呼叫 `verify_archive(..., mode="release")` 的 violations 非空且含未核准違規；真實 CLI 預設及明傳 release 均 exit 2、`HARNESS_RETIREMENT_NOT_APPROVED`，不寫 `--sha256sums`。對照同份 archive 的 candidate 函式驗證 violations 為空、SHA 相符，candidate CLI 成功並只寫該 archive SHA，不能藉此正式 promote |
| `test_schema_stage3_requires_marker` | 以 `contracts/release_manifest.schema.json` 驗證 `make_bundle(stage="3", retirement_marker=False)` → `ValidationError`；`retirement_marker=True` → 通過；`stage="2.4", retirement_marker=True` → `ValidationError` |
| `test_schema_marker_forbids_python_delegate` | 帶標記的 manifest 加 `python_cli_delegate` → `ValidationError` |
| `test_manifest_has_no_approval_fields` | schema 的 `retirement` 只允許 `python_daemon` 一鍵（`additionalProperties:false`） |
| `test_pytest_suite_does_not_depend_on_wheel` | `tests/test_stage3_*.py` 與 `realhw`／`regression` 的 import 不含 `importlib.metadata.version("serialwrap")` 以外的 wheel 依賴（AST 掃描無 `pkg_resources`、無 `importlib.metadata.distribution("serialwrap")`） |

`tests/test_stage3_retirement_posix.py`（`pytestmark = [posix_only, process_rpc]`）：驗兩平台 Stage 3 plan-only／既有旗標相容、retired:false 可建候選及 retired:true 不可正式發舊階段；版本樹內 symlink 一律拒絕。archive fixture 以 `scripts/rust/release_layout.py` 共享 helper 定位外層／版本根：受控外層入口相對 symlink 正向通過；未宣告／逃逸／絕對／循環 symlink、版本樹 symlink、hardlink／device／重複成員均拒收，不能用「所有 link 一律拒絕」破壞既有安裝佈局。Windows zip 的入口複本與 POSIX 成員名另由 a250113 以原生 `py -3.12 -m pytest -q tests/test_stage3_retirement.py` 確認；主檔的可攜 archive 測試不得平台條件 SKIP。

Rust 測試：

```rust
// crates/sw-proto/tests/release_manifest_retirement.rs
use sw_proto::release_manifest::{validate_retirement, ManifestError, ReleaseManifest};

fn load(name: &str) -> Result<ReleaseManifest, ManifestError> {
    let text = std::fs::read_to_string(format!("{}/tests/fixtures/{name}", env!("CARGO_MANIFEST_DIR"))).unwrap();
    ReleaseManifest::parse(&text)
}

#[test]
fn retired_manifest_requires_rust_daemon() {
    assert!(matches!(load("stage3_retired_python_daemon.json"), Err(ManifestError::RetirementInconsistent(_))));
}

#[test]
fn stage3_without_marker_is_invalid() {
    assert!(matches!(load("stage3_not_retired.json"), Err(ManifestError::RetirementInconsistent(_))));
}

#[test]
fn retired_rust_only_manifest_is_valid_without_delegate() {
    let m = load("stage3_retired_rust.json").unwrap();
    assert!(validate_retirement(&m).is_ok());
    assert!(m.python_daemon_retired());
    assert!(m.python_cli_delegate_entry.is_none());
}

#[test]
fn unretired_manifest_still_requires_delegate_entry() {
    assert!(matches!(load("stage1b_missing_delegate.json"), Err(ManifestError::Schema(_))));   // P3 既有行為不變
}
```

```rust
// crates/sw-cli/src/commands/daemon_cmd.rs 內 #[cfg(test)] mod retired_tests（以 P4 的 TestEnv／sw-pal fakes 建 ctx）
#[test]
fn retired_manifest_never_falls_back_to_python_runtime() {
    let env = TestEnv::with_manifest(fixtures::stage3_retired_but_runtime_injected()).without_launcher().without_sibling();
    assert!(matches!(locate_daemon_argv(&env.ctx()), Err(DaemonLocateError::BinaryNotFound)));
}

#[test]
fn unretired_keeps_df05_order() {
    let env = TestEnv::with_manifest(fixtures::stage1b_python_daemon()).without_launcher().without_sibling();
    let argv = locate_daemon_argv(&env.ctx()).unwrap();
    assert_eq!(&argv[1..], ["-I", "-B", "-m", "sw_core.daemon"]);
}
```

```rust
// crates/sw-daemon/tests/launcher_retired.rs
#[test]
fn tampered_retired_manifest_refuses_python_child() {
    let m = fixtures::stage3_retired_but_python_impl();   // 繞過 validate_retirement 直接建構
    assert!(matches!(resolve_launch(&m), Err(LaunchError::PythonDaemonRetired)));
}

#[test]
fn retired_rust_manifest_runs_native() {
    assert!(matches!(resolve_launch(&fixtures::stage3_retired_rust()), Ok(LaunchPlan::RustNative)));
}
```

fixtures 檔：`crates/sw-proto/tests/fixtures/stage3_retired_python_daemon.json`、`stage3_not_retired.json`、`stage3_retired_rust.json`、`stage1b_missing_delegate.json`（依 arch §10.1 形狀；Rust daemon 只有 `launcher`）。

- [ ] **Step 2：Run** `python3 -m pytest -q tests/test_stage3_retirement.py tests/test_stage3_retirement_posix.py tests/test_stage3_retirement_process.py` 與 `cargo test -p sw-proto --test release_manifest_retirement -p sw-cli -p sw-daemon` → Expected: FAIL（`ImportError: tools.stage3.retirement`；Rust `unresolved import validate_retirement`、`RetirementInconsistent` 不存在）。
- [ ] **Step 3：實作**（luna）依規則；pack／verify-archive／release_assets 與 fixture 共用 release_layout 定位及白名單，保留獨立已知路徑與內容斷言；`verify`（release）與 `verify_archive` 的 release 模式必須重驗 Task 14 stage_status／legacy_status，並呼叫 Task 3 的 `verify_bundle`／`bundle_tree_sha256`（不得另寫一份只比 manifest 的捷徑，R2-F7），archive 解開一律用 `tarfile`／`zipfile` 逐成員檢查後寫入暫存目錄（不得 `extractall` 未檢查成員）；Rust 部分只改 `sw-proto`／`sw-cli`／`sw-daemon` 的業務邏輯，不得新增平台 cfg；修改後跑 `python3 scripts/rust/check_cfg_boundary.py`；同步更新 arch §10.1；登錄三個測試檔，純檔案與真實子程序分開；`tests/test_resource_markers.py` 必須 PASS。
- [ ] **Step 4：Run** 由編排者／a250113 執行本 Task pytest、cargo workspace、cfg boundary、Windows 原生、契約／policy 與離線發布分支測試。T16 PR 可依這些結果合併；完整 hosted／實機正向串接在 T14B、T17 合併後由 M4 收尾／M4R 驗收，不作尚未交付依賴的本 PR 先決。Windows COM 交 a250113，正式 build/link 用 hosted Windows。
- [ ] **Step 5：commit** `feat(packaging): 新增 Python daemon 退役切換並保留 Python 測試工具`（files 含 `tools/stage3/retirement.py`、`tests/fakes_retirement.py`、`scripts/rust/mkbundle.sh`、`scripts/rust/release_layout.py`、`contracts/release_manifest.schema.json`、三個 crate 的變更與測試、`.github/workflows/release.yml`、`docs/rust-refactor/plans/rust-architecture.md`、三個測試檔、fragment）。

---

## Task 17：`python3 -m tools.stage3` 入口與擁有者程序文件

**測試責任：** gb10 的 Claude session（先提交紅燈測試）
**實作責任：** gb10 的 Claude session；terra 獨立審查一至兩輪，重型／原生執行交編排者或 a250113
**Changelog fragment:** `changelog.d/rust-p9-17-stage3-cli-procedures.md`
**BLOCKED-OWNER:** §0.2 的有效必要項，含 BO-P9-13 的 main 保護／FAIL 先合併確認及 BO-P9-19 的 A8 公開證據處置；撤銷項只列歷史對照，選配項另章標示，不要求全數出現在必要流程。

**OD-113 移植驗收（M4／整合契約 6 與移交）**：T16 的 CLI 骨架在此擴充；補 T15 移來的 OD-09 parser／唯讀委派與拒絕寫入子命令測試；必要子命令不 eager import Canary 模組，選配子命令的 parser／help 可保留，模組未交付時清楚拒絕、不能回假 PASS，T12 再補真實呼叫驗收。runbook 分開必要流程、Canary 參考附錄及撤銷項；依 §0.4 寫明 a250113 的逐案移交、私有原始包／公開衍生資料回收、公開拒收與 BO-P9-19 核准前檢查、無長跑實機彩排、RC／promote 正向及拒絕路徑。`test_runbook_marks_every_blocked_owner_item` 不再用 range(1,19)，改從有效必要項推導；`test_runbook_order` 移除 BO-P9-04／05、06～09、17 的必要順序，加入 RC→兩平台 target→S3 OD-09 分平台 ingest→docker 前置→完整集合→D0～D8→全證據 ingest（已核實 FAIL 先依 §0.4 以獨立 PR 合併 main）→BO-P9-19 公開來源核對→Stage 3／遺留雙 gate→確認無未合併 FAIL PR→核准→再確認無未合併 FAIL PR→promote。

**Files:**
- Modify: `tools/stage3/__main__.py`（擴充 T16 骨架）
- Create: `docs/rust-refactor/procedures/stage3-runbook.md`、`docs/rust-refactor/procedures/sequential-ab.md`、`docs/rust-refactor/procedures/canary.md`、`docs/rust-refactor/procedures/rollback-drill.md`、`docs/rust-refactor/procedures/python-daemon-retirement.md`、`docs/rust-refactor/procedures/evidence-index.md`
- Marker（P0 T14 檔內 `pytestmark`，非 YAML 登錄）：（`test_stage3_cli.py`、`test_stage3_procedures.py`：皆 `{class: core_portable, resources: [memory_only]}`）
- Test: `tests/test_stage3_cli.py`、`tests/test_stage3_procedures.py`

**Interfaces — Produces：** `main(argv: Sequence[str] | None = None) -> int`；`build_parser() -> argparse.ArgumentParser`。子命令（全部輸出 compact JSON 到 stdout；exit：0＝PASS／成功，1＝FAIL／INCOMPLETE／BLOCKED，2＝參數錯誤或 `HarnessError`（stdout `{"ok":false,"reason_code":…,"detail":…}`），3＝`INFRA_ERROR`／`BASELINE_INVALID`／`ABORTED`）：

| 子命令 | 參數 | 呼叫 |
|---|---|---|
| `ab verify-manifest` | `--manifest PATH --repo-root PATH` | `load_manifest`＋`verify_frozen` |
| `ab run` | `--manifest PATH --out DIR --repo-root PATH` | `run_ab` |
| `canary policy freeze` | `--policy PATH --decision-id ID --frozen-by TEXT --evidence-owner linux=NAME --evidence-owner windows=NAME --addenda PATH` | `canary_policy.freeze_policy` |
| `canary collect` | `--cli PATH --ledger-dir DIR --policy PATH --platform {linux,windows} [--once]` | `collect_once`／`collect_loop`（draft policy → exit 2） |
| `canary note` | `--ledger-dir DIR --kind {planned_restart,planned_downtime} --from ISO --to ISO --reason TEXT --author TEXT --platform P` | `write_note` |
| `canary incident open` | `--ledger-dir DIR --kind K --platform P --artifact-id ID --summary TEXT [--evidence REF ...]` | `open_manual` |
| `canary incident close` | `--ledger-dir DIR --policy PATH --id ID --resolution R --note TEXT --closed-by TEXT [--issue-ref REF]` | `close` |
| `canary incident list` | `--ledger LEDGER [...] --policy PATH [--platform P]` | `current_incidents` |
| `canary report` | `--policy PATH --addenda PATH --ledger LEDGER [...] --platform P --artifact-id ID --bundle-tree-sha256 HEX --runtime-tree-sha256 HEX [--candidate-context PATH] [--source-root DIR --source-provenance PATH] [--carryover PATH] [--md] [--out PATH]` | `gate`／`report_md`（正式 S3 必傳 --candidate-context、--source-root、--source-provenance 並在非公開根核對／封存完整原始來源，公開另產 manifest／去識別摘要／hash，受限來源正式 PASS 採計須先解 BO-P9-19；來源核實與配額 policy 分開，可信 FAIL 優先且附 policy 診斷，兩個 tree 旗標必填，取自 `stage_targets["3"][P]`，缺 → argparse exit 2，R4-F1；`--out` 在非公開根寫完整來源 JSON；正式公開 ingest 依 §0.4 另驗，完整報告必含 ledger_through／ledger_records（R3-F1）、bundle_tree_sha256／runtime_tree_sha256（R4-F1）及 source_provenance／tally.verified_failures／來源診斷（R6-01）） |
| `canary pack-collector` | `--out PATH` | `pack_collector.pack` |
| `rollback-drill run` | `--cli PATH --platform P --boards COM0,COM1 --expect-current V --expect-previous V --out DIR [--candidate-context PATH] [--forward-argv JSON] [--corrupt-from BUNDLE] [--start-fail-from BUNDLE] --i-understand-this-restarts-the-daemon` | `run_drill`（candidate-context 或 SW_STAGE3_RUN_CONTEXT 提供執行前 context，正式 S3 必填；缺最後旗標 → exit 2；未給 `--corrupt-from`／`--start-fail-from` → verdict `INCOMPLETE`、exit 1） |
| `rollback-drill make-corrupted` | `--src BUNDLE --dst DIR` | `make_corrupted_bundle` |
| `rollback-drill make-start-fail` | `--src BUNDLE --dst DIR` | `make_start_fail_bundle` |
| `evidence begin-round` | `--index PATH --rc-tag v1.0.0-rc.N --set-by TEXT` | begin_candidate_round；stdout 回工具新產生的 candidate_round_id，不接受指定／重用 ID |
| `evidence run-context` | `--index PATH --platform P --run-id ID --out PATH` | run_context；兩平台同輪已凍結才可寫，產生端須在執行前讀取並封存；不得在 ingest 時補產生 |
| `evidence target` | `--index PATH --stage S --platform P --release-manifest PATH --contract-revision REV --tool-revision REV --case-list-sha256 HEX --set-by TEXT [--bundle-dir DIR] [--archive PATH] [--candidate-round-id ID]` | `set_target`；Stage 3 的目前共同輪次 ID／bundle-dir／archive 及 index 內有效 scope 必備；每輪每平台只設定一次，凍結 archive／catalog／bundle／runtime／legacy scope SHA；同 manifest 換 tree 拒絕，既有目錄與 schema 定義同步 |
| `evidence env-id` | `--env JSON_PATH` | `environment_id` |
| `evidence ingest` | `--index PATH --kind K --item ID --platform P --report PATH --evidence-root DIR --environment JSON_PATH [--release-manifest PATH] [--reuse-of ENTRY_ID]` | `evidence_ingest.ingest`（PASS 的唯一入口） |
| `evidence add` | `--index PATH --entry JSON_PATH` | `add_entry`（PASS／XFAIL 只接受 `manual-procedure` 項目；其餘一律走 `ingest`） |
| `evidence status` | `--index PATH --stage S --evidence-root DIR` | `stage_status`（`--evidence-root` 必填；此命令僅報該 stage，不單獨充當 release gate） |
| `evidence report` | `--index PATH --evidence-root DIR` | `render_report`（含 legacy_status 逐義務結果／原因，核准前可讀取雙 gate） |
| `od09 check` | `--acceptance PATH --run-started-at ISO` | Task 15 `od09_consume.check_main`（唯讀委派 P2 `realhw.acceptance.od09_freeze.check_frozen_before`）。`od09` 群組**只有** `check`：`stats`／`propose`／`freeze`／`register-candidate` 屬 P2 Task 16 的 `python3 -m realhw.acceptance.od09_freeze`，本 CLI 不提供（R4-F2；T15 `test_p9_has_no_od09_writer` 驗無第二寫入端，T17 `test_od09_cli_is_read_only` 驗 parser） |
| `retirement verify` | `[--mode {repo,release}] [--evidence-root DIR] [--bundle-manifest PLATFORM=PATH ...]` | `verify`（`release` 模式且 `retired:false` → exit 2、`HARNESS_RETIREMENT_NOT_APPROVED`；核准後必驗 stage_status(3)＋legacy_status，另含 `verify_bundle`＋`bundle_tree_sha256` 實際位元組核對，R2-F7） |
| `retirement pack` | `--bundle-dir DIR --out PATH` | `pack_bundle` |
| `retirement verify-archive` | `[--repo-root DIR] --platform P --archive PATH --sha256sums OUT [--mode candidate|release]` | 預設 release：retired:false→exit 2；candidate 可驗 RC 形狀／安全／SHA，但不核准退役；任一模式違規不寫 OUT |
| `retirement bundle-plan` | `--stage S [--dev]` | `bundle_plan` |
| `retirement github-output` | — | `github_output` |

**程序文件內容要求**（每份皆繁中；每個需擁有者硬體或時間的步驟以行首 `【BLOCKED-OWNER BO-P9-xx】` 標示；命令以 ```` ```bash ```` 區塊呈現且必須能被 `build_parser()` 解析）：

| 文件 | 必含段落 |
|---|---|
| `stage3-runbook.md` | 必要順序：M0／S3-E／a250113 交接確認→OD-109 報告與歷史唯讀核對、保全原報告（S0 項僅依自己的既有 target 處理）→RC 前全部產品／工具／版號／安裝文件定案→hosted 建／pack／上傳退役形狀 RC 及下載驗證→同 CLI A 配對包→begin-round 建共同候選輪次→以同一 ID 凍結兩平台 target（bundle／runtime／archive／目錄／legacy scope SHA、contract／tool／case 鎖、逐出口分母鎖快照及 SHA）→產生並在各 runner 執行前封存 run-context→將既有 OD-109 報告以 od09-freeze kind 分 linux／windows ingest S3-OD09-ALL-FROZEN→docker L1.5 前置→兩平台 L1／完整 L1.5 A/B→L2 A/B 含破壞集→P0＋P1＋remote 及所有必要 native→兩平台 D0～D8→依 §0.4 先保全非公開原始包、以原生 kind ingest 全部公開必要證據，拒收原始資料／機敏內容，乾淨 hosted checkout 可獨立重驗→BO-P9-19 確認必要斷言的公開替代驗證已成立，無可核驗來源則阻擋→stage_status(3) 與 legacy_status 都 PASS（以正式清冊驗 B5 全義務）→核准前確認 main 保護與該 artifact 無未合併 FAIL PR、所有已核實 FAIL 已先獨立合併→BO-P9-13 退役裁決→對原 RC archive release verify／verify-archive／資產重驗→hosted 完整歷史對全部既有 RC tags 驗 index 只增→promote 前再次確認無未合併 FAIL PR→promote 同位元組→下載重驗。任何已核實 FAIL（含 restricted）立即產生／保全 entry，以只追加該 entry 的獨立 PR 先合併 main，同 artifact 其他證據 PR、核准／promote 均在其後；依 A5 重建 rc.N+1、開新共同輪次並重設兩平台 target、全套重跑；未變平台舊 entry／舊原始報告亦不得沿用。不得重新 freeze 歷史 OD-09；既有 Stage 1B 最早候選 S1B-L3-MIXED-48H-WINDOWS 只供歷史時序核對。Canary 選配流程另附錄，1.0.0 不跑長跑。T4 交接（2026-11-30 編排者裁決）：A→B 釋放檢查遇到殘留 TIOCEXCL（持有者被 SIGKILL 而 pty master 仍開著；新 open 是 EBUSY、`/proc/locks` 是空的）時判 held，runbook 須寫明先關閉殘留的 pty master，或對該 session 重新 attach 後再重跑釋放檢查；以 root 或具 CAP_SYS_ADMIN 權限執行的 L1.5／L2 在這類權限模式的判定驗證完成前，`device_exclusive` 不會判 released |
| `sequential-ab.md` | manifest 欄位說明與 L1.5／L2／L3 範本；三個 suite adapter 的實際呼叫；A→B 釋放驗證失敗的處置（不得手動略過、不得改 `release.timeout_s` 後重跑同一 run_id）；`HARNESS_ARTIFACT_MISMATCH` 的意義；L3 必須 on-demand、明確 endpoint、無外部監管的故障保留；破壞性案例的 `authorization`；Windows com0com 實例的 `test_device_allowlist`；複驗須事前在 manifest 宣告；T6 彩排完整原始報告／附件限非公開位置保全原 hash，公開只收 §0.4 允許資料與來源 ID／雙 hash／責任 ID，明列 T6 程序檢查及 BO-P9-19 的隔離 ingest 前提 |
| `canary.md` | OD-113 選配／參考附錄，預設不擋發布；重大架構變動或穩定性疑慮時由擁有者明定角色與適用候選，再按 T1／T14 凍結；部署範圍：**Windows 只部署在單人使用的測試工作站**（OD-12：整機本機使用者皆可信，多人共用機在完成多使用者授權前不得部署；文件不得宣稱「同使用者隔離」）；Linux：systemd user service 範本（`ExecStart=/usr/bin/python3 -m tools.stage3 canary collect …`）；Windows：`py -3 sw-canary.pyz collect …` 以工作排程器「登入時」觸發的建立步驟；凍結前列出 Canary 期間所有時區／DST 變更（`utc_offset_changes`）；計畫性重啟前必寫 `canary note`；事故分診表（kind → 必查證據 → 允許的 resolution，含 `harvest_integrity` 與自動 `safety_violation`）；工作站必須以 Stage 3 target 的 release archive 原樣安裝、安裝目錄不得放任何額外檔案（旁載 DLL、替換資產），部署後第一次 `collect --once` 即比對 snapshot 的 `bundle_tree_sha256`／`runtime_tree_sha256` 與 `evidence status` 顯示的 target 值，不同即重新安裝——內容指紋不同的紀錄不計入配額、只列為 `tree_mismatch`（R4-F1）；每週 canary report（以 target 的兩個 tree 值與執行前 context、source-root／source-provenance 呼叫並以非公開包／公開衍生資料分別回收，必要來源的公開替代未定依 BO-P9-19 阻擋 SATISFIED／PASS 採計）；policy 未凍結／變更不遮掉原始可信產品／安全 FAIL，僅匯平台項亦使 Stage 3 FAIL，後續 PASS 不可洗除；無可信來源只不足／拒收，事故核實不以配額 policy 作安全豁免（R6-01） |
| `rollback-drill.md` | 前置（bench 獨占、兩塊板 READY、無 flash／file transfer）、以 `mkbundle.sh --dev --version-override` 建 start-fail 來源 bundle、D0～D8 說明（跨重啟不以 `bridge_generation` 判定；D1 對 current 部署目錄量測內容指紋並寫入報告，演練安裝須與 Stage 3 target 內容相同，否則 ingest 拒收，R4-F1）、`--i-understand-this-restarts-the-daemon`、`INCOMPLETE` 與 `limitations` 的意義、失敗時的人工復原步驟；完整原始 drill-report／CLI 輸出／附件在非公開位置保全原 hash，公開回收依 §0.4／BO-P9-19，不直接複製原件 |
| `od09-deferred-freeze.md` | **不由本 Task 建立**：P2 Task 16 交付（Stage 0 出口程序，命令為 `python3 -m realhw.acceptance.od09_freeze …`，由 P2 `test_od09_procedure_doc` 驗證）；本 Task 只以 `test_od09_freeze_timed_at_stage0_exit` 核對其時序字樣與寫入端歸屬 |
| `python-daemon-retirement.md` | 說明 B6 新 OD、保留 Python 測試／基線、OD-12 單人工作站信任模型；RC retired:false 即可 build／pack／candidate archive 驗證並上傳，內嵌 1.0.0 與最終形狀不變；正式 metadata retired:true、stage_status(3) 與 legacy_status 都 PASS 後，下載原 RC、驗 archive SHA／manifest／component／版本樹／完整引用檔，原 bytes promote；依 §0.4 先合併獨立 FAIL PR、核准／promote 前確認無未合併 FAIL PR 及 main 信任前提；hosted 以完整歷史及全部既有 RC tags 呼叫 T14 index 只增檢查，刪改／缺基準／歷史不連續即拒絕；禁止重打包、不得要求自架發布 runner，記明發布機制為編排者推定且擁有者可改 |
| `evidence-index.md` | §0.4 公開證據契約（含指定 revision 已公開靜態種子的窄範圍例外、來源 manifest 與 git show／SHA 核對，執行產物不適用）、非公開原始包與雙 hash 對應、BO-P9-19 未解不得宣稱 hosted 原始 CRC／byte 重驗；restricted 正式 FAIL 的最小公開欄位、正式登錄須合併 main、已核實 FAIL 的獨立 PR 先合併與核准／promote 前確認無未合併 FAIL PR，§0.4 的受保護 main 信任邊界；index 全部 entry 的跨提交只增（PR CI 對 `merge-base..head` 逐提交／各父節點，範圍內曾碰 index 即執行且 force-push 重跑；promote 完整歷史對全部既有 RC tags，缺基準／歷史不連續即拒絕）與既有 stage_status 持久阻擋、A5 換新 artifact 並保留歷史；T1 逐出口／平台分母鎖、seed 快照、只增守門與 required_cases_sha256 的 target／context／ingest／hosted 同源驗證；L1 初收及每次新增 selector 測試均由 Linux／Windows 原生收集並隨該 Task 同一紅燈 commit 登記，最後重收不能取代；出口項目錄與 `evidence_kind`、每個 kind 的 `evidence ingest` 命令、entry 欄位（含 candidate_round_id／archive_sha256／required_cases_sha256、原始 context 的防重放規則與 OD-09／合法歷史例外、`environment_id` 的 env JSON 欄位、`workload_sha256`、`runtime_digest`、`bundle_tree_sha256`／`runtime_tree_sha256`）、受測內容指紋規則（同 manifest 換內容不得重設 target；bundle 改變必須重建、舊證據過期；1.0.0 最後 RC 的必要集合全部重跑，無 S3 長跑沿用；一般歷史 `reuse_of` 仍按完整身分／scope／tree／檔案遞迴驗證，R3-F2；ab-report／canary-report／drill-report 的指紋由產生端對實際部署內容量測，缺值即拒收、不以 target 回填，R4-F1；junit／func-test／TestPilot／realhw／`release-gate.json`／手動程序同樣由產生端以 `realhw.deployed_content` 在執行前後量測實際使用的安裝，跑黑箱 L1 時必須**同時**設 `SERIALWRAP_CLI_EXE` 與 `SERIALWRAP_DAEMON_EXE` 指向受測安裝的 CLI 與 `bin/serialwrapd`（只設前者時 harness 會改用 repo 的 Python daemon，報告記 `daemon_env_missing` 而被拒收，R5 審查後續）、手動程序前後各跑一次 `python3 -m realhw.deployed_content --cli … --out …`，target 記有 tree 時缺值、前後不一或不符即拒收，不再以報告開始時刻放行，R5-F4）、L1（`junit`）證據的完整性規則（依 `required_l1_set` 以 P2 `l1_required.lock.json` 同組／同平台的 frozen selector 執行並帶 `SW_RESOURCE_REPORT`，ingest 必傳該 selector 給 P2 judge；缺失／格式不合法且無可信失敗時拒收，有可信失敗則保全 FAIL 與診斷，不得默認 None；即使 nodeid 全 PASS，argv 不符仍保留 P2 INVALID，只有可獨立核實 artifact／failed nodeid／原始 phase 來源時登錄正式 FAIL 與全部診斷；無可信失敗時拒收，不能 PASS；僅輸出路徑差異沿用 P2 正規化。缺案、重複、必要案例任何 SKIP／deselected／未執行、runner exit code 非 0 或未完成且無已成立 FAIL 時為 INSUFFICIENT；集合只增不減，增加後舊 entry 過期須重跑，R5-F3、R2-01）、結果語意（SKIP／INFRA_ERROR／INSUFFICIENT 不等於 PASS）、已成立產品／安全 FAIL 不因其他案缺失／SKIP／INFRA 而降級且不可被後續 PASS 抵銷、S3-E／B5 scope 與 resolutions 格式及兩個 gate 的差別、canary-report 項目先保全原始來源可核實的產品／安全 FAIL（含 policy 未凍結／變更與較舊報告；只匯平台項即生效，不靠另匯事故項）；無可信 FAIL 時才以帳本版本最新報告判定，未核實觀察或不足撤銷舊 PASS、較舊非 FAIL 報告不得重匯（R3-F1／R6-01）、`reuse_of` 條件、以 `satisfying_entries` 把 BC／SC／DF 與錯誤碼由 `IMPLEMENTED` 改為 `VERIFIED` 的擁有者步驟（§0.3） |

**Steps:**

- [ ] **Step 1：寫失敗測試**（agy）

`tests/test_stage3_cli.py`：

| 測試名 | 斷言 |
|---|---|
| `test_help_lists_groups` | `build_parser().format_help()` 含 `ab`、`canary`、`rollback-drill`、`evidence`、`od09`、`retirement` |
| `test_harness_error_exit_2` | `main(["retirement","verify","--mode","release"])`（repo 預設 `retired:false`）回 2，stdout JSON `reason_code == "HARNESS_RETIREMENT_NOT_APPROVED"` |
| `test_stage3_bundle_plan_candidate_exit_0` | `main(["retirement","bundle-plan","--stage","3"])` 回 0，stdout JSON `candidate is True` |
| `test_evidence_status_requires_root` | 缺 `--evidence-root` → 2 |
| `test_canary_policy_freeze_cli`（M3 T12 真實串接） | 啟用選配工具後，draft policy＋freeze → 0、status frozen、addenda 附加；M4 T17 先驗未交付模組的清楚拒絕與其餘必要命令可用 |
| `test_drill_requires_ack_flag` | 缺 `--i-understand-this-restarts-the-daemon` → 2 |
| `test_canary_report_exit_codes`（M3 T12 真實串接） | PASS→0、INCOMPLETE／FAIL→1；無可信失敗時未凍結／改 policy→1 且保留原結果，有可信失敗則 result 必為 FAIL 且同留 policy 診斷；正式來源旗標／封存必回收；M4 T17 不依賴真實 Canary 模組 |
| `test_ab_run_infra_exit_3` | 替身使 A 釋放不明 → 3 |
| `test_output_compact_json` | stdout 不含 `": "` 與 `", "`，且 `ensure_ascii=False`（中文 detail 原樣） |
| `test_od09_check_exit` | 以 main(["od09","check",…]) 驗未凍結 → 1、已凍結且早於 run → 0，且只委派 T15 check_main |
| `test_evidence_candidate_round_cli`（R3-01） | begin-round 產生新 ID；Stage 3 target 缺 ID／同輪重設或舊 ID 拒收；兩平台同輪完成後 run-context 輸出完整固定資料；未就緒不能產生 context。程序檢查必驗 context 在 runner 執行前產生且 SW_STAGE3_RUN_CONTEXT 傳到原始 runner，換輪後不能重匯舊 PASS |
| `test_od09_cli_is_read_only` | build_parser 可解析 od09 check；stats／propose／freeze／register-candidate 皆 invalid choice，無寫入呼叫；本測試由 T15 移至本 Task 才交付 |
| `test_retirement_github_output` | stdout 恰 `retired=false\n` |

`tests/test_stage3_procedures.py`：

```python
from __future__ import annotations

import re
import shlex
from pathlib import Path

import pytest

from tools.stage3.__main__ import build_parser

ROOT = Path(__file__).resolve().parents[1]
PROC = ROOT / "docs" / "rust-refactor" / "procedures"
DOCS = ["stage3-runbook.md", "sequential-ab.md", "canary.md", "rollback-drill.md",
        "python-daemon-retirement.md", "evidence-index.md"]   # od09-deferred-freeze.md 屬 P2 Task 16（命令為 realhw.acceptance.od09_freeze），不在本表


@pytest.mark.parametrize("doc", DOCS)
def test_commands_parse(doc):
    text = (PROC / doc).read_text(encoding="utf-8")
    cmds = [ln.strip() for block in re.findall(r"```bash\n(.*?)```", text, re.S) for ln in block.splitlines()
            if ln.strip().startswith("python3 -m tools.stage3 ")]
    assert cmds, doc
    for c in cmds:
        argv = shlex.split(c)[3:]
        build_parser().parse_args(argv)


def test_runbook_marks_every_blocked_owner_item():
    text = (PROC / "stage3-runbook.md").read_text(encoding="utf-8")
    # active_required_owner_ids 由本計畫有效必要項的測試 fixture 提供，含 BO-P9-19；撤銷／選配另章驗證。
    for item_id in active_required_owner_ids():
        assert f"【BLOCKED-OWNER {item_id}】" in text


def test_runbook_order():
    text = (PROC / "stage3-runbook.md").read_text(encoding="utf-8")
    order = ["BO-P9-12", "BO-P9-01", "BO-P9-02", "BO-P9-18", "BO-P9-10", "BO-P9-19", "BO-P9-13"]
    # BO-P9-12 此處是早期唯讀核對／保全；S3 正式 ingest 另驗在兩平台 target 之後。
    # 另驗 RC／兩平台 target／OD-09 ingest／docker／全證據 ingest／雙 gate／promote 的實際順序。
    pos = [text.index(f"【BLOCKED-OWNER {k}】") for k in order]
    assert pos == sorted(pos)


def test_od09_freeze_timed_at_stage0_exit():
    for doc in ("stage3-runbook.md", "od09-deferred-freeze.md"):
        assert "S1B-L3-MIXED-48H-WINDOWS" in (PROC / doc).read_text(encoding="utf-8")
    od09 = (PROC / "od09-deferred-freeze.md").read_text(encoding="utf-8")       # P2 Task 16 交付（R4-F2）
    assert "python3 -m realhw.acceptance.od09_freeze freeze" in od09
    assert "python3 -m tools.stage3 od09" not in od09                          # Stage 0 程序不得依賴本 Phase 工具
    runbook = (PROC / "stage3-runbook.md").read_text(encoding="utf-8")
    assert "realhw.acceptance.od09_freeze" in runbook and "tools.stage3 od09 freeze" not in runbook


def test_od12_single_user_and_no_isolation_claim():
    assert "單人使用" in (PROC / "canary.md").read_text(encoding="utf-8")
    for doc in DOCS:
        text = (PROC / doc).read_text(encoding="utf-8")
        assert "同使用者隔離" not in text or "不得宣稱「同使用者隔離」" in text, doc
        for ln in text.splitlines():
            if "Defender" in ln:
                assert "關閉" in ln, (doc, ln)   # OD-05：代表機台為第三方 EDR、Defender 關閉，不得把防毒歸因於 Defender
```

另加 `test_no_interactive_status_in_procedures`：七份文件與 `tools/stage3/*.py` 皆不含字串 `interactive-status`（`interactive_status` 只允許出現在說明「不得呼叫」的句子中，以 `不得呼叫` 同行判定）。

另加 `test_od09_stage3_ingest_follows_both_targets`：解析 runbook 命令，RC 建置／驗證→begin-round→linux、windows 兩個同輪 evidence target 必均早於 run-context 及兩平台 S3-OD09-ALL-FROZEN ingest；S0 指令不得借用 S3 target，早期 OD-109 步驟只核對／保全、不提供提前 S3 ingest。搭配 T14B 無 target 必拒、只登一平台仍不 SATISFIED 的反例，不以重新 freeze 補救。

另加 `test_public_evidence_procedure_keeps_raw_private`（R7-01／R9-02）：runbook／canary／evidence-index 都須明列非公開原始封存、公開雙 hash／manifest／去識別摘要、CRC 能力限制、公開前拒收與 BO-P9-19；命令不得將原始 WAL／wire／整棵報告目錄直接複製進 repo。必要來源替代未成立時不得勾選 SATISFIED／PASS 的公開 ingest／hosted 正向完成，必要缺證仍阻擋；選配單純缺證不新增發布門檻；私有已核實 FAIL 必登錄 restricted 正式 entry，runbook／canary／evidence-index 三份程序均須寫出公開原始附件拒收仍追加 index、既有 stage_status 阻擋及 A5 換新 artifact／保留歷史，不宣稱 hosted 已重驗私有事件（R8-01）。另驗 sequential-ab／rollback-drill 的原始輸出限非公開根；sequential-ab 須包含 T6 的非公開彩排封存、來源 ID／雙 hash／責任 ID 程序檢查，隔離索引不豁免公開邊界；runbook／evidence-index／退役程序須記 T14 的兩處跨提交接線與 fail-closed 條件（R9-01）。另驗 §0.4 的正式登錄定義、獨立 FAIL PR 先合併、同 artifact 其他證據 PR 與核准／promote 後行、兩次「無未合併 FAIL PR」程序檢查及未合併即停止；main 僅 PR 合併／禁止 force-push 與刪除、管理權限改寫歷史屬擁有者治理均須明列（R10-01）。 evidence-index 程序另須明列 §0.4 的指定靜態種子例外、來源 manifest 與 revision／SHA 核對，不能將例外擴及任何執行產物（R11-01）。

R12-01 的程序驗收另要求 sequential-ab／evidence-index／runbook 寫出 Windows COM 逐案映射、兩側原始 transport／實際開埠與 artifact／輪次核對，docker 前置不抵該出口；公開端點僅去識別 ID，原始對照／開埠 context 非公開，正式公開正向仍依 BO-P9-19。

另加 `test_retirement_procedure_verifies_shipped_bytes`（OD-113）：程序必分兩段；RC 區塊依序 build→retirement pack→verify-archive --mode candidate→上傳→下載重驗；promote 區塊只下載原 RC→retirement verify --mode release→verify-archive --mode release→上傳→再下載重驗，不得 build／pack。stage3-runbook 的 Stage 3 evidence target 命令皆含 --candidate-round-id／--bundle-dir／--archive，並以完整 docs 證據根執行；Canary 附錄不列必要順序。

- [ ] **Step 2：Run** `python3 -m pytest -q tests/test_stage3_cli.py tests/test_stage3_procedures.py` → Expected: FAIL（`ModuleNotFoundError: tools.stage3.__main__`、文件不存在）。
- [ ] **Step 3：實作**（haiku）`__main__.py` 依子命令表；文件依內容要求撰寫，命令全部可被 parser 解析。
- [ ] **Step 4：Run** 同上，再跑全套 `python3 -m pytest -q tests/`、`cargo test --workspace`、`python3 -m policy_check --repo .` → Expected: PASS（`policy_check` 的 R-18 docs 對齊由 `docs/rust-refactor/procedures/` 滿足）。
- [ ] **Step 5：commit** `feat(stage3): 新增 Stage 3 工具入口與擁有者執行程序`。

---

## 1. 完成判定（必要工具、選配工具與發布分開）

**必要工具完成（M4）**：15 個必要 Task（1～7、5B、7B、13～17、14B）逐 Task PR 合併，含 §0.4 六項整合契約、T14 遺留義務判定、index 純函式／PR CI 接線與 T16 hosted 雙 gate／全部 RC tags 的只增比對；T7B 自有 fixture 在 M1 獨立通過，M2 T5B 的 loader／adapter／量測及原始來源驗收完成，M4 T14B 再完成真實 ingest 串接、逐出口 ID 鎖／family 重分類反例、凍結 selector 正反例與有／無產品 FAIL 來源的對照；Canary 以自有原始來源 fixture 驗未凍結／policy mismatch＋可信 FAIL、無可信來源、只匯平台項及較舊可信 FAIL 保全，不依賴 T8～T12；逐 Task 同一紅燈 commit 的兩平台 L1 登記及 T1 初建 selector 可追溯，T1 已提交並以 PR CI 驗證對 base 的分母鎖守門，指定 revision 種子附件的正向與非指定來源／SHA 不符／執行資料偽裝三類拒收由 T1 及 T16 hosted 驗收，不留跨 Task 驗收缺口；公開前拒收、restricted 正式 FAIL 的結構／持久登錄與跨程序／乾淨 hosted 三入口阻擋、同 PR 先增 FAIL 後刪改／重算核准 hash（含最終 diff 為空）的實際 CI 拒絕、合併各父／force-push 新範圍重跑、獨立 FAIL PR 先合併與未合併即停止核准／promote 的程序對照、保留歷史且換新 artifact 兩平台全套重跑的發布正向、未核准 release 函式／CLI／archive 對照驗收完成；若 BO-P9-19 的必要公開來源替代尚未定案或公開正向未通過，必要工具 gate 仍未完成，不以私有／合成 fixture 的綠燈代替。全套 pytest、resource markers、cargo workspace、cfg boundary、Windows 原生、契約檢查及 policy 通過，獨立審查無未解 High／Medium。編排者／a250113 已實跑 Linux L1.5 A/B，完整原始報告及附件在非公開位置保全原 hash、公開只收 §0.4 允許資料，且完成 T6 程序檢查；尚未設正式 target 時僅供隔離彩排，不當正式證據。需要真 COM／實機的驗收由 a250113 回收，不得記成 gb10 已實跑。

R12-01 亦屬完成條件：M4 須完成 T3／T5B／T14B／hosted 的 Windows COM 逐案傳輸正反例、真實串接與可信 FAIL 保全對照；M5 的 `S3-L15-RELEASE-AB-WINDOWS` 則須由 a250113 回收兩側需 COM 案的原生 pair／OD-08 核准實體替代實際開埠證據，transport／平台／artifact／輪次與凍結映射一致，不需 COM 案照映射；M6 三發布入口重驗相同必要來源。完整 case ID、正確 artifact／輪次但 docker／PTY／local-process、缺 transport 或僅外層 Windows 均不能滿足需 COM 案。公開替代未依 BO-P9-19 成立即不能勾選相關完成，原始 context／端點對照仍非公開；其他 L1.5 項及必要分母不改。

此時正式 `evidence status --stage 3` 預期仍為 BLOCKED（真實必要證據未齊），PR 附實際輸出；工具測試／假報告不能把正式出口標 PASS。BO-P9-04／05／17 已撤銷，BO-P9-06～09 是參考線，BO-P9-19 仍約束受影響必要來源，restricted 正式 FAIL 由既有 stage_status 阻擋，不把選配缺證改 required；不能再用固定 ID 範圍當必要工具 gate。

**選配工具完成（M3，可在 M6 後）**：T8～T12 五個 PR、其保守計數／事故來源封存與真實串接測試完成，含 policy 未凍結／變更＋可信 FAIL／無可信來源及同 artifact 後續 PASS 不可洗除三組端到端對照（R6-01），含 §0.4 私有／公開分離與正式採計所需 BO-P9-19 公開來源驗收，連同必要線才算 20 Task 的完整工具集完成。真實使用是否達配額另記；兩者都不擋預設 1.0.0。

**Stage 3 正式出口（M5）**：最後 RC 同一共同候選輪次的 11 個 required 項均 SATISFIED（both 項兩平台均有效），同一 artifact 無正式 FAIL，所有已核實 FAIL 已依 §0.4 先以獨立 PR 合併 main；尚未合併不構成無 FAIL 或完成的理由。三個 reference 完整展示真實狀態，缺證不偽造 PASS；任何已核實且歸屬目前 artifact 的 Canary 產品／安全 FAIL 都須由 T14B 登錄正式 FAIL，policy 未凍結／變更、只匯平台項或來源不能公開皆不構成例外，restricted FAIL 與其他 kind 同樣適用（R6-01／R8-01）。S3-E／B5 的凍結 scope 覆蓋全部必要遺留義務，resolutions 逐項補驗、有效沿用或具名新 OD 的證據鏈完整，legacy_status 必須 PASS；release verify／release verify-archive／hosted promote 皆強制重驗，不能只因 stage_status(3) PASS 放行。兩平台 target 與 entry／原始執行 context 的共同輪次一致；目錄／工具／契約／原案例鎖／逐出口分母鎖及 seed 全附件／來源 manifest（指定 revision、repo 內路徑與原位元組 SHA 可由 git show 重現）／L1 鎖與同組 selector／內容／archive 均與 target 相符；全部公開必要引用在 docs/rust-refactor/evidence/，hosted checkout 可獨立核驗必要斷言；BO-P9-19 所列必要來源的公開替代驗證已收斂且驗收，原始資料仍留非公開位置。restricted entry 只證成發布必須 FAIL，不能滿足必要項，也不宣稱 hosted 重驗原始事件；必要斷言只有 hash／去識別摘要而無可核驗替代不能完成。

**發布完成（M6）**：擁有者依 §0.4 確認 main 保護與 FAIL 先合併程序，核准前及 promote 前均確認該 artifact 無未合併的 FAIL PR、所有已核實 FAIL 已先正式登錄 main；核准退役 metadata，其中 stage3_candidate_round_id 必等於 M5 已驗證的兩平台共同輪次，再對 Stage 3 及遺留義務雙 gate、原 RC archive 與完整公開必要證據重驗；hosted promote 的完整歷史／全部既有 RC tags 只增比對通過，不能靠刪改 entry 並重算核准 hash 放行，promote 及下載後 hash 相等；BO-P9-19 的受限必要來源未解、或目前 artifact 尚有正式 FAIL（含 restricted）或已核實但未合併的 FAIL PR 時不能核准／promote；只有此時可宣稱 1.0.0 發布。任何 FAIL 均按 A5 新 RC、新共同輪次、重設兩平台 target、全套重跑，未變平台亦不得重用舊 PASS／報告，沒有 VOID。

## 2. 執行與審查分工總覽

| 工作 | 執行者 | 審查／驗收 |
|---|---|---|
| 必要工具 T1～T7B、T13～T17（含 14B） | gb10 的 Claude session，依 §0.1 每 Task 一 PR | terra 獨立審查一至兩輪；以具體反例及 CI 放行，不以模型名稱代替證據 |
| T8～T12 選配工具 | 必要線完成後的 gb10 時段 | 同樣 TDD／terra；不阻擋預設 1.0.0 |
| cargo／heavy-slot、軟體整合與 CI 協調 | 編排者承接，gb10 一次一重工作 | slot／安靜主機預約；不把等待算成零 |
| Windows 原生收集、COM、兩板、L2 TestPilot、remote、native、D0～D8 | a250113；編排者交接、回收、ingest | 完整逐案集合與實際 release artifact／前後 tree，未執行不算 PASS |
| M4 Phase 與契約／比較器獨立審閱 | terra 加另一位非該 Task 實作者 | 保留 §10.4 要求；B11 正規化先獨立審再請 owner 追認 |
| M6 退役與正式發布 | 擁有者裁決、編排者執行 hosted 流程 | 同位元組與必要證據／完整引用檔重驗 |

舊 Task 步驟括號內模型名只為歷史測試草圖，實際路由統一以上表；不得據此跳過紅燈 commit、獨立審查或原生／實機驗收。額度按 OD-113 A6，主機分工按 OD-114。

## 附錄 R12-01：`S3-L15-RELEASE-AB-WINDOWS` 逐案現況（2026-11-25 盤點，非權威映射）

來源：`tests/acceptance/stage3_required_cases.lock.json`、`tests/acceptance/cases.yaml`（capabilities、windows_status）、`contracts/coverage_map.yaml`（nodeids）、`func-test/` 與 `scripts/` 的引用。這只是盤點結果，不是凍結映射；權威內容由 T5B 填入，見 R12-01 的 SPEC-GAP。

| case_id | 需原生 COM | windows_status | coverage nodeids | 盤點到的 runner 來源 |
|---|---|---|---|---|
| `bc02-deferred-context-switch-clear` | 否 | ported | 0 | （未找到） |
| `bc02-normal-replay-53` | 否 | ported | 0 | （未找到） |
| `brcm-01-login-flow` | 否 | ported | 0 | `func-test/cases/brcm-01-login-flow.yaml` |
| `cap-windows-com--p7-event-fire` | 是 | native | 0 | （未找到） |
| `cap-windows-com--p7-login-ready` | 是 | native | 0 | （未找到） |
| `cap-windows-com--p7-quiet-banner-zero-tx` | 是 | native | 0 | （未找到） |
| `co-01-line-buffering` | 否 | ported | 0 | `func-test/cases/co-01-line-buffering.yaml` |
| `cowork-01-agent-bad-cmd` | 否 | ported | 0 | `func-test/cases/cowork-01-agent-bad-cmd.yaml` |
| `ev-01-spawn-handler` | 否 | ported | 0 | `func-test/cases/ev-01-spawn-handler.yaml` |
| `ha-01-human-then-agent` | 否 | ported | 0 | `func-test/cases/ha-01-human-then-agent.yaml` |
| `ha-05-concurrent-submit` | 否 | native | 0 | `func-test/cases/ha-05-concurrent-submit.yaml` |
| `hk-01-special-keys-raw` | 否 | ported | 0 | `func-test/cases/hk-01-special-keys-raw.yaml` |
| `hk-02-agent-preempt-human` | 否 | ported | 0 | `func-test/cases/hk-02-agent-preempt-human.yaml` |
| `hk-03-deferred-input-flush` | 否 | ported | 0 | `func-test/cases/hk-03-deferred-input-flush.yaml` |
| `hk-04-minicom-exit-cleanup` | 否 | ported | 0 | `func-test/cases/hk-04-minicom-exit-cleanup.yaml` |
| `l15-context-switch-deferred-input` | 否 | ported | 0 | `func-test/scenarios/l15-context-switch-deferred-input.yaml` |
| `l15-delayed-reply` | 否 | ported | 0 | `func-test/scenarios/l15-delayed-reply.yaml` |
| `l15-dut-reboot-port-alive` | 否 | ported | 0 | `func-test/scenarios/l15-dut-reboot-port-alive.yaml` |
| `l15-dut-silent` | 否 | ported | 0 | `func-test/scenarios/l15-dut-silent.yaml` |
| `l15-exclusive-open` | 否 | gap | 0 | `func-test/scenarios/l15-exclusive-open.yaml` |
| `l15-half-prompt` | 否 | ported | 0 | `func-test/scenarios/l15-half-prompt.yaml` |
| `l15-multi-source-contention-cli` | 否 | ported | 0 | `func-test/scenarios/l15-multi-source-contention-cli.yaml` |
| `l15-multi-source-contention-console` | 否 | ported | 0 | `func-test/scenarios/l15-multi-source-contention-console.yaml` |
| `l15-reboot-min-guard` | 否 | ported | 0 | `func-test/scenarios/l15-reboot-min-guard.yaml` |
| `l15-reject-zero-tx` | 否 | ported | 0 | `func-test/scenarios/l15-reject-zero-tx.yaml` |
| `l15-release-inflight` | 否 | gap | 0 | `func-test/scenarios/l15-release-inflight.yaml` |
| `l15-slow-reader-backpressure` | 否 | ported | 0 | `func-test/scenarios/l15-slow-reader-backpressure.yaml` |
| `l15-stale-event-delay` | 否 | ported | 0 | `func-test/scenarios/l15-stale-event-delay.yaml` |
| `l15-transport-disconnect` | 否 | gap | 0 | `func-test/scenarios/l15-transport-disconnect.yaml` |
| `l15-wal-interference` | 否 | ported | 0 | `func-test/scenarios/l15-wal-interference.yaml` |
| `rc-01-interactive-mode-switch` | 否 | ported | 0 | `func-test/cases/rc-01-interactive-mode-switch.yaml` |
| `s24-ho-windows-com` | 是 | native | 1 | （未找到） |
| `s24-mcu-rpc-shapes` | 否 | native | 2 | `scripts/rust/contract_coverage.py` |
| `s24-sup-wintask-runtime` | 否 | native | 1 | （未找到） |
| `s24-xfer-no-retry-side-effect` | 否 | native | 1 | （未找到） |
| `sc13-lease-expiry-tick` | 否 | ported | 0 | （未找到） |
| `sc16-console-line-reject-log` | 否 | ported | 0 | （未找到） |
| `sc29-com0com-serial-console` | 是 | native | 0 | （未找到） |
| `sm-01-attach-to-ready` | 否 | native | 0 | `func-test/cases/sm-01-attach-to-ready.yaml` |
| `sm-04-device-unplug` | 否 | gap | 0 | `func-test/cases/sm-04-device-unplug.yaml` |
| `win-com-cancel-close` | 是 | native | 0 | `func-test/scenarios/win-com-cancel-close.yaml` |
| `win-com-open-exclusive` | 是 | native | 0 | `func-test/scenarios/win-com-open-exclusive.yaml` |
| `win-com-txrx-bridge` | 是 | native | 0 | `func-test/scenarios/win-com-txrx-bridge.yaml` |
| `win-telnet-deferred` | 是 | native | 0 | （未找到） |
| `win-telnet-linebuffer` | 是 | native | 0 | （未找到） |
| `win-telnet-raw-owner` | 是 | native | 0 | （未找到） |
| `win-telnet-suspend-resume` | 是 | native | 0 | （未找到） |
| `win-wal-av-reader-handle` | 是 | native | 0 | `scripts/rust/stage1a_gate.py`、`scripts/rust/win-spike3.sh`、`scripts/stage0/spike3_evidence.schema.json` |
| `win-wal-av-rotate` | 是 | native | 0 | `scripts/rust/stage1a_gate.py`、`scripts/rust/win-spike3.sh`、`scripts/stage0/spike3_evidence.schema.json` |
| `win-wal-av-unlink` | 是 | native | 0 | `scripts/rust/stage1a_gate.py`、`scripts/rust/win-spike3.sh`、`scripts/stage0/spike3_evidence.schema.json` |
