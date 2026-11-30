---
type: feat
scope: stage3
---

新增 Stage 3 T4 A→B 資源釋放驗證，檢查 daemon 與子程序、殘留程序映像、端點、鎖、裝置持有者及裝置獨占開啟；任何 unknown 都不視為已釋放。停 A 前要求 daemon status 實際端點及 manifest 端點都通過正向對照；未明示 status endpoint 時，以 spec 第一個 endpoint 明確帶入 `--endpoint`（若不合法則拒絕），避免查到 CLI 預設的其他 daemon。L1.5 的 `endpoints.json` 缺檔或未傳入時記錄 evidence gap 並產生 unknown check，存在檔案則必須含三個完整字串陣列欄位且元素不得為空字串；spec 中空字串保留為 unknown，不得在去重時刪除。

所有裝置路徑在能力或探測開關判斷前先驗證；不合法路徑產生單一 unknown，且不呼叫裝置 probe。TCP endpoint 限定 IPv4／IPv6 數字位址與 1–65535 port，hostname 不合法，probe 每個數字端點只連線一次。Windows 鎖檔實際探測要求磁碟機或完整 UNC 路徑；core 仍接受跨平台絕對路徑。POSIX L1.5 與停 A 前共用啟動鏈檢查，拒絕 setuid／setgid 與 Linux `security.capability`，無法確認 capability 時 fail closed。

依 2026-11-30 裁決採用以下規則：daemon status 僅接受有效的成功回應，或搭配所有端點確認關閉的 `SOCKET_ERROR`；停 A 前記錄 daemon 的實際映像與 Python `.py` 腳本；相對、模板或不合法路徑不呼叫 probe；timeout 與 poll 必須是有限正數且睡眠截斷至 deadline；程序、端點、鎖與裝置 probe 依能力與平台回報 held／released／unknown；POSIX holder 以 `(st_dev, st_ino)` 比對，hidepid 或 mountinfo 不可讀時程序掃描回 unknown；exe 不可讀時比對 cmdline，再確認 `Uid:` 四欄都與 harness euid、ruid 不同才排除，root harness 不做 UID 排除；POSIX 啟動鏈不允許 setuid／setgid，Linux capability 存在或無法確認時拒絕。root 或具 CAP_SYS_ADMIN 權限時讀取 `CapEff` 第 21 位並以 TIOCGEXCL 與 flock fail closed，非 root 讀不到或無法解析 `CapEff` 時回 unknown；Windows PID 使用 `WaitForSingleObject`，端點逾時為 5 秒，COM 獨占錯誤碼 5／32 判 held。

修正 `ab_manifest._number` 拒收 NaN 與無限值，沿用「must be a positive number」驗證錯誤。

SPEC-GAP：L1.5 使用 Docker 時的 PID namespace 與路徑界線延至 T5B 決定；T4 目前只支援 host。POSIX root 或具 CAP_SYS_ADMIN 權限時的 TIOCEXCL 與 flock 判定只有受控反例，尚無實機驗證；待 a250113 或具 root／CAP_SYS_ADMIN 權限的 runner 驗證前，`ROOT_DEVICE_PROBE_VERIFIED` 維持 `False`。因此 release gate 的 L1.5／L2 若以 root 或具 CAP_SYS_ADMIN 權限執行，`device_exclusive` 有持有證據時回 held，沒有持有證據時回 unknown，不會判 released。

BO-P9-15：Windows 真實 COM 獨占測試在一般 CI 會 skip，僅代表證據不足；須由 a250113 在原生 Windows 真 COM pair 上實跑並回收 PASS。可攜的 `TestComPairFormat` 以固定反例驗證 `_com_pair()` 的格式、兩端重複與缺埠判定，不檢查環境中的 `SW_TEST_COM_PAIR`；實際環境值由原生 Windows 的 `TestRealComPair` 呼叫 `_com_pair()` 檢查，非空格式錯誤即 FAIL。空字串依 conftest 視同未設定並 skip。
