---
type: fix
scope: tests
---

收斂容器假板 TestPilot 測試台第三輪審查（V053-5d631ff-1～6）；防的是意外（子步驟失敗、檔案沒產生、跑錯版本、漏跑、等錯條件），不防刻意竄改子報告。

- **案例→分片清單**：彙整端以固定的「分片 → 案例」清單核對子報告，案例放錯分片、多報、少報、重複、未宣告或未知分片一律 FAIL。
- **rm-topo profiles**：每個拓樸各自量測候選出貨 profiles 樹摘要與 daemon 實際使用的測試 profile（`tools/docker/remote_tunnel_test.sh` 新增量測、`testpilot_report.py measure-profiles`），量不到或與候選 manifest 不符即 FAIL。
- **啟動檔模式**：比對 `runtime_sha256` 或 `image_sha256` 由候選 manifest 決定，子報告模式不符即 FAIL。
- **p1-con-busy**：每頁 WAL 處理完即判斷、期限內必結束；prompt 規則取自該板 profile（`profile test`），拿不到規則在輸入前 FAIL 並寫明。
- **p1-ho-cycle**：先證明本次 minicom 實際持有該 tty 才開始交接，`DEVICE_STILL_HELD.pids` 必須與已觀測持有者相符，證明不了就 FAIL。
