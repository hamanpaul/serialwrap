"""T6-2 L2／L3 接線 PR D1 紅燈測試：起停本側 daemon ``tools/stage3/side_daemon.py``（情況表 D-2、D-3、D-4）。

依據 T6-2 L2／L3 接線設計 AC-1～AC-4（§2.6）與 §3.4。設計沒有寫死函式名稱與回傳形狀，本檔釘住下列最小介面（回報 SPEC-GAPS）：

``side_daemon.listener(endpoint, *, manifest, bundle_root, not_before, proc_root="/proc")``（AC-2）
    回傳有 ``state``（``"none"``／``"ours"``／``"other"``／``"unknown"``）、``pid``、``starttime``、``image`` 的物件。
    只有 ``ours`` 才帶完整的 ``pid``（SO_PEERCRED 回報的監聽者）、``starttime``（``/proc/<pid>/stat`` 第 22 欄，clock ticks）、
    ``image``（``/proc/<pid>/exe`` 解析後的路徑）；``none``、``unknown`` 的 ``pid`` 為 None。``manifest`` 是本側已解析的
    release manifest（dict）、``bundle_root`` 是本側 bundle 根目錄、``not_before`` 同 ``release_check.boot_ticks_now``
    的單位。``ours`` 的條件完全依設計 AC-2：uid 是自己、啟動時間不早於 ``not_before``、映像與命令列經 ``daemon_identity.classify``
    判為 manifest 宣告的實作。**不比對任何先前記錄的 pid**（允許 pid 與所有權紀錄不同，L3 有三個案會重啟本側 daemon）。

``side_daemon.activate(argv, *, env, endpoint, not_before, listener, run=proc.run_cmd)``（AC-1）
    ``listener`` 是可呼叫物，以 ``listener(endpoint, not_before=<int|None>)`` 呼叫，回傳形狀同上。成功時回傳有 ``pid``、
    ``starttime``、``image`` 的所有權紀錄；任何失敗都 ``raise HarnessError("HARNESS_SUITE_INFRA_ERROR",
    "activate failed: <原因>[ error_code=<碼>]")``（``error_code`` 只在輸出的 JSON 帶有符合 ``[A-Z][A-Z0-9_]*`` 形狀的碼時附上）。
    成功條件：建立 endpoint 上層目錄（0700；已存在就沿用）→ 以 ``run(argv, env=env, timeout=60)`` 執行一次 → 沒逾時、rc 0、
    stdout 最後一行是 JSON 物件、``ok`` 為真、``already_running`` 不為真、``pid`` 是正整數（不含 bool）、監聽者核對為
    ``ours`` 且其 pid 等於回報的 pid。失敗時不再執行任何命令（不重試、不送訊號、不停止）。

``side_daemon.deactivate(outcome, *, argv, env, endpoint, not_before, listener, probe, match_paths, run=proc.run_cmd,
clock=time.monotonic, sleep=time.sleep)``（AC-4）
    ``outcome`` 是起 daemon 的結果：``"not_entered"``（沒進入）、``"ok"``（成功）、``"failed"``（失敗）、``"no_return"``
    （沒返回，含逾時與被中斷）。``probe`` 是 ``release_check.ReleaseProbe``，「測試包的行程」只呼叫
    ``probe.scan_by_exe(match_paths, not_before=...)``：``ExeScan`` 有 pids 為「有」、空 pids 為「確定沒有」、``None`` 為
    「掃描失敗」。回傳**不拋例外**，有 ``row``（判定表列號 1～8；列 6 的等待結果依設計「照列 2／照列 3／同列 5」記為 2、3、5）、
    ``problems``（受控字串清單）、``reason_code``（有 problems 時為 ``HARNESS_RELEASE_UNCONFIRMED``，否則 None）。
    只有 ``listener(endpoint, not_before=...)`` 核對為 ``ours`` 才以 ``run(argv, env=env, timeout=60)`` 送 stop。

新介面一律在測試函式內才 import，缺少功能只讓單一節點失敗，不讓整個檔案收集失敗。外部命令都經注入的 ``run`` 替身（遇到沒預期
的命令列時回傳失敗並記錄，測試最後一律斷言沒有這種呼叫）；呼叫期間另以絆線攔截 ``subprocess.Popen``、``os.kill``、
``os.killpg``（設計 §3.8：本模組不得送訊號）。D-2 用真的 Unix socket（放在 TMPDIR 下的短路徑）與合成的 ``/proc`` 目錄，
D-3、D-4 的 CLI 一律是替身，不執行任何 serialwrap。
"""

from __future__ import annotations

import contextlib
import hashlib
import json
import os
import re
import shutil
import socket
import stat
import struct
import subprocess
import sys
import tempfile
from dataclasses import dataclass
from pathlib import Path
from types import SimpleNamespace
from typing import Any, Callable, Iterator, Sequence

import pytest

from stage3_fakes import FakeClock, FakeProbe
from tools.stage3.proc import CmdResult
from tools.stage3.reason_codes import HarnessError
from tools.stage3.release_check import ExeScan

INFRA = "HARNESS_SUITE_INFRA_ERROR"
UNCONFIRMED = "HARNESS_RELEASE_UNCONFIRMED"
SECRET = "S3CRET-stdout-token"
LEAK_PATH = "/srv/private-area/stage3-secret-dir/out"
NOT_BEFORE = 1000
OLD = 500
NEW = 2000
CODE_SHAPE = re.compile(r"^activate failed: [^\r\n]+$")


# ---------------------------------------------------------------- 共用替身


def _cmd(rc: int, stdout: str = "", *, timed_out: bool = False, stderr: str = "") -> CmdResult:
    return CmdResult(rc=-1 if timed_out else rc, stdout=stdout, stderr=stderr, elapsed_s=0.0, timed_out=timed_out)


@contextlib.contextmanager
def _tripwires(monkeypatch: pytest.MonkeyPatch) -> Iterator[list[str]]:
    """只在被測呼叫期間生效的絆線：啟動行程、送訊號都記錄並丟例外。離開時由 ``monkeypatch.context`` 還原。"""
    hits: list[str] = []

    def boom(name: str):
        def trip(*args: Any, **kwargs: Any) -> None:
            hits.append(name)
            raise AssertionError(f"不得 {name}")

        return trip

    with monkeypatch.context() as scoped:
        scoped.setattr(subprocess.Popen, "__init__", boom("啟動行程"))
        scoped.setattr(os, "kill", boom("送訊號 kill"))
        scoped.setattr(os, "killpg", boom("送訊號 killpg"))
        yield hits


class _Runner:
    """``run`` 替身：以整個 argv 相等分派；沒預期的命令列回傳失敗並記錄。每次呼叫都登記到共用事件串列。"""

    def __init__(self, events: list[tuple] | None = None) -> None:
        self.events = events if events is not None else []
        self.answers: dict[tuple[str, ...], Any] = {}
        self.calls: list[tuple[tuple[str, ...], dict[str, Any]]] = []
        self.unexpected: list[tuple[str, ...]] = []
        self.on_call: Callable[[], None] | None = None

    def set(self, argv: Sequence[str], answer: Any) -> None:
        self.answers[tuple(argv)] = answer

    def __call__(self, argv: Sequence[str], **kwargs: Any) -> CmdResult:
        key = tuple(str(item) for item in argv)
        self.calls.append((key, dict(kwargs)))
        self.events.append(("run",))
        if self.on_call is not None:
            self.on_call()
        if key not in self.answers:
            self.unexpected.append(key)
            return _cmd(99)
        answer = self.answers[key]
        if isinstance(answer, BaseException):
            raise answer
        return answer


class _Listener:
    """``listener`` 替身：依呼叫次序給狀態（用完後沿用最後一個）；每次呼叫都登記到共用事件串列（含假時鐘當下時間）。"""

    def __init__(self, states: Sequence[Any], events: list[tuple] | None = None,
                 now: Callable[[], float] | None = None) -> None:
        self.states = list(states)
        self.events = events if events is not None else []
        self.now = now
        self.calls: list[tuple[str, Any]] = []

    @staticmethod
    def make(state: str, pid: int | None = None, starttime: int | None = None, image: str | None = None) -> Any:
        return SimpleNamespace(state=state, pid=pid, starttime=starttime, image=image)

    def __call__(self, endpoint: str, *, not_before: Any = None) -> Any:
        index = len(self.calls)
        self.calls.append((endpoint, not_before))
        self.events.append(("listener", self.now() if self.now else None))
        state = self.states[min(index, len(self.states) - 1)]
        return self.make(state) if isinstance(state, str) else state


def _assert_no_leak(text: str, label: str) -> None:
    for leaked in (SECRET, LEAK_PATH, "no-such-bin"):
        assert leaked not in text, f"{label}：受控字串不得含原始輸出或路徑（{leaked!r}）：{text!r}"


# ---------------------------------------------------------------- D-2：合成 bundle、合成 /proc、真的 socket

LAUNCHER_BYTES = "#!/bin/sh\n# 本側 launcher\n".encode()
RUNTIME_BYTES = b"\x7fELF-side-runtime\n"
SCRIPT_BYTES = "# 本側 serialwrapd 腳本\n".encode()
LAUNCHER_REL, RUNTIME_REL, SCRIPT_REL, OTHER_REL = "bin/serialwrapd", "py/bin/python3", "py/serialwrapd.py", "bin/serialwrap"


def _sha(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


def _pack(root: Path, implementation: str) -> tuple[dict[str, Any], Path]:
    """合成本側 bundle 與 manifest（形狀同 ``test_stage3_daemon_identity``）：rust 以 launcher 為入口，python 以 runtime＋腳本為入口。"""
    (root / "bin").mkdir(parents=True)
    (root / "py" / "bin").mkdir(parents=True)
    (root / LAUNCHER_REL).write_bytes(LAUNCHER_BYTES)
    (root / OTHER_REL).write_bytes(b"cli bytes, not the daemon\n")
    (root / RUNTIME_REL).write_bytes(RUNTIME_BYTES)
    (root / SCRIPT_REL).write_bytes(SCRIPT_BYTES)
    real_root = Path(os.path.realpath(root))
    entry = [LAUNCHER_REL] if implementation == "rust" else [RUNTIME_REL, "-I", "-B", SCRIPT_REL]
    daemon = {
        "implementation": implementation,
        "entry": entry,
        "launcher": {"path": LAUNCHER_REL, "sha256": _sha(LAUNCHER_BYTES)},
        "runtime": {"path": RUNTIME_REL, "python_version": "3.12.0", "sha256": _sha(RUNTIME_BYTES)},
    }
    return {"components": {"daemon": daemon}}, real_root


def _argv_of(implementation: str, bundle: Path) -> list[str]:
    if implementation == "rust":
        return [str(bundle / LAUNCHER_REL), "--socket", "x"]
    return [str(bundle / RUNTIME_REL), "-I", "-B", str(bundle / SCRIPT_REL)]


def _image_of(implementation: str, bundle: Path) -> Path:
    return bundle / (LAUNCHER_REL if implementation == "rust" else RUNTIME_REL)


def _proc_for(
    proc_root: Path,
    pid: int,
    *,
    exe: Path | str | None,
    argv: Sequence[str],
    starttime: int | None,
    stat_text: str | None = None,
) -> None:
    """合成與本測試同 UID 的 ``/proc/<pid>``；``exe``、``starttime`` 為 None 表示那個檔不存在（讀不到）。"""
    process = proc_root / str(pid)
    process.mkdir(parents=True, exist_ok=True)
    euid = os.geteuid()
    (process / "status").write_text(f"Name:\tdaemon\nUid:\t{euid} {euid} {euid} {euid}\n", encoding="utf-8")
    (process / "cmdline").write_bytes(b"".join(item.encode() + b"\0" for item in argv))
    if stat_text is not None:
        (process / "stat").write_text(stat_text, encoding="utf-8")
    elif starttime is not None:
        (process / "stat").write_text(
            f"{pid} (daemon) S 1 {pid} {pid} 0 -1 4194560 100 0 0 0 1 2 0 0 20 0 1 0 {starttime} 1000000 100\n",
            encoding="utf-8",
        )
    if exe is not None:
        os.symlink(str(exe), process / "exe")


def _starttime_of(proc_root: Path, pid: int) -> int:
    raw = (proc_root / str(pid) / "stat").read_text(encoding="utf-8")
    return int(raw[raw.rfind(")") + 2:].split()[19])


@dataclass
class _Sock:
    """放在 TMPDIR 下短路徑的 Unix socket；``server`` 只 bind＋listen（不 accept，連線由核心接進 backlog）。"""

    root: Path
    path: str
    server: socket.socket | None = None

    def listen(self) -> None:
        self.server = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        self.server.bind(self.path)
        self.server.listen(8)

    def close(self) -> None:
        if self.server is not None:
            self.server.close()
            self.server = None


@contextlib.contextmanager
def _socket_dir() -> Iterator[_Sock]:
    """``tempfile.mkdtemp`` 在 TMPDIR 下建短路徑目錄（AF_UNIX 路徑上限 107 位元組），離開時一定收乾淨。"""
    root = Path(tempfile.mkdtemp(prefix="sw-sd-"))
    sock = _Sock(root=root, path=str(root / "d.sock"))
    assert len(sock.path.encode()) < 108, "socket 路徑超過 AF_UNIX 上限；請縮短 TMPDIR"
    try:
        yield sock
    finally:
        sock.close()
        for child in root.iterdir():
            child.unlink()
        root.rmdir()


def _peer_pid(path: str) -> int:
    """測試自檢：用原始 socket 連上去，SO_PEERCRED 要回報監聽者的 pid 與 uid。"""
    with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as client:
        client.connect(path)
        pid, uid, _gid = struct.unpack("3i", client.getsockopt(socket.SOL_SOCKET, socket.SO_PEERCRED, 12))
    assert uid in (os.getuid(), os.geteuid())
    return pid


SERVER_CODE = (
    "import socket,sys;s=socket.socket(socket.AF_UNIX);s.bind(sys.argv[1]);s.listen(8);"
    "print('up',flush=True);sys.stdin.read()"
)

LISTENER_CELLS = [
    "ours",
    "ours_restarted",
    "other_image",
    "sha_changed",
    "started_too_early",
    "proc_unreadable",
    "refused",
    "no_socket",
    "other_error",
]


def _listen_once(manifest: dict[str, Any], bundle: Path, endpoint: str, proc_root: Path,
                 monkeypatch: pytest.MonkeyPatch, *, not_before: int = NOT_BEFORE) -> Any:
    from tools.stage3 import side_daemon

    with _tripwires(monkeypatch) as hits:
        result = side_daemon.listener(endpoint, manifest=manifest, bundle_root=bundle, not_before=not_before,
                                      proc_root=proc_root)
    assert hits == [], f"listener 不得啟動行程或送訊號：{hits}"
    return result


@pytest.mark.posix_only
@pytest.mark.process_rpc
@pytest.mark.parametrize("cell", LISTENER_CELLS)
def test_listener_identity(tmp_path, monkeypatch, cell):
    """D-2：AC-2 的四種結果。真的 Unix socket（SO_PEERCRED 給監聽者 pid），``/proc`` 用合成目錄。"""
    own = os.getpid()

    if cell == "ours":
        for implementation in ("rust", "python"):
            for starttime in (NEW, NOT_BEFORE):  # 「不早於」：剛好等於 not_before 也算本側
                manifest, bundle = _pack(tmp_path / f"{implementation}-{starttime}", implementation)
                proc_root = tmp_path / f"proc-{implementation}-{starttime}"
                _proc_for(proc_root, own, exe=_image_of(implementation, bundle), argv=_argv_of(implementation, bundle),
                          starttime=starttime)
                with _socket_dir() as sock:
                    sock.listen()
                    assert _peer_pid(sock.path) == own  # 自檢：監聽者就是這個行程
                    result = _listen_once(manifest, bundle, sock.path, proc_root, monkeypatch)
                label = f"ours/{implementation}/{starttime}"
                assert result.state == "ours", (label, result.state)
                assert result.pid == own
                assert result.starttime == _starttime_of(proc_root, own) == starttime
                assert Path(result.image) == Path(os.path.realpath(_image_of(implementation, bundle)))
        return

    if cell == "ours_restarted":
        # 本側 daemon 重啟過：現在的監聽者是另一個 pid（真的子行程建立 socket），啟動時間更晚。
        # 之前記錄的 pid 是這個測試行程；核對不得依賴任何先前記錄，只看現在的監聽者。
        for implementation in ("rust", "python"):
            manifest, bundle = _pack(tmp_path / f"b-{implementation}", implementation)
            with _socket_dir() as sock:
                child = subprocess.Popen([sys.executable, "-c", SERVER_CODE, sock.path], stdin=subprocess.PIPE,
                                         stdout=subprocess.PIPE, text=True)
                try:
                    assert child.stdout is not None and child.stdout.readline().strip() == "up"
                    assert _peer_pid(sock.path) == child.pid != own  # 自檢：監聽者是子行程
                    proc_root = tmp_path / f"proc-{implementation}"
                    _proc_for(proc_root, own, exe=_image_of(implementation, bundle), argv=_argv_of(implementation, bundle),
                              starttime=NEW)  # 舊 daemon（已不是監聽者）的紀錄仍在
                    _proc_for(proc_root, child.pid, exe=_image_of(implementation, bundle),
                              argv=_argv_of(implementation, bundle), starttime=NEW + 500)
                    result = _listen_once(manifest, bundle, sock.path, proc_root, monkeypatch)
                finally:
                    if child.stdin is not None:
                        child.stdin.close()
                    try:
                        child.wait(timeout=30)
                    except subprocess.TimeoutExpired:
                        child.kill()
                        child.wait(timeout=30)
                    if child.stdout is not None:
                        child.stdout.close()
            assert result.state == "ours", (implementation, result.state)
            assert result.pid == child.pid != own
            assert result.starttime == NEW + 500
        return

    if cell in ("other_image", "sha_changed", "started_too_early", "proc_unreadable"):
        for implementation in ("rust", "python"):
            manifest, bundle = _pack(tmp_path / f"b-{implementation}", implementation)
            image, argv = _image_of(implementation, bundle), _argv_of(implementation, bundle)
            variants: dict[str, dict[str, Any]] = {}
            if cell == "other_image":
                variants = {
                    "outside_bundle": dict(exe=Path(os.path.realpath(sys.executable)), argv=[sys.executable], starttime=NEW),
                    "other_file_in_bundle": dict(exe=bundle / OTHER_REL, argv=[str(bundle / OTHER_REL)], starttime=NEW),
                }
                if implementation == "python":  # 映像對、命令列的腳本不是本側宣告的
                    foreign = tmp_path / "foreign.py"
                    foreign.write_bytes(SCRIPT_BYTES)
                    variants["foreign_script"] = dict(exe=image, argv=[str(image), "-I", "-B", str(foreign)], starttime=NEW)
            elif cell == "sha_changed":
                (image if implementation == "rust" else bundle / RUNTIME_REL).write_bytes(b"changed after the manifest\n")
                variants = {"changed": dict(exe=image, argv=argv, starttime=NEW)}
            elif cell == "started_too_early":
                variants = {"before": dict(exe=image, argv=argv, starttime=NOT_BEFORE - 1),
                            "long_before": dict(exe=image, argv=argv, starttime=OLD)}
            else:  # proc_unreadable：連得上，但這個 pid 的資訊讀不到
                variants = {
                    "no_entry": None,  # type: ignore[dict-item]
                    "no_exe": dict(exe=None, argv=argv, starttime=NEW),
                    "no_stat": dict(exe=image, argv=argv, starttime=None),
                    "garbage_stat": dict(exe=image, argv=argv, starttime=None, stat_text="not a stat line\n"),
                }
            for name, spec in variants.items():
                proc_root = tmp_path / f"proc-{implementation}-{name}"
                proc_root.mkdir(parents=True)
                if spec is not None:
                    _proc_for(proc_root, own, **spec)
                    if "stat_text" not in spec and spec["starttime"] is not None:
                        assert _starttime_of(proc_root, own) == spec["starttime"]  # 自檢
                with _socket_dir() as sock:
                    sock.listen()
                    assert _peer_pid(sock.path) == own
                    result = _listen_once(manifest, bundle, sock.path, proc_root, monkeypatch)
                label = f"{cell}/{implementation}/{name}"
                assert result.state == "other", (label, result.state)
                assert result.state != "ours"
        return

    if cell == "refused":
        # socket 檔還在、但沒有行程在聽（bind＋listen 後關閉，檔案不會自己消失）。
        manifest, bundle = _pack(tmp_path / "b", "rust")
        with _socket_dir() as sock:
            sock.listen()
            sock.close()
            assert os.path.exists(sock.path)
            with socket.socket(socket.AF_UNIX) as probe, pytest.raises(ConnectionRefusedError):  # 自檢
                probe.connect(sock.path)
            result = _listen_once(manifest, bundle, sock.path, tmp_path / "no-proc", monkeypatch)
        assert result.state == "none" and result.pid is None
        return

    if cell == "no_socket":
        manifest, bundle = _pack(tmp_path / "b", "rust")
        with _socket_dir() as sock:
            assert not os.path.exists(sock.path)
            result = _listen_once(manifest, bundle, sock.path, tmp_path / "no-proc", monkeypatch)
        assert result.state == "none" and result.pid is None
        return

    # other_error：上層元件是一般檔（ENOTDIR）——既不是「被拒」也不是「檔案不存在」，查不清楚判 unknown。
    assert cell == "other_error"
    manifest, bundle = _pack(tmp_path / "b", "rust")
    with _socket_dir() as sock:
        blocker = sock.root / "plainfile"
        blocker.write_bytes(b"not a directory\n")
        endpoint = str(blocker / "d.sock")
        with socket.socket(socket.AF_UNIX) as probe, pytest.raises(NotADirectoryError):  # 自檢
            probe.connect(endpoint)
        result = _listen_once(manifest, bundle, endpoint, tmp_path / "no-proc", monkeypatch)
        blocker.unlink()
    assert result.state == "unknown" and result.pid is None


# ---------------------------------------------------------------- D-3：activate

ACTIVATE_CELLS = [
    "ok",
    "rc2",
    "timeout",
    "not_json",
    "ok_false",
    "already_running",
    "no_pid",
    "oserror",
    "listener_is_other",
]
REPORTED_PID = 4321
IMAGE = "/synthetic/bundle/bin/serialwrapd"


@dataclass
class _Act:
    argv: list[str]
    env: dict[str, str]
    endpoint: str
    runner: _Runner
    listener: _Listener
    parent: Path


def _act(base: Path, *, answer: Any, states: Sequence[Any] | None = None, make_parent: bool = False) -> _Act:
    base.mkdir(parents=True, exist_ok=True)  # 只有「上層目錄」那一層由 activate 建立
    parent = base / "run"
    if make_parent:
        parent.mkdir()
        parent.chmod(0o750)
    endpoint = str(parent / "a.sock")
    # argv[0] 用不存在的路徑：替身漏接時真的執行也只會 FileNotFoundError，不會碰到任何真的 serialwrap。
    argv = [str(base / "no-such-bin" / "serialwrap"), "--socket", endpoint, "daemon", "start"]
    env = {"SERIALWRAP_STATE_DIR": str(base / "state"), "SW_STAGE3_RESOURCE_TAG": "0123456789abcdef",
           "SERIALWRAP_DAEMON_ENV_FILE": ""}
    runner = _Runner()
    runner.set(argv, answer)
    ours = _Listener.make("ours", REPORTED_PID, NEW, IMAGE)
    return _Act(argv=argv, env=env, endpoint=endpoint, runner=runner,
                listener=_Listener(states if states is not None else [ours]), parent=parent)


def _start_json(**fields: Any) -> str:
    body = {"ok": True, "pid": REPORTED_PID, "socket": "x"}
    body.update(fields)
    return "daemon starting\n" + json.dumps({key: value for key, value in body.items() if value is not Ellipsis}) + "\n"


def _activate(act: _Act, monkeypatch: pytest.MonkeyPatch) -> Any:
    """呼叫 activate；成功回傳所有權紀錄，失敗回傳 HarnessError。新模組到這一行才 import。"""
    from tools.stage3 import side_daemon

    with _tripwires(monkeypatch) as hits:
        try:
            outcome: Any = side_daemon.activate(act.argv, env=act.env, endpoint=act.endpoint, not_before=NOT_BEFORE,
                                                listener=act.listener, run=act.runner)
        except HarnessError as exc:
            outcome = exc
    assert hits == [], f"activate 不得啟動行程或送訊號：{hits}"
    assert act.runner.unexpected == [], f"activate 執行了沒預期的命令：{act.runner.unexpected}"
    assert len(act.runner.calls) <= 1, f"activate 只能執行一次 argv（不重試、不停止、不送訊號）：{act.runner.calls}"
    return outcome


def _assert_activate_failed(outcome: Any, label: str, *, error_code: str | None = None) -> str:
    assert isinstance(outcome, HarnessError), f"{label}：必須失敗，卻回傳 {outcome!r}"
    assert outcome.code == INFRA, (label, outcome.code)
    text = outcome.detail
    assert text.startswith("activate failed: ") and CODE_SHAPE.fullmatch(text), (label, text)
    _assert_no_leak(text, label)
    if error_code is not None:
        assert text.endswith(f" error_code={error_code}"), (label, text)
    else:
        assert " error_code=" not in text, (label, text)
    return text


@pytest.mark.posix_only
@pytest.mark.memory_only
@pytest.mark.parametrize("cell", ACTIVATE_CELLS)
def test_activate(tmp_path, monkeypatch, cell):
    """D-3：AC-1 的成功條件與每一種失敗；失敗字串受控（不含 stdout 內容、路徑、例外訊息）。"""
    if cell == "ok":
        act = _act(tmp_path / "new-parent", answer=_cmd(0, _start_json()))
        seen: dict[str, Any] = {}

        def at_call() -> None:  # 命令執行當下：上層目錄已建好、權限 0700
            seen["exists"] = act.parent.is_dir()
            seen["mode"] = stat.S_IMODE(os.stat(act.parent).st_mode) if act.parent.is_dir() else None

        act.runner.on_call = at_call
        env_before = dict(act.env)
        owner = _activate(act, monkeypatch)
        assert not isinstance(owner, HarnessError), f"成功條件全部成立，卻失敗：{owner}"
        assert seen == {"exists": True, "mode": 0o700}, seen
        (argv, kwargs), = act.runner.calls
        assert list(argv) == act.argv and kwargs.get("env") == env_before and act.env == env_before
        assert kwargs.get("timeout") == 60, "逾時由 plan 的 600 秒改為 60 秒（AC-1）"
        assert act.listener.calls == [(act.endpoint, NOT_BEFORE)], "起動後要核對一次監聽者，並帶本側的 not_before"
        # 所有權紀錄：pid、啟動時間、映像路徑（取自監聽者核對）
        assert (owner.pid, owner.starttime, owner.image) == (REPORTED_PID, NEW, IMAGE)
        # 上層目錄已存在就沿用：不改權限。
        existing = _act(tmp_path / "old-parent", answer=_cmd(0, _start_json()), make_parent=True)
        assert not isinstance(_activate(existing, monkeypatch), HarnessError)
        assert stat.S_IMODE(os.stat(existing.parent).st_mode) == 0o750
        return

    if cell == "rc2":
        for body in (json.dumps({"ok": False, "error_code": "DAEMON_NOT_READY", "pid": REPORTED_PID}),
                     json.dumps({"ok": True, "pid": REPORTED_PID})):  # rc 非 0 時，輸出再漂亮也不算成功
            act = _act(tmp_path / f"rc2-{len(body)}", answer=_cmd(2, f"{SECRET}\n{body}\n", stderr=LEAK_PATH))
            code = "DAEMON_NOT_READY" if '"ok": false' in body else None
            _assert_activate_failed(_activate(act, monkeypatch), f"rc2/{body[:12]}", error_code=code)
        return

    if cell == "timeout":
        act = _act(tmp_path, answer=_cmd(0, _start_json(), timed_out=True))
        _assert_activate_failed(_activate(act, monkeypatch), "timeout")
        return

    if cell == "not_json":
        outputs = {
            "plain_text": "daemon started\n",
            "empty": "",
            "list": json.dumps([{"ok": True, "pid": REPORTED_PID}]) + "\n",
            "scalar": "true\n",
            "object_not_last": json.dumps({"ok": True, "pid": REPORTED_PID}) + "\ntrailing text\n",
            "broken_json": '{"ok": true, "pid": 4321\n',
        }
        for name, stdout in outputs.items():
            act = _act(tmp_path / name, answer=_cmd(0, stdout + SECRET if name == "plain_text" else stdout))
            _assert_activate_failed(_activate(act, monkeypatch), f"not_json/{name}")
        return

    if cell == "ok_false":
        # ok 為假、或沒有 ok；error_code 形狀合法才附上，形狀不合（路徑、換行）一律不原樣回傳。
        act = _act(tmp_path / "a", answer=_cmd(0, _start_json(ok=False, error_code="DAEMON_ALREADY_RUNNING_ELSEWHERE",
                                                                 message=f"{SECRET} {LEAK_PATH}")))
        _assert_activate_failed(_activate(act, monkeypatch), "ok_false/with_code", error_code="DAEMON_ALREADY_RUNNING_ELSEWHERE")
        act = _act(tmp_path / "b", answer=_cmd(0, _start_json(ok=Ellipsis)))
        _assert_activate_failed(_activate(act, monkeypatch), "ok_false/missing_ok")
        act = _act(tmp_path / "c", answer=_cmd(0, _start_json(ok=False, error_code=LEAK_PATH)))
        _assert_activate_failed(_activate(act, monkeypatch), "ok_false/bad_code_shape")
        act = _act(tmp_path / "d", answer=_cmd(0, _start_json(ok=False, error_code="lower\ncase\n")))
        _assert_activate_failed(_activate(act, monkeypatch), "ok_false/bad_code_lines")
        return

    if cell == "already_running":
        # P8：同一 endpoint 已有 daemon 時 rc 0、already_running:true。這不是本側剛起的，一律不算成功（即使監聽者看起來是本側）。
        act = _act(tmp_path, answer=_cmd(0, _start_json(already_running=True)))
        _assert_activate_failed(_activate(act, monkeypatch), "already_running")
        return

    if cell == "no_pid":
        variants: dict[str, Any] = {
            "missing": Ellipsis, "zero": 0, "negative": -5, "string": str(REPORTED_PID), "float": 4321.5, "null": None,
            "bool_true": True,
        }
        for name, value in variants.items():
            # bool_true：True == 1，監聽者 pid 也是 1，只有「pid 必須是正整數（不含 bool）」能擋住。
            states = [_Listener.make("ours", 1, NEW, IMAGE)] if name == "bool_true" else None
            act = _act(tmp_path / name, answer=_cmd(0, _start_json(pid=value)), states=states)
            _assert_activate_failed(_activate(act, monkeypatch), f"no_pid/{name}")
        return

    if cell == "oserror":
        for name, error in {"not_found": FileNotFoundError(f"[Errno 2] No such file: '{LEAK_PATH}/{SECRET}'"),
                            "permission": PermissionError(f"[Errno 13] Permission denied: '{LEAK_PATH}'"),
                            "generic": OSError(f"{SECRET} {LEAK_PATH}")}.items():
            act = _act(tmp_path / name, answer=error)
            _assert_activate_failed(_activate(act, monkeypatch), f"oserror/{name}")
        return

    # listener_is_other：命令回報成功，但現在的監聽者不是本側（或查不清楚、沒有人、pid 對不上回報的）。
    assert cell == "listener_is_other"
    cases = {
        "other": _Listener.make("other", 777, NEW, IMAGE),
        "unknown": _Listener.make("unknown"),
        "none": _Listener.make("none"),
        "ours_other_pid": _Listener.make("ours", REPORTED_PID + 1, NEW, IMAGE),
    }
    for name, state in cases.items():
        act = _act(tmp_path / name, answer=_cmd(0, _start_json()), states=[state])
        _assert_activate_failed(_activate(act, monkeypatch), f"listener_is_other/{name}")
        assert len(act.listener.calls) == 1, "只用現在的監聽者判斷，不重試"


# ---------------------------------------------------------------- D-4：deactivate（AC-4 判定表）

DEACTIVATE_CELLS = [
    "row1", "row2", "row3", "row4", "row5", "row6", "row7", "row8",
    "late_ours", "late_other", "late_never",
    "stop_rc2", "stop_timeout", "stop_oserror",
]
PRESENT = ExeScan(pids=(4242,), excluded=())
GONE = ExeScan(pids=(), excluded=())
STOP_OK = _cmd(0, json.dumps({"ok": True, "stopping": True}) + "\n")
ROW3_PROBLEM = "side endpoint listener not confirmed; not stopped"
ROW4_PROBLEM = "side daemon exited before deactivate"
ROW5_PROBLEM = "side daemon present but not listening"
ROW8_PROBLEM = "side process scan unavailable"
OUTCOMES_AFTER_ENTRY = ("ok", "failed", "no_return")
SCAN = {"present": PRESENT, "none": GONE, "failed": None}


class _Probe(FakeProbe):
    """FakeProbe＋登記：「測試包的行程」只准透過 ``scan_by_exe``（序列給 ExeScan 或 None）。"""

    def __init__(self, events: list[tuple], scan: Any) -> None:
        super().__init__(scan={"/no-such-bundle/bin/serialwrapd": [scan]})
        self.events = events

    def scan_by_exe(self, match_paths: Sequence[str], *, not_before: int | None) -> Any:
        self.events.append(("scan",))
        return super().scan_by_exe(match_paths, not_before=not_before)


@dataclass
class _Deact:
    kwargs: dict[str, Any]
    events: list[tuple]
    clock: FakeClock
    runner: _Runner
    listener: _Listener
    probe: _Probe
    sleeps: list[float]
    started: float


def _deact(tmp_path: Path, *, listener_states: Sequence[Any], scan: str, stop: Any = STOP_OK) -> _Deact:
    events: list[tuple] = []
    clock = FakeClock()
    sleeps: list[float] = []

    def sleep(seconds: float) -> None:
        sleeps.append(seconds)
        events.append(("sleep", seconds))
        clock.sleep(seconds)

    endpoint = str(tmp_path / "run" / "a.sock")
    argv = [str(tmp_path / "no-such-bin" / "serialwrap"), "--socket", endpoint, "daemon", "stop"]
    env = {"SERIALWRAP_STATE_DIR": str(tmp_path / "state"), "SW_STAGE3_RESOURCE_TAG": "0123456789abcdef"}
    runner = _Runner(events)
    runner.set(argv, stop)
    listener = _Listener(listener_states, events, clock.now)
    probe = _Probe(events, SCAN[scan])
    kwargs = dict(argv=argv, env=env, endpoint=endpoint, not_before=NOT_BEFORE, listener=listener, probe=probe,
                  match_paths=("/no-such-bundle/bin/serialwrapd",), run=runner, clock=clock.now, sleep=sleep)
    return _Deact(kwargs=kwargs, events=events, clock=clock, runner=runner, listener=listener, probe=probe,
                  sleeps=sleeps, started=clock.now())


def _deactivate(case: _Deact, outcome: str, monkeypatch: pytest.MonkeyPatch) -> Any:
    from tools.stage3 import side_daemon

    with _tripwires(monkeypatch) as hits:
        result = side_daemon.deactivate(outcome, **case.kwargs)
    assert hits == [], f"deactivate 不得啟動行程或送訊號：{hits}"
    assert case.runner.unexpected == [], f"deactivate 執行了沒預期的命令：{case.runner.unexpected}"
    return result


def _stops(case: _Deact) -> int:
    return len(case.runner.calls)


def _assert_stop_follows_listener(case: _Deact, label: str) -> None:
    """送 stop 之前一定重新核對過監聽者，而且核對與送出之間沒有等待。"""
    for index, event in enumerate(case.events):
        if event[0] != "run":
            continue
        earlier = [(i, e) for i, e in enumerate(case.events[:index]) if e[0] == "listener"]
        assert earlier, f"{label}：送 stop 前沒有核對監聽者"
        assert all(e[0] != "sleep" for e in case.events[earlier[-1][0] + 1:index]), f"{label}：核對之後又等待才送 stop"


def _assert_row(result: Any, label: str, *, row: int, problems: Sequence[str]) -> None:
    assert result.row == row, (label, result.row)
    assert list(result.problems) == list(problems), (label, list(result.problems))
    assert result.reason_code == (UNCONFIRMED if problems else None), (label, result.reason_code)


def _states(first: str, *, pid: int | None = None) -> list[Any]:
    return [_Listener.make(first, pid, NEW if first == "ours" else None, IMAGE if first == "ours" else None)]


@pytest.mark.posix_only
@pytest.mark.memory_only
@pytest.mark.parametrize("cell", DEACTIVATE_CELLS)
def test_deactivate_table(tmp_path, monkeypatch, cell):
    """D-4：AC-4 判定表逐列，加三種「等待後才確認」與三種 stop 本身失敗。假時鐘；只有核對為本側才送 stop。"""
    n = 0

    def case(listener_states: Sequence[Any], scan: str, **kwargs: Any) -> _Deact:
        nonlocal n
        n += 1
        return _deact(tmp_path / f"c{n}", listener_states=listener_states, scan=scan, **kwargs)

    if cell == "row1":  # 沒進入：什麼都不做，不論監聽者與行程
        for listener in ("ours", "other", "unknown", "none"):
            for scan in SCAN:
                c = case(_states(listener, pid=999), scan)
                _assert_row(_deactivate(c, "not_entered", monkeypatch), f"row1/{listener}/{scan}", row=1, problems=[])
                assert _stops(c) == 0 and c.sleeps == []
        return

    if cell == "row2":  # 監聽者核對為本側：送 stop，不看先前的結果與行程（含「行程 pid 與監聽者 pid 不同」＝重啟過）
        for outcome in OUTCOMES_AFTER_ENTRY:
            for scan in SCAN:
                c = case(_states("ours", pid=5555), scan)
                result = _deactivate(c, outcome, monkeypatch)
                label = f"row2/{outcome}/{scan}"
                _assert_row(result, label, row=2, problems=[])
                assert _stops(c) == 1 and c.sleeps == [], label
                (argv, kwargs), = c.runner.calls
                assert list(argv) == c.kwargs["argv"] and kwargs.get("env") == c.kwargs["env"], label
                assert kwargs.get("timeout") == 60, "送 stop 逾時 60 秒（AC-4）"
                assert c.listener.calls and all(call == (c.kwargs["endpoint"], NOT_BEFORE) for call in c.listener.calls)
                _assert_stop_follows_listener(c, label)
        return

    if cell == "row3":  # 監聽者是別人或查不清楚：不送，不論行程
        for outcome in OUTCOMES_AFTER_ENTRY:
            for listener in ("other", "unknown"):
                for scan in SCAN:
                    c = case(_states(listener, pid=9999 if listener == "other" else None), scan)
                    label = f"row3/{outcome}/{listener}/{scan}"
                    _assert_row(_deactivate(c, outcome, monkeypatch), label, row=3, problems=[ROW3_PROBLEM])
                    assert _stops(c) == 0 and c.sleeps == [], label
        return

    if cell == "row4":  # 成功起過、現在沒人聽、確定沒有行程
        c = case(_states("none"), "none")
        _assert_row(_deactivate(c, "ok", monkeypatch), "row4", row=4, problems=[ROW4_PROBLEM])
        assert _stops(c) == 0 and c.sleeps == []
        return

    if cell == "row5":  # 成功起過、現在沒人聽、行程還在（或掃描失敗）：不送
        for scan in ("present", "failed"):
            c = case(_states("none"), scan)
            _assert_row(_deactivate(c, "ok", monkeypatch), f"row5/{scan}", row=5, problems=[ROW5_PROBLEM])
            assert _stops(c) == 0 and c.sleeps == []
        # 掃到本側行程（pid 4242），但現在的監聽者是另一個行程（pid 9999）：核對不是本側，絕不送 stop。
        c = case(_states("other", pid=9999), "present")
        _assert_row(_deactivate(c, "ok", monkeypatch), "row5/listener_is_another_process", row=3, problems=[ROW3_PROBLEM])
        assert _stops(c) == 0
        return

    if cell == "row6":  # 失敗或沒返回、沒人聽、行程還在：最多等 15 秒，每 0.5 秒核對一次，期間不送 stop
        for outcome in ("failed", "no_return"):
            c = case(_states("none"), "present")
            result = _deactivate(c, outcome, monkeypatch)
            label = f"row6/{outcome}"
            elapsed = c.clock.now() - c.started
            assert c.sleeps and set(c.sleeps) == {0.5}, (label, sorted(set(c.sleeps)))
            assert 15 <= elapsed <= 15.5, (label, elapsed)
            assert 30 <= len(c.listener.calls) <= 33, (label, len(c.listener.calls))
            assert _stops(c) == 0, label
            _assert_row(result, label, row=5, problems=[ROW5_PROBLEM])  # 到期「同列 5」
            # 掃到本側行程、但監聽者從一開始就是另一個行程：直接列 3，不等待。
            c = case(_states("other", pid=9999), "present")
            _assert_row(_deactivate(c, outcome, monkeypatch), f"{label}/other_from_start", row=3, problems=[ROW3_PROBLEM])
            assert c.sleeps == [] and _stops(c) == 0
        return

    if cell == "row7":  # 起 daemon 失敗本身已是 INFRA；這裡什麼都不做，也不等待
        for outcome in ("failed", "no_return"):
            c = case(_states("none"), "none")
            _assert_row(_deactivate(c, outcome, monkeypatch), f"row7/{outcome}", row=7, problems=[])
            assert _stops(c) == 0 and c.sleeps == [] and c.clock.now() == c.started
        return

    if cell == "row8":  # 失敗或沒返回、沒人聽、行程掃描失敗：不送，查不清楚
        for outcome in ("failed", "no_return"):
            c = case(_states("none"), "failed")
            _assert_row(_deactivate(c, outcome, monkeypatch), f"row8/{outcome}", row=8, problems=[ROW8_PROBLEM])
            assert _stops(c) == 0 and c.sleeps == [] and c.clock.now() == c.started
        return

    if cell == "late_ours":  # 等待中變成本側：照列 2 送 stop
        for outcome in ("failed", "no_return"):
            c = case(["none"] * 5 + [_Listener.make("ours", 4242, NEW, IMAGE)], "present")
            result = _deactivate(c, outcome, monkeypatch)
            label = f"late_ours/{outcome}"
            _assert_row(result, label, row=2, problems=[])
            assert _stops(c) == 1, label
            assert 2.0 <= c.clock.now() - c.started <= 3.0, "變成本側就停止等待，不等滿 15 秒"
            _assert_stop_follows_listener(c, label)
        return

    if cell == "late_other":  # 等待中變成別人：照列 3，不送
        for outcome in ("failed", "no_return"):
            c = case(["none"] * 4 + [_Listener.make("other", 9999)], "present")
            result = _deactivate(c, outcome, monkeypatch)
            label = f"late_other/{outcome}"
            _assert_row(result, label, row=3, problems=[ROW3_PROBLEM])
            assert _stops(c) == 0, label
            assert 1.5 <= c.clock.now() - c.started <= 2.5, "變成別人就停止等待"
        return

    if cell == "late_never":  # 一直沒有人聽：到期同列 5
        for outcome in ("failed", "no_return"):
            c = case(["none"], "present")
            result = _deactivate(c, outcome, monkeypatch)
            label = f"late_never/{outcome}"
            _assert_row(result, label, row=5, problems=[ROW5_PROBLEM])
            assert _stops(c) == 0, label
            assert 15 <= c.clock.now() - c.started <= 15.5, (label, c.clock.now() - c.started)
        return

    # stop 本身失敗：列 2 照送（恰 1 次），結果是 deactivate failed，原因碼 RELEASE_UNCONFIRMED；回傳、不拋例外。
    failures = {
        "stop_rc2": {
            "rc2_ok_false": _cmd(2, json.dumps({"ok": False, "error_code": "RPC_FAILED", "message": SECRET}) + "\n",
                                 stderr=LEAK_PATH),
            "rc0_not_ok_output": _cmd(0, f"stopped {SECRET}\n"),  # 輸出不合：rc 0 但不是 ok 的 JSON
            "rc0_ok_false": _cmd(0, json.dumps({"ok": False}) + "\n"),
        },
        "stop_timeout": {"timed_out": _cmd(0, "", timed_out=True)},
        "stop_oserror": {
            "not_found": FileNotFoundError(f"[Errno 2] No such file: '{LEAK_PATH}/{SECRET}'"),
            "generic": OSError(f"{SECRET} {LEAK_PATH}"),
        },
    }[cell]
    for name, stop in failures.items():
        c = case(_states("ours", pid=4242), "present", stop=stop)
        result = _deactivate(c, "ok", monkeypatch)
        label = f"{cell}/{name}"
        assert result.row == 2, (label, result.row)
        assert _stops(c) == 1, f"{label}：stop 恰 1 次（重試屬中斷處理，不在這裡）"
        assert c.runner.calls[0][1].get("timeout") == 60, label
        problems = list(result.problems)
        assert len(problems) == 1 and problems[0].startswith("deactivate failed: "), (label, problems)
        assert "\n" not in problems[0]
        _assert_no_leak(problems[0], label)
        assert result.reason_code == UNCONFIRMED, (label, result.reason_code)
        _assert_stop_follows_listener(c, label)


# ---------------------------------------------------------------- 補充：情況表沒列到的反例（實作段新增，不改上面的格）


@pytest.mark.posix_only
@pytest.mark.process_rpc
@pytest.mark.parametrize("implementation", ["rust", "python"])
def test_listener_needs_every_proof(tmp_path, monkeypatch, implementation):
    """AC-2：連得上之後，任何一項證明不了都是 ``other``。每格都只改一處，對照格是 ``ours``。"""
    from realhw import deployed_content

    own = os.getpid()
    manifest, bundle = _pack(tmp_path / "b", implementation)
    proc_root = tmp_path / "proc"

    def fresh(starttime: int = NEW) -> None:
        shutil.rmtree(proc_root, ignore_errors=True)
        _proc_for(proc_root, own, exe=_image_of(implementation, bundle), argv=_argv_of(implementation, bundle),
                  starttime=starttime)

    real_measure = deployed_content.live_daemon

    def pid_reused(pid: int, *args: Any, **kwargs: Any) -> Any:  # 量測後同一個 pid 換了行程
        measured = real_measure(pid, *args, **kwargs)
        fresh(starttime=NEW + 1)
        return measured

    def unreadable(*args: Any, **kwargs: Any) -> Any:
        raise PermissionError(LEAK_PATH)

    declared = manifest["components"]["daemon"]
    wrong = "python" if implementation == "rust" else "rust"
    wrong_manifest = {"components": {"daemon": {**declared, "implementation": wrong}}}
    silent_manifest = {"components": {"daemon": {key: value for key, value in declared.items()
                                                 if key != "implementation"}}}

    def state(used: dict[str, Any] = manifest, **kwargs: Any) -> str:
        with _socket_dir() as sock:  # 每次用新的 socket：替身不 accept，同一個連太多次會塞滿 backlog
            sock.listen()
            result = _listen_once(used, bundle, sock.path, proc_root, monkeypatch, **kwargs)
        assert (result.starttime is None and result.image is None) or result.state == "ours"
        return result.state

    fresh()
    assert state() == "ours"
    for not_before in (None, True, -1, "0"):  # 不知道本側何時開始，就證明不了是本側起的
        assert state(not_before=not_before) == "other", not_before
    assert state(wrong_manifest) == "other"  # 分類器分得出來，但不是本側宣告的實作
    assert state(silent_manifest) == "other"
    with monkeypatch.context() as scoped:
        scoped.setattr(os, "geteuid", lambda real=os.geteuid(): real + 1)
        assert state() == "other"
    with monkeypatch.context() as scoped:
        scoped.setattr(deployed_content, "live_daemon", unreadable)
        assert state() == "other"
    with monkeypatch.context() as scoped:
        scoped.setattr(deployed_content, "live_daemon", pid_reused)
        assert state() == "other"
    fresh()
    assert state() == "ours"


@pytest.mark.posix_only
@pytest.mark.process_rpc
def test_listener_unusable_endpoint_is_unknown(tmp_path, monkeypatch):
    """AC-2：endpoint 寫法不合時連不上，不代表沒有人在聽，一律 ``unknown``（不是 ``none``）。"""
    manifest, bundle = _pack(tmp_path / "b", "rust")
    for endpoint in ("tcp://127.0.0.1:1", "unix:///no-such-dir/a.sock", "no-such-dir/a.sock", "", "/" + "x" * 200):
        result = _listen_once(manifest, bundle, endpoint, tmp_path / "no-proc", monkeypatch)
        assert result.state == "unknown" and result.pid is None, endpoint


@pytest.mark.posix_only
@pytest.mark.memory_only
def test_activate_edges(tmp_path, monkeypatch):
    """AC-1：上層目錄建不起來時不執行命令；最後一行含特殊分行字元仍是一行；監聽者核對拋例外算查不清楚；中斷往外傳。"""
    (tmp_path / "blocked").mkdir()
    (tmp_path / "blocked" / "run").write_bytes(b"not a directory\n")
    act = _act(tmp_path / "blocked", answer=_cmd(0, _start_json()))
    _assert_activate_failed(_activate(act, monkeypatch), "上層目錄是一般檔")
    assert act.runner.calls == [] and act.listener.calls == []

    line = json.dumps({"ok": True, "pid": REPORTED_PID, "warnings": ["a\u2028b\u0085c"]}, ensure_ascii=False)
    act = _act(tmp_path / "separators", answer=_cmd(0, f"starting\n{line}\n"))
    owner = _activate(act, monkeypatch)
    assert not isinstance(owner, HarnessError) and owner.pid == REPORTED_PID

    act = _act(tmp_path / "raises", answer=_cmd(0, _start_json()))

    def broken(endpoint: str, *, not_before: Any = None) -> Any:
        raise RuntimeError(f"{SECRET} {LEAK_PATH}")

    act.listener = broken  # type: ignore[assignment]
    _assert_activate_failed(_activate(act, monkeypatch), "監聽者核對拋例外")

    act = _act(tmp_path / "interrupted", answer=KeyboardInterrupt())
    with pytest.raises(KeyboardInterrupt):
        _activate(act, monkeypatch)


@pytest.mark.posix_only
@pytest.mark.memory_only
def test_deactivate_uncertain_answers_never_stop(tmp_path, monkeypatch):
    """AC-4：監聽者或行程查不清楚時不送 stop，也不得當成乾淨。"""
    n = 0

    def case(states: Sequence[Any], scan: str, **overrides: Any) -> _Deact:
        nonlocal n
        n += 1
        c = _deact(tmp_path / f"c{n}", listener_states=states, scan=scan)
        c.kwargs.update(overrides)
        return c

    def broken(endpoint: str, *, not_before: Any = None) -> Any:
        raise RuntimeError(f"{SECRET} {LEAK_PATH}")

    class _BrokenProbe:
        def scan_by_exe(self, match_paths: Sequence[str], *, not_before: int | None) -> Any:
            raise RuntimeError(f"{SECRET} {LEAK_PATH}")

    for outcome in OUTCOMES_AFTER_ENTRY:
        for label, c in {
            "listener_raises": case(["none"], "present", listener=broken),
            "listener_bad_state": case(["OURS"], "present"),
        }.items():
            _assert_row(_deactivate(c, outcome, monkeypatch), f"{label}/{outcome}", row=3, problems=[ROW3_PROBLEM])
            assert _stops(c) == 0 and c.sleeps == []
        for label, c in {
            "scan_raises": case(["none"], "none", probe=_BrokenProbe()),
            "scan_bad_shape": case(["none"], "none", probe=SimpleNamespace(scan_by_exe=lambda *a, **k: ())),
            "no_match_paths": case(["none"], "none", match_paths=()),  # 沒有比對路徑：掃不到不代表沒有
        }.items():
            row, problem = (5, ROW5_PROBLEM) if outcome == "ok" else (8, ROW8_PROBLEM)
            _assert_row(_deactivate(c, outcome, monkeypatch), f"{label}/{outcome}", row=row, problems=[problem])
            assert _stops(c) == 0 and c.sleeps == []

    for outcome in ("failed", "no_return"):  # 列 6 等待中變成查不清楚：照列 3
        c = case(["none"] * 3 + ["unknown"], "present")
        _assert_row(_deactivate(c, outcome, monkeypatch), f"late_unknown/{outcome}", row=3, problems=[ROW3_PROBLEM])
        assert _stops(c) == 0 and c.sleeps == [0.5] * 3

    for outcome in ("success", "", None):  # 不認得的結果：沒有人監聽時一定留下問題
        for scan, row, problem in (("none", 4, ROW4_PROBLEM), ("present", 5, ROW5_PROBLEM), ("failed", 5, ROW5_PROBLEM)):
            c = case(["none"], scan)
            _assert_row(_deactivate(c, outcome, monkeypatch), f"outcome/{outcome!r}/{scan}", row=row, problems=[problem])
            assert _stops(c) == 0


@pytest.mark.posix_only
@pytest.mark.memory_only
def test_deactivate_records_listener_and_rc(tmp_path, monkeypatch):
    """報告要寫得出當時的監聽者與 stop 的 rc；stop 執行中或核對中被中斷時原樣往外傳。"""
    c = _deact(tmp_path / "ok", listener_states=_states("ours", pid=5555), scan="present")
    result = _deactivate(c, "ok", monkeypatch)
    assert (result.listener, result.listener_pid, result.rc) == ("ours", 5555, 0)
    c = _deact(tmp_path / "rc2", listener_states=_states("ours", pid=5555), scan="present", stop=_cmd(2, "{}\n"))
    assert _deactivate(c, "ok", monkeypatch).rc == 2
    c = _deact(tmp_path / "other", listener_states=_states("other", pid=9999), scan="present")
    result = _deactivate(c, "ok", monkeypatch)
    assert (result.listener, result.listener_pid, result.rc) == ("other", 9999, None)

    c = _deact(tmp_path / "stop", listener_states=_states("ours", pid=5555), scan="present", stop=KeyboardInterrupt())
    with pytest.raises(KeyboardInterrupt):
        _deactivate(c, "ok", monkeypatch)
    assert _stops(c) == 1

    def interrupted(endpoint: str, *, not_before: Any = None) -> Any:
        raise KeyboardInterrupt

    c = _deact(tmp_path / "listener", listener_states=["none"], scan="present")
    c.kwargs["listener"] = interrupted
    with pytest.raises(KeyboardInterrupt):
        _deactivate(c, "ok", monkeypatch)
    assert _stops(c) == 0


@pytest.mark.posix_only
@pytest.mark.memory_only
def test_activate_refuses_what_it_could_never_stop(tmp_path, monkeypatch):
    """AC-1：起動之後注定核對不出本側的輸入（開始時間不明、endpoint 不是絕對路徑），要在任何副作用之前拒絕。

    先起再發現核對不了，``deactivate`` 會走列 3 不送 stop，自己起的 daemon 就留在機器上占住 UART。
    """
    from tools.stage3 import side_daemon

    monkeypatch.chdir(tmp_path)  # 相對路徑若真的被建立，只會落在 tmp_path
    absolute = str(tmp_path / "run" / "a.sock")
    cases = [(absolute, value) for value in (None, True, -1, "1000")] + [("run/a.sock", NOT_BEFORE), ("", NOT_BEFORE)]
    for index, (endpoint, not_before) in enumerate(cases):
        act = _act(tmp_path / f"c{index}", answer=_cmd(0, _start_json()))
        with _tripwires(monkeypatch) as hits, pytest.raises(HarnessError) as caught:
            side_daemon.activate(act.argv, env=act.env, endpoint=endpoint, not_before=not_before,
                                 listener=act.listener, run=act.runner)
        label = f"{endpoint!r}/{not_before!r}"
        _assert_activate_failed(caught.value, label)
        assert hits == [] and act.runner.calls == [] and act.listener.calls == [], label
        assert not (tmp_path / "run").exists(), f"{label}：不得建立上層目錄"
