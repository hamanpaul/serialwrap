# 啟動與安裝驗證的效能約束（C8）

`daemon start`、自動啟動、監管模式的啟動，以及更新流程等待 daemon
就緒或結束時，先立即查詢，再依 5、10、20、40、50 ms 的間隔重試；後續間隔
維持 50 ms，最後一次等待以剩餘期限截斷（Y1）。原有的逾時錯誤、健康判定、
handoff 與 drain 條件維持原樣。啟動中的子行程若已結束，優先回報結束狀態，
不把另一個可連線的 endpoint 當成該子行程已就緒。直接啟動在 health.status
查詢後、更新在 health.ping 成功與全部驗收完成後，均再次確認所持 child handle
尚未退出；失敗仍沿用 DAEMON_EXITED 輸出與原有回退流程。

檔案雜湊只在同一次 CLI 命令內重用（Y2）。快取鍵包含路徑、裝置、inode、
大小、mtime 奈秒與 ctime 奈秒。PAL 必須從同一個已開啟的 handle 取得讀前、
讀後身分與內容，且與查詢時及讀完後的目前路徑身分一致才寫入快取。路徑在
讀取期間 A→B→A 也不能把 B 的摘要存入 A 的鍵。缺少任一身分資料、讀取失敗
或讀取期間改寫時，下一次驗證重新讀取。純摘要條目只保留摘要與長度，不保留
原文；只有 com0com 彙總與解析 legacy 擷取檔等實際需要原文的路徑保留內容，
命令結束即丟棄。com0com 的彙總算法維持原樣，以完整檔案清單、
各檔案身分及路徑前綴另行快取；彙總與單檔驗證共用已讀取的內容。
來源與安裝位置使用不同的鍵，因此複製到 staging 後仍從 staging 重新讀取驗證；
後續 journal、rollback 與安裝核對的判定不變。

POSIX 使用檔案 metadata 的裝置、inode 與奈秒時間。Windows 使用 volume serial、
file index、檔案大小與 `FILE_BASIC_INFO` 的 LastWriteTime、ChangeTime，將 100 ns
單位換算為奈秒；取得失敗就停用該檔案的快取（Y5）。此設計不以 Windows 的
建立時間代替變更時間。Windows 執行期驗收須由原生環境另行完成。

`doctor` 保留既有檢查順序、名稱與結果；manifest 宣告 Python 退役時沿用 BC-29，
不啟動 Python／PyYAML 子行程。健康 RPC 的逾時為 2 秒，連線被拒仍立即回報（Y3）。

這次調整沒有刪除、搬移或合併任何 fsync（Y4）。檔案寫入、rename、目錄同步、
journal 階段及 crash point 的先後順序維持不變，復原與 rollback 仍逐次驗證（Y6）。

可重複的驗證使用 `crates/sw-cli/tests/startup_c8.rs` 的假時鐘、成功讀取計數與
同步事件計數。`file_digest` 單元測試另逐一改變六個快取鍵欄位，驗證換位置、
換檔、改寫及跨命令皆重新讀取。效能比較以這些計數為準；實際毫秒數受主機負載
影響，只作參考。

第一輪紅燈的可重現入口為 `python3 scripts/rust/repro_startup_c8_red.py`。它在本
工作樹 `target/` 建立一次性來源快照，產品固定於 `b365695cc`，只從 `5798f3ba4`
取出 `startup_c8.rs`、`tests/support/mod.rs` 與 `sw-pal/src/fakes/rpc.rs` 三份
測試支援檔。支援檔內候選專用的 `digest_stamp` override 會移除，因起點
尚無該介面；不套用候選產品實作。腳本使用指定 light-slot，保留 Cargo 的
失敗碼，結束清除自己建立的來源快照。執行前依工作線設定 PATH、TMPDIR 與
CARGO_TARGET_DIR；預期八個效能回歸失敗，既有耐久／復原保護一個通過。
這個入口補足第一輪中間測試提交缺少已提交計數介面的問題，不宣稱那些
歷史提交本身已可獨立編譯。

C8 收尾的 `health.status` 保留一次 console 持有者全掃描與一次 daemon 列舉，
再以該請求取得的全部 tty 身分比對每個 daemon fd；不再為每個 tty 重讀同一
個 fd 目錄。逐裝置仍取最大 holder pid，沿用 `same_tty` 的 inode／namespace
判準與原有 permission／unknown 分類；空 tty 集合也探測 fd 目錄狀態。
每次請求都重新取得資料，CLI `daemon status` 的輸出序列化維持原樣。
`c8_health_status_scans_daemon_fds_once_per_request` 以 0、1、4、8 個 session
各連續兩次 RPC，要求每次 fd 掃描恰為一次；PAL 另驗證每個 fd 只 stat 一次、
逐裝置結果與舊路徑一致，以及下一個請求立即反映目標與 fd 的變更。

`holder_scan_status_maps_to_contract_strings_and_priority` 保留原有契約字串斷言，
並以逐路徑輸入呼叫正式 `ProcScan::visit_multi_open_holders` 預設入口，驗證
六種狀態的 36 組有序配對、同順位先到者及逐路徑 holder 回呼；測試不另寫
排序實作。將正式入口的 Unknown 順位暫時改為高於 Permission 時，舊版鎖定
節點仍通過，改接正式入口後同一節點會失敗。這項突變驗證只用於確認覆蓋
能力，不改變發布版的掃描、排序或輸出行為。

2026-12-27 的收尾量測以 `0d14e8202` 為起點、`9ce5235a0` 為候選，兩側
均由 `mkbundle.sh --release-bundle --stage 3 --profile release` 產生完整 bundle。
使用既有量測台的 `rpc_s8` 情境，每次建立獨立的 pid／mount／net namespace、
8 個 PTY 假板與一個拋棄式 daemon；AB／BA 交錯各 10 次，每次健康查詢前等待
至少 5 秒。`health.status` 毫秒中位數為 2.804 → 1.268，CLI `daemon status`
為 4.372 → 2.655；這是隔離情境的結果，不能與不同負載、不同 `/proc` 範圍的
歷史數字直接相減。兩個 CLI 在同一個 daemon 與同一份沙箱 release manifest
下的 stdout／stderr 逐位元組相同；未固定 manifest 的跨版本查詢會依原規則
發出程式碼指紋警告。

相同 bundle 流程的 strip 後大小，CLI 為 3,804,368 → 3,804,040 bytes，daemon
為 6,510,920 → 6,510,672 bytes。批次掃描使用 visitor 讓健康請求直接收集
各裝置最大 pid，避免建立逐裝置集合及保留多餘的動態掃描入口。


## 第 2 階段 doctor 的合併探測（YD1、YD2）

0.5.3 的量測安裝包使用 `--stage 2`；此階段 manifest 仍含
`components.daemon.runtime`。第 3 階段安裝包不適用這三項管理命令的比較。
`doctor` 以同一次 `-I -B -c` 執行取得 Python 與 PyYAML 的結果，版本查詢與
匯入各自保留退出碼及 stdout。完成一項就 flush 一份 JSON 快照；父行程仍以
原有五秒期限執行，逾時保留已完成的快照，未完成項目才回報逾時。
版本查詢失敗仍執行匯入。其餘檢查與 runtime 探測同時進行，清單依既有順序
收集；單項恐慌只使該項失敗，已完成與後續的檢查仍回傳。

以下對照表的三元組為 `(ok, detail, fix)`；`R` 逐位元組代表
`重新安裝發佈組合（serialwrap setup）`，`Y` 代表
`安裝 PyYAML（pipx 安裝會自動帶入）`。`v`、`y`、`reason` 均為原有資料，
不添加或刪除內容；成功 stdout 仍沿用原有 `py_strip`。表格每列的新舊結果相同。

| 情況 | python | pyyaml |
|---|---|---|
| 正常 | `(true, v, "")` | `(true, y, "")` |
| Python 低於 3.10／版本字串無效 | `(false, v, "需 Python ≥ 3.10")` | `(true, y, "")` |
| 版本查詢 rc 非零 | `(false, "無法執行 daemon Python runtime（rc=N）", R)` | `(true, y, "")` |
| 匯入 rc 非零 | `(true, v, "")` | `(false, "未安裝", Y)` |
| 直譯器啟動後立即非零退出 | `(false, "無法執行 daemon Python runtime（rc=N）", R)` | `(false, "未安裝", Y)` |
| spawn 失敗 | `(false, "無法執行 daemon Python runtime（reason）", R)` | `(false, "無法執行 daemon Python runtime（reason）", R)` |
| 版本查詢逾時 | `(false, "無法執行 daemon Python runtime（逾時（5 s））", R)` | `(true, y, "")` |
| 匯入逾時 | `(true, v, "")` | `(false, "無法執行 daemon Python runtime（逾時（5 s））", R)` |
| 直譯器啟動卡住／兩項均逾時 | `(false, "無法執行 daemon Python runtime（逾時（5 s））", R)` | `(false, "無法執行 daemon Python runtime（逾時（5 s））", R)` |
| runtime 不可定位（manifest 缺少／無效、檔案不存在等） | `(false, "無法定位 daemon Python runtime（reason）", R)` | `(false, "無法定位 daemon Python runtime（reason）", R)` |
| Python daemon 已退役 | `(true, "python daemon retired", "")` | `(true, "python daemon retired", "")` |

`doctor_c8_tail.rs` 鎖定單次執行、完整輸出、屏障期間其他檢查完成、固定順序、
恐慌隔離及逐種失敗的三元組；`mgmt_doctor.rs` 保留既有輸出與五秒期限斷言。
`tests/test_rust_doctor_probe.py` 直接執行原有兩段 Python 與合併腳本，對照
版本異常、匯入失敗、缺少版本屬性、非字串／空白版本及單項卡住的結果。
另以真實子程序對照 `SystemExit(None/True/256/257/-1/2**63/±2**100)` 與 `KeyboardInterrupt`，
保留原平台的退出碼（SystemExit 的 POSIX 低八位、KeyboardInterrupt 的 SIGINT，
Windows PAL 的 signed i32），避免布林值
或 Python 例外物件直接進入協定而改變原有診斷。
POSIX 的 KeyboardInterrupt 另依繼承的訊號遮罩對照：SIGINT 可送達時為 -2，
被封鎖時為 130。測試先由父程序設定遮罩再 exec 獨立直譯器，版本與 PyYAML
各自中斷均與原有兩次探測逐項比較退出碼及 stdout，且核對另一項仍成功。
未修版本的兩個封鎖案例均以 -2／130 差異轉紅；修正只讀取遮罩，不改動它。

| 中斷情況（POSIX） | python 的 ok／detail／fix | pyyaml 的 ok／detail／fix |
|---|---|---|
| 版本查詢，SIGINT 未封鎖 | false／`無法執行 daemon Python runtime（rc=-2）`／重新安裝發佈組合（serialwrap setup） | 成功項原值 |
| 版本查詢，SIGINT 封鎖 | false／`無法執行 daemon Python runtime（rc=130）`／重新安裝發佈組合（serialwrap setup） | 成功項原值 |
| 匯入 PyYAML，SIGINT 未封鎖或封鎖 | 成功項原值 | false／未安裝／安裝 PyYAML（pipx 安裝會自動帶入） |

本項未修改安裝驗證、行程身分、fsync、journal 或復原流程。

### 僅限 PyYAML 的編譯檔（YD3）

先完成 YD1、YD2 的候選 `9136432ec`，六輪 AB／BA 交錯量測的 doctor 中位數為
90.671 → 48.799 ms，仍超過 40 ms，因此才啟用 YD3。當時 load 最高 9.91，
量測台維持 `INVALID`，此處中位數只描述原始樣本，不作正式達標判定。

建包時只編譯 `yaml/**/*.py`，使用 `PycInvalidationMode.UNCHECKED_HASH`，
`co_filename` 固定為 `py/` 之下的相對路徑；不含建置目錄或時間。來源複製時仍
排除所有既有編譯檔，不預編譯 `sw_core` 或其他套件。一般部署檔清單會將這些
編譯檔列入 `SHA256SUMS`，runtime 與 manifest entry 的 `-I -B` 均不變。
回歸測試逐檔核對 magic、unchecked-hash 旗標、來源雜湊與檔名，並比較兩次
建包的完整內容與權限；原本禁止所有 bytecode 的斷言，僅依本輪 YD3 裁決對
`yaml/` 開放，其他套件與 daemon 啟動後不得新增檔案的斷言仍保留。


### setup 重跑與 daemon start 的成本（YD4）

先對起點的第 2 階段完整安裝執行 `mgmt`，再以 `strace -f -ttt -T` 追蹤同一
隔離流程。下表為各 syscall 的累計耗時與次數，僅用來辨認工作種類；追蹤會
放大耗時，不能將此數字當成未追蹤樣本的臨界路徑或從中位數直接扣除。

| 項目 | 第一大 | 第二大 | 第三大 | 第四大 | 第五大 |
|---|---|---|---|---|---|
| 外部 bundle setup 重跑 | statx：278.092 ms／3166 次（18.96%） | fsync：111.360 ms／66 次（7.59%） | read：80.402 ms／818 次（5.48%） | openat：52.505 ms／559 次（3.58%） | close：48.851 ms／568 次（3.33%） |
| daemon start | clock_nanosleep：35.583 ms／3 次（39.18%） | read：3.193 ms／38 次（3.52%） | close：2.806 ms／29 次（3.09%） | openat：2.163 ms／21 次（2.38%） | statx：2.006 ms／24 次（2.21%） |

以上沿用中斷前保留的 trace 文字證據（`c8-doctor/round-1.log`），未重新量測。
占比以各自追蹤的牆鐘時間為分母；跨行程 syscall 可重疊，不應相加解讀。
setup 的追蹤整體耗時為 1466.794 ms，start 為 90.826 ms。setup 仍逐一核對來源、
staging 與最後安裝的內容，並寫入及同步 journal；66 次 fsync 是起點追蹤的
計數。本輪沒有改動 setup 產品程式、任何 fsync 呼叫位置、檔案身分與內容
驗證及復原行為，候選的實際 syscall 次數未重新追蹤。
start 的三次睡眠為 Y1 既定的 5、10、20 ms；這批樣本在第三次等待後才取得
健康結果，光等待已有約 35 ms。縮短等待需要變動既定 backoff，本輪保留其
立即查詢、行程身分與 child handle 再確認、健康判定及原有復原行為。
以上數字說明本輪保留的成本，不宣稱其他設計永遠無法改善。

2026-12-27 接續時的 YD5 修訂允許 CLI 相對 `3e11d8e49` 增加至多 4,096 bytes，
daemon 仍不得增加。未提交的檢查物件建構重整先通過聚焦測試，再嘗試撤回；正式 stage 2 bundle
顯示撤回後 CLI 增加 9,920 bytes，超過上限，因此保留共用建構函式以減少
重複的字串配置及清理碼；達到修訂後上限就停止壓縮體積。


### 接續後的單輪參考值與體積

2026-12-27 重開機後，以 `3e11d8e49` 為起點、`1ef982ab4` 為候選，各自建立
`--release-bundle --stage 2 --profile release`；兩側 `VERSION` 仍為 0.5.2。
使用既有 `mgmt --rounds 1 --quick --pidns host`，以 `--base-bundle`／
`--cand-bundle` 指定完整安裝包，並逐支指定 SHA-256 核對。`mgmt` worker 實際
仍在獨立 user／pid／mount／net namespace 內；一次性入口將有效群組映成
`dialout`（gid 20），維持完整安裝檢查的群組前提，不改主機群組或 judge。
量測台既定暖機照常執行；下表只取每側單輪的參考值，不追加效能輪次。

| 指標 | 起點（ms） | 候選（ms） | 本版門檻 |
|---|---:|---:|---:|
| doctor | 84.682 | 32.606 | 40 ms |
| 外部 bundle setup 重跑 | 184.288 | 189.276 | 170 ms |
| daemon start | 19.244 | 19.877 | 30 ms |
| 已安裝入口 setup 重跑（守門） | 3.571 | 3.279 | 僅公布 |

當時 load 為 7.06～7.15。單輪 quick 不滿足正式最少三輪的條件，量測台四列
均保持「證據不足」，`void_reason` 為 null；不以表內數字宣稱正式達標。
原始結果位於本次 `/tmp/sw.dc3ljfy5/mgmt/c8-once.json`；正式數字由編排者在
主機安靜時統一量測。setup 未達參考門檻，前五大成本及保留理由見 YD4；
來源、staging、最後安裝位置仍逐一核對；未修改 fsync 呼叫位置與復原流程，
66 次 fsync 僅為起點 trace 的計數。daemon start 的候選執行檔與起點 SHA-256 完全相同；本次參考值
未顯示需要變動既定退避的證據，因此這兩項不再新增產品修改。

兩支 CLI 在同一份完整候選安裝、相同 manifest、相同隔離 daemon 與假板上
執行 doctor；stdout 均為 2,632 bytes，stdout／stderr 逐位元組相同。
排除欄位為空集合，沒有移除時間、pid 或路徑欄位。功能驗證的隔離 daemon
與假板已正常回收，原始位元組與摘要在本次 `/tmp/sw.dc3ljfy5/`。

strip 後 CLI 為 3,804,040 → 3,806,208 bytes（增加 2,168 bytes），低於修訂後
4,096-byte 上限；daemon 為 6,510,672 → 6,510,672 bytes。達到 YD5 後停止
壓縮體積。PyYAML 新增 17 份 unchecked-hash 編譯檔，共 249,761 bytes，全部
列入 SHA256SUMS，該清單增加 2,365 bytes。版本目錄的一般檔案總大小為
16,471,220 → 16,725,514 bytes（未壓縮增加 254,294 bytes，不重複計入口
symlink）；增量恰為 CLI、編譯檔與清單三者之和。兩次相同輸入的編譯檔、
完整內容及權限一致性由 `test_yd3_yaml_bytecode_is_unchecked_hash_and_reproducible`
與 bundle 重組回歸覆蓋，沒有更改 `-I -B`。

第二輪 SIGINT 遮罩修正後，以 release 建置並依 mkbundle 相同程序執行
`--strip-all` 與加入 `serialwrap.debug` 的 debuglink，CLI 為 3,806,512 bytes，
相對起點增加 2,472 bytes，仍低於 4,096-byte 上限。daemon 產品碼未變，
不追加效能量測；前表保留第一輪候選的單輪參考值與識別。
