---
type: change
scope: docs
---
PR 改到 `docs/**` 時，CI 會用 GitHub Pages 的同一個建置工具試建文件網站；建置失敗或超過 4 分鐘建不完就判失敗，不再等到合併後才發現線上頁面停在舊版。
