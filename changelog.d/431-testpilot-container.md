---
type: feat
scope: tests
---

沒有實機時，也能用容器假板對任一 0.5.2 以上的候選安裝包跑完全部 TestPilot 案例（目前 88 支）（issue 431、432；`serialwrap_regression`、`serialwrap_reliability` 皆在 testpilot-core 1.0 上執行）。

- **入口**：`scripts/docker/run-testpilot.sh --bundle <安裝包>`，逐支列出通過、失敗、略過與環境不支援。映像以 digest 固定、不預裝 `serialwrap`；兩塊 PTY 假板跑真的 `busybox ash`，節流到 115200。容器沒有網路，資源名稱隨機並在結束後清理。
- **不會把不完整的執行當成通過**：案例放錯分片、漏跑、重複、子步驟失敗、跑到別的版本、設定檔或安裝包缺少核對用的雜湊，一律整體失敗。防的是意外，不防刻意竄改子報告。
- **案例修正**：假板改回真實的命令回顯；`p1-con-busy` 由 daemon 對 `interactive-open` 的回覆判定，不再自行解析 WAL 與提示字；`p1-ho-cycle` 先確認本次的 minicom 真的開著裝置才開始交接。
- **輸出目錄**：只開放給擁有者與容器帳號。
- 用法見 `docs/regression-plugin.md`「沒有實機時怎麼跑」。18 支需要實體設備的案例會標為環境不支援，不算通過。
