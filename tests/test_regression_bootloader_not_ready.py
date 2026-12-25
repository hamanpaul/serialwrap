"""issue 326 實機案例 ``f9-uboot-interrupt-not-ready`` 的純邏輯替身測試；不接觸 live daemon／UART。

情況表（每列一支測試）：

| 中斷後 session | WAL（進入 U-Boot 之後的 TX） | reset 之後 | 結果 |
|---|---|---|---|
| 過渡 READY → ATTACHED＋BOOTLOADER_STUCK | 只有人類按鍵 | 自動 READY | PASS，不呼叫 recover |
| quiet 還在的過渡 READY 持續 200 s，之後再確認自己收斂為 STUCK | 只有人類按鍵 | 自動 READY | PASS，不呼叫 recover |
| 已確認的 READY | — | — | FAIL `ready_at_bootloader`，收尾仍送 reset |
| 再確認結束（READY＋ready_reconfirm_failed），recover 後 STUCK | 只有人類按鍵 | 自動 READY | PASS，再確認一結束就 recover |
| 一直是過渡 READY，到上限才 recover，之後 STUCK | 只有人類按鍵 | 自動 READY | PASS，recover 恰一次 |
| 一直沒有 BOOTLOADER_STUCK（recover 後也沒有） | — | — | FAIL `bootloader_not_reported` |
| STUCK | 有 ``sh`` 或 ``echo __READY__…`` | — | FAIL `cmd_typed_into_bootloader` |
| STUCK | WAL 讀不到 | — | SKIP `wal_unavailable` |
| STUCK | WAL 沒有進入 U-Boot 的 RX | — | SKIP `uboot_not_in_wal` |
| STUCK | 只有人類按鍵 | 不回 READY | FAIL `not_ready_after_reset`，reset 只送一次 |
| 攔不到 autoboot | — | — | FAIL `autoboot_interrupt_failed`，不送 reset |
"""
from __future__ import annotations

import base64
import sys
from pathlib import Path
from types import SimpleNamespace

import pytest

REPO_ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(REPO_ROOT / "regression"))

from serialwrap_regression import guards, harness  # noqa: E402
from serialwrap_regression.cases import f09_boot_uboot as f9  # noqa: E402

pytestmark = [pytest.mark.core_portable, pytest.mark.memory_only]

CASE_ID = "f9-uboot-interrupt-not-ready"
PENDING = {"state": "READY", "ready_reconfirm_pending": True, "ready_reconfirm_failed": False,
           "boot_quiet_remaining_s": 120.0, "last_error": None}
CONFIRMED = {"state": "READY", "ready_reconfirm_pending": False, "ready_reconfirm_failed": False,
             "boot_quiet_remaining_s": None, "last_error": None}
STUCK = {"state": "ATTACHED", "ready_reconfirm_pending": False, "ready_reconfirm_failed": False,
         "boot_quiet_remaining_s": None, "last_error": "BOOTLOADER_STUCK"}
OTHER = {"state": "ATTACHED", "ready_reconfirm_pending": False, "ready_reconfirm_failed": False,
         "boot_quiet_remaining_s": None, "last_error": "PROMPT_UNAVAILABLE"}
UNCONFIRMED = {"state": "READY", "ready_reconfirm_pending": False, "ready_reconfirm_failed": True,
               "boot_quiet_remaining_s": None, "last_error": None}


class _Clock:
    """案例的等待只推動這個時鐘；不睡真的時間。"""

    def __init__(self) -> None:
        self.now = 1000.0

    def monotonic(self) -> float:
        return self.now

    def sleep(self, seconds: float) -> None:
        self.now += seconds


def _tx(seq: int, payload: bytes) -> dict:
    return {"seq": seq, "dir": "TX", "payload_b64": base64.b64encode(payload).decode("ascii")}


def _rx(seq: int, payload: bytes) -> dict:
    return {**_tx(seq, payload), "dir": "RX"}


# 送 reboot 之前的起點是 100；U-Boot banner 分成兩塊 RX 到達。
BOOT_RX = (_rx(103, b"reboot: Restarting system\r\n\r\nU-Bo"), _rx(104, b"ot 2024.04 (Jan 01 2024)\r\n"))


class _Human:
    def __init__(self, sw: "_Sw", *, autoboot_stops: bool) -> None:
        self.sw = sw
        sw.human = self
        self.autoboot_stops = autoboot_stops
        self.lines: list[str] = []
        self.keys = 0
        self.closed = False

    def open(self, com: str) -> None:
        assert com == "COM0"

    def close(self) -> None:
        self.closed = True

    def send_line(self, text: str) -> None:
        self.lines.append(text)
        if text == "reset":
            self.sw.after_reset = True

    def send_key(self, key: str) -> None:
        assert key == "Enter"
        self.keys += 1

    def capture(self) -> str:
        if self.autoboot_stops and "reboot" in self.lines:
            return "Hit any key to stop autoboot:  0 \r\n=> "
        return "Starting kernel ...\r\n"


class _Sw:
    """``before``：中斷後、recover 之前每次查詢依序回的 session；用完重複最後一個。
    ``after_recover``：recover 之後回的 session。``ready_after_reset``：reset 後是否自動 READY。"""

    def __init__(self, before, *, after_recover=None, records=(), wal_ok=True, ready_after_reset=True,
                 boot_rx=None):
        self.before = list(before)
        self.after_recover = after_recover
        self.records = sorted([*(BOOT_RX if boot_rx is None else boot_rx), *records], key=lambda r: r["seq"])
        self.wal_ok = wal_ok
        self.ready_after_reset = ready_after_reset
        self.recovers = 0
        self.after_reset = False
        self.polls = 0

    def session(self, com: str) -> dict:
        assert com == "COM0"
        if self.after_reset:
            return dict(CONFIRMED if self.ready_after_reset else STUCK)
        if self.recovers and self.after_recover is not None:
            return dict(self.after_recover)
        self.polls += 1
        return dict(self.before[min(self.polls, len(self.before)) - 1])

    def wait_state(self, com: str, want: str, *, timeout_s: float) -> bool:
        return self.session(com).get("state") == want

    def run(self, *args: str) -> dict:
        if args[:2] == ("wal", "current-seq"):
            self.lines_at_baseline = list(self.human.lines)
            return {"ok": True, "seq": 100}
        if args[:2] == ("log", "tail-raw"):
            if not self.wal_ok:
                return {"ok": False}
            start = int(args[args.index("--from-seq") + 1])
            records = [r for r in self.records if r["seq"] > start]
            return {"ok": True, "truncated": False, "wal_file_exists": True, "records": records}
        if args[:2] == ("session", "recover"):
            self.recovers += 1
            self.recover_at = self.clock.now
            return {"ok": True}
        raise AssertionError(args)


class _Proof:
    def __init__(self) -> None:
        self.waited = False

    def wait(self, deadline: float):
        self.waited = True
        return None


def _run(monkeypatch, sw: _Sw, *, autoboot_stops: bool = True):
    clock = _Clock()
    sw.clock = clock
    monkeypatch.setattr(f9, "time", clock)
    monkeypatch.setattr(guards, "time", clock)
    proof = _Proof()
    monkeypatch.setattr(f9, "reboot_proof", SimpleNamespace(
        RebootProof=SimpleNamespace(take=lambda ctx, com: proof),
        reboot_cmd=lambda cfg: str(cfg.get("reboot_cmd") or "reboot"),
    ))
    human = _Human(sw, autoboot_stops=autoboot_stops)
    notes: dict[str, str] = {}

    def note(name: str, content: str) -> str:
        notes[name] = content
        return name

    ctx = SimpleNamespace(
        sw=sw, note=note, notes=notes, human=lambda name, kind: human,
        cfg={"boards": [{"com": "COM0", "platform": "prpl"}], "timeouts": {"boot_wait_s": 240}},
    )
    result = f9.f9_uboot_interrupt_not_ready(ctx)
    return result, human, proof


def test_case_is_registered_for_issue_326():
    case = {c.id: c for c in harness.load_registry()}[CASE_ID]
    assert case.family == "F9"
    assert case.issues == ("#326",)
    assert case.destructive is True
    assert "human_frontend" in case.requires
    assert any("可重開的板子" in hint for hint in case.hints)


def test_daemon_converges_by_itself_passes(monkeypatch):
    sw = _Sw([PENDING, STUCK], records=[_tx(101, b"\r")])
    result, human, proof = _run(monkeypatch, sw)
    assert result.verdict == "PASS", result
    assert sw.recovers == 0
    assert human.lines == ["reboot", "reset"]
    assert proof.waited and human.closed


def test_reconfirm_after_long_quiet_converges_without_recover(monkeypatch):
    """boot quiet 期間（180 s）不得提早 recover：等 daemon 自己的 READY 再確認收斂。"""
    sw = _Sw([PENDING] * 100 + [STUCK], records=[_tx(101, b"\r")])
    result, _human, _proof = _run(monkeypatch, sw)
    assert result.verdict == "PASS", result
    assert sw.recovers == 0


def test_recover_right_after_reconfirm_ends_without_stuck(monkeypatch):
    """再確認已結束（READY＋ready_reconfirm_failed）卻沒有 BOOTLOADER_STUCK：立刻手動 recover，不等到上限。"""
    sw = _Sw([PENDING, UNCONFIRMED], after_recover=STUCK)
    result, _human, _proof = _run(monkeypatch, sw)
    assert result.verdict == "PASS", result
    assert sw.recovers == 1
    assert sw.recover_at < 1000.0 + 240, sw.recover_at


def test_confirmed_ready_at_bootloader_fails(monkeypatch):
    """issue 326 原本的樣子：停在 U-Boot 卻判 READY。收尾仍要把板子 reset 出 U-Boot。"""
    sw = _Sw([PENDING, CONFIRMED])
    result, human, _proof = _run(monkeypatch, sw)
    assert (result.verdict, result.reason_code) == ("FAIL", "ready_at_bootloader"), result
    assert human.lines == ["reboot", "reset"]
    assert human.closed


def test_recover_once_when_daemon_does_not_converge(monkeypatch):
    sw = _Sw([PENDING], after_recover=STUCK)
    result, human, _proof = _run(monkeypatch, sw)
    assert result.verdict == "PASS", result
    assert sw.recovers == 1
    assert human.lines == ["reboot", "reset"]


def test_never_reports_bootloader_stuck_fails(monkeypatch):
    sw = _Sw([PENDING, OTHER], after_recover=OTHER)
    result, _human, _proof = _run(monkeypatch, sw)
    assert (result.verdict, result.reason_code) == ("FAIL", "bootloader_not_reported"), result
    assert sw.recovers == 1


@pytest.mark.parametrize("payload", [b"sh\n", b"echo __READY__deadbeef\n"])
def test_login_step_typed_into_uboot_fails(monkeypatch, payload):
    """U2：看到 bootloader 尾行之後還送 ``post_login_cmd``／ready probe → FAIL。"""
    sw = _Sw([STUCK], records=[_tx(101, b"\r"), _tx(105, payload)])
    result, human, _proof = _run(monkeypatch, sw)
    assert (result.verdict, result.reason_code) == ("FAIL", "cmd_typed_into_bootloader"), result
    assert "seq=105" in result.reason
    assert human.lines == ["reboot", "reset"]


def test_wal_baseline_is_taken_before_reboot(monkeypatch):
    """起點在送 ``reboot`` 之前：板子一進 U-Boot、autoboot 還沒被中斷時送出的登入步驟也要抓到（PR 439 審查）。"""
    sw = _Sw([STUCK], records=[_tx(105, b"sh\n"), _rx(106, b"Hit any key to stop autoboot:  0 \r\n=> ")])
    result, _human, _proof = _run(monkeypatch, sw)
    assert sw.lines_at_baseline == []
    assert (result.verdict, result.reason_code) == ("FAIL", "cmd_typed_into_bootloader"), result


def test_tx_before_uboot_is_not_counted(monkeypatch):
    """重開前（seq ≤ 起點），以及送出 ``reboot`` 後板子還在 Linux 時的 ``sh``，不算打進 U-Boot。"""
    sw = _Sw([STUCK], records=[_tx(99, b"sh\n"), _tx(101, b"\r"), _tx(102, b"sh\n")])
    result, _human, _proof = _run(monkeypatch, sw)
    assert result.verdict == "PASS", result


@pytest.mark.parametrize("line", [b"\r\n=> ", b"\r\nU-Boot> ", b"\r\nHit any key to stop autoboot:  3"])
def test_other_uboot_evidence_starts_the_window(monkeypatch, line):
    sw = _Sw([STUCK], boot_rx=[_rx(103, line)], records=[_tx(104, b"sh\n")])
    result, _human, _proof = _run(monkeypatch, sw)
    assert (result.verdict, result.reason_code) == ("FAIL", "cmd_typed_into_bootloader"), result


def test_uboot_missing_from_wal_is_skip(monkeypatch):
    """WAL 裡找不到進入 U-Boot 的 RX：無法判定從哪裡開始算，不得當成沒有打字而 PASS。"""
    sw = _Sw([STUCK], boot_rx=[_rx(103, b"reboot: Restarting system\r\n")], records=[_tx(104, b"sh\n")])
    result, _human, _proof = _run(monkeypatch, sw)
    assert (result.verdict, result.reason_code) == ("SKIP", "uboot_not_in_wal"), result


def test_wal_unavailable_is_skip(monkeypatch):
    sw = _Sw([STUCK], wal_ok=False)
    result, human, _proof = _run(monkeypatch, sw)
    assert (result.verdict, result.reason_code) == ("SKIP", "wal_unavailable"), result
    assert human.lines == ["reboot", "reset"]


def test_not_ready_after_reset_fails(monkeypatch):
    """U7：reset 離開 U-Boot 後必須自動回 READY；reset 只送一次。"""
    sw = _Sw([STUCK], ready_after_reset=False)
    result, human, _proof = _run(monkeypatch, sw)
    assert (result.verdict, result.reason_code) == ("FAIL", "not_ready_after_reset"), result
    assert human.lines.count("reset") == 1


def test_autoboot_not_interrupted_fails_without_reset(monkeypatch):
    sw = _Sw([STUCK])
    result, human, _proof = _run(monkeypatch, sw, autoboot_stops=False)
    assert (result.verdict, result.reason_code) == ("FAIL", "autoboot_interrupt_failed"), result
    assert "reset" not in human.lines
    assert human.closed
