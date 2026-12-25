---
type: fix
scope: daemon
---

修正 Rust daemon RPC 回應寫出在停止要求後的總期限判定與 Windows 阻塞傳送問題（S1～S4、R1～R3，只影響 Rust daemon；Python 0.4.x 不變）：

- **`sw-daemon::framing::write_line_with`（S1／S2／S4、R1～R3）**：寫出回應改以 `WRITE_CHUNK_MAX`（64 KiB）分塊；每一筆回應不論停止期限是否已到都至少嘗試送一次（R1），迴圈開頭的 `stop.write_deadline()`（停止時刻 + 2 秒）檢查只從第二次嘗試起適用。handler 在停止超過 2 秒後才完成時，小回應（≤ 64 KiB）仍一次完整送達；對端即使持續緩慢讀取使每次寫入都回 `Ok(n)`，期限到達後仍於下次嘗試前中止並關閉連線；期限內寫得完的回應（含 `daemon.stop` 回應）則完整送達，同一連線在停止後不再處理下一個要求，未要求停止時行為與大回應吞吐不變。
- **`sw-pal::rpc_transport::listener_windows`（S3／S4，落地 `LOCAL-WINDOWS-TODO`）**：Windows RPC server accepted `TcpStream` 維持非阻塞模式並以 `WinRpcServerStream` 封裝，寫入快路徑直接非阻塞寫入、緩衝暫滿時改以 `WSAPoll(POLLWRNORM, 100 ms)` 短輪詢，且等待之後不論到期或已可寫一律回傳 `WouldBlock`（遇 `POLLERR`／`POLLHUP` 直接回錯誤）交回 framing 重查停止期限、不在輪詢醒來後越期再送一次，不再使用阻塞模式與 Winsock `SO_SNDTIMEO`，既讓停止期限在 Windows 準時生效、避免 F102 逾時後 socket 狀態未定義風險，也讓平時慢速讀取端不再於 2 秒被截斷。
- **停止期限的最壞耗時（R1／R2）**：期限內已在寫出者，上限為「停止時刻 + 2 秒」加至多一次 100 ms 短輪詢（最壞約 2.1 秒）；若 handler 在停止期限已過後才完成，該筆回應最多再用一次寫入嘗試（單次上限 64 KiB，緩衝已滿時 POSIX 100 ms `SO_SNDTIMEO`／Windows 一次 100 ms `WSAPoll` 短輪詢），送不完即關線；多條連線各有獨立執行緒並行收尾並受 `join_handlers` 共用期限約束，不隨連線數線性累積（契約文字與測試容差以此為準）。
