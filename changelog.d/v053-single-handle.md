---
type: fix
scope: session
---

修正開埠還沒完成時拔除或重插裝置，session 停在錯誤狀態的問題：同一塊板同一時間只會有一個 handle。只影響 Rust daemon；Python 0.4.x 不變。

- **開埠在途時拔除**：0.5.2 會先把 session 改成 `DETACHED`、忽略拔除，插回後又送出第二次開埠。第二次開埠會被保管帳本擋下，但 session 可能顯示 `DETACHED` 而 handle 仍開著，或插回後不再接回。現在在途的開埠結算之前不改狀態、不另開；結算後 handle 立即關閉，收斂為 `DETACHED`＋`DEVICE_REMOVED`。
- **拔除後又插回**：等舊 handle 確認關閉後，以目前的路徑重新 attach 一次。
- **`last_error`**：沒有開埠在途的 `DETACHED` session 收到拔除時改為 `DEVICE_REMOVED`（與 Python 相同）；契約標為終局的錯誤（例如 `RECOVERY_TIMEOUT`）保留。
- `docs/serialwrap-spec.md` 的狀態機章節與 `contracts/behavior_changes.yaml` 的 BC-40 補上上述規則（revision 65→66）。
