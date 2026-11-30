from __future__ import annotations

import pytest

pytestmark = [pytest.mark.core_portable, pytest.mark.memory_only]

from contract_blackbox.p7_login_oracle import (
    assert_login_window,
    login_window_bounds,
    login_window_problems,
)


def _row(seq: int, direction: str, source: str, payload: bytes) -> dict:
    import base64

    return {
        "seq": seq,
        "mono_ts_ns": seq * 1000,
        "dir": direction,
        "source": source,
        "payload_b64": base64.b64encode(payload).decode("ascii"),
    }


def _login_rows() -> list[dict]:
    return [
        _row(10, "TX", "system", b"root\n"),
        _row(11, "TX", "human:console-1", b"HUMAN_DURING_LOGIN_P7\n"),
        _row(12, "TX", "system", b"pw\n"),
        _row(13, "TX", "system", b"echo __READY__abc123\n"),
        _row(14, "RX", "system", b"__READY__abc123\r\nroot@fake:~# "),
    ]


def test_login_window_oracle_rejects_synthetic_agent_tx():
    rows = _login_rows()
    assert login_window_problems(rows, login_start_seq=10, ready_seq=14, human_payload=b"HUMAN_DURING_LOGIN_P7\n") == []
    mutated = rows[:2] + [_row(12, "TX", "agent:mutation", b"echo forbidden\n")] + rows[2:]
    with pytest.raises(AssertionError, match="agent TX"):
        assert_login_window(mutated, login_start_seq=10, ready_seq=14, human_payload=b"HUMAN_DURING_LOGIN_P7\n")


def test_login_window_oracle_waits_for_probe_nonce_across_rx_chunks():
    rows = [
        _row(10, "TX", "system", b"root\n"),
        _row(11, "TX", "human:console-1", b"HUMAN_DURING_LOGIN_P7\n"),
        _row(12, "TX", "system", b"pw\n"),
        _row(13, "TX", "system", b"echo __READY__abc123\n"),
        # 舊 prompt 不得結束登入窗口；probe nonce 跨 RX chunk 才回應。
        _row(14, "RX", "system", b"root@fake:~# "),
        _row(15, "TX", "agent:mutation", b"echo forbidden\n"),
        _row(16, "RX", "system", b"__READY__abc"),
        _row(17, "RX", "system", b"123\r\nroot@fake:~# "),
    ]
    start, ready = login_window_bounds(
        rows,
        after_seq=0,
        username=b"root\n",
        ready_prompt=b"root@fake:~# ",
    )
    assert (start, ready) == (10, 17), "窗口端點須位於 nonce 後的 prompt"
    problems = login_window_problems(
        rows,
        login_start_seq=start,
        ready_seq=ready,
        human_payload=b"HUMAN_DURING_LOGIN_P7\n",
    )
    assert any("agent TX" in problem for problem in problems), (
        "probe TX → 舊 prompt RX → agent TX → 分段 nonce 回應必須判紅"
    )


def test_login_window_oracle_rejects_swallowed_human_bytes():
    rows = [row for row in _login_rows() if row["source"] != "human:console-1"]
    with pytest.raises(AssertionError, match="human TX"):
        assert_login_window(rows, login_start_seq=10, ready_seq=14, human_payload=b"HUMAN_DURING_LOGIN_P7\n")

    missing_mono = [dict(row) for row in _login_rows()]
    missing_mono[2].pop("mono_ts_ns")
    with pytest.raises(AssertionError, match="mono_ts_ns"):
        assert_login_window(
            missing_mono, login_start_seq=10, ready_seq=14,
            human_payload=b"HUMAN_DURING_LOGIN_P7\n",
        )


def test_login_window_oracle_rust_bc20_requires_deferred_human_after_ready():
    """BC-20（擁有者 2026-11-30 裁決）：Rust 的 human 輸入延到 READY 後恰送一次。"""
    human = b"HUMAN_DURING_LOGIN_P7\n"
    deferred = [row for row in _login_rows() if row["seq"] != 11] + [_row(15, "TX", "human:console-1", human)]
    assert login_window_problems(
        deferred, login_start_seq=10, ready_seq=14, human_payload=human, human_after_ready=True,
    ) == []
    with pytest.raises(AssertionError, match="登入窗口不得送出延後的 human TX"):
        assert_login_window(_login_rows(), login_start_seq=10, ready_seq=14, human_payload=human, human_after_ready=True)
    missing = [row for row in _login_rows() if row["seq"] != 11]
    with pytest.raises(AssertionError, match="READY 後須恰記錄一次延後的 human TX"):
        assert_login_window(missing, login_start_seq=10, ready_seq=14, human_payload=human, human_after_ready=True)
    twice = deferred + [_row(16, "TX", "human:console-1", human)]
    with pytest.raises(AssertionError, match="READY 後須恰記錄一次延後的 human TX"):
        assert_login_window(twice, login_start_seq=10, ready_seq=14, human_payload=human, human_after_ready=True)
