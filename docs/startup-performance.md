# 啟動與安裝驗證的效能約束（C8）

`daemon start`、自動啟動、監管模式的啟動，以及更新流程等待 daemon
就緒或結束時，先立即查詢，再依 5、10、20、40、50 ms 的間隔重試；後續間隔
維持 50 ms，最後一次等待以剩餘期限截斷（Y1）。原有的逾時錯誤、健康判定、
handoff 與 drain 條件維持原樣。啟動中的子行程若已結束，優先回報結束狀態，
不把另一個可連線的 endpoint 當成該子行程已就緒。

檔案雜湊只在同一次 CLI 命令內重用（Y2）。快取鍵包含路徑、裝置、inode、
大小、mtime 奈秒與 ctime 奈秒；讀取前後的身分必須一致才寫入快取。缺少任一
身分資料、讀取失敗或讀取期間改寫時，下一次驗證重新讀取。命令結束即丟棄快取與暫存內容。com0com 的彙總算法維持原樣，以完整檔案清單、
各檔案身分及路徑前綴另行快取；彙總與單檔驗證共用已讀取的內容。
來源與安裝位置使用不同的鍵，因此複製到 staging 後仍從 staging 重新讀取驗證；
後續 journal、rollback 與安裝核對的判定不變。

POSIX 使用檔案 metadata 的裝置、inode 與奈秒時間。Windows 使用 volume serial、
file index、檔案大小與 `FILE_BASIC_INFO` 的 LastWriteTime、ChangeTime，將 100 ns
單位換算為奈秒；取得失敗就停用該檔案的快取（Y5）。此設計不以 Windows 的
建立時間代替變更時間。Windows 執行期驗收須由原生環境另行完成。

`doctor` 保留既有檢查順序、名稱與結果；manifest 宣告 Python 退役時沿用 BC-29，
不啟動 Python／PyYAML 子行程。健康 RPC 的逾時為 2 秒，連線被拒仍立即回報（Y3）。

這次調整沒有刪除、搬移或合併任何 fsync（Y4）。檔案寫入、rename、目錄同步、
journal 階段及 crash point 的先後順序維持不變，復原與 rollback 仍逐次驗證（Y6）。

可重複的驗證使用 `crates/sw-cli/tests/startup_c8.rs` 的假時鐘、成功讀取計數與
同步事件計數。`file_digest` 單元測試另逐一改變六個快取鍵欄位，驗證換位置、
換檔、改寫及跨命令皆重新讀取。效能比較以這些計數為準；實際毫秒數受主機負載
影響，只作參考。
