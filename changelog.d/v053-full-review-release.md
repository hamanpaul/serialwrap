---
type: fix
scope: release
---

修正 0.5.3 整包審查（proto 份）的 10 項問題（FR-proto-01～10，規則 G1～G9）：

- **G1（FR-proto-01）**：`scripts/rust/release_assets.py` 的 `package_linux_bundle`、`prepare_rc_assets` 與 `prepare_formal_assets` 改為每次呼叫建立獨占暫存目錄，僅清理自己建立的檔案，並以不覆寫既有檔的方式（`os.link`／`O_CREAT | O_EXCL`）交付成品，避免並發或失敗時誤刪既有檔案與別人的 `.partial` 檔。
- **G2（FR-proto-02、FR-proto-08）**：`scripts/rust/mkbundle_windows.py` 新增 `check-paths` 子命令，`scripts/rust/mkbundle-windows.ps1` 在任何刪除或寫入之前完成全部路徑關係（`Out`／`SymbolsOut` 相等或包含、`ZipPath`／`SymbolsZipPath` 依 Windows 規則互異含大小寫與 `.`/`..`、任何輸出不在輸入樹內）與兩邊目錄所有權檢查；`cmd_zip` 同步改用獨占暫存與不覆寫交付，被拒絕時既有檔案內容不變。
- **G3（FR-proto-03）**：`.github/workflows/release.yml` 與 `scripts/rust/release_assets.py` 新增 `check-legacy-fallback`，0.5.3 起的正式 tag 找不到可驗證且提交相容的同版 RC 時，在建立或公開任何 Release 之前即失敗並阻止進入舊流程；0.5.2 以前的舊 tag 維持既有行為。
- **G4（FR-proto-04）**：Windows 補傳改以 `release_assets.py` 的 `check-backfill-prereqs` 與 `verify-backfill-assets` 依版本列舉必要資產，上傳前即核對既有 Linux 資產與 `SHA256SUMS` 齊全，上傳後下載全部必要資產逐一核對存在與雜湊，不再使用 `sha256sum -c --ignore-missing`。
- **G5（FR-proto-05）**：新增 `release_assets.py backfill-plan`，舊 tag 補傳依該版規則分流（v0.5.0 使用該版無 com0com／無符號建包器、v0.5.1～v0.5.2 使用該版含 com0com 無符號建包器、v0.5.3 起套用 0.5.3 授權／符號／xz 規則），低於 v0.5.0 或缺必要檔的版本在開頭即拒絕並寫明最舊可補傳版本為 v0.5.0。
- **G6（FR-proto-06）**：`scripts/ci/pytest_shard.py` 與 `scripts/ci/shard_tests.py` 的 `--forbid-skips` 納入收集階段整檔跳過（同時檢查 `shard.json` 的 `collect_skips` 與 `junit.xml`），輸出跳過模組與原因，僅放行於排除清單明確以模組路徑列出的項目並做精確集合核對；一般 pytest 批次政策不變。
- **G7（FR-proto-07）**：`scripts/rust/release_assets.py` 抽出共用的可重現 tar／gzip／zip 寫入器與 `package-symbols` 子命令，固定時間（manifest `created_at`）、權限（不受 `umask` 影響）、擁有者與 gzip header（無檔名、`mtime=0`、level 9）；Linux／Windows 的符號檔、安裝包、RC 路徑與 tag 路徑共用同一實作。
- **G8（FR-proto-09）**：`scripts/rust/third_party_licenses.py` 改為對每個（target, 出貨執行檔）以正式建置的 feature 分開執行 `cargo tree` 再合併歸屬，重新產生並提交 `packaging/third-party/THIRD-PARTY-LICENSES-{linux,windows}.txt`（`aho-corasick` 與 `memchr` 不再誤標給 `serialwrap`／`serialwrap.exe`）。
- **G9（FR-proto-10）**：`scripts/rust/goldens/gen_pyre_names.py` 在名稱分類前統一驗證 Unicode scalar value，拒絕 surrogate（`D800`～`DFFF`）與超界碼位（`110000` 以上），於寫出 `unicode_names_table.rs` 前中止。

第 2 輪審查補強：

- **G1／G2**：`release_assets.py` 的目錄成品改以一次原子、不覆寫的改名（Linux `renameat2(RENAME_NOREPLACE)`、Windows `os.rename`）交付，不再先建空目錄逐檔填入，目錄權限和直接建立時相同（依 umask），也不再遞迴清理已公開的目的目錄；檔案交付在不支援 hard link 時同樣用原子不覆寫改名，無此原語的平台於建立最終檔名前拒絕。`mkbundle_windows.py check-paths` 補：兩個 zip 輸出互為祖先、或任何輸出的既有祖先是一般檔時，在清理既有候選包之前拒絕。
- **G4**：0.5.2 以前的舊 tag 補傳，若既有 `SHA256SUMS` 已宣告該版 Linux xz，上傳前須確認其存在，上傳後下載並核對雜湊；沒有 xz 列的舊版行為不變。
- **G5**：新增 `release_assets.py backfill-run`，依版本規則選出 Windows 補傳的建包器、imports 檢查、smoke 與符號驗證命令，並在同一步執行、傳回結束碼，不會只選了命令卻沒執行（`backfill-argv` 只印出命令，供核對）；逐版（0.5.0／0.5.2／0.5.3）核對最終 argv。
- **G6**：`--forbid-skips` 的跨批比對收集階段整檔跳過時只比對模組集合，不再以各 runner 不同的原因文字作相等判準；一般批次維持不比對。
