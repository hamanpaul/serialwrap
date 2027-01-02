---
type: refactor
scope: build
---
縮小 `serialwrap` 執行檔：核對內建的 Unicode 名稱表時改用小型的 CRC-32 計算，不再連進 16 KB 的加速查表；核對內容與結果不變（issue 514）。
