---
type: fix
scope: lease
---

reboot 之後可以取得並保有中斷 autoboot 用的 lease（issue 325，BC-38）。原本 agent 送出 `reboot` 之後，session 名義上仍是 `READY`（非同步 reboot）或是 `RECOVERING`（同步 reboot），`interactive-open --allow-attached` 只拿到一般 lease 或回 `SESSION_RECOVERING`；一般 lease 又在 U-Boot banner 出現時被撤銷，按鍵送不進 autoboot 倒數窗。

- **開機週期內授予救援 lease**：`READY` 而 quiet armed、`ready_reconfirm_pending` 或開機證據等待中，或 `RECOVERING` 而在 reboot 恢復的被動等待段（還沒有起登入）時，帶 `--allow-attached` 開 lease 回 `recovery_mode: true`、`boot_interrupt: true`，期限上限 120 秒，不看 RX 尾行，不必等 banner 或倒數行出現。
- **不撤銷**：之後的 U-Boot banner、autoboot 倒數行、又一次重開機的 banner，以及 bootloader 自己的輸出都不撤銷救援 lease，已送出的按鍵不失效；`ATTACHED` 以 `--allow-attached` 開的救援 lease 也一樣。這個豁免只到開機週期結束：session 已確認回到 `READY` 之後才出現的 banner 是下一次開機，lease 照 DF-20 失效。
- **lease 期間 daemon 零 TX**：READY 再確認、自動重探與 reboot 恢復都不起跑，也不判逾時；lease 開得比 READY 再確認的 300 秒期限還久時，`cmd submit` 仍回可重試的 `AUTOBOOT_QUIET`，不會在 lease 期間變成 `READY_UNCONFIRMED`。
- **lease 結束**：`interactive-close` 或到期的當下就判斷（不等下一個 tick；結束時還有 `interactive-send` 或命令在途就等它結束）。板子仍停在 U-Boot prompt → 立即收斂為 `ATTACHED`、`last_error=BOOTLOADER_STUCK` 並鎖定（BC-37），不送空 Enter；板子已開到 Linux → 照常再確認回 `READY`，READY 再確認的期限與同步 reboot 的恢復期限都自 lease 結束重新起算。lease 結束時 BC-37 鎖定仍在則維持鎖定、零 TX。lease 開著時下 `session recover`：lease 照 DF-20 失效，板子停在 U-Boot 時不帶 `--force` 回 `BOOTLOADER_STUCK`、零 TX，不把救援鍵送進 U-Boot。
- **重開機恢復先看尾行**：同步 reboot 的恢復在送出第一個空 Enter 之前，板子已停在 U-Boot prompt 就直接收斂為 `BOOTLOADER_STUCK`、零 TX（不論有沒有開過 lease）；U-Boot 收到空 Enter 會重跑上一個命令，例如 `sf erase`。console 解鎖 profile 與 passthrough 不變。
- **排隊的命令**：板子停在 U-Boot 而收斂為 `BOOTLOADER_STUCK` 時，還在佇列的命令以 `FLUSHED_BY_RECOVERY` 結束，不會送進 U-Boot。
- **不變**：開機前就開著的一般 lease 在 banner 出現時照舊失效（DF-20），舊 `interactive_id` 回 `INTERACTIVE_NOT_FOUND`、零 TX；沒有開機週期狀態的 `READY` 仍開一般 lease；reboot 恢復的登入已在跑時仍回 `SESSION_RECOVERING`，READY 再確認的登入在跑時回 `SESSION_INTERACTIVE_BUSY`；human console 正在使用時 human 優先（閒置時 stash human lease，回應帶 `soft_preempted: true`；同步 reboot 的恢復期間 Windows TeraTerm／PuTTY console 也一樣，close 後還原其 raw ownership）；沒帶 `--allow-attached`，或 `--owner human` 時行為不變。
- 實機回歸：`regression/` 新增 `f9-reboot-boot-interrupt-lease`（需要可重開的板子）。
- 契約：`contracts/behavior_changes.yaml` revision 75 新增 BC-38，DF-20 記明豁免範圍；`contracts/rpc_schema.json` 的 `allow_attached` 與 `boot_interrupt` 補說明，欄位不變。
