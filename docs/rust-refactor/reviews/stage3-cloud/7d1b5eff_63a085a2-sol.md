## A 前輪 finding 核對

無。

## B 新發現

**STAGE3-63a085a-1 [High] scripts/rust/mkbundle.sh:152 — 一般建包未接上退役規劃守門**

`bundle_plan` 只在 `--plan-only` 分支執行。具體情境：metadata 已為 `retired:true`，於乾淨 checkout 執行 `--release-bundle --stage 1` 或 `2`；依規則應以 `HARNESS_RETIREMENT_INCONSISTENT` 拒絕，實際程式會繼續編譯及組裝 Python bundle，完全不讀退役 metadata。此項由控制流程確認，未實際建包。

確切修法：一般建包也須在 cargo 與輸出目錄寫入前呼叫 `load_retirement`／`bundle_plan`，拒絕不合法組合；只有 `--plan-only` 印出規劃 JSON。實作者提出延至 T16-b 的建議尚非裁決。

**STAGE3-63a085a-2 [Medium] tools/stage3/retirement.py:121 — 預發佈 context 接受非法退役形狀**

輸入 `stage:"3"`、正確退役標記、Rust daemon，但 daemon 仍帶 `entry`、`runtime` 或 `package` 時，契約 schema 明確拒收；此處只檢查 implementation，仍接受並產生 context。預期應拒絕輸入、CLI exit 2 且不寫檔。

已以純記憶體檔案替身分別驗證三個禁止鍵：`pre_rc_context` 全部成功返回，正式 context loader 也接受結果，而 release manifest schema 全部拒收。

確切修法：產生 context 前依正式 release manifest schema 驗證完整 manifest，將違規轉為受控 `HarnessError`；新增三個禁止鍵的拒收測試。

核對兩筆提交後，確認測試與凍結鎖零 diff，Stage 1／2 搬移區塊逐字相同。36 組規劃情況、三個實際 `--plan-only` 入口、語法與 diff 檢查通過；未跑完整 pytest、cargo、docker 或建包，工作樹乾淨。

## 既有碼待辦（不計入結論）

無。

## 對裁決的異議（不計入結論）

無。

結論：需修正