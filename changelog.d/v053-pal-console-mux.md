---
type: change
scope: sw-pal
---
補上 Windows console mux 的錯誤 handle、重複登記、錯誤槽位、移除收尾、TCP 資料與喚醒事件測試；com0com 僅測不開埠的 handle 拒絕路徑。
測試獨立於產品來源檔，保留原有 Windows backend 無 panic 哨兵及所有結果斷言。
