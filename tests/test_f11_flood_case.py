"""f11 洪水案例：沒有真的觀察到 RX_FLOOD 分類就不能算通過。"""
from __future__ import annotations

import sys
from pathlib import Path
from types import SimpleNamespace

import pytest

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "regression"))

from serialwrap_regression.cases import f11_rx_flood as f11

pytestmark = [pytest.mark.core_portable, pytest.mark.memory_only]


class _Cli:
    rx = 30_000
    live = 30_000
    """洪水在 attach 之後或第 90 秒排空；stuck 時不排空，healed 為假時只有 recover 之後才 READY。"""

    def __init__(self, self_test, attach, *, stuck=False, healed=True, stdout="f11-42-usable", submit_ok=True,
                 status="error"):
        self.self_test, self.attach, self.stuck, self.healed = self_test, attach, stuck, healed
        self.stdout, self.submit_ok, self.flowing, self.status = stdout, submit_ok, False, status

    def session(self, _com):
        flowing = self.flowing and (self.stuck or self.now[0] < 90)
        return {"state": "READY", "rx_bytes_last_10s": self.live if flowing else 0}

    def run(self, *argv, **_kwargs):
        action = argv[1]
        if action == "submit":
            self.flowing = self.submit_ok
            return {"ok": True, "cmd_id": "c1"} if self.submit_ok else {"ok": False, "error_code": "SESSION_BUSY"}
        if action == "cancel":
            self.canceled = True
            return {"ok": True}
        if action == "status":
            return {"ok": True, "command": {"status": self.status}}
        if action == "attach":
            self.flowing = self.stuck
            return self.attach
        if action == "recover":
            self.healed = True
            return {"ok": True}
        self.flowing = self.flowing and self.self_test["classification"] != "OK"
        return {**self.self_test, "session": {"rx_bytes_last_10s": self.rx}}

    def wait_state(self, *_args, **_kwargs):
        return self.healed

    def submit_and_wait(self, *_args):
        return {"status": "done", "stdout": self.stdout}


_FLOOD_TEST = {"classification": "RX_FLOOD"}
_BUSY = {"classification": "SESSION_BUSY"}


def _attach(last_error=None, rx=30_000):
    return {"ok": last_error is None, "error_code": last_error and "SESSION_NOT_READY",
            "session": {"last_error": last_error, "rx_bytes_last_10s": rx}}


def _low(cli):
    """指標只比閾值多一點：判定當下可能還沒越過。"""
    cli.rx = 20_100
    return cli


def _run(monkeypatch, cli):
    now = cli.now = [0.0]
    monkeypatch.setattr(f11, "time", SimpleNamespace(
        monotonic=lambda: now[0], sleep=lambda s: now.__setitem__(0, now[0] + s)))
    ctx = SimpleNamespace(cfg={"boards": [{"com": "COM0"}], "timeouts": {"ready_wait_s": 1}},
                          sw=cli, note=lambda *_a: None)
    return f11.f11_flood_probe_classified(ctx)


def _barely_live(cli):
    """探測前剛過閾值：分類當下可能還沒越過。"""
    cli.live = 20_100
    return cli


@pytest.mark.parametrize(("cli", "verdict", "code"), [
    (_Cli(_FLOOD_TEST, _attach()), "PASS", ""),
    (_Cli(_BUSY, _attach("RX_FLOOD")), "PASS", ""),
    (_Cli(_BUSY, _attach()), "SKIP", "flood_classification_not_observed"),
    (_Cli({"classification": "OK"}, _attach()), "SKIP", "flood_probe_survived"),
    (_Cli({"classification": "TARGET_UNRESPONSIVE"}, _attach(), stuck=True), "FAIL", "flood_misclassified"),
    (_low(_Cli({"classification": "TARGET_UNRESPONSIVE"}, _attach())), "SKIP", "flood_classification_ambiguous"),
    (_Cli(_FLOOD_TEST, _attach(), status="running"), "SKIP", "flood_command_not_finished"),
    (_Cli(_FLOOD_TEST, _attach(), status=None), "SKIP", "flood_command_not_finished"),
    (_Cli(_FLOOD_TEST, _attach(), stdout="echo f11-$((6*7))-usable"), "FAIL", "console_unusable_after_drain"),
    (_Cli(_FLOOD_TEST, _attach("PROMPT_UNAVAILABLE")), "FAIL", "flood_misclassified"),
    (_barely_live(_Cli(_FLOOD_TEST, _attach("PROMPT_UNAVAILABLE"))), "SKIP", "flood_classification_ambiguous"),
    (_Cli(_FLOOD_TEST, _attach("PROMPT_UNAVAILABLE", 0)), "SKIP", "flood_classification_ambiguous"),
    (_Cli(_FLOOD_TEST, _attach(rx=0)), "FAIL", "rx_metric_zero_during_flood"),
    (_Cli(_FLOOD_TEST, {"_rc": 1, "_stderr": "x"}), "FAIL", "attach_response_incomplete"),
    (_Cli(_FLOOD_TEST, _attach(), stuck=True), "FAIL", "flood_not_drained"),
    (_Cli(_FLOOD_TEST, _attach(), healed=False), "FAIL", "not_ready_after_drain"),
    (_Cli(_FLOOD_TEST, _attach(), stdout=""), "FAIL", "console_unusable_after_drain"),
    (_Cli(_FLOOD_TEST, _attach(), submit_ok=False), "FAIL", "submit_precondition_failed"),
    (_Cli(_FLOOD_TEST, _attach("LOGIN_PROMPT_TIMEOUT")), "FAIL", "flood_misclassified"),
    (_Cli(_FLOOD_TEST, _attach("PROMPT_TIMEOUT")), "PASS", ""),
], ids=["self_test_flood", "attach_flood", "only_busy", "probe_survived", "self_test_misleading",
        "barely_over_threshold", "command_running", "status_unknown", "only_echo",
        "attach_misleading", "attach_ambiguous", "attach_after_flood", "metric_zero", "attach_no_response", "never_drains", "needs_recover", "no_roundtrip", "submit_refused", "attach_login_timeout", "attach_leftover_timeout"])
def test_verdict(monkeypatch, cli, verdict, code):
    result = _run(monkeypatch, cli)
    assert (result.verdict, result.reason_code or "") == (verdict, code)


@pytest.mark.parametrize("session_fails", [False, True])
@pytest.mark.parametrize("failing", ["submit", "status"])
def test_lost_reply_still_waits_for_drain(monkeypatch, failing, session_fails):
    cli = _Cli(_FLOOD_TEST, _attach())
    original = cli.run

    def broken(_com):
        raise TimeoutError("session")

    def run(*argv, **kwargs):
        if argv[1] == failing:
            if failing == "submit":
                cli.flowing = True  # daemon 已受理，只是回應遺失
            if session_fails:
                cli.session = broken
            raise TimeoutError(failing)
        return original(*argv, **kwargs)
    cli.run = run
    with pytest.raises(TimeoutError, match=failing):
        _run(monkeypatch, cli)
    assert cli.now[0] >= 100
    assert getattr(cli, "canceled", False) is (failing == "status")


@pytest.mark.parametrize("reply", [{"_rc": 1}, {"ok": False, "error_code": "TIMEOUT", "maybe_sent": True}])
def test_unconfirmed_submit_waits_for_a_possible_flood(monkeypatch, reply):
    cli = _Cli(_FLOOD_TEST, _attach())
    original = cli.run
    cli.run = lambda *argv, **kw: reply if argv[1] == "submit" else original(*argv, **kw)
    result = _run(monkeypatch, cli)
    assert (result.verdict, result.reason_code) == ("FAIL", "submit_precondition_failed")
    assert cli.now[0] >= 100


def test_pending_human_never_floods(monkeypatch):
    cli = _Cli(_FLOOD_TEST, _attach())
    cli.run = lambda *_a, **_k: {"ok": True, "cmd_id": "c1", "status": "pending_human"}
    result = _run(monkeypatch, cli)
    assert (result.verdict, result.reason_code, cli.now[0]) == ("SKIP", "flood_blocked_by_human_line", 0)


def test_unfinished_command_is_canceled(monkeypatch):
    cli = _Cli(_FLOOD_TEST, _attach(), status="accepted")
    assert _run(monkeypatch, cli).reason_code == "flood_command_not_finished" and cli.canceled


def test_self_test_error_code_is_not_a_classification(monkeypatch):
    result = _run(monkeypatch, _Cli({"error_code": "RX_FLOOD", "classification": None}, _attach()))
    assert (result.verdict, result.reason_code) == ("SKIP", "flood_classification_not_observed")
