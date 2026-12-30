---
type: fix
scope: realhw
---
實機案例 `p1-cmd-file` 的板端工具探測改為 `base64` 或 `openssl` 其一可用即可，與產品行為一致；原本只認 `base64`，在只有 `openssl` 的板子上一律 SKIP。檔案由 256 KiB 改為 64 KiB，Python daemon 的 RX 視窗才放得下；分段改為 192 bytes，避開 prplOS console 約 505 字元的單行上限；時限改為 300 秒。另外檢查 `file pull` 的結果，以及傳檔期間每次狀態查詢都有回答。
`rm-live-*` 的對端容器在設有 `SERIALWRAP_CLI_BUNDLE_DIR` 時掛入受測安裝包並使用它的 CLI，與 `rm-topo-*` 一致，不再要求映像內建 `serialwrap`。
