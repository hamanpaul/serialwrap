"""T6-2 L2／L3 接線 PR D2：runner 接線（T6-2 L2／L3 接線設計 §3.4 的 D-5～D-21、D-23）。

函式名與參數 id 照設計的情況表。設計沒有給名字或格式的部分，以本檔為準：

- RN-1 的接點由 ``ab_runner._call_dependency``（以全域名稱呼叫）包裝，接點名照 RN-1。
- runner 以模組屬性呼叫 ``bench_guard.check``、``side_daemon.activate``／``deactivate``／``listener``、
  ``side_resources.survey``、``suites.run_side``。
- 報告鍵：頂層 ``bench_lock{path, device, inode, acquired_at, released_at}``；每側
  ``activation{ownership{pid, starttime, image}}``、
  ``deactivation{row, listener, listener_pid, rc, problems, waited, waited_s}``、
  ``resources``（``side_resources.Survey.document()`` 加 ``run_dir_retained``）。
- D-21 的參數 id：``activate``／``deactivate`` 對 ``before``（進入前）／``calling``（呼叫中）／``after``（返回後）。

外部相依全是 ``fakes_hardware`` 的替身；第一支測試在現有程式上就通過，用來確認替身本身沒有寫錯。
"""

from __future__ import annotations

import ast
import builtins
import contextlib
import dataclasses
import fcntl
import inspect
import io
import json
import os
import re
import shutil
import stat
import subprocess
import sys
import tempfile
from pathlib import Path
from typing import Any, Callable, Iterator

import pytest

import fakes_disposition as fd
import fakes_hardware as fh
import fakes_suites as fs
import fakes_suites_l23 as f23
import stage3_fakes as fakes
from tools.stage3 import ab_manifest, ab_runner, dut_state, release_check, side_daemon, side_resources, suites

pytestmark = [pytest.mark.posix_only]

# 參數 id 與說明含 "tmux" 字樣；本檔只用替身，從不啟動 tmux。
RESOURCE_AUDIT_WAIVERS = {"interactive_desktop": "tmux 只出現在參數 id 與替身回應，從不啟動 tmux"}


@pytest.fixture(autouse=True)
def _yaml_parse_cache() -> Iterator[None]:
    """相同內容的 YAML 只解析一次（純測試加速，語意見 ``fakes_suites.yaml_parse_cache``）。"""
    with fs.yaml_parse_cache():
        yield


@pytest.fixture
def make_rig(tmp_path: Path, monkeypatch: pytest.MonkeyPatch):
    """回傳建立 ``fakes_hardware.Rig`` 的工廠；測試結束時收掉短目錄與自己開的 socket。"""
    built: list[fh.Rig] = []

    def make(**kwargs: Any) -> fh.Rig:
        rig = fh.Rig(tmp_path / f"rig{len(built)}", monkeypatch, **kwargs)
        built.append(rig)
        return rig

    yield make
    for rig in built:
        rig.close()


# ---------------------------------------------------------------- 替身自我核對（現在就要通過）


@pytest.mark.memory_only
@pytest.mark.parametrize("layer", ["l2", "l3"], ids=["l2", "l3"])
def test_fakes_drive_existing_modules_to_pass(make_rig, layer: str) -> None:
    """依設計 §2.1 的順序直接呼叫**現有**模組，兩側都到 PASS：之後的紅燈不是替身寫錯。"""
    from tools.stage3 import bench_guard, l23_compare, side_resources
    from tools.stage3.ab_manifest import render_argv

    rig = make_rig(layer=layer)
    m, endpoint = rig.m, rig.endpoint
    report_dirs: dict[str, Path] = {}

    with rig.tripwires():
        for side in m.sides:
            not_before = release_check.boot_ticks_now()
            out = rig.root / "chain" / f"r1-{side.label}"
            out.mkdir(parents=True)
            inst = dut_state.fresh_instance(m, side, round=1, base_dir=out, base_env=dict(os.environ))
            env = dict(inst.env)
            clearance = bench_guard.check(
                layer, endpoint=endpoint, device_paths=list(m.release.device_paths),
                boards=rig.template_boards(), cross_os_probe_argv=rig.template_value("cross_os_probe_argv", []),
                usbipd_exe=rig.template_value("usbipd_exe", None), probe=rig.probe, run=rig.runner)
            assert clearance is not None

            values = {"cli_exe": str(side.cli_exe), "endpoint": endpoint}
            owned = side_daemon.activate(
                render_argv(side.activate_argv, values), env=env, endpoint=endpoint, not_before=not_before,
                listener=lambda ep, *, not_before: side_daemon.listener(
                    ep, manifest=m, bundle_root=side.bundle_dir, not_before=not_before),
                run=rig.runner)
            assert owned.pid == fh.PIDS[side.label]

            record: dict[str, Any] = {}
            assert dut_state.verify_clean(m, inst, side, run=rig.runner, clock=rig.clock.now,
                                          sleep=rig.clock.sleep, dut_clean=record) == [], record
            assert (record["stopped_at"], record["reset_rc"], record["reset_timed_out"], record["budget_s"]) == (
                None, 0, False, 420), record                              # 四段都過了才不記停在哪
            assert set(record["seconds"]) == {"binding", "reset", "ready", "fingerprint"}

            # 引擎要帶 bench 鎖的描述子；這裡還沒有 runner 上鎖，不驗 pass_fds。
            suite = suites.run_side(m, side, inst, run=rig.runner, spawn=rig.runner.spawn, now=rig.clock.iso,
                                    probe=rig.probe, not_before=not_before, clock=rig.clock.now)
            assert suite.status == "PASS", suite.notes
            assert suites.verify_run_identity(m, side, suite, expected_trees=fs.expected_trees(side)) == [], suite.identity
            report_dirs[side.label.lower()] = suite.report_dir

            match_paths = suites.release_match_paths(m, side)
            snapshot = release_check.capture_pre_stop(
                side.cli_exe, env, m.release, daemon_exe=side.daemon_exe, entry_scripts=match_paths,
                endpoint=endpoint, run=rig.runner, probe=rig.probe, clock=rig.clock.now, not_before=not_before)
            stopped = side_daemon.deactivate(
                side_daemon.STARTED, argv=render_argv(side.deactivate_argv, values), env=env, endpoint=endpoint,
                not_before=not_before,
                listener=lambda ep, *, not_before: side_daemon.listener(
                    ep, manifest=m, bundle_root=side.bundle_dir, not_before=not_before),
                probe=rig.probe, match_paths=match_paths, run=rig.runner, clock=rig.clock.now,
                sleep=rig.clock.sleep)
            assert (stopped.row, stopped.listener, stopped.rc, stopped.problems) == (2, "ours", 0, ()), stopped
            released = release_check.verify_released(snapshot, m.release, probe=rig.probe, clock=rig.clock.now,
                                                     sleep=rig.clock.sleep)
            assert released.released, released

            survey = side_resources.survey(
                env["SW_STAGE3_RESOURCE_TAG"], not_before=not_before, containers=layer == "l3", run=rig.runner,
                tmux_sockets=(), report_roots=(rig.home / "b-log" / "regression-reports",))
            document = survey.document()
            assert document["problems"] == [] and document["processes"] == [], document
            assert dut_state.cleanup_instance(inst) == []

        compared = l23_compare.compare_cases(
            report_dirs["a"], report_dirs["b"], required_case_ids=set(m.case_ids), frozen_manifest=m,
            frozen_cases=suites._read_case_rows(m), registered_case_changes={}, now=rig.clock.iso())
        assert compared["verdict"] == "PASS", compared

    rig.clean()
    assert rig.count("start") == 2 and rig.count("stop") == 2
    assert [call["side"] for call in rig.guard_calls] == ["A", "B"]
    # D-8 期望的替身呼叫順序，用現有模組就走得出來
    assert _collapsed(rig) == [(step, label) for label in ("A", "B") for step in _SIDE_EFFECTS]


@pytest.mark.process_rpc
def test_fakes_show_refusals_and_leftovers_to_existing_modules(make_rig) -> None:
    """D-6、D-10、D-23 的前提：替身擺出的狀況，現有模組確實看得到、回傳形狀如斷言所寫。"""
    from tools.stage3 import bench_guard, side_resources
    from tools.stage3.reason_codes import HarnessError

    rig = make_rig(layer="l3")
    tag = "0123456789abcdef"

    def guard() -> Any:
        return bench_guard.check(
            "l3", endpoint=rig.endpoint, device_paths=list(rig.m.release.device_paths), boards=rig.template_boards(),
            cross_os_probe_argv=rig.template_value("cross_os_probe_argv"),
            usbipd_exe=rig.template_value("usbipd_exe"), probe=rig.probe, run=rig.runner)

    reports = rig.root / "reports"
    tp_dir = reports / f"tp-261219-000001-{tag}"
    tp_dir.mkdir(parents=True)
    (tp_dir / "creds.env").write_text("PASSWORD=x\n", encoding="utf-8")
    socket_path = rig.short / "tmux.sock"
    rig.listen_unix(socket_path)
    rig.add_resource_process(tag)
    rig.hooks["tmux_sessions"] = lambda side, argv, env: fh.cmd(0, "sw-left\n")
    rig.hooks["docker_ps"] = lambda side, argv, env: fh.cmd(0, f"c0ffee\tsw-remote-{tag}\n")

    def survey() -> dict[str, Any]:
        return side_resources.survey(tag, not_before=rig.ticks - 1, containers=True, run=rig.runner,
                                     tmux_sockets=(socket_path,), report_roots=(reports,)).document()

    with rig.tripwires():
        document = survey()
        (process,) = document["processes"]
        assert (process["pid"], process["exe"]) == (fh.RESIDUE_PID, "/nonexistent/serialwrapd"), process
        assert process["starttime"] > 0
        (server,) = document["tmux"]
        assert (server["socket"], server["pid"], server["sessions"]) == (str(socket_path), os.getpid(), ["sw-left"])
        assert document["containers"] == [{"id": "c0ffee", "name": f"sw-remote-{tag}"}]
        assert document["credentials"] == [str(tp_dir / "creds.env")]

        shutil.rmtree(rig.resource_proc / str(fh.RESIDUE_PID))
        rig.add_resource_process(tag, readable=False)
        assert survey()["problems"], "讀不到環境的行程必須算查不清楚"

        rig.runner.systemd[("user", "is-enabled")] = (0, "enabled\n")
        with pytest.raises(HarnessError) as refused:
            guard()
        assert refused.value.code == "HARNESS_FAILURE_RETENTION_UNVERIFIED"
        del rig.runner.systemd[("user", "is-enabled")]
        rig.runner.systemd.update(f23.SYSTEMD_ABSENT)

        rig.add_guard_process(4321, ["/usr/bin/python3", "/usr/local/bin/testpilot", "run", "other"], "python3")
        with pytest.raises(HarnessError, match="another testpilot run is in progress"):
            guard()
    rig.clean()


# ---------------------------------------------------------------- 共用斷言


def _trace(report: dict[str, Any]) -> str:
    events = [(e["point"], e["side"], e["verdict"], e["reason_code"]) for e in report["events"] if e["verdict"]]
    return f"verdict={report['verdict']} reason={report['reason_code']} events={events} notes={fh.all_notes(report)}"


def _verdict(report: dict[str, Any], verdict: str, reason: str | None = None) -> None:
    assert report["verdict"] == verdict, _trace(report)
    if reason is not None:
        assert report["reason_code"] == reason, _trace(report)


def _infra(report: dict[str, Any], point: str, *, reason: str = "HARNESS_SUITE_INFRA_ERROR",
           side: str | None = None) -> None:
    """``point``（含同名前綴的衍生接點）有 INFRA_ERROR，而且原因碼一致。"""
    found = [event for event in report["events"]
             if event["point"].startswith(point) and event["verdict"] == "INFRA_ERROR"
             and (side is None or event["side"] == side)]
    assert found, f"沒有 {point} 的 INFRA_ERROR：{_trace(report)}"
    assert {event["reason_code"] for event in found} == {reason}, found


def _noted(report: dict[str, Any], text: str) -> None:
    notes = fh.all_notes(report)
    assert any(text in note for note in notes), notes


def _interrupt_at(monkeypatch: pytest.MonkeyPatch, point: str, moment: str,
                  on_hit: Callable[[], None] = lambda: None) -> None:
    """第一次經過接點 ``point`` 時送一個 ``KeyboardInterrupt``。

    ``before``：被依賴者呼叫之前；``after``：``_call_dependency`` 返回之後。
    """
    real = ab_runner._call_dependency
    fired: list[str] = []

    def wrapper(state: Any, name: str, function: Any, *args: Any, **kwargs: Any) -> Any:
        if name != point or fired:
            return real(state, name, function, *args, **kwargs)
        fired.append(name)
        if moment == "after":
            real(state, name, function, *args, **kwargs)
        on_hit()
        raise KeyboardInterrupt

    monkeypatch.setattr(ab_runner, "_call_dependency", wrapper)


def _interrupt(*_args: Any) -> None:
    raise KeyboardInterrupt


def _run_interrupted(rig: fh.Rig) -> dict[str, Any]:
    with pytest.raises(KeyboardInterrupt):
        rig.run()
    rig.clean()
    return rig.report()


# ---------------------------------------------------------------- D-5：GT-1、GT-2


def _set(key: str, value: Any) -> Callable[[dict[str, Any]], None]:
    def edit(document: dict[str, Any]) -> None:
        document[key] = value

    return edit


def _rename_board(document: dict[str, Any]) -> None:
    document["boards"][1]["com"] = "COM5"


def _forbid_destructive(document: dict[str, Any]) -> None:
    document.update(allow_destructive=False, authorized_boards=[])


_GT1, _GT2 = "run.hardware_gate", "run.hardware_precheck"
# 格名 → (層, Rig 參數, 接點, note 必含的字串)
_GATE_CELLS: dict[str, tuple[str, dict[str, Any], str, str]] = {
    "windows": ("l2", {}, _GT1, "hardware layer not delivered on windows (5B-4)"),
    "el2": ("l2", {"overrides": {"execution_location": "EL-2"}}, _GT1, "hardware layer supports EL-1 only"),
    "no_context": ("l2", {}, _GT1, "run context unavailable"),
    "no_reset": ("l2", {"overrides": {"dut.reset_argv": []}}, _GT1, "dut reset not configured"),
    "no_fingerprint": ("l2", {"overrides": {"dut.fingerprint_argv": []}}, _GT1, "dut fingerprint not configured"),
    "l2_boards": ("l2", {"template": _rename_board}, _GT2, "testbed boards differ from dut boards"),
    "l2_destructive": ("l2", {"template": _forbid_destructive}, _GT2, "testbed forbids them"),
    "board_map": ("l2", {"template_serials": {"COM1": "SN9999"}}, _GT2, "board"),
    "lock_path": ("l2", {"template": _set("bench_lock_path", "~/other/bench.lock")}, _GT2, "bench lock"),
    "win_exe": ("l3", {"template": _set("win_serialwrap_exe", "/nonexistent/serialwrap.exe")}, _GT2,
                "realhw config win_serialwrap_exe is not empty"),
    "no_cross_os": ("l3", {"template": _set("cross_os_probe_argv", [])}, _GT2, "cross"),
    "l3_longrun": ("l3", {"overrides": {"suite.tier": "p0,p1,remote,longrun"}}, _GT2, "longrun"),
    "l3_tier": ("l3", {"overrides": {"suite.tier": "p0,p9"}}, _GT2, "unknown realhw tier"),
    "l3_uart_fake": ("l3", {"template": _set("uart_kind", "fake")}, _GT2, "realhw config uart_kind is not native"),
}


@pytest.mark.memory_only
@pytest.mark.parametrize("cell", list(_GATE_CELLS), ids=list(_GATE_CELLS))
def test_hardware_gates_before_lock(make_rig, monkeypatch: pytest.MonkeyPatch, cell: str) -> None:
    """D-5：manifest 或模板不合 → 只有 git 命令、鎖沒被取得、INFRA。"""
    layer, options, point, note = _GATE_CELLS[cell]
    rig = make_rig(layer=layer, **options)
    if cell == "windows":
        path, _manifest = f23.l23_manifest(rig.root / "winrepo", layer="l2", platform="windows")
        rig.manifest, rig.repo = path, rig.root / "winrepo"
    if cell == "no_context":
        # loader 的 schema 本來就不收 null；這一列只能在載入後拿掉。
        real_load = ab_manifest.load_manifest

        def without_context(*args: Any, **kwargs: Any) -> Any:
            return dataclasses.replace(real_load(*args, **kwargs), candidate_context=None,
                                       candidate_context_doc=None, candidate_context_loaded_sha256=None)

        monkeypatch.setattr(ab_manifest, "load_manifest", without_context)

    report = rig.run_report()

    _verdict(report, "INFRA_ERROR", "HARNESS_SUITE_INFRA_ERROR")
    _infra(report, point)
    _noted(report, note)
    assert {call["kind"] for call in rig.runner.calls} <= {"git"}
    assert not rig.lock_path.exists() and not (rig.home / "other").exists()
    assert fh.events(report, "run.bench_lock") == []
    assert rig.instances == {} and rig.guard_calls == [] and rig.probe.calls == []
    if point == _GT1:
        assert rig.runner.calls == [] and rig.identity_calls == []       # GT-1 只看 manifest
    else:
        frozen = fh.events(report, "run.verify_frozen")                  # GT-2 在凍結核對通過之後
        assert frozen and all(event["verdict"] != "INFRA_ERROR" for event in frozen), _trace(report)


# ---------------------------------------------------------------- D-6：起 daemon 前後的拒絕


_HOLD_LOCK = (
    "import fcntl, os, sys\n"
    "fd = os.open(sys.argv[1], os.O_RDWR | os.O_CREAT, 0o600)\n"
    "fcntl.flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)\n"
    "sys.stdout.write('ready\\n')\n"
    "sys.stdout.flush()\n"
    "sys.stdin.read()\n"
)


@contextlib.contextmanager
def _lock_holder(path: Path) -> Iterator[None]:
    """另一個行程持有 bench 鎖；確認它上鎖後才返回，離開時一定收掉。"""
    process = subprocess.Popen([sys.executable, "-I", "-B", "-c", _HOLD_LOCK, str(path)],
                               stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True)
    try:
        assert process.stdout is not None and process.stdout.readline() == "ready\n"
        yield
    finally:
        try:
            process.communicate(timeout=30)
        except subprocess.TimeoutExpired:
            process.kill()
            process.communicate()


@pytest.mark.process_rpc
@pytest.mark.parametrize("cell", ["lock_held", "bench_guard", "activate_failed"],
                         ids=["lock_held", "bench_guard", "activate_failed"])
def test_refused_start_touches_nothing(make_rig, cell: str) -> None:
    """D-6（LK-1、BG、AC-1）：拒絕之後沒有 reset、沒有引擎、沒有 B；前兩者連 start 都沒有。"""
    rig = make_rig()
    if cell == "bench_guard":
        rig.add_guard_process(4321, ["/usr/bin/python3", "/usr/local/bin/testpilot", "run", "other"], "python3")
    if cell == "activate_failed":
        rig.hooks["start"] = lambda side, argv, env: fh.json_cmd(
            {"ok": False, "error_code": "DAEMON_ALREADY_RUNNING_ELSEWHERE"}, rc=1)

    with _lock_holder(rig.lock_path) if cell == "lock_held" else contextlib.nullcontext():
        report = rig.run_report()

    assert rig.count("reset") == 0 and rig.count("engine") == 0, rig.log
    assert ("B", 1) not in rig.instances and rig.count("start", "B") == 0
    assert rig.count("start") == (1 if cell == "activate_failed" else 0), rig.log
    _verdict(report, "INFRA_ERROR", "HARNESS_SUITE_INFRA_ERROR")
    assert not rig.lock_held()
    if cell == "lock_held":
        _infra(report, "run.bench_lock")
        _noted(report, "bench lock held by another process")
        assert rig.instances == {} and rig.guard_calls == []
    elif cell == "bench_guard":
        # 守門與起停的失敗說明在 HarnessError.detail，報告不得寫入（2026-12-03 裁決），這裡只核對接點。
        _infra(report, "side.bench_guard", side="A")
        assert [call["side"] for call in rig.guard_calls] == ["A"]
        assert ("guard", "A", 1, True) in rig.lock_checks               # 守門時已持有 bench 鎖
    else:
        _infra(report, "side.activate", side="A")
        assert rig.count("stop") == 0
        assert fh.side_row(report, "A")["deactivation"]["row"] == 7      # 起失敗、沒人監聽、沒有行程


# ---------------------------------------------------------------- D-7：bench 鎖持有到最後一次釋放


_LOCK_POINTS = {
    "between_sides": [("survey", "A", 1, True), ("instance", "B", 1, True)],
    "between_rounds": [("survey", "B", 1, True), ("instance", "B", 2, True)],
    "deactivate_pending": [("stop", "A", 1, True)],
    "interrupted": [("stop", "A", 1, True)],
}


@pytest.mark.memory_only
@pytest.mark.parametrize("cell", list(_LOCK_POINTS), ids=list(_LOCK_POINTS))
def test_bench_lock_held_until_last_release(make_rig, monkeypatch: pytest.MonkeyPatch, cell: str) -> None:
    """D-7（LK-2）：各時刻由另一個描述子試鎖都鎖不到；``run_ab`` 返回後鎖得到。"""
    rig = make_rig(overrides={"reverify.enabled": True} if cell == "between_rounds" else None)
    pending: list[bool] = []
    if cell == "deactivate_pending":
        # 停止段在進入前被打斷，收尾留到共同出口補做：補做時仍要持有鎖。
        _interrupt_at(monkeypatch, "side.deactivate", "before", lambda: pending.append(rig.daemon.alive))
    if cell == "interrupted":
        rig.hooks["engine"] = _interrupt

    if cell in {"deactivate_pending", "interrupted"}:
        report = _run_interrupted(rig)
    else:
        report = rig.run_report()

    unheld = [entry for entry in rig.lock_checks if not entry[3]]
    assert rig.lock_checks and not unheld, f"沒有持有 bench 鎖的時刻：{unheld}；{_trace(report)}"
    for expected in _LOCK_POINTS[cell]:
        assert expected in rig.lock_checks, (expected, rig.lock_checks, _trace(report))
    if cell == "deactivate_pending":
        assert pending == [True] and not rig.daemon.alive
    assert not rig.lock_held()
    assert len(fh.events(report, "run.bench_lock")) == 1
    released = fh.events(report, "run.bench_lock_release")
    assert len(released) == 1
    assert released[0]["seq"] > max(event["seq"] for event in report["events"] if event["side"] is not None)


# ---------------------------------------------------------------- D-8：硬體層的順序


_SIDE_POINTS = ("side.fresh_instance", "side.bench_guard", "side.activate", "side.verify_clean", "side.suite",
                "side.snapshot", "side.deactivate", "side.verify_released", "side.resources", "side.cleanup")
_SIDE_EFFECTS = ["instance", "guard", "start", "session", "reset", "session", "fingerprint", "engine", "status",
                 "stop", "survey"]


def _collapsed(rig: fh.Rig) -> list[tuple[str, str | None]]:
    """替身呼叫紀錄去掉相鄰重複（輪詢、多次引擎呼叫只算一段）。"""
    steps: list[tuple[str, str | None]] = []
    for what, side, _round in rig.log:
        if not steps or steps[-1] != (what, side):
            steps.append((what, side))
    return steps


@pytest.mark.memory_only
@pytest.mark.parametrize("layer", ["l2", "l3"], ids=["l2", "l3"])
def test_hardware_side_order(make_rig, layer: str) -> None:
    """D-8（RN-1、§2.1）：順序同設計、A 全部完成才有 B、PASS。同時核對裁決第 3、5 項與 LK-3。"""
    rig = make_rig(layer=layer)
    report = rig.run_report()

    _verdict(report, "PASS")
    assert _collapsed(rig) == [(step, label) for label in ("A", "B") for step in _SIDE_EFFECTS]

    points = [(event["point"], event["side"]) for event in report["events"]]
    wanted = [("run.verify_frozen", None), ("run.hardware_precheck", None), ("run.bench_lock", None),
              *((point, label) for label in ("A", "B") for point in _SIDE_POINTS),
              ("round.compare_cases", None), ("run.bench_lock_release", None)]
    missing = [item for item in wanted if item not in points]
    assert not missing, f"缺少接點：{missing}"
    order = [points.index(item) for item in wanted]
    assert order == sorted(order), list(zip(wanted, order))
    assert max(i for i, (_p, s) in enumerate(points) if s == "A") < min(i for i, (_p, s) in enumerate(points)
                                                                          if s == "B")

    # 守門與清點拿到的是凍結模板與本側實例的值
    assert [call["side"] for call in rig.guard_calls] == ["A", "B"]
    for call in rig.guard_calls:
        assert (call["layer"], call["endpoint"]) == (layer, rig.endpoint)
        assert call["device_paths"] == list(rig.m.release.device_paths)
        assert [board["serial"] for board in call["boards"]] == [board["serial"] for board in fh.BOARDS]
        if layer == "l3":
            assert call["cross_os_probe_argv"] == list(fh.CROSS_OS_ARGV) and call["usbipd_exe"] == fh.USBIPD_EXE
    for label, call in zip("AB", rig.survey_calls, strict=True):
        assert call["tag"] == rig.instances[(label, 1)].env["SW_STAGE3_RESOURCE_TAG"]
        assert call["containers"] is (layer == "l3")
        assert str(rig.run_dir(label) / "tmux.sock") in call["tmux_sockets"]
        if layer == "l2":
            assert str(rig.home / "b-log" / "regression-reports") in call["report_roots"]

    # 裁決第 3 項：not_before 是本側送出 daemon start 之前的時刻，不是整場的起點
    not_before = {label: {c["not_before"] for c in rig.listener_calls if c["side"] == label} for label in "AB"}
    assert all(len(values) == 1 for values in not_before.values()), rig.listener_calls
    (a_start,), (b_start,) = not_before["A"], not_before["B"]
    assert a_start <= rig.starttimes[("A", 1)] < b_start <= rig.starttimes[("B", 1)]
    assert a_start in rig.boot_ticks and b_start in rig.boot_ticks
    assert [call["not_before"] for call in rig.survey_calls] == [a_start, b_start]

    # LK-3：只有引擎呼叫帶 bench 鎖的描述子
    engine_calls = [call for call in rig.runner.calls if call["kind"] in {"testpilot", "realhw"}]
    assert engine_calls and rig.engine_lock_fds and all(rig.engine_lock_fds)
    for call in engine_calls:
        assert call["options"].get("pass_fds") == (int(call["env"]["SW_STAGE3_BENCH_LOCK_FD"]),), call["options"]
    assert all(not call.get("options", {}).get("pass_fds") for call in rig.runner.calls
               if call["kind"] not in {"testpilot", "realhw"})

    # 裁決第 5 項：endpoint 上層目錄由 runner 建立時是 0700
    assert stat.S_IMODE(os.stat(Path(rig.endpoint).parent).st_mode) == 0o700
    assert not rig.daemon.alive


# ---------------------------------------------------------------- D-9、D-10


@pytest.mark.memory_only
def test_dut_not_clean_aborts_before_suite(make_rig) -> None:
    """D-9（DT-3）：有板子停在 ATTACHED → ``HARNESS_DUT_NOT_CLEAN``，沒有引擎，A 有 stop。"""
    rig = make_rig()
    rig.session_states["COM1"] = "ATTACHED"

    report = rig.run_report()

    _verdict(report, "INFRA_ERROR", "HARNESS_DUT_NOT_CLEAN")
    _infra(report, "side.verify_clean", reason="HARNESS_DUT_NOT_CLEAN", side="A")
    assert rig.count("engine") == 0
    assert rig.count("start", "A") == 1 and rig.count("stop", "A") == 1
    assert not rig.daemon.alive
    row = fh.side_row(report, "A")
    assert "board not READY: COM1" in row["dut_clean_violations"]
    assert row["dut_clean"]["stopped_at"] == "ready"


@pytest.mark.memory_only
@pytest.mark.parametrize("cell", ["before_start", "appears_later"], ids=["before_start", "appears_later"])
def test_l3_supervisor_present_refused(make_rig, cell: str) -> None:
    """D-10（BG-3、EN-1）：L3 有監管 unit 一律 ``HARNESS_FAILURE_RETENTION_UNVERIFIED``。"""
    rig = make_rig(layer="l3")

    def present() -> None:
        rig.runner.systemd[("user", "is-enabled")] = (0, "enabled\n")

    if cell == "before_start":
        present()
    else:
        rig.hooks["start"] = lambda side, argv, env: present()         # 回 None：照常起 daemon

    report = rig.run_report()

    reason = "HARNESS_FAILURE_RETENTION_UNVERIFIED"
    _verdict(report, "INFRA_ERROR", reason)
    if cell == "before_start":
        _infra(report, "side.bench_guard", reason=reason, side="A")
        assert rig.count("start") == 0 and rig.count("stop") == 0 and rig.count("engine") == 0
    else:
        assert rig.count("start") == 1 and rig.count("stop", "A") == 1
        assert fh.events(report, "side.verify_released", side="A")
        assert fh.side_row(report, "A")["release"]["released"] is True
        assert not rig.daemon.alive


# ---------------------------------------------------------------- D-11


@pytest.mark.memory_only
@pytest.mark.parametrize("cell", ["dut_dirty", "suite_raises", "identity", "interrupt"],
                         ids=["dut_dirty", "suite_raises", "identity", "interrupt"])
def test_deactivate_on_every_exit(make_rig, monkeypatch: pytest.MonkeyPatch, cell: str) -> None:
    """D-11（AC-4）：任何中止方式，起過 daemon 的每一側都停恰好 1 次，而且做了釋放驗證。"""
    rig = make_rig()
    if cell == "dut_dirty":
        rig.session_states["COM1"] = "ATTACHED"
    elif cell == "suite_raises":
        def explode(*args: Any, **kwargs: Any) -> Any:
            raise RuntimeError("suite exploded")

        monkeypatch.setattr(suites, "run_side", explode)
    elif cell == "identity":
        rig.engine.set("A", meta_patch=lambda meta: meta["cli_identity"].__setitem__("pinned", False))
    else:
        rig.hooks["engine"] = _interrupt

    report = _run_interrupted(rig) if cell == "interrupt" else rig.run_report()

    started = [label for label in "AB" if rig.count("start", label)]
    assert "A" in started, _trace(report)
    for label in started:
        assert rig.count("stop", label) == 1, rig.log
        assert fh.events(report, "side.verify_released", side=label), _trace(report)
        assert fh.side_row(report, label)["release"]["released"] is True
    assert not rig.daemon.alive
    # 中止原因確實發生
    if cell == "dut_dirty":
        _verdict(report, "INFRA_ERROR", "HARNESS_DUT_NOT_CLEAN")
    elif cell == "suite_raises":
        _infra(report, "side.suite", side="A")
    elif cell == "identity":
        assert "cli not pinned" in fh.side_row(report, "A")["identity_violations"], _trace(report)
    else:
        _verdict(report, "ABORTED", "HARNESS_ABORTED")


# ---------------------------------------------------------------- D-12（綠）


# L1.5、單輪、全 PASS 的事件接點序列（接線前實跑所得，手寫固定；不由產品碼推導）。
_L15_POINTS = [
    "- run.started_at", "- run.context_copy", "- run.harness_identity", "- run.identity_projection",
    "- run.boot_ticks", "- run.tool_revision", "- run.verify_frozen", "- run.bundle_tree",
    "- run.runtime_tree", "- run.bundle_tree", "- run.runtime_tree", "A side.started_at",
    "A side.verify_frozen", "A side.pre_bundle_tree", "A side.pre_runtime_tree", "A side.fresh_instance",
    "A side.verify_clean", "A side.suite", "A side.suite_status", "A side.verify_identity",
    "A side.collect_findings", "A side.release_match_paths", "A side.snapshot", "A side.verify_released",
    "A side.release_result", "A side.cleanup", "A side.post_bundle_tree", "A side.post_runtime_tree",
    "A side.finished_at", "A runner.run_side_call", "B side.started_at", "B side.verify_frozen",
    "B side.pre_bundle_tree", "B side.pre_runtime_tree", "B side.fresh_instance", "B side.verify_clean",
    "B side.suite", "B side.suite_status", "B side.verify_identity", "B side.collect_findings",
    "B side.release_match_paths", "B side.snapshot", "B side.verify_released", "B side.release_result",
    "B side.cleanup", "B side.post_bundle_tree", "B side.post_runtime_tree", "B side.finished_at",
    "B runner.run_side_call", "- round.required_cases", "- round.load_registered", "- round.case_changes",
    "- round.diff_l15", "- round.collect_product_failures", "- round.combine", "- round.combine",
    "- run.round_results_projection", "- run.output_inventory", "- run.finished_at", "- run.result_reduce",
    "- run.report_build",
]


def _l15_points(root: Path) -> list[str]:
    env = fs.ab_env(root, denominator="fixture-small", **{"reverify.enabled": False})
    clock = fakes.FakeClock()
    with env.frozen_checks():
        ab_runner.run_ab(env.manifest, out_dir=root / "out", repo_root=env.repo, run=env.runner,
                         spawn=env.runner.spawn, probe=fs.RecordingProbe(), clock=clock.now, sleep=clock.sleep,
                         now=clock.iso)
    report = json.loads((root / "out" / "ab-report.json").read_text(encoding="utf-8"))
    _verdict(report, "PASS")
    return [f"{event['side'] or '-'} {event['point']}" for event in report["events"]]


@pytest.mark.memory_only
def test_l15_event_sequence_unchanged(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    """D-12（RN-1）：加了硬體層接點之後，L1.5 的事件接點序列逐筆不變。"""
    short = Path(tempfile.mkdtemp(prefix="l15-", dir=os.environ.get("TMPDIR") or "/tmp"))
    monkeypatch.setattr(dut_state, "_SHORT_TMP", short)
    monkeypatch.setattr(dut_state, "tempfile", fh.ShortRunDirs(short))
    monkeypatch.setattr(ab_runner, "_harness_identity",
                        lambda: ab_runner.HarnessIdentity(platform="posix", euid=1000, cap_eff=0))
    monkeypatch.setattr(release_check, "boot_ticks_now", lambda: 123456)
    try:
        assert _l15_points(tmp_path / "base") == _L15_POINTS

        # 這個比較不是恆真：L1.5 路徑上多出任何一個接點，序列就對不上。
        real = ab_runner._call_dependency

        def with_extra(state: Any, point: str, function: Any, *args: Any, **kwargs: Any) -> Any:
            result = real(state, point, function, *args, **kwargs)
            if point == "side.fresh_instance":
                ab_runner._emit_observation(state, "side.bench_guard", round=kwargs.get("round"),
                                            side=kwargs.get("side"))
            return result

        monkeypatch.setattr(ab_runner, "_call_dependency", with_extra)
        mutated = _l15_points(tmp_path / "mutated")
        assert mutated != _L15_POINTS and "A side.bench_guard" in mutated
    finally:
        shutil.rmtree(short, ignore_errors=True)


# ---------------------------------------------------------------- D-13、D-14


@pytest.mark.process_rpc
@pytest.mark.parametrize("cell", ["stop_failed", "listener_is_other", "snapshot_failed_and_other_listener"],
                         ids=["stop_failed", "listener_is_other", "snapshot_failed_and_other_listener"])
def test_unconfirmed_stop_blocks_next_side(make_rig, cell: str) -> None:
    """D-13（AC-4）：停不確定就沒有下一側；監聽者不是本側時不送 stop、也不動它的 socket。"""
    rig = make_rig()
    if cell == "stop_failed":
        rig.hooks["stop"] = lambda side, argv, env: fh.json_cmd({"ok": False, "error_code": "STOP_REFUSED"}, rc=1)
    else:
        def takeover(env: Any, record: Any) -> None:
            if cell == "snapshot_failed_and_other_listener":
                rig.daemon.stop()                                       # 本側已崩潰
            rig.daemon.other = True
            rig.listen_unix(Path(rig.endpoint))

        rig.hooks["engine_done"] = takeover
    if cell == "snapshot_failed_and_other_listener":
        rig.hooks["status"] = lambda side, argv, env: fh.cmd(1, "garbled\n") if rig.daemon.other else None

    report = rig.run_report()

    reason = "HARNESS_RELEASE_UNCONFIRMED"
    _verdict(report, "INFRA_ERROR", reason)
    _infra(report, "side.deactivate", reason=reason, side="A")
    assert rig.count("stop") == (1 if cell == "stop_failed" else 0), rig.log
    assert rig.count("start") == 1 and ("B", 1) not in rig.instances
    assert fh.side_row(report, "A")["release"]["released"] is False
    if cell == "snapshot_failed_and_other_listener":
        _infra(report, "side.release_result", reason=reason, side="A")  # 快照失敗：釋放結果是未確認
    else:
        assert fh.events(report, "side.verify_released", side="A")      # 釋放驗證不因停止失敗略過
    deactivation = fh.side_row(report, "A")["deactivation"]
    if cell == "stop_failed":
        assert (deactivation["row"], deactivation["rc"]) == (2, 1)
        assert any("deactivate failed" in problem for problem in deactivation["problems"]), deactivation
        assert rig.daemon.alive                                          # runner 沒有用別的方式殺它
    else:
        assert (deactivation["row"], deactivation["listener"]) == (3, "other")
        assert "side endpoint listener not confirmed; not stopped" in deactivation["problems"]
        assert rig.daemon.other and Path(rig.endpoint).exists()          # 別的 daemon 與它的 socket 沒被動
    if cell == "snapshot_failed_and_other_listener":
        assert rig.count("status") >= 1
    assert not rig.lock_held()


@pytest.mark.memory_only
@pytest.mark.parametrize("cell", ["release_unknown", "deactivate_failed", "resource_left"],
                         ids=["release_unknown", "deactivate_failed", "resource_left"])
def test_b_fail_survives_abort(make_rig, cell: str) -> None:
    """D-14（CP-7）：B 有 FAIL 而收尾出錯 → 整體仍是 FAIL，``product_failures`` 有該列。"""
    rig = make_rig()
    case = rig.m.case_ids[0]
    rig.engine.set("B", verdicts={case: "FAIL"})
    if cell == "release_unknown":
        rig.probe.unknown_exclusive_side = "B"
        points: tuple[str, ...] = ("side.verify_released", "side.release_result")
    elif cell == "deactivate_failed":
        rig.hooks["stop"] = lambda side, argv, env: (
            fh.json_cmd({"ok": False, "error_code": "STOP_REFUSED"}, rc=1) if side == "B" else None)
        points = ("side.deactivate",)
    else:
        def leave(env: Any, record: Any) -> None:
            if env.get("SW_STAGE3_SIDE") == "B":
                rig.add_resource_process(env["SW_STAGE3_RESOURCE_TAG"])

        rig.hooks["engine_done"] = leave
        points = ("side.resources",)

    report = rig.run_report()

    _verdict(report, "FAIL")
    assert any(row["case"] == case and row["side"] == "b" for row in report["product_failures"]), _trace(report)
    cleanup_errors = [event for event in report["events"]
                      if event["side"] == "B" and event["verdict"] == "INFRA_ERROR"
                      and event["reason_code"] == "HARNESS_RELEASE_UNCONFIRMED"
                      and event["point"].startswith(points)]
    assert cleanup_errors, _trace(report)


# ---------------------------------------------------------------- D-15、D-16、D-17


@pytest.mark.memory_only
@pytest.mark.parametrize("cell", ["a_fail_only", "required_skip"], ids=["a_fail_only", "required_skip"])
def test_hardware_round_verdicts(make_rig, cell: str) -> None:
    """D-15（RN-2）：硬體層走逐案比較；只有 A FAIL → FAIL，必要案 SKIP → INFRA。"""
    rig = make_rig()
    case = rig.m.case_ids[0]
    if cell == "a_fail_only":
        rig.engine.set("A", verdicts={case: "FAIL"})
    else:
        rig.engine.set("B", verdicts={case: "SKIP"})

    report = rig.run_report()

    assert rig.count("engine") == 2, _trace(report)
    assert fh.events(report, "round.compare_cases"), _trace(report)
    if cell == "a_fail_only":
        _verdict(report, "FAIL")
        rows = [*report["product_failures"], *report["baseline_failures"]]
        assert any(row.get("case") == case for row in rows), rows
    else:
        _verdict(report, "INFRA_ERROR")
        assert report["product_failures"] == []


@pytest.mark.memory_only
def test_identity_not_claimed_without_cases(make_rig) -> None:
    """D-16（RN-3）：A 全部 NA → 不宣稱身分已核實，有 note、沒有身分違規事件。"""
    rig = make_rig(disposition=lambda case_id: fd.na_a_fields())

    report = rig.run_report()

    row = fh.side_row(report, "A")
    assert [call["side"] for call in rig.engine.invocations] == ["B"], _trace(report)
    assert row["identity_verified"] is False, _trace(report)
    assert any("identity not checked: no case was executed on this side" in note for note in row["notes"]), row["notes"]
    assert row["identity_violations"] == []
    assert not fh.events(report, "side.verify_identity", side="A", verdict="INFRA_ERROR")
    assert fh.side_row(report, "B")["identity_verified"] is True


@pytest.mark.memory_only
def test_hardware_report_keys(make_rig) -> None:
    """D-17（RN-4）：硬體層的報告欄位。同時核對裁決第 5 項（已存在而較寬的目錄不改權限、記 note）。"""
    rig = make_rig()
    parent = Path(rig.endpoint).parent
    parent.mkdir()
    os.chmod(parent, 0o755)

    report = rig.run_report()

    _verdict(report, "PASS")
    lock = report["bench_lock"]
    status = os.stat(rig.lock_path)
    assert lock["path"] == str(rig.lock_path)
    assert (lock["device"], lock["inode"]) == (status.st_dev, status.st_ino)
    assert lock["acquired_at"] and lock["released_at"] and lock["acquired_at"] <= lock["released_at"]
    for label, side in zip("AB", rig.m.sides, strict=True):
        row = fh.side_row(report, label)
        assert row["dut_clean_violations"] == []
        clean = row["dut_clean"]
        assert (clean["stopped_at"], clean["reset_rc"], clean["reset_timed_out"], clean["budget_s"]) == (
            None, 0, False, 420)
        assert set(clean["seconds"]) == {"binding", "reset", "ready", "fingerprint"}
        assert row["daemon_status_version"] == "1.0.0"                   # 取自 suite 身分
        assert row["activation"]["ownership"] == {
            "pid": fh.PIDS[label], "starttime": rig.starttimes[(label, 1)], "image": str(side.daemon_exe)}
        stopped = row["deactivation"]
        assert (stopped["row"], stopped["listener"], stopped["rc"], stopped["problems"]) == (2, "ours", 0, [])
        resources = row["resources"]
        assert resources["tag"] == rig.instances[(label, 1)].env["SW_STAGE3_RESOURCE_TAG"]
        assert (resources["processes"], resources["problems"]) == ([], [])
        assert not resources.get("run_dir_retained")
        assert "instance_fresh_violations" not in row
    assert not any("daemon_status_version not observed by bridge runner" in note for note in fh.all_notes(report))
    assert stat.S_IMODE(os.stat(parent).st_mode) == 0o755
    _noted(report, "endpoint directory")


# ---------------------------------------------------------------- D-18、D-19


@pytest.mark.memory_only
def test_stage3_nonlongrun_never_registers_longrun_l3(make_rig, monkeypatch: pytest.MonkeyPatch) -> None:
    """D-18（RN-6）：L3 非長跑完全不碰 OD-09 帳本。"""
    from realhw.acceptance import od09_freeze

    recorded: list[str] = []
    for name in ("check_frozen_before", "register_candidate_start", "read_candidate_checkpoint",
                 "read_candidate_ledger", "init_candidate_ledger", "capture_candidate_path_snapshots"):
        monkeypatch.setattr(od09_freeze, name, lambda *args, _name=name, **kwargs: recorded.append(_name))
    ledger_names = (od09_freeze.LEDGER_PATH.name, f"fixture-ledger{od09_freeze.LEDGER_SUFFIX}",
                    f"fixture{od09_freeze.CHECKPOINT_SUFFIX}")

    def plant(repo: Path) -> None:
        for name in ledger_names:
            (repo / "realhw" / "acceptance" / name).write_bytes(b"existing candidate file\n")

    rig = make_rig(layer="l3", overrides={"suite.tier": "p0,p1,remote"}, prepare=plant)
    acceptance_root = rig.repo / "realhw" / "acceptance"
    watched = {os.path.realpath(str(acceptance_root / name)) for name in ledger_names}
    watched.add(os.path.realpath(str(od09_freeze.LEDGER_PATH)))
    written: list[str] = []
    write_flags = os.O_WRONLY | os.O_RDWR | os.O_CREAT | os.O_TRUNC | os.O_APPEND

    def spy(original: Callable[..., Any]) -> Callable[..., Any]:
        # 凍結核對會讀整個 realhw 工具樹（帳本檔也在裡面），所以只記帶寫入或建立意圖的開檔。
        def wrapper(file: Any, *args: Any, **kwargs: Any) -> Any:
            mode = args[0] if args else kwargs.get("mode", kwargs.get("flags", "r"))
            writing = bool(mode & write_flags) if isinstance(mode, int) else bool(set(mode) & set("wax+"))
            if writing and not isinstance(file, int):
                resolved = os.path.realpath(os.fsdecode(os.fspath(file)))
                if resolved in watched or resolved.endswith(od09_freeze.CHECKPOINT_SUFFIX):
                    written.append(resolved)
            return original(file, *args, **kwargs)

        return wrapper

    def tree() -> list[str]:
        return sorted(path.relative_to(acceptance_root).as_posix()
                      for path in acceptance_root.rglob("*") if path.is_file())

    acceptance = acceptance_root / "longrun_acceptance.yaml"
    before = (acceptance.read_bytes(), tree(), fakes.tree_sha256(rig.repo / "tools" / "stage3"),
              fakes.tree_sha256(rig.repo / "realhw"))

    with monkeypatch.context() as scoped:
        scoped.setattr(builtins, "open", spy(builtins.open))
        scoped.setattr(io, "open", spy(io.open))
        scoped.setattr(os, "open", spy(os.open))
        rig.run()
    rig.clean()
    report = rig.report()

    _verdict(report, "PASS")
    assert recorded == [] and written == [], (recorded, written)
    assert not list(rig.out.rglob(od09_freeze.LEDGER_PATH.name))
    assert not list(rig.out.rglob("*" + od09_freeze.CHECKPOINT_SUFFIX))
    assert (acceptance.read_bytes(), tree(), fakes.tree_sha256(rig.repo / "tools" / "stage3"),
            fakes.tree_sha256(rig.repo / "realhw")) == before
    assert not {"longrun_ledger", "longrun_checkpoint"} & set(inspect.signature(ab_runner.run_ab).parameters)


@pytest.mark.memory_only
def test_hardware_reverify_order(make_rig) -> None:
    """D-19（BG-5）：開複驗時 A、B、B、A；每側起 daemon 前 endpoint 都沒人用。"""
    rig = make_rig(overrides={"reverify.enabled": True})

    report = rig.run_report()

    _verdict(report, "PASS")
    order = [("A", 1), ("B", 1), ("B", 2), ("A", 2)]
    assert [(side, number) for what, side, number in rig.log if what == "start"] == order
    assert [call["side"] for call in rig.guard_calls] == [side for side, _number in order]
    assert rig.starts_with_listener == [False] * 4
    assert rig.count("stop") == 4 and not rig.daemon.alive
    starts = []
    for key in order:
        values = {c["not_before"] for c in rig.listener_calls if (c["side"], c["round"]) == key}
        assert len(values) == 1 and next(iter(values)) <= rig.starttimes[key], (key, values)
        starts.extend(values)
    assert starts == sorted(starts) and len(set(starts)) == 4, starts


# ---------------------------------------------------------------- D-20、D-21：中斷


_STOP_INTERRUPTED = re.compile(r"stop 已送出但等待被中斷|stop (command )?(was )?sent\b.*interrupt", re.IGNORECASE)


@pytest.mark.memory_only
def test_interrupt_before_owner_saved(make_rig, monkeypatch: pytest.MonkeyPatch) -> None:
    """D-20（AC-1、LK-2）：daemon 已起、``activate`` 返回值還沒存下時中斷 → 仍停 1 次。"""
    rig = make_rig()
    real = side_daemon.activate
    seen: list[tuple[bool, str, int, int]] = []

    def activate(*args: Any, **kwargs: Any) -> Any:
        real(*args, **kwargs)
        seen.append((rig.daemon.alive, rig.daemon.listening(), rig.count("start"), rig.count("stop")))
        raise KeyboardInterrupt

    monkeypatch.setattr(side_daemon, "activate", activate)

    report = _run_interrupted(rig)

    assert seen == [(True, "ours", 1, 0)]
    _verdict(report, "ABORTED", "HARNESS_ABORTED")
    assert rig.count("start") == 1 and rig.count("stop") == 1
    assert not rig.daemon.alive and not rig.lock_held()
    row = fh.side_row(report, "A")
    assert not (row["activation"] or {}).get("ownership")                # 中斷在所有權存下之前
    assert (row["deactivation"]["row"], row["deactivation"]["rc"]) == (2, 0)


# 格名 → 注入當下的 (本側行程還在, 監聽者, start 次數, stop 次數)
_INTERRUPT_CELLS: dict[str, tuple[bool, str, int, int]] = {
    "activate-before": (False, "none", 0, 0),
    "activate-calling": (True, "none", 1, 0),
    "activate-after": (True, "ours", 1, 0),
    "deactivate-before": (True, "ours", 1, 0),
    "deactivate-calling": (False, "none", 1, 1),
    "deactivate-after": (False, "none", 1, 1),
}


@pytest.mark.memory_only
@pytest.mark.parametrize("cell", list(_INTERRUPT_CELLS), ids=list(_INTERRUPT_CELLS))
def test_interrupt_cells(make_rig, monkeypatch: pytest.MonkeyPatch, cell: str) -> None:
    """D-21（AC-4）：六個窗口各一個中斷 → 重拋、ABORTED；daemon 起過就停 1～2 次。裁決第 1、4 項。"""
    rig = make_rig()
    target, moment = cell.split("-")
    hits: list[tuple[bool, str, int, int]] = []

    def observe() -> None:
        hits.append((rig.daemon.alive, rig.daemon.listening(), rig.count("start"), rig.count("stop")))

    if moment == "calling":
        def during(side: str, argv: Any, env: Any) -> None:
            if hits:
                return None
            if target == "activate":
                rig.start_daemon(side, listen_after_s=3.0)              # 行程已起、3 秒後才監聽
            else:
                rig.daemon.stop()                                       # 命令已讓 daemon 退出
            observe()
            raise KeyboardInterrupt

        rig.hooks["start" if target == "activate" else "stop"] = during
    else:
        _interrupt_at(monkeypatch, f"side.{target}", moment, observe)

    report = _run_interrupted(rig)

    assert hits == [_INTERRUPT_CELLS[cell]], _trace(report)
    assert any(event["verdict"] == "ABORTED" for event in report["events"]), _trace(report)
    assert rig.count("start") == (0 if cell == "activate-before" else 1), rig.log     # 沒有 B
    assert not rig.lock_held() and not rig.daemon.alive
    if cell == "activate-before":
        assert rig.count("stop") == 0
        _verdict(report, "ABORTED", "HARNESS_ABORTED")
        return
    assert 1 <= rig.count("stop") <= 2, rig.log
    row = fh.side_row(report, "A")
    assert row["release"] is not None, _trace(report)
    ownership = (row["activation"] or {}).get("ownership")
    assert bool(ownership) is (cell != "activate-calling"), row["activation"]
    if cell == "deactivate-calling":
        # 裁決第 4 項：stop 送出後被中斷，釋放記為未確認（所以整體是 INFRA_ERROR，不是 ABORTED）。
        _verdict(report, "INFRA_ERROR", "HARNESS_RELEASE_UNCONFIRMED")
        _infra(report, "side.deactivate", reason="HARNESS_RELEASE_UNCONFIRMED", side="A")
        texts = [*row["deactivation"]["problems"], *row["notes"]]
        assert any(_STOP_INTERRUPTED.search(text) for text in texts), texts
    else:
        _verdict(report, "ABORTED", "HARNESS_ABORTED")
        assert row["release"]["released"] is True, row["release"]
    if cell == "activate-calling":
        # 裁決第 1 項：判定表第 6 列等到監聽者後，記實際落入的列，另記等待。
        stopped = row["deactivation"]
        assert (stopped["row"], stopped["waited"]) == (2, True), stopped
        assert 2.5 <= stopped["waited_s"] <= 4.0, stopped


# ---------------------------------------------------------------- D-23：殘留資源


@pytest.mark.process_rpc
@pytest.mark.parametrize("cell", ["daemon", "tmux", "container", "creds_file", "scan_unavailable"],
                         ids=["daemon", "tmux", "container", "creds_file", "scan_unavailable"])
def test_leftover_resources_block_next_side(make_rig, cell: str) -> None:
    """D-23（RS-4、RS-5）：有殘留或查不清楚就沒有下一側；只列清單，不刪不殺，保留本側 ``RUN_DIR``。"""
    layer = "l3" if cell == "container" else "l2"
    rig = make_rig(layer=layer)
    left: dict[str, Any] = {}

    def leave(env: Any, record: Any) -> None:
        if left or env.get("SW_STAGE3_SIDE") != "A":
            return
        tag = left["tag"] = env["SW_STAGE3_RESOURCE_TAG"]
        socket_path = left["socket"] = Path(env["SERIALWRAP_RUN_DIR"]) / "tmux.sock"
        if cell == "tmux":
            rig.listen_unix(socket_path)
        else:
            fh.stale_socket(socket_path)
        if cell == "daemon":
            left["process"] = rig.add_resource_process(tag)
        elif cell == "scan_unavailable":
            left["process"] = rig.add_resource_process(tag, readable=False)
        elif cell == "creds_file":
            left["creds"] = record["tp_dirs"][0] / "creds.env"
            left["creds"].write_text("PASSWORD=sw-secret-marker\n", encoding="utf-8")

    rig.hooks["engine_done"] = leave
    rig.hooks["tmux_sessions"] = lambda side, argv, env: fh.cmd(0, "sw-left\n")
    if cell == "container":
        rig.hooks["docker_ps"] = lambda side, argv, env: fh.cmd(
            0, f"c0ffee\tsw-remote-{left['tag']}\n" if left and f"name={left['tag']}" in argv else "")

    report = rig.run_report()

    reason = "HARNESS_RELEASE_UNCONFIRMED"
    _verdict(report, "INFRA_ERROR", reason)
    _infra(report, "side.resources", reason=reason, side="A")
    assert rig.count("start") == 1 and ("B", 1) not in rig.instances
    resources = fh.side_row(report, "A")["resources"]
    assert resources["run_dir_retained"] is True, resources
    assert rig.run_dir("A").is_dir() and left["socket"].is_socket()
    text = json.dumps(report, ensure_ascii=False)
    expected = "side resource scan unavailable (" if cell == "scan_unavailable" else "side resources left behind ("
    assert expected in text, _trace(report)
    if cell == "daemon":
        (process,) = [item for item in resources["processes"] if item["pid"] == fh.RESIDUE_PID]
        assert process["starttime"] > 0 and process["exe"] == "/nonexistent/serialwrapd", process
        assert left["process"].is_dir()
    elif cell == "tmux":
        (server,) = resources["tmux"]
        assert (server["socket"], server["pid"]) == (str(left["socket"]), os.getpid()), server
        assert "sw-left" in server["sessions"]
    elif cell == "container":
        assert resources["containers"] == [{"id": "c0ffee", "name": f"sw-remote-{left['tag']}"}]
    elif cell == "creds_file":
        assert str(left["creds"]) in resources["credentials"] and left["creds"].is_file()
        assert "sw-secret-marker" not in text                             # 只記路徑，不記內容
    else:
        assert resources["problems"], resources

    # 對照：沒有殘留時 RUN_DIR 照舊刪除
    control = make_rig(layer=layer)

    def harmless(env: Any, record: Any) -> None:
        path = Path(env["SERIALWRAP_RUN_DIR"]) / "tmux.sock"
        if not path.exists():
            fh.stale_socket(path)

    control.hooks["engine_done"] = harmless
    control_report = control.run_report()
    _verdict(control_report, "PASS")
    for label in "AB":
        assert not control.run_dir(label).exists()
        assert not fh.side_row(control_report, label)["resources"].get("run_dir_retained")


# ---------------------------------------------------------------- 實作段補的回歸：硬體收尾段


# 硬體層收尾段的順序（設計 §2.1 第 9 列）；手寫固定，不由產品碼推導。
_HARDWARE_STAGES = [
    "stage_match_paths", "hw_capture", "hw_deactivate", "hw_deactivate_result", "stage_verify", "hw_release_result",
    "hw_resources", "hw_resources_result", "hw_cleanup", "stage_cleanup_result",
]
# 硬體層才會執行的函式：守門、bench 鎖、起停、清點。``test_interrupt_at_every_hardware_line`` 對它們逐行注入。
_HARDWARE_FUNCTIONS = {
    "prepare_bench", "acquire_bench_lock", "release_bench_lock", "call_bench_lock_release", "bench_lock_pending",
    "side_start_ticks", "activate_daemon", "side_listener", "hardware_stages", "may_enter", "hw_capture",
    "capture_snapshot", "hw_deactivate", "watched_run", "watched_sleep", "deactivate_daemon", "hw_deactivate_result",
    "hw_release_result", "hw_resources", "survey_resources", "hw_resources_result", "hw_cleanup", "retain_run_dir",
}


def _runner_function(name: str) -> ast.FunctionDef:
    tree = ast.parse(Path(ab_runner.__file__).read_text(encoding="utf-8"))
    found = [node for node in ast.walk(tree) if isinstance(node, ast.FunctionDef) and node.name == name]
    assert len(found) == 1, (name, len(found))
    return found[0]


@pytest.mark.memory_only
def test_hardware_finish_stages_are_listed() -> None:
    """硬體收尾段的順序與本檔的清單一致，而且每個 ``hw_`` 段都在逐行中斷測試的範圍內。

    ``test_stage3_ab_runner.py`` 的段落稽核只收 L1.5 的 ``stage_`` 段；硬體段由這裡與逐行中斷測試把關。
    """
    function = _runner_function("hardware_stages")
    returned = [node for node in function.body if isinstance(node, ast.Return)]
    assert len(returned) == 1 and isinstance(returned[0].value, ast.List)
    stages = [item.elts[0].id for item in returned[0].value.elts if isinstance(item, ast.Tuple)]
    assert stages == _HARDWARE_STAGES
    assert len([item for item in returned[0].value.elts if isinstance(item, ast.Starred)]) == 2     # 兩組樹核對
    nested = {node.name for node in ast.walk(function) if isinstance(node, ast.FunctionDef)}
    skipped = {name for name in nested if name.startswith("abandon_")}        # 只有連續三次中斷才會走到（已知限制）
    assert nested - skipped <= _HARDWARE_FUNCTIONS, nested - skipped - _HARDWARE_FUNCTIONS


class _LineTrace:
    """記錄產品碼指定函式經過的行；給了 ``target`` 就在第一次走到那一行時送一個 ``KeyboardInterrupt``。"""

    def __init__(self, names: set[str], target: tuple[str, int] | None = None) -> None:
        self.names, self.target = names, target
        self.lines: list[tuple[str, int]] = []
        self.raised: KeyboardInterrupt | None = None

    def _global(self, frame: Any, event: str, _arg: Any) -> Any:
        code = frame.f_code
        return self._local if code.co_filename == ab_runner.__file__ and code.co_name in self.names else None

    def _local(self, frame: Any, event: str, _arg: Any) -> Any:
        if event == "line" and self.raised is None:
            key = (frame.f_code.co_name, frame.f_lineno)
            if key not in self.lines:
                self.lines.append(key)
            if key == self.target:
                self.raised = KeyboardInterrupt(f"injected at {key}")
                raise self.raised
        return self._local

    def run(self, function: Callable[[], Any]) -> None:
        previous = sys.gettrace()
        sys.settrace(self._global)
        try:
            function()
        finally:
            sys.settrace(previous)


def _leave_process(rig: fh.Rig) -> None:
    """A 側結束引擎後留下一個帶本側標記的行程。"""
    def leave(env: Any, record: Any) -> None:
        if env.get("SW_STAGE3_SIDE") == "A" and not (rig.resource_proc / str(fh.RESIDUE_PID)).exists():
            rig.add_resource_process(env["SW_STAGE3_RESOURCE_TAG"])

    rig.hooks["engine_done"] = leave


@pytest.mark.memory_only
@pytest.mark.skipif(sys.implementation.name != "cpython", reason="逐行注入需要 CPython 的 sys.settrace")
@pytest.mark.parametrize("scenario", ["clean", "left"], ids=["clean", "left"])
def test_interrupt_at_every_hardware_line(make_rig, scenario: str) -> None:
    """硬體層函式的每一行各送一個中斷：daemon、bench 鎖與報告都有交代，不會起下一側，也不會判 PASS。"""
    def build() -> fh.Rig:
        rig = make_rig()
        if scenario == "left":
            _leave_process(rig)
        return rig

    control = _LineTrace(_HARDWARE_FUNCTIONS)
    rig = build()
    control.run(rig.run)
    rig.clean()
    names = {name for name, _line in control.lines}
    # 等監聽者的 sleep 只有判定表第 6 列會走到（D-21 ``activate-calling`` 涵蓋）；保留目錄只有有殘留時才走到。
    unreached = {"watched_sleep"} | ({"retain_run_dir"} if scenario == "clean" else set())
    assert names == _HARDWARE_FUNCTIONS - unreached, (names, _HARDWARE_FUNCTIONS - unreached)
    targets = control.lines
    if scenario == "left":
        targets = [key for key in targets if key[0] in {"hw_cleanup", "retain_run_dir", "hw_resources_result"}]

    lock_exit = {"release_bench_lock", "call_bench_lock_release", "bench_lock_pending"}
    for target in targets:
        rig = build()
        trace = _LineTrace(_HARDWARE_FUNCTIONS, target)
        with pytest.raises(KeyboardInterrupt) as raised:
            trace.run(rig.run)
        assert raised.value is trace.raised, target
        rig.clean()
        report = rig.report()
        where = f"{target} {_trace(report)}"
        assert report["verdict"] in {"ABORTED", "INFRA_ERROR"}, where
        # bench 鎖：拿到過就一定放開，鎖檔的描述子也不留在本行程（例外還留著參照，不會被回收順手關掉）
        assert not rig.lock_held(), where
        assert rig.lock_descriptors() == [], where
        if (report["bench_lock"] or {}).get("acquired_at"):
            assert report["bench_lock"]["released_at"], where
        # 本側 daemon：起過就停掉，而且只送 1～2 次 stop
        assert not rig.daemon.alive, where
        assert ("B", 1) not in rig.instances or target[0] in lock_exit, where
        if rig.count("start") == 0:
            assert rig.count("stop") == 0, where
        elif target[0] not in lock_exit:
            assert 1 <= rig.count("stop") <= 2, where
        if ("A", 1) not in rig.instances:
            continue
        row = fh.side_row(report, "A")
        assert row["deactivation"] is not None and row["resources"] is not None, where
        # RUN_DIR：報告怎麼寫，實際就是怎樣
        assert rig.run_dir("A").is_dir() is row["resources"]["run_dir_retained"], where
        if row["activation"]["outcome"] == side_daemon.NOT_ENTERED:
            assert row["release"] is None and rig.count("start") == 0, where
        elif report["verdict"] == "ABORTED":
            assert row["release"]["released"] is True and row["deactivation"]["problems"] == [], where
        else:
            assert report["reason_code"] == "HARNESS_RELEASE_UNCONFIRMED", where
            # 說得出是哪一項沒確認：停止、清點，或釋放驗證（快照、驗證被打斷就不能算已釋放）
            assert row["deactivation"]["problems"] or row["resources"]["problems"] \
                or row["release"]["released"] is False, where


def _run_with_two_interrupts(
    rig: fh.Rig, name: str, line: int | None = None,
) -> tuple[list[KeyboardInterrupt], BaseException]:
    """執行一次，並在產品函式 ``name`` 送兩個中斷：給了 ``line`` 就都送在那一行，否則送在最先走到的行。"""
    fired: list[KeyboardInterrupt] = []

    def trace(frame: Any, event: str, _arg: Any) -> Any:
        code = frame.f_code
        return local if code.co_filename == ab_runner.__file__ and code.co_name == name else None

    def local(frame: Any, event: str, _arg: Any) -> Any:
        if event == "line" and len(fired) < 2 and line in (None, frame.f_lineno):
            fired.append(KeyboardInterrupt(f"{name} {len(fired)}"))
            raise fired[-1]
        return local

    real = ab_runner._record_interrupt

    def rearm(*args: Any, **kwargs: Any) -> Any:
        result = real(*args, **kwargs)
        if len(fired) < 2:
            sys.settrace(trace)                          # 追蹤函式拋例外之後，直譯器會關掉追蹤
        return result

    previous = sys.gettrace()
    rig.monkeypatch.setattr(ab_runner, "_record_interrupt", rearm)
    sys.settrace(trace)
    try:
        with pytest.raises(KeyboardInterrupt) as raised:
            rig.run()
    finally:
        sys.settrace(previous)
        rig.monkeypatch.setattr(ab_runner, "_record_interrupt", real)
    rig.clean()
    return fired, raised.value


@pytest.mark.memory_only
@pytest.mark.skipif(sys.implementation.name != "cpython", reason="逐行注入需要 CPython 的 sys.settrace")
@pytest.mark.parametrize("stage", [name for name in _HARDWARE_STAGES if name.startswith("hw_")])
def test_two_interrupts_in_one_hardware_stage(make_rig, stage: str) -> None:
    """同一收尾段連續被打斷兩次（故障模型上限）：該段仍會做完，結果與沒被打斷相同。"""
    rig = make_rig()
    fired, raised = _run_with_two_interrupts(rig, stage)

    assert len(fired) == 2 and raised is fired[0]
    report = rig.report()
    _verdict(report, "ABORTED", "HARNESS_ABORTED")
    row = fh.side_row(report, "A")
    assert (rig.count("start"), rig.count("stop"), rig.count("survey")) == (1, 1, 1), rig.log
    assert row["release"]["released"] is True and row["deactivation"]["row"] == 2
    assert row["resources"]["problems"] == [] and not rig.run_dir("A").exists()
    assert not rig.lock_held()


@contextlib.contextmanager
def _lock_held_here(path: Path) -> Iterator[int]:
    """以本行程另一次開檔持有 bench 鎖；flock 以開檔為單位，對產品碼等同別人持有。"""
    descriptor = os.open(str(path), os.O_RDWR | os.O_CREAT, 0o600)
    try:
        fcntl.flock(descriptor, fcntl.LOCK_EX | fcntl.LOCK_NB)
        yield descriptor
    finally:
        os.close(descriptor)


@pytest.mark.memory_only
@pytest.mark.skipif(sys.implementation.name != "cpython", reason="逐行注入需要 CPython 的 sys.settrace")
def test_interrupt_at_every_line_of_refused_lock(make_rig) -> None:
    """LK-1：別人持鎖時，取鎖的每一行各送一個中斷：自己開的描述子都關掉，別人的鎖不受影響，什麼都沒起。"""
    names = {"acquire_bench_lock", "bench_lock_pending"}
    control = _LineTrace(names)
    rig = make_rig()
    with _lock_held_here(rig.lock_path) as holder:
        control.run(rig.run)
        rig.clean()
        assert rig.lock_descriptors() == [holder] and rig.lock_held()
    assert fh.events(rig.report(), "run.bench_lock_release") == []       # 沒取得就沒有東西要放
    assert {name for name, _line in control.lines} == names

    for target in control.lines:
        rig = make_rig()
        trace = _LineTrace(names, target)
        with _lock_held_here(rig.lock_path) as holder:
            with pytest.raises(KeyboardInterrupt) as raised:
                trace.run(rig.run)
            assert raised.value is trace.raised, target
            rig.clean()
            report = rig.report()
            where = f"{target} {_trace(report)}"
            assert rig.lock_descriptors() == [holder], where
            assert rig.lock_held(), where
        assert report["verdict"] in {"ABORTED", "INFRA_ERROR"}, where
        assert (report["bench_lock"] or {}).get("acquired_at") is None, where
        assert rig.instances == {} and rig.guard_calls == [] and rig.count("start") == 0, where


@pytest.mark.memory_only
@pytest.mark.skipif(sys.implementation.name != "cpython", reason="逐行注入需要 CPython 的 sys.settrace")
def test_two_interrupts_while_releasing_lock(make_rig) -> None:
    """LK-2：放鎖的同一行連續被打斷兩次（故障模型上限）：鎖放開、描述子關掉、報告寫得出放開時間。"""
    control = _LineTrace({"release_bench_lock"})
    rig = make_rig()
    control.run(rig.run)
    rig.clean()
    assert control.lines and rig.lock_descriptors() == []

    for _name, line in control.lines:
        rig = make_rig()
        fired, raised = _run_with_two_interrupts(rig, "release_bench_lock", line)
        report = rig.report()
        where = f"{line} {_trace(report)}"
        assert len(fired) == 2 and raised is fired[0], where
        _verdict(report, "ABORTED", "HARNESS_ABORTED")
        assert not rig.lock_held() and rig.lock_descriptors() == [], where
        assert report["bench_lock"]["acquired_at"] and report["bench_lock"]["released_at"], where


@pytest.mark.memory_only
def test_interrupt_after_stop_returned_before_saved(make_rig, monkeypatch: pytest.MonkeyPatch) -> None:
    """裁決第 4 項的另一個窗口：stop 已完成、``deactivate`` 的結果還沒存下就中斷 → 仍記釋放未確認。

    重做時已經沒有人監聽，不能因此當成 daemon 自己結束，也不能當成乾淨。
    """
    rig = make_rig()
    real = side_daemon.deactivate
    calls: list[Any] = []

    def deactivate(*args: Any, **kwargs: Any) -> Any:
        calls.append(real(*args, **kwargs))
        if len(calls) == 1:
            raise KeyboardInterrupt
        return calls[-1]

    monkeypatch.setattr(side_daemon, "deactivate", deactivate)

    report = _run_interrupted(rig)

    assert [ended.row for ended in calls] == [2, 4] and rig.count("stop") == 1
    _verdict(report, "INFRA_ERROR", "HARNESS_RELEASE_UNCONFIRMED")
    _infra(report, "side.deactivate_result", reason="HARNESS_RELEASE_UNCONFIRMED", side="A")
    row = fh.side_row(report, "A")
    assert any(_STOP_INTERRUPTED.search(text) for text in row["deactivation"]["problems"]), row["deactivation"]
    assert row["resources"]["run_dir_retained"] is True and rig.run_dir("A").is_dir()
    assert ("B", 1) not in rig.instances and not rig.lock_held()


@pytest.mark.memory_only
@pytest.mark.parametrize("target", ["deactivate", "survey"], ids=["deactivate", "survey"])
def test_finish_helper_failure_is_not_clean(make_rig, monkeypatch: pytest.MonkeyPatch, target: str) -> None:
    """停止或清點本身出錯：查不清楚就不算通過；不重試、保留 RUN_DIR、沒有下一側，例外文字不進報告。"""
    rig = make_rig()
    calls: list[int] = []

    def explode(*args: Any, **kwargs: Any) -> Any:
        calls.append(1)
        raise RuntimeError("secret-detail")

    monkeypatch.setattr(side_daemon if target == "deactivate" else side_resources, target, explode)

    report = rig.run_report()

    assert calls == [1]
    _verdict(report, "INFRA_ERROR", "HARNESS_RELEASE_UNCONFIRMED")
    row = fh.side_row(report, "A")
    if target == "deactivate":
        _infra(report, "side.deactivate_result", reason="HARNESS_RELEASE_UNCONFIRMED", side="A")
        assert row["deactivation"]["row"] is None
        assert row["deactivation"]["problems"] == ["deactivate result unavailable: RuntimeError"]
    else:
        _infra(report, "side.resources_result", reason="HARNESS_RELEASE_UNCONFIRMED", side="A")
        assert row["resources"]["problems"] == ["side resource scan unavailable (survey)"]
    assert row["resources"]["run_dir_retained"] is True and rig.run_dir("A").is_dir()
    assert ("B", 1) not in rig.instances and not rig.lock_held()
    assert "secret-detail" not in json.dumps(report, ensure_ascii=False)


@pytest.mark.memory_only
def test_refused_guard_never_opens_the_device(make_rig) -> None:
    """守門沒過就沒有取得保護：不做停止前快照與釋放驗證（後者會實際開啟裝置），報告也不宣稱已釋放。"""
    rig = make_rig()
    rig.add_guard_process(4321, ["/usr/bin/python3", "/usr/local/bin/testpilot", "run", "other"], "python3")

    report = rig.run_report()

    _infra(report, "side.bench_guard", side="A")
    assert not [call for call in rig.probe.calls if call[0] == "exclusive"], rig.probe.calls
    for point in ("side.snapshot", "side.verify_released", "side.release_result"):
        assert fh.events(report, point) == [], point
    row = fh.side_row(report, "A")
    assert row["release"] is None and row["activation"] == {"outcome": side_daemon.NOT_ENTERED, "ownership": None}
    assert "release not verified: the side daemon was never started" in row["notes"]
    assert (row["deactivation"]["row"], row["deactivation"]["problems"]) == (1, [])
    assert row["resources"]["problems"] == [] and not rig.run_dir("A").exists()


@pytest.mark.memory_only
@pytest.mark.parametrize("label", ["A", "B"], ids=["A", "B"])
def test_unknown_side_start_time_refused(make_rig, monkeypatch: pytest.MonkeyPatch, label: str) -> None:
    """裁決第 3 項的前提：取不到本側開始時間就證明不了監聽者是本側的，所以不建實例、不起 daemon。"""
    rig = make_rig()
    real = release_check.boot_ticks_now
    skip = {"A": 1, "B": 2}[label]                       # 第一次是整場的，之後每側一次
    calls: list[int] = []

    def boot_ticks() -> int | None:
        calls.append(1)
        return None if len(calls) > skip else real()

    monkeypatch.setattr(release_check, "boot_ticks_now", boot_ticks)

    report = rig.run_report()

    _verdict(report, "INFRA_ERROR", "HARNESS_RELEASE_UNCONFIRMED")
    _infra(report, "side.boot_ticks", reason="HARNESS_RELEASE_UNCONFIRMED", side=label)
    started = [] if label == "A" else ["A"]
    assert [side for side in "AB" if (side, 1) in rig.instances] == started
    assert [side for side in "AB" if rig.count("start", side)] == started
    assert not rig.daemon.alive and not rig.lock_held()


@pytest.mark.memory_only
def test_listener_checks_use_the_declared_side(make_rig) -> None:
    """AC-2：監聽者核對拿到的是**這一側**的 bundle manifest 與目錄；給錯側，分類器會把本側當成別人。"""
    rig = make_rig()
    _verdict(rig.run_report(), "PASS")

    sides = {side.label: side for side in rig.m.sides}
    assert {call["side"] for call in rig.listener_calls} == {"A", "B"}
    for call in rig.listener_calls:
        side = sides[call["side"]]
        assert call["manifest"] == side.manifest_doc and call["bundle_root"] == str(side.bundle_dir)
        assert call["manifest"]["components"]["daemon"]["implementation"] == (
            "python" if call["side"] == "A" else "rust")


# ---------------------------------------------------------------- V7：L3 涵蓋核對略過的不變量寫進報告 notes


def _coverage_skip_notes(report: dict[str, Any]) -> list[str]:
    """頂層 notes 中與長跑案涵蓋略過有關的項目（含算不出清單時的說明）。"""
    return [note for note in report["notes"] if "excluded longrun" in note or "longrun coverage" in note]


@pytest.mark.memory_only
@pytest.mark.parametrize("layer", ["l2", "l3"], ids=["l2", "l3"])
def test_report_notes_name_invariants_skipped_for_excluded_longrun_cases(make_rig, layer: str) -> None:
    """V7（編排者裁決 2026-12-23）：正式必要集合的 L3 報告恰有一則略過說明；L2 沒有長跑案，沒有這類 note。"""
    rig = make_rig(layer=layer)
    report = rig.run_report()

    _verdict(report, "PASS")
    expected = ["invariant only referenced by excluded longrun cases: zero_tx_on_reject"] if layer == "l3" else []
    assert _coverage_skip_notes(report) == expected, report["notes"]


@pytest.mark.memory_only
def test_l15_report_notes_have_no_longrun_coverage_note(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    """V7：L1.5 的報告沒有這類 note（事件接點序列仍與接線前逐筆相同）。"""
    short = Path(tempfile.mkdtemp(prefix="l15n-", dir=os.environ.get("TMPDIR") or "/tmp"))
    monkeypatch.setattr(dut_state, "_SHORT_TMP", short)
    monkeypatch.setattr(dut_state, "tempfile", fh.ShortRunDirs(short))
    monkeypatch.setattr(ab_runner, "_harness_identity",
                        lambda: ab_runner.HarnessIdentity(platform="posix", euid=1000, cap_eff=0))
    monkeypatch.setattr(release_check, "boot_ticks_now", lambda: 123456)
    try:
        root = tmp_path / "base"
        assert _l15_points(root) == _L15_POINTS
        report = json.loads((root / "out" / "ab-report.json").read_text(encoding="utf-8"))
        assert _coverage_skip_notes(report) == [], report["notes"]
    finally:
        shutil.rmtree(short, ignore_errors=True)


@pytest.mark.memory_only
def test_report_notes_say_when_the_skip_list_could_not_be_computed(make_rig, monkeypatch: pytest.MonkeyPatch) -> None:
    """不得無聲略過：略過清單算不出來時，L3 報告明說，且不因此改變判定（違規仍由凍結核對回報）。"""
    def broken(*args: Any, **kwargs: Any) -> list[str]:
        raise OSError("synthetic")

    monkeypatch.setattr(ab_manifest, "excluded_longrun_invariants", broken)  # 只影響載入端；凍結核對照常
    rig = make_rig(layer="l3")
    report = rig.run_report()

    _verdict(report, "PASS")
    assert _coverage_skip_notes(report) == ["longrun coverage skip list unavailable"], report["notes"]
