---
type: feat
scope: stage3
---

func-test 的 `cli.ndjson` 每列帶 op 脈絡與命令關聯欄位（Stage 3 機制設計 r4 D-PR2a，bridge 比較路徑的產生端）：呼叫前寫入 `op_id`、`parent_op_id`（parallel 子步驟為所屬 parallel 步驟）、`step_index`、`action`、`op_kind`（`cmd submit`／帶 `--cmd-id` 的 `cmd status`／其他帶 `--cmd-id` 的子命令，以固定對照表決定）、`cmd_ref`、`poll.key`／`poll.attempt` 與代入前的 `argv_template`；前導 `daemon status` 標 `__preamble__`、收尾 `daemon stop` 標 `__teardown__`。輪詢改由 runner 在呼叫點以 `PollSpec(key, attempt, until)` 宣告，6 個輪詢 handler 依 `_cli` 回傳的 `final` 離開迴圈。回應衍生的 `cmd_origin`（只在 `op_kind=submit` 的列）與 `poll.final` 由 `cli_run` 在逾時、空輸出或非 JSON、正常回應三個分支都於落盤前經 `annotate` 併入同一列，每次呼叫恰好一列；`annotate` 失敗時該列仍落盤並帶 `annotate_error`。各 handler 的成功、失敗與逾時判定不變，不帶新參數的呼叫落盤列與先前相同。
