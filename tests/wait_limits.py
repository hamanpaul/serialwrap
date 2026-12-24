"""測試端的等待上限（v053 裁決「測試的決定性」第 1、2 點）。

測試只等明確事件；實時上限只當安全網，正常路徑不會走到。忙碌的主機（hosted Windows）上，
另一條執行緒一兩秒內排不到是常態，短上限會把它誤判成產品錯誤。

新增短等待前先看 ``test_wait_limits_guard.py``：解析得到 3 秒以下的等待必須登記理由。
"""
from __future__ import annotations

import threading
import time
from collections.abc import Callable

#: 外層等待：測試主執行緒等另一條執行緒做到某一步。事件一到就返回。
EVENT_WAIT_S = 30.0

#: 內層閘門：假物件或 worker 扣住不放、等主測試放行。必須大於扣住期間所有外層等待的總和，
#: 否則內層先逾時，流程改走另一條路而測試仍可能是綠的。
GATE_HOLD_S = 300.0


def join_or_fail(thread: threading.Thread, timeout: float = EVENT_WAIT_S) -> None:
    """等執行緒結束；超過安全網仍存活就讓測試失敗，不得悄悄放過卡住的執行緒。"""
    thread.join(timeout)
    if thread.is_alive():
        raise AssertionError(f"執行緒 {thread.name} 超過 {timeout} 秒仍未結束")


def join_reprobe_or_fail(manager: object, timeout: float = EVENT_WAIT_S) -> None:
    """``join_reprobe_workers`` 逾時後不回報；這裡補上存活檢查。"""
    manager.join_reprobe_workers(timeout)  # type: ignore[attr-defined]
    alive = [thread.name for thread in manager._reprobe_workers if thread.is_alive()]  # type: ignore[attr-defined]
    if alive:
        raise AssertionError(f"readiness probe worker 超過 {timeout} 秒仍未結束：{alive}")


def wait_until(predicate: Callable[[], object], timeout: float = EVENT_WAIT_S, interval: float = 0.01) -> bool:
    """輪詢到 ``predicate()`` 為真就回 ``True``；超過安全網回 ``False``，由呼叫端斷言。"""
    deadline = time.monotonic() + timeout
    while True:
        if predicate():
            return True
        if time.monotonic() >= deadline:
            return False
        time.sleep(interval)
