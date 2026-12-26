---
type: fix
scope: coverage
---
Windows 插樁量測改用 job 共同截止時刻扣除前置耗時，預留收尾與上傳時間。洪流只計入負載仍持續時送抵 UART 的資料；release 於 actor 產生成功回覆處核對舊 handle 已關閉，並補固定順序的負對照。
