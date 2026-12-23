---
type: feat
scope: tools
---

新增 0.5.3 量測台 `scripts/rust/bench_v053/`：可重跑的體積、效率與記憶體量測，並把「這個倍數能不能算數」一併判定。使用說明見 `docs/bench-v053.md`。

- **子命令**：`size`、`idle`、`rpc`、`command`、`rx`、`wal`、`startup`、`mgmt`、`memory`、`mixed`、`all`、`report`，另有 CI 用的 `size-gate`。入口為 `python3 -m scripts.rust.bench_v053` 或 `scripts/rust/bench_v053/run.py`。
- **公平性**：基準（內建 0.5.2 雜湊）與候選開跑前核對 SHA-256，不符拒跑；兩版 ABBA 交錯、先各暖機一次、至少 3 輪取中位數；每個 worker 用自建 PTY 假板驅動拋棄式 daemon，WAL 樣板固定內容。閒置與掃描類另在空 PID namespace 量一次，做不到就判證據不足。
- **作廢與判定**：load、行程數差、基準三輪差距超過計畫限值時標 INVALID 且不輸出倍數；缺輪、出錯、中位數為 0 一律證據不足。每列輸出擁有者目標、本版門檻與判定（達標／只過本版門檻／未達／證據不足），未達 10×／100× 的列不會寫成達標。倍數只截尾不進位。
- **隔離**：`HOME`、`XDG_*` 與所有 `SERIALWRAP_*_DIR` 指到 `/tmp/sw.*`，結束後以 `/proc/<pid>/exe` 掃殘留行程，有殘留整次作廢。
- **校準**：基準與候選為同一檔案時只輸出「校準」判定（倍數應約 1.0），並且是唯一允許放寬 load 限值的情況；放寬的資料以 `report --plan-limits` 重算會回到 INVALID。報告另有「校準偏差」小節，跨格式列標不適用、不計入偏差。
- **輸出**：JSON（含主機資訊、commit、雜湊、load 紀錄、每輪原始值）與 Markdown 兩份，預設寫在 `/tmp/sw.bench-out.*`，不進版本庫。
- **CI 體積上限**：`rust.yml` 在建置 Stage 2 bundle 後新增一步，對剝符號後的複本檢查大小；門檻與模式放在 `scripts/rust/bench_v053/size_limits.json`，目前 `mode` 為 `warn`（超限只警告），E4 定案後改為 `fail`。
