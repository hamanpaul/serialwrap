# 獨立審查：UART bridge revision 核准摘要（假 DUT 執行 ready probe）

## 核准記錄

- 審查性質：README §8.2 的獨立核准審查，兩位審查者各自審查，都不是實作者。
  - agy `gemini-4-neon-xhigh`：與實作者不同模型，在另外匯出的副本上審查。
  - Claude Opus 5.6 審查 agent：全新上下文，但與實作者同一個模型，所以不單獨作為核准依據。
- 審查對象：commit `890e9174`（`test: 467 假板子真的執行 READY 探測的 echo…`），審查時 HEAD 為 `68a7a705`。
- 差異範圍：自上次核准的 `36f3c49c` 起，納入雜湊的檔案只有 `dut/model.py` 改變（+10 行）。
- 結論：兩位都核准此 bridge 工具樹 revision，沒有 High。
- `tool_tree_sha256()`：`fd1c88fe8169bf13d9114fb6966102023b33695c63d87be2beb722b99c367bab`。

## 審查差異與判定

假 DUT 原先只把命令原文覆述，收到 `echo __READY__<nonce>` 也沒有印出執行結果。issue 467 之後，daemon 要看到執行結果才判定 READY，接上這種假 DUT 會停在 ATTACHED。核准差異改為在 prompt 之前多印一行 nonce，和真 shell 一樣。

- 其他輸入不變：兩位各自載入上次核准版的模型，以隨機輸入對照（7,500 組各 60 步；300 組各 80 步），涵蓋登入、override、延遲、暫停、六種觸發、CR／LF 混用與近似 probe 的命令，事件種類、輸出位元組與虛擬時刻全部相同。
- 有 override 或在登入階段時，回應與舊版相同；half_prompt 觸發時，nonce 完整留在前半段。
- 沒有讓原本該判 FAIL 的情況變成 PASS：竄改、刪除或搬移 nonce 行後，WAL 與 wire 的比較全部判 FAIL；selftest 除 ST-07 外不經過這個模型，ST-07 也不送 ready probe。
- 端對端對照：同一支 daemon 接舊假 DUT 停在 `READY_PROMPT_TIMEOUT`，接新假 DUT 通過（`sm-01`、`brcm-01`、`co-02`）。

## 意見

- Medium（Claude）：假 DUT 的預設回應不再能模擬「只有回顯」的主控台，L1.5 沒有 issue 467 的反向案例；目前由 `crates/sw-core/tests/i467_ready_nonce_output.rs` 與 `crates/sw-daemon/tests/i467_boot_echo_only_e2e.rs` 守住。日後需要時再加設定。
- Low：新測試原本沒有涵蓋近似 probe 的命令、override、登入階段與 half_prompt，已在同一張 PR 補上。`default` 沒有 CRLF 時，nonce 會排在回顯之前；目前沒有情境這樣設定。

## 審查實跑與限制

- `selftest --endpoint posix-pty`：兩位都是 14 項全部 PASS，`complete=true`，退出碼 0。
- `tools/uart_stdio_bridge/tests`（排除 Docker 標記項）：338 passed、5 skipped、1 failed；唯一失敗是 `test_approved_revision_matches_tool_tree`，當時核准檔仍綁舊工具樹，屬待本次核准後更新的預期紅燈。
- Claude 審查者第一次跑整組時，`test_backpressure_bounded_memory` 失敗一次（收尾超過 7 秒，當時同機有其他負載）；該測試不經過這個模型，之後新舊工具樹單跑各 8 次、加負載 25 次都通過。
- `tests/test_l15_scenarios.py`：22 passed。

此核准只對上述工具樹雜湊、已審查差異與 POSIX PTY 證據有效，不涵蓋原生 Windows COM、實體 UART、Docker、正式 Stage 3 出口或部署驗收。Windows COM 的自測證據要在 Windows 正式執行前重新產生。

## 審查來源

原始審查報告存於編排者稽核資料，不在 repo 文件中記錄本機路徑。
