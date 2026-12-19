> 審查者：codex gpt-6-astra（擁有者 2026-11-08 指定；12-11 起 Opus 實作項目固定由 astra 審查）

## A 前輪 finding 核對

無。

## B 新發現

**STAGE3-ab6ee7c-1 [High]** [crates/sw-cli/src/pairing.rs:317](crates/sw-cli/src/pairing.rs:317) — 退役路徑漏驗 profiles 實際內容。

- **具體情境**：合法退役 bundle、CLI／daemon 版本相符且可達；修改或刪除 `assets/profiles/default.yaml`，保留原 manifest。
- **預期**：依 D4 (a)，`version_pairing` 核對實際資產並回 `ok:false`。
- **實際**：本輪跳過 package tree 驗證，僅重算兩份 SKILL；第 354 行對 `profiles_sha256` 仍只驗格式，因此回 `ok:true`、`mismatches:[]`。此結果由正式呼叫路徑靜態確認，未實跑反例。安裝時的驗證無法涵蓋安裝後的資產變更。
- **確切修法**：退役分支重算 `assets/profiles` 樹摘要，與 `components.assets.profiles_sha256` 比對；缺檔、讀取失敗或摘要不同均列入 mismatch。補上修改與刪除 profile 的定向回歸測試，保留未退役分支行為。

已逐一核對 `18a87df7`、`ab6ee7c4`，沒有 merge commit，凍結鎖無變更。定向驗證：Python **5 passed**、sw-proto **4 passed**；sw-cli `retired_manifest` 僅編譯成功，未執行。Python 使用 `--noconftest`，不代表完整 gate 通過。未修改原始檔，工作樹保持乾淨。

## 既有碼待辦（不計入結論）

無。

## 對裁決的異議（不計入結論）

無。

結論：需修正