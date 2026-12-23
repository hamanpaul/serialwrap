"""T6-2 L2／L3 接線 PR D2 的替身（``tests/test_stage3_ab_runner_hardware.py`` 用）。

以 ``stage3_fakes.write_linux_hardware_manifest`` 為底，在假 repo 補上真的 ``realhw``／``regression`` 原始碼、reset 與指紋
命令及模板設定，再把 ``run_ab`` 的外部相依換成替身。替換點一律是來源模組的屬性，沒有替換到時只會失敗：

- 命令（git、TestPilot、realhw、監管查詢、本側 CLI、``usbipd state``、跨 OS 探測、``tmux list-sessions``、docker 查詢）
  全經 ``HwRunner``；沒有登記的命令丟 ``AssertionError`` 並記在 ``Rig.unexpected``。
- ``side_daemon.listener``：依單一 ``FakeDaemon`` 狀態回答；起停命令、``session list``、釋放探測都讀同一個狀態。
- ``bench_guard.check``、``side_resources.survey``：呼叫**真函式**，只把 ``/proc`` 與 by-id／by-path 換成合成目錄。
- 宣告的 ``/dev/serial/by-id`` 路徑以 ``os.path.realpath`` 對到 ``/dev/null``、``/dev/zero``（只查屬性、不開啟）。
- ``release_check.boot_ticks_now``：每次呼叫遞增，可分辨兩側的起點。
- ``os.kill``、``os.killpg``、``os.system``、``subprocess.Popen``：``run_ab`` 期間是絆線。

本檔不啟動 daemon、不開裝置、不送訊號。需要的 Unix socket 與檔案鎖都在本次測試自己的 ``TMPDIR``。
"""

from __future__ import annotations

import contextlib
import fcntl
import json
import os
import platform
import shutil
import socket
import subprocess
import tempfile
from pathlib import Path
from typing import Any, Callable, Iterator, Mapping, Sequence

import yaml

import fakes_disposition as fd
import fakes_suites as fs
import fakes_suites_l23 as f23
import stage3_fakes as fakes
from stage3_fakes import sha256_file
from tools.stage3 import ab_manifest, ab_runner, bench_guard, dut_state, release_check, side_daemon, side_resources
from tools.stage3.proc import CmdResult

REPO_ROOT = fs.REPO_ROOT
# 匯入時就留下原函式：同一測試建第二個 Rig 時不會疊在前一個替身上。
_REAL_CHECK = bench_guard.check
_REAL_SURVEY = side_resources.survey
_REAL_FRESH_INSTANCE = dut_state.fresh_instance
_REAL_REALPATH = os.path.realpath
BOARDS = fakes.LINUX_HW_BOARDS
DEVICE_PATHS = tuple(fakes.hw_device_path(board["serial"]) for board in BOARDS)
# 宣告的 by-id 路徑在測試機上不存在；realpath 對到兩個一定存在的字元裝置節點，只做屬性查詢。
DEVICE_NODES = dict(zip(DEVICE_PATHS, ("/dev/null", "/dev/zero")))
# 一律是不存在的路徑：替身漏接時真的執行也只會 FileNotFoundError。
USBIPD_EXE = "/nonexistent/sw-fake-usbipd.exe"
CROSS_OS_ARGV = ("/nonexistent/sw-fake-peer-serialwrap", "session", "list")
RESET_ARGV = ("{cli_exe}", "rig", "reset")
FINGERPRINT_ARGV = ("{cli_exe}", "rig", "fingerprint")
EXPECTED_FINGERPRINT = {"board": "fake-.*"}
PIDS = {"A": 4101, "B": 4202}
OTHER_PID = 990001
RESIDUE_PID = 777001
TEMPLATE_PATHS = {"l2": "regression/testbed.stage3.yaml", "l3": "realhw/config.stage3.json"}
TEMPLATE_KEYS = {"l2": "testbed_template", "l3": "realhw_config_template"}


def cmd(rc: int = 0, stdout: str = "", *, timed_out: bool = False) -> CmdResult:
    return CmdResult(rc=rc, stdout=stdout, stderr="", elapsed_s=0.0, timed_out=timed_out)


def json_cmd(document: Mapping[str, Any], rc: int = 0) -> CmdResult:
    return cmd(rc, json.dumps(document) + "\n")


# ---------------------------------------------------------------- 假 repo 與 manifest


def _read_template(path: Path, layer: str) -> dict[str, Any]:
    text = path.read_text(encoding="utf-8")
    return yaml.safe_load(text) if layer == "l2" else json.loads(text)


def _write_template(path: Path, layer: str, document: Mapping[str, Any]) -> None:
    if layer == "l2":
        text = yaml.safe_dump(dict(document), sort_keys=True, allow_unicode=True)
    else:
        text = json.dumps(document, ensure_ascii=False, sort_keys=True)
    path.write_text(text, encoding="utf-8", newline="\n")


def _write_manifest(path: Path, document: Mapping[str, Any]) -> None:
    path.write_text(json.dumps(document, ensure_ascii=False, sort_keys=True, indent=2) + "\n",
                    encoding="utf-8", newline="\n")


def build_repo(
    repo: Path,
    *,
    layer: str,
    endpoint: str,
    overrides: Mapping[str, Any] | None = None,
    template: Callable[[dict[str, Any]], None] | None = None,
    template_serials: Mapping[str, str] | None = None,
    prepare: Callable[[Path], None] | None = None,
) -> Path:
    """建立 Linux L2／L3 的假 repo，回傳 manifest 路徑。模板改動後重算模板與全部工具樹的摘要。"""
    repo.mkdir(parents=True)
    f23._copy_tool_sources(repo)
    values: dict[str, Any] = {
        "dut.reset_argv": list(RESET_ARGV),
        "dut.fingerprint_argv": list(FINGERPRINT_ARGV),
        "dut.expected_fingerprint": dict(EXPECTED_FINGERPRINT),
        "reverify.enabled": False,
    }
    values.update(overrides or {})
    manifest = fakes.write_linux_hardware_manifest(repo, layer=layer, endpoint=endpoint,
                                                   template_serials=template_serials, **values)
    path = repo / TEMPLATE_PATHS[layer]
    document = _read_template(path, layer)
    if layer == "l2":
        document.update(allow_destructive=True, authorized_boards=[BOARDS[0]["com"]], cross_os_probe_argv=[])
    else:
        document.update(cross_os_probe_argv=list(CROSS_OS_ARGV), usbipd_exe=USBIPD_EXE)
    if template is not None:
        template(document)
    _write_template(path, layer, document)
    if prepare is not None:
        prepare(repo)                      # 要進凍結工具樹的額外檔案
    doc = json.loads(manifest.read_text(encoding="utf-8"))
    doc["suite"][TEMPLATE_KEYS[layer]]["sha256"] = sha256_file(path)
    doc["tools"] = [{"path": item["path"], "tree_sha256": fakes.tree_sha256(repo / item["path"])}
                    for item in doc["tools"]]
    _write_manifest(manifest, doc)
    fs._install_schemas(repo)
    return manifest


def freeze_disposition(manifest: Path, repo: Path, code_fields: Callable[[str], dict[str, Any] | None]) -> None:
    """寫出合成處置檔並以單檔項目凍結進 manifest 檔；``code_fields(case_id)`` 回 None 表示該案照常執行。"""
    loaded = ab_manifest.load_manifest(manifest, repo_root=repo)
    fields = {case_id: value for case_id in loaded.case_ids if (value := code_fields(case_id)) is not None}
    _frozen, digest = f23.freeze_disposition(loaded, fields)
    doc = json.loads(manifest.read_text(encoding="utf-8"))
    doc["tools"] = [item for item in doc["tools"] if item["path"] != fd.CONTRACT_REL]
    doc["tools"].append({"path": fd.CONTRACT_REL, "sha256": digest})
    _write_manifest(manifest, doc)


# ---------------------------------------------------------------- 單一 daemon 狀態


class FakeDaemon:
    """本側 daemon 與「別的 daemon」的狀態；起停命令、監聽者核對、session list 與釋放探測都讀這一份。"""

    def __init__(self, clock: fakes.FakeClock) -> None:
        self.clock = clock
        self.pid: int | None = None
        self.starttime = 0
        self.image = ""
        self.alive = False              # 本側行程是否還在
        self.listen_at: float | None = None
        self.other = False              # 別的 daemon 是否接上了同一個 socket

    def start(self, *, pid: int, starttime: int, image: str, listen_after_s: float = 0.0) -> None:
        self.pid, self.starttime, self.image = pid, starttime, image
        self.alive = True
        self.listen_at = self.clock.now() + listen_after_s

    def stop(self) -> None:
        self.alive = False
        self.listen_at = None

    def listening(self) -> str:
        """``ours``／``other``／``none``。"""
        if self.other:
            return "other"
        if self.alive and self.listen_at is not None and self.clock.now() >= self.listen_at - 1e-9:
            return "ours"
        return "none"

    def snapshot(self) -> tuple[bool, str]:
        return self.alive, self.listening()


class HwProbe(fs.RecordingProbe):
    """釋放探測替身：程序與 endpoint 狀態取自 ``FakeDaemon``，裝置沒有持有者。"""

    def __init__(self, rig: "Rig") -> None:
        super().__init__()
        self.rig = rig
        self.unknown_exclusive_side: str | None = None

    def pid_alive(self, pid: int) -> bool | None:
        self.calls.append(("pid_alive", pid))
        daemon = self.rig.daemon
        return (pid == daemon.pid and daemon.alive) or (pid == OTHER_PID and daemon.other)

    def descendants(self, pid: int) -> tuple[int, ...] | None:
        self.calls.append(("descendants", pid))
        return ()

    def process_images(self, pid: int) -> tuple[str, ...] | None:
        self.calls.append(("images", pid))
        daemon = self.rig.daemon
        if pid == OTHER_PID and daemon.other:
            return ("/nonexistent/other-serialwrapd",)
        return (daemon.image,) if pid == daemon.pid and daemon.alive else ()

    def endpoint_connectable(self, endpoint: str) -> bool | None:
        self.calls.append(("endpoint", endpoint))
        return endpoint == self.rig.endpoint and self.rig.daemon.listening() != "none"

    def scan_by_exe(self, match_paths: Sequence[str], *, not_before: int | None, image_checked: bool = False) -> Any:
        from tools.stage3.release_check import ExeScan

        self.calls.append(("scan", tuple(match_paths)))
        daemon = self.rig.daemon
        return ExeScan(pids=(daemon.pid,) if daemon.alive and daemon.pid else (), excluded=())

    def device_exclusive_open(self, path: str) -> bool | None:
        self.calls.append(("exclusive", path))
        if self.unknown_exclusive_side is not None and self.rig.side == self.unknown_exclusive_side:
            return None
        return True


# ---------------------------------------------------------------- 引擎與命令替身


class HwEngine(f23.EngineFake):
    """``EngineFake`` 加上本側標記（RS-2 的報告目錄名）與情境掛點。"""

    def __init__(self, rig: "Rig", repo: Path) -> None:
        super().__init__(repo, pids=PIDS)
        self.rig = rig

    def testpilot(self, argv: list[str], env: Mapping[str, str], *, bytes_output: bool) -> CmdResult:
        self.rig.record("engine", env)
        self.rig.check_engine_lock_fd()
        self.rig.hook("engine", env)
        result = super().testpilot(argv, env, bytes_output=bytes_output)
        record = self.invocations[-1]
        tag = env.get("SW_STAGE3_RESOURCE_TAG")
        if tag:
            record["tp_dirs"] = [path.rename(path.with_name(f"{path.name}-{tag}")) for path in record["tp_dirs"]]
        self.rig.hook("engine_done", env, record)
        return result

    def realhw(self, argv: list[str], env: Mapping[str, str], *, bytes_output: bool) -> CmdResult:
        self.rig.record("engine", env)
        self.rig.check_engine_lock_fd()
        self.rig.hook("engine", env)
        result = super().realhw(argv, env, bytes_output=bytes_output)
        self.rig.hook("engine_done", env, self.invocations[-1])
        return result


class HwRunner(f23.L23Runner):
    """``L23Runner``（git、TestPilot、realhw、監管查詢）加上本側 CLI 與 bench 工具；其他命令一律失敗。"""

    def __init__(self, rig: "Rig", engine: HwEngine, *, git: Any) -> None:
        super().__init__(engine, git=git)
        self.rig = rig

    def __call__(
        self,
        argv: Sequence[str],
        *,
        env: Mapping[str, str] | None = None,
        timeout: float | None = None,
        cwd: Path | None = None,
        bytes_output: bool = False,
        **options: Any,
    ) -> CmdResult:
        call_argv = [str(token) for token in argv]
        kind, sub = self._classify(call_argv)
        matched = self.rig.match(call_argv)
        if matched is None:
            known = kind in {"git", "testpilot", "realhw", "systemctl"} or (
                kind == "cli" and "supervision-mode" in call_argv)
            if not known:
                self.rig.unexpected.append(call_argv)
                raise AssertionError(f"沒有登記的命令：{call_argv}")
            return super().__call__(argv, env=env, timeout=timeout, cwd=cwd, bytes_output=bytes_output, **options)
        name, side = matched
        call_env = dict(env or {})
        self.calls.append({"kind": kind, "sub": sub, "argv": call_argv, "env": call_env, "side": side,
                           "round": call_env.get("SW_STAGE3_ROUND"), "timeout": timeout, "cwd": cwd,
                           "bytes_output": bytes_output, "options": dict(options)})
        result = self.rig.answer(name, side, call_argv, call_env)
        if bytes_output:
            return CmdResult(rc=result.rc, stdout=str(result.stdout).encode("utf-8"), stderr=b"",
                             elapsed_s=0.0, timed_out=result.timed_out)
        return result


# ---------------------------------------------------------------- 整體環境


class Rig:
    """一次 ``run_ab`` 的全部替身。建構時就把替身裝上（由 ``monkeypatch`` 還原）。"""

    denominator = "full"          # ``fakes_suites.AbEnv.frozen_checks`` 讀這個屬性

    def __init__(
        self,
        root: Path,
        monkeypatch: Any,
        *,
        layer: str = "l2",
        overrides: Mapping[str, Any] | None = None,
        template: Callable[[dict[str, Any]], None] | None = None,
        template_serials: Mapping[str, str] | None = None,
        disposition: Callable[[str], dict[str, Any] | None] | None = None,
        prepare: Callable[[Path], None] | None = None,
    ) -> None:
        self.root = Path(root)
        self.root.mkdir(parents=True)
        self.layer = layer
        # Unix socket 路徑有長度上限，另在 TMPDIR 下開短目錄放 endpoint 與 RUN_DIR。
        self.short = Path(tempfile.mkdtemp(prefix="hw-", dir=os.environ.get("TMPDIR") or "/tmp"))
        self.endpoint = str(self.short / "ep" / "side.sock")
        self.home = self.root / "home"
        lock_dir = self.home / ".local" / "state" / "serialwrap"
        lock_dir.mkdir(parents=True)
        self.lock_path = lock_dir / "bench.lock"
        self.tool_bin = self.root / "tool-bin"
        self.tool_bin.mkdir()
        for name in ("testpilot", "tmux"):
            stub = self.tool_bin / name
            stub.write_text("#!/bin/sh\n# 替身：不得被執行\nexit 97\n", encoding="utf-8", newline="\n")
            stub.chmod(0o755)
        monkeypatch.setenv("HOME", str(self.home))
        monkeypatch.setenv("PATH", f"{self.tool_bin}{os.pathsep}/usr/bin{os.pathsep}/bin")

        self.repo = self.root / "repo"
        self.manifest = build_repo(self.repo, layer=layer, endpoint=self.endpoint, overrides=overrides,
                                   template=template, template_serials=template_serials, prepare=prepare)
        if disposition is not None:
            freeze_disposition(self.manifest, self.repo, disposition)
        self.m = ab_manifest.load_manifest(self.manifest, repo_root=self.repo)
        self.out = self.root / "out"

        self.clock = fakes.FakeClock()
        self.ticks = 1000
        self.daemon = FakeDaemon(self.clock)
        self.session_states = {board["com"]: "READY" for board in BOARDS}
        self.current: tuple[str | None, int | None] = (None, None)
        self.log: list[tuple[str, str | None, int | None]] = []
        self.instances: dict[tuple[str, int], Any] = {}
        self.listener_calls: list[dict[str, Any]] = []
        self.boot_ticks: list[int] = []
        self.starttimes: dict[tuple[str, int | None], int] = {}
        self.identity_calls: list[bool] = []
        self.guard_calls: list[dict[str, Any]] = []
        self.survey_calls: list[dict[str, Any]] = []
        self.lock_checks: list[tuple[str, str | None, int | None, bool]] = []
        self.engine_lock_fds: list[bool] = []
        self.starts_with_listener: list[bool] = []
        self.unexpected: list[list[str]] = []
        self.trip_hits: list[str] = []
        self.hooks: dict[str, Callable[..., Any]] = {}
        self.sockets: list[socket.socket] = []

        self._synthetic_host()
        git = fs.GitSnapshot(self.repo, fs.repo_snapshot(self.repo), contract_revision=self.m.contract_revision)
        self.engine = HwEngine(self, self.repo)
        self._measure_python_side()
        self.runner = HwRunner(self, self.engine, git=git)
        self.probe = HwProbe(self)
        self._patch(monkeypatch)
        self.monkeypatch = monkeypatch

    def _measure_python_side(self) -> None:
        """A 側的 daemon 是 Python：分類器要看 live 量測的 argv（``f23.live_record`` 不帶），依本側 entry 補上。"""
        for side in self.m.sides:
            daemon = side.manifest_doc["components"]["daemon"]
            if daemon.get("implementation") != "python":
                continue
            bundle = Path(side.bundle_dir)
            runtime = (bundle / daemon["runtime"]["path"]).resolve()
            argv = [str(runtime)] + [str((bundle / item).resolve()) if item.endswith(".py") else item
                                     for item in daemon["entry"][1:]]
            record = {**f23.live_record(PIDS[side.label], runtime), "argv": argv}
            self.engine.set(side.label, live=[record, dict(record)])

    # -- 合成的主機

    def _synthetic_host(self) -> None:
        self.proc_root = self.root / "guard-proc"
        self.add_guard_process(1, ["/sbin/init"], "init")
        self.resource_proc = self.root / "resource-proc"
        self.resource_proc.mkdir()
        self.by_id = self.root / "serial" / "by-id"
        self.by_path = self.root / "serial" / "by-path"
        self.by_id.mkdir(parents=True)
        self.by_path.mkdir()
        for index, (path, node) in enumerate(DEVICE_NODES.items()):
            os.symlink(node, self.by_id / Path(path).name)
            os.symlink(node, self.by_path / f"pci-0000:00:14.0-usb-0:{index + 1}:1.0-port0")

    def add_guard_process(self, pid: int, argv: Sequence[str], comm: str) -> None:
        process = self.proc_root / str(pid)
        process.mkdir(parents=True)
        (process / "comm").write_text(comm + "\n", encoding="utf-8")
        (process / "cmdline").write_bytes(b"".join(item.encode() + b"\0" for item in argv))
        (process / "stat").write_text(
            f"{pid} ({comm}) S 0 {pid} {pid} 0 -1 4194560 100 0 0 0 1 2 0 0 20 0 1 0 2000 1000000 100\n",
            encoding="utf-8")

    def add_resource_process(self, tag: str, *, readable: bool = True) -> Path:
        """資源清點看到的一個本側開始後才啟動的行程；``readable=False`` 時環境讀不到（查不清楚）。"""
        process = self.resource_proc / str(RESIDUE_PID)
        process.mkdir()
        euid = os.geteuid()
        (process / "status").write_text(f"Name:\tserialwrapd\nUid:\t{euid} {euid} {euid} {euid}\n",
                                        encoding="utf-8")
        self.ticks += 1
        (process / "stat").write_text(
            f"{RESIDUE_PID} (serialwrapd) S 1 {RESIDUE_PID} {RESIDUE_PID} 0 -1 4194560 100 0 0 0 1 2 0 0 20 0 1 0 "
            f"{self.ticks} 1000000 100\n", encoding="utf-8")
        if readable:
            (process / "environ").write_bytes(f"SW_STAGE3_RESOURCE_TAG={tag}".encode("ascii") + b"\0")
            os.symlink("/nonexistent/serialwrapd", process / "exe")
        else:
            (process / "environ").mkdir()
        return process

    def listen_unix(self, path: Path) -> None:
        """在本次測試自己的目錄開一個只監聽、不 accept 的 Unix socket。"""
        server = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        server.bind(str(path))
        server.listen(1024)                 # 清點會反覆連線而這裡不 accept，backlog 要夠
        self.sockets.append(server)

    # -- 凍結模板

    def template_value(self, key: str, default: Any = None) -> Any:
        return _read_template(self.repo / TEMPLATE_PATHS[self.layer], self.layer).get(key, default)

    def template_boards(self) -> list[dict[str, Any]]:
        return [dict(board) for board in self.template_value("boards")]

    # -- 紀錄與掛點

    @property
    def side(self) -> str | None:
        return self.current[0]

    def record(self, what: str, env: Mapping[str, str] | None = None) -> None:
        side, round_number = self.current
        if env and env.get("SW_STAGE3_SIDE"):
            side, round_number = env["SW_STAGE3_SIDE"], int(env.get("SW_STAGE3_ROUND") or 0)
        self.log.append((what, side, round_number))
        self.lock_checks.append((what, side, round_number, self.lock_held()))

    def count(self, what: str, side: str | None = None) -> int:
        return sum(1 for name, label, _round in self.log if name == what and side in (None, label))

    def hook(self, name: str, *args: Any) -> Any:
        function = self.hooks.get(name)
        return function(*args) if function is not None else None

    def lock_held(self) -> bool:
        """由另一個開檔描述試鎖 bench 鎖檔；鎖檔不存在算沒有人持有。"""
        try:
            fd_ = os.open(str(self.lock_path), os.O_RDWR)
        except FileNotFoundError:
            return False
        try:
            try:
                fcntl.flock(fd_, fcntl.LOCK_EX | fcntl.LOCK_NB)
            except BlockingIOError:
                return True
            fcntl.flock(fd_, fcntl.LOCK_UN)
            return False
        finally:
            os.close(fd_)

    def lock_descriptors(self) -> list[int]:
        """本行程中仍指向 bench 鎖檔的描述子；以裝置與 inode 比對，不受編號重用影響。"""
        try:
            target = os.stat(self.lock_path)
        except FileNotFoundError:
            return []
        found = []
        for name in os.listdir("/proc/self/fd"):
            try:
                opened = os.fstat(int(name))
            except OSError:                 # 列目錄本身用掉的描述子，列完就關了
                continue
            if (opened.st_dev, opened.st_ino) == (target.st_dev, target.st_ino):
                found.append(int(name))
        return sorted(found)

    def check_engine_lock_fd(self) -> None:
        """LK-3：引擎那一次呼叫要以 ``pass_fds`` 帶著同一個 bench 鎖檔的描述子。"""
        options = self.runner.calls[-1].get("options") or {}
        matched = False
        try:
            target = os.stat(self.lock_path)
            for fd_ in options.get("pass_fds") or ():
                held = os.fstat(fd_)
                matched = matched or (held.st_dev, held.st_ino) == (target.st_dev, target.st_ino)
        except OSError:
            matched = False
        self.engine_lock_fds.append(matched)

    # -- 命令

    def match(self, argv: list[str]) -> tuple[str, str | None] | None:
        for side in self.m.sides:
            if argv[0] != str(side.cli_exe):
                continue
            tail = argv[1:]
            known = {
                ("--socket", self.endpoint, "daemon", "start"): "start",
                ("--socket", self.endpoint, "daemon", "stop"): "stop",
                ("--endpoint", self.endpoint, "daemon", "status"): "status",
                ("--endpoint", self.endpoint, "session", "list"): "session",
                ("rig", "reset"): "reset",
                ("rig", "fingerprint"): "fingerprint",
            }
            name = known.get(tuple(tail))
            return None if name is None else (name, side.label)
        if argv == [USBIPD_EXE, "state"]:
            return "usbipd", None
        if tuple(argv) == CROSS_OS_ARGV:
            return "cross_os", None
        if argv[:2] == ["tmux", "-S"] and argv[3:4] == ["list-sessions"]:
            return "tmux_sessions", None
        if argv[:2] == ["docker", "ps"]:
            return "docker_ps", None
        if argv[:3] == ["docker", "network", "ls"]:
            return "docker_networks", None
        return None

    def answer(self, name: str, side: str | None, argv: list[str], env: Mapping[str, str]) -> CmdResult:
        if name in {"start", "stop", "status", "session", "reset", "fingerprint"}:
            self.record(name, env)
        if name == "start":
            self.starts_with_listener.append(self.daemon.listening() != "none")
        override = self.hook(name, side, argv, env)
        if override is not None:
            return override
        if name == "start":
            return self.start_daemon(side)
        if name == "stop":
            self.daemon.stop()
            return json_cmd({"ok": True})
        if name == "status":
            state = self.daemon.listening()
            if state == "none":
                return json_cmd({"ok": False, "error_code": "SOCKET_ERROR"}, rc=2)
            return json_cmd({"ok": True, "pid": OTHER_PID if state == "other" else self.daemon.pid})
        if name == "session":
            return json_cmd({"ok": True, "sessions": [
                {"com": board["com"], "device_by_id": path, "state": self.session_states[board["com"]]}
                for board, path in zip(BOARDS, DEVICE_PATHS)]})
        if name == "reset":
            return cmd(0, "reset ok\n")
        if name == "fingerprint":
            return json_cmd({"board": "fake-bench"})
        if name == "usbipd":
            return json_cmd({"Devices": [
                {"BusId": board["busid"], "InstanceId": f"USB\\VID_0403&PID_6001\\{board['serial']}"}
                for board in BOARDS]})
        if name == "cross_os":
            return json_cmd({"ok": True, "sessions": []})
        return cmd(0, "")          # tmux／docker 查詢：預設沒有任何東西

    def start_daemon(self, side: str | None, *, listen_after_s: float = 0.0) -> CmdResult:
        label = side or ""
        pid = PIDS[label]
        image = str(next(item.daemon_exe for item in self.m.sides if item.label == label))
        self.ticks += 100
        self.starttimes[(label, self.current[1])] = self.ticks
        self.daemon.start(pid=pid, starttime=self.ticks, image=image, listen_after_s=listen_after_s)
        return json_cmd({"ok": True, "pid": pid})

    # -- 模組層替身

    def _boot_ticks(self) -> int:
        self.ticks += 100
        self.boot_ticks.append(self.ticks)
        return self.ticks

    def _identity(self) -> Any:
        self.identity_calls.append(True)
        return ab_runner.HarnessIdentity(platform="posix", euid=1000, cap_eff=0)

    def _listener(self, endpoint: str, *, manifest: Any, bundle_root: Any, not_before: int | None,
                  proc_root: Any = "/proc") -> Any:
        self.listener_calls.append({"side": self.side, "round": self.current[1], "not_before": not_before,
                                    "bundle_root": str(bundle_root), "manifest": manifest})
        state = self.daemon.listening() if endpoint == self.endpoint else "none"
        if state == "none":
            return side_daemon.Listener("none")
        if state == "other":
            return side_daemon.Listener("other", pid=OTHER_PID)
        if not_before is None or self.daemon.starttime < not_before:
            return side_daemon.Listener("other", pid=self.daemon.pid)
        return side_daemon.Listener("ours", pid=self.daemon.pid, starttime=self.daemon.starttime,
                                    image=self.daemon.image)

    def _patch(self, monkeypatch: Any) -> None:
        def realpath(path: Any, *, strict: bool = False) -> Any:
            text = os.fspath(path)
            if isinstance(text, str) and text in DEVICE_NODES:
                return DEVICE_NODES[text]
            return _REAL_REALPATH(path, strict=strict)

        def fresh_instance(m: Any, side: Any, *, round: int, base_dir: Path, base_env: Any = None) -> Any:
            self.current = (side.label, round)
            self.record("instance")
            instance = _REAL_FRESH_INSTANCE(m, side, round=round, base_dir=base_dir, base_env=base_env)
            self.instances[(side.label, round)] = instance
            return instance

        def check(layer: str, *, endpoint: str, device_paths: Sequence[str], boards: Sequence[Any] = (),
                  cross_os_probe_argv: Sequence[str] = (), usbipd_exe: Any = None, probe: Any,
                  run: Callable[..., Any], **ignored: Any) -> Any:
            self.guard_calls.append({"side": self.side, "layer": layer, "endpoint": endpoint,
                                     "device_paths": list(device_paths), "boards": [dict(item) for item in boards],
                                     "cross_os_probe_argv": list(cross_os_probe_argv), "usbipd_exe": usbipd_exe})
            self.record("guard")

            def local(path: Any) -> str:
                return str(self.by_id / Path(str(path)).name)

            return _REAL_CHECK(layer, endpoint=endpoint, device_paths=[local(path) for path in device_paths],
                              by_id_dir=self.by_id, by_path_dir=self.by_path,
                              boards=[{**item, "device_by_id": local(item.get("device_by_id"))} for item in boards],
                              cross_os_probe_argv=cross_os_probe_argv, usbipd_exe=usbipd_exe,
                              proc_root=self.proc_root, probe=probe, run=run)

        def survey(tag: str, *, not_before: int | None, **kwargs: Any) -> Any:
            self.survey_calls.append({"side": self.side, "tag": tag, "not_before": not_before,
                                      "containers": kwargs.get("containers", False),
                                      "tmux_sockets": [str(item) for item in kwargs.get("tmux_sockets", ())],
                                      "report_roots": [str(item) for item in kwargs.get("report_roots", ())],
                                      "clock": kwargs.get("clock"), "sleep": kwargs.get("sleep")})
            self.record("survey")
            kwargs.pop("proc_root", None)
            kwargs.update(clock=self.clock.now, sleep=self.clock.sleep)
            return _REAL_SURVEY(tag, not_before=not_before, proc_root=self.resource_proc, **kwargs)

        monkeypatch.setattr(os.path, "realpath", realpath)
        monkeypatch.setattr(dut_state, "fresh_instance", fresh_instance)
        monkeypatch.setattr(dut_state, "_SHORT_TMP", self.short)
        monkeypatch.setattr(dut_state, "tempfile", ShortRunDirs(self.short))
        monkeypatch.setattr(bench_guard, "check", check)
        monkeypatch.setattr(side_resources, "survey", survey)
        monkeypatch.setattr(side_daemon, "listener", self._listener)
        monkeypatch.setattr(release_check, "boot_ticks_now", self._boot_ticks)
        monkeypatch.setattr(ab_runner, "_harness_identity", self._identity)

    # -- 執行與讀報告

    @contextlib.contextmanager
    def tripwires(self) -> Iterator[None]:
        def boom(name: str) -> Callable[..., Any]:
            def trip(*args: Any, **kwargs: Any) -> Any:
                self.trip_hits.append(name)
                raise AssertionError(f"runner 不得 {name}")

            return trip

        # 標準函式庫第一次查平台資訊會自己起 ``uname -p``（報告組裝用到）；先查好讓它進快取，絆線不必放行任何子行程。
        platform.platform()
        platform.machine()
        with self.monkeypatch.context() as scoped:
            scoped.setattr(os, "kill", boom("kill"))
            scoped.setattr(os, "killpg", boom("killpg"))
            scoped.setattr(os, "system", boom("system"))
            scoped.setattr(subprocess.Popen, "__init__", boom("popen"))
            yield

    def run(self) -> Any:
        with fs.AbEnv.frozen_checks(self), self.tripwires():
            return ab_runner.run_ab(
                self.manifest, out_dir=self.out, repo_root=self.repo, run=self.runner, spawn=self.runner.spawn,
                probe=self.probe, clock=self.clock.now, sleep=self.clock.sleep, now=self.clock.iso,
            )

    def clean(self) -> None:
        """每次執行後共同的檢查：沒有沒登記的命令、沒有踩到絆線。"""
        assert self.unexpected == [], f"沒有登記的命令：{self.unexpected}"
        assert self.trip_hits == [], f"runner 踩到絆線：{self.trip_hits}"

    def report(self) -> dict[str, Any]:
        return json.loads((self.out / "ab-report.json").read_text(encoding="utf-8"))

    def run_report(self) -> dict[str, Any]:
        self.run()
        self.clean()
        return self.report()

    def run_dir(self, side: str, round: int = 1) -> Path:
        return Path(self.instances[(side, round)].env["SERIALWRAP_RUN_DIR"])

    def close(self) -> None:
        for server in self.sockets:
            server.close()
        shutil.rmtree(self.short, ignore_errors=True)


class ShortRunDirs:
    """``dut_state`` 的 ``tempfile`` 包裝：RUN_DIR 一律建在本次測試的短目錄（不建在 ``/tmp`` 頂層）。"""

    def __init__(self, short: Path) -> None:
        self._short = short

    def __getattr__(self, name: str) -> Any:
        return getattr(tempfile, name)

    def mkdtemp(self, suffix: Any = None, prefix: Any = None, dir: Any = None) -> str:
        return tempfile.mkdtemp(suffix=suffix, prefix=prefix, dir=str(self._short))


def stale_socket(path: Path) -> None:
    """留下一個沒有人監聽的 socket 檔：清點不算殘留，只用來看 RUN_DIR 有沒有被刪。"""
    server = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
    server.bind(str(path))
    server.close()


# ---------------------------------------------------------------- 讀報告


def events(report: Mapping[str, Any], point: str, *, side: str | None = None,
           verdict: str | None = None) -> list[dict[str, Any]]:
    return [event for event in report["events"]
            if event["point"] == point and (side is None or event["side"] == side)
            and (verdict is None or event["verdict"] == verdict)]


def all_notes(report: Mapping[str, Any]) -> list[str]:
    notes = list(report["notes"])
    for row in [*report["sides"], *report["rounds"]]:
        notes.extend(row["notes"])
    return notes


def side_row(report: Mapping[str, Any], label: str, round: int = 1) -> dict[str, Any]:
    found = [row for row in report["sides"] if row["label"] == label and row["round"] == round]
    assert len(found) == 1, f"報告沒有恰好一列 {label} 第 {round} 輪：{[(r['label'], r['round']) for r in report['sides']]}"
    return found[0]


__all__ = [
    "BOARDS",
    "CROSS_OS_ARGV",
    "DEVICE_PATHS",
    "FakeDaemon",
    "HwEngine",
    "HwProbe",
    "HwRunner",
    "OTHER_PID",
    "PIDS",
    "RESIDUE_PID",
    "Rig",
    "ShortRunDirs",
    "USBIPD_EXE",
    "all_notes",
    "build_repo",
    "cmd",
    "events",
    "freeze_disposition",
    "json_cmd",
    "side_row",
    "stale_socket",
]
