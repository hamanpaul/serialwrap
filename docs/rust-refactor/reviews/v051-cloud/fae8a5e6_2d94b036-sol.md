> 審查者：codex gpt-6.1-terra xhigh（擁有者 2026-11-23 指定）

## A 前輪 finding 核對

| 編號 | 原嚴重度 | 狀態 | 累計未修輪數 | 說明 |
|---|---|---|---:|---|
| V051-fae8a5e-1 | High | 未修 | 1 | `2d94b036` 已讓 `abc# ` 單一 snapshot 回 `Uncertain`，但前輪要求的**受控分段回歸**尚未補上。新測試只直接呼叫 evaluator，沒有驗證實際命令等待、後續 RX 與 timeout 行為；另有帶空白候選的缺陷，見 B-1。 |

## C 完整性核對

| 項目 | 狀態 | 證據 |
|---|---|---|
| 同行匹配與安全邊界 | 部分完成 | `fae8a5e6` 實作同行匹配，`2d94b036` 補 `abc# ` 保護；本次兩個定向單元測試皆通過，但帶空白的候選仍有 B-1，且缺前輪要求的分段回歸。 |
| L1.5、func-test bridge 與 fixture | 完成 `fae8a5e6`、`2d94b036` | 實作者最終工作樹紀錄為 L1.5 1 passed、bridge 1/1 PASS；[fixture](func-test/cases/brcm-01-login-flow.yaml:33) 與 rc.1 相同，regex 未錨定。本次未重跑黑箱。 |
| BC-22 契約 | 完成 `fae8a5e6` | [契約](contracts/behavior_changes.yaml:585) 加入 case ID 與指定句子；本次契約檢查 `ok=true`、0 findings。 |
| changelog fragment | 完成 `fae8a5e6`、`2d94b036` | [fragment](changelog.d/v051-rc2-bc22-same-line.md:1) 為 `fix`、`command`。 |
| 測試節點登記 | 完成 `2d94b036` | P7、S21、S22 Linux 集合登記兩個新節點，並依裁決更正 18 個舊 nodeid；未改 selector。 |

起點 `fae8a5e6` 的直接 parent 是 rc.1 的 `35d276bd`；目前 HEAD 為 `2d94b036`，工作樹乾淨。本次未跑完整 pytest、Docker 或 bundle 測試。

## B 新發現

**V051-2d94b03-1 [High]** [command_completion.rs:583](crates/sw-core/src/command_completion.rs:583) — 新增的英數前綴拒絕會讓部分有效的同行候選消失，進而觸發救援。

具體情境：regex 為 `(?m)[>#]\s*$`，完整 echo 後收到 `abc # `，沒有 human 訊號或既有 prompt evidence。新增判斷因 `abc ` 含英數而拒絕匹配；接著 `short_prompt_suffix_range` 取出的 suffix 是 ` # `，但 regex 從 suffix 的第二個字元才匹配，因此也拒絕。結果是 `Pending`，而非保留輸出的 `Uncertain`。若此時逾時，[op_runner.rs:1327](crates/sw-core/src/op_runner.rs:1327) 會走一般 recovery，可能送出設定的 Ctrl-C，而非 BC-22 對候選身分不明要求的零救援 partial。

**確切修法：**分開判斷「是否存在完成候選」與「是否足以安全完成及裁切」。英數前綴應禁止直接完成，但 regex 在同行尾端命中時仍須保留為不確定候選。補受控分段的正式呼叫路徑回歸，至少涵蓋 `abc# ` 與 `abc # `，核對完整 stdout、`PROMPT_TIMEOUT`、`partial=true`、零救援 TX 與 session 不降級；並保留 `/ # ` 成功案例。

## 既有碼待辦（不計入結論）

- `fae8a5e6` 的 `/ # ` 成功路徑從 `#` 起裁切，前面的 `/ ` 會留在 stdout；新增測試只檢查 `RESULT:kernel` 存在，未核對完整 stdout。
- 實作者的 P7 與 S21／S22 L1 實跑仍為 FAIL；其中 11 個失敗 ID 未在其 `fae8a5e6` 完整 selector 基線重跑中重現，尚待編排者分類。R-07 為已確認的版本與 tag 差異。

## 對裁決的異議（不計入結論）

無。

結論：需修正