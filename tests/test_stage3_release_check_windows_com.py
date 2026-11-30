# tests/test_stage3_release_check_windows_com.py
"""P9-T4 WindowsProbe 在真實 COM pair 上的獨占開啟實測（BO-P9-15）。

本檔標 windows_native／process_rpc／windows_com：
- POSIX 上 conftest 會 skip；Windows 上未設 `SW_TEST_COM_PAIR` 時 conftest 也會 skip 並記 CAPABILITY_SKIP
  （證據不足，非 PASS）。hosted CI 沒有 COM pair，只有 a250113 在原生環境接上真 COM pair 時才會實跑。
- `SW_TEST_COM_PAIR` 已設定但格式錯誤時一律 FAIL，不得 skip，避免設定錯誤被當成「證據不足」。
- 子程序以 share=0 獨占開啟 COMa（模擬 A 側 daemon）；父程序的 device_exclusive_open 應看到 ERROR_ACCESS_DENIED。
"""
from __future__ import annotations

import dataclasses
import importlib
import os
import re
import subprocess
import sys
import threading
import time
from typing import Any

import pytest

pytestmark = [pytest.mark.windows_native, pytest.mark.process_rpc, pytest.mark.windows_com]

COM_HOLDER = r"""
import ctypes, sys, time
from ctypes import wintypes
k = ctypes.WinDLL("kernel32", use_last_error=True)
k.CreateFileW.restype = wintypes.HANDLE
k.CreateFileW.argtypes = [wintypes.LPCWSTR, wintypes.DWORD, wintypes.DWORD, ctypes.c_void_p, wintypes.DWORD, wintypes.DWORD, wintypes.HANDLE]
h = k.CreateFileW(sys.argv[1], 0xC0000000, 0, None, 3, 0, None)
if h in (None, 0, ctypes.c_void_p(-1).value):
    sys.exit(3)
print("opened", flush=True)
time.sleep(30)
"""


def _rc() -> Any:
    return importlib.import_module("tools.stage3.release_check")


def _com_pair() -> tuple[str, str]:
    raw = os.environ.get("SW_TEST_COM_PAIR", "")
    match = re.fullmatch(r"(COM[1-9][0-9]*):(COM[1-9][0-9]*)", raw.strip(), re.IGNORECASE)
    if match is None:
        pytest.fail(f"SW_TEST_COM_PAIR 格式錯誤（應為 COMa:COMb）：{raw!r}")
    return match.group(1), match.group(2)


def _hold(com: str) -> subprocess.Popen[str]:
    child = subprocess.Popen([sys.executable, "-c", COM_HOLDER, "\\\\.\\" + com], stdout=subprocess.PIPE, text=True)
    line = child.stdout.readline().strip()
    if line != "opened":
        child.kill()
        child.wait()
        pytest.fail(f"子程序無法獨占開啟 {com}（rc={child.returncode}）")
    return child


def test_windows_com_exclusive():
    com_a, _com_b = _com_pair()
    probe = _rc().WindowsProbe()
    child = _hold(com_a)
    try:
        assert probe.device_exclusive_open(com_a) is False
    finally:
        child.kill()
        child.wait()
    assert probe.device_exclusive_open(com_a) is True


def test_windows_com_release_via_verify_released():
    """真實 WindowsProbe 串起輪詢與 COM probe：持有時 held，持有者結束後在 timeout 內變成 released。"""
    com_a, _com_b = _com_pair()
    rc = _rc()
    spec_cls = importlib.import_module("tools.stage3.ab_manifest").ReleaseSpec
    spec = spec_cls(timeout_s=10.0, poll_s=0.2, endpoints=(), device_paths=(com_a,), lock_paths=(),
                    device_open_probe=True, accept_unreadable_holders=False)
    child = _hold(com_a)
    try:
        snap = rc.PreStopSnapshot(None, (), ("C:\\no-such-daemon\\serialwrapd.exe",), (), (com_a,), (), 0.0)
        held = rc.verify_released(snap, dataclasses.replace(spec, timeout_s=0.5), probe=rc.WindowsProbe())
        assert [(c.target, c.status) for c in held.checks if c.name == "device_exclusive"] == [(com_a, "held")]

        def kill_soon() -> None:
            time.sleep(0.5)
            child.kill()
            child.wait()

        killer = threading.Thread(target=kill_soon)
        killer.start()
        result = rc.verify_released(snap, spec, probe=rc.WindowsProbe())
        killer.join()
        assert result.released is True, [(c.name, c.target, c.status, c.detail) for c in result.checks]
    finally:
        if child.poll() is None:
            child.kill()
            child.wait()
