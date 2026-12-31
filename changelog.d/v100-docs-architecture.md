---
type: docs
scope: architecture
---
架構文件改為 1.0.0 現況：`CLAUDE.md` 與 `docs/serialwrap-spec.md` 的元件、資料流與路徑改指 Rust 實作，並補上 alias 指派優先序、`SERIALWRAP_SOCKET_GROUP` 與 `supervision-mode set` 的說明；架構總覽與 13 個功能頁全部依 1.0.0 原始碼重新核對並釘在同一個 revision，安裝頁加入 `install.sh` 與自動移除舊 pipx 版。
規格書依程式更正：掃描來源包含 by-path、動態 session 不套用 `defaults.log_dir`、WAL 如何記錄密碼與哪些輸入仍會被記錄、檔案傳輸的預設 chunk（512 bytes）與所需工具、自動偵測沿用同一個 handle 且會記住結果；「程式碼指紋」一節由重複的 8.7 改為 8.8。
