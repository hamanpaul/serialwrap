## A 前輪 finding 核對

無。

## B 新發現

**STAGE3-b0d2b0d-1 [Medium]** [tests/test_stage3_ab_pair_runtime.py:109](tests/test_stage3_ab_pair_runtime.py:109) — **版本竄改改錯檔案，正確實作也會紅。**

具體情境：正常 A 包版本為 `1.0.0`，本測試只把 `py/VERSION` 改成 `9.9.9`。daemon 依 manifest 以 `-I -B` 啟動，從 venv 的 `site-packages` 載入 `sw_core`；`sw_core/version.py:16` 因此讀取 `site-packages/VERSION`，仍回報 `1.0.0`。Rust pairing 的套件雜湊範圍是 `py/sw_core`（`crates/sw-cli/src/pairing.rs:193`），也不涵蓋被改的檔案。因此預期的 `version_pairing.ok != True` 不會成立，實際仍是 `True`。

唯讀行程內探針核對結果：只改 `py/VERSION` 時，`ok=true、mismatches=[]`；連同 `site-packages/VERSION` 改寫後，才得到 `ok=false、mismatches=["daemon_version"]`。未啟動 daemon。

**確切修法：**同步改寫兩份 `VERSION`，先確認 daemon 的 `health.status.version` 為 `9.9.9`，再斷言 doctor 的 `mismatches` 包含 `daemon_version`。

審查限於指定 commit；未修改檔案，未跑完整 pytest、Docker 或 bundle 測試，`git diff --check` 通過。

## 既有碼待辦（不計入結論）

無。

## 對裁決的異議（不計入結論）

無。

結論：需修正