> 審查者：codex gpt-6.1-terra xhigh（擁有者 2026-11-23 指定）

## A 前輪 finding 核對

| 編號 | 原嚴重度 | 狀態 | 累計未修輪數 | 說明 |
|---|---|---|---:|---|
| V051-fae8a5e-1 | High | 已修 `813f0ba9` | 2 | 同行短 prompt 保護仍在。 |
| V051-2d94b03-1 | High | 已修 `813f0ba9` | 1 | 候選辨認與安全裁切仍分開。 |
| V051-ea09000-1 | High | 已修 `6f050937` | 1 | 行首 prefix 路徑保留；完整匹配另見下方未修項。 |
| V051-ea09000-2 | High | 已修 `6f050937` | 1 | BC-22 案例映射保留。 |
| V051-6f05093-1 | High | 已修 `f9879442` | 1 | 完整 suffix 優先路徑保留。 |
| V051-6f05093-2 | High | 已修 `f9879442` | 1 | 箭頭值分包與合包保護保留。 |
| V051-f987944-1 | High | 已修 `630cc199` | 1 | 合法 prpl cwd 箭頭矩陣存在，本輪定向測試通過。 |
| V051-f987944-2 | High | 已修 `9730f79b` | 2 | 前輪所列 HEAD、狀態、命令與 jobs 已補；其餘環境欄位見 V051-9730f79-3。 |
| V051-630cc19-1 | High | 已修 `66db3d93` | 1 | 貪婪箭頭修前紅燈可追溯；本輪對應定向測試通過。 |
| V051-630cc19-2 | High | 已修 `9730f79b` | 2 | 與 V051-f987944-2 為同一追溯缺口。 |
| V051-9730f79-1 | High | 未修 | 1 | 指定的 anchored 範例已補，但 `f611abed` 對其他符合方案 B 的完整匹配另加限制，見 B-1。 |
| V051-9730f79-2 | High | 未修 | 1 | stale evidence 斷言已補；逐列映射仍未交付，空匹配測試也無法證明未建立候選，見 B-2。 |
| V051-9730f79-3 | High | 已修 `f611abed` | 0 | 檢查的最終 command-exec、crate、workspace、Windows cross-check 與 clippy log 均包含指定 cargo 環境欄位及最終 HEAD。 |

## C 完整性核對

| 項目 | 狀態 | 證據 |
|---|---|---|
| 最後行觀測、候選分類、實際 match range 與安全裁切 | 部分完成 | `66db3d93` 保存 range；`f611abed` 的額外完整匹配限制不符合核准規則，見 B-1。 |
| suffix、echo 互證、同行與 prefix 優先序 | 部分完成 | 路徑順序存在；完整匹配及 RX 邊界仍有 B-1、B-3。 |
| 貪婪箭頭與合法 cwd 箭頭 | 完成 `66db3d93` | 有起點紅燈及分包、合包、cwd 矩陣；本輪定向測試通過。 |
| 歧義 timeout、零救援、READY | 完成 `66db3d93` | 箭頭矩陣涵蓋 silence、absolute deadline、partial、`PROMPT_TIMEOUT`、`NONE`、TX 與 READY。 |
| 同一 snapshot、evidence 與 human pending | 部分完成 | `54d44c15` 補 stale evidence 斷言；新增的 RX 行首證明有缺口，見 B-3。 |
| DESIGN 案例逐列映射與 ActorRig 斷言 | 部分完成 | 有 13 個 `bc22_prefix_` 節點，但未找到逐列映射；空匹配測試有假綠途徑，見 B-2。 |
| BC-22、coverage、案例、L1 與文件 | 完成 `66db3d93`、`9730f79b`、`54d44c15` | BC-22、文件與案例修訂存在；本輪新增兩個節點的 L1 差異為 add-only。 |
| 原 commit 處置與未完成事項回報 | 部分完成 | 實作者列出歷史保留、Windows、R-07、R-19／R-22 與 R12 限制；未記錄 B-1～B-3。 |
| 最終驗收與資源證據 | 完成 `f611abed` | 已核對指定最終 log 標頭；Windows COM 與原生 L1 明列待編排者驗收。Policy 的 R-07 失敗及 warnings 均有回報。 |

本次審查實跑 `bc22_prefix_`：**13 passed**，使用指定 target directory、heavy-slot 與 `CARGO_BUILD_JOBS=6`。未跑完整 pytest、Docker、bundle 或 Windows 原生測試。最終工作樹乾淨。執行環境未提供可核驗的模型識別，無法證明本次使用指定的 `gpt-6.1-terra xhigh`。

## B 新發現

1. **V051-f611abe-1 [High]** [command_completion.rs:604](crates/sw-core/src/command_completion.rs:604) — **完整匹配被加上裁決未授權的 regex 身分限制。**例如沒有 evidence，regex 為 `root@t:/#[ \t]*`，收到完整 echo `printf X\r\n`、輸出 `X\r\n` 與 `root@t:/# `。最後行的非空匹配從行首開始、匹配範圍沒有 `=>`，且符合尾端條件，方案 B 預期完成並回傳 `X`。但完整匹配會進入 `echo_prefix_full_match_is_identified`；regex 沒有 `^`，`anchored_literal_prompt_prefix` 回 `None`，結果為 Uncertain，最後 `PROMPT_TIMEOUT`。這是依程式路徑推導，現有新增測試只使用 anchored 字面 regex，未覆蓋此情境。

   **修法：**依核准的候選、尾端及 match 範圍箭頭規則處理完整匹配，保留既有 human／echo 安全邊界；補無 evidence 的未錨定與分組 regex ActorRig 正反例。

2. **V051-f611abe-2 [High]** [command_exec.rs:1087](crates/sw-core/tests/command_exec.rs:1087) — **DESIGN 逐列映射仍未交付，新增空匹配測試對「未建立候選」可能假綠。**此測試把 `timeout_recovery_keys` 設為空，輸出又以 `ordinary output` 結尾。若 [command_completion.rs:741](crates/sw-core/src/command_completion.rs:741) 的非空匹配防線失效，空 match 會形成候選，但因尾端不符而變成 Uncertain；測試觀察到的仍會是 running、無 evidence、`PROMPT_TIMEOUT`、`NONE` 和零救援，與目前斷言相同。實作者未將此測試缺口或逐列映射缺口列入 SPEC-GAPS。

   **修法：**建立 DESIGN 案例 1～35 對應測試及各列斷言的映射；讓空匹配案例能區分 Pending 與 Uncertain，例如設定並驗證無候選時的救援路徑，並確認移除非空防線時測試會失敗。

3. **V051-f611abe-3 [High]** [uart_bridge.rs:4059](crates/sw-core/src/uart_bridge.rs:4059) — **RX 視窗起點等於命令 offset 時，被當成已證明的行首，但裁切或 `clear()` 不保證前一個字元是換行。**例如目標先輸出未換行的 `noise`，之後視窗裁切恰好讓 `trimmed == from`；命令送出後目標不 echo，輸出卻以 `printf X\r\nX\r\nroot@t:/# ` 開始。真實串流的第一行是 `noiseprintf X`，不是完整 echo；新分支卻回傳空行首前綴，使 evaluator 可把 `printf X` 當 echo，並將它從 stdout 裁掉。這是依 RX 裁切與 evaluator 路徑推導的資料遺失情境，尚未以新增 rig 測試實跑。

   **修法：**只在能證明換行、epoch 起點或其他可信行界時回傳行首證據；對裁切／clear 後未知的前一字元保留未知狀態。補涵蓋未知行首、完整 echo 相似輸出及精確 stdout 的 ActorRig 測試。

## 既有碼待辦（不計入結論）

- 已放行的 `/ # ` 案例完成後，stdout 仍保留 `/ `。
- Windows COM 與原生 L1 待編排者驗收；R12 單次 timeout 原因未確定。

## 對裁決的異議（不計入結論）

無。

結論：需修正