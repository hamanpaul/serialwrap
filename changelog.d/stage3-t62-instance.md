---
type: feat
scope: stage3
---

Stage 3 T6-2 前置：Linux L2／L3 的 A/B 實例改為完全隔離，並收緊 manifest 規則與板子就緒檢查。A/B runner 目前仍不執行 L2／L3，接線在後續項目；L1.5 與 Windows 的行為不變。

- **manifest（只限 Linux L2／L3）**：不符下列任一項即以 `HARNESS_MANIFEST_INVALID` 拒收。
  - `endpoint` 必須是 107 位元組以內、正規化寫法的絕對路徑，而且上層沒有任何名為 `serialwrap` 的目錄（正式 daemon 的預設位置）。
  - 起停命令固定為本側 CLI 的 `--socket <endpoint> daemon start`／`daemon stop`。不再接受 `setup`：它會停掉機器上的正式 daemon 並切換安裝入口。
  - 每塊板恰有一個 `/dev/serial/by-id/` 路徑，並開啟實際獨占開啟的檢查。
  - 恰有一個 `default.yaml`；引擎樹必須凍結（L2 為 `regression`、`realhw`，L3 為 `realhw`、`tools/docker`）。
- **實例隔離**：移除外層全部 `SERIALWRAP_*` 與 tmux 變數，目錄、設定檔與 endpoint 都指向本側。PATH 拿掉含有 `serialwrap` 的目錄，`serialwrap-minicom`、`tmux`、`testpilot` 改走本側的包裝腳本。每側有一個隨機資源標記。凍結的 minicom router 必須與 CLI 內嵌的相同，否則 `HARNESS_ARTIFACT_MISMATCH`。
- **板子就緒**：reset 之前先核對每塊板的裝置路徑與 serial，READY 之後再核對一次。核對、reset、READY、指紋共用 420 秒，取代 Linux 原本各自的 120 秒上限。reset 的輸出留檔，並記錄停在哪一段與各段秒數。
- **清理**：`cleanup_instance` 可帶保留原因，此時不刪本側的 `/tmp` 目錄，供人工清理殘留時使用。
