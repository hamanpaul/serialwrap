"""F5 案例無論判定結果，都要清掉自己打在板端的半行。

daemon 會把沒按 Enter 的半行視為 human 仍在使用，擋下後續 agent 命令；
案例失敗時若不清行，同一塊板的後續案例會跟著失敗。
"""

from __future__ import annotations

from types import SimpleNamespace

import pytest

from regression.serialwrap_regression.cases import f05_console_coexist as f5

pytestmark = [pytest.mark.core_portable, pytest.mark.memory_only]


class _Human:
    def __init__(self, pane: str, *, broken: str = "") -> None:
        self.pane, self.broken, self.calls = pane, broken, []

    def open(self, com: str) -> None:
        self.calls.append(("open", com))

    def send_text(self, text: str) -> None:
        self.calls.append(("text", text))

    def send_key(self, key: str) -> None:
        self.calls.append(("key", key))
        if key == self.broken:
            raise RuntimeError("human frontend 已消失")

    def capture(self) -> str:
        if self.broken == "capture":
            raise RuntimeError("擷取失敗")
        return self.pane

    def alive(self) -> bool:
        return self.broken != "dead"

    def close(self) -> None:
        self.calls.append(("close", ""))
        if self.broken == "close":
            raise RuntimeError("關閉失敗")


def _ctx(human: _Human) -> SimpleNamespace:
    sw = SimpleNamespace(
        run=lambda *args: {"cmd_id": "c1"},
        submit_and_wait=lambda com, cmd, cmd_timeout: {"status": "done", "stdout": cmd.split()[-1]},
    )
    return SimpleNamespace(cfg={"boards": [{"com": "COM0"}]}, human=lambda *args: human,
                           note=lambda name, text: name, sw=sw)


CASES = [f5.f5_raw_ownership_survives_agent_rounds, f5.f5_deferred_bytes_flushed]


@pytest.fixture(autouse=True)
def _fast(monkeypatch):
    monkeypatch.setattr(f5.time, "sleep", lambda seconds: None)
    monkeypatch.setattr(f5, "_console_list", lambda ctx, com: [{"interactive_owner": True}])
    monkeypatch.setattr(f5, "_await_terminal", lambda ctx, cmd_id, timeout_s: {"status": "done"})


@pytest.mark.parametrize("case", CASES)
@pytest.mark.parametrize("pane,verdict", [("# echo", "PASS"), ("# ec", "FAIL")])
def test_typed_line_is_cleared_for_every_verdict(case, pane, verdict):
    human = _Human(pane)
    assert case(_ctx(human)).verdict == verdict
    assert human.calls[-2:] == [("key", "C-u"), ("close", "")]


@pytest.mark.parametrize("case", CASES)
def test_typed_line_is_cleared_when_capture_raises(case):
    human = _Human("", broken="capture")
    with pytest.raises(RuntimeError, match="擷取失敗"):
        case(_ctx(human))
    assert human.calls[-2:] == [("key", "C-u"), ("close", "")]


@pytest.mark.parametrize("case", CASES)
@pytest.mark.parametrize("broken", ["C-u", "dead", "close"])
def test_cleanup_failure_turns_pass_into_fail(case, broken):
    human = _Human("# echo", broken=broken)
    result = case(_ctx(human))
    assert (result.verdict, result.reason_code) == ("FAIL", "console_cleanup_failed")
    assert human.calls[-1] == ("close", "")


@pytest.mark.parametrize("case,reason_code", list(zip(CASES, ["raw_fallback_linebuffer", "deferred_bytes_lost"])))
@pytest.mark.parametrize("broken", ["C-u", "dead", "close"])
def test_cleanup_failure_keeps_original_failure(case, reason_code, broken):
    human = _Human("# ec", broken=broken)
    result = case(_ctx(human))
    assert (result.verdict, result.reason_code) == ("FAIL", reason_code)
    assert human.calls[-1] == ("close", "")


@pytest.mark.parametrize("case", CASES)
def test_close_failure_does_not_replace_original_exception(case, monkeypatch):
    human = _Human("", broken="close")

    def capture():
        raise ValueError("擷取失敗")

    monkeypatch.setattr(human, "capture", capture)
    with pytest.raises(ValueError, match="擷取失敗"):
        case(_ctx(human))


@pytest.mark.parametrize("case", CASES)
def test_nothing_is_sent_when_no_text_was_typed(case, monkeypatch):
    monkeypatch.setattr(f5, "_console_list", lambda ctx, com: [])
    human = _Human("")
    assert case(_ctx(human)).verdict == "FAIL"
    assert human.calls == [("open", "COM0"), ("close", "")]
