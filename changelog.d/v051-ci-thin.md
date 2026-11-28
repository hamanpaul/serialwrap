---
type: fix
scope: tests
---
將長跑 observer 樣本測試改為完成六筆樣本後停止，以虛擬時鐘取代固定真實時間窗；同時保留至少四筆樣本須在原 0.3 秒窗口內完成的頻率判準與原有紀錄形狀斷言。

另將 UART writer 停滯測試的期限與每步等待等比例放大，並驗證總排空時間確實超過停滯期限；L1.5 update 測試改以 rig 私有 by-id 目錄的 inotify 事件確認連結移除與復原後各有一次新掃描，仍保留 3 秒窗口及零 TX 判準。console overflow 測試先持有兩個 console PTY，再以 h1 的明確 client_id detach，固定 line-buffered 測試前提。

依擁有者 OD-115，DF-23 黑箱測試改為只在 Rust 執行，並記錄 Python 0.4.x 的時序相依終態與偶發一次自動重試。
P7 coverage 在 Python A 輪的 rust-only 節點已由 selector 精確 deselect 時，仍要求 A JUnit 可解析；缺檔或 XML 損壞會回報明確的證據缺失 GAP，不再讓診斷程式中止。

補強 update 黑箱證據：僅掛入拋棄式 daemon 的 `opendir/closedir` trace，記錄 `opendir` 入口時間、PID、watcher TID、同一目錄 handle 與 link 狀態；掃描必須在 bridge 控制呼叫完成後開始。排空窗口使用啟動 CLI 子行程前的 monotonic 下界，並在 pause marker 後加入 150 ms observer 延遲驗證截止時間不被推後。舊版與新版 bundle 以各自版本輸入建置，rig 核對 manifest、版本與實際 executable。

console overflow 測試持續保留 16390-byte payload、2 秒零 RX 與 warning 斷言；ownership 異常先記錄，待 DUT TX、WAL、stderr 與 attach/detach 回應都擷取後才判 FAIL，並以受控 ownership 交錯鎖定診斷完整性。hosted Windows bridge 測試容忍狀態檔原子替換瞬間的 `PermissionError` 後重試同一等待上限。

ci-thin 雙版本更新驗收以同一乾淨 HEAD 的 `mkbundle.sh --version-override 0.4.1` 建舊版 bundle，再建目前版；準備器核對 CLI、manifest 與實際 daemon RPC 版本，並將 bundle 與 cargo artifacts 放在指定的 CARGO_TARGET_DIR 範圍內。

黑箱沙箱入口依實際 pytest 選取，為 tests/ 與 contract_blackbox 目錄及更新／回滾目標預先準備雙版本 bundle；collect-only、整檔 deselect 與不需 pair 的選取不觸發建置。測試結束後預設回收自動建立的 bundle pair，並保留小型來源與 manifest 雜湊報告；只有 SW_G5_KEEP_BUNDLE_PAIR=1 才保留完整 pair。
