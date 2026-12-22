"""#122 preflight 判定邏輯單測——吃注入的檢查結果，不碰 live。"""
from __future__ import annotations

import json
import os
import subprocess
import sys
from pathlib import Path
from types import SimpleNamespace

from realhw import preflight
import pytest

pytestmark = []

RESOURCE_AUDIT_WAIVERS = {"interactive_desktop": "只檢查命令字串組裝（tools_missing 清單中的 tmux 字串），不啟動 tmux"}


def _checks(**over):
    base = dict(git_behind=0, doctor_ok=True, boards_ready=["COM0", "COM1"],
                boards_expected=["COM0", "COM1"], tools_missing=[],
                leaked_daemons=[], other_pytest=False, state_polluted=False,
                benchlock_ok=True, external_testpilot=(),
                win_daemon_present=False, win_daemon_holds=())
    base.update(over)
    return preflight.Checks(**base)


@pytest.mark.core_portable
@pytest.mark.memory_only
def test_all_green_passes():
    ok, problems = preflight.evaluate(_checks())
    assert ok and problems == []


@pytest.mark.core_portable
@pytest.mark.memory_only
def test_missing_tool_fails():
    ok, problems = preflight.evaluate(_checks(tools_missing=["tmux"]))
    assert not ok and any("tmux" in p for p in problems)


@pytest.mark.core_portable
@pytest.mark.memory_only
def test_fake_uart_preflight_skips_host_usb_and_sudo_requirements(monkeypatch):
    monkeypatch.setattr(preflight.shutil, "which", lambda _name: None)
    monkeypatch.setattr(preflight, "_run", lambda *_args, **_kwargs: (_ for _ in ()).throw(AssertionError("sudo 不應執行")))
    assert preflight._tools_missing({"uart_kind": "pty-fake", "usbipd_exe": "/missing"}, os_name="posix") == ["tmux", "minicom"]


@pytest.mark.core_portable
@pytest.mark.memory_only
def test_other_pytest_fails_with_mutex_reason():
    ok, problems = preflight.evaluate(_checks(other_pytest=True))
    assert not ok and any("live guard" in p for p in problems)


@pytest.mark.core_portable
@pytest.mark.memory_only
def test_boards_not_ready_fails():
    ok, problems = preflight.evaluate(_checks(boards_ready=["COM0"]))
    assert not ok and any("COM1" in p for p in problems)


@pytest.mark.core_portable
@pytest.mark.memory_only
def test_git_behind_warns_but_passes():
    ok, problems = preflight.evaluate(_checks(git_behind=3))
    assert ok and any("落後" in p for p in problems)  # 警告仍列出但不擋


@pytest.mark.core_portable
@pytest.mark.memory_only
def test_parse_version():
    assert preflight.parse_version("serialwrap 0.2.3") == (0, 2, 3)
    assert preflight.parse_version("0.10.1") == (0, 10, 1)
    assert preflight.parse_version("") is None
    assert preflight.parse_version("usage: serialwrap ...") is None


@pytest.mark.core_portable
@pytest.mark.memory_only
def test_missing_capabilities_all_present():
    caps = preflight.Capabilities(remote_capability=True,
                                  deployed_version="serialwrap 0.2.3", docker=True)
    assert preflight.missing_capabilities(caps) == {}


@pytest.mark.core_portable
@pytest.mark.memory_only
def test_missing_capabilities_maps_reason_codes():
    caps = preflight.Capabilities(remote_capability=False,
                                  deployed_version="serialwrap 0.2.2", docker=False)
    assert preflight.missing_capabilities(caps) == {
        "remote_capability": "remote_capability_missing",
        "deployed_recent": "deployed_daemon_stale",
        "docker": "docker_unavailable",
    }


@pytest.mark.core_portable
@pytest.mark.memory_only
def test_missing_capabilities_unparseable_version_is_stale():
    caps = preflight.Capabilities(remote_capability=True, deployed_version="", docker=True)
    assert preflight.missing_capabilities(caps) == {"deployed_recent": "deployed_daemon_stale"}


@pytest.mark.core_portable
@pytest.mark.memory_only
def test_collect_capabilities_reads_remote_version_and_docker(monkeypatch):
    class _Sw:
        def run(self, *args):
            if args == ("remote", "status"):
                return {"ok": True}
            if args == ("--version",):
                return {"_raw": "serialwrap 0.2.3"}
            raise AssertionError(args)

    monkeypatch.setattr(preflight.shutil, "which",
                        lambda name: "/usr/bin/docker" if name == "docker" else None)
    monkeypatch.setattr(preflight, "_run",
                        lambda argv, timeout=30.0: SimpleNamespace(returncode=0, stdout="", stderr=""))
    caps = preflight.collect_capabilities(_Sw())
    assert caps == preflight.Capabilities(True, "serialwrap 0.2.3", True)


@pytest.mark.posix_only
@pytest.mark.memory_only
def test_benchlock_mutual_exclusion(tmp_path):
    lock = tmp_path / "bench.lock"
    fd1 = preflight.acquire_benchlock(lock)
    assert fd1 is not None
    assert preflight.acquire_benchlock(lock) is None
    os.close(fd1)
    fd2 = preflight.acquire_benchlock(lock)
    assert fd2 is not None
    os.close(fd2)


@pytest.mark.core_portable
@pytest.mark.memory_only
def test_benchlock_failure_refuses_suite():
    ok, problems = preflight.evaluate(_checks(benchlock_ok=False))
    assert not ok and any("bench.lock" in p for p in problems)


@pytest.mark.core_portable
@pytest.mark.memory_only
def test_external_testpilot_refuses_suite():
    ok, problems = preflight.evaluate(_checks(external_testpilot=("1234 testpilot run wifi_llapi",)))
    assert not ok and any("testpilot" in p for p in problems)


@pytest.mark.core_portable
@pytest.mark.memory_only
def test_external_testpilot_ignores_own_pid(monkeypatch):
    me = os.getpid()
    monkeypatch.setattr(
        preflight.procobs,
        "list_processes",
        lambda: [
            {"pid": me, "cmdline": "testpilot run serialwrap_reliability --case p0-doctor"},
            {"pid": 4321, "cmdline": "testpilot run wifi_llapi --case smoke"},
        ],
    )
    assert preflight._external_testpilot() == ["4321 testpilot run wifi_llapi --case smoke"]


@pytest.mark.core_portable
@pytest.mark.memory_only
def test_boards_missing_attributed_to_windows_daemon():
    ok, problems = preflight.evaluate(_checks(
        boards_ready=["COM0"], win_daemon_present=True, win_daemon_holds=("COM1",)))
    assert not ok
    joined = "\n".join(problems)
    assert "windows_daemon_holds_device" in joined
    assert "COM1" in joined


@pytest.mark.core_portable
@pytest.mark.memory_only
def test_boards_missing_without_windows_attribution_unchanged():
    ok, problems = preflight.evaluate(_checks(boards_ready=["COM0"]))
    assert not ok and any("COM1" in p and "windows_daemon" not in p for p in problems)


class _FakeSwDoctor:
    """_doctor_ok 專用假 SwCli：只回應 doctor。"""

    def __init__(self, checks):
        self._checks = checks

    def run(self, *args, **kwargs):
        assert args == ("doctor",)
        return {"ok": True, "checks": self._checks}


@pytest.mark.core_portable
@pytest.mark.memory_only
def test_doctor_ok_tolerates_advisory_red():
    """advisory 項（如 #148 wal_dir WARN）ok=False 不得觸發 suite-refuse。"""
    checks = [
        {"check": "python", "ok": True, "advisory": False},
        {"check": "wal_dir", "ok": False, "advisory": True},
    ]
    assert preflight._doctor_ok(_FakeSwDoctor(checks)) is True


@pytest.mark.core_portable
@pytest.mark.memory_only
def test_doctor_ok_refuses_on_real_red():
    checks = [
        {"check": "python", "ok": True, "advisory": False},
        {"check": "dialout", "ok": False, "advisory": False},
    ]
    assert preflight._doctor_ok(_FakeSwDoctor(checks)) is False


# ---------------------------------------------------------------- T6-2 L2／L3 接線 PR A2：引擎沿用 bench 鎖


_BENCH_FD_ENV = "SW_STAGE3_BENCH_LOCK_FD"
_REPO_ROOT = Path(__file__).resolve().parents[1]
# 子行程：只呼叫真正的 ``acquire_benchlock``，回報回傳值，以及呼叫後是否多出指向鎖檔的描述子。
_ACQUIRE_CHILD = """
import json, os, sys
from pathlib import Path
sys.path.insert(0, sys.argv[1])
from realhw import preflight

lock = Path(sys.argv[2])

def lock_fds():
    target = os.path.realpath(lock)
    found = set()
    for name in os.listdir("/proc/self/fd"):
        try:
            if os.readlink("/proc/self/fd/" + name) == target:
                found.add(int(name))
        except OSError:
            pass
    return found

before = lock_fds()
result = preflight.acquire_benchlock(lock)
print(json.dumps({"result": result, "new_lock_fds": sorted(lock_fds() - before)}))
"""


def _locked(path: Path) -> bool:
    """另外開檔試鎖：鎖不到代表現在有人持有。"""
    import fcntl

    fd = os.open(path, os.O_RDWR)
    try:
        try:
            fcntl.flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
        except BlockingIOError:
            return True
        return False
    finally:
        os.close(fd)


def _acquire_in_child(lock: Path, value: str, pass_fds: tuple[int, ...] = ()) -> dict:
    """在子行程以 ``SW_STAGE3_BENCH_LOCK_FD=value`` 呼叫一次；回傳值另附子行程結束後鎖是否仍有人持有。"""
    env = dict(os.environ)
    env[_BENCH_FD_ENV] = value
    env["PYTHONDONTWRITEBYTECODE"] = "1"
    done = subprocess.run([sys.executable, "-c", _ACQUIRE_CHILD, str(_REPO_ROOT), str(lock)], env=env,
                          pass_fds=pass_fds, capture_output=True, text=True, timeout=60)
    assert done.returncode == 0, done.stderr
    outcome = json.loads(done.stdout.splitlines()[-1])
    outcome["locked_after"] = _locked(lock)
    return outcome


@pytest.mark.posix_only
@pytest.mark.process_rpc
@pytest.mark.parametrize("variant", ["held", "not_passed", "garbage", "other_file", "not_locked", "held_by_other"])
def test_inherited_bench_lock(tmp_path, variant):
    """A-7（LK-3，T6-2 L2／L3 接線設計 §2.3、§3.1）：設了 ``SW_STAGE3_BENCH_LOCK_FD`` 時，只有「描述子有效、是同一個
    鎖檔、現在有人持有、而且持有者就是傳入者」四項都成立才沿用並回傳該描述子；其他一律回 None，不退回自行取鎖。

    ``garbage``、``not_passed``、``other_file``、``not_locked`` 讓 ``bench.lock`` 沒有人持有：退回自行取鎖的實作
    會取得鎖而回傳描述子。``held_by_other`` 現在就通過（自行取鎖也會失敗），它擋的是漏掉第 4 步的實作。
    """
    import fcntl

    lock = tmp_path / "bench.lock"
    lock.touch(mode=0o600)
    other = tmp_path / "other.lock"
    other.touch(mode=0o600)
    opened: list[int] = []

    def open_high(path: Path) -> int:
        """開檔後複製到高編號（子行程不會剛好有同號的描述子）；兩者共用同一個 open file description。"""
        fd = os.open(path, os.O_RDWR)
        opened.append(fd)
        high = fcntl.fcntl(fd, fcntl.F_DUPFD_CLOEXEC, 200)
        opened.append(high)
        return high

    refused_free = {"result": None, "new_lock_fds": [], "locked_after": False}
    refused_held = {"result": None, "new_lock_fds": [], "locked_after": True}
    try:
        if variant == "held":
            inherited = open_high(lock)
            fcntl.flock(inherited, fcntl.LOCK_EX | fcntl.LOCK_NB)
            observed = {"held": _acquire_in_child(lock, str(inherited), (inherited,))}
            expected = {"held": {"result": inherited, "new_lock_fds": [], "locked_after": True}}
        elif variant == "not_passed":
            inherited = open_high(lock)
            observed = {"lock_free": _acquire_in_child(lock, str(inherited))}
            fcntl.flock(inherited, fcntl.LOCK_EX | fcntl.LOCK_NB)
            observed["parent_holds"] = _acquire_in_child(lock, str(inherited))
            expected = {"lock_free": refused_free, "parent_holds": refused_held}
        elif variant == "garbage":
            values = ("x", "", "-1", "1.5")  # 空字串也是「設了」：LK-4 只能讓檢查更嚴
            observed = {value: _acquire_in_child(lock, value) for value in values}
            expected = {value: refused_free for value in values}
        elif variant == "other_file":
            inherited = open_high(other)
            fcntl.flock(inherited, fcntl.LOCK_EX | fcntl.LOCK_NB)
            observed = {"other_file": _acquire_in_child(lock, str(inherited), (inherited,))}
            expected = {"other_file": refused_free}
        elif variant == "not_locked":
            inherited = open_high(lock)
            # 先對繼承的描述子上鎖再另外開檔確認的實作，會把鎖留在父行程的描述子上（locked_after 變真）。
            observed = {"not_locked": _acquire_in_child(lock, str(inherited), (inherited,))}
            expected = {"not_locked": refused_free}
        else:
            holder = open_high(lock)
            fcntl.flock(holder, fcntl.LOCK_EX | fcntl.LOCK_NB)
            inherited = open_high(lock)  # 同一個檔、另一次開檔：不是持有者
            observed = {"held_by_other": _acquire_in_child(lock, str(inherited), (inherited,))}
            expected = {"held_by_other": refused_held}
        assert observed == expected
    finally:
        for fd in opened:
            os.close(fd)
