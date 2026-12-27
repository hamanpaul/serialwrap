---
type: fix
scope: Windows console
---
依 issue 280 的 P7～P9，改綁裝置沿用既有斷線流程，清掉全部 console 與 primary，釋放舊 listener。固定埠設定依同次裝置掃描比對別名，歧義時不採用並說明原因；清單讀取不可變裝置診斷快照，不等待 hub，也不混入別塊板的端點。
