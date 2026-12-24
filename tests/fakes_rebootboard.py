"""重開機案例共用的假板與假 daemon（``tests/test_v053_reboot_proof.py`` 用；TestPilot 與實機案例 C4）。

- 送來的命令文字用真的 ``sh -c`` 執行，只把 ``/proc/sys/kernel/random/boot_id`` 與 ``/proc/uptime`` 換成暫存檔；
  測試因此不依賴證明命令的寫法。含 ``reboot`` 字樣（或 ``reboot_word``）的命令不執行，只推進假板的開機時間軸。
- ``reboots=False`` 模擬「指令被接受但板子沒有重開」：session 照樣 READY → RECOVERING → READY，log 也留著前一次
  開機的 U-Boot 畫面，看起來與重開過完全一樣，只有 boot_id／uptime 沒變。
- 時間為假時鐘；``install`` 換掉 ``time.sleep`` 與 ``time.monotonic``。不開 tty，不起 daemon。
"""
from __future__ import annotations

import re
import subprocess
import time
from pathlib import Path
from types import SimpleNamespace
from typing import Any

BOOT_ID_PATH = "/proc/sys/kernel/random/boot_id"
UPTIME_PATH = "/proc/uptime"
OLD_ID = "11111111-aaaa-4aaa-8aaa-111111111111"
NEW_ID = "22222222-bbbb-4bbb-8bbb-222222222222"
FOREIGN_ID = "33333333-cccc-4ccc-8ccc-333333333333"
OLD_BOOT_LOG = ["U-Boot 2024.04", "Hit any key to stop autoboot:  3", "Starting kernel ...",
                "[    0.000000] Linux version 6.6.0", f"boot_id {FOREIGN_ID}", "root@dut:/# "]
_TERMINAL = ("done", "error", "timeout")


class RebootBoard:
    """一塊板子＋它的 session。``ctx.sw`` 與 ``ctx.human`` 都由它提供。"""

    def __init__(self, root: Path, *, reboots: bool = True, boot_id: str = "file", uptime: str = "ok",
                 after_boot_id: str | None = None, after_uptime: str | None = None,
                 replay: str = "", stale_ready_s: float = 0.0, spontaneous_window: bool = True,
                 shutdown_s: float = 3.0, boot_s: float = 40.0, reboot_word: str = "reboot",
                 com: str = "COM0", platform: str = "prpl") -> None:
        root.mkdir(parents=True, exist_ok=True)
        self.root, self.reboots, self.replay = root, reboots, replay
        self.boot_id_mode, self.uptime_mode = boot_id, uptime
        self.after_boot_id, self.after_uptime = after_boot_id, after_uptime
        self.stale_ready_s, self.spontaneous_window = stale_ready_s, spontaneous_window
        self.shutdown_s, self.boot_s, self.reboot_word = shutdown_s, boot_s, reboot_word
        self.com, self.platform = com, platform
        self.now = 1000.0
        self.booted_at = -99000.0        # 開機很久了：uptime 約 100000 秒
        self.current_id = OLD_ID
        self.reboot_at: float | None = None   # 最近一次 reboot 指令執行的時刻
        self.up_at: float | None = None       # 回到可下命令的時刻
        self.via_human = False
        self.at_uboot = False
        self.detached_until = 0.0
        self.commands: list[str] = []          # 所有送進板子的命令（含 human 送的）
        self.executed_at: dict[str, float] = {}
        self.events: list[str] = []
        self.records: dict[str, dict[str, Any]] = {}
        self.queue: list[tuple[float, str]] = []
        self.seq = 100
        self.last_probe_stdout = ""
        self.consoles: list[dict[str, Any]] = []
        self.notes: dict[str, str] = {}

    # ---- 時間 ----
    def install(self, monkeypatch: Any) -> None:
        monkeypatch.setattr(time, "sleep", self.advance)
        monkeypatch.setattr(time, "monotonic", lambda: self.now)

    def advance(self, seconds: float) -> None:
        self.now += max(float(seconds), 0.01)
        self._settle()

    def _settle(self) -> None:
        if self.up_at is not None and self.now >= self.up_at and self.reboots:
            self._complete_boot()
        for due, cmd_id in list(self.queue):
            if self.now >= due:
                self.queue.remove((due, cmd_id))
                self._execute(cmd_id)

    def _complete_boot(self) -> None:
        if self.current_id == NEW_ID:
            return
        self.current_id, self.booted_at = NEW_ID, self.up_at - 5.0
        if self.after_boot_id:
            self.boot_id_mode = self.after_boot_id
        if self.after_uptime:
            self.uptime_mode = self.after_uptime

    # ---- 重開 ----
    def _start_reboot(self, *, via_human: bool) -> None:
        self.reboot_at, self.via_human = self.now, via_human
        self.up_at = self.now + self.boot_s
        self.events.append("reboot")

    def _phase(self) -> str:
        """``idle``｜``stale``（舊系統仍應答且沒有被擋）｜``closing``（關機中）｜``booting``｜``up``。"""
        if self.reboot_at is None:
            return "idle"
        if self.now >= self.up_at:
            return "up"
        if self.now < self.reboot_at + self.stale_ready_s:
            return "stale"
        if self.now < self.reboot_at + self.stale_ready_s + self.shutdown_s:
            return "closing"
        return "booting"

    def quiet_remaining(self) -> float | None:
        if self._phase() in ("closing", "booting"):
            return round(self.up_at - self.now, 1)
        return None

    def state(self) -> str:
        if self.now < self.detached_until:
            return "DETACHED"
        if self.at_uboot:
            return "RECOVERING"
        if self._phase() == "booting":
            return "READY" if self.via_human and self.spontaneous_window else "RECOVERING"
        if self._phase() == "closing" and self.via_human and not self.spontaneous_window:
            return "RECOVERING"
        return "READY"

    # ---- 板端命令 ----
    def _is_reboot(self, text: str) -> bool:
        return re.search(rf"(?:^|[;&\s]){re.escape(self.reboot_word)}\s*$", text) is not None

    def _path(self, name: str, mode: str, content: str) -> str:
        path = self.root / f"{name}-{mode}"
        if mode == "missing":
            return str(path)
        if mode == "unreadable":        # 目錄：存在，但 cat 讀不到
            path.mkdir(exist_ok=True)
            return str(path)
        path.write_text(content, encoding="utf-8")
        return str(path)

    def _shell(self, text: str) -> str:
        probe = BOOT_ID_PATH in text or UPTIME_PATH in text
        text = text.replace(BOOT_ID_PATH, self._path("boot_id", self.boot_id_mode, self.current_id + "\n"))
        up = self.now - self.booted_at
        text = text.replace(UPTIME_PATH, self._path(
            "uptime", "file" if self.uptime_mode == "ok" else self.uptime_mode, f"{up:.2f} {up / 2:.2f}\n"))
        # 逾時交給 timeout(1)：subprocess 自己的 timeout 在回收子行程時會呼叫 time.sleep，那已被換成假時鐘，
        # 主機忙碌時假時鐘會被推快，整個流程跟著錯亂。
        real = subprocess.run(["timeout", "20", "sh", "-c", text], capture_output=True, text=True, check=False)
        out = real.stdout + real.stderr
        if not probe:
            return out
        previous, self.last_probe_stdout = self.last_probe_stdout, out
        if self.replay and self.reboot_at is not None and previous:
            # 前一次的回應：內容換成「另一次開機」的 boot_id 與很小的 uptime，看起來像重開過。
            old = re.sub(r"\d+\.\d\d \d+\.\d\d", "4.20 2.10", previous.replace(self.current_id, FOREIGN_ID))
            self.last_probe_stdout = previous
            return old if self.replay == "only" else old + out
        return out

    def _execute(self, cmd_id: str) -> None:
        record = self.records[cmd_id]
        text = record["text"]
        self.executed_at[text] = self.now
        self.seq += 5
        if self._is_reboot(text):
            self._start_reboot(via_human=False)
            record.update(status="done", stdout="")
            return
        record.update(status="done", stdout=self._shell(text))

    # ---- ctx.sw ----
    def session(self, com: str) -> dict[str, Any]:
        self.advance(0.05)
        if com != self.com:
            return {"com": com, "state": "READY", "platform": self.platform}
        return {"com": com, "state": self.state(), "platform": self.platform,
                "boot_quiet_remaining_s": self.quiet_remaining(),
                "ready_reconfirm_pending": self.quiet_remaining() is not None,
                "ready_reconfirm_failed": False, "bridge_generation": 1}

    def _submit(self, text: str, extra: tuple[str, ...]) -> dict[str, Any]:
        if self.quiet_remaining() is not None:
            return {"ok": False, "error_code": "AUTOBOOT_QUIET", "_rc": 1, "_stderr": ""}
        if self.state() != "READY":
            return {"ok": False, "error_code": "SESSION_NOT_READY", "_rc": 1, "_stderr": ""}
        cmd_id = f"cmd-{len(self.records) + 1}"
        self.commands.append(text)
        self.records[cmd_id] = {"text": text, "status": "accepted", "stdout": "",
                                "expect_reboot": "--expect-reboot" in extra}
        self.queue.append((self.now + 1.0, cmd_id))
        reply: dict[str, Any] = {"ok": True, "cmd_id": cmd_id, "status": "accepted"}
        if "--expect-reboot" in extra:
            reply["expect_reboot"] = True
        return reply

    def run(self, *args: str, timeout: float = 30.0) -> dict[str, Any]:
        self.advance(0.1)
        head = args[:2]
        if head == ("cmd", "submit"):
            return self._submit(args[args.index("--cmd") + 1], args)
        if head == ("cmd", "status"):
            return {"ok": True, "command": dict(self.records.get(args[args.index("--cmd-id") + 1], {}))}
        if head == ("wal", "current-seq"):
            self.seq += 1
            return {"ok": True, "seq": self.seq}
        if head == ("log", "tail-text"):
            return {"ok": True, "lines": list(OLD_BOOT_LOG)}
        if head == ("log", "tail-raw"):
            return {"ok": True, "wal_file_exists": True, "truncated": False, "records": []}
        if head == ("session", "console-list"):
            return {"ok": True, "consoles": list(self.consoles)}
        if head == ("session", "clear"):
            self.events.append("clear")
            for due, cmd_id in self.queue:      # 還沒執行的命令隨 clear 取消，不會送到板子
                self.records[cmd_id].update(status="error", error_code="SESSION_CLEARED")
            self.queue.clear()
            self.detached_until = max(self.now + 8.0, self.up_at or 0.0)
            return {"ok": True}
        if head == ("session", "attach"):
            self.events.append("attach")
            if self.quiet_remaining() is not None:
                return {"ok": False, "error_code": "TIMEOUT"}
            self.detached_until = self.now
            return {"ok": True}
        if head == ("session", "recover"):
            self.events.append("recover")
            return {"ok": True}
        raise AssertionError(f"假板沒有這個子命令：{args!r}")

    def submit_and_wait(self, com: str, cmd: str, *, cmd_timeout: float = 12.0, settle_s: float = 1.5,
                        poll_s: float = 0.5, source: str | None = None) -> dict[str, Any]:
        sub = self.run("cmd", "submit", "--selector", com, "--cmd", cmd, "--cmd-timeout", str(cmd_timeout))
        if not sub.get("cmd_id"):
            return {"_error": "submit 未回 cmd_id", **sub}
        deadline = self.now + cmd_timeout + 10
        self.advance(settle_s)
        while self.now < deadline:
            command = self.run("cmd", "status", "--cmd-id", sub["cmd_id"])["command"]
            if command.get("status") in _TERMINAL:
                return command
            self.advance(poll_s)
        return {"_error": "cmd status 輪詢逾時", "cmd_id": sub["cmd_id"]}

    def wait_state(self, com: str, want: str, *, timeout_s: float, poll_s: float = 2.0) -> bool:
        deadline = self.now + timeout_s
        while self.now < deadline:
            if self.session(com).get("state") == want:
                return True
            self.advance(poll_s)
        return False

    # ---- ctx.human ----
    def human(self, tag: str, role: str) -> "BoardHuman":
        return BoardHuman(self, tag)

    def ctx(self, **cfg: Any) -> SimpleNamespace:
        boards = [{"com": self.com, "platform": self.platform}, {"com": "COM1", "platform": "prpl"}]
        conf = {"boards": boards, "timeouts": {"boot_wait_s": 120, "reboot_wait_s": 120}, **cfg}

        def note(name: str, content: str) -> str:
            self.notes[name] = content
            return name

        return SimpleNamespace(cfg=conf, sw=self, human=self.human, note=note, tmux=None,
                               case_dir=self.root, tag=lambda t: f"T-{t}", systemd=None)


class BoardHuman:
    """human console 前端替身。送 ``reboot`` 會讓假板走「daemon 不知情」的重開流程。"""

    def __init__(self, board: RebootBoard, tag: str) -> None:
        self._board, self._tag = board, tag

    def open(self, com: str) -> None:
        self._board.consoles.append({"client_id": self._tag, "interactive_owner": True})

    def client_id(self) -> str:
        return self._tag

    def alive(self) -> bool:
        return True

    def send_line(self, text: str) -> None:
        board = self._board
        board.commands.append(text)
        if board.at_uboot and text == "reset":
            board.at_uboot = False
            board._start_reboot(via_human=True)
        elif board._is_reboot(text):
            board._start_reboot(via_human=True)

    def send_text(self, text: str) -> None:
        self._board.commands.append(text)

    def send_key(self, key: str) -> None:
        board = self._board
        # 重開後的 autoboot 視窗：按鍵讓板子停在 U-Boot。沒重開時畫面上仍有前一次開機留下的 prompt。
        if board.reboots and board._phase() == "booting":
            board.at_uboot, board.reboot_at, board.up_at = True, None, None

    def capture(self) -> str:
        board = self._board
        if board.at_uboot or not board.reboots:
            return "U-Boot 2024.04\nbootdelay=3\n=> "
        return "root@dut:/# "

    def close(self) -> None:
        self._board.consoles = [c for c in self._board.consoles if c["client_id"] != self._tag]
