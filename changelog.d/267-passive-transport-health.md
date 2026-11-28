---
type: fix
scope: session
---

issue 267（BC-21）：Rust session 對目前 bridge epoch 的非空原始 RX 與已確認 TX 增加零副作用的條件式 `transport_health`。靜默滿 60 秒顯示 `rx_quiet`；有效 TX 完成後再滿 10 秒仍無 RX 才顯示 `stall_suspected`。`CREDENTIALS_UNRESOLVED` 等帳密終態、state、detail 與重探資料保持不變；self-test 疑似時改回 `TRANSPORT_STALL`／`check_host_transport`，不送 probe。診斷固定 `corroboration=not_collected`，RX 恢復或 bridge 更換即清除，不包含 kernel 佐證、通知或自動 USB 復原。
