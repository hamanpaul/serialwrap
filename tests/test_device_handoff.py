import os
import tempfile
import unittest
from pathlib import Path

from sw_core.config import SessionProfile, UartProfile
from sw_core.device_watcher import DeviceInfo
from sw_core.session_manager import SessionManager
from sw_core.uart_io import DrainReceipt
import sw_core.session_manager as sm_mod
from sw_core.wal import WalWriter


import pytest
from wait_limits import EVENT_WAIT_S, GATE_HOLD_S

pytestmark = [pytest.mark.core_portable, pytest.mark.memory_only]


class _Base(unittest.TestCase):
    def setUp(self) -> None:
        self._tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self._tmp.cleanup)
        self._old_state_path = sm_mod.STATE_PATH
        sm_mod.STATE_PATH = str(Path(self._tmp.name) / "state.json")
        self.addCleanup(lambda: setattr(sm_mod, "STATE_PATH", self._old_state_path))

    def _make_profile(self, name: str, com: str, alias: str, by_id: str) -> SessionProfile:
        return SessionProfile(
            profile_name=name, com=com, act_no=1, alias=alias,
            device_by_id=by_id, platform="prpl", uart=UartProfile(),
        )

    def _mgr(self, profiles):
        return SessionManager(
            profiles, WalWriter(wal_dir=self._tmp.name),
            on_ready=lambda _s: None, on_detached=lambda _s: None,
        )


import threading
import unittest.mock as mock


class TestReleasedStateFields(_Base):
    def test_session_has_released_fields_and_set(self) -> None:
        mgr = self._mgr([self._make_profile("p", "COM0", "lab+1", "/dev/serial/by-id/orig")])
        session = mgr.get_session("COM0")
        assert session is not None
        self.assertIsNone(session.released_by)
        self.assertIsNone(session.released_at)
        self.assertIsNone(session.released_reason)
        self.assertEqual(mgr._released_by_ids, set())


class TestSpawnAttachGuard(_Base):
    def test_spawn_attach_skips_released_by_id(self) -> None:
        by_id = "/dev/serial/by-id/orig"
        mgr = self._mgr([self._make_profile("p", "COM0", "lab+1", by_id)])
        with mgr._lock:
            mgr._released_by_ids.add(by_id)
        with mock.patch.object(mgr, "_attach_by_id") as attach_by_id:
            mgr._spawn_attach(by_id)
        # released guard 下 _spawn_attach 同步早退、不起 thread，無需等待
        attach_by_id.assert_not_called()
        self.assertNotIn(by_id, mgr._attach_inflight)

    def test_spawn_attach_runs_for_non_released_by_id(self) -> None:
        by_id = "/dev/serial/by-id/orig"
        mgr = self._mgr([self._make_profile("p", "COM0", "lab+1", by_id)])
        called = threading.Event()
        with mock.patch.object(mgr, "_attach_by_id", side_effect=lambda *a, **k: called.set()) as attach_by_id:
            mgr._spawn_attach(by_id)
            self.assertTrue(called.wait(timeout=EVENT_WAIT_S))  # deterministic：等事件而非賭時序
        attach_by_id.assert_called_once_with(by_id)


class TestDropConsolesDetach(_Base):
    def test_detach_drop_consoles_closes_and_does_not_stash(self) -> None:
        mgr = self._mgr([self._make_profile("p", "COM0", "lab+1", "/dev/serial/by-id/orig")])
        session = mgr.get_session("COM0")
        assert session is not None
        bridge = mock.MagicMock()
        bridge.stop.return_value = None
        session.bridge = bridge
        session.state = "READY"
        with mgr._lock:
            mgr._detach_session_locked(session, reason="RELEASED", drop_consoles=True)
        bridge.stop.assert_called_once_with(preserve_consoles=False)
        self.assertIsNone(session.retained_consoles)
        self.assertIsNone(session.bridge)

    def test_detach_default_preserves_consoles(self) -> None:
        mgr = self._mgr([self._make_profile("p", "COM0", "lab+1", "/dev/serial/by-id/orig")])
        session = mgr.get_session("COM0")
        assert session is not None
        bridge = mock.MagicMock()
        bridge.stop.return_value = None
        session.bridge = bridge
        session.state = "READY"
        with mgr._lock:
            mgr._detach_session_locked(session, reason="X")
        bridge.stop.assert_called_once_with(preserve_consoles=True)


class TestClearSessionReleasedGuard(_Base):
    def test_clear_on_released_session_is_noop(self) -> None:
        by_id = "/dev/serial/by-id/orig"
        mgr = self._mgr([self._make_profile("p", "COM0", "lab+1", by_id)])
        session = mgr.get_session("COM0")
        assert session is not None
        with mgr._lock:
            mgr._devices = {by_id: DeviceInfo(by_id=by_id, real_path="/dev/ttyUSB0")}
            mgr._released_by_ids.add(by_id)
            session.state = "RELEASED"
        with mock.patch.object(mgr, "_spawn_attach") as spawn_attach:
            resp = mgr.clear_session("COM0")
        self.assertTrue(resp["ok"])
        self.assertTrue(resp.get("released"))
        self.assertEqual(session.state, "RELEASED")
        spawn_attach.assert_not_called()


class TestReleaseDevice(_Base):
    def test_release_clean_slate_and_provenance(self) -> None:
        by_id = "/dev/serial/by-id/orig"
        mgr = self._mgr([self._make_profile("p", "COM0", "lab+1", by_id)])
        session = mgr.get_session("COM0")
        assert session is not None
        bridge = mock.MagicMock()
        bridge.finish_drain.return_value = DrainReceipt(
            epoch=0,
            handle_closed=True,
            reader_stopped=True,
            writer_converged=True,
            tx_in_flight=None,
            unrecorded=(),
            preserved=None,
            error=None,
        )
        bridge.list_consoles.return_value = [{"client_id": "c1"}]
        session.bridge = bridge
        session.state = "READY"
        with mgr._lock:
            mgr._devices = {by_id: DeviceInfo(by_id=by_id, real_path="/dev/ttyUSB0")}

        resp = mgr.release_device("COM0", source="agent:flash", reason="flash CC2674")

        self.assertTrue(resp["ok"])
        self.assertEqual(session.state, "RELEASED")
        self.assertEqual(session.released_by, "agent:flash")
        self.assertIsNotNone(session.released_at)
        self.assertEqual(session.released_reason, "flash CC2674")
        self.assertIn(by_id, mgr._released_by_ids)
        self.assertIsNone(session.retained_consoles)
        bridge.begin_drain.assert_called_once()
        self.assertFalse(bridge.begin_drain.call_args.kwargs["preserve_consoles"])
        bridge.finish_drain.assert_called_once()
        bridge.stop.assert_not_called()

    def test_release_idempotent(self) -> None:
        by_id = "/dev/serial/by-id/orig"
        mgr = self._mgr([self._make_profile("p", "COM0", "lab+1", by_id)])
        session = mgr.get_session("COM0")
        assert session is not None
        with mgr._lock:
            session.state = "RELEASED"
            mgr._released_by_ids.add(by_id)
        resp = mgr.release_device("COM0")
        self.assertTrue(resp["ok"])
        self.assertTrue(resp.get("already_released"))

    def test_release_session_not_found(self) -> None:
        mgr = self._mgr([self._make_profile("p", "COM0", "lab+1", "/dev/serial/by-id/orig")])
        resp = mgr.release_device("COM9")
        self.assertFalse(resp["ok"])
        self.assertEqual(resp["error_code"], "SESSION_NOT_FOUND")


class TestProbeExternalHolder(_Base):
    def test_probe_detects_holder_in_fake_proc(self) -> None:
        mgr = self._mgr([self._make_profile("p", "COM0", "lab+1", "/dev/serial/by-id/orig")])
        proc = Path(self._tmp.name) / "proc"
        (proc / "1234" / "fd").mkdir(parents=True)
        # #R2：以真實暫存檔的 inode 當作 fd stat 替身，不依賴 Windows symlink 權限。
        dev = Path(self._tmp.name) / "dev" / "ttyUSB9"
        dev.parent.mkdir(parents=True)
        dev.write_bytes(b"")
        (proc / "1234" / "fd" / "5").touch()
        target_stat = dev.stat()
        # 釘 POSIX procfs 分支：probe_holders 在 os.name == "nt" 時直接回 unsupported（見 test_holder_probe_portability.py）
        with mock.patch.object(os, "name", "posix"), \
             mock.patch.object(os, "getuid", return_value=1000, create=True), \
             mock.patch("sw_core.serial_port.os.stat", return_value=target_stat):
            res = mgr._probe_external_holder(str(dev), _proc_root=str(proc))
        self.assertEqual(res["pids"], [1234])
        self.assertEqual(res["holder"], 1234)

    def test_probe_no_holder(self) -> None:
        mgr = self._mgr([self._make_profile("p", "COM0", "lab+1", "/dev/serial/by-id/orig")])
        proc = Path(self._tmp.name) / "proc"
        (proc / "1234" / "fd").mkdir(parents=True)
        (proc / "1234" / "fd" / "5").touch()
        with mock.patch.object(os, "name", "posix"):
            res = mgr._probe_external_holder("/dev/ttyUSB9", _proc_root=str(proc))
        self.assertEqual(res["pids"], [])
        self.assertIsNone(res["holder"])


class TestAttachDevice(_Base):
    def _released_mgr(self, by_id="/dev/serial/by-id/orig", real="/dev/ttyUSB0"):
        mgr = self._mgr([self._make_profile("p", "COM0", "lab+1", by_id)])
        session = mgr.get_session("COM0")
        with mgr._lock:
            mgr._devices = {by_id: DeviceInfo(by_id=by_id, real_path=real)}
            mgr._released_by_ids.add(by_id)
            session.state = "RELEASED"
            session.released_by = "agent:flash"
            session.released_at = "now"
        return mgr, session, by_id

    def test_attach_reclaims_when_free(self) -> None:
        mgr, session, by_id = self._released_mgr()
        port = mock.MagicMock()
        with mock.patch.object(mgr, "_probe_external_holder", return_value={"pids": [], "holder": None}), \
             mock.patch.object(mgr, "_spawn_attach") as spawn_attach, \
             mock.patch("sw_core.serial_port.open_serial_port", return_value=port):
            resp = mgr.attach_device("COM0")
        self.assertTrue(resp["ok"])
        self.assertNotIn(by_id, mgr._released_by_ids)
        self.assertIsNone(session.released_by)
        self.assertEqual(session.state, "ATTACHING")
        spawn_attach.assert_called_once_with(by_id)

    def test_attach_refuses_when_externally_held(self) -> None:
        mgr, session, by_id = self._released_mgr()
        with mock.patch.object(mgr, "_probe_external_holder", return_value={"pids": [4321], "holder": 4321}), \
             mock.patch.object(mgr, "_spawn_attach") as spawn_attach:
            resp = mgr.attach_device("COM0")
        self.assertFalse(resp["ok"])
        self.assertEqual(resp["error_code"], "DEVICE_STILL_HELD")
        self.assertEqual(resp["pids"], [4321])
        self.assertEqual(session.state, "RELEASED")
        spawn_attach.assert_not_called()

    def test_attach_force_bypasses_holder_check(self) -> None:
        mgr, session, by_id = self._released_mgr()
        port = mock.MagicMock()
        with mock.patch.object(mgr, "_probe_external_holder", return_value={"pids": [4321], "holder": 4321}) as probe, \
             mock.patch.object(mgr, "_spawn_attach") as spawn_attach, \
             mock.patch("sw_core.serial_port.open_serial_port", return_value=port):
            resp = mgr.attach_device("COM0", force=True)
        self.assertTrue(resp["ok"])
        probe.assert_not_called()
        spawn_attach.assert_called_once_with(by_id)

    def test_attach_device_not_present(self) -> None:
        mgr = self._mgr([self._make_profile("p", "COM0", "lab+1", "/dev/serial/by-id/orig")])
        session = mgr.get_session("COM0")
        with mgr._lock:
            session.state = "RELEASED"
            mgr._released_by_ids.add("/dev/serial/by-id/orig")
        resp = mgr.attach_device("COM0")
        self.assertFalse(resp["ok"])
        self.assertEqual(resp["error_code"], "DEVICE_NOT_PRESENT")

    def test_attach_on_already_attached_is_idempotent(self) -> None:
        # 對「未 released 但已有 bridge」的 session 呼叫 attach_device 應冪等回覆，
        # 不可把 state 打成 ATTACHING（否則 _attach_by_id 因 bridge 已存在而早退、卡死）
        by_id = "/dev/serial/by-id/orig"
        mgr = self._mgr([self._make_profile("p", "COM0", "lab+1", by_id)])
        session = mgr.get_session("COM0")
        assert session is not None
        with mgr._lock:
            mgr._devices = {by_id: DeviceInfo(by_id=by_id, real_path="/dev/ttyUSB0")}
        session.bridge = mock.MagicMock()
        session.state = "READY"
        with mock.patch.object(mgr, "_spawn_attach") as spawn_attach, \
             mock.patch.object(mgr, "_probe_external_holder") as probe:
            resp = mgr.attach_device("COM0")
        self.assertTrue(resp["ok"])
        self.assertTrue(resp.get("already_attached"))
        self.assertEqual(session.state, "READY")
        spawn_attach.assert_not_called()
        probe.assert_not_called()


class TestReleasedPersistence(_Base):
    def test_released_survives_restart_and_bootstrap_skips(self) -> None:
        by_id = "/dev/serial/by-id/orig"
        profiles = [self._make_profile("p", "COM0", "lab+1", by_id)]
        mgr = self._mgr(profiles)
        session = mgr.get_session("COM0")
        bridge = mock.MagicMock()
        bridge.stop.return_value = None
        bridge.list_consoles.return_value = []
        session.bridge = bridge
        session.state = "READY"
        with mgr._lock:
            mgr._devices = {by_id: DeviceInfo(by_id=by_id, real_path="/dev/ttyUSB0")}
        mgr.release_device("COM0", source="agent:flash", reason="flash")

        # 模擬 daemon 重啟：同一 STATE_PATH、同 profiles 重建 SessionManager
        mgr2 = self._mgr(profiles)
        s2 = mgr2.get_session("COM0")
        assert s2 is not None
        self.assertEqual(s2.state, "RELEASED")
        self.assertEqual(s2.released_by, "agent:flash")
        self.assertIn(by_id, mgr2._released_by_ids)

        with mgr2._lock:
            mgr2._devices = {by_id: DeviceInfo(by_id=by_id, real_path="/dev/ttyUSB0")}
        with mock.patch.object(mgr2, "_attach_by_id") as attach_by_id:
            mgr2.bootstrap_attach()  # released by_id → _spawn_attach 同步早退、不起 thread
        attach_by_id.assert_not_called()
        self.assertEqual(s2.state, "RELEASED")


class TestSelfTestReleased(_Base):
    def _released(self, holder_pids):
        by_id = "/dev/serial/by-id/orig"
        mgr = self._mgr([self._make_profile("p", "COM0", "lab+1", by_id)])
        session = mgr.get_session("COM0")
        with mgr._lock:
            mgr._devices = {by_id: DeviceInfo(by_id=by_id, real_path="/dev/ttyUSB0")}
            session.state = "RELEASED"
            session.released_by = "agent:flash"
            session.released_at = "now"
            session.released_reason = "flash CC2674"
        mgr._probe_external_holder = mock.MagicMock(
            return_value={"pids": holder_pids, "holder": (holder_pids[0] if holder_pids else None)}
        )
        return mgr

    def test_self_test_released_with_holder(self) -> None:
        resp = self._released([4321]).self_test("COM0")
        self.assertTrue(resp["ok"])
        self.assertEqual(resp["classification"], "RELEASED")
        self.assertEqual(resp["external_holder"], [4321])
        self.assertFalse(resp["reclaimable"])
        self.assertEqual(resp["recommended_action"], "wait_external_flash")
        self.assertEqual(resp["released_by"], "agent:flash")

    def test_self_test_released_reclaimable(self) -> None:
        resp = self._released([]).self_test("COM0")
        self.assertEqual(resp["classification"], "RELEASED")
        self.assertEqual(resp["external_holder"], "none")
        self.assertTrue(resp["reclaimable"])
        self.assertEqual(resp["recommended_action"], "device_attach")

    def test_public_dict_has_released_fields(self) -> None:
        mgr = self._released([])
        pub = mgr.get_session("COM0").to_public_dict()
        self.assertEqual(pub["released_by"], "agent:flash")
        self.assertEqual(pub["released_at"], "now")


class TestDeviceRpc(_Base):
    def _service(self):
        from sw_core.service import SerialwrapService
        profiles = [self._make_profile("p", "COM0", "lab+1", "/dev/serial/by-id/orig")]
        return SerialwrapService(profiles)

    def test_rpc_release_and_attach_dispatch(self) -> None:
        svc = self._service()
        svc._sessions.release_device = mock.MagicMock(return_value={"ok": True})
        svc._sessions.attach_device = mock.MagicMock(return_value={"ok": True})

        r1 = svc.rpc("device.release", {"selector": "COM0", "source": "agent:x", "reason": "flash"})
        self.assertTrue(r1["ok"])
        svc._sessions.release_device.assert_called_once_with("COM0", source="agent:x", reason="flash")

        r2 = svc.rpc("device.attach", {"selector": "COM0", "force": True})
        self.assertTrue(r2["ok"])
        svc._sessions.attach_device.assert_called_once_with("COM0", force=True)

    def test_rpc_release_requires_selector(self) -> None:
        svc = self._service()
        resp = svc.rpc("device.release", {})
        self.assertFalse(resp["ok"])
        self.assertEqual(resp["error_code"], "INVALID_ARGS")


class TestDeviceCli(_Base):
    def test_cli_parses_release_and_attach(self) -> None:
        from sw_core.cli import build_parser
        parser = build_parser()
        a = parser.parse_args(["device", "release", "--selector", "COM0", "--source", "agent:x", "--reason", "flash"])
        self.assertEqual(a.device_cmd, "release")
        self.assertEqual(a.selector, "COM0")
        self.assertEqual(a.source, "agent:x")
        self.assertEqual(a.reason, "flash")
        b = parser.parse_args(["device", "attach", "--selector", "COM0", "--force"])
        self.assertEqual(b.device_cmd, "attach")
        self.assertTrue(b.force)
        c = parser.parse_args(["device", "list"])
        self.assertEqual(c.device_cmd, "list")


import threading


class TestAdversarial(_Base):
    def test_update_devices_does_not_steal_released(self) -> None:
        by_id = "/dev/serial/by-id/orig"
        mgr = self._mgr([self._make_profile("p", "COM0", "lab+1", by_id)])
        session = mgr.get_session("COM0")
        bridge = mock.MagicMock(); bridge.stop.return_value = None; bridge.list_consoles.return_value = []
        session.bridge = bridge; session.state = "READY"
        with mgr._lock:
            mgr._devices = {by_id: DeviceInfo(by_id=by_id, real_path="/dev/ttyUSB0")}
        mgr.release_device("COM0")
        with mock.patch.object(mgr, "_attach_by_id") as attach_by_id:
            # USB realpath 變動（重插）
            mgr.update_devices({by_id: DeviceInfo(by_id=by_id, real_path="/dev/ttyUSB3")})  # released → 同步早退
        attach_by_id.assert_not_called()
        self.assertEqual(session.state, "RELEASED")

    def test_concurrent_clear_and_attach_keep_invariant(self) -> None:
        by_id = "/dev/serial/by-id/orig"
        mgr = self._mgr([self._make_profile("p", "COM0", "lab+1", by_id)])
        session = mgr.get_session("COM0")
        bridge = mock.MagicMock(); bridge.stop.return_value = None; bridge.list_consoles.return_value = []
        session.bridge = bridge; session.state = "READY"
        with mgr._lock:
            mgr._devices = {by_id: DeviceInfo(by_id=by_id, real_path="/dev/ttyUSB0")}
        mgr.release_device("COM0")
        with mock.patch.object(mgr, "_spawn_attach"):
            threads = [threading.Thread(target=mgr.clear_session, args=("COM0",)) for _ in range(8)]
            for t in threads: t.start()
            for t in threads: t.join()
        # released 不變、集合不漂移
        self.assertEqual(session.state, "RELEASED")
        self.assertIn(by_id, mgr._released_by_ids)


class TestAttachByIdReleasedBackstop(_Base):
    """C1：飛行中的 attach 在 probe 窗口期間遇到 release，
    最終 commit 區必須 RELEASED backstop（關掉剛開的 FD、不打回非 RELEASED）。
    嚴禁 mock 掉被測的 attach commit 路徑——只 mock UARTBridge（避免開真 FD）
    與 probe_ready（人為製造 probe 窗口阻塞）。"""

    def _no_login_profile(self, com: str, by_id: str) -> SessionProfile:
        # login_regex="" → _attach_by_id 走最單純的 probe_ready 分支
        return SessionProfile(
            profile_name="p", com=com, act_no=1, alias="lab+1",
            device_by_id=by_id, platform="prpl", login_regex="",
            uart=UartProfile(),
        )

    def test_inflight_attach_aborts_on_release_and_closes_fd(self) -> None:
        by_id = "/dev/serial/by-id/orig"
        mgr = self._mgr([self._no_login_profile("COM0", by_id)])
        session = mgr.get_session("COM0")
        assert session is not None
        with mgr._lock:
            mgr._devices = {by_id: DeviceInfo(by_id=by_id, real_path="/dev/ttyUSB0")}

        in_probe = threading.Event()
        release_done = threading.Event()

        def _blocking_probe(bridge, profile, *a, **kw):
            # 進入 probe 窗口 → 通知主執行緒 → 等 release 完成後才回頭 commit
            in_probe.set()
            assert release_done.wait(timeout=GATE_HOLD_S)
            return True, None

        with mock.patch("sw_core.session_manager.UARTBridge") as bridge_cls, \
             mock.patch("sw_core.uart_io.open_serial_port", return_value=mock.MagicMock()), \
             mock.patch("sw_core.session_manager.probe_ready", side_effect=_blocking_probe):
            bridge_cls.return_value.finish_drain.return_value = DrainReceipt(
                epoch=0,
                handle_closed=True,
                reader_stopped=True,
                writer_converged=True,
                tx_in_flight=None,
                unrecorded=(),
                preserved=None,
                error=None,
            )
            bridge_cls.return_value.vtty_path = "/dev/pts/9"

            t = threading.Thread(target=mgr._attach_by_id, args=(by_id,), daemon=True)
            t.start()
            try:
                assert in_probe.wait(timeout=5.0), "attach 未進入 probe 窗口"

                # release 落在 attach 飛行窗口內
                resp = mgr.release_device("COM0", source="agent:flash", reason="flash")
                self.assertTrue(resp["ok"])
            finally:
                # 斷言失敗時也要放行，內層 gate 很長，不能讓 attach 執行緒一直扣住
                release_done.set()
            t.join(timeout=5.0)
            self.assertFalse(t.is_alive(), "attach thread 未結束")

            # backstop：RELEASED 不被打回、FD 被關、集合一致
            self.assertEqual(session.state, "RELEASED")
            self.assertIsNone(session.bridge)
            self.assertIsNone(session.attached_real_path)
            self.assertIn(by_id, mgr._released_by_ids)
            bridge_cls.return_value.begin_drain.assert_called_once()
            _, drain_kwargs = bridge_cls.return_value.begin_drain.call_args
            self.assertFalse(drain_kwargs["preserve_consoles"])
            bridge_cls.return_value.finish_drain.assert_called_once()
            bridge_cls.return_value.stop.assert_not_called()

    def test_attach_by_id_early_returns_when_already_released(self) -> None:
        by_id = "/dev/serial/by-id/orig"
        mgr = self._mgr([self._no_login_profile("COM0", by_id)])
        session = mgr.get_session("COM0")
        assert session is not None
        with mgr._lock:
            mgr._devices = {by_id: DeviceInfo(by_id=by_id, real_path="/dev/ttyUSB0")}
            mgr._released_by_ids.add(by_id)
            session.state = "RELEASED"

        with mock.patch("sw_core.session_manager.UARTBridge") as bridge_cls:
            mgr._attach_by_id(by_id)
        # 早退：根本不應實例化 bridge（不開 FD），state 仍 RELEASED
        bridge_cls.assert_not_called()
        self.assertEqual(session.state, "RELEASED")
        self.assertIsNone(session.bridge)
        self.assertIn(by_id, mgr._released_by_ids)


class TestReleasedGuardAttachRecover(_Base):
    """C2：attach_session / recover_session 對 RELEASED session 必須早退，
    不得改 state、不得 spawn、不得動集合——否則下一次 _save_state 會把
    released map 寫空，重啟後 RELEASED 保護全失。"""

    def _released_mgr(self, by_id="/dev/serial/by-id/orig", real="/dev/ttyUSB0"):
        profiles = [self._make_profile("p", "COM0", "lab+1", by_id)]
        mgr = self._mgr(profiles)
        session = mgr.get_session("COM0")
        with mgr._lock:
            mgr._devices = {by_id: DeviceInfo(by_id=by_id, real_path=real)}
            mgr._released_by_ids.add(by_id)
            session.state = "RELEASED"
            session.released_by = "agent:flash"
            session.released_at = "now"
            session.released_reason = "flash CC2674"
        return mgr, session, by_id, profiles

    def _assert_released_persists(self, mgr, by_id, profiles):
        # 關鍵斷言：_save_state 後重建 SessionManager（同 STATE_PATH、同 profiles）
        # 仍須 RELEASED；未修前 released map 被寫空 → 重建後 state 非 RELEASED 而 FAIL。
        mgr._save_state()
        mgr2 = self._mgr(profiles)
        s2 = mgr2.get_session("COM0")
        assert s2 is not None
        self.assertEqual(s2.state, "RELEASED")
        self.assertIn(by_id, mgr2._released_by_ids)

    def test_attach_session_on_released_early_returns_and_persists(self) -> None:
        mgr, session, by_id, profiles = self._released_mgr()
        with mock.patch.object(mgr, "_spawn_attach") as spawn_attach:
            resp = mgr.attach_session("COM0")
        self.assertTrue(resp["ok"])
        self.assertTrue(resp.get("released"))
        self.assertEqual(resp.get("recommended_action"), "device_attach")
        spawn_attach.assert_not_called()
        self.assertEqual(session.state, "RELEASED")
        self.assertIn(by_id, mgr._released_by_ids)
        self._assert_released_persists(mgr, by_id, profiles)

    def test_recover_session_on_released_early_returns_and_persists(self) -> None:
        mgr, session, by_id, profiles = self._released_mgr()
        with mock.patch.object(mgr, "_spawn_attach") as spawn_attach:
            resp = mgr.recover_session("COM0")
        self.assertTrue(resp["ok"])
        self.assertTrue(resp.get("released"))
        self.assertEqual(resp.get("recommended_action"), "device_attach")
        spawn_attach.assert_not_called()
        self.assertEqual(session.state, "RELEASED")
        self.assertIn(by_id, mgr._released_by_ids)
        self._assert_released_persists(mgr, by_id, profiles)


class TestBindSessionReleasedRebind(_Base):
    """I1：對 RELEASED session 重綁新 by_id 時，舊 by_id 不可永久殘留
    _released_by_ids，provenance 須清。"""

    def test_rebind_released_clears_old_by_id_and_provenance(self) -> None:
        old_by_id = "/dev/serial/by-id/orig"
        new_by_id = "/dev/serial/by-id/new"
        mgr = self._mgr([self._make_profile("p", "COM0", "lab+1", old_by_id)])
        session = mgr.get_session("COM0")
        assert session is not None
        with mgr._lock:
            # 新 by_id 不在線 → bind 走 DEVICE_NOT_FOUND 分支，不 spawn
            mgr._devices = {}
            mgr._released_by_ids.add(old_by_id)
            session.state = "RELEASED"
            session.released_by = "agent:flash"
            session.released_at = "now"
            session.released_reason = "flash CC2674"

        resp = mgr.bind_session("COM0", new_by_id)
        self.assertTrue(resp["ok"])
        # 重綁後離開 RELEASED：舊 by_id 不得殘留集合、provenance 須清空
        self.assertNotIn(old_by_id, mgr._released_by_ids)
        self.assertIsNone(session.released_by)
        self.assertIsNone(session.released_at)
        self.assertIsNone(session.released_reason)
        self.assertEqual(session.profile.device_by_id, new_by_id)
        # state 須完全離開 RELEASED（否則 self_test 仍回 RELEASED、provenance 為 None）
        self.assertNotEqual(session.state, "RELEASED")
        # 持久化不得殘留半殘 released entry：重建 SessionManager（模擬 daemon 重啟）
        # 不得把這個剛重綁的 session 復活成 RELEASED
        mgr2 = self._mgr([self._make_profile("p", "COM0", "lab+1", new_by_id)])
        s2 = mgr2.get_session("COM0")
        assert s2 is not None
        self.assertNotEqual(s2.state, "RELEASED")
        self.assertNotIn(new_by_id, mgr2._released_by_ids)


class TestSelfTestReleasedLockHygiene(_Base):
    """I2：self_test 的 RELEASED 早退分支不得在持 self._lock 內掃 /proc
    （_probe_external_holder 會阻塞所有 RPC）。"""

    def test_probe_external_holder_runs_outside_lock(self) -> None:
        by_id = "/dev/serial/by-id/orig"
        mgr = self._mgr([self._make_profile("p", "COM0", "lab+1", by_id)])
        session = mgr.get_session("COM0")
        assert session is not None
        with mgr._lock:
            mgr._devices = {by_id: DeviceInfo(by_id=by_id, real_path="/dev/ttyUSB0")}
            session.state = "RELEASED"
            session.released_by = "agent:flash"
            session.released_at = "now"
            session.released_reason = "flash CC2674"

        lock_free_during_probe = {"ok": False}

        def _probe_checks_lock(real_path, **kw):
            # 從另一執行緒非阻塞嘗試取得 _lock：若 self_test 仍持 lock，
            # 不同執行緒的 non-blocking acquire 會失敗（RLock 僅同執行緒可重入）。
            def _try():
                got = mgr._lock.acquire(blocking=False)
                if got:
                    lock_free_during_probe["ok"] = True
                    mgr._lock.release()
            t = threading.Thread(target=_try)
            t.start()
            t.join()
            return {"pids": [], "holder": None}

        mgr._probe_external_holder = _probe_checks_lock
        resp = mgr.self_test("COM0")
        self.assertTrue(resp["ok"])
        self.assertEqual(resp["classification"], "RELEASED")
        self.assertTrue(
            lock_free_during_probe["ok"],
            "_probe_external_holder 在持 self._lock 內被呼叫（會阻塞所有 RPC）",
        )
