> 審查者：codex gpt-6-astra（擁有者 2026-11-08 指定；12-11 起 Opus 實作項目固定由 astra 審查）

## A 前輪 finding 核對

無（本次為整包審查）。

## B 新發現

**V052-69647ef-1 [Medium] [console.rs:629](crates/sw-core/src/session_core/console.rs:629) — line-buffer 孤兒輸入進入 arbiter 後遺失孤兒身分，超過期限仍會執行。**

`orphan_line_segment` 只在 `admit_console_line` 拒收時記錄丟棄；成功入列後，沒有保留離線時間、lifetime、input_epoch 與原始 bytes。孤兒計時器又只追蹤 DeferredBuffer，因此尚未送出的排隊命令脫離 O5～O8 管理。

已用本提交的 CoreHarness、FakeClock 獨立重現：

1. line-buffer console 在登入 probe 期間輸入 `sleep 5\recho B\r`，隨即離線。
2. 離線後第 29 秒完成 probe；`sleep 5` 開始，`echo B` 排隊。
3. **預期：**第 30 秒丟棄尚未送出的 `echo B\r`，恰記一筆 `client_gone_expired` WARNING 與 META。
4. **實際：**第 31 秒仍為 `accepted`、`started_at=null`；第 34 秒第一行完成後，產生 `echo B` 的 `StartOp`，狀態變成 `running`。全程 `warns=[]`、`rejects=[]`。
5. 另構造排隊期間注入 boot banner：同樣沒有 `boot_banner` 孤兒丟棄紀錄。

**確切修法：**讓 line-buffer 孤兒命令在 arbiter 排隊期間保留孤兒帳本，直到實際送出或丟棄才結算；計時器須涵蓋這些尚未送出的命令，BC-02／連線失效與 queue flush 也須按原身分、原因及 bytes 恰記一次 WARNING／META。成功入列不能視為已送出。

指定 repair 的核對結果：

| Repair | 核對 |
|---|---|
| 第一輪 F1 | 離線入口已先切割，再進延後移除；backlog 加殘片與逾時測試通過。 |
| 第一輪 F2 | probe 路由改按原序處理；在線 A、後到離線 B 的測試通過。 |
| 第一輪 F3 | 跨段組行已保留 secret 判斷；兩個方向的測試通過。 |
| 第一輪 F4 | raw replay 的孤兒標記已保留至 lane 結算；上述新 finding 是另一條 arbiter 路徑。 |
| 第一輪 F5 | line overflow／arbiter 拒收已記錄；測試通過。 |
| 第二輪 F1 | 回放出列後離線再失效，已按實際 reason 記錄；測試通過。 |
| 第二輪 F2 | 撤銷放回後重新切割純殘片與混合輸入；測試通過。 |
| 第二輪 F3 | D10 已注入實際密碼回顯，檢查 WAL、mirror、console、agent log；實跑通過。 |

未發現既有測試被刪除或改名；四處既有預期變更均有 commit 說明，可對應 O2／O4／O8。本包沒有修改 Python 測試。

所有指定測試均逐支、單行程執行，命令形式如下；`<target>` 為下表各列：

```bash
nice -n 10 env \
  CARGO_TARGET_DIR=~/.cache/serialwrap-cargo/solrev-v052-355-orphan-input-target \
  CARGO_BUILD_JOBS=6 CARGO_INCREMENTAL=0 \
  cargo test -p <package> --features test-fakes --test <target> -- --test-threads=1
```

各測試最後結果行如下，均無失敗：

```text
sw-core / i355_orphan_input
test result: ok. 24 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.71s
sw-core / i264_half_line
test result: ok. 42 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 5.36s
sw-core / i364_gate
test result: ok. 34 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 1.79s
sw-core / i364_pending
test result: ok. 15 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.63s
sw-core / session_core_console
test result: ok. 37 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.41s
sw-core / session_core
test result: ok. 90 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.98s
sw-core / session_core_lease
test result: ok. 78 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 2.63s
sw-core / deferred_bc02
test result: ok. 18 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.01s
sw-core / tcp_console_lease
test result: ok. 27 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.56s
sw-core / lease_selftest
test result: ok. 34 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 32.92s
sw-daemon / login_retention_rpc
test result: ok. 5 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 6.01s
sw-daemon / rpc_console
test result: ok. 55 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 14.15s
sw-daemon / issue311_secret_echo
test result: ok. 61 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 45.44s
```

獨立重現測試以 stdin 編譯，未寫入原始碼檔案；產物位於指定 target 目錄。執行命令：

```bash
nice -n 10 ~/.cache/serialwrap-cargo/solrev-v052-355-orphan-input-target/reviewer_i355 \
  reviewer_line_orphan --nocapture --test-threads=1
```

```text
test result: FAILED. 0 passed; 2 failed; 0 ignored; 0 measured; 24 filtered out; finished in 0.03s
```

這兩項是新構造的規則驗證紅燈，非指定套件的偶發失敗。未修改工作樹；最終 `git status --short` 為空。

## 既有碼待辦（不計入結論）

無。

## 對裁決的異議（不計入結論）

無。

結論：需修正