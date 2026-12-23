---
type: fix
scope: tests
---

0.5.3 測試決定性（issue 351、352、353 第 2 項、358、383 與 hosted Windows 兩個偶發）：只改測試與測試替身，產品行為不變。

- **issue 358**：i300 重試開埠測試每輪改等「本輪開埠已執行並離開 ATTACHING」；self-test probe 證據測試改用時間只由測試推進的 rig（`ServiceRig::build_controlled_clock`），推進前先等 self-test 等待者看過完整回應。
- **issue 353 第 2 項**：fake DUT 扣住 secret 回顯改在 Fence 鎖外（secret 寫入排成 `BlockForever`），不再與 `session.log_start` 互等 30 秒；event 遮罩斷言前先等 matcher 處理回顯行。經查不是產品漏事件。新增回歸 `issue353_secret_echo_hold_is_outside_tx_fence`。同 issue 登記的 `issue312_line_buffer_loopback_masks_each_secret_echo_byte` 與 `issue311_console_unlock_echo_is_masked_in_human_console`，讀各 sink 前先等 console 收到回顯之後的標記（hub 依序寫入）與 matcher 處理回顯行，兩個條件都不看回顯是否遮罩。
- **未登記的 issue281 by-id 偶發**：重啟後送命令前先等 READY。
- **issue 351、352、383**：原因未查明，只加失敗時能定位的診斷（ActorRig 同步 RPC 逾時附 actor 進度；`wait_state` 逾時附 session 列、假時鐘與 stderr 尾段；bc19 附 RX 視窗與 TX），issue 保持開啟。
- **hosted Windows**：`bb_daemon.PyDaemon.start()` 在 daemon 提早結束時把本次 `daemon.stderr` 的尾段放進例外訊息；Windows 行程樹終止測試改以 CreationTime 判定子孫、以 handle 判定行程實例已結束。
