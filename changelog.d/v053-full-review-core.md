---
type: fix
scope: session
---

修正 0.5.3 整包審查（session 狀態機）找到的問題。只影響 Rust daemon；Python 0.4.x 不變。

- **登入 run 的等待者恰好回覆一次（BC-47）**：ATTACHED 的自動重探進行中下 `session recover`（不帶 `--force`）或 `session attach`，自動重探以 READY 結束時，0.5.2 會在 READY 上另起一次 probe 並丟棄其結果，兩個 RPC 永遠收不到回覆、`login_run` 一直殘留；之後 `self-test` 一直回 `SESSION_BUSY`、命令逾時後不再自動重探、停在 bootloader 時不再鎖定、`--allow-attached` 救援 lease 回 `SESSION_INTERACTIVE_BUSY`，要 clear、`recover --force` 或拔插才會恢復。現在直接以目前狀態回覆，不再送 probe。登入結束時 session 已離開 ATTACHED／ATTACHING 的其他情況同樣取走 run、回覆等待者。
