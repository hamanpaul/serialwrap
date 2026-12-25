---
type: fix
scope: file
---

`file pull` 的接收時限改為「距上次有效進展多久」（issue 441，BC-46，只適用 Rust）。原本在總時間到期就放棄：115200 鮑率拉 256 KiB 純傳輸約需 31 秒，沒有 `--chunk-timeout` 時預設 `max(profile timeout_s, 30)` 秒，必定回 `TRANSFER_TIMEOUT`。

- **時限**：秒數來源不變（`--chunk-timeout`，否則 `max(profile timeout_s, 30)`）；只要持續收到這次 pull 的 base64 內容行，或開始、結束標記，就繼續等。開始標記之前、結束標記之後的輸出，以及內容中夾雜的 kernel log、prompt 重畫等其他輸出不算進展；完全沒有輸出、只有 log、傳到一半停住之後只有 log，都在最後一次進展後 N 秒回 `TRANSFER_TIMEOUT`。
- **CLI**：`file pull` 沒有指定 `--timeout` 時等到 daemon 回覆（最多 630 秒：daemon 端回覆上限 600 秒加 30 秒餘裕），不再 5 秒就回 `TIMEOUT`；有指定時照使用者的值。daemon 停止或連線中斷時照舊立即返回。
- **不變**：encoder 探測與 md5 等前後步驟仍是一次的總時限；release、recover、shutdown 照舊立即中止；內容夾雜 log 時的成功或失敗判定、錯誤碼、JSON 欄位、`file push` 與 Python 0.4.x 都不變；1 MiB 的配置峰值與修正前相同。
- **總上限**：接收階段另有總上限，自送出 pull 命令起 `max(N, 600 秒)`（600 秒＝daemon 端 file.* 回覆上限），到達即回 `TRANSFER_TIMEOUT`、不寫本地檔；來源不會結束、停住後週期性出現形如 base64 的行時也一定結束，本地緩衝至多是總上限內收到的內容。
- **限制**：接收階段需要超過 600 秒的 pull（預設 N 下 115200 鮑率約 5 MiB 以上）會先在 600 秒收到 daemon 的 internal timeout，N ≤ 600 秒時傳輸隨後以 `TRANSFER_TIMEOUT` 結束；總上限之前要停止可用 `device release` 中止。
