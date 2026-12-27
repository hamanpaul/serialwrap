---
type: feat
scope: release
---
發行 bundle 納入分享用執行檔（issue 414）：Windows 為 `serialwrap-share.exe`、Linux 為 `serialwrap-share-client`，放在 `versions/<版本>/bin/`，不連進兩支主執行檔。`release-manifest.json` 新增選用的 `components.share`，Windows 另記錄隧道程式 cloudflared 的固定版本、下載位址與 SHA-256；bundle 本身不含 cloudflared。授權清單涵蓋分享用執行檔的相依，發行檔沒附授權全文的套件改用已核對版本與摘要的補充檔。分享用執行檔另列體積，不計入主執行檔上限。
