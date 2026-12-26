# Rust 產品碼行覆蓋率（0.5.3 A4）

本頁說明 `scripts/rust/coverage_v053/`（Python 標準庫，需 3.11+）怎麼量、怎麼判定、怎麼登記豁免，以及 `.github/workflows/coverage.yml` 怎麼把它接進 CI。有兩組規則，編號各自獨立：**量測規則 K1～K7** 出自 0.5.3 裁決「覆蓋率量測（A4）」（下表）；**目標規則 K1～K6** 出自同一份裁決檔的「測試覆蓋率目標改為 95%」（擁有者 2026-12-25，取代 100%），見後面「覆蓋率目標」一節。本頁凡寫「目標 K3」等即指後者。

## 規則與工具對照

| 規則 | 工具怎麼做 |
|---|---|
| K1 分母 | 五個 crate（`sw-proto`、`sw-pal`、`sw-cli`、`sw-daemon`、`sw-core`）`src/` 內 LLVM coverage map 有記錄的行，Linux 與 Windows 取聯集。扣除測試碼**只看程式結構**：詞法掃描（略過註解、字串、字元、raw string）後，對每個屬性的 `cfg` 述詞做三值求值——在「`test`＝假、`feature = "test-fakes"`＝假」下，不論 `unix`／`windows` 都不成立者，才是測試碼（`#[cfg(test)]`、`#[cfg(feature = "test-fakes")]`、`any(test, feature = "test-fakes")`、`all(unix, feature = "test-fakes")`、`#[test]`…）。`any(windows, test)`、`not(test)`、`not(feature = "test-fakes")` 仍是產品碼。屬性附掛的節點（項目、`let`、區塊／`if`／`match` 陳述式、match 分支、欄位）以括號平衡決定範圍（區塊陳述式緊接的 `;` 一併扣除；陳述式與 match 分支本體位置的 `if`／`match`／迴圈／裸區塊／大括號巨集，本體的 `}` 之後只接 `else`、`.`、`?`、`;`、`,`，後面的 `*`、`-`、`&`、`|` 屬下一段產品碼；條件式裡的 `unsafe {…}` 不算本體；大寫識別字後的 `<` 只有在配對的 `>` 後面是型別語境時才當泛型，否則當比較）；無法判定時掃描回報錯誤，結果判「證據不足」，不猜。整檔扣除走模組樹：從 lib／bin 根沿 `mod x;` 往下走，被扣除的宣告引入的檔案（含 `fakes/`、`conformance/`、`test_support/`）整檔扣除；`Cargo.toml` 的 `[[bin]]` 有 `required-features = ["test-fakes"]` 者整棵扣除。名為 `fakes` 但沒有 cfg 掛鉤的模組是產品碼。扣除以行為單位，但只扣「整行的 token 都落在扣除區段內」的行：掛鉤後面（或前面）同一行還有產品敘述時整行保留在分母。 |
| K2 合併 | 每個平台輸出目錄含 `lcov.info` 與 `meta.json`（commit、工作樹是否乾淨、`run_ok`、失敗的 binary、自檢結果、每個原始檔的 sha256、量測時的 coverage map 清單＝檔案 → DA 行數）。每個輸入目錄的 `meta.json` 只讀取解析一次，由同一份 manifest 物件在判斷有效或降級前先記下平台 commit（失敗平台亦列）、判斷是否降級並建立平台資料，避免兩讀之間換版導致判定與報告 SHA 分歧。下列任一成立即「證據不足」（退出碼 3），不印單一平台數字當總數：缺平台；任一平台 commit 不是合法、非空的 40 碼小寫十六進位 SHA（含非 PR 模式雙空 commit）；兩平台 commit 不同；工作樹不乾淨；`run_ok` 為假；自檢未通過或未執行；lcov 損壞（認不得的列、行號或次數不合法的 DA、記錄外的 DA、不成對的 `SF`／`end_of_record`、檔案在記錄中途結束——整份拒收，不丟掉壞列後照算）；lcov 與 coverage map 清單不符；lcov 引用的檔案與目前原始碼的 sha256 對不上或行號超出檔案行數；某平台沒有任何產品碼行；**某平台會編譯**、且含產品碼函式的檔案沒有出現在該平台的 lcov（缺另一平台時照樣檢查）。「會不會編譯」沿模組樹把 `unix`／`windows`／`target_os`／`target_family` 代入平台值求值，只有確定不編譯才免除。 |
| K3 豁免 | `scripts/rust/coverage_v053/data/exemptions.json`，逐行登記（見下節）。行內容改變即失效；已被執行到的豁免是「過期豁免」；萬用字元、整檔、整函式、未知分類、空說明、重複登記一律拒收；任何問題都使判定失敗。 |
| K4 門檻 | 達標＝兩平台合併 ≥95%（未扣豁免）且每個 crate ≥90%，豁免合計 ≤ 分母的 0.25%（`豁免 × 400 ≤ 分母`）。達標前 CI 用 `gate`：逐 crate「淨未覆蓋數不得比 `data/thresholds.json` 登記的多」，且該檔相對 base 分支只能往下調；達標後改以 95%／90% 為下限（見「覆蓋率目標」）。 |
| K5 輸出 | `judge`／`gate` 永遠列出：未扣豁免的百分比、扣除後的百分比、各平台各自的數字、合計與每個 crate 的總行數／未覆蓋／覆蓋率／距 95% 與 90% 還差幾行、豁免數；未達目標時不印「達標」，退出碼非 0（`gate` 例外：棘輪通過為 0，仍印「未達 95%／90% 目標」）。百分比以整數運算比較、顯示無條件捨去，絕不把 94.996% 印成 95.00%。 |
| K6 執行 | 透過 `RUSTC_WORKSPACE_WRAPPER` 原生包裝程式只對工作區五個 crate 維持 `opt-level=0` 並加上連續模式覆蓋率插樁（旗標由 `rustflags()` 單一事實來源產生，略過 `rustc` 探測、`build_script_build` 與 `proc-macro`）；非 K1 分母的外部相依不插樁並以 `profile.dev.package."*".opt-level=3` 編譯（工作區改 `opt-level=1` 實測會讓 `llvm-cov` 出現 6307 個函式計數不符）。插樁後任何測試 binary 非 0 結束即量測失敗，不重跑、不放寬；仍跑完其餘 binary 以一次露出全部失敗。每次量測預設總預算 4200 秒（含自檢、建置、執行與匯出）；Windows CI 在 checkout 前設定 job 共同截止時刻，透過 `--deadline-epoch` 扣除前置耗時（前置各有時限），預留 20 分鐘收尾與上傳；各階段共用同一 monotonic 期限，總預算耗盡後保留已完成的 `run.tsv`、失敗 manifest 與 `logs/`，不把未跑項目當成功。每支 binary 結束即 flush／fsync 結果並原子更新 manifest；CI 即使前置失敗或取消也以 `always()` 補齊並上傳三種紀錄。單一 binary 逾時預設 900 秒，僅窮舉類 lib（`sw-proto::lib::sw_proto`、`sw-core::lib::sw_core`）下限 2400 秒（`v053_convergence` 實測 121.5 秒已回到預設 900 秒）。執行測試 binary 時另帶 `SW_COVERAGE_INSTRUMENTED=1`（一般 CI 不設），供 2026-12-25 裁決 1（T9）的 `console_input_flood_keeps_control_latency` 切換為可計數不變量並照印延遲數字，且對 `console_echo_latency` 啟用 `--show-output` 使通過案例的 `p50`／`p95`／`p99`／`max` 留存於 CI log 產物。子行程計數：`LLVM_PROFILE_FILE` 由環境繼承、`%m` 合併、連續模式 `%c`（Linux 與 Windows，編譯加 `-C llvm-args=-runtime-counter-relocation`），被 abort／SIGKILL 的行程與 fork 後 exec 前的程式碼計數也留在檔案內，`selfcheck` 以真的 abort 的子行程驗證；任何平台自檢失敗都讓 `run_ok` 為假、退出碼非 0（Linux 立即停止；Windows 仍跑完建置與測試，讓 CI 看得到工具鏈狀況）。合併用 `llvm-profdata merge --failure-mode=any`，空檔與未歸位的 `default_*.profraw` 都回報。Windows 分組權重來自 `data/windows-durations.json` 保存的上次實測秒數；逾時是下限，Windows 取消前未執行者明列 Linux 估計來源，不代表 Windows 成功。插樁模式的 `v053_convergence` 每個起點每層等距抽 32 條路徑，`i363_quiet_starvation` 的 600 批積壓抽為 256 批，仍超過兩次靜默 cutoff 加絕對期限的工作量；一般執行保持完整回合。洪流仍驗 1024＋64 事件滿載、控制優先及 UART 在洪流與控制負載仍持續時實際送達，但縮小每事件資料量；候選儲存容量案例送完相同 70 KiB 並保留每段檢查，只縮小單次 read。支援 `--shard I/N` 平衡分批與 `merge-shards` 合併核對（檢查批數、commit、target、toolchain、rustflags、sources、coverage_map、涵蓋全部 binary 無重複無漏跑）。 |
| K7 CI | `coverage-linux`、`coverage-windows`（4 批矩陣分片）、`coverage-merge`（見下）。 |

### 計數檔遺失時結果偏高還是偏低

偏低（行被判未覆蓋）。這個方向對門檻是「失敗安全」，但數字不真實，所以做了偵測：連續模式讓被殺的行程不再遺失計數；合併失敗即量測失敗；空檔、`default_*.profraw`（子行程環境被清空時落在 cwd）都列進 `meta.json` 的 `problems`；`selfcheck` 在每次 `run` 開頭驗證計數保留，不通過即量測失敗。仍可能遺失、且沒有逐子行程偵測的情形：子行程在 `LLVM_PROFILE_FILE` 初始化之前就被殺；子行程環境被清空且 cwd 在 `crates/` 與專屬暫存目錄之外（例如寫死 `/tmp`）。

## 本機怎麼跑（Linux）

```bash
export TMPDIR="$(mktemp -d /tmp/sw.XXXXXX)" CARGO_TARGET_DIR="$HOME/.cache/serialwrap-cargo/cov" CARGO_INCREMENTAL=0
# handoff_stop 兩項測試需要與 CI 相同的前置（no-fakes CLI、handoff bundle）；沒有它們會紅燈＝量測失敗
source scripts/rust/gate_prereqs.sh --ci
# 工作樹必須乾淨（量測結果綁 commit；不乾淨的結果會被 judge 拒收）
python3 -m scripts.rust.coverage_v053 run --out /path/to/linux-out        # 建置＋執行＋合併＋匯出，單一命令
python3 -m scripts.rust.coverage_v053 judge --input /path/to/linux-out --report-dir /path/to/report
```

- 輸出目錄必須不存在或為空：`lcov.info`、`meta.json`、`run.tsv`（每個 binary 的結果）、`logs/`、`profraw/`、`merged.profdata`。
- `--skip-selfcheck` 只供開發時迭代：結果的 `run_ok` 為假，`judge`／`gate` 拒收。
- `run` 每次建立一個專屬暫存目錄作為測試行程的 `TMPDIR`／`TEMP`／`TMP`，結束即刪除；收尾只掃它與 `crates/` 找落單的 `default_*.profraw`，不掃整個系統暫存目錄。
- `run` 對測試行程使用拋棄式 HOME／XDG 與 `systemctl`、`loginctl`、`sudo`、`systemd-run`、`docker` 替身（呼叫一律記錄；除 `systemctl … show` 回應「單元未啟動」〔`MainPID=0`、`ActiveEnterTimestamp=` 為空，供 `handoff_stop` 前後比對〕外一律失敗），PATH 去掉 `/mnt/*`；`--no-isolate` 關閉。
- 一次只執行一個測試 binary。耗資源的建置與測試請自行包在工作站的資源佇列命令之下，例如 `heavy-slot <名稱> nice -n 10 python3 -m scripts.rust.coverage_v053 run …`。
- 只量單一 package：`run --package sw-proto --crate sw-proto --out …`，再 `judge --crate sw-proto --input …`（子集合僅供局部診斷，一律標示「局部結果」並回傳證據不足，不作整包通過判定）。
- 一般輪的 `RUST_TEST_THREADS` 預設 4（`--threads` 可改）；每次量測預設總預算 4200 秒（含自檢、建置、執行與匯出）；Windows CI 在 checkout 前設定 job 共同截止時刻，透過 `--deadline-epoch` 扣除前置耗時（前置各有時限），預留 20 分鐘收尾與上傳；各階段共用同一 monotonic 期限，總預算耗盡後保留已完成的 `run.tsv`、失敗 manifest 與 `logs/`，不把未跑項目當成功。每支 binary 結束即 flush／fsync 結果並原子更新 manifest；CI 即使前置失敗或取消也以 `always()` 補齊並上傳三種紀錄。單一 binary 逾時預設 900 秒，僅 `sw-proto::lib::sw_proto` 與 `sw-core::lib::sw_core` 兩支窮舉 lib 下限為 2400 秒。Linux 量測已可全程 `run_ok=true`（例如 CI run 51724412772 全綠、約 12.5 分鐘）。
- 支援 `--shard I/N` 依實測權重（LPT）將測試 binary 平衡分批（格式在建置前即驗證），再由 `python3 -m scripts.rust.coverage_v053 merge-shards --expected-shards N --platform <平台> --out <合併目錄> --input <批1> ...` 合併並核對 `platform`／`commit`／`target`／`toolchain`／`rustflags`／`sources`／`coverage_map`、全批自檢與 `run_ok`、以及全部測試 binary 恰好涵蓋一次。
- 執行測試 binary 時工具會設定 `SW_COVERAGE_INSTRUMENTED=1`（一般 CI 不設）；2026-12-25 裁決 1（T9）授權 `console_echo_latency::console_input_flood_keeps_control_latency` 在此變數為 `1` 時改以可計數產品不變量判定並照印延遲數字，一般建置的 20 ms p99 門檻一毫秒不改。
- Python 端的 `--ignored-prefix`（預設 Linux 為 `cap_posix_pty__`）會對每個測試 binary 再以 `--ignored <前綴>` 單執行緒跑一輪。
- 黑箱（`tests/contract_blackbox`）目前不在預設範圍：手工量測顯示它對聯集只多約 0.17%。要納入時，讓 pytest 的環境帶 `LLVM_PROFILE_FILE`（`run` 的計數池樣式）並用插樁過的 `serialwrap`／`serialwrapd`，其子行程計數即會寫進同一個池。

## 覆蓋率目標（95%／90%，目標規則 K1～K6）

擁有者 2026-12-25 將目標由 100% 改為 95%；規則唯一依據是裁決檔 `rulings/v053.md` 的「測試覆蓋率目標改為 95%」。原計畫 2.4 的 100% 門檻、「扣除豁免後為 0」與全部時序行的補測不再適用；豁免上限仍是分母的 0.25%。

| 目標規則 | 工具怎麼做 |
|---|---|
| K1 | `judge`：`crates/*/src` 可執行行（LLVM coverage map 聯集），Linux 與 Windows 同一 commit 合併後覆蓋率 ≥95%，**未扣豁免**（豁免不能用來把 94.9% 墊成 95%）。正式通過判定必須核對完整五個 crate；指定 `--crate` 子集合僅輸出「局部結果」供診斷、回傳證據不足（退出碼 3）。`install.sh` 不併入。 |
| K2 | 每個 crate 各自 ≥90%，不得以高的平均掉低的。分母為 0 的 crate 是證據不足，不是達標。 |
| K3 | PR 模式（`--base-ref <ref>`，受測 commit 預設 `HEAD`，離線歷史資料可用 `--head-ref <sha>` 指定；只給 `--head-ref` 未給 `--base-ref` 直接報用法錯誤）：以 `git diff --find-renames --unified=0 <merge-base>..<head> -- crates/<crate>/src`（強制 `--inter-hunk-context=0`、`-c diff.suppressBlankEmpty=false`、`--no-relative` 與 `a/`／`b/` 前綴）的新增側行號，與兩平台聯集的可執行行（LLVM DA）取交集，測試模組、假實作、測試掛鉤照既有結構排除（規則 N1）；解析器支援 Git C-style 引號路徑解碼並與 `git diff --raw --no-abbrev -z` 交叉核對，hunk 未結束遇空白上下文行或其他無法辨認內容、無法解碼的引號路徑、或已知有內容變更卻缺少標頭的產品檔一律回報證據不足（退出碼 3），不靜默吞行；並要求兩平台 manifest 的 `commit` 等於該受測 commit（不符一律證據不足）。取消搬移豁免與記號（token）比對（N2）：搬移、改排版的行都算新增行，未覆蓋即失敗並列出檔案與行號；測不到的以既有豁免格式逐行登記理由（理由可寫「原樣搬移，原處即未測」，同受 0.25% 上限）。純改名而內容未變由 git 改名偵測決定，不算新增行（N4）；純註解與空行不在 LLVM DA 內亦不觸發。兩平台資料不齊全時，只要差異碰到 `crates/*/src`，K3 一律回「無法判定」（退出碼 3）並列出缺少或未成功的平台，不做逐行平台推論；沒碰到 `crates/*/src` 則略過 K3（N3，manifest commit 仍須與受測 commit 一致）。 |
| K4 | 只升不降：達標前 `gate` 以逐 crate 未覆蓋數棘輪；兩平台完整且首次達標時，必須於同一變更在 `thresholds.json` 登記布林 `target_reached: true` 鎖定下限（N5），未登記者 `gate` 失敗（退出碼 1）。登記後改以 K1、K2 為下限，不再看棘輪；實測未達 95%／90% 即失敗；base 已宣告者不得撤銷；缺平台、子集合或型別不對是證據不足。 |
| K5 | 未覆蓋行清單：`--report-dir` 另寫 `k5-uncovered.json` 與 `k5-uncovered.md`（逐檔、逐函式、行號、連續行範圍），同時列出未豁免（`uncovered`）與已登記豁免（`exempt`）兩種未命中行、逐行標註豁免狀態與理由，並另列「待補測、未豁免」小計而不取代未覆蓋總數；每個平台的 commit 在判斷有效前即先記錄（失敗或降級平台亦列入 `commits` 並印於 stdout），僅兩平台皆載入、無衝突、皆為合法非空 40 碼 SHA 且相等時共同 `commit` 欄位才填，否則為 `null`。依「命令送出、登入與帳密、WAL、交接」與其他分組（規則在 `k5.py` 的 `GROUPS`），CI 以 `coverage-k5-list` 獨立上傳。 |
| K6 | 不得以刪測試、排除檔案、放寬斷言或寫沒有斷言的呼叫達標；沒有引用的產品函式逐一確認後刪除。這是審查規則，工具以「不接受排除清單、行為不放寬」落實：分母由 LLVM coverage map 與程式結構決定，沒有任何參數可縮小它。 |

判定規則與邊界：

- `judge` 退出碼 `0` 達標（完整五個 crate、兩平台合併 ≥95% 且每個 crate ≥90%）、`1` 未達或豁免／K3 不合規、`3` 證據不足。缺任一平台、只選子集合 crate、兩平台 commit 不同、任一平台量測失敗、lcov 損壞、原始碼對不上都只能印「證據不足」，不得印達標。
- 比較用整數：`covered × 100 ≥ 95 × 分母`；顯示的百分比無條件捨去到小數第二位。
- 正式百分比、逐 crate 差距、`report.json` 與 K5 清單共用同一份 LLVM coverage map 可執行行分母；盲區函式與 `cfg(not(feature = "test-fakes"))` 產品碼繼續具名列出，不以實體行距 `end - start + 1` 灌進分母。
- 首次達標時必須在同一變更把 `target_reached` 設為 `true` 才放行；`gate` 會驗證實測確實達標才通過。

## 輸出怎麼讀（供補測試的人）

`judge`／`gate` 加 `--report-dir DIR` 會寫出：

- `report.json`：每 crate、每檔案的分母／覆蓋／未覆蓋／豁免；`uncovered_blocks`（檔案、起訖行、所在函式、第一行內容）；證據問題、豁免問題；`blind_functions`（函式本體沒有任何 lcov 行，疑似從未實例化的泛型）；`not_test_fakes_sites`（見「已知限制」）。
- `lines.tsv`：每個 lcov 行一列：`檔案　行　狀態　各平台計數　所在函式　說明`。狀態是 `covered`／`uncovered`／`exempt`／`excluded`；`excluded` 的說明寫扣除理由（例如 `cfg(test) 於 crates/…/lib.rs:123`）。
- `report.md`：各 crate 表、未覆蓋最多的檔案、未覆蓋區塊清單。

## 登記豁免

只有三種分類，且只能逐行：`closing_brace`（插樁在單獨的 `}` 上留下的假缺口）、`unreachable_defensive`（`unreachable!`、鎖中毒等防禦性、實際不可達的行）、`post_fork`（`fork` 之後、`exec` 之前，計數器寫不出的行；連續模式實測仍可量到時不要登記）。錯誤處理、時序窗口、死碼不得豁免（死碼要刪除）。

```bash
python3 -m scripts.rust.coverage_v053 suggest --category closing_brace --reason "插樁在 } 上的假缺口" crates/sw-core/src/x.rs:123
```

印出的條目貼進 `scripts/rust/coverage_v053/data/exemptions.json` 的 `exemptions` 陣列：

```json
{"file": "crates/sw-core/src/x.rs", "function": "Type::method", "line_sha256": "<行內容去掉頭尾空白的 sha256>", "occurrence": 2, "category": "closing_brace", "reason": "…"}
```

`occurrence` 是「同一函式內相同內容的行」的第幾次出現（單獨的 `}` 在一個函式內會出現很多次）。行內容或所在函式改變、或該行已被測到時，條目失效／過期，判定失敗，要從登記檔移除或重登。豁免合計不得超過分母的 0.25%。

## 門檻（棘輪）

`data/thresholds.json` 的 `baseline` 以「基準」為鍵：`union`（兩平台都量到）、`linux`（只在 `--allow-missing windows` 時使用）。每個基準逐 crate 登記「淨未覆蓋行數」（未覆蓋 − 有效豁免）。補了測試之後把數字往下調；調高會被 `gate --base-thresholds`（CI 取 base 分支同一檔）擋下，Windows 首次量到時新增 `union` 鍵屬首次登記，不算調高。檔內可選的布林 `target_reached` 宣告目標已達成：之後 `gate` 改驗 95%／90% 下限（見「覆蓋率目標」），base 已為真時不得改回缺省或 `false`。

## CI（`.github/workflows/coverage.yml`）

目前採手動觸發（`gh workflow run coverage.yml`）。Linux 已全程 `run_ok=true`；Windows 的測試前置（`scripts/rust/gate_prereqs_windows.py`）、工作區專用插樁包裝程式（外部相依 `opt-level=3`）、4 批矩陣分片與 `sw-daemon::framing`／`sw-pal::rpc_transport` 停止寫入總期限修正（S1～S4）皆已就位，待取得兩平台皆 `run_ok=true` 的 CI 實跑後，再登記 `union` 基準、移除 `--allow-missing windows` 並加回 `pull_request` 觸發。

- `coverage-linux`：`gate_prereqs.sh --ci` 之後 `run --platform linux`，上傳 `coverage-data-linux`。
- **Windows 不跑 `sw-core` 與 `sw-proto` 自己的測試**：這兩個 crate 沒有平台條件編譯，兩個平台編譯同一份程式碼，合併時取聯集，Linux 量到就算；Windows 的測試時間留給有平台專屬程式碼的 `sw-pal`、`sw-cli`、`sw-daemon` 與 com0com helper。以 `--skip-tests-of` 略過執行，建置範圍不變，略過的 crate 記在 `meta.json` 的 `skipped_test_crates`。一般的 Windows CI（`rust.yml`）仍跑全部測試。
- **託管 Windows runner 有快慢兩種**（2026-12-27，同一 commit、同一映像檔版本）：插樁後同一支測試在快的機器 2.5 秒、慢的 60～93 秒，慢的機器上有實時判準的測試（`framing`、`dispatch`、`windows_console_native`）會逾時。這不是產品變慢；以 `gh run rerun <run> --failed` 只重跑失敗的組即可，成功的組會保留。判準不因此放寬。
- `coverage-windows`：`x86_64-pc-windows-msvc`（`x86_64-pc-windows-gnu` 的 1.96.1 沒有 profiler runtime），先裝齊 `pyyaml`／`jsonschema` 釘版並執行 `scripts/rust/gate_prereqs_windows.py --ci --github-env`（建置 no-fakes CLI 與與 Linux 同形狀的 Stage 2 Windows dev bundle；其中 `py/python.exe` 僅供 manifest／`SHA256SUMS` 雜湊核對、不可執行），再以 4 批矩陣（`--shard 1/4..4/4`）各自執行 `run --platform windows` 並上傳 `coverage-data-windows-shard-<N>`。（註：K7 字面為「各一個 job」，Windows 採 4 批矩陣分片以維持單批低於 90 分鐘並符合 K7 不拖慢 PR 的要求。）在取得首次兩平台全綠並登記 `union` 之前不得列為必要檢查，失敗不擋 PR。
- `coverage-merge`：（`pull_request` 事件另對 `gate` 帶 `--base-ref origin/<base>` 檢查目標 K3；結束後以 `coverage-k5-list` 上傳未覆蓋行清單）先以 `merge-shards --expected-shards 4 --platform windows` 合併 Windows 四批產物並核對涵蓋完整度，再執行 `gate --allow-missing windows`（先 `mkdir -p target/coverage` 再 `tee target/coverage-gate.txt`）。缺 Windows 或任一批失敗時印出「Windows 未量」與「總數證據不足」，只以 Linux 基準做暫時門檻。Windows 輸入**自己表明量測沒成功**時同樣降為「未量」並印出原因、不併入任何數字；只有兩種算自己表明：輸入目錄存在但沒有 `meta.json`（量測沒有跑完），或欄位完好的 manifest 寫著 `run_ok` 為假。其餘一律是證據不足：宣稱成功卻缺 `lcov.info`、自檢未通過、`failed_binaries` 非空、沒有可用的計數檔或有空檔、lcov 有壞列、`problems` 記有「計數檔未歸位」以外的任何訊息；欄位型別損壞或 manifest 非 UTF-8；`--input` 不是目錄；同一平台提供兩份以上（含失敗的那份）；沒有 `meta.json` 的目錄多於允許缺席的平台；commit 不同、lcov 損壞或對不上原始碼。`judge` 不做任何降級。
- 兩平台首次皆 `run_ok=true` 時，合併判定會因 `thresholds.json` 沒有 `union` 基準而退出 3：在同一個收尾 PR 依 CI 的量測資料登記 `union`、移除 `--allow-missing windows` 並加回 `pull_request` 觸發。

## 已知限制

- **`cfg(not(feature = "test-fakes"))` 產品碼**：`--all-features` 量測不會編譯這些行，所以不在 coverage map 內。工具以結構掃描具名列出（`not_test_fakes_sites`），不以實體行距加入分母；要納入數字需要另一輪不帶 `test-fakes` 的建置與其 coverage map。
- **盲區函式**：從未實例化的泛型函式沒有 coverage map，行覆蓋率看不出來；工具具名列為 `blind_functions`，不以實體行距加入分母。
- **逐平台缺檔檢查的精度是「檔案」**：同一檔案內少了某些函式不會被這項檢查抓到（兩平台都量到時由 `blind_functions` 補）。無法判定平台的述詞（例如 `target_arch`、`debug_assertions`）與 inline `mod` 區塊內的 `#![cfg(...)]` 一律當作會編譯，可能造成假的「證據不足」，不會造成假的通過。
- Windows 路徑已由 GitHub Actions `windows-latest`（`x86_64-pc-windows-msvc`）實測證實連續模式 `%c` 自檢通過、4 批分片覆蓋全部 257 個 binary；`sw-daemon::framing` 停止寫入總期限與 Windows 非阻塞短輪詢（S1～S4）已修正，待下一輪 CI 驗證兩平台皆 `run_ok=true` 後完成合併收斂。
