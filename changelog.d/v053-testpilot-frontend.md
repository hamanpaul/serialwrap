---
type: feat
scope: tests
---

容器 TestPilot 驗證台新增 `--frontend plugin|standalone|both`（issue 431 最後一項驗收條件）：

- 預設 `plugin`，既有命令列、容器行為與報告格式不變；`both` 與 `standalone` 只適用 `--suite realhw`，在同一個容器、同一組假板與設定下，先後以 plugin 與 `python3 -m realhw` 各跑一次 P0＋P1 非破壞性案例。
- 兩次之間整組換新假板與 daemon、清空狀態並核對指紋與基準相同，做不到就不比對、整體 `FAIL`；彙整逐案 `verdict`／`category`／`reason_code`，不一致、少一案、多一案、重複列或受測 daemon 身分不同一律整體 `FAIL`，兩邊都是環境不支援算一致並列出數量；總報表新增「雙前端一致性」段。
- 審查修正：standalone 結束碼須與逐列結果相符（JSON 全 PASS 但行程非零或被訊號終止不再放行）；起點重置以 plugin 同一個 `TMUX_TMPDIR` 掃 tmux 並再列舉確認、假板家目錄刪不乾淨即視為未恢復；`fcntl` 改為延遲匯入，Windows 可載入執行器的純邏輯。
