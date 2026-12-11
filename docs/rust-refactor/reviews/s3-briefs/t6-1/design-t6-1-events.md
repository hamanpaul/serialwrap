# Stage 3 T6-1 事件、輪次與判定模型重新設計

> **定案狀態（2026-12-02）**：編排者已依 OD-112 定案第 11 節 Q1～Q6，全部採選項 A，附帶條件。條件與條文見 `docs/rust-refactor/reviews/rulings/s3.md`「編排者裁決（2026-12-02）：T6-1 事件模型重新設計（sol 設計稿 Q1～Q6）」。擁有者可推翻。
>
> - **更正**：§8.4 第 2 項「collect K→G→cleanup V 最終 RELEASE_UNCONFIRMED」改為 `INFRA_ERROR/HARNESS_COMPARATOR_ERROR`，重拋的仍是 K。依據是 §4.2 的 reducer：重試時 G 的序號早於 cleanup V。抽驗見同目錄的 `design-t6-1-events-check.md`。
> - 本稿由 codex gpt-6.1-sol（xhigh）唯讀產出。文中提到的 `invariants-events.md`、`review-r5.md`～`review-r8.md`、`fix5-report.md`～`fix7-report.md` 是協調者本機的工作檔，不在 repo 內；其中的審查結論已摘要寫入 s3.md 的各項裁決。

設計基線：`feature/stage3-t6-ab-runner`／`8f9997b53d08f798799a7d1ee1282b885b29768f`。裁決以本次 `git fetch origin docs/parity-amendments` 取得的 `s3.md` 為準（ref=`d8acbc9c3a472af8486bdeb580d92ab802ac080a`）。本稿是供編排者依 OD-112 定案的提案，尚未變更 plan 或程式。

## 1. 摘要

以單一、只追加的事件紀錄取代「側別 abort、輪摘要、初始 reason、候選清單」交錯合併。依賴回傳或拋出時立即編全域序號；重試、合成未確認結果與後續收尾各自保留事件。`SideResult`、`RoundResult`、run 結果都是這份紀錄的投影，不能反過來變成較早的候選。最終 verdict 由全部候選選最嚴重者；非 FAIL 同級依事件序號，FAIL 依最早 FAIL 輪的事件推導原因。停止控制與嚴重度分開，因此一般收集錯誤或比較器錯誤不會被誤當成所有後續都停止。此結構同時消除 R8-01 的摘要插隊、R8-02 的接點名稱推定證據與多事件路徑缺漏；R8-03 則以「目錄已配置／安全位置已確認」兩個邊界處理。

本文規範範圍僅 l1.5；不展開 l2／l3 或長跑。既有斷言除第 9 節明列項外全部保留。設計本身只寫本檔，未執行產品、Docker、UART 或全套 pytest。

### 出處索引（後文方括號均指本表的類別與位置）

| 縮寫 | 類別與確切位置 |
|---|---|
| O113 | **擁有者裁決**：`s3.md`「2026-11-23，OD-113」A1、A3、A5、A7；按 Task 移植、無長跑、保留所有 FAIL／擾動輪、保留完整分母。 |
| C6:n | **編排者定案**：`s3.md`「2026-12-02：T6（ab_runner）設計對照」第 n 項（1～15）。 |
| CE:n | **編排者定案**：`s3.md`「2026-12-02：T6-1 例外處理的判定語意與驗收不變式」第 n 項。CE:1～4 對應 plan commit `19279c46`；CE:5～7 對應 `8f9997b5`。 |
| CB:n | **編排者定案**：`s3.md`「2026-12-01：T5B（suite adapter）設計對照」第 n 項；特別是 1（身分）、3（endpoints）、11（逐案呼叫）。 |
| CBstart:3/4 | **編排者定案**：`s3.md`「2026-12-01：5B-1 開工時的兩項」leaked-daemon 條件 3／4；`not_before` 契約另見同段條件 1、2。 |
| C28 | **編排者定案**：`s3.md`「2026-11-28：T6 的 registered_case_changes 範圍」；所有 scope 交給 `case_changes`／T7。 |
| P1、P2、P4 | **plan 原文**：`docs/rust-refactor/plans/10-stage3-canary.md` Task 6 執行序第 1、2、4 步中在 `19279c46` 之前已有的文字。新增／明標裁決部分改引 C6／CE，不混稱原文。 |
| P51～P59 | **plan 原文**：同檔 Task 6 第 5.1～5.9 步；P57 僅指側別保留原碼，新增獨立候選引 CE:5；P59 的原 KI 規則與 CE:3 延伸分別標示。 |
| P6、P7、P8、P9 | **plan 原文**：同檔 Task 6 第 6～9 步；P8 的原 L-09 跨輪規則與 CE:6 輪內延伸分別標示。 |
| P7F | **plan 原文**：同檔 Task 7「FAIL 優先規則」與 `combine` 判定表（約 2437 行起，`19279c46` 之前已有）。 |
| I:n | **編排者定案**：`8f9997b5` 寫入 Task 6「例外處理不變式」第 n 條。I5b 不在該 commit 中，不能引用為已定案。 |
| D | **本設計新增**；來源為本稿相應章節。沿用現況但沒有已定條文的工程選擇，也標 D。 |

`invariants-events.md` v2、`review-r5.md`～`review-r8.md`、`fix5-report.md`～`fix7-report.md` 已逐份對讀；它們是問題／證據來源，不自行升格為裁決。第 7 節寫明規範衝突與修改，第 11 節列待定案事項。尤其 v2 的 198 格只是 `3b58ff87` 探針與推導的一致性，不能作為新語意的權威。

## 2. 資料模型

以下是型別草稿；識別字是建議，不要求增加公共 API。保留 `run_ab` 公共簽章及既有結果欄位。[D；C6:5/6]

```python
Verdict = Literal['FAIL', 'BASELINE_INVALID', 'INFRA_ERROR', 'ABORTED', 'PASS']
EventKind = Literal['exception', 'value', 'derived', 'observation', 'decision', 'finding',
                    'exception_backfill', 'finding_backfill']  # 後四者見 §3.9
Stop = Literal['none', 'block_sides', 'stop_run']
ReasonUse = Literal['run_only', 'round_abort', 'round_comparator', 'round_combine', 'finding']

@dataclass(frozen=True)
class Candidate:
    verdict: Verdict
    reason_code: str | None
    # FAIL 的 None 是 T7 原始候選原因；最終 FAIL 原因由 §4 的 I5b 投影。

@dataclass(frozen=True)
class Event:
    seq: int                         # 全 run 單調遞增；每次發生都配新值
    kind: EventKind
    point: str                       # 例如 side.release.snapshot
    round: int | None                # 事件發生的 A/B 順序輪；非 candidate_context
    side: Literal['A', 'B'] | None
    attempt: int | None              # 此接點第 1／2 次嘗試
    candidate: Candidate | None
    stop: Stop
    reason_use: ReasonUse
    side_abort_code: str | None      # 此事件是否設定側別 abort；非候選的替代品
    cause_seq: int | None            # 合成事件指向觸發事件
    payload: Mapping[str, Any]       # 已凍結的結果／finding／診斷；不放 env
    exception_ref: BaseException | None  # 僅記憶體持原物件，不直接 JSON 化

@dataclass
class SideProgress:
    label: str
    round: int
    instance: Instance | None = None
    suite_entered: bool = False
    suite_returned: bool = False
    identity_verified: bool = False
    collection_attempts: int = 0
    # suite／snapshot／release／cleanup／時間戳等原始觀測及已知報告位置

@dataclass(frozen=True)
class Decision:
    verdict: Verdict
    reason_code: str | None
    winner_seq: int | None            # verdict 的勝出事件
    reason_seq: int | None            # FAIL 時可與 winner_seq 不同

@dataclass
class RunState:
    events: list[Event]
    sides: dict[tuple[int, str], SideProgress]
    planned_orders: tuple[tuple[str, str], ...]
    # 安全 out_dir、固定 manifest/env/tool_revision/not_before/trees 等 run context
```

### 2.1 事件與序號

1. `emit` 是唯一配號入口；依賴呼叫的回傳值驗明後立即記值事件，捕捉例外後先記事件再做任何重試／清理。序號表示 **harness 可觀測的發生順序**，不以 UTC、clock 值、側別 A/B 字母或回呼返回順序排序。[D；I:4/5/14，CE:3/6]
2. 相同例外物件在兩次嘗試被拋出，是兩次事件；同一例外沿同一次呼叫傳播，只有擁有該接點的捕捉層記一次。避免內外層各記一遍；不得用 `id(exc)` 全域去重，否則同一物件重拋的兩次報告故障會消失。[D；I:12/14]
3. 合成 `released=False`、cleanup 未完成、釋放後 tree 未核對、必要附件缺漏是獨立的**結果事實**，使用新序號並以 `cause_seq` 連結觸發例外。觸發事件一定在前；發現缺附件時才記缺漏，不回填到 suite 入口。[D；CE:5/7，C6:7，CB:3]
4. 不是每個正常呼叫都必須產生候選；正常 suite 回傳、身分已驗證、instance 已建立、來源已收集可記 `observation`。一般 A 產品 FAIL 只是 baseline finding，不在單側收集階段製造 `BASELINE_INVALID`，須等 T7 具備另一側資料判定。[D；P7F，I:7]
5. 事件的 `round/side` 是發生位置；`reason_use` 才決定它是否參與 FAIL 輪原因。例：r1-A 收集的一般錯誤有 `round=1`，但 `reason_use=run_only`；其中的 KI 則是 `round_abort`。收尾列冊、結果投影、報告重試皆 `round=None`。[D；§4 的 I5b 提案]

### 2.2 三層結果的關係

- `SideResult` 保留現行所有欄位（含 `identity_verified`、`release_error`、notes）。`abort_code` 是本側最小 seq、`side_abort_code != None` 的投影；第一個碼保留，後來的釋放、清理、漂移仍各自存在於 events。suite 是實際回傳的 `SuiteRun`，未回傳維持 None；release 的合成結果須可辨識，不能偽稱 verifier 實跑成功。[P57、CE:5；D]
- `SideProgress` 在取得 instance 當下便存到 run 擁有的表；收集與清理直接更新觀測。移除「靠 `record_side(..., collect=True)` 回呼同時發布快照與執行收集」的機制。發布快照失敗不會遺失 instance 所有權或已保全來源。[D；I:8/9，R5-01、R6-01]
- `RoundResult` 保留 `round/order/diff/verdict/reason_code/notes`。它由該輪候選及事實投影，不以 `SideResult.abort_code` 起算，也不送回全域 reducer。正常輪的比較結果以 `combine` 的回傳事件保存；中斷／abort 輪可以 `diff=None`。沒有開始的輪不製造假 RoundResult。[D；P4、P6～P8，I:10/11]
- 輪投影的候選集合是 `event.round == r` 的全部候選（包括有輪位置但 `reason_use=run_only` 的 collect G）；`reason_use` 只限制 FAIL 原因，不刪減 verdict 候選。套用與全域相同的選擇規則，完成性只檢查該輪；`RoundCompleted` 是比較已完成的原始事實，不是 `RoundResult` 組裝成功的副作用。run 收尾的 `round=None` 事件不回寫已完成輪的結果。[D；I:4/5/6，P8]
- `AbRunResult` 的 decision 由**全部事件**計算，不把 `RoundResult` 當第二套候選。sides/rounds/files 是報告投影；FAIL／baseline／unverified／安全來源也是事件投影，沿用既有來源去重鍵。報告可新增 `events`、`decision.winner_seq/reason_seq` 供追查，既有鍵不刪不改型別；例外只序列化型別、訊息、SystemExit code 的安全表示。[D；C6:4/5，I:15]
- 投影不做外部命令、讀原始報告、分配新候選或修改停止旗標。只有觀測及例外捕捉層能 emit；不能出現 `FAIL, current_reason`、`INFRA, initial_reason` 之類由摘要反造候選的寫法。[D；I:4/5，R8-01]

## 3. 事件與候選規則表

本節完整取代 v2 §2.1～2.4。`G` 是真正穿越該接點的 `Exception`（另標 `H` 表示 `HarnessError`）；`K` 是 `KeyboardInterrupt`；`S` 是其他非一般 `BaseException`（含 `SystemExit(42)`、自訂型別）；`V` 是正常回傳值違規。代碼表中省略 `HARNESS_` 前綴，正式值須補回。

### 3.1 所有接點共同規則

| 規則 | 型別與前置狀態 | 事件及候選 | 停止／重試 | 出處 |
|---|---|---|---|---|
| E1 | 安全報告位置已確認後，任一接點 K | exception：`ABORTED/ABORTED` | 立即 stop_run；只允許當側必要釋放清理、純磁碟證據保全與收尾。輪內事件同時為 round_abort；收尾事件為 run_only。 | CE:3、I:11/12；reason_use 為 D |
| E2 | 同上 S | exception：`INFRA_ERROR/SUITE_INFRA_ERROR` | 同 E1；最後重拋全域最早非一般例外原物件。 | CE:3、I:12；reason_use 為 D |
| E3 | G/H | 依 3.2～3.5 接點對應，不依例外訊息猜碼 | 依該列；沒有 abort 的錯誤不可一律 stop_run。 | CE:7、I:4/10/14/16；細分為 D |
| E4 | 一個呼叫拋出且其安全結果未取得 | 先 E1/E2/E3，再依實際未取得的 release／cleanup／tree／附件事實產生 derived 事件 | 不按函式名稱無條件補 INFRA；3.6 列出判準。 | C6:7、CE:5/7、CB:3；D 替代 v2 §2.4 |
| E5 | 任一側真正 abort（含不合格 suite status） | 該事件帶 side_abort_code；所有事件仍有獨立候選 | block_sides：停止下一側、該輪比較與複驗；當側收尾繼續。非一般例外另有更強 E1/E2。 | P58、C6:9、I:10/16 |
| E6 | collect／報告第一次拋出任何型別 | 第一次當下記 exception；第二次當下記自己的成功事實或 exception，不能以 retry succeeded 刪第一筆 | collect 至多 2 次純讀取；報告整個組裝→序列化→原子寫入合計 2 次，不是每子步驟各 2 次。 | CE:4、I:14；attempt 配號為 D |
| E7 | 相同觀測返回多個 violations／findings | 違規清單作一個值事件（按原有第一筆分類）；不同可追溯 FAIL finding 分別保留來源，固定回傳順序配號 | notes 可去重；events 不以文字去重。已成立 FAIL 必須保留。 | C6:8、P7F、I:4/8/15；配號細節為 D |

### 3.2 載入、目錄與全域前置接點

| 接點 | 型別 × 必要前置狀態 | 記錄／候選 | 後續控制 | 出處 |
|---|---|---|---|---|
| `load_manifest` | G/H/K/S，尚無可信 manifest | 原例外直接拋同物件；不在 run 內轉候選 | 不重讀、不建 out_dir、不執行命令 | CE:1、I:1 |
| out_dir resolve／存在／repo 範圍 | V（既存、lexists、解析後在 repo 內） | 直接 `HarnessError(MANIFEST_INVALID)` | 不建目錄、不寫報告、無命令；含 symlink／`..` 解析 | P1、C6:15、I:2 |
| out_dir mkdir／安全確認 | G/H/K/S；尚未安全確認 | 見 3.7 的唯一前置拒絕邊界 | 無安全位置就不得寫檔；有安全位置一律收尾 | C6:15 與 I:3 衝突；D，待 §11 Q2 |
| run 開始時間 `_timestamp`、env 快照 | 穿越 helper 的 G | `INFRA_ERROR/SUITE_INFRA_ERROR` | 不啟動側別，轉收尾 | D（現況保守出口）；I:3/13/17 |
| 同上 | K/S | E1/E2；不額外假設附件已存在 | 轉收尾；必要 context 未建立將在 inventory 產生另一事件 | CE:3/4；D |
| `now()` 一般錯誤／無效字串 | helper 成功使用既有 UTC fallback | 無失敗候選（呼叫 `_timestamp` 本身失敗是上一列） | 繼續；seq 絕不使用 timestamp | D（保留現行 `_timestamp` 契約） |
| `_copy_candidate_context` | G 穿越 helper | `INFRA_ERROR/SUITE_INFRA_ERROR` | block_sides；一般錯誤後可做安全的前置診斷 | D（保留現有出口），I:3/17 |
| 同上 | V：回傳後複本缺失／hash 不符 | `INFRA_ERROR/MANIFEST_DRIFT`；列冊時缺漏另記事件 | block_sides；不得只放 notes | P2、CE:4/7；D（明確化回傳狀態） |
| 同上 | K/S | E1/E2；缺複本另由 inventory 產生 `INFRA_ERROR/SUITE_INFRA_ERROR` | 直接收尾；複本若已完整存在且可列冊，不補缺漏 | CE:3/4，I:4/14；D |
| 層別 | V：l2／l3 | `INFRA_ERROR/SUITE_INFRA_ERROR`、runner not delivered note | 直接收尾；身分、not_before、git、instance、suite 均不呼叫 | C6:1、I:17 |
| `_harness_identity`／身分閘門 | G，或 V：root／CAP_SYS_ADMIN／資料無效 | `INFRA_ERROR/RELEASE_UNCONFIRMED` | 直接收尾；不取 not_before／不執行 git | CB:1、C6:10、P1 身分條款；G 對應為 D |
| 同上 | V：nt／一般非 root POSIX | 無候選；保存 checked 與原身分 | 繼續；Windows checked=false，不自行擴 capability 清單 | C6:10、P1 L-10 |
| `boot_ticks_now` | V：整數或 None | 無候選；原值全 run 固定、所有輪／側照傳 | 繼續；None 不等於例外 | CBstart 同段條件 1～4、P1 not_before |
| 同上 | G（依賴違約） | `INFRA_ERROR/RELEASE_UNCONFIRMED`，立即記，不延後至 frozen 摘要 | block_sides；**可繼續**固定 revision／全域 frozen 等診斷，不能開側別 | CE:2、I:17；診斷續行為 D，保留 R8-01 可達路徑 |
| `_tool_revision`／git HEAD | run_cmd 一般錯誤由 helper 轉 None，或正常非 0／無效 SHA | revision=None；由 `verify_frozen` 回違規事件，不造產品 FAIL | 繼續 frozen；整個 run 只取一次 HEAD | C6:6、P2 tool_revision；轉 None 為 D（現況） |
| `_tool_revision` helper 本身 | G 穿出 | `INFRA_ERROR/SUITE_INFRA_ERROR` | block_sides、轉收尾；不能把內部 run_cmd 已吞錯誤再記第二次 | D（既有注入接點）；I:13/17 |
| 全域 `verify_frozen` | V：非空 violations | `INFRA_ERROR/CASE_SET_INCOMPLETE`、`AUTHORIZATION_MISSING` 或 `MANIFEST_DRIFT`，依第一筆前綴 | block_sides；不執行產品命令 | P2、C6:8；CE:6 |
| 同上 | G/H | `INFRA_ERROR/MANIFEST_DRIFT`（不透傳 H 原碼） | 同上 | P2；D（保留現行前置例外對應） |
| 全域 bundle/runtime hash（A、B 各自） | G/H 或 V：非一般檔／指紋取得失敗 | `INFRA_ERROR/MANIFEST_DRIFT` | block_sides；無法取得的 baseline tree 不補假 SHA | P2，I:17；D 延伸 runtime 同形接點 |
| `default_probe` | G（只有 probe=None 可達） | `INFRA_ERROR/SUITE_INFRA_ERROR` | 不開側別，轉收尾 | D（現況）；P1／I:17 fail closed |

此表所有 K/S 另套 E1/E2，**不**因前置檢查尚未通過而補一個函式名稱對應 INFRA。例如 frozen 中 K 只有 ABORTED；context 複本真的缺失才另有附件 INFRA。一般 boot 錯誤後可續行前置診斷；K/S 發生後一律不得再執行 git。[CE:3、I:11/17；D]

### 3.3 每側接點（r1-A、r1-B、r2-B、r2-A 使用同一狀態機）

| 接點 | 型別 × 必要狀態 | 事件／候選與側別碼 | 停止／仍須執行 | 出處 |
|---|---|---|---|---|
| 側別開始時間／發布 `record_side` 觀測 | G 穿越 helper | `INFRA_ERROR/SUITE_INFRA_ERROR`；round_abort | block_sides；已拿到的 instance／findings 不遺失 | D（保留舊出口）；I:8/9/10 |
| 側別 `verify_frozen` | V 非空，或 G/H | `INFRA_ERROR/MANIFEST_DRIFT`；不套全域前綴分類 | block_sides；尚未建 instance 無需 release | P51、C6:8、I:10 |
| 側前 bundle/runtime tree | V 漂移，或 G/H | `INFRA_ERROR/MANIFEST_DRIFT` | 同上 | P51、I:10 |
| `fresh_instance` | H | `INFRA_ERROR/<H.code>`，保留 H.detail（2026-12-03 第 10 輪裁決修訂：報告只記 `HarnessError(<code>)`，不寫 detail） | block_sides；未回傳 instance 不引用不存在 handle | P52、T5 交接（plan 第 5.2 步） |
| 同上 | G | `INFRA_ERROR/DUT_NOT_CLEAN` | 同上；部分建立失敗的回收由 T5 既有契約負責 | D（現況）；P52 |
| 同上 | 正常 Instance | observation：立即取得 ownership、保存 report_dir | 本側後續均在 try/finally；即使發布 SideResult 失敗也須 cleanup | P56、I:9；D |
| `verify_clean` | V 非空；G；H | V/G：`INFRA_ERROR/DUT_NOT_CLEAN`；H：`INFRA_ERROR/<H.code>` | block_sides；仍 snapshot→release（有 snapshot 才呼叫）→cleanup→post-tree | P54、I:9/10；G/H 細分為 D（現況） |
| `suites.run_side` | V：回傳 `INFRA_ERROR` 或非法 status | **當下** `INFRA_ERROR/<suite code 或 SUITE_INFRA_ERROR>`；立即登記首次側別 abort | 可完成本側身分驗證與證據保全、釋放清理；禁止下一側／本輪比較／複驗 | CE:7 值事件表、P58、C6:9；記錄時刻為 D（修 R8-01） |
| 同上 | V：PASS／FAIL | 保存 SuiteRun；單憑 status/rc 不產生產品 FAIL | 驗身分、收集；無 abort 時照常下一側、比較及複驗 | P55、P7F、I:16 |
| 同上 | G/H 穿越 suite 邊界 | G：`INFRA_ERROR/SUITE_INFRA_ERROR`；H：`INFRA_ERROR/<H.code>` | round_abort；依磁碟現況做釋放；沒有回傳 SuiteRun 不偽造 identity_verified | P55/56、I:7/9；G/H 對應為 D |
| 同上 | K/S，無回傳 SuiteRun | E1/E2；本身**不**推定 endpoints 缺失 | 依 3.6 的實際檔案與 release 結果；suite=None、identity 未驗證；已有磁碟來源僅可診斷 | P56、CB:3、CE:3；D 修正 v2 §2.4 |
| `verify_run_identity` | V 非空或 G/H | `INFRA_ERROR/ARTIFACT_MISMATCH`；identity_verified=False | round_abort；收集只作 unverified；仍 release/cleanup | P55/58、I:7 |
| 同上 | 正常空清單 | observation：identity_verified=True（不能用「空 violations 預設值」代替已完成） | 立即在 release 前收集可追溯來源 | CE:3、I:7/8；D |
| 同上 | K/S | E1/E2；未完成驗證不升格 FAIL | 若釋放成功且附件齊全，不憑接點補 ARTIFACT_MISMATCH INFRA | CE:3、I:7；D（依實際結果） |
| `collect_side_findings`，已驗證／未驗證 | G/H，第 1 或 2 次 | 每次 `INFRA_ERROR/COMPARATOR_ERROR`；run_only，不設定側別 abort | 第 1 次重試；第 2 次失敗結束收集。**一般錯誤即使兩次失敗也不停止 run**；仍可由比較收集可得來源 | I:14、P6；兩次 G 的續行政策為 D（保留現況，§11 Q4） |
| 同上 | K/S，第 1 或 2 次 | E1/E2 **立即**記入共用 events，不暫存到回呼返回時才配號 | 仍允許剩餘一次純讀取保全；停止 latch 不因成功清除；不啟動 B／新輪 | CE:3、I:11/12/14；D |
| 同上 | V：回傳 findings，身分已驗證 | B failures／任一側 safety：`FAIL/None` 與來源；A failures 僅 baseline；unverified 原樣保留 | 沒有 abort 則續行；一般 FAIL 不停止 | P7F、C6:3/4、I:7/8/15/16 |
| 同上 | V：未驗證（含 suite 被打斷僅存磁碟來源） | failures 全入 unverified，不製造 FAIL；安全 token 只作未驗證診斷 | 保留先前停止狀態；不以診斷收集成功放行 | P58、I:7、CE:3；suite=None 仍可診斷為 D |
| `_run_side` 回傳邊界／下一側入口 | G/H 穿出 | `INFRA_ERROR/SUITE_INFRA_ERROR`，該輪 abort；已完成側別快照不丟掉 | 不啟動下一側；已完成 cleanup 不重做 | D（既有出口）；I:8/9/10 |
| 側別結束 `_timestamp` | G | `INFRA_ERROR/SUITE_INFRA_ERROR`；側別 abort；時間 fallback 至已知 started_at | 清理已完成；停止後續側別 | D（既有出口）；I:10 |

### 3.4 當側釋放與清理（每個步驟各自保護，不以一個 try 包住全部）

| 接點 | 型別 × 必要狀態 | 事件／候選 | 後續 | 出處 |
|---|---|---|---|---|
| `release_match_paths`／realpath 正規化 | G/H；instance 已取得 | `INFRA_ERROR/RELEASE_UNCONFIRMED`（觸發錯誤），接著合成未確認 release（新 seq） | 無可信 match paths 不呼叫 snapshot；仍 cleanup／post-tree | P56、C6:7；一般型別延伸為 D |
| `snapshot_from_endpoints` | 正常 snapshot（含 evidence_gaps） | observation；缺檔不是「無 snapshot」：T4 可回帶 gap 的真 snapshot | 將該真 snapshot 傳 verifier | CB:3、P56、T4 契約；D（明確化） |
| 同上 | G/H | 例外 `INFRA_ERROR/RELEASE_UNCONFIRMED`；合成 release false | **不呼叫 verify_released**；仍 cleanup／post-tree；release.error 保存 detail | C6:7、P56；D（禁止空 snapshot） |
| `verify_released` | V：False（含 unknown、逾時） | 值事件 `INFRA_ERROR/RELEASE_UNCONFIRMED`；round_abort | 不下一側，cleanup／post-tree 照常 | P57/58、CE:5、CBstart:3/4 |
| 同上 | G/H | 同 snapshot 例外：先錯誤、再合成 release false | cleanup／post-tree | C6:7、P56/57；D（一般例外延伸） |
| 上述三接點 | K/S | 先 E1/E2，再 derived `INFRA_ERROR/RELEASE_UNCONFIRMED`；側別首碼仍為 K/S 的碼 | 其餘可行收尾照做，snapshot 不存在不呼叫 verifier | CE:3/5/7、C6:7；D（實際未確認事實） |
| `cleanup_instance` | V：非空 list | `INFRA_ERROR/RELEASE_UNCONFIRMED`；round_abort | post-tree，停止下一側；保留原 list | P57、CE:5 |
| 同上 | G/H | exception `INFRA_ERROR/RELEASE_UNCONFIRMED`，另記 cleanup 未完成事實 | 不重試 cleanup；post-tree | P56/57、I:9；D（保留現況） |
| 同上 | K/S | E1/E2，接著 derived `INFRA_ERROR/RELEASE_UNCONFIRMED` | 不重複呼叫，繼續 post-tree | CE:3/5、I:9；D |
| 釋放後 bundle/runtime tree（分開觀測） | V 漂移，或 G/H | `INFRA_ERROR/MANIFEST_DRIFT`，round_abort；不可只記 notes | 另一個獨立 tree 仍可做本地檢查；不得把本側作 PASS 依據 | P51、I:4/10；分開檢查為 D |
| 同上 | K/S | E1/E2，再 derived「本次 tree 未核對」`INFRA_ERROR/MANIFEST_DRIFT` | 不執行外部命令；其餘本地收尾可做 | P51、CE:3/7；D |
| 釋放／cleanup 已發現違規，且側別已有 abort | V／derived | 仍各記候選；側別 `abort_code` 保留最早事件碼 | 停止為 latch，不阻止後續收尾記事件 | CE:5、I:4/9/10 |

### 3.5 比較、輪結束與 run 收尾

| 接點 | 型別 × 必要狀態 | 事件／候選 | 後續 | 出處 |
|---|---|---|---|---|
| `required_cases`、`load_registered_changes`、`case_changes` | G/H；兩側完成且無 abort | 各失敗為 `INFRA_ERROR/COMPARATOR_ERROR`、round_comparator | 本輪比較鏈停止；**下一複驗輪照跑**；無 side_abort | P6、C28、I:16；D（明確化一般錯誤不停止） |
| `diff_l15`、`collect_product_failures`、`combine` | G/H | 同上；之前已取得的可信 diff／FAIL finding 立即保留，不能等 combine 成功 | 同上 | P6、P7F、I:8；D（每步即保全） |
| 上述比較接點 | K/S | E1/E2；該輪 round_abort | 不再比較、不啟動複驗，轉收尾 | CE:3、I:11 |
| `combine` 回傳 | V：任何正式 verdict | 獨立候選，原樣保存 `(verdict, reason)`；FAIL 為 None、BASELINE_INVALID 為 BASELINE_INVALID | 一般 FAIL／BASELINE_INVALID 不停複驗 | P7、P7F、P4、C6:9 |
| 輪投影／`RoundResult` 組裝 | G | `INFRA_ERROR/SUITE_INFRA_ERROR`、run_only | block_sides，轉 run 收尾；不得以摘要反造更早事件 | D；I:3/4/8/13 |
| `_required_output_paths`／`_output_files` | G，或 V：漏必要檔、symlink／非一般檔／不可列冊 | `INFRA_ERROR/SUITE_INFRA_ERROR`、run_only | 保留可列冊子集，照樣合併／報告 | CE:4、I:3/4，C6:5 |
| 同上 | K/S | E1/E2，另 derived inventory incomplete `INFRA_ERROR/SUITE_INFRA_ERROR` | 不再跑產品；照樣報告；不以 ABORTED 遮蔽缺證據 | CE:3/4、I:4；D（具體合成） |
| `_final_result`／結果與 SideResult/RoundResult/AbRunResult 投影 | G/K/S | G：`INFRA_ERROR/SUITE_INFRA_ERROR`；K/S：E1/E2；run_only | 保留事件，走 §5 有界的最小投影 fallback；不能回到輪摘要合併 | CE:4、I:3/8/13；D，R7-04 |
| 報告結束時間／`_build_report`／`dumps_report`／`atomic_write_text` | G/K/S，第 1 次 | G：`INFRA_ERROR/SUITE_INFRA_ERROR`；K/S：E1/E2；run_only | 第二次從**更新後全部 events**重建 decision、報告及文字；不是重送舊的 PASS JSON | CE:3/4、I:14；D（重算位置） |
| 同上 | G/K/S，第 2 次 | 同上，事件保留；不得開第 3 次 | 有非一般例外重拋最早原物件；否則帶全部兩次診斷的 RuntimeError | CE:3/4、I:12/13/14 |
| 原子寫入成功後 | 先前存在 K/S | 不新增判定候選 | 直接重拋全域最早非一般例外；否則回傳已建好的結果 | CE:3/4、I:12；D（禁止寫入後再做可失敗回呼） |
| `capture_pre_stop`、`safety_tokens`、activate/deactivate、長跑入口 | T6-1 | 不可達，無候選 | l2/l3 已擋；不得為測接點而開啟此路徑 | C6:1/11、O113 A3 |

### 3.6 依實際結果取代「結果確認類／閘門類」

| 已觀察到的狀態（不是函式名稱） | 必須衍生的結果 | 不應衍生的結果 | 出處 |
|---|---|---|---|
| suite 入口尚未進入，instance 已存在、無 endpoints | T4 真 snapshot 有 gap→verifier false→RELEASE_UNCONFIRMED；必要檔仍缺時 inventory→SUITE_INFRA_ERROR | 不偽造 snapshot；不聲稱所有 suite K 都如此 | P56、CB:3、CE:4；D |
| suite 內 runner 中斷，T5B finally 已寫完整 endpoints；snapshot 正常、release true、cleanup 空、tree 不變 | 只有 K 的 ABORTED 或 S 的 SUITE_INFRA_ERROR（再加實際其他事件） | 不因沒有 SuiteRun 回傳而額外補 release INFRA；磁碟 FAIL 未驗身分不升格 | P56、I:7、CE:3；D |
| endpoints 已寫，但 invalid JSON／缺欄 | snapshot 的真 H；合成 release false；若檔可 hash，inventory 可成功 | 不能以「檔存在」當 released；不能把 malformed 等同缺檔回真 snapshot | T4 契約、C6:7、CB:3；D |
| snapshot 呼叫失敗，沒有 PreStopSnapshot | 合成 release false，cleanup 照做 | 不呼叫 verifier，不另安排該次 verifier 回 false 的不可能測格 | P56、C6:7、I:9；D |
| 有有效 snapshot，但 verifier 被打斷／結果 false | 實際未確認 release 事件；有 K/S 再加型別事件 | 不以之前取得 snapshot 當已釋放 | P57、CE:5；D |
| identity 驗證被打斷，但 endpoints／release／附件均成功 | 未驗證診斷、K/S 候選 | 不憑接點補 ARTIFACT_MISMATCH；不把本側磁碟 FAIL 當可信 | I:7、CE:3；D |
| 必要 context／已建立側別 endpoints 確實缺漏或不可 hash | inventory 不完整事件，不論先前是什麼例外 | 不用先前中斷互斥掉它；不回填到中斷前 | CE:4、I:4；D |

必要 endpoints 依已取得的 instance／已進入的 suite 及既有 report_dir 事實列出，保留 `_required_output_paths` 原有涵蓋，不能只靠 `suite is not None`。沒有取得 instance、沒有 suite、也沒有 report_dir 的未開始側別不要求假 endpoints。[CE:4、I:9；D（顯式執行狀態）]

### 3.8 T6 自有故障的接點（2026-12-03 第 10 輪追認）

依賴本身的例外，由各依賴接點（§3.2～3.5）入冊。下表是依賴回傳之後、T6 自己的觀測、投影或收尾程式拋出時使用的接點；K/S 一律照 E1／E2。

| 接點 | 範圍 | G 的事件／候選 | 停止／後續 |
|---|---|---|---|
| `runner.run_side_call` | 持有期主體（取得 instance 之後到收尾之前）的 T6 自有程式；以及 `_run_side` 回傳邊界（§3.3 末段） | `INFRA_ERROR/SUITE_INFRA_ERROR`；round_abort | block_sides；在 finally **之前**入冊，再保全來源、釋放與清理 |
| `side.finish_owned` | 當側 finally 中收尾段（§3.4 各步）的 T6 自有程式 | `INFRA_ERROR/SUITE_INFRA_ERROR`；round_abort | block_sides；該段立即重做，每段最多執行 `_REDO_ATTEMPT_LIMIT`（＝故障模型的中斷數 2 加 1＝3）次，外部呼叫不重複（第 20 輪 D3）；兩個中斷都從同一段逸出時第三次仍完整執行該段。三個以上中斷（模型外）才放棄該段，放棄路徑只設旗標，該段應有的事件與外部呼叫可能遺失（模型外的已知限制）；其後由後段依實際未完成的事實記 derived |
| `run.finish_owned_side` | 共同出口修補仍持有的 instance（當側 finally 被打斷時） | 同上 | 同上；只補尚未進入的步驟 |
| `run.common_exit` | 共同出口其餘各段（修補、未完成輪封閉、附件列冊、結束時間等）的 T6 自有程式；以及共同出口本身逸出到驅動迴圈的例外（2026-12-03 第 12 輪） | `INFRA_ERROR/SUITE_INFRA_ERROR`；run_only | stop none；入冊後續行下一段，不跳過附件列冊與報告。逸出到驅動迴圈時，入冊後重新進入共同出口，已完成的段落跳過；最多重新進入兩次 |
| `run.unhandled` | 主流程逸出到驅動迴圈的 T6 自有程式例外（2026-12-03 第 12 輪寫入本表；接點在此之前已存在） | `INFRA_ERROR/SUITE_INFRA_ERROR`；run_only | stop_run；入冊後轉進共同出口 |
| `run.report_backfill` | 每次報告嘗試前的補記（`_backfill_interrupts`）（2026-12-03 第 12 輪，R12-02） | `INFRA_ERROR/SUITE_INFRA_ERROR`；run_only；attempt 為本次報告嘗試編號 | stop none；**消耗本次報告嘗試**，不得在補記未完成時寫報告。K／S：第一個敘述登記原物件，再以同一接點依 E1／E2 入冊（沒有輪，所以是 run_only）；入冊被打斷時由下一次嘗試的補記補上。兩次嘗試都失敗時沿用既有出口 |
| `out_dir.secure` | 安全尚未證明時逸出到驅動迴圈的例外（只登記，不入冊；此階段沒有事件）。是否已證明，以 `output_secured` 這個持久狀態判斷，不看階段標籤（2026-12-04 第 13 輪，R13-03） | 有意拋出的 `HarnessError` 照原樣傳出 | 原始中斷清單不空時，一律重拋最早的原物件。安全已證明之後才逸出的例外，一律以 `run.unhandled` 入冊並走共同出口，一定會嘗試寫報告 |

報告中所有欄位對例外只記型別名稱，加上 `HarnessError` 在原因碼登錄表內的 code，不寫例外字串或 `HarnessError.detail`（2026-12-03 第 10 輪裁決，Q5 擴大到整份報告）。

### 3.9 可信基底與 K／S 結構規則（2026-12-03 第 11 輪裁決）

**可信基底**（實作見 `ab_runner.py` 開頭的「可信基底」註解，兩處清單相同）：

1. `_EventJournal.emit`：配 seq、組好整筆事件列，以單一 `events.append` 提交（2026-12-03 第 12 輪，R12-01）。
   - 非一般例外與來源鍵存在事件列的內部鍵 `_exception`、`_source_key`，不公開；
   - `non_general`、已登記來源、`block_sides`／`stop_run` latch 一律從 `events` 推導，沒有其他寫入點；
   - 因此 append 之前到達的 K／S 什麼都沒提交，append 之後到達的全部已提交。基底內其他多步更新逐項稽核過，中間狀態都無害（實作者報告 16.1）。
2. `_EventJournal.record_interrupt`（經 `_record_interrupt` 呼叫）：原始中斷清單的追加，只追加，一般例外不進清單；`_EventJournal.first_interrupt` 讀取清單中最早的一個。
3. `_emit_exception`、`_emit_candidate`、`_emit_observation`：依型別與接點規則組事件，再呼叫 `emit`。`_SideProgress.abort` 只追加 abort 碼與 note；note 由呼叫端先組好。
4. `_register_product_failure`、`_register_safety_finding`：結構規則二的 helper。
5. 上述原語使用的純函式：`_safe_type_name`、`_harness_code`、`_exception_label`、`_system_exit_code`、`_append_finding`、`_append_unverified_safety`、`_finding_kind`。`_harness_code` 讀取原因碼登錄表。登錄表經 `lru_cache` 快取，在建構 `HarnessError` 時就已載入，所以讀取只是查 dict。

清單以外的程式都屬於故障模型。基底內的一般例外（G）視為 T6 的 bug，不列入故障模型。對此另有一組測試，名稱與 docstring 標明「模型外的安全網」（`test_model_outside_safety_net_general_error_in_trusted_base_never_passes`）。這組測試只斷言兩件事：最終不是 PASS，報告有寫出；不斷言 FAIL 是否保住。依賴回傳的值若讓基底內拋出例外，不屬於「在基底內注入故障」，仍在故障模型內。

**結構規則一：原始中斷清單。**

- 每個 `except BaseException` 的第一個敘述是 `_record_interrupt(...)`。它在同一個 append 內記下：原物件、接點、輪、側、attempt，以及捕捉當下的事件數。
- `run_ab` 最後重拋清單中最早的原物件。預安全階段無法證明目錄安全時，也重拋同一個。
- 驅動迴圈（2026-12-03 第 12 輪，R12-03，見 §5 末段）：預安全階段、主流程、共同出口與報告都在同一個 try 內。
  - 迴圈本身的回邊（`while True:`、迴圈本體的 `try:`）與迴圈自己的 `break` 不在 try 的保護內，見已知限制五。
  - 驅動迴圈的 except 本體只有一個敘述：登記原物件並暫存；其餘處理移到下一輪的 try 內。
  - 所以任何 catch 記下中斷之後，到下一個受保護區塊之間，沒有未受保護的敘述。
- **已知限制一**：K／S 若在 except 的第一個敘述之前到達，被捕捉的原物件仍會遺失。這是結構規則的界線。
  - 最終仍不會是 PASS。到達的 K′ 以新的非一般例外離開該 except，之後只有兩種結果：
    - 被外層 except 接住：外層的第一個敘述會把 K′ 記入清單，K′ 因此有事件或補記事件，判定至少是 ABORTED 或 INFRA_ERROR；
    - 沒有外層 except：K′ 直接離開 `run_ab`，呼叫端拿不到回傳值。
  - 測試 `test_r11_ratified_known_limit_boundary_never_passes`：在 5 個代表性 except 上，讓 `_record_interrupt` 第一次被呼叫時就拋出 K′，以此等同 K′ 在第一個敘述到達；原本被捕捉的分別是 G 與 K，共 10 格。斷言四件事：
    - 原物件已遺失；
    - 拋出的是 K′；
    - 沒有回傳值；
    - 若有寫出報告，報告不是 PASS。

**報告與實際結果不一致（2026-12-03 編排者裁決）：**

- **已知限制二：報告寫入後才到的中斷。**
  - 現象：報告 rename 完成後，K／S 在任何 except 之外到達（離開報告迴圈之後、`return` 之前），或第 1 次 rename 後被打斷、第 2 次寫入又失敗。磁碟上留下 PASS 報告，但 `run_ab` 拋出例外、沒有回傳值。
  - 第 12 輪縮小（2026-12-03 裁決）：原本「K′ 在報告 catch 的第一個敘述到達」也留 PASS。驅動迴圈現在會接住 K′，以第 2 次嘗試覆寫為 ABORTED，所以 #1a 改為「有測試」。
  - 規則：**PASS 證據必須同時具備 PASS 報告，以及 `run_ab` 正常返回（CLI 結束碼 0）。** `run_ab` 拋出例外時，磁碟上的報告不得當作 PASS 證據。T6-2 的 CLI 與 14B 的證據留存由 s3.md「待辦」落實。
  - 理由：
    - 最後一次持久寫入之後一定有時窗，再加保護只會把時窗往後移；
    - 這條規則只會讓真的 PASS 被丟掉重跑，不會放進假的 PASS。
  - 測試：下表 #1b、#2。
- **已知限制三：報告暫存檔殘留**（不改 `jsonio.py`；jsonio 是共用的既有元件，不屬 T6-1 範圍）。
  - 現象：`jsonio.atomic_write_text` 寫入失敗後，刪除暫存檔的步驟沒做到。out_dir 留下 `ab-report.json.<隨機>.tmp`，內容是該次嘗試序列化的報告：可能是完整的報告（verdict 可能是 PASS），也可能只寫了一半。
  - 成因有兩種：
    - (i) K／S 落在 jsonio `except BaseException` 的第一個敘述（`os.unlink` 之前），或落在 `mkstemp` 與 `try` 之間。與已知限制一同類，只以推理說明，不加測試。
    - (ii) `os.unlink` 本身拋 OSError，jsonio 吞掉。兩個例子：
      - 檔案系統已轉唯讀：第 2 次寫入通常也會失敗，結果是沒有報告、留下殘留檔。
      - 刪除失敗、但新檔仍寫得進去：例如暫存檔被其他行程（防毒掃描、索引）持有時，Windows 上該檔的改名與刪除都會失敗，第 2 次嘗試另開新的暫存檔名仍可成功。結果是 INFRA 報告旁邊留著 PASS 內容的暫存檔。**這是推論的情境，沒有實測。**
  - `ab-report.json` 本身不受影響：只會是 INFRA，或不存在；不會是半成品，也不會是舊報告。依已知限制二的規則，殘留檔不構成 PASS 證據。
  - 命名約定：殘留檔以 `ab-report.json.` 開頭、以 `.tmp` 結尾，不等於報告本名。
    - 14B ingest 只讀本名；
    - 證據打包不得把殘留檔當成報告收進證據；要收的話，另列為殘留檔並標明不是報告。

    兩條都記在 s3.md「待辦」。
  - 測試：下表 #15。兩格斷言兩件事：報告本名只會是 INFRA 或不存在；殘留檔的命名符合上述約定。日後 jsonio 改了清理方式或命名，這兩格會變紅。
- **已知限制四：同一敘述內的位元組碼時窗**（2026-12-04 編排者裁決，R13-01、R13-02）。
  - 故障模型中 K／S 的到達點以**敘述邊界**為準（2026-12-04 第 14 輪更正：原寫「Python 行的邊界」）。同一個敘述內的位元組碼時窗屬於此限制，例如：
    - 依賴返回之後、`STORE_ATTR` 保存之前；
    - 旗標已存、呼叫尚未進入；
    - 登記原語已 append、函式尚未返回。
  - 理由：返回與保存之間的時窗是 CPython 的性質（呼叫返回後、存值前會檢查待處理的訊號），以行粒度修只會把時窗往下移；行粒度才是掃描能系統化驗證的範圍。
  - 安全網：
    - 時窗內最終不得為 PASS，且 `run_ab` 必須拋出例外；
    - 若有寫出報告，報告中必須看得到中斷的紀錄（exception 或 exception_backfill 事件）。
  - 時窗內允許的後果：已核實的 FAIL 以 INFRA／ABORTED 出現（不會是 PASS）；instance 可能沒收尾；重拋的可能是較晚的物件；可能沒有報告。
  - 測試：以 `sys.monitoring` 的 INSTRUCTION 事件，為三個代表時窗各釘一格（Python 3.12 以下跳過）：
    - `test_r13_01a_known_limit_four_diff_return_before_progress_save`
    - `test_r13_01b_known_limit_four_cleanup_flag_before_dependency_entry`
    - `test_r13_02_known_limit_four_interrupt_record_append_before_return`
  - 延後送達（臨界區內暫存訊號，離開時才拋出）可以從結構上消除這類時窗，記在 s3.md 待辦，交 T6-2 的 CLI 評估。
  - 多行敘述的續行（第 17 輪，A-28）：一個敘述跨多行時，續行的 line 事件仍在同一個敘述之內，屬本限制。掃描器照樣在續行注入，只是增加注入點；續行注入的結果不放寬任何不變式，也不作為縮小敘述邊界規則的理由。
    - 這個說法的前提是續行上不會開始新的敘述，由下一項的敘述邊界守門保證（第 18 輪，R18-02）。
  - 不得以寫法把兩步塞進同一個敘述來借用此限制（第 14 輪裁決）：
    - 分號同行：`test_r14_ab_runner_has_one_statement_per_line` 守住每行一個敘述，因此掃描的行事件即敘述邊界。第 18 輪（R18-02）起以敘述邊界為準，不只比起始行：
      - 以 tokenize 檢查 `ab_runner.py` 不得有 `;` 運算子 token；
      - 以 AST 檢查每個敘述序列中，相鄰兩個敘述 `後者.lineno > 前者.end_lineno`，複合敘述本體的第一個敘述在標頭最後一行之後；
      - 理由：第二個敘述若從前一個多行敘述的最後一個續行開始，兩者起始行不同，舊守門不報；掃描鍵以行去重，第二個敘述開頭那次 line 事件與參數求值那次是同一個鍵，該邊界永遠注入不到；
    - 在同一個敘述中放兩個以上有副作用的操作：`test_r14_no_side_effect_chaining_in_one_statement` 守住。
      - 第 15 輪起改以完整敘述計數，走訪呼叫參數、`IfExp`、`NamedExpr`、`with` 各項，以及控制結構的標頭。
      - 計數對象：無法證明為純函式的呼叫，以及海象運算子。純度判定（第 16 輪，R16-04）：
        - 模組內函式以 AST 呼叫圖遞迴自動判定，本體每一層都只呼叫純函式才算純；不得手動列入白名單；
        - 外部函式白名單 `_PURE_CALL_REASONS` 只放不讀寫外部狀態的項目（builtins、值建構、`stat` 模式位元判斷），逐項附理由；
        - 方法白名單 `_PURE_METHOD_RECEIVER_REASONS` 綁定「方法名、接收者運算式」，逐項附理由，新增未核可的接收者就紅。
      - 第 17 輪（R17-02，封閉清單 A-02～A-08）起，純度只能由證明成立，無法證明就視為有副作用：
        - 屬性或下標的寫入與刪除、增量賦值、`global`／`nonlocal` 名稱的寫入，都算副作用；`next` 已移出純呼叫白名單（R17-02）；
        - 會消耗引數的 builtin（如 `list`、`tuple`、`dict`、`sum`、`any`）只有在每一層 iterable 都證明不是外部 iterator 時才算純（A-02）；
        - 白名單比對前先解析名稱綁定：被區域、參數或模組層重綁的名稱不適用白名單（A-03）；
        - 方法接收者必須解析到型別已證明的綁定，且不得被重綁為其他型別（A-04）。型別證明採靜態註記：參數註記、區域型別宣告、dataclass 欄位註記、依賴函式的宣告返回型別，或 builtin 容器字面值與已知建構子。這不是執行期證明；理由是 ab_runner 外部進來的值由依賴邊界規則守住，ab_runner 內定義的類別由逐行注入與下兩項涵蓋。產品為此改寫的敘述只改寫法、不改行為；
        - 巢狀函式的預設值與 decorator 在定義時求值，一併計入（A-05）；
        - 產品模組類別與 import 進來的 stage3 類別，其 property、運算子與比較 dunder 視同對應呼叫；解析不到定義就視為不純（A-06）；
        - 推導式與 generator 的本體依執行次數計，不只算一次（A-07）；
        - dataclass 建構會執行 `__post_init__`，metaclass 的 `__call__` 也一併判定（A-08）；
        - 依賴以別名、或以 callable 引數傳遞時，仍視為依賴呼叫（A-24）。`time` 視為外部模組；from-import 的函式不算依賴呼叫，因為執行時的包裝只替換模組屬性。
      - 敘述本身的賦值目標不計。
      - 允許清單只有驅動迴圈 except 的 `_record_interrupt(...) or caught.append(exc)`（R13-02）。
      - 原子結果擷取（第 17 輪，R12-04、A-01）：依賴的返回值與保存必須在同一個敘述（見 §3.9「三組外部呼叫的返回語意」）。副作用串接檢查對這種敘述豁免，條件是：
        - 敘述是賦值，唯一的不純呼叫是依賴呼叫（`_EXTERNAL_CALL_SITE_POINTS` 的模組屬性，以名稱綁定解析到模組層 import；第 18 輪，R18-04）；
        - 恰好一個狀態位置，賦值的值節點就是該呼叫本身（不是下標、屬性、運算或推導式的結果），其餘目標都是區域名稱；
        - 沒有海象運算子；
        - 豁免成立時仍做推導式倍數檢查（A-07）。
        - 一個敘述寫兩個狀態欄位（如 `a = b = dependency()`）不適用豁免。產品的結束時間因此不再另存 `finished["value"]`，改由已保存的 `primary_value`／`fallback_value` 推導。
      - 單一狀態變更敘述登錄表 `_SINGLE_STATE_CHANGE_REGISTRY`（第 18 輪，R18-04；協調者暫定，待編排者確認）：
        - 用途：敘述只有一個狀態變更，但值內的呼叫無法自動證明為純，又不是依賴呼叫。共 11 列，以「owner qualname＋正規化原文」綁定，原文完全相符才豁免，列數固定斷言。
        - 類別：
          - 唯讀或純值呼叫，敘述只有一個狀態變更（10 列，例如 `base_env = dict(os.environ)`、`inventory_outcome["value"] = _output_files(...)`、`progress.release = _failed_release()`）；其中 `output_secured = (...)` 是 A-09 的證明敘述，觀察點是它的 STORE 指令，拆開會改變證明觀察；
          - 依賴返回值在同一敘述投影後保存（R12-04）：`progress.cleanup_returned = [_text(item) for item in dut_state.cleanup_instance(instance)]`。
        - AST 雙向核對：每列在產品中恰好出現一次；單一 Assign、恰一個狀態位置、其餘目標為區域名稱、沒有海象；值內不得有入冊或狀態原語（`_emit_*`、`_record_interrupt`、`_register_*`、`guard`、`journal`、對 state／progress 的方法呼叫）；登錄列仍做推導式倍數檢查。
        - 共同出口的兩個 `guard(...)` 接收是真正的兩步（guard 內已入冊或重試，再保存返回值），不登錄，改為「區域名稱接收、下一行保存」；沒有中斷時行為相同。
          - 第 19 輪更正（R19-01）：原寫「新的行邊界由單注入全量掃描涵蓋」不成立。這一行只有在 guard 返回非 None 時才有後果，而 guard 返回非 None 必須先有一個被 guard 接住的中斷，單注入到不了；雙注入的 guard 視窗又在 guard 返回時結束。改由重入路徑的封閉稽核與「handler 返回呼叫端」延續視窗涵蓋，見 §3.9「重入路徑稽核」。
    - 可捕捉 K／S 的 handler 辨識（第 17 輪，A-23）：
      - 掃描涵蓋以型別解析自動延伸：裸 `except`、tuple、別名、直接指名 `KeyboardInterrupt`／`SystemExit` 都列入；
      - 產品只准使用字面 `except BaseException`，其他形式由 AST 守門擋下。
- **已知限制五：驅動迴圈最外層的回邊與離開點**（2026-12-06 編排者裁決，第 18 輪；依 OD-112，擁有者可推翻）。
  - 範圍：只限 `run_ab` 驅動迴圈的 `while True:` 標頭、迴圈本體的 `try:`，以及**迴圈自己的** `break`（不含巢狀迴圈與巢狀函式內的 `break`）。目前迴圈自己的 `break` 有兩個：預安全路徑的 `break`，以及 `phase = "done"` 之後的 `break`。
  - 現象：驅動 handler 已登記第一個中斷、還沒離開迴圈時，第二個中斷落在這些行，會直接逸出 `run_ab`：
    - 回邊（`while True:`、`try:`）的 line 事件在 try 之外。重拋的是第二個物件（不變式 2）；第一個中斷若在 SECURED 之後，也不會有報告嘗試（不變式 8）；
    - try 本體內的 `break`：CPython 在 `break` 的 line 事件之前，就先拆掉 try 的 handler，第二個中斷同樣逸出；
    - 這些點是真實的訊號送達點：CPython 在 `JUMP_BACKWARD` 檢查待處理的訊號。
  - 不採 (B)（在驅動迴圈外再包一層 try）的理由：
    - 多包一層只會把回邊與離開點往外推，最外層仍有同類的點；
    - 實測（CPython 3.12）：迴圈重新進入時，在內層 `try:` 這一行由 settrace 拋出的例外，連外層的 `except BaseException` 都接不住（`while True:` 那一行接得住）。(B) 也蓋不住 `try:` 這一行。
  - 登錄：`_KNOWN_LIMIT_FIVE` 綁定驅動 handler 的定位並附理由；行集合由 AST 求得，不用行號。
    - 形狀核對：
      - 迴圈是 `while True`；
      - 本體恰好一個 `Try`，且沒有 else／finally；
      - 該 `Try` 只有一個 `except BaseException`，其本體是驅動登記敘述；
      - 迴圈自己至少有一個 `break`；
      - 登錄的 handler 必須同時在 `_HSCAN_DEFERRED`，豁免的不變式只能是 2、8。
      - 形狀不符就紅。
    - 守門測試以另一種 AST 求法，獨立求得 {While 標頭行, Try 行} ∪ {迴圈自己的 Break 行}，必須與豁免實際採用的集合相等。並以改過的原始碼證明：新增的敘述不會默默落入豁免，要嘛形狀核對報錯，要嘛該行不在集合中。改法包括：
      - 在迴圈本體的 `try` 之前多一個敘述；
      - 在迴圈本體新增 `break` 以外的敘述；
      - 把 `break` 放進巢狀迴圈。
  - 判定：
    - 適用範圍：只在「延後處理 handler 的雙注入格，且第二次注入的鍵落在上述行集合」時適用；單注入掃描與其他 handler 一律不適用。
    - 只豁免不變式 2 與 8，其餘照驗：不變式 1、3～7、9、10，以及 A09。
    - 另加正向斷言：
      - 拋出的必須是注入的第二個物件本身（identity）；
      - 不得正常返回；
      - 磁碟上沒有 PASS 報告；若有報告，必為非 PASS，且看得到中斷紀錄（`exception` 或 `exception_backfill` 事件）。
        - 唯一例外：第一個（被重拋的）中斷注入當下，報告已 rename（已知限制二），沿用不變式 6 的同一個取樣。不得放寬成「任一次注入」的取樣。
        - 此時那份 PASS 報告早於兩個中斷，不要求中斷紀錄，其餘正向斷言照舊；
      - instance 收尾（不變式 7）與所有權相關的不變式照驗。
    - 違規字串以 `L5:` 開頭（`L5:拋出的不是第二個注入物件`、`L5:留下 PASS 報告`、`L5:報告沒有中斷紀錄`、`L5:正常返回`），全量結果檔看得出是哪一條。
  - 分級：同已知限制四，見「審查的收斂條件」。
  - 操作面的後果：
    - SECURED 之後連續兩個中斷，可能沒有報告，且重拋的是第二個中斷。這次執行不是證據。
    - 與已知限制二重疊時，磁碟上可能留著 PASS 報告，而這次執行以例外結束。因此「PASS 證據＝PASS 報告＋結束碼 0」（已知限制二的規則）是本限制的必要條件。s3.md 待辦的兩個阻擋項也是：
      - T6-2 的 CLI 在 `run_ab` 拋出例外時，結束碼必須非 0；
      - 14B 的證據留存步驟，必須以結束碼 0 為前提才收報告。
    - s3.md 待辦「K／S 延後送達」一併涵蓋本限制的時窗，交 T6-2 評估時一起驗證。
  - 測試（固定子集，每次都跑）：
    - 回邊與 `try:`：K→S、S→K × 第一個中斷在 SECURED 前／後，共 8 格；
    - 預安全路徑的 `break`：SECURED 前，K→S、S→K 共 2 格；
    - 已知限制二重疊：第一個中斷落在共同出口報告迴圈 rename 之後的 `break`，第二個中斷落在回邊或 `try:`，K、S 各 2 格，共 4 格。這 4 格是第 18 輪送審前的全量掃描找到的；
    - 每格斷言被豁免的違反確實出現（證明格有打到），且正向斷言與其餘不變式全部成立；
    - `phase = "done"` 之後的 `break`：在雙注入的延後視窗內到不了，以斷言釘住（`test_r18_l5_done_break_is_unreachable_within_a_double_injection_window`）。
      - 原因：正常路徑的視窗到 `common_exit()` 呼叫為止；要走到這個 `break`，共同出口必須第三次逸出，需要三個中斷。
      - 產品改動若讓它可達，這格會變紅，屆時必須重新評估是否仍屬本限制。
    - 產品變異 `r18-l5-outer-swallow-return`（最外層吞掉第二個中斷而正常返回）與 `r18-l5-outer-swallow-raise-other`（最外層吞掉第二個中斷後改拋其他例外），都讓回邊與預安全 `break` 的固定格變紅。`try:` 格不受這兩個變異影響：外層的 `except BaseException` 本來就接不住這一行的例外。
- **已知限制六：報告兩次嘗試都在寫入前被中斷**（2026-12-09 編排者裁決，第 20 輪；ledger L20-2，在 T6-2「K／S 延後送達」時處理）。
  - 觸發形狀：同一次 run 的兩個中斷，分別落在兩次報告嘗試的寫入之前，即 `run.report_backfill`、`run.result_reduce`（含 fallback）、`run.report_build` 或 `run.report_dumps` 階段。
  - 可觀察的後果：兩次報告嘗試都失敗，這次 run 沒有 `ab-report.json`，也不會有第三次嘗試。依 I3 的明文例外（報告兩次嘗試皆失敗），判斷器本來就不要求報告，A-22 不需要豁免列。
  - 不比照 cleanup 改成「K／S 在寫入前不算一次」：那樣會改變 1 次中斷的格（1 個 K／S 加 1 個一般失敗時多出第三次嘗試）。T6-2 的延後送達會從結構上消掉寫入前的中斷。
- **同一類情況一次列完。** 下表的新測試省略共同前綴 `test_r11_report_disk_`；其餘是既有測試。「修前已綠」的格是釘住現有行為，不是紅燈證據。

| # | 情況 | `run_ab` 的出口 | 磁碟上的狀態 | 分類 | 測試 |
|---|---|---|---|---|---|
| 1a | 第 1 次寫入 rename 完成後 K 到達；報告 catch 捕捉 K 時，K′ 在第一個敘述到達 | 拋 K′，沒有回傳值 | 驅動迴圈接住 K′，第 2 次嘗試覆寫為 ABORTED（第 12 輪起；之前是第 1 次的 PASS 報告） | 有測試（第 12 輪起；原為已知限制二） | `guarantee_interrupt_after_rename_at_report_catch_first_statement_is_overwritten` |
| 1b | 報告寫入成功、離開報告迴圈之後、`return` 之前 K 到達 | 拋 K，沒有回傳值 | PASS 報告 | 已知限制二 | `known_limit_interrupt_at_return_line` |
| 2 | 第 1 次 rename 後 K（正常入冊）；第 2 次寫入在 `os.replace` 失敗 | 重拋 K，沒有回傳值 | 第 1 次的 PASS 報告；第 2 次的暫存檔已刪 | 已知限制二（變體） | `known_limit_rename_interrupted_then_second_write_fails` |
| 3 | 第 1 次 rename 後 K（正常入冊）；第 2 次寫入成功 | 重拋 K | 覆寫為 ABORTED／HARNESS_ABORTED，含 K 的事件 | 有測試 | `guarantee_rename_interrupted_then_second_write_overwrites` |
| 4 | 輸出目錄已存在，裡面有上一次的 PASS 報告 | `HarnessError(HARNESS_MANIFEST_INVALID)` | 原檔位元組不變，沒有新檔；沒有執行任何命令 | 有測試 | `guarantee_existing_out_dir_with_pass_report_is_refused`、`test_out_dir_exists_refused` |
| 5a | 兩次執行依序共用同一個輸出目錄 | 第 2 次 `HarnessError(HARNESS_MANIFEST_INVALID)` | 第一次的報告與附件位元組不變 | 有測試 | `guarantee_sequential_runs_cannot_share_out_dir` |
| 5b | 競態：`lexists` 檢查後目錄被搶先建立，裡面有 PASS 報告 | `HarnessError(HARNESS_MANIFEST_INVALID)`，`__cause__` 為 `FileExistsError` | 不變；沒有執行任何命令 | 有測試 | `guarantee_out_dir_created_after_existence_check_is_refused` |
| 6 | 真實寫入兩次都失敗（`os.replace` ENOSPC，或 `os.fsync` EACCES） | `RuntimeError`，沒有回傳值 | 沒有報告、沒有殘留暫存檔；附件不變 | 有測試 | `guarantee_report_write_failure_leaves_no_report_or_temp[*]`、`test_report_write_failure_is_diagnostic_and_never_returns_pass` |
| 6c | 真實寫入第 1 次失敗、第 2 次成功 | 正常返回 INFRA_ERROR | INFRA 報告；沒有殘留暫存檔 | 有測試 | `guarantee_first_real_write_fails_second_succeeds`、`test_report_oserror_retries_and_writes_infra_candidate[*]` |
| 7 | 預安全階段失敗：目錄在 repo 內、mkdir 失敗、mkdir 後不安全、metadata 讀取失敗 | `HarnessError(HARNESS_MANIFEST_INVALID)` | 沒有報告；沒有執行任何命令 | 有測試 | `test_out_dir_inside_repo_refused`、`test_out_dir_mkdir_failure_has_no_report`、`test_out_dir_unsecured_after_mkdir_has_fixed_rejection_detail[*]`、`test_out_dir_security_metadata_failure_has_no_report` |
| 8 | 預安全階段收到 K／S | 重拋原物件 | 沒有報告 | 有測試 | `test_out_dir_unsafe_after_chmod_non_general_reraises_original[*]` |
| 9 | chmod 失敗，但安全條件已證明 | G：正常返回 INFRA_ERROR；K／S：寫報告後重拋 | INFRA 報告，含 `out_dir.chmod` 事件 | 有測試 | `test_out_dir_chmod_failure_with_verified_security_enters_reported_infra`、`test_out_dir_chmod_general_failure_with_verified_security_matches_oracle`、`test_out_dir_chmod_non_general_with_verified_security_reports_then_reraises[*]` |
| 10 | 第 1 次報告的組裝、序列化或寫入在寫檔前失敗，第 2 次成功 | G：正常返回非 PASS；K／S：重拋 | 第 2 次的報告，含失敗事件 | 有測試 | `test_run_ab_events_match_handwritten_rule_oracle_for_single_faults[*-report-*]`、`test_report_serializes_once_and_attributes_second_dump_failure`、`test_report_cleanup_interrupt_retries_and_reraises_same_object[*]`、`test_report_cleanup_interrupt_merges_by_verdict_precedence[*]`、`test_report_point_resets_for_cross_stage_retry` |
| 11 | 兩次報告嘗試都失敗（組裝、序列化、寫入任一步） | 有非一般例外時重拋最早的原物件，否則 `RuntimeError` | 沒有報告 | 有測試 | `test_report_second_attempt_failures_match_journal_oracle[*]`、`test_report_build_cross_attempt_pairs_match_oracle_and_reraise_first_non_general[*]`、`test_report_build_oserror_retries_and_is_diagnostic` |
| 12 | 判定 reducer 失敗走 fallback；fallback 也失敗則走第 2 次嘗試 | 依事件 | 報告含 `run.result_reduce`／`run.result_reduce_fallback` 事件 | 有測試 | `test_run_ab_events_match_handwritten_rule_oracle_for_single_faults[*-final-result-*]` |
| 13 | 結果物件投影失敗（在寫檔之前） | 走第 2 次嘗試 | 第 2 次的報告 | 有測試 | `test_run_ab_events_match_handwritten_rule_oracle_for_single_faults[*-result-object-projection-*]` |
| 14 | rename 完成後、`report_written = True` 之前 K 到達（報告 catch 正常捕捉） | 重拋 K | 同 #3，第 2 次覆寫 | 有測試（與 #3 同機制） | 同 #3 |
| 15 | 寫入失敗後暫存檔沒刪掉（成因 (i)／(ii)） | (ii)：第 2 次成功時正常返回 INFRA_ERROR；兩次都失敗時 `RuntimeError` | 留下 `ab-report.json.<隨機>.tmp`，內容可能是 PASS；`ab-report.json` 只會是 INFRA 或不存在 | 已知限制三 | (ii)：`known_limit_temp_residue_after_first_write_and_unlink_fail`、`known_limit_temp_residue_after_both_writes_and_unlinks_fail`；(i)：推理，不加測試 |

**共同出口補記：**

- **呼叫時機**：`_backfill_interrupts` 在共同出口修補後（`run.common_exit` 的 guard 內）呼叫，每次報告嘗試前再呼叫一次（`run.report_backfill`，失敗即消耗該次嘗試，見 §3.8）。判定 reducer 失敗時，fallback 重放 journal 之前也先呼叫一次（`run.result_reduce_fallback` 的 scope 內，失敗即消耗該次嘗試）：reducer 失敗的入冊可能被第二個中斷打斷，不補記就重放會看不到這些中斷（第 17 輪送審前驗證，R17-V1；測試 `test_r17_v1_result_reduce_emit_interrupted_never_leaves_pass_report[*]`）。
- **判斷事件是否存在**：看 `events` 中是否有 `_exception` 為該原物件的事件列（第 12 輪起）。不再依賴另外維護的清單，所以不會因為清單先更新、事件未提交而漏補。
- **補記對象**：原始中斷清單中，原物件沒有對應 journal 事件者，各補一筆事件。
- **補記事件的欄位**：只用 Q5 已有的鍵，不新增鍵。
  - `kind="exception_backfill"`，可與正常入冊的 `exception` 事件區分；
  - point、round、side、attempt 用捕捉當下記下的值；
  - K 為 `ABORTED/HARNESS_ABORTED`，其他非一般例外為 `INFRA_ERROR/HARNESS_SUITE_INFRA_ERROR`；
  - stop 為 `stop_run`；
  - reason_use 依 E1／E2：有輪為 round_abort，否則 run_only；
  - exception_type、exit_code 的規則與 `exception` 事件相同。
- **發生順序**：
  - 補記事件的 seq 排在後面，但在判定中的地位與 `exception` 相同，都是候選。
  - 每個事件另帶不公開的內部排序鍵：一般事件為 `(seq, 0)`；補記事件為 `(捕捉當下的事件數, 1 + 清單位置)`。
  - 下列選擇都依這個排序鍵，不依 seq，所以發生順序以原始中斷清單為準：
    - 全 run 勝出事件；
    - FAIL 輪的 abort、比較器、combine 事件。
  - 公開 events 無法逐筆表達補記事件的原始位置。編排者已追認不新增事件鍵（2026-12-03）。
  - **`exception_backfill` 的 seq 是記錄順序，不是發生順序。** 讀報告的人與 Task 14B ingest 都不得用這類事件的 seq 推斷先後，一律以 `decision.winner_seq`／`reason_seq` 為準。
  - 只拿公開 events 依「嚴重度、seq」自行重算判定時，若有補記事件，結果會與 decision 不同。例如 K 的入冊被 K′ 打斷時，依 seq 會選到 K′，decision 選的是較早發生的 K。
    - 目前 repo 內沒有程式這樣重算：
      - 產品 reducer 讀內部 journal；
      - 差分測試的參考 oracle 用手寫的發生順序（`order`），不是從公開 events 重算。
    - 日後的 ingest 或驗證工具不得從公開 events 重算判定，只能讀 decision。
  - 內部排序鍵 `_order`，以及 `_reason_use` 等所有 `_` 開頭的內部鍵，都不寫入報告。測試 `test_r11_ratified_report_events_have_no_internal_keys` 讀回序列化後的原文確認。
- **測試**：`test_r11_05_backfilled_first_interrupt_wins_over_later_recorded_interrupt`。
  - 情境：K 的入冊被 K′ 打斷。
  - 斷言：
    - 重拋 K；
    - K 的事件是補記事件；
    - `decision.reason_seq` 指向 K 的補記事件，而不是 seq 較早的 K′。

**結構規則二：先入冊 FAIL 事件，再登記來源。**

- **適用範圍**：下列登錄都改用 `_register_product_failure`／`_register_safety_finding`：
  - 單側 B 產品 FAIL 與 safety（`_register_side_findings`）；
  - 比較區的 diff safety（`_record_diff_safety`）；
  - T7 的每一列（`_register_t7_rows`）。
- **helper 的順序**：helper 先以來源鍵呼叫 `emit`，來源鍵存在事件列內、隨 `events.append` 一起提交（第 12 輪起）；之後才追加來源列。
- **去重鍵**：產品為 (side, case, source_ref, round)，safety 為 (token, round, report_ref)。同一來源在重試或修補時不重複入冊。
- **補登**：這一項超出第 11 輪裁決原文，是增補，編排者已於 2026-12-03 追認。
  - 理由：已核實的 FAIL 在依賴回傳時就成立；之後被 K／S 打斷，不應讓它消失。
  - 做法：入冊在事件之前就被打斷時，由依賴回傳後已保存的可信來源補登，外部呼叫不重跑。
    - 單側：`progress.found`，由 `collect_findings_once` 補登；
    - 比較區：`_RoundProgress` 的 diff、T7 列、報告位置、雙側已驗證，由 `_recover_round_sources` 補登。
  - 追認條件與對應測試：
    - 只補登已核實的來源：單側要身分已驗證，比較區要 `both_verified`。未驗證的安全來源列不補登成 FAIL。測試：`test_r11_ratified_unverified_side_source_is_not_backfilled`、`test_r11_ratified_unverified_comparison_source_is_not_backfilled`。
    - 用保存的回傳值本身，外部呼叫恰好一次；同一來源最多入冊一次。測試：`test_r11_01_trusted_source_survives_interrupt_around_fail_registration` 的入冊前、入冊後共 20 格，都斷言呼叫次數與「每個來源恰好一筆 FAIL 事件」。
    - 補登路徑新入冊的 FAIL 事件是 `kind="finding_backfill"`，只用既有的公開鍵；正常路徑仍是 `finding`。兩者在判定中的地位相同，`_reason_use` 都是 finding。
    - 原始的 K／S 照舊重拋；判定為 FAIL 不影響重拋。
  - `finding_backfill` 以補登當下的記錄順序參與判定，不另調排序。補登都在同一側或同一輪內完成，下一輪開始前就結束，所以 FAIL 勝出的輪與輪內 reason 不受影響。
  - 結果：依賴回傳後才到的 K／S，不會讓已回傳的 FAIL 遺失。最終依 I5b 為 FAIL，reason 取該輪的 abort。
  - 補登本身又被 K／S 打斷而 FAIL 遺失，屬於已知限制；最終仍不得為 PASS。
  - 「入冊後」10 格是回歸防護，修前已綠，不列入紅燈證據。它們守的是兩件事：同一來源不重複入冊、來源列有補齊。「先入冊事件、再登記來源」這個順序的敏感度證據，是變異 `helper-source-before-event`；抓到它的是 `test_r11_01_double_interrupt_keeps_report_consistent` 的 3 格。

**依賴回傳先保存（2026-12-03 第 12 輪，R12-04、I9）：**

- 回傳值帶有 FAIL 來源或所有權的依賴，回傳與保存寫在同一個敘述，中間沒有 line 事件；保存之後才發觀測事件。
  - 涵蓋：`diff_l15`（`progress.diff`）、`collect_side_findings`（`progress.found`）、`collect_product_failures`（`progress.t7_rows`）、`fresh_instance`（`progress.instance`）。
  - 不採「`_call_dependency` 加 `on_value` 參數」：那樣在依賴返回與保存之間仍留一行窗口。
  - 依賴尚未返回時注入的行，依賴沒有回傳值，FAIL 本來就不存在，不屬此保證。
- cleanup 是否「已進入外部」由 journal 與 traceback 推導（第 20 輪 D1），不用包裝層的旗標或計數：觀察到返回、一般例外，或 K／S 的 traceback 中出現外部被呼叫者 `dut_state.cleanup_instance` 的 frame，才算已進入。依賴邊界在進入 cleanup 之前就收到 K／S 時，依 R10-02「進入前被打斷就補做」再試，不把該段當成已完成；上限見 §3.9「cleanup 的進入判定與有上限的重做迴圈」。
- 測試：
  - `test_r12_04_diff_returned_safety_fail_survives_k_at_every_call_dependency_line`
  - `test_r12_04_side_findings_returned_fail_survives_k_at_every_collect_line`
  - `test_r12_04_t7_rows_survive_k_at_every_collect_product_failures_line`
  - `test_r12_04_fresh_instance_ownership_survives_k_at_every_acquire_line`
  - `test_r12b_i9_cleanup_called_after_k_at_every_cleanup_line`

**三組外部呼叫的返回語意（2026-12-04 第 14 輪裁決）：**

- **適用範圍**：只限附件列冊、結束時間（主來源與 fallback）、cleanup 三組。其他依賴沒有補做語意；suite 與 fresh_instance 一律不補做（§5：K／S 之後禁止新的 run／spawn）。
- **規則**：包裝沒有觀察到外部呼叫返回就被 K／S 打斷時，補做一次，不論是否已進入。
  - 「已觀察到返回」由返回值是否已保存推導，不另設旗標（2026-12-05 第 16 輪，R16-01；比照 R12-01「狀態從唯一提交點推導」）：
    - 列冊看 `"value" in inventory_outcome`；一般錯誤另以 `terminal` 標記，錯誤物件存在 `error`；
    - 主時間與 fallback 看 `primary_value`、`fallback_value` 是否已保存；
    - cleanup 看 `progress.cleanup_returned is not None`。
  - 返回與保存同一個敘述，兩者之間的時窗屬已知限制四。值一保存就不補做，已保存的違規或不完整結果不會被補做覆寫；
  - 補做的那一次，事件以 `attempt=2` 標明；
  - 每組最多呼叫 2 次（不變式 9：第一次被中斷時上限 2，否則 1）；
  - 是否補做只看返回值是否已保存與嘗試次數。「已嘗試」旗標、共同出口的完成標記與外層 guard 的返回，都不得封住補做（2026-12-04 第 15 輪，R15-01）；
  - 補做也被 K／S 中斷時，原本的衍生結果照舊成立：
    - 列冊記下 `run.output_inventory_incomplete`；
    - 結束時間主來源降級到 fallback；
    - fallback 退回開始時間。

    測試：`test_r15_redo_interrupted_*`（第 15 輪編排者條件）。
- **與舊規則的差異**：
  - 改前：已進入依賴之後才收到的 K／S 記為該次呼叫中斷、不重做（R10-02「已進入後不重做」）；
  - 改後：以「是否觀察到返回」判斷；
  - 只修正這三組。
- **理由**：
  - 包裝層看不到外部依賴內部，「已進入」無法判定；
  - 列冊與結束時間是 §5 允許的只讀收集剩餘重試；
  - cleanup 可重入：`dut_state.cleanup_instance` 吞掉一般例外；完整清過後再呼叫回 `[]`；部分清理後再呼叫回 `["run dir cleanup failed"]`，記為違規，最終不是 PASS。
- **測試**：
  - 三組各在呼叫前、依賴內部、返回值保存後注入 K：`test_r14_02_return_observed_dependency_retries_after_k`。前兩者補做一次；保存後不補做、外部呼叫 1 次（第 16 輪起；第 14、15 輪原為補做一次）；
  - 已保存的違規不被補做覆寫：`test_r16_01_saved_violation_is_not_overwritten_by_retry`（列冊、cleanup 各 K、S）；
  - 入冊步驟被中斷時保留已保存的列冊違規（第 16 輪補強，不變式 10）：
    - 列冊值已保存為違規，而 `record_inventory` 在發出觀察事件前被 K／S 中斷時，共同出口依已保存值補發觀察到的 `run.output_inventory`，再發原有的 derived `run.output_inventory_incomplete`；
    - 觀察事件恰好一筆，以 journal 的唯一提交點判斷是否已發出；
    - 測試：`test_r16_01_saved_inventory_violation_survives_every_recording_line`，在每一個入冊敘述與事件提交前後各注入 K、S；
    - 兩格既有預期因此多一筆觀察事件：`finish-inventory-candidate-emission-k`、`common-exit-k-recording-interrupted-by-s`；
  - cleanup 可重入的釘住測試：`test_r14_cleanup_instance_remains_reentrant_for_complete_and_partial_cleanup`、`test_r14_cleanup_partial_k_retries_and_records_violation`。`dut_state.cleanup_instance` 的行為一改，這兩格就會變紅。

**cleanup 的進入判定與有上限的重做迴圈（2026-12-07～09 第 20 輪，R20-01；編排者有條件確認）：**

- 背景：修前 cleanup 的嘗試次數在包裝層、進入外部之前就計數。兩個中斷都落在進入外部 cleanup 之前時，兩次嘗試用完而外部一次都沒呼叫，instance 遺留（R20-01）。進入前的中斷不應消耗外部呼叫。
- 上限由同一個具名常數推導：`_MODEL_MAX_INTERRUPTS = 2`（故障模型），`_REDO_ATTEMPT_LIMIT = _MODEL_MAX_INTERRUPTS + 1`。外部只執行 1 次的重做迴圈，要在兩個中斷都落在進入前時仍能呼叫到外部，嘗試上限必須是中斷數加 1。cleanup 的包裝嘗試與 `finish_owned` 的段落迴圈共用它。
- **已進入外部（D1）**：
  - 觀察到返回、一般例外，或 K／S 的 traceback 中出現外部被呼叫者（`dut_state.cleanup_instance`，呼叫當下的模組屬性）的 frame。次數由 journal 推導：`_cleanup_entries`、`_raised_in`。
  - 不用「traceback 經過區域包裝之後還有下一節」：由 trace 函式或 Python 層信號處理函式拋出的例外，鏈尾會多一節處理函式自己的 frame，進入前的中斷也有下一節。
  - `dut_state.cleanup_instance` 與下層 `_cleanup_run_dir` 都是 Python 函式，沒有 C 層或 builtin 的被呼叫者。被呼叫者沒有 `__code__` 時視為進入前，次數仍受包裝嘗試上限約束。
  - 在被呼叫者第一行、真正做事之前被打斷，算已進入。
- **上限（D2）**：
  - 外部實際呼叫最多 `_CLEANUP_CALL_LIMIT = 2` 次（第 14 輪：每組最多呼叫 2 次），包裝嘗試最多 3 次；
  - 第二次外部呼叫只補償「呼叫中被中斷」：一般例外不補做，且 `dut_state.cleanup_instance` 本身吞掉一般例外；
  - 段落入口與迴圈都只看：尚未觀察到返回、已進入次數 < 2、包裝嘗試 < 3；一般例外算一次進入。
  - 偏離任務書（編排者 12-09 接受）：入口不加「上一次不是一般例外」，否則會改變 1 次中斷的既有格 `test_r12_scan_whole_path_fixed_subset[cleanup-failure]`。所以外部以一般例外失敗之後，若有例外（K、S，或 T6 自有的 G）使 `stage_cleanup` 段落重做，或在 finalized 之前使 `finish_owned` 經共同出口重入，就會再呼叫外部一次，總數仍不超過 2。這與修前 `4fd0d3a3` 相同，第 21 輪情況表逐格實跑證實。被其他段的段落迴圈或依賴邊界接住的例外，不會再呼叫。專屬測試：
    - `test_r20_cleanup_general_failure_whose_handling_is_interrupted_keeps_the_head_behavior`（事件 scope 內）；
    - `test_r20v_cleanup_general_failure_then_interrupt_after_the_event_scope`（3 個 scope 外注入點 × K／S），反例 `test_r20v_judge_relaxation_is_limited_to_general_failure_then_interrupt`、`test_r20v_judge_without_call_outcomes_does_not_relax`（scope 關閉之後；驗證補正 `0d96db3b`，第 21 輪改以成因斷言）；
    - 第 21 輪情況表的固定格 `test_r21_cleanup_second_call_is_bounded_by_the_cause`、`test_r21_c5_double_injection_in_the_segment_handler` 等，共 92 格（`40216421`）；情況表見 s3.md 第 21 輪節第 3 項；
    - 返回值保存窗口：`saved-return-violation` 情況表（s3.md 第 21 輪節第 10 項）的固定格（`a3828e0d`），`_text` 兩行的 K／S 允許 2 次，保存後上限 1。
- **段落迴圈（D3）**：`finish_owned` 每段最多執行 3 次。兩個中斷都從同一段逸出時，第三次仍完整執行該段。
  - 段落迴圈對一般例外與 K／S 一視同仁：零中斷下同一段連續兩次一般失敗，也由放棄改為第三次執行（`test_finish_stage_candidate_emission_failing_twice_still_reports_and_finishes[g-then-g-*]`）。
  - 模型外的已知限制：三個以上中斷仍會放棄該段，放棄路徑只設旗標，應有的事件與外部呼叫可能遺失。
- cleanup 的情況表（進入前被打斷的次數, 進入後被打斷的次數 → 外部實際呼叫次數／最終狀態）：
  - (0, 0)、(1, 0)、(2, 0) → 1 次／已清理；
  - (0, 1)、(1, 1) → 2 次／已清理；
  - (0, 2) → 2 次，不做第三次／可能沒清乾淨，由 `side.cleanup_result` 衍生事件記下。
- 迴圈稽核：`ab_runner.py` 內所有有次數上限的重試或重做迴圈，在測試檔 `_R20_LOOP_AUDIT` 逐一判定納入或排除，並附理由。只有 `stage_cleanup` 與 `finish_owned` 段落迴圈納入。列冊與結束時間依第 15 輪第 3 項維持 2（補做被中斷時改記衍生結果）。報告嘗試迴圈維持 2，見已知限制六。
- 測試：
  - 逐列格 `test_r20_cleanup_row_*`，其中 (2, 0) 共 16 格；
  - 真函式的格 `test_r20_cleanup_row_0_1_one_post_entry_interrupt_in_the_real_callee`；
  - 生產組態（不替換模組屬性）的真 callee 格（`6d748d06`）：`test_r20_real_callee_row_0_1_*` 4 格、`test_r20_real_callee_row_2_0_*` 16 格、`test_r20_real_callee_row_0_2_*` 4 格、`test_r20_real_callee_control_without_interrupt_*` 1 格；
  - 段落放棄路徑 `test_r20_finish_owned_stage_is_executed_a_third_time_when_both_interrupts_escape_it`；
  - 常數與迴圈稽核 `test_r20_loop_audit_table_and_limit_constants`。
- 判斷器：`side.cleanup` 的實際呼叫改為記入依賴呼叫紀錄（修前從未記入，上限表對它沒有約束力）。attempt 範圍為 1～3、實際呼叫上限 2。第二次呼叫只在兩種情形允許，其餘上限 1（第 21 輪，編排者 12-10 再修訂；歷次界定並列於 s3.md 第 20、21 輪節）：
  - (a) 第 16 輪返回語意，與 I9 補做下限共用同一組事實：較早那次嘗試在返回值保存之前被 K／S 打斷（`return_attempts` 為 `interrupted=True, saved=False`）。涵蓋兩種情況：外部被呼叫者內被打斷，以及外部返回後、保存前被打斷，例如 `_text` 投影返回值時。保存之後的 K／S 上限 1。第 21 輪（`40216421`）曾把 (a) 收緊為「被呼叫者內」，verify-r26 的 `saved-return-violation` 全量掃描因此誤報 3 格，與 I9 下限矛盾；`a3828e0d` 改回第 16 輪語意（s3.md 第 21 輪節第 10 項）；
  - (c') 成因：較早那次以一般例外結束，而且包住它的 `stage_cleanup` frame 因例外回捲（段落重做），或包住它的 `finish_owned` frame 因例外回捲（finalized 之前經共同出口重入）。例外類別 K、S、G 都算。
  - 成因事實以 frame 的結束狀態取得（方案 D）：替身被呼叫時持有這兩個 frame，run 結束後看 `f_code.co_code[f_lasti]` 是否為 `RETURN_VALUE`／`RETURN_CONST`（`dis.opmap.get`）。不用 trace 事件，因為注入由 trace 函式拋出會取消整條執行緒的 trace。
  - 取不到 frame 或不能判定時，不放寬。依賴方案 D 的格掛 `_frame_end_only`：CPython 3.12 以下 skip。CI（`tests.yml` 的 Linux `pytest` job）是 3.12.3，會執行。
  - 守門：`r20v-cleanup-retry-general-exception`（零中斷下迴圈重試一般例外）與 `r21-01-mw-merge-cleanup-and-result`（cleanup 與 cleanup_result 合成一段）都為紅。

**逐行注入掃描（2026-12-03 第 12 輪收斂措施）：**

時窗類問題（非同步 K／S 落在兩個必須一起完成的敘述之間）不再靠人工挑點，改由掃描涵蓋。

- **注入方式**：`sys.settrace` 的 line 事件。trace 函式拋出的例外，如同在該行之前拋出。每行只有一個敘述（第 14 輪 AST 測試守住），所以行事件即敘述邊界。
- **範圍**：只掃 `tools/stage3/ab_runner.py` 的行。依賴內部的行不掃：K 落在依賴內部，等同依賴邊界收到 K，已由邊界格涵蓋。
- **單注入掃描**：
  - 情境 7 個：全 PASS、單側已核實產品 FAIL、比較區 safety FAIL、依賴拋 G、cleanup 失敗、報告第 1 次寫入失敗，以及列冊與 cleanup 第一次正常返回違規、之後恢復（第 16 輪，R16-01）。
  - 注入點的鍵是「函式 qualname、行號、事件 scope（round、side、point、attempt）」，取每個鍵的第一次出現，注入一次 K；S 以固定種子抽 1/5 的鍵。
- **雙注入 handler 掃描**：
  - 對象是所有會接住 K／S 的 handler（`except BaseException`），共 30 個，含驅動迴圈。
  - 先讓 K 被該 handler 接住，再於 handler 第一個敘述之後、K 離開 handler 之前所執行的每一行注入 S。
  - 30 個全部涵蓋（2026-12-04 第 13 輪，R13-05）。`repair_owned_sides` 與單側補登的 handler，以「先在可信基底外發生 G、再讓第一個 K 進入」的情境到達，仍屬雙注入。`_HSCAN_UNREACHABLE` 為空，全量測試斷言 30 個 handler 全部涵蓋。
  - 分母（第 17 輪，A-20、A-30、A-31）：
    - 全量模式對每個 handler 的每個可達入口各自記錄視窗並注入。入口以「情境、行」計；第一入口注入全視窗，其餘入口各以固定種子抽 2 格。可另以環境變數改為含 scope 的鍵計入口、或每入口全視窗，預設不啟用（每入口全視窗約 10 萬格）；
    - 全 PASS 情境的入口一律注入全視窗（第 17 輪送審前驗證，R17-V1）：磁碟上的 PASS 只會出現在這個情境，不變式 6 只能在這裡違反。共 137 個入口、約 4,357 格；`SERIALWRAP_AB_FULL_HSCAN_PASS_WINDOW=sampled` 可還原為抽樣。全量測試可用 `SERIALWRAP_AB_FULL_HSCAN_SHARD=i/n` 依 handler 索引分片並行，分片時涵蓋斷言只核對該分片；
    - 視窗鍵含事件 scope（round、side、point、attempt），同一行在不同 scope 各自是一格；
    - 每個應掃的 handler 要有可達入口、S 視窗非空，各入口注入數等於分母；分母寫入全量輸出；
    - 5 個 handler 的本體只有一個 `_record_interrupt(...)` 登記敘述，登記後沒有行邊界，視窗天生為空。這 5 個列在 `_HSCAN_NO_WINDOW`，每列附理由，並以 AST 形狀雙向核對（本體恰一個登記敘述 ⇔ 已登錄於本表或延後處理表）；其餘 24 個視窗必須非空；
    - 驅動迴圈的 except 本體也只有一個登記敘述，但處理延到下一輪 try 開頭的 `if caught:` 區塊，實際有視窗（第 18 輪，R18-03）。它列在 `_HSCAN_DEFERRED`：視窗從驅動 handler 登記第一個中斷起，到下一輪呼叫下一個階段（`secure_output()`／`main_flow()`／`common_exit()`）或 `break` 為止，停止行本身計入；AST 核對 handler 本體為單一登記敘述、`if caught:` 為 try 本體第一個敘述且唯一、各終點敘述恰好一個。入口以「第一個中斷打在會逸出到驅動迴圈的行」實際執行求得；全量模式只在全 PASS 情境納入巢狀階段函式的入口候選（每個候選要一次完整追蹤執行），其他情境只用驅動層的鍵。直接測試另守住共同出口逸出一次、兩次仍有報告，第三次停止重入並重拋第一個中斷，以及 SECURED 後中斷落在延後處理仍有報告；
    - 返回型 handler 的呼叫端延續視窗（第 19 輪，R19-01）：handler 吞掉第一個中斷後正常返回呼叫端時，視窗不在 handler frame 返回時結束，而在直接呼叫端延續到停止點，停止行本身計入。
      - 以 AST 求得的返回型 handler 只有 `guard` 與 `_call_dependency` 兩個，登錄在 `_HSCAN_CALLER_WINDOW`。
      - 停止點以 AST 求得，取先到者：呼叫端下一個 `exit_done.add(...)`、下一個受保護呼叫（`guard`；`_call_dependency` 另含 `dependency` 包裝），或呼叫端 frame 返回。
      - 登錄表核對：未登錄、缺理由、缺停止形狀、停止呼叫不存在或不唯一、沒有呼叫點，或新增未登錄的返回型 handler，都會紅。
      - 這個視窗是驗證手段。重入路徑不重複提交事件，主要由「重入路徑稽核」的原則性修正保證。
    - `_HSCAN_UNREACHABLE` 也以 AST 核對。
  - S 先到的路徑（第 17 輪，A-21）：產品依 K／S 分支的位置，分支本體只做純值選擇（條件運算式的臂是常數或名稱；敘述分支只對區域名稱賦值；呼叫只限 `isinstance` 與只讀的值函式）。S 先到時多走的敘述只改區域值，中斷落在其中等同落在分支後第一個共同敘述之前。AST 守門 `test_r17_a21_product_ks_branches_only_select_values` 守住這個性質。
    - 分支辨識以資料流為準（第 18 輪，R18-01）：例外來源是非一般例外型別的 `except ... as NAME`、註記含 `BaseException` 的參數與變數，以及經賦值、屬性、下標、呼叫結果導出的區域名稱；凡分支（`if`／`elif`／`while`／條件運算式／`match`／`and`、`or` 短路／推導式的 `if`／`except KeyboardInterrupt`）的判斷式讀到例外來源，一律視為 K／S 分支。例外：`isinstance(x, Exception)` 與只含一般例外型別的 `isinstance`、與 None 的 `is` 比較、來源名稱本身的真值、作為登記或入冊原語的引數。只讀的值函式（`_safe_type_name`、`_harness_code`、`_exception_label`、`_diagnostic_message`、`_system_exit_code`）與登記原語各有登錄表，以 AST 核對沒有狀態寫入。理由：舊守門只認 `KeyboardInterrupt`／`SystemExit` 名稱，以 `hasattr(exc, "code")` 區分 S 的分支不會被檢查。
      - 來源補三類（第 19 輪，R19-02）：
        - 入冊原語（`_emit_exception`／`_emit_candidate`／`_emit_observation`）回傳的事件列。只讀 `["seq"]`、`["attempt"]` 與 `.get("seq")` 的豁免，形狀限定為常數字串下標；
        - journal 的中斷屬性 `interrupts`、`first_interrupt`、`non_general`、`first_non_general`，以 AST 核對屬性存在；
        - 事件列的 `exception_type` 讀取。
      - 例外再加兩條：
        - 兩個物件之間的 `is`／`is not` identity 比較，包括元素只是 identity 比較的推導式；
        - `first_interrupt`、`first_non_general` 兩個唯讀 property 登錄為值函式。
      - 判別式規則與資料流並行，不看來源：判斷式的任何運算元用到下列判別式時，一律視為 K／S 分支：
        - `hasattr(x, "code")`、`getattr(x, "code", …)`；
        - `type(x)`，含比較與 `.__name__`；
        - `_system_exit_code(…)`；
        - 既有的型別名稱。
      - 不列為來源（記入 s3.md 第 19 輪的 ledger）：
        - 一般依賴回傳值追蹤：列入會讓產品 133 個判定分支命中；
        - 事件列的 `verdict`、`reason_code` 讀取：列入會讓 31 個命中。
        - 理由：兩者是 reducer 與收尾判定的正常輸入，列為來源等於把整個判定邏輯當成 K／S 分支，不合 A-21 的原意。
      - 驗收：審查者的三個產品變異（sink 回傳值、journal 屬性、依賴回傳值以判別式區分 K／S）都讓 A-21 守門變紅。
    - S 先到的雙注入（第 18 輪，R18-01）：handler 掃描的第一個中斷可為 K 或 S，S 先到的入口與視窗以 S 先到的記錄另行求得，入口與視窗規則與 K 先到相同；快速模式有 S 先到的固定子集。全量模式的分片單位是「（handler 索引，第一個中斷種類）」序列，涵蓋斷言對 K、S 各自適用；S 先到不可達的 handler 列 `_HSCAN_S_UNREACHABLE`（目前為空）。
- **不變式**：每格只檢查下列 10 條，不寫逐格預期。
  1. 不得正常返回；
  2. 重拋的是最早的原物件：單注入是注入的物件，雙注入是第一個 K；
  3. 已核實的 FAIL 不得以非 FAIL 出現在報告或回傳值中；沒有報告時，`run_ab` 必須拋出例外（2026-12-03 裁決）。第 17 輪（A-12）起，已核實 FAIL 的觀察涵蓋實際發生的每一輪與每一側；
  4. 同一來源沒有重複的 FAIL 事件。第 17 輪（A-13）起，已提交事件與報告事件以事件物件 identity 加完整來源鍵配對；
  5. `ab-report.json` 存在時完整且有 verdict。第 17 輪（A-14）起，核對 verdict 值域、必要欄位與型別；可解析但不完整的報告也算違反；
  6. 以例外結束而磁碟上是 PASS 時，注入必須在報告 rename 之後（已知限制二）。雙注入以第一個（被重拋的）中斷的取樣判斷，不以兩次取樣的 OR 累積（第 18 輪，R18-06）。第 17 輪（A-15）起，rename 時點以 atomic write 內實際 `os.replace` 成功為準（測試側包裝，不改 jsonio）；
  7. `fresh_instance` 建立的每個 instance，結束時都已呼叫過 `cleanup_instance`（I9）；
  8. 輸出目錄 SECURED 之後，除非兩次報告嘗試都失敗，否則一定要有報告嘗試（I3；2026-12-04 第 13 輪）。
     - 何時 SECURED 由掃描器獨立觀察，不讀產品旗標（第 14 輪，R14-01）；
     - 觀察改用 `sys.monitoring` 的 `PY_RETURN` 事件，注入之後 trace 被停用時仍能觀察（第 15 輪，R15-02）；
     - 監測生命週期（第 16 輪，R16-02、R16-05）：
       - 單注入（兩格並存）：
         - 真實路徑：`test_r15_02_single_scan_observes_safety_proved_after_chmod_interrupt`，在真實 `secure_output` 的 chmod 前注入 K。這條路徑只存在於 POSIX；非 POSIX 上不略過，改為斷言該注入點不存在；
         - 觀察能力：`test_r15_02_single_scan_observes_safety_proved_after_lstat_interrupt`，以跨平台的 `lstat` 受控探針，證明掃描器在各平台都觀察得到注入後才成立的安全證明；
       - 雙注入：`test_r16_05_monitoring_observes_proof_after_last_injection`，事前沒有可沿用的真值，安全證明在最後一次注入之後才成立；真實 handler 路徑無法產生這個順序，因此採受控探針；
       - 監測工具不可用或 ID 用盡時明確 skip，標示「證據不足」；
     - 安全真值（第 17 輪，A-09）：兩項獨立事實同時成立才算 SECURED，不讀產品的區域變數或旗標：
       - `sys.monitoring` 的 INSTRUCTION 事件觀察到證明敘述（`output_secured = (...)`，以 AST 定位）自己的儲存指令。INSTRUCTION 在指令執行前觸發、同一指令的 line 事件先於它，所以觀察到時值已算完、儲存必定發生。不得改用下一條指令或其他多路徑匯合點；
       - 測試側在注入當下自行 `lstat`：本次建立的目錄 identity（建立時獨立記下的 dev、inode）、是目錄、不是 symlink；POSIX 上 owner 為目前 euid、mode 恰為 0700；
       - 注入之後才成立的證明（例如 chmod 前注入、產品照設計繼續證明）與注入當下的實體檢查配對，仍算 SECURED；
       - 「注入時應已看到證明」由記錄階段每個鍵的觀察值推導，不比較行號；應看到卻沒看到，回報「證據不足：安全條件敘述未觀察」；雙注入以第一個注入點的記錄值為準；
       - 拒絕路徑（第 18 輪）：記錄階段是完整、無注入的一次執行。若在記錄階段沒有觀察到 `secure_output` 的返回指令，這個情境的 `secure_output` 走的就是拒絕路徑，例如 `unsafe-out-dir`：條件算出 False、目錄被移除、重拋。這時該情境的所有鍵都不要求「注入時應已看到證明」與實體檢查。
         - 依據是獨立的返回指令觀察，不讀產品的 `output_secured`。
         - 這個放寬只讓「不要求證明」成立；SECURED 仍只由證明加實體檢查判定。
         - 理由：第 18 輪送審前的全量掃描在驅動 handler 的延後視窗回報 6 格 A09。這幾格的證明敘述有執行，但值為 False，目錄也已移除，實體檢查必然失敗，所以是誤報。
         - 對照：變異 `r18-l5-a09-false-claim`（證明成立、目錄已安全之後，把 `output_secured` 錯設為 False）仍被抓到。
       - CPython 3.12：同一個 code object 同時開 INSTRUCTION 與 PY_RETURN 時，行程內第一次執行收不到 INSTRUCTION 事件。`secure_output` 因此只開 INSTRUCTION，返回改觀察 `RETURN_VALUE`／`RETURN_CONST` 指令；
     - 每格以與產品狀態無關的 PY_RETURN 心跳確認監測仍在交付事件，沒收到就判「證據不足：監測失效」（A-10）。工具 ID 在設定失敗時逐項回滾並明確 FAIL（A-32）；
     - 掃描器以字串讀取的產品名稱（qualname、區域變數、屬性、mapping 鍵）全部登錄在 `_SCAN_SEAM_REGISTRY`，以 AST 核對存在，缺少就 FAIL（A-34）。報告嘗試的歸屬讀共同出口的 `report_attempt`，只用來判斷注入落在第幾次嘗試，名稱同樣登錄；
     - 報告嘗試的失敗（第 17 輪，A-16）：該次嘗試的組裝、序列化、投影、寫入任一階段有例外逸出，即為失敗（與產品報告迴圈的規則一致）；由測試側包住 `_event_scope` 獨立觀察，注入落在嘗試內也算。只有第 1、2 次都記為失敗，才適用本條的例外；有嘗試、沒有失敗紀錄又沒有報告（例如靜默略過寫入），仍是違反；
  9. 每個外部依賴的呼叫次數不超過規定上限，只有裁決允許的重試可以例外（2026-12-04 第 13 輪）。
     - 上限表以資料形式放在測試檔中，每列註明依據；
     - 涵蓋直接呼叫的模組函式；
     - 上限鍵含側、輪、attempt；
     - 每列有超限的負向樣本；
     - 守門測試確保每個被呼叫的依賴都在表中（第 14 輪，R14-02）；
     - 下限（第 15 輪，R15-01）：三組返回語意的依賴被中斷、且沒有觀察到返回時，必須恰好補做一次，否則回報 `9:未補做`；
       - 補做被中斷（第 19 輪，依第 15 輪裁決第 3 項）：雙注入時，第二個中斷在補做進入依賴之前到達，屬「補做也被中斷」。
         - 判定看事實，不看位置：注入次數大於 1，且依賴呼叫紀錄沒有該 attempt。
         - 列冊、結束時間主來源、fallback 三點此時不回 `9:未補做`，改驗衍生結果：
           - 列冊有 `run.output_inventory_incomplete`；
           - 主來源降級到 fallback；
           - fallback 退回開始時間。
         - 衍生結果缺失時，回報 `9:補做被中斷但衍生結果缺失`。
         - 其餘點（例如 `side.cleanup`）照舊回報 `9:未補做`。
     - 第 16 輪（R16-03）起，掃描器對每一次 attempt 獨立記錄是否被中斷、值是否已保存，下限對外層與依賴內的入口一體適用。負向格 `test_r16_03_scan_flags_missing_cleanup_retry_from_dependency_interior` 從真實掃描入口停用 cleanup 補做；
  10. 注入時已保存的 cleanup／列冊違規，不得在報告中消失（第 16 輪，R16-01）。
     - 第 17 輪（R17-01）起，每次注入都從呼叫堆疊與 run state 收集全部已保存違規，雙注入兩次取樣取聯集；沒有報告時逐筆回報；
     - 第 17 輪（A-17）起，報告中必須恰好有一筆 point、round、side、attempt、kind（value）、verdict、reason_code 都相符的事件，且報告內容（列冊的 `files`、側別的 `cleanup_violations`）與保存值相同。
- **取樣與證據不足**（第 17 輪，A-11、A-18、A-19、A-29、A-33）：
  - 雙注入每次注入都取樣，旗標以 OR 累積（A-11）；
  - 注入發生在 run state 建立之後，state、journal 或依賴呼叫紀錄的捕捉缺失，判「證據不足」（A-18）；
  - 記錄階段每個情境明列預期出口，其他例外（含測試自身的 AssertionError）直接 FAIL（A-19）；
  - 全量的 K、S 鍵集必須非空，實際注入格數等於分母（A-29）；
  - 不變式 9 下限用的外層呼叫文字錨點登錄，須在指定函式內恰好命中一次（A-33）。
- **情境契約**（第 17 輪，A-25）：`_SCAN_SCENARIO_CONTRACT` 獨立列出七個情境的名稱與「刺激必須產生的事實」（對記錄階段 journal 的判斷式），與 `_SCAN_SCENARIOS` 一一對應；每個情境以真實執行檢查刺激確實產生該事實，刪情境或刺激失效都會紅。
- **反向樣本的獨立性**（第 17 輪，A-26、A-27）：每條規則各有只違反它自己的反向樣本與單點停用變異，矩陣見實作者報告 26.5。不變式 3 的另外兩個子句（回傳值不是 FAIL、沒有報告卻沒有拋出）必然同時違反不變式 1 或 2，做不出只違反自己的樣本，與報告子句共用停用變異。
- **不變式的反向敏感度**：`test_r13_07_scan_violations_is_sensitive_to_each_invariant` 對 10 條不變式各構造一個違反樣本，斷言掃描器回報對應的違反。不變式 9 的上限與補做下限各有獨立樣本，互不掩護：下限樣本為 `test_r16_i9_scan_lower_bound_has_independent_negative_sample`（第 16 輪補強）；變異把第 7、8、9 條的判斷改成 `if False:` 時會變紅。
- **不變式 3 的寫法**：情境「報告第 1 次寫入失敗」中，K 落在第 2 次、也就是最後一次報告嘗試內的 239 格，沒有報告、`run_ab` 拋出 K。這依不變式 3 合格，理由有三：
  - 與既有裁決「報告最多兩次嘗試」一致，也與上方總表 #11 一致；
  - 配合已知限制二的規則（PASS 證據須同時有 PASS 報告與正常返回），沒有報告就不可能被當成 PASS；
  - 不採「被打斷就再試」：第 3 次一樣可能被打斷，窗口只是往後移。
- **排除清單**：`_SCAN_EXCLUSIONS`。
  - 只能排除違反不變式、且屬已知限制一～三的行，以內容定位，不用行號。
  - 第 17 輪（A-22）起，每列綁定「不變式代碼、已知限制、事件前提」，只濾掉代碼相符且前提成立的那一條違反，同格其他違反照樣 FAIL。
  - 對應表（擁有者 2026-12-06 核准收緊版）：

    | 已知限制 | 可排除的不變式（`_SCAN_LIMIT_INVARIANTS`） | 可搭配的前提（`_SCAN_LIMIT_PREMISES`） |
    |---|---|---|
    | 已知限制一 | 無（不開放用表豁免） | 無 |
    | 已知限制二 | 3、6 | `report_renamed_before_injection`（報告已 rename，取第一次注入的樣本） |
    | 已知限制三 | 5 | `tmp_residue_present`（暫存檔殘留） |

    - 已知限制一：將來若要排除它的不變式 2 或 3，逐案由編排者裁決，不得以表列開放。
    - 前提綁定到特定限制：格式核對拒絕「限制與前提不相配」的列。原有的「已核實 FAIL」前提不再綁定任何限制，已移除。
  - 目前是空的。
  - `test_r12_scan_exclusions_are_registered_and_current` 守住清單：每列須屬已知限制一～三、有理由、不重複，且仍對應到真實存在的行。
- **執行分層**：
  - 固定子集每次都跑：`test_r12_scan_whole_path_fixed_subset`、`test_r12b_handler_scan_fixed_subset`。
  - 全量設定環境變數 `SERIALWRAP_AB_FULL_SCAN=1` 才跑：`test_r12_scan_whole_path_full`、`test_r12b_handler_scan_full`。skip 理由是「全量掃描需設定 SERIALWRAP_AB_FULL_SCAN=1」。
  - slow marker 正式化記在 s3.md 待辦。
  - 全量在送審前與開 PR 前的最終 HEAD 各跑一次。
- **全量結果**：
  - 第 21 輪（協調者的送審前完整驗證，2026-12-10～11）：
    - verify-r26（`40216421`）：`saved-return-violation` 全量 3 格判斷器誤報（(a) 收得過緊，見上），其餘情境與 handler 10 片 0 違反；
    - verify-r27（`a3828e0d`）：7 個情境與 handler 10 片全部 0 違反（`saved-return-violation` 由 3 降為 0）；整檔 2043 passed、8 skipped；contracts＋markers 170 passed；policy 綠；變異 153 個全紅，4 道基線各 1712 passed、0 失敗。
  - 第 20 輪（協調者在 `0d96db3b` 上的送審前完整驗證，2026-12-09～10）：單注入 16446 格（K 13707、S 2739），違反 0，排除 0。
    - 各情境 K／S 格數：全 PASS 1942／388；單側產品 FAIL 2020／404；比較區 safety FAIL 2036／407；依賴拋 G 2082／416；cleanup 失敗 1926／385；報告第 1 次寫入失敗 2319／463；列冊與 cleanup 第一次返回違規後恢復 1382／276。
    - 雙注入 handler：29957 格，分 10 片，違反 0。
    - 變異：152 個全部變紅；四個行程的未變異基準皆 0 失敗。
    - 整檔 `tests/test_stage3_ab_runner.py`：1891 passed、8 skipped，525 秒。
    - 紅燈：verify-r24 在 `5184f220` 上，全量 `cleanup-failure` 找到 19 個判斷器誤報（side.cleanup 呼叫 2 次、上限 1 次）。驗證補正 `0d96db3b` 依編排者 12-10 修訂的 D2 放寬窗口消除了這些誤報。新判斷器在修前產品 `4fd0d3a3` 的同一情境上：1899／379 格，0 違反。
  - 以下為第 19 輪的結果。
  - 依據：協調者在 `4fd0d3a3` 上的送審前完整驗證（2026-12-07）。三個情境行程、十個 handler 分片與四個變異行程並行，掃描牆鐘約 38 分鐘。
  - 單注入：16226 格（K 13525、S 2701），違反 0，排除 0。各情境 K／S 格數：
    - 全 PASS：1914／382；
    - 單側產品 FAIL：1992／398；
    - 比較區 safety FAIL：2008／401；
    - 依賴拋 G：2054／410；
    - cleanup 失敗：1899／379；
    - 報告第 1 次寫入失敗：2291／458；
    - 列冊與 cleanup 第一次返回違規後恢復：1367／273。
  - 雙注入 handler：29957 格（K 先到 13884、S 先到 16073；分 10 片），K 先到、S 先到各 30 個 handler 全部涵蓋，違反 0。
    - 其中 823 格的第二個中斷落在已知限制五的行，以弱化條件判定，正向斷言全部成立。
    - 返回型 handler（`guard`、`_call_dependency`）的視窗含呼叫端延續段。
    - 分母依「入口以情境、行計；第一入口與全 PASS 入口全視窗，其餘入口各抽 2 格」；驅動迴圈的延後視窗另含全 PASS 情境的巢狀階段函式入口。
    - 各 handler 的候選數、入口數、視窗大小、實際注入數與已知限制五的格數，寫在全量輸出。
  - 變異：140 個全部變紅；四個行程的未變異基準皆 0 失敗。
  - 整檔 `tests/test_stage3_ab_runner.py`：1766 passed、8 skipped（全量掃描格），477 秒。
  - 歷次紅燈：
    - 掃描在 `29c4ef9e` 上找到 421 格違反（實作者報告 16.7）；
    - 雙注入在 `53c7b171` 上找到驅動迴圈 except 本體的違反（17.2）；
    - 在 `ac8433a4` 上，固定子集以不變式 8 抓到 SECURED 後未嘗試報告（18.8）；
    - 在 `41cd904f` 上，三組外層 guard 補做格與注入後的不變式 8 觀察格，共 8 格紅（20）；
    - 在 `8453a23c` 上，第 16 輪紅燈測試 11 格紅：保存值被補做覆寫、純度判定、cleanup 逐行 I9 等（21）；
    - 在 `5874074f` 上，全量掃描 `saved-return-violation` 情境找到 21 格不變式 10 違反（入冊被中斷時已保存的列冊違規消失）；補強測試的 K、S 兩格紅（22）；
    - 在 `041f114f` 上（第 17 輪 A 批），全量掃描 all-pass 回報 14 格：其中 `add_side` 兩格是產品缺口（側別登錄兩個敘述，K 落在中間時兩次報告組裝都失敗），其餘 12 格是新觀察機制的誤判，已修（24.2～24.3）；
    - 在 `06d5ae1c` 上，全量掃描 `saved-return-violation` 回報 12 格不變式 10 違反：收尾段重入重發同一筆 cleanup 事件，已修（24.9）；
    - 在 `a5b7f141` 上（送審前完整驗證），雙注入 handler 全量掃描回報 1 格不變式 6 違反：result_reduce 的 handler 入冊被第二個中斷打斷後，fallback 以缺少中斷的 journal 重算，全 PASS 情境寫出 PASS 報告（R17-V1）。產品已修，並把全 PASS 入口改為全視窗（27）。
    - 在 `3d33333f` 上（送審前完整驗證），含驅動 handler 的兩片雙注入全量掃描回報兩類違反：
      - 第二個中斷落在驅動迴圈的回邊或迴圈自己的 `break` 而逸出 `run_ab`，每片約 412 格。裁決為已知限制五，掃描器改以弱化條件判定；
      - `unsafe-out-dir` 拒絕路徑 6 格 A09 誤報，掃描器已修。
      - 修正後第一次重跑，另找到每片 4 格與已知限制二重疊：第一次注入當下報告已 rename。以同一個前提放行（29）。
- **審查的收斂條件**：
  - 第 18 輪起（s3.md 第 17 輪第 5 項）：封閉清單外的掃描器驗收力 finding，必須附一個會被漏掉的產品變異（對 `tools/stage3/ab_runner.py` 的最小改動，造成設計或裁決明文禁止的違規，且差分選集與相關掃描都沒有回報），才列 Medium；否則列 Low，記入 low-backlog。產品行為錯誤照舊分級。清單內各列若修正不完整，照常分級。
  - 時窗類 finding 若位於掃描範圍內，要先說明為什麼兩種掃描都沒抓到：情境缺、不變式缺，或排除清單過寬。
  - 位元組碼粒度的時窗歸已知限制四，不計入結論。只有在該時窗內出現下列情況才照常分級：
    - 最終為 PASS；
    - `run_ab` 正常返回；
    - 有報告卻看不到中斷紀錄。
  - 已知限制五（驅動迴圈最外層的回邊與離開點）的分級與已知限制四相同：只有在這些行出現下列情況才照常分級：
    - 最終為 PASS（第一個中斷注入當下報告已 rename 的例外除外）；
    - `run_ab` 正常返回；
    - 有報告卻看不到中斷紀錄；
    - 重拋的不是注入的第二個物件。
  - 第 20 輪起（s3.md 第 19 輪）：
    - 有 High，或有產品行為錯誤的 Medium（報告內容錯、PASS 誤判、該有的報告或事件遺失或重複、instance 未收尾），照修再審；
    - 只剩掃描器或守門完整性類的 Medium，而審查者拿不出「現行差分選集與全量掃描都抓不到的產品變異」時，不再開修正輪。這類 finding 記進 s3.md 的 ledger，在 T6-2「K／S 延後送達」評估時一併處理，T6-1 進 PR 準備。
  - 第 21 輪沿用同一條件（s3.md 第 20 輪第 9 項），另列為必查：
    - cleanup 上限檢查的重試放寬，只在 12-10 修訂的窗口成立：較早那次外部 cleanup 以一般例外結束，而且之後、下一次呼叫之前有 K／S 類注入。不是一般性放寬，一般例外類注入不算；窗口與修前產品等價；
    - 零中斷下兩個一般失敗時，段落第三次執行沒有重複副作用，各外部依賴的實際呼叫次數不超過各自上限。
  - 第 22 輪沿用同一條件（s3.md 第 21 輪第 8 項），必查：
    - 情況表每列都有固定格，且在修前與修後兩版產品上結果相同；
    - MW 為紅；
    - 判斷器收緊後沒有在別處產生新誤報；
    - CI 跑這個檔的 Python 版本，以及方案 D 的格在該版本是執行還是 skip；
    - (a) 與 I9 補做下限共用 `return_attempts`，返回值保存窗口的上下限一致。
  - 若第 22 輪再出現同一窗口的 Medium，停下來，不開第 4 次修訂，改談是否由產品側提供明確事實。返回值保存窗口同樣適用：再出 Medium 就改談由產品側記錄「返回值已保存」。

**重入路徑稽核（第 19 輪，R19-01；封閉稽核）：**

- 背景：重入路徑上重複提交事件已出現三次：列冊觀察事件、收尾段 cleanup／release／tree，以及第 19 輪的 `record_inventory`。依擁有者「同一條規則的另一條路徑出現就停止點修」，改做封閉稽核與原則性修正。
- 重入路徑：
  - ① 共同出口重新進入，最多兩次；
  - ② guard 接住中斷後返回，呼叫端繼續或重做，含 `retry_if` 重試；
  - ③ 報告重試，即第 2 次嘗試；
  - ④ 依賴返回語意的補做：列冊、結束時間、finish_owned 各段重做一次、collect_findings 兩次嘗試。
- 範圍：`ab_runner.py` 全部提交原語（`_emit_*`、`journal.emit`、`abort`、登記與補登）與 `notes` 寫入的呼叫點，以 AST 列出，共 155 個，逐點分類：

  | 類 | 判斷方式 | 點數 |
  |---|---|---|
  | A | journal 唯一提交點，含 registered_sources、`_journal_count` | 15 |
  | B | 已保存值或旗標，例如已進入旗標、`phase`、attempts | 11 |
  | G | journal 狀態推導：`seal_incomplete_rounds` 在任何非一般例外入冊後必已 `stop_run`，重做直接返回 | 1 |
  | D | 第 19 輪新增 journal 判斷（`_event_committed`：point、kind、attempt、cause_seq）：`record_inventory` 的 value 事件與兩處 derived 事件、`record_inventory_incomplete` 的 derived 事件 | 4 |
  | E | 只重複追加 note，不改；報告端的去重由第 20 輪 D4 補上（`_build_report` 的 `_unique`，不同來源的同類診斷文字各帶來源），第 19 輪時這個前提並不成立（R20-02） | 14 |
  | F | 以 attempt 或例外物件為鍵，每次嘗試或每個例外各一筆，是設計如此 | 42 |
  | C | 不在重入路徑上：`secure_output`、`main_flow`、`_compare_round`、`_run_side` 本體等 | 63 |
  | P | 提交原語本身 | 5 |

- 結論：沒有判斷、而重做會重複提交事件的點只有 D 類 4 個，修前都會重複，已改成由 journal 推導（R12-01 的原則）。沒有中斷時，journal 中必沒有同一鍵的事件，行為不變。
- 驗證：
  - D 類每點都有直接測試：`test_r19_01_*`，含 K→S、S→K、多次中斷與全 PASS 對照；
  - D 類每點都有還原修正的變異：`r19-01-inventory-*`，皆紅；
  - A、B、G、F 類沿用既有格：`test_r15_redo_*`、`test_r16_*`、`test_r17_a17_*` 的收尾段重入、`test_r18_03_*` 的共同出口重入、`multi_event_cells`。
- 新增提交點或重入路徑時，必須補進本表並歸類。
- **第 20 輪（R20-05）起，逐點表在測試檔 `_R20_POINT_AUDIT`，以 AST 雙向核對**：新增未登錄的提交點、note 或外部收尾效果會紅；表列對不到點、類別不合法也會紅。
  - 範圍加上外部收尾效果（`dut_state.cleanup_instance`、`jsonio.atomic_write_text`、`output.rmdir()`），歸 X 類。重入路徑加上 ⑤ `finish_owned` 段落放棄、⑥ 補做被中斷。
  - 點數以表為準，共 188 點：提交原語 156、notes 29、外部收尾 3。各類：A 25、B 12、C 71、D 5、E 13、F 50、G 1、P 8、X 3（第 21 輪 R21-02：`_collect_findings` 那則 note 每側只寫一次，由 F 改歸 C）。
  - 與第 20 輪審查者計得的 157 點同類點數相同；本表另多 31 點（`dependency(` 包裝呼叫 14、`guard(` 8、`_register_side_findings`、`_record_diff_safety`、`_register_t7_rows` 各 2、外部收尾 3）。上表的 155 點當時沒有留下逐點清單，與 157 點之間差的 2 點無法對到點。
  - E 類逐點核對：run 層級的 note 經 `_build_report` 的 `_unique`，側別的 note 經 `_SideProgress.result` 的 `_unique`。報告 notes 重複由判斷器不變式 10 檢查。

**例外處理稽核表（2026-12-03 第 12 輪收斂措施，守 R12-02 這一類）：**

- `ab_runner.py` 中會吞掉一般例外的處理段，以 AST 列出，共 43 個。包括 `except Exception`、tuple 與指名類別、`except BaseException`、finally 內的流程控制等。
- 每段分類為下列其中一種：
  - 入冊事件；
  - 重拋；
  - 轉換後拋出；
  - 刻意忽略：附理由，並以測試證明忽略後不會讓 FAIL 變成 PASS（`test_r12_audit_ignored_handler_never_turns_fail_into_pass`）。
- 表放在測試檔中作為資料，以「函式名、捕捉的型別、處理段第一個敘述的原文」定位。
- `test_r12_audit_exception_handler_table_matches_source` 守住這張表：新增處理段沒進表，或表中項目找不到對應處理段，都會變紅。

### 3.7 out_dir 的安全提交界線（R8-03）

- `UNALLOCATED → ALLOCATED → SECURED`；mkdir 以 0700 建立後立刻確認路徑為非 symlink 目錄、是本次建立的同一個目錄、POSIX owner 為目前 euid、mode 恰為 0700。此時才允許 context 或報告寫入。既有威脅模型不因本稿擴大為抵抗同 uid 對抗者，不要求全面改用 dirfd；Windows 沿既有平台政策，不冒稱 0700 等於 Windows ACL。[C6:15；D]
- chmod 失敗但獨立 lstat/stat 證明目錄本來就是上述安全狀態：進 SECURED，保留 chmod G 的 `INFRA_ERROR/SUITE_INFRA_ERROR`（或 K/S 型別候選），不跑側別，寫診斷報告。chmod 失敗不等於權限必然不安全，也不等於必然安全。[D；CE:4、I:3；待 Q2]
- 無法證明安全（mode、owner、型別不合或查驗再失敗）：不寫任何內容、不尋找未經指定的替代路徑、不跑命令；一般錯誤以帶「無安全報告位置」與原始錯誤的 `HarnessError(MANIFEST_INVALID)` 拒絕，若已觀察 K/S 則仍重拋第一個原物件。只可盡力移除**本次建立、仍為同一身分的空目錄**，不遞迴刪除。查驗與清除若又遇 K/S，仍保留其順序。[D；C6:15，與 I:3/13 的例外需 §7 修訂]
- mkdir 本身失敗、無本次成功建立的目錄：維持前置拒絕，不把已存在目錄拿來寫報告；所有 G/K/S 在此都有明確無報告出口。若先前目錄已安全確認，任何後續 chmod／metadata 失敗不能退回「尚未建立」以逃離收尾。[P1、I:2；D]

## 4. 判定與原因碼演算法

### 4.1 明確採用的 I5／I5b 語意

I5（`8f9997b5`）「勝出等級最早事件」若逐字套在已收集的 `(FAIL,None)`，後來 abort 永遠不能提供 reason，與 P58「reason_code 為該 abort 碼」衝突。v2 I5b 是協調者草稿，尤其比較器錯誤的 FAIL reason 未經 plan 明定。本文**保留 P58 與 T7 combine 行為，提議修改編排者 I5，新增 I5b**，不以實作暗改任一條。[P58、P7F 與 I:5 衝突；D；§11 Q1]

1. 非 FAIL：所有候選用 `(VERDICT_PRECEDENCE.index(verdict), seq)` 最小者，reason 原樣取該事件，None 也不跳過。[I:4/5、P8；D（實作鍵）]
2. FAIL：所有 FAIL 事件照同一鍵選 witness；因輪次依序執行，這就是最早具有可信 FAIL 的輪（L-09）。reason 只從該輪事件推導：先取該輪最早 `round_abort` 的碼；沒有 abort 才取最早一般比較器錯誤的 `COMPARATOR_ERROR`；兩者皆無則取該輪 T7 combine 的 reason（正常 FAIL 為 None），尚未跑到 combine 的單側可信 FAIL 為 None。[P8、P58、P7F；比較器 reason 與明確順序為 D]
3. 收集 G（包含重試成功）、run 列冊、最終結果投影、報告重試都是獨立候選，影響 verdict 但不進 FAIL 輪的 reason selector。輪內 K/S 包含收集重試中的中斷，則屬 round_abort；它們在較晚釋放失敗之前發生時，FAIL reason 保留該中斷碼。[P58、CE:3/5、I:14；此完整 I5b 分界為 D]
4. 所有輪都須有可信 `RoundCompleted(PASS)` 且無非 PASS 候選才可 PASS。空事件集、未完成輪、遺漏比較完成事實不能預設 PASS；主流程結束時若發現未解釋的不完整，明記 `derived run_incomplete → INFRA_ERROR/SUITE_INFRA_ERROR`，不得在 reducer 內偷偷加候選。[I:6、P4/P8；D]

### 4.2 參考偽碼（每個判斷的出處）

```python
def reduce_events(events, planned_orders):
    candidates = [e for e in events if e.candidate is not None]  # I4；D
    winner = min(candidates, key=lambda e: (rank[e.candidate.verdict], e.seq),
                 default=None)                               # I4/I5、P8；D
    if winner is None:                                       # I6；D
        raise ValueError('缺少判定事件')  # D；由有界收尾捕捉、emit 投影失敗
        # 正常路徑在 seal_main 已 emit run_incomplete，不可無事件製造 INFRA。
    if winner.candidate.verdict != 'FAIL':                    # 修訂 I5；D
        if winner.candidate.verdict == 'PASS':                # I6、P4/P8
            assert all_planned_rounds_completed_pass(events, planned_orders)
        return Decision(winner.candidate.verdict,
                        winner.candidate.reason_code, winner.seq, winner.seq)

    r = winner.round                                         # P8 L-09；I7/I8；D
    assert r is not None                                     # FAIL 僅可信輪觀測，D
    first_abort = min_seq(events, round=r, reason_use='round_abort')
    if first_abort is not None:                              # P58、CE3；D I5b
        return Decision('FAIL', abort_reason(first_abort), winner.seq, first_abort.seq)
    first_cmp = min_seq(events, round=r, reason_use='round_comparator')
    if first_cmp is not None:                                # P6 verdict；D reason 明文
        return Decision('FAIL', 'HARNESS_COMPARATOR_ERROR', winner.seq, first_cmp.seq)
    combined = min_seq(events, round=r, reason_use='round_combine', verdict='FAIL')
    if combined is not None:                                 # P7/P7F；D I5b
        return Decision('FAIL', combined.candidate.reason_code, winner.seq, combined.seq)
    return Decision('FAIL', None, winner.seq, winner.seq)      # P7F 單側 FAIL；D I5b
```

`round_abort` 要有明確原因：正常側別 abort 用事件的 side_abort_code；比較區 K/S 或返回邊界的非一般例外用其型別碼。不是取該輪最後一次 SideResult，不是取所有 INFRA 的第一碼。[P58、CE:3；D]

```python
def emit_exception(point, exc, scope, attempt):
    if isinstance(exc, KeyboardInterrupt):                   # CE3、CE7
        c, stop = ('ABORTED', 'HARNESS_ABORTED'), 'stop_run'
    elif not isinstance(exc, Exception):                     # CE3、CE7
        c, stop = ('INFRA_ERROR', 'HARNESS_SUITE_INFRA_ERROR'), 'stop_run'
    else:                                                    # CE7；§3 接點表，D
        c, stop = general_exception_rule(point, exc)
    e = emit_new_seq(..., candidate=c, exception_ref=exc,
                     reason_use=reason_use_for(point, exc), stop=stop)
    # round/side 來自 call context，不從現有摘要推測；D
    latch_stop(e)                                            # I10/I11；D
    return e
```

只在 `emit_exception` 處分類型別，不再用 `pending_interrupt`／`fatal_exception` 多路儲存。普通 wrapper 吞掉的例外不是 T6 可觀測事件；例如 proc 逾時回 CmdResult、suite 捕捉 G 後回 INFRA，T6 只記真正拿到的結果。不能從 notes 倒造不存在的先發 G。[CE:3/7；D（觀測邊界），§10]

### 4.3 為什麼可推廣到任意事件數

定義資訊狀態 `S(E)` 為：候選依 event-id 的集合、各輪 abort 集合、各輪 comparator／combine 事件集合、來源以既有 source key 的集合、非一般例外依 event-id 的集合、完成輪集合及停止 latch。合併 `S(E1) ⊔ S(E2)` 是各集合聯集、latch 做 OR；同一 event-id 必須有相同不可變內容。候選最小值、各輪 first-abort 最小值、first-non-general 最小值都從此集合取 seq。[D；I:4/5/8/12/15]

聯集具**交換、結合、冪等**性與空集合單位元；`min(A∪B)=min(min(A),min(B))`。因此 reducer 的輸入分區、遍歷順序或重複讀取同一事件不影響結果；歸納到任意有限事件數成立。最嚴重 verdict 只會維持或升高，已保全來源不會因 join 遺失；停止 OR 一旦成立不會清除。[D；I:8/10/11]

這裡的「順序無關」是**保留 seq 後，計算遍歷順序無關**；若實際發生順序反轉，seq 跟著反轉，同級 reason 本來就可能不同。新的事件發生時必須配新 seq；重試兩次同一例外物件不是冪等重播。[D；I:5/14]

只合併 `(verdict,reason)` 不足構成這個資訊格：FAIL 後新增該輪 abort，verdict 不變但依 P58 reason 合法改變；只保存先前 `(FAIL,None)` 無法做到。必須保留 witness round、各輪最早 abort／comparator、原始 combine 及例外序號。**不宣稱 reason 對時間前綴單調**；不變的是已觀測事件與同級最早 witness。[D；P58、P8]

此證明保證 reducer，不保證 emitter 沒漏記、停止路徑沒跳過或報告重試沒重用舊 decision。因此仍須 §8 的「前置候選→輪投影→收尾」「收集重試兩次→清理」及其他三事件整合格。[D；CE:7，R8-02]

## 5. `run_ab` 控制流程

```python
def run_ab(...):
    # 出口 A：未取得 manifest；任何失敗原物件原樣傳遞，不重讀。CE1/I1
    m = ab_manifest.load_manifest(..., repo_root=root, trusted_pair_map=trusted_pair_map)
    # 出口 B：既存／repo 內／不能取得安全新目錄。I2；§3.7 D 提案
    secured, pre_events = allocate_and_secure_out_dir(...)
    state = RunState(events=pre_events, ...)
    try:
        capture_started_at_and_base_env(state)
        copy_context_with_explicit_outcome(state)
        if m.layer in ('l2', 'l3'):
            emit_layer_block(state)                          # C6:1
        elif not state.stop_run:
            check_harness_identity(state)                   # CB:1/C6:10
            if identity_allowed(state) and not state.stop_run:
                observe_boot_ticks(state)                   # CE2；G 仍可作前置診斷
                if not state.stop_run:
                    freeze_revision_and_check_global_inputs(state)
                    observe_global_trees_if_frozen_valid(state)
                if not execution_blocked(state):
                    resolve_probe(state)
                    for r, order in planned_orders(m):       # P4；第 2 輪 B→A
                        if execution_blocked(state): break
                        begin_round(state, r, order)
                        try:
                            for label in order:
                                if execution_blocked(state): break
                                run_owned_side(state, r, label)
                                # 返回邊界也受外層保護，仍用 state 中進度。I8/I9
                            if not execution_blocked(state):
                                compare_round(state, r)       # G 結束該輪，下一輪續行
                        except BaseException as exc:
                            observe_round_boundary_error_once(state, exc)
                        finally:
                            close_round_as_projection(state, r)
    except BaseException as exc:
        observe_main_boundary_error_once(state, exc)
    finally:
        # 出口 C：安全位置建立後唯一收尾。CE4/I3
        finish_any_owned_side_once(state)                    # I9；不重做已嘗試步驟
        seal_main_or_emit_unexplained_incomplete(state)      # I6；不預設 PASS
        inventory_once_and_record_all_gaps(state)            # CE4；不以 K 互斥 INFRA
        try:
            decision = _final_result(state.events, ...)      # 主投影只呼叫一次
        except BaseException as exc:
            emit_projection_error(state, exc)                # run_only
            decision = None                                 # 不用任何摘要當 fallback
        write_report_at_most_two_attempts(state, decision)
    # 出口 D：報告成功。有非一般例外，重拋 min_seq 原物件；否則 return result。
    # 出口 E：報告兩次失敗。有非一般例外，仍重拋第一物件；否則 RuntimeError。
```

**驅動迴圈（2026-12-03 第 12 輪，R12-03；取代上方偽碼的外層結構，各段內容不變）**

- `run_ab` 在建立 journal 後，先初始化所有跨階段狀態，再由驅動迴圈依階段呼叫 `secure_output` → `main_flow` → `common_exit`，三者都在同一個 `try` 內。
- except 本體只有一個敘述：登記原物件並暫存。其餘處理不在 except 本體內：
  - 預安全階段逸出：離開迴圈後，原始中斷清單不空就重拋最早的原物件，否則照原樣傳出（有意拋出的 `HarnessError`）；
  - 主流程逸出：在下一輪的 try 內以 `run.unhandled` 入冊，轉進共同出口；
  - 共同出口逸出：在下一輪的 try 內以 `run.common_exit` 入冊，重新進入。
- 共同出口各段以完成標記續做：
  - 重新進入時跳過已完成的段落；
  - 帶外部呼叫的段落以保存的結果判斷是否完成，已觀察到返回的外部呼叫不重做（2026-12-04 第 13 輪，R13-04）；返回與保存之間的位元組碼時窗屬已知限制四；
  - 附件列冊與結束時間（主來源、fallback）採「返回」語意（第 14 輪）：包裝沒有觀察到返回就被 K／S 打斷時補做一次，補做事件 `attempt=2`，見 §3.9「三組外部呼叫的返回語意」；
  - 純本地、可重做的段落在段落完成與標記之間被打斷時會重做，重做不改變結果；
  - 收尾段重入時，事件是否已發出以 journal 的唯一提交點判斷，不以「已記錄」旗標判斷（第 17 輪；比照第 16 輪對列冊的規則）。適用 cleanup 結果、release 結果、tree 核對；同段的 abort code 本來就冪等，側別 note 只補到已提交事件數那麼多則；
  - 側別登錄只有一個狀態變更：側別順序由 `sides` 的插入順序決定，不另存順序清單（第 17 輪）；
  - 重新進入最多兩次，報告嘗試的計數跨重新進入續算，仍最多兩次。
- 出口 D、E 不變。

- `run_owned_side` 一進入便把進度放在 run 擁有的表。先側前驗證、fresh、clean、suite 回傳事件、identity 完成事件、單側收集，再於 finally 逐步 snapshot／verifier／cleanup／post-tree；每步保護並即時 emit。suite INFRA 雖已阻擋下一側，仍容許本側已產出資料的身分驗證與收集，以保全其中可信 FAIL。[P51～P58、CE:3、I:7/8/9；D]
- 普通 abort 不允許下一側／比較，但仍做**當側**的必要本地證據保全。K/S 之後只允許只讀收集的剩餘重試、T4 probe、T5 cleanup、本地 tree／inventory／報告，禁止任何新的 run/spawn/git/CLI 呼叫；不重新執行 suite，不為補報告呼叫 `verify_frozen`。l1.5 收尾不需要外部命令。[CE:3、I:10/11/14；D]
- `compare_round` 保存每步已取得的 diff／可信來源；某步 G/H 產生 comparator event 並結束該輪比較，不設全 run stop。某步 K/S 立即 stop_run。無 abort 的一般 FAIL、BASELINE_INVALID 或比較器 G/H 後，manifest 既定複驗照跑。[P4/P6/P7、C6:9、I:16；D]
- 報告兩次嘗試包含結束時間、結果投影 fallback、投影物件建構、build、dumps、atomic_write。若 `_final_result` 主投影失敗，先補記原始中斷清單中尚未入冊者（R17-V1），再用**另一個極小的、同一事件規則的 reducer**重放 journal；不再呼叫該失敗接點，因此維持 R7-04 的 `calls == 1`。fallback 若也失敗即算該次報告失敗，第二次從 events 再算；不得無限重試。[CE:4、I:14；D，R7-04]
- 第二次嘗試重算勝出結果與完整報告；第一筆報告錯誤已入 events。即使 atomic write 的替身在真正 replace **之後**才拋出，該次仍視為失敗並計入兩次上限；第二次也失敗時磁碟可能已有前次報告，但不得宣稱它包含最新所有事件或成功回傳 PASS。`AbRunResult` 在 atomic write 之前建好，成功後只做 return 或 raise 已保存的原物件；沒有「成功寫報告後再呼叫可失敗投影器」的空窗。兩次失敗的 RuntimeError 包含全部事件診斷；原物件重拋不變型別、args 或 SystemExit.code。[CE:3/4、I:12/13；D]
- 若收尾又發生 K、S 或一般錯誤，各自加入同一 events；不以「已經有 interrupt」忽略後來 INFRA，也不讓後來 S 取代較早 K 的重拋優先權。必要附件列冊可以不完整，報告必須如實列子集與診斷。[CE:3/4/5、I:4/12；D]

## 6. 與現行程式的差異與遷移步驟

### 6.1 函式處置

| 現行位置／函式 | 處置與理由 | 出處 |
|---|---|---|
| `run_ab`（約 119～671） | 重寫為 §5；刪 `initial_reason`、`candidate_results`、`active_round` 驅動的重造摘要候選及各種 outer except 建假輪。固定 context 保留。 | D；R8-01、CE:4/6 |
| `_run_side`（約 674～1040） | 重寫為 run 擁有 SideProgress 與逐步 emit；移除 collect 回呼、多次側別快照決定候選。既有前幾個位置參數可保留供測試 wrapper，回傳形狀若保留 tuple，其 exception 僅為 journal 投影。 | D；I:7/8/9/10 |
| `_NonGeneralEvents`、`catch_collected_events` | 刪除；重試內就能寫共用 event，不把中斷晚到返回時才入冊。 | D；R6-01、R7-02 |
| `_collect_findings` | 重寫：每次失敗立即 emit、2 次有界、來源以身分狀態分類、保全與停止分開。 | D；I:7/8/14 |
| `_final_result`／`_merge_verdict_results` | 前者成單一 journal 投影接點；後者移除或只允許帶 seq 的候選 join。移除 `merge_known_candidates` 另一套摘要演算法。 | D；R8-01、§4 證明 |
| `_collect_diff_product_failures`、`_append_finding`、`_has_product_failure` | 來源驗證仍呼叫 T7；去重鍵保留。轉為 emit finding／投影集合，`_has_product_failure` 不再用來造 `FAIL,current_reason`。 | C6:3/4、P7F；D |
| `_required_output_paths`／`_output_files` | 保留正規檔、symlink、hash 與排序防線；改回傳具體 gaps，由呼叫層 emit；required 由進度表判定，不靠 suite 回傳是否完成。 | CE:4、I:9；D |
| `_build_report`／`_side_report`／`_round_report` | 保留既有 JSON 鍵及命名、身分 SHA／tree、version=null；改吃已凍結投影，不建立判定候選。必要時新增事件追查欄位。 | C6:4/5/12、P9；D |
| `_harness_identity`、`_harness_is_allowed`、`_identity_report` | 保留；`_safe_harness_identity` 改成顯式記錄 G，不讓錯誤只有一個被更新的摘要。 | CB:1、C6:10；D |
| `_initial_reason`、`_suite_error_code`、`_tool_revision` | 保留分類與對外值；suite status 一取得就用 code；tool revision=None 與 helper 本身拋錯分開。 | C6:6/8、P2、CE:7；D |
| `_timestamp`、`_file_digest`、格式轉換／release report helper | 保留正常契約；明列 fallback 與可拋出邊界；不拿時間當事件序。 | D；§3.2／3.5 |
| `ab_manifest`、`dut_state`、`release_check`、`suites`、`ab_diff.diff_l15`、`ab_verdict.combine`、`jsonio` | T6-1 本次不改它們的產品判定；仍以模組屬性呼叫。必要 fake 修正限測試。跨模組不可觀測的中斷另列 Q6。 | P7F、Task 6 L-06、C6:1/3；D |

### 6.2 一次完成的遷移

1. 編排者先定案 §7／§11，尤其 I5b 與安全目錄例外；擁有者可推翻，不把本稿當已生效 plan。[CE:8、D]
2. 先建立 §8 的純參考 oracle、事件／停止規格表與 §9 既有測試保護清單。補 R8 原反例及精確 reason 斷言，建立新模型的紅燈證據。[O113 A1、CE:7；D]
3. 修 §10 fake 的隔離／注入時刻及形狀；保留真正 frozen／coverage／source identity 路徑作整合對照，不能所有矩陣都靠 no-op 驗證。[C6:2、CBstart happy path、D]
4. 一次重寫 journal、side state machine、round 比較、停止 latch、兩次報告出口及安全目錄邊界。此為同一完整實作單元；不得先只補 R8-01、下一輪再補其他接點。[CE:8；D]
5. 做「所有可失敗呼叫→例外／回傳事件→停止→投影」稽核；禁止任何可變摘要作候選來源。確認每個事件候選帶 seq、每次嘗試立即記、每個已取得 instance 都有有界收尾。[I:3～15；D]
6. 先指定檔名測 runner／diff／verdict／相關 fake、suite、release 測試，再交獨立審查。依本次操作限制不得全套 pytest／Docker／Windows runner；產品實作者正式 phase 的 repo policy、契約檢查與 CI 責任不因此取消。本設計階段未執行這些產品驗證。[使用者限制；CE:7；D]

## 7. plan 條文修改

以下均為建議原文，可直接供編排者採納。修改 plan 原文的 P58／P6 補充仍列 §11 Q1，不偽稱只是 I5 的編輯修正。

### M1：I5 與新增 I5b（衝突：編排者 I5 vs plan 原文 P58）

**改前（I5，`8f9997b5`）**：「最終 reason_code 取勝出 verdict 等級中最早發生的事件。」

**改後**：「非 FAIL 的最終 reason_code，取勝出 verdict 等級中全域發生序號最早的事件。FAIL 的勝出輪與 reason_code 依 I5b；側別及輪摘要不得作為另行排序的候選。」

**新增 I5b**：「最終為 FAIL 時，先取最早有已成立 FAIL 的輪。該輪若有 abort（含非一般例外），reason_code 為該輪最早 abort 事件的碼；無 abort 但比較區有一般例外時為 HARNESS_COMPARATOR_ERROR；其餘為該輪 combine 的 reason（FAIL 時為 null），只有單側已成立 FAIL 而未到 combine 時亦為 null。一般單側收集錯誤與 run 收尾錯誤不改該 FAIL 輪 reason；每個錯誤仍各自產生候選、保存診斷。較晚輪及收尾不改較早勝出 FAIL 輪的 reason。」

出處：I5 修改屬編排者定案可再修；I5b(1) 保留 P58、(2) 為本設計新增、(3) 保留 P7F。待 Q1。

### M2：第 8 步 L-09（將事件選擇與輪投影分開）

**改前**：「最終 verdict：所有輪 PASS 才 PASS；否則依 VERDICT_PRECEDENCE 取最嚴重者（FAIL 不被 INFRA 遮蔽）。最終 reason_code 取 verdict 最嚴重的那一輪；同級時取最早的一輪（L-09）。同一輪內同級的多個候選，取最早發生的事件。」

**改後**：「最終 verdict 由各輪及 run 層全部事件候選依 VERDICT_PRECEDENCE 決定。所有計畫輪完整比較並 PASS、且沒有非 PASS 候選時才 PASS。非 FAIL 同級取全域序號最早事件的 reason_code；因各輪循序執行，輪間同級仍取較早輪。FAIL 依 I5b 取最早成立 FAIL 輪及其原因。RoundResult 及 SideResult 是事件投影，不再加入候選。」

出處：P8（plan 原文）與 CE:6（編排者輪內延伸），本設計明確化／修改，待 Q1；不讓後輪 PASS 抵銷早輪 FAIL（O113 A5）。

### M3：第 5.8 步 abort 的 reason 範圍

**改前**：「……最終 verdict 為 FAIL、reason_code 為該 abort 碼、notes 加 aborted after product failure；否則 verdict INFRA_ERROR。」

**改後**：「……本輪 verdict 為 FAIL；本輪 reason_code 為本輪發生序號最早的 abort 事件碼，notes 加 aborted after product failure。若本輪沒有已成立 FAIL，其候選與其他輪／run 事件照全域規則合併，非 FAIL 的最終原因不以側別首個 abort 摘要覆蓋較早同級事件。全域 FAIL 的最早輪選擇依 I5b。每個側別 abort_code 仍保留該側第一個 abort 碼。」

出處：P58 為 plan 原文，CE:5/6 為編排者定案；此補充需要 Q1 定案。

### M4：第 6 步比較器錯誤與 FAIL

**改前**：「比較器拋 HarnessError 且本輪沒有已成立 FAIL → 本輪 INFRA_ERROR、HARNESS_COMPARATOR_ERROR；有已成立 FAIL → 本輪仍為 FAIL。兩種情況都把比較器錯誤文字記入本輪 notes。」

**改後**：「比較區任一步拋一般 Exception（含 HarnessError），立即產生 INFRA_ERROR／HARNESS_COMPARATOR_ERROR 事件；若本輪已有已成立 FAIL，本輪仍為 FAIL，無 abort 時本輪 reason_code 為 HARNESS_COMPARATOR_ERROR（I5b）。兩種情況均保留比較器錯誤與缺案診斷。此一般錯誤只結束本輪比較，不停止預定複驗；非一般例外依第 5.9 步停止及重拋。」

出處：P6 為 plan 原文；一般 Exception 完整對應、FAIL reason 與續行明文為 D，待 Q1／Q4。不改 T7 combine 的 `(FAIL,None)`。

### M5：事件→候選與 v2 §2.4 的替代條文

**改前（plan 值事件）**：「suite status 為 INFRA_ERROR 或不支援的值 → INFRA_ERROR／suite 回報的碼或 HARNESS_SUITE_INFRA_ERROR」。現行實作卻於清理後才記；v2 §2.4 另寫「verify_clean、suites.run_side（suite 未寫出 endpoints，釋放無法確認）」屬結果確認類。

**改後**：「suite status 的事件於取得 SuiteRun 並驗明 status 時立即記錄，不延至釋放或清理後。非一般例外只先產生型別候選；其他 fail-closed 候選依實際未確認事實另行產生。suite 被打斷時，先檢查真實磁碟 endpoints，再依 snapshot／release／cleanup／tree 及附件列冊的實際結果判定，不按接點名稱推定缺檔。snapshot 失敗而未取得 PreStopSnapshot 時，不呼叫 verify_released，合成 released=False 並繼續 cleanup。所有合成事件使用新序號並連結觸發事件。」

出處：CE:7 值事件表、P56、CB:3、C6:7；v2 非正式分類由 D 替換。新增候選時點沒有授權摘要插隊（CE:6）。

### M6：I3、I13 與第 1 步安全目錄邊界

**改前 I3**：「out_dir 一旦建立，ab-report.json 必定寫出。唯一例外：報告組裝、序列化、寫入連續兩次失敗。」

**改後 I3**：「本次建立的 out_dir 一旦確認為安全報告位置，後續必走共同收尾並寫出 ab-report.json；唯一事後例外為報告兩次嘗試皆失敗。mkdir 已成功但無法確認目錄型別、身分、owner 或 POSIX 0700 權限時，視為未取得安全報告位置，不在該處寫任何內容，保留拒絕診斷。chmod 失敗而獨立查驗證明仍符合安全要求時，須進共同收尾記錄該失敗，不可直接無報告退出。」

**改前 I13**：「一般例外不會穿出 run_ab，只有三種情況例外：I1、I2，以及報告兩次都失敗且沒有非一般例外時拋的帶診斷 RuntimeError。」

**改後 I13**：「一般例外只可於 I1、I2、未取得安全新報告位置（含 mkdir 失敗或成功後安全性無法確認）的前置拒絕，及報告兩次皆失敗且無非一般例外時向外拋出。安全位置確認後的其他一般例外一律記候選並收尾。」

**第 1 步新增**：「mkdir／chmod／安全查驗分開處理，安全確認前不得寫入 context、報告或原始附件；詳細規則依 I3。無安全報告位置時不自動另選 out_dir，也不得以寫入不安全位置滿足報告要求。」

出處：C6:15 與 I3／CE:4 的矛盾由 D 提案解決，待 Q2；不聲稱擁有者原本已授權此例外。

### M7：停止與續行補充

**改前**：I10／I11／I16 分別規定 abort 停、非一般例外停、一般 FAIL 照跑；對一般 collect／比較錯誤沒有完整的可達路徑表。

**改後（追加，不刪原條文）**：「停止與 verdict 為獨立維度。一般 collect 錯誤每次產生 run 候選、最多兩次純讀取嘗試；沒有 abort／非一般例外時繼續後續側別、比較與複驗。一般比較錯誤結束當輪比較但不取消預定複驗。前置一般 boot/context 錯誤可繼續安全的全域診斷但不啟動側別；任何非一般例外後不允許 git 等外部命令。所有仍可達的後續事件均納入事件矩陣。」

出處：I10/11/14/16、CE:2/3；續行細節為 D，待 Q4。

### M8：Task 6 Step 1 範例同步（A1）

**改前（`test_b_rc1_without_product_evidence_is_infra` 的 plan 範例）**：

```python
assert res.reason_code == ("HARNESS_RELEASE_UNCONFIRMED" if release_unknown else "HARNESS_SUITE_INFRA_ERROR")
```

**改後**：

```python
assert res.reason_code == "HARNESS_SUITE_INFRA_ERROR"
```

verdict 仍為 INFRA_ERROR、product_failures 仍空；release_unknown=True 時 release false 的候選與診斷仍存在，只是不能蓋過先取得的 suite status 事件。出處：Task 6 Step 1 **plan 原文範例**與 CE:6/7 的同級最早事件；本設計 D 時點明確化，隨 Q3 一起定案，不能只改 pytest 而留下 plan 範例互相矛盾。

## 8. 測試策略

### 8.1 純參考 oracle 可行，但要拆成兩個責任

採用測試側獨立的 `expected_decision(spec_events, planned_orders)`，輸入宣告式的**預期事件序列**，輸出精確 `(verdict, reason_code)`、winner/reason seq、first-non-general 與 stop 狀態。它用排序與集合直接寫 §4 規則，不 import production reducer、mapping、projection helper，也不拿產品實際 event 清單當唯一真相。[D；CE:7]

另有 emitter 驗證：以接點×型別×前置證據規格宣告應出現的事件、candidate、cause、序號相對關係與停止；和產品 journal 逐一比對。否則 production 漏一個 release false 事件，oracle 讀同一份漏記事件仍會通過。[D；R8-01/02]

oracle 自身以小型固定金標驗證：五級各一、不同同級原因互換序、None 不略過、FAIL→abort／比較錯誤、收尾不改 FAIL reason、A baseline 不製造產品 FAIL、不同輪同級及最早例外物件。再窮舉有限 alphabet 的長度 0～4、所有遍歷排列／二分及三分括號：不變 seq 下 union／min 相同，stop 不回復、來源不消失。FAIL reason 的金標獨立手寫，不從 production 表產生。可加破壞性 mutation（逆 seq、刪 synthetic、忽略 retry 第一錯、摘要當 seed）確認測試會紅；不需要新增外部 property-test 套件。[D；§4 性質證明]

### 8.2 單一事件的完整登錄

採 stable id：`<round>-<side>-<point>-<G|H|K|S|V>-<proof_state>-<endpoint_state>-<attempt>`。不要再以「F 基底」概括 B 驗身分前的來源；明寫 `b-fail-files-unverified` 與 `b-fail-established`。每個可達單事件格都斷言**精確 verdict 與 reason_code**，包括 report、RoundResult／SideResult 所屬語意，不能只寫不為 PASS。[CE:7、I:7；D]

最低接點清單（每項 G/K/S；有 H 原碼差異與 V 結果再分支）：

- 前置：load、out_dir resolve／mkdir／chmod／安全查驗、run started timestamp、env snapshot、context copy、harness identity、boot ticks、tool revision、default probe、global frozen、global bundle 與 runtime（A/B）。
- 每側：side started timestamp、frozen、pre bundle/runtime、fresh、verify_clean、suite entry／真命令中途／suite 返回 status、identity、verified／unverified collect 的兩次嘗試、pre-release 快照發布、release_match_paths、snapshot、verifier、cleanup、post bundle/runtime、side finished timestamp、side 最後發布、run_side 返回邊界。
- 比較：required_cases、registered、case_changes、diff_l15、collect_product_failures、combine、輪投影。
- 收尾：required_paths、inventory、final decision／AbRunResult 投影、finished timestamp、build、dumps、atomic write。報告第一錯成功重試、兩錯無報告出口分開。

這涵蓋 v2 原 33 列，新增其漏列的 runtime 全域／側前、record_side、側前開始時間、run 開始／結束時間與輪投影。若內部函式被移除，以明確等價 checkpoint 取代，不能刪該情境。`capture_pre_stop`／`safety_tokens` 因 l1.5 不呼叫免測，另斷言呼叫次數零。[D；CE:7、C6:1/11]

N（無 FAIL）對全部可達接點完整展開。F（B 已成立 FAIL）覆蓋其後收集、所有 release／cleanup／post-tree、返回、比較與收尾；驗證前的格保留未驗證來源檢查。Sf（已成立安全 FAIL）至少每種故障處理 helper 各取 K/S/G、所有不同來源分類分支；A、B 各一個真實 invariant 檔。直接 monkeypatch 安全 token 僅證明傳遞，不能代替來源驗證。[I:7/8、P7F；D]

suite 中斷最小證據分支必須有：入口無 endpoints；真 run_side 命令 K/S 後 finally 寫 endpoints；endpoints malformed；endpoints 寫入失敗；有效 snapshot→verifier false；snapshot 失敗→verifier **零次**；endpoints 先可用後列冊前遺失。各自從預期實際事件算結果。[P56、CB:3、CE:7；D]

### 8.3 雙事件（覆蓋先後，並尊重可達性）

| 情境／建議新測試 id | 必要刺激與精確判定 | 出處 |
|---|---|---|
| `r8-clock-g-then-frozen-v` | boot RuntimeError→required case missing；無側別，最終 `INFRA_ERROR/RELEASE_UNCONFIRMED`，兩事件皆入冊 | R8-01(1)、CE:2/6 |
| `r8-collect-g-recovered-then-release-v` | A collect G→retry success→release false；最終 `INFRA_ERROR/COMPARATOR_ERROR`，側別 abort_code=RELEASE_UNCONFIRMED，B 不啟動 | R8-01(2)、I:5/14 |
| G→V、V→G | 不同原因的前置診斷／當側收尾；每個方向至少一個合法接點鏈；如 frozen V 後 inventory G，不能強迫 frozen V 後進 suite | R8-02、I:5；D |
| G→G | collect A 一錯重試成功→collect B G；或 boot G→global frozen G；最早同級原因勝 | R8-02、I:5/14 |
| V→V（不同原因） | suite INFRA→release false，另 release false→post-tree drift；逆原因可用 suite code／後續值對調，不能逆轉真接點順序 | CE:6/7、R8-02；D |
| K→S、S→K、K→K' | suite／snapshot／verifier／cleanup／inventory／report 各種不同捕捉區邊界；第一物件原樣重拋，verdict 照全部事件 | CE:3/4/5、R7-02 |
| G→K、K→G、G→S、S→G | collect 及報告重試兩次；report 的第二次失敗無報告，仍精確核對事件與原物件 | I:12/14；D |
| K/S→V | 有 snapshot 的 collect 中斷→verifier false；snapshot 中斷→cleanup violations；post-tree 漂移；F／N 各一 | CE:5、R7-01 |
| V→K/S | identity violations→未驗證 collect 中斷；suite INFRA→cleanup 中斷；不升格未驗證 FAIL | I:7/10/11，R8-02；D |
| collect G 後繼續 | retry success→另一側 suite／比較／複驗再故障；逐一斷言到達，不准只測收尾 | R8-02、I:14/16；D |
| 比較 G 後繼續 | r1 comparison G→r2-B 正常／G／K/S；manifest reverify 預定照跑 | P4、P6、R8-02；D |

同一個物理流程不能任意反轉因果。對不可達的逆序，記錄其禁止理由（例如 snapshot 失敗後沒有 verifier）；對任意排序的 reducer 證明則使用帶固定 seq 的純事件資料。兩者不能互相冒充。[D；I:9/10/11]

### 8.4 三事件的必要代表格

1. **前置候選→輪投影→收尾**：保留 boot G→frozen V→inventory G（三個候選，沒有開始輪，rounds=[]）；另 collect G 成功恢復→正常輪投影→report G（三個階段），確保正常輪摘要不是插隊候選。[R8-02、R8-01；D]
2. **收集兩次重試→清理**：collect G1→G2→cleanup V；最終首個 COMPARATOR_ERROR；K→G→cleanup V 最終 RELEASE_UNCONFIRMED 但重拋 K；G→S→cleanup V 最終較早 G 的 COMPARATOR_ERROR 但重拋 S。F 同輪對照採 I5b。[R8-02、I:5/12/14；D]
3. **FAIL→K→release/cleanup V**：verdict FAIL、reason ABORTED、source 不遺失；反向以 suite INFRA→verified FAIL→K 驗最早 abort。[P58、CE:3/5；D]
4. **K→inventory G→report S**：最終 INFRA/SUITE_INFRA_ERROR，重拋最早 K；F 既有勝出輪對照為 FAIL 且 reason 不受收尾改變。[CE:3/4；D]
5. **r1 FAIL→r2-B K→r2 cleanup V**：最終 FAIL，reason 仍來自 r1；r2-A 不啟動。r1 PASS 對照依 r2 事件精確判定。[P8、I:8/11；D]

前三事件測試目的在 emitter／控制流整合，不是取代 §4 的數學論證。[D]

### 8.5 第二輪不對稱的最低集合

兩種第一輪基底（PASS、已成立 FAIL），各在 r2-B **及 r2-A** 注入側前（未建實例）、suite 入口與真命令中途、收集重試、release／cleanup、返回邊界；比較區另驗 r2 一般錯誤與 K/S。每類 G/K/S 至少共享 helper 的代表格，與第一輪逐接點矩陣共同驗證相同分派；若實作仍有 round==2 或 label 特殊分支，該分支逐接點展開，不得宣稱等價而略過。[CE:7、R8-02；D]

同級 reason 專測：r1 collect G（恢復，完成輪）→r2 release V，最終取 r1 COMPARATOR_ERROR；r1 comparison G→r2 comparison G，取 r1；r1 PASS→r2-B FAIL→r2-A abort，FAIL reason 取 r2 最早 abort；r1 FAIL/None→r2 FAIL 且有 abort，全域仍 FAIL/None；r1 BASELINE_INVALID→r2 INFRA，保留 baseline；r1 PASS→r2 PASS 但 run 收尾 G，不得 PASS。[P8、I:5/6/16；D]

### 8.6 成本與縮減方式

現有 70 個測試函式展開為 252 items，gb10 歷次實測約 116 秒；本設計未重跑該檔。預估補齊接點、N 精確矩陣、suite 證據分支、雙／三事件與第二輪會新增約 220～320 個整合 items；沿舊每 item 約 0.45 秒推估約 215～260 秒。此為粗估，不是原生 Windows 證據。[既有 fix7/review-r8 數據；D]

把數千種 merge 排列留在純記憶體 oracle／reducer 測試；整合只覆蓋接點、前置狀態與控制流等價類。fake repo 既有 `l15_manifest` 已有模板快取，優化重點是**不可變模板＋每格隔離複製、每格新 runner/functest/probe/clock**，避免現行 module `AbEnv` 的 mutable calls／sources 累積。以內容 SHA 快取 YAML 解析仍回深複本；tree／required 值快取僅供明確的純控制流格，不用在 drift／frozen／身份實測格。[D；C6:2、CE:7]

先量測 `--durations` 的建 repo、load、解析及每格；若複製隔離及純 reducer 分層有效，目標約 150～210 秒，但不以刪格、改小 production 分母或放寬 reason 達標。原生 Windows 交允許的 CI 量測整體預算；Linux 秒數不能換算為 Windows PASS。[D；O113 A7、CE:7]

## 9. 既有測試對照

### 9.1 保護原則與唯一既有數值斷言修改

本節以 HEAD 的 70 個 `test_*` 函式逐支登錄（252 items）。`維持` 表示**所有既有斷言**維持，不只是表內摘要；`補精確` 是在原斷言之外新增精確 reason／事件／停止驗證。沒有列出的既有斷言，一律維持原預期；不得以「依設計」改動，也不得以刪除或換掉刺激逃避。[使用者硬性要求；CE:7；D]

| 修改編號 | 測試／格 | 改前斷言 | 改後斷言 | 理由與出處 |
|---|---|---|---|---|
| A1 | `test_b_rc1_without_product_evidence_is_infra[True]`，原檔約 177 行 | `res.reason_code == 'HARNESS_RELEASE_UNCONFIRMED'` | `res.reason_code == 'HARNESS_SUITE_INFRA_ERROR'`；verdict 仍 INFRA、product_failures 仍空 | suite 先回 INFRA（rc=1、逐案 PASS；可能同含 leaked daemon unknown），其值事件當下就已成立。之後 verifier false 是較晚同級事件。原實作刻意等 cleanup 後才記 suite，違反 I5。來源：CE:6/7、I:5；§3.3 的 D 時點明文。另補該側 abort_code 同為 SUITE_INFRA_ERROR 的斷言。 |

**除了 A1，不預先授權任何既有數值斷言改動。** 以下矩陣的弱斷言應加強；v2 表不是自動採納的 expected 值，尤其 suite K 依磁碟狀態分支。若實作後還有既有斷言衝突，先提出精確測試名、刺激、前後值與規則出處，再由編排者處理；不能默認新增例外。[D；使用者硬性要求]

### 9.2 一般／單點測試逐支表

表內代碼仍省略 HARNESS_；id 無自訂名稱時以參數值樣式表示，覆蓋該函式所有展開格。

| # | 測試函式名與參數化範圍 | 既有契約／處置 | 出處 |
|---|---|---|---|
| 01 | `test_happy_path_order` | 維持：PASS、A 全部先於 B、env daemon 正確；補 reason=None | P4/P7/P8、C6:5 |
| 02 | `test_b_not_started_when_a_release_unconfirmed` | 維持：INFRA/RELEASE_UNCONFIRMED、只有 A、release false | P57/58、C6:9 |
| 03 | `test_both_sides_on_default_python_rejected` | 維持：INFRA/ARTIFACT_MISMATCH、B 不啟動 | P55、I:7/10 |
| 04 | `test_manifest_drift_runs_nothing` | 維持：INFRA/MANIFEST_DRIFT、無實例與產品命令 | P2、I:17 |
| 05 | `test_b_product_fail_survives_release_unknown` | 維持：FAIL/RELEASE_UNCONFIRMED、來源、aborted note；不要誤把 suite FAIL 當 suite INFRA | P58、P7F、I:8 |
| 06 | `test_b_rc1_without_product_evidence_is_infra[False\|True]` | False 維持 INFRA/SUITE_INFRA_ERROR；True 僅 A1 改碼；來源空均維持 | P7F、CE:6/7；A1 |
| 07 | `test_release_checked_even_when_suite_raises` | 維持：release 非空、INFRA；此 G 是 runner 層，真 adapter 捕捉後回 INFRA；補精確 suite 原因 | P55/56、CE:7 |
| 08 | `test_reverify_always_runs_second_round` | 維持：r1 FAIL 仍跑 r2、B→A 順序、兩輪 | P4、C6:9、I:16 |
| 09 | `test_reverify_requires_both_rounds_pass` | 維持：PASS→FAIL、全域 FAIL、r2 來源；補 reason=None | P8、O113 A5 |
| 10 | `test_reverify_rc1_without_product_evidence_is_infra` | 維持：INFRA、產品來源空；補 SUITE_INFRA_ERROR | P7F、CE:7 |
| 11 | `test_fail_not_masked_by_infra` | 維持：r1 FAIL、r2 INFRA/COMPARATOR_ERROR、來源與 notes；補全域 reason=None | P6/P8、I:8 |
| 12 | `test_same_round_fail_survives_comparator_and_suite_infra[missing_case\|comparator_error]` | 維持：兩格 FAIL、來源；missing_case 的 diff 與完整性診斷保留，因真 suite 已有產品 FAIL 所以 status=FAIL、不會觸發 status INFRA abort；比較錯誤格補 FAIL/COMPARATOR_ERROR | P6、P7F；I5b 提案 |
| 13 | `test_drift_between_sides_aborts_b` | 維持：MANIFEST_DRIFT、無 B；補 INFRA | P51、I:10 |
| 14 | `test_sideload_between_sides_aborts_b` | 維持：旁載 tree 漂移拒絕 B，真正 frozen 仍可通過（宣告範圍外檔案）；不可用快取取代 | P51、P9 R3-F2 |
| 15 | `test_trimmed_case_ids_refused` | 維持：INFRA/CASE_SET_INCOMPLETE、無 suite；真 coverage 路徑保留 | C6:2/8、O113 A7 |
| 16 | `test_stage3_nonlongrun_never_registers_longrun` | 維持：六入口零次、帳本／checkpoint 不開不建、bytes／工具樹不變、小分母僅 fake | C6:11、O113 A3 |
| 17 | `test_suite_rc_unknown_is_infra` | 維持：A suite.status INFRA、全域 INFRA；補 SUITE_INFRA_ERROR | P7F、CE:7 |
| 18 | `test_out_dir_exists_refused` | 維持：MANIFEST_INVALID、零命令 | P1、I:2 |
| 19 | `test_side_env_propagated` | 維持：PASS、side/round env 原值 | P1/P52、C6:6 |
| 20 | `test_report_records_identity` | 維持：所有 SHA／tree／revision／transport 欄位與實算相符 | P9、C6:5/6 |
| 21 | `test_keyboard_interrupt_still_releases` | 維持：ABORTED/ABORTED、release true、probe 路徑、無 B；`raise_on` 在 runner 而非 suite 入口 | P56/P59、CE:3；§3.6 |
| 22 | `test_root_harness_refused_before_any_side[euid0\|cap_sys_admin\|euid_unreadable\|capeff_unreadable]` | 維持：INFRA/RELEASE_UNCONFIRMED、零 runner、ticks、實例，身分報告欄位 | CB:1、C6:10 |
| 23 | `test_harness_identity_allowed_cases_run[posix_other_caps\|windows]` | 維持：PASS、checked 的平台差別 | P1 L-10、C6:10 |
| 24 | `test_not_before_taken_once_and_propagated[424242\|None]` | 維持：一次、每側 run_side/snapshot/probe 同值、報告原值 | CBstart 條件 1～4、P1 |
| 25 | `test_l2_l3_fail_closed_before_any_command[l2\|l3]` | 維持：INFRA/SUITE_INFRA_ERROR、零 runner/probe/identity/instance、notes | C6:1 |
| 26 | `test_out_dir_inside_repo_refused` | 維持：MANIFEST_INVALID、無輸出與命令；另加 symlink／`..` 格，不修改本格 | C6:15、I:2 |
| 27 | `test_out_dir_created_owner_only` | 維持：POSIX group/other bits=0；新增精確 0700、chmod 失敗安全／不安全格 | C6:15；§3.7 D |
| 28 | `test_release_harness_error_synthesizes_unreleased[snapshot_from_endpoints\|verify_released]` | 維持：INFRA/RELEASE_UNCONFIRMED、release.error、cleanup 空、無 B；補 snapshot 失敗不呼叫 verifier | C6:7、P56/57 |
| 29 | `test_verify_frozen_violation_classification[violations0…violations13-reason]` | 維持：14 列全部第一筆前綴分類、無側別；不可重排 violations | C6:8、P2 |
| 30 | `test_frozen_violation_between_sides_is_drift` | 維持：INFRA/MANIFEST_DRIFT，側別重驗不做全域分類 | P51、C6:8 |
| 31 | `test_tree_hash_error_before_sides_is_drift` | 維持：H ARTIFACT_MISMATCH 在全域 hash 轉 INFRA/MANIFEST_DRIFT、無 suite | P2 |
| 32 | `test_abort_stops_whole_run` | 維持：一輪、只有 A1、INFRA/RELEASE_UNCONFIRMED | C6:9、I:10 |
| 33 | `test_keyboard_interrupt_after_product_fail_stays_fail` | 維持：r1 FAIL 保留、r2-B 收尾；補全域 FAIL/None、r2-A 不啟動 | P8、I:8/11 |
| 34 | `test_comparison_interrupt_preserves_current_round_failures[product\|safety]` | 維持：全域及輪 FAIL、來源格式／安全 token；補精確 FAIL/ABORTED | P58/P59、P7F；I5b 提案 |
| 35 | `test_candidate_failure_requires_completed_identity_verification[identity-interrupted\|identity-verified]` | 維持：中斷 ABORTED 且只入 unverified；驗證完成 FAIL；補 reason ABORTED／None | I:7/8、P55 |
| 36 | `test_missing_executed_endpoints_is_infrastructure_error[no-existing-fail\|preserve-product-fail]` | 維持：snapshot 後刪檔，無 FAIL→INFRA/SUITE_INFRA_ERROR、有 FAIL→FAIL；files 不列缺檔；補 FAIL/None | CE:4、I:8 |
| 37 | `test_symlinked_required_context_is_infrastructure_error` | 維持：INFRA/SUITE_INFRA_ERROR、不列 symlink context | CE:4、I:6 |
| 38 | `test_required_attachment_hash_failure_is_infrastructure_error` | 維持：INFRA/SUITE_INFRA_ERROR、不列不可 hash context | CE:4、I:6 |
| 39 | `test_inventory_interrupt_writes_report_and_preserves_failures[product\|safety]` | 維持：報告／FAIL／來源／診斷；補 FAIL/None，重拋同物件 | CE:3/4、I:8/12 |
| 40 | `test_context_copy_interrupt_writes_infra_report_and_reraises` | 維持：INFRA/SUITE_INFRA_ERROR；因真必要 context 缺失；不能改成一律 ABORTED | CE:4、I:4 |
| 41 | `test_report_write_failure_is_diagnostic_and_never_returns_pass` | 維持：持續 OSError 後診斷 RuntimeError；補總嘗試恰 2 | CE:4、I:13/14 |
| 42 | `test_report_oserror_retries_and_writes_infra_candidate[infra-candidate\|existing-fail-wins]` | 維持：兩次、無 FAIL INFRA/SUITE_INFRA_ERROR、有 FAIL FAIL／來源；補 FAIL reason=None | CE:4、I:8/14 |
| 43 | `test_report_cleanup_interrupt_retries_and_reraises_same_object[{verified-product-fail\|verified-safety-violation\|no-fail}-{report-build\|atomic-write}]` | 維持全部 6 格 verdict、兩次、原物件、來源；補 FAIL/None 或 ABORTED/ABORTED | CE:3/4、I:12/14 |
| 44 | `test_report_cleanup_interrupt_merges_by_verdict_precedence[{preserve-infra\|preserve-baseline-invalid\|pass-becomes-aborted}-{report-build\|atomic-write}]` | 維持全部 6 格全域及輪的精確 verdict/reason；正常輪 PASS 保持 PASS，報告 K 只影響 run | P8、CE:4 |
| 45 | `test_report_cleanup_system_exit_preserves_baseline_invalid_and_reraises_same_object[report-build\|atomic-write]` | 維持：BASELINE_INVALID/BASELINE_INVALID、兩次、同 SE/code=42、baseline 來源 | P8、CE:3/4 |
| 46 | `test_report_cleanup_base_exception_retries_then_reraises_same_object[{system-exit\|custom-base-exception}-{report-build\|atomic-write}]` | 維持：同物件、兩次、SE code；兩次都失敗可無報告 | CE:3/4、I:12/14 |
| 47 | `test_main_base_exception_precedes_report_cleanup_exception[report-build\|atomic-write]` | 維持：主 SE(7) 優先、兩次 report 失敗不取代它 | CE:3/4、I:12 |
| 48 | `test_report_build_oserror_retries_and_is_diagnostic` | 維持：兩次失敗、含原診斷的 RuntimeError | CE:4、I:13/14 |
| 49 | `test_case_directory_lstat_failure_is_infra_and_preserves_product_fail` | 維持：無 FAIL 精確 INFRA/SUITE_INFRA_ERROR，有 FAIL 保留；補有 FAIL reason=None | CE:4、I:8 |
| 50 | `test_output_inventory_traversal_error_is_infrastructure_error` | 維持：INFRA/SUITE_INFRA_ERROR，即使已知檔案皆可讀 | CE:4 |
| 51 | `test_t7_difference_failure_is_recorded_in_top_level_product_failures` | 維持：逐案 PASS 但可信 call_count difference→FAIL，唯一來源帶 round/report_ref；補 reason=None | P7F、C6:4 |
| 52 | `test_tool_revision_taken_once_and_inputs_forwarded` | 維持：load/verify 同 trusted_pair_map 原物件、3 次 verify、固定 revision、1 次 HEAD | C6:6、P2 |
| 53 | `test_manifest_load_failure_is_reraised_before_output_or_commands[general\|keyboard-interrupt\|system-exit]` | 維持：同物件、只 load 一次、無 out／報告／runner | CE:1、I:1 |
| 54 | `test_manifest_load_harness_error_is_not_retried_if_second_read_would_succeed` | 維持：首次 H 同物件，只 load 一次，即使下次可成功 | CE:1 |
| 55 | `test_report_new_keys` | 維持：context 原檔 SHA/內容、files hash／相對路徑、not_before／identity、每側 round、instance_fresh 名稱、version=null/note | C6:5/12、P9 |
| 56 | `test_verdict_precedence` | 維持五級常數與次序 | P8 |
| 57 | `test_fixture_yaml_parse_cache_isolates_results` | 維持：深複本、str/bytes、失敗不快取、離開復原 | C6:2；D（fake 契約） |

### 9.3 例外矩陣與歷輪回歸逐支表

| # | 測試函式名與 id 範圍 | 既有斷言處置／新增精確檢查 | 出處 |
|---|---|---|---|
| 58 | `test_exception_exit_matrix_preserves_report_failures_and_cleanup[{keyboard-interrupt\|system-exit\|runtime-error}-<28-point-id>]` | 維持：注入真的發生、報告、相同例外/code、前驗身分不升格、後驗身分保留 FAIL、cleanup/釋放次數。將弱 verdict 檢查補精確 `(verdict,reason)`；預期從 §3／oracle 取得，不能把可能已失敗的磁碟 B 檔視為已成立 F。 | I:7/8/9/12、CE:7；D |
| 59 | `test_pre_identity_exception_exit_matrix_is_fail_closed[{runtime-error\|keyboard-interrupt\|system-exit}-{verify-frozen-global\|verify-frozen-a\|global-tree-hash\|b-side-pre-run-tree-hash\|side-finished-timestamp}]` | 維持：注入後 runner 零新增、預期已執行側別集合、產品／安全來源空、cleanup；補精確 reason。 | I:7/9/11、CE:7 |
| 60 | `test_non_general_exception_stops_all_later_sides_and_rounds[{keyboard-interrupt\|system-exit}-{first-round-a-suite-entry\|before-first-round-b\|reverify-round-b-suite-entry}]` | 維持全部 6 格呼叫數／側別／輪／原物件／cleanup；入口格不改成中途格。補 N 入口 K 為 INFRA/RELEASE_UNCONFIRMED（真缺 endpoints）、before-B K 為 ABORTED/ABORTED；S 無 F 為 INFRA/SUITE_INFRA_ERROR；r2 既有 r1 FAIL 的全域 reason=None。 | CE:3、I:8/11/12；§3.6 |
| 61 | `test_collect_findings_interrupt_on_first_or_retry_stops_before_b[unverified-a\|verified-a]` | 維持：同 K、無 B／後續命令／升格、保留未驗證來源、cleanup。補未驗證 A 為 INFRA/ARTIFACT_MISMATCH；已驗證 G→K 為 INFRA/COMPARATOR_ERROR。 | I:5/7/11/12/14、R6-01 |
| 62 | `test_unverified_collect_system_exit_is_reraised_and_stops_before_b` | 維持：同 SE(42)、無 B、未驗證來源不升格、cleanup；補 INFRA/ARTIFACT_MISMATCH（identity V 先發）。 | I:5/7/11/12、R6-01 |
| 63 | `test_retry_dual_failure_reraises_non_general_and_stops[{exception-then-interrupt\|interrupt-then-exception}-{collect-side-findings\|build-report\|dumps-report\|atomic-write}]` | 維持全部 8 格兩次、同 K、零新命令、cleanup；collect 有報告且 INFRA/COMPARATOR_ERROR（兩個順序皆 G 存在）；report 三接點兩次都失敗原本就無報告，精確決策驗記憶體 journal，不能要求檔案存在。 | CE:3/4、I:12/14 |
| 64 | `test_verified_safety_failure_survives_system_exit_matrix[<7-safety-point>]` | 維持 FAIL、來源 token/round、同 SE、cleanup；release／post-tree 為 FAIL/SUITE_INFRA_ERROR；collect 為 FAIL/SUITE_INFRA_ERROR；inventory 為 FAIL/None。補其他缺少接點，並另加真 safety 檔來源測試。 | I:7/8/12、P58；I5b 提案 |
| 65 | `test_comparison_interrupt_does_not_mask_attachment_inventory_infra` | 維持：K 原物件、INFRA/SUITE_INFRA_ERROR、列冊診斷與報告 | CE:3/4、I:4 |
| 66 | `test_r7_01_abort_and_later_release_events_merge_by_precedence[{no-existing-fail\|verified-b-fail}-{cleanup-violation\|release-unconfirmed\|post-release-drift}-<expected_reason>]` | 維持全部 6 格精確值、側別首碼 ABORTED、release 狀態、cleanup、零後續／原始來源。A 分別 INFRA/RELEASE_UNCONFIRMED、INFRA/RELEASE_UNCONFIRMED、INFRA/MANIFEST_DRIFT；B 都 FAIL/ABORTED。 | CE:5/6、I:8/10/12；I5b 提案 |
| 67 | `test_r7_01_system_exit_with_cleanup_violation_is_infra_and_reraised` | 維持精確 INFRA/SUITE_INFRA_ERROR、同 SE、release false／cleanup list | CE:3/5、I:5/12 |
| 68 | `test_r7_02_cross_point_non_general_failures_reraise_first_event[<3-order-id>-<4-connection-id>]` | 維持全部 12 格原物件、事件順序／呼叫數／cleanup 與精確 verdict/reason：two K 且 b-suite-report→ABORTED/ABORTED；其餘 two K→INFRA/RELEASE_UNCONFIRMED；含 SE→INFRA/SUITE_INFRA_ERROR。此替身在 suite 原函式完成後才拋，不能當成無 endpoints 格。 | CE:3/5、I:5/12 |
| 69 | `test_r7_03_suite_mid_command_exception_stops_later_work[{keyboard-interrupt\|system-exit}-{first-round-a-after-command\|second-round-b-after-command}]` | 維持全部 4 格真命令 side/round、注入前至少一命令、注入後零增加、release true／cleanup 空及 verdict。補 A1 K→ABORTED/ABORTED，A1 S→INFRA/SUITE_INFRA_ERROR，B2 既有 r1 FAIL→FAIL/None。 | CE:3、I:8/11/12；R8-02 |
| 70 | `test_r7_04_result_merge_interruption_still_writes_report_and_reraises[{no-fail\|existing-product-fail}-{keyboard-interrupt\|system-exit}]` | 維持全部 4 格 `_final_result` 主接點 **calls==1**、報告、同原物件／來源／verdict。新 reducer 後仍留該一次性 seam 與獨立 fallback。補無 F K→ABORTED/ABORTED、S→INFRA/SUITE_INFRA_ERROR；F→FAIL/None。 | CE:4、I:3/8/12；R7-04 |

28-point-id 完整集合（第 58 列，三型別全覆蓋）：`context-copy`、`harness-identity`、`boot-ticks`、`tool-revision`、`verify-frozen-b`、`bundle-tree-post-release-b`、`runtime-tree-post-release-b`、`default-probe`、`fresh-instance-b`、`verify-clean-b`、`run-side-b`、`verify-identity-b`、`release-paths-b`、`release-snapshot-b`、`verify-released-b`、`cleanup-instance-b`、`required-cases`、`registered-changes`、`case-changes`、`collect-side-findings-b`、`diff-l15`、`collect-product-failures`、`combine-verdict`、`run-side-return-b`、`output-files`、`build-report`、`dumps-report`、`atomic-write`。

第 64 列 7 個 safety-point：`manifest.bundle_tree_post_release`、`suites.release_match_paths`、`release.snapshot_from_endpoints`、`release.verify_released`、`dut.cleanup_instance`、`diff.collect_side_findings`、`inventory.output_files`。

第 68 列 order-id：`keyboard-interrupt-then-system-exit`、`system-exit-then-keyboard-interrupt`、`keyboard-interrupt-then-distinct-keyboard-interrupt`；connection-id：`suite-then-cleanup`、`suite-then-verify-released`、`verify-released-then-cleanup`、`round-1-b-suite-then-report-build`。

### 9.4 其他 Stage 3 測試的相依檢查

已對 `tests/test_stage3*.py` 搜尋 `ab_runner`／`run_ab`／三個 Result 名稱，並對讀 diff／verdict／release／suites 的相鄰契約：**直接執行 run_ab 的只有本檔**；`test_stage3_ab_diff.py` 的 `ab_runner` 字樣是新增收集介面脈絡，不是呼叫 runner。其他檔目前沒有可因重寫 runner 而授權改動的斷言。下列上游接線測試仍逐支列出保護，全部維持原預期。[D；使用者硬性要求]

| 檔案 | 逐支測試名（參數化全部既有 ids） | 保護內容／處置 |
|---|---|---|
| `test_stage3_ab_diff.py` | `test_collect_side_findings_matches_diff_l15_for_candidate_side` | 維持 failures／unverified／safety 與真正 diff、來源檔的一致性。 |
| 同上 | `test_collect_side_findings_needs_no_other_side` | 維持無 A 仍能收集 B，尤其 r2-B。 |
| 同上 | `test_collect_side_findings_baseline_side_matches_diff` | 維持 A 僅 baseline。 |
| 同上 | `test_collect_side_findings_unrequired_failure_stays_unverified` | 維持非 required 不升格。 |
| 同上 | `test_collect_side_findings_stamps_round_and_report_ref` | 維持 stamp／小寫 side／安全 token 形狀。 |
| 同上 | `test_collect_side_findings_rejects_invalid_arguments[kwargs0…kwargs7]` | 維持 8 格 COMPARATOR_ERROR；不放寬參數驗證。 |
| `test_stage3_ab_verdict.py` | `test_combine`（原表所有 row ids） | 維持 T7 表全部值，尤其 FAIL/None、BASELINE_INVALID、INFRA 優先次序；I5b 是 T6 投影而非修改 combine。 |
| 同上 | `test_l15_status_fail_without_case_evidence_is_infra` | 維持 status 不製造 FAIL。 |
| 同上 | `test_confirmed_fail_wins_over_incomplete_and_infra` | 維持可信 FAIL 保全，各 layer 既有格不改。 |
| 同上 | `test_t7b_baseline_failure_stays_out_of_product_failures` | 維持 A baseline 分類。 |
| 同上 | `test_t7b_identical_reports_combine_pass_and_keep_case_maps` | 維持完整 PASS 與 case maps。 |
| 同上 | `test_t7b_confirmed_fail_and_missing_required_case_still_fail` | 維持 FAIL 與缺案同存。 |
| 同上 | `test_t7b_only_unverified_failure_is_infra_not_product_fail` | 維持未驗證來源不升格。 |
| 同上 | `test_r1_01_verified_difference_wins_over_suite_infra` | 維持差異可追溯 FAIL 不被 suite status 蓋過。 |
| 同上 | `test_r1_02_confirmed_failure_precedes_suite_infra` | 維持 T7 FAIL/None；不改為 T6 的 COMPARATOR_ERROR。 |
| `test_stage3_release_check.py` | `test_snapshot_from_endpoints_merges` | 維持 spec／endpoints 合併與真 snapshot。 |
| 同上 | `test_snapshot_from_missing_endpoints_is_an_unknown_gap` | 維持缺檔→snapshot evidence_gaps，不改為空白假成功。 |
| 同上 | `test_snapshot_from_endpoints_rejects_each_missing_required_field` | 維持缺 key 的 H，不等同 missing file。 |
| 同上 | `test_snapshot_from_empty_endpoints_lists_is_valid` | 維持三個空 list 是合法檔；不等於缺 endpoints。 |
| 同上 | `test_snapshot_from_none_endpoints_is_an_unknown_gap` | 維持 unknown。 |
| 同上 | `test_snapshot_from_malformed_endpoints_is_unconfirmed` | 維持 H RELEASE_UNCONFIRMED。 |
| 同上 | `test_unknown_is_never_released` | 維持 unknown 不放行。 |
| 同上 | `test_safe_probe_exception_produces_unknown` | 維持 probe G 由 T4 轉結果，T6 不倒造該隱藏 exception。 |
| `test_stage3_suites.py` | `test_l15_writes_endpoints_json` | 維持持久資源三個 list／ephemeral。 |
| 同上 | `test_l15_writes_endpoints_json_on_infra_and_exceptions` | 維持正常進 suite 後 G/K 仍有 endpoints 的既有事實。 |
| 同上 | `test_l15_root_report_preserved_per_case` | 維持 root 報告移至逐案目錄時序。 |
| 同上 | `test_l15_rc_does_not_create_product_failure` | 維持 rc=1 不製造產品 FAIL。 |
| 同上 | `test_l15_verdict_from_report_not_rc_product_fail_survives_other_infra` | 維持真正 suite 已有 FAIL 即 status=FAIL；第 12 列不可因此刪 diff 斷言。 |
| 同上 | `test_l15_run_side_deadline_is_checked_after_endpoints_write` | 維持 endpoints 寫後才做最後期限檢查，K/S 可在此時發生。 |
| 同上 | `test_l15_run_side_deadline_converts_final_clock_exception_to_infra` | 維持一般 clock 錯誤變套件 INFRA 的回傳形狀。 |
| 同上 | `test_adapter_reports_follow_t7b_observation_contract` | 維持原始來源可由真 T7B 讀取。 |

`test_stage3_release_check_posix.py`、`test_stage3_release_check_windows.py`、`test_stage3_release_check_windows_com.py`、`test_stage3_suites_posix.py`、`test_stage3_suites_producers.py` 未 import／呼叫 runner，沒有觀察它的例外出口或 reason；本次不改它們任何斷言，也不以本機設計審閱宣稱 Windows／實體 COM 證據。`test_stage3_dut_state*.py`、`test_stage3_proc.py`、`test_stage3_fakes*.py` 同理：公共產生端契約保持，fake 若加 hook／隔離 clone 只追加其測試。[D；C6:1、使用者限制]

## 10. fake 形狀對照

### 10.1 真實 harness 的觀測邊界

下列比較以本 HEAD 原始碼為準，並非執行真設備的宣稱。[D]

| 真實依賴／位置 | 正常回傳與磁碟時序 | 例外真正從哪層到 T6 |
|---|---|---|
| `suites.run_side`，`suites/__init__.py:139～243` | `SuiteRun(status,rc,report_dir,identity,notes)`；入口先取 clock、resolve report_dir，再進 try。finally 寫 `endpoints.json`，之後還有最後期限 clock 檢查。 | 入口 clock／resolve／直接函式替換的 K 可在 finally 保護區外，因此無 endpoints；已進 try 的 K/S 仍進 finally，可能有 endpoints。G 多由此層轉 INFRA 回傳。不能所有注入都看成同形。 |
| `l15_functest`，約 610～634 | 每案 `run` 後保存 root func-test-report 到該案；K/S 的專用 except 也先嘗試保存已存在的 root 報告再重拋。 | runner G 可被 adapter 捕捉成 notes/status，T6 沒看到 raw G。runner K/S 向外，T5B finally 仍可能寫 endpoints。未回傳 SuiteRun 時，T6 沒有完成的 suite identity 可直接升格。 |
| `release_check.snapshot_from_endpoints:1314～1365` | `PreStopSnapshot`；缺檔回帶 evidence_gaps 的 snapshot；malformed／缺 key／錯型別拋 H。不替 T6 合成 ReleaseResult。 | T6 邊界 H 可合成 release false；K/S 原樣到 T6。snapshot 未回傳就不能安排 verifier 的結果。 |
| `verify_released:1495～` | `ReleaseResult(bool, tuple[CheckOutcome], elapsed_s)`；未知或逾時 false，輪詢用 clock/sleep。 | probe G 常由 `_safe_probe` 轉 unknown；直接 patch verifier 拋 G 是依賴違約的容錯格。K/S 可穿出。 |
| `dut_state.fresh_instance:135～255` | 真 `Instance`；POSIX 建本側 0700 root、report_dir、隔離資料與外部 `/tmp/sw-ab-*` run_dir，env 是不可變 mapping。 | 失敗前可能已有部分磁碟，但沒有回傳 Instance；T5 自己回收外部 run_dir。不得讓假 fresh「先返回可清理 handle、再宣稱未建立」。 |
| `cleanup_instance:279～287` | `list[str]`；POSIX 只清符合紀錄／身分的外部 RUN_DIR，**不刪 report_dir**；Windows 回空 list。 | 多數 G 轉 violations；K/S 可穿出。T6 該次呼叫已嘗試後不得為湊次數重做。 |
| `ab_diff.collect_side_findings:2169～2230` | 恰為 `{'failures': list, 'unverified_failures': list, 'safety_violations': list[str]}`；讀實際檔案；stamp 只在 failure 記錄加 round/report_ref，安全 token 不自帶 round。 | 參數／多數讀取問題轉 `HarnessError(COMPARATOR_ERROR)`；K/S 穿出。回傳 `failures` 還要經 T6 已完成的側別身分門檻。 |
| `proc.run_cmd:38～65` | `CmdResult(rc, stdout, stderr, elapsed_s, timed_out)`；stdout/stderr 依 bytes_output；逾時 rc=-1、timed_out=True。 | OSError、K/S 可穿出；timeout 本身是**回傳值**，不是 T6 看得到的 TimeoutExpired。run 本身可能已留下子程序輸出／檔案。 |
| `proc.spawn:155～`／`_SpawnedProc` | 具 pid/poll/terminate/kill/wait 的 handle；同步開 log，再背景 pump stdout。開 log 失敗會 kill/wait 子程序。 | spawn 可在取得 handle 前失敗；pump 故障用 log_error 保存。現有 l1.5 adapter 不直接啟動此 spawn seam；不能以假 handle 證明真 pump 行為。 |
| `jsonio.atomic_write_text:113～136` | 先同目錄暫存、flush/fsync，再 replace；成功回 None；失敗會嘗試清暫存。 | G/K/S 可穿出；可能失敗前尚無目標檔，也可能已 replace 而後呼叫邊界被注入。報告 attempt 必須重建最新內容。 |

### 10.2 共用 fake／fixture 逐項對照與遷移

| fake／替身（來源） | 與真實形狀／時序比對 | 缺口、影響與處置 |
|---|---|---|
| `stage3_fakes.write_fake_repo`、`write_ab_manifest` | 建合成 bundle、schema、manifest，仍由真 `load_manifest` 讀取；不是產品可執行安裝。 | 適合 harness wiring；不能宣稱真 bundle 或完整出口驗證。維持 fake-only。 |
| `fakes_suites.l15_manifest`／`layer_manifest` | 前者有 `fixture-small/full`，真 AbManifest；後者只有拒絕測試所需 l2/l3 形狀。 | small 只可在假 repo；不得把 l2/l3 fake 引入 T6-1 正常路徑。維持。 |
| `shrink_l15_denominator`／`_small_denominator_repo`、`_fixture_seed_reader` | 只改假 repo 的 cases／required locks／seed，真 coverage 檢查仍跑。 | 特批範圍來自 C6:2，不可延伸 production。full 與 small 的 fixtures 要明確分開。 |
| `fakes_suites._TEMPLATES`／`_template_base`／`_template_key` | 不可變來源模板複製後重 load；已有此優化，不重複發明。 | 新矩陣應複製隔離目錄、重建 mutable fake；不可 hardlink 可變 bundle／cases 檔。 |
| `case_rows`／`yaml_parse_cache` | 按 bytes／型別快取解析，每次深複本；解析失敗不快取、stream 走真函式。 | 形狀相符、只縮短解析成本；保留 `test_fixture_yaml_parse_cache_isolates_results`。不可共享可變 cases mapping。 |
| `GitSnapshot`／`repo_snapshot`／`_git_blob_oid`／`_git_tree_oid` | 回真正 CmdResult 形狀，支援 NUL bytes、rc=128、HEAD／blob／tree 查詢；fake tree oid 是自洽的合成值，非真正 Git tree。 | 能測 verify_frozen wiring、磁碟漂移；不能證明 Git 身分安全。保留真正 Git 專檔測試，不將矩陣成功當 Git 驗證。未知命令需拒絕，不能默認成功。 |
| `AbEnv.frozen_checks` | patch required seed reader 及 executing-tools identity，runner.git 回快照；真 verify_frozen／coverage 本體仍執行。 | executing-tools 指向假 repo，不是實際 import checkout；屬明確 fixture 特批，不能證明 production 執行身分驗證。維持 context 邊界。 |
| `AbEnv`／`ab_env` | runner/functest/manifests／來源 helper 形狀相符；rc 設定與產品 FAIL 分離。 | 物件有 mutable calls、sources、counter、instances；每格應新建。現在 module env 重用會使來源與呼叫累積，可能隱藏錯側或未真的產生本格來源。需修隔離。 |
| `make_instance`／`AbEnv.instance` | 直接建立真型別 `Instance`，只建 report_dir、side/artifact env；**不呼叫 fresh_instance、不建隔離子目錄及外部 RUN_DIR**，AbEnv.instance 快取同 key。 | 與真 T5 完整 setup 不一致，不能測 verify_clean／cleanup 所有權；現有 runner 的 `_run` 會由產品呼叫真 fresh，並未使用此 helper 代替。保持用途隔離，suite 單元測試可用，不拿來冒充真 instance 生命週期。 |
| `FunctestFake` | 寫 root results、逐案 bridge/0 原始檔、manifest／comparison／CLI／wire，回 `_Outcome` 給 SuitesRunner 轉 CmdResult；真 T5B 隨後搬 root 報告。**不負責寫 suite endpoints**。 | 形狀大致相符，但預設一次 effect 同步寫完整報告，不能代表任意中斷時刻；新增有限 phase hook，見下。 |
| `CaseBehavior`／`_Outcome`／`AUTO` | 可控制 PASS/FAIL/SKIP、root completeness、repeat、timeout、缺檔、identity、deployed tree；`timed_out` 回 CmdResult，不拋 TimeoutExpired。 | 適合值事件；須保留非法 elapsed/rc 由 script 而非被 fake 先轉乾淨。partial timeout 不等於 partial K/S，中斷需獨立 hook。 |
| `FunctestFake._write_run`／`_artifacts`／`_deployed`／`_context_from_env`／`_parse_functest_argv` | 使用 `fakes_ab_diff` 的真形狀檔案，量 env 指定 CLI／daemon，context 從專用 env 讀；run 由 0 起算。 | 原始 safety 應真正寫 invariants，不只在 collector 回傳 append token。helper 註解「T7B 只收 >0」是過期描述，遷移時同步修註解，不改索引語意。 |
| `stage3_fakes.RecordingRunner` | 先記 calls，再 `_raises`，最後按註冊順序執行 `_effects`；回 CmdResult；接受 timeout/cwd/bytes_output。 | `raise_on` 在任何 effect 前發生，故無該命令新檔案；不代表 subprocess 已執行一半。`on` 追加到 FunctestFake 後面，則可能檔案已全寫出。測試必須標註這個差異。 |
| `SuitesRunner` | 上述之上把 FunctestFake outcome 轉 CmdResult，處理 git/docker；call 記錄含 side/round/env。 | FunctestFake 先執行，追加 on hook 後執行；不能把 effect 拋 G 當成 adapter 層 G，真 suite 常會轉 INFRA。維持，新增 phase-hook API。 |
| `SuitesRunner._docker` | 合成 container 名稱／image 查詢與 CmdResult；不跑真 Docker。 | 僅 adapter 形狀測試，設計／測試不得據此宣稱容器清乾淨的實測；本任務不跑 Docker。 |
| `FakeProc`／`RecordingProc`／兩種 runner.spawn | 回 pid/poll/terminate/kill/wait；SuitesRunner 記 spawn，RecordingProc 記 terminate/kill。 | 不產生真 log/pump、無真 timeout/reap 時序；基底 RecordingRunner.spawn 不記 calls。停止格必須注入 SuitesRunner.spawn，另有嚴格 spawn spy；不新增假 spawn 到本來不呼叫的 l1.5 分支。 |
| `FakeProbe` | 全部 ReleaseProbe 方法回契約值；scan_by_exe 回 ExeScan 或 None、excluded tuple；序列耗盡重用末值。 | 預設全部可釋放，且只以 match_paths[0] 選序列，不證明完整 paths 有掃；RecordingProbe 與參數斷言補足。要測拋例外需 raising wrapper，不能把 Exception 物件放序列當作「會拋」。 |
| `RecordingProbe` | 保留 FakeProbe 形狀，記完整 paths／not_before；T6 正常傳 daemon、CLI、entries 的 realpath。 | 型別正確；每格新物件，否則序列指標污染。保留 None unknown 與 false occupied 的區分。 |
| `FakeClock` | `.now()` float、`.sleep()` 推進 monotonic／UTC、`.iso()` 字串；符合 T4 注入契約。 | `CmdResult.elapsed_s` 不自動推進 clock，需兩維測試；無自然 elapsed 不能證明真 deadline。新 seq 不用它配號；boot ticks 另行注入。 |
| `_deterministic_harness` | 固定真 HarnessIdentity NON_ROOT、boot ticks 整數；個別格可覆寫。 | 正常形狀相符；只證明分派，不是本機身分／boot ticks 實測。維持 Linux/Windows core_portable。 |
| `_env`／`_run`／`_run_without_probe`／`_report`／`_functest`／`_key` | 小分母真 manifest；真 run_ab＋suite＋release＋DUT；`_key` realpath；default_probe 格才傳 probe=None。 | 不可在 injection 安裝後才建 env，否則故障被 fixture 初始化消耗；helper 讀報告不是 oracle。維持。 |
| `_exception_product_env`／`_exception_safety_env`／`_prepare_exception_matrix_env` | module AbEnv，預算 trees 與 required；後續共用 mutable runner/functest。 | **需改**為 immutable 模板／每格隔離 clone、new runner/probe/clock／fresh source list。否則既有 F 來源可能來自前一格。clone 後路徑、manifest 及 deployed digest 必須按新根重建，不能單純複製含絕對路徑的 AbManifest。 |
| `_inject_exception_at` | 先 patch cached tree/required；部分格 verify_frozen 直接 []；patch_once 在目標第一次匹配前拋。B frozen 用全域第 3 次、B tree 用該 bundle 第 2／3 次；timestamp 用第 3 次。 | 控制流格可用，但不能證明 frozen／hash 邏輯；隱含呼叫計數脆弱。改用明確 round/side/phase checkpoint 與本格 trace 確認。不要把入口 run_side 注入視為有 endpoints。保留原 seam 的回歸情境。 |
| `_inject_exception_at` 的 `patch_once`／`wrapped`／`verify_wrapper`／`verify_at_target`／`is_target_b_call`／`cached_hash` 的 `get` | 前拋型、只注一次；return-boundary 的 wrapped 例外在原 `_run_side` 完成之後。 | 明記 before/after，不混用。cached values 只可來自本格不可變內容；真正 drift 格禁用。每格斷言 injected、目標 scope、磁碟前置狀態。 |
| `_install_cleanup_spies` 的 `fresh`／`verify_released`／`cleanup` | fresh **原函式成功後**記 created；verifier/cleanup **呼叫前**記嘗試，再執行真函式。 | `released` 是呼叫次數，不是 released=True；cleanup 次數不是清理成功。新增 result／exception 狀態 trace，不改既有次數斷言。 |
| `_patch_cached_r7_inputs` 的 `bundle_hash`／`runtime_hash` | frozen=[]；hash 值快取，指定側第三次 bundle 回漂移值；required 回快取。 | 只能證明已宣告漂移事件的控制流；不證明真檔案變化。保留 `sideload`／tamper 真 hash 對照。需換成隔離 fixture 與顯式 phase。 |
| `_mark_r7_injection`／`_assert_no_runner_commands_since_injection` | 記當時 runner、suite、created 長度；不改依賴回傳。 | 只證明記錄中的呼叫無增；spawn 必須共用被觀察的記錄或獨立 spy。每格 reset。 |
| `_inject_r7_collect_interrupt` 的 `collect` | **先真正收集完成，再拋 K**；T6 該次沒有拿到結果，第二次才可收到 findings。 | 合法 after-compute-before-return 中斷格，不代表解析一半。需另補 before-parse／parse 中途失敗；第一次計算出的 findings 不可偷先升格。 |
| `_SyntheticBaseException` | 合法非 Exception 的 BaseException 子類 | 用以證明非 SE 的一般化分派；保留同物件與原 args。 |

### 10.3 測試檔內 monkeypatch／closure 逐項稽核

下表以實際 closure 名列全；同名但出現在不同測試者標出組別。`前拋` 表示沒執行原函式；`後拋` 表示已執行但 caller 尚未拿到回傳。這是刺激定義的一部分。[D]

| 替身名稱／所屬測試 | 回傳形狀、時序與實際一致性 | 缺口／遷移要求 |
|---|---|---|
| `flaky`／`test_fail_not_masked_by_infra` | 第二次 diff 前拋 H、其餘回真 diff | 形狀正確，r2 比較錯誤而非 side abort；維持。 |
| `broken`／`test_same_round_fail_survives_comparator_and_suite_infra` | diff 前拋 H | 正確的比較器故障；不是 suite status 改寫。維持。 |
| `tamper`／`test_drift_between_sides_aborts_b` | FunctestFake effect 後實際改 B daemon bytes，回 None | 真磁碟漂移，保留真 hash／frozen 對照；不可套 cached tree。 |
| `sideload`／`test_sideload_between_sides_aborts_b` | effect 後新建 B version.dll，回 None | 真旁載檔，保留；可測未宣告 component 的樹漂移。 |
| `opened_path`／`spy_builtin_open`／`spy_io_open`／`spy_os_open`／`run_with_open_spies` | 只記錄後委派原 API，回原 file/fd/result | 形狀相符；spy 安裝在 env 建完後。od09 六個 lambda 只記呼叫、回 None，因預期零次，任何呼叫都須斷言失敗，不能當正常 od09 替身。 |
| `spy_run_side`／`spy_snapshot`／`test_not_before_taken_once_and_propagated` | 先記 kwargs，再回真 SuiteRun／snapshot | 相符；不吞例外；保留。 |
| 身分／clock lambda（root／allowed／not_before／l2-l3 測試） | 真 HarnessIdentity 或 int/None；記次數 | 相符；None 不能當成 boot 拋錯；零次斷言保留。 |
| `boom`／release HarnessError 測試 | snapshot/verifier 前拋 H RELEASE_UNCONFIRMED | 真合法例外形狀；snapshot 格不應要求 verifier 有執行。 |
| frozen classification lambda／`answers` iterator | 回 `list[str]`，一次或逐次違規 | 相符；list 第一筆順序是規則一部分，不是可任意 sort。 |
| `broken`／`test_tree_hash_error_before_sides_is_drift` | hash 前拋 H ARTIFACT_MISMATCH | 相符；驗 T6 轉 drift，不是假裝返回無效字串。 |
| `interrupt`／`test_keyboard_interrupt_after_product_fail_stays_fail` | r2-B 命令 effect 中拋 K；前面 FunctestFake 已寫該案 | 合法有輸出後中斷；不是 suite 入口，finally 可寫 endpoints。 |
| `interrupt_comparison`／比較中斷保全測試 | diff 前拋 K | 相符；兩側先完成，已建立 F 才能維持 FAIL。 |
| `collect_with_safety`／比較中斷、inventory、report retry、安全矩陣等各組測試 | 真 collector 回 dict 後 append string token | 回傳形狀正確，但 token 無原始 invariant 檔支持；只證明傳遞／保全。必須另補真檔來源格，不刪現有斷言。 |
| `verify_identity`／`test_candidate_failure_requires_completed_identity_verification` | B identity 前拋 K，其餘回真 list | 相符，T6 未完成驗證；不得因預設 violations=[] 升格。 |
| `snapshot_then_remove` | 真 snapshot 返回前刪 endpoints，再回原 snapshot | 相符：verifier 用已取得資料可 true，但 inventory 真缺檔→INFRA；不能把這格改成 release false。 |
| `diff_then_replace_context`／`lstat_as_symlink` | 真 diff 後替換 context；無 symlink 權限時 lstat 回同形 stat_result、mode 為 S_IFLNK | 模擬型別防線，不證明 Windows 真 symlink／ACL；保留 portable 測試用途。 |
| `digest_with_context_failure` | context hash 前拋 OSError，其他回真 64hex | 相符；不可讓原 manifest load 提前消耗注入，限定 out context。 |
| `interrupt_inventory`／`fail_inventory` | `_output_files` 前拋 K／PermissionError | 整個列冊未執行，應 inventory incomplete；不同於部分檔 hash 失敗。保留兩種。 |
| `interrupt_copy` | context helper 前拋 K，未寫檔 | 僅代表無複本；新增已寫完整後拋／寫到一半格，避免全靠此假設。 |
| `fail_write`／持續報告寫入錯誤 | atomic write 前拋 OSError，永不成功 | 合法失敗入口；需另有 true atomic helper 內／replace 後注入對照。 |
| `fail_once`／首次 OSError 報告測試 | 第一次前拋 OSError，第二次真 atomic_write | 相符；應第二次拿更新後 INFRA／FAIL 報告，不只驗呼叫次數。 |
| `interrupt_build_once`／`interrupt_write_once`（報告 K 的兩組測試） | 第一次前拋同 K，第二次回真 dict／None | 相符；build/write 不各自另獲兩次機會。 |
| `exit_build_once`／`exit_write_once` | 同上但 SE(42) | 相符；BASELINE_INVALID 優先，SE 原物件重拋。 |
| `always_raise`／報告非一般例外測試 | 每次都拋同一物件，無返回 | 是兩次發生，event-id 必須不同；不能用例外 object identity 去重事件。 |
| `fail_cleanup`／main-vs-report 測試 | 報告 build/write 拋 custom BaseException | 名稱不是 DUT cleanup；報告層故障才是正確 point，不能誤設 side abort。 |
| `fail_build`／持續 report OSError | 每次 build 前拋 OSError | 相符；不保證報告存在，只保證兩次後 RuntimeError 診斷。 |
| `run_with_case_lstat_failure`／`diff_then_enable`／`lstat_with_case_denied` | 先真 diff，之後某 case lstat 前拋 PermissionError；其他回真 stat | 正確列冊時刻，不可移到 suite 身分驗證前；保持每個內部 run 獨立 env。 |
| `walk_with_error` | 調用真 os.walk 的 onerror，再 yield 真結果 | 合法遍歷不完整，即使所有檔可讀也須 INFRA；保留。 |
| `write_run`／T7 difference top-level 測試 | 真 fake `_write_run` 後追加 CLI line，重算 manifest hash，回真 Path | 真形狀可信差異，維持 source_ref 帶 fragment 的來源處理，不能只用外層 status FAIL。 |
| `spy_load`／`spy_verify` | 記收到 sentinel trusted_pair_map，對真正依賴改傳 None | 僅證明 T6 參數原物件傳遞；**不證明 sentinel map 是合法授權**。若聲稱驗 map 必須用真合法 fixture；本格維持 wiring 目的。 |
| `fail_load` | load 前拋同物件並計次 | 合法邊界測試；不執行原 load，驗 I1。 |
| `fail_once_then_succeed` | 首次 load 前拋 H；第二次若呼叫才真 load | 正是禁止重讀反例；必須維持第二次不可到達。 |
| `track_suite_call`／`track_suite`（preflight／停止／collect／R7 各組） | 記 side/round 後委派真 run_side | 相符；單純記錄 suite 入口，不能從「有記錄」推定已執行命令。 |
| `mark_injection`／`interrupt_suite`／停止入口測試 | 人工記 suite_calls 後，尚未進原 suite 就拋 K/S | **入口格**，不執行 T5B finally，無 endpoints；現有名稱已修正。保留，另補真正 suite 時序，不能拿它產生普遍預期。 |
| `interrupt_before_b` | `_run_side(A1)` 真完成之後拋 K/S | 正確側間邊界；A 已 release/cleanup，B 未開始。若 `_run_side` 內狀態已發布，外層例外不得丟 A。 |
| `interrupt_collect`／collect first-or-retry 測試 | unverified A 第一次前拋 K；verified A G→K；重試可回真 dict，另附合成 unverified row | row 的 source_ref 不存在，僅可作未驗證診斷；不得用作可信來源。保留，新增真 unverified 檔對照。 |
| `exit_collect` | unverified A 第一次前拋 SE，其餘真 collector | 相符；較早 identity mismatch 必須仍是非 FAIL reason。 |
| `fail_twice`／內層 `wrapped` | collect 或 report 接點前拋序列 G/K（兩方向），之後可回真 | 合法重試故障；report 兩次不成功後「第三次可成功」必須不可達。 |
| `interrupt_diff` | diff 前拋同 K | 相符；和 fail_inventory 的獨立 G 組合，不能互斥候選。 |
| `interrupt_snapshot`／`cleanup_with_violation`／R7-01 | 前者 snapshot 前拋 K；後者**先真 cleanup**再回 violations list | 保守的依賴回報違規格；不表示真 cleanup 沒執行。snapshot 無回傳時 verifier 不能同時回 false。 |
| `verify_unconfirmed` | 先真 verifier，再回 `ReleaseResult(False, 原checks, 原elapsed)` | 型別正確但可能 checks 全 released 而外層 false；是依賴違約／保守回報，不宜當唯一正常 false 證據。新增真 probe occupied／unknown 對照。 |
| `exit_snapshot`／`cleanup_violation`／R7-01 SE | snapshot 前拋 SE；cleanup 後回 list | 同上；保留首例外與獨立 release/cleanup 候選。 |
| `inject`／`track_or_interrupt_suite`／R7-02 | 原 suite 真完成後、回傳 caller 前拋；因此有 endpoints 但 T6 沒 SuiteRun | 合法後拋窗口，不能稱「suite 尚未寫 endpoints」。先序例外正是此 seam 的事件。 |
| `verify_or_interrupt`／`cleanup_or_interrupt`／R7-02 | 先真 verifier/cleanup，再按順序拋 K/S | caller 沒拿到結果，T6 必須合成未確認，不能偷採 wrapper 內已算出的 true。保留。 |
| `build_or_interrupt`／R7-02 | 首次報告 build 前拋第二個非一般例外，重試真 build | 相符；只能影響 run，不能蓋主執行例外重拋。 |
| `interrupt_next_target_command`／R7-03 | 同一 side/round 第二筆命令 effect 中拋；FunctestFake effect 已先寫完該命令檔案，第一命令也確實留下資料 | 這是「已執行至少一命令且當前命令已有完整輸出後、run 尚未返回」的合法中斷窗口，**不是 run 寫一半**。新增 partial-run-before-root hook，原格與 release true 斷言均維持。 |
| `interrupt_once`／R7-04 | `_final_result` 第一次前拋，實際產品不應再呼叫原 seam | 不是證明 reducer 會遇自然 G，而是出口保護測試；保留 calls==1，fallback 需另一個可核對實作。 |

### 10.4 必須一併完成的 fake 遷移

1. 將 module env 改成不可變 repo 模板與每格 isolated env。每格明確清空 calls／sources／counter／behaviors／probe 序列，不能清掉本格已發生事件；不要讓測試前一格的來源替本格通過 F 保全。[D；CE:7]
2. 給 FunctestFake 新增可選注入 hook：`before_command_effect`、`after_run_files_before_root_report`、`after_root_report_before_return`；它們都保留 argv/env/side/round/run_index，允許拋同一 K/S，不由 fake 自行寫 suite endpoints。T5B 自己的 finally 才負責 endpoints。[D；CB:3/11]
3. 若測 endpoints write 中斷，包裝真 `suites._write_json` 並限檔名/側別，只在指定前／中／後時刻拋；實際檔案是 absent／partial／complete 要在注入當下斷言。測 snapshot 成功後遺失檔，保留現有真刪檔刺激。[D；§3.6]
4. 故障注入改用 `(round, side, phase, attempt)`；保留舊名稱的測試情境與原斷言，但不靠 global call #3 暗示 B。calls／suite／instance／spawn trace 必須涵蓋注入後全程，必要時對 wrapped Runner/Spawner 在 stop 後設直接 fail 的 guard。[D；CE:3/7]
5. 新 safety 保全格至少兩個用真 comparison invariants；release false 至少一個用真 probe None、另一個 occupied；collector malformed/partial 檔至少一個走真 parser。現有 synthetic token／外層 false 格仍保留，但名稱及說明標明只驗 wiring／防禦性回報。[D；P7F、CE:7]

## 11. 需要編排者裁決的開放問題

下列問題是供定案，非本次工作中向擁有者請求操作權限。本稿已完成具體模型與影響對照；不需要先做產品修改才能審這些條文。

| 題號 | 規則來源／衝突 | 選項 | 建議與影響 |
|---|---|---|---|
| Q1：I5b 與 FAIL reason | **編排者定案** I5／CE:6 與 **plan 原文** P58「reason 為 abort 碼」無法對已先成立 `(FAIL,None)` 同時逐字適用；P6 未規定 FAIL 的 comparator reason；P7F combine 明定 None。 | A：採本稿 M1～M4，非 FAIL 最早事件，FAIL 最早輪再取 abort／comparator／combine；B：所有 verdict 都嚴格採最早事件，FAIL 常永久 None，需改 P58 及既有 FAIL/abort 測試；C：將所有 FAIL 候選延遲到輪結束，只給一個輪候選。 | **建議 A**。保留 P58 與現有 FAIL 原因預期，將例外寫明；C 會削弱「先保全已成立 FAIL」，且容易再造較晚摘要插隊。此題涉及 plan 原文，需明文定案後才實作；沒有要求推翻 O113。 |
| Q2：mkdir 成功、權限不能確認 | **編排者定案** C6:15（POSIX 0700）、CE:4／I3（mkdir 後必報告）及 I13 前置出口範圍衝突；不是擁有者已有例外。 | A：以 SECURED 為承諾邊界，安全可證明就收尾，無安全位置明確無報告拒絕；B：自動另選安全目錄寫最小報告；C：無論權限都向原 out_dir 寫。 | **建議 A，採 M6**。B 改指定輸出位置、建立額外證據尋址契約；C 違反安全要求。一般 chmod 錯但查驗安全時 INFRA/SUITE_INFRA_ERROR；不安全時 H MANIFEST_INVALID，K/S 仍按序原物件。補全部分支測試。 |
| Q3：suite INFRA 的發生點 | **編排者定案** CE:6/7 與現行 `_run_side:972` 的延遲記錄有落差；非 P7 combine 行為修改。 | A：取得 status 時立即 emit；B：維持 release/cleanup 後才算事件，另給優先原因特例。 | **建議 A，採 M5 與 M8 的 plan 範例同步**。精確改動既有斷言僅 §9 A1；禁止再增加「release 固定勝過 suite」的次序例外。 |
| Q4：一般錯誤後哪些流程仍走 | **plan 原文** P4（預定複驗）、P6（比較錯誤保全）、**編排者定案** I10/11/14/16；未明文規定所有一般收集失敗耗盡或 preflight 診斷續行。 | A：採 §3 與 M7：collect 一／兩次 G 都只記 run 候選，繼續；比較 G 只結束當輪；boot/context G 擋側別但可做前置診斷；B：把所有 G 都設 stop_run；C：只允許 retry success 的 G 續行、兩次 G 則新增 abort。 | **建議 A**，保持現行可達性並能測 R8-01(1)；B 會不必要地縮掉事件空間，C 是新的停止政策。若選 C，需另列現行兩 G→比較恢復等行為改動，不得宣稱原本已要求停止。 |
| Q5：事件追查欄位 | **編排者定案** C6:5／**plan 原文** P9 列既有報告鍵，未定內部 journal 的對外形狀。 | A：`ab-report.json` 新增可序列化 `events` 與 decision seq；B：journal 僅記憶體，報告保留詳細 notes；C：另寫 event JSON 附件並列入 files。 | **建議 A**。可直接對照 R8 的原因順序，對外鍵是新增而非變型；避免 C 又增加必寫附件和重試循環。若採 B，仍須提供測試讀 journal 的 seam，並保留全部診斷，不能重新只剩摘要。 |
| Q6：依賴內部先發非一般例外被後來例外遮蔽 | **編排者定案** CE:3／**plan 原文** P59 要第一原物件；真 `suites.run_side` 的 finally 若又拋 S 可能覆蓋原 K；`fresh_instance` 在 K 後若內部 run_dir 回收失敗可能轉 H。T6 只拿到外傳物件時無法還原完整時間線。 | A：本次保證 T6 可觀測接點的第一原物件，依賴內部同時多故障另記 T5／T5B 後續；B：要求 T5／T5B 同步提供有序 exception 載體；C：從 `__context__` 任意猜出第一物件。 | **建議 A 作明確接點邊界定案**，不宣稱覆蓋被依賴吞掉的例外；若編排者要求 CE:3 包含依賴內全部發生，則選 B，另明列介面及擴 scope，不能悄悄修到 T6-2。**不建議 C**：context 不保證完整觀測、一般 exception chaining 不等於有序事件協定。這不是放過 T6 自己重試／收尾中的例外，後者必須全部記錄。 |

擁有者的 O113 A3／A5／A7 在本稿全部保持：不恢復長跑、不挑選最好的一輪、production 不縮分母。本文沒有提議修改擁有者裁決。涉及 plan 原文的補充／範圍解讀已列 Q1、Q4、Q6；涉及編排者定案的 I5、I3 修改可由編排者依 OD-112 再定案，擁有者仍可推翻。

設計驗收條件：編排者定案以上必要語意；§3 每個可達接點／型別／前置證據分支可追到測試或明確不可達理由；§9 除 A1 外既有斷言完整保留；§10 fake 時序的不足有實際補格；事件 reducer 的性質測試與 R8 原始兩反例、三事件與第二輪非對稱格全通過後，再交獨立審查。[CE:7/8；D]
