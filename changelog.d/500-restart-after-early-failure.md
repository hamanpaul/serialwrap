---
type: fix
scope: setup
---
升級（或 `setup --rollback`）已經停掉原本的 daemon，卻在切換版本之前失敗（例如磁碟滿、備份寫不進去）時，現在會在結束前把原本的 daemon 以原本的版本與監管方式啟動回來並確認它回應，不必等下一次 setup 或 `service start`（issue 500）。動作開始前 daemon 就沒有在執行、或舊的 0.3.x daemon 被停止時，照舊不啟動任何 daemon；仍有程式占用 UART 或無法確認原 daemon 已結束時也不會啟動第二個 daemon，輸出會說明 daemon 停著與啟動方式。重新啟動失敗時保留原本的錯誤與 `install-journal.json`，下一次 setup 會照既有的 recovery 還原。
