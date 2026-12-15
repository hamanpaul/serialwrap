---
type: feat
scope: ci
---

新增 Thala `cargo-test` gate `cargo-unit`（`.thala/gates/cargo-unit.json`，`revision` 1）：非必要（`ship_required: false`），只有改 Rust 的 claim 在 spec 中引用它時才會執行；擁有者 2026-12-15 裁定「Rust 項目的 spec 列入」。`how_to_execute` 為 `cargo test --locked --all-features --no-fail-fast --tests`（`--all-features` 提供 `test-fakes`，`--tests` 因 `sw-com0com-helper` 只有 bin target 而不用 `--lib`；範圍不寫 `-p`／`--workspace`，由執行器的 `scope=changed-crates` 決定，有任何改動落在 `crates/<crate>/` 之外即退回全 workspace），`--` 之後以 `--skip` 跳過 6 個在 Thala 容器內一定或可能失敗的測試（`handoff_then_successor_never_double_held`、`default_cli_update_scope_cannot_bypass_foreign_daemon`、`uds_mode_0660_baseline`、`resolve_tcp_gai_matches_python`、`tcp_refused_and_gai_and_timeout0_match_python`、`non_root_holder_scan_permission_does_not_block_open`；原因為需要 CI 先建好的 bundle、需要可 chgrp 的附加群組、結果取決於外部 DNS、容器內實測失敗等，PR CI 與 Linux 主機仍會執行）；`required_environment` 另設 `SW_TEST_PYTHON` 指向容器內含 `jsonschema` 的虛擬環境。容器內 cargo 強制離線，改動 `Cargo.lock` 後需先更新 Thala 的 image 才能跑這個 gate。說明與本機重現見 `docs/thala-gate.md` 的 `cargo-unit` 一節。

契約測試 `tests/test_thala_cargo_gate.py`（`memory_only`，只讀檔、不啟動子行程）鎖住：定義檔各欄位與 `required_environment` 逐行內容；建置參數恰為上列四項且不得含 `-p`／`--workspace`／`--lib`；`--` 之後只有成對的 `--skip <名稱>`，名稱集合必須恰好等於測試檔內的具名對照表（名稱 → 原因）；每個 skip 名稱在 `crates/**/*.rs` 中函式名包含該字串的 `fn` 定義恰好一個且帶 `#[test]`（libtest 的 `--skip` 是子字串比對，這同時防止改名後 skip 悄悄失效與誤 skip 到其他測試）；文件的 `cargo-unit` 一節必須列出每個 skip 名稱與原因。比對函式各有反例自測（對照表多／少一個名稱、改名、子字串撞名、缺 `#[test]`、環境多／少一行等）。

不動 `sw_core/`、`crates/`、`.github/workflows/`、`tools/`、`.thala/gates/pytest-memory.json` 與 `pytest_memory/`，也不改外部可觀察行為。
