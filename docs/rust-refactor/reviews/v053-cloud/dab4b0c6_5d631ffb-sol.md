> 審查者：gpt-6.2-astra（pi API，擁有者 2026-12-25 指定）

## A 前輪 finding 核對

| 編號 | 原嚴重度 | 狀態 | 累計未修輪數 | 說明 |
|---|---|---|---:|---|
| V053-767220f-1 | High | 已修 `476456ab`、`fddb1a8e` | 0 | 映像與拓樸命名測試通過；本輪 86 案報告也有五個容器分片及 rm-topo 的結果。 |
| V053-767220f-2 | Medium | 已修 `476456ab` | 0 | 家目錄擁有者與初始化失敗寫出子報告的測試通過。 |
| V053-767220f-3 | Medium | 已修 `e3b4e5eb` | 0 | 有效 PASS 子報告寫完後，容器回 125 或 rm-topo 回 42，入口均保留真實結束碼並產出 FAIL 報告。 |
| V053-767220f-4 | Medium | 未修 | 2 | 本輪 86 案證據已可追到 `5d631ffb`。但本輪再次修改 `realhw/cases/`、`tools/docker/`，七個 commit 仍無 A6 要求的 Stage 3 受管工具樹雜湊及 revision 更新。此項不同於授權整合時處理的 L1 節點登記。 |
| V053-767220f-5 | Medium | 已修 `476456ab` | 0 | 隨機資源標記、精確 label 清理及旁觀資源保留的替身測試通過。 |
| V053-767220f-6 | Medium | 已修 `c86ad7ed` | 0 | 共用來源檢查 shim 的修正仍在；本輪未改該檔，沿用前輪實跑證據。 |
| V053-767220f-7 | Low | 未修 | 2 | `scripts/docker/run-testpilot.sh:175` 仍會在非 UID 1000 路徑對既有輸出目錄執行 `chmod 0777`。 |
| V053-767220f-8 | Low | 已修 `476456ab` | 0 | rm-topo 的 daemon 身分取自拓樸 log；沒有量測時不再從 manifest 補值。這不代表 profiles 也有量測。 |
| V053-767220f-9 | Low | 已修 `476456ab` | 0 | plugin 解析端仍會拒絕白名單外的環境排除；本輪沒有擴張排除清單。 |
| V053-767220f-10 | Low | 已修 `476456ab` | 0 | 一般容器分片仍優先取候選 profiles，竄改樹摘要的負測通過。 |
| V053-767220f-11 | Low | 未修 | 2 | 寫入重試已有界；`scripts/docker/run-testpilot.sh:179` 的暫存 `plan.json` 仍未被執行或彙整端讀取。 |
| V053-dab4b0c-1 | High | 已修 `e3b4e5eb` | 0 | 入口兩處反相 `$?` 均已修正。另核對本輪保存的反例：逐案 1 PASS、`container-regression=125`、整體 FAIL。 |
| V053-dab4b0c-2 | High | 未修 | 1 | `3750813b` 已擋住「保留原案例列，但清空該片 subject」以及「PASS 拓樸沒有自己的量測」。但案例列未綁定預定分片：移走該列後，空分片仍能借別片證據取得 PASS，見 B-1。 |
| V053-dab4b0c-3 | Medium | 已修 `974cb114` | 0 | 固定 Python 啟動檔的正例已從 shell 量測走到最終彙整，竄改其 SHA 也會 FAIL。反方向的「複本模式誤用啟動檔規則」見 B-3。 |
| V053-dab4b0c-4 | Medium | 已修 `19d35c4a` | 0 | 對 `report.json` 和一般案例證據檔分別注入複製失敗，錯誤均帶路徑進入彙整；匯出失敗不再改讀容器原檔。 |
| V053-dab4b0c-5 | Medium | 已修 `0ae7ca4c` | 0 | 固定 1.5 秒等待已移除；延遲 prompt 與永不回 prompt 的原反例均有執行正式等待函式。新等待函式另有 B-4、B-5 的失敗條件。 |
| V053-dab4b0c-6 | Medium | 未修 | 1 | `cb350c57` 已修正 pane 先退、minicom 晚退的原例，也不再 mock 整段退出等待；但仍接受與本次 pane 無關的 holder 作為成功證據，見 B-6。 |
| V053-dab4b0c-7 | Medium | 已修 `5d631ffb` | 0 | 可攜測試改載入 `fake_board_core`，封鎖 POSIX 模組仍可執行；正式接線另有 POSIX PTY 測試。此次沒有原生 Windows 實跑證據。 |

## B 新發現

**審查清單，依指定順序：**

1. **PASS 的必要條件沒有全部守住。** 我從本輪實跑的三份子報告各取一支 PASS，使用同一份 0.5.2 候選，以記憶體副本逐項改變輸入，呼叫正式的步驟檢查、子報告載入、身分核對及彙整函式；未改寫原始證據。完整對照組是 `PASS 3/3`。

   | 必要條件 | 移除或破壞後的結果 |
   |---|---|
   | 候選包可驗證；子報告存在、可讀、屬於本次 `run_id` | 竄改候選由入口拒跑；缺檔或錯 `run_id` 不採用。 |
   | 必要建置及執行步驟各有一個可解析的零結束碼 | 漏步驟、重複步驟、非零均 FAIL；入口端也測到「先寫 PASS 再回非零」。 |
   | 每個預期案例恰有一列、無未知案例；無 FAIL／SKIP，至少一支實際 PASS；環境排除有原因 | 漏列、重列、未知 ID、FAIL、SKIP、全數排除、排除無理由均 FAIL。 |
   | 一般證據完整匯出；沒有執行器或候選核對錯誤 | 注入 `report.json` 或 `doctor.json` 複製錯誤均 FAIL。 |
   | 每分片的實作、版本、指紋、CLI 與 daemon 映像符合候選；每個 PASS 拓樸有自己的身分 | 對 Rust 對照組逐一移除均 FAIL；移除拓樸量測也 FAIL。但移動案例列可避開分片核對，Python 複本模式也可選錯比對欄位。 |
   | 每分片、每拓樸各自核對 profiles | 具名一般分片缺來源或樹摘要會 FAIL；**分片名稱和資產一起缺少仍 PASS，單一 rm-topo 完全沒有 profiles 證據也 PASS**。 |

2. **T3 在容器的正例成立，不能據此認定實機普遍成立。** 本輪 `p1-con-busy` 的原始證據是 Enter TX `seq=83`、讀至 `seq=85`、辨識到 prplOS prompt；`p1-ho-cycle` 是 `pane_pid=held_pid=2609`，等待後存活集合為空。子行程晚退另有定向測試。持續寫 WAL、合法無尾隨空白的 prompt、以及只有旁觀行程持有 tty，仍分別會造成逾時、假紅或假綠。
3. **測試有執行到主要修正路徑，但不是每個前置事件都測到了。** 結束碼測試走正式 shell 入口；Python 啟動檔測試走正式拓樸 shell、`run_rm_topo` 與彙整器，Docker 是替身；證據複製測試走正式複製與解析；退出等待測試保留正式 PID 選取及等待迴圈。相反地，handoff 的正向單測給不存在的 tty 路徑，因此未證明「本次 minicom 確實開過此 tty」，見 B-6。
4. **未見刪除原案例終局斷言，亦未見將這輪失敗改列環境不支援。** `SESSION_INTERACTIVE_BUSY`、`DEVICE_STILL_HELD`、COM1 回 READY、COM0 不受擾仍是原條件。但 handoff 的錯誤 holder 也能滿足這些表面斷言。逐筆比對本輪與前輪 86 案的 ID、狀態、分類、原因碼，均相同。

**範圍與實跑。** 審查者為 pi API `gpt-6.2-astra`。已核對 `dab4b0c6..5d631ffb` 七個 commit，無 merge；結束時 `git status --short` 無輸出。兩個有修改的 Python 測試檔均已實跑，保留 conftest。下表 `light-slot` 的實際路徑為 `~/b-log/rust-refactor/exec/v053/bin/light-slot`。

| 實際命令 | 最後一行／結果 |
|---|---|
| `PYTHONDONTWRITEBYTECODE=1 light-slot python3 -m pytest -q -p no:cacheprovider tests/test_docker_testpilot.py tests/test_realhw_cases.py` | `94 passed in 19.60s` |
| `PYTHONDONTWRITEBYTECODE=1 light-slot python3 -m pytest -q -p no:cacheprovider tests/test_resource_markers.py` | `9 passed in 138.30s (0:02:18)` |
| `python3 -B -m policy_check --repo .` | `25 pass / 0 fail / 2 warn`；最後一行 `133 code(s) across 2 namespace(s) documented.` |

未重跑完整 pytest、Docker、bundle 或實體 UART。另唯讀核對 `~/.cache/serialwrap-cargo/v053-tp/tp-runs/` 的以下成品：

- `fix2-ce-b1-20261225t142050z/testpilot-report.json`、`fix2-ce-b2-20261225t142050z/testpilot-report.json`：均記錄 `5d631ffb`，前者因步驟 125 判 FAIL，後者雖有兩列 PASS，仍因 realhw 缺身分判 FAIL。
- `fix2-full86-20261225t142344z/testpilot-report.json`：同一 HEAD，耗時 1602.78 秒，**65 PASS、1 FAIL、2 SKIP、18 環境不支援，整體 FAIL**；漏跑、重複、未知皆 0。不是「86 支全綠」。

**V053-5d631ff-1 [High] `scripts/docker/testpilot_report.py:793-815,841-849` — 彙整驗了列數，沒有驗案例屬於哪個分片。**  
將 `p0-doctor` 的 PASS 列搬到 regression，清空 realhw 的 observations、subject 與 assets，保留正確 `run_id` 和零結束碼；實測仍是 **PASS 3/3**。另一個反例是只拿掉 realhw 的 `shard` 和 `assets`：檔名 stem `container-results-realhw` 不在 `SHARD_ORDER`，資產檢查被略過，也得到 **PASS 3/3**。  
**修法：**從選定 scope 建立權威的「分片 → 案例 ID 集合」，要求每個預期分片恰有一份報告，且宣告名稱、預定來源及案例集合相符。依預定分片決定必要量測，不由子報告自行決定；把上述兩種反例加入彙整測試。

**V053-5d631ff-2 [High] `scripts/docker/run_rm_topo.py:235-253`、`scripts/docker/testpilot_report.py:822-850` — rm-topo 沒有逐拓樸 profiles 證據，照樣通過 T2。**  
實跑的 `rm-topo-direct` 量測只有實作、版本、指紋、映像 SHA、CLI SHA；候選 manifest 有 `profiles_sha256`，但單獨彙整此拓樸得到 **PASS 1/1**。而且 `func-test/lib/daemon_harness.py:252-282` 實際寫入並載入生成的 `func-test.yaml`；不能用另一分片的出貨 profiles 摘要證明它載入了什麼。  
**修法：**每個拓樸在起 daemon 時量測候選 profiles，並分別記錄實際生效的測試 profile 及其生成來源；逐拓樸核對，缺項即 FAIL。候選資產與測試覆寫是兩種不同證據，不應要求兩份不同內容有相同雜湊。

**V053-5d631ff-3 [High] `scripts/docker/run_rm_topo.py:53-73`、`scripts/docker/testpilot_report.py:318-321,738-748` — Python 子報告可自行切換成啟動檔模式，使錯誤執行映像通過。**  
以記憶體 manifest 宣告 Python **直譯器複本**，用真實複本 SHA 作候選值。送入錯誤 `image_sha256` 時，正式核對器正確報不符；同一筆輸入只增加 `runtime_sha256=<候選複本 SHA>`，經新拓樸正規化與核對後，錯誤清單變成 **`[]`**。候選並非固定啟動檔，實際映像卻不再受檢。  
**修法：**由已驗證候選的 runtime SHA 決定模式。只有固定啟動檔才要求並比對 `runtime_sha256`；Python 複本必須比對 `image_sha256`，不得讓子報告欄位改變判準。保留既有 launcher 正例，補「複本＋錯映像＋正確 runtime 欄位」反例。

**V053-5d631ff-4 [Medium] `realhw/cases/p1_console.py:79-114,120-131` — 等整份 WAL 暫時讀空，才看已收到的 prompt 或檢查期限。**  
以正式 helper 測試：第 1 頁已有本次 Enter，第 2 頁已有完整 marker 和 prompt，之後每頁只有 COM1 新紀錄。設定 30 秒預算，helper 實際回 **`True, elapsed_s=62.0`**。若另一塊板在每次 export 之間持續產生紀錄，內迴圈不會退出；即使最後退出，也可能已錯過 60 秒 human-active 視窗。  
**修法：**每頁處理完就判斷本次 COM 的事件及期限，命中即返回，不以全域 WAL 讀空為條件。測試讓 COM1 持續有新列，確認 COM0 已取得的 prompt 不被延後；沒有 prompt 時也必須在預算內結束。

**V053-5d631ff-5 [Medium] `realhw/cases/p1_console.py:14-21,114-121` — 案例的硬編碼 prompt 規則與出貨 profile 不同，健康實板可被判 FAIL。**  
`root@Speedport Smart 4 Typ A:/#` 沒有尾隨空白。以 `sw_core/assets/profiles/default.yaml:81` 的 Smart4R 規則實測命中；以新增的 `_SHELL_PROMPT_LINE_RE` 實測不命中。板子若回完 marker 和這個完整 prompt 後保持安靜，daemon 可以結案，案例卻等到 `human_line_not_completed`。  
**修法：**用 COM0 實際選定 profile 的 prompt 語意辨識 TX 之後的 RX。保留「prpl 少尾隨空白尚未完成」負例，另加「Smart4R 同樣無尾隨空白已完成」正例，不對兩種 profile 套同一條規則。

**V053-5d631ff-6 [High] `realhw/cases/p1_handoff.py:108-119,211-230` — 本次 minicom 沒有開到 tty，交接案例仍可能 PASS。**  
`_wait_holder_opened()` 的 `False` 被忽略；RPC 的 holder PID 與 pane 樹無交集時，又退回接受全部外部 PID。以 pane 樹 `{1000,1005}` 和不相關的 `pids=[9999]` 呼叫正式選取函式，實得 `[9999]`。若本次 minicom 開啟失敗，旁觀行程 9999 恰好持有 tty 並在 15 秒內自行退出，就會依序看到 `DEVICE_STILL_HELD`、holder 退出、COM1 回 READY、COM0 正常，最後 **PASS**。這些事實都不能證明本次建立的 minicom 完成過交接。  
**修法：**開啟等待必須回傳本次實際持有該 tty 的 PID 集合；沒觀測到就 FAIL。有 RPC PID 時要求與已觀測集合相符；RPC 沒有 PID 時仍可用先前確認持有該 fd 的本次 PID，不以整個 pane 樹或旁觀 PID 代替。新增「minicom 未開啟、旁觀 holder 自行退出」必紅測試。

## 既有碼待辦（不計入結論）

- 新增 pytest 節點的 L1 登記依裁決由編排者整合；不與 A 表的 Stage 3 工具樹凍結混算。
- 0.5.2 的 `p1-cmd-file` 失敗與兩支 F7 SKIP 仍照原分類追蹤，不以修改案例預期值收斂。
- standalone 無 tag 清掃路徑本輪未改，不重列 finding。

## 對裁決的異議（不計入結論）

T3 brief 對 `p1-con-busy` 寫「human 行已送出且還在途」，而原案例要求單次 `interactive-open` 回 `SESSION_INTERACTIVE_BUSY`。依 BC-27，剛按 Enter、行仍在途且未卡住時，正確答案是 `SESSION_BUSY`。兩者不能作為同一時點的斷言。建議明訂兩個觀測點：先證明本次 human TX 已送出，再等新 prompt 結案，最後於 human-active 視窗內做原斷言。本審查未以此文字衝突另計 finding。

結論：需修正