> 審查者：gpt-6.2-astra（pi API，擁有者 2026-12-25 指定）

## A 前輪 finding 核對

| 編號 | 原嚴重度 | 狀態 | 累計未修輪數 | 說明 |
|---|---|---|---:|---|
| V053-d0b1a75-1 | High | 已修 `4beb6cad` | 0 | standalone 現在核對結束碼與逐列 `FAIL`。全 PASS JSON 配上 rc 1、2、-9、137 都會留下 runner error；JSON 仍保留供診斷。 |
| V053-d0b1a75-2 | High | 已修 `4beb6cad` | 0 | 原先「掃到另一個 server」的問題已修：重置沿用 plugin 的 `TMUX_TMPDIR`，清理後再列舉。新函式把部分列舉錯誤當成沒有 session，是不同的失敗路徑，見 B-1。 |
| V053-d0b1a75-3 | Medium | 已修 `4beb6cad` | 0 | 兩個假板家目錄都改為嚴格刪除；以非 root 身分執行的 `0555` 殘檔測試通過，確認刪除失敗時不重啟假板或 daemon。 |
| V053-d0b1a75-4 | Medium | 已修 `4beb6cad` | 0 | runner 已把 `fcntl` 延遲到檔鎖函式內匯入；模擬缺少 `fcntl` 時，parser 可載入。新增測試檔本身另有 Windows 收集錯誤，見 B-2。 |
| V053-d0b1a75-5 | Medium | 未修 | 1 | `/tmp/sw-tp-frontend/{out-both-s,out-both-full}/testpilot-report.json` 均為 `expected=20`、`matched=20`、`integrity_errors=[]`，但 `repo_commit` 仍是 `df438fc0`。這兩份報告不能證明 `4beb6cad` 的執行結果；仍需編排者在修正後的乾淨 commit 對同一個 0.5.2 候選重跑並保留新報告。 |

## B 新發現

1. **相同起點、版本、設定：版本與設定有依據，起點仍可能假通過。** 舊報告中兩個前端均量到 Rust `0.5.2`、相同的 daemon `image_sha256`；本輪程式仍從 plugin 使用的同一份 testbed 導出 standalone 設定。但 tmux 拒絕連線時，重置仍可能宣告起點相同。
2. **不一致是否一定讓整體失敗：逐案差異會。** `verdict`、`category`、`reason_code` 不同，以及缺列、多列、重複列，均傳入整體錯誤。本輪也補上「standalone 有全 PASS JSON 卻非零結束」的路徑。這與「兩邊從不同起點得到相同結果」是兩個判準；後者仍受 B-1 影響。

已逐一核對 `git log --stat d0b1a752..4beb6cad` 與 `git show 4beb6cad`；範圍內只有一個 commit，無 merge。定向驗證如下，未執行完整 pytest、Docker 或 bundle 測試。

| 實際命令 | 最後一行 |
|---|---|
| `PYTHONDONTWRITEBYTECODE=1 ~/b-log/rust-refactor/exec/v053/bin/light-slot python3 -m pytest -p no:cacheprovider -q tests/test_docker_testpilot_frontend.py tests/test_resource_markers.py` | `57 passed in 147.46s (0:02:27)` |
| `PYTHONDONTWRITEBYTECODE=1 ~/b-log/rust-refactor/exec/v053/bin/light-slot python3 -m pytest -p no:cacheprovider -q tests/test_docker_testpilot.py tests/test_realhw_cases.py` | `155 passed in 24.63s` |
| `PYTHONDONTWRITEBYTECODE=1 python3 -m policy_check --repo .` | `133 code(s) across 2 namespace(s) documented.`（25 pass、0 fail、2 warn） |

**V053-4beb6ca-1 [High] `scripts/docker/run_testpilot_container.py:734–735` — tmux 拒絕連線被當成已確認沒有 session。** 以 tmux 3.4 對不可存取的 socket 路徑執行 `ls`，實際得到 rc 1、`error connecting to … (Permission denied)`。把這個真實回應交給本輪函式，`_list_tmux_sessions()` 回 `([], None)`，`_sweep_tmux_checked()` 回 `[]`。因此即使 plugin 留有 `swtp-rel-*` session，只要 socket 權限讓 runner 無法列舉，兩次查詢都會被當成空清單；其餘檢查通過就會啟動 standalone。現有負向測試使用 `boom: permission denied`，未涵蓋 tmux 真正的錯誤前綴。**修法：**只接受能明確判定沒有 server 或 socket 不存在的診斷；不要把 `error connecting to` 整類視為成功。用上述實際 stderr 做回歸，斷言重置回報問題、不啟動 standalone、`compared=false`。

**V053-4beb6ca-2 [Medium] `tests/test_docker_testpilot_frontend.py:730` — 新增的 `skipif` 使 Windows 無法收集整份混合平台測試檔。** `os.geteuid()` 在匯入模組、求值 decorator 時就執行，早於 pytest 依函式上的 `posix_only` 標記跳過測試。以 `python3 -B` 移除 `os.geteuid` 後用 `runpy.run_path()` 載入此檔，已在第 730 行重現 `AttributeError: module 'os' has no attribute 'geteuid'`；同檔的 `core_portable` 案例也無法執行。這是缺少該 API 的模擬，不是原生 Windows 實跑。**修法：**將條件改為 `os.name == "posix" and os.geteuid() == 0`，維持現有平台標記；驗證缺少 `geteuid` 時仍能收集同檔的可攜案例。

## 既有碼待辦（不計入結論）

舊報告中的 `p1-cmd-file` 兩個前端同為 `FAIL / test / file_pull_read_failed`。因此逐案比對可以 20/20 一致，而總報告仍是 `FAIL`；不是本輪新增的前端差異。

## 對裁決的異議（不計入結論）

無。

結論：需修正