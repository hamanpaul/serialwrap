---
type: feat
scope: stage3
---

交付 Stage 3 N2：同 CLI 的 A 配對包 builder（`scripts/rust/mk_ab_pair.py`）與 A 側身分／清點接線。

builder 輸入已建好的候選 B bundle（daemon 為 rust，stage 為 `rust-2`、`rust-2-dev` 或 `3`）與 HEAD 等於 B 的 `git_revision`、工作樹乾淨的 checkout（`--py-bundle` 傳入已建好的 Stage 1 bundle 根，省略時在 checkout 以既有 `mkbundle.sh --release-bundle --stage 1` 產生），輸出扁平、不含 symlink 的 A 包 bundle 根：`bin/serialwrap`、`bin/serialwrapd` 是 B 的逐位元組複本，Python 部分逐檔移植，manifest 以 Stage 1 manifest 為底只改寫 CLI／launcher 的 SHA256 與 `stage: "ab-pair"` 並新增 `ab_pair`，另寫差異清單 `ab-pair-sw-core-diff.json`／`ab-pair-sw-core.patch`（對 `v0.4.1`）。來源核對全部靜態：`sw_core` 兩份副本與 `serialwrapd.py` 逐檔對 git tree 的 blob，`code_fingerprint` 由 builder 自 git blob 以 `sw_core/version.py` 的同一演算法計算，不匯入任何受檢樹；venv 不得含 re2；輸入端的位元組碼快取一律剝除（不開啟、不複製），staging／產物一律禁止快取與 `.pth`／`sitecustomize`／`usercustomize`／`.pyo`；PyYAML 逐檔對 `RECORD` 且須為釘版 6.0.3；不在輸入樹上啟動任何行程（git 與 mkbundle 除外）。結束碼：0 成功、2 輸入不合法、3 配對不成立、4 環境不合、5 來源或部署樹不符、6 mkbundle 失敗（不產生 `--out`）、1 內部錯誤；除 stdout 最後一行 JSON 外不輸出例外字串。

新增 `tools/stage3/ab_pair_tree.py`：V-1～V-6 單向雜湊鏈（`ab-pair-tree.json`→`ab-pair.json`→`release-manifest.json`，外部錨點為 A/B manifest 凍結的 manifest SHA，`SHA256SUMS` 為衍生檔）與標準函式庫樹雜湊（含 symlink 目標）的唯一實作，builder 與 adapter 共用。contract-blackbox adapter 在 baseline 側設 `SW_STAGE3_DAEMON_PAIR_MANIFEST`（candidate 側明確移除），並對宣告為 `ab-pair` 的 A 側在啟動前與全部案例結束後各清點一次（不符整側 INFRA，說明只含受控字串）。slice21 `check_artifact_identity` 新增 keyword-only `proc_root`，設了該環境變數時改驗 A 配對包的 runtime（`/proc/<pid>/exe` 與其 SHA256、`cmdline` 對 manifest entry）；未設時行為與先前逐位元組相同。A/B manifest 載入新增縱深檢查：A 側不得帶退役標記或自稱 stage 3。plan 的整合契約 3 與 OD-113 移植驗收註明 builder、錨點來源規則與信任邊界。

SPEC-GAP：真實 A 包的 doctor 動態 pairing 測試（`tests/test_stage3_ab_pair_runtime.py`）需要真實候選 B 與 checkout，本機未提供時 skip，待 T6 彩排環境以 `SW_AB_PAIR_REAL_*` 實跑；Stage 3 形狀候選 B 的互通測試（U-26）依設計由 T16-a 與本項後合併的一方補；Windows 版隨 5B-4。
