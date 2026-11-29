> 審查者：codex gpt-6.1-terra xhigh（擁有者 2026-11-23 指定）

## A 前輪 finding 核對

| 編號 | 原嚴重度 | 狀態 | 累計未修輪數 | 說明 |
|---|---|---|---:|---|
| V051-ecaec38-1 | High | 已修 `f8bb312b` | 0 | 移除依 mtime／ctime 推斷 daemon 寫入來源的邏輯；正式 config 的內容與 metadata 必須和 journal 完全一致。外部同內容重寫的 on-demand 定向測試會要求保留 journal。 |
| V051-ecaec38-2 | High | 已修 `f8bb312b` | 0 | Rust daemon 讀寫同一路徑且 endpoint 相同時不重寫 YAML；真 daemon 測試與首次安裝黑箱紀錄涵蓋註解保留。 |
| V051-ecaec38-3 | High | 未修 | 1 | on-demand 的 daemon 快照已覆蓋 WAL 驗證失敗，但監管模式不使用該快照。回滾時若重啟的 Python daemon 合法重寫正式 config，後續仍因 ctime 不符而拒絕完成復原；見 B-3。 |

## C 完整性核對

| 項目 | 狀態 | 證據 |
|---|---|---|
| 修前重現 Windows PATH 與 L1.5 | 完成 `ecaec380` | `inst4-f8-red-prechange.log` 記錄起點 HEAD、檔案 hash、PATH 測試及 L1.5 的 `config_ownership_unknown`；Windows 原生未實跑。 |
| 查明 L1.5 ctime 與 journal | 完成 `ecaec380` | 同一紅燈紀錄列出 daemon 寫入後的 mtime／ctime 與 journal 原值不同；[Python daemon 寫入路徑](sw_core/daemon.py:111)會寫回 endpoint。 |
| A/B 根因及 Docker remote 判斷 | 部分完成 | 四個 BC07 Rust 定向案例有通過紀錄，但完整 A/B 未跑，無法確認 suite-level 根因；Docker remote 待編排者重跑。兩者已列入實作者 SPEC-GAPS。 |
| PATH JSON 精確比對 | 完成 `ecaec380` | 測試解析 JSON 後完整比較 `value`；Linux 定向測試與 Windows 交叉編譯有紀錄，沒有 Windows 原生結果。 |
| 合法 revert 與外部修改防護 | 部分完成 | `f8bb312b` 的 on-demand 回歸及 L1.5 黑箱通過；監管模式與原 config 不存在的復原仍有缺口，未列在實作者 SPEC-GAPS，見 B-2、B-3。 |
| 指定驗收 | 部分完成 | 實作者紀錄顯示 `sw-cli`、Windows target check、L1.5、policy、contracts、lock、error-code 檢查通過；指定 A/B 黑箱未跑，已列 SPEC-GAPS。本次獨立執行 `update_wal_unhealthy_reverts`，**1 passed**。 |
| 範圍與回報 | 完成 `f8bb312b` | 本輪一個 commit、六個檔案；回報列有問題對照與驗收。未修改 remote 程式。 |

## B 新發現

**V051-f8bb312-1 [High]** [rollback.rs:4276](crates/sw-cli/src/rollback.rs:4276) — 交易快照從 CLI 的環境解析來源，卻覆蓋 daemon 環境檔指定的 `SERIALWRAP_CONFIG`。例如 `OPI.env` 指向含 `windows.exclude_coms: [COM7]` 的 config，而 CLI 使用預設 config：升級前 daemon 依環境檔排除 COM7；升級後快照取自預設 config，daemon 不再收到排除設定，可能接管 COM7。環境檔是在 [load_daemon_env](crates/sw-cli/src/commands/daemon_cmd.rs:949) 載入的，但快照建立時沒有用其結果解析來源。  
**修法：**依 daemon 載入環境檔後的有效環境解析 config 來源，再建立隔離寫入機制；加入環境檔指定不同 config、含 COM 排除設定的升級與回滾回歸。

**V051-f8bb312-2 [High]** [rollback.rs:1010](crates/sw-cli/src/rollback.rs:1010) — 交易前正式 config 不存在時，合法回滾會被新的啟動後檢查拒絕。例如 on-demand daemon 正在執行，使用者先移除了 config，隨後升級失敗；復原依原始快照移除交易建立的 config，並以快照重啟舊 daemon。此時正式 config **仍不存在正是預期狀態**，但 `verify_daemon_start_config` 無條件回錯，留下 journal，無法完成回滾。  
**修法：**明確驗證 journal 記錄的「交易狀態為不存在」；僅在記錄與實際存在狀態不符時 fail closed。補上原 config 不存在、舊 daemon 需重啟的失敗回滾及外部新建 config 的拒絕測試。

**V051-f8bb312-3 [High]** [rollback.rs:2881](crates/sw-cli/src/rollback.rs:2881) — 本項要求合法 revert 能完成，但修正只隔離 on-demand 的 `spawn_daemon`；systemd 等監管模式直接由 service 啟動。具體情境：升級失敗後回滾到受 systemd 管理的 Python daemon，該 daemon 重寫正式 config 的相同 endpoint，使 ctime 改變；[verify_restored](crates/sw-cli/src/rollback.rs:4374) 接著拒絕該指紋，保留 journal，合法回滾無法完成。這是前輪 V051-ecaec38-3 的未修部分，也使本項 scope 未完成；實作者 SPEC-GAPS 未列此缺口。  
**修法：**讓監管模式的交易啟動與復原也具有可驗證的寫入隔離或等效來源保證，維持外部變更 fail closed；增加真正或等價 Python daemon 在監管模式重寫後回滾，以及外部修改交錯的回歸。

## 既有碼待辦（不計入結論）

- 完整 A/B suite-level 根因、Docker remote topology，以及起點即存在的 install lock timeout，待編排者在允許的環境追查。

## 對裁決的異議（不計入結論）

無。

本次未執行完整 pytest、Docker、bundle 或 Windows 原生測試；工作樹保持乾淨。

結論：需修正