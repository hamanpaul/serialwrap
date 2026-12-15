# Thala worktree-exec gate：`pytest-memory`

本文件說明 `.thala/gates/pytest-memory.json` 定義的 gate：它是什麼、測試子集怎麼選、為什麼整段執行不能啟動 python 子行程，以及如何在本機重現。

## 用途

Thala 的 `worktree-exec` 執行器會在 worktree 內直接執行 gate 的入口檔，並把結果當成證據。`pytest-memory` 讓 Thala 在**不需要 systemd、不開 PTY／socket、不碰任何裝置**的環境（例如容器）裡，對 worktree 跑一份行程內的 pytest 子集，作為「Python 基線沒有被改壞」的快速證據。

它**不取代**完整的 `python3 -m pytest -q tests/`：需要子行程、真實 socket／RPC、PTY、systemd 或實體 UART 的測試，以及 Stage 3（Rust 重構 A/B 工具）測試，仍由 CI 與本機完整跑法負責。

## 檔案

| 檔案 | 角色 |
|------|------|
| `.thala/gates/pytest-memory.json` | gate 定義（`id`、`revision`、`how_to_execute`、`required_environment` 等）|
| `.thala/gates/pytest_memory/run.py` | 入口：只匯入 gate 模組並 `sys.exit(main(sys.argv[1:]))`；入口檔內容在執行前後必須不變 |
| `.thala/gates/pytest_memory/serialwrap_thala_gate.py` | gate 模組：組出 pytest 參數、在同一行程內執行、把回傳碼對應成 gate 結果 |
| `tests/test_thala_gate.py` | 定義檔、入口、參數、路徑排除是否實際生效（行程內 `--collect-only`）與 exit 5 的單元測試 |
| `tests/test_thala_gate_basetemp.py` | basetemp 短路徑規則的 POSIX 案例（真實 `/tmp`、Thala 形狀的長 `TMPDIR`、`tmp_path` 長度預算）|

`how_to_execute` 以空白切分且不得含 `; | & < > $ \` ' "`，所以 pytest 的 `-m "…"` 表達式（含空白與引號）不能放在命令列，只寫在 gate 模組內。

## 子集怎麼選

由 **marker** 選取，再加上擁有者裁定的**一條**路徑排除（見下節）；除此之外不使用檔名清單或其他路徑排除：

```text
-m "memory_only and not process_rpc and not posix_pty and not windows_native
    and not windows_com and not physical_uart and not supervisor_runtime
    and not interactive_desktop"
```

（實際為單行；上面為了閱讀折行。）

- `memory_only` 的定義（見 `tests/conftest.py` 的 `_MARKERS`）是「只用行程內物件與暫存檔；不開 socket、子行程、PTY 或裝置」，正好是不會啟動子行程的測試集合；`tests/test_resource_markers.py` 強制每個測試帶一個平台 marker 與至少一個資源 marker，且 `memory_only` 不得與其他資源 marker 並存。
- 其餘資源 marker 的排除是第二道防線，萬一 marker 稽核有漏洞也不會把需要子行程／裝置的測試選進來。
- 參數固定：`-q`、`-p no:cacheprovider`、`--basetemp=<短路徑的暫存目錄，見下節>`、`--ignore-glob=tests/test_stage3_*.py`、`-m <上述表達式>`、測試路徑 `tests/`。gate 不接受額外參數，避免呼叫端縮小或放大子集。
- 子集為空（pytest exit 5，沒有收到任何測試）一律判失敗，不會被當成「沒有東西可測所以通過」。pytest 的其他回傳碼原樣作為 gate 結果，0 以外皆失敗。

**新增或修改測試時的規則**：標了 `memory_only` 的測試不得啟動任何子行程——包含 `git`、`bash`、`sh`、`python` 與測試自身用 `sys.executable` 叫起的 CLI。`git` 這類原生執行檔不會讓 Thala 判失敗，但容器內的 worktree 不一定有可解析的 `.git`，依賴 git 歷史的測試也不屬於行程內子集。若測試其實會啟動子行程，應修正它的 marker（改標 `process_rpc`），讓它不在子集內；**不要**在 gate 模組加檔名排除（下節擁有者裁定的 Stage 3 排除是唯一例外），也不要為了讓 gate 通過而把會啟動子行程的測試改標成 `memory_only`。

資源 marker 不得在模組層與函式層混用：同一檔案裡有些測試會啟動子行程、有些不會時，模組層 `pytestmark` 只留平台 marker，逐支標 `memory_only` 或 `process_rpc`。

測試也不得寫入 repo 目錄（含目前工作目錄）：Thala 的 worktree 可能是唯讀掛載；需要落檔的測試一律用 `tmp_path`，或在測試內切到暫存目錄。

子集內仍有少數「不屬於單一測試的 marker」的原生子行程，gate 允許但需知道來源：測試 session 開始與結束時資源報告外掛會呼叫 `git rev-parse HEAD`／`git status`；收集階段某個 `posix_only` 模組在 import 時會探測 `unshare`。兩者都是原生執行檔、不是 python 或 shell。（`tools/stage3/ab_runner.py` 取得主機描述時會執行 `uname -p`，但它的測試屬於上節排除的 Stage 3 工具測試，不在 gate 子集內。）

## 唯一的路徑排除：Stage 3 工具測試

gate 排除 `tests/test_stage3_*.py`（Rust 重構 Stage 3 的 A/B 工具測試），以 pytest 的 `--ignore-glob` 實作，樣式寫成 `serialwrap_thala_gate.py` 的單一具名常數 `IGNORE_GLOB`。

- **依據**：擁有者 2026-12-15 裁定。Thala 承接 0.5.2 產品項目，gate 以 45 分鐘內完成為目標；這批測試項數多，在容器內實測占整個子集耗時的大宗，放進 gate 會讓 gate 無法在目標時間內完成。
- **補驗**：每張 PR 在 GitHub CI 上仍執行全套 `pytest`，Stage 3 工具測試由 CI 補驗；本機也可用完整跑法 `python3 -m pytest -q tests/` 執行。
- **只此一條**：除這一條外，子集只靠 marker 選取。新增其他檔名或路徑排除需要另一個擁有者裁定；`tests/test_thala_gate.py` 會檢查參數中恰有一個 `--ignore-glob` 且值等於該常數。
- **比對方式**：`--ignore-glob` 的相對樣式以呼叫時的 cwd 轉成絕對路徑，再以 fnmatch 比對收集到的檔案絕對路徑（`*` 也會比對 `/`）；gate 的 `main()` 先切到 worktree 根目錄，所以相對樣式有效。`tests/test_thala_gate.py` 以兩個檢查防止它無聲失效：樣式必須比對得到現存的 `tests/test_stage3_*.py`（例如 `tests/test_stage3_ab_runner.py`）；以 gate 的真實參數對真實 `tests/` 做行程內 `--collect-only`（只收集測試檔、不 import 任何測試模組，也不載入 conftest，避免動到外層 session），確認 pytest 實際收集的測試檔沒有任何 `test_stage3_` 開頭檔、仍有其他測試檔，且與拿掉 `--ignore-glob` 的對照組相比恰好只少了 `test_stage3_*.py`。
- **自行驗證**：在 worktree 根目錄以 gate 的參數加上 `--collect-only`（`-m` 表達式見上節）執行 `python3 -m pytest`，結果中 `test_stage3_` 項目數應為 0。

## basetemp 的位置與長度上限

gate 傳給 pytest 的 `--basetemp` 由 `make_basetemp()` 建立，規則如下：

1. **位置**：優先建在 `SHORT_TEMP_ROOTS`（模組層具名常數，目前為 `("/tmp",)`）的第一個可用者之下；「可用」＝是目錄、不是 symlink、且 `os.access(W_OK | X_OK)` 成立。都不可用時才退回 `tempfile.gettempdir()`（即 `TMPDIR`）。不看 `TMPDIR` 是刻意的：見下方理由。
2. **名稱**：前綴 `swg-` 加 `tempfile.mkdtemp` 的 8 個隨機字元，例如 `/tmp/swg-xxxxxxxx`，約 17 bytes。
3. **長度上限**：`BASETEMP_MAX_BYTES`（目前為 24 bytes，以 `os.fsencode` 計）。只在 POSIX（`os.name == "posix"`）檢查；選到的 basetemp 超過上限時，gate 先刪掉已建的目錄再以 `GateError` 失敗（結束碼 2），訊息寫明實際長度與上限。Windows 不檢查：Windows CI 也會跑這份契約測試，而 Unix socket 的路徑長度上限只是 POSIX 的問題。
4. **worktree 外**：basetemp 位在 worktree 內一律先刪除再 `GateError`（避免測試暫存檔弄髒 worktree）；此規則優先於長度檢查，且不受上述兩點影響。
5. gate 結束時整個 basetemp 刪除。

**為什麼要短路徑**：Thala 容器部署下，gate job 的 `TMPDIR` 形如 `/claim/candidate-test/j-<16 位 hex>@<n>/tmp`（46 bytes）。若在它底下建 basetemp，pytest 的 `tmp_path`（`<basetemp>/<測試名前 30 字元><流水號>`）會超過 100 bytes；而 Unix socket 的 `sun_path` 上限只有 108 bytes，測試要在 `tmp_path` 底下再建 socket 路徑就放不下。`tests/test_stage0_handoff_stop.py::test_pytest_tmp_path_stays_short_for_unix_socket_children` 因此要求 `tmp_path` 小於 64 bytes；該測試不得修改，修正只能在 gate 入口。容器內的 `/tmp` 是人人可寫的 tmpfs，所以 basetemp 改建在 `/tmp`。

**上限怎麼算**：`BASETEMP_MAX_BYTES + 1（斜線）+ 30（測試名）+ 3（流水號最多 3 位數）< 64`，24 + 1 + 30 + 3 = 58，並留有餘裕；上限不得大於 29。`tests/test_thala_gate_basetemp.py` 以 `make_basetemp()` 的實際回傳值組出模擬的 `tmp_path` 驗證，且與 `test_stage0_handoff_stop` 同用 64 這個門檻。

**本機重現與回歸測試**：`tests/test_thala_gate.py` 以注入點（`SHORT_TEMP_ROOTS`、`basetemp_limit_applies()`、`tempfile.tempdir`）驅動可攜的案例，不改 `os.name`；`tests/test_thala_gate_basetemp.py`（`posix_only`）用真實 `/tmp` 與 Thala 形狀的長 `TMPDIR` 驗證。後者獨立成檔是因為前者的模組層已宣告平台 marker，marker 稽核不允許同一測試有兩個平台 marker。

## 為什麼不能有 python 子行程

Thala 的執行 bootstrap 以 `sys.addaudithook` 監看整段執行，下列任一情況都會把 gate 判為失敗：

- `os.fork`、`os.forkpty`、`os.system`；
- `subprocess.Popen`、`os.spawn*`、`os.exec*`、`os.posix_spawn` 啟動的執行檔是 python 直譯器、shell，或**在 PATH 上解析不到**（無法確認不是 python，採 fail-closed）。

原生執行檔（例如 `git`）可以。因此 gate 必須：

1. 用 `pytest.main([...])` 在**同一行程**內跑測試，而不是用 `subprocess` 叫起 `python -m pytest`。
2. 測試基礎設施本身也不能在容器內啟動解析不到的執行檔。`tests/liveguard.py` 的 live guard 會在 session 開始與結束探測 systemd 狀態；在沒有 `systemctl` 的環境，它先以 `shutil.which("systemctl")` 判斷，找不到就把 systemd 兩個 scope 視為「不可達」，不啟動子行程；有 `systemctl` 的主機行為與原本完全相同。

另外，bootstrap 把 `sys.path[0]` 設為**入口所在目錄**（不是 repo 根），所以 gate 模組會先把 `THALA_GATE_WORKTREE` 插到 `sys.path` 最前面，`sw_core` 與 `tests/` 才會從 worktree 匯入；`required_environment` 宣告的 `package=sw_core`、`package=serialwrap_thala_gate` 都必須由 worktree 載入，否則判失敗。pytest 的 basetemp 建在 worktree 外的短路徑（見上節），gate 結束後清除。

## 在本機重現

前置：安裝與 CI 相同版本的測試相依（見 `.github/workflows/tests.yml` 的「安裝測試相依」步驟：`pytest`、`PyYAML`、`jsonschema`、`pyserial`，以及該步驟釘選的 policy engine），建議用獨立的虛擬環境。`tests/test_changelog_fragments.py` 屬於凍結必要集合，對 policy engine 是硬依賴：缺少時收集階段 `ImportError`、整份 pytest 以非零結束，**不會**被轉成 skip；因此 gate 的 Python 環境必須與 CI 一樣安裝 policy engine。以下步驟都在 worktree 根目錄執行。

1. 直接執行 gate（行程內跑 pytest 子集；通過時結束碼為 0）：

   ```bash
   THALA_GATE_WORKTREE="$PWD" python3 -B .thala/gates/pytest_memory/run.py
   ```

   未設定 `THALA_GATE_WORKTREE` 時，gate 由自身檔案位置推得 worktree 根目錄。

2. 先單獨確認 gate 自己的契約測試：

   ```bash
   python3 -m pytest -q tests/test_thala_gate.py tests/test_liveguard.py
   ```

3. 重現「不得啟動子行程」的判定（近似 Thala bootstrap：以 audit hook 記錄會啟動行程的事件）：

   ```bash
   env -i PATH="$PATH" HOME="$HOME" THALA_GATE_WORKTREE="$PWD" python3 -B -c '
   import os, runpy, sys
   watched = {"subprocess.Popen", "os.system", "os.fork", "os.forkpty", "os.exec", "os.spawn", "os.posix_spawn"}
   events = []
   sys.addaudithook(lambda event, args: events.append((event, repr(args[:2]))) if event in watched else None)
   entry = os.path.realpath(sys.argv[1])
   sys.argv = [entry]
   sys.path[0] = os.path.dirname(entry)
   try:
       runpy.run_path(entry, run_name="__main__")
   except SystemExit as exc:
       print("gate 結束碼:", exc.code)
   print("子行程事件:", events)
   ' .thala/gates/pytest_memory/run.py
   ```

   `子行程事件` 應為空列表。若不為空，逐一對照事件的第一個欄位找出來源（常見是某個測試或 fixture 啟動了子行程）：能在測試基礎設施修掉就修（例如先用 `shutil.which` 檢查）；若是「標成 `memory_only` 卻啟動子行程」的測試，改正它的 marker。要模擬沒有 systemd 的環境，可讓 `PATH` 不含 `systemctl` 所在目錄。

   這個片段只是近似；Thala 實際的判定還包含 PATH 解析、直譯器與 shebang 判斷，以 Thala 的證據為準。

## 變更本 gate 時

- 改動 gate 定義的內容（子集、參數、必要環境）要遞增 `revision`。目前 `revision` 已升為 2（basetemp 改建在短路徑；初版為 1）。路徑排除只有擁有者裁定的 Stage 3 一條，不得自行增加。
- `implementation_paths` 列出的路徑變動會讓證據失效，需重新執行 gate。
- 變動 `tests/` 內任何測試的 marker，請同時確認 `tests/test_resource_markers.py` 與 `tests/test_thala_gate.py` 仍通過。
