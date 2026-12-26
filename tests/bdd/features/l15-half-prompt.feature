# 此檔由 python3 -m tools.bdd_pilot 產生，請勿手改。
# YAML SHA256: 2c46540a0b72acee86acca4ae84c98431235e0ec14f1131a9e72fc024d5f9ea7
@posix_only @posix_pty @process_rpc
Feature: l15-half-prompt
  提示符分段輸出時命令狀態未完成，後半出現後完成（§15.7.1）

  Scenario: l15_half_prompt
    Given 準備 YAML 情境 "l15-half-prompt" 的 target 與 profile
    When 以既有 harness 啟動隔離 daemon 與 bridge
    When 執行 YAML 步驟 0「wait_ready」
      """
      {"action":"wait_ready","timeout_s":20}
      """
    When 執行 YAML 步驟 1「cli」
      """
      {"action":"cli","argv":["cmd","submit","--selector","COM0","--source","agent:l15","--cmd","echo L15_HALF","--cmd-timeout","10"],"save_as":"half_cmd"}
      """
    When 執行 YAML 步驟 2「wait_wire_marker」
      """
      {"action":"wait_wire_marker","marker":"KDBG:x","observation":"serial_write","timeout_s":10}
      """
    Then 執行 YAML 步驟 3「cli」
      """
      {"action":"cli","argv":["cmd","status","--cmd-id","{half_cmd.cmd_id}"],"expect":{"command.status":"running","ok":true},"save_as":"mid_status"}
      """
    When 執行 YAML 步驟 4「wait_command_done」
      """
      {"action":"wait_command_done","cmd_id":"{half_cmd.cmd_id}","timeout_s":15}
      """
    Then 執行 YAML 步驟 5「cli」
      """
      {"action":"cli","argv":["cmd","status","--cmd-id","{half_cmd.cmd_id}"],"expect":{"command.status":"done","command.stdout":{"contains":"RESULT:echo L15_HALF:OK"},"ok":true},"save_as":"final_status"}
      """
    Then 執行 YAML 步驟 6「assert_compare」
      """
      {"action":"assert_compare"}
      """
    Then 既有 runner 的完整結果必須為 PASS
