# CLI help（命令說明）

各命令 `--help` 的原文。區塊由政策檢查 R-16 與 repo 內 `./serialwrap` 的實際輸出逐字比對，請勿手改；CLI 改動後重貼輸出即可。

`./serialwrap` 是相容基準的入口，安裝後的 CLI 另外多了下列命令與選項，請以 `serialwrap <群組> --help` 為準：

| 命令 | 用途 |
|---|---|
| `serialwrap daemon reload` | 不斷線重讀 profile |
| `serialwrap device usb-reset` | 明確重置 Linux USB 序列埠裝置 |
| `serialwrap event test` | 預覽 session 事件會符合哪些規則 |
| `serialwrap share` | 在 Windows 分享一條 UART |
| `serialwrap supervision-mode set <MODE>` | 切換監管模式 |
| `serialwrap setup` 的 `--rollback`、`--windows-task`、`--windows-service`、`--with-com0com`、`--remove-com0com` | 回滾與 Windows 安裝選項 |

怎麼用見[使用指南](usage.md)。

## `serialwrap --help`

<!-- BEGIN: cli-help marker="serialwrap-help" -->
usage: serialwrap [-h] [--version] [-v] [--socket SOCKET]
                  [--endpoint ENDPOINT] [--bench CODE] [--timeout TIMEOUT_S]
                  [--retries RETRIES]
                  <group> ...

serialwrap client（支援本機 Unix socket 與遠端 endpoint）

options:
  -h, --help           show this help message and exit
  --version            顯示版本與程式碼指紋後離開
  -v, --verbose        提高 CLI trace 詳細度（-v=INFO，-vv=DEBUG；優先於 SERIALWRAP_LOG_LEVEL）
  --socket SOCKET      本機 daemon 的 Unix socket 路徑（未指定時依 config.yaml 與 XDG 執行期目錄解析，可用 SERIALWRAP_RUN_DIR 覆寫）
  --endpoint ENDPOINT  遠端 daemon endpoint，例如 tcp://127.0.0.1:7777（優先於 --socket）
  --bench CODE         使用 connect 記住的 bench 代號解析 endpoint（優先序低於 --endpoint/--socket，高於 config fallback）
  --timeout TIMEOUT_S  RPC timeout 秒數（未指定：一般方法 5.0；長操作 session attach/recover/self-test/console-attach、device release/attach、session clear/bind 自動採固定 45.0 的 floor，#123）
  --retries RETRIES    TIMEOUT／連線失敗時的重試次數，僅作用於冪等唯讀方法白名單（指數退避 0.5s 起、單次上限 5s；預設: 0）

command groups:
  <group>
    daemon             管理 serialwrap daemon（啟動／停止／重啟／狀態）
    device             實體 UART 裝置列舉與 handoff（release／attach）
    session            session 生命週期、探測、recover、console 與 interactive 操作
    alias              session 別名與 by-id 綁定管理
    cmd                提交命令並讀取結果（line／background）
    stream             即時 tail 解析後的文字事件串流
    log                raw／text 日誌 tail（含 timestamp／seq／crc）
    file               透過 UART 推送／拉取檔案
    wal                write-ahead log 匯出／重設／seq 查詢
    mcu                MCU flash pattern 查詢與 flash 端點狀態
    remote             按需開關 ssh 反向隧道，讓遠端 agent 連本機 daemon（-R 預設 expose）
    connect            以 bench 代號建立或拆除 connect 隧道
    benches            列出 benches.yaml 代號與記住的 endpoint/tunnel 狀態
    event              event-trigger 規則註冊與 matcher 控制
    supervision-mode   顯示有效的監管模式（on-demand、systemd-user 或 systemd-system）
    service            透過 systemctl 管理 serialwrap systemd service（systemd 監管模式適用）
    setup              安裝資產並設定監管模式（systemd-user／systemd-system／on-demand）
    doctor             診斷安裝與執行環境（平台感知：Linux 檢 dialout／systemd／by-id 裝置／human console 就緒（serialwrap-minicom／jq／minicom），Windows 檢 pyserial／daemon endpoint／COM 列舉）
    profile            離線 profile regex 診斷（免連 daemon／免碰 UART）
    skill              輸出操作指南（skill）原文到 stdout（--platform windows 為 Windows 操作指南）

examples:
  serialwrap session list
  serialwrap --endpoint tcp://127.0.0.1:7777 session list
  serialwrap --endpoint tcp://127.0.0.1:7777 cmd submit --selector COM0 --cmd 'uname -a'
<!-- END: cli-help marker="serialwrap-help" -->

## `serialwrap daemon --help`

<!-- BEGIN: cli-help marker="serialwrap-daemon-help" -->
usage: serialwrap daemon [-h] <command> ...

管理 serialwrap daemon 行程：啟動、停止、重啟與查詢執行狀態。

positional arguments:
  <command>
    start     啟動 daemon（--foreground 可前景執行；systemd 模式重導 service start）
    stop      停止執行中的 daemon
    restart   重啟 daemon（systemd 模式重導 service restart）
    status    顯示 daemon 狀態（pid／sessions／devices／log 路徑／多開偵測 multi_open）

options:
  -h, --help  show this help message and exit
<!-- END: cli-help marker="serialwrap-daemon-help" -->

## `serialwrap session --help`

<!-- BEGIN: cli-help marker="serialwrap-session-help" -->
usage: serialwrap session [-h] <command> ...

管理 session：列舉與綁定、健康探測（self-test）、recover、console 與 interactive lease、capture
log。

positional arguments:
  <command>
    list              列出所有 session 及其狀態
    clear             清除 session（detach 後會自動 re-attach；交接外部請改用 device release）
    bind              把 session 綁定到指定裝置 by-id
    pin               把 device 釘到指定 profile（最高優先，繞過偵測）
    unpin             解除 device 的 profile pin（保留 sticky）
    attach            將 session attach 到裝置並建立 bridge
    self-test         探測 session 健康度，回報 classification 與 recommended_action
    activity          顯示 session 的 RX／TX／state 活動
    recover           重建 bridge 修復不健康的 session（TARGET_UNRESPONSIVE 時用這個，非
                      device attach）
    console-attach    附加一個 console reader 到 session
    console-detach    卸除指定的 console reader
    console-list      列出 session 上的 console readers
    interactive-open  開啟 interactive lease（給全螢幕互動程式用）
    interactive-send  送出按鍵／資料到 interactive lease
    interactive-status
                      讀取 interactive lease 目前畫面與狀態
    interactive-close
                      關閉 interactive lease
    log-start         開始該 session 的 capture log
    log-stop          停止該 session 的 capture log
    log-status        查詢該 session 的 capture log 狀態

options:
  -h, --help          show this help message and exit
<!-- END: cli-help marker="serialwrap-session-help" -->

## `serialwrap device --help`

<!-- BEGIN: cli-help marker="serialwrap-device-help" -->
usage: serialwrap device [-h] <command> ...

管理實體 UART 裝置：列舉裝置，以及把 raw device 暫時交給外部工具獨佔再收回。

positional arguments:
  <command>
    list      列出實體 UART 裝置（real_path 與 by-id）
    release   釋放 raw 裝置給外部工具獨佔（如 MCU 燒錄），進入 RELEASED 不自動搶回
    attach    收回先前 release 的裝置並重建 console（--force 只略過開檔前預檢，不會搶占已識別的外部持有者）

options:
  -h, --help  show this help message and exit
<!-- END: cli-help marker="serialwrap-device-help" -->

## `serialwrap remote --help`

<!-- BEGIN: cli-help marker="serialwrap-remote-help" -->
usage: serialwrap remote [-h] [-R] [-L] [--autossh] [--local LOCAL]
                         [--remote-socket REMOTE_SOCKET]
                         [--ready-timeout READY_TIMEOUT] [--ssh-opt SSH_OPT]
                         [words ...]

serialwrap remote：外包系統 ssh 建立 -R（expose，把本機 daemon 推到對端）／-L（connect，relay 情境把對端 port 拉回本機 loopback）隧道，background 常駐。
  serialwrap remote user@host:7777        # -R 預設：expose 本機 daemon
  serialwrap remote -L user@relay:7777    # connect（relay/雙 NAT）
  serialwrap remote                        # 列目前隧道（status）
  serialwrap remote close 7777|all         # 拆除
  serialwrap remote stop [port|all]        # close 的別名，省略時拆除全部
安全：只透過 ssh-tunnel、單租戶/可信 relay 或 --remote-socket；不可對網路直接開放。

positional arguments:
  words                 [user@]host:port ｜ status ｜ close/stop [port|all]

options:
  -h, --help            show this help message and exit
  -R                    reverse/expose（預設）
  -L                    forward/connect（relay）
  --autossh             以 autossh 斷線自動重連
  --local LOCAL         -L 本機 loopback port（預設=對端 port）
  --remote-socket REMOTE_SOCKET
                        硬化：-R 建遠端 unix socket／-L 連該 socket（共享 relay 建議）
  --ready-timeout READY_TIMEOUT
                        readiness 確認上限秒數（逾時回 starting）
  --ssh-opt SSH_OPT     透傳額外 ssh 參數（可重複），如 --ssh-opt=-p --ssh-opt=2222
<!-- END: cli-help marker="serialwrap-remote-help" -->
