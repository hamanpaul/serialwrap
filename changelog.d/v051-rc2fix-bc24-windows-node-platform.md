---
type: fix
scope: contracts
---
`contracts/coverage_map.yaml` 的 `bc:BC-24` 移除 `#[cfg(windows)]` 節點 `cargo:sw-pal::process_ctl::spawn_daemon_detached_standard_handles_are_isolated`（rc.2 Linux gate 探路中 Slice 2.4 contract-coverage 因此對 `bc:BC-24` 判 `nodeid not collected`，exit 1）。

這個節點只在 Windows 編譯，`coverage_map` 目前無法對單一節點標平台，留在 BC-24 會讓 Linux 契約覆蓋必然判缺。它的必過證據沒有放寬：`tests/acceptance/l1_required.lock.json` 的 `s21_core`、`p7_gate:win-test-sh-non-com`、`s22_gate:win_test` 三個 Windows 集合仍要求它通過。0.5.2 待辦：`contract_coverage.py` 支援單一節點的平台限定後，把引用加回 BC-24。不改 `contract_coverage.py`、不改任何測試與 nodeid；`contract_revision` 因 `contracts/` 內容變動而前進（見 commit 訊息）。依 OD-112 的編排者裁決（rulings v051 2026-12-09，BC-24 Windows 專屬節點），擁有者可推翻。
