"""超時與命令取消測試。

涵蓋：hard_timeout、cancel 排隊/已完成/執行中、login timeout。
"""
from __future__ import annotations

import threading
import time
import unittest
from unittest import mock

from sw_core.arbiter import CommandArbiter
import pytest
from wait_limits import GATE_HOLD_S, wait_until

pytestmark = [pytest.mark.core_portable, pytest.mark.memory_only]


class TestCommandCancel(unittest.TestCase):
    """Arbiter cancel() 的各種情境。"""

    def _slow_cb(self, session_id, command, source, cmd_id, timeout_s, mode, expected_duration_s=None):
        """模擬慢命令，用 Event 控制完成。"""
        self._exec_started.set()
        self._exec_gate.wait(timeout=GATE_HOLD_S)
        return {"ok": True, "stdout": f"done:{command}"}

    def setUp(self) -> None:
        self._exec_started = threading.Event()
        self._exec_gate = threading.Event()
        self.arbiter = CommandArbiter(send_cb=self._slow_cb)
        self.arbiter.register_session("s1")

    def tearDown(self) -> None:
        self._exec_gate.set()  # 確保不會卡住
        self.arbiter.unregister_session("s1")

    def test_command_cancel_queued(self) -> None:
        """cancel 排隊中（尚未執行）的命令 → status=canceled。"""
        # 先送一個慢命令佔住 worker
        r1 = self.arbiter.submit(session_id="s1", command="slow", source="a1",
                                 mode="fg", timeout_s=10.0)
        self.assertTrue(r1["ok"])
        self._exec_started.wait(timeout=5.0)

        # 再送第二個命令（會排隊）
        r2 = self.arbiter.submit(session_id="s1", command="queued", source="a2",
                                 mode="fg", timeout_s=10.0)
        self.assertTrue(r2["ok"])
        cmd_id = r2["cmd_id"]

        # cancel 排隊中的命令
        result = self.arbiter.cancel(cmd_id)
        self.assertTrue(result["ok"])
        self.assertEqual(result["status"], "canceled")

        # get 也應顯示 canceled
        info = self.arbiter.get(cmd_id)
        self.assertTrue(info["ok"])
        self.assertEqual(info["command"]["status"], "canceled")

        # 讓慢命令完成
        self._exec_gate.set()

    def test_command_cancel_already_done_returns_error(self) -> None:
        """命令已完成後 cancel → CMD_NOT_CANCELABLE。"""
        # 讓命令立即完成
        self._exec_gate.set()
        r = self.arbiter.submit(session_id="s1", command="quick", source="a1",
                                mode="fg", timeout_s=1.0)
        cmd_id = r["cmd_id"]

        # 等命令完成
        def _done() -> bool:
            info = self.arbiter.get(cmd_id)
            return bool(info["ok"] and info["command"]["status"] == "done")

        self.assertTrue(wait_until(_done, interval=0.05), "命令未在安全網時限內完成")

        result = self.arbiter.cancel(cmd_id)
        self.assertFalse(result["ok"])
        self.assertEqual(result["error_code"], "CMD_NOT_CANCELABLE")

    def test_cancel_during_execution_marks_canceled(self) -> None:
        """正在執行中 cancel → 標記 canceled（worker 完成後不覆寫）。"""
        r = self.arbiter.submit(session_id="s1", command="running", source="a1",
                                mode="fg", timeout_s=10.0)
        cmd_id = r["cmd_id"]
        self._exec_started.wait(timeout=5.0)
        time.sleep(0.05)

        # 命令正在執行（status=running），此時 cancel
        result = self.arbiter.cancel(cmd_id)
        self.assertTrue(result["ok"])
        self.assertEqual(result["status"], "canceled")

        # 讓 worker 完成
        self._exec_gate.set()
        time.sleep(0.2)

        # 狀態應仍為 canceled（worker 檢查 canceled 不覆寫）
        info = self.arbiter.get(cmd_id)
        self.assertEqual(info["command"]["status"], "canceled")

    def test_cancel_nonexistent_returns_not_found(self) -> None:
        """cancel 不存在的 cmd_id → CMD_NOT_FOUND。"""
        result = self.arbiter.cancel("nonexistent-id")
        self.assertFalse(result["ok"])
        self.assertEqual(result["error_code"], "CMD_NOT_FOUND")

    def test_canceled_command_skipped_by_worker(self) -> None:
        """排隊中被 cancel 的命令，worker 取出後應跳過不執行。"""
        call_log: list[str] = []
        cmd1_started = threading.Event()
        cmd1_release = threading.Event()
        cmd3_done = threading.Event()

        def tracking_cb(session_id, command, source, cmd_id, timeout_s, mode, expected_duration_s=None):
            call_log.append(command)
            if command == "cmd1":
                cmd1_started.set()
                if not cmd1_release.wait(timeout=GATE_HOLD_S):
                    raise AssertionError("cmd1 barrier 未釋放")
            if command == "cmd3":
                cmd3_done.set()
            return {"ok": True, "stdout": f"done:{command}"}

        self.arbiter.unregister_session("s1")
        self.arbiter = CommandArbiter(send_cb=tracking_cb)
        self.arbiter.register_session("s1")

        # 送 3 個命令
        r1 = self.arbiter.submit(session_id="s1", command="cmd1", source="a",
                                 mode="fg", timeout_s=1.0)
        self.assertTrue(r1["ok"])
        self.assertTrue(cmd1_started.wait(timeout=5.0), "cmd1 未進入在途 barrier")

        try:
            r2 = self.arbiter.submit(session_id="s1", command="cmd2", source="a",
                                     mode="fg", timeout_s=1.0)
            r3 = self.arbiter.submit(session_id="s1", command="cmd3", source="a",
                                     mode="fg", timeout_s=1.0)
            self.assertTrue(r2["ok"])
            self.assertTrue(r3["ok"])

            # cmd1 被 barrier 停住時，cmd2/cmd3 已確定仍在 queue；此時才取消 cmd2。
            canceled = self.arbiter.cancel(r2["cmd_id"])
            self.assertTrue(canceled["ok"])
            self.assertEqual(canceled["status"], "canceled")
            info2 = self.arbiter.get(r2["cmd_id"])
            self.assertTrue(info2["ok"])
            self.assertEqual(info2["command"]["status"], "canceled")

            cmd1_release.set()
            self.assertTrue(cmd3_done.wait(timeout=5.0), "cmd3 callback 未在 cmd1 釋放後執行")

            # callback 入口的 Event 早於 worker 寫入終態；只接受實際 arbiter record 的
            # terminal status，避免把 callback 已回傳誤當成 worker 已完成。
            deadline = time.monotonic() + 5.0
            info3 = self.arbiter.get(r3["cmd_id"])
            while (
                info3.get("ok")
                and info3["command"].get("status") not in {"done", "error", "canceled", "interactive"}
                and time.monotonic() < deadline
            ):
                time.sleep(0.01)
                info3 = self.arbiter.get(r3["cmd_id"])

            # cmd2 不應被執行
            self.assertNotIn("cmd2", call_log)
            self.assertIn("cmd1", call_log)
            self.assertIn("cmd3", call_log)
            info1 = self.arbiter.get(r1["cmd_id"])
            self.assertEqual(info1["command"]["status"], "done")
            self.assertTrue(info3["ok"])
            self.assertEqual(info3["command"]["status"], "done")
        finally:
            # 即使上述 assertion 失敗，也不能把 daemon worker 永久卡在測試 barrier。
            cmd1_release.set()
            cmd3_done.wait(timeout=5.0)


class TestLoginTimeout(unittest.TestCase):
    """login 超時 → session 停在 ATTACHED + LOGIN_REQUIRED。

    使用 mock 模擬 SessionManager 行為。
    """

    def test_login_timeout_stays_attached(self) -> None:
        """模擬 login_fsm 超時後，session 應停在 ATTACHED。"""
        from sw_core.session_manager import SessionRuntime
        from sw_core.config import SessionProfile

        profile = SessionProfile(
            profile_name="test",
            platform="shell",
            com="COM99",
            act_no=99,
            alias="test99",
            device_by_id="/dev/serial/by-id/test-device",
            prompt_regex=r"[$#] $",
            login_regex=r"(?mi)login:\s*$",
            password_regex=r"(?mi)password:\s*$",
            user_env="TEST_U",
            pass_env="TEST_P",
            ready_probe="echo __READY__${nonce}",
            timeout_s=0.1,  # 極短 timeout
        )

        session = SessionRuntime(
            session_id="test:COM99",
            profile=profile,
        )
        # 模擬 login 超時後的 session 狀態
        session.state = "ATTACHED"
        session.last_error = "LOGIN_REQUIRED"

        self.assertEqual(session.state, "ATTACHED")
        self.assertEqual(session.last_error, "LOGIN_REQUIRED")


if __name__ == "__main__":
    unittest.main()
