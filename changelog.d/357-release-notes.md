---
type: change
scope: release
---

發布流程的 GitHub Release 頁面內容改由腳本產生，不再使用 `gh release create --generate-notes`（issue 357）。新增 `scripts/rust/release_notes.py`（只用標準函式庫、不連網、不呼叫 `gh`）：正式版 `vX.Y.Z` 的頁面內容取自 `CHANGELOG.md` 對應版本的 dated 段落，之後附固定的安裝說明連結；RC 的頁面內容取自 git 中該 tag 的 `changelog.d/`，含「相對上一個 RC 的變更」與「相對上一個正式版的變更摘要」，第一個 RC 明寫是第一個，再接既有試裝說明。

正式 tag 對應的版本在 `CHANGELOG.md` 沒有 dated 段落、段落是空的、`changelog.d/` 還有未收斂的 fragment，或內容超過 GitHub 的 125000 字元上限時，產生步驟在建立 Release 之前失敗並說明原因與修正指令，不再發布沒有變更說明的正式版。「從 RC 轉正」（`promote-rc-assets`）與「沒有 RC 直接發布」（`publish`）使用逐字相同的產生步驟，內容與失敗條件一致；`publish_rc_assets.sh` 改以產生的內容建立 RC 頁面。資產清單、檔名、`SHA256SUMS`、promote guard 放行範圍與各 job 的觸發條件不變。發布程序見 `docs/rust-refactor/procedures/release-notes.md`。
