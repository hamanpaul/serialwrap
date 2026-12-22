## A 前輪 finding 核對

| 編號 | 原嚴重度 | 狀態 | 累計未修輪數 | 說明 |
|---|---|---|---|---|
| STAGE3-d1e1323-1 | Medium | 依裁決不處理 | 0（不累計） | 工具核准留到整條分支最後更新；本輪未改工具來源或核准檔。 |
| STAGE3-d24864e-1 | Medium | 已修 `4056a831` | 0 | HEAD 的 `crates/sw-proto/src/version.rs` 與該修正相同，Unicode 空白處理保留。 |
| STAGE3-186fd25-1 | Medium | 已修 `deac0fa1` | 0 | 歸檔依時間戳、整數碰撞後綴排序，現行檔最後；記錄順序、跨檔 TX 串流及最舊筆數截取均通過。 |

## B 新發現

已執行 `git log --stat 186fd256..deac0fa1`，逐一閱讀 `18b23108`、`deac0fa1`；沒有 merge commit。

| 審查清單 | 結果 |
|---|---|
| 0 預期紅燈 | 依裁決排除工具核准雜湊失配；本輪未觸及相關檔案。 |
| 1／W1 共用斷言 | CLI、file 都呼叫 `_check_wal_expect`；本輪未變更斷言。輪替排序修正符合 Python、Rust 的歸檔命名。 |
| 1／W2 不呼叫 CLI | file 路徑直接讀檔；CLI 呼叫與落盤隔離測試通過。 |
| 1／W3 COM 與範圍 | 保留 COM 過濾、`seq > 0`、最舊 10000 筆。含歸檔仍是 W1 指定的額外範圍，與只讀現行檔的 `tail-raw` 有別。 |
| 1／W4 案例限制 | 只有 ha-05、hk-03 使用 file；本輪案例 YAML 完全未變。 |
| 1／W5 空 banner | 獨立模型實測喚醒空行仍回 `b''`；FakeTarget 共用該模型。維持 hk-01 原 banner 符合前提限制，未宣稱完成 `wait_ready` 實跑。 |
| 2 fail closed | 獨立構造缺目錄、只有其他 COM、不完整尾行、損壞歸檔、讀取權限錯誤，均拒收。輪替跨檔、數值後綴及截取順序通過。 |
| 3 預設行為 | CLI handler、等待流程與斷言 AST 相對起點完全相同；預設／明寫 CLI 的呼叫與落盤測試通過。 |
| 4 指定測試 | 兩個指定檔案及 brief 驗收組全部通過。 |

旁系檔案排除只涵蓋不符合正式歸檔格式的名稱；與 `realhw/wal_oracle.py` 及兩側實際產檔格式一致，未發現因此遺漏合法歸檔的情境。

實際執行命令：

```bash
export TMPDIR="$(mktemp -d /tmp/sw.XXXXXX)"
export CARGO_TARGET_DIR=~/.cache/serialwrap-cargo/solrev-stage3-stage3-t62-prereq-target
export CARGO_INCREMENTAL=0 CARGO_BUILD_JOBS=6 PYTHONDONTWRITEBYTECODE=1
export PATH=$(printf '%s' "$PATH" | tr ':' '\n' | sed '/^\/mnt\//d' | paste -sd:)
set -o pipefail

heavy-slot serialwrap-t62pre nice -n 10 \
  env -u SERIALWRAP_LIVE_GATE \
  python3 -m pytest -q -p no:cacheprovider \
  --basetemp "$TMPDIR/pytest" \
  tests/test_functest_harness.py tests/test_l15_scenarios.py \
  func-test/tests tests/test_changelog_fragments.py tests/test_resource_markers.py
```

exit 0；最後一行：

```text
134 passed in 130.10s (0:02:10)
```

另以 stdin 腳本在記憶體中換入 `186fd256` 的 `read_wal_records`，保留正常 conftest，執行四個新增測試：

```text
4 failed, 81 deselected in 0.43s
```

三個排序測試分別因順序、TX 串流、截取結果錯誤失敗；旁系檔測試因舊實作讀入 `.lock` 失敗。確認新增回歸測試在未修正時會紅，沒有修改來源檔。

獨立記憶體替身測試以 `heavy-slot serialwrap-t62pre nice -n 10 python3 -` 執行，exit 0；最後一行：

```text
PASS: independent fail-closed, numeric rotation order, oldest limit, sibling exclusion, unchanged CLI/assertion AST and W5 empty prompt
```

另執行：

```bash
python3 -m policy_check --repo .
python3 tests/acceptance/regen_lock.py --check
python3 -m tools.contracts check
```

結果為 policy 25 pass、0 fail、2 warn（R-19、R-22）；鎖檔檢查最後一行為 `[regen_lock] OK：L1 必要集合鎖結構正確`；契約檢查為 `"findings":[],"ok":true`。

**NO FINDINGS**

未跑完整 pytest、Docker、bundle、Windows 或 bridge A/B。未修改來源檔，審查前後工作樹均乾淨。

## 既有碼待辦（不計入結論）

無。

## 對裁決的異議（不計入結論）

無。

結論：可放行