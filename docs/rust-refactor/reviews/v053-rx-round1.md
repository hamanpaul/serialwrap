# v053 RX 第 1 輪交付

範圍：`feature/v053-rx`，起點 `ebc8c1ca`。只處理 issue 415 同批 RX 與 brief 指定的三個附帶項目；未 merge、rebase、push，未變更契約、coverage_map 或凍結鎖。未接觸 production、真實序列埠、Windows 程式、Docker 或其他 checkout。

## 審查項目

- V053-404692d-1（Medium）：起點已含 `e0507630` 修正；沿用已提交的四格回歸，本輪補同批路徑。
- 前輪 A 段無未修 High／Medium，B 段無新增 High／Medium。V053-16b30d2-1（Low）在起點已完成文件通則。
- V053-16b30d2-2：新增逐鍵輸入後獨立 CR、中間候選採用後又被未完成尾行暫緩再按 Enter，兩格全綠。
- V053-404692d-2：快照等待的 Q／C 分支與無候選分支都納入 pending 結清期限；已到期但尚有 raw 未發布時沿用輪詢，避免空轉。

## 提交

| commit | subject |
|---|---|
| `dedfaa5c` | test(core): 補齊獨立 Enter 與暫緩中間候選兩格 |
| `0ca75106` | test(core): 先鎖住同批 prompt 半行的 B1 至 B6 規則 |
| `86eb3e33` | test(core): 將事件等待的逾時保護設為三十秒 |
| `37859b93` | fix(core): 同批 prompt 與半行保留重新分類狀態 |
| `496dad46` | fix(core): 將 pending 結清期限納入快照喚醒時刻 |
| `4113207d` | chore(core): 移除正式組態多餘的可變邊界 |

文件與 changelog 由本報告所在提交一併交付。

## B1～B6 與紅燈

`crates/sw-core/tests/i264_half_line.rs` 新增六個 `i415_b1_`～`i415_b6_` 測試；B2 與 B5 共用完整時序，B5 有同批、逐 byte、24 組固定種子隨機切分，兩種尾行共 52 格。切分 prompt＋半行、Enter 回顯、新 prompt 及 agent 結果；逐格核對等待中零 TX、新 prompt＋Q−1 ns 仍等待、Q 時開閘、最後 `done`／stdout `X`。

未修產品碼上，B1、B2、B4、B5 四項轉紅，原因分別是沒有保存重新分類狀態、回顯使 agent 在新命令執行中變成 `running`、按鍵被當程式輸入；B3、B6 保護既有綠燈。該次 filter 亦包含既有 backspace 測試，合計 3 passed／4 failed。紅燈測試先提交 `0ca75106`，實作 `37859b93`。實作後半行檔 54 passed。

沒有移除或改寫任何既有測試斷言。共用 ActorRig 的牆鐘失敗保護由 5 秒改為 30 秒，符合 brief；正向同步與產品期限仍由明確事件、受控假時鐘判斷。新增案例不依賴真實硬體，採 Rust fake UART／console；沒有 Python 基線修改，不需實機 regression case。

## 不成立主張

無。

## SPEC-GAPS

1. **B5 任意切分的時間口徑**：若批次可以相隔 Q 以上，就無法同時保留 issue 415 的既有開閘時刻。例：先發布乾淨 prompt，Q 到期時尚無後綴，既有規則要求結案；Q＋1 ns 才送 `ec`，已不能撤回送出的 agent TX。同批送出則 B1 禁止結案。`append_with_time` 在追加 RX 之前先補判已到期觀察，`GateQuiet::due` 取 Q／C 的較早者，故也不可能用後綴回溯修正。本輪實作及隨機測試的口徑為同一事件時刻的任意切分。做法甲：裁決 B5 只指相同事件時刻或尚未到期的切分；做法乙：加入明確 RX 結束訊號或更長等待／重設 C 的規則，接受改變 Q／C 行為。BLOCKED-OWNER：未自行選擇跨 Q 的新語意。
2. **B3 的 Q 與 B6 保留的 issue 415 飢餓上限 C（靜態推導）**：既有 `GateQuiet::due` 為 `min(last_rx＋Q, first_at＋C)`，候選不足期間不重設 `first_at`；候選恢復時又以 `since` 為下限。115200 bps 的 C＝500 ms；若 prompt＋半行在 tp 出現，Ctrl-U 的清行回顯在 tp＋1 s 才到，既有機制會在回顯當下結案，不能滿足「自回顯靜置 Q」。這同樣存在於起點的分批情形。B3 測試涵蓋回顯在 C 之前、readline／BusyBox 兩格，沒有宣稱跨 C 已滿足。做法甲：保留既有 C，裁決 B3 為 Q／C 較早者；做法乙：清行回顯恢復候選時重設 C（閘門與 pending 一起），保證完整 Q，並裁決為 issue 415 的例外。BLOCKED-OWNER：待編排者裁決，未放寬斷言或修改既有 C。
3. `contracts/behavior_changes.yaml` 與 L1／coverage 登記由整合者承接。本輪未改動；下列建議條目只供審閱，須一併處理前兩項語意裁決。

4. **整包額外 FAIL 未完成歸因**：`sw-daemon::event_lifecycle::shutdown_aborts_long_handler_within_budget` 在本輪整包失敗，子行程 exit 1，stderr 為 `shutdown incomplete: event handlers not reaped: o.long`，intake→exit 5160 ms、stop→exit 5210 ms。起點產品碼的單檔兩次各 4 passed、起點 sw-daemon 整包該檔亦 4 passed；還原本輪產品碼後單檔 4 passed（5049／5099 ms）。因此不能主張已證實是起點失敗，也不能以 flaky 或環境理由放行。停止／event handler 的回收實作不在 brief 範圍，本輪未擴修。做法甲：由停止流程的 owner 在同一候選補排程／回收證據並修根因；做法乙：由編排者提供可重現的起點失敗證據再裁決歸屬。BLOCKED-OWNER：保留原整包 FAIL，該門檻尚未全綠。

建議擴充既有 BC-27 的 `compatibility_impact`，BC-22 說明同步引用；其餘欄位與既有 `case_ids` 保留：

```yaml
# 建議，尚未寫入 contracts/behavior_changes.yaml
id: BC-27
compatibility_impact: >-
  issue 415 後續：同批 prompt 與未完成文字視同足夠後重新分類，
  human 行保持在途、不走 200 ms 判定；Enter 以本筆 TX 開新行，回顯不算新行候選，
  等新命令之後的 prompt 靜置 Q。重新分類後的非 Enter／Ctrl-U 按鍵維持半行，
  含 Ctrl-C；一般程式中的 Ctrl-C 不變。BC-22 pending 使用相同分類記帳。
  跨 Q／C 的批次時間與晚於 C 的清行回顯待裁決。
```

新增 Rust 節點交由 coverage／L1 登記參照（BC-27 目前沒有 `contract_tests` 欄位，不建議擅自新增 schema 欄位）：

```text
  - crates/sw-core/tests/i264_half_line.rs::i415_b1_same_batch_prompt_and_unfinished_tail
  - crates/sw-core/tests/i264_half_line.rs::i415_b2_same_batch_enter_opens_new_line
  - crates/sw-core/tests/i264_half_line.rs::i415_b3_same_batch_ctrl_u_echo_reopens_after_quiet
  - crates/sw-core/tests/i264_half_line.rs::i415_b4_same_batch_non_enter_keys_wait_until_w
  - crates/sw-core/tests/i264_half_line.rs::i415_b5_random_rx_partitions_preserve_gate_and_result
  - crates/sw-core/tests/i264_half_line.rs::i415_b6_running_output_and_idle_path_unchanged
  - crates/sw-core/tests/i264_half_line.rs::i415_separate_enter_after_keys_or_held_middle
```

## 既有碼待辦

- 尚無 prompt 前綴出現前的分次 type-ahead 不加計行數，保留已知限制。
- `i364_human_cat_prompt_like_line_opens_gate_early` 的名稱與現有斷言語意相反，依規則列 Low，不改名或凍結鎖。
- 其他分支的 graceful_stop finding 不在本輪範圍，沒有處理。

## 驗證

所有測試以前景執行並等結束，Cargo 使用指定 target directory、light-slot／heavy-slot；PATH 不含 `/mnt`，TMPDIR 由 `mktemp -d /tmp/sw.XXXXXX` 建立。原始日誌保留於本輪 `/tmp/sw.jFkI3L`。

| 檢查 | 結果／日誌 |
|---|---|
| 紅燈 `i264_half_line i415_b` | 3 passed／4 failed，`red.log` |
| 修正後半行檔 | 54 passed／0 failed，`focused.log` |
| `cargo test -p sw-core --features test-fakes --no-fail-fast`（PikeVM） | 3410 passed／0 failed／1 ignored，`sw-core.log` |
| 最終 `cargo test -p sw-core -p sw-daemon --features test-fakes --no-fail-fast`（daemon 特徵） | sw-core：3410 passed／0 failed／1 ignored；sw-daemon：800 passed／3 failed／8 ignored。命令 exit 101，`final-crates.log` |
| 起點 sw-daemon 整包 | 801 passed／2 failed／8 ignored，exit 101，`baseline-daemon.log` |
| 起點 event_lifecycle 單檔兩次 | 各 4 passed／0 failed，`baseline-event-1.log`、`baseline-event-2.log` |
| 本輪 event_lifecycle 單檔重跑 | 4 passed／0 failed，`current-event.log`；未改判先前整包 FAIL |
| Windows `cargo check --workspace --tests --target x86_64-pc-windows-gnu` | exit 0，`windows.log`；沒有執行 Windows 程式 |
| `python3 scripts/rust/check_cfg_boundary.py` | exit 0，0 違規，`cfg.log` |
| `python3 -m tools.contracts check` | `ok=true`、findings 0，`contracts.log` |
| `python3 tests/acceptance/regen_lock.py --check` | 案例鎖／屬性／統計與 L1 結構兩項 OK，`lock.log` |
| `python3 -m policy_check --repo .` | 25 pass／0 fail／2 warn（R-19 CI gate 解析、R-22 既有文件引用），`policy-final.log` |
| changelog fragment 解析及收斂 | 51 則全部可解析／收斂；未載入會探測 production 的 pytest conftest |

整包失敗逐名列出：

- `event_lifecycle::shutdown_aborts_long_handler_within_budget`：見 SPEC-GAPS 第 4 項，未歸因、未放行。
- `handoff_stop::default_cli_update_scope_cannot_bypass_foreign_daemon`。
- `handoff_stop::handoff_then_successor_never_double_held`。

後兩項均在 `tests/support/handoff_cli.rs:60` 因缺少 test-fakes CLI 而失敗，為 brief 明列例外；起點整包實跑重現同兩支、同失敗訊息，未改成 PASS。基準驗證只暫時替換本輪兩個產品檔；驗證時 `git diff ebc8c1ca -- crates/*/src/** sw_core/** Cargo.toml Cargo.lock` 為空，所有產品碼等於起點。兩次實驗都用 `finally` 還原原始 bytes 並核對一致，沒有建立其他 worktree、reset 或 stash。

ignored 保留原有能力標記：sw-core 1 支 `cap_posix_pty__endpoint_slave_never_exclusive`；sw-daemon 8 支（4 個 Windows COM、1 個 interactive desktop、1 個 POSIX PTY、2 個 Windows native）。未新增 ignored／SKIP，也未以 Linux 假環境或交叉編譯宣稱 Windows 原生、實體 UART 的 PASS。

沒有觸及 Python 檔，未跑全套 pytest、contract_blackbox、workspace cargo test、slice gate、Docker 或出口 driver。依 brief 的硬性禁令，Cargo test 只選受影響兩個 crate；Windows 只交叉編譯。

## REMAINING:

- BLOCKED-OWNER：B5 跨 Q 的時間口徑、B3 晚於 C 的清行回顯。
- BLOCKED-OWNER：額外的 event_lifecycle 整包 FAIL 未完成歸因；整包門檻尚未全綠。
- 契約建議與新增節點的 L1／coverage 登記待整合；本輪遵守不改鎖的限制。
