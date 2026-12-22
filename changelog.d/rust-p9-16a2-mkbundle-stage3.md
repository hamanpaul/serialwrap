---
type: feat
scope: stage3
---

Stage 3 T16-a2：`scripts/rust/mkbundle.sh --stage 3` 建出 Python daemon 已退役形狀的候選 B（`--dev` 與 `--release-bundle` 都支援），Stage 1／2 的建包與 stdout（成功時只輸出絕對目錄）逐位元組不變。

- Stage 3 版本根只有 `bin/serialwrap`、`bin/serialwrapd`、`assets/skill/SKILL.md`、`assets/skill/SKILL_WINDOWS.md`、`assets/profiles/**`、`release-manifest.json` 與 `SHA256SUMS`，沒有 `py/`、不建 venv。資產與監管雜湊以主機 `python3 -I -B` 匯入 repo 內的 `sw_core.release_manifest` 計算，演算法與輸入檔和 Stage 1／2 相同，所以 `contract_revision`、`target`、`components.assets`、`components.supervisor` 與 A 配對包逐值相等。
- manifest 為 `stage:"3"`、帶 `retirement:{"python_daemon":"removed"}`，`components.daemon` 只有 Rust launcher 與 `code_fingerprint`，沒有 `python_cli_delegate`，產出後以 release manifest schema 驗證。`--dev` 建置另帶 `dev_build: true`（T3 拒收當候選 B），`--release-bundle` 建置不帶這個鍵。`--stage 3` 與 `--delegate-sentinel`、`--with-com0com`、`--with-com0com-fixture` 互斥（正式 Windows 包由 `mkbundle-windows.ps1` 附 com0com，不受影響），Windows target 沿用既有拒絕。
- 新增 `--plan-only`：呼叫 `python3 -m tools.stage3 retirement bundle-plan`，向 stdout 輸出 bundle_plan 規則表的 JSON 後結束；不呼叫 cargo，也不建立或清除 `--out`，可搭配任何 `--stage`。一般建包（含 `--release-bundle --stage 1|2`）也在 cargo、Git 工作樹檢查與 `--out` 寫入之前先依同一張規則表守門，不合法組合以同樣的結束碼拒絕、不寫 `--out`；規劃 JSON 丟棄，成功時 stdout 仍只有絕對目錄。
- 新增 `tools/stage3/retirement.py`（`MANIFEST_MARKER`、`load_retirement`、`bundle_plan`）與 `tools/stage3/__main__.py`（`retirement bundle-plan`、`retirement pre-rc-context`）。「1A～2.4、retired、非 dev」回 `HARNESS_RETIREMENT_INCONSISTENT`（exit 2）；錯誤輸出只含受控文字。
- 預發佈 context 工具 `retirement pre-rc-context`：依 Stage 3 B 寫出 `candidate_context.load_run_context_bytes` 接受的七欄位檔，讓 B 經正式 loader 與 L1.5 adapter 跑通，不需記憶體注入。B 不是退役形狀、manifest 帶 `dev_build`（dev 建置）、manifest 不符合 release manifest schema（例如 daemon 仍帶 `entry`／`runtime`／`package`）、`SHA256SUMS` 與實際檔案不符或 `run_id` 格式不合時 exit 2 且不寫檔。**這份檔不寫入證據索引，不得作為出口證據。**

不含 Windows Stage 3 建包與 archive 打包（T16-b）。
