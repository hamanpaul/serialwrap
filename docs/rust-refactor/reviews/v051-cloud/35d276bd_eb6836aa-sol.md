> 審查者：codex gpt-6.1-terra xhigh（擁有者 2026-11-23 指定）

## A 前輪 finding 核對

無。

## C 完整性核對

| 項目 | 狀態 | 證據 |
|---|---|---|
| 從 rc.1 分支，不合併或 rebase main | 完成 `eb6836aa` | HEAD 的唯一父提交是 `35d276bd`。 |
| YAML `alias.set` 保留自訂名稱 | 部分完成 | 一般名稱已修；符合自動名稱格式的使用者名稱仍被分類為自動名稱，見 V051-eb6836a-1。 |
| 新增 YAML → dynamic → pin → 重啟回歸，且 rc.1 先紅 | 完成 `eb6836aa` | [dispatch.rs](crates/sw-daemon/tests/dispatch.rs:4260)；修前日誌記錄鍵集合斷言失敗，產品檔與測試檔雜湊分別對上 rc.1 與本提交。 |
| YAML 列與 Python 基線鍵集合相同 | 完成 `eb6836aa` | 測試斷言只有 `session_id`、`updated_at`；與 [Python 實作](sw_core/alias_registry.py:31) 一致。 |
| 既有 i281 測試維持綠燈、不放寬 | 完成 `eb6836aa` | 既有測試未修改；本次定向執行 i281 共 **28 passed**。 |
| changelog fragment | 完成 `eb6836aa` | [fragment](changelog.d/v051-rc2-yaml-alias-source.md:1) 的 type 為 `fix`、scope 為 `alias`。 |
| 新節點登記 L1 鎖檔 | 完成 `eb6836aa` | [鎖檔](tests/acceptance/l1_required.lock.json:3124) 含帶 crate 段的節點；Cargo 測試清單可收集到該名稱。18 個舊節點更名有編排者裁決依據。 |
| Python 凍結、BC-18 與契約檢查 | 完成 `eb6836aa` | `sw_core/` 無 diff；BC-18 已補述，`python3 -m tools.contracts check` 回 `findings=[]`。 |

本次依限制未重跑受影響 crate 全套。實作者回報的兩次 feature-enabled 全套仍未取得單次全綠，應保留為驗收未完成事項。

## B 新發現

**V051-eb6836a-1 [High]** [session_manager.rs:1210](crates/sw-core/src/session_manager.rs:1210) — YAML target 的使用者名稱若符合 `<文字>+<數字>`，修正後仍會被當成自動 alias，範圍未完整交付。

具體情境：在 YAML target 對 `t:COM0` 執行 `alias.set`，名稱設為 `workbench+42`；改為 dynamic 設定重啟後，再 pin 到 template `u`。預期保留 `workbench+42`；實際上無 `source` 的列依名稱被判為 `Automatic`，換 template 時改用 `u+1`。本次以編譯後的實際 `AliasRegistry` 定向探測，得到 `kind=Automatic, rekeyed=false`；相同探測中的 `chosen-workbench` 則為 `kind=Session, rekeyed=true`。[分類規則](crates/sw-core/src/alias_registry.rs:454)與 [template 切換路徑](crates/sw-core/src/session_manager.rs:4361)支持此結果；新增的端到端測試只使用不符合該格式的名稱。

**修法：**補上 `workbench+42` 的完整 YAML → dynamic → pin → 重啟回歸，並保留可跨重啟辨識「這是使用者設定」的來源資訊，同時維持裁決要求的 Python 形狀列及舊自動列相容規則。由於兩種無來源列本身不可區分，持久化來源資訊的位置及必要契約調整需交編排者裁決；不能單純把所有無 `source` 列都改判為自訂。

## 既有碼待辦（不計入結論）

無。

## 對裁決的異議（不計入結論）

無。

結論：需修正