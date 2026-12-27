---
type: fix
scope: console
---
異板改綁先關閉舊裝置的 TCP listener 與 clients，再依新裝置固定埠重建，避免舊埠連到另一塊板。保留凍結案例名稱並以不同 client ID 驗證 clear 前後的連線。新增 console_port_endpoint 診斷，device release 或兩次 bind 都失敗時仍可判讀，SID 改名不漏告警；doctor 共用 daemon 的 RPC endpoint parser。Python 0.4.x 不變。
