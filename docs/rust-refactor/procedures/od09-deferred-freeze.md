# OD-09 延後項凍結程序（Stage 0 出口）

本程序對應 spec §14.2、§15.11.4 與 OD-09，由擁有者於**正式 Stage 0 出口**執行一次。它是 `realhw/acceptance/longrun_acceptance.yaml` 延後項（`resources`、`min_effective_load`、`comparison_uncertainty`）的唯一寫入路徑；不得手改門檻檔。

凍結必須早於任何 Rust 候選長跑。最早的候選長跑是 `S1B-L3-MIXED-48H-WINDOWS`（Stage 1B），因此凍結與兩平台基線核對必須在它開跑前完成。

## 前置條件

1. 兩平台 48 h Python 基線（B8）已完成，且各自的 `release-gate.json` 已登錄於 `tests/acceptance/stage0_evidence_index.yaml`：`S0-L3-BASELINE-LINUX-48H`、`S0-L3-BASELINE-WINDOWS-48H` 的 status 為 `present`，sha256 與檔案相符。
2. 基線以凍結前的同一 acceptance revision 判定（`acceptance.sha256` 與現行門檻檔一致），且 `run.ended_at_utc` 早於凍結時點。
3. `realhw/acceptance/candidate_longrun_starts.ndjson` 為空，且檔案必須存在（缺檔時 `freeze` 拒絕執行，不以空 ledger 略過時序守門）。只要有任何候選長跑登記（含無法解析的行），`freeze` 一律拒絕（`HARNESS_OD09_TOO_LATE`），以防止回退後事後重凍。

## 步驟

以下變數由擁有者設定：`OD09_DIR` 為本次凍結的工作目錄；`EVIDENCE_ROOT` 為 Stage 0 證據根目錄，與 `tests/acceptance/check_evidence_index.py --root` 為同一根目錄（預設為 repo 根目錄），索引中的 `artifact_path`（例如 `evidence/stage0/...`）一律相對於它解析；`LINUX_WAL_DIR`、`WINDOWS_WAL_DIR` 為兩平台基線保存時的 WAL 目錄（gate 的安全檢查需要；缺漏時四個 `safety_*` 檢查會 `INSUFFICIENT_EVIDENCE`）；其餘各自指向兩平台基線的 case 目錄、release manifest 與 `release-gate.json`。

1. 計算兩平台基線統計（違規即 exit 1 且不寫出統計檔，須先釐清再繼續）：

```bash
python3 -m realhw.acceptance.od09_freeze stats --case-dir "$LINUX_CASE_DIR" --platform linux --release-manifest "$LINUX_MANIFEST" --out "$OD09_DIR/stats-linux.json"
python3 -m realhw.acceptance.od09_freeze stats --case-dir "$WINDOWS_CASE_DIR" --platform windows --release-manifest "$WINDOWS_MANIFEST" --out "$OD09_DIR/stats-windows.json"
```

2. 依固定公式產生提案（公式即 `proposal_rules`，不得在看到基線後修改）：

```bash
python3 -m realhw.acceptance.od09_freeze propose --linux-stats "$OD09_DIR/stats-linux.json" --windows-stats "$OD09_DIR/stats-windows.json" --baseline-gate linux="$LINUX_BASELINE_GATE" --baseline-gate windows="$WINDOWS_BASELINE_GATE" --out "$OD09_DIR/proposal.json"
```

3. 擁有者核准後執行凍結。`freeze` 會一次寫入兩平台的值、改寫 `revision`、附加 addenda 列，並寫出報告。需要覆寫單一欄位時，以重複的 `--set <key>.per_platform.<os>.<field>=VALUE` 指定（例如 `--set resources.per_platform.linux.rss_peak_kb=60000`）；覆寫會原樣記入 `overrides`。`--now` 可省略（預設為現在 UTC）：

```bash
python3 -m realhw.acceptance.od09_freeze freeze --acceptance realhw/acceptance/longrun_acceptance.yaml --proposal "$OD09_DIR/proposal.json" --decision-id "$DECISION_ID" --approved-by "$APPROVED_BY" --stage0-index tests/acceptance/stage0_evidence_index.yaml --evidence-root "$EVIDENCE_ROOT" --addenda docs/rust-refactor/owner-decisions-addenda.md --out "$OD09_DIR/od09-freeze.json"
```

4. 以新 revision 離線重跑兩平台基線 gate，輸出到工作目錄（不覆寫已登錄的基線證據），供候選 `--baseline-gate` 引用。Task 15 的 `baseline_compatible` 不要求 revision 相同：

```bash
python3 -m realhw.acceptance.gate --report-dir "$LINUX_REPORT_DIR" --case-dir "$LINUX_CASE_DIR" --acceptance realhw/acceptance/longrun_acceptance.yaml --platform linux --mode baseline --observer "$LINUX_OBSERVER" --wal-dir "$LINUX_WAL_DIR" --out "$OD09_DIR/baseline-rerun-linux.json"
python3 -m realhw.acceptance.gate --report-dir "$WINDOWS_REPORT_DIR" --case-dir "$WINDOWS_CASE_DIR" --acceptance realhw/acceptance/longrun_acceptance.yaml --platform windows --mode baseline --observer "$WINDOWS_OBSERVER" --wal-dir "$WINDOWS_WAL_DIR" --excl-evidence "$WINDOWS_EXCL_DIR" --out "$OD09_DIR/baseline-rerun-windows.json"
```

5. 核對凍結已生效（違規即 exit 1）：

```bash
python3 -m realhw.acceptance.od09_freeze check --acceptance realhw/acceptance/longrun_acceptance.yaml --run-started-at "$RUN_STARTED_AT"
```

6. 把 `S0-OD09-DEFERRED-FROZEN` 項目改為 `status: present`，`artifact_path` 指向 `od09-freeze.json` 的登錄位置，並填入其 sha256。此後以 `tests/acceptance/check_evidence_index.py --stage 0` 核對索引。

## 候選長跑開跑登記

每一個 Rust 候選長跑在啟動 `python3 -m realhw --tier longrun` 之前，必須先登記。新登記只適用於 `S1B-L3-MIXED-48H-WINDOWS`、`S24-L3-LRMIXED-48H-LINUX`、`S24-L3-LRMIXED-48H-WINDOWS`；兩個已退役 S3 長跑 ID 僅保留在既有歷史中，不得再用來新登記。未凍結者拒絕（`HARNESS_OD09_NOT_FROZEN`，exit 5），ledger 不變。

正式追加帳本與 JSON 檢查點都放在 checkout 外。預設路徑分別為 `${XDG_STATE_HOME:-$HOME/.local/state}/serialwrap/stage3/od09/candidate_longrun_starts.ndjson` 與同目錄的 `candidate_longrun_starts.od09-checkpoint.json`。T6／T14B 負責決定並保存正式路徑及最新檢查點；本程序範例使用上述預設路徑。
帳本檔名必須以 `.ndjson` 結尾，sidecar 鎖使用 `<帳本>.lock`，檢查點檔名必須以專用後綴 `.od09-checkpoint.json` 結尾。程式會以 `casefold()` 比對後綴，並同時檢查呼叫端路徑及 `resolve()` 後的實際路徑；不符時會在取得鎖或讀寫檔案前拒絕。帳本、鎖檔與檢查點都必須位於非連結路徑，且各自是 `st_nlink == 1` 的獨立一般檔案；檢查點暫存檔使用同目錄內唯一的 `.tmp` 名稱，建立時排他且不得有連結別名。工具以 no-follow 開啟並用 `lstat`／`fstat` 核對路徑、檔案與父目錄身分；偵測到 symlink、Windows reparse point、硬連結或操作期間 inode／父目錄替換時一律拒收。

#### 帳本威脅模型與已知限制

帳本鎖與檢查點用於序列化多個合作工具呼叫，並拒絕意外損壞、截短、前綴改變、錯帳本、過期檢查點、路徑別名及崩潰窗口。取鎖前 registration 與 consumer 讀檢查點共用有界重讀程序，最多 8 次；讀取期間若檢查點在相同目錄合法原子替換，或 sidecar 鎖由不存在首次建立，工具會重取身分並重新讀取。ledger inode 改變、連結、檢查點專用後綴或目錄不符仍立即拒收。等待鎖期間 ledger inode 必須保持不變；若另一個合作登記先完成、使檢查點原子換成新 inode，工具會確認新筆數不小於舊筆數，且目前帳本前 N 筆（N 為等待前檢查點的筆數）的 SHA-256 等於舊檢查點 SHA，再以新檢查點核對帳本全文。無法證明連續前進就拒收。

不在此目錄內鎖定防護範圍的是：可寫入帳本目錄且刻意抓時機改名或替換檔案的攻擊者，例如持鎖時暫時改名鎖檔再改回（ABA）、在最後一次驗證後且 `os.replace` 前替換 tmp，或沒有登記進行時把帳本與檢查點整對換回舊版。此攻擊者本就能直接改寫帳本並重算未簽章檢查點，目錄內鎖無法建立可信錨點。此類防線由 T6／T14B 提供 checkout 外可信 run context 中的檢查點，並由 T14 evidence index 的只增檢查與 hosted 端重驗補足。

路徑型檔案 API 在最後一次身分核對與系統呼叫之間仍有短暫 TOCTOU 窗口，包含父目錄在該間隔被替換。完整封閉需 dirfd／openat 等目錄 handle 操作；Windows 沒有完全等價的 Python 介面。本工具逐階檢查路徑元件，並在鎖後、讀寫前及檢查點替換前重驗快照，拒收可觀測的連結或身分變更，但不宣稱封閉此窗口。
執行下列命令前，由操作環境提供 `OD09_LEDGER`、`OD09_CHECKPOINT`、`ACCEPTANCE`、`RUN_ID` 與含時區的 `RUN_STARTED_AT`。

### 一次性初始化

只在尚未建立正式帳本與檢查點時執行一次。工具會先以 bytes 核對 repo 內 `candidate_longrun_starts.ndjson` 是否符合 OD-109 初始 SHA-256 `f178b18eb6be3deb69e473fa4aa9887451ad6eefbd3d9835eaf7da22011e5fc5` 與 2 筆歷史，再以排他建立複製帳本及檢查點，並 fsync 兩檔。帳本或檢查點任一已存在都會拒絕，不覆寫任何檔案。

```bash
python3 -m realhw.acceptance.od09_freeze init-candidate-ledger --ledger "$OD09_LEDGER" --checkpoint-file "$OD09_CHECKPOINT"
```

檢查點 JSON 欄位為 `format_version`（固定 `1`）、`ledger_path`（初始化時解析的絕對帳本路徑）、`sha256`（目前完整帳本 bytes 的小寫 SHA-256）及 `records`（完整 NDJSON 筆數）。檢查點與帳本路徑綁定；搬移帳本時不得沿用舊檢查點。檢查點所在位置與如何從 manifest／run context 提供仍是 T6／T14B 交接事項。
若初始化在兩檔建立完成前中斷，留下的檔案會使重跑拒絕；停止登記與消費，保留現場並從可信備份成對復原，不要只刪除其中一檔後重試。

### 日常登記

每次長跑都用同一對帳本與檢查點路徑。成功後工具會先 fsync 追加列，再以 `O_EXCL` 建立同目錄內唯一且以 `.tmp` 結尾的暫存檔、寫入並 fsync，最後只以 `os.replace` 原子取代檢查點。暫存檔不會取代任何既有檔案。CLI JSON 的 `ledger_checkpoint.sha256` 與 `ledger_checkpoint.records` 是新檢查點；已寫入的檢查點檔亦含相同值。`started_at` 必須是含時區的 ISO 8601 時間，工具原樣保存輸入字串。

```bash
python3 -m realhw.acceptance.od09_freeze register-candidate --acceptance "$ACCEPTANCE" --item S1B-L3-MIXED-48H-WINDOWS --platform windows --run-id "$RUN_ID" --started-at "$RUN_STARTED_AT" --ledger "$OD09_LEDGER" --checkpoint-file "$OD09_CHECKPOINT"
```

不得以舊檢查點登記或消費已有新追加列的 ledger。帳本遺失但檢查點仍在時，停止登記與消費，從可信備份成對復原帳本及檢查點；初始化會因檢查點已存在而拒絕，不能退回初始兩筆歷史。若程序在帳本追加並 fsync 後、檢查點原子更新前中斷，下次登記會因全文 SHA／筆數不符而拒絕。Windows 上若檢查點替換遇到共享或存取衝突（winerror 為 5 或 32），工具會在鎖內以指數退避最多嘗試 7 次（含首次，最多重試 6 次），退避等待總和最多 4.7 秒；用盡後錯誤會列出新檢查點 SHA-256、筆數與 run_id，並依本段崩潰窗口程序處理。此時帳本追加列已 fsync、檢查點仍是舊版；工具會刪除身分仍確認屬於本次建立的暫存檔，但不得刪除帳本中的追加列。先停止操作並保留帳本與檢查點，人工比對檢查點涵蓋的完整帳本、未錨定尾段、CLI 登記回執與 run context 中的 run ID、時間及 acceptance SHA；只在確認尾段完整且唯一對應成功登記後，依可信備份與擁有者核對程序恢復一致的帳本／檢查點。若無法證明，從可信備份成對復原，不得手動重設成 OD-109 初始檢查點。

未登記的長跑仍會被 gate 的 `pre_frozen` 判定為 BLOCKED（凍結晚於 `meta.started_at_utc`），因此登記是開跑前的第二道防線，不得省略。

## 注意事項

- `freeze` 以 PyYAML 重寫門檻檔，檔內註解不會保留；修訂依據以 `revision`、`addenda` 列與 `od09-freeze.json` 為準。
- 凍結後不得以 `freeze` 重凍（`HARNESS_OD09_TOO_LATE`）。若需變更，須另行裁決並以新程序處理。
- 不得以手改 `realhw/acceptance/longrun_acceptance.yaml` 取代本程序。
- 凍結工具本身不判定任何數值是否合理，只檢查來源證據完整性與時序；數值的合理性由擁有者於核准時負責。
