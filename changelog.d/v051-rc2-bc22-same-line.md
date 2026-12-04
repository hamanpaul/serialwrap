---
type: fix
scope: command
---

Rust BC-22 完成判定、stdout 裁切與 prompt evidence 學習全面分離，涵蓋日常使用情境與行首來源防線（issue 294）：

- 一般 agent line 命令採用依 UART 設定計算的靜置時間，在判定完成前觀察接收與資料發布活動。
- 絕對期限到達時，已有合格尾端候選但未完成靜置的 line 命令保留部分輸出且不送救援鍵；較短的 silence cutoff 不得提前結束觀察。

- **完成與尾行裁切**：無 human、無 raw 半行時，優先以既有完整字面 evidence（echo 與無 echo 路徑皆支援同行 suffix 精確裁切，保留 NUL 與 prpl／Speedport prefix）或同 epoch 真實行首之完整 echo 前綴互證完成，其次為純符號短 prompt，最後採尾行非空 regex 啟發式（只觀測尚未換行的最後一行，zero-width 空匹配不為候選，須以 `[#$>%][ \t]*` 結尾且不以文字箭頭 `=>` 結尾，純 `=>` 加水平空白且完整覆蓋者除外）。行首匹配裁去尾行；非行首匹配（含只匹配結尾符號的 regex）仍可完成，保留整個尾行並設 `partial=true`。
- **echo 剝除與 TX 邊界 echo 假設**：分開「已證明真實行首來源的 echo 剝除」與「TX 邊界 echo 假設」（須同時滿足完整命令緊接換行、原始起點等於本命令 TX `from` 且不以清理後 index 0 代替、post-TX RX 未遺失、起點與命令窗口均無 human 訊號含跨 `clear()` 保留之 raw 半行）；兩者同時成立時只剝除一次，不重複剝除唯一一行恰等於命令的輸出。假設於成功與逾時 stdout 出口一致套用，但僅作 stdout 剝除，不建立行首證據、不學 evidence、不影響候選分類與 recovery 分流。**已知限制**：不回顯裝置輸出第一行恰等於命令，或 TX 後非同步資料恰等於命令時會被誤剝（與 Python 0.4.x 及先前 Rust 行為相同，須以 raw WAL 查證）。
- **兩種修剪與未證明內容**：僅遺失 TX 前前綴行首（`window_start <= from`）不可學習，但符合 TX 邊界假設者可剝除且不單獨設 `partial=true`；post-TX RX 遺失（`from < window_start`）則假設不成立、保留內容並設 `partial=true`。stdout 開頭保留未證明命令樣式內容（清理後才落於 index 0、clear／修剪後未證明帶前綴行、多次或混合折行、首行為命令真前綴的打斷 echo）時一律 `partial=true`。
- **prompt evidence 來源**：僅接受同 epoch READY probe 獨立 nonce 後重現之完整 prompt，或真實行首可證明、位於最近一次 evidence 重設後且 regex 從頭完整匹配（`matched.start == 0 && matched.end == literal.len()`）的完整 echo 前綴互證；符號 regex、`clear()`／修剪窗頭與截取 suffix 不得建立 evidence。
- **human 否決與過期逾時救援分流**：human 否決完成時只以已知完整 prompt 字面界定 stdout，否則保留未修剪全文。期限出口除既有 human／`Uncertain` 零救援外，因 epoch／profile 變更而過期無法提交時，依當下生效的 profile regex 重新檢查（不套用 TX 邊界假設）：仍有已證明行首之完整命令 echo 與其後 prompt 候選時回 `CompletionUncertain`（保留尾行、零救援），否則維持既有救援鍵流程。
- **raw log 完成判定記號（`command_prompt_decision` WAL META）**：一般 agent `line`／`background` 命令經 `echo_evaluator` 線性化採納完成快照後、離開 gate 與 RX 鎖且結果發布前，以空 payload 寫入一次 `command_prompt_decision` META（`contracts/wal_meta_events.schema.json` catalog revision 10），記錄 `method`（`exact_literal`／`mutual_echo`／`regex_tail`）、`heuristic`、`boundary_proven`、`reasons`（含 `tx_boundary_echo_assumed`：實際採用 TX 邊界 echo 假設剝除首行時必記該值且置 `heuristic=true, boundary_proven=false`，與 `mutual_echo` 及 `unknown_origin` 互斥）、`epoch`、`prompt_revision`、`snapshot_revision`、snapshot 絕對字元座標（`rx_from`／`rx_through`）、WAL 查證範圍（`(wal_after_seq, wal_through_seq]`）與清理後候選／裁切座標（`candidate_start`／`candidate_end`／`cut_start`）及 `partial`。寫出前於產品層（`op_runner` 與 `WalWriter::append`）檢查跨欄位關係（`rx_from <= rx_through`、`wal_after_seq <= wal_through_seq`、`candidate_start <= candidate_end`、`cut_start == null || cut_start == candidate_start`）與規則一致性，違規時拒絕寫入並透過既有 WAL 健康／loss 機制回報；絕不存 prompt 原文、stdout、命令原文或秘密；stale 提案與非成功終態不寫成功記號，晚到 RX 不擴張已提交範圍；不更動 mirror、RPC／`command.get` 欄位或 Python 基線。

- 更新中英操作文件及完成規則、WAL 查證與限制；新增實機回歸案例 `f1-prompt-cwd-change-completes`，實體 UART 驗證待擁有者安排。
- 修正實機回歸案例對原 cwd 的還原：保留目錄名稱尾端的空白與 tab，並精確驗證還原結果。

- 靜置時間公式、量測範圍、1.5 stop bits 限制及待完成的 decision META／發布交錯驗證已記錄於文件。
