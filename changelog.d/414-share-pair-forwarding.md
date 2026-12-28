---
type: fix
scope: share
---
Windows 測試執行腳本不再受外層殘留的 `WSLENV` 影響：分享測試的配對路徑一律轉成 Windows 路徑後送達，沒有配對時不轉送，其他轉送項目維持不變（issue 414）。
