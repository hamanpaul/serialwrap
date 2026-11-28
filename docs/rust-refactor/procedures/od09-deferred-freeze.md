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

正式追加帳本固定放在 checkout 外的 `${XDG_STATE_HOME:-$HOME/.local/state}/serialwrap/stage3/od09/candidate_longrun_starts.ndjson`。第一次初始化時，將 repo 內 OD-109 的完整兩筆歷史原樣複製到該位置；不得以空檔取代歷史，也不得在後續登記時重複複製或重設 ledger。OD-109 初始可信檢查點為 SHA-256 `f178b18eb6be3deb69e473fa4aa9887451ad6eefbd3d9835eaf7da22011e5fc5`、筆數 `2`。每次成功登記後，CLI JSON 的 `ledger_checkpoint.sha256` 與 `ledger_checkpoint.records` 會成為下一次 registration、T15 consumer 與 T14B ingest 共用的最新完整帳本檢查點；把這兩個值連同 ledger 路徑保存到 checkout 外的 manifest 或 run context。不得沿用舊檢查點登記或消費已有新追加列的 ledger。

```bash
ACCEPTANCE=realhw/acceptance/longrun_acceptance.yaml
OD09_LEDGER="${XDG_STATE_HOME:-$HOME/.local/state}/serialwrap/stage3/od09/candidate_longrun_starts.ndjson"
mkdir -p "$(dirname "$OD09_LEDGER")"
if [ ! -e "$OD09_LEDGER" ]; then
  cp realhw/acceptance/candidate_longrun_starts.ndjson "$OD09_LEDGER"
  OD09_HISTORY_SHA256="f178b18eb6be3deb69e473fa4aa9887451ad6eefbd3d9835eaf7da22011e5fc5"
  OD09_HISTORY_RECORDS=2
  test "$(sha256sum "$OD09_LEDGER" | cut -d' ' -f1)" = "$OD09_HISTORY_SHA256"
  test "$(wc -l < "$OD09_LEDGER")" -eq "$OD09_HISTORY_RECORDS"
fi
: "${OD09_HISTORY_SHA256:?從初始 OD-109 檢查點或 T6／T14B run context 載入 SHA-256}"
: "${OD09_HISTORY_RECORDS:?從初始 OD-109 檢查點或 T6／T14B run context 載入筆數}"
python3 -m realhw.acceptance.od09_freeze register-candidate --acceptance "$ACCEPTANCE" --item S1B-L3-MIXED-48H-WINDOWS --platform windows --run-id "$RUN_ID" --started-at "$RUN_STARTED_AT" --ledger "$OD09_LEDGER" --history-sha256 "$OD09_HISTORY_SHA256" --history-records "$OD09_HISTORY_RECORDS"
```

首次複製後須確認兩筆與指定 SHA 相符；若目標路徑已存在，必須從 T6／T14B run context 載入該 ledger 最新一次成功回傳的檢查點，不能套用初始 OD-109 檢查點。成功 JSON 形狀為 `{"ok":true,"record":{...},"ledger_checkpoint":{"sha256":"<小寫 SHA-256>","records":<整數>}}`；保存新的 `sha256` 與 `records` 後才能再次登記。未登記的長跑仍會被 gate 的 `pre_frozen` 判定為 BLOCKED（凍結晚於 `meta.started_at_utc`），因此登記是開跑前的第二道防線，不得省略。

## 注意事項

- `freeze` 以 PyYAML 重寫門檻檔，檔內註解不會保留；修訂依據以 `revision`、`addenda` 列與 `od09-freeze.json` 為準。
- 凍結後不得以 `freeze` 重凍（`HARNESS_OD09_TOO_LATE`）。若需變更，須另行裁決並以新程序處理。
- 不得以手改 `realhw/acceptance/longrun_acceptance.yaml` 取代本程序。
- 凍結工具本身不判定任何數值是否合理，只檢查來源證據完整性與時序；數值的合理性由擁有者於核准時負責。
