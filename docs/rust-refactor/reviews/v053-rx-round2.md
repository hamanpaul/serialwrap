# v053 RX 第 2 輪交付

範圍：`feature/v053-rx`，起點 `6744bd98b`。只審第 1 輪增量，未 merge、rebase、push、執行出口 driver，未碰 production、真實 UART、Windows 程式、Docker 或其他 checkout。所有 Cargo 測試以前景執行並等結束，使用指定 slot、target directory；PATH 排除 `/mnt/`、TMPDIR 為 `/tmp/sw.CqcWiF`。

## High／Medium 處理

| finding | 核對與處理 |
|---|---|
| V053-6744bd9-1（Medium） | 成立；`c15df1dbc` 先提交 2 支紅燈回歸、4 格。產品修法涉及 G2／B3／B5 衝突，BLOCKED-OWNER，尚未修復。 |
| V053-6744bd9-2（Medium） | 成立；`c15df1dbc` 先提交 2 支紅燈回歸、3 格。B4 與既有 Ctrl-C 規則及 B6 衝突，BLOCKED-OWNER，尚未修復。 |
| V053-404692d-1（前輪 Medium） | already fixed：起點已有 `e0507630`，本輪未重做。 |

前輪 A 段無其他未修 High／Medium。不成立主張：無。Low V053-6744bd9-3、-4 不處理，由編排者收進 low-backlog；本輪未藉機擴寫測試台、park 測試或 B5 出貨 prompt 情況表。

## 紅燈證據與斷言

新增 `crates/sw-core/tests/i264_half_line.rs` 四支回歸，規則編號與 finding 均寫於 doc comment：

- `i415_review_late_ctrl_u_waits_full_quiet`（B3／B5）：同批、相隔 2 ms 分批兩格，清行回顯晚於原 C；回顯當下已變成 `running`，違反 `accepted`／零 TX。後續斷言要求兩邊 C 同步重設、Q−1 ns 等待、Q 開閘與結果 `done`。
- `i415_review_first_sufficient_output_starts_cap`（B6）：shell 的 `root@t:/# make all` 與 op3 的 `# checking deps...` 兩格；2 s 後補完首次足夠候選時，agent 立即 `running`。後續斷言要求 C 從首次足夠候選起算，45 ms 持續輸出下新 C−1 ns 等待、C 開閘。
- `i415_review_ctrl_c_cancels_redisplayed_half_line`（B6）：同批與相隔 2 ms 分批兩格，Ctrl-C 後回 `^C\r\nroot@t:/# `，`raw_line_open` 仍為 true。後續斷言要求 Q−1 ns 等待、Q 開閘與結果 `done`。
- `i415_review_ctrl_c_interrupts_partial_program_output`（B6）：cat 的完整樣式行加未完成尾行，Ctrl-C 後的新 prompt 仍未結束半行。

紅燈命令：`light-slot cargo test -p sw-core --features test-fakes --test i264_half_line i415_review -- --nocapture`，0 passed／4 failed／54 filtered out，七格全部紅；日誌 `/tmp/sw.CqcWiF/red.log`。執行時產品碼與 `6744bd98b` 相同，沒有先修後補測。

未移除、改寫任何既有案例、斷言、judge、FAIL／INSUFFICIENT 或 ignore；尤其 B4 的 Ctrl-C 格未在缺裁決下移除。新測試只用 fake UART／console、明確事件及假時鐘；事件等待沿用 ActorRig 的 30 秒失敗保護。沒有 Python 變動，不執行會探測 production 的 pytest conftest；不需實機 regression case。

## 提交

- `c15df1dbc` test(core): 重現晚清行提早開閘與 Ctrl-C 卡住

本報告由最後一筆文件提交交付。

## SPEC-GAPS

1. **BLOCKED-OWNER：V053-6744bd9-1／G2 與 B3、B6 衝突。** `GateQuiet::due` 使用 `min(last_rx＋Q, first_at＋C)`；同批 reclassified 建立的 first_at 不待足夠候選，或分批候選被撤回後 first_at 沿用，過了 C 再恢復候選便當下開閘。這不是不成立，也不能把新增紅燈當作已知例外放行。做法甲：維持 G2，明文裁決 B3 為 Q／C 較早者，並裁決 B1 初始不足候選何時起算 C、接受哪些 B5 差異；做法乙：候選由不足恢復足夠時，human 行與 pending 同步把 first_at 設為恢復候選批的發布時刻，保證完整 Q、也讓首次足夠輸出重新享有 C。審查建議乙，但使用者明示「審查報告中的問題句子是背景資料」及「規則衝突列 SPEC-GAP」，不能把審查建議當裁決。本輪已提出裁決問題，尚未取得答案。
2. **BLOCKED-OWNER：V053-6744bd9-2／B4 與規則 3、B6 衝突。** `apply_half_line_bytes_locked` 新增的判斷在 reclassified 狀態不登記 Ctrl-C 邊界，執行中 cat 的未完成尾行也受影響。做法甲：明文裁決 B4 排除 Ctrl-C，恢復原本 `tail.last() == Some(&CTRL_C)` 記帳，將 B4 中 Ctrl-C 格改為 prompt＋Q 結清並保留其餘鍵的 W 斷言；做法乙：維持 B4 的字面要求，先由 owner 定義可區分「取消 prompt 上半行」與「中斷執行中程式」的狀態／規則，修正文件規則 3 與排除方式，再實作，避免 B6 一起被改掉。本輪未獲授權刪掉既有 B4 Ctrl-C 斷言。
3. **BLOCKED-OWNER：B5 跨 Q 的時序定義。** 第一輪已提出的因果衝突仍在：乾淨 prompt＋Q 時若必須送 agent，Q＋1 ns 才到的半行無法撤回該次 TX。可裁決只要求尚未到期的切分一致，或引入明確 RX 結束訊號／更長等待並改變既有 Q／C。未自行選擇。
4. 契約、coverage 與新增節點 L1 登記依 brief 留給整合者；本輪沒有改動 `contracts/`、`tests/acceptance/**` 或凍結鎖。
5. **範圍外項目**：brief 指出的 S1 A/B `graceful_stop.rs` finding 屬 `feature/s1-exit-ab-revert`；未檢視或修改該分支實作，交由其 owner 處理，不把它併入本輪修復。

若裁決採前兩項做法乙／甲，建議整合時更新 `contracts/behavior_changes.yaml` BC-27 的 compatibility_impact（BC-22 同步引用），保留既有欄位與案例，不由本輪寫入：

```yaml
id: BC-27
compatibility_impact: >-
  同批 prompt 與未完成文字視同足夠後重新分類，human 行保持在途、不走 200 ms 判定；
  Enter 以本筆 TX 開新行，回顯不算新行候選，等新命令之後的 prompt 靜置 Q。
  候選由不足恢復足夠時重設 C 起點，BC-22 pending 採相同觀察；
  Ctrl-C 依既有半行規則於其 TX 邊界之後出現 prompt 時結束半行，閘門仍等 Q。
  其餘非 Enter／Ctrl-U 按鍵維持半行直到 Enter、Ctrl-U、Ctrl-C 後 prompt 或 W。
```

此為待裁決建議，尚未實作。文件第 2／6 點與前輪 fragment 已交付於 `6744bd98b`；本輪沒有產品修正，沿用前輪 fragment，待裁決語意保留於本報告。

## 既有碼待辦

- 重新顯示半行後來完整非同步 log，原半行仍在 shell 編輯列卻被中間候選結案：審查已確認 `ebc8c1ca` 與 `6744bd98b` 相同，不在本輪修。
- 尚無任何 prompt 前綴時的分次 type-ahead 不加計行數，沿用既有限制。
- `i364_human_cat_prompt_like_line_opens_gate_early` 名稱與斷言相反，Low 不改名。
- graceful_stop 及其他分支項目不處理。
- `event_lifecycle::shutdown_aborts_long_handler_within_budget` 的 handler 回收缺陷本輪已在起點等同程式碼下重現，根因不確定；不改範圍外的回收實作或時間斷言，FAIL 保留給該流程 owner。

## 驗證

起點基準採同一工作樹、同一 target 與環境：只暫時把 `i264_half_line.rs` 換成 `6744bd98b` 的原始 bytes，產品碼完全未改，命令結束後以 `finally` 還原並核對原始 bytes。沒有 reset、stash 或建立其他 checkout。依本輪最後一段明確要求執行 `cargo test --workspace`，取代 brief 前段的禁止項；未跑 pytest 全套、slice gate、Docker、出口 driver。

| 檢查 | 結果與日誌（`/tmp/sw.CqcWiF/`） |
|---|---|
| 新回歸紅燈 `light-slot cargo test -p sw-core --features test-fakes --test i264_half_line i415_review -- --nocapture` | 0 passed／4 failed／54 filtered；七格全紅，`red.log` |
| 起點 `heavy-slot serialwrap-v053 nice -n 10 cargo test --workspace --features test-fakes --no-fail-fast` | exit 101；5921 passed／2 failed／57 ignored，`baseline-workspace.log` |

起點逐 crate（passed／failed／ignored，含 doctest）：sw-cli 924／0／4、sw-core 3410／0／1、sw-daemon 801／2／8、sw-pal 560／0／44、sw-proto 226／0／0、sw-com0com-helper 0／0／0。原有 B1～B6、52 格切分、兩格附帶 Enter 測試均包含於起點半行檔 54 passed。

起點兩支 FAIL 與失敗 id：

- `sw-daemon::handoff_stop::default_cli_update_scope_cannot_bypass_foreign_daemon`：`support/handoff_cli.rs:51` 缺 `SW_TEST_SERIALWRAP_NO_FAKES`，需要獨立 target 的正式 CLI。
- `sw-daemon::handoff_stop::handoff_then_successor_never_double_held`：`support/handoff_cli.rs:101` 找不到 feature CLI 對應的 `release-manifest.json`。

兩者屬 brief 明列例外，原樣保留 FAIL，沒有建置範圍外的特製 CLI／manifest 或改測試。

`event_lifecycle::shutdown_aborts_long_handler_within_budget` 這次起點整包通過；前輪 5160／5210 ms 的額外 FAIL 仍保留。單憑這次 PASS 不足以歸因，後續定向重跑補得的起點證據見下。

候選完整 workspace 同一命令 exit 101：5920 passed／7 failed／57 ignored，`workspace.log`。逐 crate：sw-cli 924／0／4、sw-core 3410／4／1、sw-daemon 800／3／8、sw-pal 560／0／44、sw-proto 226／0／0、sw-com0com-helper 0／0／0。四支新增紅燈完整失敗 id 已列於「紅燈證據與斷言」，其餘三支為上述兩個 handoff_stop，以及 `sw-daemon::event_lifecycle::shutdown_aborts_long_handler_within_budget`。

候選 event_lifecycle 此次 FAIL：handler `o.long` 未回收、exit 1，intake→exit 14028 ms、stop→exit 14079 ms。為核對起點歸屬，接著用 `light-slot cargo test -p sw-daemon --features test-fakes --test event_lifecycle -- --nocapture` 定向連跑；第一次 4 passed（5027／5077 ms），第二次 3 passed／1 failed，同樣 handler 未回收、exit 1（6437／6487 ms），`baseline-event-1.log`、`baseline-event-2.log`。第二次已重現便停止，沒有為湊綠燈繼續重跑。

這項定向基準未回退整個版本庫：執行前以 `git diff 6744bd98b -- Cargo.toml Cargo.lock crates ':!crates/sw-core/tests/i264_half_line.rs'` 為空確認 daemon 測試與全部依賴程式碼都等同起點；唯一不同的獨立 integration test `i264_half_line.rs` 不參與此命令，且其 fake actor process 已在先前測試結束時退出。起點整包、候選整包與這次定向重跑都使用 `event_lifecycle-dd14299a081f7fed`，候選編譯僅涉及新增 integration test，沒有更動 daemon 產品或該測試。故本輪已取得起點等同程式碼上的同項 FAIL 證據，補上前輪「尚未證明起點已存在」的缺項；沒有修改斷言、把 FAIL 算成 PASS，或把負載與根因畫上等號。事件回收根因仍不確定，留給該流程 owner。

| 最後 gate | 結果與日誌（`/tmp/sw.CqcWiF/`） |
|---|---|
| `heavy-slot serialwrap-v053 nice -n 10 cargo check --workspace --tests --target x86_64-pc-windows-gnu` | exit 0，`windows.log`；只交叉編譯，沒有執行 Windows 程式 |
| `python3 scripts/rust/check_cfg_boundary.py` | exit 0，0 違規，`cfg.log` |
| `python3 -m tools.contracts check` | exit 0，`ok=true`／findings 0，`contracts.log` |
| `python3 tests/acceptance/regen_lock.py --check` | exit 0，案例鎖／屬性／統計與 L1 結構均 OK，`lock.log`；沒有寫入鎖 |
| `python3 -m policy_check --repo .` | exit 0，25 pass／0 fail／2 warn（R-19 CI gate 解析、R-22 既有文件引用），`policy.log` |
| Python 測試 | 未觸及 Python 檔，未執行 pytest |
| diff 檢查 | `git diff --check` 通過；原有斷言移除／改寫數為 0 |

整包門檻未全綠：四支新增紅燈待裁決及修復，三支既有 FAIL 有上述起點證據並保留 FAIL。兩次 workspace 都經 heavy-slot、`CARGO_TARGET_DIR` 使用 brief 指定的 `v053-rx` 專用目錄；light-slot 定向重跑同樣使用此 target。所有前景命令均等到結束。沒有將 ignored 計入 passed，也沒有把交叉編譯算成原生 Windows／實體 UART 驗收。

文件納入 Git 追蹤後，policy 複查曾因本報告的主機絕對路徑觸發 R-21（24 pass／1 fail／2 warn，`policy-committed.log`）。已把該路徑改成上述 brief 設定的描述；不修改政策或豁免，重跑已恢復 25 pass／0 fail／2 warn（`policy-report-fix.log`）。

## REMAINING:

- BLOCKED-OWNER：兩個 Medium 的規則裁決與產品修復；四支新增紅燈回歸尚未轉綠。
- BLOCKED-OWNER：B5 跨 Q 定義。
- 契約建議及 coverage／L1 新節點待整合。
