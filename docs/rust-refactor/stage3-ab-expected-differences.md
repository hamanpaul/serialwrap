# Stage 3：0.5.3 的 A/B 預期差異

本表為提案（編排者裁決，擁有者可推翻）。A 為凍結 Python daemon，B 為 Rust daemon，CLI 是同一份 Rust 位元組。只有下文特別標示的 2026-12-22 (a)～(d) 已獲擁有者核可；不得把產品的行為核可當成任意比較豁免。

基準：`9ef1a8c47`；`contracts/behavior_changes.yaml` revision 77、`ab_normalization.yaml` revision 6、`stage3_case_disposition.yaml` revision 4。依據為 `rulings/s3.md` 的 2026-12-22 N-01 差異處置、`rulings/v053.md`、plan 10 與 N-01 findings。裁決以 `origin/docs/parity-amendments` 的版本核對。沒有本輪實機 A/B 證據，以下除 N-01 已量測項外均為靜態推論。

## 比較面與讀法

L1.5 經 `tools/stage3/ab_diff.py` 比逐呼叫 JSON；bridge 另有輪詢折疊與 parallel 關聯。L2／L3 經 `tools/stage3/l23_compare.py`、`ab_verdict.compare_l2_reports` 比逐案判定，並不套用 L1.5 JSON 遮罩。下表的 L2／L3 欄位是案例斷言讀取的產品欄位，只有斷言造成 verdict 改變才進 A/B 差分。NA／VERDICT_ONLY 以正式處置表為準，本表不改既有處置。

「候選」表示案例碰到對應觸發條件才會出現，不能當成已重現。表內未指明的出口沒有具名觸發案，不授予豁免；非必要案例不會因寫在本表就自動加入出口。所有方向均為 A → B。

案例名稱也用於指出產品路徑，必須再按處置判讀可見範圍：`p7-latency-noise-login-with-delay-and-noise`、`s24-flash-baud-mirror` 為 VERDICT_ONLY，不比欄位；`l15-wal-interference` 在 Linux 為 NA_BOTH、Windows 為 VERDICT_ONLY，因此不在逐呼叫比較中看到 BC-36 的新欄位。`p7-invariants-release-during-login-waits-for-handle-close`、`p7-selftest-recover-recover-force-on-ready-runs-keys-first`、`p7-selftest-recover-selftest-classifications`、`sc28-console-backend-env` 都是 NA_A，僅跑 B 的絕對判定，A/B 看不到這些案例的雙側差異；表內同項其他 FULL 案仍須比較。

## 行為逐項對照（R1）

| 項目 | L1.5 案例、欄位與方向 | L2／L3 案例、欄位與方向；限制與依據 |
|---|---|---|
| BC-27 | `l15-multi-source-contention-console`、`hk-02-agent-preempt-human`、`hk-03-deferred-input-flush`：`command.status` done → accepted／pending_human／error，`detail.reason`、TX 等待；不遮罩 | L2 `f5-raw-ownership-survives-agent-rounds`、`f5-deferred-bytes-flushed`；L3 `p1-con-busy`、`p1-con-defer`：human 行／半行在途才觸發（推論）。仲裁結案的補充不得變成整案豁免；參照契約 BC-27 與 `session_core.rs` human gate |
| BC-28 | `hk-03-deferred-input-flush`、`hk-04-minicom-exit-cleanup`、`bc02-deferred-context-switch-clear`：斷線完整行不再消失，新增 `console_input_rejected` META／WARNING；保留 WAL 原斷言 | L2 `f5-console-peer-gone-recycled`、`f5-deferred-bytes-flushed`；L3 `p1-con-orphan`、`p1-con-defer`：斷線、reap／prune 路徑才觸發（推論）；契約 BC-28、`uart_io.py` 與 Rust console 清理 |
| BC-31 | `brcm-01-login-flow`、`p7-login-platform-matrix`、`p7-latency-noise-login-with-delay-and-noise`：短暫 prompt 已被後續 RX 蓋住時 A timeout／ATTACHED → B READY；一般登入無差異 | L2 `f10-creds-fixed-then-ready`、L3 `p0-clear-reattach`、`p1-rst-reboot` 為候選，需短暫發布邊界才見判定差異；契約 BC-31、兩側 `login_fsm` |
| BC-32 | `l15-half-prompt`、`p7-login-platform-matrix`：nonce 後 prompt 同行接 log，A 未 READY → B READY；不放過任意 stdout | L2 `f2-rx-window-crossing-prompt`、L3 `p1-rst-reboot` 候選；預設 ready probe 才有新成立路徑，自訂 probe 不概括；契約 BC-32、Rust `login_fsm.rs` |
| BC-34 | `sm-04-device-unplug`、`sc34-attach-recover-last-error-field` 候選：`session_id`／`com`／`device_by_id`、bindings、`released_row_migrated` META；A 可占用離線 target → B 保留宣告、分新 COM | L3 `p1-hp-reorder`、`p1-hp-cycle`、`p1-ho-persist` 候選；L2 現鎖沒有具名換板宣告案。單板不換名稱時不可推定有差異；契約 BC-34、兩側 session manager 的 target 選取 |
| BC-35 | `rc-01-interactive-mode-switch` 候選：既有 lease 下 A 換開 → B `SESSION_INTERACTIVE_BUSY`／soft_preempted，`interactive_session_id` 保留 | L2 `f4-interactive-line-cmd-defined`、L3 `p1-cmd-modes`／`p1-con-softpreempt` 候選；需既有 lease，line 模式不概括；契約 BC-35、Python arbiter 與 Rust interactive admission |
| BC-36 | 凍結出口內的 `hk-01-special-keys-raw`、`l15-stale-event-delay`、`l15-wal-interference` 使用 `assert_wal source:cli`：runner 送 `log tail-raw --from-seq 0`，A 缺 `available_from_seq`／`rotated_out` → B 有 nullable integer／bool。`ha-05-concurrent-submit`、`hk-03-deferred-input-flush` 已改直接讀檔，不再由這一步看到差異 | L2 `f12-wal-path-live`、L3 `p0-wal-live`／`p1-wal-fullrun` 只在讀取範圍模式並斷言額外欄位時影響 verdict（推論）。latest 模式無差異，`wal range` 原本已有兩欄。依據契約 BC-36、`func-test/runner.py::_step_assert_wal`、Rust `service.rs` 的 log.tail_raw／log.tail_text 分支；尚不增加此項遮罩 |
| BC-37 | `p7-quiet-reconfirm-attached-bootloader-probe-sets-stuck`、`p7-quiet-reconfirm-ready-bootloader-tail-terminal-d1`：A 可能 READY／一般 timeout → B ATTACHED、`last_error=BOOTLOADER_STUCK`、零登入 TX | 新 `f9-uboot-interrupt-not-ready`（鎖外，見下表），L3 `p1-rst-bootwindow` 為候選；契約 BC-37、SC-30，Rust bootloader tail 判定；不把 B 的絕對失敗遮掉 |
| BC-38 | `l15-dut-reboot-port-alive`、`l15-reboot-min-guard` 僅在主動取救援 lease 時才有差異，現有一般 reboot 步驟不足以證明觸發 | 新 `f9-reboot-boot-interrupt-lease`（鎖外）；L3 `p1-rst-reboot` 候選：A 拒絕／lease 被撤銷 → B `recovery_mode`、`boot_interrupt`、lease 保留、零自動 TX；契約 BC-38 |
| BC-39 | `l15-exclusive-open`、`l15-context-switch-deferred-input`、`l15-release-inflight` 候選（Linux 有外部 PTY holder 時）：A 關 console → B `retained_consoles`、`closed_consoles` 變少、vtty 保留；不新增遮罩 | L2 `f10-release-drain-receipt`；L3 `p1-ho-cycle`／`p1-con-liveness` 候選。Windows TCP console 不適用；契約 BC-39、Rust release console 保管 |
| BC-40 | `p7-invariants-release-during-login-waits-for-handle-close`、`sm-04-device-unplug` 候選：開埠改指取消，A／舊 B 的卡住 → B DETACHED，`last_error` 與回覆時機；不遮罩 | L3 `p1-hp-cycle`／`p1-hp-reorder` 候選。部分分支修的是 Rust 舊版而 Python 已正確，不能聲稱每個分支 A/B 必不同；契約 BC-40 的逐分支 Python 對照 |
| BC-41 | `p7-selftest-recover-recover-ready-ctrl-c`、`p7-selftest-recover-recover-force-on-ready-runs-keys-first`：recover 在途與自動重探相交才見額外 probe TX 消失、recover 結果變化 | L3 `p1-rst-recover` 候選；Python 本來有自己的互斥，不能以 Rust 0.5.2 缺陷推定 A 必失敗；契約 BC-41、兩側 recover／reprobe |
| BC-42 | `p7-selftest-recover-selftest-classifications`：期限前已有 RX、排程晚看到時，舊 B false → B `probe_ok`／`execution_marker` true；需另外核對 Python 時鐘路徑，不授豁免 | L3 `p0-selftest` 候選，L2 無專門期限邊界案。一般有餘裕時 A/B 看不到；契約 BC-42、self-test 等待迴圈 |
| BC-43 | N-01 27 個 bridge 案的 `session`／`sessions[]` 活動欄位：只接受 A null → B 有型別值；`hk-01-special-keys-raw` 結尾 `idle_for_ms` 實測 A 1814 ms → B 469 ms；ATTACHING 的連線／RX 欄位只限下文三案 `device attach`，`console_count` 只接受 0 → 1 | L2 `f4-activity-classification`／`f11-last-rx-age-sane`，L3 `p0-clear-reattach`／`p1-ho-cycle` 只會透過斷言見差異。擁有者 12-22 已核可；契約 BC-43、Python `SessionRuntime` 與 `_mark_tx`、Rust TX 結算 |
| BC-44 | `l15-reject-zero-tx`、`l15-multi-source-contention-cli`，`cmd submit` rc=2、兩側同錯誤碼：A 缺 `session` → B session 快照；僅共同的入列拒絕，不放過狀態拒絕或任何其他欄位 | L2 `f1-newline-rejected`／`f1-too-long-rejected`／`f2-queue-full-backpressure`，L3 沒有具名入列拒絕案。擁有者 12-22 已核可；Python `CommandArbiter.submit` 與契約 BC-44 |
| BC-45 | `sm-04-device-unplug`、`l15-transport-disconnect`：排空途中插回時 A DETACHED → B 自動重接；開埠／關閉結算不同，不放過任意狀態差異 | L3 `p1-hp-cycle`、`p1-hp-reorder` 候選；需排空窗口，不是一般拔插都不同；契約 BC-45、session convergence |
| BC-46 | `s24-xfer-pull-roundtrip` 候選：長傳輸持續有效進展時 A `TRANSFER_TIMEOUT` → B 成功，真的停滯仍失敗 | L3 `p1-cmd-file` 候選。兩側同 Rust CLI，CLI 預設等待改動本身 A/B 看不到；daemon 接收期限才可能不同；契約 BC-46 |
| BC-47 | `sm-01-attach-to-ready`、`sc34-attach-recover-last-error-field` 候選：重探與 attach/recover 相交時 B 不再無回覆／READY 未註冊；可能 `SESSION_QUEUE_FULL` → accepted | L3 `p0-clear-reattach`／`p1-rst-recover` 候選；Python 已有部分正確行為，正常登入 A/B 看不到；契約 BC-47 的三條歷史缺陷分支 |
| BC-48 | `hk-04-minicom-exit-cleanup`、`sc16-console-line-reject-log` 候選：`peer_present`／`console_count` 更新時間、WARNING；多執行緒持 fd 等限制才會延遲 | L2 `f5-console-peer-gone-recycled`；L3 `p1-con-orphan`／`p1-con-liveness`。Linux 專用，Windows A/B 看不到此變更；契約 BC-48 |
| BC-49 | `p7-log-capture-capture-skips-foreground`、`s24-flash-baud-mirror` 不量檔案 mode，通常看不到；權限收緊失敗有 WARNING，不是 WAL 內容豁免 | L2 `f12-wal-path-live`、L3 `p0-wal-live`／`p1-wal-reset` 只看 WAL 進展，同使用者可讀時看不到。跨使用者權限／ACL 沒有出口具名案，列 SPEC-GAPS；契約 BC-49 |
| BC-50 | 所有 `session list` 呼叫若 actor 超時：A 正常列／Python 等待 → B 保留 `stale:true`、`stale_reason:actor_unresponsive` 的列。正常回應 A/B 看不到 | L2 `f6-ping-during-long-op`／`f6-two-boards-no-starvation`、L3 `p0-clear-reattach` 候選。不得把 stale 或少列正規化掉；契約 BC-50 |
| BC-51 | `daemon start` 的輪詢與 digest cache 都在同一 Rust CLI，A/B 看不到這部分；daemon 立即死亡時 `DAEMON_EXITED` 仍須照報 | L3 `p0-doctor`／`p1-rst-daemon` 候選：較慢的 Python 與 Rust health 可能造成判定差異，但相同 CLI timeout 不是豁免理由；契約 BC-51 |
| BC-52 | stop diagnostics 在同一 Rust CLI，A/B 不因實作語言自動不同；daemon 卡住時 `stop_diagnostics`、行程狀態可能不同，保留 | L3 `p0-doctor`／`p1-rst-daemon` 候選。出口沒有刻意製造 D-state 案，不能宣稱覆蓋；契約 BC-52 |
| SC-11 | `ev-01-spawn-handler`、`p7-events-handler-timeout-kills-group` 候選：停止 handler 回收時間改動可能影響關機；有序關機的 Rust exit 1 差異早已明列不屬 diff，不擴大豁免 | L3 `p1-rst-daemon` 候選；正常回收 A/B 看不到，handler 故意卡到 5+3 秒才可能不同；契約 SC-11、兩側 daemon stop |
| SC-30 | `sc30-quiet-mid-login-aborts` 已 NA_A；`p7-quiet-reconfirm-attached-bootloader-probe-sets-stuck` 候選：取消時間與 `last_error` 的 BC-37 收斂，不能把所有 probe 失敗略過 | L3 `p1-rst-bootwindow` 候選；新 f9 案尚未入鎖。Python 同樣 arm 後零 TX，但結束 run 的時點不同；契約 SC-30 |
| SC-40 | Windows `sc28-console-backend-env`、`sm-01-attach-to-ready` 僅有 console_ports 設定才見 `console_port_*`；A 隨機 port → B 固定／fallback | L3 Windows `p1-con-liveness` 候選；既有出口未保證帶新設定。Linux PTY 看不到；TCP listener 重接保留連線可改變 console_count，不屬 BC-43 三案豁免；契約 SC-40 |
| SC-41 | Windows `sm-01-attach-to-ready`：`usb` 識別欄位可能只在 B 出現；exclude_usb 命中時 A 有 session → B 不開埠／無該 session | L3 Windows `p0-doctor`、`p1-hp-cycle` 候選：`usb_devices`／`usb_excluded`／`usb_unknown`／`usb_warnings`。Linux 無此欄位；未凍結新設定不能斷言已測；契約 SC-41 |
| SC-42 | N-01 bridge 案的 `daemon status` 前導觀測可能見 B 的 profile 世代／來源摘要；`daemon reload` A METHOD_NOT_FOUND → B 成功／PROFILE_RELOAD_*，但現有出口沒有 reload 案 | L2／L3 沒有 reload 具名必要案。不能因新欄位就整個 status 忽略；契約 SC-42、Rust daemon profile reload |
| SC-43 | `p7-stall-transport-stall-flip`：transport stall/recovered session_event 是 B 新能力，但未設定規則時看不到 handler 差異 | L2 `f3-device-error-names-selector`、L3 `p0-doctor` 候選；USB reset 是相同 Rust CLI，daemon 本機身分核對可能不同；既有出口沒有真正 usb-reset 案，不實跑／不遮罩；契約 SC-43 |
| SC-44 | Windows console 設定 `serial_console` 才見 `serial_console`／`transport`／peer/error、peer 關閉後 console 保留；A 不支援此設定 | L3 Windows `p1-con-liveness`／`p1-con-orphan` 候選；沒有設定與 Linux 都看不到，com0com 原生證據維持 BLOCKED-OWNER；契約 SC-44，擴充 SC-29 |

## 12-22 核可範圍與實作核對（R2、R3）

- (a) B11 舊版逐側刪除，只支援整數 pid；要改成兩側都安全才刪。安全＝空或明列自身 pid，包含 Python `_rpc_health_status` 產生的 `device`／`holder_unknown:true`／`pids:[self]` 形狀；缺欄位、未知 pid、其他 pid、非成功呼叫仍比較。無法辨認的 holder 不推定安全。
- (b) BC-43 已有產品契約與 Rust 測試，基準尚無比較規則。活動欄位只在 N-01 已觀測的命令與案例配對接受 null → 合法值：`session list` 27 案、`session console-attach` 11 案、`session console-detach` 9 案、`session console-list` 2 案、`session interactive-open` 1 案、`session recover` 3 案、`session activity` 1 案、`device attach`／`device release` 各 3 案、`cmd submit` 1 案；逐案清單見 `ab_normalization.yaml`，不取所有命令與 27 案的交叉集合。一般命令須兩側成功，`cmd submit` 只限 `l15-reboot-min-guard` 兩側同為 rc=2、ok=false、AUTOBOOT_QUIET 的既有 session 快照。ATTACHING 只限 `l15-context-switch-deferred-input`、`l15-exclusive-open`、`l15-release-inflight` 的成功 `device attach`，兩側同 session、同為 ATTACHING；路徑／vtty／RX 接受 null → 合法值，console_count 僅 0 → 1。其他數字變化照報。既有 volatile timestamp 不能遮住這些欄位的逆向 null 退步。
- (c) BC-44 已有產品契約，尚無比較規則。只限 `l15-reject-zero-tx`、`l15-multi-source-contention-cli` 的 `cmd submit` rc=2、ok=false、兩側同為 CMD_CONTAINS_NEWLINE 或 CMD_TOO_LONG；A 確實缺 session、B 有同 selector 的 session 快照。profile 行長限制／queue full 無 N-01 具名觸發證據，先不放過。
- (d) **已實作**：兩案 YAML 的 `assert_wal source:file`、`func-test/runner.py::_assert_wal_from_file` 與 `tests/test_functest_harness.py` 的直接讀檔正反例均已存在。本輪不重寫，也不刪原斷言。

比較規則提案的封閉種類為 `bc43_activity_null_to_value`、`bc43_attaching_null_to_value`、`bc43_console_zero_to_one`、`bc44_rejected_session_added`，均限定上列案例與命令。活動欄位明列 `last_tx_age_s`、`last_tx_at`、`last_probe_at`；後兩欄不再整鍵刪除，雙側字串仍沿用 `*_at` 時間映射，null、缺鍵與反向差異保留。其他活動數字（例如 `idle_for_ms`、`last_rx_age_s`）不新增豁免。封閉 schema 在 `contracts/ab_expected_differences.schema.json`，比較器同步以封閉列舉驗證，不讀取外部 schema 作執行期依賴。BC-43 的 27 案清單明列於 `ab_normalization.yaml`，不以 runner 或名稱前綴擴張。

## 七案處置提案（R5、R6）

核對 `tests/acceptance/cases.yaml`、Stage 3 分母鎖與處置 loader：七案目前全部不在任何 Stage 3 出口鎖。依 DP-2，鎖外列必須拒收，不能直接混入 `rows`；以下同時記入處置檔註解，不改 280 個既有執行列。提案依據均為「編排者裁決，擁有者可推翻」，沒有擁有者核可的宣稱。

| 新案 | 出口／平台 | 處置提案 | 理由與目前機制 |
|---|---|---|---|
| f9-reboot-boot-interrupt-lease | S3-L2-FULL-AB-LINUX／linux；Windows L2 尚不含 f9 family | NA_A（待入鎖） | BC-38 為 Rust-only 新救援語意；Python 不保證新 lease。Linux 須先登記分母，Windows 維持不屬出口 |
| f9-uboot-interrupt-not-ready | S3-L2-FULL-AB-LINUX／linux；Windows L2 尚不含 f9 family | NA_A（待入鎖） | BC-37 新 bootloader 收斂；Python 不保證 BOOTLOADER_STUCK。不得改 FAIL 成 PASS |
| f10-share-busy-holder-and-takeover | S3-L2-AB-WINDOWS／windows | NA_A（待入鎖） | Python 無分享功能；B 絕對判定，持有者與 take-over 仍須驗證 |
| f10-share-never-opens-other-com | S3-L2-AB-WINDOWS／windows | NA_A（待入鎖） | Python 無分享功能；不得略過 B 的跨 COM 安全斷言 |
| f10-share-restores-after-any-ending | S3-L2-AB-WINDOWS／windows | NA_A（待入鎖） | Python 無分享功能；所有結束路徑的還原都要保留 |
| f10-share-tera-term-opens-url | S3-L2-AB-WINDOWS／windows | NA_A（待入鎖） | Python 無分享功能；Tera Term 原生互動屬 BLOCKED-OWNER |
| f10-share-two-nat-same-screen | S3-L2-AB-WINDOWS／windows | NA_A（待入鎖） | Python 無分享功能；雙 NAT 真實拓樸屬 BLOCKED-OWNER |

五個 share 案只適用 Windows，Linux L2 不收；七案都是 L2，L1.5／L3 不收。現況鎖外是「不屬出口」，不是 NA／PASS 證據。不得增加 `alt_coverage:none` 或偽造 special_approval 以規避鎖。

## SPEC-GAPS

- 七案的 Stage 3 分母登記：目前 `tests/acceptance/regen_lock.py` 管 L1／cases 鎖，Stage 3 分母由 `tools.stage3.required_cases --add-only` 管理；本 brief 只允許前者變更凍結鎖。本項保留鎖與既有執行列，交編排者確認登記程序後再加入正式列。
- BC-36 範圍讀取新增的兩欄、SC-42 的 profile status 摘要、SC-41 USB 新欄位、BC-39 console 保留與 SC-40／44 的 console 持續連線，均可能影響既有案例；尚無本輪逐案單側觀測／豁免裁決，不加入猜測式遮罩。BC-49 跨使用者權限、BC-52 核心 D-state 未有現出口觸發證據。
- BC-43 的兩側皆非空而數值不同，不在核可方向；活動值與 console_count 超出最窄條件時保留差異。BC-44 的 queue full 與未註冊佇列分支不擴充具名案。
- 所有實機、Windows 原生、分享與擁有者出口證據維持 BLOCKED-OWNER。本輪不執行出口 driver。
