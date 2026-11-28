---
type: fix
scope: session
---

issue 267（BC-21）：Rust session 對目前 bridge epoch 的非空原始 RX 與已確認 TX 增加零副作用的條件式 `transport_health`。reader 在 WAL／observer 前記錄 RX；RX 靜默滿 60 秒與有效 TX 完成後再滿 10 秒仍無 RX 是兩個獨立條件，兩者齊備才顯示 `stall_suspected`。`CREDENTIALS_UNRESOLVED` 等帳密終態、state、detail 與重探資料保持不變；沒有較高優先分類時，self-test 疑似停流回 `TRANSPORT_STALL`／`check_host_transport`，不送 probe。診斷固定 `corroboration=not_collected`，RX 恢復、bridge 更換或離開監測狀態即清並於重入從新證據累積，不包含 kernel 佐證、通知或自動 USB 復原。
