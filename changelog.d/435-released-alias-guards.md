---
type: fix
scope: session
---

補齊 issue 435 的 RELEASED 別名搬移保護：首掃無法認板時，舊列同 COM 的新 YAML target 不因舊名稱晚出現而自動開埠；已知多板共名時即使字串相等也不搬移。明確收回前以最新掃描核對列內原路徑與 target，無法確認同板則維持釋出、回既有 DEVICE_NOT_PRESENT，避免換插槽後開到另一塊板。裝置表依 released 列的 sid 辨認真正擁有者，其他 binding 不得冒充。提前掃描的 console 診斷延至原有成功啟動階段輸出，保留既有啟動錯誤 stderr。不新增相依、錯誤碼或 state.json 欄位。
