---
type: perf
scope: release
---
發布執行檔改用 fat LTO、分 crate 最佳化等級、ICF 與 RELR 連結，並讓同一 commit 的正式建置逐位元組可重現；`panic` 維持 `unwind`。設定與量測見 `docs/rust-link-size.md`。
