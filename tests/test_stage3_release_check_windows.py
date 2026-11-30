# tests/test_stage3_release_check_windows.py
"""P9-T4 WindowsProbe 實測（msvcrt／LockFileEx 鎖、程序存活與程序樹、映像、TCP 端點）的紅燈測試。

本檔為 windows_native：只在原生 Windows 執行（POSIX 上 conftest 會 skip 全部項目），由 hosted
`pytest-windows` job 執行；gb10 只能撰寫，不能實跑。需要真實 COM pair 的測試在
`tests/test_stage3_release_check_windows_com.py`（BO-P9-15）。
"""
from __future__ import annotations

import importlib
import os
import socket
import subprocess
import sys
import time
from pathlib import Path
from typing import Any

import pytest

pytestmark = [pytest.mark.windows_native, pytest.mark.process_rpc]

# 子程序以產品 lock/windows.rs 同形取鎖：CreateFileW(GENERIC_READ|GENERIC_WRITE, FILE_SHARE_READ|FILE_SHARE_WRITE,
# OPEN_ALWAYS) 後 LockFileEx(LOCKFILE_EXCLUSIVE_LOCK|LOCKFILE_FAIL_IMMEDIATELY, offset 0, 1 byte)。
LOCKFILEEX_HOLDER = r"""
import ctypes, sys, time
from ctypes import wintypes
k = ctypes.WinDLL("kernel32", use_last_error=True)
k.CreateFileW.restype = wintypes.HANDLE
k.CreateFileW.argtypes = [wintypes.LPCWSTR, wintypes.DWORD, wintypes.DWORD, ctypes.c_void_p, wintypes.DWORD, wintypes.DWORD, wintypes.HANDLE]
class OVERLAPPED(ctypes.Structure):
    _fields_ = [("Internal", ctypes.c_void_p), ("InternalHigh", ctypes.c_void_p), ("Offset", wintypes.DWORD),
                ("OffsetHigh", wintypes.DWORD), ("hEvent", wintypes.HANDLE)]
k.LockFileEx.argtypes = [wintypes.HANDLE, wintypes.DWORD, wintypes.DWORD, wintypes.DWORD, wintypes.DWORD, ctypes.POINTER(OVERLAPPED)]
h = k.CreateFileW(sys.argv[1], 0xC0000000, 0x3, None, 4, 0x80, None)
if h in (None, 0, ctypes.c_void_p(-1).value):
    sys.exit(3)
ov = OVERLAPPED()
if not k.LockFileEx(h, 0x2 | 0x1, 0, 1, 0, ctypes.byref(ov)):
    sys.exit(4)
print("locked", flush=True)
time.sleep(30)
"""


def _rc() -> Any:
    return importlib.import_module("tools.stage3.release_check")


def _wait_until(predicate: Any, timeout: float = 5.0) -> bool:
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        if predicate():
            return True
        time.sleep(0.05)
    return bool(predicate())


def _missing_com_name() -> str:
    import ctypes

    buf = ctypes.create_unicode_buffer(1024)
    for number in range(250, 256):
        name = f"COM{number}"
        if not ctypes.windll.kernel32.QueryDosDeviceW(name, buf, len(buf)):
            return name
    pytest.fail("COM250～COM255 全都存在，無法挑出不存在的埠")


# ---------------------------------------------------------------- 鎖


def test_windows_lock_probe(tmp_path: Path):
    probe = _rc().WindowsProbe()
    lock = tmp_path / "serialwrapd.lock"
    code = (
        "import msvcrt, sys, time\n"
        "f = open(sys.argv[1], 'a+b')\n"
        "f.write(b'0'); f.flush(); f.seek(0)\n"
        "msvcrt.locking(f.fileno(), msvcrt.LK_NBLCK, 1)\n"
        "print('locked', flush=True)\n"
        "time.sleep(30)\n"
    )
    child = subprocess.Popen([sys.executable, "-c", code, str(lock)], stdout=subprocess.PIPE, text=True)
    try:
        assert child.stdout.readline().strip() == "locked"
        assert probe.lock_acquirable(str(lock)) is False
    finally:
        child.kill()
        child.wait()
    assert probe.lock_acquirable(str(lock)) is True


def test_windows_lock_probe_vs_lockfileex(tmp_path: Path):
    """驗證「msvcrt.locking 與產品 LockFileEx 互斥相容」：兩邊都鎖 offset 0 的 1 byte。"""
    probe = _rc().WindowsProbe()
    lock = tmp_path / "serialwrapd.lock"
    child = subprocess.Popen([sys.executable, "-c", LOCKFILEEX_HOLDER, str(lock)], stdout=subprocess.PIPE, text=True)
    try:
        assert child.stdout.readline().strip() == "locked"
        assert probe.lock_acquirable(str(lock)) is False
    finally:
        child.kill()
        child.wait()
    assert probe.lock_acquirable(str(lock)) is True


def test_windows_lock_probe_missing_file_not_created(tmp_path: Path):
    lock = tmp_path / "serialwrapd.lock"
    assert _rc().WindowsProbe().lock_acquirable(str(lock)) is True
    assert not lock.exists()


# ---------------------------------------------------------------- 程序


def test_windows_pid_alive():
    probe = _rc().WindowsProbe()
    child = subprocess.Popen([sys.executable, "-c", "import time; time.sleep(30)"])
    try:
        assert probe.pid_alive(child.pid) is True
    finally:
        child.kill()
        child.wait()
    assert probe.pid_alive(child.pid) is False


def test_windows_pid_alive_exit_code_259():
    """結束碼恰為 STILL_ACTIVE(259) 的程序已結束，不得因 GetExitCodeProcess 的歧義永遠判為存活。"""
    probe = _rc().WindowsProbe()
    child = subprocess.Popen([sys.executable, "-c", "import sys; sys.exit(259)"])
    child.wait()
    assert child.returncode == 259
    assert probe.pid_alive(child.pid) is False


def test_windows_pid_alive_access_denied_is_true():
    """PID 4（System）開不了查詢權限以外的存取；存取被拒不等於程序不存在。"""
    assert _rc().WindowsProbe().pid_alive(4) is True


def test_windows_descendants_includes_grandchild():
    probe = _rc().WindowsProbe()
    code = (
        "import subprocess, sys, time\n"
        "g = subprocess.Popen([sys.executable, '-c', 'import time; time.sleep(30)'])\n"
        "print(g.pid, flush=True)\n"
        "time.sleep(30)\n"
    )
    child = subprocess.Popen([sys.executable, "-c", code], stdout=subprocess.PIPE, text=True)
    grandchild = int(child.stdout.readline().strip())
    try:
        assert _wait_until(lambda: grandchild in (probe.descendants(child.pid) or ()))
        assert os.getpid() not in (probe.descendants(child.pid) or ())
    finally:
        subprocess.run(["taskkill", "/F", "/T", "/PID", str(child.pid)], capture_output=True)
        child.wait()


def test_windows_process_images_and_pids_by_exe_find_current_python():
    """以 QueryFullProcessImageNameW 取得的實際映像比對；venv 的 sys.executable 可能只是轉址程式。"""
    probe = _rc().WindowsProbe()
    images = probe.process_images(os.getpid())
    assert images, "必須取得本程序映像"
    assert all(os.path.isabs(image) for image in images)
    assert os.getpid() in (probe.pids_by_exe(images) or ())


def test_windows_process_images_of_exited_process_is_none():
    probe = _rc().WindowsProbe()
    child = subprocess.Popen([sys.executable, "-c", "pass"])
    child.wait()
    assert probe.process_images(child.pid) is None


# ---------------------------------------------------------------- 端點


def test_windows_endpoint_reports_listener_and_closed_port():
    probe = _rc().WindowsProbe()
    listener = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
    listener.bind(("127.0.0.1", 0))
    listener.listen(1)
    port = listener.getsockname()[1]
    endpoint = f"tcp://127.0.0.1:{port}"
    try:
        assert probe.endpoint_connectable(endpoint) is True
    finally:
        listener.close()
    assert probe.endpoint_connectable(endpoint) is False


# ---------------------------------------------------------------- 裝置（不需要 COM 硬體）


def test_windows_device_exclusive_missing_port_is_none():
    """不存在的埠（ERROR_FILE_NOT_FOUND）判 unknown，不得判 released 或 held。"""
    assert _rc().WindowsProbe().device_exclusive_open(_missing_com_name()) is None


def test_windows_device_holders_is_unsupported():
    probe = _rc().WindowsProbe()
    assert probe.device_holders("COM7") is None
    assert getattr(probe, "_device_holders_supported", True) is False
