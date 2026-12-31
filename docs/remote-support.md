# 遠端操作

讓另一台機器上的 agent 操作這台的 UART。三種做法：

| 情境 | 用什麼 |
|---|---|
| 臨時把 Windows 上的一條 UART 分給一個人 | [`serialwrap share`](share.md) |
| 兩台機器已經能用 SSH 連線 | `serialwrap remote` |
| 固定連同一台 bench | `serialwrap connect <代號>` |

## 安全須知

- **通過 SSH 驗證的人就能完全控制板子**，包含下命令、傳檔與停止 daemon；daemon 本身沒有另一層登入。只用在單人工作站與可信的中繼主機。
- 不要把 daemon 的 TCP 埠直接開放到網路。
- 中繼主機有其他使用者時，務必用 `--remote-socket`，改以檔案權限控管，不開 TCP 埠。
- `-R` 會檢查對端是否只綁 loopback；無法確認就回 `REMOTE_BIND_UNVERIFIED` 並拆除隧道。

## 用 `serialwrap remote` 開隧道

它在背景執行系統的 `ssh`。能不能連到對方由你的網路決定（LAN、VPN、jump host、Cloudflare、Tailscale），serialwrap 不做 NAT 穿透。

**agent 那台連得到**：在 UART 主機推出去。

```bash
serialwrap remote user@agent-host:7777                               # UART 主機
serialwrap --endpoint tcp://127.0.0.1:7777 session list              # agent 主機
```

**UART 主機連得到**：在 agent 主機拉回來，UART 主機什麼都不用跑。

```bash
serialwrap remote -L --remote-socket /run/serialwrap/serialwrapd.sock user@bench:7777
serialwrap --endpoint tcp://127.0.0.1:7777 session list
```

`--remote-socket` 填 UART 主機上 `serialwrap daemon status` 顯示的 socket 路徑，登入帳號要在該 socket 的群組內，否則狀態會停在 `starting`。

**兩邊都連不到對方**：找一台雙方都連得到的中繼主機，兩端指定同一個 socket。

```bash
serialwrap remote --remote-socket /tmp/sw-relay.sock user@relay:7777     # UART 主機
serialwrap remote -L --remote-socket /tmp/sw-relay.sock user@relay:7777  # agent 主機
```

管理隧道：

```bash
serialwrap remote              # 列出隧道
serialwrap remote stop 7777    # 停一條
serialwrap remote stop         # 全部停止
```

注意事項：

- `status: active` 才是可用；`starting` 表示還沒確認，稍後再查。同一個埠已有不同設定的隧道時回 `TUNNEL_CONFLICT`。
- 加 `--autossh` 斷線自動重連。
- SSH 必須能免互動登入（強制 `BatchMode=yes`）。會過期的登入憑證到期時會直接失敗，沒有明顯訊息。
- `file push`／`file pull` 的本機路徑是 daemon 那台的路徑，不是 agent 這台的。
- `daemon start` 只能在本機執行。

不用 serialwrap 也可以自己下 `ssh -N -R 127.0.0.1:7777:<socket 路徑> user@host`；Windows daemon 則是 `ssh -N -R 7777:127.0.0.1:48700 user@host`。

## 用代號連固定的 bench

把連線資料寫進 `~/.config/serialwrap/benches.yaml`，平常只要記代號：

```bash
serialwrap connect lab1                       # 開隧道
serialwrap --bench lab1 session list          # 用代號操作
serialwrap benches                            # 有哪些代號、通不通
serialwrap connect lab1 --close               # 拆除
```

```yaml
benches:
  lab1:
    target: user@bench.example.com
    remote_socket: /run/serialwrap/serialwrapd.sock
    local_port: 7777
    ssh_opts: ["-i", "~/.ssh/id_ed25519_bench"]
    autossh: true
```

五個欄位都必填，多寫其他欄位會載入失敗。還沒 `connect` 的代號會回錯誤，不會改連本機 daemon。指定優先序是 `--endpoint`、`--socket`、`--bench`、`config.yaml`。檔案位置可用 `SERIALWRAP_BENCHES_FILE` 覆寫。

## 實例：用 Cloudflare Tunnel 連雙 NAT 後的 bench

bench 只跑 `cloudflared`，agent 主機用它當 ssh 的 ProxyCommand，兩邊都只有對外連線。bench 要先具備：

- `sshd` 執行中、只允許金鑰登入（`PasswordAuthentication no`），因為 hostname 是公開的。
- agent 主機的公鑰已加入 `authorized_keys`，帳號在 daemon socket 的群組內（通常是 `dialout`）。

**A. 臨時（不需帳號與網域，每次重啟換 hostname）**，在 bench 執行：

```bash
: > /tmp/qt-empty.yml
cloudflared --config /tmp/qt-empty.yml tunnel --url ssh://localhost:22
```

一定要指向空的設定檔。這台若已有固定 tunnel，省略 `--config` 會沿用它的設定，變成那條 tunnel 的第二個連線並分走流量。

**B. 固定 hostname（需要掛在 Cloudflare 帳號下的網域）**，在 bench 執行一次：

```bash
cloudflared tunnel login        # 瀏覽器要選 zone 並按 Authorize
cloudflared tunnel create lab1
cloudflared tunnel route dns lab1 bench.example.com
```

再於 `config.yml` 填 `tunnel`、`credentials-file` 與指向 `ssh://localhost:22` 的 `ingress`。要開機自動啟動，把設定檔與憑證放進 `/etc/cloudflared/`（憑證權限 600），用 `sudo cloudflared --config /etc/cloudflared/config.yml service install` 安裝。

**agent 主機**兩種都一樣，先確認純 ssh 會通，再開隧道：

```bash
ssh -o 'ProxyCommand=cloudflared access ssh --hostname %h' user@bench.example.com hostname
serialwrap remote -L --autossh --remote-socket /run/serialwrap/serialwrapd.sock \
  --ssh-opt=-o --ssh-opt='ProxyCommand=cloudflared access ssh --hostname %h' \
  user@bench.example.com:7777
```

第一行不通時，問題在 cloudflared 或 sshd。不建議再加 Cloudflare Access：瀏覽器登入會過期，而隧道不能互動登入；真的要用請改 service token。

### 用腳本發代號與入列

`tools/` 的兩支腳本把上面 B 的步驟自動化，都支援 `--dry-run` 與 `--help`：

```bash
tools/bench-issue.sh --domain example.com lab1                # 管理端
sudo tools/bench-enroll.sh --bundle /path/to/handoff/lab1     # bench 端
```

第一支建立 tunnel 與 DNS、寫入 `benches.yaml`，並產生 `handoff/<代號>/`。這個目錄含 tunnel 憑證，只用可信的管道交給 bench。第二支安裝 cloudflared、把 sshd 改為只允許金鑰，並驗證 tunnel 已註冊且能經它登入；失敗會以非零結束。

執行前先確認：

- bench 本機的 `serialwrap session list` 看得到 `READY`。
- `--remote-socket` 要填 bench 實際的 `socket_path`；腳本預設是 `/run/serialwrap/serialwrapd.sock`，on-demand 的 bench 不在那裡。
- 要在重開機後自動恢復，bench 必須用 systemd 監管；on-demand 不會自動啟動 daemon。

## 測試

`./tools/docker/remote_smoke.sh` 以兩個容器驗證整條路徑，說明見 [func-test](../func-test/README.md)。
