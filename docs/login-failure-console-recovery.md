# 自動登入失敗後的人工 console recovery（Rust 0.5.1／issue 227）

Rust 0.5.1（BC-20）在初次 attach 的 readiness 流程失敗時，會依精確錯誤集合保留仍有效的 UART bridge，讓操作者可以經 broker console 手動處理。session 會停在 `ATTACHED`，保留 `last_error` 與 `last_error_detail`；原 bridge 的 RX 繼續工作。`ATTACHED` 只代表 bridge 尚可供操作，**不代表 transport 健康，也不代表已可送 agent 命令**。

## 保留 bridge 的錯誤

核准的 `LoginOutcome::Failed` 錯誤如下：

- Prompt 與登入等待：`PROMPT_UNAVAILABLE`、`LOGIN_REQUIRED`、`LOGIN_PROMPT_TIMEOUT`、`BCM_PROMPT_TIMEOUT`、`SHELL_PROMPT_TIMEOUT`、`PRPL_PROMPT_TIMEOUT`。
- 登入後 readiness：`POST_LOGIN_CMD_TIMEOUT`、`READY_NONCE_TIMEOUT`、`READY_PROMPT_TIMEOUT`。
- 帳密與 console unlock：`LOGIN_USER_REQUIRED`、`PASS_ENV_REQUIRED`、`PASS_ENV_MISSING`、`CREDENTIALS_UNRESOLVED`、`CONSOLE_UNLOCK_IDLE_TIMEOUT`、`CONSOLE_UNLOCK_BOOTLOADER`、`CONSOLE_UNLOCK_PROMPT_TIMEOUT`。
- RX 分類：`RX_FLOOD`、`TRANSPORT_STALL`。

這些錯誤保留原診斷，不把狀態升成 `READY`。特別是 `RX_FLOOD` 與 `TRANSPORT_STALL`，bridge 尚存不等於 UART 可正常互動；先確認輸出洪水或傳輸狀況。

未知 `Failed`、`Raised`、部分或結果不明的 TX、開埠失敗、`UartIoError` 與裝置拔除仍沿既有停止流程。它們不會因 BC-20 復活舊 bridge。

## 操作步驟

1. 查看 session 狀態及診斷：

   ```bash
   serialwrap session list
   ```

2. 對仍為 `ATTACHED` 的 session 開啟 broker console：

   ```bash
   serialwrap session console-attach --selector COM0
   ```

   依 console 顯示的登入提示完成人工登入。不要另行直接開啟 daemon 正持有的 tty。

3. 人工處理完成後，以非 force recovery 在既有 bridge 上重新驗證：

   ```bash
   serialwrap session recover --selector COM0
   serialwrap session list
   ```

   `recover` 會執行既有 readiness 流程。只有 configured `ready_probe` nonce 與 prompt 驗證成功，session 才回 `READY`；人工輸入本身不會確認 READY。probe 期間 human TX 受 run／epoch／generation guard 保護並依既有 deferred 規則處理。

4. `READY` 前 agent 命令仍以 `SESSION_NOT_READY` 拒絕且不送 UART。使用 `last_error` 與既有 retry 欄位判斷下一步，不要藉保留 bridge 擴大重試資格。

## 重試與相容範圍

- 保留 bridge 不重設或重複記次；自動重探仍只遵守原錯誤資格、RX idle、human-active 閒置判斷、退避與共同預算。遇到帳密終態或 bootloader 終態，不會只因 bridge 被保留就新增自動重試。`READY_NONCE_TIMEOUT`（探測連回顯都沒有）從 Rust 1.0.0 之後的版本起，在 `ATTACHED` 也走同一套自動重探（RX 靜默 3 秒、退避 2～15 秒、最多 10 次）；`DETACHED` 的 `READY_NONCE_TIMEOUT` 仍不重探，Python 0.4.x 不變。
- Rust 0.5.2 起（BC-33，issue 361），console 持續印 log、RX 一直不靜默時，prompt／login 類的逾時會在 `max(30 秒, timeout_s)` 後不等靜默自動重探，同一段連續失敗最多 3 次；其他限制（human-active、boot quiet、共同預算等）不變。用完後要等 RX 靜默，或手動執行 `session recover`。下列情況不適用這個自動重試，仍要等 RX 靜默 3 秒，或執行 `session recover`：
  - `last_error` 為 `RX_FLOOD`（10 秒內收到 20,000 bytes 以上）。
  - human 行在途、有尚未按 Enter 的半行，或 agent 的 interactive lease 未到期。人手動登入之後，prompt 若被同一行的 log 蓋住，human 行不會結案，自動重試就不會發生。

  規則與已知限制見 `docs/serialwrap-spec.md` §13.3。
- human-active 時不啟動自動 probe，也不扣 retry 次數。Rust 1.0.0 之後的版本起（BC-57，issue 483），板子輸入列上留著還沒按 Enter 的字時，不論是誰打的、有沒有 lease，都等到最後一次送出後 60 秒。若 probe 已開始才接入 console，RX 可繼續送達，human 輸入暫存在既有有界 deferred buffer，不與登入 TX 交錯。
- Python 0.4.x 基線凍結，仍依原行為處理；BC-20 是 Rust-only 行為差異，不宣稱兩者等價。
- 本文件涵蓋 Rust bridge 生命週期與 broker recovery。`minicom_router.sh` wrapper 的等待失敗處理屬 issue 227 的另一工作項，不由本項宣稱修正。

## 裁決與契約

本行為依 OD-111、OD-112 與 v051 編排者 D1～D7 定案登錄於 `contracts/behavior_changes.yaml` 的 BC-20。DF-27 的原重試資格與退避仍有效；D6 只授權逐名更新三個既有 Rust 斷言並保留 nodeid，Python 黑箱分支仍精確要求 `DETACHED`。
