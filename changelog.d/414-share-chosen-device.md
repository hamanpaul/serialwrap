---
type: fix
scope: share
---
選定 COM 之後、隔離 daemon 啟動之前換板，不再會開啟換上的那一塊：supervisor 把核准的裝置交給 daemon，daemon 建立守衛時就核對；不在場、換成別的板或讀不到核准內容都回 `SHARE_DEVICE_EXCLUDED`，不開埠也不公布連線碼（issue 414）。
