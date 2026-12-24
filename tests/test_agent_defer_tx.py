from __future__ import annotations

import os
import pytest

# POSIX-only：本檔頂層 import pty（→ tty → termios），原生 Windows 無 termios；非 POSIX 整檔略過、不 import。
if os.name != "posix":
    pytest.skip("agent defer TX 測試依賴 POSIX pty／termios", allow_module_level=True)

import pty
import select
import subprocess
import tempfile
import threading
import time
import unittest

from sw_core.config import UartProfile
from sw_core.uart_io import UARTBridge
from sw_core.wal import WalWriter
import pytest
from wait_limits import EVENT_WAIT_S, join_or_fail

pytestmark = [pytest.mark.posix_only, pytest.mark.posix_pty, pytest.mark.process_rpc]


class FakeTarget:
    def __init__(self) -> None:
        self.master_fd, self.slave_fd = pty.openpty()
        self.slave_path = os.ttyname(self.slave_fd)
        self._stop = threading.Event()
        self._thread = threading.Thread(target=self._loop, daemon=True)
        self.received: list[bytes] = []

    def start(self) -> None:
        self._thread.start()

    def stop(self) -> None:
        self._stop.set()
        join_or_fail(self._thread)
        for fd in (self.master_fd, self.slave_fd):
            try:
                os.close(fd)
            except OSError:
                pass

    def emit(self, payload: bytes) -> None:
        os.write(self.master_fd, payload)

    def _loop(self) -> None:
        while not self._stop.is_set():
            try:
                rlist, _, _ = select.select([self.master_fd], [], [], 0.1)
            except OSError:
                return
            if self.master_fd not in rlist:
                continue
            try:
                chunk = os.read(self.master_fd, 4096)
            except OSError:
                return
            if chunk:
                self.received.append(chunk)


class TestUARTBridgeConsoles(unittest.TestCase):
    def _make_target(self) -> FakeTarget:
        try:
            return FakeTarget()
        except OSError as exc:
            self.skipTest(f"pty not available in current environment: {exc}")

    def test_console_attach_creates_unique_vtty(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            target = self._make_target()
            target.start()
            self.addCleanup(target.stop)

            bridge = UARTBridge("COM0", target.slave_path, UartProfile(), WalWriter(wal_dir=td))
            bridge.start()
            self.addCleanup(bridge.stop)

            primary = bridge.vtty_path
            attached = bridge.attach_console(label="observer")

            self.assertIsNotNone(primary)
            self.assertNotEqual(primary, attached["vtty"])
            self.assertEqual(len(bridge.list_consoles()), 2)

    def test_console_input_is_line_buffered_for_broker_queue(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            target = self._make_target()
            target.start()
            self.addCleanup(target.stop)

            captured: list[tuple[str, str]] = []
            bridge = UARTBridge(
                "COM0",
                target.slave_path,
                UartProfile(),
                WalWriter(wal_dir=td),
                on_console_line=lambda client_id, line: captured.append((client_id, line)),
            )
            bridge.start()
            self.addCleanup(bridge.stop)

            primary = bridge.vtty_path
            assert primary is not None
            fd = os.open(primary, os.O_RDWR | os.O_NOCTTY)
            try:
                os.write(fd, b"ifconfig\n")
                deadline = time.monotonic() + EVENT_WAIT_S
                while time.monotonic() < deadline and not captured:
                    time.sleep(0.05)
            finally:
                os.close(fd)

            self.assertEqual(len(captured), 1)
            self.assertEqual(captured[0][1], "ifconfig")
            self.assertEqual(target.received, [])

    def test_console_input_supports_backspace_and_local_echo(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            target = self._make_target()
            target.start()
            self.addCleanup(target.stop)

            captured: list[tuple[str, str]] = []
            bridge = UARTBridge(
                "COM0",
                target.slave_path,
                UartProfile(),
                WalWriter(wal_dir=td),
                on_console_line=lambda client_id, line: captured.append((client_id, line)),
            )
            bridge.start()
            self.addCleanup(bridge.stop)

            primary = bridge.vtty_path
            assert primary is not None
            fd = os.open(primary, os.O_RDWR | os.O_NOCTTY | os.O_NONBLOCK)
            echoed = b""
            try:
                os.write(fd, b"abc\x7fd\n")
                deadline = time.monotonic() + EVENT_WAIT_S
                while time.monotonic() < deadline and (not captured or b"abc\x08 \x08d\r" not in echoed):
                    try:
                        echoed += os.read(fd, 4096)
                    except BlockingIOError:
                        pass
                    time.sleep(0.05)
            finally:
                os.close(fd)

            self.assertEqual(len(captured), 1)
            self.assertEqual(captured[0][1], "abd")
            self.assertIn(b"abc\x08 \x08d\r", echoed)
            self.assertEqual(target.received, [])

    def test_rx_is_fanned_out_to_all_consoles(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            target = self._make_target()
            target.start()
            self.addCleanup(target.stop)

            bridge = UARTBridge("COM0", target.slave_path, UartProfile(), WalWriter(wal_dir=td))
            bridge.start()
            self.addCleanup(bridge.stop)

            attached = bridge.attach_console(label="observer")
            primary = bridge.vtty_path
            assert primary is not None

            fd_primary = os.open(primary, os.O_RDWR | os.O_NOCTTY | os.O_NONBLOCK)
            fd_second = os.open(attached["vtty"], os.O_RDWR | os.O_NOCTTY | os.O_NONBLOCK)
            try:
                target.emit(b"hello\r\n# ")
                deadline = time.monotonic() + EVENT_WAIT_S
                primary_data = b""
                second_data = b""
                while time.monotonic() < deadline and (not primary_data or not second_data):
                    try:
                        primary_data += os.read(fd_primary, 4096)
                    except BlockingIOError:
                        pass
                    try:
                        second_data += os.read(fd_second, 4096)
                    except BlockingIOError:
                        pass
                    time.sleep(0.05)
            finally:
                os.close(fd_primary)
                os.close(fd_second)

            self.assertIn(b"hello", primary_data)
            self.assertIn(b"hello", second_data)

    def test_unread_console_does_not_block_human_line_submission(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            target = self._make_target()
            target.start()
            self.addCleanup(target.stop)

            captured: list[tuple[str, str]] = []
            bridge = UARTBridge(
                "COM0",
                target.slave_path,
                UartProfile(),
                WalWriter(wal_dir=td),
                on_console_line=lambda client_id, line: captured.append((client_id, line)),
            )
            bridge.start()
            self.addCleanup(bridge.stop)

            # Leave all console slaves unread, then push enough RX data to
            # pressure the PTY buffers. Human line input must still reach the
            # callback instead of being blocked behind fan-out writes.
            bridge.attach_console(label="idle-observer")
            for _ in range(32):
                target.emit(b"x" * 4096)
                time.sleep(0.01)

            primary = bridge.vtty_path
            assert primary is not None
            fd = os.open(primary, os.O_RDWR | os.O_NOCTTY)
            try:
                os.write(fd, b"echo still-works\n")
                deadline = time.monotonic() + EVENT_WAIT_S
                while time.monotonic() < deadline and not captured:
                    time.sleep(0.05)
            finally:
                os.close(fd)

            self.assertEqual(len(captured), 1)
            self.assertEqual(captured[0][1], "echo still-works")

    def test_console_external_peer_tracking(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            target = self._make_target()
            target.start()
            self.addCleanup(target.stop)

            bridge = UARTBridge("COM0", target.slave_path, UartProfile(), WalWriter(wal_dir=td))
            bridge.start()
            self.addCleanup(bridge.stop)

            attached = bridge.attach_console(label="observer")
            client_id = attached["client_id"]

            self.assertFalse(bridge.console_has_external_peer(client_id))

            proc = subprocess.Popen(
                [
                    os.environ.get("PYTHON", "python3"),
                    "-c",
                    # 以 stdin EOF 為放手訊號：子行程不得自行逾時關閉，否則主執行緒被延遲時觀察窗口會消失
                    "import os, sys; fd = os.open(sys.argv[1], os.O_RDWR | os.O_NOCTTY); sys.stdin.read(); os.close(fd)",
                    attached["vtty"],
                ],
                stdin=subprocess.PIPE,
            )
            try:
                deadline = time.monotonic() + EVENT_WAIT_S
                while time.monotonic() < deadline and not bridge.console_has_external_peer(client_id):
                    time.sleep(0.05)
                self.assertTrue(bridge.console_has_external_peer(client_id))
            finally:
                assert proc.stdin is not None
                proc.stdin.close()
                proc.wait(timeout=EVENT_WAIT_S)

            deadline = time.monotonic() + EVENT_WAIT_S
            while time.monotonic() < deadline and bridge.console_has_external_peer(client_id):
                time.sleep(0.05)
            self.assertFalse(bridge.console_has_external_peer(client_id))

    def test_bridge_restart_reuses_existing_console_vttys(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            target = self._make_target()
            target.start()
            self.addCleanup(target.stop)

            bridge = UARTBridge("COM0", target.slave_path, UartProfile(), WalWriter(wal_dir=td))
            bridge.start()

            primary = bridge.vtty_path
            attached = bridge.attach_console(label="observer")
            assert primary is not None

            fd_primary = os.open(primary, os.O_RDWR | os.O_NOCTTY | os.O_NONBLOCK)
            fd_second = os.open(attached["vtty"], os.O_RDWR | os.O_NOCTTY | os.O_NONBLOCK)
            try:
                preserved = bridge.stop(preserve_consoles=True)
                restarted = UARTBridge(
                    "COM0",
                    target.slave_path,
                    UartProfile(),
                    WalWriter(wal_dir=td),
                    preserved_consoles=preserved,
                )
                restarted.start()
                self.addCleanup(restarted.stop)

                self.assertEqual(restarted.vtty_path, primary)
                consoles = {row["client_id"]: row["vtty"] for row in restarted.list_consoles()}
                self.assertEqual(consoles[attached["client_id"]], attached["vtty"])

                target.emit(b"after-restart\r\n# ")
                deadline = time.monotonic() + EVENT_WAIT_S
                primary_data = b""
                second_data = b""
                while time.monotonic() < deadline and (not primary_data or not second_data):
                    try:
                        primary_data += os.read(fd_primary, 4096)
                    except BlockingIOError:
                        pass
                    try:
                        second_data += os.read(fd_second, 4096)
                    except BlockingIOError:
                        pass
                    time.sleep(0.05)
            finally:
                os.close(fd_primary)
                os.close(fd_second)

            self.assertIn(b"after-restart", primary_data)
            self.assertIn(b"after-restart", second_data)


if __name__ == "__main__":
    unittest.main()
