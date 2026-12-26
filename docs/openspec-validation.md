# OpenSpec 開發驗證

本專案的 OpenSpec 規格以 1.4.1、1.15.0 與 2.4.2 為支援目標。使用各版本的 CLI 分別執行嚴格驗證；以下指令使用暫存目錄保存 npm 快取，不需全域安裝或升級本機 OpenSpec：

```bash
TMPDIR="$(mktemp -d /tmp/sw.XXXXXX)"
printf '暫存目錄：%s\n' "$TMPDIR"
export TMPDIR npm_config_cache="$TMPDIR/npm"
npx --yes @fission-ai/openspec@1.4.1 validate --all --strict
npx --yes @fission-ai/openspec@1.15.0 validate --all --strict
npx --yes @fission-ai/openspec@2.4.2 validate --all --strict
```

確認不再需要時，可刪除上述命令印出並自行記錄的暫存目錄。三個版本都必須沒有失敗；個別版本通過不能代表其他版本通過。

## 建議檢視的封存候選

- `daemon-device-identity-hardening`：任務清單均已勾選，建議確認與現行規格一致後再封存。
- `attach-boot-auto-reprobe`：仍有真機驗證未勾選；待擁有者確認後再評估封存。
- `minicom-console-lifecycle-robustness`、`revert-minicom-capture-default`：仍有未勾選任務，需先確認實際交付與驗收狀態，暫不建議直接封存。

此清單只供檢視，沒有執行封存。
