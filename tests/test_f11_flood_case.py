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
    """前兩次讀 session 是前置與洪水建立，之後依序給洪水中與排空後的指標。"""

    def __init__(self, self_test, attach):
        self.replies = {"self-test": self_test, "attach": attach}
        self.attached = False

    def session(self, _com):
        return {"state": "READY", "rx_bytes_last_10s": 0 if self.attached else 30_000}

    def run(self, *argv, **_kwargs):
        if argv[1] == "attach":
            self.attached = True
        return self.replies.get(argv[1], {"ok": True})

    def wait_state(self, *_args, **_kwargs):
        return True

    def submit_and_wait(self, *_args):
        return {"status": "done"}


_BUSY = {"classification": "SESSION_BUSY"}
_READY = {"ok": True, "session": {"state": "READY", "last_error": None, "rx_bytes_last_10s": 30_000}}
_FLOOD = {"ok": False, "error_code": "SESSION_NOT_READY",
          "session": {"last_error": "RX_FLOOD", "rx_bytes_last_10s": 30_000}}


@pytest.mark.parametrize(("self_test", "attach", "verdict", "code"), [
    ({"classification": "RX_FLOOD"}, _READY, "PASS", ""),
    (_BUSY, _FLOOD, "PASS", ""),
    (_BUSY, _READY, "SKIP", "flood_classification_not_observed"),
    ({"classification": "OK"}, _READY, "SKIP", "flood_probe_survived"),
    ({"classification": "TARGET_UNRESPONSIVE"}, _READY, "FAIL", "flood_misclassified"),
], ids=["self_test_flood", "attach_flood", "only_busy", "probe_survived", "misclassified"])
def test_verdict_needs_observed_classification(monkeypatch, self_test, attach, verdict, code):
    monkeypatch.setattr(f11.time, "sleep", lambda _s: None)
    ctx = SimpleNamespace(cfg={"boards": [{"com": "COM0"}], "timeouts": {"ready_wait_s": 1}},
                          sw=_Cli(self_test, attach), note=lambda *_a: None)
    result = f11.f11_flood_probe_classified(ctx)
    assert (result.verdict, result.reason_code or "") == (verdict, code)
