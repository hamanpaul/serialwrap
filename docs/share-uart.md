# 單一 UART 分享（issue 414）

怎麼分享、連線、停止與安全須知見[分享一條 UART](share.md)；本文是設計與驗證界線。

S1～S17 與第 9 節七項建議均已核可。本文保留完整設計，**連線端、分享端、免安裝 bootstrap、發行打包與停止後補清都已實作，端到端流程已在 Linux 以替身環境驗證，Windows 專屬行為已在原生 Windows（com0com、假隧道）驗證；真公網、實體 UART、Tera Term 操作與標準使用者環境仍未驗**。

| 範圍 | 狀態與界線 |
|---|---|
| W2：S1～S5 | 已實作 daemon 啟動限制、共用開埠守衛、排除規則、私有路徑、忙碌退避及 endpoint pipe；Rust 替身可驗證；占用與開埠已在原生 Windows 的 com0com 驗證，實機證據待補。 |
| W3：S7～S9、S12、S14 | 獨立 `serialwrap-share` helper 已實作內層 TLS 1.3、一次性 probe／invite、續連替換、撤權與嚴格方法投影；本機假 provider／daemon 可驗證。 |
| W1 | 原生 Windows 的程序、權限、COM 與 console 行為已驗證；公網隧道的可行性尚未驗證。 |
| W4 | WSL／Linux 臨時 bench 已接入獨立 helper：私有 pipe、owner-only Unix socket、benches、close、resume 與 submit 不重送。分享端正式停止時，閘道對已認證的連線送出 `ended`；沒有收到通知的斷線不能推論已結束。 |
| W5 | Windows 分享端 `serialwrap share`／`share stop`／`share status` 已接入：supervisor 狀態機、限目前使用者的工作目錄與停止通道、Job Object、固定 Telnet URL、COM 被占用時指出能證明的占用者、公開入口自測後才公布連線碼、RX 紀錄處置。Linux 以假 daemon／假隧道跑完整流程；Windows 專屬行為已在原生 Windows 執行通過（見〈W5 驗證界線〉）。 |
| W6 | 免安裝 bootstrap、發行 bundle 納入分享用執行檔、行程身分核對與可續做的補清已實作。bootstrap 以本機假 mirror 與 Linux 的 PowerShell 7 執行；平台區段（ACL、Windows PowerShell 5.1 與 pwsh）由 Windows CI 執行通過（見〈W6 首次使用與打包〉）。 |
| W7：端到端與發布門檻 | 發布門檻三項（其他 COM 零開埠、未授權或已撤銷零派送、合法命令與本機 console 同步可見）已在 Linux 以替身環境執行，證據取自 daemon 與板子端的紀錄；哪些是替身見〈W7 驗收對照〉。原生 Windows 已在 com0com 上執行；真公網、實體 UART、Tera Term 與標準使用者環境**尚未執行**，逐條見〈W7 驗收對照〉。 |

W2 的私有啟動介面為 `serialwrapd --share-device COM5 --share-root <既有絕對私有根> --share-report-pipe <繼承的寫入 pipe handle> --share-generation <32 位十六進位世代>`。四項必須一起提供；`--share-device` 只接受 `COM1`～`COM65535`，可忽略大小寫，不接受路徑或前置零。這些參數供 supervisor 使用，不改 Python 0.4.x CLI 或既有 help golden。

私有根須包含 `profiles/`，恰有一個顯示 COM 與 `device_by_id` 都等於所選實體 COM 的 target。可提供 `config/config.yaml` 的 Windows 排除設定；虛擬 console 配對中的兩埠仍屬排除範圍，分享 daemon 不開這些配對埠。`log_dir`、`env_file` 若有指定，必須在私有根內。繼承的 `SERIALWRAP_*`、`XDG_*` 與一般使用者根全部重新解析為私有根內的路徑，不讀寫一般 daemon 的 endpoint 或設定。沒有 `--share-device` 時沿用既有啟動流程。

daemon 自己持有 `127.0.0.1:0` 的 listener，綁定成功後僅透過私有 pipe 寫一行 `{"endpoint":"tcp://127.0.0.1:<實際非零埠>","generation":"<世代>"}`，再關閉該 pipe；不先探測空埠。每次開埠前重新比對同一個不可變 COM 與排除規則。已觀察到的裝置消失、USB 身分改變或排除查核失敗時撤銷這個 daemon 並停止，不把相同 COM 名稱的新裝置當成舊分享。忙碌退避從 100 ms 倍增到上限 2 秒，取消即停止。daemon 不查占用者；由分享端查詢，證明不了就顯示「持有者未知」（見〈占用者情況表〉）。

Z3 要求 TLS／WebSocket 僅連入獨立 helper，兩支主執行檔體積增加合計不得超過 65,536 bytes（整個 issue 累計）；TLS／WebSocket 相依只在 `sw-share` crate；主 CLI 與 daemon 不依賴 helper。Z4 要求測試只用本機假 provider，不出網、不啟動真正 cloudflared。契約的行為變更／覆蓋矩陣與 acceptance 凍結鎖留待整合階段統一登記，本輪不改動。

## Windows 分享端（W5）

`serialwrap.exe` 先找同目錄的 `serialwrap-share.exe`，沒有時改用同一安裝根、同版本的 `versions\<版本>\bin\`；`serialwrapd.exe` 與 `serialwrap-share.exe` 同目錄。`cloudflared.exe` 可放在程式同目錄，或分享工作目錄（見本節最後的〈工作目錄〉；安裝版的程式目錄有完整性清單，不能放額外檔案）。隧道程式固定為 cloudflared 2026.12.2 Windows amd64，SHA-256 必須是 `6957105acaf646bd45a85f651057bde93738a7124dc41d6324f8abfe530a7264`；不符就不執行，也不開啟任何 COM。

```console
PS> serialwrap share COM5 --profile prpl-template --baud 115200
PS> serialwrap share status
PS> serialwrap share stop --keep-log D:\logs\com5.txt
PS> serialwrap share stop --discard-log
```

| 參數 | 行為 |
|---|---|
| `COMx` | 省略時列出可分享的 COM 供選擇；沒有終端時回 `INVALID_ARGS` 並列出候選，不猜測。等待選擇時就可以從另一個視窗 `share stop`；Ctrl+C 與直接按 Enter 都會取消，不開啟任何 COM。排除規則沿用既有 `config.yaml`，只讀不寫；命中回 `SHARE_DEVICE_EXCLUDED`。 |
| `--profile 名稱` | 內建 template 名稱（例如 `prpl-template`）。沒有指定就用 `others-template`，不登入、不探測，**遠端只能觀看**；指定後要等狀態為 `READY` 才接受遠端命令。 |
| `--baud 數值` | 優先於 template 的 baud。 |
| `--json` | stdout 只有一份成功或失敗物件；成功欄位為 `ok`、`com`、`state`、`capabilities`、`console_url`、`connect_command`、`connect_stdin_command`、`connection_code`、`expires_at`、`stop_command`。`connect_command` 是可直接貼上的一行，`connect_stdin_command` 與 `connection_code` 把指令與連線碼分開；`connect_command` 與 `connection_code` 都是秘密。進度一律在 stderr。 |
| `--keep-log 檔案`／`--discard-log` | 結束時匯出或丟棄這次所選 COM 的 RX 文字。目的檔不可已存在，不能放在分享的工作目錄內（那裡會隨清理移除），也不能是 `COM7`、`NUL` 等裝置名稱。被拒絕時來源仍保留，換一個位置再執行 `share stop` 即可。`share stop` 明確給了選項時，以它取代啟動時的選項。都沒給時，有終端就詢問，沒有終端就保留待選，之後用 `serialwrap share stop` 加其中一個選項處置。 |

**順序。** 核對隧道程式 → 啟動只開所選 COM 的隔離 daemon，等到 `READY` 或 `ATTACHED` → 本機 console 入口與閘道就緒 → 隧道就緒 → 從公開入口連回並查到同一個 COM → 確認 daemon、隧道與 console 仍可用 → 才印連線碼。COM 被占用時指出能證明的占用者並持續等候，放開後自動接手。任何一步失敗或取消都會撤權並停止子程序，不印連線碼。

**本機 console。** 分享期間固定為 `telnet://127.0.0.1:<port>`，優先用 `47000 + COM 編號`，被占用就由系統配埠；公布後不再改變。Tera Term 可執行 `ttermpro.exe 127.0.0.1:<port> /nossh /T=1`。daemon 重建時現有連線會關閉，用同一個 URL 再連即可；未連上期間的按鍵不保留也不補送。終端或 daemon 任一邊先結束時，另一邊還在路上的內容照送，最多五秒。停止分享時不必先關終端：停止一開始就不再把按鍵送到板子，已經到達的輸出送完就關閉；終端不收或板子一直輸出時，兩秒後不再轉送，再等終端半秒就結束。

**停止。** Ctrl+C、`serialwrap share stop`、八小時到期都走同一個順序：先撤銷邀請、續連權與現有連線，再停隧道、本機 console 與 daemon，最後才詢問 RX 紀錄。supervisor 被強制結束時，閘道隨行程消失，其餘子程序由 Job Object 結束；留下的 RX 紀錄用 `serialwrap share stop` 處置。不能確認子程序已結束時回 `SHARE_CLEANUP_PENDING`，不宣稱 COM 已釋放。一個停止命令只處置它一開始看到的那一場：輪到它處置時若已換成下一場，就保留並說明，不刪除也不匯出下一場的紀錄。

**執行中異常。** 隧道程式結束時撤銷遠端授權並保留本機 console，要恢復遠端須重新分享（新隧道的 hostname 不同）。隔離 daemon 結束時，只有 USB 序號足以辨識而且相同（多通道 FTDI 還要是同一個通道），才用原 URL 與原授權重新接上；接上之後會再核對一次，通過前不派送任何遠端命令；沒有可辨識序號（例如 com0com 虛擬埠）、換了板子、五分鐘內沒回來或反覆結束時不沿用授權；登錄讀不到時同樣不沿用，但會說明是讀不到，不說成換了板子；受邀者會看到 `SHARE_DAEMON_DOWN`，五分鐘後自動停止。

| 結束碼 | 意義 |
|---|---|
| `0` | 公布後正常停止或到期 |
| `1` | 失敗；`error_code` 可分辨原因 |
| `2` | 參數錯誤 |
| `130` | 公布前取消 |

| 錯誤碼 | 意義 |
|---|---|
| `SHARE_UNSUPPORTED` | 不是 Windows，或找不到隨附的 `serialwrap-share.exe` |
| `SHARE_DEVICE_EXCLUDED` | COM 被排除、無法確認可以分享，或裝置已不是開始時的那一個；訊息會說明是哪一種，見〈拒絕原因〉 |
| `DEVICE_NOT_FOUND` | 找不到指定的 COM，或沒有可分享的 COM |
| `SHARE_PROVIDER_UNAVAILABLE` | 缺少隧道程式、無法啟動，或沒有取得公開入口 |
| `SHARE_INTEGRITY_FAILED` | 隧道程式的 SHA-256 不符 |
| `SHARE_PROBE_FAILED` | 公開入口、閘道或本機 console 驗證失敗 |
| `SHARE_DAEMON_DOWN` | 隔離 daemon 無法啟動、未就緒或已結束 |
| `SHARE_CLEANUP_PENDING` | 已有一場分享、RX 紀錄待處置，或無法確認清理完成、無法確認是否還有分享 |

**工作目錄。** `<使用者設定檔目錄>\AppData\Local\serialwrap-share-<使用者 SID>`，只允許目前使用者存取；其中的記錄檔不含連線碼或任何秘密。設定檔目錄由系統依 SID 提供，不使用環境變數，所以同一個使用者的每個視窗（含提權的）都看到同一場分享；改用另一個帳號提權時是另一個使用者，看不到。

同一時間只有一個命令能處理這個目錄：分享中的 supervisor 與處置紀錄的停止命令都持有同一把鎖，直到結束。`share stop` 只處置它一開始看到的那一場；`share status` 只說證明得了的事。測試除另外註明外都在 `crates/sw-share/tests/host_process.rs`。

| 狀況 | `share status` | `share stop` | 測試 |
|---|---|---|---|
| 工作目錄不存在，或沒有記錄也沒有人持有鎖 | 沒有分享 | 成功，不動作 | `enter_at_the_port_list_cancels_and_leaves_no_record` |
| 分享正在執行，包含還在選 COM | 由分享自己回答 | 要求它停止，等它放開鎖後處置紀錄 | `secret_never_in_argv_env_logs_state_or_diagnostics_and_stop_leaves_nothing`、`another_window_can_see_and_stop_a_share_that_is_still_choosing_a_port` |
| 分享已結束，留下待處置的紀錄，沒有人持有鎖 | `active: false`、`log_pending: true` 與 COM | 依選項處置 | `killed_supervisor_leaves_no_process_and_log_can_be_settled_later` |
| 分享已結束，另一個停止命令正停在 RX 去留的詢問 | 同上，並在 stderr 說明另一個命令正在處置 | 最多等 60 秒；那個命令放開後接手，否則回 `SHARE_CLEANUP_PENDING` | `a_stop_that_is_asking_about_the_log_is_not_a_share_starting` |
| 有人持有鎖，但沒有記錄、還沒開過 COM，或分享的通道沒有回答 | 最多等數秒，仍不確定就回 `SHARE_CLEANUP_PENDING`，說明有另一個命令正在處理 | 有記錄時同上；沒有記錄時見「認不出是哪一場」 | `status_never_guesses_who_is_holding_the_share` |
| 位置無法確認（權限不足、被別的檔案占住），或記錄讀不懂 | `SHARE_CLEANUP_PENDING`，指出是哪個位置或檔案 | 同左，不停止也不刪除 | `a_place_that_cannot_be_checked_is_never_reported_as_no_share`、`an_unreadable_record_is_never_reported_as_no_share` |
| 認不出是哪一場：有人持有鎖，但還沒寫下記錄或剛換場 | 見上兩列 | 最多等兩秒；不停止也不處置，回 `SHARE_CLEANUP_PENDING`，再執行一次即可 | `src/host/native.rs` 的 `a_stop_during_start_up_never_*`、`a_stop_that_first_read_a_broken_record_never_adopts_a_later_one` |
| 另一個命令只短暫持有鎖，不論有沒有記錄 | 放開後依當下的記錄回答，不說還有別的命令在處理 | 等它放開；沒有記錄就成功、不動作，有記錄則依選項處置 | `status_answers_from_the_record_once_a_brief_holder_lets_go`；沒有記錄時是 `src/host/native.rs` 的 `a_stop_waits_out_a_brief_holder_before_deciding` |
| 等待期間換成另一場，而且仍有人持有鎖 | 不適用 | 不停止也不處置，回 `SHARE_CLEANUP_PENDING` | `stop_never_reports_success_while_another_share_is_running` |
| 取得鎖時已是下一場分享（沒有在執行） | 不適用 | 保留下一場並說明 | `stop_that_gets_the_lock_late_never_touches_the_next_share` |

另一個命令持有鎖時，`serialwrap share` 不開啟任何 COM，回 `SHARE_CLEANUP_PENDING`：分享執行中的測試是 `secret_never_in_argv_env_logs_state_or_diagnostics_and_stop_leaves_nothing`，另一個停止命令正在詢問的是 `a_stop_that_is_asking_about_the_log_is_not_a_share_starting`。

「分享已結束」的證據是：隔離 daemon 啟動過（留有 WAL），而控制通道已沒有人；控制通道先於 daemon 建立，分享結束前一直有人。查詢控制通道可能等上數秒，所以查完之後會再確認一次鎖，仍有人持有才說另一個命令正在處理。

### 拒絕原因

supervisor 與隔離 daemon 用同一套檢查。daemon 拒絕啟動時只在 stderr 印一行 `serialwrapd: SHARE_DEVICE_EXCLUDED: <分類>`；supervisor 依分類說明，不認得的內容一律換成概括的說明，不轉述原文。說明不含路徑、帳密或系統訊息。

| 分類 | 狀況 | 使用者可以怎麼做 |
|---|---|---|
| `rule` | 命中 `exclude_coms`、`exclude_usb`，或是虛擬 console 使用的埠 | 改選其他 COM，或檢查 `config.yaml` 的 `windows` 區段 |
| `bluetooth` | 藍牙埠 | 改選其他 COM |
| `registry` | 讀不到登錄中的裝置資料，無法排除它是藍牙埠、比對 `exclude_usb` 或核對是哪一塊板 | 稍後再試；持續發生時確認目前帳戶讀得到裝置登錄 |
| `identity` | 設定了 `exclude_usb`，登錄讀得到，但這個 COM 沒有 USB 身分可以比對 | 改選其他 COM，或調整該規則 |
| `changed` | 裝置已拔除、不是選定的那一塊，或無法核對 | 確認接線後重新分享 |
| `settings` | 排除設定無法完整驗證 | 檢查 `config.yaml` 的 `windows` 區段 |
| `profile` | 私有的 profile 不符合分享限制 | 回報問題；正常使用不會發生 |

藍牙埠的名稱只在登錄 `Enum\BTHENUM` 的「裝置＼實例＼Device Parameters」，所以只讀到這一層；實例下的 `Properties` 只有系統帳戶可讀，不需要也不去讀。這幾層（藍牙裝置總表、裝置、實例、`Device Parameters`）各自核對，有任何一處讀不到就拒絕所有 COM，因為無法證明選定的不是藍牙埠；Windows 允許以完整路徑直接開啟下層，下層讀得到不代表上層讀得到。沒有藍牙的電腦整個機碼不存在，視為沒有藍牙埠。測試：`a_bluetooth_adapter_with_system_only_properties_does_not_block_other_ports`、`excluded_target_fails_before_open_when_any_level_naming_bluetooth_ports_is_unreadable`、`a_computer_without_bluetooth_has_no_bluetooth_ports`、`the_reason_the_daemon_refused_the_port_reaches_the_user`、`a_refused_start_reports_one_fixed_reason_without_private_paths`。

**USB 登錄讀不到。** 讀得到但沒有 USB 身分，與根本讀不到，是兩回事。只有判斷需要身分時才會因此拒絕；一般 daemon 的掃描不受影響，讀不到仍視為身分未知。測試除另外註明外都在 `crates/sw-pal/tests/share_device.rs`。

| 狀況 | 結果 | 測試 |
|---|---|---|
| 設了 `exclude_usb`，都讀得到，這個 COM 沒有 USB 身分 | 拒絕，`identity` | `an_unreadable_usb_registry_is_not_mistaken_for_a_port_without_identity` |
| 設了 `exclude_usb`，在場裝置清單或 USB 登錄任一層讀不到，因此認不出這個 COM | 拒絕，`registry` | 同上 |
| 認得出是哪一塊；規則要比對的位置或 FTDI 序號，在這個 COM 自己的節點（或它的 USB 父節點）讀取失敗，其他欄位都符合 | 拒絕，`registry`；不當成沒有命中 | 同上 |
| 這個 COM 的欄位已查明（有值，或確定沒有值，例如 CH340 沒有序號），讀不到的是別的裝置；或其他欄位已經不符 | 照規則判斷；別的裝置讀不到不影響它 | 同上 |
| 沒有設 `exclude_usb` | 不需要身分，照常分享；認不出身分的埠只開一次 | 同上 |
| 選定的是認得出的板，daemon 啟動時讀不到身分 | 拒絕，`registry`；不說成換了板子 | `an_unreadable_usb_registry_is_not_mistaken_for_another_board` |
| 列出清單時有些 COM 因讀不到登錄而被拒 | 其餘可分享的照列；一個都不剩時才回報讀不到登錄 | `unreadable_usb_devices_are_reported_without_hiding_the_ports_that_can_be_proven`、`an_unreadable_registry_is_reported_as_such_instead_of_as_an_exclusion`（`crates/sw-share/tests/host_parts.rs`） |

### 占用者情況表

所選 COM 被占用時，supervisor 以私有參數 `port-holders` 重新執行同目錄的 `serialwrap-share`，由這個用完即丟的行程查詢占用者。它先取得這個 COM 的裝置物件名稱，再從系統的 handle 清單挑出「檔案類型、具有讀或寫資料權限、不屬於本次分享」的 handle，逐一以目前使用者的權限複製成不帶任何權限的複本並查詢物件名稱；只有名稱與該裝置物件完全相同，才算持有。指名前還要從同一個行程的權杖核對帳戶：使用者 SID 與登入方式（是否為 Windows 服務）都要和執行分享的相同，即使開得了別人的行程也不指名；系統服務一律不指名，即使分享端自己也是同一個帳戶的服務。不提權、不注入，也不影響對方。

| 狀況 | 顯示與行為 | 測試 |
|---|---|---|
| 有行程持有這個 COM 的裝置物件 | 程式名稱與 pid，一次占用只說一次；放開後由同一個 daemon 自動接手 | `an_occupied_port_names_only_a_proven_holder_and_is_taken_over`、`a_busy_com_names_its_proven_holder_and_is_taken_over_after_release` |
| 只有名稱相近的裝置、其他類型或沒有資料權限的 handle | 不算持有 | `only_the_very_same_device_object_counts_as_the_port`、`only_file_handles_with_data_access_from_other_processes_are_asked` |
| 裝置相符、對方也開得了，但屬於別的使用者、是系統服務（包括與分享端同一個帳戶的服務），或讀不到它的帳戶 | 持有者未知 | `only_a_program_of_the_sharing_account_is_named`、`a_holder_is_proven_by_the_device_object_it_has_open`（原生） |
| 權限不足，開不了對方；清單無法解讀 | 持有者未知 | `a_holder_is_proven_by_the_device_object_it_has_open`（原生）、`a_list_that_cannot_be_trusted_names_nobody` |
| 某些 handle 的名稱查詢永遠不返回 | 跳過它們，其餘照問；執行緒數與總時間都有上限，行程結束時全部消失 | `handles_that_never_answer_do_not_hide_the_others`、`threads_and_time_stay_bounded_when_nothing_answers` |
| 查詢行程五秒內沒有回答 | 結束該行程，顯示持有者未知；分享流程不受影響 | `a_holder_lookup_that_never_answers_does_not_hold_up_the_share`、`a_stuck_holder_lookup_is_ended_and_never_holds_up_the_share` |
| 查詢程式不在，或回答看不懂 | 持有者未知 | `an_unusable_holder_answer_is_reported_as_unknown` |
| 有答案之前 COM 已放開 | 直接接手，不提占用 | `a_port_released_before_the_answer_is_not_reported_as_occupied` |
| 查詢途中停止分享，或 supervisor 被終止 | 查詢行程一併結束 | `stopping_during_a_holder_lookup_abandons_it`、`a_stuck_holder_lookup_is_ended_and_never_holds_up_the_share` |
| daemon 因占用而結束（認不出身分的埠不能等候接手） | 先說出占用者，再回報原因；放開後重新分享就可以用 | `a_daemon_that_gives_up_on_a_busy_port_still_gets_its_holder_named`、`cap_windows_com__busy_port_without_usb_identity_names_its_holder_and_needs_a_new_share`（原生） |
| 占用通知與 daemon 結束都落在兩次輪詢之間，或結束之後才讀到通知 | 同上：先讀完 daemon 的輸出（最多等兩秒）再決定要不要查，恰好查一次 | `a_daemon_gone_before_the_next_poll_still_gets_its_holder_named`、`a_daemon_that_exits_right_after_reporting_a_busy_com_still_gets_its_holder_named`、`an_unidentified_busy_port_names_its_holder_before_the_share_ends`（真 daemon） |
| daemon 因其他原因結束 | 不查占用者，直接回報原因 | `a_daemon_gone_for_another_reason_is_reported_without_a_holder_lookup` |
| 重建時才被占用 | 重新查詢一次 | `a_port_taken_while_rebuilding_is_looked_up_again` |

已知限制：

- 占用的程式以同步方式開啟 COM，而且查詢當下正停在讀寫等待時，Windows 不回答那個 handle 的名稱，顯示持有者未知。
- 查詢用的複本不帶任何權限，但在查詢行程結束前（時限五秒）會讓對方開啟的裝置物件多留一會；對方剛好在這段時間放開時，接手會晚一點。
- 認不出身分的埠（例如 com0com）仍會指出占用者，但放開後不會自動接手：無法證明接回的是同一個裝置，daemon 會結束，請在放開後重新分享。

### W5 驗證界線

`crates/sw-share/tests/host.rs` 以假 daemon、假隧道、假時鐘固定狀態機順序；`host_process.rs` 以真的 `serialwrap-share` 行程配假 daemon 與假隧道，檢查停止、被殺、秘密外流與殘留行程。兩者都不連公網、不啟動 cloudflared。以下四項已在原生 Windows 11 執行通過（2026-12-28，程式由 WSL 啟動，帶有系統管理員權限；標準使用者的行為未驗）：

- `host_parts.exe` 與 `sw_pal-<hash>.exe share_host::`（建置與執行方式見〈W7 驗收對照〉）：本機 console 在終端還連著時停止、停止後輸入的按鍵不會送到板子、任一邊先結束時最後的輸出都到齊。Windows 的 `shutdown` 不會喚醒另一個執行緒中正在等待的讀取，Linux 會，所以「不會卡住」只有在原生 Windows 通過才算證明。使用 loopback，不開 COM。
- `sw_pal-<hash>.exe --ignored --test-threads=1 cap_interactive_desktop__`：Ctrl+C／Ctrl+Break 只由 supervisor 處理，子程序不受影響。
- `host_process.exe --ignored --test-threads=1 --nocapture cap_interactive_desktop__`：共兩支。一支經由 `serialwrap.exe` 啟動，核對結束碼原樣轉回，而且主 CLI 被強制結束時整場分享一併結束；另一支停在選擇 COM 的清單，核對另一個視窗的 `share stop` 立即取消它（須由主控台視窗執行，期間不要按鍵）。使用假 daemon 與假隧道，不開 COM；需設 `SW_TEST_SHARE_HOST_DIR` 與 `SW_TEST_SERIALWRAP`。清單階段的 Ctrl+C 由上一項的主控台訊號測試與 Linux 的 `ctrl_c_while_choosing_a_port_cancels` 分段涵蓋，合起來的行為須手動確認。
- `host_process.exe --ignored --test-threads=1 --nocapture cap_windows_com__`：在 com0com 上執行，共四支。三支接真的 `serialwrapd`：一支核對只開所選 COM、停止後可重新開啟；一支由 `serialwrap.exe share` 起，經受邀端命令、本機 console 同步與 `share stop`，到 COM20 可重新獨占為止；一支 `cap_windows_com__busy_port_without_usb_identity_names_its_holder_and_needs_a_new_share` 由子行程先開啟 COM20，核對顯示的名稱與 pid 就是它、分享隨即結束，放開後重新分享可用（以服務身分執行時應改為顯示持有者未知，測試依 `whoami /groups` 判斷）。第四支 `cap_windows_com__busy_port_names_its_holder_and_is_taken_over_after_release` 同樣先占用 COM20，核對放開後自動接手；com0com 沒有 USB 身分，正式 daemon 不會等候接手，所以這一支改用 `share_e2e_daemon.exe`，並以測試檔提供裝置身分。環境變數見〈W7 驗收對照〉的原生執行方式。

真公網、真 cloudflared、實體 UART 與 Tera Term 同步觀看見〈W7 驗收對照〉，維持 **BLOCKED-OWNER**。

## W6 首次使用與打包

**信任鏈。** Release 頁面的一行命令釘住 `serialwrap-share-<版本>.ps1` 的 SHA-256，下載到記憶體、核對後執行同一份 bytes。腳本由 `scripts/rust/share_bootstrap.py` 依實際發布的 Windows zip 與 tag 產生，釘住 zip、三支執行檔與 cloudflared 的固定版本位址和 SHA-256；`release_assets.py validate-assets` 會重新產生並逐位元組比對。沒有可改變下載來源的參數或環境變數。

**執行。** 下載物全部在記憶體核對通過，才在分享工作目錄（與 `serialwrap share` 相同的固定位置）下建立只限目前使用者的 `bundle-<32 位十六進位>` 並寫入。寫入後以禁止改寫與刪除的 handle 重新核對，持有到 `serialwrap.exe share` 結束，核對與執行之間沒有可替換的空檔。核對失敗、下載中斷或寫入失敗都不執行，也不留半成品。

**清理。** 分享結束且沒有 `journal.json` 時刪除自己的 `bundle-*`；還有紀錄待處置時保留，`-Stop` 核對後重用同一份，不必重新下載。清理前先獨占開啟清單內的每個檔案，任一個使用中就整包不動；清單以外的檔案、不符命名的目錄與連結一律保留。

**重開機後的補清。** 記下的 pid 可能已由系統服務使用，目前使用者連查詢都不允許。這時改由 Windows 的行程清單取得建立時間，不需要該行程的權限：建立時間不同或已沒有這個 pid，就證明原本的行程已結束；相同或取不到清單則保留並說明。取用前先以自己的行程核對清單與正常查詢的建立時間一致。不以開機時間推算，它會隨系統校時改變，可能把仍在執行的行程當成已結束。

**打包。** Linux bundle 納入 `serialwrap-share-client`，Windows bundle 納入 `serialwrap-share.exe`，都放在 `versions/<版本>/bin/`，並記入 manifest 的 `components.share`。Windows 另記錄 cloudflared 的固定版本、位址與 SHA-256，bundle 本身不含它。固定版本的唯一來源是 `tools/share/provider.json`。下載檔名不寫進 manifest，由位址的最後一段取得。

**驗證界線。** `tests/test_share_bootstrap.py` 在 Linux 以 PowerShell 7 執行正式腳本，只替換「平台」區段。以下前兩項已在原生 Windows 執行通過（第一項在 Windows CI，第二項在 Windows 11 本機），第三項未驗：

- `scripts/stage0/win-pytest.sh -m windows_native tests/test_share_bootstrap.py`：Windows PowerShell 5.1 與 pwsh 執行未替換的腳本，核對路徑含空白與非 ASCII、目錄 ACL、摘要不符、執行中的檔案不被刪除。使用假執行檔與本機 mirror，不開 COM。
- `sw_pal-<hash>.exe share_host::`：含工作目錄不隨 `TEMP`、`LOCALAPPDATA`、`USERPROFILE` 改變；把自己的子行程設為無權限開啟後，依建立時間判定已結束或保留，以及行程清單的建立時間與正常查詢完全相同；另以 `NUL` 代替 COM，核對只有開著同一個裝置物件、帳戶與登入方式也相同而且不是服務的行程才算占用者；帳戶不同的情況由測試改寫「執行分享的帳戶」造成，不需要第二個使用者。不開 COM。
- 乾淨 Windows 11 標準使用者、Ctrl+C 在 Windows 主控台的行為、防毒對一行命令的反應，屬 W7。

## W7 驗收對照（A1～A9）

「Linux 已跑」指測試在下列替身環境實際執行並通過，不是正式發行檔的證據。「原生已跑」指 2026-12-28 在 Windows 11 以 com0com、假隧道與測試建置的 supervisor 執行通過，程式帶有系統管理員權限。「BLOCKED-OWNER」是**未驗**，需要擁有者的測試台。

| 項目 | Linux 已跑 | 原生 Windows 與未驗項目 |
|---|---|---|
| A1 一行取得兩個入口 | 下載來源、摘要與腳本內容：`tests/test_share_bootstrap.py` 的 `core_portable` 案例。兩個入口的公布順序：`public_self_probe_required_before_publish_startup_order_is_fixed`、`secret_never_in_argv_env_logs_state_or_diagnostics_and_stop_leaves_nothing` | 腳本的執行案例需要 PowerShell 7，沒有 `pwsh` 的環境會略過，略過不算證據。Windows PowerShell 5.1、pwsh 與 ACL：`windows_native` 案例由 Windows CI 執行通過。乾淨 Windows 11 標準使用者：**BLOCKED-OWNER** |
| A2 雙 NAT、兩端同畫面 | 同一段流程，沒有 NAT：`guest_command_and_local_console_share_the_same_rx_and_survive_a_transport_cut`、`share_runs_from_start_to_the_released_port`、`bench_submit_and_local_telnet_observe_same_marker_cli_helper_provider` | com0com 上的 Windows 分享端：原生已跑（`cap_windows_com__share_runs_from_the_cli_to_the_released_port`）。雙 NAT、真公網與實體 UART：**BLOCKED-OWNER**，`f10-share-two-nat-same-screen` |
| A3 Tera Term 5 開 `telnet://` | 無。以 TCP client 連固定 console 的測試不算這一項 | **BLOCKED-OWNER**，`f10-share-tera-term-opens-url` |
| A4 其他 COM 從未開啟 | 每一次開埠嘗試都由 daemon 端記錄，含失敗、占用重試、熱插與惡意方法：`other_ports_get_no_open_attempt_through_retry_hotplug_and_hostile_methods`、`a_board_swapped_during_the_share_is_never_opened`；元件層：`all_open_attempts_stay_on_physical_com5_*`、換板守衛情況表 | com0com：原生已跑，但只能證明 daemon 沒有持有其他埠，不能證明沒有嘗試。作業系統開檔追蹤：**BLOCKED-OWNER**，`f10-share-never-opens-other-com` |
| A5 占用者名稱與自動接手 | 自動接手：`busy_com_waits_then_shares_and_same_board_keeps_console_url`、`busy_then_free_attaches_selected_only_waits_until_released`、A4 的占用重試段。前兩支的占用由假 daemon 回報，第三支由 PTY 的獨占鎖造成，都不是 Windows 的 COM 占用。占用者名稱：判定、時限與輸出格式以假後端執行，見〈占用者情況表〉 | 占用者名稱與放開後接手：原生已跑（`cap_windows_com__busy_port_names_its_holder_and_is_taken_over_after_release`、`cap_windows_com__busy_port_without_usb_identity_names_its_holder_and_needs_a_new_share` 與 `sw_pal` 的 `a_holder_is_proven_by_the_device_object_it_has_open`）。從 WSL 啟動的 Windows 程式帶有系統管理員權限，標準使用者是否也查得到仍未驗，須由標準使用者的桌面執行。真 Tera Term 與另一個使用者占用：**BLOCKED-OWNER**，`f10-share-busy-holder-and-takeover` |
| A6 網路恢復、URL 與代號不變 | 傳輸中斷後恢復並執行第二筆命令：`guest_command_and_local_console_share_the_same_rx_and_survive_a_transport_cut`、`network_recovers_with_same_alias_and_console_url_proxy_resume`。隧道行程結束後要求重新分享、本機 console 仍可用、舊代號不會接到新分享：`losing_the_tunnel_process_asks_for_a_new_share_and_keeps_the_local_console` | 真 cloudflared 的斷線與重連：未執行 |
| A7 用過、逾期、停止均失效 | 以 daemon 收到的請求數判定為零：`rejected_connections_are_never_dispatched_to_the_daemon`（未授權、用過、八小時到期、舊連線）、`an_invite_left_unused_for_five_minutes_is_never_dispatched`、`a_busy_stream_is_cut_off_before_the_daemon_is_told_to_stop`。期限邊界與並發領取：`invite_deadline_is_exclusive`、`self_probe_preserves_single_atomic_claim`、`stop_revokes_live_and_resuming_peers*` | com0com 上停止後舊碼與舊連線失效：原生已跑 |
| A8 還原與補清 | 每個步驟被強制結束後再停止：`share_killed_at_any_step_leaves_no_process_and_is_cleaned_by_the_next_stop`、`stop_after_a_crash_ends_only_processes_proven_to_belong_to_the_share`、`stop_log_disposition_is_retryable_*`。停止後埠可重新獨占：`share_runs_from_start_to_the_released_port` | Job Object 與主 CLI 被結束：原生已跑。關窗、重開 VM、PATH 與使用者設定比對：**BLOCKED-OWNER**，`f10-share-restores-after-any-ending` |
| A9 Named Tunnel、同名 COM 不受影響 | 既有 named tunnel 設定、固定 bench、同名 COM5 的本機 daemon，檔案與 TX／RPC／開埠次數都不變：`named_tunnel_fixed_bench_and_a_local_com5_are_left_alone`；元件層：`stale_share_alias_cannot_fall_back_to_local_com_*` | Windows 分享端已有 cloudflared 服務在執行時：未執行 |

端到端測試在 `crates/sw-share/tests/end_to_end.rs`，各部分的界線如下：

| 部分 | 執行的程式 | 被替換的部分 |
|---|---|---|
| supervisor 與閘道 | `serialwrap-share` 的 `test-fakes` 建置 | 工作目錄與程式目錄、COM 登錄、使用者設定位置、隧道程式的預期 SHA-256、公開入口（改連 loopback，外層沒有公開 TLS）、可快轉的時鐘；平台後端是 Linux 版 |
| `serialwrap connect` 與 helper | 同一份原始碼的 `test-fakes` 建置 | 公開入口改連 loopback，外層沒有公開 TLS；內層 TLS 與憑證核對不變 |
| 隔離 daemon | `share_e2e_daemon`：與 `serialwrapd` 同一個入口、主迴圈、分享守衛與 RPC | COM 列舉、USB 登錄、開埠（COM 接到 PTY）、占用者查詢（改查 PTY）與 console 後端（指定 TCP）；另加記錄 RPC 與停止時點的掛鉤 |
| 隧道 | 本機替身 | 全部；不連公網、不啟動 cloudflared |
| 板子 | PTY 上的假 shell | 全部 |

原生 Windows 的 `cap_windows_com__` 有三支使用正式建置的 `serialwrapd.exe`（其中一支也使用 `serialwrap.exe`）；測占用後自動接手的那一支用 `share_e2e_daemon.exe`，開埠與占用是真的，COM 列舉與 USB 身分來自測試檔。四支的 supervisor 仍是測試建置，隧道是替身，supervisor 看到的 COM 登錄來自測試檔；因此雖然通過，也不證明 supervisor 能從真實登錄選埠與認板。

daemon 端的紀錄由 `share_e2e_daemon` 寫出：`opens.txt` 是每一次底層開埠嘗試，`rpc.txt` 是收到的每一筆請求。其他 COM 有兩層守衛（列舉過濾與開埠核對），只拿掉一層時測試仍會通過，兩層都拿掉才會轉紅。停止測試讓 daemon 在收到停止要求後多服務一秒，所以先停 daemon、後關閘道的錯誤會在 `rpc.txt` 看到。閘道關閉時，撤權、結束標記與切斷連線三者同時生效，端到端測試分不出少了哪一項；少了撤權由閘道的 `stop_revokes_live_and_resuming_peers_*` 單元測試抓到。`connect` 只在 WSL／Linux 執行，所以 Windows 原生測試的受邀端直接使用線上協定的 client。

**原生執行方式（由編排者或擁有者執行）。** 以下檔案放在同一個 Windows 本機目錄（下例的 `$D`）：`cargo test -p sw-share --features test-fakes --test host_process --no-run --target x86_64-pc-windows-gnu` 產生的測試檔，以及 `cargo build -p sw-share --features test-fakes --bins --target x86_64-pc-windows-gnu` 產生的 `serialwrap-share.exe`、`share_host_fakes.exe`，再加上 `cargo build -p sw-daemon --features test-fakes --bin share_e2e_daemon --target x86_64-pc-windows-gnu` 產生的 `share_e2e_daemon.exe`。`serialwrap.exe` 與 `serialwrapd.exe` 用正式建置。

```powershell
$D = 'C:\sw-share-test'
$env:SW_TEST_SHARE_HOST_DIR = $D
$env:SW_TEST_SERIALWRAP = "$D\serialwrap.exe"
$env:SW_TEST_SERIALWRAPD = "$D\serialwrapd.exe"
$env:SW_TEST_SHARE_E2E_DAEMON = "$D\share_e2e_daemon.exe"
$env:SW_TEST_COM_PAIR = 'COM20:COM21'
$env:SW_TEST_CONSOLE_PAIR = 'COM22:COM23'
& "$D\host_process.exe" --ignored --test-threads=1 --nocapture cap_windows_com__
```

不開 COM 的兩支另外建置：`cargo test -p sw-share --features test-fakes --test host_parts --no-run --target x86_64-pc-windows-gnu` 與 `cargo test -p sw-pal --features test-fakes --lib --no-run --target x86_64-pc-windows-gnu`，放在同一個目錄後執行：

```powershell
& "$D\host_parts.exe" --test-threads=1 --nocapture
& "$D\sw_pal-<hash>.exe" --test-threads=1 --nocapture share_host::
```

COM20 是所選的 DUT 埠，COM21 由測試扮演板子（測占用者時，COM20 先由測試自己的子行程持有），COM22／COM23 必須沒有人使用（測試以能重新開啟證明分享沒有持有它們）。

## WSL／Linux 連線端（W4）

同 bundle 的 `serialwrap-share-client` 必須與 `serialwrap` 放在同一目錄（發行 bundle 已在 `versions/<版本>/bin/`）。以 `serialwrap connect 'sw1:…'` 領取；這一行會讓連線碼出現在行程參數與 shell history。主機有其他使用者時，改執行 `serialwrap connect --code-stdin`，再輸入一行碼（TTY 關閉回顯）。成功 JSON 含 `code`（`share-` 臨時代號）及 `com`。

```bash
serialwrap --bench share-<代號> session list
serialwrap --bench share-<代號> cmd submit --selector COM20 --source agent:diag --cmd 'uname -a'
serialwrap --bench share-<代號> cmd status --cmd-id <命令ID>
serialwrap benches
serialwrap connect share-<代號> --close
```

`benches` 的臨時列有 `temporary:true`、`alive` 與 `state`。`connected` 表示最近一次認證／健康查詢成功；`unreachable` 是傳輸失敗，`revoked` 是經認證收到續連拒絕，`daemon_down` 須由閘道提供子 daemon 退出證據，`ended` 須有已認證結束通知，由閘道在正式停止時送出。單獨撤權、停止當下尚未完成認證或續連，或通知未送達時，只會看到 `revoked` 或 `unreachable`；失聯不能當成已停止。`authorization_expired` 是本機代理已達八小時上限。

重複 connect 同一分享回同代號；續連秘密只留在原 helper 記憶體，程序崩潰後不能恢復該秘密。短暫斷線只重建傳輸及認證，1、2、4 秒倍增至 30 秒並加抖動；可能已送達的 submit 回 `SHARE_OUTCOME_UNKNOWN`，請勿自動重送。代號失效時不會連到本機 daemon。`--close` 拆除本機代理及仍屬於它的 endpoint 記憶；先確認記憶已清除，才刪除代號的目錄，做不到時回 `SHARE_CLEANUP_PENDING`，排除原因後再執行一次即可；目錄內的記錄讀不到或寫的是別的代號時，不停止也不刪除任何東西，同樣回 `SHARE_CLEANUP_PENDING` 並指出是哪個檔案；分享端授權仍由 owner 停止。崩潰補清須取得本次 lifetime lease，不能靠 PID 猜測。

固定 bench 仍使用原本的 SSH 流程與輸出。Python 0.4.x 與 `contracts/cli_help/` golden 不新增這些 Rust 擴充。

## 1. 結論與範圍切分

建議採 issue 的 **A 案**。Windows 接板端執行 `serialwrap share COM5`，啟動隔離的 Rust daemon，讓 Tera Term 連本機 Telnet，讓 WSL 透過一次性連線碼取得**只操作這次 COM5 分享**的權限。公網入口只接受分享協定。RPC、Telnet、sshd 都不直接掛到隧道上。

**0.5.3 的最小可用單位是一個完整垂直切片**：Windows x64 分享、WSL x64 連線、一塊板、一個遠端操作者、本機 Tera Term 可同時觀看、可停止與清理。只有 `share` 能印 URL，或只有 `connect` 能建立隧道，都不足以發布。

本文件整理自 issue 414 核可設計稿。原設計的程式參照以 `8af0f4fc3` 為準，行號只供追溯；不是執行證據。下列完整流程仍是目標設計，實作範圍以本文開頭的狀態表為準。

| Issue 要求 | 0.5.3 必做 | 之後／驗收界線 |
|---|---|---|
| R1 分享端 | 單一暫存根、選 COM、只開選定 COM、profile／baud、本機固定 URL、公網入口回環驗證、`--json` | 通用 `windows.console_ports` 設定、其他分享端平台 |
| R2 連線端 | `connect sw1:…`、臨時 bench、列出分享 session、執行與查詢前景命令、同一隧道中斷後自動重連 | 連線端 Tera Term URL、背景命令、多人、換公網 hostname 的無感移轉 |
| R3 停止 | Ctrl+C／`share stop` 撤權、終止已建立的連線、釋放 COM、選擇保留 RX 紀錄、崩潰後可補清 | 跨重開機恢復**舊分享**無此需要；重開後只做清理 |
| R4 首次使用 | 固定版、核對 SHA-256 的一行 PowerShell，暫存執行、標準使用者權限、免安裝 | GUI、長駐服務、全平台 bootstrap |
| 佔用者名稱 | 能確證時顯示名稱；無證據時顯示「持有者未知」，持續等候 | 若 owner 要求所有程式都能具名，這條保留未完成，不得用猜測通過 |
| 一週發布 | 安全、單 COM、乾淨停止與可操作的 WSL 路徑是共同發布門檻 | 若門檻未過，0.5.3 照期發布其他內容，#414 不宣告完成 |

## 2. 使用流程與畫面輸出

**Windows 分享端。** `--profile` 指定 bundle 內的具名 template；`--baud` 優先於 template。未給 COM 時用登錄列舉候選，選定前不啟動 daemon 或探測 UART。非互動環境缺 COM 時，回傳候選清單並退出。未給 profile 時，使用明確綁定該 COM 的 passthrough target，預設 115200，本版分享閘道只開放觀看狀態與本機 console。即使底層 passthrough 經靜默後變成 READY，也不因此開放遠端命令。既有 baud 預設與 passthrough 的靜默判定可分別核對 `crates/sw-proto/src/config_types.rs:29`、`crates/sw-core/src/session_core.rs:8466`。

```console
PS> serialwrap share COM5 --profile prpl-template --baud 115200
只分享實體 COM5。分享期間，受邀者可用板上登入身分執行命令。
COM5 尚無法獨占，持有者是 ttermpro.exe（pid 4242）。請在該程式中斷與 COM5 的連線；正在等候……
已取得 COM5，profile=prpl-template，狀態=READY。
已從公開入口驗證分享閘道及 COM5。

本機 Tera Term：telnet://127.0.0.1:47005
也可執行：ttermpro.exe 127.0.0.1:47005 /nossh /T=1
給受邀者的指令（連線碼五分鐘內有效，只能領取一次）：
  serialwrap connect 'sw1:<實際連線碼>'

Ctrl+C 結束；另一個視窗也可執行下方顯示的完整 share stop 指令。
```

`47005` 是本次實際綁定成功的示例。分享開始時優先嘗試 `47000 + COM 編號`，越界或被占用即由 OS 配埠，只在**第一次公布前**選一次。分享程序持有這個 loopback listener 到停止，每次有 Tera Term 連入才接到該 session 當下的 daemon `console_endpoint`，雙向原樣複製 Telnet bytes。上游消失就關閉該條連線，不緩存按鍵；使用者可用同一 URL 再連。現有 Windows listener 實際綁 `127.0.0.1:0`，README 也指向 `session list` 的 `console_endpoint`。`windows.serial_console` 的兩個埠是虛擬 **COM 名稱**；`windows.console_ports` 的固定 TCP port 在 [#280](https://github.com/hamanpaul/serialwrap/issues/280) 是提案。這裡用小型本機轉接避免依賴 #280 先合併。`crates/sw-pal/src/console_tcp/windows.rs:62`、`crates/sw-proto/src/config_types.rs:1173`、`README.md:408`。

**WSL 連線端。** `connect` 完成領取並啟動該使用者的本機代理後返回 shell。範例全部帶 `--bench`。`cmd submit` 若先回命令 ID，就用同一代號查到終態與輸出，驗收須比對板子實際印出的文字。

```console
$ serialwrap connect 'sw1:<實際連線碼>'
已連上 COM5，臨時代號 share-7k2m9h。
$ serialwrap --bench share-7k2m9h session list
$ serialwrap --bench share-7k2m9h cmd submit --selector COM5 --source agent:diag --cmd 'uname -a'
$ serialwrap --bench share-7k2m9h cmd status --cmd-id <上一步的命令ID>
```

另提供 `serialwrap connect --code-stdin`；TTY 上關閉回顯，供不希望把碼留在 shell history／argv 的操作者使用。`share --json` 的 stdout 只輸出一次成功物件，含 `com`、`state`、`capabilities`、`console_url`、`connect_command`、`expires_at`、`stop_command`；進度與保密提示走 stderr。`connect_command` 本身就是秘密，禁止同時複製到診斷輸出。

**停止。** 已安裝者可用 `serialwrap share stop`。免安裝者收到的是含引號的暫存 `serialwrap.exe` 絕對路徑與 `share stop`，重開後也可用原 bootstrap 的 `-Stop` 模式找回工作目錄。兩者都先撤權、停機，再問「保留本次 COM5 的 RX 文字紀錄嗎？[y/N]」。提供 `--keep-log <新檔路徑>`、`--discard-log`；無 TTY 又未指定時，先停機，保留待選紀錄並回傳 `cleanup_pending`，下次 stop 可續做。

## 3. 規則表

| 編號 | 可測規則 |
|---|---|
| S1 | 未選定合法實體 `COM<n>` 前，所有 serial open 計數均為零。 |
| S2 | 啟動、初掃、重掃、忙碌重試及手動 RPC 的每次 serial open 都必須通過同一個不可變的實體 COM 比對。 |
| S3 | 使用者排除、藍牙排除及虛擬 console 對埠的保留規則優先於分享，命中即拒絕啟動。 |
| S4 | share 的子程序只使用私有暫存根中的設定、profiles、state、run、WAL、log 與明確指定的私有 endpoint。 |
| S5 | COM 無法獨占時以有上限的退避重試，只在名稱與該 COM 的持有關係可證時顯示程序名稱。 |
| S6 | 公布成功前須從 provider 公開入口完成內層身分驗證及指定 COM 的 `session.list` 查核，並確認本機 console listener 可用。 |
| S7 | 邀請碼自公布起五分鐘內只能原子領取一次，兩個並發領取者最多一個成功。 |
| S8 | 只有通過本次世代認證的連線可以送出白名單操作，任一不明 method、欄位、selector 或外部 `cmd_id` 都在閘道拒絕。 |
| S9 | 無 profile 或 session 未 READY 時，遠端 `command.submit` 不得造成 UART TX。 |
| S10 | 單次分享期間，本機 Telnet URL 與臨時 bench 固定，遠端連線失敗不得轉送到 WSL 本機 daemon。 |
| S11 | 斷線只重建傳輸與認證，已經可能送達的命令必須回報結果未知或既有結果，不得自動重送。 |
| S12 | 停止動作先關閉 admission 並撤銷邀請碼、續連權與現存通道，再做任何可能等待人員輸入的事。 |
| S13 | 補清只處理同一使用者、本次工作根及可證明歸屬的資源，重複執行結果相同。 |
| S14 | 除主動交付的終端／JSON 外，產品日誌、WAL、bench state、provider argv 與錯誤訊息均不得含邀請或續連秘密。 |
| S15 | Bootstrap 必須在執行下載內容前驗證固定摘要，任一相依驗證失敗時 serial open 計數為零。 |
| S16 | 隧道工具只讀本次專用設定，既有 Named Tunnel、固定 bench、PATH、服務及 `authorized_keys` 維持原值。 |
| S17 | 只有收到已認證的停止通知才回報遠端已停止，只有閘道確認子 daemon 已退出才回報 daemon 停止。 |

## 4. 情況表

左欄是前置狀態；測試名可直接作為 Rust integration test 或原生驗收 case 名稱。

| 狀態 × 事件 | 預期結果 | 對應測試 |
|---|---|---|
| 未啟動 × 無 COM／取消選取 | 列出候選或退出；零 open | `pick_com_cancel_opens_nothing` |
| 未啟動 × 選到排除 USB 或虛擬 COM | 說明排除原因；零 open | `excluded_target_fails_before_open` |
| 相依未驗 × 雜湊錯、離線且無快取 | 不執行相依、不開 COM、可重試 | `bootstrap_fails_closed_before_uart` |
| 等候 × Tera Term 占用後放開 | 有證據顯示名稱，否則 unknown；自動只取得 COM5 | `busy_then_free_attaches_selected_only` |
| 初掃／重掃 × 另有 COM6、後插 COM7 | 底層 open 嘗試從未出現 COM6／7 | `all_open_attempts_stay_on_physical_com5` |
| 已 attach × 無 profile | 本機 Telnet 可收發；遠端 submit 零 TX | `console_only_rejects_submit_even_after_quiet` |
| 就緒 × 本機 ping 成功、公網路徑錯 | 不公布碼，收回已建立資源 | `public_self_probe_required_before_publish` |
| 待領取 × 自我測試後兩人同時領取 | 自測不消耗邀請；使用者只有一人成功 | `self_probe_preserves_single_atomic_claim` |
| 待領取 × 單調時鐘剛好到期限 | 拒絕；調回系統時間也不復活 | `invite_deadline_is_exclusive` |
| 已領取 × 同碼再連／僅用 hostname | 兩者都無法執行 RPC | `used_invite_and_url_only_have_no_authority` |
| 已連線 × 送另一個 COM、file、 чуж方命令 ID 或 legacy tail | 閘道拒絕；daemon 收件數不增加 | `gateway_denies_cross_target_file_and_foreign_ticket` |
| READY × submit 並查詢 | 板端 marker 同時出現在命令結果及本機 Telnet RX | `bench_submit_and_local_telnet_observe_same_marker` |
| 已送 submit × 回覆前斷線 | TX 一次；若無可查 ID，顯示結果未知 | `lost_submit_reply_never_replays_tx` |
| 已連線 × 網路中斷後同 hostname 恢復 | 自動續連；URL、代號與目標不變 | `network_recovers_with_same_alias_and_console_url` |
| 已連線 × daemon 退出／provider 不可達／收到結束通知 | 依證據分別顯示 daemon、隧道不可達、已停止 | `disconnect_diagnosis_requires_authenticated_evidence` |
| 已連線 × stop 時仍有舊 stream／續連請求 | 關 admission、舊 stream 失效、續連拒絕 | `stop_revokes_live_and_resuming_peers` |
| 清理中 × 保留、捨棄、匯出失敗、再 stop | 只匯出指定 RX；失敗保留來源；補清冪等 | `stop_log_disposition_is_retryable` |
| 異常結束 × 重開、PID 重用、暫存內有 reparse point | 可辨識資源才清；不殺無關程序、不跨根刪除 | `reap_after_crash_resists_pid_reuse_and_reparse` |
| WSL 有固定 bench、同名 COM、Named Tunnel × 分享代理退出 | 原服務與設定不變；舊代號失敗且無本機 TX | `stale_share_alias_cannot_fall_back_to_local_com` |

## 5. 模組與檔案清單、介面、估計行數

**現有可重用的邊界**

| 現有行為 | 對設計的影響 |
|---|---|
| 固定 bench 的 `connect` 先查已設定代號，再選 ssh／autossh、開 tunnel、記 endpoint；記憶失敗時有 rollback。`crates/sw-cli/src/commands/connect_cmd.rs:59`、`:76`、`:83` | 在查固定 bench **之前**辨識 `sw1:`；重用輸出、記憶與 rollback 概念。固定 bench 保留原路徑。 |
| `remote` 的 connect probe 是 endpoint ping，特定反向轉發 probe 會用 SSH 在對端跑 `ss -ltnH`，失敗依 control-master 路徑有不同結果。`crates/sw-cli/src/remote_tunnel.rs:895`、`:906`、`:929`、`:944` | 不呼叫 `remote -R`，無須調寬 SSH probe。README 的 `remote -L`／ProxyCommand 與固定 bench 用法仍適用原場景。`README.md:515`、`:519` |
| `remember`／`forget` 使用跨行程鎖；`--bench` 找不到記憶項會回錯；`benches` 目前只迭代 configured keys，以現有 tunnel port 判斷 alive。`crates/sw-cli/src/bench_state.rs:128`、`:135`、`crates/sw-cli/src/endpoint_resolve.rs:347`、`:376`、`crates/sw-cli/src/commands/benches_cmd.rs:72`、`:83` | 重用 bench endpoint 儲存；另外聯集有本次 owner 的臨時列，依代理 handshake 判活。只 `remember()` 不足以讓 `benches` 列出新代號。 |
| Windows 初掃組合 manual／USB exclusions 及 test allowlist，候選經 allowlist 過濾；manager 另取得 serial backend。`crates/sw-daemon/src/daemon_main.rs:1599`、`:1609`、`:1613`、`crates/sw-pal/src/device_source/windows_usb.rs:126`、`:131` | 重用候選過濾，另在真正 `open_exclusive` 前強制同一限制；測試專用環境變數不可當正式授權。USB 規則解析會警告並略過格式錯誤項，分享時遇這類警告先停。`crates/sw-proto/src/config_usb.rs:14`、`:25` |
| `device.release` 路由到選定 session；Windows TCP console 在 release 會關閉；drain timeout 後可能仍在 RECOVERING。`crates/sw-daemon/src/service.rs:896`、`:909`、`crates/sw-core/src/session_core.rs:3959`、`README.md:477`、`:478`、`:479` | 僅 supervisor 對自己的 daemon 做 release／shutdown，等待行程與 handle 結束；遠端無 release 權限。 |
| CLI 建立 submit 時會帶 selector、source、mode、priority、timeout；`status` 轉 `command.get`。`crates/sw-cli/src/commands/rpc_cmds.rs:146`、`:166`；預設 line／10／10 秒見 `crates/sw-cli/src/cli_spec.rs:730` | 閘道必須接受現有 CLI 的正常 payload，回覆也必須能從正常 CLI 讀出。 |

**擬改動。** 以下為 production 邏輯行估計，未含測試、第三方函式庫及產生的契約快照。

| 檔案／位置 | 介面與責任 | 估計行數 |
|---|---|---:|
| `crates/sw-cli/src/commands/share_cmd.rs`、`cli_spec.rs`、命令分派 | `share [COM]`、`share stop`、選取、輸出、前景監管 | 160–240 |
| `crates/sw-cli/src/share/{owner,provider}.rs` | `start/stop/reap`、私有根、工作物件、就緒驗證、固定 Telnet 轉接；`Provider::start(origin) -> {hostname, child}` | 280–430 |
| `crates/sw-cli/src/share/{wire,gateway}.rs` | WebSocket 上的內層 TLS、邀請領取／續連、方法投影、操作 admission | 300–460 |
| `crates/sw-cli/src/share/client.rs`、`commands/{connect_cmd,benches_cmd}.rs`、`bench_state.rs` | WSL 代理、owner-only Unix socket、臨時代號保留／釋放與重連 | 170–270 |
| `crates/sw-daemon/src/daemon_main.rs`、`crates/sw-pal/src/{serial,device_source/windows}.rs` | 私有啟動參數 `--share-device COM5`、正式裝置限制、底層開埠守衛、回報實際 RPC endpoint | 90–160 |
| `tools/share/`、Windows release 腳本 | 固定 provider manifest、bootstrap、退出後清除執行中的 bundle | 90–150 |
| 契約、README、fragment、測試 | CLI 與錯誤碼、雙語操作、原生驗收 case、離線測試 | 另估 450–750 |

估計 production 合計 **1,090–1,710 行**。建議將需要 TLS／WebSocket 的程式編成同 bundle 的專用 helper，以私有 pipe 接 CLI，避免主 CLI 與 daemon 都連入網路函式庫；上表的 `share/` 是邏輯歸屬，實體可放同 package 的獨立 binary。這項選擇要量 release bundle 與主 CLI 的體積，不能只看原始碼行數。

## 6. 契約影響

**CLI。** 新增 `share [COM] [--profile NAME] [--baud N] [--json]`、`share stop [--keep-log PATH | --discard-log]`、`connect --code-stdin`；`connect <既有代號>` 維持原語意。`connect --close <臨時代號>` 只拆 WSL 代理；分享端仍由 owner 停止。`benches` 對臨時列附 `temporary:true` 與 `state`。代號用隨機尾碼，在鎖內檢查 configured 與 remembered 兩邊，碰撞即重取。WSL agent 用 mode `0700` 的本次目錄與唯一 `0600` Unix socket；先 bind、驗證代理、再記憶，代理退出後只刪除仍指向自己的記憶項。路徑不重用，過期代號不能指到後來占用相同 TCP port 的程序。既有 endpoint 優先序見 `crates/sw-cli/src/endpoint_resolve.rs:333`、`:341`、`:347`；share 代號路徑須實測不觸發 on-demand 啟動，呼叫點見 `crates/sw-cli/src/commands/rpc_cmds.rs:297`。

**RPC。** 私有 daemon 沿用產品 RPC；公開分享協定是另一個有版本的邊界。解碼為下表的具型別 request，逐欄建立新的 daemon request；禁止原樣轉發 JSON。

| 分享操作 | 可接受輸入 | 送入 daemon／對外回傳 |
|---|---|---|
| `session.list` | 空物件 | 只回本次 `session_id`、COM、state、platform、capabilities；移除本機路徑、endpoint、env、其他裝置 |
| `command.submit` | 精確 `selector=COM5`、單行 `cmd` ≤4 KiB、合法 agent source、`mode=line`、預設 priority 10、有限 `timeout_s` 1–60 秒 | 以已綁定 session 重建參數；只允許有 profile 且 READY；記住此分享產生的 `cmd_id` |
| `command.get` | 屬於本分享的 `cmd_id` | 回正常 CLI 所需的狀態、結果、錯誤與輸出；限制單回覆大小，過大明示截斷 |
| `probe`／`claim`／`resume`／`ended` | 分享協定內部訊息 | 不作通用 RPC；probe 僅驗證本次身分、daemon 健康與目標 session |

0.5.3 不接受 `file.*`、`device.*`、`session.bind`、`interactive_*`、`log_*`、`alias.*`、`daemon.*`、`health.status`、背景執行或無邊界的 tail。尤其 legacy `result.tail` 缺 `cmd_id` 會走 raw WAL，不能用 `result.*` 前綴放行；daemon submit 也接受不只一種 selector 欄位，故須拒絕額外的 `com`／`alias`。`crates/sw-daemon/src/service.rs:1181`、`:1263`、`:1289`、`:1296`。

**設定。** 不新增全域 `windows.allowed_coms`，也不啟用 `windows.test_device_allowlist`。`--share-device` 是 share 子 daemon 的不可變啟動限制，缺值、非法值、無法建立限制都在初掃前退出。讀取現有 Windows 排除設定只取排除規則及虛擬埠保留，不匯入 targets、bindings、hooks、services 或其他 profiles。暫存 config 只產生一個實體 target，一併指定顯示 COM。明確設定 `SERIALWRAP_CONFIG`、`CONFIG_DIR`、`STATE_DIR`、`RUN_DIR`、`WAL_DIR` 對應的完整 `SERIALWRAP_*` 變數，其餘會覆寫 endpoint、裝置、profile 或 log 的繼承變數先清除。既有設定優先序與目錄解析見 `crates/sw-daemon/src/daemon_main.rs:704`、`crates/sw-proto/src/runtime_paths.rs:280`、`:287`、`:302`、`:341`。

**錯誤與契約檔。** 建議新增 `SHARE_DEVICE_EXCLUDED`、`SHARE_PROVIDER_UNAVAILABLE`、`SHARE_INTEGRITY_FAILED`、`SHARE_PROBE_FAILED`、`SHARE_INVITE_INVALID`、`SHARE_FORBIDDEN`、`SHARE_TUNNEL_UNREACHABLE`、`SHARE_DAEMON_DOWN`、`SHARE_ENDED`、`SHARE_OUTCOME_UNKNOWN`、`SHARE_CLEANUP_PENDING`。未認證者的錯碼合併為 `SHARE_INVITE_INVALID`；分享端可在本機顯示「已領取／逾期」。CLI 及診斷碼登記於 `contracts/cli_schema.json`、`contracts/error_codes.yaml`；新行為登記 `contracts/behavior_changes.yaml`，補 CLI help 快照與 `changelog.d/414-share.md`。分享 wire schema 獨立於 `contracts/rpc_schema.json`。實作 PR 需附既有 daemon RPC 基線與獨立契約審閱，依據 `CLAUDE.md:17`、`:54`。

## 7. 安全分析

**公網暴露面。** `cloudflared` 只指向獨立閘道的 `http://127.0.0.1:<gateway>`，該埠只接受固定 `/v1/share` 的 WebSocket upgrade，無其他代理、管理頁或自選轉發目的地。知道 hostname 的任何人都能嘗試連入口，最多耗用有限握手資源；不能列 session、讀畫面或送按鍵。限制握手時間、未認證連線數、frame 大小及失敗頻率。Windows 本機 Telnet 仍信任能連本機 loopback 的程序；在不信任本機其他使用者的共用 Windows 主機上，這個 Telnet 介面不提供使用者級認證。Cloudflare 文件也明載 Quick Tunnel URL 對知道網址者可達，且是臨時服務。[Quick Tunnels](https://developers.cloudflare.com/tunnel/get-started/quick-tunnels/)

**連線碼與業者可見資料。** 建議格式為 `sw1:` 加 base64url 的固定 schema，僅有 `{v, provider, host, share_id, server_cert_sha256, invite, expires_at}`。`share_id` 為隨機 128 位元、`invite` 為 OS CSPRNG 產生的 256 位元秘密。嚴格限制長度、欄位、版本，拒絕重複鍵；`provider=quick` 只接受單一合法 DNS label 加 `.trycloudflare.com`、固定 443、無 userinfo、路徑、查詢、重新導向或自訂 port。不得攜帶程式、argv、ProxyCommand、設定路徑。邀請需經可信私訊傳遞；替換整份碼等於把受邀者導向另一場分享。

外層 WSS 在業者終止，故 WebSocket binary stream **內再跑標準 TLS 1.3**。以成熟函式庫實作；client 精確核對碼中的本次憑證 SHA-256，並完成 TLS 握手簽章驗證才送秘密，禁止 0-RTT、TLS key log 與跨分享 session resumption。正常請求、認證、命令文字、板端回應都在內層。業者可知道 hostname、IP、時間、連線量與資料長度，也可中止傳輸；依此設計無法從正常流量解讀按鍵、帳密或命令內容。本機 Tera Term 的 Telnet 流量不進公網。此為設計保證，須以能終止外層 WSS 的假 provider 實測。[Cloudflare WebSockets](https://developers.cloudflare.com/network/websockets/) · [TLS 1.3](https://www.rfc-editor.org/info/rfc8446/)

**領取、續連、重放。** Windows supervisor 用單調時鐘計五分鐘，碼中的 UTC 時間供顯示。自測使用獨立的一次性 probe secret，只能查健康及本次 COM；驗完立即銷毀，再公布邀請。WSL 在記憶體產生另一個 256 位元續連秘密，於已驗證的內層 TLS 送 `claim(share_id, invite, resume_secret)`；server 在同一鎖內檢查世代、時間與未領取狀態，消耗 invite 並保存續連秘密的驗證值。若成功回覆遺失，**同一代理**可用自己先生成的秘密 `resume`，無須重用邀請。每次 resume 建立新 TLS，認證後替換先前通道；兩種秘密都不寫磁碟。建議整場分享上限八小時，owner 可提前停止。代理重啟遺失秘密就必須開新分享。

未使用的碼外洩，先領取者可執行該 COM 白名單內的操作，合法使用者會領取失敗；續連秘密外洩則在停止前可奪取該分享。兩者的處置都是 Windows 端立即 stop，重新產生分享與憑證。**停止的生效點是本機閘道撤權**：鎖內設為 revoked、拒收新工作、取消未派送工作、清除兩種驗證值、關閉既有 streams；之後才關 provider 與 daemon。外部 DNS 還能解析，也無法恢復權限。已送到板子並執行的指令及其副作用無法撤回。

**裝置與資料界線。** WSL 能執行的是板上登入身分可執行的 shell 命令；這包含板上檔案與板子自己可達的資源。閘道限制的是 Windows 主機的 RPC、檔案與其他 COM，並不提供板上唯讀沙箱。實體裝置過濾必須放到 `CreateFileW` 之前；Windows 開埠呼叫與存取拒絕時的 `holder_unknown` 見 `crates/sw-pal/src/serial/windows.rs:117`、`:128`、`:143`。若裝置消失且同號 COM 後來對應不同 USB 身分，終止分享；無法證明是同一板時要求重開分享，避免把原有權限交給替換板。

**本機紀錄。** Rust WAL 會編碼 payload，human secret 遮罩有狀態與辨識條件；不能承諾所有手打密碼、命令參數或板端回顯都已遮蔽。`crates/sw-core/src/wal.rs:570`、`:679`、`crates/sw-core/src/uart_bridge.rs:3594`、`:3616`。分享時應明示「本機暫存 UART 紀錄可能含按鍵、帳密與回顯」。工作根使用限當前使用者的 ACL；預設結束刪除，保留時只匯出該 COM 的 RX 文字，仍可能含板端回顯。一般刪檔無法保證清除備份或磁碟殘留。邀請和續連認證根本不進 UART／WAL；provider 與 helper 日誌只寫階段、錯碼、計數。將含碼指令貼入 shell、保存 JSON、啟用終端側錄或 Tera Term 自動記錄，仍可能在產品以外留下副本。

## 8. 測試計畫

**離線測試。** 所有自動化及實機測試使用本地或隔離 LAN 的 provider 替身，禁止出網。依賴在建置階段供應，測試執行時不下載。以 `FakeCloudflared` 記錄完整 argv、提供測試 hostname、終止外層 TLS、轉送 WebSocket，並可獨立切斷兩段、回傳錯誤 hostname、送 502 或提早退出。測試專用的 DNS／CA 注入限 test build；release 解析器不接受 localhost 邀請或自訂信任根。以 `FakeClock` 推進五分鐘、八小時與重連退避，不用實際 sleep。

**外部相依。** 建議鎖 **cloudflared 2026.12.2 Windows amd64**。原核可設計稿記錄的 release asset SHA-256 為 `6957105acaf646bd45a85f651057bde93738a7124dc41d6324f8abfe530a7264`；這是 W6 的釘版候選，W6 須重新核對正式 metadata。本輪未下載或執行該二進位。release manifest 固定版本、完整 HTTPS URL、架構與摘要。僅接受雜湊相符的本地副本，否則由 bootstrap 下載到工作根，使用 `Get-FileHash -Algorithm SHA256` 比對後再執行。無網路可預放同摘要檔；缺檔或錯版在開 COM 前退出。WSL 使用產品內的 WSS client，無需 cloudflared。Windows 以絕對路徑、獨立工作目錄、顯式空設定與停用自動更新的固定 argv 啟動；用該釘版 CLI 的離線參數測試固定旗標位置，並驗證不載入原 Named Tunnel 設定。[官方固定版與摘要](https://github.com/cloudflare/cloudflared/releases/tag/2026.12.2)

**逐條驗收對照**

| #414 驗收 | 要取得的證據 |
|---|---|
| A1 乾淨 Win11，一行取得兩個入口 | 標準使用者 VM、無既有 serialwrap／cloudflared；本地 release mirror 提供正式格式和摘要，跑完整 bootstrap，保存 stdout、ACL、安裝前後差異。 |
| A2 雙 NAT，WSL submit、本機同畫面 | 兩個隔離 NAT 網段只允許主動連測試 relay；用真 UART 與 DUT，提交隨機 marker，對照 `cmd status` 結果及 Tera Term RX。這能驗拓撲與產品流程；真實 Cloudflare 服務互通仍標「未實跑」。 |
| A3 Tera Term 5 可開 `telnet://` | Windows 原生桌面啟動輸出的 URL，驗證第一個 RX 與一次鍵入；另記 URL handler 是否由使用者選配。不能只測 TCP connect 或只測 `ttermpro.exe` 備援命令。 |
| A4 其他 COM 從未被開啟 | fake serial backend 記錄**所有嘗試**含失敗；涵蓋初掃、熱插、重試、惡意方法。實機用額外 adapter 配作業系統 I/O trace 對照，不用動作中的繼電器當測具。 |
| A5 占用者名稱與自動接手 | 真 Tera Term 先直接開 COM5，以標準使用者測同使用者程序名稱、放開、自動接手；另測無法辨識的持有者。前者若只得到 unknown，就不能勾選完整 A5。 |
| A6 網路恢復，URL／代號不變 | 同一 provider 行程下切斷網路、恢復，驗證自動 resume 和同代號第二筆命令；另殺 provider 並配新 hostname，驗證回報需重開分享。 |
| A7 用過、逾期、停止均失效 | 並發 claim、期限邊界、已連線 stop、停後舊碼／續連秘密／已開舊 stream 都不能再產生一次 daemon 呼叫。 |
| A8 還原與補清 | 比對 PATH、使用者設定、程序、工作根、COM 可重新獨占；在每個啟動階段強制關窗、強制終止、重開 VM，再執行 stop。 |
| A9 Named Tunnel、同名 COM 不受影響 | 預置 named config、固定 bench、WSL 本機 COM5 假 daemon；前後比對檔案與程序，讓代理故障並斷言本機 daemon 的 TX 計數為零。 |

**平台門檻。** W2 只跑受影響 crate 的測試，以及五個產品 crate 的 Windows `--tests` 交叉檢查（帶與不帶 `test-fakes`），不執行 workspace 全套測試。整合驗收另需在原生 Windows 跑所產 EXE、Job Object、ACL、檔案占用與 bootstrap case。現有 runner 使用該 target，Windows bundle smoke 已能解壓並核對內層 SHA256SUMS，可重用 fixture。`scripts/rust/win-test.sh:68`、`:78`、`scripts/rust/smoke-windows-bundle.ps1:4`、`:8`。實機限定的 A2、A3、A4、A5、A8 登記 `regression/` 並掛 issue 414；交叉編譯不能充作這些證據。實作時另跑 repo 的 pytest、contracts 與 policy gates。`CLAUDE.md:23`、`:46`、`:54`、`:67`。

## 9. 已核可的七項建議

1. **一週內要保證哪種「重連」？** 建議保證同次 Quick Tunnel、同 hostname 的短暫網路中斷。WSL 代理用 1、2、4 秒至最多 30 秒的退避加抖動，不重送可能已送達的 submit。Quick Tunnel 程序死亡後，新建可能取得不同 hostname；原 agent 沒有可信目錄可發現它。此時保留本機 Telnet、告知 owner 重開分享。若 A6 包含 provider 程序死亡後仍需原公網網址，應排到有穩定命名的 provider。Quick Tunnel 的臨時 URL 生命週期見[官方說明](https://developers.cloudflare.com/tunnel/get-started/quick-tunnels/)。
2. **如何解釋「分享已結束」？** 建議 UI 顯示實際證據：經內層 TLS 收到 `ended` 才是 `SHARE_ENDED`；閘道活著且觀察到子 daemon 退出是 `SHARE_DAEMON_DOWN`；DNS、502、逾時或整台 Windows 斷電只足以判定 `SHARE_TUNNEL_UNREACHABLE`。已知的本地授權最晚期限到達可另顯示「授權已到期」。這可避免網路波動時錯誤刪除仍在使用的代號。
3. **標準權限能否可靠指出持有者？** 建議第一天用真 Win11＋Tera Term 做限時驗證。以實體 COM 對應的裝置身分與 OS 可取得的 holder 證據相符才顯示程序名；單憑 `ttermpro.exe` 正在執行不能推定它開的是 COM5。既有 Rust backend 在 access denied 明確給空 PID、`Unsupported`。`crates/sw-pal/src/serial/windows.rs:143`。若拿不到可靠對應，0.5.3 保留自動等候，請 owner 明確接受 A5 部分延期。
4. **第一行如何兼顧短與可信？** 建議 release 頁產生可複製的 PowerShell 一行，包含**固定版本 bootstrap URL 與實際 64 位 SHA-256**；先下載腳本文字為原始 bytes、核對固定摘要，再執行。腳本內釘住 Windows zip 與 cloudflared 的摘要。避免 `irm … | iex` 或從同一可變 URL 即時取腳本及「期望摘要」。0.5.3 資產尚無本次驗證過的摘要，故此稿不提供一條貌似可執行的假下載命令。現有 Windows zip 的命名與 Rust launcher 位置見 `scripts/rust/release_assets.py:298`、`scripts/rust/mkbundle_windows.py:287`、`:299`。建議接受「短到可貼一行」，不要求能手抄完整雜湊。
5. **崩潰後如何還原？** 建議每個 Windows 使用者同時一場分享：固定的私有 `<使用者設定檔目錄>\AppData\Local\serialwrap-share-<SID>\` 容納 lock、隨機世代子目錄、bundle 與不含秘密的 journal。先寫 journal 再建資源；以 kill-on-close Job Object 持有 daemon、provider 與 helper，子程序先暫停建立、加入 job 再執行。常態 stop 經當前使用者 ACL 的控制 pipe；離線補清比對 owner、世代、程序建立時間及映像路徑，禁止跟隨 reparse point。免安裝 bundle 的 EXE 在 Windows 執行中可能不能刪；由啟動它的外層 PowerShell 等 EXE 離開再刪根，遇鎖保留 journal。匯出檔驗證成功才刪來源，`cleanup_pending` 不算還原成功。
6. **如何防止開到既有 daemon？** 分享 supervisor 直接啟動已驗證 bundle 的 `serialwrapd.exe`，使用私有設定，讓 daemon 自行 bind loopback port 0，透過繼承的私有 pipe 回報已綁的 endpoint 和世代；supervisor 監看該子程序 handle，退出即停止對該 endpoint 派送。不要探測空 port、關閉後再交給子程序搶綁，也不要呼叫一般 setup／service start。既有 Windows daemon 的預設 `48700` 與本案可能同機，依據 `README.md:408`。
7. **一週內是否加入遠端 console 或檔案？** 建議延期。題目的主要工作是 WSL `cmd submit` 與 Windows 本機 Tera Term 同步觀察；遠端 raw console 會另開一條可輸入密碼、需仲裁且不能重播按鍵的通道，擴大驗收面。

## 10. 工作切分

各項可由一位 owner 在 1–2 天內交付可獨立檢查的結果。**一週估算假設至少三條工作線並行，且第一天就有可用的 Win11／Tera Term／DUT。**

| 項目 | 工期 | 相依與完成條件 |
|---|---:|---|
| W1 契約與原生可行性 | 1 天 | 鎖定 share wire、CLI、profile 能力；實測標準權限 holder、Tera Term URL handler；記錄 A5 裁決。 |
| W2 Windows 單 COM 隔離 | 1–2 天 | 完成私有 daemon、實體 open 守衛、排除設定、明確 target；以另一個 COM 的零 open 嘗試驗收。 |
| W3 分享閘道與授權 | 2 天 | 在本機假 provider 上完成 TLS pin、claim／resume／revoke、原子領取、方法與回應白名單、失敗不外洩。 |
| W4 WSL 臨時 bench | 1–2 天 | 依 W1 契約與假閘道開發；完成 UDS 代理、代號、`benches`、重連及 submit 不重放。 |
| W5 Windows supervisor 與固定 console | 1–2 天 | 整合 W2、W3；完成實際 endpoint 回報、provider ready、自測、固定 Telnet URL、Ctrl+C。 |
| W6 Bootstrap 與 stop 補清 | 1–2 天 | 以本地 release mirror 驗首次使用、摘要失敗、保留紀錄、Job Object、程式占檔與重開後補清。 |
| W7 端到端、契約及發布判定 | 1–2 天 | 合流後跑 A1–A9、Windows 原生測試、release 體積與政策門檻；逐項附證據或保留未驗。 |

發布判定以三個結果為準：**其他 COM 零開埠嘗試、未授權或已撤銷連線零派送、合法受邀者能在正常 `--bench … cmd` 路徑取得板子輸出且 Tera Term 同步可見**。這三項任何一項缺證據，都不應把 #414 列為 0.5.3 已完成。

## W2 增量驗證界線

分享入口會嚴格驗證已出現的 Windows 排除設定型別；一般 daemon 保留原解析行為。
排除 COM、虛擬 console 對埠與開埠要求以同一實體 COM 鍵比對，接受設定中的 `COM5` 與 `\\.\COM5` 別名；`--share-device` 仍要求裸 `COM<n>`。
裝置來源觀察到選定裝置消失即撤銷世代。已見過但身分未知者不能在後來接受另一身分；首次嘗試後若仍無法核對原板，拒絕再次開埠並要求重開分享。
忙碌退避同時觀察 daemon 停止與該次 attach 作業取消；release 後不再增加底層 open 嘗試。Windows 繼承回報 handle 必須具備 pipe 寫入權限，驗證在初掃前完成。
上述自動化案例只使用本機替身。Windows 原生 pipe、com0com、ACL、Job Object 與完整 Z2 發布證據仍為 **BLOCKED-OWNER**，交叉編譯不代表實跑。

### 換板守衛情況表

第一次看到所選 COM 的那一刻決定身分：先取來源自己帶出的身分，沒有就在同一輪列舉後立即讀登錄，兩者都沒有就記為未知。之後任何不同的身分都撤銷分享。下表的 A、B 是同號 COM 的兩塊板，「空」是登錄還沒有這個 COM，測試都在 `crates/sw-pal/tests/share_device.rs`。

| 登錄與來源的先後 | 結果 | 測試 |
|---|---|---|
| 啟動時登錄已是 A | 分享 | `board_identified_from_the_start_is_shared` |
| 空 → 登錄出現 A | 分享 | `board_seen_first_by_registry_is_shared` |
| 空 → 來源看到、同一輪登錄出現 A | 分享（登錄較晚的正常啟動） | `late_registry_identity_in_the_same_scan_is_a_normal_start` |
| 空 → 來源帶出 A → 登錄才出現 A | 分享 | `identity_carried_by_source_bridges_a_late_registry` |
| 空 → 來源看到、同一輪登錄有 COM 但認不出身分（com0com） | 分享，只開一次 | `board_without_any_identity_is_shared_once` |
| 空 → 來源看到但整輪都認不出 → 登錄出現 B | 撤銷，零開埠 | `replacement_after_unidentified_sighting_is_never_opened` |
| 同上，但後來出現的其實是 A | 撤銷，零開埠；與上一列的觀察完全相同，無從區分 | `identity_that_appears_after_the_sighting_round_cannot_be_proven` |
| 同一輪記住 A → 登錄變 B | 撤銷，零開埠 | `replacement_after_same_scan_identity_is_never_opened` |
| 來源帶出 A → 登錄出現 B | 撤銷，零開埠 | `replacement_of_board_identified_only_by_source_is_never_opened` |
| 記住 A → 來源帶出 B、登錄仍是 A | 撤銷，零開埠 | `replacement_reported_by_source_before_registry_is_never_opened` |
| 同一輪來源帶出 A、登錄已是 B | 撤銷，零開埠 | `replacement_during_the_first_scan_is_never_opened` |
| 核對過 A，開埠途中變 B | 關閉 handle 並撤銷 | `replacement_while_opening_returns_no_handle` |
| 兩邊都沒看過就先開埠 → 之後出現 B | 撤銷 | `replacement_after_an_open_without_any_sighting_is_never_opened` |

**選定之後、開埠之前。** 使用者選定的是哪一塊，就是列出或核對這個 COM 的那一次檢查所看到的那一塊：清單的每一列都帶著當時的身分，選定時整列沿用，不另外讀取。看著清單考慮時換板，之後的核對就不會通過。之後每次啟動 daemon 都把剛核准的 USB instance 寫進私有根的 `chosen-device`（認不出身分的埠寫空內容）。daemon 建立守衛時就以它為身分，不再由自己第一次看到的板決定；當下不在場或不相同就回 `SHARE_DEVICE_EXCLUDED` 並結束，此時還沒有任何開埠嘗試。supervisor 另外在啟動 daemon 之前與接上 COM 之後各核對一次。

| 選定時 → 守衛建立時 | 結果 | 測試 |
|---|---|---|
| 列出或核對的前一刻才插上 A，之後一直是 A | 分享 | `a_board_plugged_in_just_before_the_port_is_checked_is_shared`、`a_board_that_appears_with_the_list_can_be_chosen_from_it` |
| 清單列出 A，選定之前換成 B 或拔除 | 拒絕，零開埠 | `a_board_swapped_while_choosing_from_the_list_is_never_shared` |
| A → A | 分享；daemon 重建後仍是 A 也照常接上 | `only_the_chosen_board_may_start_the_share`、`the_chosen_board_is_shared_and_rebuilt_normally` |
| A → 沒有這個 COM（之後插上 B 也一樣） | 拒絕，零開埠 | 同上第一支、`a_board_swapped_between_the_choice_and_the_daemon_start_is_never_opened` |
| A → B，或 A → 認不出身分 | 拒絕，零開埠 | 同上 |
| 認不出身分 → 認不出身分（com0com） | 分享，只開一次 | `only_the_chosen_board_may_start_the_share` |
| 認不出身分 → 沒有這個 COM，或變成 B | 拒絕，零開埠 | 同上、`a_board_swapped_between_the_choice_and_the_daemon_start_is_never_opened` |
| 守衛建立時相同，之後才換 | 撤銷，零開埠 | `a_board_that_replaces_the_chosen_one_later_is_never_opened` |
| 同一塊有序號的板以新的 PnP 節點回來 | supervisor 依序號重新核准，並寫入新的節點 | `the_daemon_is_told_exactly_which_board_was_approved` |
| 同一顆多通道 FTDI：這個 COM 名稱改配給另一個通道，或其中一次認不出通道 | 不沿用授權，要求重新分享；序號與型號相同不算證明 | `same_board_requires_the_same_ftdi_channel`（`crates/sw-share/tests/host_parts.rs`） |
| `chosen-device` 寫不進去，或 daemon 讀不到內容 | 不啟動／拒絕；不得當成沒有限制 | 同上、`an_unreadable_choice_is_refused_instead_of_ignored` |

**仍無法區分。** 以下兩種都要求換板的空檔沒有被任何一次列舉看到；看到空檔就會撤銷或拒絕。

- 同一個 USB 孔換上同型號、沒有序號的板子：Windows 給兩塊板的 PnP instance 相同，沒有其他證據可用。
- 換板前後都讀不出 USB 身分的埠：com0com 這類虛擬埠，或登錄一直沒有 USB 資料的裝置。程式只知道「認不出身分」，兩塊看起來一樣。這種埠只開一次，之後不重開也不接回，所以只剩選定到第一次開埠之間的空檔。

## W3 helper 介面與驗證界線

無參數啟動的 `serialwrap-share` 是私有 pipe helper（第一個參數為 `share` 時則是上述分享端）。呼叫端透過私有 stdin pipe 傳一行設定：`endpoint`（W2 已持有的 `tcp://127.0.0.1:<port>`）、所選裸 `com`、該 daemon 的 `session_id`、明確的 `profile` 布林值。helper 只連一次，失敗即停用此 daemon 連線，永不 fallback 或重連到重用的埠。W5 分享端不另外啟動這個 helper：supervisor 在同一行程內直接使用相同的閘道與傳輸，並監看 daemon 子程序。

helper 綁定自己的 loopback port 0，透過私有 stdout pipe 回報 `endpoint`、`fingerprint`、`share_id` 與一次性 `probe`。provider 必須指向這個入口。client 在固定 `/v1/share` WebSocket binary stream 內建立 TLS 1.3，精確驗證 SHA-256 pin 與握手簽章，再送任何秘密。禁止 0-RTT、TLS session resumption 與 key log；每代重新產生憑證。WS 握手與認證期限為五秒、同時最多十六條連線，每秒最多接受三十二條，WS frame／message 上限 32768 bytes。

從 provider 公開路徑完成 `probe` 才能透過控制 pipe 送 `{"op":"publish","host":"<合法 quick hostname>","expires_at":<UTC 顯示值>}`。這一步只允許一次，回傳 `sw1:` 連線碼；五分鐘期限從這一步的單調時鐘起算，UTC 值不參與授權。W5 負責實際公布及 UTC 顯示。probe 只驗本代目標狀態，不能取得 session／命令操作權。client 在已驗證的內層 TLS 上先送自己以 OS CSPRNG 產生的 256 位元 `resume_secret` 及 invite；claim 回覆遺失仍可用該秘密 resume。resume 只保留最新通道，整代上限八小時。

wire 定義在 `contracts/share_wire.schema.json`；request／reply 使用 TLS 內四位元組 big-endian 長度加 UTF-8 JSON，分別上限 8192／65536 bytes。外層與 params 僅接受具名物件；型別解碼拒絕重複鍵、未知欄位、大小寫變體與非白名單方法。submit 僅接受所選 COM、單行命令（UTF-8 最多 4096 bytes）、精確的預設 `agent` 或合法 `agent:` source、`mode=line`、priority 10、timeout 1～60 秒；沒有 profile 或非 READY 不派送 submit。正常 CLI 的預設 line payload 可直接映射；completion regex、背景執行與其他擴充欄位不在 W3 白名單。閘道以已綁定 session id 重建新 daemon request；外部不能指定另一個 session 或 cmd_id。

`session.list` 對外以所選 COM 作為 session_id，只回狀態、平台與 capabilities。`command.get` 只接受同代成功 submit 的 ticket；回傳正常 CLI 使用的狀態、錯誤與文字純量欄位，移除本機路徑和任意巢狀資料。output／stdout／stderr 各最多 16000 UTF-8 bytes，另依最終 JSON 編碼大小分配文字預算，在字元邊界縮短並以 `truncated:true` 明示。私有 daemon 回覆另設 1 MiB 上限，容許超過公開 frame 的輸出先投影；超過私有上限則關閉該連線，回 `ok:false`、`SHARE_FORBIDDEN` 與 `truncated:true`，不捏造成功或命令結果。最多保留 4096 個 ticket，滿額後拒絕新 submit。submit 送達後若無法取得 ticket，回 `SHARE_OUTCOME_UNKNOWN`，不重送。已收到 `SESSION_RECOVERING`、`SESSION_NOT_READY`、`FLASHING_BUSY`、`PROFILE_NOT_COMMAND_CAPABLE` 等可證明未入列的拒絕時回 `SHARE_FORBIDDEN`。W3 的私有 pipe 模式沒有 daemon 程序退出證據，不發出 `SHARE_DAEMON_DOWN`。錯誤細節不透出 daemon 回覆；未認證者統一收到 `SHARE_INVITE_INVALID`。

**daemon 沒有回應時的答覆。** 只有授權仍有效的請求才看得出 daemon 狀態；其他人的答覆與 daemon 正常時完全相同，而且不會去問 daemon。測試為 `an_authorized_guest_is_told_to_retry_while_the_daemon_is_silent` 與 `nobody_else_can_tell_whether_the_daemon_answers`；經過 CLI 與代理的是 `a_silent_daemon_is_retryable_through_the_proxy_and_the_command_is_not_sent`。

| 請求 | daemon 的狀況 | 答覆 |
|---|---|---|
| 已授權的查詢，或 submit 送出前的 READY 查詢 | 連不上或沒有回覆 | `SESSION_RECOVERING`（可重試；submit 沒有送出） |
| 同上 | 已由 supervisor 確認退出 | `SHARE_DAEMON_DOWN` |
| 同上 | 有回覆，但目標不在、尚未 READY、格式錯誤或過長 | `SHARE_FORBIDDEN` |
| 已授權的 submit | 送出後才失聯 | `SHARE_OUTCOME_UNKNOWN` |
| 只能觀看的分享送 submit，或查詢別人的 ticket | 任何狀況 | `SHARE_FORBIDDEN`，不問 daemon |
| 未授權、已撤銷、被取代、逾期，或查詢途中跨過八小時 | 任何狀況 | `SHARE_INVITE_INVALID` |

控制 pipe 的 `{"op":"revoke"}`、EOF、解碼或傳輸錯誤都會先撤權並關閉通道；revoke 成功回覆只表示 helper 已撤權，不代表 W2 daemon 已退出。撤權與每次派送共用同一鎖；READY 查詢回覆後、submit 派送前重驗八小時期限。成功認證後以短讀取逾時檢查停止，保留分批抵達的 frame，不以閒置時間撤銷認證；舊通道仍由撤權、resume 或期限到達時中止；已派送的板端副作用不能撤回。helper 不寫日誌、WAL、狀態檔或子程序 argv；秘密只在記憶體、主動交付碼與私有控制 pipe 出現；閘道同時攔截原始秘密與本代實際交付的完整 `sw1:` 碼，避免誤貼進命令後寫入 WAL。本機假 provider 同時終止外層 WSS 與 WebSocket，檢查 HTTP upgrade URI、headers 與解除 masking 後的 binary payload 均不含秘密；另以故意攜帶 sentinel 的握手驗證觀測範圍。假 daemon 的 marker 同時出現在 command.get 與本機假 console RX，僅證明 W3 轉送邊界；真實 daemon／Telnet 留待 W5。內層 TLS 由本機假 provider 轉送的測試驗證，不啟動 cloudflared、不連公網。

上述證據僅涵蓋 W3 元件；W4 的 CLI／helper 與假 provider 測試見本頁連線端說明。正式控制 pipe 的 revoke／EOF 及 `Server::stop()` 先在派送鎖內撤權，再對當時已認證的通道送出內層 TLS 的 `SHARE_ENDED`，最多等候 300 ms 後強制關閉。請求與停止依取得派送鎖的先後判定：請求先取得鎖就保留原結果，下一則訊息才是停止通知；停止先取得鎖時，該連線已讀入的請求不派送，直接收到 `SHARE_ENDED`（CLI 對 submit 一律回報 `SHARE_OUTCOME_UNKNOWN`，不重送）。通知失敗不延後撤權；單獨撤權、網路中斷或 helper 被殺都不能推論 ended。CLI＋helper＋本機假 provider 已涵蓋正式停止後的 ended 狀態，控制 pipe 另涵蓋停止及行程被殺的不同證據。固定 Telnet URL 已由 W5 提供；與真板 marker 同步、Windows 原生 ACL／程序監管的實跑與 A1～A9 完整發布驗收仍未交付，相關實機項維持 **BLOCKED-OWNER**。
