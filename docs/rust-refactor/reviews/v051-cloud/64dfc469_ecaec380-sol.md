> 審查者：codex gpt-6.1-terra xhigh（擁有者 2026-11-23 指定）

## A 前輪 finding 核對

無。

## C 完整性核對

| 項目 | 狀態 | 證據 |
|---|---|---|
| Windows PATH 測試重現與修正 | 完成 `ecaec380` | 修前 Linux 測試通過；修後改為解析 JSON 並完整比較 `value`。本次定向測試 1 passed。Windows 原生未實跑。 |
| L1.5 ctime 根因與修正 | 部分完成 | 修前重現 `config_ownership_unknown`，修後 L1.5 log 為 1 passed；但外部寫入歸屬與驗證失敗路徑仍有下述缺口。 |
| A/B 根因確認 | 部分完成 | 實作者以 4 個相關 Rust 測試確認所查 BC07 案例沒有成功啟動 daemon，但完整 A/B 未執行，suite-level 根因未確認。此缺項與 Docker 限制已列在實作者回報的 SPEC-GAPS／待編排事項。 |
| Docker remote 失敗判斷 | 完成 `ecaec380` 的範圍核對 | 本輪未改 remote 程式；目前證據不足以認定 hosted CI 偶發，已交編排者依 OD-108 重跑。 |
| 回歸與驗收 | 部分完成 | 修前／修後 log 含命令、HEAD 與檔案雜湊；完整 `sw-cli`、Windows target check、L1.5 與指定靜態檢查有通過紀錄。A/B 未執行已在回報說明；新回歸未涵蓋下述兩種啟動交錯及真正的驗證失敗出口。 |
| 不擴大範圍與回報 | 完成 `ecaec380` | diff 僅包含 rollback、兩個測試檔與 changelog；實作者已列問題對照與驗收結果。 |

本次另執行兩個隔離的 `mgmt_update` 定向測試，均為 1 passed；未執行完整 pytest、Docker、bundle 或 Windows 原生測試。工作樹保持乾淨。

## B 新發現

**V051-ecaec38-1 [High]** [rollback.rs:1002](crates/sw-cli/src/rollback.rs:1002) — 指紋更新不能證明變更來自交易自己的 daemon。具體而言，daemon 啟動期間，外部程序以相同內容重寫 config，或變更 xattr 後 daemon 再重寫相同內容；只要最終 SHA-256、uid、gid、mode 相同，而 mtime、ctime 都不同，[1044 行](crates/sw-cli/src/rollback.rs:1044)就把外部變更後的 ctime 寫進 journal。隨後驗證失敗並回復時，外部修改會被當成交易狀態接受，可能覆寫 config；這違反裁決要求的「只有交易自行寫入後記錄的 ctime 才能視為交易狀態」。新增測試只在 `stop_supervisor:before_effect` 中斷後竄改，沒有測啟動期間的交錯。**修法：**以可驗證的交易寫入來源及同步邊界記錄 daemon 寫入，不能僅憑時間戳變化推定來源；補上啟動期間外部同內容重寫與中繼資料變更的受控交錯測試，確認保留 journal、拒絕覆寫。

**V051-ecaec38-2 [High]** [rollback.rs:1036](crates/sw-cli/src/rollback.rs:1036) — 合法的 Windows 首次安裝可能因 daemon 的 YAML 格式化被誤判為外部竄改。具體輸入：原 config 含 `# 使用者註解`、沒有明示 socket；預設埠不可用，setup 保留註解並自動選埠，啟動真正 daemon 後，[daemon 的 `write_endpoint`](crates/sw-daemon/src/daemon_main.rs:1604)會解析並重新輸出 YAML，移除註解，故 SHA-256 與 journal 不同。健康檢查即使成功，新增檢查仍回 `config_ownership_unknown`，安裝失敗且復原可能被同一差異擋住。既有選埠測試使用 fake daemon，沒有執行這次寫回；本次以記憶體測試確認同 endpoint 的 YAML 重輸出會移除註解。**修法：**讓 daemon 的交易內 endpoint 寫入保留既有 config 位元組，或以具來源保證的方式納入 journal；增加真正 daemon 或等價寫回的首次安裝測試，確認成功、註解保留且外部竄改仍被拒絕。

**V051-ecaec38-3 [High]** [rollback.rs:2444](crates/sw-cli/src/rollback.rs:2444) — ctime 修正只在 `start_and_verify` **全部成功**後執行，尚未完成本項「合法 revert 流程能完成」的要求。具體而言，新 daemon 已啟動並合法重寫相同 config，但 `health.status` 回報 `wal.healthy=false`，`start_and_verify` 回 `wal_unhealthy`；因 `started.is_ok()` 為 false，journal 仍是啟動前 ctime。接著 [restore_original](crates/sw-cli/src/rollback.rs:4082)因 ctime 不符拒絕回復，留下 journal，而非完成預期回滾。新增 L1.5 測試的強制失敗是在成功後、指紋更新後才注入，抓不到此路徑；此缺口未列入實作者 SPEC-GAPS。**修法：**讓已確認屬於交易的 daemon 寫入在後續健康或配對檢查失敗時也可安全記錄，再進行回滾；加入 daemon 實際寫回後 `wal_unhealthy` 或其他真實驗證失敗的回歸，並同時驗證外部修改仍 fail closed。

## 既有碼待辦（不計入結論）

- A/B suite-level pass→fail 的根因、Docker remote topology 失敗及一次未歸因的 `install_lock` timeout，待編排者在允許的環境追查。

## 對裁決的異議（不計入結論）

無。

結論：需修正