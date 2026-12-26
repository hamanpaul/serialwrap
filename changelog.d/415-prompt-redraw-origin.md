---
type: fix
scope: arbiter
---

修正 issue 415 prompt 身分：human 行與 pending 共用原始 RX 中實際含 prompt 的最後重畫起點（行首、CR、CSI G／1G），避免 log 的 CR 丟棄已定下的半行保護，並讓真正重畫的新 prompt 重新等滿 200 ms。批次中途結清後一次附加與修剪剩餘 RX；依 E3 更正 G36 為最後 prompt 靜置滿 Q 放行，保留 G37；200 組切分性質測試維持組數並移除牆鐘 10 秒斷言。其他罕見 CSI 定位重畫列為已知限制。
