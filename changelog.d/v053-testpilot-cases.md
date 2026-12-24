---
type: fix
scope: regression
---

修正 TestPilot 與實機案例的判定缺陷（v053 裁決「TestPilot 與實機案例」C1～C8）。只動測試案例、測試工具與文件，產品行為不變。

- **C1** `p0-doctor`：`advisory` 項目為 false 時不判失敗，但列在結果的理由裡；其餘項目為 false 仍是 FAIL。
- **C2** `p1-cmd-modes`：開 interactive 之前先等背景命令到終態。
- **C3** f10 交接案例：sandbox profile 的 `env_file` 改寫成絕對路徑；throwaway 的 WAL 與 log 會有登入內容，一律不留在報告目錄。
- **C4** 宣稱重開機的案例必須由板端 `boot_id` 前後不同證明（沒有的板子用 uptime 變小），取不到或沒變一律 FAIL「無法證明重開」；testbed 可設 `reboot_cmd`。`p1-ho-persist`、`p1-hp-reorder` 另要求 daemon 真的換過行程，`p1-hp-reorder` 要求兩塊板真的離開過 READY。
- **C5** 需要兩塊板的案例在只有一塊板時不進案例，理由寫「環境不支援：需要兩塊板」。
- **C6** reliability plugin 讀 `endpoint`、`serialwrap_exe`、`bench_lock_path` 與使用者指定的 testbed；設了 `endpoint` 就不呼叫 `sudo`、`systemctl`，也不連預設 socket。
- **C7** `rm-topo` 五支的 CLI 與 daemon 都用候選安裝包，執行前核對 daemon 是 Rust 且版本、指紋、內容與候選相同，不符即 FAIL。
- **C8** 報告寫明受測 daemon 的實作、版本、程式碼指紋；testbed 設了 `candidate_bundle` 而受測 daemon 不同時整場拒跑。
