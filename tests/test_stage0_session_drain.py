"""tests/test_stage0_session_drain.py — SC-04b Session Drain、release／attach 交接回應、drain 診斷欄位、BC-03 中止映射、SC-11 有序關機測試。"""
from __future__ import annotations

import json
import os
import threading
import time
from pathlib import Path
from typing import Any

import pytest
import sw_core.constants as const
import sw_core.session_manager as sm_mod
from wait_limits import EVENT_WAIT_S, GATE_HOLD_S, join_or_fail, wait_until

pytestmark = [pytest.mark.core_portable, pytest.mark.memory_only]

# 嘗試自 stage0_fakes 匯入；若該模組尚未由 T01 建立，提供本地替身以確保 collection 成功且紅燈為預期行為
try:
    from stage0_fakes import FakePort, make_manager, make_profile, make_service, wal_records
except ImportError:
    try:
        from tests.stage0_fakes import FakePort, make_manager, make_profile, make_service, wal_records
    except ImportError:
        class FakePort:
            """SerialPort 介面替身。"""
            def __init__(self, write_results: list[Any] | None = None, *, block: threading.Event | None = None) -> None:
                self.writes: list[bytes] = []
                self.close_calls: int = 0
                self.opened: bool = True
                self.write_results = list(write_results) if write_results is not None else None
                self.block = block

            def open(self) -> None:
                self.opened = True

            def configure(self, profile: Any) -> None:
                pass

            def read(self, max_bytes: int = 8192) -> bytes:
                return b""

            def write(self, payload: bytes, *, cancel: threading.Event | None = None) -> Any:
                if self.block is not None:
                    self.block.wait()
                self.writes.append(bytes(payload))
                if self.write_results:
                    res = self.write_results.pop(0)
                    if isinstance(res, BaseException):
                        raise res
                    return res
                try:
                    from sw_core.serial_port import TxResult
                    return TxResult("completed", len(payload), len(payload))
                except (ImportError, AttributeError):
                    return len(payload)

            def close(self) -> None:
                self.close_calls += 1
                self.opened = False

            def set_baud(self, baud: int) -> None:
                pass

            def is_alive(self) -> bool:
                return self.opened

            def fileno(self) -> int | None:
                return None

        def make_profile(name: str = "p", com: str = "COM0", by_id: str = "/dev/serial/by-id/X", *, platform: str = "prpl"):
            from sw_core.config import SessionProfile, UartProfile
            return SessionProfile(profile_name=name, com=com, act_no=1, alias="lab+1", device_by_id=by_id, platform=platform, uart=UartProfile())

        def make_manager(tmp_path: Path, profiles: list[Any], *, wal: Any = None):
            from sw_core.wal import WalWriter
            from sw_core.session_manager import SessionManager
            w = wal or WalWriter(wal_dir=str(tmp_path / "wal"))
            return SessionManager(profiles, w, on_ready=lambda _s: None, on_detached=lambda _s: None, state_path=str(tmp_path / "state.json"))

        def make_service(*_args: Any, **_kwargs: Any):
            raise RuntimeError("stage0_fakes.make_service 未載入")

        def wal_records(wal: Any) -> list[dict[str, Any]]:
            wal_file = Path(wal.wal_path)
            if not wal_file.exists():
                return []
            records = []
            with open(wal_file, "r", encoding="utf-8") as f:
                for line in f:
                    line = line.strip()
                    if line:
                        records.append(json.loads(line))
            return records

BY_ID = "/dev/serial/by-id/X"


@pytest.fixture
def short_drain(monkeypatch):
    monkeypatch.setattr(const, "DRAIN_TIMEOUT_MS", 150, raising=False)
    monkeypatch.setattr(sm_mod, "DRAIN_TIMEOUT_MS", 150, raising=False)


@pytest.fixture
def long_drain(monkeypatch):
    """把產品 drain 期限拉到遠大於外層安全網：斷言只能經「直接取得回條」的路徑成立，
    不會因逾時後的遲到回條而通過，也不會因機器忙超過 3 秒而誤判為 DRAIN_STALLED。"""
    monkeypatch.setattr(const, "DRAIN_TIMEOUT_MS", int(GATE_HOLD_S * 1000))
    monkeypatch.setattr(sm_mod, "DRAIN_TIMEOUT_MS", int(GATE_HOLD_S * 1000))


def _ready_with_port(tmp_path, port):
    from sw_core.uart_io import UARTBridge
    from sw_core.config import UartProfile
    mgr = make_manager(tmp_path, [make_profile(by_id=BY_ID)])
    s = mgr.get_session("COM0")
    b = UARTBridge(com="COM0", device_path="fake", profile=UartProfile(), wal=mgr._wal)
    b._serial = port
    b._serial_fd = None
    with mgr._lock:
        s.bridge = b
        s.state = "READY"
        s.bridge_generation = 4
    return mgr, s, b


def test_release_transitions_recovering_then_released(tmp_path):
    gate = threading.Event()
    port = FakePort(block=gate)
    mgr, s, b = _ready_with_port(tmp_path, port)
    t = threading.Thread(target=lambda: b.send_bytes(b"abc", source="agent:x", cmd_id="c1"), daemon=True)
    t.start()
    time.sleep(0.05)
    out: dict = {}
    rt = threading.Thread(target=lambda: out.update(mgr.release_device("COM0")), daemon=True)
    rt.start()
    time.sleep(0.05)
    assert mgr.get_session("COM0").state == "RECOVERING"
    assert BY_ID in mgr._released_by_ids
    gate.set()
    # release_device 的 drain deadline 本身就是 3 秒；join 另留 2 秒供排程及 state persistence 收尾。
    rt.join(const.DRAIN_TIMEOUT_MS / 1000 + 2.0)
    t.join(EVENT_WAIT_S)
    assert not rt.is_alive(), "release_device 未在 drain 上限與收尾裕度內返回"
    assert not t.is_alive(), "UART writer 在 release_device 返回後仍存活"
    assert out.get("ok") is True, f"release_device thread 未回傳成功結果：{out!r}"
    assert mgr.get_session("COM0").state == "RELEASED"
    assert port.close_calls == 1
    state = json.load(open(mgr._state_path, encoding="utf-8"))
    assert "p:COM0" in state["released"]


def test_release_drain_timeout_shape(tmp_path, short_drain):
    gate = threading.Event()
    port = FakePort(block=gate)
    mgr, s, b = _ready_with_port(tmp_path, port)
    threading.Thread(target=lambda: b.send_bytes(b"abc", source="agent:x"), daemon=True).start()
    time.sleep(0.05)
    r = mgr.release_device("COM0")
    assert {k: r[k] for k in ("ok", "error_code", "drain_stalled", "drain_timeout_epoch")} == {
        "ok": False, "error_code": "DRAIN_STALLED", "drain_stalled": True, "drain_timeout_epoch": 4}
    assert r["session"]["state"] == "RECOVERING" and r["session"]["drain_stalled"] is True
    r2 = mgr.release_device("COM0")
    assert r2["error_code"] == "DRAIN_STALLED"
    a = mgr.attach_device("COM0")
    assert a["ok"] is False and a["error_code"] == "SESSION_RECOVERING"
    recovery = mgr.recover_session("COM0")
    assert recovery["ok"] is False and recovery["error_code"] == "SESSION_RECOVERING"
    gate.set()
    wait_until(lambda: mgr.get_session("COM0").state == "RELEASED")
    assert mgr.get_session("COM0").state == "RELEASED"
    assert mgr.get_session("COM0").to_public_dict()["drain_stalled"] is False
    assert mgr.get_session("COM0").to_public_dict()["drain_timeout_epoch"] == 4
    assert mgr.release_device("COM0")["already_released"] is True
    assert port.close_calls == 1


def test_public_dict_drain_fields_follow_capture(tmp_path):
    mgr = make_manager(tmp_path, [make_profile(by_id=BY_ID)])
    keys = list(mgr.get_session("COM0").to_public_dict().keys())
    i = keys.index("capture")
    assert keys[i + 1:i + 3] == ["drain_stalled", "drain_timeout_epoch"]
    d = mgr.get_session("COM0").to_public_dict()
    assert d["drain_stalled"] is False and d["drain_timeout_epoch"] is None


@pytest.mark.parametrize("account,expected", [
    ((5, False), "COMMAND_ABORTED_IN_FLIGHT"),     # 全數寫出後被中止
    ((2, False), "COMMAND_ABORTED_IN_FLIGHT"),     # 部分寫出
    ((2, True), "COMMAND_ABORTED_IN_FLIGHT"),      # 已確認 2 bytes 後結果不明
    ((0, True), "SEND_FAILED"),
    ((0, False), "FLUSHED_BY_RECOVERY"),
])
def test_bc03_abort_mapping(tmp_path, account, expected):
    mgr, s, b = _ready_with_port(tmp_path, FakePort())
    if not hasattr(b, "_tx_accounts"):
        b._tx_accounts = {}
    if account != (0, False):
        b._tx_accounts["c1"] = account                # 預填 T06 的累計表（公開路徑：_map_aborted_result 經 tx_account 讀取）
    res = mgr._map_aborted_result("c1", {"ok": False}, bridge=b, aborted_by_drain=True)
    assert res["ok"] is False and res["error_code"] == expected
    if expected == "COMMAND_ABORTED_IN_FLIGHT":
        metas = [r for r in wal_records(mgr._wal) if r["dir"] == "META"]
        assert metas[-1]["meta"]["event"] == "command_aborted_in_flight"
        assert metas[-1]["cmd_id"] == "c1" and metas[-1]["meta"]["confirmed_tx_bytes"] == account[0]


def test_bridge_down_goes_recovering_then_attaching(tmp_path, long_drain):
    gate = threading.Event()
    port = FakePort(block=gate)
    mgr, s, b = _ready_with_port(tmp_path, port)
    mgr._devices[BY_ID] = object()
    t = threading.Thread(target=lambda: b.send_bytes(b"abc", source="agent:x"), daemon=True)
    t.start()
    time.sleep(0.05)
    spawned = []
    mgr._spawn_attach = lambda by_id: spawned.append(by_id)
    th = threading.Thread(target=lambda: mgr._handle_bridge_down(s.session_id, b, "io error"), daemon=True)
    th.start()
    time.sleep(0.05)
    assert mgr.get_session("COM0").state == "RECOVERING"
    gate.set()
    join_or_fail(th)
    join_or_fail(t)
    assert mgr.get_session("COM0").state == "ATTACHING"
    assert len(spawned) == 1


def test_device_removed_goes_recovering_then_detached(tmp_path, long_drain):
    gate = threading.Event()
    port = FakePort(block=gate)
    mgr, s, b = _ready_with_port(tmp_path, port)
    t = threading.Thread(target=lambda: b.send_bytes(b"abc", source="agent:x"), daemon=True)
    t.start()
    time.sleep(0.05)
    th = threading.Thread(target=lambda: mgr._detach_by_id(BY_ID, reason="DEVICE_REMOVED"), daemon=True)
    th.start()
    time.sleep(0.05)
    assert mgr.get_session("COM0").state == "RECOVERING"
    gate.set()
    join_or_fail(th)
    join_or_fail(t)
    assert mgr.get_session("COM0").state == "DETACHED"
    assert mgr.get_session("COM0").last_error == "DEVICE_REMOVED"


def test_clear_and_bind_use_recovering_during_drain(tmp_path, long_drain):
    gate = threading.Event()
    port = FakePort(block=gate)
    mgr, s, b = _ready_with_port(tmp_path, port)
    t = threading.Thread(target=lambda: b.send_bytes(b"abc", source="agent:x"), daemon=True)
    t.start()
    time.sleep(0.05)
    cleared: list[dict[str, Any]] = []
    th = threading.Thread(target=lambda: cleared.append(mgr.clear_session("COM0")), daemon=True)
    th.start()
    time.sleep(0.05)
    assert mgr.get_session("COM0").state == "RECOVERING"
    gate.set()
    join_or_fail(th)
    join_or_fail(t)
    # 產品 drain 期限已拉長：回傳 ok 才代表直接取得回條，而不是逾時改走 DRAIN_STALLED。
    assert cleared and cleared[0].get("ok") is True, cleared

    gate2 = threading.Event()
    port2 = FakePort(block=gate2)
    mgr, s, b = _ready_with_port(tmp_path, port2)
    t2 = threading.Thread(target=lambda: b.send_bytes(b"abc", source="agent:x"), daemon=True)
    t2.start()
    time.sleep(0.05)
    bound: list[dict[str, Any]] = []
    th2 = threading.Thread(
        target=lambda: bound.append(mgr.bind_session("COM0", "/dev/serial/by-id/NEW")), daemon=True
    )
    th2.start()
    time.sleep(0.05)
    assert mgr.get_session("COM0").state == "RECOVERING"
    gate2.set()
    join_or_fail(th2)
    join_or_fail(t2)
    assert bound and bound[0].get("ok") is True, bound


def test_duplicate_release_starts_single_drain(tmp_path):
    gate = threading.Event()
    port = FakePort(block=gate)
    mgr, s, b = _ready_with_port(tmp_path, port)
    calls = []
    # spy on bridge.begin_drain
    b.begin_drain = lambda *args, **kwargs: calls.append(args)
    t1 = threading.Thread(target=lambda: mgr.release_device("COM0"), daemon=True)
    t2 = threading.Thread(target=lambda: mgr.release_device("COM0"), daemon=True)
    t1.start()
    t2.start()
    time.sleep(0.05)
    gate.set()
    join_or_fail(t1)
    join_or_fail(t2)
    assert len(calls) == 1


def test_no_reopen_before_receipt(tmp_path, long_drain):
    gate = threading.Event()
    port = FakePort(block=gate)
    mgr, s, b = _ready_with_port(tmp_path, port)
    t = threading.Thread(target=lambda: b.send_bytes(b"abc", source="agent:x"), daemon=True)
    t.start()
    time.sleep(0.05)
    released: list[dict[str, Any]] = []
    rt = threading.Thread(target=lambda: released.append(mgr.release_device("COM0")), daemon=True)
    rt.start()
    time.sleep(0.05)
    assert hasattr(mgr, "_draining_by_ids") and BY_ID in mgr._draining_by_ids
    old_bridge = s.bridge
    mgr._attach_by_id(BY_ID)
    assert s.bridge is old_bridge or s.bridge is None
    gate.set()
    join_or_fail(rt)
    join_or_fail(t)
    assert released and released[0].get("ok") is True, released


def test_direct_bridge_stop_timeout_blocks_reopen(tmp_path, short_drain):
    gate = threading.Event()
    port = FakePort(block=gate)
    mgr, s, b = _ready_with_port(tmp_path, port)
    threading.Thread(target=lambda: b.send_bytes(b"abc", source="agent:x"), daemon=True).start()
    time.sleep(0.05)
    # 觸發 attach 失敗收尾逾時
    mgr._handle_bridge_down(s.session_id, b, "attach failed")
    assert hasattr(mgr, "_draining_by_ids") and BY_ID in mgr._draining_by_ids
    created = []
    original_spawn_attach = mgr._spawn_attach
    mgr._attach_by_id = lambda by_id: created.append(by_id)
    original_spawn_attach(BY_ID)
    assert len(created) == 0
    assert BY_ID not in mgr._attach_inflight
    gate.set()


def test_failed_close_receipt_keeps_recovering(tmp_path):
    class ErrorClosePort(FakePort):
        def close(self):
            super().close()
            raise OSError("close failed")

    port = ErrorClosePort()
    mgr, s, b = _ready_with_port(tmp_path, port)
    r = mgr.release_device("COM0")
    assert r["ok"] is False and r["error_code"] == "DRAIN_STALLED"
    assert mgr.get_session("COM0").state == "RECOVERING"
    assert getattr(mgr.get_session("COM0"), "drain_stalled", False) is True
    assert getattr(mgr.get_session("COM0"), "_pending_drain", None) is not None
    att = mgr.attach_device("COM0")
    assert att["ok"] is False and att["error_code"] == "SESSION_RECOVERING"


def test_release_drain_deadline_includes_lock_wait(tmp_path, short_drain):
    gate = threading.Event()
    port = FakePort(block=gate)
    mgr, s, b = _ready_with_port(tmp_path, port)
    threading.Thread(target=lambda: b.send_bytes(b"abc", source="agent:x"), daemon=True).start()
    time.sleep(0.05)
    lock_held = threading.Event()

    def hold_lock():
        with mgr._lock:
            lock_held.set()
            time.sleep(0.3)

    threading.Thread(target=hold_lock, daemon=True).start()
    assert lock_held.wait(EVENT_WAIT_S)
    t0 = time.monotonic()
    r = mgr.release_device("COM0")
    elapsed = time.monotonic() - t0
    assert r["error_code"] == "DRAIN_STALLED"
    assert r["drain_stalled"] is True
    assert r["drain_timeout_epoch"] == 4
    assert elapsed < 0.4, f"elapsed {elapsed}s >= 0.4s (舊實作 finish 才起算)"
    assert port.close_calls == 0
    assert mgr.attach_device("COM0")["error_code"] == "SESSION_RECOVERING"
    gate.set()
    wait_until(lambda: mgr.get_session("COM0").state == "RELEASED")
    assert mgr.get_session("COM0").state == "RELEASED"
    assert port.close_calls == 1


def test_release_waits_for_inflight_attach_handle_receipt(tmp_path, monkeypatch, long_drain):
    from sw_core.device_watcher import DeviceInfo
    from sw_core.uart_io import DrainReceipt
    import sw_core.uart_io as uart_io

    mgr, session, _old_bridge = _ready_with_port(tmp_path, FakePort())
    monkeypatch.setattr(uart_io, "open_serial_port", lambda *_args, **_kwargs: FakePort())
    session.bridge = None
    session.state = "DETACHED"
    mgr._devices[BY_ID] = DeviceInfo(by_id=BY_ID, real_path="/dev/fake-uart")
    probe_started = threading.Event()
    probe_continue = threading.Event()
    drain_started = threading.Event()
    finish_entered = threading.Event()
    close_receipt = threading.Event()

    class AttachingBridge:
        def __init__(self, *_args: Any, **_kwargs: Any) -> None:
            self.frozen = False
            self.begin_calls = 0
            self.finish_calls = 0
            self.writes: list[bytes] = []
            self.vtty_path = None

        def start(self) -> None:
            return None

        def rx_total_bytes(self) -> int:
            return 0

        def send_command(self, command: str, **_kwargs: Any) -> None:
            if self.frozen:
                raise RuntimeError("bridge drain 已凍結 TX")
            self.writes.append(command.encode())

        def list_consoles(self) -> list[dict[str, Any]]:
            return []

        def begin_drain(self, *_args: Any, **_kwargs: Any) -> None:
            self.begin_calls += 1
            self.frozen = True
            drain_started.set()

        def finish_drain(self, _timeout_s: float, **_kwargs: Any) -> Any | None:
            self.finish_calls += 1
            finish_entered.set()
            if not close_receipt.wait(GATE_HOLD_S):
                return None
            return DrainReceipt(
                epoch=session.bridge_generation,
                handle_closed=True,
                reader_stopped=True,
                writer_converged=True,
                tx_in_flight=None,
                unrecorded=(),
                preserved=None,
                error=None,
            )

    bridge = AttachingBridge()
    monkeypatch.setattr(sm_mod, "UARTBridge", lambda *_args, **_kwargs: bridge)

    def blocked_probe(_bridge: AttachingBridge, _profile: Any) -> tuple[bool, str]:
        probe_started.set()
        assert probe_continue.wait(GATE_HOLD_S)
        with pytest.raises(RuntimeError, match="drain 已凍結 TX"):
            _bridge.send_command("echo late probe")
        return False, "PROMPT_TIMEOUT"

    monkeypatch.setattr(sm_mod, "probe_ready", blocked_probe)
    monkeypatch.setattr(mgr, "_refine_probe_failure", lambda *_args: ("PROMPT_TIMEOUT", None))
    attach = threading.Thread(target=mgr._attach_by_id, args=(BY_ID,), daemon=True)
    attach.start()
    assert probe_started.wait(EVENT_WAIT_S)

    release_result: dict[str, Any] = {}
    release_done = threading.Event()

    def release() -> None:
        release_result.update(mgr.release_device("COM0"))
        release_done.set()

    release_thread = threading.Thread(target=release, daemon=True)
    release_thread.start()
    assert drain_started.wait(EVENT_WAIT_S)
    assert finish_entered.wait(EVENT_WAIT_S), "release 未走到等待關閉回條"
    # 判準：此處要求「仍在阻塞」，沒有完成事件可等；已先等到明確的進入阻塞點事件，短觀察窗只用來確認
    assert not release_done.wait(0.05)
    close_receipt.set()
    assert release_done.wait(EVENT_WAIT_S)
    assert release_result["ok"] is True
    assert mgr.get_session("COM0").state == "RELEASED"

    probe_continue.set()
    join_or_fail(release_thread)
    attach.join(EVENT_WAIT_S)
    assert not attach.is_alive()
    assert bridge.begin_calls == 1 and bridge.finish_calls == 1
    assert bridge.writes == []
    assert mgr.get_session("COM0").state == "RELEASED"


def test_aborted_command_not_resent(tmp_path):
    port = FakePort()
    mgr, s, b = _ready_with_port(tmp_path, port)
    b.send_bytes(b"TEST_PAYLOAD", source="agent:x", cmd_id="c_abort")
    mgr.release_device("COM0")
    tx_entries = [r for r in wal_records(mgr._wal) if r.get("dir") == "TX" and r.get("cmd_id") == "c_abort"]
    assert len(tx_entries) == 1
    assert [w for w in port.writes if b"TEST_PAYLOAD" in w] == [b"TEST_PAYLOAD"]


def test_drain_abort_mapping_survives_settle_race(tmp_path):
    mgr, s, b = _ready_with_port(tmp_path, FakePort())
    if not hasattr(b, "_tx_accounts"):
        b._tx_accounts = {}
    b._tx_accounts["c_done"] = (10, False)
    b._tx_accounts["c_fg"] = (2, False)
    settled = []
    orig_settle = getattr(b, "tx_settle", lambda c: b._tx_accounts.pop(c, None))
    b.tx_settle = lambda c: (settled.append(c), orig_settle(c))
    barrier = threading.Barrier(2)
    t1 = threading.Thread(target=lambda: (barrier.wait(), b.tx_settle("c_done")), daemon=True)
    out = {}
    t2 = threading.Thread(target=lambda: (barrier.wait(), out.update(mgr._map_aborted_result("c_fg", {"ok": False}, bridge=b, aborted_by_drain=True))), daemon=True)
    t1.start()
    t2.start()
    join_or_fail(t1)
    join_or_fail(t2)
    assert out.get("error_code") == "COMMAND_ABORTED_IN_FLIGHT"
    metas = [r for r in wal_records(mgr._wal) if r.get("dir") == "META"]
    assert metas[-1]["meta"]["confirmed_tx_bytes"] == 2
    assert "c_fg" not in b._tx_accounts
    assert "c_done" not in b._tx_accounts
    assert "c_fg" not in settled


def test_running_command_aborted_by_release_records_code(tmp_path):
    mgr, s, b = _ready_with_port(tmp_path, FakePort())
    if not hasattr(b, "_tx_accounts"):
        b._tx_accounts = {}
    b._tx_accounts["c_long"] = (1, False)
    from sw_core.session_manager import _ForegroundOperation
    s._foreground_operation = _ForegroundOperation(
        session_id=s.session_id,
        token=object(),
        bridge=b,
        bridge_generation=s.bridge_generation,
        kind="command",
        cmd_id="c_long",
    )
    t0 = time.monotonic()
    mgr.release_device("COM0")
    res = mgr._map_aborted_result("c_long", {"ok": False}, bridge=b, aborted_by_drain=True)
    assert time.monotonic() - t0 < 1.0
    assert res["error_code"] == "COMMAND_ABORTED_IN_FLIGHT"


def test_late_completion_does_not_touch_new_session(tmp_path):
    mgr, s, b = _ready_with_port(tmp_path, FakePort())
    old_gen = s.bridge_generation
    from sw_core.session_manager import _ForegroundOperation
    old_op = _ForegroundOperation(session_id=s.session_id, token=object(), bridge=b, bridge_generation=old_gen, cmd_id="old_c")
    s._foreground_operation = old_op
    mgr.release_device("COM0")
    mgr.attach_device("COM0")
    s.state = "READY"
    s.bridge_generation = old_gen + 1
    with mgr._lock:
        assert s._foreground_operation is not old_op
        assert s.bridge_generation != old_op.bridge_generation
    if not hasattr(b, "_tx_accounts"):
        b._tx_accounts = {}
    b._tx_accounts["old_c"] = (1, False)
    res = mgr._map_aborted_result("old_c", {"ok": False}, bridge=b, aborted_by_drain=True)
    assert res["error_code"] in {"COMMAND_ABORTED_IN_FLIGHT", "FLUSHED_BY_RECOVERY"}
    assert s.state == "READY"


def test_reject_paths_have_zero_side_effects(tmp_path, short_drain):
    gate = threading.Event()
    port = FakePort(block=gate)
    mgr, s, b = _ready_with_port(tmp_path, port)
    writer = threading.Thread(target=lambda: b.send_bytes(b"abc", source="agent:x"), daemon=True)
    writer.start()
    time.sleep(0.05)
    r1 = mgr.release_device("COM0")
    tx_before = len([r for r in wal_records(mgr._wal) if r.get("dir") == "TX"])
    port.writes.clear()
    state_mtime = os.path.getmtime(mgr._state_path)
    a = mgr.attach_device("COM0")
    assert a["ok"] is False and a["error_code"] == "SESSION_RECOVERING"
    r2 = mgr.release_device("COM0")
    assert r2["ok"] is False and r2["error_code"] == "DRAIN_STALLED"
    assert port.writes == []
    assert len([r for r in wal_records(mgr._wal) if r.get("dir") == "TX"]) == tx_before
    assert os.path.getmtime(mgr._state_path) == state_mtime
    gate.set()
    join_or_fail(writer)


def test_shutdown_drains_then_closes_wal(tmp_path):
    svc = make_service(tmp_path, ready=["COM0"], port=FakePort())
    mgr = svc._sessions
    s = mgr.get_session("COM0")
    b = s.bridge
    call_order = []
    original_begin_drain = b.begin_drain
    original_finish_drain = b.finish_drain

    def tracked_begin_drain(*args, **kwargs):
        call_order.append("begin_drain")
        return original_begin_drain(*args, **kwargs)

    def tracked_finish_drain(*args, **kwargs):
        call_order.append("finish_drain")
        return original_finish_drain(*args, **kwargs)

    b.begin_drain = tracked_begin_drain
    b.finish_drain = tracked_finish_drain
    orig_shutdown_drain = mgr.shutdown_drain
    def tracked_shutdown_drain(*args, **kwargs):
        result = orig_shutdown_drain(*args, **kwargs)
        assert result == {"graceful": True, "stalled": []}
        return result
    mgr.shutdown_drain = tracked_shutdown_drain
    orig_close = svc._wal.close
    svc._wal.close = lambda: (call_order.append("wal_close"), orig_close())
    svc._running = True
    svc.stop()
    assert call_order == ["begin_drain", "finish_drain", "wal_close"]


def test_shutdown_gate_blocks_hotplug_after_drain_start(tmp_path):
    mgr, s, b = _ready_with_port(tmp_path, FakePort())
    spy_called = []

    def on_first_drain(*args, **kwargs):
        spy_called.append(1)
        mgr._spawn_attach(r"/s/by-id/usb-NEW")

    mgr._begin_drain_locked = on_first_drain
    mgr.begin_shutdown()
    with pytest.raises(RuntimeError, match="daemon stopping"):
        mgr.attach_device("COM0")
    res = mgr.shutdown_drain()
    assert res == {"graceful": True, "stalled": []}
    assert r"/s/by-id/usb-NEW" not in mgr._sessions


def test_clear_during_shutdown_raises_daemon_stopping(tmp_path):
    """#97（parity-amendments-2026-10-26，#81 特性測試）：shutdown 中 session.clear → RuntimeError("daemon stopping")
    （service framing 轉 EXCEPTION）；RELEASED 早退仍先於 stopping 判定。"""
    mgr = make_manager(tmp_path, [make_profile(by_id=BY_ID)])
    mgr.begin_shutdown()
    with pytest.raises(RuntimeError, match="daemon stopping"):
        mgr.clear_session("COM0")
    s = mgr.get_session("COM0")
    with mgr._lock:
        s.state = "RELEASED"
    res = mgr.clear_session("COM0")
    assert res["ok"] is True and res["released"] is True


def test_device_attach_during_shutdown_raises_daemon_stopping(tmp_path):
    """#97（#81 特性測試）：shutdown 中 device.attach → RuntimeError("daemon stopping")，不 spawn attach。"""
    mgr = make_manager(tmp_path, [make_profile(by_id=BY_ID)])
    mgr.begin_shutdown()
    with pytest.raises(RuntimeError, match="daemon stopping"):
        mgr.attach_device("COM0")
    assert BY_ID not in mgr._attach_inflight


def test_dynamic_attach_skipped_during_shutdown_or_drain(tmp_path):
    """#97（#81 特性測試）：shutdown 或該 by_id drain 中，動態 attach 不建立 session、不開埠。"""
    from sw_core.config import ProfileTemplate
    from sw_core.device_watcher import DeviceInfo
    from sw_core.wal import WalWriter
    from sw_core.session_manager import SessionManager

    templates = [ProfileTemplate(profile_name="others-template", platform="passthrough", ready_probe="")]
    for mode in ("shutdown", "drain"):
        root = tmp_path / mode
        root.mkdir()
        mgr = SessionManager(
            [],
            WalWriter(wal_dir=str(root / "wal")),
            templates=templates,
            on_ready=lambda _s: None,
            on_detached=lambda _s: None,
            state_path=str(root / "state.json"),
        )
        by_id = "/dev/serial/by-id/usb-NEW"
        with mgr._lock:
            mgr._devices[by_id] = DeviceInfo(by_id=by_id, real_path=str(root / "missing-tty"))
            if mode == "drain":
                mgr._draining_by_ids[by_id] = object()
        if mode == "shutdown":
            mgr.begin_shutdown()
        mgr._attach_by_id_dynamic(by_id)
        assert mgr.list_sessions() == []
        assert by_id not in mgr._attach_ops and by_id not in mgr._preopened_ports


def test_shutdown_waits_inflight_attach_before_wal_close(tmp_path, monkeypatch):
    from sw_core.device_watcher import DeviceInfo
    import sw_core.uart_io as uart_io

    service = make_service(tmp_path, ready=["COM0"])
    manager = service._sessions
    session = manager.get_session("COM0")
    assert session is not None
    by_id = session.profile.device_by_id
    session.bridge = None
    session.state = "DETACHED"
    manager._devices[by_id] = DeviceInfo(by_id=by_id, real_path=str(tmp_path / "fake-uart"))

    port_open_started = threading.Event()
    allow_port_open = threading.Event()
    attach_finished = threading.Event()
    stop_finished = threading.Event()
    order: list[str] = []
    stop_errors: list[BaseException] = []

    class BlockingPort(FakePort):
        def open(self):
            port_open_started.set()
            if not allow_port_open.wait(GATE_HOLD_S):
                raise TimeoutError("測試未釋放隔離 serial port open")
            super().open()

    port = BlockingPort()
    monkeypatch.setattr(uart_io, "open_serial_port", lambda *_args, **_kwargs: port)

    original_attach = manager._attach_by_id

    def tracked_attach(target_by_id: str) -> None:
        try:
            original_attach(target_by_id)
        finally:
            order.append("attach_done")
            attach_finished.set()

    monkeypatch.setattr(manager, "_attach_by_id", tracked_attach)
    original_close = service._wal.close

    def tracked_wal_close() -> None:
        assert attach_finished.is_set(), "WAL 在 production attach thread 收尾前關閉"
        assert not manager._attach_inflight, "WAL 關閉時 attach 仍被標記為在途"
        assert not manager._attach_ops, "WAL 關閉時仍有 UART 開埠操作"
        assert not manager._active_attach_ops, "WAL 關閉時仍有 worker 持有 UART handle"
        assert not manager._preopened_ports, "WAL 關閉時仍有未消費的 UART handle"
        assert port.close_calls == 1, "WAL 關閉前預開 UART handle 必須恰好收回一次"
        order.append("wal_close")
        original_close()

    service._wal.close = tracked_wal_close
    service._running = True
    manager._spawn_attach(by_id)
    assert port_open_started.wait(EVENT_WAIT_S), "production _attach_by_id 未進入隔離 port.open"
    attach_worker = manager._attach_threads[by_id]
    shutdown_waiting = threading.Event()
    real_join = attach_worker.join

    def observed_join(timeout: float | None = None) -> None:
        shutdown_waiting.set()
        real_join(timeout)

    attach_worker.join = observed_join

    def stop_service() -> None:
        try:
            service.stop()
        except BaseException as exc:  # noqa: BLE001 — 由主測試執行緒斷言
            stop_errors.append(exc)
        finally:
            stop_finished.set()

    stopper = threading.Thread(target=stop_service, daemon=True)
    stopper.start()
    try:
        assert shutdown_waiting.wait(EVENT_WAIT_S), "shutdown 未走到等待 attach worker"
        # 判準：此處要求「仍在阻塞」，沒有完成事件可等；已先等到明確的進入阻塞點事件，短觀察窗只用來確認
        assert not stop_finished.wait(0.05), "shutdown 未等待被 gate 阻塞的獨占開埠"
    finally:
        allow_port_open.set()
        stopper.join(6.0)

    assert not stopper.is_alive(), "service.stop 未在 attach 收尾後完成"
    assert not stop_errors, stop_errors
    assert attach_finished.is_set()
    assert order == ["attach_done", "wal_close"]
    assert port.writes == [], "shutdown 後不得送出 attach probe"
    assert port.close_calls == 1
    assert service._wal.closed is True


def test_shutdown_timeout_is_reported_not_graceful(tmp_path):
    gate = threading.Event()
    port = FakePort(block=gate)
    mgr, s, b = _ready_with_port(tmp_path, port)
    threading.Thread(target=lambda: b.send_bytes(b"abc", source="agent:x"), daemon=True).start()
    time.sleep(0.05)
    t0 = time.monotonic()
    res = mgr.shutdown_drain(total_timeout_s=0.2)
    elapsed = time.monotonic() - t0
    assert elapsed < 5.5
    assert res["graceful"] is False
    assert s.session_id in res["stalled"]
    assert getattr(mgr._wal, "closed", False) is False


def test_release_persist_failure_keeps_blocking(tmp_path, monkeypatch, long_drain):
    gate = threading.Event()
    port = FakePort(block=gate)
    mgr, s, b = _ready_with_port(tmp_path, port)
    t = threading.Thread(target=lambda: b.send_bytes(b"abc", source="agent:x"), daemon=True)
    t.start()
    time.sleep(0.05)
    monkeypatch.setattr(mgr, "_save_state", lambda: (_ for _ in ()).throw(OSError("disk error")))
    out: dict = {}

    def do_release():
        try:
            mgr.release_device("COM0")
        except OSError as e:
            out["err"] = str(e)

    rt = threading.Thread(target=do_release, daemon=True)
    rt.start()
    time.sleep(0.05)
    assert mgr.get_session("COM0").state == "RECOVERING"
    assert "err" not in out
    gate.set()
    join_or_fail(rt)
    join_or_fail(t)
    assert out.get("err") == "disk error"
    assert mgr.get_session("COM0").state == "RELEASED"
    assert BY_ID in mgr._released_by_ids
    mgr._spawn_attach(BY_ID)
    assert mgr.get_session("COM0").bridge is None


def test_release_persist_failure_retried(tmp_path, monkeypatch):
    """第一次 RELEASED state.json 寫入失敗後，下次 release 會接手重試。"""
    mgr = make_manager(tmp_path, [make_profile(by_id=BY_ID)])
    session = mgr.get_session("COM0")
    original_save = mgr._save_state
    save_calls = 0

    def fail_once() -> None:
        nonlocal save_calls
        save_calls += 1
        if save_calls == 1:
            raise OSError("disk error")
        original_save()

    monkeypatch.setattr(mgr, "_save_state", fail_once)
    with pytest.raises(OSError, match="disk error"):
        mgr.release_device("COM0")

    assert session.state == "RELEASED"
    assert session._release_persist_pending is True
    assert BY_ID in mgr._released_by_ids

    response = mgr.release_device("COM0")
    assert response["ok"] is True and response["already_released"] is True
    assert session._release_persist_pending is False
    assert save_calls == 2
    saved = json.loads(Path(mgr._state_path).read_text(encoding="utf-8"))
    assert saved["released"][session.session_id]["by_id"] == BY_ID


def test_duplicate_release_waits_for_persist_completion(tmp_path, monkeypatch):
    mgr, _session, _bridge = _ready_with_port(tmp_path, FakePort())
    save_started = threading.Event()
    allow_save = threading.Event()
    original_save = mgr._save_state
    calls = 0

    def blocked_save() -> None:
        nonlocal calls
        calls += 1
        if calls == 1:
            save_started.set()
            assert allow_save.wait(GATE_HOLD_S)
        original_save()

    monkeypatch.setattr(mgr, "_save_state", blocked_save)
    results: dict[str, Any] = {}
    first = threading.Thread(target=lambda: results.update(first=mgr.release_device("COM0")), daemon=True)
    first.start()
    assert save_started.wait(EVENT_WAIT_S)

    persist_event = mgr._release_persist_events[_session.session_id]
    second_waiting = threading.Event()
    real_wait = persist_event.wait

    def observed_wait(timeout: float | None = None) -> bool:
        second_waiting.set()
        return real_wait(timeout)

    persist_event.wait = observed_wait

    second_done = threading.Event()

    def duplicate_release() -> None:
        results["second"] = mgr.release_device("COM0")
        second_done.set()

    second = threading.Thread(target=duplicate_release, daemon=True)
    second.start()
    assert second_waiting.wait(EVENT_WAIT_S), "第二個 release 未走到等待首個持久化"
    # 判準：此處要求「仍在阻塞」，沒有完成事件可等；已先等到明確的進入阻塞點事件，短觀察窗只用來確認
    assert not second_done.wait(0.05)
    allow_save.set()
    first.join(EVENT_WAIT_S)
    second.join(EVENT_WAIT_S)
    assert not first.is_alive() and not second.is_alive()
    assert results["first"]["ok"] is True
    assert results["second"]["ok"] is True and results["second"]["already_released"] is True
    assert calls == 1
