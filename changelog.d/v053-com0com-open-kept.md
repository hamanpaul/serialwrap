---
type: fix
scope: console
---

console 控制佇列滿時，com0com 開啟要求與 PTY console 的收養不再遺失。

- **com0com 開啟要求**：以前在 bridge 接上裝置時用控制佇列送出，佇列滿（64 筆）就只留警告，之後沒有任何路徑重試，該 session 的 com0com console 一直開不起來。改放在 hub 的關鍵狀態，只保留最新一筆，由 hub 迴圈取用；actor 不等待 hub。裝置移除、全部關閉、釋放、改綁異板或重建 hub 之前提出的要求仍不會生效；沒有設定 com0com 的 session 不多出任何動作或喚醒。
- **PTY console**：佇列滿時收養要求以前會被丟掉，內建的 console 要等下一次接上裝置才恢復，而 `session console-attach` 仍回成功、給出的 PTY 卻已關閉。改由同一個關鍵狀態交付；交付前就被關閉的，直接移除並關閉 PTY。
- 兩者都只顯示提出要求之後收到的資料，與排入佇列時相同。同一個埠在開啟前重複要求時以第一次為準，兩次要求之間收到的資料照常顯示。
