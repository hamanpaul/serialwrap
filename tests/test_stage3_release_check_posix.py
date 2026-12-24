# tests/test_stage3_release_check_posix.py
"""P9-T4 PosixProbe 實測（/proc 程序樹、PTY holder、flock 鎖、AF_UNIX／TCP 端點、裝置獨占）的紅燈測試。

本檔為 posix_only：Windows 上 conftest 會 skip 整個模組。本檔會開 PTY、啟動子程序與監聽 socket，
故 posix_pty／process_rpc 於模組層宣告。實作尚未存在時，各測試於 _rc() 處以 ModuleNotFoundError 失敗。

依 2026-11-30 編排者裁決「T4（A→B 資源釋放）設計對照」：
- 裁決 4：root 或具 CAP_SYS_ADMIN 的程序下 TIOCEXCL 擋不住 open，`device_exclusive_open` 須以 TIOCGEXCL 與 flock 判斷；
  flock 判斷的前提是產品真的在裝置 fd 上取 flock（`PRODUCT_DEVICE_FLOCK`），前提不成立時這類程序一律 unknown。
  可能繞過 TIOCEXCL 的判定只有受控反例、沒有實測（SPEC-GAP，待 a250113 或具 root 權限的 runner 驗證）；驗證完成前
  （`ROOT_DEVICE_PROBE_VERIFIED` 為 False）這類程序沒有持有證據時判 unknown，有持有證據時仍判 held。
  偵測到 hidepid 時，全程序掃描一律 unknown；`pid_alive` 遇到 ENOENT 以 `kill(pid, 0)` 複核。
- 裁決 5：裝置持有者以 `(st_dev, st_ino)` 比對。
- 計畫更正 3：用到 symlink 的假 procfs 測試放在本檔，不放 core 檔。
"""
from __future__ import annotations

import dataclasses
import errno
import fcntl
import importlib
import os
import shutil
import signal
import socket
import stat
import struct
import subprocess
import sys
import threading
import time
from pathlib import Path
from types import SimpleNamespace
from typing import Any

import pytest

pytestmark = [pytest.mark.posix_only, pytest.mark.posix_pty, pytest.mark.process_rpc]

LINUX_TIOCGEXCL = 0x80045440  # _IOR('T', 0x40, int)；Python termios 沒有提供此常數。


def _rc() -> Any:
    return importlib.import_module("tools.stage3.release_check")


def _wait_until(predicate: Any, timeout: float = 5.0) -> bool:
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        if predicate():
            return True
        time.sleep(0.05)
    return bool(predicate())


def _write_stat(proc_root: Path, pid: int, comm: str, state: str, ppid: int) -> None:
    (proc_root / str(pid)).mkdir(parents=True, exist_ok=True)
    (proc_root / str(pid) / "stat").write_text(f"{pid} ({comm}) {state} {ppid} 0 0 0\n", encoding="utf-8")


def _expected_released_device() -> bool | None:
    """實跑測試在裝置釋放後的期望值：一般權限為 True；root 或 CAP_SYS_ADMIN 未驗證前為 unknown。"""
    probe = _rc().PosixProbe()
    if os.geteuid() == 0:
        may_bypass_tiocexcl = True
    else:
        cap_eff = probe._cap_eff()
        if cap_eff is None:
            return None
        may_bypass_tiocexcl = bool(cap_eff & (1 << 21))
    if not may_bypass_tiocexcl:
        return True
    return True if _rc().ROOT_DEVICE_PROBE_VERIFIED and _rc().PRODUCT_DEVICE_FLOCK else None


def _no_hidepid(tmp_path: Path) -> Path:
    mountinfo = tmp_path / "mountinfo"
    mountinfo.write_text("22 26 0:21 / /proc rw,nosuid,nodev,noexec,relatime shared:12 - proc proc rw\n", encoding="utf-8")
    return mountinfo


def _fake_probe(tmp_path: Path) -> Any:
    probe = _rc().PosixProbe()
    proc_root = tmp_path / "proc"
    proc_root.mkdir(exist_ok=True)
    probe._PROC_ROOT = str(proc_root)
    probe._MOUNTINFO = str(_no_hidepid(tmp_path))
    return probe


def _proc_view(probe: Any, tmp_path: Path, pids: tuple[int, ...]) -> None:
    """以真實 proc PID 資料建立單一候選視圖，排除 runner 其他無關程序的權限差異。"""
    proc_root = tmp_path / "proc-view"
    proc_root.mkdir(exist_ok=True)
    for pid in pids:
        link = proc_root / str(pid)
        if not os.path.lexists(link):
            link.symlink_to(f"/proc/{pid}", target_is_directory=True)
    probe._PROC_ROOT = str(proc_root)
    probe._MOUNTINFO = str(_no_hidepid(tmp_path))


def _l15_snapshot_for_match_path(path: Path) -> Any:
    endpoints_json = path.parent / "endpoints.json"
    endpoints_json.write_text(
        '{"endpoints":[],"device_paths":[],"lock_paths":[]}', encoding="utf-8"
    )
    spec = importlib.import_module("tools.stage3.ab_manifest").ReleaseSpec
    return _rc().snapshot_from_endpoints(
        endpoints_json, spec(timeout_s=1.0, poll_s=0.1, endpoints=(), device_paths=(),
                             lock_paths=(), device_open_probe=False,
                             accept_unreadable_holders=False),
        match_paths=(str(path),),
    )


@pytest.mark.parametrize(
    ("mode", "special_bit"),
    [(0o4755, stat.S_ISUID), (0o2755, stat.S_ISGID)],
    ids=["setuid", "setgid"],
)
def test_posix_l15_rejects_privilege_switching_match_paths(
    tmp_path: Path, mode: int, special_bit: int
):
    target = tmp_path / "daemon"
    target.write_text("fixture", encoding="utf-8")
    try:
        target.chmod(mode)
    except OSError as exc:
        pytest.skip(f"檔案系統不支援特殊權限位元：{exc}")
    if not (target.stat().st_mode & special_bit):
        pytest.skip("檔案系統未保留 setuid/setgid 位元")
    error_type = importlib.import_module("tools.stage3.reason_codes").HarnessError
    with pytest.raises(error_type, match="setuid/setgid") as caught:
        _l15_snapshot_for_match_path(target)
    assert caught.value.code == "HARNESS_RELEASE_UNCONFIRMED"


def test_posix_l15_rejects_match_path_with_file_capability(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
):
    target = tmp_path / "daemon"
    target.write_text("fixture", encoding="utf-8")
    target.chmod(0o755)
    calls: list[tuple[str, str]] = []

    def has_capability(path: str | os.PathLike[str], attribute: str) -> bytes:
        calls.append((os.fspath(path), attribute))
        return b"file-capability"

    monkeypatch.setattr(os, "getxattr", has_capability, raising=False)
    error_type = importlib.import_module("tools.stage3.reason_codes").HarnessError
    with pytest.raises(error_type, match="capability") as caught:
        _l15_snapshot_for_match_path(target)
    assert caught.value.code == "HARNESS_RELEASE_UNCONFIRMED"
    assert calls == [(str(target), "security.capability")]


def test_posix_l15_accepts_normal_0755_match_path(tmp_path: Path):
    target = tmp_path / "daemon"
    target.write_text("fixture", encoding="utf-8")
    target.chmod(0o755)
    snap = _l15_snapshot_for_match_path(target)
    assert snap.match_paths == (os.path.realpath(target),)


# ---------------------------------------------------------------- plan 列出的測試


def test_posix_probe_sees_pty_holder_then_release():
    import pty

    probe = _rc().default_probe()
    master, slave = pty.openpty()
    slave_path = os.ttyname(slave)
    os.close(slave)
    child = subprocess.Popen(
        [sys.executable, "-c", f"import os,time; fd=os.open({slave_path!r}, os.O_RDWR|os.O_NOCTTY); time.sleep(30)"]
    )
    try:
        assert _wait_until(lambda: child.pid in (probe.device_holders(slave_path) or ((), 0))[0])
        assert probe.pid_alive(child.pid) is True
        child.kill()
        child.wait()
        assert probe.pid_alive(child.pid) is False
        assert child.pid not in (probe.device_holders(slave_path) or ((), 0))[0]
    finally:
        if child.poll() is None:
            child.kill()
            child.wait()
        os.close(master)


def test_posix_unreadable_counted(tmp_path: Path, monkeypatch: pytest.MonkeyPatch):
    probe = _fake_probe(tmp_path)
    dev = tmp_path / "fake-dev"
    dev.write_text("", encoding="utf-8")
    proc_root = Path(probe._PROC_ROOT)
    holder_fd_dir = proc_root / "100" / "fd"
    denied_fd_dir = proc_root / "200" / "fd"
    holder_fd_dir.mkdir(parents=True)
    denied_fd_dir.mkdir(parents=True)
    (holder_fd_dir / "7").symlink_to(dev)
    real_scandir = os.scandir

    def _scandir(path: Any = ".", *args: Any, **kwargs: Any) -> Any:
        if os.fspath(path) == str(denied_fd_dir):
            raise PermissionError(13, "Permission denied", str(denied_fd_dir))
        return real_scandir(path, *args, **kwargs)

    monkeypatch.setattr(os, "scandir", _scandir)
    assert probe.device_holders(str(dev)) == ((100,), 1)


def test_posix_lock_probe(tmp_path: Path):
    probe = _rc().PosixProbe()
    lock = tmp_path / "serialwrapd.lock"
    code = (
        "import fcntl,sys,time\n"
        "f=open(sys.argv[1],'a+b')\n"
        "fcntl.flock(f.fileno(), fcntl.LOCK_EX)\n"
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


def test_posix_unix_socket_probe(tmp_path: Path):
    probe = _rc().PosixProbe()
    path = str(tmp_path / "s.sock")
    srv = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
    try:
        srv.bind(path)
        srv.listen(1)
        assert probe.endpoint_connectable(path) is True
    finally:
        srv.close()
        if os.path.exists(path):
            os.unlink(path)
    assert probe.endpoint_connectable(path) is False


def test_posix_pids_by_exe_matches_cmdline_script(tmp_path: Path):
    probe = _rc().PosixProbe()
    script = tmp_path / "serialwrapd.py"
    script.write_text("import time\ntime.sleep(30)\n", encoding="utf-8")
    match = [os.path.realpath(script)]
    child = subprocess.Popen([sys.executable, str(script)])
    _proc_view(probe, tmp_path, (child.pid,))
    try:
        assert _wait_until(lambda: child.pid in (probe.pids_by_exe(match) or ()))
    finally:
        child.kill()
        child.wait()


def _make_unreadable_exe_process(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    *,
    pid: int = 321,
    cmdline: bytes = b"/opt/daemon\0",
    status_euid: int | None = None,
    status_readable: bool = True,
) -> tuple[Any, Path]:
    probe = _fake_probe(tmp_path)
    process = Path(probe._PROC_ROOT) / str(pid)
    process.mkdir(parents=True)
    (process / "cmdline").write_bytes(cmdline)
    euid = os.geteuid() if status_euid is None else status_euid
    (process / "status").write_text(f"Name:\tdaemon\nUid:\t{euid} {euid} {euid} {euid}\n", encoding="utf-8")
    original_readlink = os.readlink
    denied_path = str(process / "exe")

    def denied_exe(path: Any, *args: Any, **kwargs: Any) -> str:
        if os.fspath(path) == denied_path:
            raise PermissionError(errno.EACCES, "permission denied", denied_path)
        return original_readlink(path, *args, **kwargs)

    monkeypatch.setattr(os, "readlink", denied_exe)
    if not status_readable:
        original_read_text = Path.read_text
        status_path = process / "status"

        def denied_status(path: Path, *args: Any, **kwargs: Any) -> str:
            if path == status_path:
                raise PermissionError(errno.EACCES, "permission denied", str(path))
            return original_read_text(path, *args, **kwargs)

        monkeypatch.setattr(Path, "read_text", denied_status)
    return probe, process


def test_posix_pids_by_exe_unreadable_exe_same_uid_is_unknown(tmp_path: Path, monkeypatch: pytest.MonkeyPatch):
    probe, _ = _make_unreadable_exe_process(tmp_path, monkeypatch)
    assert probe.pids_by_exe(("/expected/daemon",)) is None


def test_posix_pids_by_exe_unreadable_exe_different_uid_is_excluded(tmp_path: Path, monkeypatch: pytest.MonkeyPatch):
    different_uid = 2000
    probe, process = _make_unreadable_exe_process(tmp_path, monkeypatch, status_euid=different_uid)
    (process / "status").write_text(
        f"Name:\tdaemon\nUid:\t{different_uid} {different_uid} {different_uid} {different_uid}\n", encoding="utf-8"
    )
    probe._geteuid = lambda: 1000
    probe._getuid = lambda: 1000
    assert probe.pids_by_exe(("/expected/daemon",)) == ()


def test_posix_pids_by_exe_does_not_exclude_setuid_process_with_matching_real_uid(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
):
    """2026-12-23 編排者裁決翻轉：映像檢查未確認時不排除（pids_by_exe 不帶映像檢查結果，等同未確認）。

    四欄 UID 為 `1000 0 0 0` 且 real 等於本工具 UID 的程序，只有在受測映像已確認沒有 setuid／capability 時才可排除
    （情況表 R1）；沒有確認時一律不明（R2）。
    """
    probe, process = _make_unreadable_exe_process(tmp_path, monkeypatch)
    (process / "status").write_text(
        "Name:\tdaemon\nUid:\t1000 0 0 0\n", encoding="utf-8"
    )
    _write_proc_starttime(process, 150, comm="sudo")
    probe._geteuid = lambda: 1000
    probe._getuid = lambda: 1000
    assert probe.pids_by_exe(("/expected/daemon",)) is None
    assert probe.scan_by_exe(("/expected/daemon",), not_before=101) is None
    assert probe.scan_by_exe(("/expected/daemon",), not_before=101, image_checked=False) is None


def test_posix_pids_by_exe_root_harness_cannot_exclude_different_uid(tmp_path: Path, monkeypatch: pytest.MonkeyPatch):
    probe, process = _make_unreadable_exe_process(tmp_path, monkeypatch)
    (process / "status").write_text("Name:\tdaemon\nUid:\t1000 1000 1000 1000\n", encoding="utf-8")
    probe._geteuid = lambda: 0
    probe._getuid = lambda: 0
    assert probe.pids_by_exe(("/expected/daemon",)) is None


def test_posix_pids_by_exe_excludes_only_when_all_four_uids_differ(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
):
    probe, process = _make_unreadable_exe_process(tmp_path, monkeypatch)
    (process / "status").write_text("Name:\tdaemon\nUid:\t2000 2001 2002 2003\n", encoding="utf-8")
    probe._geteuid = lambda: 1000
    probe._getuid = lambda: 1001
    assert probe.pids_by_exe(("/expected/daemon",)) == ()


def test_posix_pids_by_exe_unreadable_exe_malformed_uid_is_unknown(tmp_path: Path, monkeypatch: pytest.MonkeyPatch):
    probe, process = _make_unreadable_exe_process(tmp_path, monkeypatch)
    (process / "status").write_text("Name:\tdaemon\nUid:\tmalformed\n", encoding="utf-8")
    assert probe.pids_by_exe(("/expected/daemon",)) is None


def test_posix_pids_by_exe_unreadable_exe_and_status_is_unknown(tmp_path: Path, monkeypatch: pytest.MonkeyPatch):
    probe, _ = _make_unreadable_exe_process(tmp_path, monkeypatch, status_readable=False)
    assert probe.pids_by_exe(("/expected/daemon",)) is None


def test_posix_pids_by_exe_unreadable_exe_matching_cmdline_is_included(tmp_path: Path, monkeypatch: pytest.MonkeyPatch):
    probe, _ = _make_unreadable_exe_process(tmp_path, monkeypatch)
    assert probe.pids_by_exe(("/opt/daemon",)) == (321,)


@pytest.mark.parametrize(
    ("launch_path", "mode_bit", "mode_name"),
    [
        ("daemon_exe", stat.S_ISUID, "setuid"),
        ("entry_script", stat.S_ISGID, "setgid"),
    ],
    ids=["daemon-exe-setuid", "entry-script-setgid"],
)
def test_posix_capture_pre_stop_rejects_privilege_switching_launch_path(
    tmp_path: Path,
    launch_path: str,
    mode_bit: int,
    mode_name: str,
):
    launch_file = tmp_path / "serialwrapd"
    launch_file.write_text("launch target\n", encoding="utf-8")
    try:
        launch_file.chmod(0o755 | mode_bit)
    except OSError as exc:
        pytest.skip(f"暫存檔案系統無法設定 {mode_name} 位元：{exc}")
    if not launch_file.stat().st_mode & mode_bit:
        pytest.skip(f"暫存檔案系統無法保留 {mode_name} 位元")

    endpoint = "tcp://127.0.0.1:48700"
    fake_probe = importlib.import_module("stage3_fakes").FakeProbe(
        endpoint={endpoint: [True]}, descendants={55: [()]}, images={55: [()]}
    )
    run_calls: list[list[str]] = []

    def runner(argv: Any, **_kwargs: Any) -> Any:
        run_calls.append(list(argv))
        return SimpleNamespace(rc=0, stdout='{"ok":true,"pid":55,"running":true}', stderr="", timed_out=False)

    release_check = _rc()
    spec = importlib.import_module("tools.stage3.ab_manifest").ReleaseSpec(
        timeout_s=1.0,
        poll_s=0.1,
        endpoints=(endpoint,),
        device_paths=(),
        lock_paths=(),
        device_open_probe=False,
        accept_unreadable_holders=False,
    )
    daemon_exe = launch_file if launch_path == "daemon_exe" else Path("/bundle/bin/serialwrapd")
    entry_scripts = (str(launch_file),) if launch_path == "entry_script" else ()
    harness_error = importlib.import_module("tools.stage3.reason_codes").HarnessError
    with pytest.raises(harness_error, match="setuid|setgid"):
        release_check.capture_pre_stop(
            Path("/bundle/bin/serialwrap"),
            {},
            spec,
            daemon_exe=daemon_exe,
            entry_scripts=entry_scripts,
            probe=fake_probe,
            run=runner,
        )
    assert run_calls == []


@pytest.mark.parametrize(
    ("status_line", "expected"),
    [("CapEff:\t0000000000200000", 1 << 21), ("CapEff:\tinvalid", None), ("CapInh:\t0000000000200000", None)],
    ids=["cap-sys-admin", "malformed", "missing-cap-eff"],
)
def test_posix_cap_eff_reads_effective_capabilities(tmp_path: Path, status_line: str, expected: int | None):
    probe = _fake_probe(tmp_path)
    status = Path(probe._PROC_ROOT) / "self" / "status"
    status.parent.mkdir(parents=True, exist_ok=True)
    status.write_text(f"Name:\tpython\n{status_line}\n", encoding="utf-8")
    assert probe._cap_eff() == expected


def test_posix_cap_eff_unreadable_status_is_unknown(tmp_path: Path, monkeypatch: pytest.MonkeyPatch):
    probe = _fake_probe(tmp_path)
    status = Path(probe._PROC_ROOT) / "self" / "status"
    status.parent.mkdir(parents=True, exist_ok=True)
    status.write_text("CapEff:\t0000000000200000\n", encoding="utf-8")
    original_read_text = Path.read_text

    def denied(path: Path, *args: Any, **kwargs: Any) -> str:
        if path == status:
            raise PermissionError(errno.EACCES, "permission denied", str(path))
        return original_read_text(path, *args, **kwargs)

    monkeypatch.setattr(Path, "read_text", denied)
    assert probe._cap_eff() is None


# ---------------------------------------------------------------- 由 core 檔移入（計畫更正 3）與 p9a 移植


def test_posix_cmdline_permission_error_is_unknown(tmp_path: Path, monkeypatch: pytest.MonkeyPatch):
    probe = _fake_probe(tmp_path)
    process = Path(probe._PROC_ROOT) / "123"
    process.mkdir(parents=True)
    (process / "exe").symlink_to(sys.executable)
    (process / "cmdline").write_bytes(b"python\0/tmp/serialwrapd.py\0")
    original_read_bytes = Path.read_bytes

    def denied_cmdline(path: Path) -> bytes:
        if path == process / "cmdline":
            raise PermissionError(errno.EACCES, "permission denied", str(path))
        return original_read_bytes(path)

    monkeypatch.setattr(Path, "read_bytes", denied_cmdline)
    assert probe.pids_by_exe(("/tmp/serialwrapd.py",)) is None


def test_posix_pids_by_exe_resolves_relative_script_from_process_cwd(tmp_path: Path):
    script = tmp_path / "serialwrapd.py"
    script.write_text("pass\n", encoding="utf-8")
    probe = _fake_probe(tmp_path)
    process = Path(probe._PROC_ROOT) / "123"
    process.mkdir(parents=True)
    (process / "exe").symlink_to(sys.executable)
    (process / "cwd").symlink_to(tmp_path, target_is_directory=True)
    (process / "cmdline").write_bytes(f"{sys.executable}\0./serialwrapd.py\0".encode())
    assert probe.pids_by_exe((str(script),)) == (123,)


def test_posix_descendants_skips_process_that_exits_during_scan(tmp_path: Path, monkeypatch: pytest.MonkeyPatch):
    probe = _fake_probe(tmp_path)
    proc_root = Path(probe._PROC_ROOT)
    _write_stat(proc_root, 100, "daemon", "S", 1)
    _write_stat(proc_root, 101, "child", "S", 100)
    _write_stat(proc_root, 102, "vanishing", "S", 100)
    original_read_bytes = Path.read_bytes

    def vanishing_stat(path: Path, *args: Any, **kwargs: Any) -> bytes:
        if path == proc_root / "102" / "stat":
            raise ProcessLookupError(3, "process disappeared", str(path))
        return original_read_bytes(path, *args, **kwargs)

    monkeypatch.setattr(Path, "read_bytes", vanishing_stat)
    assert probe.descendants(100) == (101,)


# ---------------------------------------------------------------- 程序存活與程序樹


def test_posix_pid_alive_zombie_is_false():
    pid = os.posix_spawn(sys.executable, [sys.executable, "-c", "pass"], os.environ)
    try:
        def state() -> str:
            try:
                raw = Path(f"/proc/{pid}/stat").read_text(encoding="utf-8")
            except OSError:
                return ""
            return raw[raw.rfind(")") + 2:].split(" ", 1)[0]

        assert _wait_until(lambda: state() == "Z")
        assert _rc().PosixProbe().pid_alive(pid) is False
    finally:
        os.waitpid(pid, 0)


def test_posix_stat_comm_with_paren_and_space(tmp_path: Path):
    probe = _fake_probe(tmp_path)
    proc_root = Path(probe._PROC_ROOT)
    _write_stat(proc_root, 1, "init", "S", 0)
    _write_stat(proc_root, 123, "a) b (c", "S", 1)
    assert probe.descendants(1) == (123,)
    assert probe.pid_alive(123) is True


def test_posix_pid_alive_permission_error_is_true(tmp_path: Path, monkeypatch: pytest.MonkeyPatch):
    probe = _fake_probe(tmp_path)
    proc_root = Path(probe._PROC_ROOT)
    _write_stat(proc_root, 321, "other-user", "S", 1)
    original_read_bytes = Path.read_bytes

    def denied(path: Path, *args: Any, **kwargs: Any) -> bytes:
        if path == proc_root / "321" / "stat":
            raise PermissionError(errno.EACCES, "permission denied", str(path))
        return original_read_bytes(path, *args, **kwargs)

    monkeypatch.setattr(Path, "read_bytes", denied)
    assert probe.pid_alive(321) is True


def test_posix_descendants_multi_level_excludes_unrelated(tmp_path: Path):
    probe = _fake_probe(tmp_path)
    proc_root = Path(probe._PROC_ROOT)
    _write_stat(proc_root, 100, "daemon", "S", 1)
    _write_stat(proc_root, 110, "child", "S", 100)
    _write_stat(proc_root, 111, "grandchild", "S", 110)
    _write_stat(proc_root, 200, "unrelated", "S", 1)
    _write_stat(proc_root, 201, "unrelated-child", "S", 200)
    assert sorted(probe.descendants(100)) == [110, 111]


@pytest.mark.parametrize(
    ("kill_error", "expected"),
    [(ProcessLookupError(errno.ESRCH, "no such process"), False), (PermissionError(errno.EPERM, "not permitted"), True), (None, True)],
    ids=["esrch", "eperm", "exists"],
)
def test_posix_pid_alive_enoent_rechecked_with_kill(tmp_path: Path, kill_error: BaseException | None, expected: bool):
    """裁決 4：/proc 看不到（例如 hidepid）不等於程序已結束，ENOENT 必須以 kill(pid, 0) 複核。"""
    probe = _fake_probe(tmp_path)
    seen: list[tuple[int, int]] = []

    def fake_kill(pid: int, sig: int) -> None:
        seen.append((pid, sig))
        if kill_error is not None:
            raise kill_error

    probe._kill = fake_kill  # PosixProbe.__init__ 綁定的系統呼叫 seam
    assert probe.pid_alive(4321) is expected
    assert seen == [(4321, 0)]


@pytest.mark.parametrize("option", ["hidepid=2", "hidepid=invisible", "hidepid=1", "hidepid=noaccess", "hidepid=4"])
def test_posix_hidepid_makes_process_scans_unknown(tmp_path: Path, option: str):
    """裁決 4：hidepid 會讓其他 uid 的程序消失，掃描結果不是安全證明。"""
    probe = _fake_probe(tmp_path)
    Path(probe._MOUNTINFO).write_text(
        f"22 26 0:21 / /proc rw,nosuid,nodev,noexec,relatime shared:12 - proc proc rw,{option}\n", encoding="utf-8"
    )
    _write_stat(Path(probe._PROC_ROOT), 100, "daemon", "S", 1)
    dev = tmp_path / "dev"
    dev.write_text("", encoding="utf-8")
    assert probe.descendants(100) is None
    assert probe.pids_by_exe((str(tmp_path / "serialwrapd"),)) is None
    assert probe.device_holders(str(dev)) is None


@pytest.mark.parametrize("option", ["hidepid=0", "hidepid=off"])
def test_posix_hidepid_off_keeps_scans(tmp_path: Path, option: str):
    probe = _fake_probe(tmp_path)
    Path(probe._MOUNTINFO).write_text(
        f"22 26 0:21 / /proc rw,nosuid,nodev,noexec,relatime shared:12 - proc proc rw,{option}\n", encoding="utf-8"
    )
    _write_stat(Path(probe._PROC_ROOT), 100, "daemon", "S", 1)
    _write_stat(Path(probe._PROC_ROOT), 101, "child", "S", 100)
    assert probe.descendants(100) == (101,)


def test_posix_unreadable_mountinfo_makes_scans_unknown(tmp_path: Path):
    probe = _fake_probe(tmp_path)
    probe._MOUNTINFO = str(tmp_path / "missing-mountinfo")
    _write_stat(Path(probe._PROC_ROOT), 100, "daemon", "S", 1)
    assert probe.descendants(100) is None


# ---------------------------------------------------------------- 映像與 leaked daemon


def test_posix_process_images_reports_exe_and_script(tmp_path: Path):
    """裁決 3：停 A 前實測 daemon 映像，含 /proc/<pid>/exe 與 cmdline 中的 .py。"""
    probe = _rc().PosixProbe()
    script = tmp_path / "serialwrapd.py"
    script.write_text("import time\ntime.sleep(30)\n", encoding="utf-8")
    child = subprocess.Popen([sys.executable, str(script)])
    try:
        assert _wait_until(lambda: os.path.realpath(script) in (probe.process_images(child.pid) or ()))
        images = probe.process_images(child.pid)
        assert os.path.realpath(f"/proc/{child.pid}/exe") in images
    finally:
        child.kill()
        child.wait()
    assert probe.process_images(child.pid) is None


def test_v053_process_images_reports_launcher_not_host_interpreter(tmp_path: Path):
    """v053 P3：以啟動檔啟動的 daemon，/proc/<pid>/exe 是主機 /usr/bin/python3.12；實測映像改報 argv[0] 的啟動檔，
    主機直譯器不進比對集合，主機上其他 python3.12 行程因此不會被當成本安裝殘留的 daemon。"""
    host = "/usr/bin/python3.12"
    if not os.access(host, os.X_OK):
        pytest.skip(f"cap_missing:python3.12：主機沒有 {host}（證據不足，非 PASS）")
    launcher_src = Path(__file__).resolve().parents[1] / "scripts" / "rust" / "bundle-python3-launcher"
    runtime = tmp_path / "bundle" / "py" / "bin" / "python3"
    runtime.parent.mkdir(parents=True)
    shutil.copy2(launcher_src, runtime)
    script = runtime.parent.parent / "serialwrapd.py"
    script.write_text("import time\ntime.sleep(30)\n", encoding="utf-8")
    daemon = subprocess.Popen([str(runtime), "-I", "-B", str(script)])
    other = subprocess.Popen([host, "-I", "-B", "-c", "import time; time.sleep(30)"])
    probe = _rc().PosixProbe()
    try:
        assert _wait_until(lambda: os.path.realpath(f"/proc/{daemon.pid}/exe") == os.path.realpath(host))
        assert _wait_until(lambda: os.path.realpath(f"/proc/{other.pid}/exe") == os.path.realpath(host))
        images = probe.process_images(daemon.pid)
        assert images is not None
        assert os.path.realpath(runtime) in images and os.path.realpath(script) in images
        assert os.path.realpath(host) not in images
        _proc_view(probe, tmp_path, (daemon.pid, other.pid))
        scan = probe.scan_by_exe(images, not_before=None)
        assert scan is not None and scan.pids == (daemon.pid,)
    finally:
        for child in (daemon, other):
            child.kill()
            child.wait()


def test_v053_process_images_keeps_exe_when_argv0_is_not_the_launcher(tmp_path: Path):
    """v053 P3：argv[0] 不是啟動檔（例如另一份 bash 腳本 exec -a 主機直譯器）時判不了，維持回報 exe，不改報 argv[0]。"""
    host = "/usr/bin/python3.12"
    if not os.access(host, os.X_OK):
        pytest.skip(f"cap_missing:python3.12：主機沒有 {host}（證據不足，非 PASS）")
    fake = tmp_path / "bundle" / "py" / "bin" / "python3"
    fake.parent.mkdir(parents=True)
    fake.write_text('#!/bin/bash -p\n# 不是 serialwrap 啟動檔\nexec -a "$0" /usr/bin/python3.12 "$@"\n', encoding="utf-8")
    fake.chmod(0o755)
    child = subprocess.Popen([str(fake), "-I", "-B", "-c", "import time; time.sleep(30)"])
    probe = _rc().PosixProbe()
    try:
        assert _wait_until(lambda: os.path.realpath(f"/proc/{child.pid}/exe") == os.path.realpath(host))
        images = probe.process_images(child.pid)
        assert images is not None
        assert os.path.realpath(host) in images and os.path.realpath(fake) not in images
    finally:
        child.kill()
        child.wait()


def test_posix_pids_by_exe_detects_deleted_exe(tmp_path: Path):
    """執行中的 binary 被刪除時 exe 帶 " (deleted)" 尾綴，仍必須比對得到（否則會誤判已釋放）。"""
    sleep_bin = shutil.which("sleep")
    assert sleep_bin, "需要 sleep 可執行檔"
    copied = tmp_path / "serialwrapd"
    shutil.copy2(sleep_bin, copied)
    child = subprocess.Popen([str(copied), "30"])
    probe = _rc().PosixProbe()
    _proc_view(probe, tmp_path, (child.pid,))
    try:
        assert _wait_until(lambda: child.pid in (probe.pids_by_exe((str(copied),)) or ()))
        copied.unlink()
        assert child.pid in (probe.pids_by_exe((str(copied),)) or ())
        assert str(copied) in (probe.process_images(child.pid) or ())
    finally:
        child.kill()
        child.wait()


# ---------------------------------------------------------------- 鎖


def test_posix_lock_probe_missing_file_not_created(tmp_path: Path):
    lock = tmp_path / "run" / "serialwrapd.lock"
    lock.parent.mkdir()
    assert _rc().PosixProbe().lock_acquirable(str(lock)) is True
    assert not lock.exists()


def test_posix_lock_probe_rust_shape(tmp_path: Path):
    """與 Rust singleton lock 同形：O_RDWR|O_CREAT 0o600 開檔、flock 後寫入 PID 並持有。"""
    lock = tmp_path / "serialwrapd.lock"
    code = (
        "import fcntl,os,sys,time\n"
        "fd=os.open(sys.argv[1], os.O_RDWR|os.O_CREAT, 0o600)\n"
        "fcntl.flock(fd, fcntl.LOCK_EX|fcntl.LOCK_NB)\n"
        "os.ftruncate(fd, 0); os.write(fd, str(os.getpid()).encode())\n"
        "print('locked', flush=True)\n"
        "time.sleep(30)\n"
    )
    child = subprocess.Popen([sys.executable, "-c", code, str(lock)], stdout=subprocess.PIPE, text=True)
    probe = _rc().PosixProbe()
    try:
        assert child.stdout.readline().strip() == "locked"
        assert probe.lock_acquirable(str(lock)) is False
    finally:
        child.kill()
        child.wait()
    assert probe.lock_acquirable(str(lock)) is True


def test_posix_lock_probe_on_directory_is_unknown(tmp_path: Path):
    assert _rc().PosixProbe().lock_acquirable(str(tmp_path)) is None


# ---------------------------------------------------------------- 端點


def test_posix_endpoint_unix_prefix_and_tcp(tmp_path: Path):
    probe = _rc().PosixProbe()
    path = tmp_path / "s.sock"
    unix = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
    unix.bind(str(path))
    unix.listen(1)
    tcp = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
    tcp.bind(("127.0.0.1", 0))
    tcp.listen(1)
    port = tcp.getsockname()[1]
    try:
        assert probe.endpoint_connectable(f"unix://{path}") is True
        assert probe.endpoint_connectable(f"tcp://127.0.0.1:{port}") is True
    finally:
        unix.close()
        tcp.close()
    assert probe.endpoint_connectable(f"tcp://127.0.0.1:{port}") is False
    assert probe.endpoint_connectable("unix://rel.sock") is None


def test_posix_endpoint_timeout_is_none(monkeypatch: pytest.MonkeyPatch, tmp_path: Path):
    def timeout(self: socket.socket, address: Any) -> None:
        raise socket.timeout("timed out")

    monkeypatch.setattr(socket.socket, "connect", timeout)
    assert _rc().PosixProbe().endpoint_connectable(str(tmp_path / "s.sock")) is None


# ---------------------------------------------------------------- 裝置持有者（裁決 5）


def test_posix_device_holders_matches_by_inode(tmp_path: Path):
    """以 (st_dev, st_ino) 比對：透過硬連結的另一個路徑開同一個檔案，仍算持有者。"""
    original = tmp_path / "device"
    original.write_text("", encoding="utf-8")
    alias = tmp_path / "alias"
    os.link(original, alias)
    child = subprocess.Popen(
        [sys.executable, "-c", "import os,sys,time; fd=os.open(sys.argv[1], os.O_RDWR); print('open', flush=True); time.sleep(30)", str(alias)],
        stdout=subprocess.PIPE, text=True,
    )
    probe = _rc().PosixProbe()
    try:
        assert child.stdout.readline().strip() == "open"
        assert child.pid in (probe.device_holders(str(original)) or ((), 0))[0]
    finally:
        child.kill()
        child.wait()


def test_posix_device_holders_ignores_replaced_file_with_same_path(tmp_path: Path):
    """反向：持有者開的是已被刪除的舊檔，同一路徑已換成新檔（新 inode）時不得算持有者。

    以字串比對（即使去掉 " (deleted)" 尾綴）會誤判；以 (st_dev, st_ino) 比對才正確。
    """
    device = tmp_path / "device"
    device.write_text("old", encoding="utf-8")
    child = subprocess.Popen(
        [sys.executable, "-c", "import os,sys,time; fd=os.open(sys.argv[1], os.O_RDWR); print('open', flush=True); time.sleep(30)", str(device)],
        stdout=subprocess.PIPE, text=True,
    )
    probe = _rc().PosixProbe()
    try:
        assert child.stdout.readline().strip() == "open"
        assert child.pid in (probe.device_holders(str(device)) or ((), 0))[0]
        device.unlink()
        device.write_text("new", encoding="utf-8")
        assert child.pid not in (probe.device_holders(str(device)) or ((99999999,), 0))[0]
        assert probe.device_holders(str(device)) is not None
    finally:
        child.kill()
        child.wait()


# ---------------------------------------------------------------- 裝置獨占（裁決 4）：實測


def _pty_holder(slave_path: str, *, exclusive: bool) -> subprocess.Popen[str]:
    code = (
        "import fcntl,os,sys,termios,time\n"
        "fd=os.open(sys.argv[1], os.O_RDWR|os.O_NOCTTY|os.O_NONBLOCK)\n"
        + ("fcntl.ioctl(fd, termios.TIOCEXCL)\n" if exclusive else "")
        + "print('held', flush=True)\n"
        "line=sys.stdin.readline()\n"
        + ("fcntl.ioctl(fd, termios.TIOCNXCL)\n" if exclusive else "")
        + "os.close(fd)\n"
        "print('released', flush=True)\n"
        "time.sleep(30)\n"
    )
    return subprocess.Popen(
        [sys.executable, "-c", code, slave_path], stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True
    )


def test_posix_device_exclusive_open_held_under_tiocexcl():
    """TIOCEXCL 持有時判 held；持有者 TIOCNXCL 並關閉後判 released。root 或具 CAP_SYS_ADMIN 時由 TIOCGEXCL 判定。"""
    import pty

    probe = _rc().PosixProbe()
    master, slave = pty.openpty()
    slave_path = os.ttyname(slave)
    os.close(slave)
    child = _pty_holder(slave_path, exclusive=True)
    try:
        assert child.stdout.readline().strip() == "held"
        assert probe.device_exclusive_open(slave_path) is False
        child.stdin.write("\n")
        child.stdin.flush()
        assert child.stdout.readline().strip() == "released"
        assert probe.device_exclusive_open(slave_path) is _expected_released_device()
    finally:
        child.kill()
        child.wait()
        os.close(master)


def test_posix_device_exclusive_stays_held_after_holder_killed_with_master_open():
    """實測事實：持有者被 SIGKILL 而 pty master 仍開著時，TIOCEXCL 旗標殘留、新 open 仍是 EBUSY。

    此時沒有任何程序持有裝置（/proc/locks 也是空的），但 B 也開不了；probe 必須判 held，不得判 released。
    處理方式是先關閉殘留的 pty master，或對該 session 重新 attach（寫在 release_check docstring 與 runbook）。
    """
    import pty

    probe = _rc().PosixProbe()
    master, slave = pty.openpty()
    slave_path = os.ttyname(slave)
    os.close(slave)
    child = _pty_holder(slave_path, exclusive=True)
    try:
        assert child.stdout.readline().strip() == "held"
        child.send_signal(signal.SIGKILL)
        child.wait()
        st = os.stat(slave_path)
        tag = f"{os.major(st.st_dev):02x}:{os.minor(st.st_dev):02x}:{st.st_ino}"
        assert not any(tag in line for line in Path("/proc/locks").read_text(encoding="utf-8").splitlines())
        assert probe.device_exclusive_open(slave_path) is False
    finally:
        os.close(master)


# ---------------------------------------------------------------- 裝置獨占（裁決 4）：root 或 CAP_SYS_ADMIN 模式的系統呼叫替身


class _Syscalls:
    """替換 PosixProbe 的系統呼叫 seam（_open／_close／_geteuid／_ioctl／_flock），模擬 root 或一般使用者。

    只替換 probe 實例上的屬性，不動全域 os／fcntl，避免影響 pytest 本身。
    """

    def __init__(self, *, euid: int, open_error: int | None = None, gexcl: int | None = 0,
                 flock_error: int | None = None, cap_eff: int | None = 0) -> None:
        self.euid = euid
        self.open_error = open_error
        self.gexcl = gexcl
        self.flock_error = flock_error
        self.cap_eff = cap_eff
        self.closed: list[int] = []
        self.flocked: list[tuple[int, int]] = []
        self.ioctls: list[int] = []

    def install(self, probe: Any) -> Any:
        probe._geteuid = lambda: self.euid
        probe._cap_eff = lambda: self.cap_eff
        probe._open = self._open
        probe._close = self._close
        probe._ioctl = self._ioctl
        probe._flock = self._flock
        return probe

    def _open(self, path: Any, flags: int, mode: int = 0o777, **kwargs: Any) -> int:
        if self.open_error is not None:
            raise OSError(self.open_error, os.strerror(self.open_error), str(path))
        return 99

    def _close(self, fd: int) -> None:
        self.closed.append(fd)

    def _ioctl(self, fd: int, request: int, arg: Any = 0, mutate: bool = True) -> Any:
        assert fd == 99
        self.ioctls.append(request)
        if request != LINUX_TIOCGEXCL:
            raise AssertionError(f"unexpected ioctl {request:#x}")
        if self.gexcl is None:
            raise OSError(errno.ENOTTY, "Inappropriate ioctl for device")
        if isinstance(arg, bytes):
            return struct.pack("i", self.gexcl)
        if isinstance(arg, int):
            return self.gexcl
        if isinstance(arg, bytearray):
            arg[:4] = struct.pack("i", self.gexcl)
        else:
            arg[0] = self.gexcl
        return 0

    def _flock(self, fd: int, op: int) -> None:
        assert fd == 99
        self.flocked.append((fd, op))
        if op & fcntl.LOCK_UN:
            return
        if self.flock_error is not None:
            raise BlockingIOError(self.flock_error, os.strerror(self.flock_error))


ROOT_CASES = [
    (1, None),                  # 反例：持有者設了 TIOCEXCL 卻沒取 flock，root 或 CAP_SYS_ADMIN 下仍不得判 released
    (0, errno.EWOULDBLOCK),
    (0, None),
    (None, None),               # 讀不到獨占旗標時不得只憑 flock 放行
]
ROOT_IDS = ["exclusive-flag-without-flock", "flock-held", "free", "gexcl-unsupported"]


@pytest.mark.parametrize(("gexcl", "flock_error", "expected"),
                         [case + (expected,) for case, expected in zip(ROOT_CASES, [False, False, None, None])],
                         ids=ROOT_IDS)
def test_posix_device_exclusive_root_mode_unverified(gexcl: int | None, flock_error: int | None, expected: bool | None):
    """root 判定尚未實測（SPEC-GAP）：驗證完成前，沒有持有證據時判 unknown，有持有證據時判 held，永不判 released。"""
    rc = _rc()
    assert rc.TIOCGEXCL == LINUX_TIOCGEXCL
    assert rc.ROOT_DEVICE_PROBE_VERIFIED is False
    sys_ = _Syscalls(euid=0, gexcl=gexcl, flock_error=flock_error)
    probe = sys_.install(rc.PosixProbe())
    assert probe.device_exclusive_open("/dev/ttyS9") is expected
    assert sys_.closed == [99]


@pytest.mark.parametrize(("gexcl", "flock_error", "expected"),
                         [case + (expected,) for case, expected in zip(ROOT_CASES, [False, False, True, None])],
                         ids=ROOT_IDS)
def test_posix_device_exclusive_root_mode_verified(monkeypatch: pytest.MonkeyPatch, gexcl: int | None,
                                                   flock_error: int | None, expected: bool | None):
    """root 判定驗證完成後（ROOT_DEVICE_PROBE_VERIFIED=True）：TIOCGEXCL=0 且 flock 取得到才判 released。"""
    rc = _rc()
    monkeypatch.setattr(rc, "ROOT_DEVICE_PROBE_VERIFIED", True)
    sys_ = _Syscalls(euid=0, gexcl=gexcl, flock_error=flock_error)
    probe = sys_.install(rc.PosixProbe())
    assert probe.device_exclusive_open("/dev/ttyS9") is expected
    assert sys_.closed == [99]


@pytest.mark.parametrize("verified", [False, True], ids=["unverified", "verified"])
@pytest.mark.parametrize("identity", ["root", "cap-sys-admin"])
@pytest.mark.parametrize(
    ("open_error", "gexcl", "flock_error"),
    [(None, 1, None), (None, 0, errno.EWOULDBLOCK), (None, 0, None), (errno.EBUSY, 0, None)],
    ids=["exclusive-flag", "flock-conflict", "flock-acquirable", "open-ebusy"],
)
def test_posix_device_exclusive_root_without_product_flock_premise_is_unknown(
    monkeypatch: pytest.MonkeyPatch, verified: bool, identity: str, open_error: int | None, gexcl: int,
    flock_error: int | None,
):
    """產品未在裝置 fd 上取 flock 時，root／CAP_SYS_ADMIN 下一律 unknown（含開檔 EBUSY），而且不開檔。"""
    rc = _rc()
    assert rc.PRODUCT_DEVICE_FLOCK is True
    monkeypatch.setattr(rc, "ROOT_DEVICE_PROBE_VERIFIED", verified)
    monkeypatch.setattr(rc, "PRODUCT_DEVICE_FLOCK", False)
    syscalls = _Syscalls(euid=0 if identity == "root" else 1000, open_error=open_error, gexcl=gexcl,
                         flock_error=flock_error)
    probe = syscalls.install(rc.PosixProbe())
    if identity == "cap-sys-admin":
        probe._cap_eff = lambda: 1 << 21
    assert probe.device_exclusive_open("/dev/ttyS9") is None
    assert syscalls.closed == []


@pytest.mark.parametrize("identity", ["root", "cap-sys-admin"])
def test_posix_device_exclusive_privileged_open_ebusy_is_held_when_premise_holds(identity: str):
    """對照：前提成立時，root／CAP_SYS_ADMIN 下開檔 EBUSY 仍判 held。"""
    rc = _rc()
    assert rc.PRODUCT_DEVICE_FLOCK is True
    syscalls = _Syscalls(euid=0 if identity == "root" else 1000, open_error=errno.EBUSY)
    probe = syscalls.install(rc.PosixProbe())
    if identity == "cap-sys-admin":
        probe._cap_eff = lambda: 1 << 21
    assert probe.device_exclusive_open("/dev/ttyS9") is False


@pytest.mark.parametrize(
    ("open_error", "flock_error", "expected"),
    [
        (errno.EBUSY, None, False),
        (None, errno.EWOULDBLOCK, False),
        (None, None, True),
        (errno.ENOENT, None, None),
        (errno.EACCES, None, None),
    ],
    ids=["ebusy", "flock-held", "free", "missing", "no-permission"],
)
def test_posix_device_exclusive_non_root_mode(open_error: int | None, flock_error: int | None, expected: bool | None):
    sys_ = _Syscalls(euid=1000, open_error=open_error, flock_error=flock_error)
    probe = sys_.install(_rc().PosixProbe())
    assert probe.device_exclusive_open("/dev/ttyS9") is expected
    assert sys_.closed == ([] if open_error is not None else [99])
    assert sys_.ioctls == []


def test_posix_device_exclusive_non_root_cap_sys_admin_uses_verified_gate(monkeypatch: pytest.MonkeyPatch):
    rc = _rc()
    cap_eff = 1 << 21
    monkeypatch.setattr(rc, "ROOT_DEVICE_PROBE_VERIFIED", False)
    unverified_syscalls = _Syscalls(euid=1000, gexcl=0, cap_eff=cap_eff)
    unverified = unverified_syscalls.install(rc.PosixProbe())
    assert unverified.device_exclusive_open("/dev/ttyS9") is None
    assert unverified_syscalls.ioctls == [LINUX_TIOCGEXCL]

    monkeypatch.setattr(rc, "ROOT_DEVICE_PROBE_VERIFIED", True)
    verified_syscalls = _Syscalls(euid=1000, gexcl=0, cap_eff=cap_eff)
    verified = verified_syscalls.install(rc.PosixProbe())
    assert verified.device_exclusive_open("/dev/ttyS9") is True
    assert verified_syscalls.ioctls == [LINUX_TIOCGEXCL]


def test_posix_device_exclusive_non_root_cap_sys_admin_honors_exclusive_flag():
    syscalls = _Syscalls(euid=1000, gexcl=1, cap_eff=1 << 21)
    probe = syscalls.install(_rc().PosixProbe())
    assert probe.device_exclusive_open("/dev/ttyS9") is False
    assert syscalls.ioctls == [LINUX_TIOCGEXCL]


def test_posix_device_exclusive_non_root_unknown_capability_is_unknown():
    syscalls = _Syscalls(euid=1000, cap_eff=None)
    probe = syscalls.install(_rc().PosixProbe())
    assert probe.device_exclusive_open("/dev/ttyS9") is None
    assert syscalls.closed == []
    assert syscalls.ioctls == []


# ---------------------------------------------------------------- 整合：真實 PosixProbe 串起 verify_released


def test_verify_released_with_real_posix_probe(tmp_path: Path):
    rc = _rc()
    spec_cls = importlib.import_module("tools.stage3.ab_manifest").ReleaseSpec
    sock = tmp_path / "sw.sock"
    lock = tmp_path / "serialwrapd.lock"
    code = (
        "import fcntl,os,socket,sys,time\n"
        "s=socket.socket(socket.AF_UNIX); s.bind(sys.argv[1]); s.listen(4)\n"
        "fd=os.open(sys.argv[2], os.O_RDWR|os.O_CREAT, 0o600); fcntl.flock(fd, fcntl.LOCK_EX)\n"
        "print('ready', flush=True); time.sleep(30)\n"
    )
    child = subprocess.Popen([sys.executable, "-c", code, str(sock), str(lock)], stdout=subprocess.PIPE, text=True)
    try:
        assert child.stdout.readline().strip() == "ready"
        spec = spec_cls(timeout_s=5.0, poll_s=0.1, endpoints=(str(sock),), device_paths=(), lock_paths=(str(lock),),
                        device_open_probe=False, accept_unreadable_holders=False)
        snap = rc.PreStopSnapshot(child.pid, (), (str(tmp_path / "no-such-daemon"),), (str(sock),), (), (str(lock),), 0.0)
        held_probe = rc.PosixProbe()
        _proc_view(held_probe, tmp_path, (child.pid,))
        held = rc.verify_released(snap, dataclasses.replace(spec, timeout_s=0.3), probe=held_probe)
        assert held.released is False
        assert {c.name for c in held.checks if c.status == "held"} >= {"daemon_pid", "endpoint", "lock"}

        def kill_soon() -> None:
            time.sleep(0.3)
            child.kill()
            child.wait()
            if sock.exists():
                sock.unlink()

        killer = threading.Thread(target=kill_soon)
        killer.start()
        released_probe = rc.PosixProbe()
        _proc_view(released_probe, tmp_path, (child.pid,))
        result = rc.verify_released(snap, spec, probe=released_probe)
        killer.join()
        assert result.released is True, [(c.name, c.target, c.status, c.detail) for c in result.checks]
        assert result.elapsed_s < 5.0
    finally:
        if child.poll() is None:
            child.kill()
            child.wait()


# ---------------------------------------------------------------- 2026-12-01 裁決（5B-1 第 3 項）：依啟動時間排除


def _write_proc_starttime(process: Path, starttime: object, *, comm: str = "daemon") -> None:
    """寫入 /proc/<pid>/stat；第 22 欄是 boot-relative clock ticks 的啟動時間。"""
    pid = process.name
    fields_3_to_21 = f"S 1 {pid} {pid} 0 -1 4194560 100 0 0 0 1 2 0 0 20 0 1 0"
    (process / "stat").write_text(f"{pid} ({comm}) {fields_3_to_21} {starttime} 1000000 100\n", encoding="utf-8")


def _stat_starttime(pid: int | str) -> int:
    return int(Path(f"/proc/{pid}/stat").read_text(encoding="utf-8").rpartition(")")[2].split()[19])


@pytest.mark.parametrize("comm", ["daemon", "x) 9 9 (y"], ids=["plain", "paren-in-comm"])
def test_posix_scan_excludes_unreadable_started_before_run(tmp_path: Path, monkeypatch: pytest.MonkeyPatch, comm: str):
    rc = _rc()
    probe, process = _make_unreadable_exe_process(tmp_path, monkeypatch)
    _write_proc_starttime(process, 100, comm=comm)
    scan = probe.scan_by_exe(("/expected/daemon",), not_before=101)
    assert isinstance(scan, rc.ExeScan)
    assert scan.pids == ()
    assert scan.excluded == (rc.ExcludedProcess(321, comm, 100),)
    # 既有語意不變：不帶 not_before 時同一候選仍使整體掃描不明。
    assert probe.pids_by_exe(("/expected/daemon",)) is None
    assert probe.scan_by_exe(("/expected/daemon",), not_before=None) is None


@pytest.mark.parametrize("starttime", [101, 150], ids=["equal", "after"])
def test_posix_scan_unreadable_started_at_or_after_run_is_unknown(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, starttime: int
):
    probe, process = _make_unreadable_exe_process(tmp_path, monkeypatch)
    _write_proc_starttime(process, starttime)
    assert probe.scan_by_exe(("/expected/daemon",), not_before=101) is None


@pytest.mark.parametrize(
    "variant",
    ["missing", "directory", "non-integer", "negative", "underscore", "plus-sign", "truncated", "no-paren", "not-before-none"],
)
def test_posix_scan_unreadable_starttime_is_unknown(tmp_path: Path, monkeypatch: pytest.MonkeyPatch, variant: str):
    probe, process = _make_unreadable_exe_process(tmp_path, monkeypatch)
    stat_path = process / "stat"
    not_before: int | None = 10**9
    if variant == "directory":
        stat_path.mkdir()  # 讀取時為 OSError
    elif variant == "non-integer":
        _write_proc_starttime(process, "abc")
    elif variant == "negative":
        _write_proc_starttime(process, -5)
    elif variant == "underscore":
        _write_proc_starttime(process, "1_00")
    elif variant == "plus-sign":
        _write_proc_starttime(process, "+100")
    elif variant == "truncated":
        stat_path.write_text("321 (daemon) S 1 321 321\n", encoding="utf-8")
    elif variant == "no-paren":
        stat_path.write_text("321 daemon S 1 321 321 0 -1 4194560 100 0 0 0 1 2 0 0 20 0 1 0 100 1000000 100\n", encoding="utf-8")
    elif variant == "not-before-none":
        _write_proc_starttime(process, 100)
        not_before = None
    assert probe.scan_by_exe(("/expected/daemon",), not_before=not_before) is None


def test_posix_scan_starttime_does_not_affect_readable_exe(tmp_path: Path):
    """exe 讀得到的程序照舊比對，不受 not_before 影響（裁決條件 4）。"""
    rc = _rc()
    probe = rc.PosixProbe()
    sleep_bin = shutil.which("sleep")
    assert sleep_bin, "需要 sleep 可執行檔"
    copied = tmp_path / "serialwrapd"
    shutil.copy2(sleep_bin, copied)
    child = subprocess.Popen([str(copied), "30"])
    _proc_view(probe, tmp_path, (child.pid,))
    try:
        assert _wait_until(lambda: child.pid in (probe.pids_by_exe((str(copied),)) or ()))
        for not_before in (0, 2**62):
            scan = probe.scan_by_exe((str(copied),), not_before=not_before)
            assert scan is not None and scan.pids == (child.pid,) and scan.excluded == ()
        other = probe.scan_by_exe(("/expected/daemon",), not_before=2**62)
        assert other is not None and other.pids == () and other.excluded == ()
    finally:
        child.kill()
        child.wait()


def test_posix_boot_ticks_now_matches_proc_starttime_clock():
    """not_before 與 /proc/<pid>/stat 第 22 欄必須是同一個時鐘（裁決條件 1）。"""
    rc = _rc()
    own_start = _stat_starttime("self")
    not_before = rc.boot_ticks_now()
    child = subprocess.Popen([sys.executable, "-c", "import time; time.sleep(30)"])
    try:
        assert isinstance(not_before, int)
        assert own_start < not_before <= _stat_starttime(child.pid)
    finally:
        child.kill()
        child.wait()


@pytest.mark.parametrize(
    ("clock", "ticks", "expected"),
    [
        (12.349, 100, 1234),
        (0.0, 100, 0),
        (12.349, 1000, 12349),
        (OSError(errno.EINVAL, "clock"), 100, None),
        (12.349, OSError(errno.EINVAL, "sysconf"), None),
        (12.349, ValueError("sysconf"), None),
        (12.349, 0, None),
        (12.349, -1, None),
        (-1.0, 100, None),
        (float("nan"), 100, None),
        (float("inf"), 100, None),
    ],
    ids=[
        "floor", "zero", "hz-1000", "clock-oserror", "sysconf-oserror", "sysconf-valueerror", "ticks-zero",
        "ticks-negative", "clock-negative", "clock-nan", "clock-inf",
    ],
)
def test_posix_boot_ticks_now_uses_boottime(monkeypatch: pytest.MonkeyPatch, clock: Any, ticks: Any, expected: int | None):
    """以 CLOCK_BOOTTIME × SC_CLK_TCK 向下取整；同一 tick 內稍後啟動的程序因此不會被排除。"""
    rc = _rc()
    clock_ids: list[object] = []

    def fake_clock_gettime(clock_id: object) -> float:
        clock_ids.append(clock_id)
        if isinstance(clock, BaseException):
            raise clock
        return clock

    def fake_sysconf(name: object) -> int:
        if name not in ("SC_CLK_TCK", os.sysconf_names["SC_CLK_TCK"]):
            raise ValueError(name)
        if isinstance(ticks, BaseException):
            raise ticks
        return ticks

    monkeypatch.setattr(rc.time, "clock_gettime", fake_clock_gettime)
    monkeypatch.setattr(rc.os, "sysconf", fake_sysconf)
    assert rc.boot_ticks_now() == expected
    if expected is not None:
        assert clock_ids == [time.CLOCK_BOOTTIME]


def test_posix_boot_ticks_now_without_boottime_is_none(monkeypatch: pytest.MonkeyPatch):
    rc = _rc()
    monkeypatch.delattr(rc.time, "CLOCK_BOOTTIME")
    assert rc.boot_ticks_now() is None


# ---------------------------------------------------------------- 已結束的行程（殭屍、掃描中消失）不算不明


def _make_exited_process(
    tmp_path: Path,
    threads: dict[int, str],
    *,
    pid: int = 321,
    cmdline: bytes = b"",
    comm: str = "daemon",
) -> tuple[Any, Path]:
    """合成一個映像不可讀（沒有 exe 連結）、與本工具同 UID、啟動於 tick 200 的行程。

    threads 是 task/ 內各執行緒的狀態；主執行緒的狀態同時寫進行程的 stat。
    """
    tmp_path.mkdir(parents=True, exist_ok=True)
    probe = _fake_probe(tmp_path)
    process = Path(probe._PROC_ROOT) / str(pid)
    process.mkdir(parents=True)
    (process / "cmdline").write_bytes(cmdline)
    euid = os.geteuid()
    (process / "status").write_text(f"Name:\tdaemon\nUid:\t{euid} {euid} {euid} {euid}\n", encoding="utf-8")
    fields_3_to_21 = f"{threads[pid]} 1 {pid} {pid} 0 -1 4194560 100 0 0 0 1 2 0 0 20 0 1 0"
    (process / "stat").write_text(f"{pid} ({comm}) {fields_3_to_21} 200 1000000 100\n", encoding="utf-8")
    (process / "task").mkdir()
    for tid, state in threads.items():
        # 欄位沿用核心的實際格式，含 tpgid -1 這類負值。
        thread = process / "task" / str(tid)
        thread.mkdir()
        line = f"{tid} ({comm}) {state} 1 {pid} {pid} 0 -1 4194560 100 0 0 0 1 2 0 0 20 0 1 0 200 0 0\n"
        (thread / "stat").write_text(line, encoding="utf-8")
    return probe, process


@pytest.mark.parametrize("not_before", [0, None], ids=["with_not_before", "without_not_before"])
def test_posix_scan_ignores_real_zombie_child(tmp_path: Path, not_before: int | None):
    """父行程還沒回收的子行程沒有記憶體與 fd：不算殘留、不算不明，也不列進 excluded。"""
    rc = _rc()
    probe = rc.PosixProbe()
    pid = os.posix_spawn(sys.executable, [sys.executable, "-c", "pass"], os.environ)
    try:
        os.waitid(os.P_PID, pid, os.WEXITED | os.WNOWAIT)  # 等到子行程結束但不回收
        assert Path(f"/proc/{pid}/stat").read_text(encoding="utf-8").rpartition(")")[2].split()[0] == "Z"
        _proc_view(probe, tmp_path, (pid,))
        # 0：啟動時間不早於本次執行；極大值：啟動時間早於本次執行，原本會列進 excluded。
        bounds = (None,) if not_before is None else (not_before, 2**62)
        for bound in bounds:
            assert probe.scan_by_exe(("/expected/daemon",), not_before=bound) == rc.ExeScan(pids=(), excluded=())
    finally:
        os.waitpid(pid, 0)


def test_posix_scan_zombie_leader_with_live_thread_is_unknown(tmp_path: Path, monkeypatch: pytest.MonkeyPatch):
    """主執行緒先結束、其他執行緒仍在跑的行程還可能握著裝置與鎖，不得只看主執行緒就放行。"""
    for index, state in enumerate(("S", "R", "D", "T", "t", "I", "z", "x")):
        probe, process = _make_exited_process(tmp_path / str(index), {321: "Z"})
        _write_stat(process / "task", 322, "a) Z (b", state, 1)
        for not_before in (None, 101):
            assert probe.scan_by_exe(("/expected/daemon",), not_before=not_before) is None, state

    # 列出執行緒之後、讀完之前才出現的新執行緒，也不得漏看。
    probe, process = _make_exited_process(tmp_path / "late-thread", {321: "Z"})
    leader_stat = process / "task" / "321" / "stat"
    original_read_bytes = Path.read_bytes

    def read_then_spawn(path: Path) -> bytes:
        raw = original_read_bytes(path)
        if path == leader_stat:
            _write_stat(process / "task", 322, "daemon", "S", 1)
        return raw

    monkeypatch.setattr(Path, "read_bytes", read_then_spawn)
    assert probe.scan_by_exe(("/expected/daemon",), not_before=None) is None

    # 非主執行緒做 execve 會接手主執行緒的 tid，舊主執行緒改掛在它原本的 tid 下：
    # 不得把換手前的主執行緒與換手後的舊主執行緒拼成「全部結束」。
    probe, process = _make_exited_process(tmp_path / "exec-swap", {321: "Z", 322: "R"})
    other_stat = process / "task" / "322" / "stat"

    def swap_then_read(path: Path) -> bytes:
        if path == other_stat:
            _write_stat(process / "task", 321, "daemon", "R", 1)
            _write_stat(process / "task", 322, "daemon", "X", 1)
        return original_read_bytes(path)

    monkeypatch.setattr(Path, "read_bytes", swap_then_read)
    assert probe.scan_by_exe(("/expected/daemon",), not_before=None) is None


@pytest.mark.parametrize(
    "variant", ["no_task_dir", "empty_task_dir", "stat_missing", "stat_malformed", "stat_denied"]
)
def test_posix_scan_zombie_with_unreadable_threads_is_unknown(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, variant: str
):
    probe, process = _make_exited_process(tmp_path, {321: "Z", 322: "Z"})
    task = process / "task"
    broken = task / "322" / "stat"
    contents: tuple[str | None, ...] = (None,)
    if variant == "no_task_dir":
        shutil.rmtree(task)
    elif variant == "empty_task_dir":
        shutil.rmtree(task)
        task.mkdir()
    elif variant == "stat_missing":
        broken.unlink()
    elif variant == "stat_malformed":
        contents = (
            "",
            "322 daemon Z 1 0 0 0\n",  # 沒有括號
            "322 (daemon)\n",  # 沒有狀態
            "322 (daemon) Z\n",  # 只有狀態
            "999 (daemon) Z 1 0 0 0\n",  # tid 與目錄名不符
            "322 (daemon) Zombie 1 0 0 0\n",
            "322 (daemon) Z not-a-ppid\n",  # ppid 不是整數
            "322 (daemon) Z -1 0 0 0\n",  # ppid 是負值
            "322 (daemon) Z +1 0 0 0\n",  # 以下三列：int() 收得下、核心不會這樣寫
            "322 (daemon) Z 1_0 0 0 0\n",
            "322 (daemon) Z \u0661 0 0 0\n",
            "322 (daemon) Z 1 garbage 0 0\n",  # 後段欄位不是整數
            "322 (daemon) Z 1 0 - 0\n",
            "322 (daemon) Z 1 0 --1 0\n",
        )
    elif variant == "stat_denied":
        original_read_bytes = Path.read_bytes

        def denied(path: Path) -> bytes:
            if path == broken:
                raise PermissionError(errno.EACCES, "permission denied", str(path))
            return original_read_bytes(path)

        monkeypatch.setattr(Path, "read_bytes", denied)
    for content in contents:
        if content is not None:
            broken.write_text(content, encoding="utf-8")
        for not_before in (None, 101):
            assert probe.scan_by_exe(("/expected/daemon",), not_before=not_before) is None, content


def test_posix_scan_skips_process_that_vanishes_during_check(tmp_path: Path):
    """讀到 exe 不可讀之後整個行程目錄消失：行程剛結束，略過，不得讓整次掃描不明。"""
    rc = _rc()
    empty = rc.ExeScan(pids=(), excluded=())
    # 讀完 cmdline 之後、查執行緒之前結束。
    for index, not_before in enumerate((None, 101)):
        probe, process = _make_exited_process(tmp_path / f"early{index}", {321: "R"})

        def vanish_then_euid(process: Path = process) -> int:
            shutil.rmtree(process, ignore_errors=True)
            return os.geteuid()

        probe._geteuid = vanish_then_euid
        assert probe.scan_by_exe(("/expected/daemon",), not_before=not_before) == empty
        assert not process.exists()

    # 查執行緒時還活著、讀啟動時間時才結束。
    probe, process = _make_exited_process(tmp_path / "late", {321: "R"})
    read_starttime = probe._read_starttime

    def vanish_then_read(proc_dir: str, pid: int) -> tuple[str, int] | None:
        shutil.rmtree(proc_dir)
        return read_starttime(proc_dir, pid)

    probe._read_starttime = vanish_then_read
    assert probe.scan_by_exe(("/expected/daemon",), not_before=101) == empty
    assert not process.exists()


@pytest.mark.parametrize(
    "threads",
    [{321: "Z"}, {321: "Z", 322: "Z", 323: "Z"}, {321: "Z", 322: "X"}],
    ids=["single", "multi", "dead_X"],
)
def test_posix_scan_ignores_synthetic_zombie_all_threads(tmp_path: Path, threads: dict[int, str]):
    rc = _rc()
    # comm 內含右括號與看起來像狀態欄的字元；解析必須以最後一個右括號為界。
    probe, _ = _make_exited_process(tmp_path, threads, comm="a) R (b c")
    for not_before in (None, 101, 10**9):
        assert probe.scan_by_exe(("/expected/daemon",), not_before=not_before) == rc.ExeScan(pids=(), excluded=())


def test_posix_scan_zombie_state_does_not_hide_match(tmp_path: Path):
    """命令列對得上本側 daemon 的行程仍列為殘留，不因執行緒全部結束而放行。"""
    probe, _ = _make_exited_process(tmp_path, {321: "Z"}, cmdline=b"/opt/daemon\0")
    for not_before in (None, 101):
        scan = probe.scan_by_exe(("/opt/daemon",), not_before=not_before)
        assert scan is not None and scan.pids == (321,) and scan.excluded == ()


# ---------------------------------------------------------------- 2026-12-23 裁決：殘留掃描排除執行中的 setuid 程式
#
# 情況表（exe 讀不到、啟動時間不早於 not_before；本工具 UID 為 1000）：
#   R1 real＝本工具 UID、其餘三欄都不同，映像檢查已通過 → 排除並留證據（pid、comm、starttime、四個 UID、理由）
#   R2 同 R1，映像檢查沒做或結果不明 → unknown
#   R3 四欄都等於本工具 UID → unknown
#   R4 real 與 effective 都等於本工具 UID，saved 或 fs 不同 → unknown
#   R5 status 讀不到、欄位不足或格式錯 → unknown
#   R6 同 R1，但 exe 讀得到且是受測映像 → 照舊列為殘留
#   R7 掃描途中 UID 改變（兩次讀取不一致）→ unknown

_SETUID_NOT_BEFORE = 101
_SETUID_MATCH = ("/expected/daemon",)


def _setuid_candidate(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    *,
    uids: str = "1000 0 0 0",
    starttime: object = 150,
    comm: str = "sudo",
) -> tuple[Any, Path]:
    """exe 讀不到、cmdline 不相符、啟動於 not_before 之後的候選程序；本工具的 real／effective UID 都是 1000。"""
    probe, process = _make_unreadable_exe_process(tmp_path, monkeypatch, cmdline=b"/usr/bin/sudo\0-n\0")
    (process / "status").write_text(f"Name:\t{comm}\nUid:\t{uids}\n", encoding="utf-8")
    if starttime is not None:
        _write_proc_starttime(process, starttime, comm=comm)
    probe._geteuid = lambda: 1000
    probe._getuid = lambda: 1000
    return probe, process


@pytest.mark.parametrize("not_before", [_SETUID_NOT_BEFORE, None], ids=["with-not-before", "without-not-before"])
@pytest.mark.parametrize(
    "uids",
    [(1000, 0, 0, 0), (1000, 2000, 2001, 2002), (1000, 0, 1, 2)],
    ids=["sudo-shape", "all-distinct", "mixed"],
)
def test_posix_scan_excludes_uid_switched_process_when_image_verified(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, uids: tuple[int, int, int, int], not_before: int | None
):
    """R1：映像檢查已通過時排除，並把 pid、comm、starttime、四個 UID 與理由留在掃描結果。"""
    rc = _rc()
    probe, _ = _setuid_candidate(tmp_path, monkeypatch, uids=" ".join(str(uid) for uid in uids))
    scan = probe.scan_by_exe(_SETUID_MATCH, not_before=not_before, image_checked=True)
    assert scan == rc.ExeScan(
        pids=(),
        excluded=(rc.ExcludedProcess(321, "sudo", 150, uids=uids, reason=rc.EXCLUDE_UID_SWITCHED),),
    )


def test_posix_scan_uid_switched_comm_with_parentheses_is_kept_verbatim(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
):
    rc = _rc()
    probe, _ = _setuid_candidate(tmp_path, monkeypatch, comm="x) 9 9 (y")
    scan = probe.scan_by_exe(_SETUID_MATCH, not_before=_SETUID_NOT_BEFORE, image_checked=True)
    assert scan is not None and [item.comm for item in scan.excluded] == ["x) 9 9 (y"]
    assert scan.excluded[0].reason == rc.EXCLUDE_UID_SWITCHED


@pytest.mark.parametrize("kwargs", [{}, {"image_checked": False}], ids=["not-passed", "false"])
def test_posix_scan_uid_switched_process_is_unknown_without_image_check(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, kwargs: dict[str, Any]
):
    """R2：映像檢查沒做（沒有傳）或結果不明（False）時不得排除。"""
    probe, _ = _setuid_candidate(tmp_path, monkeypatch)
    assert probe.scan_by_exe(_SETUID_MATCH, not_before=_SETUID_NOT_BEFORE, **kwargs) is None
    assert probe.pids_by_exe(_SETUID_MATCH) is None


@pytest.mark.parametrize("image_checked", [None, 1, "yes", 0], ids=["none", "int-one", "string", "int-zero"])
def test_posix_scan_image_checked_must_be_boolean_true(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, image_checked: object
):
    """只有布林 True 才算映像檢查已通過；其他真值或 None 一律當成沒確認。"""
    probe, _ = _setuid_candidate(tmp_path, monkeypatch)
    assert probe.scan_by_exe(_SETUID_MATCH, not_before=_SETUID_NOT_BEFORE, image_checked=image_checked) is None


def test_posix_scan_all_four_uids_equal_to_harness_is_unknown(tmp_path: Path, monkeypatch: pytest.MonkeyPatch):
    """R3：四欄都等於本工具 UID 的程序可能就是本次 run 的 daemon，照舊不明。"""
    probe, _ = _setuid_candidate(tmp_path, monkeypatch, uids="1000 1000 1000 1000")
    assert probe.scan_by_exe(_SETUID_MATCH, not_before=_SETUID_NOT_BEFORE, image_checked=True) is None


@pytest.mark.parametrize(
    "uids",
    ["1000 1000 0 1000", "1000 1000 1000 0", "1000 1000 0 0"],
    ids=["saved-differs", "fs-differs", "saved-and-fs-differ"],
)
def test_posix_scan_real_and_effective_equal_harness_is_unknown(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, uids: str
):
    """R4：real 與 effective 都等於本工具 UID，saved 或 fs 不同，仍不明。"""
    probe, _ = _setuid_candidate(tmp_path, monkeypatch, uids=uids)
    assert probe.scan_by_exe(_SETUID_MATCH, not_before=_SETUID_NOT_BEFORE, image_checked=True) is None


@pytest.mark.parametrize(
    "uids",
    ["1000 0 1000 0", "1000 0 0 1000", "0 1000 0 0", "0 0 1000 0", "0 0 0 1000"],
    ids=["saved-equals", "fs-equals", "real-differs-effective-equals", "real-differs-saved-equals",
         "real-differs-fs-equals"],
)
def test_posix_scan_any_other_uid_field_equal_to_harness_is_unknown(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, uids: str
):
    """排除條件是「real 等於本工具 UID，且其餘三欄全都不同」；少一項都不排除。"""
    probe, _ = _setuid_candidate(tmp_path, monkeypatch, uids=uids)
    assert probe.scan_by_exe(_SETUID_MATCH, not_before=_SETUID_NOT_BEFORE, image_checked=True) is None


@pytest.mark.parametrize(
    "variant",
    ["unreadable", "malformed", "three-fields", "five-fields", "negative", "missing-line", "duplicate-line", "non-decimal"],
)
def test_posix_scan_uid_switched_status_unusable_is_unknown(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, variant: str
):
    """R5：status 讀不到、欄位不足或格式錯，都不得排除。"""
    probe, process = _setuid_candidate(tmp_path, monkeypatch)
    status = process / "status"
    if variant == "unreadable":
        original_read_text = Path.read_text

        def denied(path: Path, *args: Any, **kwargs: Any) -> str:
            if path == status:
                raise PermissionError(errno.EACCES, "permission denied", str(path))
            return original_read_text(path, *args, **kwargs)

        monkeypatch.setattr(Path, "read_text", denied)
    else:
        contents = {
            "malformed": "Name:\tsudo\nUid:\tmalformed\n",
            "three-fields": "Name:\tsudo\nUid:\t1000 0 0\n",
            "five-fields": "Name:\tsudo\nUid:\t1000 0 0 0 0\n",
            "negative": "Name:\tsudo\nUid:\t1000 -1 0 0\n",
            "missing-line": "Name:\tsudo\n",
            "duplicate-line": "Name:\tsudo\nUid:\t1000 0 0 0\nUid:\t1000 0 0 0\n",
            "non-decimal": "Name:\tsudo\nUid:\t1000 0x0 0 0\n",
        }
        status.write_text(contents[variant], encoding="utf-8")
    assert probe.scan_by_exe(_SETUID_MATCH, not_before=_SETUID_NOT_BEFORE, image_checked=True) is None


def test_posix_scan_uid_switched_process_with_readable_matching_exe_is_still_leak(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
):
    """R6：exe 讀得到且是受測映像的程序，即使四欄 UID 呈 setuid 狀態也照舊列為殘留，不因此被排除。"""
    rc = _rc()
    probe = _fake_probe(tmp_path)
    image = tmp_path / "daemon-image"
    image.write_text("fixture", encoding="utf-8")
    process = Path(probe._PROC_ROOT) / "321"
    process.mkdir(parents=True)
    (process / "exe").symlink_to(image)
    (process / "cmdline").write_bytes(b"/unrelated\0")
    (process / "status").write_text("Name:\tdaemon\nUid:\t1000 0 0 0\n", encoding="utf-8")
    _write_proc_starttime(process, 150)
    probe._geteuid = lambda: 1000
    probe._getuid = lambda: 1000
    for image_checked in (True, False):
        scan = probe.scan_by_exe((str(image),), not_before=_SETUID_NOT_BEFORE, image_checked=image_checked)
        assert scan == rc.ExeScan(pids=(321,), excluded=()), image_checked


def test_posix_scan_uid_change_during_scan_is_unknown(tmp_path: Path, monkeypatch: pytest.MonkeyPatch):
    """R7：掃描途中該程序的 UID 改變（兩次讀取不一致）就不明，不得依第一次讀到的值排除。"""
    probe, _ = _setuid_candidate(tmp_path, monkeypatch)
    reads = [(1000, 0, 0, 0), (1000, 1000, 1000, 1000)]
    calls: list[str] = []

    def changing(proc_dir: str) -> tuple[int, int, int, int]:
        calls.append(proc_dir)
        return reads[min(len(calls), len(reads)) - 1]

    probe._status_uids = changing
    assert probe.scan_by_exe(_SETUID_MATCH, not_before=_SETUID_NOT_BEFORE, image_checked=True) is None
    assert len(calls) >= 2, "排除前必須再讀一次 UID 確認沒有改變"


def test_posix_scan_uid_second_read_unreadable_is_unknown(tmp_path: Path, monkeypatch: pytest.MonkeyPatch):
    probe, _ = _setuid_candidate(tmp_path, monkeypatch)
    answers: list[tuple[int, int, int, int] | None] = [(1000, 0, 0, 0), None]
    probe._status_uids = lambda proc_dir: answers.pop(0) if len(answers) > 1 else answers[0]
    assert probe.scan_by_exe(_SETUID_MATCH, not_before=_SETUID_NOT_BEFORE, image_checked=True) is None


def test_posix_scan_uid_stable_reads_still_exclude(tmp_path: Path, monkeypatch: pytest.MonkeyPatch):
    """R7 的反面：兩次讀取一致（多讀幾次也一樣）才排除。"""
    rc = _rc()
    probe, _ = _setuid_candidate(tmp_path, monkeypatch)
    calls: list[str] = []

    def stable(proc_dir: str) -> tuple[int, int, int, int]:
        calls.append(proc_dir)
        return (1000, 0, 0, 0)

    probe._status_uids = stable
    scan = probe.scan_by_exe(_SETUID_MATCH, not_before=_SETUID_NOT_BEFORE, image_checked=True)
    assert scan is not None and [item.pid for item in scan.excluded] == [321]
    assert scan.excluded[0].reason == rc.EXCLUDE_UID_SWITCHED
    assert len(calls) >= 2


@pytest.mark.parametrize("starttime", [None, "abc", -5], ids=["missing", "non-integer", "negative"])
def test_posix_scan_uid_switched_without_starttime_is_unknown(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, starttime: object
):
    """證據要有 starttime；讀不到或格式錯就不能排除。"""
    probe, _ = _setuid_candidate(tmp_path, monkeypatch, starttime=starttime)
    assert probe.scan_by_exe(_SETUID_MATCH, not_before=_SETUID_NOT_BEFORE, image_checked=True) is None


@pytest.mark.parametrize(
    ("euid", "ruid"),
    [(0, 0), (1000, 1001), (1001, 1000)],
    ids=["root-harness", "euid-differs-from-ruid", "ruid-differs-from-euid"],
)
def test_posix_scan_uid_rule_requires_plain_nonroot_harness(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, euid: int, ruid: int
):
    """本工具是 root，或 effective 與 real UID 不同時，沒有單一「本工具 UID」可比，維持不明。"""
    probe, _ = _setuid_candidate(tmp_path, monkeypatch)
    probe._geteuid = lambda: euid
    probe._getuid = lambda: ruid
    assert probe.scan_by_exe(_SETUID_MATCH, not_before=_SETUID_NOT_BEFORE, image_checked=True) is None


def test_posix_scan_uid_switched_started_before_run_keeps_old_exclusion(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
):
    """啟動於 not_before 之前的程序照 2026-12-01 規則排除，不需要映像檢查，證據格式不變。"""
    rc = _rc()
    probe, _ = _setuid_candidate(tmp_path, monkeypatch, starttime=100)
    for kwargs in ({}, {"image_checked": False}, {"image_checked": True}):
        scan = probe.scan_by_exe(_SETUID_MATCH, not_before=_SETUID_NOT_BEFORE, **kwargs)
        assert scan == rc.ExeScan(pids=(), excluded=(rc.ExcludedProcess(321, "sudo", 100),)), kwargs
        assert scan.excluded[0].uids is None


def test_posix_scan_uid_switched_process_does_not_hide_other_unknown(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
):
    """同一次掃描另有無法排除的候選時，整體仍不明；被排除的 setuid 程序不能掩蓋它。"""
    probe, _ = _setuid_candidate(tmp_path, monkeypatch)
    other = Path(probe._PROC_ROOT) / "322"
    other.mkdir()
    (other / "cmdline").write_bytes(b"/usr/bin/other\0")
    (other / "status").write_text("Name:\tother\nUid:\t1000 1000 1000 1000\n", encoding="utf-8")
    _write_proc_starttime(other, 150, comm="other")
    original_readlink = os.readlink

    def denied(path: Any, *args: Any, **kwargs: Any) -> str:
        if os.fspath(path) == str(other / "exe"):
            raise PermissionError(errno.EACCES, "permission denied", str(path))
        return original_readlink(path, *args, **kwargs)

    monkeypatch.setattr(os, "readlink", denied)
    assert probe.scan_by_exe(_SETUID_MATCH, not_before=_SETUID_NOT_BEFORE, image_checked=True) is None


# ---------------------------------------------------------------- 映像檢查結果（launch_images_verified）與快照旗標


def _plain_image(tmp_path: Path, name: str = "daemon-image") -> Path:
    target = tmp_path / name
    target.write_text("fixture", encoding="utf-8")
    target.chmod(0o755)
    return target


def _no_capability(monkeypatch: pytest.MonkeyPatch) -> None:
    """tmp 檔案系統可能沒有 xattr 支援；固定成「確認沒有 security.capability」，讓測試不依賴 runner 的檔案系統。"""

    def absent(path: Any, name: str, *args: Any, **kwargs: Any) -> bytes:
        raise OSError(errno.ENODATA, "no data")

    monkeypatch.setattr(os, "getxattr", absent, raising=False)


def test_posix_launch_images_verified_true_for_plain_existing_images(tmp_path: Path, monkeypatch: pytest.MonkeyPatch):
    _no_capability(monkeypatch)
    first, second = _plain_image(tmp_path, "a"), _plain_image(tmp_path, "b")
    assert _rc().launch_images_verified((str(first), str(second))) is True


def test_posix_launch_images_verified_false_without_images(tmp_path: Path, monkeypatch: pytest.MonkeyPatch):
    _no_capability(monkeypatch)
    assert _rc().launch_images_verified(()) is False


def test_posix_launch_images_verified_false_when_an_image_is_missing(tmp_path: Path, monkeypatch: pytest.MonkeyPatch):
    """映像不存在時無法確認它沒有 setuid 或 capability；既有啟動鏈檢查會略過它，這裡必須回 False。"""
    _no_capability(monkeypatch)
    present = _plain_image(tmp_path)
    assert _rc().launch_images_verified((str(present), str(tmp_path / "missing"))) is False


@pytest.mark.parametrize(
    ("mode", "special_bit"),
    [(0o4755, stat.S_ISUID), (0o2755, stat.S_ISGID)],
    ids=["setuid", "setgid"],
)
def test_posix_launch_images_verified_false_for_privilege_bits(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, mode: int, special_bit: int
):
    _no_capability(monkeypatch)
    target = _plain_image(tmp_path)
    try:
        target.chmod(mode)
    except OSError as exc:
        pytest.skip(f"檔案系統不支援特殊權限位元：{exc}")
    if not target.stat().st_mode & special_bit:
        pytest.skip("檔案系統沒有保留特殊權限位元")
    assert _rc().launch_images_verified((str(target),)) is False


def test_posix_launch_images_verified_false_for_file_capability(tmp_path: Path, monkeypatch: pytest.MonkeyPatch):
    target = _plain_image(tmp_path)
    monkeypatch.setattr(os, "getxattr", lambda path, name, *a, **k: b"\x01\x00", raising=False)
    assert _rc().launch_images_verified((str(target),)) is False


@pytest.mark.parametrize("err", [errno.EIO, errno.EACCES], ids=["eio", "eacces"])
def test_posix_launch_images_verified_false_when_xattr_unreadable(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, err: int
):
    target = _plain_image(tmp_path)

    def broken(path: Any, name: str, *args: Any, **kwargs: Any) -> bytes:
        raise OSError(err, "xattr failed")

    monkeypatch.setattr(os, "getxattr", broken, raising=False)
    assert _rc().launch_images_verified((str(target),)) is False


@pytest.mark.parametrize("err", [errno.ENODATA, errno.ENOTSUP], ids=["enodata", "enotsup"])
def test_posix_launch_images_verified_true_when_capability_absent_or_unsupported(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, err: int
):
    """ENODATA 是沒有屬性；ENOTSUP 是檔案系統不支援 xattr，capability 不可能存在，與啟動鏈檢查同一判斷。"""
    target = _plain_image(tmp_path)

    def absent(path: Any, name: str, *args: Any, **kwargs: Any) -> bytes:
        raise OSError(err, "no capability")

    monkeypatch.setattr(os, "getxattr", absent, raising=False)
    assert _rc().launch_images_verified((str(target),)) is True


def test_posix_launch_images_verified_false_without_getxattr(tmp_path: Path, monkeypatch: pytest.MonkeyPatch):
    """沒有 os.getxattr 就做不了 capability 檢查；啟動鏈檢查會略過，新規則必須當成沒確認。"""
    target = _plain_image(tmp_path)
    monkeypatch.delattr(os, "getxattr", raising=False)
    assert _rc().launch_images_verified((str(target),)) is False


def test_posix_snapshot_from_endpoints_records_image_check(tmp_path: Path, monkeypatch: pytest.MonkeyPatch):
    """A→B 釋放檢查：快照把映像檢查結果交給後續掃描；映像不存在時不拒絕快照，但旗標為 False。"""
    _no_capability(monkeypatch)
    assert _l15_snapshot_for_match_path(_plain_image(tmp_path)).image_checked is True
    assert _l15_snapshot_for_match_path(tmp_path / "missing").image_checked is False


def test_posix_capture_pre_stop_records_image_check(tmp_path: Path, monkeypatch: pytest.MonkeyPatch):
    _no_capability(monkeypatch)
    daemon_exe = _plain_image(tmp_path, "serialwrapd")
    endpoint = "tcp://127.0.0.1:48700"
    fake_probe = importlib.import_module("stage3_fakes").FakeProbe(
        endpoint={endpoint: [True]}, descendants={55: [()]}, images={55: [(str(daemon_exe),)]}
    )

    def runner(argv: Any, **_kwargs: Any) -> Any:
        return SimpleNamespace(rc=0, stdout='{"ok":true,"pid":55,"running":true}', stderr="", timed_out=False)

    spec = importlib.import_module("tools.stage3.ab_manifest").ReleaseSpec(
        timeout_s=1.0, poll_s=0.1, endpoints=(endpoint,), device_paths=(), lock_paths=(),
        device_open_probe=False, accept_unreadable_holders=False,
    )
    snapshot = _rc().capture_pre_stop(
        Path("/bundle/bin/serialwrap"), {}, spec, daemon_exe=daemon_exe, probe=fake_probe, run=runner,
    )
    assert snapshot.image_checked is True
