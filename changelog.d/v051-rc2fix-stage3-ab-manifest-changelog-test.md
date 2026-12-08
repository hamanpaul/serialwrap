---
type: fix
scope: tests
---
`tests/test_stage3_ab_manifest.py::test_stage3_t3_changelog_has_only_current_optional_base_behavior` 不再無條件讀取 `changelog.d/rust-p9-03-ab-manifest.md`：發版時 `python3 -m policy_check.changelog collate` 會刪除該 fragment 並收斂進 `CHANGELOG.md`，原測試在合回 main 後必紅。改成 fragment 存在就讀它；不存在時改以第一句錨定 `CHANGELOG.md` 內已收斂的對應 bullet，做同樣的關鍵內容斷言（`base_revision` 是選用、不得出現「要求可信 base revision」；找不到條目或關鍵內容不符都會失敗，不是無條件通過）。節點名稱不變，不新增、改名或移除任何 nodeid。
