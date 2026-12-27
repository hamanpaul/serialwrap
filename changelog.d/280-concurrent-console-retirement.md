---
type: fix
scope: console
---
修正並行改綁時等待錯誤 hub 的問題；每次改綁依實際退役的 hub 回條等候關閉，後續重新綁回相同固定埠共用原始兩秒期限。替代 hub 的 mux 或執行緒建立失敗後保留重建狀態，下次 attach 可恢復 console（issue 280）。
