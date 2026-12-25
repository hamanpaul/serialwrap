---
type: feat
scope: tests
---

新增可重複執行的容器假板 TestPilot 驗證台，讓 `serialwrap_regression`、`serialwrap_reliability`（realhw）與 `rm-topo` 全部 86 支案例在沒有實機時即可對任一候選安裝包（0.5.2＋）離線驗證並產出 fail-closed 逐支總表。

- **固定映像與雙假板**：新增 digest 固定的 `tools/docker/testpilot.Dockerfile`（SHA-256 釘住 `testpilot-core` 1.0.0 wheel、兩組 plugin、busybox-static、tmux、minicom、openssl、jq，不預裝 `serialwrap`）與 `tools/docker/remote_tunnel.Dockerfile`（glibc 2.39）；新增雙 PTY 真實 `busybox ash` 115200 節流假板（`scripts/docker/fake_board.py`，支援免登入 prpl／登入型 bcm BDK、動態背景雜訊、過濾 ash 游標位置查詢與無讀者有界丟棄）。
- **隔離入口與 86 支 fail-closed 彙整**：新增 `scripts/docker/run-testpilot.sh`、`scripts/docker/run_testpilot_container.py`、`scripts/docker/run_rm_topo.py`、`scripts/docker/testpilot_report.py`；採分片執行（單片不逾 20 分鐘）、`--init`／`--network none`／`--pids-limit 2000`／`--memory 8g`、精確標籤 `sw.v053.tp.run_id` 與 16 碼 `SW_STAGE3_RESOURCE_TAG` 清理、C8 候選包／PATH／live daemon／profiles 資產核對、`run_id` 與子步驟結束碼防偽，動態跟隨雙 registry 產出 86 支 JSON 與 Markdown 報告（寫明測試台 commit 與候選 bundle 雜湊）。
- **測試台與案例修正**：`tools/docker/uart_harness.py` 改為真實命令回顯（移除 `EXEC:` 前綴，對齊 E-1／BC-22）；`realhw/cases/p1_console.py` 的 `p1-con-busy` 補送 Enter 對齊 BC-27；`realhw/cases/p1_handoff.py` 的 `p1-ho-cycle` 改等外部 minicom PID 退出；修補 tp-core1 七項低度遺留項目並補齊 43 支單元測試與 `docs/regression-plugin.md`「沒有實機時怎麼跑」章節。
