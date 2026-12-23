## A 前輪 finding 核對

無。

## B 新發現

NO FINDINGS。

已核對整包 `dd4e1eb6..5c21035e` 與 issue 357：

| 規則 | 核對結果 |
|---|---|
| N1 | 正式版取自 CHANGELOG 對應 dated 段落，改用 `--notes-file`。 |
| N2 | 缺段落、空段落或殘留 fragment 時，在建立 Release 前失敗。 |
| N3 | promote 與直接發布使用逐字相同的產生步驟。 |
| N4 | RC 從 tag 的 Git 物件讀取 fragment，產生兩種比較摘要。 |
| N5 | 產生器只需標準函式庫；`python3 -S` 實跑通過，不連網、不呼叫 gh。 |
| N6 | 資產清單、檔名、SHA256SUMS、promote guard 與 job 觸發條件未變。 |

直接發布路徑已逐步核對：`classify-tag` → `project-policy`／`find-rc-assets` → 兩個 pytest job → `publish` → Windows exe／Linux bundle → Windows bundle。`publish` 已完整 checkout、設定 Python，從 repo 根目錄執行產生器；`TAG_NAME`、`RUNNER_TEMP` 均有來源，無額外套件依賴。版本精確比對，多行與特殊字元測試通過；內容透過檔案傳遞，沒有 shell 展開路徑。

既有測試沒有刪改。另模擬產生器不存在，確認負向測試會因「產生器不存在」而紅燈，不會空過。

實跑命令：

```bash
PYTHONDONTWRITEBYTECODE=1 \
CARGO_TARGET_DIR=~/.cache/serialwrap-cargo/solrev-v052-357-release-notes-target \
CARGO_BUILD_JOBS=6 CARGO_INCREMENTAL=0 \
nice -n 10 python3 -m pytest -q -p no:cacheprovider \
tests/test_release_notes.py tests/test_changelog_fragments.py \
tests/test_release_workflow.py \
-k 'not test_release_workflow or (triggers_on_tag_push or existing_wheel_and_windows_exe_jobs_are_kept or no_job_or_step_uses_continue_on_error or workflow_dispatch_backfills_existing_tag_without_republishing_other_artifacts)'
```

最後一行：`53 passed, 58 deselected in 13.67s`

暫存 clone 固定於 `5c21035e`，使用實際 42 個 fragment 演練：

```bash
python3 -m policy_check.changelog collate --version 0.5.2 --date 2026-12-23
python3 -S scripts/rust/release_notes.py --repo . --tag v0.5.2 --out ../release-notes.md
```

未收斂時回 1、不產生 notes；收斂後成功產生 60,816 字元，與 CHANGELOG 段落一致，重複執行位元組相同。[產出檔案](~/.cache/serialwrap-cargo/solrev-v052-357-release-notes-target/notes-review-6i_10lin/release-notes.md)。

最後一行：`演練結果：PASS（只演練 notes；未建立 tag／Release）`

以 gh 替身驗證首次建立會讀取 notes；Release 已存在時略過建立。原工作樹維持乾淨；未執行完整 pytest、Docker、bundle 或真實發布。VERSION 更新與正式收斂仍由整合分支處理。

## 既有碼待辦（不計入結論）

[release.yml:355](.github/workflows/release.yml:355)：直接發布先公開 Release，再上傳 wheel 與後續資產。上傳或下游建置失敗時，會留下資產不完整的公開頁面；重跑則略過建立並續傳。已確認 base 就有此行為，本包未引入。若要確保完整才公開，後續可改為 draft，待資產驗證完成再發布。

## 對裁決的異議（不計入結論）

無。

結論：可放行