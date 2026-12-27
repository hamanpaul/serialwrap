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


def run(code):
    """只啟動目前的測試用直譯器，不解析 serialwrap 的安裝或服務。"""
    return subprocess.run([sys.executable, "-I", "-B", "-c", code], capture_output=True, text=True, timeout=15)


@pytest.mark.parametrize("mutation", [
    "", "sys.version_info=(3,9,0)", "sys.version_info=('bad',0,0)",
    "sys.modules['yaml']=None", "del yaml.__version__", "yaml.__version__=' 前後空白\\n '",
    "yaml.__version__=None", "yaml.__version__=123", "sys.version_info=()",
])
def test_probe_failure_outcomes_match_legacy(mutation):
    """相同輸入先跑原有兩段，再核對合併結果；失敗碼與 stdout 都不得改。"""
    prefix = PREFIX + mutation + "\n"
    expected = [run(prefix + code) for code in (VERSION, YAML)]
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


def test_probe_keyboard_interrupt_matches_legacy():
    """單項 KeyboardInterrupt 不影響另一項，退出碼與原有獨立程序相同。"""
    prefix = PREFIX + (
        "sys.version_info=type('Version',(),{'__getitem__':"
        "lambda *_:(_ for _ in ()).throw(KeyboardInterrupt())})()\n"
    )
    expected = run(prefix + VERSION)
    actual = run(prefix + PROBE)
    rows = json.loads(actual.stdout.splitlines()[-1])
    expected_rc = expected.returncode
    if os.name == "nt" and expected_rc >= 2**31:
        expected_rc -= 2**32
    assert rows[0][:2] == [expected_rc, expected.stdout]
    assert rows[1][:2] == [0, "6.0.1\n"]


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
