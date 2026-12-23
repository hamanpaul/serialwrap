---
type: fix
scope: login
---

持續印 log 的 console 上，登入步驟的 prompt 被緊接的 log 蓋掉時不再必然逾時（issue 361，擁有者裁決 OD-121，Rust 0.5.2 起；Python 0.4.x 不變）。三條規則：(1) BC-31：prompt／login／password 的等待除了目前視窗，也逐一評估每次 RX 發布結束時的視窗狀態（最多保留 1024 次），prompt 與 log 分兩次收到時不再錯過（包括在初次 probe 期間就出現的 login 提示），所有範本適用；(2) BC-32：預設 `ready_probe` 的 READY 步，以恰好等於 `__READY__<nonce>` 的完整輸出行為錨，下一行以 prompt 開頭即成立，同一行後面可以接 log；(3) BC-33：session 停在 `ATTACHED`、失敗碼為 prompt／login 類逾時或 `PROMPT_UNAVAILABLE`，而 RX 一直不靜默時，滿 `max(30 秒, timeout_s)` 就自動重探，同一段連續失敗最多 3 次，計入 10 次總預算，其餘守門不變；human 行或半行在途、agent 的 interactive lease 未到期，或失敗碼為 `RX_FLOOD` 時不適用。回顯行、bootloader prompt 與 human 輸入那一行的剩餘文字都不會被新規則當成 prompt；nonce 判定、`last_error` 碼集合、console unlock 流程、出貨 profile 與 WAL 契約不變。已知限制：`prompt_regex` 有行尾錨點的範本（出貨 brcm、op3 與自訂 `…$`），prompt 與 log 在同一次收到、同一行時，READY 以外的步驟仍會逾時，靠自動重探恢復（prpl、Speedport 這類沒有行尾錨點的範本不受影響）；自動重探在 human 行或半行在途、或有未過期的 agent interactive lease 時不規劃也不送出；brcm／op3 範本的寬鬆 `prompt_regex` 可能在 log 行中段提早命中；READY 可能略早於真正的 prompt。`SERIALWRAP_LOG_LEVEL=DEBUG` 時，daemon stderr 會列出每個登入等待由哪條規則命中，不含 console 內容。
