# 此檔由 python3 -m tools.bdd_pilot 產生，請勿手改。
# YAML SHA256: 8a9f9d50d0abf1da16acb5de365b008ef0c932f4a64a50947f8326328c078512
@posix_only @posix_pty @process_rpc
Feature: l15-dut-silent
  DUT 靜默不回覆時逾時處理，比較器判定位元組一致（§15.7.1）

  Scenario: l15_dut_silent
    Given 準備 YAML 情境 "l15-dut-silent" 的 target 與 profile
    When 以既有 harness 啟動隔離 daemon 與 bridge
    When 執行 YAML 步驟 0「wait_ready」
      """
      {"action":"wait_ready","timeout_s":20}
      """
    When 執行 YAML 步驟 1「cli」
      """
      {"action":"cli","argv":["cmd","submit","--selector","COM0","--source","agent:l15","--cmd","echo L15_SILENT","--cmd-timeout","3"],"save_as":"silent_cmd"}
      """
    When 執行 YAML 步驟 2「wait_command_done」
      """
      {"action":"wait_command_done","cmd_id":"{silent_cmd.cmd_id}","timeout_s":15}
      """
    Then 執行 YAML 步驟 3「cli」
      """
      {"action":"cli","argv":["cmd","status","--cmd-id","{silent_cmd.cmd_id}"],"expect":{"command.error_code":"PROMPT_TIMEOUT","command.status":"error","ok":true},"save_as":"silent_status"}
      """
    When 執行 YAML 步驟 4「cli」
      """
      {"action":"cli","argv":["session","activity","--selector","COM0"],"save_as":"act"}
      """
    Then 執行 YAML 步驟 5「cli」
      """
      {"action":"cli","argv":["session","recover","--selector","COM0"],"expect":{"ok":true}}
      """
    When 執行 YAML 步驟 6「wait_ready」
      """
      {"action":"wait_ready","timeout_s":20}
      """
    When 執行 YAML 步驟 7「cli」
      """
      {"action":"cli","argv":["cmd","submit","--selector","COM0","--source","agent:l15","--cmd","echo L15_SILENT_RECOVERED"],"save_as":"rec_cmd"}
      """
    When 執行 YAML 步驟 8「wait_command_done」
      """
      {"action":"wait_command_done","cmd_id":"{rec_cmd.cmd_id}"}
      """
    Then 執行 YAML 步驟 9「assert_compare」
      """
      {"action":"assert_compare"}
      """
    Then 既有 runner 的完整結果必須為 PASS
