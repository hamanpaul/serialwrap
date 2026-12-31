---
type: feat
scope: stage3
---
發布流程依 `packaging/python_daemon_retirement.json` 的 `retired` 選擇安裝包形狀：`false`（現況）仍為 Stage 2；`true` 時 Linux 與 Windows 都建出不含 Python daemon 與 Python runtime 的 Stage 3 包，資產驗證只接受與該開關相符的一種。`mkbundle-windows.ps1` 新增 `-Stage 3`，並在退役後拒絕建出舊形狀的正式包。
`mkbundle.sh --stage 3` 的 manifest 補上 `components.daemon.state_schema`，由 0.5.x 升級不再被 `state_schema_incompatible` 拒絕。
`install.sh` 改依實際取得的包決定是否需要 `/usr/bin/python3.12`：0.5.x 以前仍在下載前檢查；之後的版本只有明確標記不含 Python daemon 的包可免，其餘一律在執行 setup 前停止且不改動任何東西。
`install.sh` 安裝不含 Python daemon 的版本成功後，會自動移除舊的 pipx `serialwrap` 安裝（只有這一個套件）；入口未指向新版本、舊安裝仍在使用中或無法確認目錄內容時保留並說明原因，移除後會確認並在必要時還原 `~/.local/bin` 入口。安裝 0.5.x 以前的版本維持只提示。
`retired: true` 時正式版發布流程不再建置 Python wheel 與 `serialwrap.exe`／`serialwrapd.exe` 兩個 PyInstaller 執行檔，且驗證通過後停在草稿，由擁有者核准後手動公開；`false` 時照舊。
