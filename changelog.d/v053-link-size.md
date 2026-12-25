---
type: perf
scope: release
---

0.5.3 執行檔體積第二段（v053 裁決「執行檔瘦身」R3、R5～R9）：發布執行檔改用 fat LTO、分 crate 最佳化等級、ICF 與 RELR 連結，並讓正式候選建置可重現。

- **建置設定（R7）**：`[profile.release]` 為 `lto = "fat"`、`codegen-units = 1`；預設 `opt-level = "z"`，`sw-proto` 用 `3`、`sw-core` 用 `2`，regex 搜尋相關的 5 個 crate 用 `"s"`（`sw-proto`、`sw-core` 不用裁決原訂的 `"s"`：R5 的視窗、長行與大量事件規則量測會超過 1.10 倍）。Linux 目標另以 `.cargo/config.toml` 加 `-Wl,--icf=all` 與 `-Wl,-z,pack-relative-relocs`（RELR）。**`panic` 維持 `unwind`**，沒有任何 `panic = "abort"`。符號版本需求不高於 0.5.2 安裝包，建包時由 `scripts/rust/check_link_profile.py` 核對（含 RELR 確實生效、只在 glibc 基準不低於 2.36 時放行 `GLIBC_ABI_DT_RELR`）。
- **可重現（R8）**：`mkbundle.sh --release-bundle` 與 `mkbundle-windows.ps1` 的每次 cargo 呼叫都以 `--remap-path-prefix` 把工作樹與 target 目錄改寫成 `/workspace`、`/target`；核對器新增 `--debug-file`，Linux 先解壓縮除錯符號檔再掃，工作樹或 target 絕對路徑外洩就讓建包失敗。新增 `scripts/rust/check_reproducible_build.sh`：同一 commit 在兩個不同目錄各建一次，剝除後的執行檔、除錯符號檔與 `SYMBOLS.json` 必須逐位元組相同。除錯符號檔可用 `addr2line` 解出行號。
- **量測（R5）**：出貨建置對起點 `c2e16004` 累計，13 列各 7 輪有效、順序逐輪對調，全數通過（CPU 列中位數比值 0.999～1.095，門檻 1.10，最高的是 131,072 字元視窗；啟動時間 1.001、0.992，閒置記憶體 0.786～1.008，門檻 1.05）。量測規則、逐項貢獻表與結果見 `docs/rust-link-size.md`。
- **體積（R9）**：Linux `serialwrap` 3,594,904 位元組、Windows `serialwrap.exe` 3,410,944 位元組已達上限；Linux `serialwrapd` 6,034,096（上限 5,067,526）、Windows `serialwrapd.exe` 5,798,400（上限 5,068,700）未達標，所以 `size_limits.json` 維持 `warn`，上限數字沒有調整。缺口、可省的選項與代價見 `docs/rust-link-size.md` 第 6 節。
- **CI**：release 建置步驟的牆鐘時間推估為 0.9～1.15 倍（fat LTO 變長、`z`／`s` 的程式碼生成變短）；`release.yml` 的預建步驟因 remap 旗標會被 `mkbundle.sh` 重建，建議後續移除。
