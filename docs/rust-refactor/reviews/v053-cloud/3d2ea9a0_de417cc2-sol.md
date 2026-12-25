> 審查者：gpt-6.2-astra（pi API，擁有者 2026-12-25 指定）

## A 前輪 finding 核對

| 編號 | 原嚴重度 | 狀態 | 累計未修輪數 | 說明 |
|---|---|---|---:|---|
| V053-767220f-1 | High | 已修 `476456ab`、`fddb1a8e` | 0 | 五個容器分片與 rm-topo 的規劃未變；入口與分片測試通過。 |
| V053-767220f-2 | Medium | 已修 `476456ab` | 0 | 容器家目錄與初始化失敗路徑未變。 |
| V053-767220f-3 | Medium | 已修 `e3b4e5eb` | 0 | 子報告的 PASS 仍不能蓋過步驟的非零結束碼。 |
| V053-767220f-4 | Medium | 依裁決不處理 | 0 | fix4 brief 已明定 Stage 3 工具樹摘要在執行時產生。 |
| V053-767220f-5 | Medium | 已修 `476456ab` | 0 | 清理仍依本輪精確名稱與標籤，不影響旁案容器和網路。 |
| V053-767220f-6 | Medium | 已修 `c86ad7ed` | 0 | 共用來源檢查未變。 |
| V053-767220f-7 | Low | 未修 | 5 | `de417cc2` 已修正普通目錄在 `umask 000` 下開放給 other 的問題。但父目錄若有具名預設 ACL，新目錄的 `0700` 只會遮住繼承項目；新增 UID 1000 時會重新啟用它。已用真實 ACL 驗證，詳見 B。 |
| V053-767220f-8 | Low | 已修 `476456ab` | 0 | rm-topo 仍從各拓樸紀錄取得實測 daemon 身分，不以 manifest 代填。 |
| V053-767220f-9 | Low | 已修 `476456ab` | 0 | 環境排除未擴張；執行中的 SKIP 仍不算通過。 |
| V053-767220f-10 | Low | 已修 `476456ab`、`734e6f6f` | 0 | 一般分片仍優先採用候選 profiles，並拒絕缺漏或不符的摘要。 |
| V053-767220f-11 | Low | 已修 `734e6f6f` | 0 | 未恢復寫出無人讀取的 `plan.json`。 |
| V053-dab4b0c-1 | High | 已修 `e3b4e5eb` | 0 | shell 入口仍保留建置、分片及彙整的失敗結束碼。 |
| V053-dab4b0c-2 | High | 已修 `3750813b`、`e12f4194` | 0 | 分片不能借用另一分片的案例或受測物量測。 |
| V053-dab4b0c-3 | Medium | 已修 `974cb114`、`fcf7c041` | 0 | Python 固定啟動檔正例與摘要模式不符的反例均通過。 |
| V053-dab4b0c-4 | Medium | 已修 `19d35c4a` | 0 | 證據複製失敗仍傳到彙整端。 |
| V053-dab4b0c-5 | Medium | 已修 `0ae7ca4c`、`3d2ea9a0` | 0 | PASS 依 daemon 的拒絕回覆，不依固定睡眠；0.2 秒只用於再次詢問。 |
| V053-dab4b0c-6 | Medium | 已修 `cb350c57`、`9ecde3fc` | 0 | 交接前核對實際 tty holder 的路徑未變，相關測試通過。 |
| V053-dab4b0c-7 | Medium | 已修 `5d631ffb` | 0 | 可攜 fake-board 測試通過；不據此宣稱原生 Windows 已實跑。 |
| V053-5d631ff-1 | High | 已修 `e12f4194` | 0 | 缺片、錯片、未知及重複子報告仍被拒絕。 |
| V053-5d631ff-2 | High | 已修 `184c23d7`、`87074e65` | 0 | 每個 PASS 拓樸仍須有自己的 profiles 量測。 |
| V053-5d631ff-3 | High | 已修 `fcf7c041` | 0 | 仍由候選決定核對 `image_sha256` 或 `runtime_sha256`。 |
| V053-5d631ff-4 | Medium | 已修 `9e0a3161` | 0 | 不讀 WAL，且拒絕回覆於 30.11 或 31.0 秒才處理時均判 FAIL。 |
| V053-5d631ff-5 | Medium | 已修 `3d2ea9a0` | 0 | 案例不再自行解析 prompt 或選擇 template。 |
| V053-5d631ff-6 | High | 已修 `9ecde3fc`、`bb816c68` | 0 | pane 行程樹、實際 tty fd 與 RPC holder 的核對保留。 |
| V053-87074e6-1 | High | 已修 `734e6f6f` | 0 | 即使子報告量測完整，候選漏 `profiles_sha256` 仍會被拒絕。 |
| V053-87074e6-2 | Medium | 已修 `9e0a3161` | 0 | 每次呼叫受剩餘時間約束；唯一成功分支也再次核對同一個截止時間。 |
| V053-87074e6-3 | Medium | 已修 `3d2ea9a0` | 0 | 正式案例只依 `interactive-open` 回覆判定，不查 profile 或 WAL。 |
| V053-3d2ea9a-1 | Medium | 已修 `9e0a3161` | 0 | 前輪的 30.11 秒反例已轉為 FAIL 並保留原始回覆；29.99 秒的對照組仍 PASS。 |
| V053-3d2ea9a-2 | Medium | 已修 `de417cc2` | 0 | 純 rm-topo 不呼叫 `setfacl`，可進入主機端 runner；需要掛載 `/out` 的分片在 ACL 失敗時仍以 rc 3 拒跑。 |

## B 新發現

1. **候選漏欄：五個指定入口都會拒絕。** 已追查 `verify-bundle`、獨立 `measure-profiles`、容器分片、rm-topo 與 `aggregate`。候選須提供 64 碼小寫十六進位的 `components.assets.profiles_sha256`；彙整先驗候選，不會以各片完整的量測補足候選漏欄。對應負測通過。
2. **`p1-con-busy`：未發現 agent 拿到操作權卻判 PASS 的路徑。** `ok:true` 先於錯誤碼判斷，一律 FAIL；正式案例在 `finally` 依取得的 `interactive_id` 收回 lease。唯一 PASS 是期限內處理到 `SESSION_INTERACTIVE_BUSY`。回覆正常但處理逾期，以及呼叫本身逾時，兩條負向路徑均已實跑。

審查使用 pi API `gpt-6.2-astra`，已讀完整 fix4 brief，逐一檢查 `9e0a3161`、`de417cc2`。區間無 merge，HEAD 與 `feature/v053-testpilot` 均為 `de417cc2`。下表 `light-slot` 為 `~/b-log/rust-refactor/exec/v053/bin/light-slot`；pytest 均設 `PYTHONDONTWRITEBYTECODE=1`、保留 conftest，依序執行。

| 實際命令 | 最後一行／結果 |
|---|---|
| `light-slot python3 -m pytest -q -p no:cacheprovider tests/test_docker_testpilot.py tests/test_realhw_cases.py` | `154 passed in 26.13s` |
| `light-slot python3 -m pytest -q -p no:cacheprovider tests/test_v053_testpilot_subject.py tests/test_resource_markers.py` | `75 passed in 145.34s (0:02:25)` |
| `light-slot python3 -m pytest -q -p no:cacheprovider --basetemp="$CARGO_TARGET_DIR/ acl-review-72107" tests/test_docker_testpilot.py -k '3d2ea9a_2_container_suite'` | `2 failed, 113 deselected in 1.36s`，見下方新 finding |
| `python3 -B -m policy_check --repo .` | 25 pass、0 fail、2 warn（R-19、R-22）；最後一行 `133 code(s) across 2 namespace(s) documented.` |
| `python3 -B -m tools.contracts check` | `ok:true`、`findings:[]` |
| `python3 -B tests/acceptance/regen_lock.py --check` | `[regen_lock] OK：L1 必要集合鎖結構正確` |

**V053-de417cc-1 [Medium] `tests/test_docker_testpilot.py:2945–2946` — 暫存路徑含空白時，兩支新增 ACL 回歸測試會假失敗。** `_acl_env` 把 `acl_log` 未加引號地插入 shell 重新導向 `>> {acl_log}`。以合法、含空白的 `--basetemp` 實跑，拒跑案例已正確得到 rc 3 與預期診斷，卻在第 2995 行因找不到 `setfacl.log` 失敗；授權案例也在第 3013 行讀取同一記錄時得到 `FileNotFoundError`。這不是要求測試更嚴：同一個正式入口行為，只換暫存路徑就讓指定驗收測試由綠轉紅。**修法：** 產生替身時將重新導向目的地寫為 `>> {shlex.quote(str(acl_log))}`，再以含空白的 `--basetemp` 重跑上述兩案；不用改正式腳本或放寬斷言。

**A 表未結 Low 的實測依據：** 在隔離目錄對父層設 `setfacl -m d:u:43210:r-x`，再依 `scripts/docker/run-testpilot.sh:177–180` 執行 `mkdir -p -m 0700` 與 `setfacl -m u:1000:rwx`。`getfacl -cpn` 顯示 UID 43210 先是 `r-x #effective:---`，加完 UID 1000 後變為有效的 `r-x`。因此 `umask 000` 的原反例已修，但「新建輸出目錄只額外授權 UID 1000」尚未完全成立。可只對**本次新建**的容器輸出目錄清除繼承的 access/default ACL、確立 `0700`，再授權 UID 1000；不要清除使用者既有目錄的 ACL。

`git diff --check 3d2ea9a0..de417cc2` 與結束時 `git status --short` 均無輸出。未重跑 Docker、bundle、完整 pytest 或實體 UART。

## 既有碼待辦（不計入結論）

- 新節點的 `coverage_map` 與 L1 鎖依裁決由編排者整合。
- 唯讀核對上輪 `~/.cache/serialwrap-cargo/v053-tp/tp-runs/fix4-full86-20261225t180519z/testpilot-report.json`：該報告屬於 `3d2ea9a0`，不是本輪 HEAD。86 案為 **65 PASS、1 FAIL、2 SKIP、18 環境不支援，整體 FAIL**；漏跑、重複、未知均為 0。`p1-cmd-file` 的 FAIL 與兩支 F7 的 SKIP 仍待追蹤。

## 對裁決的異議（不計入結論）

無。

結論：需修正