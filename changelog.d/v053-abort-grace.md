---
type: fix
scope: event-engine
---

關機時，事件 handler 逾時被終止後，等待行程回收的寬限由 100 毫秒改為最多 3 秒，回收完就立即返回。主機忙碌時回收常超過 100 毫秒，原本 handler 已經終止，daemon 仍回報未收斂並以 1 結束（systemd 會記為失敗）。超過 3 秒仍未回收時照舊回報。
