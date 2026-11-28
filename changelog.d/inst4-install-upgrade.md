---
type: fix
scope: install-upgrade
---

Windows 本機管理動作統一解析 endpoint；setup 在內建 TCP 埠不可用時自動選用並保存可用埠，且以 singleton lock 區分未回應與未執行的 daemon。daemon 執行期 bind 失敗會提供 Windows 保留埠診斷。更新、回滾與監管模式切換保留設定的 `socket_path`。

自動選埠的 config 寫入納入安裝交易，supervisor 查詢、切換或健康檢查失敗時還原原始狀態；若安裝前沒有 `config.yaml`，失敗回復會移除交易新建的檔案。寫回只接受可安全編輯的根 block mapping 或獨立空 `{}`；非空根 flow mapping 會 fail closed 並提示手動設定。首次 bundle 安裝使用原始 YAML 格式保留註解，並對新選埠執行 health check。

中斷復原的 journal 綁定交易原本使用的 config 絕對路徑、存在狀態與最後交易內容及 POSIX owner/group/mode/mtime/ctime；路徑或 metadata 不符時保留 journal 並安全停止，不再以不含 ctime 的原始狀態比對授權覆寫。回復既有 config 時使用 SHA-256 驗證的快照，保留原始 POSIX owner/group/mode。config 回復不保留 POSIX ACL 與延伸屬性；若有設定，回復後需重新套用。

更新安全檢查仍以 `SESSION_BUSY` 拒絕，但會列出所有忙碌 session、各自的原因與建議處置。bundle 內未列入 manifest 的 `__pycache__/*.pyc` 改列驗證警告；manifest 內檔案的修改或缺少及其他未宣告檔案仍會失敗。bundle Python 呼叫停用 bytecode 寫入。Windows setup、service start 與 daemon start 啟動的 daemon 不繼承呼叫端標準串流。Windows bundle setup/update 會把目前安裝 `bin` 排到 HKCU User PATH 的舊 serialwrap 安裝之前，保存原值供 rollback 還原、廣播 `WM_SETTINGCHANGE`，並在 stderr 提醒重開終端與列出舊路徑；不改 System PATH、不刪除舊 exe。

User PATH 快照隨每個版本變更交易更新，PATH 寫入與 rollback 還原都在安裝鎖內執行。rollback 遇到交易後的使用者編輯時只移除本次加入的 bundle `bin`，保留其他新增或修改；`WM_SETTINGCHANGE` 廣播失敗會留下待重試狀態。未列入 manifest 的 bytecode 警告只涵蓋直接位於 `__pycache__` 的 `.pyc`，巢狀路徑仍判失敗。
