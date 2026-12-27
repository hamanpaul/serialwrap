---
type: fix
scope: console
---
修正 issue 280 的異板改綁：新板使用全新 hub 與獨立 RX 通道，避免舊 console 收到新板首批輸出。bind 最多等待兩秒確認舊 listener 與 clients 關閉，逾時警告後成功且清單仍可回應；查詢期間診斷換版時省略該次診斷。
