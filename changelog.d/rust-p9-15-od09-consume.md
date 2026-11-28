---
type: feat
scope: stage3
---
移植 OD-113 的 Stage 3 OD-09 凍結結果唯讀消費端，核對既有 freeze 報告、acceptance SHA、凍結來源欄位與候選長跑最早開跑時刻；由 P2 `check_frozen_before` 推導結果，不手寫 PASS。候選清單收斂為 Stage 1B 與 2.4，兩個舊 S3 長跑 ID 僅保留歷史讀取，不再允許新登記。P2 登記端與 Stage 3 消費端接受呼叫端傳入的帳本路徑及歷史前綴 SHA-256／筆數，並以鎖、位元組 I/O、尾端 LF 檢查及 fsync 保護追加歷史。交接 T6 與 T14B：由 manifest 或 run context 傳入相同的歷史錨點與 checkout 外正式帳本路徑；T15 不指定正式帳本位置，也不在 checkout 內建立正式帳本。
