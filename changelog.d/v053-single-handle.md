---
type: fix
scope: session
---

修正開埠還沒完成時拔除或重插裝置，session 停在錯誤狀態的問題：同一塊板同一時間只會有一個 handle。只影響 Rust daemon；Python 0.4.x 不變。

- **開埠在途時拔除**：0.5.2 會先把 session 改成 `DETACHED`、忽略拔除，插回後又送出第二次開埠。第二次開埠會被保管帳本擋下，但 session 可能顯示 `DETACHED` 而 handle 仍開著，或插回後不再接回。現在在途的開埠結算之前不改狀態、不另開；結算後 handle 立即關閉，收斂為 `DETACHED`＋`DEVICE_REMOVED`。
- **拔除後又插回**：等舊 handle 確認關閉後，以目前的路徑重新 attach 一次。
- **`last_error`**：沒有開埠在途的 `DETACHED` session 收到拔除時改為 `DEVICE_REMOVED`（與 Python 相同）；契約標為終局的錯誤（例如 `RECOVERY_TIMEOUT`）保留。
- `docs/serialwrap-spec.md` 的狀態機章節與 `contracts/behavior_changes.yaml` 的 BC-40 補上上述規則（revision 65→66）。
- **session 收斂（BC-45）**：每個在途工作結束時都經同一個結算處理，session 不再停在沒有人推進的 `ATTACHING`／`RECOVERING`。設計與驗證範圍見 `docs/session-convergence.md`，以 actor 與 manager 兩層的有界窮舉驗證。
  - `READY`／`ATTACHED` 一般拔除的排空期間插回：排空結束後以最新路徑重新 attach 一次（0.5.2 與 Python 會停在 `DETACHED`、插著卻不接）。
  - 等待中的 `device.attach`／`session.attach` 被 clear、shutdown、`recover --force` 接手時回 `SESSION_RECOVERING`，不再等不到回覆。
  - 停止已逾時或關閉未確認時，release、clear、bind 的等待者立即回覆，不再等到 RPC 逾時（daemon 停止序的 shutdown 照舊以期限判定未排空）。
  - clear、`recover --force`、`session.attach` 撞上排空中的舊 handle 或收尾中的作業時，結算後接回，不再停在 0 handle 的 `ATTACHING`。
  - 改指後不自動開新路徑的規則（issue 384）延伸到被取消開埠的結算期間與 manager 的 clear。
  - BC-34 H9：板子改歸宣告的 target 後，原動態 session 的 `last_error` 改為 `DEVICE_REMOVED`。
- `contracts/behavior_changes.yaml` 登記 BC-45（revision 71→72）。
