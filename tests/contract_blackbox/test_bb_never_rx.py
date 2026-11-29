"""p287 BC-11：Rust daemon 對自 attach 起零 raw RX 的 probe 失敗補上 detail。"""
from __future__ import annotations

import base64
import time

import pytest

from bb_faketarget import FakeTarget
from bb_p7 import wait_state

pytestmark = [pytest.mark.rust_only, pytest.mark.posix_only, pytest.mark.posix_pty, pytest.mark.process_rpc]


def _row(p7, selector: str = "COM0") -> dict:
    rc, result = p7.cli("session", "list")
    assert rc == 0 and result, (rc, result)
    return next(row for row in result["sessions"] if row["com"] == selector)


def _raw_rx_bytes(p7) -> int:
    return sum(
        len(base64.b64decode(row["payload_b64"], validate=True))
        for row in p7.wal_records("COM0", limit=2000)
        if row.get("dir") == "RX"
    )


def _stall_meta_count(p7) -> int:
    return sum(
        1
        for row in p7.wal_records("COM0", limit=2000)
        if row.get("dir") == "META"
        and (row.get("meta") or {}).get("event") == "transport_stall_suspected"
    )


def _wait_attached_probe_failure(p7) -> dict:
    row = wait_state(p7.env, "COM0", "ATTACHED", timeout_s=40.0)
    deadline = time.monotonic() + 5.0
    while row.get("last_error") != "PROMPT_UNAVAILABLE":
        assert time.monotonic() < deadline, f"probe failure 未公開：{row!r}"
        time.sleep(0.1)
        row = _row(p7)
    return row


def test_silent_attach_surfaces_direction_detail(p7, tmp_path):
    """真 PTY 從 daemon 啟動前即靜默；證明 TX、零 RX、detail、RPC 回應與無 STALL META。"""
    target = FakeTarget(
        tmp_path / "silent",
        login_steps=[{"expect": "__never__", "respond": ""}],
    )
    tx_mark = target.rx_mark()
    p7.start("probe_shell", [target])
    initial = _wait_attached_probe_failure(p7)

    sent = target.rx_log_since(tx_mark)
    assert sent.count(b"\n") >= 1, f"probe host TX 未送達 PTY DUT 端：{sent!r}"
    assert _raw_rx_bytes(p7) == 0, "靜默 PTY 不得產生任何 raw RX WAL bytes"
    detail = initial.get("last_error_detail")
    assert isinstance(detail, str) and "/dev/pts/" in detail, initial
    assert (initial.get("state"), initial.get("last_error")) == ("ATTACHED", "PROMPT_UNAVAILABLE"), initial

    rc, response = p7.cli("session", "attach", "--selector", "COM0", timeout_s=45.0)
    assert rc == 2 and response, (rc, response)
    assert (response.get("ok"), response.get("error_code"), response.get("last_error")) == (
        False,
        "SESSION_NOT_READY",
        "PROMPT_UNAVAILABLE",
    ), response
    assert response.get("last_error_detail") == response.get("session", {}).get("last_error_detail"), response
    assert response.get("last_error_detail") == detail, response
    listed = _row(p7)
    assert listed.get("last_error_detail") == detail, listed
    assert listed.get("last_error") == "PROMPT_UNAVAILABLE" and listed.get("state") == "ATTACHED", listed
    assert _raw_rx_bytes(p7) == 0, "第二次靜默 probe 仍不得產生 raw RX"
    assert _stall_meta_count(p7) == 0, "never-RX 不得寫 transport_stall_suspected META"
    assert "host TX → DUT RX" in detail and "DUT TX → host RX" in detail, detail
    assert "零 RX 無法單獨判定" in detail and "baud 不符時不會是零 RX" not in detail, detail


def test_rx_without_prompt_does_not_claim_never_rx(p7, tmp_path):
    """真 PTY 回傳一個非 prompt raw byte；即使登入 probe 失敗也不得稱為 never-RX。"""
    target = FakeTarget(
        tmp_path / "noise",
        login_steps=[
            {"expect": "", "respond": "\x00"},
            {"expect": "__never__", "respond": ""},
        ],
    )
    p7.start("probe_shell", [target])
    row = _wait_attached_probe_failure(p7)

    assert (row.get("state"), row.get("last_error")) == ("ATTACHED", "PROMPT_UNAVAILABLE"), row
    assert _raw_rx_bytes(p7) >= 1, "至少一個原始 RX byte 必須到達 WAL"
    detail = row.get("last_error_detail")
    assert detail is None or "自 attach 起未收到任何 RX 位元組" not in detail, row
