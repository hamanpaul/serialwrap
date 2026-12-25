---
type: perf
scope: release
---

regex 引擎只留需要的，daemon 與 CLI 分開建置（0.5.3 執行檔瘦身 E2 第二項，裁決 R1～R6、R8）。`fancy-regex` 0.16.2 固定開啟 `dfa`、`hybrid`、`nfa-backtrack`，兩支執行檔都帶了用不到的引擎；現在 daemon 只帶 lazy DFA 與字面前置過濾（PikeVM 後備），CLI 只帶 PikeVM。

- **副本**：`vendor/fancy-regex` 是 crates.io 0.16.2 的逐檔副本（`[patch.crates-io]`），只改 `Cargo.toml` 的特徵清單；`vendor/fancy-regex.upstream.json` 登記上游 `.crate` 與每個檔案的 SHA-256，`tests/test_vendor_fancy_regex.py` 核對。第三方授權清單註明它是副本。
- **特徵**：`sw-proto` 新增 `regex-lazy-dfa`、`regex-perf`，`sw-core` 轉送，只有 `sw-daemon` 開。lazy DFA 放棄或反覆清快取時自動退回 PikeVM，結果不變（`regex_engine_fallback` 以 CPython 的結果驗證起點版本、PikeVM、lazy DFA 三者一致）。
- **分開建置**：cargo 會合併同一次建置的特徵，所以 `mkbundle.sh`、`mkbundle-windows.ps1`、`release.yml`、`tests.yml` 都改成 daemon、CLI 各自呼叫 cargo；執行檔內嵌 `SW-REGEX-ENGINE=` 標記，建包時由 `scripts/rust/check_regex_engine.py` 核對標記與引擎程式碼，不符就中止。合併建置的 CLI（帶著 lazy DFA）會被擋下。
- **R6 停損**：只留 lazy DFA 時，大量事件規則一列的 CPU 為起點的 1.18 倍，超過 1.1 倍，所以 daemon 加回字面前置過濾（`perf`）；加回後七列（131,072 字元視窗兩種、事件規則、16 KB 命令、持續 1 MB/s、全速接收、Unicode 最壞情況）中位數比值 0.98～1.03。
- **體積**（剝符號後）：Linux daemon 7,800,048 → 7,600,720，CLI 5,564,912 → 4,881,528；Windows（交叉編譯）daemon 7,339,008 → 7,149,056，CLI 5,322,752 → 4,672,000。離目標（daemon 約 5.07 MB、CLI 約 3.61 MB）還有缺口，其餘由下一項建置設定處理。
- **測試與 CI**：`cargo test -p sw-proto` 在 PikeVM 與 daemon 引擎兩種組合下各跑一次，CI 多一步 PikeVM 的 sw-proto 測試（約 1 分鐘）。分開建置讓乾淨的 release 建置多約 20～45 秒。同一 commit 在兩個全新 target 目錄建出的剝除執行檔、符號檔與 `SYMBOLS.json` 逐位元組相同。
- 說明見 `docs/rust-regex-engines.md`。Windows 只做過交叉編譯驗證。
