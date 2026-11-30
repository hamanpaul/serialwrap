---
type: fix
scope: sw-core
---
passthrough 靜默升為 READY 時沿用共用 reprobe 重置，避免前一輪已耗盡的自動重試預算阻止後續斷線恢復。
