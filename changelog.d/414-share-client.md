---
type: feat
scope: share
---
新增 WSL／Linux 的臨時分享 bench：以私有 pipe 啟動獨立連線 helper，支援 stdin 隱藏輸入、Unix socket 代理、benches 狀態、明確中斷、同一分享續連及 submit 結果未知保護。TLS／WebSocket 維持在 helper，固定 bench 的連線流程維持原狀。
