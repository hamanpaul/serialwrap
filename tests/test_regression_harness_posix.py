"""#155 regression plugin POSIX PTY 單測（與 core_portable 的 test_regression_harness.py 分檔）。"""
from __future__ import annotations

import os
import pty
import select
import shlex
import signal
import sys
import time
from contextlib import contextmanager
from pathlib import Path

import pytest

REPO_ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(REPO_ROOT / "regression"))

from serialwrap_regression.cases import f07_file_transfer as f07  # noqa: E402

pytestmark = [pytest.mark.posix_only, pytest.mark.posix_pty]


class _WatcherPty:
    """在真實 sh 與 PTY 上執行 DUT echo watcher，供測試讀取輸出與觀察 shell 狀態。"""

    def __init__(self, pid: int, fd: int) -> None:
        self.pid = pid
        self.fd = fd
        self.output = b""

    def pump(self, seconds: float, *, poll_s: float = 0.05) -> None:
        end = time.monotonic() + seconds
        while True:
            remaining = end - time.monotonic()
            if remaining <= 0:
                return
            ready, _, _ = select.select([self.fd], [], [], min(poll_s, remaining))
            if ready:
                try:
                    chunk = os.read(self.fd, 4096)
                except OSError:
                    return
                if not chunk:
                    return
                self.output += chunk

    def state(self) -> str:
        with open(f"/proc/{self.pid}/stat", encoding="ascii") as handle:
            return handle.read().rsplit(")", 1)[1].split()[0]


@contextmanager
def _spawn_watcher_on_pty(script_path: Path, baseline_paths: list[Path] = ()):
    baseline = " ".join(shlex.quote(str(path)) for path in baseline_paths)
    cmd = f"sh {shlex.quote(str(script_path))} {baseline} </dev/null >/dev/tty 2>&1 & wait"
    pid, fd = pty.fork()
    if pid == 0:  # 子行程：充當「互動 shell」，把 watcher 當背景工作並等它
        os.execvp("sh", ["sh", "-c", cmd])
    harness = _WatcherPty(pid, fd)
    try:
        yield harness
    finally:
        try:
            os.killpg(pid, signal.SIGKILL)
        except ProcessLookupError:
            pass
        try:
            os.kill(pid, signal.SIGKILL)
        except ProcessLookupError:
            pass
        try:
            os.waitpid(pid, 0)
        except ChildProcessError:
            pass
        os.close(fd)


def test_i282_echo_watcher_freezes_shell_then_releases_on_done_signal(tmp_path):
    """在真的 sh 與 pty 上跑 watcher：shell 被凍結 hold_s 秒、印出輪次標記，之後等 done 檔再復原。"""
    work_dir = tmp_path / "dut_tmp"
    work_dir.mkdir()
    nonce = os.urandom(4).hex()
    upload = work_dir / f".sw_upload_{os.urandom(6).hex()}"
    done_path = work_dir / f".i282-echo-watcher-{nonce}.done"
    script_path = tmp_path / "watcher.sh"
    script_path.write_text(
        f07._echo_stall_watcher_script(
            nonce=nonce, chunk_size=8, hold_s=2, max_rounds=2, tmp_dir=str(work_dir),
        ),
        encoding="utf-8",
    )

    with _spawn_watcher_on_pty(script_path) as proc:
        proc.pump(1.5)
        assert proc.state() != "T"
        upload.write_bytes(b"x" * 16)  # 達到 2 個 chunk（8 位元組）的門檻
        deadline = time.monotonic() + 8.0
        while f"I282_ECHO_OFF_{nonce}_1".encode() not in proc.output and time.monotonic() < deadline:
            proc.pump(0.2)
        assert f"I282_ECHO_OFF_{nonce}_1".encode() in proc.output
        assert f"I282_PRE_{nonce}_TEMP {upload} 16".encode() in proc.output
        assert proc.state() == "T", "標記出現時 shell 必須已被凍結"
        deadline = time.monotonic() + 6.0
        while proc.state() == "T" and time.monotonic() < deadline:
            proc.pump(0.2)
        assert proc.state() != "T", "hold_s 之後必須自動解凍"
        assert f"I282_ECHO_RESTORED_{nonce}".encode() not in proc.output, "done 檔出現前不得宣告復原"
        done_path.touch()
        deadline = time.monotonic() + 6.0
        while f"I282_ECHO_RESTORED_{nonce}".encode() not in proc.output and time.monotonic() < deadline:
            proc.pump(0.2)
        assert f"I282_ECHO_RESTORED_{nonce}".encode() in proc.output


# 以 shell 函式包住 `kill`：每次對目標送訊號之前，用同一個單調時鐘（/proc/uptime）記下訊號與時刻，再交給內建 kill。
# 失效保險在子 shell 內發出的 CONT 也會記到。
_KILL_RECORDER = """kill() {
  read -r _up _rest </proc/uptime
  printf '%s %s\\n' "$1" "$_up" >>LOG_PATH
  command kill "$@"
}
"""


def _with_kill_recorder(script: str, log_path: Path) -> str:
    shebang, rest = script.split("\n", 1)
    assert shebang == "#!/bin/sh"
    return f"{shebang}\n{_KILL_RECORDER.replace('LOG_PATH', shlex.quote(str(log_path)))}{rest}"


def _freeze_durations(log_text: str) -> list[float]:
    """每個 STOP 到其後第一個 CONT 的秒數。"""
    events = [(name, float(at)) for name, at in (line.split() for line in log_text.splitlines()) if name in ("-STOP", "-CONT")]
    return [
        next(at for name, at in events[index + 1:] if name == "-CONT") - stopped
        for index, (kind, stopped) in enumerate(events) if kind == "-STOP"
    ]


def test_i282_echo_watcher_cancels_guard_so_later_rounds_keep_full_hold(tmp_path):
    """連跑 4 輪（預設 hold_s=3）：每輪解凍後須取消當輪失效保險，第 3、4 輪凍結不得被前輪保險縮短。

    凍結長度以送出 STOP 到其後第一個 CONT 的時刻計算；測試端看 ``/proc`` 只用來確認狀態，晚看到不影響判定。
    """
    work_dir = tmp_path / "dut_tmp"
    work_dir.mkdir()
    nonce = os.urandom(4).hex()
    hold_s = 3
    max_rounds = 4
    chunk_size = 8
    upload = work_dir / f".sw_upload_{os.urandom(6).hex()}"
    done_path = work_dir / f".i282-echo-watcher-{nonce}.done"
    signal_log = tmp_path / "signals.log"
    script_path = tmp_path / "watcher.sh"
    script_path.write_text(
        _with_kill_recorder(
            f07._echo_stall_watcher_script(
                nonce=nonce, chunk_size=chunk_size, hold_s=hold_s, max_rounds=max_rounds,
                tmp_dir=str(work_dir),
            ),
            signal_log,
        ),
        encoding="utf-8",
    )

    def wait_until(what: str, condition) -> None:
        deadline = time.monotonic() + 30.0
        while not condition():
            assert time.monotonic() < deadline, f"等不到：{what}；輸出尾段 {proc.output[-300:]!r}"
            proc.pump(0.05)

    with _spawn_watcher_on_pty(script_path) as proc:
        proc.pump(0.5)
        assert proc.state() != "T"
        for round_idx in range(1, max_rounds + 1):
            upload.write_bytes(b"x" * (chunk_size * 2 * round_idx))
            marker = f"I282_ECHO_OFF_{nonce}_{round_idx}".encode()
            wait_until(f"第 {round_idx} 輪標記", lambda: marker in proc.output)
            wait_until(f"第 {round_idx} 輪解凍", lambda: proc.state() != "T")
            durations = _freeze_durations(signal_log.read_text(encoding="utf-8"))
            assert len(durations) == round_idx and durations[-1] >= hold_s - 0.02, (
                f"第 {round_idx} 輪凍結短於 hold_s={hold_s}s（/proc/uptime 解析度 0.01 秒）：{durations}"
            )
        done_path.touch()
        wait_until("復原標記", lambda: f"I282_ECHO_RESTORED_{nonce}".encode() in proc.output)


def test_freeze_durations_uses_first_cont_after_each_stop():
    log = "-STOP 10.00\n-CONT 13.00\n4242 13.01\n-STOP 20.00\n-CONT 21.50\n-CONT 23.00\n"
    assert _freeze_durations(log) == [3.0, 1.5]
