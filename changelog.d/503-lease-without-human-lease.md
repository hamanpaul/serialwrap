---
type: fix
scope: console
---
Windows 的 com0com console 沒有 human lease，以前打到一半時 agent 開 lease 會直接取代他的輸入權：後半行被當成命令拒絕，lease 結束後下一行還會接在前半行後面執行（例如 `rm -rf /tmp/` 加 `b` 變成 `rm -rf /tmp/b`）。現在這類 console 和 PTY、TCP 一樣被暫停輸入，期間打的字先暫存，lease 結束時還給他並照順序補送一次；他中途離線則照離線輸入規則處理。字沒有送出而板子上還留著前半行時，也會在該 console 顯示一行提醒。
