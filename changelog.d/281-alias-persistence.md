---
type: fix
scope: alias
---

修正 Rust dynamic／pin session 的自訂 alias 在 daemon 重啟後遺失，以及 `alias assign --by-id` 不會立即生效的問題。by-id alias 優先於 session alias 與自動 alias；有效名稱跨重啟和 pin template 切換保留，`alias list` 顯示有效狀態與衝突。YAML `targets` 行為不變。

延伸修正 issue 281 alias 持久化的名稱衝突與即時解析：保留離線 registry claim、避免 alias 遮蔽其他 session 的 COM／session ID、序列化 alias 更新，並讓 `alias.unassign` 立即更新線上 session。`alias.list` schema 同時接受既有 Python 與 Rust 輸出。

補強 alias 操作的提交重驗與 selector 唯一性：同名執行期並行設定只有一方成功；dynamic session 對 YAML 原始配置名稱呼叫 `alias.set` 維持基線成功行為，只有原配置的 YAML target 仍是 registry owner 時才適用此例外，並以自動名稱供 dynamic session 使用、標記 `conflict=true`。YAML target 執行期改設的新 alias，或原名稱已由其他 session 接手，仍依 registry owner 衝突回 `INVALID_ARGS`。由另一個 runtime session 持有的名稱也回既有 `INVALID_ARGS`。COM 與 session ID 形狀的 alias 一律拒絕，舊登錄資料在載入時停用；解除名稱若等於原自動名稱不會復活。`alias.unassign` 的 Rust 交錯錯誤也同步登錄既有錯誤碼與 RPC 契約。
