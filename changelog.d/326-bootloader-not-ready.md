---
type: fix
scope: login
---

板子停在 bootloader 時不再判為 READY（issue 326，BC-37）：RX 視窗最後一個非空行符合 profile 的 `bootloader_prompts`（未設定時用內建 `^=> $`、`^U-Boot> $`、`^CFE> $`）即為 bootloader 尾行，登入流程任何一步看到它都不採用 prompt 命中。

- **立即收斂**：首次 attach、`session recover`、自動重探、READY 再確認與 reboot 恢復都停在 `ATTACHED`、`last_error=BOOTLOADER_STUCK`（`last_error_detail=matched_prompt=<pattern>`），不等滿逾時、不再自動重探。READY 再確認以期限結束時也一樣；`U-Boot> ` 的回應本身含開機 banner 字樣而撤銷 probe 時，也不再記成 `PROMPT_UNAVAILABLE` 或等到恢復逾時。
- **不打字進 bootloader**：第一個 probe 就看到 bootloader 尾行時，帳號、`post_login_cmd` 與 ready probe 都不送；每個登入步驟（含密碼）送出前也再看一次尾行；U-Boot 自己的 `echo` 印出 nonce 也不算 READY。brcm 的寬鬆 prompt 遇到只到一半的 `=>` 也照此判斷。
- **動態偵測**：尾行是 bootloader 尾行時不選 template、不寫 sticky，fallback 的 passthrough session 記 `BOOTLOADER_STUCK`。
- **停在 bootloader 時鎖定（U7 改版）**：收斂為 `BOOTLOADER_STUCK` 時鎖定本連線，鎖定期間 daemon 不主動送出任何位元組（自動重探、READY 再確認、quiet 期滿後的動作、`post_login_cmd`、ready probe 都不送），`last_error` 一直是 `BOOTLOADER_STUCK`。第一版收到開機 banner 或像 prompt 的尾行就重新確認，U-Boot 重畫 prompt、命令回顯、`Loading: ###` 進度與 `printenv` 輸出都會解除，之後送出的空 Enter 會執行 human 打到一半的命令或重複上一個命令；改版後這些都不解除。
- **只認正面證據解除**：kernel 開機訊息（行首的 `Starting kernel`、`Linux version <數字>`、`Booting Linux on`，或以 kernel 時間戳開頭的行）、尾行是 login 或 `boot_done` 樣式、尾行是含 `名稱@名稱` 的 prompt；三者都要求尾行不是 bootloader 尾行或 bootloader 命令的回顯（kernel 訊息之後板子又回到 `=> `，例如 U-Boot 的 `echo Starting kernel`，同一塊 RX 內不解除、`last_error` 不來回）。解除後改回 `PROMPT_UNAVAILABLE` 重新確認，板子已在 shell 時自動回到 READY。一行被切成多塊 RX 也能判斷。
- **再鎖定**：`ATTACHED` 且 `last_error` 可自動重探時（含剛解除、也含從未鎖定），任何一塊 RX（含退格回顯這種單獨清理後為空的一塊）處理完尾行是 bootloader 尾行就立即收斂並鎖定，不等到送出前才看、不先送空行；自動重探送出前以同一個尾行判斷再看一次。
- **手動確認**：鎖定中 `session recover`（不帶 `--force`）與 `session attach` 只在尾行像 prompt 時送出確認，否則回 `BOOTLOADER_STUCK`、零 TX；`self-test` 在 `ATTACHED` 不送出；`recover --force` 不變。human 與 lease 的輸入照常送出、不解除鎖定。shutdown 或有停止待決時不改判為 `BOOTLOADER_STUCK`。
- **出貨 profile**：可執行命令的出貨 profile 的 `bootloader_prompts` 補齊內建三式（`prpl-template` 補 `^CFE> $`、`brcm-template` 補 `^U-Boot> $`、`smart4R-profile` 補三式；`op3-template` 未設、用內建三式）。Python 基線讀同一份 profile，以清單判斷的地方（自動重探耗盡時的 `BOOTLOADER_STUCK`、recovery lease 的 bootloader 比對、smart4R 的 `CONSOLE_UNLOCK_BOOTLOADER`）因此多認這幾種 prompt。`contracts/golden/p7` 的 `login_fsm_scenarios`、`quiet_rx` 重新擷取，只有內嵌 profile 的清單改變。
- **效能**：未鎖定且 `READY` 時每塊 RX 不多做任何正規化或比對；鎖定與再鎖定的判斷只在 `ATTACHED` 計算。
- **已知限制**：鎖定不跨連線，daemon 重開或重新開埠後的第一個 probe 仍送一個空行；沒有 kernel 訊息、沒有登入提示、prompt 只有 `# ` 的板子開機後停在 `BOOTLOADER_STUCK`，要以 `session recover` 手動確認。在 U-Boot 內自行 `echo` 出行首的 `Starting kernel`（與真的開機在文字上無法區分），且之後超過 3 秒才回到 prompt 時，會先解除鎖定並可能送一個空行；prompt 一出現就再鎖定。非 passthrough 的 profile 若以 `=> `、`U-Boot> `、`CFE> ` 當命令 prompt 且未設 `bootloader_prompts`，內建清單會把它判為 bootloader 尾行，session 永遠停在 `ATTACHED`＋`BOOTLOADER_STUCK`；要操作 bootloader 請用 passthrough 的 `uboot-template`，或明確設定不含該 prompt 的 `bootloader_prompts`。
- **不變**：shell 輸出中間出現 `=> `、尾行是正常 prompt 時照舊 READY；passthrough 與 console unlock profile 的判斷規則不變；沒有 bootloader 輸出時結果不變。
- 實機回歸：`regression/` 新增 `f9-uboot-interrupt-not-ready`（中斷 autoboot 後不得 READY，需要可重開的板子）。
- 契約：`contracts/behavior_changes.yaml` revision 74（BC-37 補 U7 改版、SC-30 補 bootloader 尾行例外）；`contracts/session_last_errors.yaml` revision 6，`BOOTLOADER_STUCK` 為非終態、鎖定期間維持不變。
