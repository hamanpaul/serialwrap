---
type: perf
scope: release
---

0.5.3 執行檔體積第一段（v053 裁決「執行檔體積」S1～S4）：縮小名稱表、移除 regex 的 Unicode 屬性表，發布執行檔改為剝除符號並另行上傳符號檔。

- **S1 名稱表**：`\N{名稱}` 仍然支援，解析結果與現行名稱表逐筆相同。CJK 統一表意文字與韓文音節改用規則計算；其餘 35,296 個名稱改為逐塊壓縮的精確資料（約 169 KB），不存在的名稱一律拒絕（見 regex 修正條目）。`unicode_names.tsv` 只作產生來源與測試對照，不再嵌入執行檔；產生器為 `scripts/rust/goldens/gen_pyre_names.py`。
- **S2 regex 特徵**：`fancy-regex`、`regex-automata` 不再帶 Unicode 屬性表。Python 的 `\w \d \s \b` 與 IGNORECASE 照舊由 pyre 展開成明確範圍，相容性語料結果不變。YAML `!!timestamp` 的內部樣式改用 `[0-9]`，與 PyYAML 一致：含非 ASCII 數字的時間戳現在回報格式錯誤，而不是年份錯誤。
- **S3 符號另存**：`mkbundle.sh --release-bundle` 與 `mkbundle-windows.ps1` 在計算程式碼指紋之前用 `objcopy` 拆出符號檔並剝除執行檔。Linux 以 GNU build-id 配對，並寫入 `.gnu_debuglink`；Windows（PE 無 build-id）在剝除後的執行檔寫入 `.gnu_debuglink`（`.debug` 的檔名與 CRC32），驗證時以它確認同一次建置，`SYMBOLS.json` 另記 SHA-256。執行檔與符號檔必須是該平台的格式，跨平台或另一次建置的符號檔一律拒收。符號檔不放進安裝包，另以 `serialwrap-<版本>-linux-x86_64-debug.tar.gz`、`serialwrap-<版本>-windows-x86_64-debug.zip` 上傳，並寫進外層 `SHA256SUMS`。tag 建置、RC（`publish_rc_assets.sh`）、RC 轉正式版（promote）與 Windows `workflow_dispatch` 補傳都會產生並上傳符號資產；RC 與 promote 共用 `release_assets.py` 的同一份資產白名單，新增 `verify-symbols` 檢查配對。
- **S4**：`panic` 維持 `unwind`，`[profile.release]` 的 `opt-level`、`lto`、`panic` 都沒有改。
