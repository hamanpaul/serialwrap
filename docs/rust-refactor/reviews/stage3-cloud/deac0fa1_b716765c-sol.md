## A 前輪 finding 核對

| 編號 | 原嚴重度 | 狀態 | 累計未修輪數 | 說明 |
|---|---|---|---|---|
| STAGE3-d1e1323-1 | Medium | 依裁決不處理 | 0（不累計） | 工具核准留至整條分支最後更新；本輪未改工具來源或核准檔。 |
| STAGE3-d24864e-1 | Medium | 已修 `4056a831` | 0 | HEAD 的 `version.rs` 與該修正相同，保留 Unicode 空白處理。 |
| STAGE3-186fd25-1 | Medium | 已修 `deac0fa1` | 0 | HEAD 的 `func-test/runner.py` 與該修正相同，輪替排序修正保留。 |

## B 新發現

已讀完整 brief，執行 `git log --stat deac0fa1..b716765c` 並逐一閱讀 commit。範圍只有 `b716765c`，沒有 merge commit，只改兩個指定 Rust 測試檔，沒有 Python 測試變更。

| 審查項目 | 結果 |
|---|---|
| 0 預期紅燈 | 依裁決排除工具核准雜湊失配；本輪未改相關檔案。 |
| 1／S1 | 兩處均改成 `x-z`，長度維持 3 bytes；`-` 不屬於十六進位或標準 base64 字元集。 |
| 1／S2 | `secret_echo.rs:5552` 使用 `ISSUE312_PARTIAL_SECRET`；`window_regression.rs:26` 沿用 `SECRET`。probe、輸入、分段長度、echo、sink 檢查均引用常數。 |
| 1／S3 | 沒有改產品碼、等待或斷言判準。`[1; SECRET.len()]` 仍為三個長度 1；echo 長度仍為 5。檢查對象與次數不變。 |
| 1／S4 | 其餘短哨兵核對如下，未發現需要追加修改者。 |
| 2 遮罩路徑 | TX 依密碼窗口與 CR／LF 分段；RX 依 byte 比對及跨讀取狀態遮罩，沒有依英數字分流。`-` 走相同路徑；逐 byte、斷線重連與既有跨讀取案例實跑通過。 |
| 3 指定實跑 | 兩個測試檔各串行執行三次，全數通過。 |

S4 核對：

| 哨兵 | 位置／用途 | 保留理由 |
|---|---|---|
| `vim` | `secret_echo.rs` 的互動命令密碼案例與共用 helper | 必須保持可辨識為互動命令，才能驗證密碼不開啟 lease；相關 payload 為 ASCII，不會產生含 `vim` 的標準 base64。 |
| `Z` | `window_regression.rs:2746` 起的超長密碼案例 | 短字串否定搜尋限 event；其他用途為正向檢查，未搜尋整份原始 WAL 的編碼欄位。 |
| `# ` | 密碼等於 prompt 的案例 | 測試條件必須保留，且包含字元集外的字元。 |
| `abc`／`PREFIX` | `window_regression.rs:23` | 正向等待及精確比對，不作外洩否定搜尋。 |
| `*`、`**`、`***` | 遮罩檢查 | 是預期遮罩文字。 |

實際測試環境：

```bash
export TMPDIR="$(mktemp -d /tmp/sw.XXXXXX)"
export CARGO_TARGET_DIR=~/.cache/serialwrap-cargo/solrev-stage3-stage3-t62-prereq-target
export CARGO_INCREMENTAL=0 CARGO_BUILD_JOBS=6 PYTHONDONTWRITEBYTECODE=1
export PATH=$(printf '%s' "$PATH" | tr ':' '\n' | sed '/^\/mnt\//d' | paste -sd:)
set -o pipefail
```

以下各執行三次，整組 exit 0：

```bash
heavy-slot serialwrap-t62pre nice -n 10 \
  cargo test --locked -p sw-daemon --all-features --test issue311_secret_echo

heavy-slot serialwrap-t62pre nice -n 10 \
  cargo test --locked -p sw-daemon --all-features --test issue311_window_regression
```

最後結果行（第一檔省略耗時）：

```text
test result: ok. 61 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out
test result: ok. 44 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 2.56s
```

另執行：

```bash
python3 -m policy_check --repo .
python3 tests/acceptance/regen_lock.py --check
python3 -m tools.contracts check
```

結果：policy 為 25 pass、0 fail、2 warn（R-19、R-22）；鎖檢查最後一行為 `[regen_lock] OK：L1 必要集合鎖結構正確`；契約檢查為 `"findings":[],"ok":true`。

**NO FINDINGS**

未修改檔案；審查前後工作樹乾淨。未跑完整 pytest、Docker、bundle、Windows 或實機測試。

## 既有碼待辦（不計入結論）

無。

## 對裁決的異議（不計入結論）

無。

結論：可放行