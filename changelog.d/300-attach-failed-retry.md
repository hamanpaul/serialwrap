---
type: fix
scope: sw-core
---
Rust 0.5.1 對裝置仍在清單中的 DETACHED `ATTACH_FAILED:FileNotFoundError` 沿用既有 reprobe 預算與退避最多自動重試 10 次；其他 attach 錯誤不取得重試資格，耗盡後提示人工 attach／recover。release、shutdown、拔除與 bind 會取消等待中或在途的重試；在途開埠的遲到 handle 先完成關閉，再回覆 release 或提交新 bind。人工 attach 在自動重試開埠在途時可重置預算，但保留該作業身分到終態；關閉屏障拒絕後以重置後的預算恢復可重試狀態。
