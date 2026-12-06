---
type: fix
scope: command
---

Rust BC-22 完成判定、stdout 裁切與 prompt evidence 學習全面分離，涵蓋日常使用情境與行首來源防線（issue 294）：

- **靜置觀察期**：一般 profile-prompt agent `line` 命令的 prompt 只是候選，須在命令 TX 送完或最後一次非空 raw RX／資料發布（取較晚者）之後再靜置 Q 才完成；Q 為 `50 ms + 64 個字元時間`（`Q_ns = 50_000_000 + floor(64 × 每字元位元數 × 1_000_000_000 / 鮑率)`，飽和運算），依各連線世代 session 的 UART profile 計算一次，8N1 於 115200／38400／9600 為 55,555,555／66,666,666／116,666,666 ns。`background`、`completion_regex`、login／ready probe、self-test、recover、檔案傳輸、passthrough、interactive 與 reboot 不等待。50 ms 與 64 是擁有者同意試行的產品常數，不提供 profile／CLI／RPC／環境變數設定。
- **期限與中間候選**：命令期限與 Q 同時到達算期限到，期限當下只分類與擷取 partial；未滿 Q 但已有合格候選時回 `PROMPT_TIMEOUT`、`partial=true`、`recovery_action=NONE`，不送救援鍵、session 維持 `READY`，沒有候選仍走原 recovery；較短的 silence cutoff 不得提前結束觀察。無 human 訊號時，prompt 之後只有完整行的中間候選可在滿 Q 後以 `done`／`partial=true` 完成：已知字面只移除字面、後續行保留；只有 regex 時保留候選行與其後內容；不學 evidence。
- **採用前重驗**：line 命令採用前在同一臨界區重驗 RX 活動世代、視窗 revision、epoch、profile、human、raw 發布在途狀態、期限與這筆命令是否已中止；已讀到但尚未發布的 raw RX 不以舊快照採用，發布後依發布時間重新起算靜置；prompt evidence 只在判定通過重驗、實際採用時寫入，失效判定不學 evidence。命令已被 `command.cancel`、detach、release 或 stop 中止後，舊等待者越過 Q 或期限不再寫決策記號、不學 evidence、不改命令紀錄（沿用 TX fence 的授權失效訊號 `active_epoch` 失效與 op 已撤銷，等待者照原時機結束，前景槽釋放時機不變）；單純的停機凍結（停止序 `begin_shutdown` 只凍結 fence、不終止前景命令）不算中止，凍結之後、排空之前正常完成的命令照常寫決策記號（採用者並學 evidence，期限出口不學，與未中止相同）。human 輸入、detach、release、stop、list、cancel 在靜置等待期間不被阻塞（經真 Service／RPC 驗證），Q 在重新 attach 換 profile 後依新鮑率重算、檔案傳輸在產品 Q 下不等 Q 亦經真 Service／RPC 驗證。
- **已知限制**：`cat` 等輸出 prompt 樣式內容後停頓超過 Q 仍可能提早 `done`（`partial` 視候選種類；TX 之後的 RX 有遺失，或保留了未證明的命令樣式前綴時仍為 `true`），以 decision META 與 raw log 查證；現有 profile 的整數 `stop_bits` 無法表示 1.5 stop bits（YAML 載入時截斷，Q 用整數值計算，只見於 5 data bits 的少見設定）；Q 的常數僅依據一台 Windows 主機高負載下約 17.6 分鐘連續輸出（CP210x 於 115200、CH340 於 38400），CH340 於 115200、FTDI 與 Linux／WSL usbip 未量測，Windows 原生 COM 與實體 UART 時序待驗證。

- **完成與尾行裁切**：無 human、無 raw 半行時，優先以既有完整字面 evidence（echo 與無 echo 路徑皆支援同行 suffix 精確裁切，保留 NUL 與 prpl／Speedport prefix）或同 epoch 真實行首之完整 echo 前綴互證完成，其次為純符號短 prompt，最後採尾行非空 regex 啟發式（只觀測尚未換行的最後一行，zero-width 空匹配不為候選，須以 `[#$>%][ \t]*` 結尾且不以文字箭頭 `=>` 結尾，純 `=>` 加水平空白且完整覆蓋者除外）。行首匹配裁去尾行；非行首匹配（含只匹配結尾符號的 regex）仍可完成，保留整個尾行並設 `partial=true`。
- **echo 剝除與 TX 邊界 echo 假設**：分開「已證明真實行首來源的 echo 剝除」與「TX 邊界 echo 假設」（須同時滿足完整命令緊接換行、原始起點等於本命令 TX `from` 且不以清理後 index 0 代替、post-TX RX 未遺失、起點與命令窗口均無 human 訊號含跨 `clear()` 保留之 raw 半行）；兩者同時成立時只剝除一次，不重複剝除唯一一行恰等於命令的輸出。假設於成功與逾時 stdout 出口一致套用，但僅作 stdout 剝除，不建立行首證據、不學 evidence、不影響候選分類與 recovery 分流。**已知限制**：不回顯裝置輸出第一行恰等於命令，或 TX 後非同步資料恰等於命令時會被誤剝（與 Python 0.4.x 及先前 Rust 行為相同，須以 raw WAL 查證）。
- **兩種修剪與未證明內容**：僅遺失 TX 前前綴行首（`window_start <= from`）不可學習，但符合 TX 邊界假設者可剝除且不單獨設 `partial=true`；post-TX RX 遺失（`from < window_start`）則假設不成立、保留內容並設 `partial=true`。stdout 開頭保留未證明命令樣式內容（清理後才落於 index 0、clear／修剪後未證明帶前綴行、多次或混合折行、首行為命令真前綴的打斷 echo）時一律 `partial=true`。
- **prompt evidence 來源**：僅接受同 epoch READY probe 獨立 nonce 後重現之完整 prompt，或真實行首可證明、位於最近一次 evidence 重設後且 regex 從頭完整匹配（`matched.start == 0 && matched.end == literal.len()`）的完整 echo 前綴互證；符號 regex、`clear()`／修剪窗頭與截取 suffix 不得建立 evidence。
- **human 否決與過期逾時救援分流**：human 否決完成時只以已知完整 prompt 字面界定 stdout，否則保留未修剪全文。期限出口除既有 human／`Uncertain` 零救援外，因 epoch／profile 變更而過期無法提交時，依當下生效的 profile regex 重新檢查（不套用 TX 邊界假設）：仍有已證明行首之完整命令 echo 與其後 prompt 候選時回 `CompletionUncertain`（保留尾行、零救援），否則維持既有救援鍵流程。
- **raw log 完成判定記號（`command_prompt_decision` WAL META）**：一般 agent `line`／`background` 命令經 `echo_evaluator` 線性化採納完成快照後、離開 gate 與 RX 鎖且結果發布前，以空 payload 寫入一次 `command_prompt_decision` META；具產品 Q 的 `line` 命令另記實際 `quiet_required_ns`、活動 anchor、decision monotonic 時刻、活動世代、尾端／中間候選位置及 `completed`／`deadline` 結算點，期限優先採納未滿 Q 候選時保留 `quiet_not_reached` 原因（catalog revision 11）。META 既有 `method`（`exact_literal`／`mutual_echo`／`regex_tail`）、`heuristic`、`boundary_proven`、`reasons`、epoch／revision、snapshot 與候選／裁切座標、WAL 查證範圍及 `partial` 不含 prompt、stdout、命令或秘密；寫出前於產品層與 `WalWriter::append` 檢查跨欄位與規則一致性，違規時透過既有 WAL 健康／loss 機制回報。stale 提案、無候選路徑與已中止的命令不寫決策記號，晚到 RX 不回填已提交 snapshot；期限分類記號的 `decision_kind=deadline` 不改 `command.get` 的 error／partial 結果，也不更動 mirror 或 Python 基線。

- 更新中英操作文件及完成規則、WAL 查證與限制；新增實機回歸案例 `f1-prompt-cwd-change-completes`，實體 UART 驗證待擁有者安排。
- 修正實機回歸案例對原 cwd 的還原：保留目錄名稱尾端的空白與 tab，並精確驗證還原結果。
- 登錄實機回歸案例 `f1-prompt-cwd-change-completes` 至驗收案例清單（`necessity: conditional`、不入切片分母、BLOCKED-OWNER）；cases revision 前進至 2026-12-06.1，Slice 2.1～2.4 以 OD-76 追加 revision advance，分母維持 48／93／154／187。
