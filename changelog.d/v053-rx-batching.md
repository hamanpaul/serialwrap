---
type: perf
scope: core
---
接收板子輸出的 CPU 成本降低：WAL 一行直接組成、不再逐筆重建健康資訊；WAL 與 mirror 檔在連續接收時只各查一次路徑，每 50 ms 或一有異常就做完整檢查，外部刪檔照樣偵測得到；沒有人開 console 時，console 不再因為每一小段資料醒來，有人看時第一段立即顯示、後續 50 ms 內合併。WAL 與 mirror 的內容逐位元組不變。
