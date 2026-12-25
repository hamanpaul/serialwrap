---
type: change
scope: tests
---

0.5.3 A4 覆蓋率量測工具、豁免檢查器與 CI（規則 K1～K7）：新增 `scripts/rust/coverage_v053/`（僅用 Python 標準庫）、`.github/workflows/coverage.yml` 與 `docs/rust-coverage-v053.md`；不改產品碼。

- **分母**：以詞法掃描＋`cfg` 三值求值＋括號平衡，結構式扣除 `src/` 內的測試模組、`fakes/`、`conformance/` 與 `test-fakes` 掛鉤（含 `[[bin]] required-features`），不看檔名；`cfg(windows)`／`cfg(unix)` 行取兩平台聯集。
- **判定**：缺平台、commit 不同、原始碼對不上、量測失敗、lcov 損壞或與量測時的 coverage map 清單不符、平台會編譯的產品檔缺席、子行程計數自檢未通過一律「證據不足」；逐行豁免（檔案、函式、行內容雜湊、第幾次出現、三種分類）、過期／失效豁免失敗、豁免上限分母的 0.25%；`gate` 以逐 crate 未覆蓋數棘輪（只能往下調）當 CI 門檻，永遠印出未扣豁免與扣除後的百分比、各平台數字與豁免數，未達目標不印「達標」（目標已由 100% 改為合併 95% 且每個 crate 90%，見 `v053-coverage-windows.md`）。
- **執行**：插樁建置、逐一執行測試 binary、連續模式計數檔（被 abort／SIGKILL 的子行程計數仍保留，`selfcheck` 實證；Windows 由 CI 回答）、合併 `--failure-mode=any`；任何測試紅燈即量測失敗，不重跑。
- **CI**：`coverage-linux`、`coverage-windows`（`x86_64-pc-windows-msvc`，尚待 CI 實跑驗證）、`coverage-merge`。
- **審查修正**：`gate --allow-missing` 只把「目錄存在但沒有 `meta.json`」與「完好的 manifest 寫著 `run_ok` 為假」降為未量；宣稱成功卻自我矛盾或型別損壞的 manifest、不存在的輸入路徑、同平台重複輸入與多餘的無 manifest 目錄一律證據不足，不再以 0 退出或拋出 `TypeError`。
- **審查修正**：測試掛鉤的區塊陳述式連同緊接的 `;` 扣除；區塊型陳述式後面的一元前綴運算子、以及大寫識別字後的比較 `<`，不再讓後面的產品行被誤扣。
- **審查修正**：`run` 為每次執行建立專屬暫存目錄給測試行程並只掃它與 `crates/`，不再掃整個系統暫存目錄（避免撿到別的行程殘留的假計數檔使合併失敗）。
