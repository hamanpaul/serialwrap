# 0.5.3 量測台使用說明

`scripts/rust/bench_v053/` 是 0.5.3 的可重跑量測與判定工具（stdlib Python，POSIX 量測；只有體積檢查與報告重算可在其他平台執行）。
它回答三件事：**體積、效率、記憶體**比 0.5.2 好多少倍，以及這個倍數**能不能算數**。

入口：

```bash
python3 -m scripts.rust.bench_v053 <子命令> --base-bin <0.5.2 的 bin 目錄> --cand-bin <候選的 bin 目錄> [選項]
# 或
python3 scripts/rust/bench_v053/run.py <子命令> ...
```

`--base-bin`、`--cand-bin` 各是一個含 `serialwrapd` 與 `serialwrap` 的目錄。

## 子命令

| 子命令 | 量什麼 | 備註 |
|---|---|---|
| `size` | 執行檔與安裝包大小（原樣、剝符號後、gzip／xz 重壓、Windows 另列） | 決定性量測：一輪即可，不受 load 與行程數限制 |
| `idle` | 閒置 CPU 與喚醒次數（0／1／4／8 條 session、1 個 console、4 條連線） | 預設 60 秒；`--long` 改為 25 分鐘連續量 |
| `rpc` | `health.status`、`session.list`、CLI `daemon status` 等 RPC 成本 | `health.status` 每次查詢間隔 ≥5 秒，防止靠快取變快 |
| `command` | 命令額外延遲、16 KB 輸出、console 回顯 | 假板回應固定，兩版相同 |
| `rx` | 115200 baud 持續接收、boot-quiet 窗口、整批灌入的每 MB CPU | 兩個 guard 列只防退步 |
| `wal` | 63 MiB WAL 的啟動、最新 50 筆、尾端範圍查詢、單次 `wal.range` 峰值記憶體 | WAL 樣板為固定內容，兩版逐位元組相同 |
| `startup` | 1／4／8 條 session 的啟動到可用 | |
| `mgmt` | 已安裝入口的 `daemon start`、`doctor`、`setup`，以及外部安裝包再安裝 | 兩側都需完整安裝包；一律在空的 user＋pid＋mount＋net namespace 內跑，做不到就是證據不足 |
| `memory` | 閒置、READY、4／8 條 session、1000 命令後、5 次 capture 後、重啟峰值的 RSS／anon | |
| `mixed` | 多 session 同時收發的混合負載 CPU | |
| `all` | 依序跑上面全部 | 耗時很長，只在安靜的主機上跑 |
| `report` | 讀一個或多個原始 JSON 重新判定並輸出 | 不採信檔內寫的 verdict，一律由原始輪次重算 |
| `size-gate` | CI 用的體積上限檢查 | 見「CI 體積上限」 |

常用選項：

- `--rounds N`：輪數，預設 4（兩組 ABBA）；少於 3 輪一律「證據不足」。**請用偶數輪**：校準實測同一對裡後跑的一側系統性較慢，奇數輪（例如 3）讓某一側多先跑一次，倍數會偏離 1.0；奇數輪仍可執行，但報告會標註「輪數為奇數」。
- `--quick`：最短設定，只用來確認子命令可用。**quick 資料（例如 8 MiB 的 WAL 套在「64 MiB WAL」的列上）一律不得作產品判定**：非校準列判「證據不足」，`report` 重算也一樣。
- `--long`：`idle` 改為 25 分鐘連續量（預設 60 秒）。計畫要求閒置要有一次連續量 25 分鐘，所以**閒置列只有 `--long` 的資料能判定**；60 秒資料的閒置列判「證據不足」（只作診斷，不輸出倍數）。`--long` 不再多做整輪暖機（worker 內仍有暖機秒數），也不影響其他子命令。
- `--only SCENARIO[,SCENARIO]`：只量指定的 scenario（名稱見 `metrics.json` 的 `scenario` 欄，例如 `idle_s8`），其餘列照實標「本次未量測」＝證據不足；用於把 25 分鐘的閒置量測限縮在少數 scenario。
- `--pidns {both,host,only}`：閒置與掃描類指標另在**空 PID namespace** 量一次（用 `unshare`）。做不到就不產生資料，該列判「證據不足」，不會退回有雜訊的主機環境冒充。
- `--wait-quiet SEC`：每輪前最多等 SEC 秒讓 load 降下來；等不到就照實量，最後判 INVALID。
- `--out DIR`：輸出目錄，預設在 `/tmp` 底下新建。**輸出含主機名稱，不得放進版本庫、也不得提交**。
- `--keep`：保留沙箱目錄，除錯用。

## 工作成果驗證（W1～W5）

每筆數字都要有完成證據。CLI 必須結束碼為 0、輸出完整 JSON 且 `ok: true`；RPC 同樣要求
`ok: true`，再核對各情境的成果。核對在計時或 CPU 取樣結束後進行，失敗只留下原因與輸出摘要，
不回傳該筆毫秒數。worker 異常退出、收尾失敗或殘留行程也會清除該次數值。

- 查詢：ping 必須有 `pong`；session 的筆數、COM 與初始裝置集合必須相符；status 必須是本次 daemon 的 PID、執行狀態與 session 數。
- 命令：只接受無錯誤的 `done`，輪詢有總期限；echo 與短 cat 必須包含完整預期輸出。大輸出另以送端完成紀錄及全量 WAL 證明傳輸完成，stdout 依 Python 基線的 131,072 字元視窗核對尾段，並依 BC-22 裁掉已知字面 prompt（含同行尾綴）；必要 post-TX RX 被視窗裁掉時必須回 `partial=true`，不能把契約允許的視窗裁切當成傳輸失敗。capture 逐頁讀完，依基線逐塊 `clean_text`、略過空塊後重播保留與正常淘汰；錯誤內容、游標或不明終態均拒收。
- RX／混合負載：核對假板實送量與 WAL 實收量；boot-quiet 必須實際觀測到靜默窗。混合負載另外核對每個命令時槽與 console 收到的完整內容。
- WAL：依沙箱原始 WAL 核對查詢的序號、筆數與 payload；文字查詢依 Python 基線的文字正規化規則比對。空回應不能充當完成證據。
- 隔離：HOME、TMPDIR、XDG 與 SERIALWRAP 路徑不可缺漏，解析 `..` 與 symlink 後仍須留在沙箱；建立目錄前先檢查。PATH 第一段必須是沙箱替身，只允許沙箱與標準系統目錄；systemctl、loginctl、sudo、journalctl 都是假指令。

大輸出與 capture 的固定 1／2／4／10 MB 負載使用獨立核對後釘住的 SHA-256，摘要涵蓋命令回顯、全部負載與字面 prompt。
固定列為 `[12345.678901] wlan0: STA aa:bb:cc:dd:ee:ff IEEE 802.11: associated (aid 1)` 加 CRLF，
每 65,536 bytes 重新從列首填充，末塊裁至指定 bytes；摘要不在量測時呼叫假板產生器推導。
因此即使送端、WAL 與 capture 同時出現等長錯誤內容，也無法取樣。未登記摘要的負載一律拒收。
capture 的 `from_seq` 必須晚於送出前水位，且分別不晚於命令 TX 與第一筆 RX；UART 已寫入後，RX 可以先於 TX 確認紀錄落入 WAL。
`last_seq` 必須等於最後一筆實際納入的非空 RX 序號。完整設定要求五個互異 capture ID，記憶體取樣前仍須逐一按原 ID 重新讀完五份成果。

`mgmt` 必須同時指定 `--base-bundle`、`--cand-bundle`，接受完整版本目錄或含 `versions/` 的發行根目錄。
工具先核對 manifest、SHA256SUMS、runtime／Python 樹／資產摘要及兩個執行檔的身分，再複製到沙箱內執行；
缺少安裝包就回報「缺少安裝包」，不退回裸執行檔。兩側各自在全新安裝根目錄進行初次安裝，之後量：

| 指標 | 入口與完成條件 | 門檻 |
|---|---|---|
| `mgmt.setup_rerun_ms` | 外部安裝包的 setup 再安裝；須有成功 update 步驟、正確版本目錄、清單、current-release 與安裝入口 | 沿用 170 ms |
| `mgmt.setup_installed_ms` | 已安裝入口重跑 setup；須有 applied 紀錄且安裝仍完整 | 僅公布 |
| `mgmt.doctor_ms` | 已安裝入口；整體成功、必要 checks 完整，Python／PyYAML 有實際版本 | 沿用原門檻 |
| `mgmt.daemon_start_ms` | 已安裝入口；本次 socket 回報正確 PID、版本、WAL 路徑且預期 session 全部 READY | 沿用原門檻 |

```bash
python3 -m scripts.rust.bench_v053 mgmt \
  --base-bin <基準 bin> --cand-bin <候選 bin> \
  --base-bundle <基準完整安裝包> --cand-bundle <候選完整安裝包> \
  --quick --rounds 1 --out /tmp/sw.bench-mgmt
```

原始 JSON 只新增排程紀錄的 `run_details`（輪次、側別與 extras）；管理情境在 extras 的
`validated_outputs` 留下已驗證 JSON，`rejected_outputs` 保留拒收時的 JSON、原始輸出與錯誤；
未產生數字的原因放在 `unreported`。既有欄位不變，舊原始檔仍可
使用 `report` 重算；新增欄位不會替舊資料補上完成證據，也不會讓缺輪或 quick 資料通過。

## 公平性與隔離

- **雜湊核對**：基準的 `serialwrapd`、`serialwrap` SHA-256 內建（0.5.2），開跑前核對，不符就拒跑（結束碼 3）；候選可用 `--cand-sha256 NAME=HEX` 指定期望值。量測結束後再核對一次，期間若被改動則整次作廢。
- **交錯**：每個 scenario 先各暖機一次（結果丟棄），再依 ABBA 交錯執行，抵銷時間漂移與「後跑較慢」的位置效應；每個 worker 開跑前先 `sync`，避免前一次的寫回拖累下一次；任何一次 worker 失敗都記為該輪錯誤，不會被悄悄略過。
- **同樣的假板與 WAL**：每個 worker 以自建 PTY 假板驅動拋棄式 daemon；Q／C 規則（50 ms＋64 字元時間）兩版相同；WAL 樣板固定內容。
- **隔離**：`HOME`、`XDG_*` 與所有 `SERIALWRAP_*_DIR` 都指到 `/tmp/sw.*` 底下的沙箱，環境從空字典建起；服務管理指令換成一律失敗的替身。結束後以 `/proc/<pid>/exe` 與沙箱路徑掃殘留行程，有殘留就整次結果作廢。不會連到常駐 daemon，也不碰任何實體序列埠。主程序收到 SIGTERM、SIGINT 或 SIGHUP 時會先終止 worker 與拋棄式 daemon、刪掉沙箱，再以結束碼 130 離開，**不輸出報告**（不留下看似完整的半套資料）；worker 被 SIGKILL 時由殘留掃描補上。
- **作廢規則（INVALID）**：任一項成立，該列標 INVALID 且**不輸出倍數**——主機 1 分鐘 load 超過 4、基準三輪差距超過 10%、兩版行程數差超過 10%。
- **證據不足**：缺輪、輪數不足 3、任一輪出錯、中位數為 0 或非有限值、沒有 load 或行程數紀錄，一律判證據不足，同樣不輸出倍數。出錯的輪次不會被丟掉。
- **量測設定檔**：每筆原始資料帶 `profile`（`quick`／`full`／`long`）。quick 與「非 `--long` 的閒置列」不得作產品判定（見上）；**沒有 `profile` 紀錄的動態指標資料（舊版原始檔、手寫資料）一律判證據不足**，需用目前的量測台重新量測。決定性的大小量測不需要。每筆資料另帶實際使用的參數快照（`params`），判定時逐筆核對 `profile` 與參數是否相符：任何參數小於完整設定（例如標 `full` 卻只有 8 MiB 的 WAL）、標 `long` 的閒置列時長不足 1500 秒、或缺參數紀錄，一律判證據不足。
- **限值必須有效**：load 上限、各項差距上限都必須是有限且不小於 0 的數字（`--load-limit nan` 與 `inf` 一律被拒，結束碼 2）；原始檔裡壞掉的限值（NaN、無限、型別錯誤）重算時整組回到計畫限值。load 或行程數紀錄含 NaN、無限或負值時判證據不足，不當成「安靜」。
- **CPU 計數**：CPU 一律取**行程層級**的累計 CPU 時間（POSIX CPU clock，ns 解析度，含窗內已結束的執行緒），並與 `/proc` 的 tick 計數交叉核對；取不到、倒退或兩者不一致就讓該次量測出錯（證據不足），不以「存活執行緒加總」替代。自願切換（喚醒數）沒有行程層級計數：窗內有執行緒結束時其切換數已丟失，喚醒數只是下限，該列不輸出（證據不足）。
- **執行檔路徑**：`--base-bin`／`--cand-bin` 先解析成絕對路徑再交給 worker（worker 與 daemon 會切換工作目錄）。
- **指標表**：判定只認版本庫內的 `scripts/rust/bench_v053/metrics.json`。用 `--metrics` 換別份表（例如調低擁有者目標）的資料，非校準列一律判「證據不足」；原始資料記錄的指標表雜湊與判定時不同也一樣。

## 判定欄位

每列輸出：指標、基準、候選、倍數、**擁有者目標**（10× 或 100×）、**本版門檻**、判定。

倍數＝基準中位數 ÷ 候選中位數，**只截尾、不進位**（9.995 顯示 9.99×，不會變 10.00×）。

| 判定 | 條件 |
|---|---|
| 達標 | 倍數達擁有者目標，**且**滿足本版門檻 |
| 只過本版門檻 | 滿足本版門檻，但倍數未達擁有者目標 |
| 未達 | 不滿足本版門檻 |
| 證據不足 | 見上節；不輸出倍數 |
| INVALID | 見上節；不輸出倍數 |
| 校準 | 基準與候選是同一個檔案（見下節）；不是產品判定 |

沒有擁有者目標的 guard 列（只防退步）最高只能是「只過本版門檻」。未達 10×／100× 的列不會出現「達標」。

## 校準模式

把同一個檔案同時當基準與候選（例如 0.5.2 對 0.5.2），倍數應約為 1.0，用來檢查量測台自己有沒有系統性偏差。此時判定欄寫「校準」，並標明偏差是否在 ±10% 內。

- 只有校準模式允許用 `--load-limit`、`--min-rounds` 放寬限值（在有其他工作的主機上也能確認量測台可用）。非校準時給這兩個選項會被拒絕（結束碼 2）。
- 放寬過的資料用 `report --plan-limits` 以計畫限值重算，會因 load 過高而 INVALID；不能拿放寬限值的結果當產品結論。
- Markdown 報告會多一節「校準偏差」，統計倍數與 1.0 的差在 ±10% 內、超出與不適用的列數，並點名超出的列。基準與候選本來就不同格式的列（例如 gzip 原包對 xz 重壓）標為不適用，不計入偏差；請看同格式列。

## 輸出

每次量測寫兩份：`<stem>.json` 與 `<stem>.md`。JSON 帶主機資訊、commit、兩版執行檔雜湊、每輪原始值、load 與行程數紀錄、放寬標記、量測設定檔、指標表雜湊與作廢原因；Markdown 是同一份資料的判定表。

作廢原因（`void_reason`）隨 JSON 保存：`report` 讀回重算時，被作廢的資料仍是 INVALID，不會因為重算而變成倍數。

commit 在開跑時與結束時各記一次（`meta.commit`、`meta.commit_end`）；兩者不同（例如量測途中提交了新程式碼）時，Markdown 會標出「量測期間 commit 變動」。受測執行檔的雜湊另外核對，不受影響。

```bash
# 重新判定（以計畫限值）
python3 -m scripts.rust.bench_v053 report /tmp/sw.bench-out.X/wal-*.json --plan-limits
```

`report` 可一次合併多份分次量測的資料，但**只合併同一次量測**：主機、commit、基準與候選的 SHA-256、基準標籤、校準旗標與限值必須一致，否則拒絕合併（結束碼 2、不輸出任何檔案）；有身分紀錄的資料也不得與沒有身分紀錄的資料合併。不同候選的資料請分別出報告。同一列重複出現時後者覆蓋前者；被作廢的那一份，其列仍各自標 INVALID（全部都作廢才整份作廢）。

## CI 體積上限

`size-gate` 對 `--bin-dir` 內的執行檔**複本**剝符號後比對 `scripts/rust/bench_v053/size_limits.json` 的門檻，不動 bundle 本身。CI 的 `rust.yml` 在建置 Stage 2 bundle 後執行一次。

- `mode: "fail"`（目前）：任一檔超過上限即結束碼 1。
- `mode: "warn"`：超限只輸出 `::warning::`，結束碼 0；只供調整期間暫時使用。
- 缺檔、strip 失敗屬基礎設施錯誤，不論模式一律結束碼 2。

## 限制

- 量測需要安靜的主機（load ≤4）與能建立 user＋pid namespace 的核心；否則結果會是 INVALID 或證據不足，這是設計，不是 bug。
- `idle --long` 對每個 scenario 的每輪每版各跑 25 分鐘，整個 `idle` 的總時間很長；正式取證前先用 `--quick` 確認環境，再排程跑。
- Windows 的體積可由 `size` 的 `--*-win-*` 選項量；Windows 的效率與記憶體基準目前沒有，不在本工具範圍。

## C5 第二段：RPC 接受與保持連線

原生 RPC listener 與 server stream 使用 `RpcWake`：Linux 以 `poll` 等待 socket 與 eventfd，Windows 以 `WSAPoll` 等待 socket 與 loopback 通知 socket。正常閒置不設期限；收到停止通知即返回，已進入 handler 的請求照原本的寫回期限收尾。128 條連線滿額時等連線結束通知，不再每 10 ms 重查；描述元耗盡等 accept 錯誤仍有 50 ms 退避，停止可中斷退避。

行長上限、EOF 殘行、pipelining、慢速讀取者與停止後的寫回預算沿用原定義。既有的 100 ms 讀取 timeout 只負責停止輪詢，並非每行請求的總期限；原生後端改由通知負責停止。自訂 PAL listener／stream 若未實作新增等待方法，維持原 50／100 ms 相容輪詢；產品的 Linux UDS／TCP 與 Windows TCP 均實作事件等待，沒有原生 RPC 的輪詢退回路徑。裸 `std::net::TcpStream` 由自訂 Windows listener 交回時，也維持 100 ms 相容讀取，避免 clone 讀者取走可讀資料後進入無期限阻塞；正式 `WinRpcServerStream` 維持非阻塞事件等待。Windows 是否實際在 50 ms 內喚醒仍須 Windows 原生實跑，交叉編譯不視為該項證據。

本段回歸位於 `crates/sw-daemon/tests/v053_rpc_waits.rs` 與 `sw-pal` 的 `rpc_transport::wake` 測試，並以既有 framing 案例保護連線上限與背壓。同步使用明確通道／OS 事件，30 秒逾時僅為失敗保護。效能對照需使用本段起點與候選的固定 release 執行檔，分別量 0 session 與 1 session 加 4 條保持連線，保留 CPU、各執行緒喚醒與 ping 延遲；60 秒原始樣本的用途及 INVALID 判準仍依前述量測規則。

通知資源在從 backlog 接受下一條連線前取得；若配置失敗，保留尚未接受的連線並進入可由停止中斷的 50 ms 退避，不會因額外通知配置而丟掉已接受的請求。daemon 在 bind 前以可失敗的介面建立 acceptor 通知；失敗走既有啟動收尾，不 panic、不留下 socket 路徑。

UDS 與 TCP 的回歸各自記錄真正交給 OS 的 poll 期限；移除任一 accept／read 的事件覆寫均須轉紅。退避使用正式流程共用的時鐘接點，假時鐘驗證 50 ms 絕對期限不被提早通知縮短或重設；停止案例在 pending 鎖內回報已登記等待後才發通知。量測本段 ping 時另以候選／起點 ≤1.05 判定，通用量測台的 1.1 倍門檻不足以證明本段通過；不得據此修改通用 judge。

## D7：每個命令的固定成本與混合負載

起點為 `c6040afdd`（產品碼同 `abc2f5fd5`）。原始計數、各執行檔的來源 commit 與 SHA-256 在[本輪計數](rust-rpc-v053-d7-counts.json)。次數是原因證據；毫秒與 KiB 是單次或少數幾次的參考值，不取代正式量測。

### 一個命令的喚醒與呼叫

`echo` 命令，每 10 ms 查一次 `command.get` 到完成，平均每命令 8 筆 RPC；16 個命令取平均。計數在 libc 的函式入口，不含 glibc 自己的內部呼叫。各列為每命令次數，括號是主要來源（0.5.2 欄為 0.5.2 的行號）：

| 執行緒 | 0.5.2 | 起點 |
|---|---|---|
| RPC 連線 | 喚醒 17.0；`recv` 9.4（`framing.rs:336`）、`send` 8、`sched_yield` 4、futex 2.1 | 喚醒 9.0；`getsockopt` 8（`rpc_transport/posix.rs:37`）、`poll` 8（`wake.rs:78`）、`recv` 8（`rpc_transport/posix.rs:57`）、`send` 8（`framing.rs:219`）、`sched_yield` 4、futex 2 |
| 命令執行 | 喚醒 4.6；`statx` 12、`sched_yield` 8、futex 7.6、`write`＋`access` 2 | 喚醒 5.8；`sched_yield` 28.3（`uart_bridge.rs:5479` 佔 20.3）、`statx` 12（`wal_fs/posix.rs:158`、`:169`）、futex 7.8、`write`＋`access` 2 |
| UART 寫入 | 喚醒 2.0；`statx` 12、futex 7、`write`＋`access` 4 | 喚醒 2.1；`statx` 12（同上）、futex 5（`tx_writer.rs:1803`）、`write`＋`access` 4 |
| session actor | 喚醒 27.1；`sched_yield` 102、futex 34.9（`session_manager.rs:7399`） | 喚醒 4.3；futex 13.6（喚醒 `uart_bridge.rs:599`、等待 `mailbox.rs:904`） |
| UART 接收 | 喚醒 3.4；`statx` 6、futex 7.4、`poll` 3.4、`write` 3、其他 2 | 喚醒 1.0；futex 3.6、`write` 3（`wal_fs/posix.rs:69`）、`statx` 2、`poll` 1、`read` 1 |
| console | 喚醒 3.6；`readlink` 128.8、`poll` 3.5、其他 6.3 | 喚醒 2.3；`poll` 2.3、`read` 2.3、`write` 1.5、`send` 1.5 |
| 接受連線 | 喚醒 5.3；`poll` 5.3 | 0 |
| 其餘定時執行緒 | 喚醒 21.5（事件投遞 12.8、回收 5.1、事件比對 2.6、`ttyMCU` 0.8、裝置監看 0.3） | 裝置監看 0.1 |

16 KB 輸出命令、每 1 ms 查一次（約 48 筆 RPC），以 ptrace 計入全部系統呼叫：

| 每命令 | 0.5.2 | 起點 | 本輪 |
|---|---:|---:|---:|
| `getsockopt` | 0 | 48.3 | 0 |
| `poll` | 10.1 | 54.0 | 53.4 |
| `recvfrom` | 54.7 | 48.2 | 47.6 |
| 其餘合計 | 266.4 | 260.7 | 267.2 |
| 全部 | 331.1 | 411.2 | 368.2 |

「其餘」以 futex、`sendto` 與 `sched_yield` 為主，前後兩者隨排程變動；起點與本輪在這一列的差不是產品改動造成的。

### `getsockopt` 已消除，`poll` 沒有回到 0.5.2 的次數

起點的連線每次讀取前先向核心查一次讀取期限，再 `poll`，然後才 `recv`。本輪由連線自己記住期限，`getsockopt` 降為 0；接受已就緒的連線時也不再多 `poll` 一次，每條新連線由 3 次降為 2 次。

0.5.2 的連線直接阻塞在 `recv`，所以 `poll` 是 0。同樣的做法實作並量測過（計數檔的 `rejected`），兩者都是 0 次，但成本反而較高，已撤回。單一連線一問一答、間隔 1 ms，各版逐輪交錯，取 5 輪中位數：

| 每筆 | 0.5.2 | 起點 | 阻塞 `recv` | 本輪 |
|---|---:|---:|---:|---:|
| 連線執行緒自願切換 | 1.99 | 1.00 | 1.99 | — |
| 連線執行緒 CPU µs | 55.7 | 52.9 | 58.2 | — |
| 往返 p50 µs | 139.9 | 126.1 | 142.4 | — |
| 另一時段：切換 | 2.00 | 1.00 | — | 1.00 |
| 另一時段：CPU µs | 46.9 | 48.2 | — | 45.6 |
| 另一時段：往返 p50 µs | 113.5 | 104.5 | — | 101.2 |

原因是 Unix socket 的行為：對端讀走回應時，核心以「可寫」事件喚醒送出端 socket 上的等待者。`poll` 只等可讀，會濾掉這個事件；阻塞的 `recv` 濾不掉，每筆多醒一次。以最小的 C 程式比較四種等待方式得到相同結果：Unix socket 上 `recv` 每筆 2.00 次切換、35.4 µs、往返 74.1 µs，`poll`＋`recv` 為 1.00 次、31.9 µs、60.8 µs；伺服端改成不回覆，`recv` 的切換就回到 1.00。TCP 沒有這個差別。`epoll_wait` 的成本與 `poll` 相同，只是換了名稱。

所以 0.5.2 的「0 次 `poll`」是用每筆多一次喚醒換來的。目前保留每次等待一次 `poll`；依次數計，它沒有達到「不高於 0.5.2」。

停止、處理中、半行、半關閉、逾時與非阻塞 socket 的行為由 `crates/sw-daemon/tests/v053_rpc_waits.rs` 與 `crates/sw-pal/tests/v053_rpc_syscalls.rs` 檢查，後者直接攔截 `poll` 與 `getsockopt` 計數。Windows 的讀取路徑原本就在記憶體內記住期限，沒有改動。

### 混合負載一分鐘的組成

起點依各段分別量測後換算（負載 1～3），單位為 ms/min：

| | 0.5.2 | 起點 |
|---|---:|---:|
| 閒置（2 session、1 console） | 389.0 | 10.9 |
| 命令 6 次 | 14.1 | 11.0 |
| `session.list` 1 次 | 4.8 | 0.6 |
| `health.status` 1 次 | 11.3 | 5.0 |
| 20 秒整批接收，攤到每分鐘 | 184.9 | 124.8 |
| 合計 | 604.1 | 152.2 |

正式情境 `mixed_main` 各跑一次（300 秒）：

| ms/min | 次序 | 1 分鐘負載（前→後） | 合計 | UART 接收 | session actor | console | RPC 連線 | 命令執行 |
|---|---|---|---:|---:|---:|---:|---:|---:|
| 起點 | 1 | 3.1→1.4 | 157.2 | 82.2 | 41.6 | 13.3 | 6.5 | 6.2 |
| 0.5.2 | 2 | 1.0→0.6 | 652.2 | 133.7 | 176.8 | 177.4 | 23.0 | 6.5 |
| 起點 | 3 | 8.0→6.2 | 165.6 | 87.1 | 44.6 | 12.9 | 6.1 | 6.3 |
| 本輪 | 4 | 5.2→1.3 | 160.1 | 83.8 | 43.0 | 12.7 | 6.0 | 6.5 |

起點已低於參考目標 190 ms/min，所以沒有再改接收路徑。起點與本輪的差在單次量測的變動範圍內，不當成改善。先前公布的 2,401 與 275 ms/min 是另一次量測，與這裡的差距原因沒有查明，兩組數字不能相減或相除。

### 其他門檻的單次參考值

| 情境 | 起點 | 本輪 | 門檻 |
|---|---:|---:|---:|
| 匿名 KiB：0 READY | 700 | 712 | 830 |
| 匿名 KiB：1 READY | 1,212 | 1,224 | 1,560 |
| 匿名 KiB：4 READY | 2,236 | 2,180 | 3,150 |
| 匿名 KiB：8 READY | 3,572 | 3,536 | 4,950 |
| 命令額外延遲 ms | 0.635 | 0.678 | 0.8 |
| console 回顯 ms | 0.573 | 0.638 | 不變慢 |

daemon 剝除符號後 4,975,256 bytes，上限 5,067,526。延遲與回顯各只有一次取樣，差距 0.04～0.07 ms 分不出是變動還是變慢，須由正式量測判定。

### 擷取門檻的兩種落點

5 份背景擷取後的匿名頁（門檻 2,970 KiB）不是單一數值。未掛探針的取樣：起點 2,636、2,676、2,680、2,680、2,992 KiB，本輪 2,628、2,948、2,964、2,980、2,996 KiB。兩版都有低、高兩群，也都有超過門檻的樣本。連同下述記錄 arena 的取樣，各 11 次：

| 次數 | 起點 | 本輪 |
|---|---:|---:|
| 高群（2,948 KiB 以上） | 3 | 9 |
| 超過 2,970 KiB | 3 | 6 |

原因是 glibc 限制為兩個 arena 時，每個新執行緒輪流分到其中一個，結果取決於啟動時各執行緒的先後。記錄每個執行緒的 arena 之後（起點 6 次、本輪 6 次），高群全部出現在 UART 寫入執行緒落在第二個 arena 的時候：它落在第二個 arena 時，起點 3,028、3,056，本輪 2,968～2,992 KiB（5 次）；落在主 heap 時，起點 2,640、2,644、2,680，本輪 2,620 KiB；另有一次起點為 2,912，當時 session actor 也在主 heap，是第三種組合。上表本輪偏多，所以另外把兩版各重啟 60 次、只看分配：它落在第二個 arena 的次數是起點 34 次、本輪 35 次。因此上表的偏斜較可能來自分配的隨機性。限制為一個 arena 時兩版都沒有高群：起點 2,700、2,700，本輪 2,692、2,732 KiB。

沒有看到本輪改變分配機率的證據。但起點與本輪都不是每次通過這個門檻，正式量測可能落在任一群。

## C6 接收熱段的可重複計數

`crates/sw-core/tests/c6_rx_counts.rs` 以記憶體 WAL、假時鐘及同步消費的 hub 入口，分別送入 11～60 bytes 小塊與 4096 bytes 大塊，各跑 console 寫出開／關。量測範圍為 WAL append、RX 視窗及 hub 入列；不包含 reader、actor、hub 執行緒的排程與 PAL 原生 syscall，不能當成完整 daemon 的效能證據。計數包含替身保存寫入紀錄的配置；比較時必須使用相同替身、相同輸入及相同取樣範圍。

使用指定 `CARGO_TARGET_DIR`，經 `light-slot cargo test -p sw-core --features test-fakes --test c6_rx_counts -- --nocapture` 執行。輸出依序列出 size／路徑身分／目錄權限／handle 身分／unlink 的 PAL 查詢數、配置次數與請求位元組、hub 喚醒、condvar 通知及視窗截斷掃描字元數。配置次數包含 realloc；位元組是累計請求量，不是常駐記憶體。CPU ticks 與 wall time 僅供參考，負載超過 4 時不採用時序數字。

設定 `C6_NATIVE_DIR` 為自己建立的暫存目錄時，同一案例改用 `NativeWalFs`；四種情境各自建立子目錄，仍不開序列埠、不連 daemon。`C6_TRACE_BEGIN`／`C6_TRACE_END` 標記界定暖身之後的熱段，供只追蹤自己啟動之測試的 syscall 工具排除建構與輸出成本。原生模式的 PAL 替身計數為零，應以 syscall trace 解讀檔案成本。console 與 UART 仍是替身；不把其記憶體操作算成原生裝置 syscall，也不把同步 hub 消費算成真實執行緒排程。

Linux x86_64 可用 `scripts/rust/c6_trace_syscalls.py <c6_rx_counts 測試執行檔> --nocapture` 經 `heavy-slot` 計數；先以 cargo 的 `--no-run --message-format=json` 取得本 checkout 建出的測試入口，並把 `C6_NATIVE_DIR` 指向新的暫存目錄。計數器只 fork/exec 指定程式及追蹤其新執行緒，不接受既有 PID；標記自身不計入，子程序失敗會原樣傳回。trace 會改變時序，其 CPU／wall time 不作效能判定。`FakeClock::advance_now` 本身每塊會做一次 futex 通知，須與產品的 RX 等待者通知分開解讀。

相容性防線：`c6_wal_line` 保留 test-fakes 舊組行器與 base64 編碼器，對打隨機字串、跳脫及各種尾端長度；core 的 `c6_` 測試涵蓋 Unicode 截斷、清除、健康狀態及等待者登記。`rx_observer_wiring`／`rx_reader` 的 C6 案例以每批事件送達作為完成條件，驗證 WAL、observer、capture 與 console 的位元組及順序。這些案例的假裝置不支援短等待，因此固定走逐段發布；合併發布另見下節「C9 低速接收合併」。

實作維持每次 append 對目錄、WAL 與 mirror 的現況觀察及既有身分核對頻率。兩個檔案與目錄權限可各自變動，嚴格「每筆最多兩次狀態查詢」尚待裁決，不能以快取目錄權限冒充完成。console hub 同樣保留逐批喚醒：PTY 已建立但尚未被人開啟時也會保存部分輸出，跳過 fan-out 可能改變日後開啟所見內容。

### C6 完整執行緒路徑

`c6_rx_pipeline_counts` 保留原 `c6_rx_counts` 的同步熱段量測，另外用 `ActorRig` 啟動正式 reader、actor、ConsoleHub 與 TX worker。UART 與 console 使用記憶體替身；`C6_NATIVE_DIR` 指定本次隔離目錄時，WAL 使用 `NativeWalFs`。四種情境仍為 11～60 bytes／4096 bytes，各自搭配 console 開／關；每塊注入後等待追蹤器確認交付完成，下一塊才注入，沒有固定 sleep。30 秒只作卡住的失敗保護。這裡的全速情境表示完整 4096-byte 讀取塊，逐塊 barrier 會限制吞吐，不能用其牆鐘時間宣稱實際 UART 吞吐。

```bash
# 建置與整段量測須使用工作線指定的 heavy-slot 與 CARGO_TARGET_DIR。
cargo test --locked -p sw-core --features test-fakes --release --test c6_rx_pipeline_counts --no-run
C6_NATIVE_DIR="$TMPDIR/pipeline" C6_TRACE_WORKERS=1 python3 scripts/rust/c6_trace_syscalls.py \
  <上述命令產生的測試執行檔> --exact c6_full_rx_pipeline_counts --nocapture --test-threads=1
```

配置計數涵蓋區段內所有工作執行緒的 `alloc`、`alloc_zeroed`、`realloc` 請求，排除協調執行緒；包含替身與靜止判定的工作執行緒成本。syscall 的 `C6_SYSCALLS` 為所有受追蹤執行緒加總（包含協調端），`C6_SYSCALL_WORKERS` 另按 Linux 執行緒名稱列出 reader／actor／hub，避免把測試協調成本誤認為產品成本。futex 依操作碼拆分；`hub_wakes` 為正式 HubTap 的呼叫次數，`condvar_notifies` 為正式 RX 視窗通知次數。`trim_scanned` 只計截斷維護的掃描，不代表 regex／prompt 比對的掃描。配置與 syscall 都包含同步、替身及觀測成本，應以同一測試台比較起點／候選，不可視為原生 UART 的絕對成本。

C6 收尾（X14～X17）：hub 空閒時第一塊 RX 立即喚醒；處理後開啟 50 ms 尾端合併視窗，到期沒有新 RX 就關閉，沒有 RX 不額外排定 50 ms 週期。關窗與入列共用排序鎖。快速 holder 查詢僅在處理 RX 時執行、每 50 ms 最多一次；事件開關退回時視為有人，逐塊喚醒，實際掃描仍由既有 3 秒 peer scan 負責。控制前後共用每輪 64 塊 RX 配額，未達界線的控制保留於隊首；`hub_batches` 只有當輪確實處理 RX 才增加。`console_hub` 的 `c6_x14`、`c6_x15`、`c6_x17` 與 `c6_batch` 回歸以假時鐘及交握驗證這些條件。

tracer 會交付受測程式的訊號（含 SIGTRAP），明確拒絕缺段、巢狀、多段與未結束標記；Python `-O` 不會停用這些檢查。受測程式失敗時保留其退出碼，資料不能當作通過證據。

X2 的查詢預算由獨立 `x2_append_file_status_query_budget` 斷言驗證；保留全部即時觀測的現況會失敗，不能用刪檔重建相容性測試通過取代成本上限。X4 另有原始碼守門；只把 `trim_to_limit` 的快取讀取還原成 `self.text.chars().count()`，該守門就必須失敗。

## C9 低速接收合併

115200 baud 時板子的輸出一小段一小段到，成本取決於「處理幾次」。規則與情況表見 `serialwrap-spec.md` 的「低速接收合併」。

**起點的成本組成**（115200 baud、每 4 ms 一塊 46 bytes、30 秒 345,600 bytes、約 7,500 塊、沒有 console；每執行緒 CPU 取自 `/proc/<pid>/task/*/schedstat`，切換次數取自 `status`，系統呼叫由追蹤器另外計數）：

| 執行緒 | 一般：CPU（占比）／自願切換 | 開機靜默：CPU（占比）／自願切換 | 每塊系統呼叫 |
|---|---|---|---|
| reader | 647 ms（65%）／7,710 | 468 ms（62%）／7,528 | 8.89：`statx` 2.77、`futex` 喚醒 2.04、`write` 2.00、`read` 1.00、`poll` 1.00、`access` 0.08 |
| actor | 296 ms（30%）／7,644 | 243 ms（32%）／8,630 | 3.09：`futex` 喚醒 2.05、等待 1.04 |
| console hub | 47 ms（5%）／620 | 37 ms（5%）／896 | 0.89：`write` 與 `sendto` 各 0.36、`read` 與 `poll` 各 0.08 |

每塊資料都讓 reader 與 actor 各醒一次、寫 WAL 與 mirror 各一次。以占比換算，正式結果的 2,544 ms/MB 約有 1,660 在 reader、760 在 actor、120 在 hub。`read` 與 `poll` 各一次是立即讀走資料的底價，其餘都能隨處理次數減少，因此改為合併發布、不延後讀取。閒置時沒有這些成本，不需要改。

**受測程式**（以 bundle 的 manifest 取 revision，並核對執行檔實際內容；CPU 與指令數的樣本附上這兩項，計數樣本以腳本內的 bundle 路徑對回 manifest）：

| | revision | `serialwrapd` 的 SHA-256 |
|---|---|---|
| 起點 | `9373c8529` | `6f09d221b1f89d20861e66454bc9ee9cf5aa4cf246d38dfaa798eb2ac844ebad` |
| 合併後 | `ccd00ff65` | `e1de8a8e15d6e430fe04210cede28b0e7ba79cbf3ab0df4544c08bca1c058f51` |

**合併之後**（同一負載 6 秒，1,502 塊）：

| 每塊次數 | 起點 | 合併後 |
|---|---|---|
| WAL 筆數（未追蹤時） | 1.00 | 0.25（382 筆） |
| reader 系統呼叫 | 8.89 | 4.70：`statx` 1.42、`poll` 1.19、`read` 1.00、`write` 0.68、`futex` 喚醒 0.34、`access` 0.07 |
| actor 系統呼叫 | 3.09 | 1.03 |
| console hub 系統呼叫 | 0.89 | 0.47 |
| 合計 | 12.88 | 6.21 |

開機靜默窗口的合計為 12.87 → 6.22。追蹤器會拖慢程式、使部分小段錯過窗口（追蹤時為 0.34 筆），所以未追蹤時的系統呼叫只會更少。檔案檢查規則沒有改；每筆 WAL 的 `statx` 變多，是因為每筆相隔較久，較常走到期的完整檢查。閒置 8 秒時，actor 與 console hub 的系統呼叫次數與起點相同。

**使用者態指令數**（同一負載整段；硬體計數，幾乎不受主機忙碌程度影響；115200 各取兩次、開機靜默各取一次）：115200 為 1.202 億 → 7,000 萬（0.58 倍），開機靜默為 1.256 億 → 7,770 萬（0.62 倍）。逐段解碼、清理與判定仍照每次讀取各做一次，減少的是寫檔、喚醒與事件分派，以及開機判定只搜尋新到的內容；核心態的減少見上面的系統呼叫次數。

**CPU 參考值**（起點與候選各兩次、依起點、候選、候選、起點交錯；取樣時主機另有工作，1 分鐘負載 2.1～11.1，**不能作為判定**，正式數字須在安靜主機上量測）：

| 項目 | 起點 | 合併後 | 倍數 |
|---|---|---|---|
| 115200 接收（ms/MB） | 2,867、2,706 | 1,485、1,360 | 0.51 |
| 開機靜默接收（ms/MB） | 2,895、2,983 | 1,458、1,507 | 0.50 |
| 全速接收（ms/MB） | 64.6、63.4 | 66.1、62.6 | 1.01 |
| 大輸出命令（ms/MB） | 110.1、124.0 | 111.0、105.1 | 0.92 |

最後兩列的樣本取在負載升高時（2.1～11.1），起點自己的兩次就相差到 13%，只能看出沒有明顯變慢。

`crates/sw-core/tests/rx_hold.rs` 逐列驗證情況表：假裝置的短等待由測試決定何時到期，時鐘為假時鐘，判準都是「已靜止時的狀態」或明確事件，不以實時逾時判定。收回許可與保留的兩種先後順序由測試直接排定，並在 reader 停住時驗證內容仍由需要的一方取得。

## 成果核對與 console 隔離

Linux `doctor` 必須包含完整安裝入口的全部檢查，且必要項目成功；只有產品既定的 advisory 項目可依 advisory 回報。runtime 的 Python／PyYAML 必須有實際版本。`READY` 同時核對每一組 COM 與裝置配對。WAL 尾端查詢以穩定磁碟快照決定範圍，另驗證 daemon 自報序號，必須讀到最後 20 筆及正確內容。

假板大輸出沿用每 65,536 bytes 重新從固定列開頭填充的工作量。前景 1 MB／4 MB 命令先以送端完成紀錄、實送量及 WAL 全量內容核對傳輸，再呼叫 Python 基線的 RX 視窗與 stdout 擷取方法，精確比對 131,072 字元視窗內的輸出尾段；不要求 stdout 保存整份負載。所有成果核對都在計時結束後執行。

五次 10 MB capture 同樣先以送端及 WAL 證明全量傳輸；每個 WAL RX 塊各自呼叫基線 `clean_text`，略過空塊後以 `BackgroundCapture.add_chunk` 重播保留與淘汰，核對保留尾段、終態、絕對游標、`lost` 與 `dropped_chunks`。五份必須有不同的命令 ID，記憶體取樣前再按各自原 ID 完整分頁讀回並驗證，拒收只剩最新一份的情況。每份 `from_seq` 必須晚於送出前 WAL 水位且不晚於該命令的 TX；`last_seq` 必須等於最後一筆清理後非空、實際納入 capture 的 RX 序號。正常淘汰可通過，缺段或錯誤淘汰紀錄仍拒收。boot-quiet RX 記錄查詢前的單調時刻及最後一個 byte 的送出時刻，整段工作必須落在觀測期限內。

使用 console 的 worker（`idle_console1`、`command_echo`、`mixed_main`）強制建立私有 devpts；host 對照仍保留主機 PID 視野。既有 pidns 與 mgmt worker 同樣使用私有 devpts。user namespace 將啟動者映射為 namespace 內的 root，讓 devpts 掛載可執行；基準與候選使用相同身分。所有掛載步驟必須成功，缺少 namespace 能力即拒收。開啟 console 前核對 devpts 與外層不同、daemon 在同一 mount namespace，且該 PTY 的 master 確由該 daemon 持有；開啟後再次核對，才進入 raw 模式或寫入。HOME、XDG 與服務管理替身仍全部位於拋棄式沙箱。

新增的送出時刻與靜默窗證據只放在原始資料的額外欄位；既有原始檔仍可用 `report` 重算。本節修正不會把舊資料的失敗或證據不足改成通過。

worker 先將整個 `/run` 掛成私有 tmpfs，再建立 `user` 與 `systemd/system` 目錄，不依賴主機已存在掛載點；即使外層 `/run` 為空也能執行。管理情境使用其中的 `systemd/system` 存在標記，供 WSL 的 on-demand setup 判定前置條件；manager socket 保持不存在，服務管理仍全部走替身。缺少這個標記時 setup 會提出修改 WSL 設定的 `pending_sudo`，該結果仍須拒收，不能產生量測數字。
