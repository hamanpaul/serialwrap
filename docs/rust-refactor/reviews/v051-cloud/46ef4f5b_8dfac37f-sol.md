> 審查者：codex gpt-6.1-terra xhigh（擁有者 2026-11-23 指定）

## A 前輪 finding 核對

| 編號 | 原嚴重度 | 狀態 | 累計未修輪數 | 說明 |
|---|---|---|---:|---|
| V051-224b302-1 | High | 已修 `d8fcce7d` | 0 | Recover 屏障仍位於 file-transfer 出列拒絕之前；成功時 flush 佇列的定向測試通過。 |
| V051-46ef4f5-1 | High | 已修 `8dfac37f` | 0 | 傳輸先結束時保留當時的佇列資格；Recover 回 Error 後，測試確認 q5 回 `SESSION_BUSY`、沒有 q5 的 StartOp，q6 則可派送。 |
| V051-46ef4f5-2 | High | 已修 `8dfac37f` | 0 | 已核對標明最終 SHA 的整 crate 驗收紀錄：2136 passed、0 failed、1 ignored；前輪兩個失敗節點此次均通過。 |

## C 完整性核對

| 項目 | 狀態 | 證據 |
|---|---|---|
| 逐項處理 finding，先紅後綠 | 完成 `8dfac37f` | [修前紅燈]( ~/prj_pri/serialwrap-worktrees/v051-r2f1/target/r2f1-round-3/red-recover-file-transfer-after-finish.log:61)顯示 q5 為 `running`；[修後綠燈](~/prj_pri/serialwrap-worktrees/v051-r2f1/target/r2f1-round-3/green-commit.log:22)通過。兩份紀錄的測試檔 SHA 與提交內容一致。 |
| 不削弱既有斷言、不刪除或改名既有測試；維持屏障 | 完成 `8dfac37f` | 本輪測試 diff 僅新增案例；[屏障](crates/sw-core/src/session_core.rs:8300)仍在 file-transfer 拒絕之前。本次定向執行 `ready_recover` 相關案例，**9 passed**。 |
| 回報 finding 對照與可追溯的驗收 SHA | 完成 `8dfac37f` | 實作者回報逐項列出處置；[整 crate 紀錄](~/prj_pri/serialwrap-worktrees/v051-r2f1/target/r2f1-round-3/sw-core-tests-commit.log:1)列有命令、完整 HEAD 與測試檔 SHA。 |
| 整個 `sw-core` crate 驗收 | 完成 `8dfac37f` | 紀錄共有 76 個結果項，合計 **2136 passed、0 failed、1 ignored**；ignored 節點為 `cap_posix_pty__endpoint_slave_never_exclusive`。本次依限制未重跑整個 crate。 |

## B 新發現

NO FINDINGS

## 既有碼待辦（不計入結論）

R-07 的 VERSION／正式 tag 差異仍依發佈期間裁決處理；R-19、R-22 警告不屬本次變更。

## 對裁決的異議（不計入結論）

無。

結論：可放行