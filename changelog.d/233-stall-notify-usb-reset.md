---
type: feat
scope: recovery
---

Rust 0.5.3 新增 STALL 主動通知與明確 USB 重置（SC-43，issue 233）。

- Event Engine 支援 `session_event` 的 `transport_stall`／`transport_recovered`，沿用同一 matcher、dispatcher 與 handler 停用／逾時機制。同次 STALL 經重探及 daemon 重啟不重複，收到 RX 後才重新武裝；event list／test 與 RPC schema 同步支援。
- Linux 新增 `serialwrap device usb-reset --selector <COM> [--force]`，只在明確呼叫時由 PAL 解析與驗證拓樸、排空 UART、切換 USB authorized，等待 session 恢復並如實回報未恢復。忙碌或共用裝置須明確 force，權限不足零變更且提供確切 sudo 命令，不自行提權。
- Windows／非 USB／不可讀拓樸明確失敗，不猜 busid；不新增相依、不自動重置、不監看 kernel log。測試只寫臨時假 sysfs。Python 0.4.x 與 0.5.2 舊規則行為維持，0.5.2 不接受新種類。

回歸歸屬：T1～T8 由 Rust 假 UART／假時鐘／假 sysfs 與 Python schema 測試覆蓋；真實 USB 硬體重新列舉仍待擁有者受控驗證。
