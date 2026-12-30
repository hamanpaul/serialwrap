---
type: fix
scope: regression
---
回歸案例 `f5-deferred-dropped-after-reboot` 的在途命令改為撐過板子真正重開的時刻。有些板子的 `reboot` 會先印提示符、數秒後才重開，關機時的 SIGTERM 也會先結束一般命令，原本的命令因此提早結束，按鍵正常送給舊 shell 卻被誤判成重開後回放。判定標準不變。
