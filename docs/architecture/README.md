# serialwrap 架構文件（總覽＋功能頁）

驗收入口：[原生互動式架構總覽](architecture.html)。主畫布是 SVG 元件、具名方向箭頭與四個行程／函式庫／外部邊界；從總覽上方的功能導覽列可以切到 13 個功能頁（[`features/`](features/README.md)），尚未整合的頁面在導覽列上是灰色、不可點。本檔只補充來源、讀圖與重建方式，不代替架構圖。

## 範圍

所有頁面描述原始碼 revision `daa5f9cce01b3c30dd12e8e5d280d3ee07707635`（1.0.0 的程式碼）。每個元件、邊界與關係都釘在該 revision 的原始碼行：CLI（`crates/sw-cli`）、daemon（`crates/sw-daemon`、`crates/sw-core`）、平台抽象層（`crates/sw-pal`）、協定與設定型別（`crates/sw-proto`）。

不畫成執行期元件的東西：

- `sw_core/` 的 Python 版是凍結的行為基線，不隨 1.0.0 安裝包發布。`facts.json` 的 `conflicts` 記錄舊 bundle manifest 的 Python 欄位為什麼不影響執行期。
- 選配的獨立程式：遠端分享閘道（`crates/sw-share`）與 com0com 安裝輔助程式（`crates/sw-com0com-helper`）。
- 安裝與監管、遠端通道（見第 10、11 頁）、測試工具、未合併的變更。

## 讀圖

中央 1–6 是一次 `line` 命令的呼叫鏈：CLI／Agent → RPC／Service → 命令排程 → 命令執行 → UART bridge → UART／DUT。四個邊界都是真實的行程／函式庫／外部邊界：

| 邊界 | 內容 |
|---|---|
| 使用者端 | `serialwrap` CLI 行程、人工終端程式 |
| serialwrapd（daemon 行程） | 所有 daemon 內的元件，包括只由 daemon 寫入的 state.json 與 WAL、daemon 載入的 profile、DeviceWatcher 執行緒 |
| 平台層 sw-pal | CLI 與 daemon 共用的函式庫；平台相依的程式只放在這裡 |
| 外部 | UART／DUT、外部 flasher、外部 handler |

容易看錯的地方：

- 每個 session 一條 actor 執行緒，擁有 Session 狀態；READY／quiet 等判定在這裡，不在 Service。
- 命令排程在 actor 執行緒上進行，沒有自己的 worker；OpRunner 只做 I/O，不是獨立服務。
- 每筆 TX 送出前都由 TX Fence 判定，拒絕就是零 TX。
- file.push／pull 佔用前景槽，不進命令佇列。
- 命令紀錄 `done` 不代表 background 工作完成，也沒有目標命令的 exit code。
- 命令逾時依 profile 的 `timeout_recovery_keys` 送救援鍵，預設只送 Ctrl-C；恢復就清掉佇列，否則降階，不重送命令。
- `FLASHING` 結束後恢復原 Session；`RELEASED` 要等顯式 attach。

停機順序見第 9 頁。

## 平台差異

圖上「A｜B」一律表示 Linux｜Windows，**只寫在平台層六個節點的 sublabel**。

| 平台層節點 | Linux | Windows |
|---|---|---|
| 序列埠 | termios（開埠前掃 /proc 查持有者） | overlapped COM（查不到持有者） |
| RPC transport | AF_UNIX（預設）／TCP loopback | TCP loopback |
| console 端點 | PTY | 127.0.0.1 TCP＋Telnet（可指定固定埠，另可選 com0com） |
| 實例鎖 | flock | LockFileEx |
| 裝置來源 | `/dev/serial/by-id`、by-path | SERIALCOMM registry（排除藍牙、指定的 COM 或 USB 裝置） |
| 檔案層／行程掃描 | rename＋目錄 fsync；/proc | 取代並重試；Toolhelp32 |

flash 的 `/dev/ttyMCU` 端點只在 Linux；Windows 由外部工具走 device release／attach。Windows 一側只依原始碼判讀，沒有在 Windows 執行；其他未驗證項見 `facts.json` 的 `unknowns`。

## 語言

架構標籤是繁體中文，技術名詞與識別字保留原文。Archify 3.2.0 內建 `zh-TW` 目錄，`meta.locale` 設為 `zh-TW`，Viewer 的固定介面也是繁體中文（上游註明該目錄由簡體轉換後人工校對，未經母語者獨立審閱）。頁面沒有網路 runtime 相依；GitHub blob 頁只顯示來源，互動驗收要以瀏覽器開啟下載的 HTML。不部署 github.io。

## HTML 加工

每一頁的 HTML 都是「原版 Archify 交付＋`tools/architecture_overlay.py` 加工」。加工只有兩種，規則見 [`features/README.md`](features/README.md)「HTML 加工規則」與 architecture-fact-layer skill 的「Viewer overlay」：

- **滾輪縮放**：主 SVG 沒有超過視窗高度時（總覽），指標在圖上滾輪縮放，以游標為中心（`Archify.view.centerAt`）；超過時（功能頁的直向長頁，或總覽在窄螢幕變高）滾輪照常捲動、`Alt`＋滾輪縮放。指標不在圖上照常捲動頁面，`Ctrl`＋滾輪留給瀏覽器。
- **功能導覽列**：列「架構總覽」與 13 個功能頁（續頁是主頁後面的子項目），標出目前頁；尚未整合的頁面是不可點的灰色項目。頁面清單的單一來源是 [`pages.json`](pages.json)，可點的頁面就是 `toolchain.json` 記錄的頁面。

`tools/architecture_overlay.py` 與 custom-skills `architecture-fact-layer/scripts/viewer_overlay.py` 逐位元組相同，`toolchain.json` 的 `overlay` 記錄其 sha256 與 skill commit。

## 整合功能頁

功能頁作者交付 facts、IR 與**原版** Archify HTML 三個檔。收到後：

1. **合入三個檔**：把該頁的 `docs/architecture/features/<NN>-<slug>.*` 合入整合分支。續頁要先列進 `pages.json` 該功能的 `continuations`。
2. **整合該頁**：`python3 tools/architecture_integrate.py <NN>-<slug> --archify-root <archify>/archify`。它依序：以 `tools/architecture_feature_check.py` 驗事實與投影（0 錯誤才繼續）；以釘選的 Archify 重新交付 IR，確認提交的 HTML 是原版輸出（逐位元組相同，沒有被手改）；套用加工；在 `toolchain.json` 記下該頁的 facts／IR／原版交付／最終 HTML sha256 與加工版本。這一步只寫該頁的 HTML 與 `toolchain.json` 的該頁項目，不碰別頁。此時可以用 `python3 tools/architecture_review.py --page <NN>-<slug> --archify-root <archify>/archify` 與 `python3 tools/architecture_browser.py --html docs/architecture/features/<NN>-<slug>.html --output <dir>` 單獨驗這一頁（別頁導覽列尚未更新，完整核對要等第 3 步）。
3. **更新導覽列**：所有要整合的頁都做完第 2 步後，執行 `python3 tools/architecture_integrate.py --refresh-nav`，依目前已整合的頁面重新產生每一頁（含總覽）的加工區塊，讓導覽列上新整合的頁面變成可點的連結。只替換加工區塊，原版交付不變（工具會先核對移除加工後的雜湊）。
4. **驗證**：跑下一節的 review、browser、visual-check 與 pytest。

## 來源及重建

`toolchain.json`（schema 2）固定 architecture-fact-layer skill 的 revision、原生 Archify 的版本與 commit（v3.2.0）、加工工具的 sha256 與版本，並為每一頁（`overview` 與已整合的功能頁）記錄來源 revision、圖型、facts／IR／原版交付／最終 HTML 的 SHA-256。`facts.json` 是來源證據與語意權威；`architecture.json` 是它的投影加上幾何；HTML 是原版 Archify 的輸出加上加工，不手改。

Archify 3.x 的 `deliver`／`finalize` 會向上游查更新。重建與 CI 一律設 `ARCHIFY_UPDATE_CHECK_DISABLED=1` 關閉；`tools/architecture_review.py` 自己會帶這個環境變數，並檢查回條確實是關閉狀態。

在有該 revision 的完整 serialwrap checkout，以及 checkout 到釘選 commit 的 Archify 下：

```bash
export ARCHIFY_UPDATE_CHECK_DISABLED=1
python3 -m pytest -q tests/test_architecture_docs.py
python3 tools/architecture_review.py --archify-root /path/to/archify/archify
python3 tools/architecture_browser.py --all --output /tmp/serialwrap-architecture-review
node /path/to/archify/archify/bin/archify.mjs visual-check docs/architecture/architecture.html --json --out-dir /tmp/serialwrap-architecture-review/visual-check
```

`tools/architecture_review.py` 核對每一頁的雜湊、加工區塊與事實，並以同一份 IR 重新交付、套用加工後逐位元組比對。`tools/architecture_browser.py` 以 `file://` 開啟每一頁，核對節點與方向箭頭和 IR 一致；總覽在 1440×900、1600×1000、1920×1080、2048×1320 檢查沒有水平溢出、整張圖落在第一屏（Archify 3.x 的節點索引側欄不計入，與上游 `visual-check` 相同），功能頁檢查第一屏看得到標題、全部參與者表頭與第一個 phase；並驗導覽列依定位規則嵌入或退回一般區塊（見 [`features/README.md`](features/README.md)「HTML 加工規則」）且不蓋到標題、工具列與圖、滾輪縮放（或長頁的捲動與 `Alt`＋滾輪）、導覽列每個連結的目標檔存在、灰色項目不可點，最後實際點一次導覽列連結。

來源／投影 gate、原生 9/9 delivery、逐位元組重建、file 瀏覽器驗證、看過像素、使用者驗收、實際 DUT 端到端測試是不同的宣稱。此文件不操作實際 UART，不以文件測試宣稱實機流程成功。永久 CI 僅具 `contents: read`。
