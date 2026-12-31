---
type: fix
scope: login
---
板子開機途中，核心訊息剛好像提示符、主控台又只回顯 READY probe 時，session 不再提早變成 `READY`（issue 467，BC-53）。預設 probe 的 nonce 必須真的由 shell 印出才算；只有回顯時停在 `ATTACHED`，回報 `READY_PROMPT_TIMEOUT` 並自動重探。主控台沒有 `echo` 命令的裝置要改用自訂 `ready_probe`，否則不會成為 `READY`。
