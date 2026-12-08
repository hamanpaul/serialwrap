---
type: fix
scope: command
---

0.5.1 關閉 line 命令的靜置觀察期（擁有者決定，2026-12-08），並保留公式與機制給 0.5.2：

- **使用者可見的變化**：一般 agent `line` 命令符合完成規則的 prompt 在該次判定即完成，不再另等 Q（115200 約 55.6 ms）。console 持續印 log、間隔短於 Q 時，命令不再等滿期限而回 `PROMPT_TIMEOUT`＋partial；`tests/test_multiagent_e2e.py`（假板子每 50 ms 印一行，5 agent × 3 輪）在 rc.2 候選決定性失敗，關閉後 rc.1 水準的 0.6 秒內通過。
- **與 rc.1／0.4.x 同類的已知限制**：命令輸出中途出現符合 prompt 的內容時，可能提早完成，後續輸出不回填。rc.2 起有中間候選，範圍略大於 rc.1：prompt 樣式行之後全是完整行時，即使該行不是尾行也會以 `done`、`partial=true` 完成。
- **不變的規則**：已知字面與 evidence、symbol／regex heuristic、文字箭頭 `=>` 結尾不算 prompt、human 保護、中間候選、期限優先與 recovery 全部維持。
- **decision META**：不啟用靜置時 `line` 命令的 `command_prompt_decision` 不帶 `observation_mode`、`quiet_required_ns` 等七個靜置觀測欄位（17 欄）；以中間候選完成的命令不寫 `command_prompt_decision`。
- **實作**：`OpRunner::spawn` 的 line 靜置值改取 `line_quiet::product_quiet_ns_for_uart`（常數 `PRODUCT_LINE_QUIET_NS_0_5_1`＝0，所有鮑率）；`quiet_ns`／`quiet_ns_for_uart` 公式、等待機制與測試 override 保留。測試台改以 override 明確注入公式值（`ActorRig::formula_line_quiet*`、`ServiceRig::build_formula_line_quiet*`），既有 Q 機制測試的 nodeid 不變；新增 `bc22_q_off_product_noisy_console_completes_without_q`、`bc22_q_off_product_plain_command_completes_at_prompt_batch`（產品 rig；前者在 prompt 前後 console 都持續每 10 ms 印 log，總長超過一個公式 Q）與 `line_quiet::tests::bc22_product_line_quiet_is_off_in_0_5_1` 證明產品值為 0。
- 更新 `docs/command-completion.md`、README 中英段、`docs/rust-refactor/stage2-release-install.md` 與 `docs/rust-refactor/reviews/r2f2d6-case-map.md` 的靜置觀察期敘述。
