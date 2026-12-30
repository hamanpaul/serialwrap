"""f5 重開案例的在途命令：以真 shell 驗語法，以及關機先送 SIGTERM 時不提早結束。"""
from __future__ import annotations

import os
import signal
import subprocess
import sys
from pathlib import Path

import pytest

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "regression"))

from serialwrap_regression.cases import f05_console_coexist as f5

pytestmark = [pytest.mark.posix_only, pytest.mark.process_rpc]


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
                             stdin=subprocess.PIPE, stdout=subprocess.PIPE, start_new_session=True)
    try:
        assert shell.stdout.readline() == b"up\n"
        shell.stdin.write(b"ready\n")
        shell.stdin.flush()
        assert shell.stdout.readline() == b"ready\n"   # cat 已在執行
        os.killpg(shell.pid, sig)
        if survives:
            shell.stdin.write(b"alive\n")
            shell.stdin.flush()
            assert shell.stdout.readline() == b"alive\n"
        else:
            assert shell.stdout.readline() == b"prompt\n"
    finally:
        shell.communicate(timeout=10)
    assert shell.returncode == 0
