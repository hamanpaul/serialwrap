"""量測參數（純資料）：完整設定、最短設定與 25 分鐘閒置時長。

放在獨立模組，讓判定邏輯（judge）能核對每筆資料記錄的參數與其 profile 是否相符，又不必 import 命令列。
"""
from __future__ import annotations

from typing import Any

PARAMS_FULL: dict[str, Any] = {
    "idle_duration": 60, "idle_warmup": 15, "rpc_samples": 1000, "list_samples": 100, "status_samples": 6,
    "status_interval": 5.0, "cli_samples": 20, "cmd_samples": 100, "cmd16k_n": 30, "echo_samples": 200,
    "rx_seconds": 30, "rx_full_mb": 20, "rx_bigout_mb": 4, "wal_mib": 63, "wal_samples": 15, "startup_reps": 5,
    "mgmt_reps": 4, "memory_cmds": 1000, "capture_n": 5, "capture_mb": 10, "restart_flood_mb": 25,
    "mixed_duration": 300, "settle_s": 5,
}
PARAMS_QUICK: dict[str, Any] = {
    "idle_duration": 10, "idle_warmup": 5, "rpc_samples": 200, "list_samples": 30, "status_samples": 2,
    "status_interval": 5.0, "cli_samples": 5, "cmd_samples": 20, "cmd16k_n": 6, "echo_samples": 40,
    "rx_seconds": 5, "rx_full_mb": 2, "rx_bigout_mb": 1, "wal_mib": 8, "wal_samples": 5, "startup_reps": 2,
    "mgmt_reps": 1, "memory_cmds": 50, "capture_n": 2, "capture_mb": 2, "restart_flood_mb": 4,
    "mixed_duration": 30, "settle_s": 2,
}
LONG_IDLE_S = 1500
