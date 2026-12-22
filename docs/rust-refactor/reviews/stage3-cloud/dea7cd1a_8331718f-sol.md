## A 前輪 finding 核對

無。前輪沒有待修 finding，無累計未修項目。

## B 新發現

1. **情況表與斷言：符合。** A-7～A-12 共 24 個新節點，檔名、函式名及參數一致；斷言符合 LK-3／LK-4、UB-1～UB-4。

   | 列 | 實跑結果 | 核對 |
   |---|---|---|
   | A-7 | 5 紅、1 綠 | 尚不支援沿用 fd；`held_by_other` 通過 |
   | A-8 | 2 紅 | 兩引擎均拒絕合法繼承鎖；其餘子情境符合預期 |
   | A-9 | 8 紅 | 缺少 `usb_identity_confirmed` |
   | A-10 | 2 紅 | 未核對全部板子及 state 命令失敗 |
   | A-11 | 3 紅、1 綠 | 尚未阻止換裝置後 attach；`standalone` 通過 |
   | A-12 | 1 紅、1 綠 | 模板尚未拒收 Windows CLI；`case` 通過 |

2. **定向實跑：完成。** 五個改動測試檔全部執行，原有 **186 個節點全部通過**；新增節點 **21 紅、3 綠**，失敗集合與預期完全一致，沒有收集失敗或額外失敗。

   執行命令：

   ```bash
   export PATH=$(echo "$PATH" | tr ':' '\n' | grep -v '^/mnt/' | paste -sd:)
   export TMPDIR=$(mktemp -d /tmp/sw.XXXXXX)
   export PYTHONDONTWRITEBYTECODE=1
   export CARGO_TARGET_DIR=~/.cache/serialwrap-cargo/solrev-stage3-stage3-l23-engine-target

   heavy-slot serialwrap-l23a nice -n 10 env -u SERIALWRAP_LIVE_GATE \
     python3 -m pytest -p no:cacheprovider --basetemp "$TMPDIR/pytest" \
     -q --tb=short \
     tests/test_realhw_preflight.py tests/test_realhw_drivers.py \
     tests/test_realhw_cases.py tests/test_stage3_l23_producers.py \
     tests/test_stage3_suites_l23.py
   ```

   本次 `TMPDIR=/tmp/sw.r7G05n`；exit code 1。最後一行：

   ```text
   21 failed, 189 passed in 416.89s (0:06:56)
   ```

3. **變更範圍、替身與有效性：符合。** 區間只有 `8331718f` 一個 commit，沒有 merge；只修改五個測試檔並新增 `tests/fakes_usbipd.py`。鎖測試使用真實檔案鎖與子行程；外部命令攔在實際呼叫點，其他啟動入口拒絕執行。三個綠燈節點分別驗證他人持鎖拒收、完整 standalone 操作順序及 Windows 呼叫零次，均非恆真。AST 對照確認原有測試本體未變，沒有削弱斷言。

4. **SPEC-GAPS：合理。** 新介面與 by-id 接點屬明示的待定選擇；JSON 形狀已標為推論，仍待實機盤點。未定義的邊界沒有擅自放寬；A-10 的解讀符合 UB-2，L1 登記留給編排者符合 brief。

**NO FINDINGS。** 本結論僅放行紅燈測試段，不代表功能已完成。審查後 HEAD 仍為 `8331718f`，工作樹乾淨；未修改檔案。

## 既有碼待辦（不計入結論）

無。

## 對裁決的異議（不計入結論）

無。

結論：可放行