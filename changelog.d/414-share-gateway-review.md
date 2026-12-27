---
type: security
scope: share
---

修正 issue 414 helper 在 READY 查詢跨越八小時期限後的派送、陣列參數與完整連線碼誤入私有 daemon 的路徑；恢復 provider 握手秘密觀測。已認證連線可閒置，接受正常 CLI 的預設 agent source，依 JSON 編碼大小截斷輸出，並依證據區分確定拒絕與結果未知。契約測試明確使用 UTF-8。
