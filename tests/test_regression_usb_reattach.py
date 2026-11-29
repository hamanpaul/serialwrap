"""F4／issue 300 的純邏輯回歸；不接觸 live daemon、COM 或 USB。"""
from __future__ import annotations

import json
import subprocess
import sys
from pathlib import Path
from types import SimpleNamespace

import pytest
from realhw.harness import Ctx

REPO_ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(REPO_ROOT / "regression"))

from serialwrap_regression.cases import f04_usb_reattach as case  # noqa: E402
from serialwrap_regression.core import failure_payload, result_to_dict  # noqa: E402

pytestmark = [pytest.mark.core_portable, pytest.mark.memory_only]

_TARGET = "/fake/by-id/dut"
_OTHER = "/fake/by-id/other"


def _session(
    com: str,
    by_id: str,
    state: str,
    *,
    last_error: str | None = None,
    reprobe_attempts: int = 0,
) -> dict:
    return {
        "com": com,
        "device_by_id": by_id,
        "state": state,
        "last_error": last_error,
        "reprobe_attempts": reprobe_attempts,
    }


def _devices(path: str = "COM20") -> list[dict[str, str]]:
    return [
        {"by_id": _TARGET, "real_path": path},
        {"by_id": f"{_TARGET}-peer", "real_path": "COM21"},
        {"by_id": f"{_OTHER}-console", "real_path": "COM22"},
        {"by_id": f"{_OTHER}-console-peer", "real_path": "COM23"},
    ]


class _Sw:
    def __init__(
        self,
        sessions: list[list[dict]],
        devices: list[list[dict]],
        *,
        legacy_session: dict | None = None,
        command_result: dict | None = None,
    ) -> None:
        self.session_batches = list(sessions)
        self.device_batches = list(devices)
        self.command_selectors: list[str] = []
        self.legacy_session = legacy_session or {}
        self.command_result = command_result or {
            "status": "done",
            "stdout": "I300_USB_REATTACHED",
        }

    def session(self, com: str) -> dict:
        if self.legacy_session.get("com") == com:
            return self.legacy_session
        for batch in self.session_batches:
            for session in batch:
                if session.get("com") == com:
                    return session
        return {}

    def sessions(self) -> list[dict]:
        if len(self.session_batches) > 1:
            return self.session_batches.pop(0)
        return self.session_batches[0]

    def run(self, *args: str, **kwargs) -> dict:
        assert args == ("device", "list")
        assert kwargs.get("timeout") == 2.0
        if len(self.device_batches) > 1:
            devices = self.device_batches.pop(0)
        else:
            devices = self.device_batches[0]
        return {"ok": True, "devices": devices}

    def submit_and_wait(self, selector: str, _cmd: str, **_kwargs) -> dict:
        self.command_selectors.append(selector)
        return dict(self.command_result)


def _ctx(sw: _Sw, report_dir: Path) -> Ctx:
    return Ctx(
        cfg={"com0com_control_argv": ["fake-com0com"], "timeouts": {"ready_wait_s": 180}},
        report_dir=report_dir,
        case_dir=report_dir / "f4-usb-fast-reattach",
        sw=sw,
        tmux=None,
        usbipd=None,
        systemd=None,
    )


def _converted_evidence_files(result, report_dir: Path) -> dict[str, str]:
    converted = result_to_dict(result)
    evidence = converted["evidence"]
    assert evidence == result.evidence
    assert evidence
    for name, relative_path in evidence.items():
        assert isinstance(name, str) and name
        assert isinstance(relative_path, str) and relative_path
        artifact = Path(relative_path)
        assert not artifact.is_absolute()
        assert (report_dir / artifact).is_file()
        if artifact.suffix == ".json":
            json.loads((report_dir / artifact).read_text(encoding="utf-8"))
    written_paths = {
        str(path.relative_to(report_dir))
        for path in (report_dir / "f4-usb-fast-reattach").rglob("*")
        if path.is_file()
    }
    assert set(evidence.values()) == written_paths
    if result.verdict != "PASS":
        failure = failure_payload(converted)
        assert failure is not None
        assert failure["evidence"] == list(evidence.values())
    return evidence


def test_f04_reattach_evidence_and_cleanup_are_bound_to_dut_identity(monkeypatch, tmp_path):
    actions: list[str] = []

    def disconnect_times_out_after_cut(argv, **_kwargs):
        action = argv[1]
        actions.append(action)
        if action == "disconnect":
            raise subprocess.TimeoutExpired(argv, 20)
        return subprocess.CompletedProcess(argv, 0, stdout="reconnected", stderr="")

    monkeypatch.setattr(case.subprocess, "run", disconnect_times_out_after_cut)
    cleanup_sw = _Sw(
        [[_session("COM0", _TARGET, "READY")]],
        [_devices()],
        legacy_session=_session("COM20", _TARGET, "READY"),
    )
    cleanup_report_dir = tmp_path / "cleanup"
    cleanup_result = case._run(_ctx(cleanup_sw, cleanup_report_dir))
    assert cleanup_result.verdict == "FAIL"
    assert cleanup_result.reason_code == "com0com_disconnect_failed"
    assert actions == ["disconnect", "reconnect"]
    cleanup_evidence = _converted_evidence_files(cleanup_result, cleanup_report_dir)
    assert "manager-devices-before.json" in cleanup_evidence
    actions.clear()

    def reconnect_fails_once(argv, **_kwargs):
        action = argv[1]
        actions.append(action)
        if action == "reconnect" and actions.count("reconnect") == 1:
            return subprocess.CompletedProcess(argv, 1, stdout="", stderr="late helper error")
        return subprocess.CompletedProcess(argv, 0, stdout="ok", stderr="")

    monkeypatch.setattr(case.subprocess, "run", reconnect_fails_once)
    reconnect_sw = _Sw(
        [
            [_session("COM0", _TARGET, "READY")],
            [_session("COM0", _TARGET, "DETACHED", last_error=case._NOT_FOUND)],
        ],
        [_devices(), _devices()],
    )
    reconnect_report_dir = tmp_path / "reconnect"
    reconnect_result = case._run(_ctx(reconnect_sw, reconnect_report_dir))
    assert reconnect_result.verdict == "FAIL"
    assert reconnect_result.reason_code == "com0com_reconnect_failed"
    assert actions == ["disconnect", "reconnect", "reconnect"]
    reconnect_evidence = _converted_evidence_files(reconnect_result, reconnect_report_dir)
    assert "session-disconnected.json" in reconnect_evidence
    assert "com0com-reconnect.txt" in reconnect_evidence

    # OS COM20 對應 session COM0；另一個 session 剛好叫 COM20，不得被選成 DUT。
    selected_sw = _Sw(
        [[_session("COM0", _TARGET, "READY"), _session("COM20", _OTHER, "READY")]],
        [_devices()],
    )
    selected, selector, error = case._session_for_device(
        SimpleNamespace(sw=selected_sw, note=lambda *_args: "evidence.txt"),
        _TARGET,
        "session-by-id.json",
    )
    assert error is None
    assert selected is not None and selected["device_by_id"] == _TARGET
    assert selector == "COM0"

    ambiguous_sw = _Sw(
        [[_session("COM0", _TARGET, "READY"), _session("COM1", _TARGET, "READY")]],
        [_devices()],
    )
    ambiguous, selector, error = case._session_for_device(
        SimpleNamespace(sw=ambiguous_sw, note=lambda *_args: "evidence.txt"),
        _TARGET,
        "session-ambiguous.json",
    )
    assert ambiguous is None and selector is None and error is not None

    actions.clear()

    def control(argv, **_kwargs):
        action = argv[1]
        actions.append(action)
        return subprocess.CompletedProcess(argv, 0, stdout="ok", stderr="")

    monkeypatch.setattr(case.subprocess, "run", control)
    stable_sw = _Sw(
        [
            [_session("COM0", _TARGET, "READY"), _session("COM20", _OTHER, "READY")],
            [
                _session("COM0", _TARGET, "DETACHED", last_error=case._NOT_FOUND),
                _session("COM20", _OTHER, "READY"),
            ],
            [
                _session("COM0", _TARGET, "DETACHED", last_error=case._NOT_FOUND, reprobe_attempts=1),
                _session("COM20", _OTHER, "READY"),
            ],
            [_session("COM0", _TARGET, "READY"), _session("COM20", _OTHER, "READY")],
        ],
        [_devices(), _devices(), _devices(), _devices()],
    )
    stable_report_dir = tmp_path / "stable"
    stable_result = case._run(_ctx(stable_sw, stable_report_dir))
    assert stable_result.verdict == "PASS"
    assert stable_result.reason == 'recovery_source: "unverified-exclusive-bench"'
    assert stable_sw.command_selectors == ["COM0"]
    assert actions == ["disconnect", "reconnect"]
    stable_evidence = _converted_evidence_files(stable_result, stable_report_dir)
    judgment = json.loads(
        (stable_report_dir / stable_evidence["reattach-judgment.json"]).read_text(encoding="utf-8")
    )
    assert judgment["device_by_id"] == _TARGET
    assert judgment["session_selector"] == "COM0"
    assert judgment["retry_attempt_sampled"] is True
    assert len(judgment["recovery_samples"]) == 2
    assert judgment["command"]["status"] == "done"
    command = json.loads(
        (stable_report_dir / stable_evidence["command-after-reattach.json"]).read_text(encoding="utf-8")
    )
    assert command["stdout"] == "I300_USB_REATTACHED"
    assert "manager-devices-before.json" in stable_evidence
    assert "i300-failure-evidence.json" in stable_evidence
    assert "command-after-reattach.json" in stable_evidence

    actions.clear()
    changed_sw = _Sw(
        [
            [_session("COM0", _TARGET, "READY"), _session("COM20", _OTHER, "READY")],
            [
                _session("COM0", _TARGET, "DETACHED", last_error=case._NOT_FOUND),
                _session("COM20", _OTHER, "READY"),
            ],
            [_session("COM0", _TARGET, "READY"), _session("COM20", _OTHER, "READY")],
        ],
        [_devices(), _devices(), _devices(path="COM20-rebound")],
    )
    changed_report_dir = tmp_path / "changed"
    changed_result = case._run(_ctx(changed_sw, changed_report_dir))
    assert changed_result.verdict == "FAIL"
    assert changed_result.reason_code == "manager_device_delta_during_recovery"
    assert changed_sw.command_selectors == []
    assert actions == ["disconnect", "reconnect"]
    changed_evidence = _converted_evidence_files(changed_result, changed_report_dir)
    assert "i300-failure-evidence.json" in changed_evidence


def test_f04_does_not_pass_when_ready_has_no_sampled_automatic_retry(monkeypatch, tmp_path):
    actions: list[str] = []

    def control(argv, **_kwargs):
        actions.append(argv[1])
        return subprocess.CompletedProcess(argv, 0, stdout="ok", stderr="")

    monkeypatch.setattr(case.subprocess, "run", control)
    # NotFound 後直接觀察到 READY，沒有取樣到自動重試；不得 PASS。
    manual_attach_sw = _Sw(
        [
            [_session("COM0", _TARGET, "READY")],
            [_session("COM0", _TARGET, "DETACHED", last_error=case._NOT_FOUND)],
            [_session("COM0", _TARGET, "READY")],
        ],
        [_devices(), _devices(), _devices()],
    )
    report_dir = tmp_path / "manual-attach"
    result = case._run(_ctx(manual_attach_sw, report_dir))
    assert result.verdict == "FAIL"
    assert result.reason_code == "automatic_retry_unproven"
    assert manual_attach_sw.command_selectors == []
    assert actions == ["disconnect", "reconnect"]
    evidence = _converted_evidence_files(result, report_dir)
    failure = json.loads(
        (report_dir / evidence["i300-failure-evidence.json"]).read_text(encoding="utf-8")
    )
    assert failure["device_by_id"] == _TARGET
    assert failure["session"]["last_error"] == case._NOT_FOUND
    assert "session-recovery-samples.json" in evidence


def test_f04_command_failure_result_links_written_json_evidence(monkeypatch, tmp_path):
    def control(argv, **_kwargs):
        return subprocess.CompletedProcess(argv, 0, stdout="ok", stderr="")

    monkeypatch.setattr(case.subprocess, "run", control)
    sessions = [
        [_session("COM0", _TARGET, "READY")],
        [_session("COM0", _TARGET, "DETACHED", last_error=case._NOT_FOUND)],
        [_session("COM0", _TARGET, "DETACHED", last_error=case._NOT_FOUND, reprobe_attempts=1)],
        [_session("COM0", _TARGET, "READY")],
    ]
    sw = _Sw(
        sessions,
        [_devices() for _ in sessions],
        command_result={"status": "failed", "stdout": "target error"},
    )
    report_dir = tmp_path / "command-failed"
    result = case._run(_ctx(sw, report_dir))

    assert result.verdict == "FAIL"
    assert result.reason_code == "command_submit_after_reattach_failed"
    evidence = _converted_evidence_files(result, report_dir)
    command = json.loads(
        (report_dir / evidence["command-after-reattach.json"]).read_text(encoding="utf-8")
    )
    assert command == {"status": "failed", "stdout": "target error"}
    assert "reattach-judgment.json" not in evidence


def test_f04_keeps_snapshot_gap_clock_across_reconnect(monkeypatch, tmp_path):
    class ControlledClock:
        now = 0.0

        def monotonic(self):
            return self.now

        def sleep(self, _seconds):
            self.now += 0.4

    clock = ControlledClock()
    actions: list[str] = []
    snapshot_times: list[float] = []
    original_snapshot = case._manager_snapshot

    def tracked_snapshot(ctx, name, **kwargs):
        result = original_snapshot(ctx, name, **kwargs)
        snapshot_times.append(result[1])
        return result

    def control(argv, **_kwargs):
        actions.append(argv[1])
        if argv[1] == "reconnect":
            clock.now += 0.4
        return subprocess.CompletedProcess(argv, 0, stdout="ok", stderr="")

    monkeypatch.setattr(case.subprocess, "run", control)
    monkeypatch.setattr(case, "_manager_snapshot", tracked_snapshot)
    monkeypatch.setattr(case.time, "monotonic", clock.monotonic)
    monkeypatch.setattr(case.time, "sleep", clock.sleep)
    sessions = [
        [_session("COM0", _TARGET, "READY")],
        [_session("COM0", _TARGET, "READY")],
        [_session("COM0", _TARGET, "READY")],
        [_session("COM0", _TARGET, "DETACHED", last_error=case._NOT_FOUND)],
        [_session("COM0", _TARGET, "DETACHED", last_error=case._NOT_FOUND, reprobe_attempts=1)],
        [_session("COM0", _TARGET, "DETACHED", last_error=case._NOT_FOUND, reprobe_attempts=1)],
        [_session("COM0", _TARGET, "DETACHED", last_error=case._NOT_FOUND, reprobe_attempts=1)],
        [_session("COM0", _TARGET, "READY")],
    ]
    report_dir = tmp_path / "snapshot-gap"
    result = case._run(_ctx(_Sw(sessions, [_devices() for _ in sessions]), report_dir))

    assert result.verdict == "PASS"
    assert clock.now > case._SAMPLE_GAP_LIMIT_S
    snapshot_gaps = [right - left for left, right in zip(snapshot_times, snapshot_times[1:])]
    assert len(snapshot_gaps) == 7
    assert all(gap < case._SAMPLE_GAP_LIMIT_S for gap in snapshot_gaps)
    evidence = _converted_evidence_files(result, report_dir)
    judgment = json.loads(
        (report_dir / evidence["reattach-judgment.json"]).read_text(encoding="utf-8")
    )
    gaps = [sample["sample_gap_s"] for sample in judgment["recovery_samples"]]
    assert len(gaps) == 4
    assert all(gap < case._SAMPLE_GAP_LIMIT_S for gap in gaps)
    assert judgment["retry_attempt_sampled"] is True
    assert actions == ["disconnect", "reconnect"]
