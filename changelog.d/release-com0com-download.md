---
type: fix
scope: release
---

沒有 RC 直接發布時，Windows 安裝包會因 com0com 上游檔的雜湊不符而建不起來：SourceForge 對 PowerShell 的下載回傳 HTML 下載頁，不是 zip。改用 `curl.exe` 下載（含重試與逾時），並先確認回應是 zip 再驗證雜湊；核准的雜湊與驗證方式不變。
