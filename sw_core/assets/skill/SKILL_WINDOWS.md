<!-- 本檔為 SKILL.md（Linux 版權威 skill）的 Windows 補充指南（#131）。
     刻意不含 frontmatter name，避免 skill loader 與 SKILL.md 撞觸發；
     以 `serialwrap skill --platform windows` 輸出，或隨 setup 物化到 skill 目錄。 -->

# serialwrap Windows 操作指南

> 原生 Windows（非 WSL）上安裝、啟動與日常操作 serialwrap 的完整流程。
> Agent 操作語意（命令仲裁、WAL、session 狀態機）與 Linux 版相同，見 `SKILL.md`；
> （含 Rust 0.5.3 起 `log tail-raw`／`tail-text` 範圍模式的 `available_from_seq`、`rotated_out` 欄位，BC-36）；
> 本檔聚焦 Windows 專屬差異：無 PTY → TCP console、無 systemd → on-demand、
> `/dev/serial/by-id` → SERIALCOMM 登錄列舉。


## STALL 通知與明確 USB 重置（Rust 0.5.3，SC-43，issue 233）

- 以 `serialwrap event add --file rule.json` 註冊 `kind:"session_event"` 規則，`pattern:{"kind":"event","value":"transport_stall"}`；離開事件用 `transport_recovered`。沿用既有 handler／逾時／停用機制；重探與 daemon 重啟不重複通知，收到 RX 後才重新武裝。完整格式見 `docs/serialwrap-spec.md` 8.7。
- `serialwrap event list` 列出規則；`serialwrap event test --selector COM0 --event transport_stall` 只預覽名稱與 selector 符合的規則，不執行 handler。0.5.2 拒絕新增此種類，載入時跳過並記錄規則錯誤；降版前另存規則檔。
- 通知保存失敗由既有 actor tick 重試，交付成功後才清除待送事件；不新增執行緒。
- 只有操作者明確要求才執行 `serialwrap device usb-reset --selector COM0`。daemon 只通知，重置在 CLI 同一次程序內執行；PAL 由當下 by-id → tty → busid 核對 USB 身分，寫入前再核對一次，不使用 attach 快取。
- 重置只接受本機 Unix socket；TCP／bench 轉送即使為 loopback 也拒絕，請在 daemon 主機執行。PAL 核對核心對端 PID、PID／mount／user namespace 及 root／dev／sys 掛載；attached tty 與 by-id 身分矛盾時，force 也不可略過。FLASHING 同 READY 須明確 force；holder 以 inode／裝置號比對，換路徑名稱仍會擋下。每筆通知在 actor 首次排入時固定啟停決定，恢復事件排在保存失敗的 STALL 後方也不例外。
- READY、前景／背景命令、lease、正在使用的主控 human console、共用 USB 的其他埠（含未綁定埠）及外部 tty holder，須明確 `--force`；先檢查 `affected_ports` 的埠名與對應 session。holder 由當次 `/proc` 掃描取得，空的 internal primary 不算使用中；force 不略過 by-id／busid 身分核對。
- 權限不足回 `USB_RESET_PERMISSION_DENIED`、結束碼 1，零寫入、不自行提權；只交給使用者完整的 `sudo <CLI 絕對路徑> --socket <目前 endpoint> device usb-reset --selector COM0`（原命令有 `--force` 才帶）。sudo 重新執行全部檢查，沒有直接寫 sysfs 的 shell 提示。
- CLI 寫入後最多等 15 秒讓同一 by-id 重新列舉，再回報 `reenumerated`、`session_state`、`last_error`。只有 `TRANSPORT_STALL` 清除才說已恢復；否則回「已重置，session 尚未恢復」、`USB_RESET_NOT_RECOVERED`、非零結束及下一步。不主動 attach、不自動重置或重試。非 Linux（含 Windows）、非 USB、by-id 不在、sysfs 不可讀明確失敗。
- 通知保存失敗由既有 actor tick 重試，沿用首次接收時的啟停決定；回條走立即回饋佇列，不阻塞 actor。`timeout_ms`／`cooldown_ms` 沿用 rule_set 的數字字串寫法。
- 實體 USB、sudo 及真實重新列舉尚未在實機驗證；最後檢查到寫入間毫秒級換板列已知限制。通知不代表重置授權，不把未恢復或未驗證的結果改成 PASS。

## 1. 安裝

**方式 A：release exe（免 Python）**

1. 從 GitHub release 下載 `serialwrap.exe` 與 `serialwrapd.exe`。
2. 兩個 exe 放同一目錄，並把該目錄加入 PATH（`daemon start` 會自動找同層的
   `serialwrapd.exe`）。

**方式 B：pipx（有 Python ≥ 3.10）**

```powershell
pipx install serialwrap   # pyserial 於 Windows 自動帶入
```

安裝後驗證環境：

```powershell
serialwrap doctor
```

Windows 版 doctor 檢查：`python`／`pyyaml`／`pyserial`／exe 是否在 PATH／
`supervision_mode`／daemon endpoint 是否可連／SERIALCOMM COM 裝置列舉
（藍牙 COM 自動排除）。

安裝新版本或升級時，從該版 bundle 的 `versions\<版本>\bin\serialwrap.exe`
執行 `setup`。setup 會先確認 RPC 埠可 bind，再寫入設定與監管工作。
升級前先關閉所有透過 serialwrap 附加的互動 console；只要有忙碌 session，setup
仍回 `SESSION_BUSY`，並列出各 session 的原因與建議處置。
本機管理 endpoint 優先序為明確 `--endpoint`／`--socket`、
`SERIALWRAP_ENDPOINT`／`SERIALWRAP_TCP_PORT`、`config.yaml` 的
`socket_path`、內建預設；TCP endpoint 僅接受 loopback。若只有內建預設
`48700` 無法 bind，setup 會由低到高搜尋 `48701` 至 `49151`，將找到的埠
寫回 `socket_path`，並讓 daemon 與工作排程器使用該 endpoint。明確指定的
埠無法 bind 時不會自動改埠。以
`netsh int ipv4 show excludedportrange protocol=tcp` 查詢保留區間；依 setup
提示修改 `socket_path` 或 `SERIALWRAP_TCP_PORT` 後重試。update、rollback 與
supervision-mode set 會保留已選定的 `socket_path`。

每次 bundle `setup`／update 都依當下的 HKCU 使用者 `Path` 值與登錄型別重新計算，
把固定安裝根的 `bin` 排在 PATH 最前及其他含 `serialwrap.exe` 的目錄之前，保留其他項目與
登錄型別；不改 System PATH，也不刪除舊安裝或舊 exe。第一次實際調整前，會在
安裝根的 `user-path-original.json` 記錄原始值與登錄型別，後續不覆寫；發生調整時
setup 輸出調整內容與紀錄檔位置。stderr 會列出排在後面的舊安裝路徑；請關閉並重新開啟
終端，讓新 PATH 生效。`setup --rollback` 只切換安裝檔案，不修改 User PATH。
PATH 寫入或 `WM_SETTINGCHANGE` 廣播失敗時，bundle 安裝仍完成，會回報
`user_path_update_failed` 並提示重新執行 `serialwrap setup`。

手動還原原始 User PATH 時，在 PowerShell 執行下列程式，將 `$installRoot` 設為
實際安裝根。它會依備份的 `present` 還原或移除 `HKCU\Environment\Path`，並依
`expandable` 還原 `REG_EXPAND_SZ` 或 `REG_SZ` 登錄型別；完成後登出再登入 Windows。

```powershell
$installRoot = 'C:\Users\<user>\AppData\Local\serialwrap'
$backup = Get-Content (Join-Path $installRoot 'user-path-original.json') -Raw | ConvertFrom-Json
$key = [Microsoft.Win32.Registry]::CurrentUser.CreateSubKey('Environment')
if ($backup.present) {
  $kind = if ($backup.expandable) { [Microsoft.Win32.RegistryValueKind]::ExpandString } else { [Microsoft.Win32.RegistryValueKind]::String }
  $key.SetValue('Path', [string]$backup.value, $kind)
} else {
  $key.DeleteValue('Path', $false)
}
$key.Close()
```

Rust 0.5.1 的 `profile_template_fields` 是 Rust-only advisory：比較出貨資產與單一線上
`profiles/default.yaml` 的共同 template 頂層 key 是否存在，不比較值或巢狀欄位。結果為
`matched`、`missing_fields`、`not_materialized`、`unavailable` 或 `no_common_templates`；
不可比較時 check 為 `ok=false`，但不改 doctor 整體 `ok` 或 exit code，也不表示 daemon
已載入／重讀 profile。OD-33 升級 gate 依事前選定的受版控政策精確比對缺漏，任何不可比較或集合差異均 FAIL。
p290（BC-09）的 Rust timeout recovery 預設只送 `[CTRL_C]`；template 的欄位省略或為
`null` 時採此預設，target 省略或為 `null` 時繼承 template。明確 `[]` 不送救援鍵，
`CTRL_D` 只有在清單明列時才送；一般 recovery 會使 deferred human 輸入失效。setup 的
`p290-template-migration-v1` 只為管理目錄中缺欄位的 `platform: prpl` template（包含改名
template）精確插入 `[CTRL_C]`，不覆寫已有值，也不改其他位元組。成功訊息在 stderr，
降級保留欄位；細節見 `SKILL.md` 與 `docs/serialwrap-spec.md`。

## 重讀 profile（Rust 0.5.3，issue 182）

修改啟動時 profile-dir 內的 YAML 後執行 `serialwrap daemon reload`，再以 `serialwrap daemon status` 的 `profile_generation`、`profile_loaded_at` 與 `profile_refs`（路徑、mtime_ns、SHA-256 digest）確認載入版本。`config.yaml` 不在範圍，修改監管／socket 等設定仍須依原程序處理。
新 target 的 YAML alias 在 reload 返回前可見；只支援板子尚未插上的情況，動態 COM 預配也受 owner 衝突保護。離線手動 attach 先取新世代 UART，fallback clear 後的 self-test 使用新 template 清單。

reload 不斷線、不送 UART TX，保留 human console、lease、capture 與背景命令。新設定在所選 session 下一次 clear 或無連線的 attach／recover 才套用；clear 會中斷該 session，請按目標逐一操作。fallback 重偵測、pin 同名也更新、detected／sticky 保留；YAML target 保留 COM／裝置 owner。主要用途是不斷線套用 template 修改。新 target 只在板子尚未插上、裝置（含已知別名與實體路徑）及 COM 均無 session／動態預配占用，且 alias 未指派（含離線持久化指派）時接受；只建 DETACHED，不送 presence，日後插入走既有熱插路徑。任一衝突整批回 `PROFILE_RELOAD_CONFLICT`，設定不變。在線板請用 `session pin`＋`session clear` 套用 template，或重啟 daemon 讓新增 target 生效；這些操作會中斷相應連線。同名 fallback 命中也會更新內容與來源，重試保留 holder 預查與 force。一次新增多筆 target 時，`alias.list` 在交換期間可能短暫只看到部分新 alias（已知 Low 限制）。

重讀與 alias 指派會序列化，既有離線指派及仍有效的自動 alias 不會被覆寫。任一 session 正在暫定偵測窗口（新 template 已重物化，bridge 尚未提交且尚未宣告 attach 失敗）時，整批回 `PROFILE_RELOAD_CONFLICT`；`conflicts` 列出該 COM 與「正在重新偵測 profile，完成後再重讀」，設定與世代不變。窗口檢查與設定交換在同一個 ownership 臨界區；提交、失敗、取消、session 移除或 actor 結束都會關閉窗口，完成後可再重讀。重物化之前若世代已變，依新設定重新偵測；未命中仍保留原 fallback。

`PROFILE_RELOAD_INVALID`：依 file／reason 修正檔案後重試；`PROFILE_RELOAD_CONFLICT`：依 conflicts 的 session／files 排除 owner、重複宣告或上限衝突。兩者均保留舊 catalog。舊 daemon 回 `METHOD_NOT_FOUND` 時 CLI 提示升級並 exit 2，不會代為重啟。

## 2. 啟動 daemon

```powershell
serialwrap daemon start
```

- 預設 bind `tcp://127.0.0.1:48700`（loopback RPC；可用環境變數
  `SERIALWRAP_TCP_PORT` 或 `SERIALWRAP_ENDPOINT` 覆寫）。
- `setup`／`service stop`／`restart` 與 daemon 管理命令會依共用 endpoint 優先序讀取 config；非 loopback TCP 不作為本機停機目標。
- setup 的 health ping 逾時會再檢查 singleton lock：鎖持有時不會啟動第二個 daemon，鎖可取得並釋放時才按 daemon 未執行處理。daemon 執行期埠 bind 失敗會提示查詢 Windows 保留區間並修改設定，不會自動換埠。
- 冪等：已有健康 daemon 時回 `already_running`，不會多開。
- daemon 以 detached 模式啟動，關閉目前的終端機視窗不會殺掉它。
- 停止：`serialwrap daemon stop`；狀態：`serialwrap daemon status`。
- 進階（手動前景執行，除錯用）：`serialwrapd.exe --socket tcp://127.0.0.1:48700`。

## 3. 用戶端基本操作

所有 client 子命令**免帶 `--endpoint`**（預設自動連 `tcp://127.0.0.1:48700`）：

```powershell
serialwrap daemon status
serialwrap session list
serialwrap session self-test --selector COM0
serialwrap cmd submit --selector COM0 --cmd "cat /proc/version" --source agent:demo --mode line
```

`session self-test` 僅在 session 狀態不明時用作診斷，不是每次命令前的必做步驟，也不會鎖定目標或替下一個 RPC 保留操作權。完成診斷後，其他操作仍依一般仲裁規則競爭前景槽；共通回應與 `probe_evidence` 說明見 [Self-test 行為](../../../docs/self-test.md)。

> 注意 selector 的 `COM0`/`COM1` 是 serialwrap 的**邏輯 session 編號**，
> 不是 Windows 裝置管理員的實體 `COM5`/`COM7`；對應關係看 `session list`
> 的 `attached_real_path`（如 `\\.\COM5`）。

> `session self-test` 在忙碌狀態時會被動回覆：一般前景操作、有效 queue、login／recover 或進行中的 background capture 回 `SESSION_BUSY`；有效 agent interactive lease 回 `SESSION_INTERACTIVE_BUSY`。回應的 `recommended_action` 為 `wait`，不送 probe、不新增 UART TX、不 suspend human、不確認 ready，也不清除 readiness pending。忙碌不代表故障。等前景工作或 capture 結束後重跑即可；也可依既有規則由下一個命令終結 capture。

Rust daemon 中，profile 設了 `max_console_line_chars` 的 session，`cmd submit` 會以命令 UTF-8 位元組數檢查單行上限；超過時回 `CMD_TOO_LONG`，`limit` 為 profile 值，命令不入列且不送 UART。此限制套用所有 `cmd submit` mode；human console 的整行輸入不套用。未設定上限時行為不變。

human 行在途時（Rust 0.5.2 起，BC-27，issue 364；Python 0.4.x 沒有）：命令以 `error`／`SESSION_BUSY` 結束且 `detail.reason=human_line_in_flight`，表示 human 在 console 上的命令還沒回到 prompt，稍後重試。`cmd submit` 回 `ok:true`、`status:"pending_human"`（`detail.reason=human_line_stuck`，附 `idle_s` 與 `recommended_action:"resolve_human_line"`；CLI 結束碼 2）表示 human 已有 10 秒以上沒有輸入、板子沒有回到 prompt（例如停在 `vi`、`top`）：命令沒有執行也不在佇列，不必 cancel；先用 `serialwrap session interactive-open --selector COM0` 開 lease，以 `interactive-send` 送 Ctrl-Z、`:q` 加 Enter 等按鍵讓板子回到 prompt 再 `interactive-close`，或執行 `serialwrap session recover --selector COM0` 清除在途行，再重送原命令。human 只留下半行（已打、尚未按 Enter 的字；issue 264）時，用 `interactive-send` 送 Ctrl-U 清行即可。卡住時（human 最後一次輸入已達 10 秒）`interactive-open` 即以 soft preempt 取得 lease（`soft_preempted:true`），不必等 human 的 60 秒活躍視窗；沒有 human 行在途時，60 秒的 human 活躍保護照舊（human 60 秒內有鍵入時 `interactive-open` 回 `SESSION_INTERACTIVE_BUSY`）。輪詢命令終態時把 `pending_human` 當成已結束。

`file pull` 的時限是「多久沒有進展」（Rust 0.5.3 起，BC-46）：`--chunk-timeout`（預設 `max(profile timeout_s, 30)` 秒）內只要持續收到這次 pull 的 base64 內容行或開始、結束標記就繼續等；kernel log、prompt 重畫等其他輸出不算進展，停住後 N 秒回 `TRANSFER_TIMEOUT`。沒有指定 `--timeout` 時 CLI 等到 daemon 回覆（最多 630 秒），有指定時照該值；接收階段另有總上限（自送出起 `max(N, 600)` 秒），來源不會結束時也一定結束；預設 N 下 115200 鮑率約 5 MiB 以上會先在 600 秒收到 daemon 的 internal timeout，傳輸隨後以 `TRANSFER_TIMEOUT` 結束、不寫本地檔。

### Dynamic session alias

- `serialwrap alias set --session-id <session_id> --alias <name>` 設定 session 自訂名稱；`serialwrap alias assign --by-id <COM 名稱> --alias <name>` 將名稱綁到實體 COM 對應的 by-id。
- Alias 優先序是 by-id 自訂名稱、session 自訂名稱、自動 `<template>+<number>`。dynamic／pin session 的有效名稱會跨 daemon restart 與 pin template 切換保留。
- Selector 只接受有效 alias、session ID 或 serialwrap 的邏輯 COM（如 `COM0`）。用 `serialwrap alias list` 查看 `effective` 與 `conflict`；同名衝突時先登錄者保留名稱，後續 session 使用自動 alias。YAML `targets` 維持 YAML alias。

## 4. Profile 設定

profile 與 Linux 版同一套規則，路徑在家目錄的 `.config`：

```
%USERPROFILE%\.config\serialwrap\profiles\*.yaml   ← template 與 targets 定義
%USERPROFILE%\.config\serialwrap\config.yaml       ← supervision_mode / socket_path / windows.exclude_coms
```

覆寫優先序：`daemon start --profile-dir` > `SERIALWRAP_PROFILE_DIR` > `XDG_CONFIG_HOME` > 預設。

YAML 三個頂層區段：

- `defaults`：全域預設（如 `log_dir`、`max_sessions`）。
- `profiles`：template 定義（`platform`、`prompt_regex`、`login_regex`、`ready_probe`、`uart.*` 等）。
- `targets`：**明確綁定** COM → template → 裝置。Windows 上 `device_by_id` 填實體 COM 名：

```yaml
targets:
  - act_no: 1
    com: COM0
    profile: prpl-template
    device_by_id: COM5     # Windows：實體 COM 名（Linux 為 /dev/serial/by-id/...）
```

- **沒有 `targets` 時**全走動態偵測：daemon 對每個非藍牙 COM 自動建 session、以
  template 偵測認 profile（`session list` 的 `profile_source: "detected"`）。此時
  `daemon status` 的 warning `no_profiles_loaded` 是正常的——它指「沒有明確
  targets 綁定」，不代表 template 沒載入。
- 查看生效結果：`serialwrap session list`（`profile`／`profile_source`／
  `attached_real_path`）；查 profile 檔本身直接開 YAML（`type`／`notepad`）。
- 改完 profile 後 `serialwrap daemon stop` ＋ `serialwrap daemon start` 重載。
- `platform=passthrough`（含 `others-template`）：經 pin／explicit target 選定後不 login、不 probe（即使設 `ready_probe`），attach 停在 `ATTACHED`（零 TX；動態偵測仍先送一個 `\n` 探測）；連續 30 秒無 RX 自動升 `READY` 並可下命令（SC-35）。`ATTACHED` 時 `cmd submit` 回 `SESSION_NOT_READY` 並附 `passthrough_ready_in_s`；命令建議帶 `--completion-regex`，`file.push`／`file.pull` 對 passthrough 一律回 `PROFILE_NOT_COMMAND_CAPABLE`。

## 5. 找到 human console 的連線端口

每個 session 有一個 `127.0.0.1:<port>` 的 TCP console listener（Windows 無
PTY 的替代，#84 PORT-2）。未設定固定 port 時為隨機配置，從 `session list` 讀：

```powershell
serialwrap session list
# 每個 session 的 "console_endpoint": "127.0.0.1:52085" 即是（#131）
```

`session console-attach --selector COM0` 的回傳亦帶 `endpoint` 與
`protocol: "telnet"`。

## 固定 TCP console 埠（Rust 0.5.3，issue 280）

在 `config.yaml` 設定 `windows.console_ports: {COM20: 5020}`，key 是實體裝置 by_id（Windows 為實體 COM 名），不是 session 的 COM 編號。只接受 1024～65535 的整數；格式錯、重複或等於 daemon RPC port 的相關筆目會被忽略並記 WARNING，由 `doctor` 指出。未設定仍隨機；TCP 只綁 `127.0.0.1`，Windows 採獨占綁定，已接受的 socket 關閉時以零 linger 送 TCP reset，可能丟棄尚未送出的 console 輸出，以免等待狀態阻擋停止後立即重綁。

指定埠綁不到時只記一次 WARNING 並退回隨機埠。以 `session list` 的 `console_endpoint` 連線，同時檢查 `console_port_configured`、`console_port_fallback` 與 `console_port_error`；`console_port_endpoint` 為 listener 的診斷地址，RELEASED 時仍保留（`console_endpoint` 維持 null）；指定與隨機 bind 都失敗時端點為 null，原因包含兩次失敗，後續 attach 成功更新診斷。`doctor` 顯示原因與實際端點，無 listener 時明示，無法取得清單時不宣稱成功。reattach、clear、換 template 保留同一個 session listener 與 port（含 fallback）；保留範圍限同一個 session、同一個 `device_by_id`。與 0.5.2 相同，`session bind` 改變裝置名稱會斷開全部 console、清掉清單與 primary 並關閉 listener，新裝置使用全新 hub 與獨立 RX 通道，舊 hub 收不到新板資料。bind 最多等兩秒確認舊 clients 與 listener 關閉；逾時記一次 WARNING 並成功，舊 hub 自行收尾，清單照常回應。同固定 port 在等待後仍綁不到時退回隨機。下次 attach 重建；同次掃描確認的 `COM20`／`\\.\COM20` 均可查到設定，兩者間改綁仍斷線重連、固定 port 不變。名稱歧義時不採用並以 WARNING 說明原因。清單只短暫讀取裝置相符的不可變診斷快照，不等 hub 或改綁作業；診斷在查詢期間換版時該次留空；session 移除或 daemon 停止也會關閉 listener。修改這項設定需重啟 daemon，`daemon reload` 不讀 config.yaml。Python 0.4.x 不變。

## com0com 序列 console（Rust 0.5.3，issue 393）

`serialwrap setup --with-com0com` 安裝選用驅動；另在系統管理員 PowerShell 以 bundle 的 helper 建立 **console 專用** pair（與 DUT 的 COM20:COM21 分開）：

```powershell
& '<bundle>\bin\sw-com0com-helper.exe' install --pair CNCA0=COM22,CNCB0=COM23 --physical-port COM3
```

`COM3` 是實體 DUT 的識別名稱，這個命令不會開啟它。`--physical-port` 可省略；指定時將 COM22 的 FriendlyName 設成 `c0c-COM3`、COM23 設成 `c0c-swrap-COM22-COM3`。更新名稱需要系統管理員；失敗只警告，不影響 pair 或 daemon。daemon 本身不寫登錄。

在 `config.yaml` 設定，再重新啟動 daemon：

```yaml
windows:
  serial_console:
    COM3: {console_port: COM22, peer_port: COM23}
```

daemon 獨占 **COM22**；人類在 Tera Term／PuTTY 的 **Serial 模式開 COM23**，不要開 COM22 或直接開 DUT。只有連上的對應 session 才會開 console 埠；peer 未開或開後關閉時，daemon 仍持有 COM22。寫入逾時且沒有前進會丟棄該 console 的顯示，之後有新輸出再試，不重播已丟棄內容；UART、WAL 與其他 console 不受影響。真正裝置 I/O 錯誤才關閉並依 1、2、4、8、16、30 秒退避重開；成功歸零，主動移除 console、session 結束或 daemon 停止則取消重開並釋放 handle。

DUT 移除時會釋放 console handle 並取消尚未到期或仍在開啟中的重開；下次 bridge 接上才重新啟用。設定名稱會以同一次裝置掃描確認的同板名稱解析，`COM20` 與 `\\.\COM20` 可互查；同板別名改綁仍關閉舊 hub、建立新 hub 並重開同一 pair，異板只採用新板的 pair。名稱或 pair 有歧義時不開啟並記 WARNING。

`serialwrap session list` 與 `serialwrap session console-list --selector COM0` 的 `serial_console` 提供 `transport: com0com`、`console_port`、`peer_port`、`connected`、`error`；console 列也附 transport 與 peer，沒開成時可從 error 看原因。開啟／關閉／重開記 INFO，開不起來記 WARNING；相同錯誤在恢復前不重複記錄。

若 setupc 回報 COM 號被 **ComDB 保留／logged as in use**，先在裝置管理員開啟「顯示隱藏的裝置」，確認號碼是否仍屬於有效或離線裝置。優先選另一組未占用號碼並同步修改設定；只在確認舊裝置已淘汰後，才由管理員移除其隱藏裝置／解除舊號碼保留。不要強制搶占、直接改寫 ComDB，或移除仍在使用的埠。helper 會保留 setupc stdout／stderr 的原因供判斷。

## 6. Tera Term 連線（建議走 Telnet）

console listener 講 **Telnet**（server 主動協商 char-mode + 遠端回顯，#131）：

1. File → New connection → 選 **TCP/IP**。
2. Host 填 `127.0.0.1`，TCP port# 填 `console_endpoint` 的 port。
3. **Service 選 Telnet**（不要選 Other）。
4. OK 連線後即為逐字元互動：打字即時透傳、回顯由 DUT 回送，體驗同 ssh。

建議 Terminal 設定（Setup → Terminal）：

- New-line Receive：`CR`（DUT 輸出多為 CRLF，選 CR+LF 會出現雙倍行距時改 CR）。
- New-line Transmit：`CR` 或 `CR+LF` 皆可（telnet 層會把 Enter 正規化為單一 CR）。
- **Local echo：不要勾**（遠端回顯已由 telnet 協商接手）。

首個 Telnet console 會取得 raw 擁有權。Rust 0.5.1（BC-23）會在 session 層鏡像這筆 TCP owner lease，待遇與 Linux 經 `console-attach` 的 minicom 對齊：

- `session self-test` 回報 `human_attached: true`；最後一次鍵入在 60 秒內時 `human_active: true`。agent 送命令前可據此判斷人類是否正在打字。
- 人類閒置時，agent `interactive-open` 會 soft preempt；人類仍在打字時回 `SESSION_INTERACTIVE_BUSY`（例外：Rust 0.5.2 起 human 行卡住時，即最後一次輸入已達 10 秒，60 秒內也會 soft preempt）。daemon 正在確認 READY（例如板子剛重開完）時也回 `SESSION_INTERACTIVE_BUSY`，不論有沒有帶 `--allow-attached`（Rust 1.0.0 之後的版本，BC-58，issue 485），過幾秒重試即可。
- agent interactive lease 會沿用 suspend／resume 與 deferred input 回放；TCP client EOF 會撤除該 client lifetime 的鏡像 lease。明確 `interactive_close` 關閉仍登記 TCP client 的 human lease（不論是 mirror 或普通 lease）後，同步不會立即補回 mirror。self-heal、retained／stash 還原與 `interactive_open` 等既有授權路徑重新授予該 client 時，以目前 console lifetime 清除撤權並維持修前的 Lease／LeaseIndex 記法；`interactive_open` 的普通 human lease 仍是 `Insert`，不帶 mirror 標記。detach、EOF、stale prune 與 release close-all 會在 lifetime 離開 console table 時立即清除撤權，不等待 EOF。
- 已有 human lease 時，預設 line mode 的 bare `--source human` `cmd submit` 在執行 gate 回 `SESSION_INTERACTIVE_BUSY` 且零 UART TX：人類請直接在 Tera Term 裡打字。
- `file.push`／`file.pull` 仍走 agent 執行政策與既有傳輸 gate；不因 bare human `source` 而改成 human lease 命令。

本包的接線證據為 Linux native TCP listener + fake UART/WAL；Windows 原生與 Tera Term smoke 另由編排者安排。

## 7. PuTTY／telnet.exe 連線

- PuTTY：Connection type 選 **Telnet**，Host `127.0.0.1`、Port 填 console port。
- Windows 內建 telnet client（選用功能）：`telnet 127.0.0.1 <port>`。

## 8. Raw（Service: Other）備援模式

仍可用 Tera Term「Other」或 PuTTY「Raw」連入，但：

- 連線瞬間會看到少量亂碼（12 bytes 的 telnet 協商 greeting）。
- 送出的 `0xFF` byte 會被當成 telnet IAC 解讀、收到的 `0xFF` 會成對出現
  （IAC 逸出）；純文字互動不受影響。
- client 端行為（行緩衝、無 local echo 抑制、Nagle）不受 server 控制，
  體驗不如 Telnet 模式。**建議一律走 Telnet**。

## 9. Windows 與 Linux 差異對照

| 面向 | Linux | Windows |
|------|-------|---------|
| human console | PTY（minicom 開 `/dev/pts/N`） | TCP loopback listener（Tera Term/PuTTY Telnet 連 `console_endpoint`） |
| RPC 通道 | Unix socket（`$XDG_RUNTIME_DIR`） | `tcp://127.0.0.1:48700`（loopback-only，無認證故拒綁非 loopback） |
| 監管模式 | systemd-user／system／on-demand | 僅 on-demand（無 systemd） |
| 裝置列舉 | `/dev/serial/by-id`（udev） | HKLM `SERIALCOMM` 登錄（藍牙 BTHENUM／`bthmodem` 自動排除；`windows.exclude_coms` 可手動排除） |
| 序列埠後端 | termios | pyserial（`SERIALWRAP_SERIAL_BACKEND` 可覆寫） |
| MCU 燒錄 | `/dev/ttyMCU` PTY-bridge（#55） | `device release` 釋放 COM → 外部燒錄工具獨佔 → `device attach` 收回（#54 語意） |
| 單例防護 | flock + socket probe | msvcrt 檔鎖 + TCP probe |

## 10. Remote Support（native Windows）

native Windows 支援 `serialwrap remote -R/-L`、`connect` 與 `benches`。請先安裝並設定 Win32-OpenSSH，確保 `ssh` 可由 `PATH` 找到，且認證方式可在非互動模式使用。Windows 隧道不使用 OpenSSH ControlMaster；`-R`、`-L`、行程生命週期與 readiness 由 serialwrap 管理。

```powershell
serialwrap remote user@AGENT_OR_RELAY:7777
serialwrap remote -L user@RELAY:7777
serialwrap connect <bench-code>
serialwrap benches
serialwrap remote stop 7777
serialwrap remote stop              # 停止全部隧道
```

`remote stop <port|all>` 是 `remote close` 的別名；省略參數時視為 `all`。
依 OD-12，隧道讓通過 SSH 驗證的使用者取得 DUT 完整控制權。僅用於單人工作站與可信 relay；不提供共享主機上的同使用者隔離。

如需手動管理，等價的 SSH 反向隧道為：

```powershell
ssh -N -R 7777:127.0.0.1:48700 user@AGENT_OR_RELAY
```

（Windows daemon 為 TCP loopback `48700`。）agent 端照舊 `serialwrap --endpoint tcp://127.0.0.1:7777`。

## 11. MCU 燒錄（device release / attach）

Windows 燒錄工具直接獨佔開 `COMx`，serialwrap 只需讓出 handle：

```powershell
serialwrap device release --selector COM0 --source agent:flash --reason "flash MCU"
# → 外部工具燒錄（此時 serialwrap 不持有該 COM）
serialwrap device attach --selector COM0
```

- **console 處理**：Windows 的 TCP console（TeraTerm／PuTTY 連入）在 `device release` 時照舊全部關閉，`device attach` 後需重新連入。Rust 0.5.3 起（BC-39，issue 329）保留人開著的 console 只適用 POSIX PTY，Windows 不變。

### COM 獨占與設定（BC-04、SC-09）

- **COM 獨占（BC-04）**：daemon 持有某 COM 時，其他程式（TeraTerm 直連 `COMx`、燒錄工具）**不可再直接開該 COM**——Windows 回 `ERROR_ACCESS_DENIED`，serialwrap 對應為 `DEVICE_STILL_HELD`（`pids: []`、`holder_unknown: true`，原因不明時不可視為可收回）。人類 console 走第 5～8 節的 serialwrap console 端口；外部工具獨佔先 `device release`，用完再 `device attach`。
- **設定探索順序（SC-09）**：`SERIALWRAP_CONFIG` → `%USERPROFILE%\.config\serialwrap\config.yaml` → 存在時的 `%ProgramData%\serialwrap\config.yaml`（系統檔唯讀）；寫入落在 `SERIALWRAP_CONFIG`（有設定時）或使用者設定檔。
- **socket 權限基線**：POSIX Unix socket 維持 `0660`，新建目錄權限依 process umask 決定；Windows 走 loopback TCP（`tcp://127.0.0.1:48700`），不套用此權限模型。
- **release 逾時（`DRAIN_STALLED`）**：`device release` 的 drain 逾 3 秒仍無成功的 handle 關閉回條時回 `DRAIN_STALLED`，session 維持 `RECOVERING`。此時**不要**讓燒錄工具開啟該 COM；以 `session list` 輪詢至 `RELEASED` 才交接，上限到期仍為 `RECOVERING` 時交由操作員檢查 daemon 與 handle。

## 12. 疑難排解

- 任何指令連不上 → `serialwrap doctor` 看 `daemon_endpoint`；未在跑則
  `serialwrap daemon start`。
- `session list` 沒有裝置 → doctor 的 `devices` 檢查（USB-serial 是否出現在
  裝置管理員；藍牙 COM 會被自動排除是正常的）。
- 換 port：設 `SERIALWRAP_TCP_PORT` 後重啟 daemon；client 端同樣設該環境變數
  或帶 `--endpoint tcp://127.0.0.1:<port>`。
- config.yaml 若殘留 WSL 的 unix `socket_path`，CLI 會自動改連 tcp 並在
  stderr 提示（唯讀不改寫；daemon start 會把正確 endpoint 寫回 config）。
- daemon 背景啟動時 stderr 會被丟棄：記錄改看
  `%USERPROFILE%\.local\state\serialwrap\serialwrapd.log`（`SERIALWRAP_STATE_DIR`
  下的 `serialwrapd.log`；超過 4 MiB 改名為 `.log.1`、只留一代）。要看 session 狀態轉移，
  以 `serialwrap -v daemon start`（INFO）或 `-vv`（DEBUG）啟動，或設定
  `SERIALWRAP_LOG_LEVEL`（其他命令的 `-v` 觸發的自動啟動與 `daemon restart` 不帶等級）。記錄不含帳密、命令內容與 UART 資料。
- 連線失敗時加 `-v`：錯誤行之後多一行 `serialwrap: 連線失敗 endpoint=127.0.0.1:<port> ...`，
  顯示實際連的 endpoint、來源與 errno。

### 背景工作、WAL 與 stdout 排查（issue 271、272、273）

板端是 POSIX shell 時，以下範例要求 PowerShell 7.3 以上、COM0 為 READY 且板端 `/tmp` 可寫；先將原生程式參數傳遞模式設為 Standard，保留傳給板端的雙引號。每次提交後以回應的 cmd_id 用 `serialwrap cmd status --cmd-id <cmd_id>` 查終態與 stdout。先探測並清空舊結果，避免誤讀；不要同時啟動多份使用相同路徑的工作：

```powershell
$PSNativeCommandArgumentPassing = 'Standard'
serialwrap cmd submit --selector COM0 --source agent:diag --cmd 'command -v setsid'
serialwrap cmd submit --selector COM0 --source agent:diag --cmd ': > /tmp/sw-job.rc'
```

依探測結果只選一條啟動（`sleep 5` 是示範工作）：

```powershell
# 有 setsid
serialwrap cmd submit --selector COM0 --source agent:diag --cmd 'setsid sh -c ''trap "" INT HUP; sleep 5 >/tmp/sw-job.log 2>&1; echo $? >/tmp/sw-job.rc'' </dev/null >/dev/null 2>&1 &'
# 沒有 setsid
serialwrap cmd submit --selector COM0 --source agent:diag --cmd 'sh -c ''trap "" INT HUP; sleep 5 >/tmp/sw-job.log 2>&1; echo $? >/tmp/sw-job.rc'' </dev/null >/dev/null 2>&1 &'
```

反覆提交並查狀態，直到 stdout 第一行是數字（後面可能多一行板端 shell 的 `[1]+ Done …`）；0 表示成功，非零表示失敗。提交成功不代表工作成功；可讀板端 `/tmp/sw-job.log` 排查，忽略 INT／HUP 也不保證重開機後存活。

```powershell
serialwrap cmd submit --selector COM0 --source agent:diag --cmd 'if [ -s /tmp/sw-job.rc ]; then cat /tmp/sw-job.rc; else echo running; fi'
```

板端命令與 Linux 版相同，已在 Linux 以真 daemon 與假板執行；PowerShell 的引號寫法只做過語法檢查，沒有在 Windows 實跑。

Rust 0.5.3 的 `log tail-raw`／`tail-text` 成功的範圍模式回 `rotated_out` 與 `available_from_seq`；latest 模式沒有這兩欄。`--from-seq N` 的 N + 1 小於現行檔第一筆可解析 seq 時 `rotated_out` 為 true；無資料時 `available_from_seq` 為 null。seq 由所有 COM 共用，不能從單一 COM 的 seq 間隔判斷缺段。輪替後依回應 `wal_path` 的目錄讀取 `raw.wal.ndjson.<UTC 時間戳>` 歸檔（同名可能有數字後綴），依 JSON 的 seq 和 COM 篩選；歸檔可能已被移走或刪除。`truncated` 僅描述現行檔。舊版用相同起點檢查，例如 `serialwrap wal export --from-seq 150 --limit 1`；有終點則加 `--to-seq`，依這次回應決定是否讀歸檔。

stdout 混入 prompt 時，先查執行中 daemon 實際載入的 profile 目錄與該 target 的有效 `prompt_regex`，target 可覆蓋 template；舊的未錨定規則可能留下 prompt 前綴。自行維護的 YAML 須自行更新並重新載入。輸出結尾沒有換行的問題自 Rust 0.5.1 起已修正；詳見 Linux 版「stdout 混入 prompt 的排查」。

### 板子停在 bootloader（BC-37，issue 326）

- Rust 0.5.3 起，RX 視窗最後一個非空行符合該 profile 的 `bootloader_prompts`（未設定時用內建 `^=> $`、`^U-Boot> $`、`^CFE> $`；出貨的 `prpl-template`、`brcm-template`、`smart4R-profile` 都含這三式加各自原有的）時，attach、`session recover`、自動重探與 READY 再確認都不會判 READY：session 停在 `ATTACHED`、`last_error=BOOTLOADER_STUCK`（`last_error_detail=matched_prompt=<pattern>`），不再送帳號、`post_login_cmd` 或 ready probe。`ATTACHED` 且 `last_error` 可自動重探時，任何一塊 RX 處理完尾行是 bootloader 尾行也立即改為 `BOOTLOADER_STUCK`。
- **鎖定期間 daemon 不會自動送任何字元**：自動重探、READY 再確認、quiet 期滿後的動作、`post_login_cmd`、ready probe 一律不送（U-Boot 的空 Enter 會重複上一個命令，或執行打到一半的命令），`last_error` 一直是 `BOOTLOADER_STUCK`。banner、autoboot 倒數、prompt 重畫、命令回顯、`printenv` 等輸出與 `Loading: ###` 進度都不會解除。TeraTerm／PuTTY console 與 `interactive-open --allow-attached` lease 的輸入照常送出，也不會解除。
- **自動解除**只認已離開 bootloader 的證據：kernel 開機訊息（行首的 `Starting kernel`、`Linux version <數字>`、`Booting Linux on`，或以 `[    1.234567]` 這種 kernel 時間戳開頭的行）、尾行是 login 提示或 `boot_done_regex`、尾行是含 `名稱@名稱`（如 `root@prplOS:/# `）的 shell prompt。出現後改回 `PROMPT_UNAVAILABLE` 重新確認，板子已在 shell 時自動回到 READY。kernel 訊息之後尾行又是 bootloader prompt 或 bootloader 命令的回顯時（例如 U-Boot 的 `echo Starting kernel`，或開到一半又重開機回到 `=> `）不算，仍維持鎖定。
- **要自己 `serialwrap session recover --selector COM0` 確認的情況**：板子開到 shell 但沒有上述證據（沒有 kernel 訊息、沒有登入提示、prompt 只有 `# ` 或 `$ `）時會一直停在 `BOOTLOADER_STUCK`。鎖定中 `session recover`（不帶 `--force`）與 `session attach` 只在尾行像 prompt（符合 `prompt_regex`／`login_regex`／`boot_done_regex`，且不是 bootloader 尾行或 bootloader 命令的回顯）時才送出確認；尾行仍是 `=> `、打到一半的命令或 bootloader 輸出時回 `BOOTLOADER_STUCK`、零 TX。`session recover --force` 不變。鎖定只對本次連線有效：daemon 重開或重新開埠後的第一個 probe 仍會送一個空行。
- 脫困：`serialwrap session self-test --selector COM0` 會回 `classification: "BOOTLOADER"`；以 `serialwrap session interactive-open --selector COM0 --allow-attached` 打 `boot`。自己送 `reboot` 之後想中斷 autoboot，見下方「reboot 後中斷 autoboot」。
- shell 輸出中間出現 `=> `、尾行是正常 prompt 時照舊 READY；passthrough（含 `others-template`）不變。自訂 `bootloader_prompts` 照你寫的判斷、不會自動補內建三式，不要涵蓋 shell prompt。
- 非 passthrough 的 profile 若以 `=> `、`U-Boot> `、`CFE> ` 當命令 prompt 且未設 `bootloader_prompts`，內建清單會把它判為 bootloader 尾行，session 永遠停在 `ATTACHED`＋`BOOTLOADER_STUCK`；要操作 bootloader 請用 passthrough 的 `uboot-template`，或明確設定不含該 prompt 的 `bootloader_prompts`。

### reboot 後中斷 autoboot（BC-38，issue 325）

- Rust 0.5.3 起，agent 送出 `reboot` 之後，session 名義上可能仍是 `READY`（非同步 reboot：`session list` 的 `ready_reconfirm_pending`、`boot_evidence_wait_remaining_s` 或 `boot_quiet_remaining_s` 有值），或是 `RECOVERING`（同步 reboot，daemon 在 quiet 中被動等待）。這段開機週期內 `serialwrap session interactive-open --selector COM0 --allow-attached` 直接授予救援 lease：回 `recovery_mode: true`、`boot_interrupt: true`，期限上限 120 秒，不必等 banner 或倒數行出現。其他時候的 `READY` 帶 `--allow-attached` 仍開一般 lease。
- 完整流程：(1) `cmd submit --cmd reboot` 回來後立刻 `interactive-open --allow-attached --timeout 120`；(2) 以 `interactive-send --interactive-id <id> --data enter --encoding key` 每 0.3 秒左右送一次，`interactive-status` 的 `screen` 尾行出現 `=> `／`U-Boot> ` 即停手；(3) 在 `=> ` 逐字驅動 U-Boot；(4) `interactive-close`（或到期）的當下（還有 `interactive-send` 在途時等它結束）板子仍停在 U-Boot → 收斂為 `ATTACHED`、`last_error=BOOTLOADER_STUCK` 並鎖定，daemon 不送空 Enter；板子已開到 Linux → 照常再確認回 `READY`（期限自 lease 結束重新起算）；中斷鍵不是 Enter（例如空白鍵）而沒攔到 autoboot 時，關閉 lease 前補送一個 Ctrl-U（`--data "$([char]21)"`），否則 READY 確認會等到最後一次按鍵後 60 秒（Rust 1.0.0 之後的版本，BC-57）；lease 開著時下 `session recover`，板子停在 U-Boot 時不帶 `--force` 回 `BOOTLOADER_STUCK`、零 TX；同步 reboot 的恢復送第一個空 Enter 之前也先看尾行，已停在 U-Boot 就不送；(5) 離開 U-Boot：再以 `interactive-open --allow-attached` 開 ATTACHED 救援 lease 送 `reset`（或 `boot`）加 Enter，看到 kernel 開機訊息即自動回 `READY`。
- lease 期間 U-Boot banner、autoboot 倒數行、又一次重開機都不撤銷 lease，已送出的按鍵不失效；daemon 不做 READY 再確認、自動重探與 reboot 恢復，不送任何字元，也不判逾時（`cmd submit` 仍回可重試的 `AUTOBOOT_QUIET`）。開機前就開著的一般 lease 在 banner 出現時照舊失效（DF-20，舊 `interactive_id` 回 `INTERACTIVE_NOT_FOUND`）；session 已確認回到 `READY` 之後，下一次重開機的 banner 也使救援 lease 失效。TeraTerm／PuTTY console 60 秒內有鍵入時 human 優先、回 `SESSION_INTERACTIVE_BUSY`（同步 reboot 的恢復期間也一樣），閒置時 human lease 先 stash、回應帶 `soft_preempted: true`，close 後還原 console 的 raw ownership；reboot 恢復的登入已在跑時回 `SESSION_RECOVERING`、`READY` 再確認的登入在跑時回 `SESSION_INTERACTIVE_BUSY`，稍候再開。

### 怎麼判斷板子沒反應（BC-43）

- 看 `session list` 的 `last_rx_age_s`（距最後一次收到 UART 資料的秒數），**不要看 `idle_for_ms`**：
  `idle_for_ms` 取收、送兩者中較近的一次，有人持續打字（或 daemon 在探測）時，就算板子完全沒回應，它仍然很小。
- 閒置的板子本來就可能很久沒有輸出，`last_rx_age_s` 大不代表故障。剛送過命令或按鍵之後
  `last_rx_age_s` 仍是 `null`（從沒收過資料）或持續增加，才值得懷疑，再跑 `serialwrap session self-test --selector COM0` 確認。
- `last_tx_age_s` 小不代表真的有位元組送到線上；`last_probe_at` 有值也不代表送過探測。
- Rust 0.5.0 起（與 Python 0.4.x 不同）：`last_tx_at`／`last_tx_age_s` 在任何送出都更新（含登入探測、
  human 打字、救援鍵，寫出 0 byte 也算）。`ATTACHING` 期間就看得到 `console_endpoint`、`attached_real_path`、
  `rx_*`，但 `session console-attach` 仍回 `SESSION_NOT_READY`。

## 停止診斷（issue 228）

RX STALL（`TRANSPORT_STALL`）只表示疑似無 RX，與停止行程卡在核心 D state 分開處理。監管停止失敗的 `stop_diagnostics` 及 doctor 的殘留行程說明含 state、wchan 與 SIGKILL 證據；權限不足或 Windows 不支援 proc 時為未知。殭屍與讀取途中消失為已停止，原結束碼不變；on-demand `daemon stop` 仍不等待退出。D 等待解除前再送 SIGKILL 無效，不能靠反覆 kill 或另起 daemon 根治。

systemd 停止診斷依 proc cgroup 的實際 unit 與 system／目前使用者 manager 範圍選取目標（含無參數 ExecStart），不依顯式 socket 推測另一個 daemon。停止前保留 PID 與建立時間，快照前後核對；PID 重用視為原行程已停止，無法證明身分則標未知。原生 Windows 沒有 proc 證據，維持明確降級。

依 `docs/serialwrap-spec.md`「停止診斷與復原」先確認正確裝置；WSL USB/IP 才由 Windows 擁有者執行 usbipd detach／attach，確認重新列舉與舊 PID 退出後再啟動。必要時先保存工作再執行 `wsl --shutdown`，它會關閉所有 WSL 發行版。原生 Windows 不套用 Linux D state 判讀。真實 USB/IP 故障、硬體復原及 Windows 原生尚未在實機驗證；不要把重置完成當作已恢復。

## Windows USB 排除與 WSL 交接（Rust 0.5.3，issue 322）

- Windows `config.yaml` 的 `windows.exclude_usb` 為清單，每筆可填 `vid_pid: "10c4:ea60"`、`serial`、`location`；同筆 AND、多筆 OR，值不分大小寫。空筆、未知鍵或錯誤型別整筆忽略並 WARNING；設定後重新啟動 Windows daemon。無設定沿用原有接管。 USB 反查先核對目前在場的 PnP instance，忽略離線歷史 PortName；在場清單不可讀時維持未知。doctor 與 daemon 共用含 serial_console 兩端的有效 COM 排除集合，登錄失敗仍揭露排除設定警告。
- `session list` 的選填 `usb` 與 doctor 裝置項的 `usb_devices` 提供 VID:PID、instance 以對照 `usbipd list`。`usb_excluded` 為排除 COM，`usb_warnings` 為格式警告；`usb_unknown` 表示未知身分仍自動接管，不代表排除成功。非 Windows 不輸出這些欄位。位置比對登錄 LocationInformation，無序號的 CH340 不可依生成的 instance 當序號匹配。
- 交給 WSL：Windows 先 `serialwrap device release --selector <Windows-session>`，新增排除並重新啟動 Windows daemon，再 `usbipd attach --wsl --busid <BUSID>`。已排除、沒有 session 時略過 release。
- 還給 Windows：`usbipd detach --busid <BUSID>`，移除排除並重新啟動 Windows daemon，再對保留的 RELEASED session `serialwrap device attach --selector <Windows-session>`。全新裝置可自動接管。兩端的 session selector 不一定等於實體 COM。
- 同一個 COM 號換成另一塊板（在場的 USB 裝置清單改變）時，下一次掃描就會重新辨識並套用規則；只有修改 `exclude_usb` 設定才須重新啟動 daemon。

## 13. 錯誤碼與 last_error 處置目錄（自動產生；勿手改）

本節由 `python3 -m tools.contracts skill-section` 依 `contracts/error_codes.yaml` 與 `contracts/session_last_errors.yaml` 產生；`error_code` 與 session `last_error` 是兩個不同命名空間。修改請改 `contracts/` 後重新產生。

### RPC／CLI error_code

<!-- BEGIN: generated-fact marker="error-codes" -->
| code | 介面／平台 | 可重試 | 意義 | Agent 處置 |
|---|---|---|---|---|
| `ALIAS_NOT_FOUND` | rpc／posix、windows | 修正參數後 | 要移除的 alias 不存在 | 以 session list 確認 alias 名稱後再重試 |
| `AUTOBOOT_QUIET` | rpc、rec／posix、windows | 是 | session 名義為 READY，但 boot quiet 視窗進行中或 READY 再確認尚未完成 | command.submit／file.* 直接拒絕依 retry_after_s 等待後重送；execute-time command.get 紀錄未帶 retry_after_s 時每 5 秒重試 |
| `BASE64_DECODE_FAILED` | rpc／posix、windows | 視情況 | 擷取到的 base64 內容無法解碼 | 檢查目標端 base64 工具與擷取內容後再重試 |
| `BENCH_ENDPOINT_NOT_REMEMBERED` | cli_local／posix、windows | 修正參數後 | --bench 指定的 bench 尚未以 connect 記住 endpoint | 先執行 serialwrap connect 記住該 bench 的 endpoint 後再重試 |
| `BENCH_STATE_IO_ERROR` | cli_local／posix、windows | 視情況 | benches.state.json 讀寫失敗（OS 錯誤） | 檢查 benches.state.json 的權限與磁碟狀態後重試 |
| `CHECKSUM_MISMATCH` | rpc／posix、windows | 視情況 | 傳輸後 md5 校驗值不符 | 重新傳輸；若持續不符，檢查來源檔與目標端儲存狀態 |
| `CHECKSUM_VERIFY_FAILED` | rpc、cli_local／posix、windows | 視情況 | 目標端 md5sum 無回應或無法擷取校驗值 | 確認目標端具備 md5sum 工具後重試；若為 setup bundle 驗證失敗則確認 release manifest 與 bundle 檔案完整性 |
| `CMD_CONTAINS_NEWLINE` | rpc／posix、windows | 修正參數後 | 命令字串含換行字元，拒絕送入 UART | 移除命令中的換行並以單行命令重送 |
| `CMD_NOT_CANCELABLE` | rpc／posix、windows | 否 | 命令已是 done 或 error 狀態，無法取消 | 改以 command.get 讀取既有結果，不需取消 |
| `CMD_NOT_FOUND` | rpc／posix、windows | 否 | cmd_id 不存在（已被淘汰或從未提交），或 result_tail 無法取得該命令的結果 | 確認 cmd_id 來源；命令紀錄只保留有限筆數，紀錄不存在不代表命令未執行，不得因此重送；先以 session self-test、log tail 或 WAL 查證目標狀態，是否重新執行由操作者決定 |
| `CMD_TOO_LONG` | rpc／posix、windows | 修正參數後 | 命令的 UTF-8 長度超過硬上限 16384 bytes，或超過 session profile 的 max_console_line_chars（console 單行上限，不含結尾換行），拒絕提交；limit 為實際套用的上限 | 縮短命令內容；limit 是 profile 的 console 單行上限時，做不到就把內容寫成腳本，以 file push 傳到 target 後執行。超過 4096 bytes 的軟上限仍會成功，但會附 CMD_LENGTH_WARNING 警告（非錯誤碼） |
| `COMMAND_ABORTED_IN_FLIGHT` | rpc、rec／posix、windows | 否 | 已確認至少寫出 1 byte 後，因 release 或 recovery 而中止，或命令執行中板子已重開（Rust，BC-55）；file.push／file.pull 為傳輸已寫出至少 1 byte 後，因 drain、世代過期或取消而中止（OD-62） | 命令已送出部分或全部：勿重送；先以 session self-test 確認目標狀態；file.push 另需確認 remote_path 與 /tmp/.sw_upload_* 後再決定是否重新傳輸 |
| `COMMAND_FAILED` | rec／posix、windows | 否 | 命令結果為 ok:false 但未帶 error_code 時的後備碼 | 視為失敗，先以 session self-test 確認狀態 |
| `CONSOLE_LINE_LIMIT_TOO_SMALL` | rpc／posix、windows | 否 | profile 的 max_console_line_chars 太小，放不下傳輸必要的命令 | 調大 profile 的 max_console_line_chars 後重試 |
| `CONSOLE_NOT_FOUND` | rpc／posix、windows | 否 | 指定的 console client_id 不存在 | 以 console list 取得現存 client_id 後再操作 |
| `DAEMON_ALREADY_RUNNING` | proc／posix、windows | 否 | daemon 啟動時發現同一實例鎖已被持有，或 socket 已可連線（非 JSON 回應，以 stderr 行與 exit 2 表示） | 勿重複啟動；以 serialwrap daemon status 確認既有實例 |
| `DAEMON_ALREADY_RUNNING_ELSEWHERE` | cli_local／posix | 否 | /proc 發現另一個 serialwrapd 綁定不同 socket（未使用 --force-spawn） | 改用既有 daemon 的 socket，或先停止另一個實例後再啟動 |
| `DAEMON_BINARY_NOT_FOUND` | cli_local／posix、windows | 修正參數後 | Windows 後端找不到 serialwrapd 可執行檔 | 確認 serialwrapd 已正確安裝且位於預期路徑後重試 |
| `DAEMON_EXITED` | cli_local／posix、windows | 視情況 | spawn 後 daemon 行程在就緒前即退出 | 查看 daemon 的 stderr 並排除原因後再執行 daemon start |
| `DAEMON_NOT_READY` | cli_local／posix、windows | 視情況 | spawn 後等待時間內 health.ping 未成功 | 以 serialwrap daemon status 確認是否已就緒；未就緒時檢查 daemon 行程，勿盲目重複 spawn |
| `DEVICE_ALREADY_BOUND` | rpc／posix、windows | 修正參數後 | 指定的 by_id 已綁定到其他 session | 以 session list 確認該裝置目前所屬 session，改用其他 by_id 或先解除既有綁定 |
| `DEVICE_NOT_BOUND` | rpc／posix、windows | 修正參數後 | session 未設定 device_by_id，無法 attach | 先以 session.bind 綁定裝置後再 attach |
| `DEVICE_NOT_FOUND` | rpc／posix、windows | 視情況 | 指定的裝置或 selector 解析不到對應裝置 | 以 device list 確認裝置在線且 by_id 正確，裝置出現後再 attach |
| `DEVICE_NOT_PRESENT` | rpc／posix、windows | 視情況 | by_id 不在目前的裝置清單中（未插入或尚未列舉） | 確認裝置已插入且 device list 可見後重試 |
| `DEVICE_STILL_HELD` | rpc、cli_local／posix、windows | 視情況 | UART 獨占開啟或 holder 預檢確認裝置仍被占用 | 等待已識別的外部持有者釋放後重試；force 只略過開檔前預檢，不會繞過實際開檔或鎖後 holder 掃描 |
| `DRAIN_STALLED` | rpc／posix、windows | 否 | device.release 的 drain 超過 3000 ms 仍無成功 handle 關閉回條，或收到 handle_closed=false 失敗回條（後者可立即回應） | 不要重開或讓外部工具開啟該裝置；依呼叫端等待上限輪詢 session get_state，只有 state 為 RELEASED 才交接；上限到期仍為 RECOVERING 時停止輪詢並交由操作員檢查 daemon／handle；再次 device release 不會加速完成 |
| `ECHO_ACK_UNSUPPORTED` | rpc／posix、windows | 修正參數後 | ack_mode 為 echo，但 bridge 不支援 echo 節流送出 | 改用其他 ack_mode 重試 |
| `EMPTY_RESPONSE` | cli_client／posix、windows | 視情況 | 連線已關閉但未收到任何一行回應 | 僅白名單唯讀方法可由 CLI 重試；其他方法先以 health.ping 確認 daemon 狀態 |
| `ENV_FILE_SOURCE_FAILED` | cli_local／posix、windows | 修正參數後 | env 檔以 bash -lc source 執行失敗（非 0 退出），或 Windows 讀取檔案時發生 OS 錯誤 | 確認 env_file 路徑與內容後重試 |
| `EXCEPTION` | rpc_frame／posix、windows | 否 | handler 拋出未預期例外，framing 層以 message 回傳（回應無 version） | 視為結果不明：先以 command.get 或 session get_state 確認狀態，不可假設未執行而直接重送 |
| `EXPECT_REBOOT_MODE_UNSUPPORTED` | rpc、cli_local／posix、windows | 修正參數後 | expect_reboot=true 與 interactive lease 按鍵模式不相容 | 移除 --expect-reboot 或改用 line／background 模式 |
| `FLASHING_BUSY` | rpc、rec、cli_local／posix、windows | 是 | session 處於 FLASHING 或 flash 臨界區，命令或操作被拒；Rust phase 包含 update_safety_check、supervision_set_safety_check | 等待燒錄結束（session 回到 ATTACHED 或 READY）後再重試 |
| `FLASH_TARGET_IS_CONSOLE` | rpc／posix、windows | 修正參數後 | 燒錄目標是可下命令的 console 裝置，且未指定 force，拒絕執行 | 改選非 console 的燒錄目標；此碼目前 production 不可達，僅作為契約保留 |
| `FLUSHED_BY_RECOVERY` | rpc、rec／posix、windows | 是 | 命令尚未執行即因 recovery 或 detach 被清空（未送出，可在 READY 後重送）；file.push／file.pull 為傳輸尚未寫出任何 byte 即因 drain、世代過期或取消而中止（OD-62） | 確認 session 已回到 READY 後才可重送 |
| `FLUSHED_BY_SHUTDOWN` | rpc、rec／posix、windows | 視情況 | daemon 停止時，尚未執行的排隊命令被清空（未送出）；在途的 session.self_test、session.recover、session.interactive_open 與 session.interactive_send 可能已送出 bytes，須依裝置狀態確認實際副作用；原子交接凍結後的有副作用 RPC 回 reason:"handoff_frozen" | 確認操作類型：排隊中且尚未送出的命令，待 daemon 重新啟動並確認 session 為 READY 後可重送；在途操作可能已送出 bytes，須先確認實際副作用，不得只憑此錯誤碼自動重送 |
| `FORCE_RECOVER_TIMEOUT` | rpc／posix、windows | 視情況 | 強制 recover（clear 後重新 attach）在 10 次、每次 1 秒的窗口內未達 READY | 以 session get_state 確認目前狀態後，再決定重試 recover 或處理裝置 |
| `INTERACTIVE_EXPIRED` | rpc／posix、windows | 否 | 互動 lease 已逾時失效 | 重新 interactive open 取得新的 lease 後再送出 |
| `INTERACTIVE_NOT_FOUND` | rpc／posix、windows | 否 | interactive_id 不存在，或 lease 狀態已不是 active | 重新 interactive open 取得 interactive_id |
| `INTERNAL_ERROR` | cli_local／posix、windows | 否 | CLI 本地流程發生未預期例外；Rust CLI phase 包含 service_disable、service_enable、service_restart_enable、autostart_lock、update_journal、update_autostart_hold、update_autostart_release、install_recover、update_start_and_verify | 回報例外訊息；勿假設操作已失敗而重送寫入型命令 |
| `INVALID_ARGS` | rpc、cli_local／posix、windows | 修正參數後 | 參數缺漏或型別／值不合法（RPC 分派或 CLI 參數驗證） | 依 CLI 或 RPC 說明修正參數後重送 |
| `INVALID_BENCH_CONFIG` | cli_local／posix、windows | 修正參數後 | benches.yaml 驗證失敗 | 修正 benches.yaml 的欄位後重試 |
| `INVALID_BENCH_STATE` | cli_local／posix、windows | 修正參數後 | benches.state.json 結構錯誤 | 檢查 benches.state.json 內容，結構損壞時需人工修復後重試 |
| `INVALID_COMPLETION_REGEX` | rpc、rec、cli_local／posix、windows | 修正參數後 | completion_regex 驗證失敗（空字串、超過 1024 bytes、無法編譯，或可匹配空字串） | 修正 completion_regex 後重送 |
| `INVALID_ENDPOINT` | cli_client、cli_local／posix、windows | 修正參數後 | endpoint 格式錯誤（tcp 缺 host 或 port、unix 路徑非絕對、未知 scheme） | 改用 tcp://host:port 或絕對 unix socket 路徑格式後重試 |
| `INVALID_EXPECT_REBOOT` | rpc、cli_local／posix、windows | 修正參數後 | expect_reboot 必須為布林值或 null；字串、整數等不做真值轉換 | 以 --expect-reboot 開啟旗標或省略旗標，不要傳字串／整數 |
| `INVALID_JSON` | rpc_frame／posix、windows | 修正參數後 | 該行不是合法 JSON，連線保持並續讀下一行（回應無 id 與 version，且為非緊湊分隔符） | 修正請求的 JSON 格式後重送 |
| `INVALID_METHOD` | rpc_frame／posix、windows | 修正參數後 | 請求的 method 欄位不是字串（回應保留 id，無 version） | 以字串形式的 method 重送 |
| `INVALID_REQUEST` | rpc_frame／posix、windows | 修正參數後 | 請求 JSON 不是 object（回應無 id 與 version，且為非緊湊分隔符） | 以 JSON object 格式重送 |
| `INVALID_RESPONSE` | cli_client／posix、windows | 否 | daemon 回應不是合法 JSON，或解析後不是 object | 勿直接重送寫入型命令；先以 health.ping 與 session get_state 確認 daemon 與 session 狀態 |
| `INVALID_RULE_SCHEMA` | rpc／posix、windows | 修正參數後 | 事件規則的 schema 驗證失敗 | 依 schema 修正 rule 欄位後重送 event.rule_set |
| `INVALID_TARGET` | cli_local／posix、windows | 修正參數後 | remote target 不是 [user@]host:port 格式，或 port 超出範圍 | 修正 target 格式後重試 |
| `LOCAL_FILE_NOT_FOUND` | rpc／posix、windows | 修正參數後 | daemon 端看不到 local_path（以 daemon 身分判斷檔案是否存在） | 確認路徑存在且 daemon 具讀取權限後重試 |
| `LOG_OPEN_FAILED` | rpc／posix、windows | 視情況 | session log 檔案開啟失敗（OS 錯誤） | 檢查 log 目錄權限與磁碟空間後重試 |
| `METHOD_NOT_FOUND` | rpc／posix、windows | 否 | method 不存在 | 改用 serialwrap 支援的 method 名稱重送 |
| `MOVE_FAILED` | rpc／posix、windows | 視情況 | mv 之後未見 sentinel，無法確認檔案搬移結果 | 先確認目標檔與暫存檔狀態，再決定是否重試 |
| `MOVE_TIMEOUT` | rpc／posix、windows | 視情況 | mv 之後 prompt 逾時，搬移結果不明 | 先確認目標檔與暫存檔狀態，再決定是否重試 |
| `NEEDS_SUDO` | cli_local／posix | 修正參數後 | systemd-system 的 start、stop 或 restart 未帶 --with-sudo | 加上 --with-sudo 後重試（提權動作需人工確認） |
| `NOT_READY` | rpc／posix、windows | 視情況 | session 為 command-capable 且狀態非 READY／ATTACHING，又無 last_error 可回報；SC-34 起 session.attach 改回 SESSION_NOT_READY | 此碼目前 production 不可達，僅作為契約保留；session.attach／session.recover 失敗時請讀取頂層 last_error 並依該值的處置指引操作 |
| `NO_ACTIVE_CAPTURE` | rpc／posix、windows | 否 | session 沒有進行中的 log capture | 確認是否已執行 log start；若無進行中的 capture 則無需 stop |
| `NO_SYSTEMD` | cli_local／posix、windows | 修正參數後 | on-demand 或未知的監管模式下呼叫 service 管理動作 | 依 supervision_mode 改用正確的 daemon 管理方式（on-demand 使用 daemon start 與 daemon stop） |
| `PROFILE_IS_EXPLICIT` | rpc／posix、windows | 修正參數後 | session 的 profile 來源為 yaml-target，不可 pin 或 unpin | 改為修改 YAML target 設定，而非使用 pin 或 unpin |
| `PROFILE_NOT_COMMAND_CAPABLE` | rpc／posix、windows | 否 | session 為 ATTACHED 且非 passthrough 的 profile 不支援命令（command_capable 為 false），或 file.push／file.pull 的目標為 passthrough（任何狀態） | 命令使用 command-capable profile；passthrough 檔案傳輸改用互動 console |
| `PROFILE_RELOAD_CONFLICT` | rpc／posix、windows | 修正參數後 | profile candidate 與既有 owner 或 session 上限衝突 | 依 session 與檔案清單排除 ownership 衝突後再 reload |
| `PROFILE_RELOAD_INVALID` | rpc／posix、windows | 修正參數後 | profile 讀取、解析、驗證或建立新 target 失敗 | 修正回報的檔案與原因後再 reload |
| `PROMPT_TIMEOUT` | rpc、rec／posix、windows | 否 | 命令逾時且未達完成條件；Rust 依有效 profile timeout_recovery_keys 救援，語言層預設只送 CTRL-C，passthrough 維持 READY 且不送救援按鍵 | 命令結果不明：先以 session self-test 與 session get_state 確認狀態，再由操作者決定是否重送 |
| `PROMPT_TIMEOUT_FORCE_RECOVERED` | rpc／posix、windows | 否 | session.recover 的設定救援鍵未恢復 prompt 後，經 force clear 與重新 attach 成功（ok:true 回應，非失敗）；空清單時直接進入此路徑 | 命令已執行，勿重送；以 session get_state 確認當前狀態 |
| `PROMPT_TIMEOUT_RECOVERED` | rpc、rec／posix、windows | 否 | 命令逾時後由有效 profile 設定的救援鍵救回 prompt（Rust 預設只送 CTRL-C；ok:true 回應）；命令紀錄不寫入此碼，僅 capture 保留 | 命令已中止且不會自動重送；依 stdout 判斷結果，必要時由操作者決定是否重送 |
| `PULL_PARSE_FAILED` | rpc／posix、windows | 視情況 | 擷取輸出中找不到 sentinel 區段，且無 encoder 失敗 sentinel | 確認目標端 encoder 輸出正常後重試 |
| `READY_UNCONFIRMED` | rpc、rec／posix、windows | 否 | READY 再確認逾 300 秒或已達 5 次仍未確認，拒絕 agent 命令 | 勿重送；執行 serialwrap session self-test 取分類，再依分類處理 |
| `REMOTE_BIND_UNVERIFIED` | cli_local／posix、windows | 視情況 | expose tcp 模式下 relay 的 ss 驗證失敗，或綁定位址非 loopback | 確認 relay 僅綁定 loopback 位址後重試 |
| `REMOTE_NOT_SUPPORTED` | cli_local／posix、windows | 修正參數後 | daemon start 不支援遠端 endpoint；Windows 僅接受 loopback endpoint | 在本機啟動 daemon；Windows 若使用 TCP endpoint，請指定 loopback 位址 |
| `RULE_NOT_FOUND` | rpc／posix、windows | 否 | 指定的 rule_id 不存在 | 以 event rule list 確認 rule_id 後重試 |
| `SAMPLE_READ_FAILED` | cli_local／posix、windows | 修正參數後 | profile test 讀取樣本檔失敗 | 確認樣本檔路徑與讀取權限後重試 |
| `SEND_FAILED` | rec／posix、windows | 否 | send 回呼拋出例外，無法確定命令是否已送出（結果不明） | 勿自動重送；先以 session self-test 與 command.get 確認狀態，再由操作者決定 |
| `SESSION_BUSY` | rpc、rec、cli_local／posix、windows | 是 | 同一 session 的前景操作仍在進行中 | 等待前景操作完成後重試 |
| `SESSION_INTERACTIVE_BUSY` | rpc、rec／posix、windows | 是 | 已有不可搶占的 interactive lease、SC-13 到期收尾的 ownership restore 尚未完成，或 daemon 正在確認 READY（session.interactive_open；Rust，BC-58）；相關操作被拒 | 等待 interactive lease 結束、到期收尾或 READY 確認完成後重試 |
| `SESSION_NOT_FOUND` | rpc／posix、windows | 修正參數後 | selector 未對應任何 session | 以 session list 確認 selector 正確後重送 |
| `SESSION_NOT_READY` | rpc、rec／posix、windows | 視情況 | session 狀態不符（非 READY，或 bridge 不存在）；session.console_attach 於 console 轉送執行緒不可用，或 TCP console 沒有可連的端點時亦回此碼（Rust 0.5.3 起）；session.attach／session.recover 失敗時另附 last_error、last_error_detail；passthrough ATTACHED 時附 passthrough_ready_in_s | session.attach／session.recover 失敗時先讀 last_error、last_error_detail 並依 Session last_error 表處置；終態值勿反覆重試，其他暫時狀況可等待 READY 後再重試 |
| `SESSION_QUEUE_FULL` | rpc／posix、windows | 是 | session 已接受或執行中的命令（含已 cancel 但 worker 仍執行）達 256 筆上限 | 等待排隊命令完成後重試 |
| `SESSION_RECOVERING` | rpc、rec／posix、windows | 是 | session 恢復中（RECOVERING），操作暫不可用 | 等待恢復完成（session get_state 不再顯示 RECOVERING）後重試 |
| `SHARE_CLEANUP_PENDING` | proc／posix、windows | 視情況 | 已有一場分享、RX 紀錄尚未處置、無法確認有沒有分享，或連線端的代號還沒清完 | 依 message 處理後執行 share stop --keep-log 或 --discard-log；連線端用 connect <代號> --close |
| `SHARE_DAEMON_DOWN` | proc／posix、windows | 視情況 | 已認證分享的私有 daemon 無法提供狀態或命令結果 | 由分享端確認授權與連線；不自動重送 submit |
| `SHARE_DEVICE_EXCLUDED` | proc／posix、windows | 修正參數後 | 私有分享目標命中排除條件，或無法完整驗證限制；初掃前拒絕啟動 | 檢查私有設定中的排除規則與實體 COM；不可停用排除規則來繼續分享 |
| `SHARE_ENDED` | proc／posix、windows | 視情況 | 僅依內層已認證的結束通知回報；傳輸中斷不能推論分享已停止 | 檢查 benches 的證據狀態；重新取得分享或 connect <代號> --close |
| `SHARE_FORBIDDEN` | proc／posix、windows | 視情況 | 分享方法、欄位、selector、ticket 或能力不允許；沒有 profile 或未 READY 時零 submit | 由分享端確認授權與連線；不自動重送 submit |
| `SHARE_INTEGRITY_FAILED` | proc／windows | 否 | 隨附 cloudflared 的 SHA-256 不符 | 重新安裝；不要略過核對 |
| `SHARE_INVITE_INVALID` | proc／posix、windows | 視情況 | 未認證、邀請無效或過期、重放、世代撤銷；未認證者一律相同回覆 | 由分享端確認授權與連線；不自動重送 submit |
| `SHARE_OUTCOME_UNKNOWN` | proc／posix、windows | 視情況 | submit 可能已抵達私有 daemon，但未取得可確認結果；不可自動重送 | 由分享端確認授權與連線；不自動重送 submit |
| `SHARE_PROBE_FAILED` | proc／windows | 視情況 | 無法從公開入口或本機 console 驗證分享 | 檢查網路後重新分享 |
| `SHARE_PROVIDER_UNAVAILABLE` | proc／windows | 視情況 | cloudflared 缺少、結束或逾時 | 檢查安裝與對外連線後重新分享 |
| `SHARE_TUNNEL_UNREACHABLE` | proc／posix | 視情況 | 無法取得代理或已認證分享的傳輸；沒有遠端停止證據，不會改連本機 daemon | 檢查 benches 的證據狀態；重新取得分享或 connect <代號> --close |
| `SHARE_UNSUPPORTED` | proc／posix、windows | 否 | share 只支援 Windows，或找不到隨附的 serialwrap-share.exe | 在接著 UART 的 Windows 執行 |
| `SOCKET_ERROR` | cli_client／posix、windows | 視情況 | 連線失敗（connect 或 send／recv 的 OS 錯誤，或平台不支援 AF_UNIX） | 僅白名單唯讀方法可由 CLI 自動重試；其他方法先以 health.ping 確認 daemon 狀態再決定 |
| `SOCKET_UNAVAILABLE` | proc／posix | 否 | socket 路徑存在但 connect 失敗（非 ENOENT 與 ECONNREFUSED），非 JSON 回應，以 stderr 行與 exit 2 表示 | 檢查 socket 路徑的權限與殘留檔案後重試 |
| `SOURCE_RESERVED` | rpc、cli_local／posix、windows | 修正參數後 | 外部來源或 owner 使用 daemon 內部保留的 system 前綴 | 自動化使用 agent:<名>；人工操作使用 human:<名>，不可使用 system 或 system:* |
| `SSH_NOT_FOUND` | cli_local／posix、windows | 修正參數後 | PATH 中找不到 ssh 或 autossh | 安裝 OpenSSH 客戶端（ssh 或 autossh）並確認 PATH 後重試 |
| `STATE_CHANGED` | rpc／posix、windows | 視情況 | probe 期間 session 狀態被其他操作改變（進入 FLASHING 或 RELEASED） | 以 session get_state 確認當前狀態後再決定是否重試 |
| `TARGET_DECODER_FAILED` | rpc／posix、windows | 視情況 | chunk 的 sentinel 未見，目標端 decoder 失敗 | 重新傳輸；若持續失敗，檢查目標端 decoder |
| `TARGET_DECODER_MISSING` | rpc／posix、windows | 否 | 目標端沒有 base64 或 openssl decoder | 在目標端安裝 base64 或 openssl 後再重試 |
| `TARGET_ENCODER_FAILED` | rpc／posix、windows | 視情況 | 目標端 encoder 回報失敗（encoder failure sentinel 出現） | 檢查目標端 encoder 後重試 |
| `TARGET_ENCODER_MISSING` | rpc／posix、windows | 否 | 目標端沒有可用的 encoder | 在目標端安裝 encoder 後再重試 |
| `TEST_DEVICE_ALLOWLIST_REJECTED` | proc／posix、windows | 修正參數後 | 隔離測試實例的裝置 allowlist 判定不通過（非隔離實例設定了 allowlist）；stderr 印出 serialwrapd: TEST_DEVICE_ALLOWLIST_REJECTED 與原因，exit 2 | 移除 allowlist 設定，或改在三個隔離目錄均明確設定的實例中使用 |
| `TIMEOUT` | cli_client、cli_local／posix、windows | 視情況 | 連線、傳送或接收逾時，或 daemon 管理操作等待舊行程結束逾時；CLI phase 包含 restart_wait_old_exit、reconcile_wait_old_exit、service_stop_wait_stop、service_restart_wait_stop、autostart_lock、install_lock、update_confirm_released、update_start_and_verify、update_autostart_hold、update_revert、install_recover、supervision_set_safety_check；白名單唯讀方法可重試，其他方法不可直接重送 | 非白名單方法不得直接重送；先以 health.ping 與回應中的 daemon_busy 判斷 daemon 狀態 |
| `TRANSFER_ECHO_STALL` | rpc／posix、windows | 是 | echo-ACK 路徑 echo 停滯；換行未送出，命令未執行 | 命令未執行，可重新傳輸 |
| `TRANSFER_PROBE_FAILED` | rpc／posix、windows | 視情況 | 工具探測命令回報 shell 錯誤 | 確認目標端工具可用後重試 |
| `TRANSFER_TIMEOUT` | rpc／posix、windows | 視情況 | 檔案傳輸過程中 prompt 逾時 | 確認目標端狀態後重新傳輸 |
| `TUNNEL_CONFLICT` | cli_local／posix、windows | 修正參數後 | 指定的 port 已有身分不同的 tunnel | 關閉既有 tunnel（connect --close）或改用其他 port 後重試 |
| `TUNNEL_SPAWN_FAILED` | cli_local／posix、windows | 視情況 | ssh 行程在就緒前即結束 | 檢查 ssh 參數與遠端可達性後重試 |
| `TUNNEL_STATUS_ERROR` | cli_local／posix、windows | 視情況 | connect 與 benches 讀取 tunnel 狀態時，回應格式異常或缺少 tunnels 清單（若回應帶 code 則透傳該 code） | 檢查 remote 狀態與 ssh 控制通道後重試 |
| `TUNNEL_STILL_ACTIVE` | cli_local／posix、windows | 視情況 | connect --close 之後 tunnel 仍在運作 | 以 remote status 確認 tunnel 行程狀態後再重試 close |
| `UNKNOWN_BENCH_CODE` | cli_local／posix、windows | 修正參數後 | bench_registry 找不到指定的 bench code | 以 benches.yaml 內存在的 bench code 重試 |
| `UNKNOWN_EVENT_CMD` | cli_local／posix、windows | 修正參數後 | event 子命令未知 | 改用 event 支援的子命令重試 |
| `UNKNOWN_PROFILE` | rpc、cli_local／posix、windows | 修正參數後 | profile 名稱不存在 | 以 profile 目錄中存在的名稱重試 |
| `USB_RESET_BUSY` | cli_local／posix、windows | 否 | session 有命令、lease、human 使用或 tty 外部持有者；拒絕重置 | 等待命令、lease 與 human 使用結束；確認整個 USB 的影響後才由操作者明確 --force |
| `USB_RESET_FAILED` | cli_local／posix、windows | 否 | authorized 切換失敗；不宣稱重置成功 | 確認 USB 與權限；錯誤後可能需人工檢查 USB 及 session |
| `USB_RESET_NOT_RECOVERED` | cli_local／posix、windows | 否 | authorized 已切換，但 15 秒內未確認同 by-id 重新列舉或 TRANSPORT_STALL 未清除 | 檢查 sessions；明確回報 recovered=false，不視為恢復 |
| `USB_RESET_PERMISSION_DENIED` | cli_local／posix、windows | 否 | authorized 不可寫；未 release、未寫入、不提權 | 由操作者檢查 error 中的確切 sudo 命令；CLI 結束碼 1 |
| `USB_RESET_SHARED` | cli_local／posix、windows | 否 | 同一 USB 裝置有其他序列埠（含未綁定埠），未明確允許共同重置 | 檢查 affected_ports 後由操作者明確加 --force |
| `USB_RESET_UNAVAILABLE` | cli_local／posix、windows | 否 | Windows、非 USB、sysfs 無法讀取或拓樸改變，無法安全解析 USB 裝置 | 確認 Linux USB 裝置及 sysfs 可讀；不猜 busid |
| `WAL_MISSING` | rpc／posix、windows | 視情況 | WAL 曾寫入過（current_seq 大於 0）但目前的 WAL 檔不存在 | 執行 serialwrap doctor 檢查 WAL 目錄與狀態 |
<!-- END: generated-fact marker="error-codes" -->

### Session last_error

<!-- BEGIN: generated-fact marker="session-last-errors" -->
| last_error | 終態 | 自動重探 | 意義 | Agent 處置 |
|---|---|---|---|---|
| `ATTACH_FAILED:*` | 非終態 | 僅 DETACHED 自動重探 | Python 0.4.x 基線中，attach 過程的例外會使 session 回到 DETACHED，實際值為 ATTACH_FAILED:<例外類別名>。Rust 0.5.1 僅在裝置仍於清單、狀態為 DETACHED 且值精確等於 ATTACH_FAILED:FileNotFoundError 時自動重試；其他 ATTACH_FAILED 變體不因本項取得重試資格 | Rust 0.5.1 對仍在清單且 last_error 精確為 ATTACH_FAILED:FileNotFoundError 的 DETACHED session，沿既有 reprobe 預算最多自動重試 10 次；耗盡後或其他錯誤時，以 session attach 或 session recover 人工介入。Python 0.4.x 不具此自動重試 |
| `BCM_PROMPT_TIMEOUT` | 非終態 | ATTACHED／DETACHED 自動重探 | platform 為 bcm 時等待 BCM CLI 提示（>）逾時 | 檢查 profile 的 prompt_regex 與 timeout_s（bcm 建議 15 秒以上）後以 session attach 重試；裝置未回應時先排除線材與 USB 問題 |
| `BOOTLOADER_STUCK` | 非終態 | 不自動重探 | 板子停在 bootloader。Python 0.4.x：ATTACHED 狀態下自動重探命中 U-Boot 或 bootloader 提示且重探已耗盡；session 停在 ATTACHED，不再自動重探。Rust 0.5.3 起（BC-37）：目前視窗最後一個非空行符合 profile 的 bootloader_prompts（未設定時用 UBOOT_FALLBACK_PROMPTS）即為 bootloader 尾行，首次 attach、session recover、自動重探、READY 再確認與 reboot 恢復的登入流程不採用此時的 prompt 命中，立即收斂為 ATTACHED 並設此值、不再自動重探；動態偵測看到 bootloader 尾行時不選 template，fallback 的 passthrough session 也設此值。U7 改版起，設此值時同時鎖定本連線：鎖定期間 daemon 不主動送出任何位元組（不自動重探、不送空 Enter、不做 READY 再確認），此值維持不變，直到出現已離開 bootloader 的正面證據（kernel 開機訊息、login 或 boot_done 尾行、含 名稱@名稱 的 prompt）或手動確認到 READY | 以 session self-test 取得 classification BOOTLOADER 與 recommended_action recover_interactive，依其指示以 interactive-open --allow-attached 脫困後，再以 session attach 重新進入流程；Rust 0.5.3 起鎖定期間 daemon 不自動送出任何字元，之後出現 kernel 開機訊息、login 或 boot_done 提示、或含 名稱@名稱 的 shell prompt 時才改回 PROMPT_UNAVAILABLE 並自動重新確認；板子開到只有 # 之類、沒有 名稱@名稱 的 prompt 時維持此值，需自行執行 session recover 確認 |
| `BRIDGE_DOWN:*` | 非終態 | 不自動重探 | UART 讀取或 select 失敗，bridge 已斷，session 轉為 DETACHED；實際值為 BRIDGE_DOWN:<reason> | 以 session list 確認裝置在線後執行 session attach 或 session recover；裝置不在線時先排除線材或 USB 問題 |
| `CLEARED` | 非終態 | 不自動重探 | operator 執行 session clear 後，session 解除綁定並以此值記錄 | 裝置在線時會立即清除；否則以 session attach 或 device attach 重新附掛後再操作 |
| `CONSOLE_UNLOCK_BOOTLOADER` | 終態 | 不自動重探 | console_unlock 步驟遇到 CFE 或 bootloader 提示，不送 secret 並停止後續 TX；空行 probe 之前判定者為零 TX，之後判定者該處之前已送出一次空行 probe | 以 interactive-open --allow-attached 手動進入 bootloader 處理，完成後以 session attach 重試 |
| `CONSOLE_UNLOCK_IDLE_TIMEOUT` | 終態 | 不自動重探 | console_unlock 等待 RX 閒置逾時（console 持續有輸出，未能靜默）；從未送出 secret。空行 probe 之前判定者為零 TX，之後判定者該處之前已送出一次空行 probe（已有 TX，仍未送 secret） | 等待 console 靜默後以 session attach 重試；若 console 持續輸出，先排查 RX 洪水（RX_FLOOD） |
| `CONSOLE_UNLOCK_PROMPT_TIMEOUT` | 非終態 | ATTACHED／DETACHED 自動重探 | 送出 console_unlock secret 後等不到 prompt（逾時） | 此值具自動重探資格；若持續出現，以 session self-test 排查 console 狀態 |
| `CREDENTIALS_UNRESOLVED` | 終態 | 不自動重探 | profile 宣告的登入／解鎖帳密來源（user_env、pass_env、env_file 或 console_unlock_env）解析為空（env_file 缺失、不可讀或缺 key）；Python 0.4.x 維持原終態。Rust console_unlock profile 僅在缺 secret 且沒有目前合格 shell prompt 證據時維持此終態，仍零 TX | 不要反覆 recover 或 attach。補齊宣告的帳密來源後再手動 session attach/recover；Rust console_unlock 缺 secret 時，若 human 已解鎖且 prompt 可見，可手動 attach/recover 讓 daemon 驗證 READY；若 prompt 尚未出現，先由 human console 送 Enter，再手動 attach/recover。沒有 prompt 時不會自動送空行或重探；WARNING 與 WAL 警告不含帳密值 |
| `DEVICE_NOT_FOUND` | 非終態 | 不自動重探 | bind 或 attach 時 device_by_id 不在目前裝置清單中 | 以 device list 確認裝置已接上，接上後以 session attach 重試 |
| `DEVICE_REBOUND_REQUIRED` | 非終態 | 不自動重探 | 同一 device_by_id 的裝置 real_path 改變（rebound），session 轉為 DETACHED | 確認新裝置節點正確後以 session attach 重新附掛；若 session 未自動恢復，手動 attach |
| `DEVICE_REMOVED` | 非終態 | 不自動重探 | 裝置自 /dev 消失，session 轉為 DETACHED | 確認裝置重新接上後會自動附掛；若未自動恢復，以 session attach 重試 |
| `DEVICE_REMOVED_DURING_ATTACH` | 非終態 | 不自動重探 | attach 收尾時發現裝置已移除（passthrough 不做 probe，收尾才檢查裝置是否仍在） | 等裝置重新出現後以 session attach 重試 |
| `LOGIN_PROMPT_TIMEOUT` | 非終態 | ATTACHED／DETACHED 自動重探 | 等待 login 提示逾時（未見 login 提示） | 此值具自動重探資格；逾期未恢復時檢查 profile 的 login_regex 與 timeout_s，並以 console attach 觀察開機輸出 |
| `LOGIN_REQUIRED` | 終態 | 不自動重探 | rx tail 命中 login 或 password 提示，但目前流程不自動登入（#174 分流），需要人類 console 介入 | 以 console attach 進入人類 console 完成登入，或補齊 profile 的登入設定後以 session attach 重試 |
| `LOGIN_USER_REQUIRED` | 終態 | 不自動重探 | login 提示出現，但未設定帳號（pass_env 有值以進入登入流程） | 在 profile 設定 user_env 或補齊帳號環境變數後，以 session attach 重試 |
| `PASS_ENV_MISSING` | 終態 | 不自動重探 | login 提示需要密碼，但 pass_env 指向的環境變數為空 | 補齊 profile 的 pass_env 對應環境變數（或 env_file 內的 key）後，以 session attach 重試 |
| `PASS_ENV_REQUIRED` | 終態 | 不自動重探 | profile 設定了 user_env 但缺 pass_env，login 與 password 提示皆出現 | 在 profile 補上 pass_env 設定後，以 session attach 重試 |
| `POST_LOGIN_CMD_TIMEOUT` | 非終態 | ATTACHED／DETACHED 自動重探 | 登入成功後執行 post_login_cmd 逾時 | 會自動重探，最多 10 次；仍失敗再檢查 profile 的 post_login_cmd 與 timeout_s（bcm 切換 shell 的情境建議加大），並以 session attach 重試 |
| `PROMPT_TIMEOUT` | 非終態 | ATTACHED／DETACHED 自動重探 | Rust 0.5.1：命令逾時未達完成條件，設定的 timeout_recovery_keys 未恢復 prompt、清單為空，或 boot quiet 期間略過救援鍵時，session 轉為 ATTACHED；passthrough 仍維持 READY | 依 profile 的 timeout_recovery_keys 檢查救援鍵設定；逾期未恢復時以 session recover 或 console attach 檢查 target 狀態 |
| `PROMPT_UNAVAILABLE` | 非終態 | 僅 ATTACHED 自動重探 | attach 後 prompt 不可用（開機窗或 probe 未見 prompt） | attach 撞上 DUT 開機窗時屬暫態，daemon 會等 RX 閒置後自動重探（Rust 0.5.2 起，BC-33：log 不停時，滿 max(30 秒, timeout_s) 就不等閒置重探，同一段連續失敗最多 3 次）；逾期未恢復時以 console attach 觀察；Rust 0.5.1 若真正 probe 失敗且自 attach 起零 RX、raw RX 計數前後皆為零，last_error_detail 會提供分收發方向提示；Python 0.4.x 維持 null |
| `PRPL_PROMPT_TIMEOUT` | 非終態 | ATTACHED／DETACHED 自動重探 | platform 為 prpl（其餘未指定者一律歸此）時等待 prompt 逾時 | 此值具自動重探資格；逾期未恢復時檢查 profile 的 prompt_regex 與 timeout_s，並以 session attach 重試 |
| `READY_NONCE_TIMEOUT` | 非終態 | 僅 ATTACHED 自動重探 | READY 確認 nonce 逾時（ready_probe 的回聲未出現） | 停在 ATTACHED 時會自動重探，最多 10 次；仍失敗再檢查 profile 的 ready_probe 設定與 target 是否可執行命令，並以 session attach 重試 |
| `READY_PROMPT_TIMEOUT` | 非終態 | ATTACHED／DETACHED 自動重探 | ready_probe 之後等不到 prompt，或預設 ready_probe 只有回顯、沒有執行輸出（逾時） | 此值具自動重探資格；逾期未恢復時檢查 profile 的 ready_probe 與 prompt_regex（主控台沒有 echo 命令時要自訂 ready_probe），並以 session attach 重試 |
| `REBOOTING` | 終態 | 不自動重探 | human 來源的 reboot 命令已送出，session 停留於 ATTACHED，等待 target 重新開機 | 等待開機完成後以 session self-test 確認狀態；需要立即操作時以 console attach 觀察開機輸出 |
| `REBOUND` | 非終態 | 不自動重探 | session.bind 將 session 改綁到不同 device_by_id，session 轉為 DETACHED | 裝置在線時會立即清除；否則以 session attach 重新附掛 |
| `RECOVERY_ERROR` | 終態 | 不自動重探 | reboot 恢復迴圈中 ensure_ready 拋出例外；worker 不結束，記錄此值並續迴圈 | 等待恢復逾時收尾後，以 session self-test 取得分類；若仍異常，以 console attach 觀察並以 session recover 重試 |
| `RECOVERY_TIMEOUT` | 終態 | 不自動重探 | reboot 恢復逾時收尾；bridge 不存在時轉為 DETACHED，bridge 存在時保留既有的 last_error，無既有值則以此值收尾 | 以 session self-test 確認分類後，以 session recover 手動重試；bridge 不存在時以 session attach 重新附掛 |
| `RELEASED` | 終態 | 不自動重探 | session 經 device release 讓出 UART（燒錄或裝置交接），僅操作者可重新附掛；daemon 重啟後由 state.json 還原為 RELEASED，但 last_error 不寫入 state.json，重啟後為 null | 燒錄或交接完成後，以 device attach 重新附掛（session attach／recover 對 RELEASED 只回 released:true＋recommended_action=device_attach，不會附掛）；在此之前不要嘗試 probe |
| `REPROBE_FAILED:*` | 終態 | 不自動重探 | 自動重探的 probe 拋出例外；session 保持 ATTACHED，且此類錯誤不具自動重探資格。實際值為 REPROBE_FAILED:<例外類別名> | 以 session self-test 排查 bridge 狀態；仍異常時以 session recover 手動重試 |
| `RX_FLOOD` | 非終態 | ATTACHED／DETACHED 自動重探 | console 輸出洪水淹沒 probe（rx_bytes_last_10s 超過閾值）；不是 console 死亡 | 等待 RX 排空，daemon 會於閒置後自動重探並升為 READY；不要反覆 recover 或 attach，以 session list 的 rx_bytes_last_10s 觀察排空進度 |
| `SHELL_PROMPT_TIMEOUT` | 非終態 | ATTACHED／DETACHED 自動重探 | platform 為 shell 時等待 shell 提示（#）逾時 | 此值具自動重探資格；逾期未恢復時檢查 profile 的 prompt_regex 與 timeout_s，並以 session attach 重試 |
| `TRANSPORT_STALL` | 非終態 | ATTACHED／DETACHED 自動重探 | probe 全程零 RX 且 RX 凍結 30 秒以上，疑似 USB 或 usbip read-endpoint stall；serialwrap 的 recover 與 release+attach 無法自復 | 勿先 power-cycle DUT；以 dmesg 佐證後，依 last_error_detail 的 host 層指令做 USB re-enumeration（authorized 0 然後 1 或 usbipd detach 與 attach） |
| `USER_ENV_MISSING` | 終態 | 不自動重探 | user_env 指定的帳號環境變數缺漏（目前不可達） | 目前不會由程式回出；若日後遇到，依 user_env 的設定補齊環境變數後以 session attach 重試 |
<!-- END: generated-fact marker="session-last-errors" -->

Python 0.4.x 的 `PROMPT_TIMEOUT`：命令送出後等不到 prompt，且 CTRL_C／CTRL_D 皆未恢復（或 boot quiet 期間跳過強制按鍵）時，`_transition_to_attached` 會將 session 轉為 ATTACHED。
