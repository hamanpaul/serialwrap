---
type: fix
scope: stage3
---

Stage 3 L2／L3 接線前置（T6-2 PR A1、A2），修正引擎與 adapter：

- L3 監管判讀：`systemctl is-active` 對不存在的 unit 在 systemd 255 回 rc 4，原本只接受 rc 3，因此一律拒跑；現在 rc 3 或 4 且 `inactive` 都算沒在跑，`is-enabled` 的條件不變。
- L2 報告：只接受凍結樹 plugin 產生的報告（plugin 記 `meta.plugin_root`）；複製報告只帶一般檔與目錄，連結、FIFO、socket、裝置檔與 `creds.env` 不複製並記在 `omitted_entries`。原本報告內的 by-id 連結會讓附件列冊判錯。
- 本側資源標記：有 `SW_STAGE3_RESOURCE_TAG` 時，regression 報告目錄與 `remote` 案的容器、網路名稱帶標記，清掃與取報告只認本側的標記；格式不符的標記在啟動引擎前判 INFRA。
- `f10-*` 案在設了 `SERIALWRAP_PROFILE_DIR` 時只讀該目錄的 `default.yaml`。
- bench 鎖：`realhw`、`regression` 收到 `SW_STAGE3_BENCH_LOCK_FD` 時，沿用執行器傳入的已上鎖描述子；描述子無效、不是同一個鎖檔、沒有上鎖或由別人持有時拒跑，不退回自行取鎖。
- 熱插拔案（`p1-hp-cycle`、`p1-hp-reorder`）：設定有 `endpoint` 鍵時，每次 `usbipd detach`／`attach` 前核對 BUSID、serial 與宣告的 by-id 路徑，第一次 detach 前核對全部板子；不成立就不動作，判 FAIL `usb_identity_unconfirmed`。也不再 release Windows 端持有的裝置，L3 設定範本的 `win_serialwrap_exe` 不是空字串就拒跑。
- 殘留 daemon 掃描（POSIX）：`exe` 讀不到的行程，全部執行緒都已結束（殭屍）或檢查途中整個消失時略過，不再讓整側記 `leaked daemon unknown`；只要還有一個執行緒在跑就照舊判定。兩個 suite adapter 的收尾掃描結果不明時每 0.2 秒重查、最多 10 秒，取得有效結果就不再重查。

沒有 `SW_STAGE3_RESOURCE_TAG`、`SERIALWRAP_PROFILE_DIR` 與 `SW_STAGE3_BENCH_LOCK_FD`，設定也沒有 `endpoint` 鍵時，`realhw`、`regression` 的行為照舊。
