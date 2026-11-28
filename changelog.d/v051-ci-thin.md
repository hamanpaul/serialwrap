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

ci-thin 雙版本更新驗收從同一乾淨 HEAD 建舊版與目前版 bundle；舊版由 HEAD 封存到指定 CARGO_TARGET_DIR 的隔離來源快照，只改快照內的 `VERSION`，不改寫目前 worktree 或其 Git 中繼資料。每次切換來源建置前僅清除共用 target 中的 `sw-proto`，避免沿用另一版來源內嵌的版本。準備器核對 CLI、manifest 與實際 daemon RPC 版本，並將 bundle 與 cargo artifacts 放在指定的 CARGO_TARGET_DIR 範圍內。

黑箱沙箱入口先用相同 pytest 參數收集選取結果，只在被選 item 的 fixture closure 含 `update_bundles` 時預建雙版本 bundle；單檔、目錄與 nodeid 選取一致，marker 與 `--deselect` 完整排除後不建置。使用者自己的 collect-only 與收集失敗直接交回 pytest，不觸發預建。測試結束後預設回收自動建立的 bundle pair，並保留小型來源與 manifest 雜湊報告；只有 SW_G5_KEEP_BUNDLE_PAIR=1 才保留完整 pair。

預收集與正式測試統一從 repo 根目錄解析 selector，並把 JUnit、resource report、coverage 與 pytest 輸出重導向到一次性探針目錄；預建失敗或正式 pytest 未啟動時，呼叫者的驗收檔不會被預收集覆寫。

預收集外掛在 pytest-cov 初始化 controller 前改寫覆蓋報告參數，並隔離 pytest 設定檔中的 `log_file`；即使建置器隨後失敗，原有 XML 報告與日誌仍保持不變。

sticky retarget 取消測試以既有 close／open hook 固定 actor 的取消事件發布點：pre-take 先確認 `RECOVERING`，post-take 收尾後再確認 `DETACHED`；避免 `BridgeOpened` 與 `DeviceDetached` 的採樣競態，同時保留取消後新路徑不得重開的斷言。
