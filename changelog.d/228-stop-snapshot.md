---
type: fix
scope: stop
---

停止診斷以末次 stat 同時核對行程世代與終止狀態，避免把已停止的行程回報為 D state；system unit 支援根目錄與多層 slice，仍排除其他 service、scope 與 user manager。假 proc 回歸注入固定使用者身分，跨平台不依賴主機 UID，停止步驟、產品等待期限與結束碼維持原狀（issue 228）。
