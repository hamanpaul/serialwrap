---
type: change
scope: command
---

Rust daemon 新增 human 行卡住時的非錯誤結果 SESSION_PENDING（BC-27，issue 364，0.5.2 起；Python 0.4.x 不變）：human 行在途，且距最後一次 human TX 已達 10 秒時，新送到的受管 agent 命令不執行、不排隊，`command.submit` 立即回 `ok:true`、`status:"pending_human"`，並附 `detail={"reason":"human_line_stuck","idle_s":<秒>,"recommended_action":"resolve_human_line"}`；命令紀錄同樣以 `pending_human` 結束（終態、零 TX、不占佇列額度、不可取消），並寫一筆 WAL META `command_human_arbitration`（`outcome:"pending"`）。可信 human 來源、passthrough 與最後一次 human TX 不明時不算卡住；self-test、file.push、file.pull 照第一張回 `SESSION_BUSY`；`session.interactive_open` 在卡住時放行，且 human console 的 lease 可立即以 soft preempt 取得（`soft_preempted:true`，不受 60 秒 human 活躍視窗限制；沒有 human 行時 60 秒的保護照舊），讓 agent 以 lease 送按鍵排除，`interactive_send` 不重計閒置時間。已在等待的命令不受影響，照原本的期限結束。`serialwrap cmd submit` 收到 `pending_human` 時結束碼為 2。`contracts/rpc_schema.json` 的 CommandRecord `status` 新增 `pending_human`，`command.submit` 結果新增選填 `detail`；func-test、regression 與延遲量測工具的終態集合同步加入 `pending_human`。
