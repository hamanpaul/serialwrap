# 此檔由 python3 -m tools.bdd_pilot 產生，請勿手改。
# YAML SHA256: 3be7d151c582f3f5eb1be4719a93a556c1702a6cdd25b52bf32c60b74c87b0ab
@posix_only @posix_pty @process_rpc
Feature: l15-reject-zero-tx
  含換行或超長命令被拒時，外部 serial_read 與 WAL TX 皆為零（§11.3 不變量 1）

  Scenario: l15_reject_zero_tx
    Given 準備 YAML 情境 "l15-reject-zero-tx" 的 target 與 profile
    When 以既有 harness 啟動隔離 daemon 與 bridge
    When 執行 YAML 步驟 0「wait_ready」
      """
      {"action":"wait_ready","timeout_s":20}
      """
    When 執行 YAML 步驟 1「op_begin」
      """
      {"action":"op_begin","op_id":"reject-newline"}
      """
    Then 執行 YAML 步驟 2「cli」
      """
      {"action":"cli","argv":["cmd","submit","--selector","COM0","--source","agent:l15","--cmd","echo a\necho b"],"expect":{"error_code":"CMD_CONTAINS_NEWLINE","ok":false}}
      """
    When 執行 YAML 步驟 3「op_end」
      """
      {"action":"op_end","op_id":"reject-newline"}
      """
    Then 執行 YAML 步驟 4「assert_zero_tx」
      """
      {"action":"assert_zero_tx","op_id":"reject-newline"}
      """
    When 執行 YAML 步驟 5「cli」
      """
      {"action":"cli","argv":["daemon","status"],"save_as":"st"}
      """
    When 執行 YAML 步驟 6「op_begin」
      """
      {"action":"op_begin","op_id":"reject-too-long"}
      """
    Then 執行 YAML 步驟 7「cli」
      """
      {"action":"cli","argv":["cmd","submit","--selector","COM0","--source","agent:l15","--cmd","{st.limits.max_submit_cmd_bytes_plus_one_x}"],"expect":{"error_code":"CMD_TOO_LONG","ok":false}}
      """
    When 執行 YAML 步驟 8「op_end」
      """
      {"action":"op_end","op_id":"reject-too-long"}
      """
    Then 執行 YAML 步驟 9「assert_zero_tx」
      """
      {"action":"assert_zero_tx","op_id":"reject-too-long"}
      """
    When 執行 YAML 步驟 10「cli」
      """
      {"action":"cli","argv":["cmd","submit","--selector","COM0","--source","agent:l15","--cmd","echo L15_ACCEPTED"],"save_as":"ok1"}
      """
    When 執行 YAML 步驟 11「wait_command_done」
      """
      {"action":"wait_command_done","cmd_id":"{ok1.cmd_id}"}
      """
    Then 執行 YAML 步驟 12「assert_wire_contiguous」
      """
      {"action":"assert_wire_contiguous","payloads":["echo L15_ACCEPTED\n"]}
      """
    Then 既有 runner 的完整結果必須為 PASS
