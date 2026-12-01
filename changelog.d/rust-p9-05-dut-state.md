---
type: feat
scope: stage3
---

新增 Stage 3 A/B 實例隔離與 DUT 狀態檢查：建立不可重用的側別目錄、選定各側 CLI／daemon artifact、複製並核對凍結 profile，提供唯讀環境映射；L2／L3 另執行 reset、READY、fingerprint 與 state.json 檢查。依 2026-12-01 編排者裁決落實 12 項：

1. L1.5 的 `verify_clean` 只代表「實例新鮮度自檢」，不得當作 DUT 乾淨證據。
2. Windows L1.5 僅在 `com0com-pair` 宣告 pair 時設 daemon 端 allowlist；空項、重複值或未宣告 daemon 端均拒絕，且不由 T5 設 Windows TCP endpoint。
3. L1.5 先移除所有繼承的 `SERIALWRAP_*`，再設定實例目錄；system config 指向實例內不存在的檔案、install root 位於實例內，daemon env file 指向實例內空檔，避免讀到外層設定或帳密。
4. profile 相對路徑使用 `m.repo_root`；實例根目錄及 argv `{out_dir}` 使用本輪 `out_dir`，`fresh_instance` 的 `HarnessError` 可直接交由 T6 作為 abort code。
5. L2／L3 未設定 reset 或 fingerprint 時 fail closed；BO-P9-02／03 的實機 reset 與 fingerprint 指令仍由擁有者提供。
6. reset 後以可注入 clock／sleep 有界輪詢所有板子的 READY；reset timeout、`OSError`、非零 rc 及 READY timeout 均回傳明確違規，reset 失敗即停止後續檢查。
7. fingerprint 透過 `proc.run_json` 解析；值必須是字串，regex 使用 ASCII `fullmatch` 且不 trim；無法取得有效輸出回報 `fingerprint unavailable`。
8. state.json 路徑依序使用 `state_dir`、實例 env 的 `SERIALWRAP_STATE_DIR`、`XDG_STATE_HOME/serialwrap`、`HOME/.local/state/serialwrap`；只讀實例 env，讀取或 JSON 結構錯誤均違規，綁定值檢查 POSIX 與 Windows 暫存路徑哨兵。
9. POSIX cleanup 要求 `run-dir.txt` 內容精確等於 env 的 RUN_DIR，只刪除符合安全條件的 `/tmp/sw-ab-*` 真目錄；記錄遺失但實例 RUN_DIR 仍存在時回報失敗。實例 root 與短 RUN_DIR 權限為 0700，root 建立前先 resolve，任何建立失敗都清理已建立的暫存 RUN_DIR。
10. `SERIALWRAP_AB_LABEL` 依 CLI implementation、將 run id 的 `.`／`_` 正規化為 `-`、以及小寫側別組成，再驗證小寫連字號格式；CLI 種類僅接受 `rust` 或 `python`。
11. L2／L3 缺少非空 endpoint 時，在建立實例或執行命令前以 `HARNESS_MANIFEST_INVALID` 拒絕。
12. round 限正整數且不接受 bool；side 必須符合 manifest 的 A／B 位置；env 使用 `MappingProxyType` 並隱藏於 repr；POSIX 暫存目錄、權限、symlink 與 cleanup 由獨立 POSIX 測試覆蓋。

R1 修正補強：AB label 拒收會撞到既有 gate 的保留 run_slug；state、WAL 與 RUN_DIR 只有明確 ENOENT 才算不存在，查詢或走訪失敗回報 unreadable；state_dir 依執行主機與實例 env 展開家目錄；T5 管理的環境鍵以大小寫不敏感方式隔離與覆寫。

R3 修正補強：建立實例失敗後，只有 RUN_DIR 明確不存在或本次建立的安全真目錄已成功移除才算清理完成；安全路徑檢查、lstat、目錄型態或 rmtree 任一步失敗都保留原始錯誤碼，附加 `run dir cleanup failed` 並串接原始例外。跨實例 cleanup 反例使用與記錄格式一致的精確 RUN_DIR 字串，確認不會刪除另一側目錄。

SPEC-GAP：L1.5 的 T5 檢查只證明新建實例的 state、WAL 與 RUN_DIR 沒有殘留；真正隔離證據來自 func-test 每個 case 的隔離及 T5B 的 `dut_generation`。BO-P9-02／03 的實機 reset、fingerprint 與 READY 行為待擁有者提供設定並在 bench 實跑，本次不宣稱取得實機證據。

R7 審查修正：WAL 以不跟隨 symlink 的迭代走訪完成檢查；深層 RUN_DIR 清理在 `shutil.rmtree` 遇到 `RecursionError` 時改用迭代後序刪除，並確認路徑已移除；state.json 限定為有界讀取的普通檔；RUN_DIR 僅容許空的真 `dev/` 目錄。

R8／R9 審查修正：Windows 主機的 WAL 走訪與迭代刪除只用路徑，不開目錄 fd；POSIX 走訪與刪除在正常和錯誤路徑都關閉所有自有 fd，每個 fd 只關一次；close 回錯時不重複關閉、不遺漏新 fd，並在全部 fd 收尾後回報為 `wal unreadable` 或 `run dir cleanup failed`。
