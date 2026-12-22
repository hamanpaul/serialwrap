## A 前輪 finding 核對

無。

## B 新發現

已逐一審閱 `bcca7040`、`589bdc36`、`d1e1323f`；範圍為 `aad3e217..d1e1323f`，無 merge commit。工作樹保持乾淨，未修改任何檔案。

### 審查清單結果

| 項目 | 結果 |
|---|---|
| R1 | 符合：CR、LF 均進入既有登入、觸發、空行 prompt 與命令處理流程。 |
| R2 | 符合：同次 CR LF 合併；跨次 CR、LF 各處理一次。 |
| R3 | 符合：入口先正規化，再累積暫停資料；恢復時不重新合併跨次邊界。 |
| R4 | 符合：以起點模型在記憶體中交叉驗證，代表性 LF trace 的位元組、事件種類與時刻完全相同。golden 未改；唯一含 CR 的輸入為同次 CR LF。 |
| R5 | 符合：UTF-8 replacement decoding、`strip()` 與 `{cmd}` 代入保持原流程。 |
| 自構反例 | 1,554 組向量通過，包含 UTF-8 分段後接 CR、連續 CR、LF CR、交錯暫停／恢復、前次 CR 結尾而下次 LF 開頭。 |
| hk-03 | human 行會執行；既有 TX／來源／READY 斷言仍有意義，但未驗證 deferred 發生的精確時序。 |
| contention-console | agent payload 連續性與 wire↔WAL 比較仍有意義；沒有專門驗證 human 命令執行結果的斷言。 |
| win-com-txrx-bridge | 50 筆 agent 命令與 console 原始 bytes 的斷言仍有意義；本輪未取得 Windows COM 實跑證據。 |

記憶體載入起點模型確認：D-1、D-3～D-6 紅；D-2、D-7 綠。D-2 的舊行為本來就符合預期，並非本輪削弱斷言。

實際測試命令如下；執行時設定 `PYTHONDONTWRITEBYTECODE=1`、指定的 `CARGO_TARGET_DIR`，移除 PATH 中的 `/mnt/*`，各次 `TMPDIR` 由 `mktemp -d /tmp/sw.XXXXXX` 建立，測試串行執行：

```bash
heavy-slot serialwrap-t62pre nice -n 10 env -u SERIALWRAP_LIVE_GATE \
  python3 -m pytest -q -p no:cacheprovider --basetemp "$TMPDIR/pytest" \
  tools/uart_stdio_bridge/tests/test_dut_model.py \
  tools/uart_stdio_bridge/tests/test_dut_modes.py \
  tools/uart_stdio_bridge/tests/test_dut_stdio.py \
  tools/uart_stdio_bridge/tests/test_faketarget_equivalence.py \
  tests/test_l15_scenarios.py
```

最後一行：`76 passed in 23.15s`

針對實作者回報的核准失配，另跑：

```bash
heavy-slot serialwrap-t62pre nice -n 10 env -u SERIALWRAP_LIVE_GATE \
  python3 -m pytest -q -p no:cacheprovider --basetemp "$TMPDIR/pytest" \
  tools/uart_stdio_bridge/tests/test_selftest.py::test_approved_revision_matches_tool_tree \
  tools/uart_stdio_bridge/tests/test_selftest.py::test_posix_selftest_all_pass
```

最後一行：`1 failed, 1 passed in 32.22s`

**STAGE3-d1e1323-1 [Medium]** [model.py:231](tools/uart_stdio_bridge/src/uart_stdio_bridge/dut/model.py:231) — **本輪改動使工具核准失效，必要 CI 仍會失敗。**

具體情境：執行上述 `test_approved_revision_matches_tool_tree`，預期核准摘要等於目前工具摘要；實際核准檔仍為 `1bac178b…`，目前工具為：

```text
c2bc63b4b4df2f0337e853e392684b7a1bcdca45b77eec94f3a2c78ed4b3cd21
```

此測試由 Linux、Windows bridge 工具 CI job 執行，因此目前候選無法通過；新工具也不能沿用舊資格證據。這是本輪引入且已實測的失敗，非 DUT 行尾演算法缺陷。

確切修法：完成獨立核准程序，由獲授權者更新 `APPROVED_REVISION.json` 的摘要、審查引用與日期；以新工具樹重新產生所需平台的 selftest 證據，再確認摘要守門通過。不得跳過測試或放寬資格判定。本輪 POSIX 全部 14 項 selftest 已通過，但未修改核准檔。

## 既有碼待辦（不計入結論）

`func-test/runner.py:1543` 的 inline `assert_compare` 使用 checkpoint，未等待本次 human 回應完整進入 WAL。新行為會增加 human 回應，contention-console 與 Windows 情境仍需實跑確認是否暴露此既有同步缺口；本輪未重現，不列為新 finding。

## 對裁決的異議（不計入結論）

無。

結論：需修正