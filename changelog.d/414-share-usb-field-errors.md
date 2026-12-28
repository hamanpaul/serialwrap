---
type: fix
scope: share
---
- 設有 `exclude_usb` 時，只有所選 COM 自己的身分、序號或位置讀不到，而且排除規則需要它，才會拒絕分享；別的 USB 裝置（例如印表機）讀不到不再影響已查明身分的 COM（issue 414）。
