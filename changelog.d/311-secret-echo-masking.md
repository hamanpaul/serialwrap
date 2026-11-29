---
type: security
scope: daemon
---
- 自動登入密碼在 TX 前啟用單一 pattern 內容遮罩：完整回顯在寫 WAL 前換成等長 `*`；可能是 secret 開頭的尾段會扣住、不發布也不參與 prompt 判定，一旦已比對 prefix，後續失配或行尾前仍以 `*` 結算，真正的非 prefix byte 依原順序發布，絕不因逾時明文放行。首次完整命中後停止遮罩；登入結束時未決前綴以 `*` 釋出。secret 等於 prompt，或 secret 以 prompt 開頭且 DUT 不回顯時，登入會以既有 prompt-timeout 錯誤碼結束；有回顯的重疊情境仍可完成登入。WAL META 僅記 byte 長度。
- issue 312：手動登入密碼仍在 actor 接收當下依 session 提示窗口分類；TX payload 省略 secret bytes，並記錄長度與 `human:<client_id>` source META。RX 遮罩窗口在 writer 嘗試寫出第一個 secret byte 前開啟，窗口內所有非 CR/LF RX bytes 等長換成 `*`；RX 行尾維持原值與順序。輸入者換行寫出後，reader 看到下一個 RX 換行時窗口結束；TX 換行後 5 秒沒有 RX 換行時也會結束，bridge epoch 結束時清除。窗口不保存密碼內容、不做增量比對。已知限制：write would-block 且 0 byte 尚未送出期間的 DUT 輸出仍被遮罩；reader 若在 writer 回報換行前先處理 echo 行尾，最多多遮下一個 RX 行；若密碼回顯前先到一行非回顯輸出，窗口會提早結束，後到回顯可能明文發布。窗口內其他非回顯非同步輸出（例如 kernel log）也會被遮罩。提示送到 console 前已輸入的 bytes 屬窗口外；沒有匹配的 `password_regex` 且沒有可辨識的 console unlock 提示時，輸入仍可能明文記錄。
- i311-f6：line-buffer 的模式與 secret 分類共用出列當下的 password generation 快照，實際被當作 secret 的文字一律以一般 line 模式送出；先入列的普通 `vim` 仍可在 secret 窗口結束後建立 lease，反向排隊亦不得因文字開啟 lease。tracker 鎖只在分類與窗口狀態更新的短區段持有，TX would-block 時 RX reader、cancel 與 shutdown 仍可前進。raw 模式每個接收 chunk 各有一筆判定與 META，line-buffer 每次出列整行判定一次。
- i311-f7：human secret 分類改在 actor 接收當下只判定一次；line mode 出列與 raw chunk、backlog、deferred replay、interactive lease、TxWriter 與 WAL/META 共用同一判定，writer 不再依提交當下窗口重新分類。deferred 合併與撤銷後 restore 保留每筆 actor 輸入邊界；手動密碼 RX 出口依 BC-16 窗口規則共用同一遮罩與位元組順序。issue 311 自動登入維持原有單一 pattern 的內容遮罩。
- i311-f10：line-buffer 在同一輸入 chunk 內將相鄰 LFCR 與 CRLF 摺成單一行尾，跨 chunk 行為維持原狀；raw 與 deferred replay 在同一輸入的首個行尾後清除 secret TX 分類，後續一般命令保留 TX WAL payload，且不重新開啟 RX 遮罩窗口。BC-16 與其已知限制不變。
- i311-f11：raw 輸入 chunk 維持單一 TX job；actor 將 secret 範圍帶到 writer，由 writer 將首個密碼行及其完整 CRLF／LFCR 行尾記為長度 META、後續一般內容記為 TX WAL，直接送出與 deferred replay 共用此分段。writer 確認第一個行終止 byte 後先發布提示世代已消耗，再等待 reader 排空。
- i311-f13：新 bridge 在 reader 啟動前依 actor 已接受的 profile matcher 初始化，並隨 `OpenBridge`／`ClaimCustody` 傳入開埠工作，避免 manager profile 鏡像更新前 reader 使用舊 matcher；adopt 不清除已辨識的提示世代。只有確認寫出行終止 byte 才消耗世代，結果不明時保留 secret 判定。human secret drain 逾時後由成功同步恢復行尾結算，最多額外遮一行；`secret_tx` 契約分列自動登入與手動輸入的 WAL 外層形狀。BC-16 與既有窗口限制維持不變。
