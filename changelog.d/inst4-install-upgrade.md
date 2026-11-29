---
type: fix
scope: install-upgrade
---

Windows 本機管理動作統一解析 endpoint；setup 在內建 TCP 埠不可用時自動選用並保存可用埠，且以 singleton lock 區分未回應與未執行的 daemon。daemon 執行期 bind 失敗會提供 Windows 保留埠診斷。更新、回滾與監管模式切換保留設定的 `socket_path`。

自動選埠的 config 寫入納入安裝交易，supervisor 查詢、切換或健康檢查失敗時還原原始狀態；若安裝前沒有 `config.yaml`，失敗回復會移除交易新建的檔案。寫回只接受可安全編輯的根 block mapping 或獨立空 `{}`；非空根 flow mapping 會 fail closed 並提示手動設定。首次 bundle 安裝使用原始 YAML 格式保留註解，並對新選埠執行 health check。

中斷復原的 journal 綁定交易原本使用的 config 絕對路徑、存在狀態與最後交易內容及 POSIX owner/group/mode/mtime/ctime；路徑或 metadata 不符時保留 journal 並安全停止，不再以不含 ctime 的原始狀態比對授權覆寫。on-demand 交易啟動的 daemon 使用安裝根內的交易 config 快照，daemon 對快照的合法寫入不會改變 journal 綁定的正式 config；交易驗證要求正式 config 的 SHA-256 與 owner/group/mode/mtime/ctime 均與 journal 完全相同，任何差異都保留 journal 並安全停止，不再從時間戳推斷寫入來源。Rust daemon 啟動時若讀寫目標相同且 `socket_path` 已等於啟動 endpoint，也略過 config 重寫，保留原始 YAML 位元組與 metadata。回復既有 config 時使用 SHA-256 驗證的快照，保留原始 POSIX owner/group/mode。config 回復不保留 POSIX ACL 與延伸屬性；若有設定，回復後需重新套用。

更新安全檢查仍以 `SESSION_BUSY` 拒絕，但會列出所有忙碌 session、各自的原因與建議處置。bundle 內未列入 manifest 的 `__pycache__/*.pyc` 改列驗證警告；manifest 內檔案的修改或缺少及其他未宣告檔案仍會失敗。bundle Python 呼叫停用 bytecode 寫入。Windows setup、service start 與 daemon start 啟動的 daemon 不繼承呼叫端標準串流。Windows bundle setup/update 依當下的 HKCU User PATH 與登錄型別重新計算排序，把目前安裝 `bin` 排在 PATH 最前及舊 serialwrap 安裝之前；第一次實際調整前只記錄一次原始值與登錄型別於安裝根 `user-path-original.json`，發生調整時 setup 輸出調整及紀錄檔位置，並廣播 `WM_SETTINGCHANGE`。不改 System PATH、不刪除舊 exe。

User PATH 不再有版本交易快照或 pending 狀態；每次 setup/update 都從當下值重算，失敗時回報 `user_path_update_failed` 並提示重跑 setup，bundle 安裝保持完成。rollback 不修改 User PATH；需要還原時由使用者依安裝根 `user-path-original.json` 手動恢復原始值與登錄型別。未列入 manifest 的 bytecode 警告只涵蓋直接位於 `__pycache__` 的 `.pyc`，巢狀路徑仍判失敗。

User PATH 寫入或廣播失敗時，重試提示只提供可直接貼入 PowerShell 的單引號字面值命令；路徑中的五種 PowerShell 單引號字元（U+0027、U+2018、U+2019、U+201A、U+201B）都以相同字元成對跳脫，並另起一行原樣列出完整安裝路徑，避免特殊字元被 shell 解讀或舊 PATH 遮蔽重試入口。
