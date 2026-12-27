> 審查者：gpt-6.2-astra（pi API，擁有者 2026-12-25 指定）

（pi API 額度用完，本次實際由 Claude Opus（訂閱，獨立審查 session） 執行）

（指定的審查模型為 pi API 的 gpt-6.2-astra／claude-fable-5-2；本報告實際由 Claude Opus 5.6（`claude-opus-5-6`）執行。所有測試與重現都在 `1e4bead94` 進行，工作樹結束時乾淨。）

## A 前輪 finding 核對

| 編號 | 原嚴重度 | 狀態 | 累計未修輪數 | 說明 |
|---|---|---|---:|---|
| V053-75d904b-1 | High | 已修 `78099c3be` | 1（本輪結清） | `Home::finish` 每次都用 `kept()` 重新確認 journal 記錄的匯出檔：在工作根外、讀得回來、SHA-256 相同，才會清理（`crates/sw-share/src/host/record.rs:180`、`:196`）。本輪以 HEAD 執行檔重做前輪情境，結果見下方。 |
| V053-75d904b-2 | Medium | 已修 `7d57584ef` | 0 | 前輪已結清。本輪沒有退回，`host_process` 相關測試通過。 |

**A-1 的重現。** journal 的 `exported` 指向 `<世代目錄>/saved.log`，`sha256` 有與無各跑一次，兩次結果相同：
- **不帶選項執行 `share stop`**：rc=1，回 `SHARE_CLEANUP_PENDING`，WAL 與 `saved.log` 都還在。
- **接著執行 `share stop --keep-log <工作根外>/comb.log`**：rc=0，JSON 的 `log` 指向 `comb.log`。讀回內容為 `boot\n`，工作根只剩 `lock`。

## B 新發現

**V053-1e4bead-1 [High] `scripts/rust/share_bootstrap.py:71` — 分享腳本產生器讀取正式 manifest 不會有的欄位，0.5.3 的 RC、正式版與補傳都會失敗。**

- **原因**：`render()` 用 `provider.get("file")` 取 cloudflared 檔名。正式建包的 `_share_provider` 刻意不寫 `file`（`scripts/rust/mkbundle_windows.py:203`），`contracts/release_manifest.schema.json` 的 `provider` 也以 `additionalProperties: false` 禁止它。符合契約的 Windows 安裝包因此一定無法產生腳本。
- **重現一**：以 `mkbundle_windows._share_manifest_record()` 的輸出組 zip，正式驗證器回報零錯誤，schema 也通過。再呼叫 `release_assets.share_script()`，tag 為 `v0.5.3-rc.1` 與 `v0.5.3` 都失敗。
- **重現二**：沿用 `tests/test_release_rc_workflow.py` 的 `_assets()`，只把 provider 換成正式欄位，`prepare_rc_assets` 就失敗；fixture 原樣則成功。

  ```text
  ReleaseValidationError 無法由 serialwrap-0.5.2-windows-x86_64.zip 產生免安裝分享腳本：分享 bootstrap 的 NAME 不合法：None
  ```
- **預期與實際**：預期產出 `serialwrap-share-<版本>.ps1`。實際上 `prepare-rc-assets`、正式資產準備、`validate-assets` 與補傳的 `share-script` 都呼叫同一個函式（`scripts/rust/release_assets.py:682`、`:771`、`:1150`、`:1204`、`:1318`），會中止整個發布，不只是缺少分享腳本。
- **測試為何沒抓到**：`tests/test_release_rc_workflow.py:57` 與 `tests/test_share_bootstrap.py` 的 `_bundle()` 都把整份 `provider.json` 放進假 manifest，多了正式安裝包不可能有的 `file`。
- **修法**：
  1. 檔名改由已檢查的 `provider.url` 最後一段取得，再過 `NAME` 檢查。
  2. 兩處 fixture 改用 `_share_provider()` 的輸出。
  3. 加一支由 `_share_manifest_record()` 直接接到 `render()` 的測試。
  4. `test_renderer_refuses_a_bundle…` 的惡意檔名案例改成惡意 URL。

**V053-1e4bead-2 [Medium] `crates/sw-pal/src/share_host/windows.rs:134` — 重開機後 pid 若被系統行程重用，補清會一直被擋住。**

- **情境**：
  1. 標準使用者分享時斷電，`processes.ndjson` 留下 daemon 與 cloudflared 的 pid。
  2. 重開機後，其中一個 pid 由 SYSTEM 或其他帳戶的服務使用。
  3. 使用者執行 `serialwrap share stop --discard-log`。
- **實際**：兩次 `OpenProcess` 都因權限不足失敗，直接回 `Unproven`，沒有機會比對建立時間。`settle()` 在處置紀錄前就中止（`record.rs:205`），所以 `--keep-log`、`--discard-log` 與開新分享都回 `SHARE_CLEANUP_PENDING`。訊息還要求使用者「自行確認並結束」一個系統行程。那個 pid 換人之前，每次重試結果都相同。
- **預期**：原行程不可能活過重開機，應判為 `Gone` 並清理。本段工作單第 4 項要求重開機後再執行一次就能清乾淨，`docs/share.md` 也這樣寫。這種情況可以證明，不屬於 Z17「證明不了就保留」。
- **證據界線**：這是讀碼加上 Windows 權限模型的結論，沒有原生實跑。現有測試只涵蓋同一使用者的行程。
- **修法**：開不了行程時，改用不需要行程 handle 的來源取得建立時間（例如 `NtQuerySystemInformation` 的行程快照），不同就回 `Gone`；或在記錄的建立時間早於本次開機時間時回 `Gone`。兩者都無法判斷時才回 `Unproven`。另加一支「無權限開啟、建立時間不同」的測試。

**V053-1e4bead-3 [Low] `tests/test_share_packaging.py:235` — 測試結果取決於 checkout 的目錄名稱。**
- `any("share" in item for item in legacy)` 比對整條絕對路徑。本工作樹名稱含 `share`，命中了 `check_win_imports.py` 的路徑，因此固定紅燈。
- 印出的 `legacy` argv 只有 `serialwrap.exe` 與 `serialwrapd.exe`，產品行為正確。
- 修法：只比對 `Path(item).name`。

**V053-1e4bead-4 [Low] `crates/sw-share/src/host/record.rs:211` — 已有有效匯出檔時，新指定的路徑不會建立。**
- 第一次匯出到 A 後在清理途中中止，再執行 `--keep-log B`，會回 rc=0，`log` 為 A，B 不存在。
- 紀錄沒有遺失，回報也是真的。建議加一句說明「已保留在 A，沒有另存到 B」。

### 審查清單逐點結論

1. **Z15：沒有找到會遺失紀錄的中間狀態。**
   - 匯出檔先落盤，再寫 journal，再讀回核對（`record.rs:246`）。
   - WAL 最後才刪，刪除前先記下 `clearing`（`record.rs:272`）。
   - 開始刪除後，只有摘要仍與先前匯出時相同，才准再次匯出。
   - 「每一步後中止，再以四種選項重試」「丟棄途中中止」「反覆中止」三組測試都通過。
2. **Z16：靜態讀碼沒有找到可替換的空檔。**
   - 一行命令核對與執行的是同一份記憶體 bytes（`share_bootstrap.py` 的 `command()`）。
   - 執行檔寫入後，由禁止改寫與刪除的 handle 核對摘要，並持有到程式結束（`tools/share/bootstrap.ps1` 的 `Open-Programs`）。
   - cloudflared 執行前由 helper 再核對並持有一次（`native.rs:391`）。
   - 下載核對、持有與清理的行為測試在本機都被略過，因此這一點沒有我的實跑證據。
3. **Z17：沒有找到會誤殺或誤刪的路徑，問題在過度保留（B-2）。**
   - 終止前以同一個 handle 核對建立時間與映像路徑。
   - 刪除限於本次世代目錄，且先確認沒有連結。
   - bootstrap 只刪清單內的檔名。
4. **打包與授權：授權清單完整，但發布流程不通（B-1）。**
   - `third_party_licenses.py check` 在 linux 與 windows 都是 rc=0。
   - yasna 的補充授權檔綁定套件校驗碼與上游 commit。
   - 分享用執行檔同樣做路徑改寫、符號分離與測試鉤子核對。
   - 沒有實際建兩次包來比對可重現性。

**本輪改動的既有斷言沒有放寬：**
- **cargo 呼叫數由 2 改為 3**：正式建包確實多建一支執行檔，三次呼叫都核對路徑改寫。
- **相依圖測試跳過 proc-macro**：起點版本的產生器已用 `no-proc-macro`，測試只是對齊既有行為。
- **G8 斷言排除分享用執行檔**：前一行仍要求完整歸屬與獨立的 `cargo tree` 完全相等。

### 實跑結果

| 測試 | 最後一行結果 |
|---|---|
| `sw-share`（`--features test-fakes`）lib／host／host_parts／host_process | 8／20／19／21 passed，0 failed |
| `sw-pal --lib share_host` | 6 passed，0 failed |
| `tests/test_share_bootstrap.py` | `5 passed, 38 skipped` |
| `tests/test_share_packaging.py` | `1 failed, 17 passed`（B-3） |
| `tests/test_release_rc_workflow.py` | `53 passed` |
| `tests/test_release_symbols.py` | `54 passed` |
| `tests/test_release_workflow.py` | `85 passed` |
| `tests/test_rust_third_party_licenses.py` | `24 passed` |
| `tests/test_rust_mkbundle.py` | `61 passed` |
| `python3 -m tools.contracts check` | `ok: true` |

`test_share_bootstrap.py` 略過的 38 項中，24 項是因為本機找不到 `pwsh`，14 項是 `windows_native`，都不能算通過。實作者回報的 29 passed 我沒有重現。

## 既有碼待辦（不計入結論）

無。

## 對裁決的異議（不計入結論）

無。

結論：需修正
