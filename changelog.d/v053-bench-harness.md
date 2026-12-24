---
type: feat
scope: tools
---

新增 0.5.3 量測台 `scripts/rust/bench_v053/`：可重跑的體積、效率與記憶體量測，並把「這個倍數能不能算數」一併判定。使用說明見 `docs/bench-v053.md`。

- **子命令**：`size`、`idle`、`rpc`、`command`、`rx`、`wal`、`startup`、`mgmt`、`memory`、`mixed`、`all`、`report`，另有 CI 用的 `size-gate`。入口為 `python3 -m scripts.rust.bench_v053` 或 `scripts/rust/bench_v053/run.py`。
- **公平性**：基準（內建 0.5.2 雜湊）與候選開跑前核對 SHA-256，不符拒跑；兩版 ABBA 交錯、先各暖機一次、預設 4 輪（兩組 ABBA，位置對稱；少於 3 輪判證據不足）取中位數；每個 worker 用自建 PTY 假板驅動拋棄式 daemon，WAL 樣板固定內容。閒置與掃描類另在空 PID namespace 量一次，做不到就判證據不足。
- **作廢與判定**：load、行程數差、基準三輪差距超過計畫限值時標 INVALID 且不輸出倍數；缺輪、出錯、中位數為 0 一律證據不足。每列輸出擁有者目標、本版門檻與判定（達標／只過本版門檻／未達／證據不足），未達 10×／100× 的列不會寫成達標。倍數只截尾不進位。
- **隔離**：`HOME`、`XDG_*` 與所有 `SERIALWRAP_*_DIR` 指到 `/tmp/sw.*`，結束後以 `/proc/<pid>/exe` 掃殘留行程，有殘留整次作廢。
- **校準**：基準與候選為同一檔案時只輸出「校準」判定（倍數應約 1.0），並且是唯一允許放寬 load 限值的情況；放寬的資料以 `report --plan-limits` 重算會回到 INVALID。報告另有「校準偏差」小節，跨格式列標不適用、不計入偏差。
- **不得被資料量或表格騙到**：`--quick` 的資料、非 `--long` 的閒置列（計畫要求連續量 25 分鐘）、以及用 `--metrics` 換掉版本庫內指標表的資料，一律不作產品判定（證據不足）；`--only` 可把 25 分鐘的閒置量測限縮在少數 scenario。
- **被終止時收乾淨**：量測台收到 SIGTERM／SIGINT／SIGHUP 會先終止 worker 與拋棄式 daemon、刪掉沙箱，結束碼 130，不輸出報告。
- **輸出**：JSON（含主機資訊、開跑與結束時的 commit、雜湊、指標表雜湊、load 紀錄、每輪原始值）與 Markdown 兩份，預設寫在 `/tmp/sw.bench-out.*`，不進版本庫。
- **CI 體積上限**：`rust.yml` 在建置 Stage 2 bundle 後新增一步，對剝符號後的複本檢查大小；門檻與模式放在 `scripts/rust/bench_v053/size_limits.json`，目前 `mode` 為 `warn`（超限只警告），E4 定案後改為 `fail`。
- **作廢與缺資料不會變成達標**：作廢原因（`void_reason`）隨輸出保存，`report` 讀回重算仍是 INVALID；限值建構時拒絕 NaN、無限與負值（`--load-limit nan` 被拒、原始檔壞掉的限值回到計畫限值）；load 或行程數紀錄含 NaN／無限／負值判證據不足；動態指標資料沒有量測設定檔（`profile`）紀錄一律證據不足；每筆資料帶實際參數快照，判定時核對 `profile` 與參數相符（標 `long` 卻只量 60 秒、標 `full` 卻縮小 WAL 都判證據不足）。
- **CPU 計數涵蓋已結束的執行緒**：CPU 改取行程層級累計 CPU 時間（POSIX CPU clock，ns 解析度）並與 `/proc` tick 交叉核對，取不到或不一致就判證據不足；窗內有執行緒結束時喚醒數只是下限，不輸出。
- **合併報告不混身分**：`report` 合併多份資料前核對主機、commit、基準與候選雜湊、校準旗標與限值，不一致就拒絕合併；被作廢那一份的列在合併後仍是 INVALID。
- **相對路徑的執行檔目錄**：`--base-bin`、`--cand-bin` 先解析成絕對路徑再交給 worker。
