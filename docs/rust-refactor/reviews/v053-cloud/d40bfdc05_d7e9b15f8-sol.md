> 審查者：gpt-6.2-astra（pi API，擁有者 2026-12-25 指定）

（pi API 額度用完，本次實際由 codex 訂閱的 gpt-6.2-astra 執行）

## A 前輪 finding 核對

無。

## B 新發現

審查範圍為 `d40bfdc05..d7e9b15f8`，共五個提交，無 merge commit。以下為本地核對與實測結果。指定的兩個 pi API 均未完成審查：`gpt-6.2-astra` 回覆額度用盡，`claude-fable-5-2` 回覆餘額不足。因此仍缺擁有者指定模型的正式審查。

| 審查清單 | 結果 |
|---|---|
| 1．N2，每案驗結果 | 三個新 Rust 測試檔均有結果斷言。靜態抽查五種改壞方式：SHA-256 漏接第二塊 `bc`、`setdefault` 覆寫既有 `null`、第二次 `set_wal_dir` 無效、Ctrl-D 誤送 `0x03`，四者都會使現有斷言轉紅。第五種是把 regex 的溢位錯誤改成同文案的一般語法錯誤，新增的 oracle 仍會綠，見第 3 項 finding。 |
| 2．N1／N3，產品碼差異 | 只有 `4c3846a41` 修改產品碼，涉及 YAML merge、binary key、NEL 與 regex 診斷。`8bb8ad24d`、`f62426494` 先加入案例，未見為取得覆蓋而新增的產品開關。NEL 與空群組名稱仍有可重現的差異，見第 1、2 項。 |
| 3．N4，豁免 | 本輪未新增豁免。開發比較檔記錄原清單 936 行中有 632 行獲覆蓋、301 行仍未測、3 行改寫。後測 metadata 對應 `d7e9b15f8`，但只有 Linux，且 `run_ok=false`、一個 binary 失敗；正式雙平台 gate 尚未通過。[逐行比較](/tmp/sw.2bxHXY/coverage-comparison.json) · [後測 metadata](/tmp/sw.2bxHXY/cov-linux-after/meta.json) |
| 4．N5／N6，時間與隔離 | 新 Rust 測試使用固定時間戳、內嵌 fixture 與檔案系統替身。未見固定 sleep、修改程序環境或 cwd、啟動子行程、存取正式 daemon 或真實家目錄。 |

**定向實跑。** 使用指定 `CARGO_TARGET_DIR`，透過 `light-slot` 依序跑完三個測試 binary。命令如下。

```bash
CARGO_TARGET_DIR=~/.cache/serialwrap-cargo/solrev-v053-v053-coverage-cli-target \
CARGO_INCREMENTAL=0 CARGO_BUILD_JOBS=6 \
~/b-log/rust-refactor/exec/v053/bin/light-slot \
cargo test --locked -p sw-proto --features test-fakes \
  --test v053_values --test v053_validation --test v053_oracles --no-fail-fast
```

| 測試 | 結果 |
|---|---|
| `v053_oracles` | `8 passed; 1 failed` |
| `v053_validation` | `8 passed; 0 failed` |
| `v053_values` | `7 passed; 0 failed` |

合計 **23 passed、1 failed**，退出碼 `101`。Cargo 最後一行為 `` `-p sw-proto --test v053_oracles` ``。唯一失敗案例包含兩筆 RPC 整數差異，列於既有碼待辦。

本輪唯一變動的 Python 檔為 fixture 產生器。以 `LC_ALL=C python3.12 -B` 經 `runpy.run_path` 實跑，將最後的 `Path.write_text` 換成與已提交 fixture 的逐位元組比對。比對通過，最後一行為 `產生 595 筆 Python oracle`。工作樹乾淨。

**V053-d7e9b15-1 [High] `crates/sw-proto/src/yaml11/resolve.rs:1393` — CR 後接原始 NEL 時，YAML 會少一個換行。** 實跑輸入 `"x: |\n  a\r\u0085  b\n"`，PyYAML 6.0.3 得到 `x = "a\n\nb\n"`，候選 Rust 得到 `x = "a\nb\n"`。新增的 `replace` 把 NEL 換成 LF，與前一個 CR 組成 CRLF，解析器遂將兩個原始換行合併。應逐個辨識原始換行序列，只將原本相鄰的 CRLF 算作一次；把 CR＋NEL 與 CR＋LF 並列加入 block scalar oracle，分別驗證兩個及一個換行。[產品位置](crates/sw-proto/src/yaml11/resolve.rs:1393)

**V053-d7e9b15-2 [High] `crates/sw-proto/src/pyre/parse.rs:563`、`:602` — 本輪修正的名稱診斷在名稱為空時仍回錯文字。** 實跑 `(?P=` 與 `(?(`，Python 3.12 分別回 `missing group name at position 4`、`missing group name at position 3`，候選均回 `missing ), unterminated name`。輸入 `(?()a)` 時，Python 回 `missing group name at position 3`，候選回 `bad character in group name '' at position 3`。應在兩條路徑讀取名稱後先判空並回 `missing group name`，再判斷右括號及名稱是否合法。以這三個輸入對照完整錯誤文字與位置。[具名反向參照](crates/sw-proto/src/pyre/parse.rs:563) · [條件群組](crates/sw-proto/src/pyre/parse.rs:602)

**V053-d7e9b15-3 [Medium] `crates/sw-proto/tests/v053_oracles.rs:108` — regex oracle 遺失了 fixture 已記錄的錯誤類別。** 輸入 `a{999999999999999999999999}` 的 Python 期望為 `regex_overflow`。若產品改回同文案的普通 `CompileError::Re`，新增測試仍會通過，因為兩條 `Err` 分支都只比較字串。正式 completion 路徑卻會從 `Crash` 變成 `Invalid`。應按 fixture 的 `op` 分別斷言 `CompileError::Overflow` 或 `CompileError::Re`，再比較文字。[fixture](crates/sw-proto/tests/fixtures/v053_oracles.json:4306) · [測試比較處](crates/sw-proto/tests/v053_oracles.rs:108) · [正式分派](crates/sw-proto/src/pyre/mod.rs:471)

## 既有碼待辦（不計入結論）

`Params::int_or` 的回傳型別為 `i128`，本輪未修改此實作。定向實跑確認 oracle 第 571、577 列失敗：`10**400` 與 `1e100` 在 Python 均可轉為整數，Rust 均回 `int too large to convert`。此項仍待擁有者裁決，brief 要求的新測試連五次全綠尚未達成。[RPC 實作](crates/sw-proto/src/rpc_types.rs:288)

## 對裁決的異議（不計入結論）

無。

結論：需修正