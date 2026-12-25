---
type: fix
scope: arbiter
---

人機仲裁閘門不再因 human 輸出中的 prompt 樣式行提早打開（issue 415，BC-27 擴充）：例如 `cat` 一份含 `root@t:/# ls` 的 log 時，0.5.2 在該批 RX 發布當下就結案、放行排隊中的 agent 命令；0.5.3 起最後一條在途 human 行的 prompt 候選改為結案觀察，自最近一批 RX 起靜置滿 Q，或自首個足夠的候選起滿飢餓上限 C，才結案（Q、C 與 agent `line` 命令的 BC-30 同一組，依 session 的 UART 設定；115200 bps 時 Q 約 56 ms，C 為 max(500 ms, 2Q)）。

- **重新分類**：觀察期間每批 RX 都重算靜置起點並以同一個分類器重新分類；`cat` 持續輸出、短於 C 時，閘門等到真正的 prompt 靜置滿 Q 才開。C 的起點不重設。
- **多行**：一次送多行時，最後一條以外的行仍在候選當下關閉，只有最後一條要觀察。
- **pending_human**：BC-22 `pending_human` 以同一時機結清，`PromptSettled` 的事件時間是到期時刻，處理延遲不改變它與 agent 命令完成判定的先後。
- **半行**：issue 264 的 200 ms 判定仍從採用的 prompt 發布時刻起算，開閘取兩者較晚者（低鮑率 Q 長於 200 ms 時在 prompt＋Q）。
- **期限**：觀察期間閘門維持關閉、不算卡住、不判到期；原期限落在觀察期內的命令延到結案或重新分類的時刻處理。沿用既有的 `HumanGateExpiry` 計時器（清單至多一筆），沒有在途 human 行也沒有 `pending_human` 時 RX 路徑不多做事。
- **收斂**：連線結束或換連線時觀察一起作廢；recover、clear、release、拔除、開機 banner 都清掉 human 行的觀察。
- **刻意的代價**：human 命令結束後，排隊中的 agent 命令多等 Q；human 的輸出持續時多等到 C。
- **仍做不到**：樣式行之後停頓超過 Q，或輸出連續超過 C，閘門仍可能提早打開。prompt 之後 Q 之內就重新顯示先打好的內容（即使隨後擦掉），或換行後出現未完成的行時，真的 prompt 不再是候選，不走 issue 264 的 200 ms 判定（0.5.2 只有同一批發布時如此）：human 在這個 prompt 上按 Enter 時照常開新行，閘門等新命令之後的 prompt；human 以 Ctrl-U 清行、板端回顯把畫面還原成 prompt 時自回顯起靜置 Q 開閘（重新分類之後才送出、不含 Enter 的其他按鍵一律算 prompt 上的半行，例如以退格刪除或按 `q` 離開 `less`）；都沒有時等 W 到期回 `SESSION_BUSY`。這些內容與 prompt 同一批發布時，human 在該 prompt 上按 Enter 的回顯整行仍會被當成候選，閘門在回顯之後靜置滿 Q 打開（0.5.2 在回顯當下），agent 命令可能在新命令執行中送出。
