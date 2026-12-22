---
type: change
scope: command
---

Rust daemon 的人機仲裁閘門納入半行（BC-27，issue 264，0.5.2 起；Python 0.4.x 不變，照舊會黏行）：raw owner console 或其回放送出、沒有以 CR、LF 或 Ctrl-U 結尾的 human 位元組開啟半行（與 BC-22 共用 `human_raw_line_open`），非 passthrough 的 session 有半行在途時視同 human 行在途，agent 命令的等待、到期 `SESSION_BUSY`、卡住 `pending_human` 與 self-test／file.push／file.pull／interactive_open 立即忙碌全部沿用，不新增 `detail.reason` 與 META 欄位。半行在按 Enter、按 Ctrl-U、Ctrl-C 之後出現 prompt 候選、既有的 human 行歸零事件時結束；程式執行中按的鍵在 human 行結案後等 200 ms，依讓該行結案的 prompt 候選判定（shell 在 prompt 之後重新顯示了文字才維持在途，與 `prompt_regex` 有無行尾錨點無關），這段期間不算卡住、不判到期；板子的回應早於寫入結果回報時，回報當下立即以現有 RX 補判，不等下一批 RX；換成新連線之後才到的舊寫入結果，不改動新連線的 human 行與半行；`interactive_send` 送 Ctrl-U、CR、LF 立即清行、送 Ctrl-C 等 prompt，但不開半行。已知限制：退格刪光或方向鍵叫出歷史仍算半行；shell 不重新顯示的 type-ahead 仍可能黏行；終端機自動回覆也算 human 按鍵。
