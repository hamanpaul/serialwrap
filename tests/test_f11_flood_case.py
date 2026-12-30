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
    """洪水在 attach 之後排空；stuck 時不排空，healed 為假時只有 recover 之後才 READY。"""

    def __init__(self, self_test, attach, *, stuck=False, healed=True, stdout="f11-console-usable", submit_ok=True):
        self.self_test, self.attach, self.stuck, self.healed = self_test, attach, stuck, healed
        self.stdout, self.submit_ok, self.flowing = stdout, submit_ok, False

    def session(self, _com):
        return {"state": "READY", "rx_bytes_last_10s": 30_000 if self.flowing else 0}

    def run(self, *argv, **_kwargs):
        action = argv[1]
        if action == "submit":
            self.flowing = self.submit_ok
            return {"ok": self.submit_ok, "cmd_id": "c1"}
        if action == "status":
            return {"ok": True, "command": {"status": "error"}}
        if action == "attach":
            self.flowing = self.stuck
            return self.attach
        if action == "recover":
            self.healed = True
            return {"ok": True}
        self.flowing = self.flowing and self.self_test["classification"] != "OK"
        return self.self_test

    def wait_state(self, *_args, **_kwargs):
        return self.healed

    def submit_and_wait(self, *_args):
        return {"status": "done", "stdout": self.stdout}


_FLOOD_TEST = {"classification": "RX_FLOOD"}
_BUSY = {"classification": "SESSION_BUSY"}


def _attach(last_error=None):
    return {"ok": last_error is None, "error_code": last_error and "SESSION_NOT_READY",
            "session": {"last_error": last_error, "rx_bytes_last_10s": 30_000}}


@pytest.mark.parametrize(("cli", "verdict", "code"), [
    (_Cli(_FLOOD_TEST, _attach()), "PASS", ""),
    (_Cli(_BUSY, _attach("RX_FLOOD")), "PASS", ""),
    (_Cli(_BUSY, _attach()), "SKIP", "flood_classification_not_observed"),
    (_Cli({"classification": "OK"}, _attach()), "SKIP", "flood_probe_survived"),
    (_Cli({"classification": "TARGET_UNRESPONSIVE"}, _attach(), stuck=True), "FAIL", "flood_misclassified"),
    (_Cli(_FLOOD_TEST, _attach("PROMPT_UNAVAILABLE")), "FAIL", "flood_misclassified"),
    (_Cli(_FLOOD_TEST, _attach(), stuck=True), "FAIL", "flood_not_drained"),
    (_Cli(_FLOOD_TEST, _attach(), healed=False), "FAIL", "not_ready_after_drain"),
    (_Cli(_FLOOD_TEST, _attach(), stdout=""), "FAIL", "console_unusable_after_drain"),
    (_Cli(_FLOOD_TEST, _attach(), submit_ok=False), "FAIL", "submit_precondition_failed"),
], ids=["self_test_flood", "attach_flood", "only_busy", "probe_survived", "self_test_misleading",
        "attach_misleading", "never_drains", "needs_recover", "no_roundtrip", "submit_refused"])
def test_verdict(monkeypatch, cli, verdict, code):
    now = [0.0]
    monkeypatch.setattr(f11, "time", SimpleNamespace(
        monotonic=lambda: now[0], sleep=lambda s: now.__setitem__(0, now[0] + s)))
    ctx = SimpleNamespace(cfg={"boards": [{"com": "COM0"}], "timeouts": {"ready_wait_s": 1}},
                          sw=cli, note=lambda *_a: None)
    result = f11.f11_flood_probe_classified(ctx)
    assert (result.verdict, result.reason_code or "") == (verdict, code)
