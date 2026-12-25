---
type: fix
scope: tests
---

容器 TestPilot 測試台第四輪收尾（issue 431、432）：

- 候選 manifest 缺少或格式不符的 `components.assets.profiles_sha256`（須為 64 碼小寫十六進位）在 `verify-bundle`、`measure-profiles`、容器分片、`rm-topo` 與彙整入口一律 `FAIL`；逐拓樸與逐分片核對時預期值為空也不再略過。
- `p1-con-busy` 不再自行解析 WAL 與該板 prompt 規則：human 送出一行後只反覆呼叫 `session interactive-open`，依 daemon 回覆判定（`SESSION_INTERACTIVE_BUSY` 通過、`SESSION_BUSY` 且原因為 `human_line_in_flight` 或未附原因則於 30 秒單一截止時間內每 0.2 秒再問、`ok:true` 失敗並收回 lease、其他回覆失敗並附原文）；移除 `_wait_human_line_complete`、`_profile_prompt_matcher` 與相關測試。
- `scripts/docker/run-testpilot.sh` 輸出目錄改為最小權限（UID 1000 為 0700，其他 UID 以 ACL 只授權 UID 1000，不再 0777），並移除沒有讀者的 `plan.json`。
- `p1-con-busy` 對 `SESSION_INTERACTIVE_BUSY` 在判 PASS 前再核對同一個 30 秒截止時間；回覆逾期才處理到時判 `FAIL`（保留原始回覆）。
- `run-testpilot.sh` 只在會掛載 `/out` 的容器分片才要求 UID 1000 寫入權（ACL）；純 `rm-topo` 不再因 `setfacl` 失敗而拒跑，新建輸出目錄一律從 0700 建立。
