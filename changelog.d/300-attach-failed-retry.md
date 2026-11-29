---
type: fix
scope: sw-core
---
Rust 0.5.1 對裝置仍在清單中的 DETACHED `ATTACH_FAILED:FileNotFoundError` 沿用既有 reprobe 預算與退避最多自動重試 10 次；其他 attach 錯誤不取得重試資格，耗盡後提示人工 attach／recover。release、shutdown、拔除與 bind 會取消等待中或在途的重試；在途開埠的遲到 handle 先完成關閉，再回覆 release 或提交新 bind。
