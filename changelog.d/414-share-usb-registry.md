---
type: fix
scope: share
---
設定了 `exclude_usb` 而讀不到 USB 登錄時，`serialwrap share` 會說明是登錄讀不到，不再說成這個 COM 沒有 USB 身分；規則要比對的序號或位置讀不到時改為拒絕分享，不再當成沒有命中規則。只有部分裝置讀不到時，其他可以分享的 COM 照樣列出（issue 414）。
