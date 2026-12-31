"""OD-33 R2(b)(c)：0.3.2 正式版 → 新版（`VERSION`）候選的升級驗證（Linux systemd docker 容器）。

判定邏輯（`scripts/docker/upgrade_checks.py`）以純函式測試：daemon 行程辨識（不得把含 `serialwrapd` 字樣的
shell 指令或 launcher→python 父子算成兩個 daemon）、雙 daemon（two-reader）重疊、設定／profiles 逐位元組保留、
alias／binding 語意相容與整體 verdict（缺項 INSUFFICIENT、任一 FAIL 即 FAIL）。
host runner `scripts/docker/run-upgrade.sh` 以 `--dry-run` 檢查不碰 docker 的命令組成；實跑測試在 docker 可用時
於 OD-16 (5) 的 ubuntu:24.04 systemd 容器中，對 systemd-user 與 on-demand 兩種監管模式各跑一次完整流程。

同檔混合平台與資源（純函式為 core_portable／memory_only；bash runner 與 docker 實跑為 posix_only），
依 Task 14 規則 2 模組層不放 marker，逐一標在測試函式上。
"""

from __future__ import annotations

import importlib.util
import base64
import hashlib
import json
import os
import shutil
import subprocess
import sys
import threading
import time
import types
from types import SimpleNamespace
from pathlib import Path
from typing import Any

import re

import pytest

REPO = Path(__file__).resolve().parents[1]
RUN_UPGRADE = REPO / "scripts" / "docker" / "run-upgrade.sh"
DOCKERFILE = REPO / "tools" / "docker" / "upgrade.Dockerfile"
SYSTEMD_DOCKERFILE = REPO / "tools" / "docker" / "systemd.Dockerfile"
UPGRADE_CONTAINER = REPO / "scripts" / "docker" / "run_upgrade_container.py"
# 升級驗證的新版候選即目前版本：host runner 與容器 driver 都使用 VERSION，driver 由 runner 傳入並由此測試核對。
NEW_VERSION = (REPO / "VERSION").read_text(encoding="utf-8").strip()

sys.path.insert(0, str(REPO))
sys.path.insert(0, str(REPO / "regression"))

from scripts.docker import upgrade_checks as uc  # noqa: E402
from serialwrap_regression.cases import f09_prpl_timeout_recovery as p290_case  # noqa: E402


def _proc(root: Path, pid: int, argv: list[str], ppid: int = 1) -> None:
    d = root / str(pid)
    d.mkdir(parents=True)
    (d / "cmdline").write_bytes(b"\0".join(a.encode() for a in argv) + b"\0")
    (d / "stat").write_text(f"{pid} (x) S {ppid} {pid} {pid} 0 -1\n", encoding="utf-8")


# ---------- daemon 行程辨識 ----------

@pytest.mark.core_portable
@pytest.mark.memory_only
@pytest.mark.parametrize("argv", [
    ["/opt/u/.local/share/pipx/venvs/serialwrap/bin/python", "/opt/u/.local/bin/serialwrapd"],
    ["/opt/u/.local/share/serialwrap/versions/0.4.0/py/bin/python3", "-I", "-B",
     "/opt/u/.local/share/serialwrap/versions/0.4.0/py/serialwrapd.py"],
    ["/opt/u/.local/share/serialwrap/versions/0.4.0/bin/serialwrapd"],
    ["python3", "-m", "sw_core.daemon", "--socket", "/run/x.sock"],
])
def test_daemon_argv_recognized(argv):
    assert uc.is_daemon_argv(argv), argv


@pytest.mark.core_portable
@pytest.mark.memory_only
@pytest.mark.parametrize("argv", [
    ["bash", "-lc", "serialwrap daemon stop; ls ~/.local/bin/serialwrapd"],
    ["runuser", "-u", "swtest", "--", "/opt/u/.local/bin/serialwrapd"],
    ["/opt/u/.local/bin/serialwrap", "daemon", "start"],
    ["python3", "/opt/sw-driver/run_upgrade_container.py", "--mode", "serialwrapd"],
    ["grep", "serialwrapd"],
    [],
])
def test_non_daemon_argv_not_recognized(argv):
    assert not uc.is_daemon_argv(argv), argv


@pytest.mark.core_portable
@pytest.mark.memory_only
def test_scan_counts_launcher_child_as_one_instance(tmp_path):
    """launcher 以子行程啟動 python daemon（父子皆可辨識為 daemon）只算一個實例；兩個無親子關係者算兩個。"""
    _proc(tmp_path, 10, ["/v/0.4.0/bin/serialwrapd"])
    _proc(tmp_path, 11, ["/v/0.4.0/py/bin/python3", "-I", "-B", "/v/0.4.0/py/serialwrapd.py"], ppid=10)
    _proc(tmp_path, 12, ["bash", "-lc", "echo serialwrapd"])
    assert uc.scan_daemon_instances(tmp_path) == [10]
    _proc(tmp_path, 20, ["/pipx/bin/python", "/opt/u/.local/bin/serialwrapd"])
    assert uc.scan_daemon_instances(tmp_path) == [10, 20]


@pytest.mark.core_portable
@pytest.mark.memory_only
def test_scan_tolerates_vanished_process(tmp_path):
    _proc(tmp_path, 30, ["/v/bin/serialwrapd"])
    (tmp_path / "31").mkdir()  # 行程在掃描中途結束：cmdline／stat 已不存在
    (tmp_path / "self").mkdir()
    assert uc.scan_daemon_instances(tmp_path) == [30]


# ---------- 停止後等待舊 daemon 行程樹與 socket 消失（Docker on-demand 預熱競態裁決） ----------

def _proc_full(root: Path, pid: int, argv: list[str], *, ppid: int = 1, start: int = 1000, state: str = "S") -> None:
    """含啟動時間（第 22 欄）的假 /proc/<pid>：供 PID 重用與 zombie 判定。"""
    d = root / str(pid)
    d.mkdir(parents=True)
    (d / "cmdline").write_bytes(b"\0".join(a.encode() for a in argv) + (b"\0" if argv else b""))
    rest = [state, str(ppid)] + ["0"] * 17 + [str(start), "0", "0"]
    (d / "stat").write_text(f"{pid} (x y) {' '.join(rest)}\n", encoding="utf-8")


@pytest.mark.core_portable
@pytest.mark.memory_only
def test_daemon_process_tree_includes_launcher_child_and_descendants(tmp_path):
    _proc_full(tmp_path, 40, ["/v/0.4.0/bin/serialwrapd"], start=400)
    _proc_full(tmp_path, 41, ["/v/py/bin/python3", "-I", "-B", "/v/py/serialwrapd.py"], ppid=40, start=410)
    _proc_full(tmp_path, 42, ["sh", "-c", "sleep 1"], ppid=41, start=420)
    _proc_full(tmp_path, 43, ["bash"], start=430)
    assert uc.daemon_process_tree(tmp_path) == {40: "400", 41: "410", 42: "420"}


@pytest.mark.core_portable
@pytest.mark.memory_only
def test_wait_daemon_gone_waits_for_delayed_exit_of_tree_and_socket(tmp_path):
    """0.3.2 的 daemon.stop 先回應、先刪 socket，行程稍後才結束：須等整棵行程樹與 socket 都消失才算 gone。"""
    proc = tmp_path / "proc"
    _proc_full(proc, 40, ["/pipx/bin/python", "/h/.local/bin/serialwrapd"], start=400)
    _proc_full(proc, 41, ["sh", "-c", "x"], ppid=40, start=410)
    sock = tmp_path / "serialwrapd.sock"
    sock.write_text("", encoding="utf-8")
    before = uc.daemon_process_tree(proc)
    early = uc.wait_daemon_gone(before, [str(sock)], timeout=0.2, proc_root=proc)
    assert early["gone"] is False and early["alive"] == [40, 41] and early["sockets_left"] == [str(sock)], early
    assert early["timeout_s"] == 0.2

    def _exit() -> None:
        sock.unlink()
        shutil.rmtree(proc / "40")
        time.sleep(0.3)
        shutil.rmtree(proc / "41")

    timer = threading.Timer(0.2, _exit)
    timer.start()
    try:
        r = uc.wait_daemon_gone(before, [str(sock)], timeout=10.0, interval=0.02, proc_root=proc)
    finally:
        timer.join()
    assert r["gone"] is True, r
    assert not (proc / "41").exists() and not sock.exists()
    assert r["waited_ms"] >= 400 and r["pids"] == [40, 41] and r["sockets"] == [str(sock)]


@pytest.mark.core_portable
@pytest.mark.memory_only
def test_wait_daemon_gone_is_bounded_and_reports_leftovers(tmp_path):
    proc = tmp_path / "proc"
    _proc_full(proc, 50, ["/h/.local/bin/serialwrapd"], start=500)
    t0 = time.monotonic()
    r = uc.wait_daemon_gone(uc.daemon_process_tree(proc), [], timeout=0.3, interval=0.05, proc_root=proc)
    assert time.monotonic() - t0 < 2.0
    assert r["gone"] is False and r["alive"] == [50] and r["instances"] == [50], r


@pytest.mark.core_portable
@pytest.mark.memory_only
def test_wait_daemon_gone_pid_reuse_zombie_new_instance_and_socket(tmp_path):
    proc = tmp_path / "proc"
    # PID 重用（啟動時間不同、已非 daemon）與 zombie（已釋放所有資源）都算已結束
    _proc_full(proc, 60, ["bash"], start=999)
    _proc_full(proc, 61, [], start=610, state="Z")
    assert uc.wait_daemon_gone({60: "600", 61: "610"}, [], timeout=0.2, proc_root=proc)["gone"] is True
    # 停止期間冒出不在快照內的 daemon 實例：不算 gone
    _proc_full(proc, 62, ["/h/.local/bin/serialwrapd"], start=620)
    r = uc.wait_daemon_gone({60: "600"}, [], timeout=0.2, proc_root=proc)
    assert r["gone"] is False and r["instances"] == [62], r
    shutil.rmtree(proc / "62")
    # 行程都結束但 socket 檔仍在：不算 gone
    left = tmp_path / "left.sock"
    left.write_text("", encoding="utf-8")
    r = uc.wait_daemon_gone({}, [str(left)], timeout=0.2, proc_root=proc)
    assert r["gone"] is False and r["sockets_left"] == [str(left)], r


@pytest.mark.core_portable
@pytest.mark.memory_only
def test_daemon_socket_paths_from_argv_and_config(tmp_path):
    _proc_full(tmp_path, 70, ["python3", "-m", "sw_core.daemon", "--socket", "/run/a.sock"])
    _proc_full(tmp_path, 71, ["/v/bin/serialwrapd", "--socket=/run/b.sock"])
    _proc_full(tmp_path, 72, ["/h/.local/bin/serialwrapd"])
    config = "supervision_mode: on-demand\nsocket_path: '/run/user/1000/serialwrap/serialwrapd.sock'\n"
    got = uc.daemon_socket_paths([70, 71, 72], config, proc_root=tmp_path)
    assert got == ["/run/a.sock", "/run/b.sock", "/run/user/1000/serialwrap/serialwrapd.sock"]
    assert uc.daemon_socket_paths([], "socket_path: tcp://127.0.0.1:48700\n", proc_root=tmp_path) == []


def _load_driver():
    spec = importlib.util.spec_from_file_location("run_upgrade_container_under_test", UPGRADE_CONTAINER)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


def _write_p290_profile_fixtures(driver: Any, target_asset: Path, live_profile: Path) -> None:
    import yaml

    target_document = yaml.safe_load((REPO / "sw_core" / "assets" / "profiles" / "default.yaml").read_text(
        encoding="utf-8"))
    target_document["profiles"]["prpl-template"]["timeout_recovery_keys"] = ["CTRL_C"]
    target_asset.parent.mkdir(parents=True, exist_ok=True)
    target_asset.write_text(yaml.safe_dump(target_document, sort_keys=False, allow_unicode=True), encoding="utf-8")
    live_profile.parent.mkdir(parents=True, exist_ok=True)
    if driver.mode == "systemd-system":
        live_document = target_document
    else:
        legacy_fixture = (REPO / "tests" / "fixtures" / "serialwrap-v0.3.2-default-profiles.yaml").read_bytes()
        legacy_document = yaml.safe_load(legacy_fixture.split(b"\n\n", maxsplit=1)[1])
        legacy_document["profiles"]["prpl-template"]["timeout_recovery_keys"] = ["CTRL_C"]
        live_document = legacy_document
    live_profile.write_text(yaml.safe_dump(live_document, sort_keys=False, allow_unicode=True), encoding="utf-8")


def _profile_doctor_payload(target_asset: Path, live_profile: Path) -> dict[str, Any]:
    import yaml

    target_profiles = yaml.safe_load(target_asset.read_text(encoding="utf-8"))["profiles"]
    live_profiles = yaml.safe_load(live_profile.read_text(encoding="utf-8"))["profiles"]
    compared = sorted(set(target_profiles) & set(live_profiles))
    missing = {}
    for template in compared:
        fields = sorted(set(target_profiles[template]) - set(live_profiles[template]))
        if fields:
            missing[template] = fields
    has_missing = bool(missing)
    return {"ok": True, "checks": [
        {"check": "dialout", "ok": True, "advisory": False},
        {"check": "version_pairing", "ok": True, "advisory": False},
        {"check": "devices", "ok": False, "advisory": True},
        {"check": "profile_template_fields", "ok": not has_missing, "advisory": True,
         "comparison_status": "missing_fields" if has_missing else "matched",
         "missing_fields": missing, "compared_templates": compared, "reason": None},
    ]}


def _remove_p290_timeout_recovery_key(profile_path: Path) -> None:
    import yaml

    document = yaml.safe_load(profile_path.read_text(encoding="utf-8"))
    del document["profiles"]["prpl-template"]["timeout_recovery_keys"]
    profile_path.write_text(yaml.safe_dump(document, sort_keys=False, allow_unicode=True), encoding="utf-8")


@pytest.mark.core_portable
@pytest.mark.memory_only
def test_bundle_source_uses_proc_exe_for_symlinked_stage2_daemon(tmp_path, monkeypatch):
    driver = _load_driver()
    expected = tmp_path / "home" / ".local" / "share" / "serialwrap" / "versions" / driver.NEW_VERSION
    exe = expected / "bin" / "serialwrapd"
    exe.parent.mkdir(parents=True)
    exe.write_text("fake executable", encoding="utf-8")
    launcher = tmp_path / "home" / ".local" / "bin" / "serialwrapd"
    launcher.parent.mkdir(parents=True)
    launcher.write_text("symlink launcher placeholder", encoding="utf-8")

    proc_root = tmp_path / "proc"
    pid = 401
    _proc(proc_root, pid, [str(launcher)])
    proc_exe = proc_root / str(pid) / "exe"
    proc_exe.write_text("proc exe placeholder", encoding="utf-8")
    real_readlink = driver.os.readlink

    def read_exe_target(path, *args, **kwargs):
        if Path(path) == proc_exe:
            return str(exe)
        return real_readlink(path, *args, **kwargs)

    monkeypatch.setattr(driver.os, "readlink", read_exe_target)
    argv = [str(launcher)]

    # 舊判斷只看 argv，Stage 2 的 .local/bin symlink 不含 bundle 版本目錄。
    assert not any(str(expected) in arg for arg in argv)
    evidence = driver.bundle_source_evidence(pid, argv, proc_root=proc_root, expected_version_dir=expected)
    assert evidence["from_bundle"] is True, evidence
    assert evidence["exe_path"] == str(exe.resolve())
    assert evidence["argv_mentions_bundle"] is False


@pytest.mark.core_portable
@pytest.mark.memory_only
def test_bundle_source_rejects_exe_from_old_version(tmp_path, monkeypatch):
    driver = _load_driver()
    versions = tmp_path / "home" / ".local" / "share" / "serialwrap" / "versions"
    expected = versions / driver.NEW_VERSION
    old_exe = versions / "0.4.0" / "bin" / "serialwrapd"
    old_exe.parent.mkdir(parents=True)
    old_exe.write_text("old fake executable", encoding="utf-8")
    launcher = tmp_path / "home" / ".local" / "bin" / "serialwrapd"
    launcher.parent.mkdir(parents=True)
    launcher.write_text("symlink launcher placeholder", encoding="utf-8")

    proc_root = tmp_path / "proc"
    pid = 402
    _proc(proc_root, pid, [str(launcher)])
    proc_exe = proc_root / str(pid) / "exe"
    proc_exe.write_text("proc exe placeholder", encoding="utf-8")
    real_readlink = driver.os.readlink

    def read_old_exe_target(path, *args, **kwargs):
        if Path(path) == proc_exe:
            return str(old_exe)
        return real_readlink(path, *args, **kwargs)

    monkeypatch.setattr(driver.os, "readlink", read_old_exe_target)

    evidence = driver.bundle_source_evidence(pid, [str(launcher)], proc_root=proc_root,
                                             expected_version_dir=expected)
    assert evidence["from_bundle"] is False, evidence
    assert evidence["exe_path"] == str(old_exe.resolve())


@pytest.mark.core_portable
@pytest.mark.memory_only
def test_bundle_source_fails_closed_when_proc_exe_remains_unreadable(tmp_path, monkeypatch):
    driver = _load_driver()
    expected = tmp_path / "home" / ".local" / "share" / "serialwrap" / "versions" / driver.NEW_VERSION
    exe = expected / "bin" / "serialwrapd"
    exe.parent.mkdir(parents=True)
    exe.write_text("fake executable", encoding="utf-8")
    proc_root = tmp_path / "proc"
    pid = 403
    _proc(proc_root, pid, [str(exe)])
    proc_exe = proc_root / str(pid) / "exe"
    proc_exe.write_text("proc exe placeholder", encoding="utf-8")
    real_readlink = driver.os.readlink

    def denied_readlink(path, *args, **kwargs):
        if Path(path) == proc_exe:
            raise PermissionError("EACCES")
        return real_readlink(path, *args, **kwargs)

    monkeypatch.setattr(driver.os, "readlink", denied_readlink)
    monkeypatch.setattr(driver, "_read_proc_exe_as_user",
                        lambda path, user: (_ for _ in ()).throw(PermissionError("EACCES")))

    # argv 若仍被當成依據會錯誤通過；無法讀到 exe 時必須 fail-closed。
    argv = [str(exe)]
    assert any(str(expected) in arg for arg in argv)
    assert driver.classify_bundle_source(None, argv, expected)["from_bundle"] is False
    evidence = driver.bundle_source_evidence(pid, argv, proc_root=proc_root, expected_version_dir=expected)
    assert evidence["from_bundle"] is False, evidence
    assert evidence["exe_path"] is None
    assert evidence["exe_read_error"]


@pytest.mark.core_portable
@pytest.mark.memory_only
def test_bundle_source_retries_proc_exe_as_daemon_user_on_eacces(tmp_path, monkeypatch):
    driver = _load_driver()
    expected = tmp_path / "home" / ".local" / "share" / "serialwrap" / "versions" / driver.NEW_VERSION
    exe = expected / "bin" / "serialwrapd"
    exe.parent.mkdir(parents=True)
    exe.write_text("fake executable", encoding="utf-8")
    proc_root = tmp_path / "proc"
    pid = 404
    _proc(proc_root, pid, [str(tmp_path / "home" / ".local" / "bin" / "serialwrapd")])
    proc_exe = proc_root / str(pid) / "exe"
    proc_exe.write_text("proc exe placeholder", encoding="utf-8")
    real_readlink = driver.os.readlink

    def denied_readlink(path, *args, **kwargs):
        if Path(path) == proc_exe:
            raise PermissionError("EACCES")
        return real_readlink(path, *args, **kwargs)

    calls = []

    def read_as_user(path, user):
        calls.append((path, user))
        return str(exe.resolve())

    monkeypatch.setattr(driver.os, "readlink", denied_readlink)
    monkeypatch.setattr(driver, "_read_proc_exe_as_user", read_as_user)

    evidence = driver.bundle_source_evidence(pid, [str(driver.BIN / "serialwrapd")],
                                             proc_root=proc_root, expected_version_dir=expected)
    assert evidence["from_bundle"] is True, evidence
    assert evidence["exe_path"] == str(exe.resolve())
    assert calls == [(proc_exe, driver.USER)]


@pytest.mark.core_portable
@pytest.mark.memory_only
def test_proc_cmdline_parser_removes_trailing_nul():
    driver = _load_driver()
    argv = str(driver.BIN / "serialwrapd")
    assert driver.parse_proc_cmdline(argv.encode() + b"\0\0") == [argv]


class _FakeContainer:
    """容器內 0.3.2／新版（`NEW_VERSION`）行為的記憶體替身：假 /proc 與 socket；`daemon stop` 先刪 socket 並回應，舊行程延遲
    `exit_delay` 秒才結束（None＝永不結束）。行程未結束前 `daemon start` 回 DAEMON_ALREADY_RUNNING_ELSEWHERE、
    setup／install.sh 回 DEVICE_STILL_HELD，與本機實測的 on-demand 預熱競態相同。"""

    def __init__(self, tmp: Path, drv: Any, *, cli_version: str, exit_delay: float | None) -> None:
        self.drv = drv
        self.proc = tmp / "proc"
        self.proc.mkdir()
        self.sock = tmp / "run" / "serialwrapd.sock"
        self.sock.parent.mkdir()
        self.config = tmp / "config"
        (self.config / "profiles").mkdir(parents=True)
        (self.config / "config.yaml").write_text(f"supervision_mode: on-demand\nsocket_path: {self.sock}\n",
                                                 encoding="utf-8")
        self.cli = cli_version
        self.exit_delay = exit_delay
        self.next_pid = 4242
        self.daemons: dict[int, str] = {}
        self.stopping: set[int] = set()
        self.calls: list[tuple[str, bool]] = []
        self.timers: list[threading.Timer] = []
        self._spawn(cli_version)

    def _spawn(self, version: str) -> int:
        pid, self.next_pid = self.next_pid, self.next_pid + 1
        _proc_full(self.proc, pid, ["/opt/u/.local/bin/serialwrapd"], start=pid * 10)
        self.sock.write_text("", encoding="utf-8")
        self.daemons[pid] = version
        return pid

    def old_alive(self) -> bool:
        return any((self.proc / str(pid)).exists() for pid in self.daemons)

    def _exit(self, pid: int) -> None:
        shutil.rmtree(self.proc / str(pid), ignore_errors=True)
        self.daemons.pop(pid, None)
        self.stopping.discard(pid)

    @staticmethod
    def _done(argv: list[str], rc: int, out: Any = "", err: str = "") -> subprocess.CompletedProcess[str]:
        text = out if isinstance(out, str) else json.dumps(out)
        return subprocess.CompletedProcess(argv, rc, text + "\n", err)

    def _guarded(self, what: str, argv: list[str], ok: Any) -> subprocess.CompletedProcess[str]:
        alive = self.old_alive()
        self.calls.append((what, alive))
        if alive:
            return self._done(argv, 1, {"ok": False, "error_code": "DEVICE_STILL_HELD"})
        return self._done(argv, 0, ok)

    def sw(self, *args: str, label: str = "", timeout: float = 300.0) -> subprocess.CompletedProcess[str]:
        argv = ["serialwrap", *args]
        if args[:2] == ("daemon", "stop"):
            self.sock.unlink(missing_ok=True)
            for pid in list(self.daemons):
                self.stopping.add(pid)
                if self.exit_delay is not None:
                    timer = threading.Timer(self.exit_delay, self._exit, args=(pid,))
                    timer.start()
                    self.timers.append(timer)
            return self._done(argv, 0, {"ok": True, "stopping": True})
        if args[:2] == ("daemon", "start"):
            alive = self.old_alive()
            self.calls.append(("daemon start", alive))
            if alive:
                return self._done(argv, 2, {"ok": False, "error_code": "DAEMON_ALREADY_RUNNING_ELSEWHERE"})
            return self._done(argv, 0, {"ok": True, "pid": self._spawn(self.cli)})
        if args[:2] == ("daemon", "status"):
            live = [pid for pid in self.daemons if pid not in self.stopping]
            if not live:
                return self._done(argv, 1, {"ok": False, "error_code": "DAEMON_NOT_RUNNING"})
            return self._done(argv, 0, {"ok": True, "running": True, "pid": live[0], "version": self.daemons[live[0]],
                                        "multi_open": False})
        if args == ("--version",):
            return self._done(argv, 0, f"serialwrap {self.cli}")
        if args[:1] == ("setup",):
            return self._guarded("setup " + " ".join(args[1:]), argv, {"ok": True})
        if args[:2] == ("alias", "list"):
            return self._done(argv, 0, {"ok": True, "aliases": [
                {"alias": "upgbench", "session_id": "shellboard:COM7"},
                {"alias": "pinned", "device_by_id": "/dev/serial/by-id/usb-UPGRADE_PIN-if00-port0",
                 "profile": "shellboard"}]})
        if args[:2] == ("session", "list"):
            return self._done(argv, 0, {"ok": True, "sessions": [
                {"session_id": "shellboard:COM7", "device_by_id": "/dev/serial/by-id/usb-UPGRADE_REBOUND-if00-port0"}]})
        if args == ("doctor",):
            return self._done(argv, 0, {"ok": True, "checks": []})
        return self._done(argv, 0, {"ok": True})

    def run(self, argv: list[str], *, timeout: float = 300.0, label: str = "") -> subprocess.CompletedProcess[str]:
        if argv[:1] == ["timeout"]:  # 0.3.2 start_daemon 的前景診斷：舊行程在時回 ELSEWHERE（不含 serialwrapd.py）
            return self._done(argv, 2, "", "DAEMON_ALREADY_RUNNING_ELSEWHERE")
        if argv[:1] == ["pipx"]:
            if argv[1:2] == ["install"]:
                self.cli = "0.3.2"
            return self._done(argv, 0)
        if argv and Path(argv[0]).stem == "serialwrap" and Path(argv[0]).parent.name == "bin" and argv[1:2] == ["setup"]:
            self.cli = NEW_VERSION if not self.old_alive() else self.cli
            return self._guarded(f"{NEW_VERSION} setup", argv, {"ok": True, "install": {
                "op": "install", "from_version": "0.3.2", "to_version": NEW_VERSION, "steps": []}})
        if argv[:1] == ["bash"]:
            self.cli = NEW_VERSION if not self.old_alive() else self.cli
            return self._guarded("install.sh", argv, "可執行 `pipx uninstall serialwrap` 移除舊版\n" + json.dumps(
                {"ok": True, "install": {"op": "install", "to_version": NEW_VERSION, "steps": []}}))
        return self._done(argv, 0)

    def close(self) -> None:
        for timer in self.timers:
            timer.cancel()


@pytest.fixture
def fake_driver(tmp_path, monkeypatch):
    """回傳 make(mode, cli_version, exit_delay, stop_wait_s) → (driver, fake)；driver 的 run／sw 全導向替身。"""
    drv = _load_driver()
    made: list[_FakeContainer] = []

    def make(*, cli_version: str, exit_delay: float | None = 0.4, stop_wait_s: float = 10.0,
             mode: str = "on-demand", scenario: str = "upgrade",
             profile_policies: dict[str, dict[str, Any]] | None = None):
        fake = _FakeContainer(tmp_path, drv, cli_version=cli_version, exit_delay=exit_delay)
        made.append(fake)
        monkeypatch.setattr(drv, "CONFIG", fake.config)
        monkeypatch.setattr(drv, "BIN", tmp_path / "bin")
        monkeypatch.setattr(drv, "SYSTEM_PROFILE_DIR", tmp_path / "etc" / "serialwrap" / "profiles")
        # phase_seed 以 subprocess.run 執行 chown：只替換 driver 模組看到的 subprocess，不動全域
        monkeypatch.setattr(drv, "subprocess", types.SimpleNamespace(
            run=lambda *a, **k: subprocess.CompletedProcess(a, 0, "", ""), CompletedProcess=subprocess.CompletedProcess,
            TimeoutExpired=subprocess.TimeoutExpired, SubprocessError=subprocess.SubprocessError))
        out = tmp_path / "out"
        out.mkdir(exist_ok=True)
        default_policies, policy_evidence = drv.select_upgrade_profile_policies(mode=mode)
        selected_policies = profile_policies or default_policies
        driver = drv.Driver(mode, tmp_path / "w.whl", tmp_path / "bundle", out, scenario=scenario,
                            installer=tmp_path / "install.sh", bundle_tarball=tmp_path / "t.tar.gz",
                            profile_policies=selected_policies,
                            profile_policy_evidence=policy_evidence)
        driver._upgrade_checks = drv.uc
        driver._driver_module = drv
        driver.proc_root = fake.proc
        driver.stop_wait_s = stop_wait_s
        test_home = tmp_path / "test-home"
        legacy_python = test_home / ".local" / "share" / "pipx" / "venvs" / "serialwrap" / "bin" / "python"
        legacy_python.parent.mkdir(parents=True)
        legacy_python.write_text("legacy runtime is supplied by the test subprocess stub\n", encoding="utf-8")
        driver.env["HOME"] = str(test_home)

        target_asset = (tmp_path / "bundle" / "versions" / NEW_VERSION / "py" / "sw_core" / "assets" / "profiles"
                        / "default.yaml")
        _write_p290_profile_fixtures(driver, target_asset, driver.doctor_profile_dir / "default.yaml")
        cli_name = "serialwrap.exe" if os.name == "nt" else "serialwrap"
        candidate_cli = driver.bundle / "versions" / NEW_VERSION / "bin" / cli_name
        candidate_cli.parent.mkdir(parents=True, exist_ok=True)
        candidate_cli.write_bytes(b"candidate CLI embedded profile asset\n" + target_asset.read_bytes())
        candidate_cli.chmod(0o755)
        driver.new_cli = candidate_cli
        installed_version = tmp_path / f"installed-{len(made)}" / "versions" / NEW_VERSION
        shutil.copytree(candidate_cli.parent.parent, installed_version)
        installed_cli = installed_version / "bin" / cli_name
        driver.env["PATH"] = str(installed_cli.parent)

        candidate_python = driver.bundle / "versions" / NEW_VERSION / "py" / "bin" / "python3"
        real_probe_run = subprocess.run

        def run_profile_probe(argv, **kwargs):
            if argv and str(argv[0]) in (str(candidate_python), str(legacy_python)):
                interpreter = Path(argv[0])
                if not interpreter.is_file():
                    raise FileNotFoundError(2, "No such file or directory", str(interpreter))
                argv = [sys.executable, *argv[1:]]
            return real_probe_run(argv, **kwargs)

        monkeypatch.setattr(subprocess, "run", run_profile_probe)

        def run(argv, *, timeout=300.0, label=""):
            if argv and Path(argv[0]).stem == "serialwrap" and argv[1:] == ["doctor"]:
                probed_cli = Path(argv[0]).resolve()
                reports_p290 = b"timeout_recovery_keys" in probed_cli.read_bytes()
                profile_check = {
                    "check": "profile_template_fields",
                    "ok": False,
                    "advisory": True,
                    "comparison_status": "missing_fields",
                    "missing_fields": {"prpl-template": ["timeout_recovery_keys"] if reports_p290 else ["platform"]},
                    "compared_templates": ["prpl-template"],
                    "reason": None,
                }
                payload = {"ok": True, "checks": [profile_check]}
                return subprocess.CompletedProcess(argv, 0, json.dumps(payload) + "\n", "")
            return fake.run(argv, timeout=timeout, label=label)

        def sw(*args, **kwargs):
            if args == ("doctor",):
                if fake.cli == NEW_VERSION or drv.uc.cli_version_identifies(fake.cli, NEW_VERSION):
                    doctor = _doctor_with_profile_policy(driver.profile_policies["new"])
                else:
                    doctor = {"ok": True, "checks": [
                        {"check": "dialout", "ok": True, "advisory": False},
                        {"check": "devices", "ok": False, "advisory": True},
                    ]}
                return subprocess.CompletedProcess(
                    ["serialwrap", "doctor"], 0, json.dumps(doctor, ensure_ascii=False) + "\n", "",
                )
            return fake.sw(*args, **kwargs)

        driver.sw = sw
        driver.run = run
        orig_wait = driver.wait_daemon
        driver.wait_daemon = lambda *, version, timeout=60.0: orig_wait(version=version, timeout=min(timeout, 2.0))
        orig_gone = driver.wait_no_daemon
        driver.wait_no_daemon = lambda timeout=30.0: orig_gone(timeout=min(timeout, 1.0))
        driver.cfg_before = drv.uc.snapshot_files(fake.config)
        driver.baseline = {"aliases": json.loads(fake.sw("alias", "list").stdout)["aliases"],
                           "sessions": json.loads(fake.sw("session", "list").stdout)["sessions"]}
        return driver, fake

    yield make
    for fake in made:
        fake.close()


@pytest.mark.core_portable
@pytest.mark.memory_only
def test_fake_driver_setup_without_symlink_permission(request, monkeypatch):
    """測試替身建置不得依賴測試執行帳號建立符號連結的權限。"""
    def deny_symlink(src, dst, *args, **kwargs):
        raise PermissionError("symbolic link creation is unavailable")

    monkeypatch.setattr(os, "symlink", deny_symlink)
    make_driver = request.getfixturevalue("fake_driver")
    driver, fake = make_driver(cli_version=NEW_VERSION)

    assert driver.new_cli.is_file()
    assert (Path(driver.env["PATH"]) / driver.new_cli.name).is_file()
    assert fake.proc.is_dir()


@pytest.mark.posix_only
@pytest.mark.process_rpc
@pytest.mark.parametrize(("phase", "mode", "scenario", "cli_version", "policy_key", "expected_phase"), [
    ("upgrade", "on-demand", "upgrade", NEW_VERSION, "new", "migrated"),
    ("upgrade-missing-timeout", "on-demand", "upgrade", NEW_VERSION, "new", "migrated"),
    ("upgrade-asset-live-missing", "on-demand", "upgrade", NEW_VERSION, "new", "migrated"),
    ("upgrade-live-missing", "on-demand", "upgrade", NEW_VERSION, "new", "migrated"),
    ("upgrade-missing-check", "on-demand", "upgrade", NEW_VERSION, "new", "migrated"),
    ("upgrade-wrong-policy", "on-demand", "upgrade", NEW_VERSION, "new", "migrated"),
    ("upgrade-damaged-payload", "on-demand", "upgrade", NEW_VERSION, "new", "migrated"),
    ("install-sh", "on-demand", "install-sh", NEW_VERSION, "new", "migrated"),
    ("system", "systemd-system", "upgrade", NEW_VERSION, "new", "materialized"),
    ("reupgrade", "on-demand", "upgrade", "0.3.2", "new", "migrated"),
    ("old", "on-demand", "upgrade", "0.3.2", "old", "legacy_0_3_2"),
    ("downgrade", "on-demand", "upgrade", NEW_VERSION, "downgrade", "downgrade"),
], ids=[
    "upgrade-on-demand-upgrade-0.5.0-new-migrated",
    "upgrade-missing-timeout-on-demand-upgrade-0.5.0-new-migrated",
    "upgrade-asset-live-missing-on-demand-upgrade-0.5.0-new-migrated",
    "upgrade-live-missing-on-demand-upgrade-0.5.0-new-migrated",
    "upgrade-missing-check-on-demand-upgrade-0.5.0-new-migrated",
    "upgrade-wrong-policy-on-demand-upgrade-0.5.0-new-migrated",
    "upgrade-damaged-payload-on-demand-upgrade-0.5.0-new-migrated",
    "install-sh-on-demand-install-sh-0.5.0-new-migrated",
    "system-systemd-system-upgrade-0.5.0-new-migrated",
    "reupgrade-on-demand-upgrade-0.3.2-new-migrated",
    "old-on-demand-upgrade-0.3.2-old-legacy_0_3_2",
    "downgrade-on-demand-upgrade-0.5.0-downgrade-downgrade",
])
def test_upgrade_driver_passes_profile_expectation_policy(
    fake_driver, monkeypatch, phase, mode, scenario, cli_version, policy_key, expected_phase,
):
    policies, policy_evidence = _load_driver().select_upgrade_profile_policies(mode=mode)
    if phase == "upgrade-wrong-policy":
        policies[policy_key] = _load_driver().uc.select_profile_policy("asset_added_not_migrated")
    driver, _fake = fake_driver(
        cli_version=cli_version, mode=mode, scenario=scenario, profile_policies=policies,
    )
    assert driver.profile_policy_evidence == policy_evidence
    policy_source = driver._driver_module.uc.PROFILE_EXPECTATIONS_PATH.read_bytes()
    assert policy_evidence == {
        "policy_id": "od33-profile-template-fields-v1",
        "policy_sha256": hashlib.sha256(policy_source).hexdigest(),
        "migration_policy_id": "p290-template-migration-v1",
        "selected_phases": {
            "old": "legacy_0_3_2", "new": expected_phase if mode == "systemd-system" else "migrated",
            "downgrade": "downgrade",
        },
    }
    selected = policies[policy_key]
    if selected["supported"]:
        target_asset = (driver.bundle / "versions" / NEW_VERSION / "py" / "sw_core" / "assets" / "profiles"
                        / "default.yaml")
        live_profile = driver.doctor_profile_dir / "default.yaml"
        if phase == "upgrade-asset-live-missing":
            _remove_p290_timeout_recovery_key(target_asset)
            _remove_p290_timeout_recovery_key(live_profile)
        elif phase == "upgrade-live-missing":
            _remove_p290_timeout_recovery_key(live_profile)
        doctor_payload = _profile_doctor_payload(target_asset, live_profile)
        profile_check = doctor_payload["checks"][-1]
        if phase in {"upgrade-missing-timeout", "upgrade-wrong-policy"}:
            profile_check["missing_fields"]["prpl-template"].append("timeout_recovery_keys")
            profile_check["missing_fields"]["prpl-template"].sort()
            profile_check["comparison_status"] = "missing_fields"
            profile_check["ok"] = False
        if phase == "upgrade-missing-check":
            doctor_payload["checks"] = [check for check in doctor_payload["checks"]
                                         if check["check"] != "profile_template_fields"]
        elif phase == "upgrade-damaged-payload":
            doctor_payload["checks"][-1]["compared_templates"] = ["unexpected-template"]
    else:
        doctor_payload = {"ok": True, "checks": [
            {"check": "dialout", "ok": True, "advisory": False},
            {"check": "devices", "ok": False, "advisory": True},
        ]}
    real_sw = driver.sw

    def sw(*args, **kwargs):
        if args == ("doctor",):
            return subprocess.CompletedProcess(
                ["serialwrap", "doctor"], 0, json.dumps(doctor_payload, ensure_ascii=False) + "\n", "",
            )
        return real_sw(*args, **kwargs)

    driver.sw = sw
    calls: list[tuple[str, dict[str, Any] | None]] = []
    real_judge = driver._upgrade_checks.judge_doctor

    def judge(check_id, doctor, *, require_pairing, profile_policy=None):
        calls.append((check_id, profile_policy))
        return real_judge(check_id, doctor, require_pairing=require_pairing, profile_policy=profile_policy)

    monkeypatch.setattr(driver._upgrade_checks, "judge_doctor", judge)
    if phase in {"upgrade", "upgrade-missing-timeout", "upgrade-asset-live-missing", "upgrade-live-missing",
                 "upgrade-missing-check", "upgrade-wrong-policy",
                 "upgrade-damaged-payload", "install-sh", "system"}:
        monkeypatch.setattr(driver._upgrade_checks, "scan_daemon_instances", lambda _root: [4242])
        monkeypatch.setattr(driver._driver_module, "bundle_source_evidence", lambda *_a, **_k: {
            "from_bundle": True, "exe_path": "/tmp/serialwrap", "exe_read_method": "test",
            "exe_read_error": None, "argv_mentions_bundle": True,
        })

    if phase in {"upgrade", "upgrade-missing-timeout", "upgrade-asset-live-missing", "upgrade-live-missing",
                 "upgrade-missing-check", "upgrade-wrong-policy",
                 "upgrade-damaged-payload", "install-sh"}:
        driver.phase_new_running()
        expected_check = "doctor_green_new"
    elif phase == "system":
        driver.phase_new_running_system()
        expected_check = "doctor_green_new"
    elif phase == "reupgrade":
        driver.phase_reupgrade()
        expected_check = "reupgrade_doctor"
    elif phase == "old":
        driver.phase_seed()
        expected_check = "doctor_green_old"
    else:
        driver.phase_downgrade()
        expected_check = "doctor_green_downgrade"

    assert calls == [(expected_check, selected)]
    selected_phase = "asset_added_not_migrated" if phase == "upgrade-wrong-policy" else expected_phase
    assert selected["phase"] == selected_phase
    expected_profile_dir = str(driver._driver_module.SYSTEM_PROFILE_DIR) if mode == "systemd-system" \
        else str(driver._driver_module.CONFIG / "profiles")
    assert driver.env["SERIALWRAP_PROFILE_DIR"] == expected_profile_dir
    assert driver.doctor_evidence[-1]["profile_path"] == expected_profile_dir
    if phase == "reupgrade":
        result = _row(driver, "reupgrade")["detail"]["doctor"]
    else:
        result = _row(driver, expected_check)
    expected_verdict = "FAIL" if phase in {
        "upgrade-missing-timeout", "upgrade-asset-live-missing", "upgrade-live-missing", "upgrade-missing-check",
        "upgrade-wrong-policy", "upgrade-damaged-payload",
    } else "PASS"
    assert result["verdict"] == expected_verdict, result
    if phase == "upgrade-asset-live-missing":
        migration = result["detail"]["p290_profile_migration"]
        assert migration["verdict"] == "FAIL", migration
        assert migration["detail"]["target_asset_has_field"] is False, migration
        assert migration["detail"]["live_profile_has_field"] is False, migration
    elif phase == "upgrade-live-missing":
        migration = result["detail"]["p290_profile_migration"]
        assert migration["verdict"] == "FAIL", migration
        assert migration["detail"]["target_asset_has_field"] is True, migration
        assert migration["detail"]["live_profile_has_field"] is False, migration
    elif selected["supported"] and phase not in {"upgrade-missing-timeout", "upgrade-missing-check",
                                                   "upgrade-wrong-policy", "upgrade-damaged-payload"}:
        migration = result["detail"]["p290_profile_migration"]
        assert migration["verdict"] == "PASS", migration


def _row(driver: Any, check_id: str) -> dict[str, Any]:
    return next(r for r in driver.rows if r["id"] == check_id)


# 替身為 Linux 容器 driver 的行為模型（runuser／pipx／systemd 流程），只在 POSIX 上有意義。
@pytest.mark.posix_only
@pytest.mark.process_rpc
@pytest.mark.parametrize("phase,check_id,cli", [
    ("phase_seed", "seed_user_data", "0.3.2"),
    ("phase_upgrade_after_stop", "upgrade_after_stop", "0.3.2"),
    ("phase_install_sh", "old_daemon_stopped", "0.3.2"),
    # 保留凍結 lock 中舊參數 repr 的 nodeid；實際 cli 參數跟隨目前 VERSION。
    pytest.param("phase_downgrade", "downgrade_manual", NEW_VERSION,
                 id="phase_downgrade-downgrade_manual-0.4.1"),
    ("phase_reupgrade", "reupgrade", "0.3.2"),
])
def test_driver_waits_for_old_daemon_exit_before_next_start(fake_driver, phase, check_id, cli):
    """Docker on-demand 預熱競態（rulings/s1.md）：`daemon stop` 之後舊 daemon 仍在退出時，driver 不得立即
    start／setup／install.sh；須等舊行程樹與 socket 都消失，該步驟的判定才 PASS，並記錄等待結果。"""
    driver, fake = fake_driver(cli_version=cli)
    method = getattr(driver, phase)
    method(False) if phase == "phase_upgrade_after_stop" else method()
    assert fake.calls, "替身未記錄任何 start／setup 呼叫"
    assert [c for c in fake.calls if c[1]] == [], f"舊 daemon 尚未結束就呼叫：{fake.calls}"
    row = _row(driver, check_id)
    assert row["verdict"] == "PASS", row
    wait = row["detail"]["stop_wait"]
    assert wait["gone"] is True and wait["pids"] and wait["sockets"] == [str(fake.sock)], wait


@pytest.mark.posix_only
@pytest.mark.process_rpc
@pytest.mark.parametrize("phase,check_id,cli", [
    ("phase_seed", "seed_user_data", "0.3.2"),
    ("phase_reupgrade", "reupgrade", "0.3.2"),
    pytest.param("phase_downgrade", "downgrade_manual", NEW_VERSION,
                 id="phase_downgrade-downgrade_manual-0.4.1"),
])
def test_driver_stop_wait_timeout_fails_and_is_recorded(fake_driver, phase, check_id, cli):
    """舊 daemon 在有界逾時內未結束：該步驟判 FAIL，detail 記錄殘留行程；seed 不得在逾時後硬起新 daemon。"""
    driver, fake = fake_driver(cli_version=cli, exit_delay=None, stop_wait_s=0.5)
    getattr(driver, phase)()
    row = _row(driver, check_id)
    assert row["verdict"] == "FAIL", row
    wait = row["detail"]["stop_wait"]
    assert wait["gone"] is False and wait["alive"] and wait["timeout_s"] == 0.5, wait
    if phase == "phase_seed":
        assert ("daemon start", True) not in fake.calls and ("daemon start", False) not in fake.calls


_BASELINE_FP = "347ea96fa479"
_VERSION_WITH_FP = f"serialwrap {NEW_VERSION} (code {_BASELINE_FP})"


def _with_baseline_fingerprint(fake, driver):
    """新版的 `--version` 改成 Python 基線整行；0.3.2 維持純版本。"""
    orig = driver.sw

    def sw(*args, **kwargs):
        proc = orig(*args, **kwargs)
        if args == ("--version",) and proc.stdout.strip() == f"serialwrap {NEW_VERSION}":
            return subprocess.CompletedProcess(proc.args, proc.returncode, _VERSION_WITH_FP + "\n", proc.stderr)
        return proc

    driver.sw = sw
    return sw


@pytest.mark.posix_only
@pytest.mark.process_rpc
def test_reupgrade_identifies_0_4_0_when_version_line_has_baseline_fingerprint(fake_driver):
    """#241 之後 `--version` 為 `serialwrap <新版> (code <12 hex>)`。重新升級仍須指認新版，
    不得把基線指紋後綴當成版本不符。"""
    driver, fake = fake_driver(cli_version="0.3.2")
    _with_baseline_fingerprint(fake, driver)
    driver.phase_reupgrade()
    row = _row(driver, "reupgrade")
    assert row["verdict"] == "PASS", row
    assert row["detail"]["cli_version"] == _VERSION_WITH_FP
    assert row["detail"]["daemon_version"] == NEW_VERSION


@pytest.mark.posix_only
@pytest.mark.memory_only
def test_entries_replaced_identifies_0_4_0_when_version_line_has_baseline_fingerprint(fake_driver, tmp_path, monkeypatch):
    """入口已切到新版版本目錄且備份記有舊 pipx 入口時，基線指紋版 `--version` 仍須 PASS。"""
    driver, fake = fake_driver(cli_version=NEW_VERSION)
    # importlib 載入的 driver 模組不在 sys.modules；判定讀的是函式全域。
    globals_ = driver._judge_entries_and_config.__func__.__globals__
    versions = tmp_path / "versions"
    bin_dir = tmp_path / "bin"
    bin_dir.mkdir()
    target = versions / NEW_VERSION / "bin"
    target.mkdir(parents=True)
    for name in ("serialwrap", "serialwrapd"):
        (target / name).write_text("", encoding="utf-8")
        (bin_dir / name).symlink_to(target / name)
    backups = tmp_path / "backups" / f"20260101T000000Z-to-{NEW_VERSION}-1"
    backups.mkdir(parents=True)
    (backups / "entries.json").write_text(json.dumps([
        {"name": "serialwrap", "target": "/opt/old/pipx/venvs/serialwrap/bin/serialwrap"},
        {"name": "serialwrapd", "target": "/opt/old/pipx/venvs/serialwrap/bin/serialwrapd"},
    ]), encoding="utf-8")
    home = tmp_path / "home"
    (home / ".local/share/pipx/venvs/serialwrap").mkdir(parents=True)
    monkeypatch.setitem(globals_, "BIN", bin_dir)
    monkeypatch.setitem(globals_, "VERSIONS", versions)
    monkeypatch.setitem(globals_, "BACKUPS", tmp_path / "backups")
    monkeypatch.setitem(globals_, "HOME", home)
    _with_baseline_fingerprint(fake, driver)
    driver._judge_entries_and_config()
    row = _row(driver, "entries_replaced")
    assert row["verdict"] == "PASS", row
    assert row["detail"]["cli_version"] == _VERSION_WITH_FP
    assert row["detail"]["pipx_venv_left"] is True


@pytest.mark.core_portable
@pytest.mark.memory_only
@pytest.mark.parametrize("text,version,ok", [
    ("serialwrap 0.4.0", "0.4.0", True),
    ("serialwrap 0.4.0 (code 347ea96fa479)", "0.4.0", True),
    ("serialwrap 0.3.2", "0.3.2", True),
    ("serialwrap 0.3.2 (code 347ea96fa479)", "0.3.2", True),
    ("serialwrap 0.4.0 (code 347ea96fa479)", "0.3.2", False),
    ("serialwrap 0.4.0", "0.4", False),
    ("serialwrap 0.4.0.1", "0.4.0", False),
    ("serialwrap 0.40.0", "0.4.0", False),
    ("serialwrap 0.4.0 (code 347EA96FA479)", "0.4.0", False),
    ("serialwrap 0.4.0 (code 347ea96fa47)", "0.4.0", False),
    ("serialwrap 0.4.0 (code 347ea96fa4790)", "0.4.0", False),
    ("serialwrap 0.4.0 (code 347ea96fa47g)", "0.4.0", False),
    ("serialwrap 0.4.0 (code 347ea96fa479) extra", "0.4.0", False),
    ("serialwrap 0.4.0 extra", "0.4.0", False),
    (" serialwrap 0.4.0 (code 347ea96fa479)", "0.4.0", False),
    ("serialwrap 0.4.0 (code 347ea96fa479)\n", "0.4.0", False),
    ("serialwrap 0.4.0 (code )", "0.4.0", False),
    ("", "0.4.0", False),
    (None, "0.4.0", False),
    ("serialwrap 0.4.0", "", False),
])
def test_cli_version_identifies_only_baseline_version_line(text, version, ok):
    """指紋後綴只接受基線格式；版本號仍須整段相等，不得用前綴或尾碼放行。"""
    assert uc.cli_version_identifies(text, version) is ok


@pytest.mark.core_portable
@pytest.mark.memory_only
def test_cli_version_fingerprint_length_matches_python_baseline():
    from sw_core.version import FINGERPRINT_HEX_LEN
    assert uc.FINGERPRINT_HEX_LEN == FINGERPRINT_HEX_LEN


@pytest.mark.core_portable
@pytest.mark.memory_only
def test_rollback_accepts_baseline_fingerprint_but_not_other_version():
    cfg = {"config.yaml": "a"}
    fp = "serialwrap 0.3.2 (code 347ea96fa479)"
    good = uc.judge_rollback_success("rollback_command", cli_version=fp, daemon_version="0.3.2",
                                     cfg_before=cfg, cfg_after=dict(cfg))
    assert good["verdict"] == "PASS", good
    bad = uc.judge_rollback_success("rollback_command", cli_version="serialwrap 0.4.0 (code 347ea96fa479)",
                                    daemon_version="0.3.2", cfg_before=cfg, cfg_after=dict(cfg))
    assert bad["verdict"] == "FAIL", bad
    # daemon 版本與設定位元組仍是必要條件，指紋行不能單獨過關
    assert uc.judge_rollback_success("rollback_command", cli_version=fp, daemon_version="0.4.0",
                                     cfg_before=cfg, cfg_after=dict(cfg))["verdict"] == "FAIL"
    assert uc.judge_rollback_success("rollback_command", cli_version=fp, daemon_version="0.3.2",
                                     cfg_before=cfg, cfg_after={})["verdict"] == "FAIL"


@pytest.mark.posix_only
@pytest.mark.memory_only
def test_entries_replaced_still_fails_when_symlink_or_pipx_record_is_wrong(fake_driver, tmp_path, monkeypatch):
    """指紋行不得取代入口切換與舊 pipx 備份這兩項必要條件。"""
    driver, fake = fake_driver(cli_version=NEW_VERSION)
    globals_ = driver._judge_entries_and_config.__func__.__globals__
    versions = tmp_path / "versions"
    bin_dir = tmp_path / "bin"
    bin_dir.mkdir()
    wrong = versions / "0.3.2" / "bin"
    wrong.mkdir(parents=True)
    for name in ("serialwrap", "serialwrapd"):
        (wrong / name).write_text("", encoding="utf-8")
        (bin_dir / name).symlink_to(wrong / name)
    backups = tmp_path / "backups" / f"20260101T000000Z-to-{NEW_VERSION}-1"
    backups.mkdir(parents=True)
    (backups / "entries.json").write_text("[]", encoding="utf-8")
    home = tmp_path / "home"
    (home / ".local/share/pipx/venvs/serialwrap").mkdir(parents=True)
    monkeypatch.setitem(globals_, "BIN", bin_dir)
    monkeypatch.setitem(globals_, "VERSIONS", versions)
    monkeypatch.setitem(globals_, "BACKUPS", tmp_path / "backups")
    monkeypatch.setitem(globals_, "HOME", home)
    _with_baseline_fingerprint(fake, driver)
    driver._judge_entries_and_config()
    row = _row(driver, "entries_replaced")
    assert row["verdict"] == "FAIL", row
    assert row["detail"]["cli_version"] == _VERSION_WITH_FP


# ---------- two-reader 重疊 ----------

@pytest.mark.core_portable
@pytest.mark.memory_only
def test_two_reader_overlap_fails():
    """舊 daemon 未停即起新 daemon：任何一個取樣同時有兩個實例即 FAIL。"""
    samples = [(0.0, [101]), (0.05, [101, 202]), (0.10, [202])]
    row = uc.judge_two_reader(samples, min_samples=3)
    assert row["verdict"] == "FAIL", row
    assert row["detail"]["overlaps"][0]["pids"] == [101, 202]


@pytest.mark.core_portable
@pytest.mark.memory_only
def test_two_reader_sequential_handoff_passes():
    samples = [(0.0, [101]), (0.05, []), (0.10, [202]), (0.15, [202])]
    row = uc.judge_two_reader(samples, min_samples=3)
    assert row["verdict"] == "PASS", row
    assert row["detail"]["instances_seen"] == [101, 202]


@pytest.mark.core_portable
@pytest.mark.memory_only
def test_two_reader_too_few_samples_insufficient():
    row = uc.judge_two_reader([(0.0, [101])], min_samples=3)
    assert row["verdict"] == "INSUFFICIENT", row


# ---------- 設定與狀態保留 ----------

@pytest.mark.core_portable
@pytest.mark.memory_only
def test_config_lost_after_upgrade_fails(tmp_path):
    """升級後 config 遺失或被改寫：逐位元組比對 FAIL，並指出差異檔。"""
    cfg = tmp_path / "serialwrap"
    (cfg / "profiles").mkdir(parents=True)
    (cfg / "config.yaml").write_text("supervision_mode: systemd-user\n", encoding="utf-8")
    (cfg / "profiles" / "bench.yaml").write_text("targets: []\n", encoding="utf-8")
    before = uc.snapshot_files(cfg)
    (cfg / "config.yaml").unlink()
    row = uc.judge_files_preserved("config_preserved", before, uc.snapshot_files(cfg))
    assert row["verdict"] == "FAIL", row
    assert row["detail"]["missing"] == ["config.yaml"]
    (cfg / "config.yaml").write_text("supervision_mode: on-demand\n", encoding="utf-8")
    row = uc.judge_files_preserved("config_preserved", before, uc.snapshot_files(cfg))
    assert row["verdict"] == "FAIL" and row["detail"]["changed"] == ["config.yaml"], row
    (cfg / "config.yaml").write_text("supervision_mode: systemd-user\n", encoding="utf-8")
    assert uc.judge_files_preserved("config_preserved", before, uc.snapshot_files(cfg))["verdict"] == "PASS"


@pytest.mark.core_portable
@pytest.mark.memory_only
def test_alias_binding_lost_fails():
    base = {"aliases": [{"alias": "upgbench", "session_id": "shellboard:COM7", "updated_at": "t1"},
                        {"alias": "pinned", "device_by_id": "/dev/serial/by-id/x", "profile": "shellboard",
                         "updated_at": "t2"}],
            "sessions": [{"session_id": "shellboard:COM7", "device_by_id": "/dev/serial/by-id/rebound"}]}
    same = json.loads(json.dumps(base))
    same["aliases"][0]["updated_at"] = "t9"  # 時間戳不屬語意
    assert uc.judge_state_compatible(base, same)["verdict"] == "PASS"
    lost = json.loads(json.dumps(base))
    del lost["aliases"][1]
    row = uc.judge_state_compatible(base, lost)
    assert row["verdict"] == "FAIL" and row["detail"]["aliases_missing"], row
    rebound = json.loads(json.dumps(base))
    rebound["sessions"][0]["device_by_id"] = "/dev/serial/by-id/x"
    row = uc.judge_state_compatible(base, rebound)
    assert row["verdict"] == "FAIL" and row["detail"]["bindings_changed"], row


# ---------- doctor ----------

def _doctor_with_profile_policy(policy: dict[str, Any], *, status: str | None = None,
                                missing_fields: dict[str, list[str]] | None = None,
                                profile_ok: bool | None = None) -> dict[str, Any]:
    fields = json.loads(json.dumps(policy["expected_missing_fields"])) if missing_fields is None else missing_fields
    has_missing = any(fields.values())
    profile_status = status or ("missing_fields" if has_missing else "matched")
    profile_result = (not has_missing) if profile_ok is None else profile_ok
    return {"ok": True, "checks": [
        {"check": "dialout", "ok": True, "advisory": False},
        {"check": "version_pairing", "ok": True, "advisory": False},
        {"check": "devices", "ok": False, "advisory": True},
        {"check": "profile_template_fields", "ok": profile_result, "advisory": True,
         "detail": "共同 template 的頂層欄位無缺漏",
         "fix": "參照出貨 profile 處理缺漏欄位",
         "comparison_status": profile_status,
         "missing_fields": fields,
         "compared_templates": list(policy["expected_common_templates"]),
         "reason": None},
    ]}


@pytest.mark.core_portable
@pytest.mark.memory_only
def test_doctor_green_requires_non_advisory_and_pairing():
    policy = uc.select_profile_policy("materialized")
    ok = _doctor_with_profile_policy(policy)
    assert uc.judge_doctor("doctor_green_new", ok, require_pairing=True,
                           profile_policy=policy)["verdict"] == "PASS"
    bad = json.loads(json.dumps(ok))
    bad["checks"][0]["ok"] = False
    assert uc.judge_doctor("doctor_green_new", bad, require_pairing=True,
                           profile_policy=policy)["verdict"] == "FAIL"
    nopair = {"ok": True, "checks": [c for c in ok["checks"] if c["check"] != "version_pairing"]}
    assert uc.judge_doctor("doctor_green_new", nopair, require_pairing=True,
                           profile_policy=policy)["verdict"] == "FAIL"
    old_policy = uc.select_profile_policy("legacy_0_3_2")
    old = {"ok": True, "checks": [c for c in ok["checks"] if c["check"] not in
                                    {"version_pairing", "profile_template_fields"}]}
    assert uc.judge_doctor("doctor_green_old", old, require_pairing=False,
                           profile_policy=old_policy)["verdict"] == "PASS"
    other_adv = json.loads(json.dumps(ok))
    other_adv["checks"].append({"check": "jq_on_path", "ok": False, "advisory": True})
    assert uc.judge_doctor("doctor_green_new", other_adv, require_pairing=True,
                           profile_policy=policy)["verdict"] == "FAIL"
    stale_policy = uc.select_profile_policy("before_asset_addition")
    stale = _doctor_with_profile_policy(stale_policy)
    assert uc.judge_doctor("doctor_green_new", stale, require_pairing=True,
                           profile_policy=stale_policy)["verdict"] == "PASS"


@pytest.mark.core_portable
@pytest.mark.memory_only
def test_doctor_profile_expected_missing_fields_exact():
    policy = uc.select_profile_policy("asset_added_not_migrated")
    doctor = _doctor_with_profile_policy(policy)
    row = uc.judge_doctor("doctor_green_new", doctor, require_pairing=True, profile_policy=policy)
    assert row["verdict"] == "PASS", row


@pytest.mark.core_portable
@pytest.mark.memory_only
def test_doctor_profile_missing_fields_mismatch_fails():
    policy = uc.select_profile_policy("migrated")
    valid = _doctor_with_profile_policy(policy)
    invalid_results = []
    too_many = json.loads(json.dumps(valid))
    too_many["checks"][-1]["missing_fields"]["prpl-template"].append("timeout_recovery_keys")
    invalid_results.append(too_many)
    too_few = json.loads(json.dumps(valid))
    too_few["checks"][-1]["missing_fields"]["prpl-template"] = []
    invalid_results.append(too_few)
    wrong_template = json.loads(json.dumps(valid))
    wrong_template["checks"][-1]["missing_fields"] = {"other-template": ["boot_done_regex"]}
    invalid_results.append(wrong_template)
    wrong_common = json.loads(json.dumps(valid))
    wrong_common["checks"][-1]["compared_templates"] = ["other-template"]
    invalid_results.append(wrong_common)
    for doctor in invalid_results:
        row = uc.judge_doctor("doctor_green_new", doctor, require_pairing=True, profile_policy=policy)
        assert row["verdict"] == "FAIL", row


@pytest.mark.core_portable
@pytest.mark.memory_only
def test_doctor_profile_unavailable_fails():
    policy = uc.select_profile_policy("before_asset_addition")
    for status in ("unavailable", "not_materialized", "no_common_templates"):
        doctor = _doctor_with_profile_policy(policy, status=status, missing_fields=None, profile_ok=False)
        profile = doctor["checks"][-1]
        profile["missing_fields"] = None
        profile["compared_templates"] = list(policy["expected_common_templates"])
        profile["reason"] = "live_structure"
        row = uc.judge_doctor("doctor_green_new", doctor, require_pairing=True, profile_policy=policy)
        assert row["verdict"] == "FAIL", (status, row)


@pytest.mark.core_portable
@pytest.mark.memory_only
def test_doctor_profile_invalid_payload_fails():
    policy = uc.select_profile_policy("before_asset_addition")
    no_payload = {"ok": True, "checks": [{"check": "dialout", "ok": True, "advisory": False},
                                          {"check": "version_pairing", "ok": True, "advisory": False},
                                          {"check": "devices", "ok": False, "advisory": True},
                                          {"check": "profile_template_fields", "ok": False, "advisory": True,
                                           "detail": "共同 template 的頂層欄位無缺漏",
                                           "fix": "參照出貨 profile 處理缺漏欄位"}]}
    invalid_rows = [no_payload]
    duplicate = _doctor_with_profile_policy(policy)
    duplicate["checks"].append(json.loads(json.dumps(duplicate["checks"][-1])))
    invalid_rows.append(duplicate)
    wrong_ok_type = _doctor_with_profile_policy(policy)
    wrong_ok_type["checks"][-1]["ok"] = 1
    invalid_rows.append(wrong_ok_type)
    missing_key = _doctor_with_profile_policy(policy)
    del missing_key["checks"][-1]["compared_templates"]
    invalid_rows.append(missing_key)
    missing_check = _doctor_with_profile_policy(policy)
    missing_check["checks"] = missing_check["checks"][:-1]
    invalid_rows.append(missing_check)
    duplicate_field = _doctor_with_profile_policy(policy)
    duplicate_field["checks"][-1]["missing_fields"]["prpl-template"].append("boot_done_regex")
    invalid_rows.append(duplicate_field)
    wrong_advisory_type = _doctor_with_profile_policy(policy)
    wrong_advisory_type["checks"][-1]["advisory"] = 1
    invalid_rows.append(wrong_advisory_type)
    wrong_status_type = _doctor_with_profile_policy(policy)
    wrong_status_type["checks"][-1]["comparison_status"] = True
    invalid_rows.append(wrong_status_type)
    wrong_missing_type = _doctor_with_profile_policy(policy)
    wrong_missing_type["checks"][-1]["missing_fields"] = None
    invalid_rows.append(wrong_missing_type)
    wrong_compared_type = _doctor_with_profile_policy(policy)
    wrong_compared_type["checks"][-1]["compared_templates"] = "prpl-template"
    invalid_rows.append(wrong_compared_type)
    wrong_reason_type = _doctor_with_profile_policy(policy)
    wrong_reason_type["checks"][-1]["reason"] = True
    invalid_rows.append(wrong_reason_type)
    inconsistent = _doctor_with_profile_policy(policy, status="matched", profile_ok=True)
    invalid_rows.append(inconsistent)
    for doctor in invalid_rows:
        row = uc.judge_doctor("doctor_green_new", doctor, require_pairing=True, profile_policy=policy)
        assert row["verdict"] == "FAIL", row
    missing_policy = uc.judge_doctor("doctor_green_new", _doctor_with_profile_policy(policy),
                                     require_pairing=True)
    assert missing_policy["verdict"] == "FAIL", missing_policy


@pytest.mark.core_portable
@pytest.mark.memory_only
def test_doctor_profile_expectation_policy_p290_phases():
    document = uc.load_profile_expectations()
    assert document["schema_version"] == 1
    assert document["policy_id"] == "od33-profile-template-fields-v1"
    source_expected = {
        "fixture_id": "serialwrap-v0.3.2-default-profiles",
        "fixture_kind": "tagged_release_asset",
        "source_version": "0.3.2",
        "source_ref": "v0.3.2",
        "source_path": "sw_core/assets/profiles/default.yaml",
        "source_sha256": "0857ebf9c5de56aafc48b13f5c478d173eab9f0397fb0fda30181a9f01412bf0",
    }
    assert document["target_asset"] == {
        "asset_id": "serialwrap-default-profiles",
        "asset_path": "sw_core/assets/profiles/default.yaml",
        "migration_policy_id": "p290-template-migration-v1",
    }
    source = document["source"]
    fixture_header = (
        "# 來源：Git tag v0.3.2 的 sw_core/assets/profiles/default.yaml\n"
        "# Git blob SHA-1：b34c354d5efe0d3a9aaede3e2b5844f81976d2df\n"
        "# 原始內容 SHA-256：0857ebf9c5de56aafc48b13f5c478d173eab9f0397fb0fda30181a9f01412bf0\n"
        "# 以下為原始資產位元組；雜湊驗證從本行之後開始。\n\n"
    ).encode("utf-8")
    fixture_path = REPO / "tests" / "fixtures" / "serialwrap-v0.3.2-default-profiles.yaml"
    fixture_bytes = fixture_path.read_bytes()
    assert fixture_bytes.startswith(fixture_header), fixture_path
    source_bytes = fixture_bytes[len(fixture_header):]
    assert hashlib.sha256(source_bytes).hexdigest() == source["source_sha256"]
    import yaml

    source_profiles = yaml.safe_load(source_bytes)["profiles"]
    target_profiles = yaml.safe_load(
        (REPO / document["target_asset"]["asset_path"]).read_text(encoding="utf-8")
    )["profiles"]
    legacy_common = sorted(set(source_profiles) & set(target_profiles))
    fully_materialized = sorted(target_profiles)
    assert legacy_common == ["brcm-template", "op3-template", "others-template", "prpl-template", "uboot-template"]
    assert fully_materialized == [
        "brcm-template", "op3-template", "others-template", "prpl-template", "smart4R-profile", "uboot-template",
    ]
    expected = {
        "before_asset_addition": {"prpl-template": ["boot_done_regex"]},
        "asset_added_not_migrated": {"prpl-template": ["boot_done_regex", "timeout_recovery_keys"]},
        "migrated": {"prpl-template": ["boot_done_regex"]},
        "materialized": {},
    }
    policy_shape_errors = []
    if source != source_expected:
        policy_shape_errors.append({"source": source})
    for phase, expected_missing in expected.items():
        policy_entry = document["phases"][phase]
        expected_common = fully_materialized if phase == "materialized" else legacy_common
        if policy_entry["expected_missing_fields"] != expected_missing:
            policy_shape_errors.append({phase: {"expected_missing_fields": policy_entry["expected_missing_fields"]}})
        if policy_entry["expected_common_templates"] != expected_common:
            policy_shape_errors.append({phase: {"expected_common_templates": policy_entry["expected_common_templates"]}})
    assert not policy_shape_errors, policy_shape_errors

    for phase, expected_missing in expected.items():
        policy = uc.select_profile_policy(phase)
        assert policy["expected_missing_fields"] == expected_missing
        expected_common = fully_materialized if phase == "materialized" else legacy_common
        assert policy["expected_common_templates"] == expected_common
        doctor = _doctor_with_profile_policy(policy)
        row = uc.judge_doctor("doctor_green_new", doctor, require_pairing=True, profile_policy=policy)
        assert row["verdict"] == "PASS", (phase, row)

    assert document["phases"]["migrated"]["allowed_migration_fields"] == ["timeout_recovery_keys"]
    assert document["phases"]["before_asset_addition"]["allowed_migration_fields"] == []
    assert document["phases"]["asset_added_not_migrated"]["allowed_migration_fields"] == []
    assert document["phases"]["materialized"]["allowed_migration_fields"] == []
    migrated = uc.select_profile_policy("migrated")
    doctor = _doctor_with_profile_policy(
        migrated,
        missing_fields={"prpl-template": ["timeout_recovery_keys"]},
        profile_ok=False,
    )
    row = uc.judge_doctor("doctor_green_new", doctor, require_pairing=True, profile_policy=migrated)
    assert row["verdict"] == "FAIL", row
    forged = json.loads(json.dumps(migrated))
    forged["expected_missing_fields"] = {"prpl-template": ["timeout_recovery_keys"]}
    row = uc.judge_doctor("doctor_green_new", _doctor_with_profile_policy(forged),
                           require_pairing=True, profile_policy=forged)
    assert row["verdict"] == "FAIL", row

    for mode in ("legacy_0_3_2", "downgrade"):
        unsupported = uc.select_profile_policy(mode)
        old_doctor = {"ok": True, "checks": [{"check": "dialout", "ok": True, "advisory": False},
                                               {"check": "devices", "ok": False, "advisory": True}]}
        row = uc.judge_doctor("doctor_green_old", old_doctor, require_pairing=False,
                               profile_policy=unsupported)
        assert row["verdict"] == "PASS", (mode, row)
        unexpected_check = _doctor_with_profile_policy(uc.select_profile_policy("materialized"))["checks"][-1]
        old_doctor["checks"].append(unexpected_check)
        row = uc.judge_doctor("doctor_green_old", old_doctor, require_pairing=False,
                               profile_policy=unsupported)
        assert row["verdict"] == "FAIL", (mode, row)

    with pytest.raises(ValueError, match="沒有登錄 profile policy phase"):
        uc.select_profile_policy("unlisted_phase")


@pytest.mark.core_portable
@pytest.mark.process_rpc
def test_profile_template_field_scanner_ignores_multiline_quoted_value(fake_driver):
    """YAML 多行 scalar 內的欄位文字不可被當成 prpl-template 的實際 key。"""
    import yaml

    driver, _fake = fake_driver(cli_version=NEW_VERSION)
    text = (
        'profiles:\n'
        '  prpl-template:\n'
        '    platform: prpl\n'
        '    login_regex: "prompt begins\n'
        '    timeout_recovery_keys: [CTRL_C]\n'
        '    prompt ends"\n'
    )
    parsed = yaml.safe_load(text)
    assert "timeout_recovery_keys" not in parsed["profiles"]["prpl-template"]
    target = driver.bundle / "versions" / NEW_VERSION / "py" / "sw_core" / "assets" / "profiles" / "default.yaml"
    live = driver.doctor_profile_dir / "default.yaml"
    target.write_text(text, encoding="utf-8")
    live.write_text(text, encoding="utf-8")

    result = driver.judge_doctor(
        "doctor_green_new", "多行 quoted scalar 反例", require_pairing=True,
        profile_policy=driver.profile_policies["new"],
    )
    migration = result["detail"]["p290_profile_migration"]
    assert result["verdict"] == "FAIL", result
    assert migration["detail"]["target_asset_has_field"] is False, migration
    assert migration["detail"]["live_profile_has_field"] is False, migration
    for source in ("target_asset_yaml", "live_profile_yaml"):
        evidence = migration["detail"][source]
        assert evidence["pyyaml_version"], evidence
        assert evidence["parser_attempts"][-1]["status"] == "field_missing", evidence


@pytest.mark.core_portable
@pytest.mark.process_rpc
def test_profile_template_field_scanner_accepts_quoted_mapping_key(fake_driver):
    """YAML quoted key 仍是 template 的實際頂層欄位。"""
    import yaml

    driver, _fake = fake_driver(cli_version=NEW_VERSION)
    text = (
        "profiles:\n"
        "  prpl-template:\n"
        "    platform: prpl\n"
        '    "timeout_recovery_keys": [CTRL_C]\n'
    )
    parsed = yaml.safe_load(text)
    assert parsed["profiles"]["prpl-template"]["timeout_recovery_keys"] == ["CTRL_C"]
    target = driver.bundle / "versions" / NEW_VERSION / "py" / "sw_core" / "assets" / "profiles" / "default.yaml"
    live = driver.doctor_profile_dir / "default.yaml"
    target.write_text(text, encoding="utf-8")
    live.write_text(text, encoding="utf-8")

    result = driver.judge_doctor(
        "doctor_green_new", "quoted key 反例", require_pairing=True,
        profile_policy=driver.profile_policies["new"],
    )
    migration = result["detail"]["p290_profile_migration"]
    assert result["verdict"] == "PASS", result
    assert migration["detail"]["target_asset_has_field"] is True, migration
    assert migration["detail"]["live_profile_has_field"] is True, migration
    for source in ("target_asset_yaml", "live_profile_yaml"):
        evidence = migration["detail"][source]
        assert evidence["pyyaml_version"], evidence
        assert evidence["parser_attempts"][-1]["status"] == "ok", evidence


@pytest.mark.core_portable
@pytest.mark.process_rpc
def test_profile_template_migration_accepts_merged_mapping_key(fake_driver):
    """YAML merge key 合併出的 template 欄位須由解析器正確辨識。"""
    import yaml

    driver, _fake = fake_driver(cli_version=NEW_VERSION)
    text = (
        "common_profile: &common_profile\n"
        "  timeout_recovery_keys: [CTRL_C]\n"
        "profiles:\n"
        "  prpl-template:\n"
        "    platform: prpl\n"
        "    <<: *common_profile\n"
    )
    parsed = yaml.safe_load(text)
    assert parsed["profiles"]["prpl-template"]["timeout_recovery_keys"] == ["CTRL_C"]

    target = driver.bundle / "versions" / NEW_VERSION / "py" / "sw_core" / "assets" / "profiles" / "default.yaml"
    live = driver.doctor_profile_dir / "default.yaml"
    target.write_text(text, encoding="utf-8")
    live.write_text(text, encoding="utf-8")

    result = driver.judge_doctor(
        "doctor_green_new", "YAML merge key 欄位反例", require_pairing=True,
        profile_policy=driver.profile_policies["new"],
    )

    migration = result["detail"]["p290_profile_migration"]
    assert result["verdict"] == "PASS", result
    assert migration["detail"]["target_asset_has_field"] is True, migration
    assert migration["detail"]["live_profile_has_field"] is True, migration
    for source in ("target_asset_yaml", "live_profile_yaml"):
        evidence = migration["detail"][source]
        assert evidence["pyyaml_version"], evidence
        assert evidence["parser_attempts"][-1]["status"] == "ok", evidence


@pytest.mark.core_portable
@pytest.mark.process_rpc
def test_upgrade_rejects_candidate_cli_without_embedded_p290_asset(fake_driver, tmp_path):
    """bundle 副本和 live profile 有 p290 欄位，不可掩蓋候選 CLI 內嵌舊資產。"""
    import shutil
    import yaml

    driver, _fake = fake_driver(cli_version=NEW_VERSION)
    target_asset = (driver.bundle / "versions" / NEW_VERSION / "py" / "sw_core" / "assets" / "profiles"
                    / "default.yaml")
    live_profile = driver.doctor_profile_dir / "default.yaml"
    target_document = yaml.safe_load(target_asset.read_text(encoding="utf-8"))
    live_document = yaml.safe_load(live_profile.read_text(encoding="utf-8"))
    assert "timeout_recovery_keys" in target_document["profiles"]["prpl-template"]
    assert "timeout_recovery_keys" in live_document["profiles"]["prpl-template"]

    stale_document = yaml.safe_load(target_asset.read_text(encoding="utf-8"))
    del stale_document["profiles"]["prpl-template"]["timeout_recovery_keys"]
    stale_asset = yaml.safe_dump(stale_document, sort_keys=False, allow_unicode=True).encode("utf-8")
    assert "boot_done_regex" in stale_document["profiles"]["prpl-template"]
    candidate_cli = driver.bundle / "versions" / NEW_VERSION / "bin" / driver.new_cli.name
    candidate_cli.write_bytes(b"candidate CLI with stale embedded asset\n" + stale_asset)
    installed_version = tmp_path / "installed" / "versions" / NEW_VERSION
    shutil.copytree(candidate_cli.parent.parent, installed_version)
    installed_cli = installed_version / "bin" / driver.new_cli.name
    driver.env["PATH"] = str(installed_cli.parent)
    doctor_before_probe = driver.parse(driver.sw("doctor"))
    profile_before_probe = next(check for check in doctor_before_probe["checks"]
                                if check["check"] == "profile_template_fields")
    assert profile_before_probe["missing_fields"] == {"prpl-template": ["boot_done_regex"]}
    result = driver.judge_doctor(
        "doctor_green_new", "候選 CLI 內嵌資產檢查", require_pairing=True,
        profile_policy=driver.profile_policies["new"],
    )
    assert result["verdict"] == "FAIL", result
    embedded = result["detail"]["candidate_cli_p290_asset"]
    assert embedded["verdict"] == "FAIL" and embedded["detail"]["reported_missing_field"] is False, embedded

    driver.env["PATH"] = str(tmp_path / "active-bin")
    unconfirmed = driver.judge_doctor(
        "doctor_green_new", "候選 CLI 路徑無法確認", require_pairing=True,
        profile_policy=driver.profile_policies["new"],
    )
    assert unconfirmed["verdict"] == "FAIL", unconfirmed
    assert unconfirmed["detail"]["candidate_cli_p290_asset"]["verdict"] == "FAIL"


@pytest.mark.core_portable
@pytest.mark.process_rpc
def test_upgrade_rejects_nested_flow_sequence_as_candidate_profile_field(fake_driver):
    """候選 YAML 的巢狀 flow key 不得掩蓋候選 CLI 與 live profile 的版本差異。"""
    driver, _fake = fake_driver(cli_version=NEW_VERSION)
    target = driver.bundle / "versions" / NEW_VERSION / "py" / "sw_core" / "assets" / "profiles" / "default.yaml"
    live = driver.doctor_profile_dir / "default.yaml"
    target.write_text(
        "profiles:\n"
        "  prpl-template:\n"
        "    platform: prpl\n"
        "    other:\n"
        "      - [one,\n"
        "    timeout_recovery_keys: [CTRL_C]\n"
        "      ]\n",
        encoding="utf-8",
    )
    live.write_text(
        "profiles:\n"
        "  prpl-template:\n"
        "    platform: prpl\n"
        "    timeout_recovery_keys: [CTRL_C]\n",
        encoding="utf-8",
    )

    result = driver.judge_doctor(
        "doctor_green_new", "巢狀 flow 欄位反例", require_pairing=True,
        profile_policy=driver.profile_policies["new"],
    )

    migration = result["detail"]["p290_profile_migration"]
    assert result["detail"]["candidate_cli_p290_asset"]["verdict"] == "PASS", result
    assert result["verdict"] == "FAIL", result
    assert migration["verdict"] == "FAIL", migration
    assert migration["detail"]["target_asset_has_field"] is False, migration
    assert migration["detail"]["live_profile_has_field"] is True, migration
    yaml_evidence = migration["detail"]["target_asset_yaml"]
    assert yaml_evidence["interpreter_path"] == str(
        Path(driver.env["HOME"]) / ".local" / "share" / "pipx" / "venvs" / "serialwrap" / "bin" / "python"
    ), yaml_evidence
    assert yaml_evidence["pyyaml_version"], yaml_evidence


@pytest.mark.core_portable
@pytest.mark.process_rpc
def test_upgrade_rejects_alternate_nested_flow_layout_as_candidate_profile_field(fake_driver):
    """另一種合法的 flow sequence 換行也不能把巢狀文字當成 template 欄位。"""
    driver, _fake = fake_driver(cli_version=NEW_VERSION)
    target = driver.bundle / "versions" / NEW_VERSION / "py" / "sw_core" / "assets" / "profiles" / "default.yaml"
    live = driver.doctor_profile_dir / "default.yaml"
    target.write_text(
        "profiles:\n"
        "  prpl-template:\n"
        "    platform: prpl\n"
        "    other:\n"
        "      - [\n"
        "          one,\n"
        "    timeout_recovery_keys: [CTRL_C]\n"
        "        ]\n",
        encoding="utf-8",
    )
    live.write_text(
        "profiles:\n"
        "  prpl-template:\n"
        "    platform: prpl\n"
        "    timeout_recovery_keys: [CTRL_C]\n",
        encoding="utf-8",
    )

    result = driver.judge_doctor(
        "doctor_green_new", "另一種巢狀 flow 排版", require_pairing=True,
        profile_policy=driver.profile_policies["new"],
    )

    migration = result["detail"]["p290_profile_migration"]
    assert result["verdict"] == "FAIL", result
    assert migration["detail"]["target_asset_has_field"] is False, migration
    assert migration["detail"]["live_profile_has_field"] is True, migration


def _simulate_windows_candidate_cli(driver, tmp_path):
    """建立只有 `.exe` 候選檔的 bundle，於 POSIX 測試 Windows 檔名語意。"""
    import shutil

    source_version = driver.bundle / "versions" / NEW_VERSION
    windows_bundle = tmp_path / "windows-bundle"
    windows_version = windows_bundle / "versions" / NEW_VERSION
    shutil.copytree(source_version, windows_version)
    source_cli = windows_version / "bin" / driver.new_cli.name
    windows_candidate = windows_version / "bin" / "serialwrap.exe"
    candidate_bytes = source_cli.read_bytes()
    if source_cli != windows_candidate:
        source_cli.unlink()
    windows_candidate.write_bytes(candidate_bytes)
    driver.bundle = windows_bundle
    driver.new_cli = windows_candidate
    target = windows_version / "py" / "sw_core" / "assets" / "profiles" / "default.yaml"
    return target, windows_candidate


@pytest.mark.core_portable
@pytest.mark.memory_only
def test_candidate_cli_path_mismatch_returns_structured_fail(fake_driver, tmp_path):
    """目前 CLI 與 bundle 候選路徑不一致時應回傳 FAIL 列，不得拋例外。"""
    driver, _fake = fake_driver(cli_version=NEW_VERSION)
    target, windows_candidate = _simulate_windows_candidate_cli(driver, tmp_path)
    cli_name = driver.new_cli.name
    candidate_cli = driver.bundle / "versions" / NEW_VERSION / "bin" / cli_name
    configured_cli = tmp_path / "configured-copy" / "bin" / cli_name
    configured_cli.parent.mkdir(parents=True)
    configured_cli.write_text("not the bundle candidate", encoding="utf-8")
    driver.new_cli = configured_cli

    assert candidate_cli == windows_candidate
    assert candidate_cli.is_file()
    assert windows_candidate.is_file()
    assert configured_cli.is_file()
    result = driver.verify_candidate_p290_asset(target)

    assert result["verdict"] == "FAIL", result
    assert result["id"] == "candidate_cli_p290_asset", result
    assert result["reason"] == "目前 CLI 並非本次候選版本", result
    assert result["detail"]["configured_cli_path"] == str(configured_cli.resolve()), result
    assert result["detail"]["candidate_cli_path"] == str(candidate_cli.resolve()), result


@pytest.mark.core_portable
@pytest.mark.memory_only
def test_candidate_cli_missing_path_returns_configured_path_evidence(fake_driver, tmp_path):
    """bundle 候選 CLI 缺失時，FAIL 列仍須帶回設定 CLI 路徑與解析錯誤。"""
    driver, _fake = fake_driver(cli_version=NEW_VERSION)
    target, windows_candidate = _simulate_windows_candidate_cli(driver, tmp_path)
    cli_name = driver.new_cli.name
    configured_cli = tmp_path / "configured-copy" / "bin" / cli_name
    configured_cli.parent.mkdir(parents=True)
    configured_cli.write_text("configured CLI", encoding="utf-8")
    candidate_cli = driver.bundle / "versions" / NEW_VERSION / "bin" / cli_name
    assert candidate_cli == windows_candidate
    assert candidate_cli.is_file()
    candidate_cli.unlink()
    assert not candidate_cli.exists()
    driver.new_cli = configured_cli

    result = driver.verify_candidate_p290_asset(target)

    assert result["verdict"] == "FAIL", result
    assert result["id"] == "candidate_cli_p290_asset", result
    assert result["reason"] == "無法確認候選 CLI 路徑", result
    assert result["detail"]["configured_cli_path"] == str(configured_cli.resolve()), result
    assert result["detail"]["path_resolution_errors"]["candidate_cli"] == {
        "path": str(candidate_cli), "error": "FileNotFoundError",
    }, result


@pytest.mark.core_portable
@pytest.mark.process_rpc
def test_upgrade_prefers_candidate_runtime_for_profile_yaml_probe(fake_driver):
    """候選 bundle runtime 有 PyYAML 時，profile gate 應使用並記錄該直譯器。"""
    driver, _fake = fake_driver(cli_version=NEW_VERSION)
    candidate_python = driver.bundle / "versions" / NEW_VERSION / "py" / "bin" / "python3"
    candidate_python.parent.mkdir(parents=True)
    candidate_python.write_text("candidate runtime is supplied by the test subprocess stub\n", encoding="utf-8")

    result = driver.judge_doctor(
        "doctor_green_new", "候選 runtime YAML 解析", require_pairing=True,
        profile_policy=driver.profile_policies["new"],
    )

    migration = result["detail"]["p290_profile_migration"]
    yaml_evidence = migration["detail"]["target_asset_yaml"]
    assert result["verdict"] == "PASS", result
    assert yaml_evidence["interpreter_path"] == str(candidate_python), yaml_evidence
    assert yaml_evidence["pyyaml_version"], yaml_evidence


@pytest.mark.core_portable
@pytest.mark.process_rpc
def test_upgrade_falls_back_when_candidate_runtime_lacks_pyyaml(fake_driver, monkeypatch):
    """候選 runtime 缺 PyYAML 時改用舊版 venv，並記錄兩次解析器選擇。"""
    driver, _fake = fake_driver(cli_version=NEW_VERSION)
    candidate_python = driver.bundle / "versions" / NEW_VERSION / "py" / "bin" / "python3"
    candidate_python.parent.mkdir(parents=True)
    candidate_python.write_text("candidate runtime is stubbed by this test\n", encoding="utf-8")
    fallback_python = (Path(driver.env["HOME"]) / ".local" / "share" / "pipx" / "venvs"
                       / "serialwrap" / "bin" / "python")
    real_run = uc.subprocess.run
    attempted_interpreters = []

    def run_candidate_probe(argv, **kwargs):
        attempted_interpreters.append(str(argv[0]))
        if str(argv[0]) == str(candidate_python):
            return subprocess.CompletedProcess(argv, 0, json.dumps({"status": "missing_pyyaml"}), "")
        return real_run(argv, **kwargs)

    monkeypatch.setattr(uc.subprocess, "run", run_candidate_probe)

    result = driver.judge_doctor(
        "doctor_green_new", "候選 runtime 缺 PyYAML 時回退", require_pairing=True,
        profile_policy=driver.profile_policies["new"],
    )

    migration = result["detail"]["p290_profile_migration"]
    yaml_evidence = migration["detail"]["target_asset_yaml"]
    assert result["verdict"] == "PASS", result
    assert yaml_evidence["interpreter_path"] == str(fallback_python), yaml_evidence
    assert yaml_evidence["pyyaml_version"], yaml_evidence
    assert yaml_evidence["parser_attempts"][0]["status"] == "missing_pyyaml", yaml_evidence
    assert yaml_evidence["parser_attempts"][1]["status"] == "ok", yaml_evidence
    assert attempted_interpreters == [str(candidate_python), str(fallback_python)] * 2, attempted_interpreters


@pytest.mark.core_portable
@pytest.mark.process_rpc
def test_profile_yaml_probe_fails_closed_on_invalid_input_or_missing_parser(fake_driver):
    """YAML 解析錯誤、非 mapping、template 不存在及缺解析器都必須回結構化 FAIL。"""
    driver, _fake = fake_driver(cli_version=NEW_VERSION)
    target = driver.bundle / "versions" / NEW_VERSION / "py" / "sw_core" / "assets" / "profiles" / "default.yaml"
    live = driver.doctor_profile_dir / "default.yaml"
    live.write_text(
        "profiles:\n"
        "  prpl-template:\n"
        "    platform: prpl\n"
        "    timeout_recovery_keys: [CTRL_C]\n",
        encoding="utf-8",
    )
    invalid_profiles = (
        "profiles: [unterminated\n",
        "- not-a-mapping\n",
        "profiles: {}\n",
        "profiles:\n  prpl-template: []\n",
    )
    for text in invalid_profiles:
        target.write_text(text, encoding="utf-8")
        result = driver.judge_doctor(
            "doctor_green_new", "YAML 解析失敗關閉", require_pairing=True,
            profile_policy=driver.profile_policies["new"],
        )
        migration = result["detail"]["p290_profile_migration"]
        assert result["verdict"] == "FAIL", result
        assert result["detail"]["candidate_cli_p290_asset"]["verdict"] == "PASS", result
        assert migration["verdict"] == "FAIL", migration
        assert migration["detail"]["target_asset_has_field"] is False, migration
        assert migration["detail"]["target_asset_yaml"]["pyyaml_version"], migration

    legacy_python = (Path(driver.env["HOME"]) / ".local" / "share" / "pipx" / "venvs"
                     / "serialwrap" / "bin" / "python")
    legacy_python.unlink()
    target.write_text(
        "profiles:\n"
        "  prpl-template:\n"
        "    platform: prpl\n"
        "    timeout_recovery_keys: [CTRL_C]\n",
        encoding="utf-8",
    )
    result = driver.judge_doctor(
        "doctor_green_new", "缺少 YAML 解析器", require_pairing=True,
        profile_policy=driver.profile_policies["new"],
    )
    migration = result["detail"]["p290_profile_migration"]
    assert result["verdict"] == "FAIL", result
    assert migration["verdict"] == "FAIL", migration
    assert migration["detail"]["target_asset_has_field"] is False, migration
    assert migration["detail"]["target_asset_yaml"]["interpreter_path"] is None, migration


@pytest.mark.core_portable
@pytest.mark.process_rpc
def test_profile_template_migration_accepts_bracket_in_plain_scalar(fake_driver, monkeypatch):
    """正式 driver 的遷移判定不可讓 plain scalar 內的 bracket 遮蔽真實欄位。"""
    import yaml

    driver, _fake = fake_driver(cli_version=NEW_VERSION)
    live_text = (
        "profiles:\n"
        "  prpl-template:\n"
        "    platform: prpl\n"
        "    prompt_regex: ^\\[\n"
        "    timeout_recovery_keys: [CTRL_C]\n"
    )
    parsed = yaml.safe_load(live_text)
    assert parsed["profiles"]["prpl-template"]["prompt_regex"] == r"^\["
    assert parsed["profiles"]["prpl-template"]["timeout_recovery_keys"] == ["CTRL_C"]

    target = driver.bundle / "versions" / NEW_VERSION / "py" / "sw_core" / "assets" / "profiles" / "default.yaml"
    live = driver.doctor_profile_dir / "default.yaml"
    target.write_text(live_text, encoding="utf-8")
    live.write_text(live_text, encoding="utf-8")
    monkeypatch.setattr(driver, "verify_candidate_p290_asset", lambda _asset: {
        "id": "candidate_cli_p290_asset", "verdict": "PASS", "reason": None, "detail": {},
    })
    result = driver.judge_doctor(
        "doctor_green_new", "plain scalar bracket migration", require_pairing=True,
        profile_policy=driver.profile_policies["new"],
    )
    assert result["verdict"] == "PASS", result


@pytest.mark.core_portable
@pytest.mark.process_rpc
def test_profile_template_migration_decodes_escaped_quoted_key(fake_driver, monkeypatch):
    """正式 driver 依 YAML 解碼後的 quoted key 判定目標欄位。"""
    import yaml

    driver, _fake = fake_driver(cli_version=NEW_VERSION)
    live_text = (
        "profiles:\n"
        "  prpl-template:\n"
        "    platform: prpl\n"
        '    "timeout_recovery_\\x6beys": [CTRL_C]\n'
    )
    parsed = yaml.safe_load(live_text)
    assert parsed["profiles"]["prpl-template"]["timeout_recovery_keys"] == ["CTRL_C"]

    target = driver.bundle / "versions" / NEW_VERSION / "py" / "sw_core" / "assets" / "profiles" / "default.yaml"
    live = driver.doctor_profile_dir / "default.yaml"
    target.write_text(live_text, encoding="utf-8")
    live.write_text(live_text, encoding="utf-8")
    monkeypatch.setattr(driver, "verify_candidate_p290_asset", lambda _asset: {
        "id": "candidate_cli_p290_asset", "verdict": "PASS", "reason": None, "detail": {},
    })
    result = driver.judge_doctor(
        "doctor_green_new", "escaped quoted key migration", require_pairing=True,
        profile_policy=driver.profile_policies["new"],
    )
    assert result["verdict"] == "PASS", result


@pytest.mark.core_portable
@pytest.mark.process_rpc
def test_upgrade_accepts_installed_copy_of_candidate_cli(fake_driver, tmp_path, monkeypatch):
    """安裝後 CLI 位於版本目錄副本時，須驗證副本後再執行內嵌資產 probe。"""
    import shutil

    driver, _fake = fake_driver(cli_version=NEW_VERSION)
    source_version = driver.bundle / "versions" / NEW_VERSION
    source_cli_name = driver.new_cli.name
    installed_version = tmp_path / "installed" / "versions" / NEW_VERSION
    shutil.copytree(source_version, installed_version)
    installed_cli = installed_version / "bin" / driver.new_cli.name
    driver.env["PATH"] = str(installed_cli.parent)

    result = driver.judge_doctor(
        "doctor_green_new", "不同路徑的安裝候選 CLI", require_pairing=True,
        profile_policy=driver.profile_policies["new"],
    )
    assert result["verdict"] == "PASS", result
    embedded = result["detail"]["candidate_cli_p290_asset"]
    assert embedded["verdict"] == "PASS", embedded
    assert embedded["detail"]["active_cli_path"] == str(installed_cli.resolve())
    assert embedded["detail"]["candidate_cli_sha256"] == embedded["detail"]["active_cli_sha256"]

    # 在 Linux 注入 Windows 的可執行檔名稱與 PATH 查找結果，重現 Windows CI 的 PATHEXT 路徑。
    windows_bundle = tmp_path / "windows-bundle"
    windows_version = windows_bundle / "versions" / NEW_VERSION
    shutil.copytree(source_version, windows_version)
    windows_candidate = windows_version / "bin" / "serialwrap.exe"
    windows_candidate.write_bytes(driver.new_cli.read_bytes())
    windows_installed_version = tmp_path / "windows-installed" / "versions" / NEW_VERSION
    shutil.copytree(windows_version, windows_installed_version)
    windows_installed_cli = windows_installed_version / "bin" / "serialwrap.exe"
    driver.bundle = windows_bundle
    driver.new_cli = windows_candidate
    driver.env["PATH"] = os.pathsep.join((
        str(tmp_path / "missing-active-bin"),
        str(windows_installed_cli.parent),
    ))
    driver_module = driver._driver_module

    monkeypatch.setattr(driver_module.shutil, "which", lambda *_args, **_kwargs: None)
    lookup_result = driver.judge_doctor(
        "doctor_green_new", "Windows 精確檔名 PATH 查找", require_pairing=True,
        profile_policy=driver.profile_policies["new"],
    )

    real_mkdtemp = driver_module.tempfile.mkdtemp
    temp_dirs: list[str | None] = []

    def tracked_mkdtemp(*args, **kwargs):
        temp_dirs.append(kwargs.get("dir"))
        return real_mkdtemp(*args, **kwargs)

    monkeypatch.setattr(driver_module, "tempfile", types.SimpleNamespace(mkdtemp=tracked_mkdtemp))
    monkeypatch.setattr(
        driver_module.shutil,
        "which",
        lambda *_args, **_kwargs: None,
    )
    temp_result = driver.judge_doctor(
        "doctor_green_new", "Windows 平台預設暫存根", require_pairing=True,
        profile_policy=driver.profile_policies["new"],
    )
    assert (
        lookup_result["verdict"],
        temp_result["verdict"],
        temp_dirs,
    ) == ("PASS", "PASS", [None]), {
        "lookup_result": lookup_result,
        "temp_result": temp_result,
        "temp_dirs": temp_dirs,
    }
    for probe_result in (lookup_result, temp_result):
        embedded = probe_result["detail"]["candidate_cli_p290_asset"]
        assert embedded["verdict"] == "PASS", embedded
        assert embedded["detail"]["active_cli_path"] == str(windows_installed_cli.resolve())

    # Windows 模擬也保留無副檔名 CLI；即使 shutil.which 找不到，精確 PATH 查找仍須定位安裝副本。
    extensionless_bundle = tmp_path / "windows-extensionless-bundle"
    extensionless_version = extensionless_bundle / "versions" / NEW_VERSION
    shutil.copytree(source_version, extensionless_version)
    extensionless_source_cli = extensionless_version / "bin" / source_cli_name
    extensionless_candidate = extensionless_version / "bin" / "serialwrap"
    extensionless_candidate_bytes = extensionless_source_cli.read_bytes()
    if extensionless_source_cli != extensionless_candidate:
        extensionless_source_cli.unlink()
    extensionless_candidate.write_bytes(extensionless_candidate_bytes)
    extensionless_installed_version = tmp_path / "windows-extensionless-installed" / "versions" / NEW_VERSION
    shutil.copytree(extensionless_version, extensionless_installed_version)
    extensionless_installed_cli = extensionless_installed_version / "bin" / "serialwrap"
    driver.bundle = extensionless_bundle
    driver.new_cli = extensionless_candidate
    driver.env["PATH"] = os.pathsep.join((
        str(tmp_path / "missing-extensionless-active-bin"),
        str(extensionless_installed_cli.parent),
    ))
    extensionless_result = driver.judge_doctor(
        "doctor_green_new", "Windows 無副檔名 CLI 精確 PATH 查找", require_pairing=True,
        profile_policy=driver.profile_policies["new"],
    )
    assert extensionless_result["verdict"] == "PASS", extensionless_result
    extensionless_embedded = extensionless_result["detail"]["candidate_cli_p290_asset"]
    assert extensionless_embedded["verdict"] == "PASS", extensionless_embedded
    assert extensionless_embedded["detail"]["active_cli_path"] == str(extensionless_installed_cli.resolve())
    assert extensionless_embedded["detail"]["candidate_cli_sha256"] == extensionless_embedded["detail"][
        "active_cli_sha256"
    ]


@pytest.mark.core_portable
@pytest.mark.process_rpc
def test_upgrade_rejects_stale_embedded_asset_in_installed_copy(fake_driver, tmp_path):
    """bundle 副本雖新，安裝中的候選 CLI 若是舊內嵌資產仍須 FAIL。"""
    import shutil
    import yaml

    driver, _fake = fake_driver(cli_version=NEW_VERSION)
    source_version = driver.bundle / "versions" / NEW_VERSION
    installed_version = tmp_path / "installed" / "versions" / NEW_VERSION
    shutil.copytree(source_version, installed_version)
    installed_cli = installed_version / "bin" / driver.new_cli.name
    target_asset = source_version / "py" / "sw_core" / "assets" / "profiles" / "default.yaml"
    parsed = yaml.safe_load(target_asset.read_text(encoding="utf-8"))
    del parsed["profiles"]["prpl-template"]["timeout_recovery_keys"]
    stale_asset = yaml.safe_dump(parsed, sort_keys=False, allow_unicode=True).encode("utf-8")
    stale_cli = b"candidate CLI with stale embedded asset\n" + stale_asset
    installed_cli.write_bytes(stale_cli)
    driver.env["PATH"] = str(installed_cli.parent)

    result = driver.judge_doctor(
        "doctor_green_new", "舊內嵌資產安裝副本", require_pairing=True,
        profile_policy=driver.profile_policies["new"],
    )
    assert result["verdict"] == "FAIL", result
    embedded = result["detail"]["candidate_cli_p290_asset"]
    assert embedded["verdict"] == "FAIL", embedded
    assert embedded["reason"] == "已安裝候選版本與 bundle 候選內容不一致"
    assert embedded["detail"]["candidate_cli_sha256"] != embedded["detail"]["active_cli_sha256"]


@pytest.mark.core_portable
@pytest.mark.memory_only
def test_doctor_other_advisory_still_fails():
    policy = uc.select_profile_policy("materialized")
    doctor = _doctor_with_profile_policy(policy)
    doctor["checks"].append({"check": "jq_on_path", "ok": False, "advisory": True})
    row = uc.judge_doctor("doctor_green_new", doctor, require_pairing=True, profile_policy=policy)
    assert row["verdict"] == "FAIL", row


# ---------- 整體 verdict ----------

@pytest.mark.core_portable
@pytest.mark.memory_only
def test_overall_verdict_rules():
    rows = [{"id": cid, "verdict": "PASS"} for cid in uc.REQUIRED_CHECKS]
    assert uc.overall_verdict(rows) == "PASS"
    assert uc.overall_verdict(rows[:-1]) == "INSUFFICIENT"
    rows[0] = {"id": rows[0]["id"], "verdict": "FAIL"}
    assert uc.overall_verdict(rows[:-1]) == "FAIL"
    dup = [{"id": cid, "verdict": "PASS"} for cid in uc.REQUIRED_CHECKS] + [{"id": uc.REQUIRED_CHECKS[0],
                                                                               "verdict": "PASS"}]
    assert uc.overall_verdict(dup) == "FAIL"


@pytest.mark.core_portable
@pytest.mark.memory_only
def test_refused_upgrade_must_leave_install_untouched():
    """舊 daemon 執行中時 0.4.0 setup 若拒絕：舊 daemon 須同 PID 存活、入口與設定不變，否則 FAIL。"""
    before = {"daemon_pids": [101], "entries": {"serialwrap": "/pipx/bin/serialwrap"}, "files": {"config.yaml": "a"}}
    after_ok = json.loads(json.dumps(before))
    assert uc.judge_refusal_untouched("upgrade_with_old_daemon_running", before, after_ok)["verdict"] == "PASS"
    killed = dict(after_ok, daemon_pids=[])
    assert uc.judge_refusal_untouched("upgrade_with_old_daemon_running", before, killed)["verdict"] == "FAIL"
    switched = dict(after_ok, entries={"serialwrap": "/v/0.4.0/bin/serialwrap"})
    assert uc.judge_refusal_untouched("upgrade_with_old_daemon_running", before, switched)["verdict"] == "FAIL"


@pytest.mark.core_portable
@pytest.mark.memory_only
def test_refusal_with_wrong_reason_fails():
    """現場未改動但拒絕原因與規格不符（例如 manifest 錯誤、DAEMON_BUSY）→ FAIL；原因相符才 PASS（e270e89#2）。"""
    before = {"daemon_pids": [101], "entries": {"serialwrap": "/pipx/bin/serialwrap"}, "files": {"config.yaml": "a"}}
    after = json.loads(json.dumps(before))
    legacy = {"ok": False, "error_code": "METHOD_NOT_FOUND", "probe": "daemon.handoff_stop"}
    row = uc.judge_refusal("upgrade_with_old_daemon_running", before, after, legacy, uc.REFUSAL_LEGACY_HANDOFF)
    assert row["verdict"] == "PASS", row
    busy = {"ok": False, "error_code": "DAEMON_BUSY"}
    row = uc.judge_refusal("upgrade_with_old_daemon_running", before, after, busy, uc.REFUSAL_LEGACY_HANDOFF)
    assert row["verdict"] == "FAIL" and "拒絕原因" in row["reason"], row
    other_probe = dict(legacy, probe="daemon.status")
    assert uc.judge_refusal("upgrade_with_old_daemon_running", before, after, other_probe,
                            uc.REFUSAL_LEGACY_HANDOFF)["verdict"] == "FAIL"
    rollback = {"ok": False, "error_code": "INVALID_ARGS", "reason": "rollback_unavailable"}
    assert uc.judge_refusal("rollback_command", before, after, rollback, uc.REFUSAL_ROLLBACK_UNAVAILABLE)[
        "verdict"] == "PASS"
    wrong = dict(rollback, reason="manifest_invalid")
    assert uc.judge_refusal("rollback_command", before, after, wrong, uc.REFUSAL_ROLLBACK_UNAVAILABLE)[
        "verdict"] == "FAIL"
    # 原因相符但現場被改動仍 FAIL；拒絕前沒有舊 daemon 仍 INSUFFICIENT
    killed = dict(after, daemon_pids=[])
    assert uc.judge_refusal("rollback_command", before, killed, rollback, uc.REFUSAL_ROLLBACK_UNAVAILABLE)[
        "verdict"] == "FAIL"
    nodaemon = dict(before, daemon_pids=[])
    assert uc.judge_refusal("rollback_command", nodaemon, nodaemon, rollback, uc.REFUSAL_ROLLBACK_UNAVAILABLE)[
        "verdict"] == "INSUFFICIENT"


def _legacy_body(*, started=True, method="rpc_daemon_stop", ok=True):
    return {"ok": ok, "install": {"op": "install", "to_version": "0.4.0", "steps": [
        {"step": "stop_supervisor", "ok": True, "detail": {"handoff": "legacy_stopped", "legacy_stop": {
            "method": method, "from_version": "0.3.2", "waited_ms": 7000, "relaunch_count": 0,
            "stability_window_ms": 5000}}},
        {"step": "start_and_verify", "ok": True, "detail": {"started": started, "daemon_version": "0.4.0"}},
    ]}}


def _legacy_judge(**override):
    args = dict(setup_rc=0, body=_legacy_body(), old_pids=[101], old_alive_after=[],
                status_after={"ok": True, "version": "0.4.0", "pid": 202}, instances_after=[202],
                cfg_before={"config.yaml": "a", "profiles/bench.yaml": "b"},
                cfg_after={"config.yaml": "a", "profiles/bench.yaml": "b"}, overlaps=[])
    args.update(override)
    return uc.judge_legacy_direct_setup("legacy_handoff_direct_setup", **args)


@pytest.mark.core_portable
@pytest.mark.memory_only
def test_legacy_direct_setup_is_required_check():
    """OD-48：新增檢查 id 列入必要檢查；舊 id 保留（不改語意）。"""
    assert "legacy_handoff_direct_setup" in uc.REQUIRED_CHECKS
    assert "upgrade_with_old_daemon_running" in uc.REQUIRED_CHECKS and "upgrade_after_stop" in uc.REQUIRED_CHECKS


@pytest.mark.core_portable
@pytest.mark.memory_only
def test_legacy_direct_setup_passes_only_when_setup_started_new_daemon():
    """0.3.2 daemon 執行中直接 setup：切換成功、舊行程樹結束、新 daemon 由 setup 啟動、設定保留、無重疊 → PASS。"""
    assert _legacy_judge()["verdict"] == "PASS"
    assert _legacy_judge(body=_legacy_body(method="systemctl_stop"))["verdict"] == "PASS"
    # setup 沒有啟動新 daemon（driver 不得代啟）→ FAIL
    row = _legacy_judge(body=_legacy_body(started=False))
    assert row["verdict"] == "FAIL" and "由 setup 啟動" in row["reason"], row
    row = _legacy_judge(status_after=None, instances_after=[])
    assert row["verdict"] == "FAIL" and "由 setup 啟動" in row["reason"], row
    # 新舊兩個 daemon 同時存在
    assert _legacy_judge(instances_after=[202, 303])["verdict"] == "FAIL"


@pytest.mark.core_portable
@pytest.mark.memory_only
def test_legacy_direct_setup_failure_modes():
    """舊行程樹未結束、設定被改寫、升級期間重疊、缺 legacy_stop 或 setup 失敗 → FAIL；沒有舊 daemon → INSUFFICIENT。"""
    row = _legacy_judge(old_alive_after=[101])
    assert row["verdict"] == "FAIL" and "舊 daemon" in row["reason"], row
    row = _legacy_judge(cfg_after={"config.yaml": "changed", "profiles/bench.yaml": "b"})
    assert row["verdict"] == "FAIL" and "設定" in row["reason"], row
    row = _legacy_judge(overlaps=[{"t": 1.0, "pids": [101, 202]}])
    assert row["verdict"] == "FAIL" and "two-reader" in row["reason"], row
    body = _legacy_body()
    body["install"]["steps"][0]["detail"].pop("legacy_stop")
    assert _legacy_judge(body=body)["verdict"] == "FAIL"
    refused = {"ok": False, "error_code": "METHOD_NOT_FOUND", "probe": "daemon.handoff_stop"}
    assert _legacy_judge(setup_rc=2, body=refused)["verdict"] == "FAIL"
    assert _legacy_judge(old_pids=[])["verdict"] == "INSUFFICIENT"


@pytest.mark.core_portable
@pytest.mark.memory_only
def test_legacy_refusal_no_longer_accepted_for_0_3_x():
    """REFUSAL_LEGACY_HANDOFF 只用於非 legacy 的不支援交接 daemon；0.3.x daemon 被拒絕即 FAIL（OD-48）。"""
    before = {"daemon_pids": [101], "entries": {"serialwrap": "/pipx/bin/serialwrap"}, "files": {"config.yaml": "a"}}
    after = json.loads(json.dumps(before))
    refused = {"ok": False, "error_code": "METHOD_NOT_FOUND", "probe": "daemon.handoff_stop"}
    row = uc.judge_upgrade_running_refusal("upgrade_with_old_daemon_running", before, after, refused, legacy=True)
    assert row["verdict"] == "FAIL" and "OD-48" in row["reason"], row
    row = uc.judge_upgrade_running_refusal("upgrade_with_old_daemon_running", before, after, refused, legacy=False)
    assert row["verdict"] == "PASS", row


@pytest.mark.core_portable
@pytest.mark.memory_only
def test_seed_requires_binding_effective_in_baseline():
    """基線 session list 沒有 COM7 或 by-id 仍是 YAML 原值 → seed FAIL，避免 binding 相容檢查空轉（e270e89#1）。"""
    aliases = [{"alias": "upgbench", "session_id": "shellboard:COM7"},
               {"alias": "pinned", "device_by_id": "/dev/serial/by-id/usb-UPGRADE_PIN-if00-port0"}]
    bound = [{"session_id": "shellboard:COM7", "device_by_id": "/dev/serial/by-id/usb-UPGRADE_REBOUND-if00-port0"}]
    files = ["config.yaml", "profiles/bench.yaml"]
    ok = uc.judge_seed("seed_user_data", rcs=[0, 0, 0, 0], baseline={"aliases": aliases, "sessions": bound},
                       config_files=files)
    assert ok["verdict"] == "PASS", ok
    assert ok["detail"]["sessions"] == bound
    yaml_value = [{"session_id": "shellboard:COM7", "device_by_id": "/dev/serial/by-id/usb-UPGRADE_TEST-if00-port0"}]
    row = uc.judge_seed("seed_user_data", rcs=[0, 0, 0, 0], baseline={"aliases": aliases, "sessions": yaml_value},
                        config_files=files)
    assert row["verdict"] == "FAIL", row
    row = uc.judge_seed("seed_user_data", rcs=[0, 0, 0, 0], baseline={"aliases": aliases, "sessions": []},
                        config_files=files)
    assert row["verdict"] == "FAIL", row
    row = uc.judge_seed("seed_user_data", rcs=[0, 0, 0, 0], baseline={"aliases": aliases[:1], "sessions": bound},
                        config_files=files)
    assert row["verdict"] == "FAIL", row
    row = uc.judge_seed("seed_user_data", rcs=[0, 1, 0, 0], baseline={"aliases": aliases, "sessions": bound},
                        config_files=files)
    assert row["verdict"] == "FAIL", row
    row = uc.judge_seed("seed_user_data", rcs=[0, 0, 0, 0], baseline={"aliases": aliases, "sessions": bound},
                        config_files=["config.yaml"])
    assert row["verdict"] == "FAIL", row


@pytest.mark.core_portable
@pytest.mark.memory_only
def test_rollback_success_path_requires_old_daemon_and_config():
    """setup --rollback 若成功：CLI、daemon 版本都須為 0.3.2，config 須逐位元組保留（e270e89#3）。"""
    cfg = {"config.yaml": "a"}
    good = uc.judge_rollback_success("rollback_command", cli_version="serialwrap 0.3.2",
                                     daemon_version="0.3.2", cfg_before=cfg, cfg_after=dict(cfg))
    assert good["verdict"] == "PASS", good
    assert uc.judge_rollback_success("rollback_command", cli_version="serialwrap 0.3.2", daemon_version="0.4.0",
                                     cfg_before=cfg, cfg_after=dict(cfg))["verdict"] == "FAIL"
    assert uc.judge_rollback_success("rollback_command", cli_version="serialwrap 0.3.2", daemon_version="0.3.2",
                                     cfg_before=cfg, cfg_after={})["verdict"] == "FAIL"
    assert uc.judge_rollback_success("rollback_command", cli_version="serialwrap 0.4.0", daemon_version="0.3.2",
                                     cfg_before=cfg, cfg_after=dict(cfg))["verdict"] == "FAIL"


# ---------- runner 與映像 ----------

@pytest.mark.core_portable
@pytest.mark.memory_only
def test_systemd_system_mode_required_checks_cover_legacy_direct_setup():
    """OD-48 SPEC-GAP #10：systemd-system 只驗「0.3.2 daemon 執行中直接 setup」成功路徑，另立必要檢查集合；
    完整流程（rollback／降級／重新升級）的必要集合不變。"""
    required = uc.REQUIRED_CHECKS_SYSTEMD_SYSTEM
    for cid in ("old_install_0_3_2", "legacy_handoff_direct_setup", "upgrade_with_old_daemon_running",
                "entries_replaced", "config_preserved_upgrade", "new_daemon_started", "supervision_reconciled",
                "doctor_green_new", "no_two_reader"):
        assert cid in required, cid
    assert set(required) <= set(uc.REQUIRED_CHECKS)
    assert "rollback_command" not in required and "downgrade_manual" not in required
    rows = [{"id": cid, "verdict": "PASS"} for cid in required]
    assert uc.overall_verdict(rows, required=required) == "PASS"
    assert uc.overall_verdict(rows, required=uc.REQUIRED_CHECKS) == "INSUFFICIENT"
    missing = [r for r in rows if r["id"] != "legacy_handoff_direct_setup"]
    assert uc.overall_verdict(missing, required=required) == "INSUFFICIENT"


@pytest.mark.core_portable
@pytest.mark.memory_only
def test_managed_profile_overwrite_must_match_bundle_content():
    """S1-f3c66b4-1：套件管理的 profile 只允許被覆寫成新 bundle 的權威內容；遺失或其他內容必須 FAIL，
    其餘檔案維持逐位元組比較。"""
    managed = "/etc/serialwrap/profiles/default.yaml"
    before = {"config.yaml": "c0", "profiles/bench.yaml": "b0", managed: "old", "/etc/serialwrap/profiles/bench.yaml": "b1"}
    expected = {managed: "new"}
    ok = dict(before, **{managed: "new"})
    assert uc.judge_files_preserved("cfg", before, ok, expected_overwrites=expected)["verdict"] == "PASS"
    assert uc.judge_files_preserved("cfg", before, dict(before), expected_overwrites=expected)["verdict"] == "PASS"
    corrupted = dict(before, **{managed: "garbage"})
    r = uc.judge_files_preserved("cfg", before, corrupted, expected_overwrites=expected)
    assert r["verdict"] == "FAIL" and r["detail"]["changed"] == [managed]
    deleted = {k: v for k, v in before.items() if k != managed}
    r = uc.judge_files_preserved("cfg", before, deleted, expected_overwrites=expected)
    assert r["verdict"] == "FAIL" and r["detail"]["missing"] == [managed]
    # 沒有權威內容的檔案（使用者自加的 /etc profile）被改寫仍 FAIL。
    user_changed = dict(ok, **{"/etc/serialwrap/profiles/bench.yaml": "x"})
    assert uc.judge_files_preserved("cfg", before, user_changed, expected_overwrites=expected)["verdict"] == "FAIL"
    # 預設（未給權威內容）語意不變。
    assert uc.judge_files_preserved("cfg", before, ok)["verdict"] == "FAIL"


@pytest.mark.core_portable
@pytest.mark.memory_only
def test_system_driver_keeps_managed_profiles_in_snapshot():
    """S1-f3c66b4-1：driver 不得把套件管理檔從快照排除。"""
    text = UPGRADE_CONTAINER.read_text(encoding="utf-8")
    assert "if k not in managed" not in text
    assert "expected_overwrites" in text


@pytest.mark.core_portable
@pytest.mark.process_rpc
def test_p290_migration_preservation_is_exact():
    """p290 只核准 prpl template 缺欄位到 `[CTRL_C]` 的插入；其他 bytes 與已有值嚴格保留。"""
    import hashlib

    path = "profiles/custom.yaml"
    before = (
        b"# user comment\nprofiles:\n  renamed-prpl:\n    platform: prpl\n"
        b"    prompt_regex: 'root@board'\ntargets: []\n"
    )
    migrated = (
        b"# user comment\nprofiles:\n  renamed-prpl:\n    platform: prpl\n"
        b"    prompt_regex: 'root@board'\n    timeout_recovery_keys: [CTRL_C]\ntargets: []\n"
    )
    before_hashes = {path: hashlib.sha256(before).hexdigest()}
    after_hashes = {path: hashlib.sha256(migrated).hexdigest()}
    exact = uc.judge_files_preserved_with_p290_migration(
        "config_preserved_upgrade", before_hashes, after_hashes,
        before_bytes={path: before}, after_bytes={path: migrated},
    )
    assert exact["verdict"] == "PASS", exact
    assert exact["detail"]["p290_migrated"] == [path]

    sequence_before = (
        b"profiles:\n  - name: renamed-prpl\n    platform: prpl\n    prompt_regex: x\n"
        b"targets: []\n"
    )
    sequence_after = (
        b"profiles:\n  - name: renamed-prpl\n    platform: prpl\n    prompt_regex: x\n"
        b"    timeout_recovery_keys: [CTRL_C]\ntargets: []\n"
    )
    sequence = uc.judge_files_preserved_with_p290_migration(
        "config_preserved_upgrade",
        {path: hashlib.sha256(sequence_before).hexdigest()},
        {path: hashlib.sha256(sequence_after).hexdigest()},
        before_bytes={path: sequence_before}, after_bytes={path: sequence_after},
    )
    assert sequence["verdict"] == "PASS", sequence
    package_mismatch = uc.judge_files_preserved_with_p290_migration(
        "config_preserved_upgrade", before_hashes, after_hashes,
        before_bytes={path: before}, after_bytes={path: migrated},
        expected_overwrites={path: hashlib.sha256(b"authoritative package asset").hexdigest()},
    )
    assert package_mismatch["verdict"] == "FAIL", package_mismatch

    for invalid in (
        migrated.replace(b"root@board", b"root@changed"),
        migrated.replace(b"[CTRL_C]", b"[CTRL_D]"),
        migrated.replace(b"    timeout_recovery_keys", b"      timeout_recovery_keys"),
    ):
        rejected = uc.judge_files_preserved_with_p290_migration(
            "config_preserved_upgrade", before_hashes,
            {path: hashlib.sha256(invalid).hexdigest()},
            before_bytes={path: before}, after_bytes={path: invalid},
        )
        assert rejected["verdict"] == "FAIL", rejected

    already_set = b"profiles:\n  prpl:\n    platform: prpl\n    timeout_recovery_keys: []\n"
    overwritten = already_set.replace(b"[]", b"[CTRL_C]")
    rejected = uc.judge_files_preserved_with_p290_migration(
        "config_preserved_upgrade",
        {path: hashlib.sha256(already_set).hexdigest()},
        {path: hashlib.sha256(overwritten).hexdigest()},
        before_bytes={path: already_set}, after_bytes={path: overwritten},
    )
    assert rejected["verdict"] == "FAIL", rejected


@pytest.mark.core_portable
@pytest.mark.process_rpc
def test_p290_system_profile_accepts_exact_migration_with_expected_asset():
    """expected_overwrites 不得遮蔽合法的缺欄精確遷移。"""
    import hashlib

    path = "/etc/serialwrap/profiles/default.yaml"
    before = (
        b"# owner profile\nprofiles:\n  renamed-prpl:\n    platform: prpl\n"
        b"    prompt_regex: 'root@board'\n"
    )
    after = before + b"    timeout_recovery_keys: [CTRL_C]\n"
    package_asset = b"profiles:\n  prpl-template:\n    platform: prpl\n    timeout_recovery_keys: [CTRL_C]\n"
    result = uc.judge_files_preserved_with_p290_migration(
        "config_preserved_upgrade",
        {path: hashlib.sha256(before).hexdigest()},
        {path: hashlib.sha256(after).hexdigest()},
        before_bytes={path: before},
        after_bytes={path: after},
        expected_overwrites={path: hashlib.sha256(package_asset).hexdigest()},
    )
    assert result["verdict"] == "PASS", result
    assert result["detail"]["p290_migrated"] == [path]


@pytest.mark.core_portable
@pytest.mark.process_rpc
def test_p290_system_profile_rejects_full_asset_overwrite_of_explicit_values():
    """套件資產 hash 命中也不能授權整檔覆寫既有 [] 或 null。"""
    import hashlib

    path = "/etc/serialwrap/profiles/default.yaml"
    package_asset = b"profiles:\n  prpl-template:\n    platform: prpl\n    timeout_recovery_keys: [CTRL_C]\n"
    expected = {path: hashlib.sha256(package_asset).hexdigest()}
    for explicit in (b"[]", b"null"):
        before = (
            b"# owner template and unrelated settings\nprofiles:\n  custom:\n    platform: prpl\n"
            b"    timeout_recovery_keys: " + explicit + b"\nother_setting: retained\n"
        )
        result = uc.judge_files_preserved_with_p290_migration(
            "config_preserved_upgrade",
            {path: hashlib.sha256(before).hexdigest()},
            {path: hashlib.sha256(package_asset).hexdigest()},
            before_bytes={path: before},
            after_bytes={path: package_asset},
            expected_overwrites=expected,
        )
        assert result["verdict"] == "FAIL", result
        assert result["detail"]["changed"] == [path], result


@pytest.mark.core_portable
@pytest.mark.memory_only
def test_p290_system_profile_overwrite_without_bytes_is_insufficient():
    """缺少前後 bytes 時，expected_overwrites 不能替 system profile 的整檔覆寫背書。"""
    import hashlib

    path = "/etc/serialwrap/profiles/default.yaml"
    before = b"profiles:\n  custom:\n    platform: prpl\n    timeout_recovery_keys: null\n"
    package_asset = b"profiles:\n  prpl-template:\n    platform: prpl\n    timeout_recovery_keys: [CTRL_C]\n"
    result = uc.judge_files_preserved_with_p290_migration(
        "config_preserved_upgrade",
        {path: hashlib.sha256(before).hexdigest()},
        {path: hashlib.sha256(package_asset).hexdigest()},
        before_bytes={},
        after_bytes={},
        expected_overwrites={path: hashlib.sha256(package_asset).hexdigest()},
    )
    assert result["verdict"] == "FAIL", result
    assert result["detail"]["changed"] == [path], result


@pytest.mark.core_portable
@pytest.mark.process_rpc
def test_p290_long_comment_profile_comparison_is_iterative(monkeypatch):
    """超過 Python 遞迴上限的合法插入與非法改寫都要得到結構化判定。"""
    import hashlib

    path = "/etc/serialwrap/profiles/default.yaml"
    comments = b"".join(f"# 保留註解 {i}\n".encode("utf-8") for i in range(1_200))
    before = comments + b"profiles:\n  renamed-prpl:\n    platform: prpl\n"
    after = before + b"    timeout_recovery_keys: [CTRL_C]\n"

    def judge(candidate: bytes) -> dict[str, Any]:
        return uc.judge_files_preserved_with_p290_migration(
            "config_preserved_upgrade",
            {path: hashlib.sha256(before).hexdigest()},
            {path: hashlib.sha256(candidate).hexdigest()},
            before_bytes={path: before},
            after_bytes={path: candidate},
        )

    # Windows pipe stdin may use a legacy code page. Wrap the child probe's decoder
    # portably so UTF-8 bytes for Chinese comments fail under CP-1252 on either host.
    monkeypatch.setattr(
        uc,
        "_P290_YAML_PROBE",
        "import io, sys\nsys.stdin = io.TextIOWrapper(sys.stdin.buffer, encoding='cp1252')\n"
        + uc._P290_YAML_PROBE,
    )

    assert judge(after)["verdict"] == "PASS"
    illegal = after.replace("# 保留註解 1\n".encode("utf-8"), b"# changed\n", 1)
    rejected = judge(illegal)
    assert rejected["verdict"] == "FAIL", rejected


@pytest.mark.core_portable
@pytest.mark.memory_only
def test_p290_post_setup_expectation_rejects_missing_recovery_keys(tmp_path):
    """遷移後 p289 gate 必須見到欄位；該補未補仍判 FAIL。"""
    asset = tmp_path / "asset.yaml"
    live = tmp_path / "live.yaml"
    asset.write_text("profiles:\n  prpl-template:\n    platform: prpl\n    timeout_recovery_keys: [CTRL_C]\n", encoding="utf-8")
    live.write_text("profiles:\n  prpl-template:\n    platform: prpl\n", encoding="utf-8")
    row = uc.judge_p290_profile_migration(
        "p290_profile_migration", asset, live,
        migration_policy_id="p290-template-migration-v1",
    )
    assert row["verdict"] == "FAIL", row
    assert row["detail"]["live_profile_has_field"] is False


@pytest.mark.core_portable
@pytest.mark.memory_only
def test_p290_downgrade_preserves_post_migration_profiles():
    """rollback 與降級以成功遷移後 snapshot 作保存基準，且不可刪掉新增欄位。"""
    import hashlib

    before = b"profiles:\n  prpl:\n    platform: prpl\n"
    migrated = before + b"    timeout_recovery_keys: [CTRL_C]\n"
    post_migration = {"profiles/default.yaml": hashlib.sha256(migrated).hexdigest()}
    kept = uc.judge_rollback_success(
        "rollback_command", cli_version="serialwrap 0.3.2", daemon_version="0.3.2",
        cfg_before=post_migration, cfg_after=dict(post_migration),
    )
    assert kept["verdict"] == "PASS", kept
    removed = uc.judge_rollback_success(
        "rollback_command", cli_version="serialwrap 0.3.2", daemon_version="0.3.2",
        cfg_before=post_migration,
        cfg_after={"profiles/default.yaml": hashlib.sha256(before).hexdigest()},
    )
    assert removed["verdict"] == "FAIL", removed
    assert uc.judge_files_preserved("config_preserved_downgrade", post_migration,
                                    dict(post_migration))["verdict"] == "PASS"
    assert uc.judge_files_preserved(
        "config_preserved_downgrade", post_migration,
        {"profiles/default.yaml": hashlib.sha256(before).hexdigest()},
    )["verdict"] == "FAIL"


def _p290_wal_record(seq: int, payload: bytes) -> dict[str, Any]:
    return {"seq": seq, "dir": "TX", "payload_b64": base64.b64encode(payload).decode("ascii")}


class _P290RecoveryFakeSw:
    def __init__(self, recovery: dict[str, Any]) -> None:
        self.recovery = recovery
        self.commands: list[str] = []
        self.shell_pids = iter((4_201, 4_201))

    def session(self, _com: str) -> dict[str, Any]:
        return {"state": "READY"}

    def run(self, *args: str) -> dict[str, Any]:
        if args[:2] == ("wal", "current-seq"):
            return {"ok": True, "seq": 100}
        if args[:2] == ("log", "tail-raw"):
            return {"ok": True, "wal_file_exists": True, "truncated": False,
                    "records": [_p290_wal_record(101, b"\x03")]}
        raise AssertionError(args)

    def submit_and_wait(self, _com: str, command: str, **_kwargs: Any) -> dict[str, Any]:
        self.commands.append(command)
        if command == "sleep 30":
            return self.recovery
        if command.startswith("echo P290_SHELL_ID_") and command.endswith("_$$"):
            marker = command.removeprefix("echo ").removesuffix("_$$")
            return {"status": "done", "stdout": f"{marker}_{next(self.shell_pids)}"}
        marker = command.removeprefix("echo ")
        return {"status": "done", "stdout": marker}


def _p290_case_context(recovery: dict[str, Any]) -> SimpleNamespace:
    sw = _P290RecoveryFakeSw(recovery)
    notes: dict[str, str] = {}
    return SimpleNamespace(
        sw=sw,
        cfg={"boards": [{"com": "COM0", "platform": "prpl"}]},
        note=lambda name, body: notes.setdefault(name, body) or name,
        notes=notes,
    )


@pytest.mark.core_portable
@pytest.mark.memory_only
def test_p290_regression_fake_driver_accepts_done_ctrl_c_recovery():
    """回歸 driver 依 command status 契約接受 done／null error_code／CTRL_C。"""
    ctx = _p290_case_context({"status": "done", "error_code": None, "recovery_action": "CTRL_C"})
    result = p290_case._run(ctx)
    assert result.verdict == "PASS", result
    assert ctx.sw.commands[0].startswith("echo P290_SHELL_ID_")
    assert ctx.sw.commands[0].endswith("_$$")
    assert ctx.sw.commands[1] == "sleep 30"
    assert ctx.sw.commands[2] == ctx.sw.commands[0]
    assert ctx.sw.commands[3].startswith("echo P290_ALIVE_")
    assert "keys=[3]" in ctx.notes["recovery-key-sequence.txt"]


@pytest.mark.core_portable
@pytest.mark.memory_only
def test_p290_regression_fake_driver_rejects_failed_recovery():
    """fake driver 的失敗 command status 不得被誤判成 Ctrl-C 已恢復。"""
    ctx = _p290_case_context({"status": "failed", "error_code": "PROMPT_TIMEOUT", "recovery_action": "NONE"})
    result = p290_case._run(ctx)
    assert result.verdict == "FAIL", result
    assert result.reason_code == "timeout_not_recovered_by_ctrl_c"
    assert len(ctx.sw.commands) == 2
    assert ctx.sw.commands[0].startswith("echo P290_SHELL_ID_")
    assert ctx.sw.commands[0].endswith("_$$")
    assert ctx.sw.commands[1] == "sleep 30"


@pytest.mark.core_portable
@pytest.mark.memory_only
def test_p290_regression_fake_driver_rejects_shell_identity_change():
    """recovery 後若 ash PID 改變，fake driver 必須拒絕即使 echo 命令成功。"""
    ctx = _p290_case_context({"status": "done", "error_code": None, "recovery_action": "CTRL_C"})
    ctx.sw.shell_pids = iter((4_201, 9_802))
    result = p290_case._run(ctx)
    assert result.verdict == "FAIL", result
    assert result.reason_code == "shell_identity_changed"


@pytest.mark.core_portable
@pytest.mark.memory_only
def test_upgrade_image_grants_swtest_sudo_for_system_mode():
    """systemd-system 模式以 swtest 執行 `setup --system --with-sudo`，映像需提供免密碼 sudo。"""
    text = DOCKERFILE.read_text(encoding="utf-8")
    assert " sudo " in text
    assert "swtest ALL=(ALL) NOPASSWD: ALL" in text


def _dockerfile_instructions(text: str) -> list[tuple[str, str]]:
    """Dockerfile → `(指令, 參數)` 序列：略過註解與空行，把行尾 `\\` 續行併成一個指令。"""
    out: list[tuple[str, str]] = []
    pending = ""
    for raw in text.splitlines():
        line = raw.strip()
        if not line or line.startswith("#"):
            continue
        if line.endswith("\\"):
            pending += line[:-1] + " "
            continue
        keyword, _, args = (pending + line).strip().partition(" ")
        out.append((keyword.upper(), " ".join(args.split())))
        pending = ""
    assert not pending, f"Dockerfile 以續行結尾：{pending!r}"
    return out


def _shell_and_chain(command: str) -> list[str]:
    """把 RUN 的 shell 命令依最外層 `&&` 切成依序執行的子命令（引號內的 `&&` 不切）。"""
    parts: list[str] = []
    current: list[str] = []
    quote = ""
    i = 0
    while i < len(command):
        ch = command[i]
        if quote:
            if ch == quote:
                quote = ""
        elif ch in "\"'":
            quote = ch
        elif command.startswith("&&", i):
            parts.append("".join(current).strip())
            current = []
            i += 2
            continue
        current.append(ch)
        i += 1
    parts.append("".join(current).strip())
    return [part for part in parts if part]


def _assert_apt_bootstraps_ca_over_https(path: Path) -> None:
    """依 Dockerfile 的指令執行順序模擬 APT 設定狀態（不看字面行號／出現次數）。

    要保護的意圖（PR #278 第 3 輪：hosted runner 連不到 archive.ubuntu.com:80）：
    - 任何 `apt-get update` 之前，Ubuntu 套件源已改成 https（archive 與 security 都要）；
    - 基底映像沒有 CA bundle，只在安裝 ca-certificates 的那一段暫時關閉 HTTPS 憑證鏈驗證；
    - CA 裝好後移除該暫時設定並重新 `apt-get update`，其餘套件都在驗證開啟的狀態下安裝，映像最後不留該設定。
    """
    commands = [cmd for keyword, args in _dockerfile_instructions(path.read_text(encoding="utf-8"))
                if keyword == "RUN" for cmd in _shell_and_chain(args)]
    hosts = ("archive.ubuntu.com", "security.ubuntu.com")
    https_hosts: set[str] = set()
    bootstrap_file: str | None = None       # 目前生效的「關閉 Verify-Peer」設定檔
    bootstrap_count = 0
    ca_installed = False
    updated_since_verify_restored = True     # 尚未關閉過驗證時不需要重新 update
    updates = 0
    for cmd in commands:
        words = cmd.split()
        if 'Acquire::https::Verify-Peer "false"' in cmd:
            target = cmd.rsplit(">", 1)[-1].strip()
            assert target.startswith("/etc/apt/apt.conf.d/"), (path, cmd)
            assert updates == 0, f"{path}：暫時關閉 Verify-Peer 必須在第一次 apt-get update 之前"
            bootstrap_file = target
            bootstrap_count += 1
        elif words[:2] == ["sed", "-i"] and "ubuntu.sources" in cmd:
            for host in hosts:
                if f"s|http://{host}/ubuntu|https://{host}/ubuntu|g" in cmd:
                    https_hosts.add(host)
        elif words[:2] == ["apt-get", "update"]:
            assert https_hosts == set(hosts), f"{path}：apt-get update 之前必須先把 {hosts} 改成 https（目前 {sorted(https_hosts)}）"
            updates += 1
            if bootstrap_file is None:
                updated_since_verify_restored = True
        elif words[:2] == ["apt-get", "install"]:
            assert updates >= 1, f"{path}：apt-get install 之前必須先 apt-get update"
            if bootstrap_file is not None:
                assert "ca-certificates" in words, f"{path}：Verify-Peer 關閉期間只能是安裝 CA bundle 的那一次 install：{cmd}"
                ca_installed = True
            else:
                assert updated_since_verify_restored, f"{path}：恢復憑證鏈驗證後必須重新 apt-get update 才能安裝套件：{cmd}"
        elif words[:1] == ["rm"] and bootstrap_file is not None and bootstrap_file in words:
            assert ca_installed, f"{path}：CA bundle 裝好之前不得移除暫時設定（之後的 https 會全部失敗）"
            bootstrap_file = None
            updated_since_verify_restored = False
    assert bootstrap_count == 1, f"{path}：暫時關閉 Verify-Peer 只能發生一次（實際 {bootstrap_count}）"
    assert ca_installed and bootstrap_file is None, f"{path}：映像不得殘留關閉 Verify-Peer 的 APT 設定"
    assert updated_since_verify_restored, f"{path}：恢復憑證鏈驗證後必須重新 apt-get update"


@pytest.mark.core_portable
@pytest.mark.memory_only
def test_upgrade_image_pins_same_base_as_systemd_image():
    """升級容器與 OD-16 (5) systemd 容器使用同一個 ubuntu:24.04 digest，且不放 repo 內容、不連網安裝依賴。"""
    def base(path: Path) -> str:
        return next(args for keyword, args in _dockerfile_instructions(path.read_text(encoding="utf-8")) if keyword == "FROM")
    assert base(DOCKERFILE) == base(SYSTEMD_DOCKERFILE)
    for path in (DOCKERFILE, SYSTEMD_DOCKERFILE):
        _assert_apt_bootstraps_ca_over_https(path)
    text = DOCKERFILE.read_text(encoding="utf-8")
    assert not any(keyword in ("COPY", "ADD") for keyword, _ in _dockerfile_instructions(text))
    for pkg in ("pipx", "systemd", "dbus-user-session"):
        assert pkg in text, pkg
    assert "python3-yaml" not in text, "升級驗證映像不得以系統 PyYAML 遮住 bundle 缺少執行期依賴"


def _docker_available() -> bool:
    if shutil.which("docker") is None:
        return False
    try:
        return subprocess.run(["docker", "info"], capture_output=True, timeout=60).returncode == 0
    except (OSError, subprocess.TimeoutExpired):
        return False


@pytest.mark.core_portable
@pytest.mark.memory_only
def test_run_upgrade_reads_new_version_from_version_file():
    text = RUN_UPGRADE.read_text(encoding="utf-8")
    assert re.search(r"^NEW_VERSION=[0-9]", text, re.M) is None, "run-upgrade.sh 不得寫死 NEW_VERSION"
    assert '"$REPO_ROOT/VERSION"' in text


# POSIX-only：bash runner 需 POSIX bash、git 與 python3。
@pytest.mark.posix_only
@pytest.mark.process_rpc
def test_run_upgrade_dry_run_lists_both_modes_and_isolation(tmp_path):
    r = subprocess.run(["bash", str(RUN_UPGRADE), "--dry-run", "--out", str(tmp_path / "ev")],
                       cwd=REPO, capture_output=True, text=True, timeout=120)
    assert r.returncode == 0, r.stdout + r.stderr
    out = r.stdout
    assert "git archive v0.3.2" in out
    assert f"--release-bundle --stage 3 --profile release --version-override {NEW_VERSION}" in out
    assert "pip download --only-binary=:all:" in out
    assert "--network none" in out
    assert f"SW_UPGRADE_NEW_VERSION={NEW_VERSION}" in out
    for mode in ("systemd-user", "on-demand"):
        assert f"--mode {mode}" in out, out
    assert "/dev/ttyUSB" not in out and "--device" not in out


# POSIX-only：bash runner 需 POSIX bash、git 與 python3。
@pytest.mark.posix_only
@pytest.mark.process_rpc
def test_run_upgrade_dry_run_systemd_system_mode_is_explicit_only(tmp_path):
    """OD-48 SPEC-GAP #10：systemd-system 只能明確指定；預設（all）仍是 systemd-user 與 on-demand 兩種。"""
    r = subprocess.run(["bash", str(RUN_UPGRADE), "--dry-run", "--mode", "systemd-system", "--out", str(tmp_path / "ev")],
                       cwd=REPO, capture_output=True, text=True, timeout=120)
    assert r.returncode == 0, r.stdout + r.stderr
    assert "--mode systemd-system" in r.stdout and "--mode systemd-user" not in r.stdout
    assert "--network none" in r.stdout
    r = subprocess.run(["bash", str(RUN_UPGRADE), "--dry-run", "--out", str(tmp_path / "ev2")],
                       cwd=REPO, capture_output=True, text=True, timeout=120)
    assert r.returncode == 0, r.stdout + r.stderr
    assert "--mode systemd-system" not in r.stdout


# ---------- release 前置第 2 輪 OWNER-BATCH #2：bundle 比照 release workflow 以 /usr/bin/python3.12 build venv 建立 ----------

def _fake_docker(tmp_path: Path) -> tuple[Path, Path]:
    """PATH 首位放假 docker：只記錄呼叫並失敗，確保 fail-closed 測試絕不碰真的 docker。"""
    bindir = tmp_path / "fakebin"
    bindir.mkdir()
    log = tmp_path / "docker-calls.log"
    fake = bindir / "docker"
    fake.write_text(f'#!/bin/sh\necho "$*" >> "{log}"\nexit 1\n', encoding="utf-8")
    fake.chmod(0o755)
    return bindir, log


def _docker_calls(log: Path) -> list[str]:
    return log.read_text(encoding="utf-8").splitlines() if log.is_file() else []


def _runner_repo(tmp_path: Path, script: Path) -> tuple[Path, Path]:
    """只複製受測入口到獨立 Git fixture，不修改正在開發的工作樹。"""
    repo = tmp_path / "repo"
    entry = repo / script.relative_to(REPO)
    entry.parent.mkdir(parents=True)
    shutil.copy2(script, entry)
    # run-upgrade.sh 由 VERSION 讀新版候選，fixture 要帶同一份 VERSION。
    shutil.copy2(REPO / "VERSION", repo / "VERSION")
    if script.name == "mkbundle.sh":
        # T16-a2：mkbundle.sh 在 Git 工作樹檢查之前，先以 `python3 -m tools.stage3 retirement bundle-plan` 守門
        # （讀 packaging/python_daemon_retirement.json），fixture 要帶這兩份依賴。
        shutil.copytree(REPO / "tools" / "stage3", repo / "tools" / "stage3",
                        ignore=shutil.ignore_patterns("__pycache__"))
        shutil.copy2(REPO / "tools" / "__init__.py", repo / "tools" / "__init__.py")
        (repo / "packaging").mkdir()
        shutil.copy2(REPO / "packaging" / "python_daemon_retirement.json",
                     repo / "packaging" / "python_daemon_retirement.json")
    (repo / "input.txt").write_text("原始輸入\n", encoding="utf-8")
    (repo / ".gitignore").write_text("/target/\n", encoding="utf-8")
    for args in (["init", "-q"], ["add", "."],
                 ["-c", "user.name=測試", "-c", "user.email=test@example.invalid",
                  "commit", "-qm", "test: 建立隔離輸入"]):
        subprocess.run(["git", *args], cwd=repo, check=True, capture_output=True)
    return repo, entry


@pytest.mark.posix_only
@pytest.mark.process_rpc
def test_wheel_download_targets_container_python_even_on_host313(tmp_path):
    """主機 pip 以 3.13 選 wheel 的替身；runner 必須明確指定容器的 CPython／ABI／平台。"""
    repo, entry = _runner_repo(tmp_path, RUN_UPGRADE)
    bindir, docker_log = _fake_docker(tmp_path)
    pip_log = tmp_path / "pip.json"
    fake = bindir / "python3"
    fake.write_text(
        f"#!{sys.executable}\nimport json, os, sys\n"
        f"if sys.argv[1:4] == ['-m', 'pip', 'download']:\n"
        f"    open({str(pip_log)!r}, 'w').write(json.dumps(sys.argv[4:]))\n"
        "    sys.exit(0)\n"
        f"os.execv({sys.executable!r}, [{sys.executable!r}, *sys.argv[1:]])\n",
        encoding="utf-8",
    )
    fake.chmod(0o755)
    vdir = tmp_path / "bundle" / "versions" / NEW_VERSION
    (vdir / "py").mkdir(parents=True)
    (vdir / "release-manifest.json").write_text(json.dumps({"bundle_version": NEW_VERSION}), encoding="utf-8")
    (vdir / "py" / "pyvenv.cfg").write_text(
        "home = /usr/bin\ninclude-system-site-packages = false\n", encoding="utf-8")
    wheel = tmp_path / "serialwrap-0.3.2-py3-none-any.whl"
    wheel.write_bytes(b"wheel fixture")
    result = subprocess.run(
        ["bash", str(entry), "--out", str(repo / "target" / "ev"), "--wheel", str(wheel),
         "--bundle", str(vdir.parents[1])], cwd=repo, capture_output=True, text=True, timeout=30,
        env=dict(os.environ, PATH=f"{bindir}:{os.environ['PATH']}"),
    )
    assert pip_log.exists(), result.stdout + result.stderr
    args = json.loads(pip_log.read_text(encoding="utf-8"))
    for option, value in (("--python-version", "3.12"), ("--implementation", "cp"),
                          ("--abi", "cp312"), ("--platform", "manylinux_2_17_x86_64")):
        assert option in args and args[args.index(option) + 1] == value, args
    assert any(c.startswith("build ") for c in _docker_calls(docker_log)), result.stderr


@pytest.mark.posix_only
@pytest.mark.process_rpc
@pytest.mark.parametrize("script", [RUN_UPGRADE, REPO / "scripts" / "rust" / "mkbundle.sh"],
                         ids=["upgrade", "release_bundle"])
@pytest.mark.parametrize("dirty", ["tracked", "staged", "untracked"])
def test_evidence_entry_refuses_dirty_source_before_side_effects(tmp_path, script, dirty):
    """未提交來源不得以 HEAD 冒充證據版本，且須在建置／下載／Docker 前拒絕。"""
    repo, entry = _runner_repo(tmp_path, script)
    if dirty == "untracked":
        (repo / "unknown.py").write_text("# 未追蹤來源\n", encoding="utf-8")
    else:
        (repo / "input.txt").write_text("未提交輸入\n", encoding="utf-8")
        if dirty == "staged":
            subprocess.run(["git", "add", "input.txt"], cwd=repo, check=True)
    bindir, docker_log = _fake_docker(tmp_path)
    tool_log = tmp_path / "build-calls.log"
    for name in ("cargo", "rustc"):
        tool = bindir / name
        tool.write_text(f'#!/bin/sh\necho "$*" >> "{tool_log}"\nexit 97\n', encoding="utf-8")
        tool.chmod(0o755)
    out = repo / "target" / "evidence"
    args = ["--out", str(out)]
    if script.name == "mkbundle.sh":
        # Stage 3 在退役前後都是規則表允許的正式候選；舊形狀退役後會先被規則表擋下，走不到工作樹檢查。
        args += ["--release-bundle", "--stage", "3", "--profile", "release"]
    result = subprocess.run(["bash", str(entry), *args], cwd=repo, capture_output=True, text=True,
                            timeout=30, env=dict(os.environ, PATH=f"{bindir}:{os.environ['PATH']}"))
    assert result.returncode == 3, result.stdout + result.stderr
    assert "工作樹" in result.stderr and "乾淨" in result.stderr, result.stderr
    assert not out.exists()
    assert not tool_log.exists()
    assert _docker_calls(docker_log) == []


@pytest.mark.core_portable
@pytest.mark.memory_only
def test_upgrade_driver_new_version_matches_version_file():
    """容器 driver 的 NEW_VERSION 是本次 release 候選，必須等於 VERSION；升版漏改時 Docker 證據會標錯版本。"""
    assert _load_driver().NEW_VERSION == NEW_VERSION


@pytest.mark.core_portable
@pytest.mark.memory_only
def test_upgrade_report_hashes_actual_container_driver(tmp_path, monkeypatch):
    """只替代執行 phase，仍走真正報告輸出，雜湊綁定實際載入的兩支 driver。"""
    drv = _load_driver()

    def execute(driver):
        driver.rows = [uc.row(cid, "PASS", "隔離替身") for cid in uc.REQUIRED_CHECKS]

    monkeypatch.setattr(drv.Driver, "execute", execute)
    monkeypatch.setenv("SW_UPGRADE_DRIVER_REVISION", "a" * 40)
    monkeypatch.setattr(sys, "argv", [str(UPGRADE_CONTAINER), "--mode", "on-demand", "--wheel", "w.whl",
                                    "--bundle", str(tmp_path / "bundle"), "--out", str(tmp_path / "ev")])
    assert drv.main() == 0
    report = json.loads((tmp_path / "ev" / "upgrade-report.json").read_text(encoding="utf-8"))
    expected = {path.name: hashlib.sha256(path.read_bytes()).hexdigest()
                for path in (UPGRADE_CONTAINER, Path(drv.uc.__file__))}
    assert report.get("driver_sha256") == expected
    assert report["driver_git_revision"] == "a" * 40
    assert str(REPO) not in json.dumps(report)


# POSIX-only：bash runner 需 POSIX bash、git 與 python3。
@pytest.mark.posix_only
@pytest.mark.process_rpc
def test_run_upgrade_dry_run_builds_bundle_with_system_python312_venv(tmp_path):
    """bundle 以 /usr/bin/python3.12 建的 build venv 執行 mkbundle（PATH 首位為 build venv），並列出
    pyvenv.cfg `home = /usr/bin` 檢查；與 release workflow 的 publish-linux-bundle 同一做法與釘版。"""
    out_dir = tmp_path / "ev"
    r = subprocess.run(["bash", str(RUN_UPGRADE), "--dry-run", "--out", str(out_dir)],
                       cwd=REPO, capture_output=True, text=True, timeout=120)
    assert r.returncode == 0, r.stdout + r.stderr
    work = out_dir.resolve() / "work"
    lines = r.stdout.splitlines()
    assert f"+ /usr/bin/python3.12 -m venv {work}/build-venv" in [line.rstrip() for line in lines], r.stdout
    pip = next(line for line in lines if f"{work}/build-venv/bin/python3 -m pip install" in line)
    assert "pyyaml==6.0.3" in pip and "jsonschema==4.10.3" in pip, pip
    mk = next(line for line in lines if "mkbundle.sh" in line)
    assert mk.startswith(f"+ env PATH={work}/build-venv/bin:"), mk
    assert f"--release-bundle --stage 3 --profile release --version-override {NEW_VERSION}" in mk
    check = next(line for line in lines if line.startswith("+ require"))
    assert check == f"+ require no {work}/bundle-{NEW_VERSION}/versions/{NEW_VERSION}/py", check
    assert lines.index(check) > lines.index(mk)


# POSIX-only：bash runner 需 POSIX bash、git 與 python3。
@pytest.mark.posix_only
@pytest.mark.process_rpc
@pytest.mark.parametrize("kind", ["missing", "not_usr_bin"])
def test_run_upgrade_fails_closed_without_system_python312(tmp_path, kind):
    """主機沒有 /usr/bin/python3.12（或指定的直譯器不在 /usr/bin）→ 建任何東西之前 rc=3 fail-closed，
    不回退 PATH 上的其他 python，也不碰 docker。"""
    bindir, log = _fake_docker(tmp_path)
    if kind == "missing":
        python = tmp_path / "missing" / "python3.12"
    else:
        # 真的可執行的 3.12 直譯器，但實體不在 /usr/bin（如 toolcache／自編 Python）：不得接受
        python = tmp_path / "other" / "python3.12"
        python.parent.mkdir()
        shutil.copy2(os.path.realpath(sys.executable), python)
    env = dict(os.environ, PATH=f"{bindir}:{os.environ['PATH']}", SW_UPGRADE_SYSTEM_PYTHON=str(python))
    out_dir = tmp_path / "ev"
    r = subprocess.run(["bash", str(RUN_UPGRADE), "--out", str(out_dir),
                        "--wheel", str(tmp_path / "serialwrap-0.3.2-py3-none-any.whl")],
                       cwd=REPO, capture_output=True, text=True, timeout=120, env=env)
    assert r.returncode == 3, r.stdout + r.stderr
    assert "/usr/bin/python3.12" in r.stderr and "不回退" in r.stderr, r.stderr
    work = out_dir / "work"
    assert not (work / "build-venv").exists() and not (work / f"bundle-{NEW_VERSION}").exists()
    assert not list(work.glob("wheels/*.whl"))
    assert _docker_calls(log) == []


# POSIX-only：bash runner 需 POSIX bash、git 與 python3。
@pytest.mark.posix_only
@pytest.mark.process_rpc
@pytest.mark.parametrize("cfg", [
    None,
    "home = /opt/hostedtoolcache/Python/3.12.3/x64/bin\ninclude-system-site-packages = false\nversion = 3.12.3\n",
    "home = /usr/local/bin\ninclude-system-site-packages = false\nversion = 3.12.3\n",
    "home = /usr/bin\ninclude-system-site-packages = true\nversion = 3.12.3\n",
], ids=["missing_cfg", "toolcache_home", "usr_local_home", "system_site_packages"])
def test_run_upgrade_rejects_bundle_runtime_not_bound_to_usr_bin(tmp_path, cfg):
    """`--bundle` 提供的（或自建的）bundle runtime 的 pyvenv.cfg 不是 `home = /usr/bin`＋
    `include-system-site-packages = false`（或缺檔）→ 建映像之前 rc=3 fail-closed。"""
    bindir, log = _fake_docker(tmp_path)
    vdir = tmp_path / "bundle" / "versions" / NEW_VERSION
    (vdir / "py").mkdir(parents=True)
    (vdir / "release-manifest.json").write_text(json.dumps({"bundle_version": NEW_VERSION}), encoding="utf-8")
    if cfg is not None:
        (vdir / "py" / "pyvenv.cfg").write_text(cfg, encoding="utf-8")
    wheel = tmp_path / "serialwrap-0.3.2-py3-none-any.whl"
    wheel.write_bytes(b"")
    env = dict(os.environ, PATH=f"{bindir}:{os.environ['PATH']}")
    r = subprocess.run(["bash", str(RUN_UPGRADE), "--out", str(tmp_path / "ev"), "--wheel", str(wheel),
                        "--bundle", str(tmp_path / "bundle")],
                       cwd=REPO, capture_output=True, text=True, timeout=120, env=env)
    assert r.returncode == 3, r.stdout + r.stderr
    assert "pyvenv.cfg" in r.stderr, r.stderr
    calls = _docker_calls(log)
    assert not [c for c in calls if c.split()[:1] in (["build"], ["run"], ["exec"])], calls


_RETIRED_MARK = {"stage": "3", "retirement": {"python_daemon": "removed"},
                 "components": {"daemon": {"state_schema": "python-state-v0"}}}


@pytest.mark.posix_only
@pytest.mark.process_rpc
@pytest.mark.parametrize("retired,stage,check", [
    (False, 2, "py/pyvenv.cfg: home = /usr/bin, include-system-site-packages = false"),
    (True, 3, "require no "),
], ids=["with_python", "retired"])
def test_run_upgrade_builds_the_shape_the_retirement_switch_selects(tmp_path, retired, stage, check):
    """自備 metadata 的來源樹：建包 stage 與隨後的 runtime 檢查都跟著 `retired`。"""
    repo = tmp_path / "repo"
    for rel in ("scripts/docker", "scripts/rust", "tools/stage3"):
        shutil.copytree(REPO / rel, repo / rel, ignore=shutil.ignore_patterns("__pycache__"))
    for rel in ("VERSION", "tools/__init__.py"):
        shutil.copy2(REPO / rel, repo / rel)
    metadata = json.loads((REPO / "packaging" / "python_daemon_retirement.json").read_text(encoding="utf-8"))
    (repo / "packaging").mkdir()
    (repo / "packaging" / "python_daemon_retirement.json").write_text(
        json.dumps({**metadata, "retired": retired}), encoding="utf-8")
    r = subprocess.run(["bash", str(repo / "scripts/docker/run-upgrade.sh"), "--dry-run", "--out", str(tmp_path / "ev")],
                       cwd=repo, capture_output=True, text=True, timeout=120)
    assert r.returncode == 0, r.stdout + r.stderr
    lines = r.stdout.splitlines()
    build = next(i for i, line in enumerate(lines) if "mkbundle.sh" in line)
    require = next(i for i, line in enumerate(lines) if line.startswith("+ require"))
    assert f"--release-bundle --stage {stage} " in lines[build] and check in lines[require], r.stdout
    assert build < require
    # 指定 --bundle 時看那一包的形狀，不看來源的退役設定。
    vdir = tmp_path / "given" / "versions" / NEW_VERSION
    vdir.mkdir(parents=True)
    for marker, wanted in ((_RETIRED_MARK, f"require no {vdir}/py"), ({}, f"require {vdir}/py/pyvenv.cfg")):
        (vdir / "release-manifest.json").write_text(json.dumps(marker), encoding="utf-8")
        r = subprocess.run(["bash", str(repo / "scripts/docker/run-upgrade.sh"), "--dry-run", "--out", str(tmp_path / "ev"),
                            "--bundle", str(tmp_path / "given")], cwd=repo, capture_output=True, text=True, timeout=120)
        assert r.returncode == 0 and wanted in r.stdout, r.stdout + r.stderr


@pytest.mark.posix_only
@pytest.mark.process_rpc
@pytest.mark.parametrize("marker,has_py,message", [
    (_RETIRED_MARK, True, "標記不含 Python daemon，卻有"),
    ({**_RETIRED_MARK, "retirement": None}, False, "pyvenv.cfg"),
    ({**_RETIRED_MARK, "stage": "rust-2"}, False, "pyvenv.cfg"),
    ({**_RETIRED_MARK, "components": {"daemon": {}}}, False, "pyvenv.cfg"),
    ({**_RETIRED_MARK, "dev_build": True}, False, "pyvenv.cfg"),
], ids=["marked_but_has_py", "no_marker", "stage2_label", "no_state_schema", "dev_build"])
def test_run_upgrade_rejects_bundle_with_inconsistent_retirement(tmp_path, marker, has_py, message):
    """只有標記完整且沒有 py/ 的 bundle 免查 runtime；其餘在建映像之前 rc=3。"""
    bindir, log = _fake_docker(tmp_path)
    vdir = tmp_path / "bundle" / "versions" / NEW_VERSION
    vdir.mkdir(parents=True)
    if has_py:
        (vdir / "py").mkdir()
    (vdir / "release-manifest.json").write_text(json.dumps({"bundle_version": NEW_VERSION, **marker}), encoding="utf-8")
    wheel = tmp_path / "serialwrap-0.3.2-py3-none-any.whl"
    wheel.write_bytes(b"")
    env = dict(os.environ, PATH=f"{bindir}:{os.environ['PATH']}")
    r = subprocess.run(["bash", str(RUN_UPGRADE), "--out", str(tmp_path / "ev"), "--wheel", str(wheel),
                        "--bundle", str(tmp_path / "bundle")],
                       cwd=REPO, capture_output=True, text=True, timeout=120, env=env)
    assert r.returncode == 3 and message in r.stderr, r.stdout + r.stderr
    assert not [c for c in _docker_calls(log) if c.split()[:1] in (["build"], ["run"], ["exec"])]


@pytest.mark.core_portable
@pytest.mark.memory_only
def test_upgrade_environment_does_not_hide_missing_pyyaml():
    """升級容器不得用系統 PyYAML 或共享 site-packages 遮住一般 pipx 使用者缺依賴。"""
    container = UPGRADE_CONTAINER.read_text(encoding="utf-8")
    dockerfile = DOCKERFILE.read_text(encoding="utf-8")
    assert "--system-site-packages" not in container
    assert "python3-yaml" not in dockerfile
    assert "--find-links=/opt/sw-old" in container
    assert "pip download" in (REPO / "scripts" / "docker" / "run-upgrade.sh").read_text(encoding="utf-8")


@pytest.mark.core_portable
@pytest.mark.memory_only
def test_release_plan_accepts_only_real_stage1_gate_outcomes():
    plan = (REPO / "docs" / "rust-refactor" / "release-0.4.0-plan.md").read_text(encoding="utf-8")
    assert "`stage1a_gate.py` overall PASS" not in plan
    assert "VERIFIED" in plan and "IMPLEMENTED" in plan
    # OD-75：只放行已登記且符合特徵的 Python daemon 基線缺陷，未登記的失敗照擋
    assert "沒有未登記的 FAIL／INSUFFICIENT" in plan


@pytest.mark.posix_only
@pytest.mark.process_rpc
def test_run_upgrade_refuses_existing_evidence(tmp_path):
    out = tmp_path / "ev"
    (out / "systemd-user").mkdir(parents=True)
    (out / "systemd-user" / "upgrade-report.json").write_text("{}", encoding="utf-8")
    r = subprocess.run(["bash", str(RUN_UPGRADE), "--out", str(out), "--mode", "systemd-user"],
                       cwd=REPO, capture_output=True, text=True, timeout=120)
    assert r.returncode == 2, r.stdout + r.stderr


def _assert_bundle_source_report(report):
    check = next(row for row in report["checks"] if row["id"] == "new_daemon_started")
    detail = check["detail"]
    expected = Path("/", "home", "swtest", ".local", "share", "serialwrap", "versions") / NEW_VERSION
    exe_path = Path(detail["exe_path"])
    assert detail["from_bundle"] is True, check
    assert expected in exe_path.parents, check
    assert detail["exe_read_method"] in {"proc_exe", "runuser:swtest"}, check
    assert detail["exe_read_error"] is None, check
    assert "" not in detail["argv"], check


@pytest.mark.posix_only
@pytest.mark.process_rpc
@pytest.mark.supervisor_runtime
def test_docker_upgrade_0_3_2_to_0_4_0(tmp_path):
    """實跑：兩種監管模式各自完成 0.3.2 安裝→新版升級→降級回 0.3.2→重新升級，全部檢查 PASS。"""
    if not _docker_available():
        pytest.skip("cap_missing:docker：本機無可用 docker daemon（能力式 SKIP，證據不足，非 PASS）")
    if subprocess.run(["git", "rev-parse", "-q", "--verify", "refs/tags/v0.3.2"], cwd=REPO,
                      capture_output=True).returncode != 0:
        pytest.skip("cap_missing:tag_v0.3.2：版本庫沒有 v0.3.2 tag（證據不足，非 PASS）")
    out = tmp_path / "ev"
    r = subprocess.run(["bash", str(RUN_UPGRADE), "--out", str(out)], cwd=REPO, capture_output=True,
                       text=True, timeout=1800, env=dict(os.environ))
    reports = {}
    for mode in ("systemd-user", "on-demand"):
        path = out / mode / "upgrade-report.json"
        reports[mode] = json.loads(path.read_text(encoding="utf-8")) if path.is_file() else None
    diag = json.dumps({m: None if rep is None else [c for c in rep.get("checks", []) if c.get("verdict") != "PASS"]
                       for m, rep in reports.items()}, ensure_ascii=False)[:4000]
    assert r.returncode == 0, r.stdout[-2000:] + r.stderr[-2000:] + diag
    for mode, rep in reports.items():
        assert rep is not None, f"{mode} 未產生 upgrade-report.json"
        assert rep["verdict"] == "PASS", diag
        assert rep["evidence_layer"] == "L1.5-docker"
        assert rep["old_version"] == "0.3.2" and rep["new_version"] == NEW_VERSION
        _assert_bundle_source_report(rep)


# ---------- OD-50：install.sh 升級路徑（0.3.2 pipx、daemon 已停止 → install.sh --bundle） ----------

@pytest.mark.core_portable
@pytest.mark.memory_only
def test_install_sh_scenario_required_checks_and_verdict():
    """install-sh 情境另列必要檢查；升級情境的 REQUIRED_CHECKS 不因 install-sh 而變（OD-48 合入後為下列 19 項，
    含 legacy_handoff_direct_setup；逐項釘住，不只比長度）。"""
    assert uc.REQUIRED_CHECKS == (
        "old_install_0_3_2", "seed_user_data", "doctor_green_old", "upgrade_with_old_daemon_running",
        "legacy_handoff_direct_setup", "upgrade_after_stop", "entries_replaced", "config_preserved_upgrade",
        "new_daemon_started", "supervision_reconciled", "state_compatible_upgrade", "doctor_green_new",
        "rollback_command", "downgrade_manual", "config_preserved_downgrade", "state_compatible_downgrade",
        "doctor_green_downgrade", "reupgrade", "no_two_reader")
    assert "install_sh_upgrade" not in uc.REQUIRED_CHECKS
    assert "old_daemon_stopped" not in uc.REQUIRED_CHECKS
    required = uc.REQUIRED_INSTALL_SH_CHECKS
    assert {"old_install_0_3_2", "old_daemon_stopped", "install_sh_upgrade", "entries_replaced",
            "config_preserved_upgrade", "new_daemon_started", "doctor_green_new", "no_two_reader"} <= set(required)
    assert "upgrade_with_old_daemon_running" not in required
    rows = [{"id": cid, "verdict": "PASS"} for cid in required]
    assert uc.overall_verdict(rows, required=required) == "PASS"
    assert uc.overall_verdict(rows[:-1], required=required) == "INSUFFICIENT"
    # 預設仍以升級情境的完整集合判定：install-sh 的檢查集合不足以讓升級情境 PASS
    assert uc.overall_verdict(rows) == "INSUFFICIENT"
    # 亦不足以讓 systemd-system（OD-48）情境 PASS：缺 legacy_handoff_direct_setup 等
    assert uc.overall_verdict(rows, required=uc.REQUIRED_CHECKS_SYSTEMD_SYSTEM) == "INSUFFICIENT"


@pytest.mark.core_portable
@pytest.mark.memory_only
def test_attached_legacy_scenario_required_checks_are_separate():
    """attached-legacy 另列必要檢查，不影響既有 19／19／13 矩陣。"""
    assert len(uc.REQUIRED_CHECKS) == 19
    assert len(uc.REQUIRED_CHECKS_SYSTEMD_SYSTEM) == 13
    required = uc.REQUIRED_ATTACHED_LEGACY_CHECKS
    assert required == ("old_install_0_3_2", "attached_session_ready", "user_session_processes",
                        "holder_scan_permission", "attached_legacy_setup")
    assert not (set(required) - {"old_install_0_3_2"}) & set(uc.REQUIRED_CHECKS)
    rows = [{"id": cid, "verdict": "PASS"} for cid in required]
    assert uc.overall_verdict(rows, required=required) == "PASS"
    assert uc.overall_verdict(rows[:-1], required=required) == "INSUFFICIENT"


@pytest.mark.core_portable
@pytest.mark.memory_only
@pytest.mark.parametrize("kwargs, verdict", [
    ({}, "PASS"),
    # 現行 bug：等滿 330 秒回 TIMEOUT（legacy_stop_pending，rc=2）
    ({"setup_rc": 2, "body": {"ok": False, "error_code": "TIMEOUT", "reason": "legacy_stop_pending"},
      "elapsed_s": 331.0, "status_after": None, "old_alive_after": [101]}, "FAIL"),
    ({"elapsed_s": 130.0}, "FAIL"),
    ({"status_after": {"version": "0.3.2"}}, "FAIL"),
    ({"old_alive_after": [101]}, "FAIL"),
])
def test_judge_attached_legacy_setup(kwargs, verdict):
    base = dict(setup_rc=0, body={"ok": True}, elapsed_s=8.0, status_after={"version": "0.4.0"},
                old_pids=[101], old_alive_after=[], new_version="0.4.0")
    base.update(kwargs)
    assert uc.judge_attached_legacy_setup("attached_legacy_setup", **base)["verdict"] == verdict


@pytest.mark.core_portable
@pytest.mark.memory_only
@pytest.mark.parametrize("key", ["install", "update"])
def test_judge_attached_legacy_setup_reads_nested_diagnostics(key):
    """失敗時 legacy_stop 只在 stop_supervisor 步驟、detail 只在報告內，診斷不得遺失。"""
    legacy = {"holders_status": "partial", "waited_ms": 330150, "uninspectable_procs": [{"pid": 62}]}
    report = {"steps": [{"step": "stop_supervisor", "detail": {"legacy_stop": legacy}}],
              "detail": {"waited_ms": 330150, "alive_pids": []}}
    body = {"ok": False, "error_code": "TIMEOUT", "reason": "legacy_stop_pending", key: report}
    result = uc.judge_attached_legacy_setup(
        "attached_legacy_setup", setup_rc=2, body=body, elapsed_s=331.0, status_after=None,
        old_pids=[101], old_alive_after=[], new_version="0.4.0")
    assert result["verdict"] == "FAIL"
    assert result["detail"]["legacy_stop"] == legacy
    assert result["detail"]["detail"] == report["detail"]


@pytest.mark.core_portable
@pytest.mark.memory_only
def test_judge_attached_legacy_setup_prefers_top_level_diagnostics():
    top = {"holders_status": "partial", "waited_ms": 5118}
    body = {"ok": True, "legacy_stop": top, "detail": {"note": "top"},
            "install": {"steps": [{"step": "stop_supervisor", "detail": {"legacy_stop": {"waited_ms": 1}}}]}}
    result = uc.judge_attached_legacy_setup(
        "attached_legacy_setup", setup_rc=0, body=body, elapsed_s=6.9, status_after={"version": "0.4.0"},
        old_pids=[101], old_alive_after=[], new_version="0.4.0")
    assert result["verdict"] == "PASS"
    assert result["detail"]["legacy_stop"] == top
    assert result["detail"]["detail"] == {"note": "top"}


@pytest.mark.posix_only
@pytest.mark.process_rpc
def test_run_upgrade_dry_run_attached_legacy_scenario(tmp_path):
    r = subprocess.run(["bash", str(RUN_UPGRADE), "--dry-run", "--scenario", "attached-legacy", "--out", str(tmp_path / "ev")],
                       cwd=REPO, capture_output=True, text=True, timeout=120)
    assert r.returncode == 0, r.stdout + r.stderr
    out = r.stdout
    assert "--network none" in out
    assert out.count("--scenario attached-legacy") == 1, out
    assert "--mode systemd-user" in out and "--mode on-demand" not in out
    assert "/dev/ttyUSB" not in out and "--device" not in out
    r = subprocess.run(["bash", str(RUN_UPGRADE), "--dry-run", "--scenario", "attached-legacy", "--mode", "on-demand",
                        "--out", str(tmp_path / "ev2")], cwd=REPO, capture_output=True, text=True, timeout=120)
    assert r.returncode == 2, r.stdout + r.stderr


def _install_body(**install):
    base = {"op": "install", "to_version": "0.4.0"}
    base.update(install)
    return {"ok": True, "install": base}


@pytest.mark.core_portable
@pytest.mark.memory_only
@pytest.mark.parametrize("kwargs,verdict", [
    ({}, "PASS"),
    ({"rc": 1}, "FAIL"),
    ({"body": {"ok": False, "error_code": "METHOD_NOT_FOUND"}}, "FAIL"),
    ({"body": _install_body(to_version="0.3.2")}, "FAIL"),
    ({"output": "[serialwrap] SHA256 驗證通過"}, "FAIL"),  # 缺 pipx uninstall 提示
    ({"pipx_venv_left": False}, "FAIL"),  # install.sh 不得自動移除舊 pipx
    ({"leftover_tmp": ["/tmp/serialwrap-install.abc"]}, "FAIL"),
])
def test_judge_install_sh(kwargs, verdict):
    args = {"rc": 0, "body": _install_body(), "output": "可執行 `pipx uninstall serialwrap` 移除舊版",
            "pipx_venv_left": True, "leftover_tmp": []}
    args.update(kwargs)
    r = uc.judge_install_sh("install_sh_upgrade", **args)
    assert r["verdict"] == verdict, r


@pytest.mark.core_portable
@pytest.mark.memory_only
@pytest.mark.parametrize("kwargs,verdict", [
    ({}, "PASS"),
    ({"pipx_venv_left": True}, "FAIL"),
    ({"output": "可執行 `pipx uninstall serialwrap` 移除舊版"}, "FAIL"),
    ({"rc": 1}, "FAIL"),
], ids=["removed", "still_there", "hint_only", "rc"])
def test_judge_install_sh_of_retired_bundle_requires_pipx_removed(kwargs, verdict):
    args = {"rc": 0, "body": _install_body(), "output": "已移除舊版 pipx 安裝（legacy pipx install removed）：/x",
            "pipx_venv_left": False, "leftover_tmp": [], "retired": True}
    args.update(kwargs)
    r = uc.judge_install_sh("install_sh_upgrade", **args)
    assert r["verdict"] == verdict, r


@pytest.mark.posix_only
@pytest.mark.process_rpc
def test_run_upgrade_dry_run_install_sh_scenario(tmp_path):
    r = subprocess.run(["bash", str(RUN_UPGRADE), "--dry-run", "--scenario", "install-sh", "--out", str(tmp_path / "ev")],
                       cwd=REPO, capture_output=True, text=True, timeout=120)
    assert r.returncode == 0, r.stdout + r.stderr
    out = r.stdout
    assert "--network none" in out
    assert "install.sh:/opt/sw-installer/install.sh:ro" in out
    assert f"serialwrap-{NEW_VERSION}-linux-x86_64.tar.gz" in out
    for mode in ("systemd-user", "on-demand"):
        assert f"--mode {mode}" in out, out
    assert out.count("--scenario install-sh") == 2, out
    assert "/dev/ttyUSB" not in out and "--device" not in out


@pytest.mark.posix_only
@pytest.mark.process_rpc
def test_run_upgrade_rejects_unknown_scenario(tmp_path):
    r = subprocess.run(["bash", str(RUN_UPGRADE), "--dry-run", "--scenario", "bogus", "--out", str(tmp_path / "ev")],
                       cwd=REPO, capture_output=True, text=True, timeout=120)
    assert r.returncode == 2, r.stdout + r.stderr


# POSIX-only：bash runner 需 POSIX bash、git 與 python3。
@pytest.mark.posix_only
@pytest.mark.process_rpc
def test_install_sh_scenario_rejects_systemd_system_mode(tmp_path):
    """OD-48 合入後 --mode 多了 systemd-system；install-sh 情境的 driver 沒有該模式的 phase（setup 需 --with-sudo、
    監管檢查走 system unit），組合須在 runner 與 driver 兩端都以 rc=2 拒絕，不得跑出錯置判定的報告。"""
    r = subprocess.run(["bash", str(RUN_UPGRADE), "--dry-run", "--scenario", "install-sh", "--mode", "systemd-system",
                        "--out", str(tmp_path / "ev")], cwd=REPO, capture_output=True, text=True, timeout=120)
    assert r.returncode == 2, r.stdout + r.stderr
    assert "systemd-system" in r.stderr
    assert "docker run" not in r.stdout
    r = subprocess.run([sys.executable, str(UPGRADE_CONTAINER), "--mode", "systemd-system", "--wheel", "w.whl",
                        "--bundle", str(tmp_path / "b"), "--out", str(tmp_path / "out"), "--scenario", "install-sh",
                        "--installer", "/x/install.sh", "--bundle-tarball", "/x/t.tar.gz"],
                       capture_output=True, text=True, timeout=60)
    assert r.returncode == 2, r.stdout + r.stderr
    assert "systemd-system" in r.stderr
    assert not (tmp_path / "out").exists()


@pytest.mark.posix_only
@pytest.mark.process_rpc
@pytest.mark.supervisor_runtime
def test_docker_install_sh_upgrade_from_0_3_2(tmp_path):
    """實跑（OD-50）：兩種監管模式各自 0.3.2 pipx 安裝→停 daemon→`install.sh --bundle <新版 tarball>`→升級成功。"""
    if not _docker_available():
        pytest.skip("cap_missing:docker：本機無可用 docker daemon（能力式 SKIP，證據不足，非 PASS）")
    if subprocess.run(["git", "rev-parse", "-q", "--verify", "refs/tags/v0.3.2"], cwd=REPO,
                      capture_output=True).returncode != 0:
        pytest.skip("cap_missing:tag_v0.3.2：版本庫沒有 v0.3.2 tag（證據不足，非 PASS）")
    out = tmp_path / "ev"
    r = subprocess.run(["bash", str(RUN_UPGRADE), "--scenario", "install-sh", "--out", str(out)], cwd=REPO,
                       capture_output=True, text=True, timeout=1800, env=dict(os.environ))
    reports = {}
    for mode in ("systemd-user", "on-demand"):
        path = out / mode / "upgrade-report.json"
        reports[mode] = json.loads(path.read_text(encoding="utf-8")) if path.is_file() else None
    diag = json.dumps({m: None if rep is None else [c for c in rep.get("checks", []) if c.get("verdict") != "PASS"]
                       for m, rep in reports.items()}, ensure_ascii=False)[:4000]
    assert r.returncode == 0, r.stdout[-2000:] + r.stderr[-2000:] + diag
    for mode, rep in reports.items():
        assert rep is not None, f"{mode} 未產生 upgrade-report.json"
        assert rep["scenario"] == "install-sh"
        assert rep["verdict"] == "PASS", diag
        assert {c["id"] for c in rep["checks"]} >= set(uc.REQUIRED_INSTALL_SH_CHECKS)
        _assert_bundle_source_report(rep)
