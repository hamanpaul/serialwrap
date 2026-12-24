---
type: fix
scope: console
---

console 由清理程序移除時，佇列中已收下的按鍵不再無記錄消失（issue 416，BC-28 擴充，只適用 Rust）。0.5.1、0.5.2 的 Rust daemon 在 `session.console_list` 順便清理失聯的 console（prune）或 hub 掃描回收沒有外部持有者的 console（reap）時，直接刪掉該 client 在 human TX lane 中還沒處理的佇列項目：不送出，也沒有 WARNING 或 WAL 紀錄。Python 基線不變。

- 改與正常斷線相同：佇列有項目時先結算再移除 client。仍是 raw owner 的照 raw 送出；已失去 ownership 的改走 line 路由，完整行交給命令佇列執行。每段只送出一次。
- 送不出去的（結算前遇到 BC-02 失效、裝置移除、release 或關機）記一筆 WARNING 與一筆 `console_input_rejected` WAL META，同一 client 的多筆合併為一筆。佇列結算後仍留在 line editor 的半行，移除時記一筆 `client_gone_fragment`；正常斷線與 `session.console_detach` 的延後移除同樣適用。
- 清理當下照常送出關閉 console 的指令；結算期間該 console 不出現在 `session.console_list`、不計入 `console_count`，`session.console_detach` 回 `CONSOLE_NOT_FOUND`（不因此關閉該 client 的 human lease，由結算完成後的 lease 刷新收尾）。再次清理不會重複送出或重複記錄。
- 佇列沒有項目時照原本立即移除，輸出與時序不變。
