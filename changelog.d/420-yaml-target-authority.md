---
type: fix
scope: session
---

YAML `targets` 的裝置宣告改為 COM 的權威（Rust daemon，BC-34；issue 412、420）。

- **帳密不再送到別塊板**：0.5.2 以前（含 Python 0.4.x），YAML 明列的板子離線時（拔掉，或 daemon 啟動時沒插），插入另一塊板會占走該 target 的 COM，並**用該 target 的帳號與密碼登入新板**；占用寫進 `state.json`，重啟後仍然有效，原板插回只拿到別的 COM，之後對該 COM 或 alias 下的命令都打到新板。**如果你曾在 YAML target 的板子離線時插過別塊板，該 target 的帳密可能已經送到那塊板上，請評估是否需要更換密碼。**
- 現在 YAML target 的 `device_by_id`（Windows 為 COM 名稱）是真實裝置宣告時——位於 by-id／by-path 目錄之下（`SERIALWRAP_BY_ID_DIR`／`SERIALWRAP_BY_PATH_DIR`）、以 `/dev/` 開頭，或形如 `COM<數字>`——該 target 離線也不會被占用：新板只繼承動態 session 的空槽，沒有就走動態偵測取下一個空 COM；動態 session 已達 `max_sessions` 時忽略新板並警告。原板插回仍是 YAML 指定的 COM。判斷用 YAML 原始宣告值。
- 寫佔位值（例如 `placeholder`）的 target 照舊由第一塊插入的板子自動綁定；之後該 target 已有 binding override（自動綁定或 `session bind` 寫入，兩者無法區分），離線時同樣不會被別塊板占用，要換板請用 `serialwrap session bind`。曾以 `session bind` 改綁的 target 離線時也不會被占用。
- **舊占用紀錄的還原**：`state.json` 的 `bindings` 留著與 YAML 宣告不同的 override 時，daemon 無法分辨那是 0.5.2 的占用還是你自己 `session bind` 的結果，所以沿用，並在每次啟動記一筆 WARNING，寫明 COM、宣告值與現值。要改回 YAML 宣告，執行 WARNING 裡的 `serialwrap session bind --selector <COM> --device-by-id <宣告值>`。原板插回後若已拿到另一個 COM（動態 session），這個命令會回 `DEVICE_ALREADY_BOUND`；這時停 daemon、備份 `state.json` 後刪除 `bindings` 中該 YAML target 的項目（鍵為 `<profile>:<COM>`）再啟動，原板就回到 YAML 指定的 COM。YAML 宣告的是 by-path 或 `/dev/` 路徑時，override 可能正是同一塊板的 by-id 路徑（0.5.2 改綁時寫下的）：daemon 啟動時這塊板在線、裝置掃描確認兩者是同一塊板，就不記上面那筆 WARNING，直接照宣告值接上並清掉這筆 override（另記一筆清除通知），不必手動還原；板子不在線時照記 WARNING 並寫明可能是同一塊板，之後上線確認時同樣自動清掉。
- **YAML target 改 profile 名稱後的 RELEASED 列（issue 412）**：`device_by_id` 不變、只改 profile 名稱時，`state.json` 裡舊 session id 的 RELEASED 列原本會重建成另一個同 COM 名稱的 session、占住同一裝置，新 target 永遠停在 DETACHED。現在啟動時該列改歸現在宣告同一裝置的 target，維持 RELEASED（之後 `device attach` 用 YAML 的 profile，passthrough 零 TX），移除舊 id 的 released、binding 與自動 alias（`profile_pins` 不動），記一筆 WARNING 與 WAL META `released_row_migrated`。target 已有自己的 RELEASED 列時保留目標的、丟棄舊列。target 的 override 指到別的裝置，或同一裝置被兩個 target 宣告時不搬移，照舊由舊列重建。連續重啟結果相同。
- **同一塊板的其他路徑**：Linux 的裝置掃描先掃 by-id、再掃 by-path，以實體路徑去重，同一塊板只以一個路徑出現（通常是 by-id）；現在掃描會把被略過的連結一起帶出，YAML 宣告這塊板的 by-path、另一個 by-id 連結或 `/dev/…` 實體路徑時，daemon 認得是宣告的板，接回宣告它的 target（用該 target 的 profile），不另建動態 session、不寫 binding override、不記占用 WARNING。只認同一次掃描中解析到同一個實體裝置的路徑，別塊板（包括插在同一集線器其他埠的板子）不會被當成宣告的板；by-path 宣告的是插孔，換插孔後就不是同一個宣告。兩個 target 分別宣告同一塊板的不同路徑時只有一個取得（與同一裝置被兩個 target 宣告相同）。`device.list` 照舊列出掃描保留的路徑。自訂 udev 規則建立、不在 by-id／by-path 目錄下的 `/dev` 連結不在比對範圍內。
- **等待裝置名稱穩定**：udev 常先建 by-id、稍後才建 by-path 連結。有 YAML target 以真實裝置宣告、而它的板子不在線時，新插入的板子會先等名稱連續兩次掃描相同（約多等 1 秒；名稱一直變時最多 3 秒）才走動態偵測，期間宣告的名稱一出現就直接接回宣告的 target，不會先被動態 session 接走；等待中拔掉的板子不留任何紀錄。等待期間手動接上（`device attach`、`session attach`、`session recover`、`session clear`、`session bind`）的板子就歸那個 session，不會在宣告的名稱出現時被轉走；`device attach`、`session attach`、`session recover` 開埠失敗則繼續等待。沒有這種 target 時不延遲；daemon 啟動時板子已插著、連結已齊全也不會多等。
- **已知限制**：板子已由動態 session 接上之後才出現宣告的名稱時（by-path 連結晚於上述等待才出現），daemon 不在線上換手、不中斷該 session，只記一筆 WARNING，寫明板子目前的 COM、宣告它的 COM 與宣告值；拔插或重啟 daemon 後才會回到宣告的 COM。宣告的 target 自己以舊的同板 override 在線時，同樣不重新開埠，下次 attach（含 `session clear`、`session recover --force`）或重啟時才照宣告值接上並清掉 override；`device release` 之後的 `device attach` 仍照 override 接上，override 留到之後的一般 attach 或重啟才清掉。
- **沒有人接上的板子**：動態 session 認領了板子、但開埠失敗而停在 DETACHED 時，之後出現宣告的名稱就直接回宣告的 COM，不必拔插；該 session 留在 DETACHED，原本的錯誤訊息不變。
- **修正接上後又立刻斷開**：daemon 自動把板子改綁到某個 COM 並重新接上時（YAML target 清掉舊 override，或新板接手動態 session 的空槽），背景作業收尾可能誤刪該 session 剛登記的開埠紀錄，結果埠開成功後又被關掉，session 停在 `DETACHED`（`ATTACH_FAILED:OSError`）而且不會自動重試。現在背景作業只清理自己的紀錄。
- `serialwrap session bind` 指定的名稱若是線上某塊板的別名（例如 by-path），而該板由另一個 session 持有，與指定正式名稱相同，回 `DEVICE_ALREADY_BOUND`，不會中斷那個 session；同一 session 改用自己所持板子的別名照常允許。
- `state.json` 格式不變，0.5.2 可讀回；Python 0.4.x 行為不變。
