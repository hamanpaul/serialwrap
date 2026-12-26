---
type: feat
scope: console
---
Rust 0.5.3 支援 config.yaml 的 windows.console_ports，依實體裝置 by_id 固定 loopback TCP console 埠。設定錯誤逐筆略過並由 doctor 指出；指定埠綁不到時退回隨機埠，session list 與 doctor 顯示原因。listener 跟隨 session 保留至移除或停止，Windows 使用獨占綁定，已接受的 console socket 以零 linger 關閉（可能 reset 並丟棄未送出輸出），以便立即重綁。Python 0.4.x 不變。
