---
type: fix
scope: console
---
console 離線時還沒按 Enter 的半行不再被執行（issue 493）。以前 daemon 確認 READY 的幾秒內，行模式的 console 打了半行就斷線，daemon 會替它補上 Enter 送出；現在丟棄並留下一筆 `client_gone_fragment` 紀錄。已經按 Enter 的整行照舊送出。
