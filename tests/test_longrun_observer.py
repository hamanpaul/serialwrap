"""唯讀長跑 observer 與 Windows 獨占探測的契約測試。"""

from __future__ import annotations

import json
from pathlib import Path
import threading
import importlib.util

import pytest


pytestmark = [pytest.mark.core_portable, pytest.mark.memory_only]


def _observer():
    import importlib

    return importlib.import_module("realhw.acceptance.observer")


@pytest.fixture(autouse=True)
def _no_process_enumeration(monkeypatch):
    """memory_only 契約：本模組不起子行程。

    `run_observer` 的第一筆樣本會經 `_ProcScan` 呼叫 `_all_serialwrapd_pids()`；原生 Windows 上該函式以
    wmic／powershell Get-CimInstance 起子行程（單次 0.5 s 以上），會讓 duration_s=0.3 的測試只取到 1 筆樣本。
    本模組驗的是唯讀呼叫、節流與紀錄形狀，不驗行程列舉，故以固定替身 [4242]（與 StubSwCli 的 daemon pid
    相同，即沒有其他 serialwrapd）取代。行程列舉的判定邏輯由 test_sample_* 與 test_procscan_* 以各自替身覆蓋。
    """
    monkeypatch.setattr(_observer(), "_all_serialwrapd_pids", lambda: [4242])


class StubSwCli:
    def __init__(self, *, fail_on_daemon_call: int | None = None):
        self.calls = []
        self.daemon_calls = 0
        self.fail_on_daemon_call = fail_on_daemon_call

    def run(self, *args):
        self.calls.append(tuple(args))
        if tuple(args) == ("daemon", "status"):
            self.daemon_calls += 1
            if self.daemon_calls == self.fail_on_daemon_call:
                raise RuntimeError("RPC timeout")
            # daemon status 的真實形狀：foreign_holders 為 dict，wal 健康度位於 wal.healthy
            return {"ok": True, "pid": 4242, "version": "0.3.2", "multi_open": False,
                    "foreign_holders": {}, "wal": {"healthy": True}}
        if tuple(args) == ("session", "list"):
            return {"ok": True, "sessions": [
                {"selector": "COM0", "state": "READY", "attached_real_path": "COM5", "bridge_generation": 3},
                {"selector": "COM1", "state": "READY", "attached_real_path": "COM6", "bridge_generation": 3},
            ]}
        raise AssertionError(f"observer 使用了非唯讀或未核准命令：{args!r}")


def _run(observer, sw, out: Path, *, interval_s: float = 0.05, duration_s: float | None = 0.3,
         stop=None, **kwargs):
    return observer.run_observer(sw, ["COM0", "COM1"], interval_s=interval_s, out=out,
                                 stop=stop if stop is not None else threading.Event(),
                                 duration_s=duration_s, **kwargs)


class _VirtualStop:
    """以虛擬時鐘等待的停止旗標：每次等待把時鐘往前推，等滿 ``rounds`` 次後停止。取樣次數因此固定，不受主機快慢影響。"""

    def __init__(self, observer, monkeypatch, *, rounds: int):
        self.now = 0.0
        self.waits = 0
        self.rounds = rounds
        monkeypatch.setattr(observer.time, "monotonic", lambda: self.now)

    def is_set(self):
        return self.waits >= self.rounds

    def wait(self, timeout):
        self.now += timeout
        self.waits += 1
        return self.is_set()


def _read_rows(path: Path):
    return [json.loads(line) for line in path.read_text(encoding="utf-8").splitlines() if line]


def _has_minimum_samples_in_window(samples: list[dict], *, started: float, window_s: float) -> bool:
    """取樣開始時間嚴格早於窗口終點的樣本至少須有四筆。"""
    deadline = started + window_s
    return sum(sample["t_mono"] < deadline for sample in samples) >= 4


def test_observer_readonly_calls(tmp_path):
    observer = _observer()
    sw = StubSwCli()
    _run(observer, sw, tmp_path / "observer.ndjson")
    assert set(sw.calls) == {("daemon", "status"), ("session", "list")}
    source = Path(observer.__file__).read_text(encoding="utf-8")
    assert "interactive-status" not in source


def test_observer_writes_samples(tmp_path, monkeypatch):
    observer = _observer()
    out = tmp_path / "observer.ndjson"
    now = [0.0]
    sample_window_s = 0.3
    started = now[0]

    class FakeStop:
        """以同一虛擬時鐘等待，完成第六次取樣後停止 observer。"""

        def __init__(self):
            self.waits = 0
            self.stopped = False

        def is_set(self):
            return self.stopped

        def wait(self, timeout):
            now[0] += timeout
            self.waits += 1
            if self.waits == 6:
                self.stopped = True
            return self.stopped

    stop = FakeStop()
    monkeypatch.setattr(observer.time, "monotonic", lambda: now[0])
    _run(observer, StubSwCli(), out, interval_s=0.05, duration_s=None, stop=stop)
    rows = _read_rows(out)
    samples = [row for row in rows if row.get("kind") == "sample"]
    assert _has_minimum_samples_in_window(samples, started=started, window_s=sample_window_s)
    assert len(samples) == 6
    assert stop.waits == 6
    # 邊界反例：`t_mono == 0.3` 等於窗口終點，不算在該 0.3 秒窗口內完成；原迴圈在 sample 前先檢查
    # `elapsed >= duration_s`，因此如果下次取樣剛好等於 deadline，必須當作「已過界」而不是「已內含」.
    boundary_samples = [{"t_mono": t} for t in (0.0, 0.05, 0.25, 0.30)]
    assert boundary_samples[3]["t_mono"] == started + sample_window_s
    assert not _has_minimum_samples_in_window(boundary_samples, started=started, window_s=sample_window_s)
    normal_samples = [{"t_mono": t} for t in (0.0, 0.06, 0.12, 0.18, 0.24, 0.3)]
    assert _has_minimum_samples_in_window(normal_samples, started=started, window_s=sample_window_s)
    assert all("wall_ts" in row and "pid" in row["daemon"] and "sessions" in row for row in samples)


def test_observer_survives_rpc_error(tmp_path, monkeypatch):
    observer = _observer()
    out = tmp_path / "observer.ndjson"
    _run(observer, StubSwCli(fail_on_daemon_call=2), out, duration_s=None,
         stop=_VirtualStop(observer, monkeypatch, rounds=6))
    samples = [row for row in _read_rows(out) if row.get("kind") == "sample"]
    assert [row["daemon"].get("ok") for row in samples] == [True, False, True, True, True, True]


def test_observer_header_supervision():
    observer = _observer()
    attestation = {"mode": "systemd-user", "auto_restart_disabled": True, "evidence": "Restart=no"}
    header = observer.header_record(supervision=attestation, platform="linux")
    assert header["kind"] == "header"
    assert header["supervision"] == attestation

    missing = observer.header_record(
        supervision={"mode": "unknown", "auto_restart_disabled": None, "evidence": ""}, platform="linux"
    )
    assert missing["supervision"]["auto_restart_disabled"] is None


def test_observer_windows_excl_probes(tmp_path, monkeypatch):
    observer = _observer()
    monkeypatch.setattr(observer.sys, "platform", "win32")
    sw = StubSwCli()
    calls = []

    def fake_probe(sw_arg, com, *, expected_device, **kwargs):
        calls.append((com, expected_device))
        return {"kind": "excl_probe", "com": com, "expected_device": expected_device,
                "wall_ts": "2026-10-15T00:00:00+00:00", "verdict": "exclusive"}

    monkeypatch.setattr(observer, "second_open_probe", fake_probe, raising=False)
    out = tmp_path / "observer.ndjson"
    _run(observer, sw, out, interval_s=0.05, duration_s=None,
         stop=_VirtualStop(observer, monkeypatch, rounds=6),
         excl_dir=tmp_path, excl_probe_interval_s=0.05)
    probes = _read_rows(tmp_path / "probes.ndjson")
    assert all(sum(row.get("com") == com and row.get("kind") == "excl_probe" for row in probes) >= 4
               for com in ("COM0", "COM1"))
    header = _read_rows(out)[0]
    assert header["device_binding"] == {"COM0": "COM5", "COM1": "COM6"}
    assert set(sw.calls) == {("daemon", "status"), ("session", "list")}
    assert set(calls) == {("COM0", "COM5"), ("COM1", "COM6")}


def test_observer_linux_no_excl_probes(tmp_path, monkeypatch):
    observer = _observer()
    monkeypatch.setattr(observer.sys, "platform", "linux")
    sw = StubSwCli()
    opened = []
    monkeypatch.setattr(observer, "second_open_probe", lambda *args, **kwargs: opened.append(args), raising=False)
    _run(observer, sw, tmp_path / "observer.ndjson", excl_dir=tmp_path, excl_probe_interval_s=0.05)
    assert not (tmp_path / "probes.ndjson").exists()
    assert opened == []


class _StaticSw:
    """回固定 daemon status 與 session list 的唯讀替身；`fail_status` 為 True 時 daemon status 拋例外。"""

    def __init__(self, *, status=None, fail_status: bool = False, fail_session: bool = False):
        self.status = status
        self.fail_status = fail_status
        self.fail_session = fail_session
        self.calls = []

    def run(self, *args):
        self.calls.append(tuple(args))
        if tuple(args) == ("daemon", "status"):
            if self.fail_status:
                raise RuntimeError("RPC timeout")
            return self.status
        if tuple(args) == ("session", "list"):
            if self.fail_session:
                raise RuntimeError("RPC timeout")
            return {"ok": True, "sessions": [{"selector": "COM0", "state": "READY", "attached_real_path": "COM5"}]}
        raise AssertionError(f"observer 使用了非唯讀或未核准命令：{args!r}")


def test_sample_derives_holder_unknown_and_wal_health(monkeypatch):
    observer = _observer()
    monkeypatch.setattr(observer, "_all_serialwrapd_pids", lambda: [])
    holders = {"COM5": {"device": "COM5", "holder_unknown": True}}
    sw = _StaticSw(status={"ok": True, "pid": 4242, "multi_open": False, "foreign_holders": holders,
                           "wal": {"healthy": True}})
    daemon = observer.sample(sw, ["COM0"], procscan=observer._ProcScan(period_s=0.0))["daemon"]
    assert daemon["ok"] is True and daemon["pid"] == 4242 and daemon["pid_alive"] is True
    assert daemon["holder_unknown"] is True
    assert daemon["wal_healthy"] is True
    assert daemon["foreign_holders"] == holders


def test_sample_rpc_failure_records_pid_alive_of_last_good_pid(monkeypatch):
    observer = _observer()
    monkeypatch.setattr(observer, "_all_serialwrapd_pids", lambda: [])
    monkeypatch.setattr(observer.procobs, "pid_alive", lambda pid: pid == 4242)
    procscan = observer._ProcScan(period_s=0.0)
    good = _StaticSw(status={"ok": True, "pid": 4242, "multi_open": False, "foreign_holders": {}})
    assert observer.sample(good, ["COM0"], procscan=procscan)["daemon"]["pid"] == 4242
    failed = observer.sample(_StaticSw(fail_status=True), ["COM0"], procscan=procscan)["daemon"]
    assert failed["ok"] is False and failed["pid"] is None
    assert failed["pid_alive"] is True


def test_procscan_excludes_own_daemon_when_rpc_fails(monkeypatch):
    """RPC 失敗時 pid 為 None；必須沿用最後一次成功的 pid 排除本 daemon，而非把它當成「其他」daemon。"""
    observer = _observer()
    monkeypatch.setattr(observer, "_all_serialwrapd_pids", lambda: [4242, 5555])
    procscan = observer._ProcScan(period_s=0.0)
    ok = _StaticSw(status={"ok": True, "pid": 4242, "multi_open": False, "foreign_holders": {}})
    first = observer.sample(ok, ["COM0"], procscan=procscan)
    assert first["procscan"]["other_serialwrapd"] == [5555]
    second = observer.sample(_StaticSw(fail_status=True), ["COM0"], procscan=procscan)
    assert second["daemon"]["pid"] is None
    assert second["procscan"]["other_serialwrapd"] == [5555]


def test_procscan_unknown_daemon_pid_is_not_claimed_empty(monkeypatch):
    """從未取得過 daemon pid 且有其他 serialwrapd 時，無法判定歸屬：other_serialwrapd 必須為 None。"""
    observer = _observer()
    monkeypatch.setattr(observer, "_all_serialwrapd_pids", lambda: [4242, 5555])
    row = observer.sample(_StaticSw(fail_status=True), ["COM0"], procscan=observer._ProcScan(period_s=0.0))
    assert row["procscan"]["other_serialwrapd"] is None


@pytest.mark.parametrize("tokens, expected", [
    (["serialwrapd", "--socket", "/run/x.sock"], True),
    (["/usr/bin/python3", "/opt/serialwrap/bin/serialwrapd", "--socket", "/run/x.sock"], True),
    (["python3", "serialwrapd.py", "daemon"], True),
    (["python3", "-m", "sw_core.daemon"], True),
    (["python3", "-m", "serialwrapd"], True),
    (["C:\\Program Files\\serialwrap\\serialwrapd.exe", "--tcp", "48700"], True),
    (["SERIALWRAPD.EXE"], True),
    (["grep", "serialwrapd"], False),
    (["python3", "-c", "-m sw_core.daemon"], False),
    (["python3", "-m", "pytest", "-q", "tests/test_serialwrapd.py"], False),
    (["sleep", "600"], False),
    ([], False),
])
def test_is_serialwrapd_argv_forms(tokens, expected):
    observer = _observer()
    assert observer.is_serialwrapd_argv(tokens) is expected


def test_observer_refuses_to_overwrite_nonempty_output(tmp_path):
    observer = _observer()
    out = tmp_path / "observer.ndjson"
    out.write_text('{"kind":"header"}\n', encoding="utf-8")
    with pytest.raises(FileExistsError):
        _run(observer, StubSwCli(), out)
    assert out.read_text(encoding="utf-8") == '{"kind":"header"}\n'


def test_observer_survives_probe_rpc_error(tmp_path, monkeypatch):
    observer = _observer()
    monkeypatch.setattr(observer.sys, "platform", "win32")
    calls = []

    def flaky_probe(sw_arg, com, *, expected_device, **kwargs):
        calls.append(com)
        if com == "COM0":
            raise RuntimeError("RPC timeout")
        return {"wall_ts": "2026-10-15T00:00:00+00:00", "verdict": "exclusive", "reason": None}

    monkeypatch.setattr(observer, "second_open_probe", flaky_probe, raising=False)
    out = tmp_path / "observer.ndjson"
    rc = _run(observer, StubSwCli(), out, interval_s=0.05, duration_s=0.3,
              excl_dir=tmp_path, excl_probe_interval_s=0.05)
    assert rc == 0
    probes = _read_rows(tmp_path / "probes.ndjson")
    failed = [row for row in probes if row.get("com") == "COM0"]
    assert failed
    assert all(row["verdict"] == "inconclusive" and row["reason"] == "rpc_error" for row in failed)
    samples = [row for row in _read_rows(out) if row.get("kind") == "sample"]
    assert samples  # 迴圈續跑即可；不對取樣次數做時序斷言（全套件併發下會抖動）
    assert "COM1" in calls


def test_observer_binding_rpc_error_does_not_abort(tmp_path):
    observer = _observer()
    sw = _StaticSw(status={"ok": True, "pid": 4242, "multi_open": False, "foreign_holders": {}}, fail_session=True)
    out = tmp_path / "observer.ndjson"
    assert _run(observer, sw, out) == 0
    header = _read_rows(out)[0]
    assert header["device_binding"] == {"COM0": None, "COM1": None}
    assert any(row.get("kind") == "sample" for row in _read_rows(out))


def _docker_runtime():
    path = Path(__file__).resolve().parents[1] / "scripts/docker/runtime.py"
    spec = importlib.util.spec_from_file_location("sw_docker_runtime", path)
    module = importlib.util.module_from_spec(spec)
    assert spec is not None and spec.loader is not None
    spec.loader.exec_module(module)
    return module


def _write_observer(path: Path, times: list[float]) -> None:
    rows = [{"kind": "header"}]
    rows.extend({
        "kind": "sample", "t_mono": stamp,
        "daemon": {"ok": True, "pid": 4242, "multi_open": False},
        "procscan": {"other_serialwrapd": []},
        "sessions": {"COM0": "READY", "COM1": "READY"},
    } for stamp in times)
    path.write_text("".join(json.dumps(row) + "\n" for row in rows), encoding="utf-8")


def test_docker_observer_rejects_short_span_and_insufficient_samples(tmp_path):
    runtime = _docker_runtime()
    path = tmp_path / "observer.ndjson"
    _write_observer(path, [0.0, 10.0])
    metrics, failures, _header = runtime.read_observer(path, hours=1, interval_s=10.0)
    assert metrics["observed_s"] == 10.0
    assert "observer_duration_insufficient" in failures
    assert "observer_sample_count_insufficient" in failures


def test_docker_observer_rejects_large_gap_and_non_monotonic_timestamps(tmp_path):
    runtime = _docker_runtime()
    path = tmp_path / "observer.ndjson"
    _write_observer(path, [0.0, 31.0, 30.0])
    _metrics, failures, _header = runtime.read_observer(path, hours=0, interval_s=10.0)
    assert "observer_timestamps_not_monotonic" in failures
    assert "observer_gap_exceeded" in failures


def test_observer_windows_probe_wakeup_does_not_skip_scheduled_sample(tmp_path, monkeypatch):
    """Windows 獨占探測提早喚醒時不得多取一筆、再把下一筆往後推一個週期。

    2026-11-19 Windows 長跑基線實測：每 300 s 出現「0.5 s＋19.5 s」一組間隔，19.5 s 只比
    gate 的 max_observation_gap_factor（2.0 × 10 s）少 0.5 s；任何一次 Windows 端停頓就會讓
    observation_gaps 判 INSUFFICIENT_EVIDENCE。取樣要維持固定週期，探測自走自己的週期。
    """
    observer = _observer()
    now = [0.0]
    calls = [0]
    sample_times: list[float] = []

    class FakeStop:
        def is_set(self):
            return now[0] >= 3100.0

        def wait(self, timeout):
            # 計時器喚醒有逐次不同的小延遲（Windows 計時粒度）；探測期限因此不會剛好落在取樣格點上。
            calls[0] += 1
            now[0] += timeout + ((calls[0] * 7919) % 13) / 1000.0
            return False

    def fake_sample(_sw, _boards, *, procscan):
        sample_times.append(now[0])
        now[0] += 0.5  # Windows 取樣（RPC＋行程掃描）實測約 0.5 s
        return {"t_mono": now[0], "daemon": {}, "sessions": {}, "procscan": {}}

    def fake_probe(_sw, com, *, expected_device, **_kwargs):
        now[0] += 0.8
        return {"wall_ts": "2026-11-19T00:00:00+00:00", "expected_device": expected_device,
                "verdict": "exclusive"}

    monkeypatch.setattr(observer.sys, "platform", "win32")
    monkeypatch.setattr(observer, "sample", fake_sample)
    monkeypatch.setattr(observer, "second_open_probe", fake_probe)
    monkeypatch.setattr(observer.time, "monotonic", lambda: now[0])

    assert observer.run_observer(
        StubSwCli(), ["COM0"], interval_s=10.0, out=tmp_path / "observer.ndjson",
        stop=FakeStop(), duration_s=None, excl_dir=tmp_path, excl_probe_interval_s=300.0,
    ) == 0
    gaps = [b - a for a, b in zip(sample_times, sample_times[1:])]
    probes = _read_rows(tmp_path / "probes.ndjson")
    assert len(probes) >= 10, probes
    # 探測與取樣錯開時，取樣最多被探測耗時延後；不得出現接近兩個週期的缺口，也不得多出提早的額外樣本。
    assert max(gaps) <= 10.0 + 0.8 + 0.5 + 0.02, gaps
    assert min(gaps) >= 10.0 - 0.8 - 0.5 - 0.02, gaps
