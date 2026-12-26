> 審查者：gpt-6.2-astra（pi API，擁有者 2026-12-25 指定）

（pi API 額度用完，本次實際由 codex 訂閱的 gpt-6.2-astra 執行）

## A 前輪 finding 核對

| 編號 | 原嚴重度 | 狀態 | 累計未修輪數 | 說明 |
|---|---|---|---:|---|
| V053-732dca7-1 | Medium | 已修 `f74272dbe` | 0 | N18 的同一個 `THEN` 要求在一次 `_lock` 原子區段內依序完成暫存 human lease、清除 ID、suspend、登記 agent lease。三版 OpenSpec 的 `show session-interactive --json` 都保留了這四步。[N18 條文](openspec/specs/session-interactive/spec.md:121) |
| V053-732dca7-2 | Medium | 已修 `f74272dbe` | 0 | N19 只在開啟 recovery 時沒有既有 lease 的情境下，要求 close 後 ID 為 `None`。有效 human stash 仍有獨立情境要求恢復原 ID，對應的 Python 測試實跑通過。[無既有 lease](openspec/specs/session-interactive/spec.md:143) · [還原 human lease](openspec/specs/session-interactive/spec.md:169) |
| V053-732dca7-3 | Medium | 已修 `fee2e1abc`、`d191caf8a` | 0 | Requirement 與 N22 的 `WHEN` 都把兩鎖外共用掃描限定於週期 readiness tick 的 ownership 判斷。最後一筆提交將前提與 `SHALL` 接成同段。明確 close 時，Python 仍可在鎖內檢查 stashed human 的 peer。[N22 條文](openspec/changes/minicom-console-lifecycle-robustness/specs/session-interactive/spec.md:89) · [Python close 分支](sw_core/session_manager.py:6047) |
| V053-732dca7-4 | Medium | 已修 `f74272dbe` | 0 | N16 的 `WHEN` 現在只取 `allow_attached == True` 且 `session is None`，預期 `SESSION_NOT_READY` 與 Python 相符。BC-38 R3／R4 的 `RECOVERING` 情境已從此案例移除。[N16 條文](openspec/specs/session-interactive/spec.md:26) · [Python gate](sw_core/session_manager.py:7232) |

## B 新發現

0. **審查範圍。** 已依本項清單核對 `112dacb54..d191caf8a` 全部 16 筆提交，無 merge commit。增量 `732dca776..d191caf8a` 的三筆提交已逐一 `git show`；變更限於兩份規格、一份 changelog fragment 與一份新增的 Python 測試。審查後工作樹乾淨。
1. **原文保留與人工抽查。** `spec-keep.py` 比對 8 檔，缺 0。八項抽查的前提與結果如下。
2. **新增 scenario（S2）。** 以檔案、標題及忽略排版空白的內文逐項比對，基準共有 **141 個 scenario，全部保留**。實作者所報的 140 是逐檔按標題去重後的數量，`session-selftest` 有兩個同名 `no lease`，前提與斷言不同。相對基準新增 36 個，本輪新增 0 個。核對新增案例後，未發現擴大要求的 High／Medium；N16 有一項標題問題。
3. **三版 strict。** 已用 `--version` 核對執行版本。1.4.1、1.15.0、2.4.2 各自驗證 27 項，均為 0 失敗。

| 人工抽查 | 基準與 HEAD 的前提、結果 |
|---|---|
| P1 editable 載入 realhw | 保留 editable 環境、由 `__file__` 上溯 repo root 載入，以及無須打包 realhw。 |
| P7 外部占用使 attach 失敗 | release 時已保留 console，之後因外部仍占用而 attach 失敗，才要求維持 `RELEASED` 並保留 console。 |
| P8 收回時重建 primary | 同時保留 Rust 0.5.3、release 有保留 console、primary 在 release 前已移除三項前提。 |
| N15 live guard 的 warn 模式 | 只有明確 opt-in 且變更落在可降級範圍時才降為警告。 |
| N18 暫存 human 並建立 agent lease | opt-in、ATTACHED、bootloader 命中及既有 human owner 都在同一案例；四步共用一次鎖。 |
| N19 recovery close | 開啟時無既有 lease 才在此案例斷言 close 後 ID 為 `None`；有效 stash 另驗恢復原 ID。 |
| N22 peer-liveness 掃描 | 週期 self-heal／reaper 在 readiness tick 判斷 ownership 時，才要求兩鎖外共用掃描。 |
| N27 transport 被動觀測 | 保留非 passthrough、有效 ATTACHED／READY bridge、目前 epoch、已確認 TX 與診斷本身零 TX。 |

**V053-d191caf-1 [Low]**　N16 的標題仍寫「opt-in 拒絕缺失 bridge 與其他 state」，但 `WHEN` 只涵蓋缺失 session。依標題查找 bridge 或 `RECOVERING` 驗收案例時，會找到一個沒有測到該條件的案例。將標題改為「opt-in 拒絕缺失 session」，並同步修改以標題定位情境的測試字串即可；保留現有 `WHEN`、`THEN` 與歷史條文。[情境標題](openspec/specs/session-interactive/spec.md:24) · [測試定位字串](tests/test_openspec_split_semantics.py:57)

**實跑紀錄。** 下表的 `light-slot` 為 `~/b-log/rust-refactor/exec/v053/bin/light-slot`。pytest 載入專案 `conftest.py`；npx 使用指定快取 `~/.cache/serialwrap-npm`。

| 實際命令 | 最後一行或結構化結果 |
|---|---|
| `python3 ~/b-log/rust-refactor/exec/v053/chain-docs/spec-keep.py 112dacb54` | `比對 8 檔，缺 0` |
| `npx --yes @fission-ai/openspec@1.4.1 validate --all --strict` | `Totals: 27 passed, 0 failed (27 items)` |
| `npx --yes @fission-ai/openspec@1.15.0 validate --all --strict` | `Totals: 27 passed, 0 failed (27 items)` |
| `npx --yes @fission-ai/openspec@2.4.2 validate --all --strict` | `Totals: 27 passed, 0 failed (27 items)` |
| `light-slot python3 -m pytest -q -p no:cacheprovider tests/test_openspec_split_semantics.py tests/test_s1x_r4_bind_placeholder_contract.py` | `11 passed in 0.50s` |
| `light-slot python3 -m pytest -q -p no:cacheprovider tests/test_bootloader_recovery.py -k recovery_close_restores_stash` | `1 passed, 60 deselected in 0.19s` |
| `python3 -m tools.contracts check` | 單行 JSON 含 `"findings":[]`、`"ok":true` |
| `python3 -m policy_check --repo .` | `133 code(s) across 2 namespace(s) documented.`；25 pass、0 fail、2 warn（R-19、R-22） |

另將 `732dca776` 的兩份規格以 `git show` 讀入記憶體，供 HEAD 的四個新測試函式讀取。四個函式各自在對應斷言轉紅，確認能抓到修正前的四項缺陷。

**驗證與簽核界線。** Cargo workspace 沿用實作者日誌中的紅燈。已核對 `handoff_stop` 的兩個失敗分別缺少 `SW_TEST_SERIALWRAP_NO_FAKES` 與 feature CLI 的 `release-manifest.json`；本輪沒有 Rust 差異，也未重跑完整 workspace。[Cargo 日誌](/tmp/sw.v9rhlulu/cargo-workspace.log:6469)

本輪 pi 紀錄顯示 `gpt-6.2-astra` 額度用盡，另行呼叫 `claude-fable-5-2` 也收到餘額不足的 HTTP 400。本報告為 Codex 唯讀審查與本機實跑結果；指定 pi API 的獨立簽核仍缺。末行依使用者指定的 A／B 嚴重度判準給出。

## 既有碼待辦（不計入結論）

無。

## 對裁決的異議（不計入結論）

無。

結論：可放行