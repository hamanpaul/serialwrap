---
type: fix
scope: arbiter
---

修正 issue 415 同批候選與分塊邊界：中間 prompt 後的持續 log 即使每批都停在未完成行，也在首批＋C 放行；不足期間先靜置滿 Q 則等待新候選。同批新 prompt 隨後接半行仍以該批重新起算 C，重掃舊 prompt 的普通文字不重新起算。Ctrl-U 回顯後接完整 log 時，human 行與 BC-22 pending 同時在 Q 結清；未完成 log 共用同一套 Q／C 判定。
