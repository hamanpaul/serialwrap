# regex 引擎與兩支執行檔分開建置（0.5.3 E2 第二項）

本頁說明 `serialwrap`（CLI）與 `serialwrapd`（daemon）各自帶哪些 regex 引擎、為什麼一定要分開建置、怎麼核對，以及量測結果。規則出自 0.5.3 裁決「執行檔瘦身（E2 第二項與 E4 的建置設定）」R1～R6、R8。

## 引擎配置

`fancy-regex` 0.16.2 在自己的 `Cargo.toml` 固定開啟 `regex-automata` 的 `dfa`、`hybrid`、`nfa-backtrack`，兩支執行檔都被帶進用不到的引擎。現在改成：

| 執行檔 | 引擎 | 標記（`SW-REGEX-ENGINE=`） | sw-proto 特徵 |
|---|---|---|---|
| `serialwrapd` | lazy DFA ＋ 字面前置過濾（aho-corasick／memchr）＋ PikeVM 後備 | `lazy-dfa+perf+pikevm` | `regex-lazy-dfa`、`regex-perf` |
| `serialwrap` | 只有 PikeVM | `pikevm` | 都不開 |

- 沒有完整 DFA、沒有 backtrack 引擎、沒有 onepass；Unicode 屬性表照 S2 不帶（`\w \d \s \b` 與 IGNORECASE 由 pyre 展開成明確範圍）。
- lazy DFA 放棄或反覆清快取時，`regex-automata` 的 meta 引擎自動退回 PikeVM，不報錯、不漏比對；`crates/sw-proto/tests/regex_engine_fallback.rs` 以 CPython 的結果驗證這件事（見「測試」）。
- 字面前置過濾（`regex-perf`，R6 停損第一步）不新增比對引擎，只在比對前用 memchr／Aho-Corasick 略過不可能命中的位置。為什麼需要它見「效能」。
- 特徵由 `crates/sw-proto/Cargo.toml` 的 `regex-lazy-dfa`、`regex-perf` 選擇；`sw-core` 轉送，只有 `sw-daemon` 的相依會開。`regex-automata` 的直接相依（`pyre/line.rs` 單行可延續比對）只帶 `std`、`syntax`、`nfa-thompson`，不會把別的引擎帶回來（`tests/test_regex_engine_cargo_tree.py` 以 `cargo tree` 核對）。

## 為什麼兩支一定要分開建置

cargo 會合併同一次建置裡所有成員的特徵：`cargo build -p sw-daemon -p sw-cli` 或 `cargo build --workspace` 會讓 CLI 跟著 daemon 帶上 lazy DFA 與前置過濾（實測 CLI 剝符號後 4,880,760 → 5,365,496 位元組）。所以每個會出貨的建置都是兩次 cargo 呼叫：

```bash
cargo build --release --locked -p sw-daemon
cargo build --release --locked -p sw-cli
```

各建置路徑的處理：

| 路徑 | 做法 |
|---|---|
| `scripts/rust/mkbundle.sh`（Linux 開發、正式候選 bundle） | `DAEMON_BUILD_ARGS`、`CLI_BUILD_ARGS` 各自呼叫 cargo；建完先核對 cargo 原檔，剝符號後再核對一次，不符就中止（此時還沒動到 `--out`） |
| `scripts/rust/mkbundle-windows.ps1` | daemon 單獨建置、CLI（與 com0com helper）另建；核對放進 bundle 的（剝除後）執行檔，預編路徑也一樣 |
| `.github/workflows/release.yml` | 「Build Rust workspace (release)」三行：`-p sw-daemon`、`-p sw-cli`、`--workspace --exclude sw-daemon --exclude sw-cli`（其餘成員另建，維持整個 workspace 能以 release 編譯） |
| `.github/workflows/tests.yml` | 兩處（含 fixture 建置）各自呼叫 |
| `.github/workflows/rust.yml` | 出貨產物都走 mkbundle；另加一步 `cargo test -p sw-proto` 的 PikeVM 組合（見「測試」） |
| `.github/workflows/package.yml`、`tools/docker`、根目錄 `Dockerfile` | 只安裝 Python 套件或使用 host 建好的 dev bundle，不呼叫 cargo |
| `scripts/rust/mkbundle_windows.py`、`scripts/rust/mk_ab_pair.py`、`scripts/rust/gate_prereqs.sh`、`scripts/rust/win-test.sh`、`scripts/rust/win-blackbox.sh` | 只組裝、只建 CLI，或呼叫 `scripts/rust/mkbundle.sh`，本身不合併建置 |

`scripts/rust/p7_gate.sh`、`scripts/rust/slice21_gate.sh`、`scripts/rust/gate_shared.sh`、`scripts/rust/slice24_exit.sh`、`scripts/rust/stage1_exit_driver.sh` 仍把兩個成員併在同一次 cargo 呼叫裡建出測試用的 bundle／執行檔，這些是 gate 與開發用途、不會出貨；它們在 `tests/test_regex_engine_split_build.py` 的 `DEV_OR_GATE_ONLY` 登記了原因。新增任何會出貨的建置路徑時，這個測試會要求它分開建置。

開發用的 `cargo test --workspace --all-features` 照常可用：特徵合併後 sw-proto 跑的是 daemon 的引擎組合。CLI 出貨的組合（只有 PikeVM）要單獨解析：

```bash
cargo test --locked -p sw-proto --features test-fakes      # PikeVM（CLI 的引擎）
cargo test --locked -p sw-proto --features test-fakes,regex-lazy-dfa,regex-perf   # daemon 的引擎
```

Windows 路徑只做過交叉編譯驗證（`x86_64-pc-windows-gnu`；兩支分開建置、剝符號後核對標記與引擎程式碼，結果見「體積」）。本環境沒有執行過 Windows 原生建置（hosted `windows-latest`）與 Windows 原生測試。

## `vendor/fancy-regex` 副本

`vendor/fancy-regex` 是 crates.io 上 `fancy-regex` 0.16.2 的**逐檔副本**，由根 `Cargo.toml` 的 `[patch.crates-io]` 取代；`[workspace]` 的 `exclude = ["vendor"]` 避免它被當成成員。副本只改一個檔案：`Cargo.toml` 的特徵清單。

```diff
 [features]
+# serialwrap 副本（…）新增：開啟 regex-automata 的 lazy DFA（daemon 用；CLI 不開，只留 PikeVM）。
+hybrid = ["regex-automata/hybrid"]
 …
 [dependencies.regex-automata]
 features = [
     "alloc",
     "syntax",
     "meta",
-    "nfa",
-    "dfa",
-    "hybrid",
 ]
```

其餘 35 個檔案（含 `LICENSE`）與上游逐位元組相同，`.gitattributes` 以 `vendor/fancy-regex/** -text` 防止換行轉換。不得修改其原始碼；要改行為就改特徵清單。

### 怎麼核對

登記在 `vendor/fancy-regex.upstream.json`：上游 `.crate` 的 SHA-256、每個檔案的 SHA-256、`Cargo.toml` 兩個被改動區段的上游原文與整個改後檔案的雜湊。

```bash
python3 -m pytest -q tests/test_vendor_fancy_regex.py
```

它確認：檔案集合與登記相同、除 `Cargo.toml` 外每個檔案的雜湊相符、把 `Cargo.toml` 兩個區段換回上游原文後與上游雜湊相同、特徵清單只有預期的差異、`Cargo.lock` 的 fancy-regex 條目沒有 `source`／`checksum`、`.gitattributes` 規則存在。

與 crates.io 逐檔比對（需要 cargo 已下載過該版本；不信任登記檔時用這個）：

```bash
U=$(ls -d ~/.cargo/registry/src/*/fancy-regex-0.16.2 | head -1)
diff -rq -x .cargo-ok "$U" vendor/fancy-regex       # 只應列出 Cargo.toml
sha256sum ~/.cargo/registry/cache/*/fancy-regex-0.16.2.crate   # 應為 vendor/fancy-regex.upstream.json 的 crate_sha256
```

### 升級上游版本

換版本時重新取得上游 `.crate`、重新逐檔複製、重寫 `vendor/fancy-regex.upstream.json`，再套同樣的兩處特徵修改，並重新產生第三方授權清單。測試會在任何一步不一致時失敗。

### 授權與建置雜訊

- 副本保留上游 `LICENSE`；`packaging/third-party/THIRD-PARTY-LICENSES-*.txt` 的 fancy-regex 條目註明「本 repo 的副本，與 crates.io 逐檔相同，只有 `Cargo.toml` 的特徵清單不同」，校驗碼為上游 `.crate` 的 SHA-256（`scripts/rust/third_party_licenses.py generate` 產生；副本在 `Cargo.lock` 裡沒有 `source`／`checksum`，由 `vendor/*.upstream.json` 補上）。
- 路徑相依不受 cargo 的 lint 上限約束，建置時會印出上游的一則 `dead_code` 警告（`vendor/fancy-regex/src/parse.rs`，`ExprTree` 的欄位未被讀取）。這是上游原始碼的問題，不能改，CI 與腳本都沒有 `-D warnings`。

## 引擎標記與建包核對

`sw_proto::regex_engine` 提供兩個常數 `DAEMON_MARKER`（`SW-REGEX-ENGINE=lazy-dfa+perf+pikevm;`）與 `CLI_MARKER`（`SW-REGEX-ENGINE=pikevm;`），daemon 的 `main` 以 `std::hint::black_box` 引用前者、CLI 的 `main` 引用後者，剝符號與連結器回收後仍在。標記**不由特徵推導**：平台 cfg 邊界（`scripts/rust/check_cfg_boundary.py`）只放行 `test`／`test-fakes`，Rust 原始碼不得依 `regex-lazy-dfa`／`regex-perf` 分支，所以標記是各執行檔對自己角色的宣告；宣告是否屬實由下面第 2 道的結構證據核對（標記說 lazy DFA 而執行檔裡沒有，或說 PikeVM 而執行檔裡有，一律拒收），特徵是否只由 daemon 開則由 `tests/test_regex_engine_cargo_tree.py` 以 `cargo tree` 核對。兩個常數與核對器的 `EXPECTED`、兩支 `main` 的引用由 `tests/test_regex_engine_split_build.py` 比對，不得漂移。`scripts/rust/check_regex_engine.py` 在建包時做兩道核對：

1. **內嵌標記**：daemon 必須是 `lazy-dfa+perf+pikevm`、CLI 必須是 `pikevm`；沒有標記、標記不只一種、與角色不符都拒收。
2. **結構證據**：標記是自述，所以另掃執行檔裡 `regex-automata` 各引擎原始碼的 panic 位置字串。CLI 不得含 lazy DFA、完整 DFA、backtrack 與字面前置過濾（`aho-corasick`）；daemon 必須含 lazy DFA 與字面前置過濾，且不得含完整 DFA、backtrack。這一道抓得到「標記沒變，但引擎從別條相依路徑被帶回來」。字面前置過濾只用 `aho-corasick` 當證據：Rust 標準函式庫自帶一份 `memchr`（backtrace 的 `object` 相依），帶除錯資訊的執行檔裡每支都有它的路徑。

```bash
python3 scripts/rust/check_regex_engine.py --binary target/release/serialwrapd --binary target/release/serialwrap
```

角色由檔名判斷（`serialwrapd`／`serialwrap`，含 `.exe`），其他檔名要用 `--role daemon|cli` 指定（`--role` 套用到本次所有 `--binary`）。起點版本的執行檔會被擋下（沒有標記，且帶著完整 DFA 與 backtrack），合併建置的 CLI 也會被擋下。

## 測試

R4：同一套 `pyre_*`、`redos`、golden 測試在兩種引擎下各跑一次，結果必須相同。

- `cargo test -p sw-proto --features test-fakes`（PikeVM）與 `… --features test-fakes,regex-lazy-dfa,regex-perf`（daemon）；兩種組合各 226 支測試，逐檔結果相同（`pyre_golden`、`redos`、`pycompat_golden`、`regex_no_unicode_classes`、`pyre_escape_golden` 等）。
- `crates/sw-proto/tests/regex_engine_fallback.rs`：十個讓 lazy DFA 吃力的案例（定長重複造成狀態集合爆量、大型 Unicode 類別、整份掃完都不命中、IGNORECASE 與多文字系統、fancy-regex 自己回溯的反向參照與環視），期望值取自 CPython `re.finditer`，由 `scripts/rust/goldens/gen_regex_engine_fallback.py` 產生。輸入長度由環境變數 `SW_REGEX_FALLBACK_SCALE` 選擇：未設定（預設，dev profile 與 CI）跑短輸入；設成 `large` 跑長輸入，讓 lazy DFA 的快取真的被塞滿並清掉，要搭配 release：`SW_REGEX_FALLBACK_SCALE=large cargo test --release -p sw-proto --features test-fakes[,regex-lazy-dfa,regex-perf] --test regex_engine_fallback`。起點版本、PikeVM、lazy DFA 三種建置在兩種規模下都與 CPython 一致。**長輸入不在 CI 跑**（要多編一份 release 的 sw-proto 與 regex 相依），只在本項與引擎配置變動時手動跑。
- CI（`rust.yml`）新增「cargo test（Linux，PikeVM 引擎：sw-proto）」一步。原本的 `cargo test --workspace --all-features` 因特徵合併跑的是 daemon 的引擎組合，所以 CLI 的組合要另跑；這一步重編 sw-proto 與 regex 相依，加上測試，暖快取下約 1 分鐘。

## 效能（R5、R6）

方法：基準是起點 commit 的 release 建置；兩邊用同一份假板、同一份拋棄式 daemon 沙箱（`scripts/rust/bench_v053` 的 worker），以 ABBA 順序交錯，每列 8 輪有效輪次；每輪前後讀 load，超過 12 的輪次作廢重跑（load 常在 5～10 之間，另有他人的工作）；CPU 取行程層級的 CPU 時間。補充四個 harness 沒有的情境（長行視窗、大量事件規則、持續 1 MB/s 接收、Unicode 最壞情況）由補充驅動跑，沿用 harness 的 worker 與取樣，不屬於 repo。

| 列 | 內容 | 起點（中位數） | 本項（中位數） | 比值 | 配對比值中位數 |
|---|---|---|---|---|---|
| 131,072 字元視窗 | 前景 4 MB 輸出，視窗恆滿（ms／MB） | 108.3 | 107.9 | 0.997 | 0.990 |
| 131,072 字元視窗（長行） | 前景 8 MiB 輸出，由 64 KiB 長行組成（ms／MB） | 109.1 | 106.6 | 0.977 | 0.991 |
| 大量事件規則 | 160 條 regex 規則逐行比對，230400 baud（ms／MB） | 13,407 | 13,264 | 0.989 | 0.991 |
| 16 KB 命令 | 每個命令的 CPU（ms） | 8.21 | 8.19 | 0.997 | 1.014 |
| 持續 1 MB／s 接收 | 8 MB，無規則（ms／MB） | 102.5 | 105.8 | 1.032 | 1.012 |
| 全速接收（參考） | 20 MB（ms／MB） | 71.1 | 73.2 | 1.030 | 1.023 |
| 最壞：Unicode 類別 | 25 條大型 Unicode 類別的定長重複規則，多文字系統輸入（ms／MB） | 7,650 | 7,708 | 1.008 | 1.011 |

所有列的中位數比值與配對比值中位數都在 1.1 以內。單一配對有雜訊（最差配對最高 1.35，出現在 1 MB／s 接收；其餘列的最差配對 1.03～1.24），判定用中位數。

R6 的停損經過：第一版只留 lazy DFA（不帶 `perf`）時，大量事件規則一列的中位數比值為 1.18（配對比值中位數 1.13，8 輪有效；量測時 load 5～11），超過 1.1 倍，所以先把 `perf`（字面前置過濾）加回 daemon（那個版本只重量了超標的這一列）。加回之後七列都在線內，該列為 0.989，不需要完整 DFA。

量測限制：事件規則的輸入速率要壓在 matcher 佇列不溢位的範圍（230400 baud；1 MB／s 時 matcher 來不及，佇列丟行，CPU 就不可比），每輪都檢查沒有丟行與規則全數載入；最壞情況的規則得通過 ReDoS 檢查（只能用定長重複或單一量詞），所以用大型 Unicode 類別的定長重複造成狀態集合爆量。

## 體積

`strip --strip-all` 後（與 `scripts/rust/bench_v053/size_limits.json` 的量法相同），位元組：

| 執行檔 | 起點 | 本項 | 差 | 上限（R1～R9 目標） | 離目標 |
|---|---|---|---|---|---|
| Linux `serialwrapd` | 7,800,048 | 7,600,720 | −199,328 | 5,067,526 | 還差 2,533,194 |
| Linux `serialwrap` | 5,564,912 | 4,881,528 | −683,384 | 3,610,910 | 還差 1,270,618 |
| Windows `serialwrapd.exe`（交叉編譯） | 7,339,008 | 7,149,056 | −189,952 | 5,068,700 | 還差 2,080,356 |
| Windows `serialwrap.exe`（交叉編譯） | 5,322,752 | 4,672,000 | −650,752 | 3,623,257 | 還差 1,048,743 |

daemon 因為 R6 加回字面前置過濾而比只留 lazy DFA 的版本（7,222,488）大 378,232 位元組；缺口照實回報，不放寬門檻。其餘縮減由下一項（E4 的建置設定，R7、R9）負責，本項不改 `[profile.release]`。

## 可重現建置（R8）

同一個 commit 在兩個全新的 target 目錄各用 `scripts/rust/mkbundle.sh --release-bundle --stage 3 --profile release` 建一次：剝除後的 `serialwrap`、`serialwrapd`、兩個 `.debug` 符號檔與 `SYMBOLS.json` 逐位元組相同；`.debug` 與執行檔的 GNU build-id 相同，`.gnu_debuglink` 指向對應的符號檔。

建置時間：乾淨建置的 daemon＋CLI，分開建置比合併建置多編一次 sw-proto、sw-core 與 regex 相依：安靜時約 55 秒 → 78 秒（release 建置，兩次各自呼叫），機器 load 9～14 時 65 秒 → 110 秒。release 與 tests 工作流程的建置步驟各多這一段；`rust.yml` 另多 PikeVM 測試一步，約 1 分鐘。
