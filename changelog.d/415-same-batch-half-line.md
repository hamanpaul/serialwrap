---
type: fix
scope: arbiter
---

修正 prompt 與先打好的半行、或換行後未完成的 log 在同一批 RX 出現時，human 按 Enter 的回顯讓仲裁閘門提早打開（issue 415 後續）。同批與分批共用重新分類狀態：Enter 以本筆 TX 位置開新行，回顯整行不算新行候選，等新命令之後的 prompt 靜置滿 Q；Ctrl-U 的清行回顯恢復 prompt 後重新觀察。其他不含 Enter 的按鍵維持 prompt 上的半行，等待 Enter、Ctrl-U 或 W。

BC-22 pending 與閘門採用相同的分類記帳；快照等待同時納入 pending 的結清期限，避免多等一次輪詢。沒有 human 在途時不增加候選掃描；一般 `cat` 完整樣式行、`less` 單鍵退出與 issue 415 的 Q／C 機制維持既有行為。隨機 RX 切分測試使用同一事件時刻；跨 Q／C 的規則歧義與晚於 C 的 Ctrl-U，列在 `docs/rust-refactor/reviews/v053-rx-round1.md` 的 SPEC-GAPS 待裁決。
