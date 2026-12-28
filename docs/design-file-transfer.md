# Design: File Transfer Primitive (file.push / file.pull)

> 📌 **歷史快照**：#21 `file.push`/`file.pull` 已交付（功能仍在用）。本檔的 `### MCP` 段**已隨 #59 MCP 退役而不適用**——MCP adapter 已自 repo 移除，file transfer 僅經 RPC/CLI（`serialwrap file ...`）提供。現行對外契約以 `README.md` 與 `docs/serialwrap-spec.md` 為準，本檔僅留作歷史。

**Issue**: #21  
**Status**: 已實作（Phase 2，`feat/open-issues-phase2`）  

## 背景問題

過去沒有內建檔案傳輸機制。Agent 的替代方案（gzip+base64 inline、本地 HTTP server、sequential echo）既不可靠又慢。

## API

### CLI

```bash
serialwrap file push --selector COM0 --local /path/to/file --remote /tmp/file
serialwrap file pull --selector COM0 --remote /etc/config --local ./config
```

### MCP

```json
{"tool":"serialwrap_file_push","params":{"selector":"COM0","local_path":"/path/to/file","remote_path":"/tmp/file"}}
{"tool":"serialwrap_file_pull","params":{"selector":"COM0","remote_path":"/etc/config"}}
```

### RPC

- `file.push` → `{selector, local_path, remote_path, chunk_size?, checksum?}`
- `file.pull` → `{selector, remote_path, local_path?, chunk_size?}`

## 實作策略

### Push（host → target）

1. 讀取本地檔案，分割為 chunk（預設 2KB）
2. 每個 chunk：base64 編碼後送出 `echo '<b64>' | base64 -d >> /tmp/.sw_upload_<id>`
3. 所有 chunk 送完後：校驗 checksum（`md5sum` 或 `sha256sum`）
4. 將暫存檔 rename 到最終路徑
5. 透過 status callback 回報進度

### Pull（target → host）

1. 在 target 執行 `base64 < /path/to/file`
2. 透過 UART 分段擷取輸出
3. 解碼並寫入本地
4. 校驗 checksum

### 每筆命令何時算做完（Rust 0.5.3 起）

工具探測、每個 chunk、md5、mv、清理與 pull 本體都是「送出一筆命令，等它做完，再決定下一步」，共用同一套判定（`file_transfer/rx_match.rs` 的 `Completion`）。只看「命中 prompt」不夠：prompt 樣式可能命中命令自己的回顯（例如 `brcm-template` 的樣式會命中探測命令裡的 `2>`，或路徑裡的 `#`），也可能命中前一筆命令遲到的 prompt。

每筆命令成功時最後都會印出結果標記（`…_42`，pull 本體為 `===SW_XFER_END===`）。標記只有命令執行之後才會完整出現，所以優先看它：

| RX 的內容 | 判定 |
|---|---|
| 有結果標記，標記之後有 prompt | 做完，不看回顯 |
| 有結果標記，目前沒有任何 prompt（剛好被後來的 log 蓋住） | 做完 |
| 有結果標記，但命中的 prompt 都在標記之前 | 再等 prompt，至多 1 秒；期滿仍採用結果 |
| 沒有結果標記，最後一個 prompt 在回顯之後 | 做完，命令失敗；立即回該階段的錯誤碼 |
| 沒有結果標記，最後一個 prompt 在回顯開始之前或回顯之內 | 還沒做完，在同一個期限內等新的 RX |
| 沒有結果標記，目前也沒有任何 prompt（剛命中就被新的輸出蓋住） | 還沒做完，同上 |
| 沒有結果標記，有 prompt 但完全看不到回顯 | 至多等 1 秒看回顯有沒有開始；沒有就當作命令已經失敗 |

- 等待與該階段原有的期限共用，新的 RX 不會重新起算；到期回該階段原有的逾時碼（探測、chunk、pull 本體 `TRANSFER_TIMEOUT`，md5 `CHECKSUM_VERIFY_FAILED`，mv `MOVE_TIMEOUT`）。
- 最後一列是必要的代價：只收到一個 prompt 時，「前一筆命令遲到的 prompt」與「不回顯的板子已經做完」看起來相同。只影響看不到完整回顯開頭的情況（板子不回顯，或回顯開頭被 log 打斷），而且只在命令失敗時多等 1 秒；成功時有結果標記，立即完成。
- 「回顯之內」的判定：去掉 ANSI、空白與被退格蓋掉的字元後，到命中結尾為止的最後 12 個字元出現在命令文字中；回顯才剛開始、不足 12 個字元時，改看結尾是不是命令的開頭。「看得到回顯」則是找得到命令的前 12 個字元，所以把長行截短的板子照舊能立即判定失敗。
- 工具探測另外看 shell 錯誤：回顯開始之後出現的才算，回 `TRANSFER_PROBE_FAILED`。
- pull 本體的開始標記搬進本地緩衝之後，命令已在執行，命中 prompt 就是做完，不再重看整段內容。
- 已知限制：板子先由 tty 回顯整行、印出遲到的 prompt、再由 shell 重新回顯一次時，若第二次回顯還沒開始就先讀到那個 prompt，仍會當成命令失敗。

### Pull 的時限（Rust 0.5.3 起，BC-46，issue 441）

- **接收階段（送出 pull 命令之後、等到 prompt 之前）的時限是「距上次有效進展多久」**，不是總時間。秒數來源不變：`chunk_timeout_s`（CLI `--chunk-timeout`），未給時 `max(profile timeout_s, 30)`。原本以總時間計，115200 鮑率拉 256 KiB 純傳輸約需 31 秒，必定 `TRANSFER_TIMEOUT`。
- **有效進展**：含開始標記 `===SW_XFER_BEGIN===` 或結束標記 `===SW_XFER_END===` 的行；或位於兩標記之間、去掉前後空白後非空、只含 base64 字母表、`=` 只在結尾且至多 2 個、長度為 4 的倍數的行（強制搬走的無換行超長片段不檢查長度）。開始標記之前、結束標記之後的任何輸出，以及本體中含其他字元的行（kernel log、prompt 重畫、別的程式輸出）不重設計時；命令回顯以引號拆開標記，不算開始。判定只掃每輪新搬進本地緩衝的文字，不另外配置記憶體。
- **逾時**：完全沒有輸出、只有 log、傳到一半停住之後只有 log，都在最後一次進展後 N 秒回 `TRANSFER_TIMEOUT`（誤差至多一個 250 ms 輪詢片段）。計時以輪詢片段累計：沒命中 prompt 的等待一律等滿片段才返回，所以累計值不會比實際經過的時間長。`timeout` 為 0 時照舊只檢查一次。
- **總上限**：接收階段另以同一套片段自送出 pull 命令起累計，滿 `max(N, 600 秒)`（600 秒＝daemon 端 file.* 回覆上限 `sw_proto::constants::FILE_TRANSFER_REPLY_TIMEOUT_S`）即回 `TRANSFER_TIMEOUT`、不寫本地檔，即使一直有進展。來源不會結束（例如 `/dev/zero`）、停住後週期性出現形如 base64 的行、內容極慢地滴入，都一定在總上限結束；本地緩衝至多是總上限內收到的內容（固定秒數 × 鮑率），不隨來源持續的時間成長。取 max 使任何設定下都不比修正前的總時限 N 早結束。
- **判定不變**：本判定只決定何時放棄等待；成功與否仍由兩標記之間的完整內容解碼與 md5 比對決定，內容夾雜 log 時的結果與修正前相同。encoder 探測、md5 與清理等前後步驟仍是一次 N 秒的總時限。
- **中止不變**：release 與 shutdown 的 drain 取消傳輸等待，引擎在被取消的那次等待立即返回（`COMMAND_ABORTED_IN_FLIGHT`，不送 md5、不寫本地檔）；READY 的 `session recover` 照舊與傳輸並行送救援鍵，shell 回到 prompt 時 pull 以命中 prompt 結束（缺結束標記回 `PULL_PARSE_FAILED`）。
- **CLI 等待**：`file pull` 沒有指定 `--timeout` 時等 630 秒（daemon 端 file.* 回覆上限 600 秒加 30 秒餘裕，`sw_proto::constants::FILE_PULL_CLI_TIMEOUT_S`），daemon 的回覆一定先到；有指定時照使用者的值。daemon 停止或連線中斷時連線關閉或出錯，CLI 立即返回；daemon 卡住而連線不斷時至多等 630 秒。`file push` 不變（5 秒）。
- **已知限制**：
  - 本體中剛好形如 base64 的 log 行（例如全英數且長度為 4 的倍數）會被當成進展而延長等待，至多到總上限；這種行同時混進內容，解碼或 md5 比對失敗，不會靜默成功。
  - 接收階段需要超過 600 秒的 pull（預設 N 下 115200 鮑率約 5 MiB 以上）：呼叫端在 600 秒收到 daemon 的 internal timeout 錯誤；N ≤ 600 秒時傳輸隨後在總上限回 `TRANSFER_TIMEOUT`、不寫本地檔，N 大於 600 秒時在 N 秒內收完者仍在背景完成並寫檔。總上限之前要停止可用 `device release` 中止。
  - `--chunk-timeout` 的 help 文字（「整段 base64 讀取的逾時秒數」）受 Python CLI help golden（`contracts/cli_help/`）約束，未改字；語意以本節與 README 為準。
- Python 0.4.x 不變（仍是總時間，CLI 預設等 5 秒）。

### 設計要點

- **Chunk size**：須控制在 UART buffer 上限內（每行 ~2KB 安全）
- **Progress**：在 status 回傳 chunk count / total
- **Resumable**：中斷時可檢查既有暫存檔大小
- **Binary safety**：base64 編碼處理二進位檔案
- **Cleanup**：成功或明確取消後清除暫存檔
- **傳輸中 TX 被拒**（OD-62，比照 BC-03）：drain、世代過期或取消時停止送出；本次傳輸零寫出回 `FLUSHED_BY_RECOVERY`，已寫出 ≥1 byte 回 `COMMAND_ABORTED_IN_FLIGHT`（push 附 `chunks_sent`／`chunks_total`）；boot quiet 回 `AUTOBOOT_QUIET`（SC-03）。「已寫出」以整段傳輸共用的操作 permit 累計（`UARTBridge.operation_permit`）。回 `COMMAND_ABORTED_IN_FLIGHT` 時比照一般命令（BC-03）於映射當下寫 `command_aborted_in_flight` WAL META（`source=system`；`cmd_id` 為傳輸的 cmd_id 前綴 `ft-<8hex>`，由 `push_file`／`pull_file` 附在被拒的例外上；`confirmed_tx_bytes` 為整段累計、等於該傳輸各子命令 TX 紀錄的 payload 長度總和）

## 曾考慮的替代方案

- **ZMODEM/XMODEM**：serial console 太複雜，需要相容接收器
- **scp/rsync**：需要網路連線，不一定可用
- **tar pipe**：一次性，不可恢復

## 前置條件

- Session 必須處於 `READY` 狀態
- Target 必須有 `base64`、`md5sum` 或 `sha256sum`
