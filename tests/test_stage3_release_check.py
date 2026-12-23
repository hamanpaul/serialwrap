# tests/test_stage3_release_check.py
"""P9-T4 A→B 資源釋放驗證（tools/stage3/release_check.py）的替身驅動紅燈測試。

判定規則見 plans/10-stage3-canary.md Task 4 判定表，以及 2026-11-30 編排者裁決
「T4（A→B 資源釋放）設計對照」：每輪全部重測、任一 unknown 即非 released、逾時以最後一次
結果為準；capture_pre_stop 採嚴格語意並在停 A 之前做正向對照；路徑不合法判 unknown；
timeout 必須是有限值且睡眠截斷到剩餘時間；L1.5 缺 endpoints.json 時 fail closed。

本模組不在頂層 import 本 Task 才新增的名稱，一律於測試函式內延遲 import，使
`pytest --collect-only tests/` 在任何階段都能完成收集。本檔為 core_portable：Linux 與
Windows CI 都會執行，不得使用 symlink、/proc 或任何平台條件 skip（平台邏輯放 posix／windows 檔）。
"""
from __future__ import annotations

import errno
import importlib
import json
import math
import os
import socket
import sys
from pathlib import Path
from types import SimpleNamespace
from typing import Any, Callable

import pytest

pytestmark = [pytest.mark.core_portable, pytest.mark.memory_only]

PROBE_METHODS = {
    "pid_alive",
    "descendants",
    "pids_by_exe",
    "scan_by_exe",
    "process_images",
    "endpoint_connectable",
    "lock_acquirable",
    "device_holders",
    "device_exclusive_open",
}
CHECK_NAMES = {"daemon_pid", "descendant", "leaked_daemon", "endpoint", "lock", "device_holders", "device_exclusive"}
CHECK_STATUSES = {"released", "held", "unknown"}
UNCONFIRMED = "HARNESS_RELEASE_UNCONFIRMED"

# 產品實測形狀（2026-11-30，Rust CLI `daemon status`；見 T4 brief 的事實驗證段）。
SOCKET_ERROR_ENOENT = '{"error_code":"SOCKET_ERROR","message":"[Errno 2] No such file or directory","ok":false}'
SOCKET_ERROR_REFUSED = '{"error_code":"SOCKET_ERROR","message":"[Errno 111] Connection refused","ok":false}'
TIMEOUT_ERROR = '{"error_code":"TIMEOUT","ok":false}'
RUNNING_55 = '{"ok":true,"pid":55,"running":true}'

SOCK = "/tmp/sw-x.sock"
LOCK = "/r/serialwrapd.lock"
DAEMON_EXE = "/b/bin/serialwrapd"


# ---------------------------------------------------------------- 延遲 import 與共用建構


def _rc() -> Any:
    return importlib.import_module("tools.stage3.release_check")


def _fakes() -> Any:
    return importlib.import_module("stage3_fakes")


def _harness_error() -> type[BaseException]:
    return importlib.import_module("tools.stage3.reason_codes").HarnessError


def _spec(**kw: Any) -> Any:
    spec_cls = importlib.import_module("tools.stage3.ab_manifest").ReleaseSpec
    base: dict[str, Any] = dict(
        timeout_s=1.0,
        poll_s=0.2,
        endpoints=(SOCK,),
        device_paths=(),
        lock_paths=(),
        device_open_probe=False,
        accept_unreadable_holders=False,
    )
    base.update(kw)
    return spec_cls(**base)


def _snap(pid: int | None = 4242, **kw: Any) -> Any:
    snap_cls = _rc().PreStopSnapshot
    base: dict[str, Any] = dict(
        daemon_pid=pid,
        descendant_pids=(),
        match_paths=(DAEMON_EXE,),
        endpoints=(SOCK,),
        device_paths=(),
        lock_paths=(),
        captured_at=0.0,
    )
    base.update(kw)
    return snap_cls(**base)


def _verify(snap: Any, spec: Any, probe: Any) -> Any:
    clock = _fakes().FakeClock()
    return _rc().verify_released(snap, spec, probe=probe, clock=clock.now, sleep=clock.sleep)


def _outcomes(result: Any, name: str) -> list[tuple[str, str]]:
    return [(c.target, c.status) for c in result.checks if c.name == name]


def _status(result: Any, name: str) -> list[str]:
    return [c.status for c in result.checks if c.name == name]


def _raises_unconfirmed(fn: Callable[[], Any], match: str | None = None) -> BaseException:
    with pytest.raises(_harness_error()) as caught:
        fn()
    assert caught.value.code == UNCONFIRMED
    if match is not None:
        assert match in str(caught.value)
    return caught.value


def _runner(*results: dict[str, Any]) -> Any:
    return _fakes().RecordingRunner({"cli:daemon status": list(results)})


def _capture(runner: Any, *, spec: Any | None = None, probe: Any | None = None, **kw: Any) -> Any:
    fakes = _fakes()
    clock = fakes.FakeClock()
    return _rc().capture_pre_stop(
        Path("/b/bin/serialwrap"),
        {},
        spec if spec is not None else _spec(),
        daemon_exe=Path(DAEMON_EXE),
        run=runner,
        probe=probe if probe is not None else fakes.FakeProbe(
            endpoint={SOCK: [True]}, images={55: [(DAEMON_EXE,)]}
        ),
        clock=clock.now,
        **kw,
    )


class _BareProbe:
    """不依賴 stage3_fakes 的極簡 probe；值固定，不記錄呼叫。"""

    def __init__(self, **values: Any) -> None:
        self.values = values

    def pid_alive(self, pid: int) -> bool | None:
        return self.values.get("pid_alive", {}).get(pid, False)

    def descendants(self, pid: int) -> tuple[int, ...] | None:
        return self.values.get("descendants", ())

    def pids_by_exe(self, paths: Any) -> Any:
        return self.values.get("by_exe", ())

    def scan_by_exe(self, paths: Any, *, not_before: Any, image_checked: bool = False) -> Any:
        if "scan" in self.values:
            return self.values["scan"]
        pids = self.values.get("by_exe", ())
        return None if pids is None else _rc().ExeScan(pids=pids, excluded=())

    def process_images(self, pid: int) -> tuple[str, ...] | None:
        return self.values.get("images", (DAEMON_EXE,))

    def endpoint_connectable(self, endpoint: str) -> bool | None:
        return self.values.get("endpoint", False)

    def lock_acquirable(self, path: str) -> bool | None:
        return self.values.get("lock", True)

    def device_holders(self, path: str) -> Any:
        return self.values.get("holders", ((), 0))

    def device_exclusive_open(self, path: str) -> bool | None:
        return True


def _cmd_result(rc: int, stdout: str = "", *, timed_out: bool = False) -> Any:
    return SimpleNamespace(rc=rc, stdout=stdout, stderr="", timed_out=timed_out)


# ---------------------------------------------------------------- Protocol 與封閉集合


def test_fake_probe_conforms_to_protocol():
    names = {n for n in dir(_rc().ReleaseProbe) if not n.startswith("_")}
    assert names == PROBE_METHODS
    assert PROBE_METHODS <= set(dir(_fakes().FakeProbe))


def test_stage3_posix_tests_do_not_import_sw_core():
    """Stage 3 的 release-check 測試維持黑箱邊界。"""
    source = Path(__file__).with_name("test_stage3_release_check_posix.py").read_text(encoding="utf-8")
    assert "from sw_core." not in source
    assert "import sw_core." not in source


def test_check_names_and_statuses_closed_set():
    fakes = _fakes()
    probe = fakes.FakeProbe(
        pid_alive={4242: [True], 9: [None]},
        lock={LOCK: [False]},
        holders={"/dev/ttyUSB0": [((77,), 0)]},
        exclusive={"/dev/ttyUSB0": [False]},
        endpoint={SOCK: [None]},
        by_exe={DAEMON_EXE: [(77,)]},
    )
    r = _verify(
        _snap(descendant_pids=(9,), lock_paths=(LOCK,), device_paths=("/dev/ttyUSB0",)),
        _spec(lock_paths=(LOCK,), device_paths=("/dev/ttyUSB0",), device_open_probe=True),
        probe,
    )
    assert {c.name for c in r.checks} == CHECK_NAMES
    assert {c.status for c in r.checks} <= CHECK_STATUSES
    assert r.released is False


def test_snapshot_has_evidence_gaps_field_defaulting_to_empty():
    snap = _rc().PreStopSnapshot(None, (), (DAEMON_EXE,), (), (), (), 0.0)
    assert snap.evidence_gaps == ()


# ---------------------------------------------------------------- 判定表（plan 列出的測試）


def test_unreadable_holders_are_unknown():
    fakes = _fakes()
    probe = fakes.FakeProbe(holders={"/dev/ttyUSB0": [((), 2)]})
    snap = _snap(device_paths=("/dev/ttyUSB0",))
    r = _verify(snap, _spec(device_paths=("/dev/ttyUSB0",)), probe)
    assert r.released is False
    assert _outcomes(r, "device_holders") == [("/dev/ttyUSB0", "unknown")]
    r2 = _verify(snap, _spec(device_paths=("/dev/ttyUSB0",), accept_unreadable_holders=True), probe)
    assert r2.released is True


def test_unknown_is_never_released():
    probe = _fakes().FakeProbe(pid_alive={4242: [None]})
    r = _verify(_snap(), _spec(), probe)
    assert r.released is False
    assert _outcomes(r, "daemon_pid") == [("4242", "unknown")]


def test_polls_until_released():
    probe = _fakes().FakeProbe(pid_alive={4242: [True, True, False]}, endpoint={SOCK: [True, False]})
    r = _verify(_snap(), _spec(timeout_s=5.0), probe)
    assert r.released is True
    assert 0.4 <= r.elapsed_s <= 0.6


def test_timeout_reports_held_lock():
    probe = _fakes().FakeProbe(lock={LOCK: [False]})
    r = _verify(_snap(lock_paths=(LOCK,)), _spec(lock_paths=(LOCK,)), probe)
    assert r.released is False
    assert _outcomes(r, "lock") == [(LOCK, "held")]
    assert r.elapsed_s == pytest.approx(1.0)


def test_device_open_probe_not_called_when_disabled():
    """plan 10 更正 1：FakeProbe.calls 的鍵是 "exclusive"，舊寫法比對方法名永遠成立。"""
    probe = _fakes().FakeProbe()
    r = _verify(_snap(device_paths=("COM7",)), _spec(device_paths=("COM7",), device_open_probe=False), probe)
    assert ("exclusive", "COM7") not in probe.calls
    assert _status(r, "device_exclusive") == []


def test_device_open_probe_called_when_enabled():
    """上一個測試的正向對照：設定開啟時必須真的探測，而且 held 會擋住放行。"""
    probe = _fakes().FakeProbe(exclusive={"COM7": [False]})
    r = _verify(_snap(device_paths=("COM7",)), _spec(device_paths=("COM7",), device_open_probe=True), probe)
    assert ("exclusive", "COM7") in probe.calls
    assert _outcomes(r, "device_exclusive") == [("COM7", "held")]
    assert r.released is False


def test_descendant_alive_blocks():
    probe = _fakes().FakeProbe(pid_alive={9: [True]})
    r = _verify(_snap(descendant_pids=(9,)), _spec(), probe)
    assert r.released is False
    assert _outcomes(r, "descendant") == [("9", "held")]


def test_leaked_daemon_blocks():
    probe = _fakes().FakeProbe(by_exe={DAEMON_EXE: [(77,)]})
    r = _verify(_snap(), _spec(), probe)
    assert r.released is False
    assert _status(r, "leaked_daemon") == ["held"]


def test_endpoint_timeout_is_unknown():
    probe = _fakes().FakeProbe(endpoint={SOCK: [None]})
    r = _verify(_snap(), _spec(), probe)
    assert r.released is False
    assert _outcomes(r, "endpoint") == [(SOCK, "unknown")]


# ---------------------------------------------------------------- 判定表（補充反例）


def test_every_poll_reprobes_all_checks():
    """已 released 的 check 不得快取：第二輪端點又連得上時不得放行。"""
    probe = _fakes().FakeProbe(pid_alive={4242: [True, False]}, endpoint={SOCK: [False, True, False]})
    r = _verify(_snap(), _spec(timeout_s=5.0), probe)
    assert r.released is True
    assert r.elapsed_s == pytest.approx(0.4)
    assert probe.calls.count(("endpoint", SOCK)) == 3


def test_timeout_reports_last_poll_not_first():
    probe = _fakes().FakeProbe(lock={LOCK: [False] * 5 + [None]})
    r = _verify(_snap(lock_paths=(LOCK,)), _spec(lock_paths=(LOCK,), timeout_s=1.0, poll_s=0.2), probe)
    assert r.released is False
    assert _outcomes(r, "lock") == [(LOCK, "unknown")]


@pytest.mark.parametrize("accept", [False, True])
def test_device_holders_detail_records_unreadable_and_accept(accept: bool):
    probe = _fakes().FakeProbe(holders={"/dev/ttyUSB0": [((), 2)]})
    r = _verify(
        _snap(device_paths=("/dev/ttyUSB0",)),
        _spec(device_paths=("/dev/ttyUSB0",), accept_unreadable_holders=accept),
        probe,
    )
    [detail] = [c.detail for c in r.checks if c.name == "device_holders"]
    assert "unreadable=2" in detail
    assert f"accept_unreadable_holders={accept}" in detail


def test_device_holder_pids_held_even_when_unreadable_accepted():
    probe = _fakes().FakeProbe(holders={"/dev/ttyUSB0": [((77,), 3)]})
    r = _verify(
        _snap(device_paths=("/dev/ttyUSB0",)),
        _spec(device_paths=("/dev/ttyUSB0",), accept_unreadable_holders=True),
        probe,
    )
    assert _outcomes(r, "device_holders") == [("/dev/ttyUSB0", "held")]
    assert r.released is False


def test_device_holders_evaluated_for_non_windows_probe():
    """是否檢查 holder 依 probe 能力決定，不依 os.name；本測試在 Windows CI 上同樣要成立。"""
    probe = _fakes().FakeProbe(holders={"/dev/ttyUSB0": [((77,), 0)]})
    r = _verify(_snap(device_paths=("/dev/ttyUSB0",)), _spec(device_paths=("/dev/ttyUSB0",)), probe)
    assert ("holders", "/dev/ttyUSB0") in probe.calls
    assert _outcomes(r, "device_holders") == [("/dev/ttyUSB0", "held")]


def test_leaked_daemon_excludes_only_self():
    me = os.getpid()
    only_me = _verify(_snap(), _spec(), _fakes().FakeProbe(by_exe={DAEMON_EXE: [(me,)]}))
    assert _status(only_me, "leaked_daemon") == ["released"]
    with_other = _verify(_snap(), _spec(), _fakes().FakeProbe(by_exe={DAEMON_EXE: [(me, 77)]}))
    assert _status(with_other, "leaked_daemon") == ["held"]
    [detail] = [c.detail for c in with_other.checks if c.name == "leaked_daemon"]
    assert "77" in detail and str(me) not in detail


def test_safe_probe_exception_produces_unknown():
    probe = _BareProbe()

    def fail(endpoint: str) -> bool | None:
        raise OSError("probe failed")

    probe.endpoint_connectable = fail  # type: ignore[method-assign]
    clock = _fakes().FakeClock()
    result = _rc().verify_released(
        _rc().PreStopSnapshot(None, (), (DAEMON_EXE,), (SOCK,), (), (), 0.0),
        _spec(endpoints=()), probe=probe, clock=clock.now, sleep=clock.sleep,
    )
    assert not result.released
    assert _outcomes(result, "endpoint") == [(SOCK, "unknown")]


@pytest.mark.parametrize("pid", [0, -1])
def test_invalid_snapshot_pid_is_unknown(pid: int):
    clock = _fakes().FakeClock()
    result = _rc().verify_released(
        _rc().PreStopSnapshot(pid, (), (DAEMON_EXE,), (), (), (), 0.0),
        _spec(endpoints=()), probe=_BareProbe(), clock=clock.now, sleep=clock.sleep,
    )
    assert not result.released
    assert _status(result, "daemon_pid") == ["unknown"]


def test_invalid_descendant_pid_is_unknown():
    clock = _fakes().FakeClock()
    result = _rc().verify_released(
        _rc().PreStopSnapshot(None, (0,), (DAEMON_EXE,), (), (), (), 0.0),
        _spec(endpoints=()), probe=_BareProbe(), clock=clock.now, sleep=clock.sleep,
    )
    assert not result.released
    assert _status(result, "descendant") == ["unknown"]


@pytest.mark.parametrize(
    ("values", "name", "spec_overrides"),
    [
        ({"by_exe": ("bad-pid",)}, "leaked_daemon", {}),
        ({"holders": (("bad-pid",), 0)}, "device_holders", {"device_paths": ("/dev/ttyUSB0",)}),
    ],
)
def test_malformed_probe_pid_results_are_unknown(values: dict[str, Any], name: str, spec_overrides: dict[str, Any]):
    spec = _spec(endpoints=(), **spec_overrides)
    snap = _rc().PreStopSnapshot(None, (), (DAEMON_EXE,), (), spec.device_paths, (), 0.0)
    clock = _fakes().FakeClock()
    result = _rc().verify_released(snap, spec, probe=_BareProbe(**values), clock=clock.now, sleep=clock.sleep)
    assert not result.released
    assert _status(result, name) == ["unknown"]


# ---------------------------------------------------------------- 裁決 2：路徑合法性


@pytest.mark.parametrize(
    "lock_path",
    ["{instance_dir}/serialwrapd.lock", "rel.lock", "~/.local/state/serialwrapd.lock", "/r/{run}/serialwrapd.lock"],
    ids=["template", "relative", "tilde", "template-inside"],
)
def test_invalid_lock_path_is_unknown_without_probing(lock_path: str):
    probe = _fakes().FakeProbe()
    r = _verify(_snap(lock_paths=(lock_path,)), _spec(lock_paths=(lock_path,)), probe)
    assert _outcomes(r, "lock") == [(lock_path, "unknown")]
    assert ("lock", lock_path) not in probe.calls
    assert r.released is False


@pytest.mark.parametrize(
    "endpoint",
    ["rel.sock", "unix://rel.sock", "~/sw.sock", "{run_dir}/sw.sock", "tcp://localhost:48700",
     "tcp://127.0.0.1:0", "tcp://127.0.0.1:70000"],
    ids=["relative", "unix-relative", "tilde", "template", "hostname", "port-zero", "port-too-large"],
)
def test_invalid_endpoint_is_unknown_without_probing(endpoint: str):
    probe = _fakes().FakeProbe()
    r = _verify(_snap(endpoints=(endpoint,)), _spec(endpoints=(endpoint,)), probe)
    assert _outcomes(r, "endpoint") == [(endpoint, "unknown")]
    assert ("endpoint", endpoint) not in probe.calls
    assert r.released is False


@pytest.mark.parametrize("probe_name", ["PosixProbe", "WindowsProbe"])
def test_numeric_tcp_endpoint_probe_attempts_one_connection(
    monkeypatch: pytest.MonkeyPatch, probe_name: str
):
    rc = _rc()
    probe_class = getattr(rc, probe_name)
    probe = probe_class.__new__(probe_class)
    attempts: list[tuple[Any, float]] = []

    def timeout(address: Any, *, timeout: float) -> Any:
        attempts.append((address, timeout))
        raise socket.timeout("timed out")

    monkeypatch.setattr(socket, "create_connection", timeout)
    assert probe.endpoint_connectable("tcp://127.0.0.1:48700") is None
    assert attempts == [(('127.0.0.1', 48700), probe._SOCKET_TIMEOUT_S)]


@pytest.mark.parametrize(
    "path",
    ["/r/serialwrapd.lock", "C:\\sw\\run\\serialwrapd.lock", "\\\\server\\share\\serialwrapd.lock"],
    ids=["posix-absolute", "windows-drive", "windows-unc"],
)
def test_absolute_lock_paths_of_either_flavor_are_probed(path: str):
    """路徑合法性與執行 host 無關：POSIX 與 Windows 的絕對路徑都接受，core 測試在兩個平台結果相同。"""
    probe = _fakes().FakeProbe()
    r = _verify(_snap(lock_paths=(path,)), _spec(lock_paths=(path,)), probe)
    assert ("lock", path) in probe.calls
    assert _outcomes(r, "lock") == [(path, "released")]


@pytest.mark.parametrize("endpoint", ["tcp://127.0.0.1:48700", "unix:///tmp/sw-x.sock", "/tmp/sw-x.sock"])
def test_valid_endpoints_are_probed(endpoint: str):
    probe = _fakes().FakeProbe()
    r = _verify(_snap(endpoints=(endpoint,)), _spec(endpoints=(endpoint,)), probe)
    assert ("endpoint", endpoint) in probe.calls
    assert _outcomes(r, "endpoint") == [(endpoint, "released")]


@pytest.mark.parametrize("device", ["dev/ttyUSB0", "~/tty", "{dut_tty}"], ids=["relative", "tilde", "template"])
def test_invalid_device_path_is_unknown_without_probing(device: str):
    probe = _fakes().FakeProbe()
    r = _verify(
        _snap(device_paths=(device,)), _spec(device_paths=(device,), device_open_probe=True), probe,
    )
    assert ("holders", device) not in probe.calls
    assert ("exclusive", device) not in probe.calls
    assert set(_status(r, "device_holders") + _status(r, "device_exclusive")) == {"unknown"}
    assert r.released is False


@pytest.mark.parametrize("device", ["", "rel/tty", "{dut}"], ids=["empty", "relative", "template"])
def test_windows_without_device_probes_still_rejects_invalid_device_path(device: str):
    """Windows 停用 holder 與裝置開啟探測時，無效路徑仍須產生 unknown。"""
    probe = _fakes().FakeProbe()
    probe._device_holders_supported = False
    r = _verify(
        _snap(device_paths=(device,)),
        _spec(device_paths=(device,), device_open_probe=False),
        probe,
    )
    outcomes = [check for check in r.checks if check.target == device]
    assert [(check.name, check.status) for check in outcomes] == [("device_exclusive", "unknown")]
    assert "不合法裝置路徑" in outcomes[0].detail
    assert not any(call[0] in {"holders", "exclusive"} and call[1] == device for call in probe.calls)
    assert r.released is False


def test_windows_without_device_probes_ignores_valid_device_path():
    """合法 COM 路徑在硬體預設停用探測時不產生 device check。"""
    probe = _fakes().FakeProbe()
    probe._device_holders_supported = False
    r = _verify(
        _snap(device_paths=("COM7",)),
        _spec(device_paths=("COM7",), device_open_probe=False),
        probe,
    )
    assert not any(check.name.startswith("device_") for check in r.checks)
    assert not any(call[0] in {"holders", "exclusive"} for call in probe.calls)
    assert r.released is True


@pytest.mark.parametrize("path", [r"C:\run\serialwrapd.lock", r"\\server\share\serialwrapd.lock"])
def test_windows_lock_probe_accepts_drive_and_unc_paths_without_creating_file(
    monkeypatch: pytest.MonkeyPatch, path: str
):
    opened: list[str] = []

    def missing(candidate: str, _flags: int) -> int:
        opened.append(candidate)
        raise FileNotFoundError(candidate)

    monkeypatch.setitem(
        sys.modules,
        "msvcrt",
        SimpleNamespace(LK_NBLCK=1, LK_UNLCK=2, locking=lambda *_args: None),
    )
    monkeypatch.setattr(os, "open", missing)
    rc = _rc()
    probe = rc.WindowsProbe.__new__(rc.WindowsProbe)
    assert probe.lock_acquirable(path) is True
    assert opened == [path]


@pytest.mark.parametrize("path", [r"\bench\serialwrapd.lock", "/tmp/x.lock"])
def test_windows_lock_probe_rejects_drive_less_root_without_opening(
    monkeypatch: pytest.MonkeyPatch, path: str
):
    opened: list[str] = []

    def missing(candidate: str, _flags: int) -> int:
        opened.append(candidate)
        raise FileNotFoundError(candidate)

    monkeypatch.setitem(
        sys.modules,
        "msvcrt",
        SimpleNamespace(LK_NBLCK=1, LK_UNLCK=2, locking=lambda *_args: None),
    )
    monkeypatch.setattr(os, "open", missing)
    rc = _rc()
    probe = rc.WindowsProbe.__new__(rc.WindowsProbe)
    assert probe.lock_acquirable(path) is None
    assert opened == []


@pytest.mark.parametrize("device", ["COM7", "\\\\.\\COM12", "/dev/ttyUSB0"])
def test_com_names_and_absolute_device_paths_are_probed(device: str):
    probe = _fakes().FakeProbe()
    r = _verify(_snap(device_paths=(device,)), _spec(device_paths=(device,), device_open_probe=True), probe)
    assert ("exclusive", device) in probe.calls
    assert _outcomes(r, "device_exclusive") == [(device, "released")]


# ---------------------------------------------------------------- 裁決 7：有限 timeout 與截斷睡眠


@pytest.mark.parametrize("field", ["timeout_s", "poll_s"])
@pytest.mark.parametrize("value", [math.inf, math.nan, 0.0, -1.0], ids=["inf", "nan", "zero", "negative"])
def test_non_finite_or_non_positive_timing_is_unconfirmed(field: str, value: float):
    probe = _fakes().FakeProbe(lock={LOCK: [False]})
    _raises_unconfirmed(lambda: _verify(_snap(lock_paths=(LOCK,)), _spec(lock_paths=(LOCK,), **{field: value}), probe))


def test_elapsed_clamped_to_timeout():
    probe = _fakes().FakeProbe(lock={LOCK: [False]})
    r = _verify(_snap(lock_paths=(LOCK,)), _spec(lock_paths=(LOCK,), timeout_s=1.0, poll_s=0.3), probe)
    assert r.released is False
    # 未截斷時最後一輪落在 1.2 s；截斷睡眠時最後一輪落在 timeout。
    assert r.elapsed_s == pytest.approx(1.0)


# ---------------------------------------------------------------- 裁決 1／2／3：capture_pre_stop


def test_capture_pre_stop_reads_daemon_pid():
    runner = _runner({"rc": 0, "stdout": RUNNING_55, "stderr": ""})
    snap = _capture(runner)
    assert snap.daemon_pid == 55
    assert runner.calls[0]["kind"] == "cli"
    assert runner.calls[0]["sub"] == "daemon status"


def test_capture_pre_stop_daemon_down():
    """產品實測：daemon 沒在跑時 rc=2、stdout 是一行 SOCKET_ERROR JSON；端點全部確認已關閉才算停止。"""
    runner = _runner({"rc": 2, "stdout": SOCKET_ERROR_ENOENT + "\n", "stderr": "serialwrap: health.status failed"})
    snap = _capture(runner, probe=_fakes().FakeProbe())
    assert snap.daemon_pid is None
    assert os.path.realpath(DAEMON_EXE) in snap.match_paths


@pytest.mark.parametrize("stdout", [SOCKET_ERROR_ENOENT, SOCKET_ERROR_REFUSED], ids=["enoent", "refused"])
def test_capture_pre_stop_product_socket_error_shape(stdout: str):
    snap = _capture(_runner({"rc": 2, "stdout": stdout, "stderr": ""}), probe=_fakes().FakeProbe())
    assert snap.daemon_pid is None


def test_capture_pre_stop_timeout_error_is_unconfirmed():
    """rc=2 不等於 daemon 已停：TIMEOUT 代表 daemon 可能卡住，即使端點看起來已關也不得判停止。"""
    runner = _runner({"rc": 2, "stdout": TIMEOUT_ERROR, "stderr": ""})
    _raises_unconfirmed(lambda: _capture(runner, probe=_fakes().FakeProbe()), match="daemon status")


def test_capture_pre_stop_requires_all_endpoints_to_be_closed():
    runner = _runner({"rc": 2, "stdout": SOCKET_ERROR_REFUSED, "stderr": ""})
    _raises_unconfirmed(lambda: _capture(runner, probe=_fakes().FakeProbe(endpoint={SOCK: [True]})), match="端點")


def test_capture_pre_stop_requires_evidence_for_daemon_down():
    runner = _runner({"rc": 2, "stdout": SOCKET_ERROR_ENOENT, "stderr": ""})
    _raises_unconfirmed(lambda: _capture(runner, spec=_spec(endpoints=()), probe=_fakes().FakeProbe()), match="端點")


def test_capture_pre_stop_empty_stdout_is_unconfirmed():
    """plan 原本替身用的空 stdout 不是產品形狀，不得當成 daemon 已停。"""
    runner = _runner({"rc": 2, "stdout": "", "stderr": "not running"})
    _raises_unconfirmed(lambda: _capture(runner, probe=_fakes().FakeProbe()))


def test_capture_pre_stop_keeps_pid_when_running_is_false():
    calls: list[dict[str, Any]] = []

    def runner(argv: Any, **kwargs: Any) -> Any:
        calls.append({"argv": list(argv), **kwargs})
        return _cmd_result(0, '{"ok":true,"pid":777,"running":false}')

    snap = _rc().capture_pre_stop(
        Path("/bundle/bin/serialwrap"), {}, _spec(),
        daemon_exe=Path("/bundle/bin/serialwrapd"),
        probe=_BareProbe(endpoint=True, lock=False), run=runner,
    )
    assert snap.daemon_pid == 777
    assert snap.descendant_pids == ()


@pytest.mark.parametrize(
    "result",
    [
        _cmd_result(-1, timed_out=True),
        _cmd_result(1, '{"error_code":"INTERNAL_ERROR","ok":false}'),
        _cmd_result(0, '{"ok":true,"running":true}'),
        _cmd_result(0, '{"ok":true,"running":false}'),
        _cmd_result(0, '{"ok":true,"pid":0,"running":true}'),
        _cmd_result(0, '{"ok":true,"pid":"55","running":true}'),
        _cmd_result(0, "not json"),
        _cmd_result(2, '{"error_code":"INVALID_ENDPOINT","ok":false}'),
    ],
    ids=["timed-out", "rc1", "missing-pid", "running-false-no-pid", "zero-pid", "string-pid", "not-json", "invalid-endpoint"],
)
def test_capture_pre_stop_rejects_status_timeout_failure_or_missing_pid(result: Any):
    def runner(argv: Any, **kwargs: Any) -> Any:
        return result

    _raises_unconfirmed(
        lambda: _rc().capture_pre_stop(
            Path("/bundle/bin/serialwrap"), {}, _spec(),
            daemon_exe=Path("/bundle/bin/serialwrapd"), probe=_BareProbe(endpoint=True, lock=False), run=runner,
        )
    )


def test_capture_pre_stop_uses_explicit_endpoint_and_status_timeout():
    calls: list[dict[str, Any]] = []

    def runner(argv: Any, **kwargs: Any) -> Any:
        calls.append({"argv": list(argv), **kwargs})
        return _cmd_result(0, RUNNING_55)

    _rc().capture_pre_stop(
        Path("/bundle/bin/serialwrap"), {}, _spec(),
        daemon_exe=Path("/bundle/bin/serialwrapd"), endpoint="tcp://127.0.0.1:48700",
        status_timeout_s=12.5, probe=_BareProbe(endpoint=True, lock=False), run=runner,
    )
    assert calls[0]["argv"] == [
        str(Path("/bundle/bin/serialwrap")), "--endpoint", "tcp://127.0.0.1:48700", "daemon", "status"
    ]
    assert calls[0]["timeout"] == 12.5


def test_capture_pre_stop_default_status_timeout_is_15s():
    calls: list[dict[str, Any]] = []

    def runner(argv: Any, **kwargs: Any) -> Any:
        calls.append({"argv": list(argv), **kwargs})
        return _cmd_result(0, RUNNING_55)

    _rc().capture_pre_stop(
        Path("/bundle/bin/serialwrap"), {}, _spec(),
        daemon_exe=Path("/bundle/bin/serialwrapd"), probe=_BareProbe(endpoint=True, lock=False), run=runner,
    )
    assert calls[0]["argv"] == [
        str(Path("/bundle/bin/serialwrap")), "--endpoint", SOCK, "daemon", "status"
    ]
    assert calls[0]["timeout"] == 15.0


def test_capture_pre_stop_defaults_status_endpoint_to_first_spec_endpoint():
    """CLI 預設可能是 4001；spec 指向 4002 時 status 與正向對照都固定查 4002。"""
    endpoint = "tcp://127.0.0.1:4002"
    calls: list[dict[str, Any]] = []

    def runner(argv: Any, **kwargs: Any) -> Any:
        calls.append({"argv": list(argv), **kwargs})
        return _cmd_result(0, RUNNING_55)

    probe = _fakes().FakeProbe(
        endpoint={endpoint: [True]},
        descendants={55: [()]},
        images={55: [(DAEMON_EXE,)]},
    )
    snap = _rc().capture_pre_stop(
        Path("/bundle/bin/serialwrap"), {}, _spec(endpoints=(endpoint,)),
        daemon_exe=Path("/bundle/bin/serialwrapd"), probe=probe, run=runner,
    )
    assert calls[0]["argv"] == [
        str(Path("/bundle/bin/serialwrap")), "--endpoint", endpoint, "daemon", "status"
    ]
    assert [call for call in probe.calls if call[0] == "endpoint"] == [("endpoint", endpoint)]
    assert snap.endpoints == (endpoint,)


def test_capture_pre_stop_default_status_endpoint_still_occupied_blocks_stop():
    endpoint = "tcp://127.0.0.1:4002"
    calls: list[list[str]] = []

    def runner(argv: Any, **_kwargs: Any) -> Any:
        calls.append(list(argv))
        return _cmd_result(2, SOCKET_ERROR_REFUSED)

    probe = _fakes().FakeProbe(endpoint={endpoint: [True]})
    _raises_unconfirmed(
        lambda: _rc().capture_pre_stop(
            Path("/bundle/bin/serialwrap"), {}, _spec(endpoints=(endpoint,)),
            daemon_exe=Path("/bundle/bin/serialwrapd"), probe=probe, run=runner,
        ),
        match=endpoint,
    )
    assert calls == [[str(Path("/bundle/bin/serialwrap")), "--endpoint", endpoint, "daemon", "status"]]


def test_capture_pre_stop_argv_has_no_cli_timeout_flag():
    """stage3_fakes.RecordingRunner 不認得 --timeout 的值，帶了會把子命令分類成 "15 daemon"。"""
    runner = _runner({"rc": 0, "stdout": RUNNING_55, "stderr": ""})
    _capture(runner, status_timeout_s=15.0)
    assert runner.calls[0]["sub"] == "daemon status"
    assert "--timeout" not in runner.calls[0]["argv"]


def test_capture_pre_stop_match_paths_include_entry_scripts():
    runner = _runner({"rc": 0, "stdout": RUNNING_55, "stderr": ""})
    snap = _capture(runner, entry_scripts=("/b/py/python.exe", "/b/py/serialwrapd.py", "/b/py/serialwrapd.py"))
    assert snap.match_paths == (
        os.path.realpath(DAEMON_EXE),
        os.path.realpath("/b/py/python.exe"),
        os.path.realpath("/b/py/serialwrapd.py"),
    )


def test_capture_pre_stop_adds_live_daemon_images():
    """裁決 3：L2/L3 的 daemon 從 versions/<v> 執行，match_paths 必須加入停 A 前實測到的映像。"""
    runner = _runner({"rc": 0, "stdout": RUNNING_55, "stderr": ""})
    probe = _fakes().FakeProbe(
        endpoint={SOCK: [True]},
        images={55: [("/inst/versions/1.0.0/bin/serialwrapd", DAEMON_EXE)]},
    )
    snap = _capture(runner, probe=probe)
    assert snap.match_paths == (os.path.realpath(DAEMON_EXE), os.path.realpath("/inst/versions/1.0.0/bin/serialwrapd"))
    assert ("images", 55) in probe.calls


@pytest.mark.parametrize("images", [(), []], ids=["empty-tuple", "empty-list"])
def test_capture_pre_stop_empty_images_are_unconfirmed(images: Any):
    runner = _runner({"rc": 0, "stdout": RUNNING_55, "stderr": ""})
    probe = _fakes().FakeProbe(endpoint={SOCK: [True]}, images={55: [images]})
    _raises_unconfirmed(
        lambda: _capture(runner, probe=probe),
        match="沒有取得實測映像",
    )


def test_capture_pre_stop_unknown_images_is_unconfirmed():
    runner = _runner({"rc": 0, "stdout": RUNNING_55, "stderr": ""})
    probe = _fakes().FakeProbe(endpoint={SOCK: [True]}, images={55: [None]})
    _raises_unconfirmed(lambda: _capture(runner, probe=probe))


def test_capture_pre_stop_records_descendants():
    runner = _runner({"rc": 0, "stdout": RUNNING_55, "stderr": ""})
    probe = _fakes().FakeProbe(
        endpoint={SOCK: [True]}, descendants={55: [(9, 10)]}, images={55: [(DAEMON_EXE,)]}
    )
    assert _capture(runner, probe=probe).descendant_pids == (9, 10)


def test_capture_pre_stop_descendants_unknown_raises():
    runner = _runner({"rc": 0, "stdout": RUNNING_55, "stderr": ""})
    probe = _fakes().FakeProbe(endpoint={SOCK: [True]}, descendants={55: [None]})
    _raises_unconfirmed(lambda: _capture(runner, probe=probe))


@pytest.mark.parametrize("connectable", [False, None], ids=["closed", "unknown"])
def test_capture_pre_stop_requires_endpoint_positive_control(connectable: bool | None):
    """裁決 2：daemon 在跑時端點必須連得上；連不上代表路徑寫錯，之後的釋放檢查會空轉。"""
    runner = _runner({"rc": 0, "stdout": RUNNING_55, "stderr": ""})
    probe = _fakes().FakeProbe(endpoint={SOCK: [connectable]})
    _raises_unconfirmed(lambda: _capture(runner, probe=probe), match=SOCK)


@pytest.mark.parametrize("acquirable", [True, None], ids=["free", "unknown"])
def test_capture_pre_stop_requires_lock_positive_control(acquirable: bool | None):
    runner = _runner({"rc": 0, "stdout": RUNNING_55, "stderr": ""})
    probe = _fakes().FakeProbe(endpoint={SOCK: [True]}, lock={LOCK: [acquirable]})
    _raises_unconfirmed(lambda: _capture(runner, spec=_spec(lock_paths=(LOCK,)), probe=probe), match=LOCK)


def test_capture_pre_stop_positive_control_passes_with_live_resources():
    runner = _runner({"rc": 0, "stdout": RUNNING_55, "stderr": ""})
    probe = _fakes().FakeProbe(
        endpoint={SOCK: [True]}, lock={LOCK: [False]}, images={55: [(DAEMON_EXE,)]}
    )
    snap = _capture(runner, spec=_spec(lock_paths=(LOCK,)), probe=probe)
    assert snap.daemon_pid == 55 and snap.lock_paths == (LOCK,) and snap.endpoints == (SOCK,)


@pytest.mark.parametrize(
    ("field", "values"),
    [
        ("endpoints", ("", SOCK)),
        ("device_paths", ("", "/dev/ttyX")),
        ("lock_paths", ("", LOCK)),
    ],
    ids=["endpoint", "device", "lock"],
)
def test_capture_pre_stop_rejects_empty_resource_path_before_positive_control(field: str, values: tuple[str, ...]):
    probe = _fakes().FakeProbe(
        endpoint={SOCK: [True]},
        lock={LOCK: [False]},
        descendants={55: [()]},
        images={55: [(DAEMON_EXE,)]},
    )
    _raises_unconfirmed(
        lambda: _capture(
            _runner({"rc": 0, "stdout": RUNNING_55, "stderr": ""}),
            spec=_spec(**{field: values}),
            probe=probe,
        )
    )


def test_capture_pre_stop_actual_endpoint_is_protected_when_spec_has_none():
    actual = "tcp://127.0.0.1:48700"
    runner = _runner({"rc": 0, "stdout": RUNNING_55, "stderr": ""})
    probe = _fakes().FakeProbe(endpoint={actual: [True]}, images={55: [(DAEMON_EXE,)]})
    snap = _capture(runner, spec=_spec(endpoints=()), endpoint=actual, probe=probe)
    assert snap.endpoints == (actual,)
    assert ("endpoint", actual) in probe.calls


def test_capture_pre_stop_protects_actual_and_spec_endpoints_in_order():
    actual = "tcp://127.0.0.1:48700"
    configured = "tcp://127.0.0.1:48701"
    runner = _runner({"rc": 0, "stdout": RUNNING_55, "stderr": ""})
    probe = _fakes().FakeProbe(
        endpoint={actual: [True], configured: [True]}, images={55: [(DAEMON_EXE,)]}
    )
    snap = _capture(runner, spec=_spec(endpoints=(configured,)), endpoint=actual, probe=probe)
    assert snap.endpoints == (actual, configured)
    assert ("endpoint", actual) in probe.calls
    assert ("endpoint", configured) in probe.calls


def test_actual_endpoint_still_connectable_after_stop_blocks_release():
    actual = "tcp://127.0.0.1:48700"
    runner = _runner({"rc": 0, "stdout": RUNNING_55, "stderr": ""})
    probe = _fakes().FakeProbe(
        endpoint={actual: [True, True]},
        pid_alive={55: [False]},
        descendants={55: [()]},
        images={55: [(DAEMON_EXE,)]},
    )
    snap = _capture(runner, spec=_spec(endpoints=()), endpoint=actual, probe=probe)
    result = _verify(snap, _spec(endpoints=()), probe)
    assert result.released is False
    assert _outcomes(result, "endpoint") == [(actual, "held")]


def test_capture_pre_stop_known_daemon_requires_endpoint_for_positive_control():
    runner = _runner({"rc": 0, "stdout": RUNNING_55, "stderr": ""})
    _raises_unconfirmed(
        lambda: _capture(runner, spec=_spec(endpoints=()), endpoint=None, probe=_BareProbe()),
        match="端點",
    )
    assert runner.calls == []


@pytest.mark.parametrize("endpoint", ["tcp://[bad:123", "tcp://[::1", "tcp://[zz::1]:80"])
def test_invalid_ipv6_endpoint_is_unknown_after_stop(endpoint: str):
    result = _verify(_snap(daemon_pid=None, endpoints=(endpoint,)), _spec(endpoints=(endpoint,)), _BareProbe())
    assert result.released is False
    assert _outcomes(result, "endpoint") == [(endpoint, "unknown")]


@pytest.mark.parametrize("endpoint", ["tcp://[bad:123", "tcp://[::1", "tcp://[zz::1]:80"])
def test_capture_pre_stop_invalid_ipv6_endpoint_is_unconfirmed(endpoint: str):
    runner = _runner({"rc": 0, "stdout": RUNNING_55, "stderr": ""})
    _raises_unconfirmed(
        lambda: _capture(runner, spec=_spec(endpoints=(endpoint,)), probe=_BareProbe()),
        match="端點",
    )


def test_valid_ipv6_endpoint_is_validated_and_probed():
    endpoint = "tcp://[::1]:48700"
    probe = _fakes().FakeProbe(endpoint={endpoint: [True]}, images={55: [(DAEMON_EXE,)]})
    snap = _capture(
        _runner({"rc": 0, "stdout": RUNNING_55, "stderr": ""}),
        spec=_spec(endpoints=(endpoint,)),
        probe=probe,
    )
    assert snap.endpoints == (endpoint,)
    assert ("endpoint", endpoint) in probe.calls


def test_capture_pre_stop_invalid_spec_path_is_unconfirmed():
    runner = _runner({"rc": 0, "stdout": RUNNING_55, "stderr": ""})
    probe = _fakes().FakeProbe(endpoint={SOCK: [True]})
    _raises_unconfirmed(lambda: _capture(runner, spec=_spec(lock_paths=("{instance_dir}/serialwrapd.lock",)), probe=probe))


# ---------------------------------------------------------------- 裁決 8：snapshot_from_endpoints


def _endpoints_json(tmp_path: Path, doc: Any) -> Path:
    path = tmp_path / "endpoints.json"
    path.write_text(json.dumps(doc, ensure_ascii=False), encoding="utf-8")
    return path


def test_snapshot_from_endpoints_merges(tmp_path: Path):
    path = _endpoints_json(tmp_path, {"endpoints": ["/tmp/a.sock"], "device_paths": ["/dev/ttyX"], "lock_paths": ["/r/l.lock"]})
    clock = _fakes().FakeClock()
    snap = _rc().snapshot_from_endpoints(path, _spec(endpoints=("/tmp/b.sock",)), match_paths=(DAEMON_EXE,), clock=clock.now)
    assert snap.endpoints == ("/tmp/b.sock", "/tmp/a.sock")
    assert snap.device_paths == ("/dev/ttyX",)
    assert snap.lock_paths == ("/r/l.lock",)
    assert snap.daemon_pid is None
    assert snap.evidence_gaps == ()


def test_snapshot_from_endpoints_dedupes_preserving_order(tmp_path: Path):
    path = _endpoints_json(tmp_path, {"endpoints": ["/tmp/b.sock", "/tmp/a.sock", "/tmp/a.sock"], "device_paths": [], "lock_paths": []})
    snap = _rc().snapshot_from_endpoints(path, _spec(endpoints=("/tmp/b.sock",)), match_paths=(DAEMON_EXE,))
    assert snap.endpoints == ("/tmp/b.sock", "/tmp/a.sock")


def test_snapshot_from_missing_endpoints_is_an_unknown_gap(tmp_path: Path):
    """裁決 8：缺檔不得默默只用 spec；記為 evidence gap，verify_released 必須回 unknown。"""
    missing = tmp_path / "missing-endpoints.json"
    snap = _rc().snapshot_from_endpoints(
        missing,
        _spec(endpoints=("tcp://127.0.0.1:4000",), device_paths=("/dev/ttyX",), lock_paths=("/r/l.lock",)),
        match_paths=("/bundle/bin/serialwrapd",),
    )
    assert snap.endpoints == ("tcp://127.0.0.1:4000",)
    assert snap.evidence_gaps == (str(missing),)
    r = _verify(snap, _spec(endpoints=("tcp://127.0.0.1:4000",)), _fakes().FakeProbe())
    assert r.released is False
    gap = [c for c in r.checks if c.target == str(missing)]
    assert [(c.name, c.status) for c in gap] == [("endpoint", "unknown")]
    assert "endpoints.json" in gap[0].detail


@pytest.mark.parametrize("missing", ["endpoints", "device_paths", "lock_paths"])
def test_snapshot_from_endpoints_rejects_each_missing_required_field(tmp_path: Path, missing: str):
    document = {key: [] for key in ("endpoints", "device_paths", "lock_paths") if key != missing}
    path = _endpoints_json(tmp_path, document)
    _raises_unconfirmed(
        lambda: _rc().snapshot_from_endpoints(path, _spec(), match_paths=("/bundle/bin/serialwrapd",)),
        match="endpoints.json",
    )


def test_snapshot_from_empty_object_is_unconfirmed(tmp_path: Path):
    path = _endpoints_json(tmp_path, {})
    _raises_unconfirmed(
        lambda: _rc().snapshot_from_endpoints(path, _spec(), match_paths=("/bundle/bin/serialwrapd",)),
        match="endpoints.json",
    )


def test_snapshot_from_empty_endpoints_lists_is_valid(tmp_path: Path):
    path = _endpoints_json(tmp_path, {"endpoints": [], "device_paths": [], "lock_paths": []})
    snap = _rc().snapshot_from_endpoints(path, _spec(endpoints=()), match_paths=("/bundle/bin/serialwrapd",))
    assert snap.endpoints == snap.device_paths == snap.lock_paths == ()
    assert snap.evidence_gaps == ()


@pytest.mark.parametrize(
    ("field", "check_name"),
    [("endpoints", "endpoint"), ("device_paths", "device_holders"), ("lock_paths", "lock")],
    ids=["endpoint", "device", "lock"],
)
def test_snapshot_from_empty_spec_resource_stays_unknown(tmp_path: Path, field: str, check_name: str):
    path = _endpoints_json(tmp_path, {"endpoints": [], "device_paths": [], "lock_paths": []})
    spec = _spec(**{field: ("",)})
    snap = _rc().snapshot_from_endpoints(path, spec, match_paths=(DAEMON_EXE,))
    assert getattr(snap, field) == ("",)
    result = _verify(snap, spec, _fakes().FakeProbe())
    assert result.released is False
    assert ("", "unknown") in _outcomes(result, check_name)


def test_snapshot_from_none_endpoints_is_an_unknown_gap():
    snap = _rc().snapshot_from_endpoints(
        None,
        _spec(endpoints=("tcp://127.0.0.1:4000",)),
        match_paths=("/bundle/bin/serialwrapd",),
    )
    assert snap.evidence_gaps == ("<endpoints.json:none>",)
    result = _verify(snap, _spec(endpoints=("tcp://127.0.0.1:4000",)), _fakes().FakeProbe())
    assert result.released is False
    assert ("<endpoints.json:none>", "unknown") in _outcomes(result, "endpoint")


@pytest.mark.parametrize(
    "content",
    ["{", "[]", '{"endpoints":"x","device_paths":[],"lock_paths":[]}', '{"endpoints":[1],"device_paths":[],"lock_paths":[]}'],
    ids=["truncated", "not-object", "not-list", "not-strings"],
)
def test_snapshot_from_malformed_endpoints_is_unconfirmed(tmp_path: Path, content: str):
    path = tmp_path / "endpoints.json"
    path.write_text(content, encoding="utf-8")
    _raises_unconfirmed(
        lambda: _rc().snapshot_from_endpoints(path, _spec(), match_paths=("/bundle/bin/serialwrapd",)),
        match="endpoints.json",
    )


# ---------------------------------------------------------------- 平台 probe 的純邏輯（不觸碰 OS）


def test_windows_pids_by_exe_ignores_unrelated_unreadable_process():
    rc = _rc()
    probe = rc.WindowsProbe.__new__(rc.WindowsProbe)
    probe._process_rows = lambda: [(4, 0, "System"), (55, 0, "serialwrapd.exe")]
    probe._image_path = lambda pid: (None, None) if pid == 4 else (True, "/candidate/serialwrapd.exe")
    assert probe.pids_by_exe(("/candidate/serialwrapd.exe",)) == (55,)


def test_windows_invalid_pid_is_unknown():
    rc = _rc()
    probe = rc.WindowsProbe.__new__(rc.WindowsProbe)
    assert probe.pid_alive(0) is None


@pytest.mark.parametrize(
    ("handle", "error", "wait_result", "expected", "closed"),
    [
        (None, 5, None, True, []),
        (None, 87, None, False, []),
        (None, 123, None, None, []),
        (1234, 0, 258, True, [1234]),
        (1234, 0, 0, False, [1234]),
    ],
    ids=["access-denied", "invalid-parameter", "other-open-error", "still-running", "exited"],
)
def test_windows_pid_alive_uses_controllable_kernel_seam(
    handle: int | None, error: int, wait_result: int | None, expected: bool | None, closed: list[int]
):
    """以假 Win32 API 鎖定 OpenProcess、WaitForSingleObject 與 handle 清理分支。"""
    rc = _rc()

    class Kernel32:
        def __init__(self) -> None:
            self.closed: list[int] = []
            self.opened: list[tuple[int, bool, int]] = []
            self.waited: list[tuple[int, int]] = []

        def OpenProcess(self, access: int, inherit: bool, pid: int) -> int | None:  # noqa: N802
            self.opened.append((access, inherit, pid))
            return handle

        def WaitForSingleObject(self, process: int, milliseconds: int) -> int:  # noqa: N802
            self.waited.append((process, milliseconds))
            assert wait_result is not None
            return wait_result

        def CloseHandle(self, process: int) -> int:  # noqa: N802
            self.closed.append(process)
            return 1

    probe = rc.WindowsProbe.__new__(rc.WindowsProbe)
    kernel32 = Kernel32()
    probe._kernel32 = kernel32
    probe._last_error = lambda: error
    assert probe.pid_alive(77) is expected
    access = rc.WindowsProbe._PROCESS_QUERY_LIMITED_INFORMATION | rc.WindowsProbe._SYNCHRONIZE
    assert kernel32.opened == [(access, False, 77)]
    assert kernel32.closed == closed
    assert kernel32.waited == ([(1234, 0)] if handle is not None else [])


def test_posix_invalid_pid_is_unknown():
    assert _rc().PosixProbe().pid_alive(0) is None


def test_windows_closed_endpoint_probe_uses_refusal_timeout(monkeypatch: pytest.MonkeyPatch):
    """裁決 6：Windows 連到已關閉的 loopback 埠常要約 2 s 才被拒，端點逾時定為 5 s。"""
    rc = _rc()
    probe = rc.WindowsProbe.__new__(rc.WindowsProbe)
    seen: list[float] = []

    def refused(address: Any, *, timeout: float) -> Any:
        seen.append(timeout)
        raise ConnectionRefusedError(errno.ECONNREFUSED, "connection refused")

    monkeypatch.setattr(socket, "create_connection", refused)
    assert probe.endpoint_connectable("tcp://127.0.0.1:48700") is False
    assert seen == [5.0]


def test_windows_endpoint_timeout_is_unknown(monkeypatch: pytest.MonkeyPatch):
    rc = _rc()
    probe = rc.WindowsProbe.__new__(rc.WindowsProbe)

    def timeout(address: Any, *, timeout: float) -> Any:
        raise socket.timeout("timed out")

    monkeypatch.setattr(socket, "create_connection", timeout)
    assert probe.endpoint_connectable("tcp://127.0.0.1:48700") is None


@pytest.mark.parametrize("endpoint", ["/tmp/x.sock", "unix:///x.sock", "tcp://127.0.0.1", "tcp://:48700"])
def test_windows_endpoint_non_tcp_or_malformed_is_none(endpoint: str):
    rc = _rc()
    probe = rc.WindowsProbe.__new__(rc.WindowsProbe)
    assert probe.endpoint_connectable(endpoint) is None


class _FakeKernel32:
    def __init__(self, error: int | None) -> None:
        self.error = error
        self.closed: list[int] = []
        self.opened: list[str] = []

    def CreateFileW(self, name: str, *args: Any) -> int:  # noqa: N802 - Win32 名稱
        self.opened.append(name)
        return -1 if self.error is not None else 1234

    def CloseHandle(self, handle: int) -> int:  # noqa: N802 - Win32 名稱
        self.closed.append(handle)
        return 1


@pytest.mark.parametrize(
    ("error", "expected"),
    [(None, True), (5, False), (32, False), (2, None), (87, None)],
    ids=["opened", "access-denied", "sharing-violation", "not-found", "other"],
)
def test_windows_device_exclusive_error_mapping(error: int | None, expected: bool | None):
    """ERROR_ACCESS_DENIED(5) 與 ERROR_SHARING_VIOLATION(32) 判 held（與產品 windows_model 一致），其他錯誤判 unknown。"""
    rc = _rc()
    probe = rc.WindowsProbe.__new__(rc.WindowsProbe)
    kernel32 = _FakeKernel32(error)
    probe._kernel32 = kernel32
    probe._last_error = lambda: error or 0
    assert probe.device_exclusive_open("COM7") is expected
    assert kernel32.opened == ["\\\\.\\COM7"]
    assert kernel32.closed == ([1234] if error is None else [])


@pytest.mark.parametrize("device", ["COM12", "\\\\.\\COM12"], ids=["bare", "prefixed"])
def test_windows_device_exclusive_prefix_not_doubled(device: str):
    rc = _rc()
    probe = rc.WindowsProbe.__new__(rc.WindowsProbe)
    kernel32 = _FakeKernel32(None)
    probe._kernel32 = kernel32
    probe._last_error = lambda: 0
    assert probe.device_exclusive_open(device) is True
    assert kernel32.opened == ["\\\\.\\COM12"]


def test_windows_probe_skips_device_holders():
    """WindowsProbe 沒有免權限的 holder 列舉，device_holders 不納入；改由 device_exclusive 判定。"""
    rc = _rc()

    class _WinLike(rc.WindowsProbe):
        def __init__(self) -> None:  # 不初始化 ctypes
            self.holder_calls = 0

        def pid_alive(self, pid: int) -> bool | None:
            return False

        def descendants(self, pid: int) -> tuple[int, ...] | None:
            return ()

        def pids_by_exe(self, match_paths: Any) -> tuple[int, ...] | None:
            return ()

        def process_images(self, pid: int) -> tuple[str, ...] | None:
            return ()

        def endpoint_connectable(self, endpoint: str) -> bool | None:
            return False

        def lock_acquirable(self, path: str) -> bool | None:
            return True

        def device_holders(self, path: str) -> Any:
            self.holder_calls += 1
            return None

        def device_exclusive_open(self, path: str) -> bool | None:
            return True

    probe = _WinLike()
    r = _verify(_snap(device_paths=("COM7",)), _spec(device_paths=("COM7",), device_open_probe=True), probe)
    assert probe.holder_calls == 0
    assert _status(r, "device_holders") == []
    assert _outcomes(r, "device_exclusive") == [("COM7", "released")]
    assert r.released is True


# ---------------------------------------------------------------- 2026-12-01 裁決（5B-1 第 3 項）：依啟動時間排除


def _leaked_daemon_check(result: Any) -> Any:
    [check] = [c for c in result.checks if c.name == "leaked_daemon"]
    return check


def test_verify_released_records_excluded_processes():
    """被排除的程序逐筆寫入 leaked_daemon 的 detail，供稽核；probe 收到快照的 not_before。"""
    rc = _rc()
    excluded = (rc.ExcludedProcess(501, "gpg-agent", 7000), rc.ExcludedProcess(502, "(sd-pam)", 6000))
    probe = _fakes().FakeProbe(scan={DAEMON_EXE: [rc.ExeScan(pids=(), excluded=excluded)]})
    r = _verify(_snap(not_before=12345), _spec(), probe)
    assert r.released is True
    check = _leaked_daemon_check(r)
    assert check.status == "released"
    assert json.loads(check.detail) == {
        "pids": [],
        "excluded": [
            {"pid": 501, "comm": "gpg-agent", "starttime": 7000},
            {"pid": 502, "comm": "(sd-pam)", "starttime": 6000},
        ],
        "not_before": 12345,
    }
    assert probe.scan_not_before == [12345]
    assert ("by_exe", DAEMON_EXE) not in probe.calls

    plain = _fakes().FakeProbe(by_exe={DAEMON_EXE: [()]})
    r = _verify(_snap(), _spec(), plain)
    assert r.released is True
    assert plain.scan_not_before == [None]
    assert json.loads(_leaked_daemon_check(r).detail) == {"pids": [], "excluded": [], "not_before": None}


def test_verify_released_leaked_pid_with_exclusions_is_held():
    rc = _rc()
    scan = rc.ExeScan(pids=(77,), excluded=(rc.ExcludedProcess(501, "gpg-agent", 7000),))
    r = _verify(_snap(not_before=12345), _spec(), _fakes().FakeProbe(scan={DAEMON_EXE: [scan]}))
    check = _leaked_daemon_check(r)
    assert check.status == "held"
    detail = json.loads(check.detail)
    assert detail["pids"] == [77]
    assert detail["excluded"] == [{"pid": 501, "comm": "gpg-agent", "starttime": 7000}]


@pytest.mark.parametrize(
    ("not_before", "entry"),
    [
        (None, "valid"),
        (7000, "valid"),
        (6999, "valid"),
        (12345, SimpleNamespace(pid=0, comm="x", starttime=1)),
        (12345, SimpleNamespace(pid=True, comm="x", starttime=1)),
        (12345, SimpleNamespace(pid=501, comm=None, starttime=1)),
        (12345, SimpleNamespace(pid=501, comm="x", starttime=-1)),
        (12345, SimpleNamespace(pid=501, comm="x", starttime=True)),
        (12345, SimpleNamespace(pid=501, comm="x", starttime=1.5)),
        (12345, (501, "x", 1)),
    ],
    ids=[
        "no-not-before", "starttime-equal", "starttime-after", "pid-zero", "pid-bool", "comm-none",
        "starttime-negative", "starttime-bool", "starttime-float", "not-excluded-process",
    ],
)
def test_verify_released_rejects_inconsistent_exclusions(not_before: int | None, entry: Any):
    """probe 回報的排除項與快照的 not_before 不一致或格式錯誤時，不得當成已釋放。"""
    rc = _rc()
    if entry == "valid":
        entry = rc.ExcludedProcess(501, "gpg-agent", 7000)
    scan = rc.ExeScan(pids=(), excluded=(entry,))
    r = _verify(_snap(not_before=not_before), _spec(), _fakes().FakeProbe(scan={DAEMON_EXE: [scan]}))
    assert r.released is False
    assert _leaked_daemon_check(r).status == "unknown"


@pytest.mark.parametrize("value", [None, (77,), SimpleNamespace(pids=(), excluded=None)], ids=["none", "bare-tuple", "excluded-none"])
def test_verify_released_malformed_scan_is_unknown(value: Any):
    r = _verify(_snap(not_before=12345), _spec(), _fakes().FakeProbe(scan={DAEMON_EXE: [value]}))
    assert r.released is False
    assert _leaked_daemon_check(r).status == "unknown"


def test_snapshot_builders_store_not_before(tmp_path: Path):
    path = _endpoints_json(tmp_path, {"endpoints": [], "device_paths": [], "lock_paths": []})
    rc = _rc()
    assert rc.snapshot_from_endpoints(path, _spec(), match_paths=(DAEMON_EXE,)).not_before is None
    assert rc.snapshot_from_endpoints(path, _spec(), match_paths=(DAEMON_EXE,), not_before=777).not_before == 777
    assert rc.snapshot_from_endpoints(path, _spec(), match_paths=(DAEMON_EXE,), not_before=0).not_before == 0
    down = {"rc": 2, "stdout": SOCKET_ERROR_ENOENT + "\n", "stderr": ""}
    assert _capture(_runner(down), probe=_fakes().FakeProbe()).not_before is None
    assert _capture(_runner(down), probe=_fakes().FakeProbe(), not_before=777).not_before == 777


@pytest.mark.parametrize("not_before", [-1, True, 1.5, "100"], ids=["negative", "bool", "float", "str"])
def test_snapshot_builders_reject_invalid_not_before(tmp_path: Path, not_before: Any):
    path = _endpoints_json(tmp_path, {"endpoints": [], "device_paths": [], "lock_paths": []})
    _raises_unconfirmed(
        lambda: _rc().snapshot_from_endpoints(path, _spec(), match_paths=(DAEMON_EXE,), not_before=not_before),
        match="not_before",
    )
    down = {"rc": 2, "stdout": SOCKET_ERROR_ENOENT + "\n", "stderr": ""}
    _raises_unconfirmed(
        lambda: _capture(_runner(down), probe=_fakes().FakeProbe(), not_before=not_before),
        match="not_before",
    )


def test_boot_ticks_now_is_portable():
    """非 POSIX 或時鐘不可用時回 None，不拋例外；可用時回非負整數。"""
    value = _rc().boot_ticks_now()
    assert value is None or (isinstance(value, int) and not isinstance(value, bool) and value >= 0)


# ---------------------------------------------------------------- 短暫不明要再查（adapter 收尾掃描）


def _settle(probe: Any, clock: Any) -> Any:
    return _rc().settled_exe_scan(probe, (DAEMON_EXE,), not_before=123, clock=clock.now, sleep=clock.sleep)


@pytest.mark.parametrize(
    "unknown", [None, SimpleNamespace(pids=(), excluded=None)], ids=["none_then_ok", "malformed_then_ok"]
)
def test_scan_settles_after_transient_unknown(unknown: Any):
    ok = _rc().ExeScan(pids=(), excluded=())
    probe = _fakes().FakeProbe(scan={DAEMON_EXE: [unknown, unknown, ok]})
    clock = _fakes().FakeClock()
    started = clock.now()
    assert _settle(probe, clock) == ok
    assert probe.scan_not_before == [123, 123, 123]
    assert clock.now() - started == pytest.approx(0.4)


def test_scan_stays_unknown_after_budget():
    probe = _fakes().FakeProbe(scan={DAEMON_EXE: [None]})
    clock = _fakes().FakeClock()
    started = clock.now()
    assert _settle(probe, clock) is None
    # 第一次查詢後每 0.2 秒查一次，第 10 秒那次仍不明就停。
    assert len(probe.scan_not_before) == 51
    assert clock.now() - started == pytest.approx(10.0)


def test_scan_does_not_retry_when_leak_found():
    rc = _rc()
    leak = rc.ExeScan(pids=(77,), excluded=())
    probe = _fakes().FakeProbe(scan={DAEMON_EXE: [leak, rc.ExeScan(pids=(), excluded=())]})
    clock = _fakes().FakeClock()
    started = clock.now()
    assert _settle(probe, clock) == leak
    assert len(probe.scan_not_before) == 1
    assert clock.now() == started


# ---------------------------------------------------------------- 2026-12-23 裁決：排除執行中的 setuid 程式（映像檢查結果的傳遞與證據）

SETUID_UIDS = (1000, 0, 0, 0)


def _uid_switched(pid: int = 501, comm: str = "sudo", starttime: int = 9000, uids: Any = SETUID_UIDS) -> Any:
    rc = _rc()
    return rc.ExcludedProcess(pid, comm, starttime, uids=uids, reason=rc.EXCLUDE_UID_SWITCHED)


def test_pre_stop_snapshot_image_check_defaults_to_unconfirmed():
    """沒有傳映像檢查結果的快照等同未確認（情況表 R2）。"""
    assert _snap().image_checked is False
    assert _snap(image_checked=True).image_checked is True


def test_snapshot_builders_without_existing_images_do_not_confirm_image_check(tmp_path: Path):
    """映像不存在時無法確認沒有 setuid／capability：快照仍可建立（行為不變），但旗標為 False。"""
    path = _endpoints_json(tmp_path, {"endpoints": [], "device_paths": [], "lock_paths": []})
    rc = _rc()
    assert rc.snapshot_from_endpoints(path, _spec(), match_paths=(DAEMON_EXE,)).image_checked is False
    down = {"rc": 2, "stdout": SOCKET_ERROR_ENOENT + "\n", "stderr": ""}
    assert _capture(_runner(down), probe=_fakes().FakeProbe()).image_checked is False


@pytest.mark.parametrize("checked", [False, True])
def test_verify_released_passes_snapshot_image_check_to_scan(checked: bool):
    """A→B 釋放檢查：快照的映像檢查結果原樣交給 probe 的掃描。"""
    probe = _fakes().FakeProbe(by_exe={DAEMON_EXE: [()]})
    r = _verify(_snap(not_before=12345, image_checked=checked), _spec(), probe)
    assert r.released is True
    assert probe.scan_image_checked == [checked]


def test_verify_released_records_uid_switched_exclusion_evidence():
    """R1：被排除的 setuid 程序寫進釋放證據：pid、comm、starttime、四個 UID、理由；舊式排除的證據格式不變。"""
    rc = _rc()
    excluded = (rc.ExcludedProcess(502, "(sd-pam)", 6000), _uid_switched())
    probe = _fakes().FakeProbe(scan={DAEMON_EXE: [rc.ExeScan(pids=(), excluded=excluded)]})
    r = _verify(_snap(not_before=12345, image_checked=True), _spec(), probe)
    assert r.released is True
    check = _leaked_daemon_check(r)
    assert check.status == "released"
    assert json.loads(check.detail) == {
        "pids": [],
        "excluded": [
            {"pid": 502, "comm": "(sd-pam)", "starttime": 6000},
            {
                "pid": 501, "comm": "sudo", "starttime": 9000, "uids": [1000, 0, 0, 0],
                "reason": rc.EXCLUDE_UID_SWITCHED,
            },
        ],
        "not_before": 12345,
    }
    assert probe.scan_image_checked == [True]


def test_verify_released_uid_switched_exclusion_without_image_check_is_unknown():
    """R2：映像檢查沒做時，即使 probe 回報了排除項，驗證端也不接受。"""
    rc = _rc()
    probe = _fakes().FakeProbe(scan={DAEMON_EXE: [rc.ExeScan(pids=(), excluded=(_uid_switched(),))]})
    r = _verify(_snap(not_before=12345), _spec(), probe)
    assert r.released is False
    assert _leaked_daemon_check(r).status == "unknown"


def test_verify_released_uid_switched_exclusion_does_not_hide_leak():
    rc = _rc()
    scan = rc.ExeScan(pids=(77,), excluded=(_uid_switched(),))
    r = _verify(_snap(not_before=12345, image_checked=True), _spec(), _fakes().FakeProbe(scan={DAEMON_EXE: [scan]}))
    check = _leaked_daemon_check(r)
    assert check.status == "held"
    assert json.loads(check.detail)["pids"] == [77]


@pytest.mark.parametrize("not_before", [None, 0, 9000, 12345], ids=["none", "zero", "equal", "after"])
def test_validate_exe_scan_accepts_uid_switched_entry_started_after_run(not_before: int | None):
    """setuid 排除項是啟動於 not_before 之後的程序，驗證不得套用「須早於 not_before」的舊規則。"""
    rc = _rc()
    scan = rc.ExeScan(pids=(), excluded=(_uid_switched(),))
    assert rc.validate_exe_scan(scan, not_before=not_before, image_checked=True) == scan
    assert rc.validate_exe_scan(scan, not_before=not_before, image_checked=False) is None
    assert rc.validate_exe_scan(scan, not_before=not_before) is None


@pytest.mark.parametrize(
    "entry_kwargs",
    [
        dict(uids=None),
        dict(uids=(1000, 0, 0)),
        dict(uids=(1000, 0, 0, 0, 0)),
        dict(uids=[1000, 0, 0, 0]),
        dict(uids=(1000, 0, 0, True)),
        dict(uids=(1000, 0, 0, 1.5)),
        dict(uids=(1000, 0, 0, "0")),
        dict(uids=(1000, -1, 0, 0)),
        dict(uids=(1000, 1000, 0, 0)),
        dict(uids=(1000, 0, 1000, 0)),
        dict(uids=(1000, 0, 0, 1000)),
        dict(starttime=-1),
        dict(starttime=True),
        dict(pid=0),
        dict(comm=None),
        dict(reason="other"),
    ],
    ids=[
        "uids-none", "uids-short", "uids-long", "uids-list", "uids-bool", "uids-float", "uids-str", "uids-negative",
        "effective-equals-real", "saved-equals-real", "fs-equals-real", "starttime-negative", "starttime-bool",
        "pid-zero", "comm-none", "reason-unknown",
    ],
)
def test_validate_exe_scan_rejects_malformed_uid_switched_entry(entry_kwargs: dict[str, Any]):
    rc = _rc()
    fields: dict[str, Any] = dict(pid=501, comm="sudo", starttime=9000, uids=SETUID_UIDS, reason=rc.EXCLUDE_UID_SWITCHED)
    fields.update(entry_kwargs)
    scan = rc.ExeScan(pids=(), excluded=(rc.ExcludedProcess(**fields),))
    assert rc.validate_exe_scan(scan, not_before=12345, image_checked=True) is None


def test_validate_exe_scan_rejects_uids_on_started_before_run_entry():
    """舊式（啟動早於 not_before）排除項不帶 UID；帶了就是格式不符。"""
    rc = _rc()
    entry = rc.ExcludedProcess(501, "gpg-agent", 7000, uids=SETUID_UIDS)
    assert rc.validate_exe_scan(rc.ExeScan(pids=(), excluded=(entry,)), not_before=12345, image_checked=True) is None


@pytest.mark.parametrize("kwargs", [{}, {"image_checked": True}], ids=["default", "true"])
def test_settled_exe_scan_passes_image_check_to_each_scan(kwargs: dict[str, Any]):
    ok = _rc().ExeScan(pids=(), excluded=())
    probe = _fakes().FakeProbe(scan={DAEMON_EXE: [None, ok]})
    clock = _fakes().FakeClock()
    result = _rc().settled_exe_scan(
        probe, (DAEMON_EXE,), not_before=123, clock=clock.now, sleep=clock.sleep, **kwargs,
    )
    assert result == ok
    assert probe.scan_image_checked == [kwargs.get("image_checked", False)] * 2


def test_settled_exe_scan_accepts_uid_switched_exclusion_only_with_image_check():
    rc = _rc()
    scan = rc.ExeScan(pids=(), excluded=(_uid_switched(),))
    clock = _fakes().FakeClock()
    probe = _fakes().FakeProbe(scan={DAEMON_EXE: [scan]})
    assert rc.settled_exe_scan(
        probe, (DAEMON_EXE,), not_before=123, clock=clock.now, sleep=clock.sleep, image_checked=True,
    ) == scan
    clock = _fakes().FakeClock()
    probe = _fakes().FakeProbe(scan={DAEMON_EXE: [scan]})
    assert rc.settled_exe_scan(
        probe, (DAEMON_EXE,), not_before=123, clock=clock.now, sleep=clock.sleep,
    ) is None


def test_scan_by_exe_that_ignores_image_check_argument_fails_closed():
    """舊式 probe 不收 image_checked 引數時，呼叫失敗要當成不明，不得改成「沒有殘留」。"""

    class LegacyProbe(_BareProbe):
        def scan_by_exe(self, paths: Any, *, not_before: Any) -> Any:  # type: ignore[override]
            return _rc().ExeScan(pids=(), excluded=())

    r = _verify(_snap(not_before=12345, image_checked=True), _spec(), LegacyProbe())
    assert r.released is False
    assert _leaked_daemon_check(r).status == "unknown"


def test_excluded_audit_suffix_only_for_uid_switched_entries():
    """suite 稽核紀錄用：舊式排除項沒有後綴，setuid 排除項帶四個 UID 與理由。"""
    rc = _rc()
    assert rc.excluded_audit_suffix(rc.ExcludedProcess(501, "gpg-agent", 7000)) == ""
    assert rc.excluded_audit_suffix(_uid_switched()) == f" uids=1000,0,0,0 reason={rc.EXCLUDE_UID_SWITCHED}"
