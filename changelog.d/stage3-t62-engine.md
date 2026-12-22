---
type: fix
scope: stage3
---

Stage 3 L2／L3 接線前置（T6-2 PR A1），修正引擎與 adapter：

- L3 監管判讀：`systemctl is-active` 對不存在的 unit 在 systemd 255 回 rc 4，原本只接受 rc 3，因此一律拒跑；現在 rc 3 或 4 且 `inactive` 都算沒在跑，`is-enabled` 的條件不變。
- L2 報告：只接受凍結樹 plugin 產生的報告（plugin 記 `meta.plugin_root`）；複製報告只帶一般檔與目錄，連結、FIFO、socket、裝置檔與 `creds.env` 不複製並記在 `omitted_entries`。原本報告內的 by-id 連結會讓附件列冊判錯。
- 本側資源標記：有 `SW_STAGE3_RESOURCE_TAG` 時，regression 報告目錄與 `remote` 案的容器、網路名稱帶標記，清掃與取報告只認本側的標記；格式不符的標記在啟動引擎前判 INFRA。
- `f10-*` 案在設了 `SERIALWRAP_PROFILE_DIR` 時只讀該目錄的 `default.yaml`。

沒有 `SW_STAGE3_RESOURCE_TAG` 與 `SERIALWRAP_PROFILE_DIR` 時，`realhw`、`regression` 的行為照舊。
