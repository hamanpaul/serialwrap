"""f5 重開案例的在途命令：以真 shell 驗語法，以及關機先送 SIGTERM 時不提早結束。"""
from __future__ import annotations

import os
import select
import signal
import subprocess
import sys
from pathlib import Path

import pytest

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "regression"))

from serialwrap_regression.cases import f05_console_coexist as f5

pytestmark = [pytest.mark.posix_only, pytest.mark.process_rpc]


def _line(shell):
    """讀一行，10 秒沒有就失敗：行為退化時要報錯，不能卡住整套測試。"""
    assert select.select([shell.stdout], [], [], 10)[0], "10 秒內沒有輸出"
    return shell.stdout.readline()


@pytest.mark.parametrize("reboot_cmd", ["reboot", "reboot &", "sync; reboot -f;"])
def test_command_is_valid_shell(reboot_cmd):
    command = f"sleep 5; sync; ({reboot_cmd}); ({f5._REBOOT_HOLD_TRAP}; sleep {f5._REBOOT_HOLD_S})"
    subprocess.run(["sh", "-n", "-c", command], check=True)


@pytest.mark.parametrize(("trap", "sig", "survives"), [
    (f5._REBOOT_HOLD_TRAP, signal.SIGTERM, True),
    (f5._REBOOT_HOLD_TRAP, signal.SIGINT, False),
    (":", signal.SIGTERM, False),
], ids=["sigterm_ignored", "ctrl_c_still_works", "without_trap"])
def test_hold_against_signals(trap, sig, survives):
    """外層 shell 代表互動 shell（收到信號仍存活）；子 shell 用 cat 代替 sleep，就緒與存活都由管線往返確認。"""
    shell = subprocess.Popen(["sh", "-c", f"trap : TERM INT; ({trap}; echo up; exec cat); echo prompt"],
                             stdin=subprocess.PIPE, stdout=subprocess.PIPE, bufsize=0, start_new_session=True)
    try:
        assert _line(shell) == b"up\n"
        shell.stdin.write(b"ready\n")
        assert _line(shell) == b"ready\n"   # cat 已在執行
        os.killpg(shell.pid, sig)
        if survives:
            shell.stdin.write(b"alive\n")
            assert _line(shell) == b"alive\n"
        else:
            assert _line(shell) == b"prompt\n"
    finally:
        shell.communicate(timeout=10)
    assert shell.returncode == 0
