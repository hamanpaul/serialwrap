# Release 頁面內容的產生與發布前檢查

GitHub Release 頁面的內容一律由 `scripts/rust/release_notes.py` 產生，不再使用 `gh release create --generate-notes`，也不靠事後手動編輯。腳本只用標準函式庫，不連網、不呼叫 `gh`；輸入只有 repo 內容與 tag 名稱，輸出到 `--out` 指定的檔案。workflow 與 `scripts/rust/publish_rc_assets.sh` 只負責呼叫它，再把檔案交給 `gh release create --notes-file`。

## 內容來源

| tag | 內容 | 來源 |
|---|---|---|
| 正式版 `vX.Y.Z` | `## 變更內容（CHANGELOG [X.Y.Z] - 日期）`＋該版本 dated 段落原文（段落內有獨立一行 `<!-- release-page-end -->` 時，標題改為 `## X.Y.Z 摘要（日期）`，只放標記之前的摘要，逐項變更以連結提供）；之後固定附「安裝說明」連結（指向該 tag 的 `stage2-release-install.md` 與 `CHANGELOG.md`） | `CHANGELOG.md` 的 `## [X.Y.Z] - YYYY-MM-DD` 段落（規則與 `python3 -m policy_check.changelog extract` 相同） |
| RC `vX.Y.Z-rc.N` | 「相對上一個 RC 的變更」＋「相對上一個正式版的變更摘要」＋既有試裝說明（`docs/rust-refactor/stage2-rc-install.md`） | git 中該 tag 的 `changelog.d/`；RC 階段不 collate |

RC 內容的細節：

- 「相對上一個 RC」：上一個 RC 是同版本、序號最大且小於本 RC 的 tag；列出該 tag 到本 tag 之間**新增或修改**的 fragment（已被刪除的不列）。沒有新增或修改時明寫「沒有新增或修改的 changelog fragment」。第一個 RC 明寫「這是本版的第一個 RC」。rc.N（N>1）找不到更低序號的 RC tag 時失敗，不會假稱第一個 RC。
- 「相對上一個正式版」：上一個正式版是版本小於本版、數字序最大的 `vX.Y.Z` tag（`0.5.10` 大於 `0.5.9`）；內容是本 tag 的 `changelog.d/` 全部 fragment，每項只列第一段（過長時截短），並連到完整 fragment。尚無正式版時明寫。
- fragment 一律讀 git 物件，不讀工作樹；型別不在 `policy_check.changelog` 的對照表、缺 front matter、內文為空的 fragment 會失敗（collate 也會拒絕同樣的 fragment，提早在 RC 暴露）。

## 失敗條件（N2）

正式版在**建立 Release 之前**失敗，輸出檔不會產生，訊息一次列出全部原因與修正指令：

1. `CHANGELOG.md` 沒有該版本的 dated 段落（只有 `## [X.Y.Z]` 沒有日期、版本只有前綴相同如 `0.5.20` 對 `0.5.2`，都不算）。
2. 該段落是空的。
3. `changelog.d/` 還有未收斂的 `*.md` fragment（直屬、`.md` 結尾；目錄不存在視為沒有）。
4. 產生內容超過 GitHub 上限 125000 字元（腳本不會自行截斷，請縮短 CHANGELOG 段落或 fragment）。

「無 RC 直接發布」（`publish` job）與「從 RC 轉正」（`promote-rc-assets` job）執行**同一個步驟**（逐字相同），內容與失敗條件完全一致；步驟順序見下。

## 修正方式

在發布前的 release PR 內收斂並提交（RC 階段不做）：

```bash
python3 -m policy_check.changelog collate --version X.Y.Z --date YYYY-MM-DD
git add CHANGELOG.md changelog.d && git commit
```

collate 會把 `changelog.d/*.md` 依型別寫入 `## [X.Y.Z] - YYYY-MM-DD` 段落並刪除 fragment。從 RC 轉正時，RC 之後只允許文件類變更（`release_promote_guard.py` 放行 `CHANGELOG.md`、`changelog.d/` 與 `docs/`），收斂提交符合此限制。tag 已建立後才發現缺段落：流程會在建立 Release 前失敗、不留下 Release；補提交後重建 tag 即可。

## workflow 步驟順序

- 無 RC 直接發布（`publish`）：checkout → setup-python → 驗證 tag 與 `VERSION` → **產生 Release 內容**（`release_notes.py --tag "$TAG_NAME" --out "$RUNNER_TEMP/release-notes.md"`）→ 安裝 build 相依 → build wheel → 建立 **draft** Release（`--notes-file "$RUNNER_TEMP/release-notes.md"`）→ 上傳 wheel。之後各平台 job 把安裝包上傳到同一份草稿；全部成功後由 `finalize-release` 驗證整組資產、補上 `RELEASE-INSTALL.md` 與免安裝分享命令、重新下載再驗一次，才公開。任一 job 失敗時 Release 停在草稿，修正後在 GitHub 重跑失敗的 job 即可。0.5.3 起沒有 RC 的版本預設不能走這條路，只有 `release_assets.py` 的 `NO_RC_WAIVERS` 逐版明列者例外（目前只有 0.5.3）。
- 從 RC 轉正（`promote-rc-assets`）：checkout → setup-python → **產生 Release 內容**（同一步驟）→ 下載並重驗 RC 資產 → 建立 draft Release（`--notes-file "$RUNNER_TEMP/release-notes.md"`）並上傳資產 → 下載驗證 draft → 發布。
- RC（`publish_rc_assets.sh`）：確認 tag → **產生 Release 內容**（暫存檔，不屬資產；`--append-file` 接試裝說明）→ gate 證據驗證與封裝 → `gh release create --prerelease --notes-file`。`RC-INSTALL.md` 仍是資產，內容不變。

資產清單、檔名、`SHA256SUMS`、promote guard 的放行範圍與各 job 的觸發條件不受影響。

## 發布前演練（不碰 GitHub）

```bash
# 正式版：在已收斂的 checkout 上
python3 scripts/rust/release_notes.py --repo . --tag v0.5.2 --out /tmp/notes-0.5.2.md

# RC 預覽（tag 尚未建立時用 --ref HEAD）
python3 scripts/rust/release_notes.py --repo . --tag v0.5.2-rc.1 --ref HEAD \
  --append-file docs/rust-refactor/stage2-rc-install.md --out /tmp/notes-rc1.md
```

結構與行為測試：`tests/test_release_notes.py`（情況表在檔頭）。
