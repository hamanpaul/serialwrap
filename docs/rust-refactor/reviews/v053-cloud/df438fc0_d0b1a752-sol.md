> 審查者：gpt-6.2-astra（pi API，擁有者 2026-12-25 指定）

## A 前輪 finding 核對

無

## B 新發現

1. **相同起點、版本、設定：版本與設定一致，起點核對不完整。** 兩份原始前端報告都量到 Rust `0.5.2`，daemon 的 `image_sha256` 相同；plugin 與 standalone 的設定也來自同一份 testbed。但 tmux session 或假板家目錄清理失敗時，執行器仍可能宣告「起點相同」。
2. **不一致是否一定讓整體失敗：逐案差異會，前端執行失敗不一定。** `verdict`、`category`、`reason_code` 不同，以及缺列、多列、重複列，都會傳到整體 `FAIL`。例外是 standalone 已寫出全 PASS 的 JSON、之後卻以非零結束：目前仍能判一致並放行。

已逐筆審查 `df438fc0..d0b1a752` 的兩個 commit，無 merge。定向測試依序執行：

| 實際命令 | 最後一行 |
|---|---|
| `PYTHONDONTWRITEBYTECODE=1 ~/b-log/rust-refactor/exec/v053/bin/light-slot python3 -m pytest -p no:cacheprovider -q tests/test_docker_testpilot_frontend.py tests/test_resource_markers.py` | `43 passed in 160.58s (0:02:40)` |
| `PYTHONDONTWRITEBYTECODE=1 ~/b-log/rust-refactor/exec/v053/bin/light-slot python3 -m pytest -p no:cacheprovider -q tests/test_docker_testpilot.py tests/test_realhw_cases.py` | `155 passed in 27.78s` |
| `PYTHONDONTWRITEBYTECODE=1 python3 -m policy_check --repo .` | `133 code(s) across 2 namespace(s) documented.`（25 pass、0 fail、2 warn） |

**V053-d0b1a75-1 [High] `scripts/docker/run_testpilot_container.py:891–909` — standalone 非零結束可被報成通過。** `realhw/harness.py:351–353` 先寫 `report.json`，再寫 `report.md`。若只選 `p0-doctor`、案例 PASS，但寫 Markdown 時發生 I/O 錯誤，子行程會以 rc 1 結束。runner 只在 JSON 不存在時使用 `cp.returncode`。以記憶體替身將「rc 1＋完整 PASS JSON」送進實際 runner 與協調函式，得到 `errors=[]`、`comparison.consistent=True`；plugin 同樣 PASS 時，整體沒有失敗依據。**修法：**核對 standalone 結束碼與逐列結果；非零且無 FAIL 可解釋，或遭訊號終止，一律記入 `runner_errors`，保留 JSON 作診斷。加一支「已有 PASS JSON、子行程非零」的回歸測試。

**V053-d0b1a75-2 [High] `scripts/docker/run_testpilot_container.py:769–775` — 重置掃的是另一個 tmux server。** plugin 用帶有 `TMUX_TMPDIR=<work>/tmux` 的 `rel_env` 開 tmux；重置卻直接在 runner 行程呼叫 `sweep_tmux()`，沒有帶入該環境。若 plugin 收尾未成功殺掉 `swtp-rel-*` session，重置會向預設 socket 查詢；即使查不到 server，helper 也靜默返回。只要兩板回 READY，執行器便宣告起點相同，儘管第一輪的 console session 仍在。**修法：**以同一個 `TMUX_TMPDIR` 列舉、清理，再列舉確認；無法確認或仍有本輪 session 時，不啟動 standalone。測試應讓預設 socket 為空、測試用 socket 有殘留，才能抓到查錯 server 的錯誤。

**V053-d0b1a75-3 [Medium] `scripts/docker/run_testpilot_container.py:785–794` — 假板家目錄沒清乾淨也會通過起點核對。** 兩個家目錄都用 `rmtree(..., ignore_errors=True)`，後續 `_leftovers` 卻只檢查 `state_dirs`。例如板端留下內含檔案、權限為 `0555` 的子目錄，非 root 的 `swtest` 無法清空它；新假板仍可沿用既有家目錄啟動，session 與設定檔指紋均不反映殘檔。預期為「未恢復、不比較」，實際可列 `start_state.equal=true`。**修法：**只忽略目錄原本不存在，其他刪除錯誤直接回報；重啟前確認兩個家目錄均已移除。

**V053-d0b1a75-4 [Medium] `scripts/docker/run_testpilot_container.py:17` — 新增的模組層 `import fcntl` 使可攜測試在 Windows 假紅。** 新測試中，參數解析與前端協調都標為 `core_portable`，只需匯入 runner，不會用到 Linux bench 鎖。以無 `fcntl` 的環境模擬匯入，已重現 `ModuleNotFoundError`；斷言尚未執行就失敗。**修法：**將 `fcntl` 延遲到 Linux 容器專用的 `_bench_lock_held()` 內匯入，並測試無 `fcntl` 時仍可載入 parser 與協調函式，不要改標或略過測試。

**V053-d0b1a75-5 [Medium] `/tmp/sw-tp-frontend/out-both-s/testpilot-report.json:4`、`/tmp/sw-tp-frontend/out-both-full/testpilot-report.json:4` — 兩份正式包驗收證據都未綁到受審實作。** 已核對兩份都是 `expected=20`、`matched=20`、`integrity_errors=[]`；但兩份的 `repo_commit` 都是 `df438fc0`，該 commit 的入口尚無 `--frontend`。受測 **bundle** 的身分可核對，執行比對的**測試台程式**則無法由報告追溯到 `8c3a6fc8` 或 `d0b1a752`。**修法：**由編排者在修正後的乾淨 commit 對同一個 0.5.2 候選重跑，保留記錄正確 `repo_commit` 的新報告；不要事後改寫既有報告。本次審查依指示未重跑 Docker。

## 既有碼待辦（不計入結論）

`p1-cmd-file` 在兩份報告的兩個前端都是 `FAIL / test / file_pull_read_failed`；原始 `pull.json` 可見 `TRANSFER_TIMEOUT`。這解釋了為何逐案比對 20/20 一致，總報表卻仍是 `FAIL`。它不是本輪新引入的前端差異；本次未在 `df438fc0` 重跑，不據此斷定逾時根因。

## 對裁決的異議（不計入結論）

無

結論：需修正