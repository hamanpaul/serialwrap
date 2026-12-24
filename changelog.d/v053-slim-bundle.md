---
type: perf
scope: release
---

Linux 安裝包瘦身：`py/` 不再內附直譯器複本與 pip，Linux release 另發 `.tar.xz`。

- **啟動檔**：`py/bin/python3` 改為內容固定的 bash 啟動檔（`#!/bin/bash -p`），以 `exec -a` 執行主機的 `/usr/bin/python3.12`，與 0.5.2 venv 綁定的直譯器相同。`sys.prefix`、`sys.executable`、`-I -B`、PyYAML（含 C 擴充）、結束碼與 SIGTERM／SIGINT 行為與 0.5.2 相同。主機沒有 `/usr/bin/python3.12` 時，stderr 印一行說明（`sudo apt install python3.12`）並以 127 結束。可觀察差異：daemon 等 Python 行程的 `/proc/<pid>/exe` 變成 `/usr/bin/python3.12`，argv[0] 仍是 bundle 內的 `py/bin/python3`。
- **`py/` 內容**：不含 pip、`python`／`python3.12` 複本、`activate` 腳本、`include/`、`lib64` 與 `__pycache__`；兩份 `sw_core` 保留。`py/` 改由 `scripts/rust/bundle_python_runtime.py` 組出，`pyvenv.cfg` 固定五個鍵且不含建置路徑。
- **身分核對**：Stage 3 的 daemon 身分核對、`release_check` 的殘留行程掃描與部署檢查認得啟動檔：argv[0] 須解析到本安裝的啟動檔，且行程 image 為主機直譯器，才判為本安裝的 daemon；主機上其他 `python3.12` 行程不再被當成本安裝的 daemon。0.5.2 複本的核對規則不變。
- **xz 發布**：Linux 同時發布內容逐檔相同的 `.tar.xz` 與 `.tar.gz`，兩者都列入 `SHA256SUMS`；tag、RC、升級正式版與補傳四條發布路徑都帶上 xz。`install.sh` 主機有 `xz` 時取 `.tar.xz`，沒有時取 `.tar.gz`，兩者都核對 `SHA256SUMS`；雜湊不符時直接失敗，不退回 gzip。0.5.2 以前的 `install.sh` 照舊取 `.tar.gz`。`install.sh --bundle` 接受 `.tar.xz`。
- **可重現**：Linux 壓縮檔由 `release_assets.py package-linux-bundle` 產生（PAX、條目排序、uid／gid 0、mtime 取 manifest `created_at`）；manifest 的 `created_at` 改為 HEAD 提交時間，同一組執行檔組兩次包內容與雜湊相同。Windows manifest 同樣改用提交時間；Windows zip（tag 路徑的 `mkbundle_windows.py zip` 與 RC 路徑的重新封裝）的條目時間改取 manifest `created_at`，不受檔案時間影響。
- Windows zip 根 `bin\` 的 exe 複本仍保留：`p7_gate_report`、`smoke-windows-bundle.ps1`、`release_assets.py` 與 `mkbundle-windows.ps1` 都會讀取它。
