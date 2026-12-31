# 分享一條 UART

把接在 Windows 上的一個 COM 暫時分享給一個人，對方在 WSL／Linux 下命令，你在本機終端同步看到畫面。一次只分享一個埠給一條連線，最長八小時，結束就撤銷。

> 需要 0.5.3 以上。真公網、實體板與乾淨 Windows 11 的完整驗收尚未完成，逐項狀態見[驗收對照](share-uart.md#w7-驗收對照a1a9)。

## 分享（Windows）

**沒有安裝 serialwrap**：到 [Release 頁面](https://github.com/hamanpaul/serialwrap/releases)複製「Windows 免安裝分享一條 UART」那一行，貼進 PowerShell，把最後的 `COM5` 換成你的埠。後面可以接下表的選項，例如 `COM5 --profile prpl-template`。不需要管理員權限，不安裝、不建服務、不改系統設定。

那一行釘住腳本的 SHA-256，腳本再釘住安裝包、執行檔與 cloudflared 的 SHA-256。任何一個不符或下載中斷，就不會執行，也不會開啟任何 COM。沒有網路時，把安裝包 zip 與 `cloudflared-windows-amd64.exe` 放在目前目錄，摘要相符就直接使用；那一行本身仍要能下載腳本。

**已安裝 serialwrap**：執行 `serialwrap share COM5 --profile prpl-template`。安裝包不含隧道程式，第一次使用前先放好。請貼進一般的 PowerShell，不要用系統管理員視窗：那裡建立的目錄屬於 Administrators，分享會因為它不是你專屬的目錄而拒絕執行。

```powershell
$dir = "$([Environment]::GetFolderPath('UserProfile'))\AppData\Local\serialwrap-share-$([Security.Principal.WindowsIdentity]::GetCurrent().User.Value)"
New-Item -ItemType Directory -Force $dir | Out-Null
Invoke-WebRequest https://github.com/cloudflare/cloudflared/releases/download/2026.12.2/cloudflared-windows-amd64.exe -OutFile "$dir\cloudflared.exe"
```

執行前會核對它的 SHA-256，不符就不執行。

| 選項 | 作用 |
|---|---|
| 不給 COM | 列出可分享的埠供選擇 |
| `--profile 名稱` | 允許對方下命令，板子狀態為 `READY` 後生效；可用 `prpl-template`、`op3-template`、`brcm-template`、`uboot-template`。不給時對方只看得到連線狀態 |
| `--baud 數值` | 鮑率，優先於 profile |
| `--keep-log 檔案`／`--discard-log` | 結束時保留或丟棄這個 COM 的 RX 文字紀錄；都不給就在結束時詢問 |

分享不會讀取 profile 的帳密檔。板子需要登入時，先在自己的終端登入到 shell、中斷連線，再開始分享。

畫面出現兩個入口：`telnet://127.0.0.1:<port>` 給你自己的 Tera Term，`serialwrap connect 'sw1:…'` 給受邀者。連線碼五分鐘內有效、只能領取一次，請用可信的私訊傳送。對方的主機有其他使用者時，請對方改用 `serialwrap connect --code-stdin`，你只傳單引號內的連線碼。

**COM 正被別的程式使用時**，畫面會指出占用的程式與 pid，例如「持有者是 ttermpro.exe（pid 4242）」。在那個程式中斷連線後，分享會自動接手，不必重新執行。只有 Windows 能證明是它開著這個 COM 時才會指名；屬於別的使用者或系統服務、權限不足或查不出來時顯示「持有者未知」，一樣會等候。沒有可辨識身分的埠（例如 com0com 虛擬埠）會說出占用者但不會自動接手，分享隨即結束，放開後請重新分享。這項功能在 Windows 11 以虛擬 COM 驗過；標準使用者權限與真的 Tera Term 占用還沒驗。

## 連線（WSL／Linux）

```bash
serialwrap connect 'sw1:…'               # 直接貼上收到的那一行
serialwrap connect --code-stdin          # 或執行後再貼上 sw1: 開頭的連線碼
serialwrap --bench share-<代號> session list
serialwrap --bench share-<代號> cmd submit --selector COM5 --source agent:diag --cmd 'uname -a'
serialwrap --bench share-<代號> cmd status --cmd-id <命令ID>
serialwrap connect share-<代號> --close  # 結束自己這一端
```

兩種連線方式擇一。直接貼上那一行時，連線碼會出現在行程參數與 shell history，同一台主機的其他使用者執行 `ps` 就看得到；**主機有其他使用者時，請用 `--code-stdin`**。

斷線會自動重連。回 `SHARE_OUTCOME_UNKNOWN` 表示命令可能已經執行，請先確認板子狀態再決定要不要重送。回 `SESSION_RECOVERING` 表示分享端暫時沒有回應，這個要求沒有送到板子，稍候再試即可。`--close` 回 `SHARE_CLEANUP_PENDING` 表示連線已中斷但沒有清完，照訊息排除原因後再執行一次同一個命令。

## 停止（Windows）

在分享的視窗按 Ctrl+C，或在另一個視窗執行 `serialwrap share stop`。要先確認狀態就執行 `serialwrap share status`。免安裝的人把原來那一行最後的 COM 與選項換成 `-Stop`。同一個 Windows 使用者的任何視窗都可以，包含以系統管理員身分執行的；分享還停在選擇 COM 的清單時也能停。

視窗被關掉、程式被強制結束或重開機之後，也是執行同一個停止命令。它會先撤銷授權並釋放 COM，再處置 RX 紀錄，然後清掉殘留：

- 只終止能以建立時間與程式路徑證明屬於這場分享的行程；證明不了就保留並說明。
- 還沒決定去留的 RX 紀錄不會被刪。用 `--keep-log 檔案` 保留，或用 `--discard-log` 丟棄。先前已保留過而且檔案還在時，不會再依新位置另存一份，會告訴你它在哪裡。
- 檔案被其他程式占用時先保留，占用解除後再執行一次即可。
- 只有確定沒有分享時才會說沒有。回 `SHARE_CLEANUP_PENDING` 表示還沒處理完，或查不出來；照訊息排除原因後再執行一次。
- 只處置命令開始時的那一場。執行途中若已換成下一場分享，會保留它並告訴你，不會動到它的紀錄。
- 另一個視窗的停止命令正在問紀錄去留時，請回到那個視窗回答；其他命令要等它結束。
- 分享剛啟動的一兩秒內可能還認不出是哪一場；這時不會停止任何分享，再執行一次即可。

## 受邀者能做什麼

| 能 | 不能 |
|---|---|
| 查看這個 COM 的連線狀態 | 看到或使用其他 COM |
| 有 `--profile` 時，以**板上目前登入的身分**執行命令並取得輸出 | 讀寫你的 Windows 檔案、執行 Windows 程式 |
| 用自己的命令 ID 查結果 | 查別人的命令、操作本機 console、傳檔、燒錄 |

板上登入身分做得到的事，受邀者都做得到，包含刪檔、重開機、連到板子接得到的網路。這裡沒有唯讀沙箱；不放心就不要給 `--profile`。

## 安全須知

- **連線碼就是鑰匙。** 先領取的人就能使用。懷疑外洩或對方說領取失敗時，立刻停止並重新分享。停止後舊碼一律無效，但已經送到板子的命令無法收回。
- **內容經過 Cloudflare Quick Tunnel，但另有一層端對端加密。** 業者看得到網址、IP、時間與流量大小，看不到命令、輸出與連線碼。
- **本機的 telnet 入口沒有密碼。** 只綁 `127.0.0.1`，但同一台 Windows 上的其他程式都連得到；不要在有不信任使用者的共用主機上分享。
- **RX 紀錄可能含密碼與板端資料。** 分享期間暫存在只限你存取的目錄，選擇保留時才會匯出，轉寄前請先檢查。
- **換了裝置就不沿用授權。** 分享用的 daemon 中途結束時，只有能以 USB 序號確認是同一個裝置才會接回，多通道轉接器（例如 FT2232、FT4232）還要是同一個通道；沒有可辨識序號的埠（例如 com0com 虛擬埠與部分 CH340）會停止分享，請重新分享一次。
- **無法證明是同一塊板就停止。** 開始分享前先插好板子，分享期間不要拔插。Windows 剛看到這個 COM 時若還讀不出 USB 身分，之後才讀到的身分一律不採信，分享會停止；重新執行一次即可。同一個 USB 孔換上同型號、沒有序號的板子，Windows 給的身分完全相同；讀不出 USB 身分的埠（例如 com0com 虛擬埠）也一樣。這兩種程式都分不出來，換板前請先停止分享。
