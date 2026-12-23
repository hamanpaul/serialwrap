"""T6-2 L2／L3 接線 PR D1 紅燈測試：每側動態守門 ``tools/stage3/bench_guard.py``（情況表 D-1）。

依據 T6-2 L2／L3 接線設計 BG-1～BG-5（§2.4）與 §3.4。設計沒有寫死函式名稱與回傳形狀，本檔釘住下列最小介面（回報 SPEC-GAPS）：

``bench_guard.check(layer, *, endpoint, device_paths, by_id_dir="/dev/serial/by-id",
by_path_dir="/dev/serial/by-path", boards=(), cross_os_probe_argv=(), usbipd_exe=None, proc_root="/proc", probe,
run=proc.run_cmd)``

- ``layer``：``"l2"`` 或 ``"l3"``（同兩個 adapter 的 ``LAYER``）。
- ``endpoint``：本側 endpoint 路徑；``device_paths``：``release.device_paths`` 宣告的 by-id 路徑；``boards``：``dut.boards``
  的逐板設定，每筆含 ``com``、``serial``、``busid``、``device_by_id``。
- ``proc_root``、``by_id_dir``、``by_path_dir`` 預設指向真實主機，測試一律明確傳入合成目錄；實作若忽略這些參數而去讀
  真實主機，注入合成行程、合成連結的各格就不會被拒絕而變紅，不會悄悄通過。
- ``probe``：``release_check.ReleaseProbe``；BG-5 的 endpoint 探測只呼叫 ``probe.endpoint_connectable(endpoint)``
  （``True``／``False``／``None``）。
- ``run``：單一外部命令入口，形狀同 ``proc.run_cmd``（``run(argv, *, env=None, timeout=None) -> CmdResult``）。守門只透過它
  執行三類命令：``["systemctl", ["--user",] "is-enabled"|"is-active", "serialwrap.service"]``（BG-3，與 L3 adapter
  相同的命令列）、``[usbipd_exe, "state"]``（BG-5 的 UB-1）、``cross_os_probe_argv``（BG-4）。``cross_os_holder_check``
  預期 ``subprocess.run`` 形狀（``returncode``），是否沿用由實作決定，測試只釘 ``CmdResult``。
- 通過時回傳有 ``notes``（受控字串清單）的物件；任一項不通過或查不清楚就 ``raise HarnessError``：BG-3（監管）用
  ``HARNESS_FAILURE_RETENTION_UNVERIFIED``，其餘用 ``HARNESS_SUITE_INFRA_ERROR``（設計 §2.4 首段）。``detail`` 只放受控
  字串。設計有原字串的逐字比對（``serialwrapd scan unavailable``、``side endpoint already has a listener``、
  ``side endpoint state unknown``、``undeclared serial device on host (<n>)``、``declared serial device missing (<n>)``）；
  沒有原字串的（pytest、testpilot、unit、跨 OS、USB 身分）只比原因碼，再要求不含原始命令列與路徑。

「全部正常」與「L2 沒設跨 OS 檢查」兩個通過條件放在參數內部：每個參數都先對一個沒改動的世界確認通過（所以拒絕一定是
那一處改動造成），``cross_os_unset_l3`` 內同一組輸入換成 L2 必須通過並帶 note。

新介面一律在測試函式內才 import，缺少功能只讓單一節點失敗，不讓整個檔案收集失敗。所有外部命令都經注入的 ``run`` 替身；
替身遇到沒預期的命令列時回傳失敗並記錄，測試最後一律斷言沒有這種呼叫。守門執行期間另以絆線攔截 ``subprocess.Popen``、
``os.kill``、``os.killpg``（設計 §3.8：守門不得啟動行程或送訊號）。
"""

from __future__ import annotations

import contextlib
import json
import os
import stat
import subprocess
from dataclasses import dataclass, field
from pathlib import Path
from typing import Any, Iterator, Sequence

import pytest

from tools.stage3.proc import CmdResult
from tools.stage3.reason_codes import HarnessError

INFRA = "HARNESS_SUITE_INFRA_ERROR"
RETENTION = "HARNESS_FAILURE_RETENTION_UNVERIFIED"
SERIAL0 = "A50285BI"
SERIAL1 = "B50285CJ"
SECRET = "S3CRET-cmdline-token"
SERVICE_UNIT = "serialwrap.service"
LAYERS = ("l2", "l3")


# ---------------------------------------------------------------- 替身


def _cmd(rc: int, stdout: str = "", *, timed_out: bool = False) -> CmdResult:
    return CmdResult(rc=-1 if timed_out else rc, stdout=stdout, stderr="", elapsed_s=0.0, timed_out=timed_out)


class _Runner:
    """單一外部命令入口的替身：以整個 argv 相等分派；沒預期的命令列回傳失敗並記錄（測試最後斷言沒有）。"""

    def __init__(self) -> None:
        self.responses: dict[tuple[str, ...], Any] = {}
        self.calls: list[tuple[str, ...]] = []
        self.unexpected: list[tuple[str, ...]] = []

    def set(self, argv: Sequence[str], answer: Any) -> None:
        self.responses[tuple(argv)] = answer

    def __call__(self, argv: Sequence[str], **kwargs: Any) -> CmdResult:
        key = tuple(str(item) for item in argv)
        self.calls.append(key)
        if key not in self.responses:
            self.unexpected.append(key)
            return _cmd(99)
        answer = self.responses[key]
        if isinstance(answer, BaseException):
            raise answer
        return answer

    def called(self, first: str) -> list[tuple[str, ...]]:
        return [call for call in self.calls if call and Path(call[0]).name == first]


class _Probe:
    """只有 ``endpoint_connectable`` 的 ReleaseProbe 替身；其他方法不存在，守門若呼叫會以 AttributeError 讓測試失敗。"""

    def __init__(self, endpoint: str) -> None:
        self.endpoint = endpoint
        self.answer: bool | None = False
        self.calls: list[str] = []
        self.unexpected: list[str] = []

    def endpoint_connectable(self, endpoint: str) -> bool | None:
        self.calls.append(endpoint)
        if endpoint != self.endpoint:
            self.unexpected.append(endpoint)
        return self.answer


@contextlib.contextmanager
def _tripwires(monkeypatch: pytest.MonkeyPatch) -> Iterator[list[str]]:
    """只在守門呼叫期間生效的絆線：啟動行程、送訊號都記錄並丟例外。離開時由 ``monkeypatch.context`` 還原。"""
    hits: list[str] = []

    def boom(name: str):
        def trip(*args: Any, **kwargs: Any) -> None:
            hits.append(name)
            raise AssertionError(f"守門不得 {name}")

        return trip

    with monkeypatch.context() as scoped:
        scoped.setattr(subprocess.Popen, "__init__", boom("啟動行程"))
        scoped.setattr(os, "kill", boom("送訊號 kill"))
        scoped.setattr(os, "killpg", boom("送訊號 killpg"))
        yield hits


# ---------------------------------------------------------------- 合成世界


def _proc_entry(
    root: Path,
    pid: int,
    *,
    argv: Sequence[str] | None,
    comm: str,
    state: str = "S",
    ppid: int = 1,
    cmdline_mode: str = "plain",
) -> None:
    """合成 ``/proc/<pid>``：``stat``（含狀態與父行程）、``comm``、``cmdline``。``cmdline_mode`` 為 loop／dir 時讀取會出錯。"""
    process = root / str(pid)
    process.mkdir(parents=True)
    (process / "comm").write_text(comm + "\n", encoding="utf-8")
    (process / "stat").write_text(
        f"{pid} ({comm}) {state} {ppid} {pid} {pid} 0 -1 4194560 100 0 0 0 1 2 0 0 20 0 1 0 2000 1000000 100\n",
        encoding="utf-8",
    )
    target = process / "cmdline"
    if cmdline_mode == "plain":
        target.write_bytes(b"".join(item.encode() + b"\0" for item in (argv or ())))
    elif cmdline_mode == "loop":
        os.symlink("cmdline", target)  # 開啟時 ELOOP
    elif cmdline_mode == "dir":
        target.mkdir()  # 讀取時 EISDIR
    else:  # pragma: no cover - 測試自己的輸入錯誤
        raise ValueError(cmdline_mode)


def _link(directory: Path, name: str, target: str) -> Path:
    path = directory / name
    os.symlink(target, path)
    return path


@dataclass
class _World:
    layer: str
    root: Path
    proc_root: Path
    by_id: Path
    by_path: Path
    boards: list[dict[str, str]]
    device_paths: list[str]
    endpoint: str
    usbipd_exe: str
    cross_os_argv: list[str]
    runner: _Runner
    probe: _Probe
    extra: dict[str, Any] = field(default_factory=dict)

    # 以下是三組外部命令的 argv；替身以它們為鍵。
    def systemctl(self, scope: str, verb: str) -> tuple[str, ...]:
        return ("systemctl", *(("--user",) if scope == "user" else ()), verb, SERVICE_UNIT)

    @property
    def usbipd_state_argv(self) -> tuple[str, ...]:
        return (self.usbipd_exe, "state")

    def usbipd_json(self, *, swapped: bool = False) -> str:
        devices = [
            {"BusId": "1-1", "InstanceId": f"USB\\VID_0403&PID_6001\\{SERIAL0}"},
            {"BusId": "1-2", "InstanceId": f"USB\\VID_0403&PID_6001\\{SERIAL1}"},
            {"BusId": "1-3", "InstanceId": "USB\\VID_046D&PID_C52B\\"},
        ]
        if swapped:  # 第二塊板的 BUSID 被別的裝置占用，板子本身沒接上
            devices[1] = {"BusId": "1-2", "InstanceId": "USB\\VID_1234&PID_5678\\ZZ99999"}
            devices.append({"BusId": None, "InstanceId": f"USB\\VID_0403&PID_6001\\{SERIAL1}"})
        return json.dumps({"Devices": devices})

    def cross_os_json(self, sessions: list[dict[str, str]]) -> str:
        return json.dumps({"sessions": sessions})

    def systemctl_absent(self) -> None:
        """四個查詢都回「unit 不存在且未執行」；system 的 is-active 用 rc 3（EN-1 兩種都接受）。"""
        self.runner.set(self.systemctl("user", "is-enabled"), _cmd(4, "not-found\n"))
        self.runner.set(self.systemctl("user", "is-active"), _cmd(4, "inactive\n"))
        self.runner.set(self.systemctl("system", "is-enabled"), _cmd(4, "not-found\n"))
        self.runner.set(self.systemctl("system", "is-active"), _cmd(3, "inactive\n"))


def _world(base: Path, layer: str) -> _World:
    """建出「全部正常」的世界：合成 ``/proc``、by-id／by-path 連結、替身 run 與 probe。"""
    root = base / layer
    proc_root = root / "proc"
    proc_root.mkdir(parents=True)
    # 一般主機一定有的雜訊：init、kernel thread（cmdline 讀得到但為空）、殭屍（已結束的 serialwrapd）。
    # 其他行程的編號一律大於 Linux 的 pid 上限（2**22），不會與執行測試的行程相同；在容器內本行程可能就是 1 號。
    if os.getpid() != 1:
        _proc_entry(proc_root, 1, argv=["/sbin/init"], comm="init", ppid=0)
    _proc_entry(proc_root, 90000002, argv=[], comm="kthreadd", ppid=0)
    _proc_entry(proc_root, 90000009, argv=[], comm="serialwrapd", state="Z")
    # 守門自己所在的行程：命令列含 pytest，但必須排除自己（同 realhw 對 os.getpid() 的做法）。
    _proc_entry(proc_root, os.getpid(), argv=["python3", "-m", "pytest", "tests/test_stage3_bench_guard.py"],
                comm="python3")
    # 長得像、但不是目標的行程：只有精確規則才不會誤擋。
    _proc_entry(proc_root, 90004100, argv=["/venv/bin/python", "/venv/bin/testpilot", "list"], comm="testpilot")
    _proc_entry(proc_root, 90004101, argv=["vim", "serialwrapd-notes.txt"], comm="vim")
    _proc_entry(proc_root, 90004102, argv=["tail", "-f", "/var/log/serialwrapd.log"], comm="tail")
    _proc_entry(proc_root, 90004103, argv=["grep", "serialwrapd"], comm="grep")

    devices = root / "dev"
    by_id, by_path = devices / "by-id", devices / "by-path"
    by_id.mkdir(parents=True)
    by_path.mkdir()
    names = [f"usb-FTDI_FT232R_USB_UART_{SERIAL0}-if00-port0", f"usb-FTDI_FT232R_USB_UART_{SERIAL1}-if00-port0"]
    targets = ["/dev/null", "/dev/zero"]  # 兩個不同的字元裝置：只 stat、不開
    declared = [str(_link(by_id, name, target)) for name, target in zip(names, targets)]
    _link(by_path, "pci-0000:00:14.0-usb-0:1:1.0-port0", targets[0])
    _link(by_path, "pci-0000:00:14.0-usb-0:2:1.0-port0", targets[1])
    for path in declared:
        assert stat.S_ISCHR(os.stat(path).st_mode), f"測試環境缺少字元裝置：{path}"

    boards = [
        {"com": "COM0", "serial": SERIAL0, "busid": "1-1", "device_by_id": declared[0]},
        {"com": "COM1", "serial": SERIAL1, "busid": "1-2", "device_by_id": declared[1]},
    ]
    endpoint = str(root / "run" / "a.sock")
    assert len(endpoint.encode()) < 108
    runner = _Runner()
    world = _World(
        layer=layer, root=root, proc_root=proc_root, by_id=by_id, by_path=by_path, boards=boards,
        device_paths=declared, endpoint=endpoint,
        # 一律用不存在的路徑當 argv[0]：替身漏接時真的執行也只會 FileNotFoundError。
        usbipd_exe=str(root / "no-such-bin" / "usbipd.exe"),
        cross_os_argv=[str(root / "no-such-bin" / "cross-os-probe"), "--sessions"],
        runner=runner, probe=_Probe(endpoint),
    )
    world.systemctl_absent()
    runner.set(world.usbipd_state_argv, _cmd(0, world.usbipd_json()))
    runner.set(tuple(world.cross_os_argv), _cmd(0, world.cross_os_json(
        [{"com": "COM3", "state": "RELEASED", "device_by_id": "unrelated"}])))
    # 自檢（import 新模組之前）：合成 /proc 的 stat 與 cmdline 讀得回來、by-id 連結成立。
    own = (proc_root / str(os.getpid()) / "cmdline").read_bytes().split(b"\0")
    assert own[:3] == [b"python3", b"-m", b"pytest"]
    assert (proc_root / "90000002" / "cmdline").read_bytes() == b""
    assert (proc_root / "90000009" / "stat").read_text(encoding="utf-8").split(") ")[1].startswith("Z ")
    return world


def _call(world: _World, monkeypatch: pytest.MonkeyPatch, **overrides: Any) -> Any:
    """呼叫守門；新模組到這一行才 import。"""
    from tools.stage3 import bench_guard

    kwargs: dict[str, Any] = dict(
        endpoint=world.endpoint, device_paths=world.device_paths, by_id_dir=world.by_id, by_path_dir=world.by_path,
        boards=world.boards, cross_os_probe_argv=world.cross_os_argv, usbipd_exe=world.usbipd_exe,
        proc_root=world.proc_root, probe=world.probe, run=world.runner,
    )
    layer = overrides.pop("layer", world.layer)
    kwargs.update(overrides)
    with _tripwires(monkeypatch) as hits:
        try:
            result: Any = bench_guard.check(layer, **kwargs)
            error: HarnessError | None = None
        except HarnessError as exc:
            result, error = None, exc
    assert hits == [], f"守門不得啟動行程或送訊號：{hits}"
    assert world.runner.unexpected == [], f"守門執行了沒預期的外部命令：{world.runner.unexpected}"
    assert world.probe.unexpected == [], f"守門探測了別的 endpoint：{world.probe.unexpected}"
    return error if error is not None else result


def _assert_clear(outcome: Any, label: str) -> Any:
    assert not isinstance(outcome, HarnessError), f"{label}：對照（全部正常）必須通過，卻被拒絕：{outcome}"
    assert isinstance(list(getattr(outcome, "notes", None) or []), list), f"{label}：通過時要回傳有 notes 的物件"
    return outcome


def _assert_refused(world: _World, outcome: Any, label: str, *, code: str = INFRA, detail: str | None = None) -> str:
    assert isinstance(outcome, HarnessError), f"{label}：必須拒絕，卻通過了"
    assert outcome.code == code, f"{label}：原因碼應為 {code}，實際 {outcome.code}"
    text = outcome.detail
    assert isinstance(text, str) and text.strip(), f"{label}：拒絕要有受控的說明文字"
    if detail is not None:
        assert text == detail, f"{label}：說明文字應逐字為 {detail!r}，實際 {text!r}"
    for leaked in (SECRET, str(world.root), "/dev/null", "/var/log", "tests/", "no-such-bin"):
        assert leaked not in text, f"{label}：說明文字不得含原始命令列或路徑（{leaked!r}）：{text!r}"
    return text


# ---------------------------------------------------------------- D-1


CELLS = [
    "pytest",
    "testpilot",
    "serialwrapd",
    "scan_failed",
    "unit_present",
    "cross_os_held",
    "cross_os_unknown",
    "cross_os_unset_l3",
    "endpoint_in_use",
    "endpoint_unknown",
    "extra_device",
    "extra_by_path",
    "device_missing",
    "usb_identity",
]


@pytest.mark.posix_only
@pytest.mark.memory_only
@pytest.mark.parametrize("cell", CELLS)
def test_bench_guard_refuses(tmp_path, monkeypatch, cell):
    """D-1：逐項拒絕（BG-1～5）。每個參數先確認「全部正常」通過，再只改一處。"""

    def fresh(layer: str, tag: str = "") -> _World:
        world = _world(tmp_path / f"{cell}{tag}", layer)
        _assert_clear(_call(world, monkeypatch), f"{cell}/{layer}/對照")
        return world

    if cell in ("pytest", "testpilot"):
        # BG-1：機器上有其他 pytest／testpilot run 就拒絕；命令列（含假密碼）不得出現在說明文字。
        forms = {
            "pytest": ["python3", "-m", "pytest", "tests/test_other.py", f"--token={SECRET}"],
            "testpilot": ["/venv/bin/python", "/venv/bin/testpilot", "run", "--case", "f3", f"--token={SECRET}"],
        }
        for layer in LAYERS:
            world = fresh(layer)
            _proc_entry(world.proc_root, 90007001, argv=forms[cell], comm="python3")
            _assert_refused(world, _call(world, monkeypatch), f"{cell}/{layer}")
        return

    if cell == "serialwrapd":
        # BG-2：沿用 is_serialwrapd_argv 的四種形狀，外加「命令列空、名稱是 serialwrapd 的非殭屍行程」（realhw 的既有判斷）。
        forms = [
            ["/usr/local/bin/serialwrapd", "--socket", f"/tmp/{SECRET}.sock"],  # 規則 1：argv[0] 的檔名
            ["/usr/bin/python3", "/opt/sw/serialwrapd.py", "--socket", f"/tmp/{SECRET}.sock"],  # 規則 2：.py 殼
            ["python3", "/opt/sw/bin/serialwrapd", f"--token={SECRET}"],  # 規則 3：帶路徑的腳本
            ["python3", "-m", "sw_core.daemon", f"--token={SECRET}"],  # 規則 4：-m sw_core.daemon
            [],  # cmdline 空、comm 為 serialwrapd、狀態不是殭屍
        ]
        for layer in LAYERS:
            for index, argv in enumerate(forms):
                world = fresh(layer, f"-{index}")
                _proc_entry(world.proc_root, 90007002, argv=argv, comm="serialwrapd")
                _assert_refused(world, _call(world, monkeypatch), f"serialwrapd/{layer}/form{index}")
        return

    if cell == "scan_failed":
        for layer in LAYERS:
            # (a) 列舉本身失敗：proc_root 不存在。說明文字只要求是「掃描不可用」一類（BG-1、BG-2 都可能先擋到）。
            world = fresh(layer, "-a")
            missing = world.root / "no-such-proc"
            text = _assert_refused(world, _call(world, monkeypatch, proc_root=missing), f"scan_failed/{layer}/a")
            assert "scan unavailable" in text, text
            # (b) 讀不到某個存活行程的命令列（loop、dir 兩種造法，不依賴 root／非 root）：BG-2 的原字串。
            for mode in ("loop", "dir"):
                world = fresh(layer, f"-b-{mode}")
                _proc_entry(world.proc_root, 90007003, argv=None, comm="python3", cmdline_mode=mode)
                _assert_refused(world, _call(world, monkeypatch), f"scan_failed/{layer}/b-{mode}",
                                detail="serialwrapd scan unavailable")
        return

    if cell == "unit_present":
        # BG-3（只有 L3）：user、system 兩個 scope 的 is-enabled、is-active；查不清楚也算。原因碼是 RETENTION_UNVERIFIED。
        variants: dict[str, dict[tuple[str, str], Any]] = {
            "user_enabled": {("user", "is-enabled"): _cmd(0, "enabled\n")},
            "system_enabled": {("system", "is-enabled"): _cmd(0, "enabled\n")},
            "user_active": {("user", "is-active"): _cmd(0, "active\n")},
            "system_active": {("system", "is-active"): _cmd(0, "active\n")},
            "is_active_wrong_text": {("system", "is-active"): _cmd(3, "failed\n")},
            "is_enabled_wrong_rc": {("user", "is-enabled"): _cmd(1, "not-found\n")},
            "timed_out": {("user", "is-active"): _cmd(0, timed_out=True)},
            "cannot_execute": {("system", "is-enabled"): FileNotFoundError(f"no systemctl {SECRET}")},
        }
        for name, changes in variants.items():
            world = fresh("l3", f"-{name}")
            for (scope, verb), answer in changes.items():
                world.runner.set(world.systemctl(scope, verb), answer)
            _assert_refused(world, _call(world, monkeypatch), f"unit_present/{name}", code=RETENTION)
        # L2 不查監管（BG-3 只有 L3）：即使 unit 在，也不得執行 systemctl，而且通過。
        world = fresh("l2", "-l2")
        for scope in ("user", "system"):
            world.runner.set(world.systemctl(scope, "is-enabled"), _cmd(0, "enabled\n"))
            world.runner.set(world.systemctl(scope, "is-active"), _cmd(0, "active\n"))
        _assert_clear(_call(world, monkeypatch), "unit_present/l2")
        assert world.runner.called("systemctl") == [], "L2 不得執行 systemctl"
        return

    if cell == "cross_os_held":
        for layer in LAYERS:
            world = fresh(layer)
            holder = [{"com": "COM7", "state": "READY",
                       "device_by_id": f"/dev/serial/by-id/usb-FTDI_FT232R_USB_UART_{SERIAL0}-if00-port0"}]
            world.runner.set(tuple(world.cross_os_argv), _cmd(0, world.cross_os_json(holder)))
            _assert_refused(world, _call(world, monkeypatch), f"cross_os_held/{layer}")
        return

    if cell == "cross_os_unknown":
        # 回 unknown 一律拒絕（兩層都一樣）：命令失敗、逾時、無法執行、不是 JSON、欄位不合、持有但無法對應裝置。
        answers = {
            "rc1": _cmd(1, ""),
            "timed_out": _cmd(0, "", timed_out=True),
            "cannot_execute": OSError(f"cannot run {SECRET}"),
            "not_json": _cmd(0, "not json at all"),
            "no_sessions": _cmd(0, json.dumps({"other": []})),
            "no_device_identity": _cmd(0, json.dumps({"sessions": [{"com": "COM7", "state": "READY"}]})),
            "unmapped_device": _cmd(0, json.dumps({"sessions": [
                {"com": "COM7", "state": "READY", "device_by_id": "/dev/serial/by-id/usb-Other_Thing-if00"}]})),
        }
        for layer in LAYERS:
            for name, answer in answers.items():
                world = fresh(layer, f"-{name}")
                world.runner.set(tuple(world.cross_os_argv), answer)
                _assert_refused(world, _call(world, monkeypatch), f"cross_os_unknown/{layer}/{name}")
        return

    if cell == "cross_os_unset_l3":
        # L3 沒設跨 OS 檢查（unconfigured）要拒絕；同一組輸入換成 L2 只記 note、照樣通過。
        world = fresh("l3", "-l3")
        probed_by_control = len(world.runner.called("cross-os-probe"))
        assert probed_by_control == 1, "對照（已設定跨 OS 檢查）必須真的執行過一次探測命令"
        outcome = _call(world, monkeypatch, cross_os_probe_argv=())
        _assert_refused(world, outcome, "cross_os_unset_l3/l3")
        assert len(world.runner.called("cross-os-probe")) == probed_by_control, "沒設定時不得執行任何跨 OS 探測"
        world = fresh("l2", "-l2")
        outcome = _assert_clear(_call(world, monkeypatch, cross_os_probe_argv=()), "cross_os_unset_l3/l2")
        notes = [str(note) for note in outcome.notes]
        assert notes, "L2 沒設跨 OS 檢查時要記一筆 note"
        assert any("cross" in note.lower().replace("_", " ").replace("-", " ") for note in notes), notes
        assert all(SECRET not in note and str(world.root) not in note for note in notes), notes
        return

    if cell in ("endpoint_in_use", "endpoint_unknown"):
        answer, text = {"endpoint_in_use": (True, "side endpoint already has a listener"),
                        "endpoint_unknown": (None, "side endpoint state unknown")}[cell]
        for layer in LAYERS:
            world = fresh(layer)
            world.probe.answer = answer
            _assert_refused(world, _call(world, monkeypatch), f"{cell}/{layer}", detail=text)
            assert world.probe.calls and set(world.probe.calls) == {world.endpoint}
        return

    if cell in ("extra_device", "extra_by_path"):
        # BG-5：實體路徑集合必須等於宣告的集合；by-id 與 by-path 指到同一個裝置只算一個。
        for layer in LAYERS:
            world = fresh(layer, "-one")
            extra = world.root / "dev" / "ttyUSB9"
            extra.write_bytes(b"")
            _link(world.by_id if cell == "extra_device" else world.by_path, "usb-Other_Device_X1-if00-port0", str(extra))
            _assert_refused(world, _call(world, monkeypatch), f"{cell}/{layer}/one",
                            detail="undeclared serial device on host (1)")
            world = fresh(layer, "-two")
            for index in (8, 9):
                extra = world.root / "dev" / f"ttyUSB{index}"
                extra.write_bytes(b"")
                _link(world.by_id if cell == "extra_device" else world.by_path, f"usb-Other_Device_X{index}-if00-port0",
                      str(extra))
            _assert_refused(world, _call(world, monkeypatch), f"{cell}/{layer}/two",
                            detail="undeclared serial device on host (2)")
        return

    if cell == "device_missing":
        for layer in LAYERS:
            # 宣告的第二塊板整個不見（by-id 與 by-path 的連結都沒了）：缺少 1 個。
            world = fresh(layer, "-gone")
            os.unlink(world.device_paths[1])
            os.unlink(world.by_path / "pci-0000:00:14.0-usb-0:2:1.0-port0")
            _assert_refused(world, _call(world, monkeypatch), f"device_missing/{layer}/gone",
                            detail="declared serial device missing (1)")
            # 宣告的連結還在、但指向不存在的目標（解析失敗）：同樣不通過。
            world = fresh(layer, "-dangling")
            os.unlink(world.device_paths[1])
            _link(world.by_id, Path(world.device_paths[1]).name, str(world.root / "dev" / "gone-tty"))
            os.unlink(world.by_path / "pci-0000:00:14.0-usb-0:2:1.0-port0")
            _assert_refused(world, _call(world, monkeypatch), f"device_missing/{layer}/dangling")
        return

    # usb_identity：只有 L3 核對 UB-1；BUSID 被別的裝置占用、命令失敗、不是 JSON 都不通過。
    assert cell == "usb_identity"
    for name in ("busid_is_other_device", "command_failed", "not_json", "timed_out"):
        world = fresh("l3", f"-{name}")
        argv = world.usbipd_state_argv
        by_control = len(world.runner.called(Path(world.usbipd_exe).name))
        assert by_control >= 1, "對照（全部正常）在 L3 必須真的以 usbipd state 核對過 USB 身分"
        answers = {
            "busid_is_other_device": _cmd(0, world.usbipd_json(swapped=True)),
            "command_failed": _cmd(1, ""),
            "not_json": _cmd(0, "Connected:\n1-1  0403:6001  FT232R\n"),
            "timed_out": _cmd(0, "", timed_out=True),
        }
        world.runner.set(argv, answers[name])
        _assert_refused(world, _call(world, monkeypatch), f"usb_identity/{name}")
        assert len(world.runner.called(Path(world.usbipd_exe).name)) > by_control, \
            "拒絕那一次也必須真的執行了 usbipd state（不能只靠對照組的那次呼叫）"
    # L2 不拔 USB：不呼叫 usbipd，即使它的答案不成立也照樣通過。
    world = fresh("l2", "-l2")
    world.runner.set(world.usbipd_state_argv, _cmd(0, world.usbipd_json(swapped=True)))
    _assert_clear(_call(world, monkeypatch), "usb_identity/l2")
    assert world.runner.called(Path(world.usbipd_exe).name) == [], "L2 不得執行 usbipd"


# ---------------------------------------------------------------- 補充：D-1 沒列到的反例（實作段新增，不改上面的格）


def _thread(root: Path, pid: int, tid: int, state: str) -> None:
    task = root / str(pid) / "task" / str(tid)
    task.mkdir(parents=True)
    (task / "stat").write_text(f"{tid} (serialwrapd) {state} 1 {pid} {pid} 0 -1 4194560 100 0\n", encoding="utf-8")


@pytest.mark.posix_only
@pytest.mark.memory_only
@pytest.mark.parametrize("layer", LAYERS)
def test_bench_guard_zombie_daemon_with_live_threads(tmp_path, monkeypatch, layer):
    """BG-2：殭屍要全部執行緒都結束才略過。主執行緒已死、其他執行緒還在跑的 daemon 仍握著裝置；執行緒清單讀不到就是不明。"""
    world = _world(tmp_path / "all-exited", layer)
    _proc_entry(world.proc_root, 90007010, argv=[], comm="serialwrapd", state="Z")
    _thread(world.proc_root, 90007010, 90007010, "Z")
    _thread(world.proc_root, 90007010, 90007011, "X")
    _assert_clear(_call(world, monkeypatch), f"{layer}/全部執行緒都結束")

    world = _world(tmp_path / "one-alive", layer)
    _proc_entry(world.proc_root, 90007010, argv=[], comm="serialwrapd", state="Z")
    _thread(world.proc_root, 90007010, 90007010, "Z")
    _thread(world.proc_root, 90007010, 90007011, "S")
    text = _assert_refused(world, _call(world, monkeypatch), f"{layer}/一個執行緒還活著")
    assert "serialwrapd" in text

    world = _world(tmp_path / "unreadable", layer)
    _proc_entry(world.proc_root, 90007010, argv=[], comm="serialwrapd", state="Z")
    os.symlink("task", world.proc_root / "90007010" / "task")  # stat 時 ELOOP：不是「不存在」
    _assert_refused(world, _call(world, monkeypatch), f"{layer}/執行緒清單讀不到", detail="serialwrapd scan unavailable")


@pytest.mark.posix_only
@pytest.mark.memory_only
@pytest.mark.parametrize("layer", LAYERS)
def test_bench_guard_hidden_processes_are_not_absence(tmp_path, monkeypatch, layer):
    """BG-1、BG-2：/proc 以 hidepid 掛載時別人的行程整個看不見，列舉成功也不能當成沒有。"""
    from tools.stage3 import release_check

    world = _world(tmp_path, layer)
    mountinfo = tmp_path / "mountinfo"
    monkeypatch.setattr(release_check.PosixProbe, "_MOUNTINFO", str(mountinfo))
    line = "22 28 0:21 / /proc rw,nosuid,nodev,noexec,relatime shared:12 - proc proc rw{}\n"
    mountinfo.write_text(line.format(""), encoding="utf-8")
    _assert_clear(_call(world, monkeypatch), f"{layer}/一般掛載")
    before = len(world.runner.calls)
    mountinfo.write_text(line.format(",hidepid=2"), encoding="utf-8")
    _assert_refused(world, _call(world, monkeypatch), f"{layer}/hidepid", detail="serialwrapd scan unavailable")
    assert len(world.runner.calls) == before, "行程查不清楚時，不得再執行任何外部命令"


@pytest.mark.posix_only
@pytest.mark.memory_only
def test_bench_guard_process_rules_match_realhw(tmp_path, monkeypatch):
    """BG-1 沿用 realhw 的判斷：同一份行程表，守門與 ``realhw.preflight`` 對「有沒有其他 pytest／testpilot」的答案必須相同。"""
    from realhw import preflight

    table: list[tuple[str, list[str]]] = [
        ("python3", ["python3", "-m", "pytest", "-q"]),
        ("python3", ["/venv/bin/python", "/venv/bin/PyTest"]),
        ("bash", ["bash", "-c", "cd /x && pytest tests"]),
        ("pytest", []),
        ("pytest.exe", []),
        ("mypytest", []),
        ("testpilot", ["/venv/bin/python", "/venv/bin/testpilot", "run"]),
        ("testpilot", ["testpilot", "ru"]),
        ("testpilot", ["TESTPILOT.EXE", "run", "--case", "x"]),
        ("testpilot", ["/venv/bin/testpilot", "running"]),
        ("testpilot", ["/venv/bin/testpilot", "list"]),
        ("testpilot", []),
        ("vim", ["vim", "testpilot.md"]),
        ("kworker/0:1", []),
    ]
    answers = set()
    for index, (comm, argv) in enumerate(table):
        world = _world(tmp_path / str(index), "l2")
        _proc_entry(world.proc_root, 90007020, argv=argv, comm=comm)
        rows = [{"pid": 90007020, "name": comm, "cmdline": " ".join(argv) or None}]
        with monkeypatch.context() as scoped:
            scoped.setattr(preflight.procobs, "list_processes", lambda rows=rows: rows)
            wanted = preflight._other_pytest() or bool(preflight._external_testpilot())
        refused = isinstance(_call(world, monkeypatch), HarnessError)
        assert refused == wanted, (comm, argv)
        answers.add(wanted)
    assert answers == {True, False}, "表內兩種答案都要有"


@pytest.mark.posix_only
@pytest.mark.memory_only
@pytest.mark.parametrize("layer", LAYERS)
def test_bench_guard_device_set_counterexamples(tmp_path, monkeypatch, layer):
    """BG-5：兩個宣告路徑指到同一個裝置時實際少一塊板；目錄列不出來是查不清楚，目錄不存在才是沒有。"""
    world = _world(tmp_path / "alias", layer)
    os.unlink(world.device_paths[1])
    os.unlink(world.by_path / "pci-0000:00:14.0-usb-0:2:1.0-port0")
    _link(world.by_id, Path(world.device_paths[1]).name, "/dev/null")
    _assert_refused(world, _call(world, monkeypatch), f"{layer}/兩個宣告同一裝置",
                    detail="declared serial device missing (1)")

    world = _world(tmp_path / "unlistable", layer)
    blocker = world.root / "plain-file"
    blocker.write_bytes(b"")
    _assert_refused(world, _call(world, monkeypatch, by_path_dir=blocker), f"{layer}/目錄列不出來",
                    detail="serial device listing unavailable")
    _assert_clear(_call(world, monkeypatch, by_path_dir=world.root / "no-by-path"), f"{layer}/by-path 目錄不存在")


@pytest.mark.posix_only
@pytest.mark.memory_only
def test_bench_guard_unusable_answers_are_unknown(tmp_path, monkeypatch):
    """逾時但輸出看起來正常、過深的 JSON、探測器自己拋例外、沒設 usbipd 或板子、不認得的層：全部拒絕。"""
    world = _world(tmp_path / "layer", "l3")
    for layer in ("l1.5", "L3", ""):
        _assert_refused(world, _call(world, monkeypatch, layer=layer), f"layer/{layer!r}")
    assert world.runner.calls == [] and world.probe.calls == []

    for layer in LAYERS:
        clear = _world(tmp_path / f"cross-{layer}", layer)
        clear_json = clear.cross_os_json([])
        for name, answer in {
            "late": CmdResult(rc=0, stdout=clear_json, stderr="", elapsed_s=10.0, timed_out=True),
            "deep": _cmd(0, "[" * 200_000),
        }.items():
            clear.runner.set(tuple(clear.cross_os_argv), answer)
            _assert_refused(clear, _call(clear, monkeypatch), f"cross-os/{layer}/{name}")
        clear.runner.set(tuple(clear.cross_os_argv), _cmd(0, clear_json))
        _assert_clear(_call(clear, monkeypatch), f"cross-os/{layer}/對照")

        world = _world(tmp_path / f"probe-{layer}", layer)

        def broken(endpoint: str) -> bool | None:
            raise RuntimeError(f"{SECRET} {endpoint}")

        monkeypatch.setattr(world.probe, "endpoint_connectable", broken)
        _assert_refused(world, _call(world, monkeypatch), f"probe/{layer}", detail="side endpoint state unknown")

    world = _world(tmp_path / "usb", "l3")
    world.runner.set(world.usbipd_state_argv,
                     CmdResult(rc=0, stdout=world.usbipd_json(), stderr="", elapsed_s=30.0, timed_out=True))
    _assert_refused(world, _call(world, monkeypatch), "usb/逾時但輸出完整", detail="usb identity not confirmed")
    for name, overrides in {"no_exe": {"usbipd_exe": None}, "empty_exe": {"usbipd_exe": ""},
                            "no_boards": {"boards": ()}}.items():
        world = _world(tmp_path / f"usb-{name}", "l3")
        _assert_refused(world, _call(world, monkeypatch, **overrides), f"usb/{name}", detail="usb identity not confirmed")


@pytest.mark.posix_only
@pytest.mark.memory_only
def test_bench_guard_interrupt_is_not_swallowed(tmp_path, monkeypatch):
    """三類外部命令執行中被中斷都要原樣往外傳，不得被折成「不通過」或「通過」。"""
    for name in ("systemctl", "cross_os", "usbipd"):
        world = _world(tmp_path / name, "l3")
        argv = {"systemctl": world.systemctl("user", "is-enabled"), "cross_os": tuple(world.cross_os_argv),
                "usbipd": world.usbipd_state_argv}[name]
        world.runner.set(argv, KeyboardInterrupt())
        with pytest.raises(KeyboardInterrupt):
            _call(world, monkeypatch)
        assert world.runner.calls[-1] == argv


@pytest.mark.posix_only
@pytest.mark.memory_only
@pytest.mark.parametrize("layer", LAYERS)
def test_bench_guard_half_dead_process_of_any_name(tmp_path, monkeypatch, layer):
    """BG-2：主執行緒已死的行程命令列是空的。Python 實作的 daemon 名稱是 ``python3``，只看名稱認不出來，要算查不清楚。"""
    world = _world(tmp_path / "all-exited", layer)
    _proc_entry(world.proc_root, 90007030, argv=[], comm="python3", state="Z")
    _thread(world.proc_root, 90007030, 90007030, "Z")
    _assert_clear(_call(world, monkeypatch), f"{layer}/全部執行緒都結束")

    world = _world(tmp_path / "one-alive", layer)
    _proc_entry(world.proc_root, 90007030, argv=[], comm="python3", state="Z")
    _thread(world.proc_root, 90007030, 90007030, "Z")
    _thread(world.proc_root, 90007030, 90007031, "S")
    _assert_refused(world, _call(world, monkeypatch), f"{layer}/一個執行緒還活著", detail="serialwrapd scan unavailable")


_DETACHED = [{"com": "COM7", "state": "DETACHED", "device_by_id": "unrelated"}]
_HOLDER = [{"com": "COM7", "state": "READY", "device_by_id": f"/dev/serial/by-id/usb-FTDI_{SERIAL0}-if00-port0"}]


@pytest.mark.posix_only
@pytest.mark.memory_only
@pytest.mark.parametrize("layer", LAYERS)
@pytest.mark.parametrize(("payload", "refused"), [
    pytest.param({"ok": False, "error_code": "PROBE_FAILED", "sessions": []}, "unknown", id="failed_empty"),
    pytest.param({"ok": False, "sessions": _DETACHED}, "unknown", id="failed_detached"),
    pytest.param({"ok": None, "sessions": []}, "unknown", id="ok_null"),
    pytest.param({"ok": 1, "sessions": []}, "unknown", id="ok_number"),
    pytest.param({"ok": "true", "sessions": []}, "unknown", id="ok_text"),
    pytest.param([{"ok": True, "sessions": []}], "unknown", id="not_object"),
    pytest.param({"ok": True}, "unknown", id="ok_without_sessions"),
    pytest.param({"ok": True, "sessions": _HOLDER}, "held", id="ok_holder"),
    pytest.param({"ok": True, "sessions": []}, None, id="ok_empty"),
    pytest.param({"ok": True, "sessions": _DETACHED}, None, id="ok_detached"),
    pytest.param({"sessions": []}, None, id="bare_empty"),
    pytest.param({"sessions": _DETACHED}, None, id="bare_detached"),
])
def test_bench_guard_cross_os_declared_failure(tmp_path, monkeypatch, layer, payload, refused):
    """BG-4：探測命令 rc 0，但輸出自己說失敗（有 ``ok`` 而不是 ``true``）時，空的 sessions 不代表沒有人持有。

    沒有 ``ok``、只有 sessions 的形狀照舊有效。
    """
    world = _world(tmp_path, layer)
    world.runner.set(tuple(world.cross_os_argv), _cmd(0, json.dumps(payload)))
    outcome = _call(world, monkeypatch)
    if refused is None:
        _assert_clear(outcome, layer)
        return
    _assert_refused(world, outcome, layer, detail={
        "unknown": "cross-os holder state unknown",
        "held": "bench device held by the other operating system",
    }[refused])
    # 拒絕就停在這一步：之前只有唯讀查詢，之後的 endpoint 探測與 usbipd 都不得執行。
    supervision = [world.systemctl(scope, verb) for scope in ("user", "system") for verb in ("is-enabled", "is-active")]
    assert world.runner.calls == [*(supervision if layer == "l3" else []), tuple(world.cross_os_argv)]
    assert world.probe.calls == []
