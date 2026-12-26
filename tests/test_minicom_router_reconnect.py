"""issue 329（BC-39 L10）：`serialwrap-minicom`（`minicom_router.sh`）的 broker console vtty 消失時的處理。

daemon 重啟後 PTY 必然換號：router 要發現自己開的 vtty 已消失，結束**自己啟動的** minicom、印出原因與新路徑，
session 可用時自動接上新的 vtty；`SERIALWRAP_MINICOM_RECONNECT_TIMEOUT_S`（預設 60 秒）內等不到就以非 0 結束並說明。
不影響別人的 minicom；正常退出 minicom 或 Ctrl-C 時不重接。

替身：假 `serialwrap`（`session list` 讀測試控制的 JSON 檔、`console-attach` 依序配發假 pts）、假 minicom（記錄
PID 與 `-D`，收到 quit 檔時正常退出），假 pts 為一般檔案（刪除即模擬 PTY master 關閉時 devpts 節點消失）。
"""

from __future__ import annotations

import json
import os
from pathlib import Path
import shutil
import signal
import subprocess
import time

import pytest


pytestmark = [pytest.mark.posix_only, pytest.mark.process_rpc]

REPO_ROOT = Path(__file__).resolve().parents[1]
ROUTER = REPO_ROOT / "sw_core" / "assets" / "tools" / "minicom_router.sh"
SAFETY_S = 20.0

FAKE_SERIALWRAP = r"""#!/usr/bin/env bash
printf '%s\n' "$*" >> "$FAKE_SERIALWRAP_LOG"
if [[ "${1:-}" == '--socket' ]]; then
  shift 2
fi
if [[ "${1:-}" == 'session' && "${2:-}" == 'list' ]]; then
  cat "$FAKE_STATE"
  exit 0
fi
if [[ "${1:-}" == 'session' && "${2:-}" == 'console-attach' ]]; then
  n=$(( $(cat "$FAKE_COUNTER" 2>/dev/null || echo 0) + 1 ))
  printf '%s' "$n" > "$FAKE_COUNTER"
  pts="$FAKE_PTS_DIR/$n"
  : > "$pts"
  printf '{"ok":true,"client_id":"client-%s","vtty":"%s"}\n' "$n" "$pts"
  exit 0
fi
if [[ "${1:-}" == 'session' && "${2:-}" == 'console-detach' ]]; then
  echo '{"ok":true}'
  exit 0
fi
echo '{"ok":false}'
exit 1
"""

FAKE_MINICOM = r"""#!/usr/bin/env bash
dev=""
while [[ $# -gt 0 ]]; do
  if [[ "$1" == "-D" && $# -ge 2 ]]; then
    dev="$2"
    shift 2
    continue
  fi
  shift
done
printf 'start %s %s\n' "$$" "$dev" >> "$FAKE_MINICOM_LOG"
trap 'printf "term %s\n" "$$" >> "$FAKE_MINICOM_LOG"; exit 143' TERM
while :; do
  if [[ -e "$FAKE_MINICOM_QUIT" ]]; then
    rm -f "$FAKE_MINICOM_QUIT"
    printf 'quit %s\n' "$$" >> "$FAKE_MINICOM_LOG"
    exit 0
  fi
  sleep 0.05
done
"""

READY = {"ok": True, "sessions": [{"com": "COM0", "alias": "t", "session_id": "s0", "state": "READY"}]}


def _write_executable(path: Path, content: str) -> None:
    path.write_text(content, encoding="utf-8")
    path.chmod(0o755)


class Rig:
    def __init__(self, root: Path, *, timeout_s: int = 60) -> None:
        if shutil.which("jq") is None:
            pytest.skip("router 需要 jq")
        self.root = root
        self.pts_dir = root / "pts"
        self.pts_dir.mkdir()
        self.state = root / "state.json"
        self.minicom_log = root / "minicom.log"
        self.serialwrap_log = root / "serialwrap.log"
        self.quit = root / "quit"
        self.set_state(READY)
        fake_serialwrap = root / "fake-serialwrap.sh"
        self.fake_minicom = root / "fake-minicom.sh"
        _write_executable(fake_serialwrap, FAKE_SERIALWRAP)
        _write_executable(self.fake_minicom, FAKE_MINICOM)
        tmpdir = root / "tmp"
        tmpdir.mkdir()
        env = {k: v for k, v in os.environ.items() if not k.startswith(("SERIALWRAP_", "MINICOM_"))}
        env.update(
            {
                "SERIALWRAP_BIN": str(fake_serialwrap),
                "SERIALWRAP_SOCKET": str(root / "serialwrapd.sock"),
                "SERIALWRAP_AUTO_START_DAEMON": "0",
                "SERIALWRAP_MINICOM_WATCH_INTERVAL_S": "0.1",
                "SERIALWRAP_MINICOM_RECONNECT_TIMEOUT_S": str(timeout_s),
                "MINICOM_BIN": str(self.fake_minicom),
                "MINICOM_AUTO_CAPTURE": "0",
                "MINICOM_DEFAULT_COLOR": "",
                "MINICOM_CAPTURE_MODE": "off",
                "FAKE_STATE": str(self.state),
                "FAKE_COUNTER": str(root / "counter"),
                "FAKE_PTS_DIR": str(self.pts_dir),
                "FAKE_SERIALWRAP_LOG": str(self.serialwrap_log),
                "FAKE_MINICOM_LOG": str(self.minicom_log),
                "FAKE_MINICOM_QUIT": str(self.quit),
                "TMPDIR": str(tmpdir),
            }
        )
        self.env = env
        self.tmpdir = tmpdir
        self.router = subprocess.Popen(
            ["bash", str(ROUTER), "COM0"],
            cwd=str(REPO_ROOT),
            env=env,
            stdin=subprocess.DEVNULL,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
            start_new_session=True,
        )
        self.pgid = self.router.pid
        self.bystanders: list[subprocess.Popen[str]] = []

    def set_state(self, obj: dict[str, object]) -> None:
        tmp = self.state.with_suffix(".tmp")
        tmp.write_text(json.dumps(obj), encoding="utf-8")
        tmp.replace(self.state)

    def minicom_events(self) -> list[list[str]]:
        if not self.minicom_log.exists():
            return []
        return [line.split() for line in self.minicom_log.read_text(encoding="utf-8").splitlines() if line]

    def starts(self) -> list[tuple[int, str]]:
        return [(int(e[1]), e[2]) for e in self.minicom_events() if e[0] == "start"]

    def wait_for(self, what: str, cond) -> None:
        deadline = time.monotonic() + SAFETY_S
        while not cond():
            if self.router.poll() is not None and not cond():
                out, err = self.router.communicate()
                pytest.fail(f"{what}：router 已結束 rc={self.router.returncode} stderr={err!r}")
            assert time.monotonic() < deadline, f"{what}：逾時"
            time.sleep(0.02)

    def wait_exit(self) -> tuple[int, str]:
        try:
            _out, err = self.router.communicate(timeout=SAFETY_S)
        except subprocess.TimeoutExpired:
            pytest.fail("router 未在安全上限內結束")
        return self.router.returncode, err

    def calls(self, sub: str) -> list[str]:
        if not self.serialwrap_log.exists():
            return []
        return [c for c in self.serialwrap_log.read_text(encoding="utf-8").splitlines() if sub in c]

    def bystander(self, dev: str) -> subprocess.Popen[str]:
        """別人（不是這個 router 啟動的）開著同一個 vtty 的 minicom。"""
        env = dict(self.env)
        env["FAKE_MINICOM_LOG"] = str(self.root / "bystander.log")
        env["FAKE_MINICOM_QUIT"] = str(self.root / "bystander.quit")
        proc = subprocess.Popen([str(self.fake_minicom), "-D", dev], env=env, text=True)
        self.bystanders.append(proc)
        return proc

    def assert_group_empty(self) -> None:
        """router 的行程群組（含監看子行程、minicom）全部結束，沒有殘留。"""
        deadline = time.monotonic() + SAFETY_S
        while True:
            try:
                os.killpg(self.pgid, 0)
            except ProcessLookupError:
                return
            assert time.monotonic() < deadline, "router 結束後行程群組仍有殘留行程"
            time.sleep(0.05)

    def close(self) -> None:
        for proc in self.bystanders:
            if proc.poll() is None:
                proc.terminate()
                proc.wait(timeout=SAFETY_S)
        if self.router.poll() is None:
            os.killpg(self.pgid, signal.SIGKILL)
            self.router.wait(timeout=SAFETY_S)


def _alive(pid: int) -> bool:
    try:
        os.kill(pid, 0)
    except ProcessLookupError:
        return False
    return True


@pytest.fixture
def make_rig(tmp_path: Path):
    rigs: list[Rig] = []

    def make(**kw) -> Rig:
        rig = Rig(tmp_path, **kw)
        rigs.append(rig)
        return rig

    yield make
    for rig in rigs:
        rig.close()


def test_vanished_vtty_kills_own_minicom_and_reconnects(make_rig) -> None:
    rig = make_rig()
    rig.wait_for("第一個 minicom 啟動", lambda: len(rig.starts()) == 1)
    pid1, dev1 = rig.starts()[0]
    assert dev1 == str(rig.pts_dir / "1")
    other = rig.bystander(dev1)
    rig.wait_for("別人的 minicom 啟動", lambda: (rig.root / "bystander.log").exists())

    Path(dev1).unlink()  # daemon 重啟：PTY master 關閉，devpts 節點消失。
    rig.wait_for("接上新的 vtty", lambda: len(rig.starts()) == 2)
    pid2, dev2 = rig.starts()[1]
    assert dev2 == str(rig.pts_dir / "2")
    assert ["term", str(pid1)] in rig.minicom_events(), "結束自己啟動的 minicom"
    rig.wait_for("舊 minicom 已結束", lambda: not _alive(pid1))
    assert other.poll() is None, "不影響別人的 minicom"
    assert _alive(pid2)

    rig.quit.touch()  # 使用者正常退出新的 minicom：不再重接。
    rc, err = rig.wait_exit()
    assert rc == 0, err
    assert "已消失" in err, err
    assert f"已接上 COM0 的新 vtty：{dev2}" in err, err
    assert len(rig.calls("console-attach")) == 2
    detached = rig.calls("console-detach")
    assert any("client-1" in c for c in detached) and any("client-2" in c for c in detached), detached
    rig.assert_group_empty()
    assert list(rig.tmpdir.iterdir()) == [], "暫存目錄已清除"


def test_vanished_vtty_without_session_exits_nonzero_after_timeout(make_rig) -> None:
    rig = make_rig(timeout_s=2)
    rig.wait_for("minicom 啟動", lambda: len(rig.starts()) == 1)
    pid1, dev1 = rig.starts()[0]
    rig.set_state({"ok": False})  # daemon 重啟中、一直沒回來。
    started = time.monotonic()
    Path(dev1).unlink()
    rc, err = rig.wait_exit()
    elapsed = time.monotonic() - started
    assert rc != 0, err
    assert "2 秒內 COM0 沒有可用的 console" in err, err
    assert "daemon unavailable" in err, err
    assert elapsed >= 1.0, f"等滿上限才結束：{elapsed:.2f}s"
    assert ["term", str(pid1)] in rig.minicom_events()
    assert len(rig.starts()) == 1
    assert len(rig.calls("console-attach")) == 1
    rig.assert_group_empty()


def test_session_not_usable_then_ready_reconnects(make_rig) -> None:
    rig = make_rig(timeout_s=30)
    rig.wait_for("minicom 啟動", lambda: len(rig.starts()) == 1)
    _pid1, dev1 = rig.starts()[0]
    rig.set_state({"ok": True, "sessions": [{"com": "COM0", "alias": "t", "session_id": "s0", "state": "ATTACHING"}]})
    Path(dev1).unlink()
    rig.wait_for("等待中只查詢、不 attach", lambda: len(rig.calls("session list")) >= 3)
    assert len(rig.calls("console-attach")) == 1, "session 不可用時不要 console"
    rig.set_state(READY)
    rig.wait_for("session 可用後接上", lambda: len(rig.starts()) == 2)
    rig.quit.touch()
    rc, err = rig.wait_exit()
    assert rc == 0, err
    rig.assert_group_empty()


def test_normal_exit_does_not_reconnect(make_rig) -> None:
    rig = make_rig()
    rig.wait_for("minicom 啟動", lambda: len(rig.starts()) == 1)
    rig.quit.touch()
    rc, err = rig.wait_exit()
    assert rc == 0, err
    assert "已消失" not in err, err
    assert len(rig.starts()) == 1
    assert len(rig.calls("console-attach")) == 1
    assert len(rig.calls("console-detach")) == 1
    rig.assert_group_empty()


def test_ctrl_c_does_not_reconnect(make_rig) -> None:
    rig = make_rig()
    rig.wait_for("minicom 啟動", lambda: len(rig.starts()) == 1)
    pid1, dev1 = rig.starts()[0]
    os.killpg(rig.pgid, signal.SIGINT)  # 終端機 Ctrl-C：整個前景行程群組收到 SIGINT。
    rc, err = rig.wait_exit()
    assert rc == 130, err
    assert "已消失" not in err, err
    assert not _alive(pid1)
    assert len(rig.starts()) == 1
    assert len(rig.calls("console-attach")) == 1
    assert len(rig.calls("console-detach")) == 1
    assert Path(dev1).exists()
    rig.assert_group_empty()


def test_bc50_reconnect_waits_for_responsive_row(make_rig) -> None:
    rig = make_rig(timeout_s=30)
    rig.wait_for("minicom 啟動", lambda: len(rig.starts()) == 1)
    _pid, dev = rig.starts()[0]
    count = len(rig.calls("session list"))
    stale = {**READY["sessions"][0], "stale": True, "stale_reason": "actor_unresponsive"}
    rig.set_state({"ok": True, "sessions": [stale]})
    Path(dev).unlink()
    rig.wait_for("重接查詢已讀到新清單", lambda: len(rig.calls("console-attach")) > 1 or len(rig.calls("session list")) >= count + 2)
    assert len(rig.calls("console-attach")) == 1, "stale READY 不能證明可重接"
    rig.set_state(READY)
    rig.wait_for("健康列恢復後重接", lambda: len(rig.starts()) == 2)
    rig.quit.touch()
    rc, err = rig.wait_exit()
    assert rc == 0, err
    rig.assert_group_empty()
