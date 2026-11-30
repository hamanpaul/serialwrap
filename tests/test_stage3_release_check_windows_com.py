# tests/test_stage3_release_check_windows_com.py
"""P9-T4 WindowsProbe 在真實 COM pair 上的獨占開啟實測（BO-P9-15）。

格式檢查位於 `TestComPairFormat`，標 core_portable／memory_only，只用替身，Linux 上也會執行且不開 COM。
真 COM 獨占測試位於 `TestRealComPair`，標 windows_native／process_rpc／windows_com。POSIX 上 conftest 會 skip；
Windows 上 `SW_TEST_COM_PAIR` 未設定或為空字串時，conftest 視同未設定並 skip，記為證據不足；非空但格式錯誤時 FAIL。
hosted CI 沒有 COM pair，只有 a250113 在原生環境接上真 COM pair 時才會實跑。子程序以 share=0 獨占開啟 COMa
（模擬 A 側 daemon）；父程序的 device_exclusive_open 應看到 ERROR_ACCESS_DENIED。
pair 身分（兩端確實互連）是受信任的驗收前置條件，由 `SW_TEST_COM_PAIR` 的佈建者與 BO-P9-01 transport 映射負責；本檔不做資料交換驗證。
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


def _query_dos_device(name: str) -> bool:
    import ctypes
    from ctypes import wintypes

    kernel32 = ctypes.WinDLL("kernel32", use_last_error=True)
    query = kernel32.QueryDosDeviceW
    query.argtypes = [wintypes.LPCWSTR, wintypes.LPWSTR, wintypes.DWORD]
    query.restype = wintypes.DWORD
    target = ctypes.create_unicode_buffer(32768)
    return bool(query(name, target, len(target)))


def _com_pair() -> tuple[str, str]:
    raw = os.environ.get("SW_TEST_COM_PAIR", "")
    match = re.fullmatch(r"(COM[1-9][0-9]*):(COM[1-9][0-9]*)", raw.strip(), re.IGNORECASE)
    if match is None:
        pytest.fail(f"SW_TEST_COM_PAIR 格式錯誤（應為 COMa:COMb）：{raw!r}")
    pair = (match.group(1), match.group(2))
    if pair[0].casefold() == pair[1].casefold():
        pytest.fail(f"SW_TEST_COM_PAIR 兩端必須不同：{raw!r}")
    missing = [name for name in pair if not _query_dos_device(name.upper())]
    if missing:
        pytest.fail(f"SW_TEST_COM_PAIR 埠不存在：{', '.join(missing)}")
    return pair


class TestComPairFormat:
    pytestmark = [pytest.mark.core_portable, pytest.mark.memory_only]

    def test_rejects_same_port(self, monkeypatch: pytest.MonkeyPatch):
        monkeypatch.setenv("SW_TEST_COM_PAIR", "COM7:com7")
        monkeypatch.setattr(sys.modules[__name__], "_query_dos_device", lambda _name: True)
        with pytest.raises(pytest.fail.Exception, match="必須不同"):
            _com_pair()

    def test_rejects_missing_port(self, monkeypatch: pytest.MonkeyPatch):
        queried: list[str] = []

        def query(name: str) -> bool:
            queried.append(name)
            return name == "COM7"

        monkeypatch.setenv("SW_TEST_COM_PAIR", "COM7:COM8")
        monkeypatch.setattr(sys.modules[__name__], "_query_dos_device", query)
        with pytest.raises(pytest.fail.Exception, match="不存在"):
            _com_pair()
        assert queried == ["COM7", "COM8"]

    @pytest.mark.parametrize("raw", ["COM7:", ":COM8", "COM0:COM1"], ids=["missing-right", "missing-left", "zero-port"])
    def test_rejects_malformed_nonempty_pair(self, raw: str, monkeypatch: pytest.MonkeyPatch):
        monkeypatch.setenv("SW_TEST_COM_PAIR", raw)

        def unexpected_query(_name: str) -> bool:
            pytest.fail("格式錯誤的 pair 不得呼叫 QueryDosDeviceW")

        monkeypatch.setattr(sys.modules[__name__], "_query_dos_device", unexpected_query)
        with pytest.raises(pytest.fail.Exception, match="格式錯誤"):
            _com_pair()

def _hold(com: str) -> subprocess.Popen[str]:
    child = subprocess.Popen([sys.executable, "-c", COM_HOLDER, "\\\\.\\" + com], stdout=subprocess.PIPE, text=True)
    line = child.stdout.readline().strip()
    if line != "opened":
        child.kill()
        child.wait()
        pytest.fail(f"子程序無法獨占開啟 {com}（rc={child.returncode}）")
    return child


class TestRealComPair:
    pytestmark = [pytest.mark.windows_native, pytest.mark.process_rpc, pytest.mark.windows_com]

    def test_exclusive(self):
        com_a, _com_b = _com_pair()
        probe = _rc().WindowsProbe()
        child = _hold(com_a)
        try:
            assert probe.device_exclusive_open(com_a) is False
        finally:
            child.kill()
            child.wait()
        assert probe.device_exclusive_open(com_a) is True


    def test_release_via_verify_released(self):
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
