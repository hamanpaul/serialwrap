# 獨立審查：UART bridge revision 核准摘要（假 DUT 把 CR 當 Enter）

## 核准記錄

- 審查性質：README §8.2 的獨立核准審查。實作者為 Claude Sonnet；審查者為 codex gpt-6-astra，非實作者。另有 codex gpt-6.1-sol 的一般審查，沒有發現演算法缺陷。
- 審查對象：commit `589bdc36`（`fix(func-test): 假 DUT 把 CR 當 Enter`），審查時 HEAD 為 `d1e1323f`。
- 差異範圍：自上次核准的 `6916d2b1` 起，納入雜湊的檔案只有 `dut/model.py` 改變。
- 結論：核准此 bridge 工具樹 revision。
- `tool_tree_sha256()`：`c2bc63b4b4df2f0337e853e392684b7a1bcdca45b77eec94f3a2c78ed4b3cd21`。

## 審查差異與判定

假 DUT 原先只把 LF 當換行，human 按 Enter 送出的 CR 不會執行命令，和真實板子的終端不同。核准差異改為把 CR 也當 Enter，同一次讀取內的 CR LF 算一次。

- 轉換只作用於 DUT 模型，wire 記錄仍保留原始位元組。審查者構造「刪 CR、重複 CR、交換 CR 與 LF、刪命令內容」四種反例，原始 TX 比較全部拒絕，沒有讓原本該判 FAIL 的情況變成 PASS。
- 只含 LF 的輸入：載入上次核准版的模型對照 200 組、每組 60 步，事件種類、輸出位元組與虛擬時刻全部相同。golden 未改。
- 另以 200 組、每組 60 步核對 CR 規則，涵蓋 UTF-8、連續 CR、LF 接 CR、半行、暫停與恢復、延遲與觸發。

## 審查實跑與限制

- `selftest --endpoint posix-pty`：14 項全部 PASS，`complete=true`，退出碼 0。
- `tools/uart_stdio_bridge/tests`（排除 Docker 標記項）：333 passed、5 skipped、1 failed；唯一失敗是 `test_approved_revision_matches_tool_tree`，當時核准檔仍綁舊工具樹，屬待本次核准後更新的預期紅燈。
- `tests/test_l15_scenarios.py`：20 passed。

此核准只對上述工具樹雜湊、已審查差異與 POSIX PTY 證據有效，不涵蓋原生 Windows COM、實體 UART、Docker、正式 Stage 3 出口或部署驗收。Windows COM 的自測證據要在 Windows 正式執行前重新產生。

## 審查來源

原始審查報告存於編排者稽核資料，不在 repo 文件中記錄本機路徑。
