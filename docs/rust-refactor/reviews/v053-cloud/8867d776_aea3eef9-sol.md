> 審查者：claude-fable-5-2（codex 額度用完期間代理，2026-12-24 編排者依額度調派）

## A 前輪 finding 核對

| 編號 | 原嚴重度 | 狀態 | 累計未修輪數 | 說明 |
|---|---|---|---|---|
| V053-8867d77-1 | Medium | 已修 `6f8d3a0f`（`1d48871f`、`aea3eef9` 補強） | 0 | 四種輸入以 CLI 行程重放，`gate --allow-missing windows` 與 `judge` 都退出 3，無 Traceback；舊版 `gate` 為 0、0、0、崩潰。回歸測試對 `8867d776` 的工具會紅（見 B 清單 1）。 |
| V053-8867d77-2 | Low | 已修 `c4da0204` | 0 | `_node_extent` 把 `{…}` 緊接的 `;` 併入節點；`test_k1_trailing_semicolon_of_a_test_only_block_is_excluded_with_it` 對舊工具紅、新工具綠。 |

前輪「既有碼待辦」中交辦的三項也已處理，逐 commit 紅綠成立：

- **資源 marker 稽核**：`936fc25b` 拆檔，搬移的測試函式名與斷言逐行相同。
- **`run` 掃整個 `/tmp`**：`03394b74` 改用每次執行專屬的暫存目錄。
- **`_scan_generic` 兩個誤扣邊界**：`c4da0204`、`1d48871f`。

## B 新發現

本輪 6 個 commit、無 merge commit，沒有動 `crates/`、`sw_core/`、`tests/acceptance/`、`contracts/`、`VERSION`。沒有 High／Medium。

### 審查清單逐點作答

**0．登記**：不列 finding，清單見「既有碼待辦」。`--collect-only` 實得 108 個函式、213 個項目（主檔 107、posix 檔 1），與回報相符。

**1．矛盾 manifest**：前輪四種輸入與自構案例在新版全部非 0，唯二例外是 M13、M14 的 `gate` 退出 0（舊版同為 0，列 Low）。fixture 為全覆蓋假樹，基線 `gate`／`judge` 都是 0，manifest 形狀比照 runner 實際寫出的欄位。

| 情境 | 新 gate | 新 judge | 舊 gate | 舊 judge |
|---|---|---|---|---|
| 前輪 1：`run_ok` 真、`selfcheck.ok` 假 | 3 | 3 | 0 | 3 |
| 前輪 1：`run_ok` 真、無 `selfcheck` | 3 | 3 | 0 | 3 |
| 前輪 2：`run_ok` 真、缺 `lcov.info` | 3 | 3 | 0 | 3 |
| 前輪 3：`--input` 不存在 | 3 | 3 | 0 | 3 |
| 前輪 4：`failed_binaries=123`（`run_ok` 真） | 3 | 3 | 崩潰 | 0 |
| 前輪 4：`failed_binaries=123`（`run_ok` 假） | 3 | 3 | 崩潰 | 崩潰 |
| M1：Linux 側 `run_ok` 真卻記 merge 失敗，無 Windows 輸入 | 3 | 3 | 0 | 3 |
| M2：Linux 側 `run_ok` 真卻 `profraw.good=0`，無 Windows 輸入 | 3 | 3 | 0 | 3 |
| M3：Windows 目錄 `platform` 寫成 linux、`run_ok` 假 | 3 | 3 | 3 | 3 |
| M4：Windows `run_ok` 假但缺 `selfcheck` | 3 | 3 | 0 | 3 |
| M5：Windows `run_ok` 真、`problems` 為字串 | 3 | 3 | 0 | 0 |
| M6：Windows `run_ok` 真、`problems` 含未歸位＋merge 失敗 | 3 | 3 | 0 | 0 |
| M11：Windows `run_ok` 假＋多一個空目錄 | 3 | 3 | 0 | 3 |
| M16：Windows `run_ok` 真、`selfcheck.ok="true"` | 3 | 3 | 0 | 3 |
| M13：Windows `schema: true`、`run_ok` 假 | **0** | 3 | 0 | 3 |
| M14：Windows `meta.json` 是目錄 | **0** | 3 | 0 | 3 |

- 另測頂層為陣列、`run_ok=0`、lcov 截掉一檔、同目錄傳兩次、Linux 無 manifest、commit 不同、`dirty` 為真：新舊都是 3。
- 反方向沒有被擋死：只有 Linux、Windows 建置失敗形狀、Windows 只剩 `logs/`、Windows 自檢失敗但跑完，`gate` 都是 0 並印「Windows 未量」，`judge` 都是 3。
- 真實成功產物 `proto-b8cf6053` 沒有被誤判為自相矛盾。runner 的每一條 `problems` 訊息，除「計數檔未歸位」外都必然使 `run_ok` 為假，與 `_success_contradictions` 一致。

**2．分母**：沒有變化。

- 新舊掃描器對五個 crate 逐行扣除的傾印逐位元組相同：247 檔、32 檔整檔扣除、25,945 扣除行、0 個掃描錯誤，各平台必要檔與 `not_test_fakes` 也相同。
- 同一份 `linux-0c47d576` 產物，新舊 `judge` 輸出逐位元組相同。分母：sw-proto 8694、sw-pal 8679、sw-cli 21432、sw-daemon 3024、sw-core 40509。
- 合成 1,512 組（24 種掛鉤 × 21 種後續 × 3 種位置）新舊比較：新版多扣 21 組，全是 `{…};` 自身那一行；少扣 301 組，全在掛鉤之後或共行。沒有新的掃描錯誤。
- 讀碼結論一致：`_scan_generic` 的修改只會讓節點提早結束，唯一擴張是區塊後的 `;`。

**3．必要實跑**（`PYTHONDONTWRITEBYTECODE=1`、`-p no:cacheprovider`、PATH 去掉 `/mnt/*`，未用 `--noconftest`）

| 命令 | 最後一行／結果 |
|---|---|
| `light-slot python3 -m pytest -q tests/test_rust_coverage_v053.py tests/test_rust_coverage_v053_posix.py` | `213 passed in 1.14s` |
| `light-slot python3 -m pytest -q tests/test_rust_ci_workflow.py tests/test_resource_markers.py` | `166 passed in 146.42s (0:02:26)`，rc=0 |
| `python3 -m policy_check --repo .` | rc=0；pass 25、fail 0、warn 2（R-19 等）；末行 `133 code(s) across 2 namespace(s) documented.` |
| `python3 -m tools.contracts check` | rc=0；`ok: true`、`findings: []` |
| 最終測試檔配 `8867d776` 的工具（暫存複本） | `63 failed, 150 passed in 2.63s` |
| 最終測試檔配各中間 commit 的工具 | `6f8d3a0f`：46 failed；`936fc25b`：19 failed；`03394b74`：14 failed；`1d48871f`：4 failed |

逐 commit 紅綠：每個 commit 新增的回歸測試對前一版工具都會紅。對前一版仍綠的只有護欄測試（防止修過頭），不是回歸測試失效。

**未核對**：實作者的 `sw-proto` 實量在 `03394b74` 上跑，回報沒附產物路徑，我也沒重跑（不在必跑項）。分母結論只依上面第 2 點的證據。

結束時 `git status` 乾淨、HEAD 仍是 `aea3eef9`。腳本與 log 留在 `~/.cache/serialwrap-cargo/solrev-v053-v053-coverage-target/review-aea3eef9/`。

### V053-aea3eef-1 [Low]

`scripts/rust/coverage_v053/judge.py:154-156` — `meta.json` 存在但不是一般檔案時，被當成「沒有 meta.json」降為未量。

- 失敗情境：有效 Linux 加上 `meta.json` 是目錄的 Windows 輸入，`gate --allow-missing windows` 預期 3、實際 0 並印「Windows 未量」。
- 影響有限：runner 沒有產生這種形狀的路徑，也沒有任何數字被併入；舊版行為相同。
- 修法：`meta_p.exists() and not meta_p.is_file()` 時回 `(None, None)`，交給 `load_platform` 報錯。

### V053-aea3eef-2 [Low]

`scripts/rust/coverage_v053/judge.py:114-116`、`161-168`、`191-195` — 型別檢查用 `isinstance(x, int)`，JSON 布林會冒充整數。

- 失敗情境：Windows manifest 寫 `schema: true`、`run_ok: false`，`gate --allow-missing windows` 預期 3（欄位型別損壞不降級）、實際 0。
- 同型：`_success_contradictions` 會把 `profraw.good: true`、`empty: false`、`bad_lines: false` 當成正常值。
- 影響有限：結果與完好的 `run_ok` 為假輸入相同，沒有數字被併入，runner 不會寫出布林。
- 修法：整數欄位改用 `type(x) is int`，並在 `CONTRADICTIONS` 補一個參數。

## 既有碼待辦（不計入結論）

- **待登記（清單第 0 項）**：兩個測試檔全部 108 個函式、213 個收集項目待登記到 `coverage_map`／L1 必要集合，三支釘住 BC／universe／Stage2 的測試一併同步，由編排者整合。
- **`load_platform` 的布林冒充整數**：兩個平台都寫 `schema: true`、`run_ok: true` 時，新舊 `judge` 都退出 0 並印「達標」。根因是既有的 `meta["schema"] != 1` 比較，可和 V053-aea3eef-2 一起改。
- **實作者自報的掃描邊界**（屬未改動的 `_node_extent`／`_scan_semi`）：
  - 掛測試 cfg 的 `const { … }` 與 `crate::hook! { … }` 會多扣。五個 crate 沒有這兩種寫法；僅有的 3 處大括號巨集掛鉤是 `thread_local! {`，2 處止於巨集的 `}`，1 處在整檔扣除的檔內。
  - `if let S { a } = s {`、`if unsafe {…} {`、`match unsafe {…} {` 會少扣，方向保守，新舊行為相同。
- **專屬暫存目錄只在 `sw-proto` 實量過**：整個 workspace 的量測尚未在新的 `TMPDIR` 下跑過，粗查沒找到會超過 Unix socket 路徑上限的具體路徑，請在 host 實量時確認。
- **清空環境的子行程**：`crates/` 內 9 個 `env_clear()` 呼叫點都沒有把工作目錄改到 `crates/` 與暫存目錄之外，文件載明的偵測盲區目前沒有實際命中。
- **沿用前輪**：
  - 插樁後紅燈的 Rust 測試使 Linux 全量 `run_ok` 為假，`coverage-merge` 在 CI 會退出 3。
  - Windows 原生未實跑，`union` 基準未登記。
  - 黑箱計數尚未納入預設範圍。
  - 19 處 `cfg(not(feature = "test-fakes"))` 產品碼待另輪量測。

## 對裁決的異議（不計入結論）

無。

結論：可放行
