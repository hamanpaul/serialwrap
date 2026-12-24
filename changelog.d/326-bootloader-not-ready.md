---
type: fix
scope: login
---

板子停在 bootloader 時不再判為 READY（issue 326，BC-37）：RX 視窗最後一個非空行符合 profile 的 `bootloader_prompts`（未設定時用內建 `^=> $`、`^U-Boot> $`、`^CFE> $`）即為 bootloader 尾行，登入流程任何一步看到它都不採用 prompt 命中。

- **立即收斂**：首次 attach、`session recover`、自動重探、READY 再確認與 reboot 恢復都停在 `ATTACHED`、`last_error=BOOTLOADER_STUCK`（`last_error_detail=matched_prompt=<pattern>`），不等滿逾時、不再自動重探。READY 再確認以期限結束時也一樣；`U-Boot> ` 的回應本身含開機 banner 字樣而撤銷 probe 時，也不再記成 `PROMPT_UNAVAILABLE` 或等到恢復逾時。
- **不打字進 bootloader**：第一個 probe 就看到 bootloader 尾行時，帳號、`post_login_cmd` 與 ready probe 都不送；U-Boot 自己的 `echo` 印出 nonce 也不算 READY。brcm 的寬鬆 prompt 遇到只到一半的 `=>` 也照此判斷。
- **動態偵測**：尾行是 bootloader 尾行時不選 template、不寫 sticky，fallback 的 passthrough session 記 `BOOTLOADER_STUCK`。
- **自動恢復**：之後收到開機 banner，或最後一個非空行變成正常的 prompt、login 或 boot_done 樣式時，改回 `PROMPT_UNAVAILABLE` 重新確認，板子已在 shell 時自動回到 READY；重新確認送出第一個空行之前再看一次尾行，又停在 bootloader prompt 就不送（U-Boot 自己的輸出也可能讓上述條件成立）；`session recover`／`self-test` 仍可手動觸發。
- **已知限制**：非 passthrough 的 profile 若以 `=> `、`U-Boot> `、`CFE> ` 當命令 prompt 且未設 `bootloader_prompts`，內建清單會把它判為 bootloader 尾行，session 永遠停在 `ATTACHED`＋`BOOTLOADER_STUCK`；要操作 bootloader 請用 passthrough 的 `uboot-template`，或明確設定不含該 prompt 的 `bootloader_prompts`。
- **不變**：shell 輸出中間出現 `=> `、尾行是正常 prompt 時照舊 READY；passthrough 與 console unlock profile 不變；沒有 bootloader 輸出時結果不變。
- 實機回歸：`regression/` 新增 `f9-uboot-interrupt-not-ready`（中斷 autoboot 後不得 READY，需要可重開的板子）。
- 契約：`contracts/behavior_changes.yaml` revision 73（BC-37）；`contracts/session_last_errors.yaml` revision 5，`BOOTLOADER_STUCK` 改為非終態。
