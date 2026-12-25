> 審查者：gpt-6.2-astra（pi API，擁有者 2026-12-25 指定）

## A 前輪 finding 核對

| 編號 | 原嚴重度 | 狀態 | 累計未修輪數 | 說明 |
|---|---|---|---:|---|
| V053-767220f-1 | High | 已修 `476456ab`、`fddb1a8e` | 0 | `scripts/docker/run-testpilot.sh:72-79` 改用小寫映像名並縮短拓樸主機名。`tests/test_docker_testpilot.py:632-723` 的命名與建置失敗測試通過；兩份全量報告都有成功建置及五個分片的結果。 |
| V053-767220f-2 | Medium | 已修 `476456ab` | 0 | `tools/docker/testpilot.Dockerfile:51-52` 建齊 `.local/share` 並遞迴更正擁有者；`scripts/docker/run_testpilot_container.py:640-646,759-789` 將初始化包進錯誤處理。初始化故障測試與兩輪實跑子報告都支持修正。 |
| V053-767220f-3 | Medium | 未修 | 1 | 舊報告拒收、`run_id` 核對均已修，對應負向測試通過。但「子步驟非 0 一律寫進報告並判 FAIL」仍不成立。我以本輪假 Docker 夾具重現 **入口非 0、報告卻 PASS**，見 B-1。 |
| V053-767220f-4 | Medium | 未修 | 1 | 兩次 86 案結果可追溯至 `fddb1a8e`，不是 `dab4b0c6`；兩者之間只有文件與 fragment，故實跑可作為本輪程式證據。`dab4b0c6` 也已補文件及 fragment。剩餘缺項是 A6 明訂的同 PR 凍結雜湊與 revision：`476456ab` 改了兩個 `realhw/cases/` 檔及 `tools/docker/`，本範圍沒有對應凍結更新。這不是 L1 節點登記：`tools/stage3/ab_manifest.py:38-39,2529-2533` 明列 L2/L3 的受管工具樹及舊樹摘要的拒收條件。 |
| V053-767220f-5 | Medium | 已修 `476456ab` | 0 | `scripts/docker/run_rm_topo.py:131-138` 自產 16 碼資源標記，不再退回 `rhw<pid>`；入口另依精確 label 收尾。標記傳遞與旁觀資源保留測試均通過。內層既有 sweep 仍是**按隨機標記的名稱過濾**，不是所有層都改成 label。 |
| V053-767220f-6 | Medium | 已修 `c86ad7ed` | 0 | `tests_testpilot/test_testpilot_plugins.py:1216-1250,1419-1450` 現在讓正式 L2 測試與負向測試共用同一產生器，後者真的製造來源不符。含此案的測試檔實跑 26 passed。 |
| V053-767220f-7 | Low | 未修 | 1 | 預設輸出已移至工作樹外，對應測試通過；但 `scripts/docker/run-testpilot.sh:170-176` 在主機 UID 非 1000 時仍對使用者指定的既有輸出目錄做 `chmod 0777`。本機 UID 1000 的成功結果不能證明另一分支已收斂權限。 |
| V053-767220f-8 | Low | 已修 `476456ab` | 0 | `tools/docker/remote_tunnel_test.sh:303-318` 輸出量測值；`scripts/docker/run_rm_topo.py:171-192` 不再用 manifest 補值。已核對 `rm-topo-direct/direct.log` 的量測列及「無量測不得補值」測試。跨分片核對與 Python 啟動檔另有 B-2、B-3。 |
| V053-767220f-9 | Low | 已修 `476456ab` | 0 | `scripts/docker/run_testpilot_container.py:453-504,569-577` 將白名單外的環境排除判 FAIL；逐列無 FAIL/SKIP 而 CLI 非 0 或報告 overall 非 PASS 時，留下執行器錯誤。非預期缺 tmux 的負向測試通過。 |
| V053-767220f-10 | Low | 已修 `476456ab` | 0 | `scripts/docker/run_testpilot_container.py:64-131` 優先使用候選資產並核對 profiles 樹摘要。竄改 profile 的測試通過；兩份實跑報告都是 `profiles_source=bundle:py`、`tools_source=bundle:py`。這項證據限於有提供該資產的候選包。 |
| V053-767220f-11 | Low | 未修 | 1 | 無限持鎖重試已改為有界，暫存目錄清除也有斷言（`tests/test_docker_testpilot.py:1127,1211-1239`）。剩下 `scripts/docker/run-testpilot.sh:178-179` 的 `plan.json`：現在有寫，但執行及彙整都不讀，結束便刪除。 |

**審查清單與實跑證據**

1. **範圍與測試。** 核對 detached HEAD `dab4b0c6` 及指定範圍內五個 commit，無 merge commit；結束時 `git status --short` 無輸出。以下兩個修改過的 Python 測試檔均分別經指定 `light-slot` 執行，保留 conftest。未重跑完整 pytest、Docker、bundle 或實體 UART。

   | 命令（省略共同的 `light-slot` 前綴） | 本次實跑最後一行 |
   |---|---|
   | `python3 -m pytest -q -p no:cacheprovider tests/test_docker_testpilot.py` | `43 passed in 6.25s` |
   | `~/b-log/rust-refactor/exec/v053/tp-venv/venv/bin/python3 -m pytest -q -p no:cacheprovider tests_testpilot/test_testpilot_plugins.py` | `26 passed in 2.06s` |

2. **三個指定負向情境都沒有得到 PASS。** 錯誤或遭竄改的 bundle 在 Docker 前被拒（`tests/test_docker_testpilot.py:186-207`）；殘留子報告使入口回 2，錯 `run_id` 的報告不採用（`:768-829`）；假 Docker 回 0、唯一案例為 SKIP 時，入口仍非 0，報告為 FAIL、passed=0（`:865-929`）。這三個成功的負測沒有涵蓋「**本輪有效**子報告已寫完，隨後執行器非 0」。
3. **旁觀容器與網路。** `tests/test_docker_testpilot.py:1021-1128` 以有狀態的假 Docker 同時放入別人的容器、同前綴容器與網路；故障清理後，旁觀集合不變，本輪資源已清。`realhw/cases/remote.py:149-164` 的內層呼叫確實收到隨機 tag。這是本輪獨立的替身測試證據，不是本輪在真 Docker 上做的盤點。
4. **86 案分類。** 已直接比對 `~/.cache/serialwrap-cargo/v053-tp/tp-runs/{full-run1-20261225t091944z,full-run2-20261225t094732z}/testpilot-report.json`。兩輪逐案 ID、狀態、分類與原因碼一致；候選皆為 Rust `0.5.2`、指紋 `aec89de8f976`。兩輪都是 **FAIL：65 PASS、1 FAIL、2 SKIP、18 環境不支援；漏跑、重複、未知皆 0**。耗時分別為 1589.29、1576.21 秒。
   - **18 支排除有對應前置條件**：F5 一支、F9 八支、P1 restart 兩支需要真重開或 bootloader，不能以重啟 ash 冒充（`f05_console_coexist.py:440-445`、`f09_boot_uboot.py:61,128,234,349,421,560,1005`、`f09_brcm_reboot_login.py:86`、`p1_restart.py:91,148`）。F4 一支要 Windows com0com，F8 一支要舊版實際監管環境，P1 hotplug 兩支要 USB 插拔；其餘 rm-live 三支要 Docker 對端，而本容器禁掛 `docker.sock`（`f04_usb_reattach.py:188-193`、`f08_legacy_upgrade.py:202`、`p1_hotplug.py:172,225`、`remote.py:306-312,386-392,439-445`）。未見把少裝一般工具或執行中 SKIP 混入這 18 支。
   - **其餘三支未通過沒有被藏起來**：`p1-cmd-file/pull.json` 是 `TRANSFER_TIMEOUT`；`f7-larger-file-not-truncated` 兩板均為 transfer timeout；`f7-push-stop-midline-clean-restart` 未觀察到在途 push。前兩項與 `session_core/file_xfer.rs:229-236`、`file_transfer.rs:476-501` 的總時間預算一致。最後一項的原始結果只證明「未觀察到」，不是半行停滯測試通過。
   - 抽查 12 支 PASS 的原始證據，涵蓋 F1 的 limits／切換 cwd／拒絕換行、F3 兩個錯誤案例、F4 背景 result-tail、F5 第二個 console、F6 雙板時間線，以及 `p1-cmd-modes`、`p1-con-busy`、`p1-ho-cycle`、`p1-rst-daemon`。可見實際 RPC 錯誤碼、WAL 範圍、console 列表、交接回應及 PID `20→2499`，不是只讀總表的 PASS 字樣。
5. **案例斷言。** `realhw/cases/p1_console.py:129-142` 補 Enter 符合 BC-27，未將 `SESSION_BUSY` 放寬為可接受；`realhw/cases/p1_handoff.py:81-104` 仍要求外部持有時回 `DEVICE_STILL_HELD`、之後 COM1 回 READY 且 COM0 不受擾。兩輪容器裡兩案皆 PASS。**未發現放寬這些斷言，但這不等於已證明實機上的等待條件正確**，見 B-5、B-6。

## B 新發現

**V053-dab4b0c-1 [High] `scripts/docker/run-testpilot.sh:238-244,275-279` — 子步驟失敗被寫成成功。**  
`if ! command; then rc=$?` 取得的是 `!` 反相後的 0。以本輪假 Docker 夾具送出 run_id、候選身分與 PASS 列皆有效的子報告，再讓 `docker run` 回 **125**：實際 `steps` 寫 `container-regression=0`、`integrity_errors=[]`、`overall=PASS`；只有外層 shell 回非 0。這是 A-3 尚未封住的路徑。**修法：**兩處都改成 `if command; then rc=0; else rc=$?; …; fi`。將此情境加到**入口端**測試，同時斷言 JSON、Markdown 為 FAIL 且保留 125；不要只對彙整器手動傳 `--step …=1`。

**V053-dab4b0c-2 [High] `scripts/docker/testpilot_report.py:673-700` — 一個分片的 C8 身分可以替另一個未量測的分片過關。**  
實測彙整兩份同 run_id 的子報告：`f1-limits-queryable` 有正確身分，`rm-topo-direct` 有 PASS 列但 `subject={}`。預期後者證據不足；實際是 **`overall=PASS total=2 pass=2`、rc=0**。`run_rm_topo.py:171-192` 同樣把各拓樸量測合併，無法指出哪個 PASS 拓樸完全沒有量測。**修法：**對每份有執行結果的子報告分別核對候選；每個 PASS 拓樸也必須在自己的 log 中取得有效量測。缺量測的既有 FAIL 可保留 FAIL，不得借用旁案的身分。

**V053-dab4b0c-3 [Medium] `tools/docker/remote_tunnel_test.sh:306-316`、`scripts/docker/run_rm_topo.py:178-190` — Python 啟動檔量測在報告途中遺失。**  
對 C10 已有的 `ok_launcher` 情境，`/proc/<pid>/exe` 是主機 Python，其 SHA 與候選 `py/bin/python3` 啟動檔本來就不同（`tests/test_v053_c10_carryover.py:345-355`）。容器內分類可以通過，但新增的量測 JSON 和 rm-topo 子報告只保留 `image_sha256`；單跑 rm-topo 到彙整時，`realhw/subject.py:140-151` 便拿主機直譯器 SHA 與候選 runtime SHA 比，將正確候選判錯。**修法：**對啟動檔模式保留實測的 `runtime_sha256`，從容器量測一路傳到逐分片核對；將 `ok_launcher` 正例延伸到最終彙整，不以「通過腳本的第一個斷言」為止。

**V053-dab4b0c-4 [Medium] `scripts/docker/run_testpilot_container.py:506-525,568-569` — 一般證據檔複製失敗仍可出 PASS。**  
本次對正常 `report.json` 注入 `copy2 → PermissionError`，helper 正常返回，目的端沒有該檔。呼叫端接著解析的是**容器內原檔**，不是匯出的副本；因此可交付 PASS 摘要，卻沒有相應原始證據。**修法：**只排除已辨認的 symlink、socket、裝置節點；一般檔案的讀取、走訪或複製錯誤須帶相對路徑進 `runner_errors`，並使彙整失敗。

**V053-dab4b0c-5 [Medium] `realhw/cases/p1_console.py:132-136` — 固定等 1.5 秒不能證明 human 行已完成。**  
若實板在 Enter 後 2 秒才回 prompt，第 1.5 秒的 `interactive-open` 按 BC-27 **應該**回 `SESSION_BUSY`，案例卻因未得到 `SESSION_INTERACTIVE_BUSY` 而 FAIL。完整行是由 TX 邊界之後的 prompt 結案，不是按 Enter 當下就結案（`crates/sw-core/src/session_core/human_gate.rs:3-8`）。**修法：**以本次 TX 之後的新 RX 確認命令輸出與新 prompt，再於 60 秒 human-active 視窗內做原本的單次斷言；加一格延後 prompt 的測試。

**V053-dab4b0c-6 [Medium] `realhw/cases/p1_handoff.py:85-96`、`tests/test_docker_testpilot.py:1297-1302` — 等的是 pane PID，不一定是持有 tty 的 PID，新增測試又替換掉整段等待。**  
例如 tmux pane 的 shell 派生 minicom：shell 在 `kill-session` 後先退出，minicom 再花 3 秒關 tty。此時 helper 看見 pane PID 已消失便返回，第二次 attach 仍得到 `DEVICE_STILL_HELD`，健康產品被判 reclaim timeout。第一次拒絕的實際回應已提供 `pids`。此外，即使把 `_wait_pid_exit` 本體改成直接返回，新增測試仍綠。**修法：**以 `DEVICE_STILL_HELD.pids` 與本次建立的 holder 對應後等待實際持有者退出；逾時明報仍在的 PID。以可控的行程狀態測「pane 先退出、holder 後退出」，不要 mock 掉被驗證的等待函式。

**V053-dab4b0c-7 [Medium] `tests/test_docker_testpilot.py:1209-1213` — 新的 `core_portable` 測試無法在原生 Windows 載入。**  
測試在 monkeypatch 前就匯入整個 `fake_board.py`，其模組頂層直接匯入 `fcntl`、`pty`、`termios`（`scripts/docker/fake_board.py:24-32`）。Windows 的 `-m core_portable` 會在這個新 item 得到 `ModuleNotFoundError`，尚未測到 CPR 或重試邏輯。這是依匯入路徑判定，未宣稱跑過 Windows。**修法：**把純位元組過濾與有界重試邏輯拆成無 POSIX 頂層相依的單元，保留可攜測試；真實 PTY 接線另以 POSIX 測試負責，不以 SKIP 縮小分母。

## 既有碼待辦（不計入結論）

- 新增的 22 個 pytest item 由編排者處理 L1 節點登記；這與 A-4 的 Stage 3 工具樹凍結是兩件事。
- `realhw/cases/remote.py:66-76` 的 standalone 無 tag 清掃仍是既有問題。本輪入口已自產 tag，未把 standalone 問題重算成新 finding。
- 0.5.2 的大檔 pull 總時間上限，以及 `f7-push-stop-midline-clean-restart` 與互動式行編輯器的相容性，保留為獨立追蹤；不以修改案例預期值來取得全綠。

## 對裁決的異議（不計入結論）

無。

結論：需修正