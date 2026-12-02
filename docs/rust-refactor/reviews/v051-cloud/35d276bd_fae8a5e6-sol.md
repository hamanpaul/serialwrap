> 審查者：codex gpt-6.1-terra xhigh（擁有者 2026-11-23 指定）

## A 前輪 finding 核對

無。

## C 完整性核對

| 項目 | 狀態 | 證據 |
|---|---|---|
| 同行匹配與安全邊界 | 部分完成 | `fae8a5e6` 新增實作及單元測試；修前測試為 `Pending`、修後通過。既有 i294、i262、i271 定向測試分別為 98、1、6 項通過，但未錨定 regex 下的 #271 邊界仍有缺陷，見 B-1。 |
| L1.5、func-test bridge 與 fixture | 完成 `fae8a5e6` | 實作者執行紀錄顯示 L1.5 Rust 為 1 passed、bridge 為 1/1 PASS；[fixture](func-test/cases/brcm-01-login-flow.yaml:33) 仍使用未錨定 regex。本次未重跑這兩項。 |
| BC-22 契約 | 完成 `fae8a5e6` | [behavior_changes.yaml](contracts/behavior_changes.yaml:585) 加入 case ID 及指定句子；本次契約檢查 `ok=true`、0 findings。 |
| changelog fragment | 完成 `fae8a5e6` | [fragment](changelog.d/v051-rc2-bc22-same-line.md:1) 的 type 為 `fix`、scope 為 `command`。 |
| 新測試節點登記 | 部分完成 | 新 cargo node 尚未進鎖檔；實作者已列為 SPEC-GAP，理由是既有 18 個 nodeid 錯誤使 add-only 工具拒絕更新。依指定規則，此缺項不另列 finding。 |

範圍內只有 `fae8a5e6` 一個提交，其直接 parent 為 rc.1 的 `35d276bd`；工作樹乾淨。完整 `sw-core` suite 本次依指示未重跑；實作者後續重跑有兩項 timeout 失敗，該 gate 尚不能視為全綠。

## B 新發現

**V051-fae8a5e-1 [High]** [command_completion.rs:120](crates/sw-core/src/command_completion.rs:120) — 未錨定 regex 的新路徑把同行輸出的短符號尾端直接當作完成。例：regex 為 `(?m)[>#]\s*$`，命令 `printf abc` 已完整 echo，接著收到的 snapshot 暫時是 `printf abc\r\nabc# `；新增函式只檢查命中的 `# ` 是純符號，以及前綴不以 `=` 結尾，於是回 `Complete { stdout: "abc" }`。此時 `# ` 可能仍是命令輸出的一部分，真正 prompt 尚未到達；命令會提前結束並截去輸出。修前同一輸入會走短 prompt 歧義路徑，保留內容並回 partial。這違反本項要求的 #271「無換行輸出加 prompt 情境結果不變」。

確切修法：將未錨定匹配作為**候選**，區分 `/ # ` 這類符合裁決的純符號 prompt 行與 `abc# ` 這類含輸出字元的同行短 suffix；後者維持 `Uncertain`／partial，不得直接完成或裁切。補上未錨定 regex 的受控分段回歸，斷言 `abc# ` 不提前完成且完整保留輸出，同時保留 `/ # ` 成功案例。

## 既有碼待辦（不計入結論）

- recover flush 競態與既有 18 個錯誤 nodeid 由其他工作項處理。
- 完整 `sw-core` suite 的兩項 timeout 仍需編排者確認；定向重跑通過不足以證明完整 gate 已通過。

## 對裁決的異議（不計入結論）

無。

結論：需修正