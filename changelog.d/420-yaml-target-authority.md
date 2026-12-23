---
type: fix
scope: session
---

YAML `targets` 的裝置宣告改為 COM 的權威（Rust daemon，BC-34；issue 412、420）。

- **帳密不再送到別塊板**：0.5.2 以前（含 Python 0.4.x），YAML 明列的板子離線時（拔掉，或 daemon 啟動時沒插），插入另一塊板會占走該 target 的 COM，並**用該 target 的帳號與密碼登入新板**；占用寫進 `state.json`，重啟後仍然有效，原板插回只拿到別的 COM，之後對該 COM 或 alias 下的命令都打到新板。**如果你曾在 YAML target 的板子離線時插過別塊板，該 target 的帳密可能已經送到那塊板上，請評估是否需要更換密碼。**
- 現在 YAML target 的 `device_by_id`（Windows 為 COM 名稱）是真實裝置宣告時——位於 by-id／by-path 目錄之下（`SERIALWRAP_BY_ID_DIR`／`SERIALWRAP_BY_PATH_DIR`）、以 `/dev/` 開頭，或形如 `COM<數字>`——該 target 離線也不會被占用：新板只繼承動態 session 的空槽，沒有就走動態偵測取下一個空 COM；動態 session 已達 `max_sessions` 時忽略新板並警告。原板插回仍是 YAML 指定的 COM。判斷用 YAML 原始宣告值。
- 寫佔位值（例如 `placeholder`）的 target 照舊由第一塊插入的板子自動綁定；之後該 target 已有 binding override（自動綁定或 `session bind` 寫入，兩者無法區分），離線時同樣不會被別塊板占用，要換板請用 `serialwrap session bind`。曾以 `session bind` 改綁的 target 離線時也不會被占用。
- **舊占用紀錄的還原**：`state.json` 的 `bindings` 留著與 YAML 宣告不同的 override 時，daemon 無法分辨那是 0.5.2 的占用還是你自己 `session bind` 的結果，所以沿用，並在每次啟動記一筆 WARNING，寫明 COM、宣告值與現值。要改回 YAML 宣告，執行 WARNING 裡的 `serialwrap session bind --selector <COM> --device-by-id <宣告值>`。原板插回後若已拿到另一個 COM（動態 session），這個命令會回 `DEVICE_ALREADY_BOUND`；這時停 daemon、備份 `state.json` 後刪除 `bindings` 中該 YAML target 的項目（鍵為 `<profile>:<COM>`）再啟動，原板就回到 YAML 指定的 COM。YAML 宣告的是 by-path 或 `/dev/` 路徑時，override 可能正是同一塊板的 by-id 路徑（見下方已知限制），這種情況不要還原，否則那塊板會比對不到。
- **YAML target 改 profile 名稱後的 RELEASED 列（issue 412）**：`device_by_id` 不變、只改 profile 名稱時，`state.json` 裡舊 session id 的 RELEASED 列原本會重建成另一個同 COM 名稱的 session、占住同一裝置，新 target 永遠停在 DETACHED。現在啟動時該列改歸現在宣告同一裝置的 target，維持 RELEASED（之後 `device attach` 用 YAML 的 profile，passthrough 零 TX），移除舊 id 的 released、binding 與自動 alias（`profile_pins` 不動），記一筆 WARNING 與 WAL META `released_row_migrated`。target 已有自己的 RELEASED 列時保留目標的、丟棄舊列。target 的 override 指到別的裝置，或同一裝置被兩個 target 宣告時不搬移，照舊由舊列重建。連續重啟結果相同。
- **已知限制**：Linux 的裝置掃描先掃 by-id、再掃 by-path，並以實體路徑去重，所以同時有 by-id 與 by-path 連結的板子只以 by-id 路徑出現。YAML 宣告這塊板的 by-path 或 `/dev/tty…` 路徑時，daemon 比對不到它（0.5.2 與 Python 0.4.x 也一樣比對不到，只是過去會靠「改綁離線 session」碰巧接上，也可能接到錯的 target）；0.5.3 起這塊板改走動態偵測、target 維持 DETACHED。請改宣告 by-id 路徑；兩塊同款晶片的 by-id 相同、只能用 by-path 區分時，請以 `serialwrap session bind` 綁定，並在換插孔後確認。
- `state.json` 格式不變，0.5.2 可讀回；Python 0.4.x 行為不變。
