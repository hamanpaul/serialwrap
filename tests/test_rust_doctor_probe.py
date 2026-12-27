"""YD1：內嵌探測與兩次既有 Python 執行的逐情況對照。"""
from __future__ import annotations

import json
import os
from pathlib import Path
import subprocess
import sys

import pytest

pytestmark = [pytest.mark.core_portable, pytest.mark.process_rpc]
PROBE = (Path(__file__).resolve().parents[1] / "crates/sw-cli/src/doctor_probe.py").read_text()
VERSION = "import sys;print('%d.%d.%d'%sys.version_info[:3])"
YAML = "import yaml;print(getattr(yaml,'__version__','已安裝'))"
PREFIX = "import sys,types; yaml=types.ModuleType('yaml'); yaml.__version__='6.0.1'; sys.modules['yaml']=yaml\n"


def run(code, *, sigint_blocked=None, utf8=False):
    """只啟動目前的測試用直譯器，不解析 serialwrap 的安裝或服務。"""
    # 舊的兩段直接印文字，Windows 預設編碼印不出中文；當基準時固定 UTF-8，合併探測則不得依賴它。
    argv = [sys.executable, "-I", "-B", *(["-X", "utf8"] if utf8 else []), "-c", code]
    if sigint_blocked is not None:
        # 由父程序設定後 exec，確保探測繼承指定遮罩，且不改 pytest 的遮罩。
        operation = "SIG_BLOCK" if sigint_blocked else "SIG_UNBLOCK"
        argv = [sys.executable, "-I", "-B", "-c", (
            "import os,signal,sys;"
            f"signal.pthread_sigmask(signal.{operation},{{signal.SIGINT}});"
            "os.execv(sys.executable,sys.argv[1:])"
        ), *argv]
    return subprocess.run(argv, capture_output=True, encoding="utf-8", timeout=15)


@pytest.mark.parametrize("mutation", [
    "", "sys.version_info=(3,9,0)", "sys.version_info=('bad',0,0)",
    "sys.modules['yaml']=None", "del yaml.__version__", "yaml.__version__=' 前後空白\\n '",
    "yaml.__version__=None", "yaml.__version__=123", "sys.version_info=()",
])
def test_probe_failure_outcomes_match_legacy(mutation):
    """相同輸入先跑原有兩段，再核對合併結果；失敗碼與 stdout 都不得改。"""
    prefix = PREFIX + mutation + "\n"
    expected = [run(prefix + code, utf8=True) for code in (VERSION, YAML)]
    actual = run(prefix + PROBE)
    assert actual.returncode == 0, actual.stderr
    rows = json.loads(actual.stdout.splitlines()[-1])
    assert [(r[0], r[1]) for r in rows] == [(r.returncode, r.stdout) for r in expected]


@pytest.mark.parametrize("exit_code", [None, True, 256, 257, -1, 2**63, 2**100, -(2**100)])
def test_probe_exit_status_matches_legacy(exit_code):
    """版本查詢的 SystemExit 仍依原平台退出碼處理，布林值須輸出整數協定。"""
    prefix = PREFIX + (
        "sys.version_info=type('Version',(),"
        f"{{'__getitem__':lambda *_:sys.exit({exit_code!r})}})()\n"
    )
    expected = run(prefix + VERSION)
    actual = run(prefix + PROBE)
    rows = json.loads(actual.stdout.splitlines()[-1])
    assert type(rows[0][0]) is int
    expected_rc = expected.returncode
    if os.name == "nt" and expected_rc >= 2**31:
        expected_rc -= 2**32  # 既有 Rust PAL 使用 signed i32 的 Windows 退出碼。
    assert rows[0][:2] == [expected_rc, expected.stdout]
    assert rows[1][:2] == [0, "6.0.1\n"]


@pytest.mark.parametrize("sigint_blocked", [False, True] if os.name == "posix" else [None])
@pytest.mark.parametrize("index", [0, 1])
@pytest.mark.parametrize("signal_importable", [True, False])
def test_probe_keyboard_interrupt_matches_legacy(index, sigint_blocked, signal_importable):
    """兩項各自中斷時保留另一項，退出碼依繼承遮罩對照獨立直譯器。"""
    interrupt = "lambda *_:(_ for _ in ()).throw(KeyboardInterrupt())"
    if index == 0:
        mutation = f"sys.version_info=type('Version',(),{{'__getitem__':{interrupt}}})()\n"
    else:
        mutation = (
            "del yaml.__version__\n"
            f"yaml.__getattr__={interrupt}\n"
        )
    prefix = PREFIX + mutation
    if not signal_importable:
        # 標準庫的 signal 載不進來時，中斷仍要回報結果，不得卡到父行程逾時。
        prefix += "sys.modules['signal']=None\n"
    codes = (VERSION, YAML)
    expected = [run(prefix + code, sigint_blocked=sigint_blocked) for code in codes]
    actual = run(prefix + PROBE, sigint_blocked=sigint_blocked)
    assert actual.returncode == 0, actual.stderr
    rows = json.loads(actual.stdout.splitlines()[-1])
    for row, result in zip(rows, expected, strict=True):
        expected_rc = result.returncode
        if os.name == "nt" and expected_rc >= 2**31:
            expected_rc -= 2**32
        assert row[:2] == [expected_rc, result.stdout]
    assert expected[1 - index].returncode == 0


@pytest.mark.parametrize("index", [0, 1])
def test_probe_timeout_retains_other_result(index):
    """一項超時仍保留另一項，且在程序退出前輸出完整協定。"""
    needle = VERSION if index == 0 else YAML
    # 原碼使用雙引號；直接替換字串內容，保留周圍的引號。
    changed = PROBE.replace(needle, "import time;time.sleep(30)")
    with pytest.raises(subprocess.TimeoutExpired) as caught:
        subprocess.run([sys.executable, "-I", "-B", "-c", PREFIX + changed],
                       capture_output=True, timeout=5)
    rows = json.loads(caught.value.stdout.splitlines()[-1])
    assert rows[index] is None
    assert rows[1 - index][0] == 0
    assert rows[1 - index][1] == ("6.0.1\n" if index == 0 else "%d.%d.%d\n" % sys.version_info[:3])
