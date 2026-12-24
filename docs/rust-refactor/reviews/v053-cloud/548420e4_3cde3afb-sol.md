## A 前輪 finding 核對

| 編號 | 原嚴重度 | 狀態 | 累計未修輪數 | 說明 |
|---|---|---|---:|---|
| V053-548420e-1 | High | 已修 `7a59e261` | 0 | 整份及逐列作廢原因均保留，輸出、合併、重算後仍為 INVALID。 |
| V053-548420e-2 | High | 已修 `7a59e261` | 0 | 拒絕非有限限值；原始檔無效限值改用計畫限值重算。 |
| V053-548420e-3 | High | 已修 `7a59e261` | 0 | CPU 改用含已結束執行緒的行程 CPU clock，並交叉核對 ticks；原反例得到 16 ms／60 秒。 |
| V053-548420e-4 | High | 已修 `7a59e261`、`f850052e` | 0 | 動態指標缺 profile、缺參數快照或參數不足，均不作產品判定。 |
| V053-548420e-5 | Medium | 已修 `7a59e261` | 0 | 合併前核對主機、commit、執行檔雜湊等身分，不同候選拒絕合併。 |
| V053-548420e-6 | Medium | 已修 `7a59e261` | 0 | CLI 與 runner 均先將執行檔目錄轉成絕對路徑。 |

## B 新發現

已逐一查看 `548420e4..3cde3afb` 的四個 commit，無 merge commit。

| 審查項目 | 結果 |
|---|---|
| 1. 是否誤報達標 | 前輪六條失敗路徑已修；新增回歸測試有一項 Medium 缺口，見下。 |
| 2. 量法是否公平 | 本輪保留 ABBA、暖機、相同假板與 WAL 樣板，未改 Q／C 規則。有效校準列倍數均在 ±10% 內。 |
| 3. 隔離與行程回收 | 未發現本輪引入正式 daemon 連線路徑。測試與實跑無 worker 錯誤、無殘留回報；結束後 worker 掃描為空。 |
| 4. 必跑驗證 | 兩支測試檔及 `size`、`rpc`、`wal` 全部完成；實跑約 11 分鐘，不含排隊。 |

命令在同一次 `heavy-slot serialwrap-v053 nice -n 10` 工作內循序執行，使用指定的 `CARGO_TARGET_DIR`、沙箱 `TMPDIR`，並移除 PATH 中的 `/mnt/` 項目：

```bash
B=~/b-log/rust-refactor/exec/v053/release-052-bundle/versions/0.5.2/bin
O=~/.cache/serialwrap-cargo/solrev-v053-v053-bench-harness-target/review-3cde3afb-20261224T105004
A=(--base-bin "$B" --cand-bin "$B" --rounds 4 --pidns host --load-limit 1000)

/usr/bin/python3 -B -m pytest -q -p no:cacheprovider tests/test_bench_v053.py tests/test_bench_v053_rig.py
/usr/bin/python3 -B -m scripts.rust.bench_v053 size "${A[@]}" --out "$O/size" --stem run
/usr/bin/python3 -B -m scripts.rust.bench_v053 rpc "${A[@]}" --out "$O/rpc" --stem run --quick
/usr/bin/python3 -B -m scripts.rust.bench_v053 wal "${A[@]}" --out "$O/wal" --stem run
/usr/bin/python3 -B -m policy_check --repo .
```

| 命令 | 最後一行結果／摘要 | 輸出 |
|---|---|---|
| pytest | `179 passed in 14.28s` | exit 0 |
| size | `判定摘要：校準 4、證據不足 8` | [JSON](~/.cache/serialwrap-cargo/solrev-v053-v053-bench-harness-target/review-3cde3afb-20261224T105004/size/run.json) |
| rpc | `判定摘要：校準 5、INVALID 1` | [JSON](~/.cache/serialwrap-cargo/solrev-v053-v053-bench-harness-target/review-3cde3afb-20261224T105004/rpc/run.json) |
| wal | `判定摘要：校準 3、INVALID 1` | [JSON](~/.cache/serialwrap-cargo/solrev-v053-v053-bench-harness-target/review-3cde3afb-20261224T105004/wal/run.json) |
| policy check | 25 pass、0 fail、2 warn（R-19、R-22） | exit 0 |

三個子命令皆 exit 0，JSON 旁均有同名 Markdown。RPC 與 WAL 的作廢列分別為基準跨輪差距 11.3%、19.3%。這是 **0.5.2 對自身的校準**，不能作產品達標證據。

**V053-3cde3af-1 [Medium] [tests/test_bench_v053.py:1257](tests/test_bench_v053.py:1257) — 新增參數要求使無效紀錄回歸測試失去辨識能力。**

`test_non_finite_load_or_process_records_are_missing_evidence_not_a_pass` 傳入 `profile="full"`，卻沒有傳入 `params`。`f850052e` 新增參數快照檢查後，即使移除 load／行程數有效性修正，NaN 等輸入仍可因「缺參數」判證據不足，使原斷言通過。

已只在記憶體中移除兩個有效性檢查，直接執行原測試函式：**六格斷言 6/6 仍通過**。對照 `7a59e261`，移除相同檢查後，load=NaN 的案例會得到「達標 300×」，原斷言會失敗；確認是本輪後續修正引入的測試退化。

**確切修法：**傳入有效的完整參數快照，斷言必須為「證據不足」且原因明確指向無效 load／行程數；另加同參數的正常紀錄控制組，確認能進入達標判定。移除有效性檢查後，各格必須亮紅。

全程未修改版本庫檔案；起訖均為乾淨的 `3cde3afb`。

## 既有碼待辦（不計入結論）

無。

## 對裁決的異議（不計入結論）

無。

結論：需修正