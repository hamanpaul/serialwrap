---
type: fix
scope: daemon
---
- 重讀新增 target 與 alias 指派共用操作鎖，避免並行請求覆寫 YAML owner；fallback 同名重物化保留有效自動 alias 與離線指派，bridge 提交前再遇重讀時撤回暫定偵測並依最新世代重試（issue 182）。
