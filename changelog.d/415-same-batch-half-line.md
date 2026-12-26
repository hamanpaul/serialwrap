---
type: fix
scope: arbiter
---

修正 prompt 與先打好的半行、或換行後未完成的 log 在同一批 RX 出現時，human 按 Enter 的回顯讓仲裁閘門提早打開（issue 415 後續）。同批與分批共用重新分類狀態：Enter 以本筆 TX 位置開新行，回顯整行不算新行候選，等新命令之後的 prompt 靜置滿 Q；Ctrl-U 的清行回顯恢復 prompt 後重新觀察。Ctrl-C 恢復登記 TX 邊界，邊界後出現 prompt 即結束半行、prompt 靜置 Q 開閘；其他不含 Enter／Ctrl-U 的按鍵（退格、方向鍵、`q`）維持半行，等待 Enter、Ctrl-U、Ctrl-C 後 prompt 或 W。

BC-22 pending 與閘門採用相同的分類記帳；快照等待同時納入 pending 的結清期限，避免多等一次輪詢。沒有 human 在途時不增加候選掃描；一般 `cat` 完整樣式行、`less` 單鍵退出與 issue 415 的 Q／C 機制維持既有行為。任意切分後的相鄰 RX 間隔小於 Q 時保證結果一致，間隔 ≥ Q 時閘門可能已開、已送命令無法撤回，不在保證內。
