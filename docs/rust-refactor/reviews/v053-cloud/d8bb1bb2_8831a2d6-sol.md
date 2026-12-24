> 審查者：codex gpt-6-astra（擁有者 2026-11-08 指定；12-11 起 Opus 實作項目固定由 astra 審查）

## A 前輪 finding 核對

無。

## B 新發現

| 清單項目 | 審查結果 |
|---|---|
| 0．登記範圍 | 依裁決交編排者整合，不列 finding；待登記項目列於下節。既有五個 S1 節點均保留，未修改凍結鎖、corpus、golden 或 `tests/acceptance/**`。 |
| 1．解壓器 | 通過。核對碼表、位元讀取、回溯距離、輸出邊界、紀錄長度與碼位運算，未發現輸入可觸發的 panic、越界、無限迴圈或整數溢位。15 項解壓器／畸形資料測試全部通過。 |
| 2．Python 等價 | 本輪替換範圍通過。143,514 筆 TSV 名稱與 CPython 3.12.3 對照通過；35,296 筆非規則名稱含別名、小寫形式亦通過。控制字元別名接受，命名序列如 `KEYCAP NUMBER SIGN` 拒絕，與 Python `re` 一致。既有兩類規則名稱差異仍存在，列於下節。 |
| 3．記憶體上限 | 通過。[配置器測試](crates/sw-proto/tests/unicode_names_alloc.rs:121) 在量測區間呼叫正式名稱入口，要求峰值至少達所選塊長度，並限制上界；不是只量到名稱大寫化。產品每次只配置一塊解壓緩衝區，現有最大塊 5,057 bytes。 |
| 4．必要實跑 | 全部完成，結果如下。 |

逐一核對 `583e9497`、`ab75c85b`、`8831a2d6`；範圍內沒有 merge commit。正式 parser 已接上精確名稱查詢，最後一個 commit 僅修正 changelog 描述。審查前後 HEAD 均為 `8831a2d6703375fd9c5289dfef36bdab8a51cbb5`，工作樹乾淨，未修改檔案。

所有驗證均經以下 wrapper，循序執行：

```text
~/b-log/rust-refactor/exec/v053/bin/heavy-slot serialwrap-v053 nice -n 10
```

建置使用指定的 `CARGO_TARGET_DIR=~/.cache/serialwrap-cargo/solrev-v053-v053-exact-names-target`、`CARGO_INCREMENTAL=0`、`CARGO_BUILD_JOBS=6`。

| 實際命令 | 最後一行與結果 |
|---|---|
| `cargo test --locked -p sw-proto` | `test result: ok. 0 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.00s`（最後為 doc-tests）；RC=0。lib **89 passed**；名稱 parity／alloc／table 分別 **2／1／6 passed**，其餘整合測試全部通過。 |
| `python3 -B -m pytest -q -p no:cacheprovider tests/test_rust_pyre_names_data.py tests/test_rust_pyre_name_parity.py` | `4 passed in 2.56s`；RC=0，無 SKIP。保留正常 conftest。 |
| `cargo check --locked --target x86_64-pc-windows-gnu --workspace --all-features` | ``Finished `dev` profile [unoptimized + debuginfo] target(s) in 7.91s``；RC=0。 |
| `python3 -B -m policy_check --repo .` | `133 code(s) across 2 namespace(s) documented.`；RC=0，**25 pass、0 fail、2 warn**。 |

實跑時間低於 30 分鐘；heavy-slot 排隊另耗約半小時。Windows 結果僅證明交叉檢查通過；policy check 是無 PR metadata 的本地檢查，不代表 PR checklist 已驗證。本輪未重跑完整基線、體積／效能量測或 Windows 原生測試。

**NO FINDINGS**

## 既有碼待辦（不計入結論）

- 既有規則名稱差異：`cjk unified ideograph-4e00`、`hangul syllable ga` 為 Rust 接受、Python 拒絕；`CJK UNIFIED IDEOGRAPH-04E00` 為 Python 接受、Rust 拒絕。本輪沒有修改這些規則。
- 編排者整合時補登 `coverage_map`／L1 必要集合：
  - `unicode_name_tests::hash_key_collision_with_a_table_name_is_rejected`。
  - `unicode_names_tests` 本輪新增的全部 15 個測試節點，見[測試檔](crates/sw-proto/src/pyre/unicode_names_tests.rs:164)。
  - `unicode_names_table::every_chunk_fits_one_decompression_window`。
  - `unicode_name_python_parity::{probes_match_python_312_except_known_divergences, hash_key_collision_probe_is_listed_and_rejected}`。
  - `unicode_names_alloc::name_lookup_heap_peak_is_one_window_and_one_name_at_most`。
  - Python：`test_names_table_regenerates_byte_identical`、`test_embedded_chunks_inflate_to_the_tsv_records`、`test_tsv_names_resolve_like_cpython_re`、`test_probe_python_column_matches_cpython_re`。
- 裁決指定的三支 BC／universe 登記測試由編排者統一處理。
- 本次重現既有 R-19 workflow gate 解析警告、R-22 的 3,398 個文件懸空引用警告。
- 逐位元組重生已在本機通過；其他 zlib 版本及插樁後耗時沒有本輪實證。

## 對裁決的異議（不計入結論）

無。

結論：可放行