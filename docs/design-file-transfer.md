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

工具探測、每個 chunk、md5、mv、清理與 pull 本體都是「送出一筆命令，等它做完，再決定下一步」，共用同一條規則（`file_transfer/result_mark.rs`）：**看到這筆命令自己印出的結果標記才算做完**。

- 不論成功或失敗，命令最後都會印出標記 `SW_XFER_<階段>_<42 + 結束碼>`：`…_42` 是成功，其他數字是失敗。讀 checksum 的標記是 `SW_<隨機值>_<42 + 結束碼>`，見下。pull 本體印的是 `===SW_XFER_END===` 或 `SW_XFER_ENCODER_FAILED_42`。
- 標記在命令文字裡是拆開寫的（`'SW_XFER_MV_'$((42+$?))`），命令回顯裡看不到完整的標記，所以不必分辨回顯。
- prompt 與回顯不能證明什麼：prompt 樣式可能命中命令自己的回顯（例如 `brcm-template` 的樣式會命中探測命令裡的 `2>`，或路徑裡的 `#`），也可能是前一筆命令遲到的 prompt；log 也可能把 prompt 蓋住。prompt 只決定什麼時候送下一筆命令。

| 結果標記 | 標記之後的 prompt | 判定 |
|---|---|---|
| 成功 | 看得到 | 成功，立即送下一筆 |
| 成功 | 被 log 蓋住，或沒有出現 | 至多再等 1 秒，仍是成功 |
| 失敗 | 看得到 | 立即回該階段的失敗碼 |
| 失敗 | 被 log 蓋住，或沒有出現 | 至多再等 1 秒，仍回該階段的失敗碼 |
| 沒有 | 任何情形 | 等到該階段的期限，回該階段的逾時碼 |

| 階段 | 失敗碼 | 逾時碼 |
|---|---|---|
| 工具探測 | `TARGET_DECODER_MISSING`／`TARGET_ENCODER_MISSING` | `TRANSFER_TIMEOUT`；這筆命令的回顯之後看得到 shell 錯誤時為 `TRANSFER_PROBE_FAILED` |
| chunk | `TARGET_DECODER_FAILED` | `TRANSFER_TIMEOUT` |
| md5 | `CHECKSUM_VERIFY_FAILED` | 同左 |
| mv | `MOVE_FAILED` | `MOVE_TIMEOUT` |
| pull 本體 | `TARGET_ENCODER_FAILED` | `TRANSFER_TIMEOUT` |

- 不受下列情形影響：板子不回顯、回顯分段或被 log 打斷；標記接在沒有換行的 log 後面，或後面直接接 log；標記逐字元到達，或從中間切開。
- 每次醒來（等待條件命中、任何新的 RX、期限到）都先判定，再決定繼續等待或搬移 pull 的讀取位置。等待共用該階段原有的期限，新的 RX 不會重新起算；標記之後等 prompt 的 1 秒也不超過這個期限。
- 命令文字本身就含有完整的標記時（例如遠端檔名叫 `SW_XFER_MV_42`），標記要獨立成行才算。讀 checksum 不用這條，它的標記帶這次傳輸的隨機值，檔名不會剛好相同。
- 例外只有一個：pull 已經開始收內容，而還沒走完的最後一行符合 prompt 樣式，並以工具探測做完時看到的 prompt 開頭，表示 shell 已回到 prompt（例如 `session recover` 送了 Ctrl-C），不會再有結果，立即回 `PULL_PARSE_FAILED`。只命中 prompt 樣式不算，log 收到一半（例如 `<6>`）也可能命中。prompt 每次都不同（例如含時間或上一筆的結束碼）的 shell 認不出來，照閒置期限逾時。
- 標記不會出現的情形一律等到期限：命令被截短、shell 語法錯誤、命令被 Ctrl-C 中斷，或標記本身被 log 從中間切斷。先前的版本在看到 prompt 時就判定失敗，回得比較快，但也會把還在執行或已經成功的命令判成失敗。
- 除了讀 checksum（見下），命令的形式是 `<命令> && : end; echo 'SW_XFER_<階段>_'$((42+$?))`。命令失敗時它不是最後一個，操作者的 shell 開了 `set -e` 也不會因此退出，結束碼照樣印得出來。`:` 的參數沒有作用，只讓長度與 Python 的樣板相同（工具探測少 3 個字元），所以 `max_console_line_chars` 的門檻與由它算出的 chunk 大小不變。每筆命令仍是一次往返。
- checksum 的命令是 `(set +ex; printf SW_ft-<前 4 位>'<後 4 位>=%s\n' "$(md5sum < <路徑>; echo SW_<前 4 位>"<後 4 位>_$((42+$?))")")`，push 與 pull 共用（`templates::checksum_command`）。兩處是同一個 8 位十六進位隨機值，每次傳輸不同。板子照原樣印出 md5sum 的輸出：前面緊接這次傳輸的標記 `SW_ft-<隨機值>=`，最後一行是結果標記。板端不切欄、不解讀。
  - 取值規則只有一條（`rx_match::checksum_in`）：只看這次傳輸的標記之後、結果標記之前（`result_mark::checksum_output`），逐行套用 Python 0.4.x 的規則——行首（可有空白與一個 `\`）、剛好 32 個十六進位字元、之後是空白或行尾。沒有這樣的行，或少了任何一個標記，都回 `CHECKSUM_VERIFY_FAILED`；標記之外的 digest 一律不看。
  - 回顯裡不會有這兩個標記：引號開在隨機值的正中間，命令文字裡沒有連在一起的隨機值。回顯不論折行或被幾段 log 打斷，log 不知道這次的隨機值就湊不出來。
  - 結果標記是這次傳輸的標記之後第一個**完整**的 `SW_<隨機值>_<42 + 結束碼>`；判定命令做完與取值用的是同一個。沒有隨機值的固定文字（檔名、md5sum 自己印的 `SW_XFER_MD5_64BIT=1` 等）都不是標記。不要求獨立成行，md5sum 的輸出沒有換行、前後黏著 log 都認得。
  - 這次傳輸的標記被 log 切斷時，看到結果標記就回 `CHECKSUM_VERIFY_FAILED`，不等到期限。
  - 與 Python 唯一的不同：這一段有兩個以上**不同**的合法 digest 時（log 剛好插進來），Python 取第一個，這裡不猜，回 `CHECKSUM_VERIFY_FAILED`。同一個 digest 重複出現不算。
  - 標記與 md5sum 的輸出由同一個 `printf` 印出，計算大檔期間的 log 不會插在中間。印出途中插進的 log 只要不切斷 digest 那一行，也不是另一個合法的 digest，照樣讀得到。digest 那一行被切斷、插進來的 log 又剛好是一行合法的 digest 時，兩者分不出來：讀到的是那一行，與內容不符，回 `CHECKSUM_MISMATCH`。
  - md5sum 讀 stdin，與遠端路徑裡的引號、空白、`\`、換行無關。md5sum 失敗、不存在或檔案打不開時沒有 digest，結果標記照樣印出它的結束碼。
  - 命令在子 shell 裡執行，不使用變數，先關掉 `-e` 與 `-x`，所有展開都在雙引號內，所以與操作者 shell 的選項、唯讀變數和 `IFS`（包括唯讀的自訂值）無關，也不影響它。
  - 這筆命令比 Python 的樣板長，但一定短於同一次傳輸的工具探測（push）或 pull 本體（pull），所以 `max_console_line_chars` 的門檻不變。
- 工具探測的 shell 錯誤只看這筆命令自己的輸出，也就是最後一次回顯之後的部分（`rx_match::own_output`）；不回顯的板子看全部。看得到回顯的結尾時從那裡算起，折行、重印或只剩結尾都認得；只看得到開頭（命令被截短，或結尾被 log 打斷）時從開頭算起。shell 的錯誤訊息也會引用命令：以 shell 的名稱開頭（行首或 prompt 之後的 `sh: `、`-sh: `、`ash: `、`bash: `、`-bash: `、`/bin/sh: ` 等）的行整行都是錯誤，裡面的命令片段或像 prompt 的文字都不算回顯。其他的行，開頭要在行首或 prompt 之後、結尾要在行尾，同一行的前面也不能有 shell 錯誤，才算回顯。例外是 prompt 裡的目錄名稱含有錯誤關鍵字（例如 `/tmp/permission denied# `）：符合 prompt 樣式並以 `#`、`$`、`>` 或 `%` 結尾時仍是 prompt。
- `file_transfer/templates.rs` 的樣板與 `rx_match.rs` 的判讀函式與 Python 同形，由 `contracts/golden/file_transfer.ndjson` 對照；Rust 送出前以 `templates::with_status` 轉成上述形式，讀 checksum 則改用 `checksum_command`。Python 0.4.x 不變（成功才印標記，以 prompt 判斷命令結束）。

### Pull 的時限（Rust 0.5.3 起，BC-46，issue 441）

- **接收階段（送出 pull 命令之後、看到結果標記之前）的時限是「距上次有效進展多久」**，不是總時間。秒數來源不變：`chunk_timeout_s`（CLI `--chunk-timeout`），未給時 `max(profile timeout_s, 30)`。原本以總時間計，115200 鮑率拉 256 KiB 純傳輸約需 31 秒，必定 `TRANSFER_TIMEOUT`。
- **有效進展**：含開始標記 `===SW_XFER_BEGIN===` 或結束標記 `===SW_XFER_END===` 的行；或位於兩標記之間、去掉前後空白後非空、只含 base64 字母表、`=` 只在結尾且至多 2 個、長度為 4 的倍數的行（強制搬走的無換行超長片段不檢查長度）。開始標記之前、結束標記之後的任何輸出，以及本體中含其他字元的行（kernel log、prompt 重畫、別的程式輸出）不重設計時；命令回顯以引號拆開標記，不算開始。判定只掃每輪新搬進本地緩衝的文字，不另外配置記憶體。
- **逾時**：完全沒有輸出、只有 log、傳到一半停住之後只有 log，都在最後一次進展後 N 秒回 `TRANSFER_TIMEOUT`（誤差至多一個 250 ms 輪詢片段）。計時以輪詢片段累計：沒命中 prompt 的等待一律等滿片段才返回，所以累計值不會比實際經過的時間長。`timeout` 為 0 時照舊只檢查一次。
- **總上限**：接收階段另以同一套片段自送出 pull 命令起累計，滿 `max(N, 600 秒)`（600 秒＝daemon 端 file.* 回覆上限 `sw_proto::constants::FILE_TRANSFER_REPLY_TIMEOUT_S`）即回 `TRANSFER_TIMEOUT`、不寫本地檔，即使一直有進展。來源不會結束（例如 `/dev/zero`）、停住後週期性出現形如 base64 的行、內容極慢地滴入，都一定在總上限結束；本地緩衝至多是總上限內收到的內容（固定秒數 × 鮑率），不隨來源持續的時間成長。取 max 使任何設定下都不比修正前的總時限 N 早結束。
- **判定不變**：本判定只決定何時放棄等待；成功與否仍由兩標記之間的完整內容解碼與 md5 比對決定，內容夾雜 log 時的結果與修正前相同。encoder 探測、md5 與清理等前後步驟仍是一次 N 秒的總時限。
- **中止不變**：release 與 shutdown 的 drain 取消傳輸等待，引擎在被取消的那次等待立即返回（`COMMAND_ABORTED_IN_FLIGHT`，不送 md5、不寫本地檔）；READY 的 `session recover` 照舊與傳輸並行送救援鍵，shell 回到 prompt 時 pull 立即結束（缺結束標記回 `PULL_PARSE_FAILED`，條件見上一節的例外）。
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
