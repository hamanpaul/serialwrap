---
type: fix
scope: session
---

修正開埠交接被取消之後 session 卡在 `RECOVERING`、所有操作回 `SESSION_RECOVERING` 的問題（issue 384），並補上 READY recover 期間的重探抑制（issue 353 第 1 項）與 self-test 期限補判。只影響 Rust daemon；Python 0.4.x 不變。

- **開埠交接（BC-40）**：開埠工作發現保管紀錄已被改指關閉時，0.5.0～0.5.2 讓 session 停在 `ATTACHING` 而沒有任何在途工作，隨後改指的事件建立一個永遠等不到結果的停止，session 停在 `RECOVERING`、期限到後 `drain_stalled`，`session.clear`、`session.recover --force`、`session.attach`、`device.release` 都無法結束（sticky 改指的取走前窗口實際重現）。停止流程改以明確的在途標記判斷「開埠在途」，不再由 `ATTACHING` 推定。被取消的開埠立即收斂為 `DETACHED`，等待中的 `session.attach`／`device.attach` 照 0.5.2 回覆；改指與取消不論先後，都收斂為契約規定的 `DETACHED`＋`DEVICE_REBOUND_REQUIRED`，同一次改指的新路徑不自動開埠。之後 `session.attach` 開新路徑一次；原路徑回來時以原路徑接回，拔除後重插照常接回。`DETACHED` 上的 attach RPC 等開埠結果時遇到改指，照一般停止等開埠結果、回 `SESSION_RECOVERING`，不在舊開埠在途時另開新路徑。開埠仍在途時照 0.5.2 等開埠結果。
- **recover 與重探（BC-41）**：READY 的 `session.recover` 等救援鍵之後的 prompt 時，自動重探不再起跑（不送換行、不清 RX 視窗），recover 不會再因為重探清掉 prompt 而誤判失敗。recover 結束後下一個 tick 照原本的條件重新評估重探。
- **self-test 補判（BC-42）**：`session.self_test` 的 marker 與 prompt 等待在期限到時，先以當下 RX 視窗內容再判一次，回應已在期限前進入視窗就判通過；真的沒有回應照舊逾時。開始時期限已過者照舊立即逾時。
- `docs/serialwrap-spec.md` 的狀態機與 recover／self-test 章節補上上述規則；`contracts/behavior_changes.yaml` revision 64→65。
