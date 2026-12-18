---
type: refactor
scope: command
---

Rust 命令完成判定把散在 `CompletionEvaluator` 的 prompt 候選判斷抽成不依賴時鐘、I/O 與 rig 狀態的純函式分類器（行為不變），並新增 `crates/sw-core/tests/i363_364_guards.rs` 的 6 支守門測試，為 issue 363 與 issue 364 的後續批次鎖住現行行為。
