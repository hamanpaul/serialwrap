> 審查者：codex gpt-6.1-terra xhigh（擁有者 2026-11-23 指定）

## A 前輪 finding 核對

| 編號 | 原嚴重度 | 狀態 | 累計未修輪數 | 說明 |
|---|---|---|---:|---|
| V051-af95cf2-1 | High | 已修 `aea228ee` | 0 | 本輪未改動該 schema 修正。 |
| V051-af95cf2-2 | High | 已修 `aea228ee` | 0 | 離線 claim 定向測試通過。 |
| V051-af95cf2-3 | High | 已修 `a4970e8f` | 0 | 鎖內與提交前重驗仍在。 |
| V051-af95cf2-4 | High | 已修 `282d713e` | 0 | COM／session ID 保留名稱測試通過。 |
| V051-af95cf2-5 | High | 已修 `282d713e` | 0 | 同名 fallback 定向測試通過。 |
| V051-aea228e-1 | High | 已修 `a4970e8f` | 0 | 執行期 owner 檢查仍在；新例外的問題見 B。 |
| V051-aea228e-2 | High | 已修 `282d713e` | 0 | 保留 selector 測試通過。 |
| V051-aea228e-3 | High | 已修 `282d713e` | 0 | 同名 fallback 解除與重啟測試通過。 |
| V051-aea228e-4 | High | 已修 `282d713e` | 0 | 錯誤契約測試通過；舊修前證據依裁決結案。 |
| V051-282d713-1 | High | 已修 `a4970e8f` | 0 | YAML／dynamic 定向測試通過。 |
| V051-282d713-2 | High | 依裁決不處理 | 2（結案） | 舊項目的原始修前紅燈依裁決結案。 |
| V051-a4970e8-1 | High | 依裁決不處理 | 0 | 同上。 |
| V051-a4970e8-2 | High | 已修 `6cb2718b` | 0 | 原 `alias.set` 成功與 `conflict=true` 斷言保留。 |
| V051-6cb2718-1 | High | 已修 `0df26a11` | 0 | YAML 原名重設測試保留並通過。 |
| V051-0df26a1-1 | High | 已修 `fe99fbba` | 0 | 指定的兩次 RPC 反例已有修前紅燈及修後通過測試；另一種 owner 換手情境見 B。 |

## C 完整性核對

| 項目 | 狀態 | 證據 |
|---|---|---|
| 處理前輪反例，先紅後綠 | 完成 `fe99fbba` | 修前 log 的 HEAD、產品及測試 SHA-256 與 Git 物件相符；新增測試在本次定向執行中通過。 |
| 保留既有測試名稱、斷言及範圍 | 完成 `fe99fbba` | `dispatch.rs` 本輪僅新增 73 行；鎖檔僅新增三筆。原 YAML 重設與 `conflict=true` 測試通過。 |
| finding 對照與驗收 SHA | 完成 `fe99fbba` | 實作者回報列有處置、commit 及驗收結果；紅綠燈檔案雜湊已與 commit 核對。 |
| YAML 原名例外、執行期 owner 衝突及 COM 保留 | 部分完成 | 指定反例、原名重設及 COM 保留測試通過；registry 換手後仍會錯誤豁免另一位執行期 owner，見 B。實作者未列入 SPEC-GAPS。 |
| 已裁決結案的舊證據項目 | 完成 `fe99fbba` | 未重新要求 V051-282d713-2、V051-a4970e8-1 的舊紅燈。 |

本次在指定的 `CARGO_TARGET_DIR` 執行 `cargo test -p sw-daemon --features test-fakes --test dispatch issue281_ -- --test-threads=1`：**25 passed**。工作樹維持乾淨。未執行全套 pytest、Docker、bundle、Windows 原生或硬體測試；實作者所列 Windows 原生 collect-only 仍待執行。

## B 新發現

1. **V051-fe99fbb-1 [High]** [session_manager.rs:1106](crates/sw-core/src/session_manager.rs:1106) — YAML 原名例外只比對「是否有任一 YAML session 原本配置此名稱」，沒有核對 **registry 的實際 owner 是否就是該 YAML session**。因此名稱換手後，仍可能豁免另一位 session 的執行期 claim。

   具體情境：YAML COM0 原名 `foo`，COM1 原名 `other`，另有 dynamic COM2。依序執行：

   1. COM0 `alias.set("bar")`，再 `alias.unassign("foo")`。
   2. COM1 `alias.set("foo")`，使 registry 的 `foo` 指向 COM1；再將 COM1 設為 `other-new`。YAML 路徑只新增新列，因此 `foo` 列仍由 COM1 持有。
   3. COM2 `alias.set("foo")`。

   依裁決，第三步應因 registry 由另一個 session 持有而回 `INVALID_ARGS`。依程式路徑靜態推導，本輪新增的 `configured_yaml_alias` 仍使 COM0 的 `foo` 匹配，因而跳過 COM1 的 registry 衝突檢查，回 `ok=true` 並記錄衝突。這個反例**尚未實跑**；在 `0df26a11`，COM0 與 COM1 的目前 alias 都不是 `foo`，不會觸發該例外。

   **修法：**將 YAML 原名例外綁定到 registry 中實際持有該名稱的 YAML session；registry 已由其他 session 取得時，仍拒絕執行期衝突。新增上述換手序列的回歸測試，確認 COM2 得到 `INVALID_ARGS` 且 registry 不變，同時保留現有 YAML 原名重設測試。

## 既有碼待辦（不計入結論）

無。

## 對裁決的異議（不計入結論）

無。

結論：需修正