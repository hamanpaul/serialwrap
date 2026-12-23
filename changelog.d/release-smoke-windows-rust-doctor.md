---
type: fix
scope: release
---

Windows bundle 的發布 smoke 改依 `release-manifest.json` 記載的 daemon 實作核對 `doctor`：Python daemon 才要求 `pyserial`，Rust daemon 要求不列出，實作不明就失敗。原本一律要求 `pyserial`，使 Rust daemon 的 bundle 在上傳前被擋下（v0.5.2 首次遇到）。
