---
type: fix
scope: setup
---
升級或退回中斷後，若留下的 `install-journal.json` 損壞（例如斷電後內容變成全 0），以前 `serialwrap setup`、`setup --rollback` 與重裝都只丟出 JSON 解析錯誤，沒說是哪個檔案、也沒說怎麼辦；使用者自己把檔案移走後，systemd 的暫停設定還留著，服務起不來，用安裝包重裝則會把開機啟動留在停用。現在失敗時會附上完整路徑與處理步驟（改名保留、重跑 `setup`、啟動 daemon、用 `doctor` 確認），`doctor` 也會在需要時多一項 `install_journal`；journal 被移走後，`setup` 會自動移除殘留的暫停設定並恢復開機啟動（不代為啟動服務，systemd-system 需加 `--with-sudo`）。journal 本身仍然不會被程式自動改名、修復或刪除。
