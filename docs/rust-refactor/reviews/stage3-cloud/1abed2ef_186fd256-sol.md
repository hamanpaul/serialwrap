## A 前輪 finding 核對

| 編號 | 原嚴重度 | 狀態 | 累計未修輪數 | 說明 |
|---|---|---|---|---|
| STAGE3-d1e1323-1 | Medium | 依裁決不處理 | 0（不累計） | 工具核准留到整條分支最後更新；本輪未修改工具來源或核准檔。 |
| STAGE3-d24864e-1 | Medium | 已修 `4056a831` | 0 | 已確認 HEAD 的版本解析檔與該修正相同，Unicode 空白處理仍保留。 |

## B 新發現

已執行 `git log --stat 1abed2ef..186fd256`，逐一閱讀 `2e0040ab`、`fc664730`、`186fd256`；沒有 merge commit。

| 審查清單 | 結果 |
|---|---|
| 0 預期紅燈 | 依裁決排除工具核准雜湊失配；本輪未觸及相關檔案。 |
| 1 W1～W5 | 兩種來源共用 `_check_wal_expect`，file 路徑不呼叫 CLI。單一現行檔的 COM、`seq > 0` 與 10000 筆上限正確；輪替排序有下述缺陷。只有 ha-05、hk-03 改來源，斷言未變。W5 空 banner 喚醒實測得到 `b''`，保留 hk-01 符合 brief 的條件限制。 |
| 2 fail closed | 另以記憶體檔案替身構造缺目錄、只有其他 COM、不完整 JSON 尾行，均正確失敗；一般輪替跨檔串接通過，數字碰撞後綴排序失敗。 |
| 3 預設行為 | CLI 呼叫、回應及落盤欄位測試通過；抽出的斷言本體與起點 AST 完全相同。含輪替檔是 W1 指定的額外範圍，與 CLI 僅讀現行檔有別。 |
| 4 指定測試 | 已完整執行兩個指定檔案及 brief 驗收組，全部通過。 |

實際測試命令：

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
130 passed in 133.90s (0:02:13)
```

獨立構造以 `PYTHONDONTWRITEBYTECODE=1 heavy-slot serialwrap-t62pre nice -n 10 python3 -` 執行 stdin 腳本，使用記憶體替身，未寫入來源檔。exit 0；最後一行：

```text
PASS: independent fail-closed probes, W5 premise and unchanged assertion AST; rotation collision ordering defect reproduced
```

另執行 `python3 -m policy_check --repo .`（25 pass、0 fail、2 warn）、`python3 tests/acceptance/regen_lock.py --check`、`python3 -m tools.contracts check`，均通過。兩個 warn 指向本輪未修改的 CI 與文件引用。

**STAGE3-186fd25-1 [Medium] [func-test/runner.py:181](func-test/runner.py:181) — 輪替檔按字典排序，數字碰撞後綴會破壞 TX 串流順序。**

Python、Rust 的歸檔命名都允許同一時間戳依序產生無後綴、`.1`、`.2`……`.10`。本輪新增的 `sorted(...)` 卻把 `.10` 排在 `.2` 前面。

具體重現：11 個歸檔依建立順序各放一筆 COM0 TX，payload 分別為 `0,` 至 `10,`，現行檔放 `end`。預期 `any_tx_contains_raw: ["1,2,"]` 通過；實際讀取的 seq 順序為：

```text
[1, 2, 11, 3, 4, 5, 6, 7, 8, 9, 10, 12]
```

因此實際回報 `WAL TX 未包含所有指定 raw payload`。相同排序也可能讓 10000 筆截取包含較新的歸檔、排除更舊的記錄。現有輪替測試只有一個歸檔，無法攔住此錯誤。

確切修法：依「時間戳、整數碰撞後綴（無後綴視為 0）」排序，現行檔維持最後；補上至少涵蓋 `.2`／`.10` 的跨檔串流及截取順序測試。不要單純按 seq 重排，因 WAL reset 會重設 seq。

未跑完整 pytest、Docker、bundle、Windows 或 bridge A/B；未修改來源檔，審查前後工作樹皆乾淨。

## 既有碼待辦（不計入結論）

無。

## 對裁決的異議（不計入結論）

無。

結論：需修正