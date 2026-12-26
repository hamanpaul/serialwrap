---
type: fix
scope: arbiter
---

修正 issue 415 RX 仲裁：human 行與 pending_human 依換行逐段附加與重判，每段只看至該段末端並沿用原批次時刻，補完舊 log 後立即開始下一行也能正確重啟 C。prompt 身分與 Q／C 採用資格分開保存，less 按 q 後資格切換不再重設半行的 200 ms；W 後重判失去期限時，done_at 記錄實際結束觀察的時刻。沒有 human 行與 pending 時保留不切段的路徑。
