> 審查者：codex gpt-6-astra（擁有者 2026-11-08 指定；12-11 起 Opus 實作項目固定由 astra 審查）

## A 前輪 finding 核對

無。

## B 新發現

審查範圍：`96ffcecc..f8300ed9`，共 8 個提交，已逐一核對；沒有 merge commit。審查前後工作樹皆乾淨，未修改檔案。

| 清單 | 結果 |
|---|---|
| 0．登記範圍 | 依裁決排除，待登記清單列於下節。 |
| 1．P3 身分盤點 | 已核對 Rust／Python 多開偵測、daemon stop、監管、doctor、配對／安裝驗證、Stage 3 分類與殘留掃描。正式路徑分別依 argv、RPC pid、檔案雜湊或修正後的啟動檔判定；未確認新增的誤認或漏認情境。source-build 的啟動檔限制目前未由登記案例觸發，不列 finding。 |
| 2．P4 安裝失敗路徑 | 下載、雜湊及解壓失敗均在 setup 前退出，由 EXIT trap 清理暫存；xz 雜湊錯誤不退回 gzip。相關測試及舊版安裝器相容測試通過。 |
| 3．P6 雙向相容 | 已對照新舊 setup 驗證程式，並核對綁定 `f8300ed9` 的 [P6 log](/tmp/sw.0WlhLl/logs/acc2-p6.log) 與執行腳本：包含新版回滾至 0.5.2、0.5.2 CLI 再切至新版，以及舊安裝器再升級。這是經核對的既有證據，本輪未重跑；0.4.1 路徑仍未驗證。 |
| 4．四條發布路徑 | tag、RC、RC 升正式版均納入 gzip／xz 與雜湊；Windows 補傳保留 Linux 列，已列出的 xz 缺檔會失敗，舊版無 xz 列仍可處理。未發現資產白名單與雜湊清單新增不一致。 |
| 5．必要驗證 | 下列命令全部經同一個 `heavy-slot serialwrap-v053 nice -n 10` 依序實跑；644 項通過，沒有失敗或 skip。 |

執行環境設定：

```bash
export PYTHONDONTWRITEBYTECODE=1
export CARGO_TARGET_DIR=~/.cache/serialwrap-cargo/solrev-v053-v053-slim-bundle-target
export CARGO_INCREMENTAL=0 CARGO_BUILD_JOBS=6
```

已從 PATH 排除 `/mnt/*`。實際 pytest 命令：

```bash
python3 -B -m pytest -q -p no:cacheprovider \
  tests/test_v053_slim_bundle.py tests/test_install_sh.py \
  tests/test_rust_mkbundle.py tests/test_stage0_release_manifest.py \
  tests/test_release_rc_workflow.py tests/test_release_symbols.py \
  tests/test_docker_upgrade.py tests/test_stage3_ab_pair_builder.py \
  tests/test_stage3_daemon_identity.py tests/test_stage3_release_check_posix.py \
  --deselect tests/test_docker_upgrade.py::test_docker_upgrade_0_3_2_to_0_4_0 \
  --deselect tests/test_docker_upgrade.py::test_docker_install_sh_upgrade_from_0_3_2
```

最後一行：`627 passed, 2 deselected in 206.40s (0:03:26)`。

```bash
python3 -B -m pytest -q -p no:cacheprovider -m memory_only tests/test_release_workflow.py
```

最後一行：`17 passed, 47 deselected in 1.16s`。排除項包含禁止執行的非純文字節點。

```bash
cargo check --locked --target x86_64-pc-windows-gnu --workspace --all-features
```

最後一行：``Finished `dev` profile [unoptimized + debuginfo] target(s) in 9.18s``。本輪 `crates/` diff 為空，沒有另跑 crate 測試；cross-check 不代表 Windows 原生執行驗證。

```bash
python3 -B -m policy_check --repo .
```

結果：`pass: 25 / fail: 0 / warn: 2`；最後一行：`133 code(s) across 2 namespace(s) documented.`  
兩項 warning 為 R-19、R-22。此次為非 PR 情境，未驗證 PR 標題、內文與分支門檻。

**NO FINDINGS**

## 既有碼待辦（不計入結論）

依裁決由編排者統一登記：

- `test_v053_slim_bundle.py` 全檔：19 個測試函式，含參數化共 26 項。
- `test_install_sh.py`：8 個 `test_v053_*`。
- `test_release_rc_workflow.py`：5 個 `test_v053_*`。
- `test_release_workflow.py`：2 個 `test_v053_*`。
- `test_rust_mkbundle.py`：3 個 `test_v053_*`。
- `test_stage3_ab_pair_builder.py`：1 個 `test_v053_*`。
- `test_stage3_release_check_posix.py`：2 個 `test_v053_*`。

## 對裁決的異議（不計入結論）

無。

結論：可放行