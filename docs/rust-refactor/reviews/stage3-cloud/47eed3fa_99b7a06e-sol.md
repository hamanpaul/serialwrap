## A 前輪 finding 核對

無。

## B 新發現

- **STAGE3-99b7a06-1 [High]** [tests/test_changelog_fragments.py:11](tests/test_changelog_fragments.py:11) — `a0003819` 將必要依賴匯入改為 `pytest.importorskip`，使缺依賴由失敗變成 skip。已用相同缺依賴夾具搭配一個通過案例重現：`47eed3fa` 為收集錯誤、exit 2；`99b7a06e` 為 `1 passed, 1 skipped`、exit 0。該案例仍列於 `p7_gate:python3-m-pytest-q-tests` 與 `s21_gate:pytest_full` 凍結集合，未查得允許此 skip 的裁決，違反規格第 963 行禁止將 FAIL 改為 SKIP 的要求。**修法：恢復必要匯入，在 gate 環境安裝政策指定 SHA 的 policy engine，並驗證缺依賴仍回非零。**

- **STAGE3-99b7a06-2 [Low]** [docs/thala-gate.md:98](docs/thala-gate.md:98) — 重現腳本記錄所有子行程，卻要求事件列表為空；同頁第 45 行已列出允許的 `git`、`unshare`、`uname` 子行程，因此合規執行仍可能被讀者判為失敗。**修法：改為要求沒有 bootstrap 禁止的子行程事件，並明確說明允許事件的核對方式。**

定向驗證：單元測試 `70 passed`；marker 稽核 `8 passed, 1 deselected`。皆停用根 conftest，單元測試另隔離環境並 mock live endpoint；未執行完整 pytest、Docker／bundle 或正式 Thala gate。工作樹維持乾淨。

## 既有碼待辦（不計入結論）

無。

## 對裁決的異議（不計入結論）

無。

結論：需修正