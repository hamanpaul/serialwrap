"""F4／issue 300 的純邏輯回歸；不接觸 live daemon、COM 或 USB。"""
from __future__ import annotations

import subprocess
import sys
from pathlib import Path
from types import SimpleNamespace

import pytest

REPO_ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(REPO_ROOT / "regression"))

from serialwrap_regression.cases import f04_usb_reattach as case  # noqa: E402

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
    ) -> None:
        self.session_batches = list(sessions)
        self.device_batches = list(devices)
        self.command_selectors: list[str] = []
        self.legacy_session = legacy_session or {}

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
        return {"status": "done", "stdout": "I300_USB_REATTACHED"}


def _ctx(sw: _Sw) -> SimpleNamespace:
    return SimpleNamespace(
        cfg={"com0com_control_argv": ["fake-com0com"], "timeouts": {"ready_wait_s": 180}},
        sw=sw,
        note=lambda *_args: "evidence.txt",
    )


def test_f04_reattach_evidence_and_cleanup_are_bound_to_dut_identity(monkeypatch):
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
    cleanup_result = case._run(_ctx(cleanup_sw))
    assert cleanup_result.verdict == "FAIL"
    assert cleanup_result.reason_code == "com0com_disconnect_failed"
    assert actions == ["disconnect", "reconnect"]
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
    reconnect_result = case._run(_ctx(reconnect_sw))
    assert reconnect_result.verdict == "FAIL"
    assert reconnect_result.reason_code == "com0com_reconnect_failed"
    assert actions == ["disconnect", "reconnect", "reconnect"]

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
    stable_result = case._run(_ctx(stable_sw))
    assert stable_result.verdict == "PASS"
    assert stable_result.reason == 'recovery_source: "unverified-exclusive-bench"'
    assert stable_sw.command_selectors == ["COM0"]
    assert actions == ["disconnect", "reconnect"]
    # READY 會清零 attempts；在此之前須實際取樣到 retry 次數增加。
    assert stable_result.evidence["retry_attempt_sampled"] is True
    assert len(stable_result.evidence["recovery_samples"]) == 2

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
    changed_result = case._run(_ctx(changed_sw))
    assert changed_result.verdict == "FAIL"
    assert changed_result.reason_code == "manager_device_delta_during_recovery"
    assert changed_sw.command_selectors == []
    assert actions == ["disconnect", "reconnect"]


def test_f04_does_not_pass_when_ready_has_no_sampled_automatic_retry(monkeypatch):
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
    result = case._run(_ctx(manual_attach_sw))
    assert result.verdict == "FAIL"
    assert result.reason_code == "automatic_retry_unproven"
    assert manual_attach_sw.command_selectors == []
    assert actions == ["disconnect", "reconnect"]


def test_f04_keeps_snapshot_gap_clock_across_reconnect(monkeypatch):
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

    def tracked_snapshot(ctx, name):
        result = original_snapshot(ctx, name)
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
    result = case._run(_ctx(_Sw(sessions, [_devices() for _ in sessions])))

    assert result.verdict == "PASS"
    assert clock.now > case._SAMPLE_GAP_LIMIT_S
    snapshot_gaps = [right - left for left, right in zip(snapshot_times, snapshot_times[1:])]
    assert len(snapshot_gaps) == 7
    assert all(gap < case._SAMPLE_GAP_LIMIT_S for gap in snapshot_gaps)
    gaps = [sample["sample_gap_s"] for sample in result.evidence["recovery_samples"]]
    assert len(gaps) == 4
    assert all(gap < case._SAMPLE_GAP_LIMIT_S for gap in gaps)
    assert result.evidence["retry_attempt_sampled"] is True
    assert actions == ["disconnect", "reconnect"]
