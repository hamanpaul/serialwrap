---
type: change
scope: cli
---

Rust CLI 的 `serialwrap session recover` 在 RPC 回 `ok:true` 但 session 沒有進入 `READY` 時改回結束碼 2（issue 362，擁有者裁決 OD-117，0.5.2 起），讓只看結束碼的呼叫端能分辨 recover 是否成功。依序套用：`ok` 不是 `true` → 2（不變）；`session.platform == "passthrough"` 的所有 `ok:true` → 0；`recovered` 為布林 `false`、`action == "REATTACH"`、`released` 為布林 `true` → 2；其餘 `ok:true` → 0。欄位缺漏或型別不符視為不符合該列；endpoint 解析失敗與崩潰仍回 1。只改 CLI 結束碼，RPC 回應、stdout 與 stderr 逐位元組不變，其他子命令不受影響。同步更新 contract blackbox 的 4 處 Rust 側斷言（REPROBE `recovered:false` 改為 2，Python 側維持 0）、`docs/serialwrap-spec.md` SC-34、README 兩語段與 `docs/rust-refactor/stage2-release-install.md` 第 7 項；新增 `crates/sw-cli/tests/recover_exit.rs`。
