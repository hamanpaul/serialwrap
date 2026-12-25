---
type: fix
scope: session
---

修正 0.5.3 整包審查（session 狀態機）找到的問題。只影響 Rust daemon；Python 0.4.x 不變。

- **登入 run 的等待者恰好回覆一次（BC-47）**：ATTACHED 的自動重探進行中下 `session recover`（不帶 `--force`）或 `session attach`，自動重探以 READY 結束時，0.5.2 會在 READY 上另起一次 probe 並丟棄其結果，兩個 RPC 永遠收不到回覆、`login_run` 一直殘留；之後 `self-test` 一直回 `SESSION_BUSY`、命令逾時後不再自動重探、停在 bootloader 時不再鎖定、`--allow-attached` 救援 lease 回 `SESSION_INTERACTIVE_BUSY`，要 clear、`recover --force` 或拔插才會恢復。現在直接以目前狀態回覆，不再送 probe。登入結束時 session 已離開 ATTACHED／ATTACHING 的其他情況同樣取走 run、回覆等待者。
- **佇列只在 READY 註冊（BC-47）**：session 離開 READY 時，佇列中尚未開始的命令一律以 `FLUSHED_BY_RECOVERY` 結束，重新 READY 才再收命令；正在執行的命令不受影響。0.5.2 在 READY 再確認失敗（NotReady、Failed、例外、帳密失效）轉 ATTACHED、bind 的 attach 作業逾時或遇到未確認關閉的舊 bridge 而轉 RECOVERING 時沒有沖刷：佇列中的命令停在 `accepted`，human console 打的整行照樣被收下卻不執行，之後回到 READY 才突然送出，或一直留在 `accepted`。現在這些整行立即以 `SESSION_NOT_READY` 被拒並記 WARNING，與一般 ATTACHED 相同。原本就會沖刷的情況（命令逾時、reboot、停止流程等）結束碼不變。進入 FLASHING 時佇列中的命令以 `FLASHING_BUSY` 結束（0.5.2 會保留到燒錄結束後才送出），與 Python 在燒錄期間出列時的結果相同。
- **舊連線的 op panic 不再改 session 狀態**：`session self-test` 的 op 在裝置拔除、排空完成之後才回報 panic 時，0.5.2 會把 DETACHED 改成沒有 bridge 的 ATTACHED，插回後不再自動開埠，要手動 `session attach` 或 `clear`；panic 若在新連線已 READY 之後才到，則會把健康的 READY 打成 ATTACHED 並沖刷佇列。現在 op 不屬於目前連線時只回覆該 RPC 並記 WARNING（寫明 op 屬於已結束的連線），狀態與佇列不變；同一連線內的 op panic 照舊轉 ATTACHED（issue 419）。
