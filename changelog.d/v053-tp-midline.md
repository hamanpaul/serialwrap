---
type: fix
scope: tests
---

容器假板上 `f7-push-stop-midline-clean-restart` 真的會停在半行並通過，不再每輪都略過（issue 282、431）。

- **原因**：案例用 `stty -echo` 關板端回顯，但 busybox ash 的行編輯器自己回顯字元，關掉 tty 的 ECHO 擋不住，push 照常跑完，從沒有半行。改成每隔兩個 chunk 凍結（SIGSTOP）互動 shell 3 秒：凍結中不回顯，收到的字元留在輸入佇列；這一輪沒有落在半行就解凍、復原，下一輪再試（最多 6 輪）。成功那一輪由案例送 SIGTERM。
- **判定沒有放寬**：仍須在兩個完整 chunk 之後、板端回顯停在沒有換行的 base64 半行、daemon 在途；停機恰好一次 Ctrl-U＋換行；重啟回 READY、self-test 通過；板端暫存檔不再變大、沒有多送 chunk、沒有建立目的檔。唯一調整：行編輯器行寬滿時的換行回顯 `\r\r\n` 不再被誤認成命令已送出（送出的 Enter 回顯是 `\r\n`，仍視為行已結束）。
- 沒有觸發而略過時，報告多一份診斷（push 的回覆、watcher 輪次與標記、關回顯後板端是否還在回顯、WAL 的 chunk 數）。
