---
type: change
scope: command
---

Rust 一般 agent `line` 命令恢復靜置觀察期 Q，並加上飢餓上限 C（issue 363，BC-30，0.5.2 起）：prompt 候選須再靜置 Q（公式值，115200 約 55.6 ms；0.5.1 為 0）才完成，輸出中途的 prompt 樣式內容不再一出現就提早完成。console 持續印 log、間隔短於 Q 時，改在命令 TX 之後第一個合格候選的發布時刻起滿 C（500 ms，且不小於 2Q，不可設定）之後，以第一個可採用的快照照 Q＝0 的分類採用，`command_prompt_decision` META 的 `reasons` 帶新值 `quiet_starved`；之後出現的候選不重新起算（但 Q 已滿、當時沒有合格候選且視窗停在完整行時，t_c 作廢重新起算）。期限到時，若本命令記過 t_c、快照認不出候選、沒有 human 訊號，而先前的候選仍在，回 `PROMPT_TIMEOUT`＋`partial=true`，零救援、session 維持 `READY`；候選已不在才走原本的 recovery。`completion_regex`、`background`、login／ready probe、self-test、recover、檔案傳輸、passthrough、interactive 與 reboot 不加任何等待；期限優先、human 否決、`=>` 否決與 stdout 裁切規則不變。

- 已知代價：平時每筆 `line` 命令多等 Q；持續印 log 時每筆約多 C，結果多為 `partial=true` 並夾帶 prompt 之後的 log 行；輸出持續超過 C、且中途有 prompt 樣式行時仍會提早完成；期限早於上限的命令仍以期限結算；human 行與 `pending_human` 的閘門結案不套用 Q 與 C（human 輸出中的 prompt 樣式行可能使閘門提早打開）。
- `line` 命令的 `command_prompt_decision` META 恢復帶七個靜置觀測欄位（24 欄），以中間候選完成者也會寫。
- 新增 `crates/sw-core/tests/i363_quiet_starvation.rs`（情況表 A01～A14、B01～B04、C01～C09 與補充列）。
