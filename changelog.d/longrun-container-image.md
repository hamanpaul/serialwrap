---
type: fix
scope: test
---
容器長跑可直接測正式安裝包：`scripts/docker/run-longrun.sh` 新增 `--bundle DIR`；測試 image 內建與主機 UID 相同的帳號、`/usr/bin/python3.12` 與 `serialwrap-minicom`，minicom 不再因缺帳號或缺包裝程式而反覆退出。長跑用假板的 log 間隔改為 5 秒，避免一次命令逾時就讓長跑失去負載。
