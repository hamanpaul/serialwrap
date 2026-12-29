#!/bin/bash
# 測試 image 專用：等同 `serialwrap setup` 物化的 serialwrap-minicom，指向受測的 CLI 與它附帶的 router。
set -euo pipefail
export SERIALWRAP_BIN="${SERIALWRAP_CLI_EXE:-/usr/local/bin/serialwrap}"
export SERIALWRAP_AUTO_START_DAEMON="${SERIALWRAP_AUTO_START_DAEMON:-0}"
router=/opt/serialwrap/sw_core/assets/tools/minicom_router.sh
if [[ -n "${SW_BUNDLE:-}" ]]; then
    candidates=("$SW_BUNDLE"/versions/*/py/sw_core/assets/tools/minicom_router.sh)
    if ((${#candidates[@]} != 1)) || [[ ! -f "${candidates[0]}" ]]; then
        echo "安裝包內找不到唯一的 minicom_router.sh：$SW_BUNDLE" >&2
        exit 1
    fi
    router="${candidates[0]}"
fi
exec bash "$router" "$@"
