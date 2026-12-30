"""``tools.stage3.bench_dut`` 的替身：假時鐘上的 serialwrap CLI 與測試板（不開任何裝置、不連任何 daemon）。

- 每個呼叫都核對完整 argv；拼錯選項、少帶 ``--endpoint`` 就直接失敗。
- 唯讀命令交給真的 ``/bin/sh`` 執行，只把板端檔案路徑換成測試檔，再混入命令回顯、CR、prompt 與 kernel 訊息；
  命令本身少了標記或語法錯誤，測試會如實失敗。
- ``--selector`` 依 daemon 的順序解析：先完整 ``session_id``，再依建立順序比對 COM 或 alias。
"""

from __future__ import annotations

import json
import re
import subprocess
from pathlib import Path
from typing import Any

from stage3_fakes import FakeClock
from tools.stage3.proc import CmdResult

KERNEL = "Linux version 6.6.1 (build@host) #1 SMP"
RELEASE = "DISTRIB_ID='prplOS'\nDISTRIB_RELEASE='4.0'\n"
_FILES = {"/proc/sys/kernel/random/boot_id": "boot_id", "/proc/uptime": "uptime", "/proc/version": "version",
          "/etc/openwrt_release": "release"}


class Boards:
    """每塊板送出 reboot 後 ``boot_s`` 秒回到 READY；``behavior`` 逐板指定異常。

    ``not_ready``：一直不是 READY；``reject``：reboot 被拒絕；``lost_reply``：板子收下 reboot 但 CLI 沒有等到回覆；
    ``same``：接受 reboot 但沒有重開；``noise``：第一次讀取的輸出缺結尾；``uptime``：沒有 boot ID；
    ``no_newline``：openwrt_release 最後一行沒有換行；``no_release``：沒有 openwrt_release；``bad_release``：該檔存在但讀不出來；``mute``：讀取命令一律失敗。
    """

    def __init__(self, root: Path, boards: dict[str, str], endpoint: str, *, cli: str = "/x/serialwrap",
                 boot_s: float = 40.0, call_s: float = 0.0, clock: FakeClock | None = None,
                 aliases: dict[str, str] | None = None) -> None:
        self.root, self.behavior, self.endpoint, self.cli = root, dict(boards), endpoint, cli
        self.boot_s, self.call_s, self.aliases = boot_s, call_s, dict(aliases or {})
        self.clock = clock or FakeClock()
        self.started = self.clock.now()
        self.reboots: list[tuple[str, float]] = []          # 實際收到 reboot 的板子
        self.calls: list[tuple[list[str], float]] = []
        self.reads: dict[str, int] = {com: 0 for com in boards}
        self._answers: dict[str, dict[str, Any]] = {}

    def elapsed(self) -> float:
        return self.clock.now() - self.started

    def _rebooted_at(self, com: str) -> float | None:
        times = [at for name, at in self.reboots if name == com]
        return times[-1] if times and self.behavior[com] != "same" else None

    def state(self, com: str) -> str:
        at = self._rebooted_at(com)
        booting = at is not None and self.elapsed() < at + self.boot_s
        return "ATTACHED" if booting or self.behavior[com] == "not_ready" else "READY"

    def _resolve(self, selector: str) -> str | None:
        for com in self.behavior:
            if selector == f"id-{com}":
                return com
        for com in self.behavior:
            if selector in (com, self.aliases.get(com)):
                return com
        return None

    def _write_files(self, com: str) -> dict[str, Path]:
        kind, at = self.behavior[com], self._rebooted_at(com)
        folder = self.root / com
        folder.mkdir(parents=True, exist_ok=True)
        up = 5000.0 + self.elapsed() if at is None else self.elapsed() - at
        content: dict[str, str | None] = {
            "boot_id": None if kind == "uptime" else f"0000000{int(at is not None)}-1111-2222-3333-444444444444\n",
            "uptime": f"{up:.2f} 1.00\n", "version": KERNEL + "\n",
            "release": {"no_release": None, "no_newline": RELEASE.rstrip()}.get(kind, RELEASE),
        }
        for name, text in content.items():
            path = folder / name
            if text is None:
                path.unlink(missing_ok=True)
            elif name == "release" and kind == "bad_release":
                path.mkdir(exist_ok=True)                   # 存在但 cat 會失敗
            else:
                path.write_text(text, encoding="utf-8")
        return {device: folder / name for device, name in _FILES.items()}

    def _console(self, com: str, command: str) -> dict[str, Any]:
        self.reads[com] += 1
        if self.behavior[com] == "mute" or self.state(com) != "READY":
            return {"status": "error", "error_code": "SESSION_NOT_READY"}
        script = command
        for device, path in self._write_files(com).items():
            script = script.replace(device, str(path))
        done = subprocess.run(["/bin/sh", "-c", script], capture_output=True, text=True, timeout=10, check=False)
        lines = done.stdout.splitlines()
        if self.behavior[com] == "noise" and self.reads[com] == 1:
            lines = lines[:-1]
        text = [command, *lines[:1], "[   12.3] br-lan: port 1 entered forwarding state", *lines[1:],
                *done.stderr.splitlines(), "root@board:~# "]
        return {"status": "done", "stdout": "\r\n".join(text)}

    def _submit(self, options: dict[str, str]) -> CmdResult:
        command = options["--cmd"]
        assert options["--source"] == "agent:stage3-bench-dut" and options["--mode"] == "line"
        assert options["--cmd-timeout"] == ("10" if command == "reboot" else "12")
        com = self._resolve(options["--selector"])
        assert com is not None, options
        if command == "reboot":
            if self.behavior[com] == "reject":
                return CmdResult(2, json.dumps({"ok": False, "error_code": "SESSION_NOT_READY"}), "", 0.0, False)
            self.reboots.append((com, self.elapsed()))
            if self.behavior[com] == "lost_reply":
                return CmdResult(-1, "", "", 0.0, True)
            answer: dict[str, Any] = {"status": "timeout"}
        else:
            assert re.match(r"n=[0-9a-f]{8};", command) and "reboot" not in command
            answer = self._console(com, command)
        cmd_id = f"c{len(self._answers)}"
        self._answers[cmd_id] = answer
        return CmdResult(0, json.dumps({"ok": True, "cmd_id": cmd_id}), "", 0.0, False)

    def __call__(self, argv: Any, *, env: Any = None, timeout: Any = None, **_: Any) -> CmdResult:
        argv = list(argv)
        self.calls.append((argv, timeout))
        assert argv[:3] == [self.cli, "--endpoint", self.endpoint], argv
        assert isinstance(timeout, (int, float)) and timeout > 0
        self.clock.sleep(self.call_s)
        args = argv[3:]
        if args == ["session", "list"]:
            document: dict[str, Any] = {"ok": True, "sessions": [
                {"com": com, "session_id": f"id-{com}", "alias": self.aliases.get(com), "state": self.state(com)}
                for com in self.behavior]}
        elif args[:3] == ["cmd", "status", "--cmd-id"] and len(args) == 4:
            document = {"ok": True, "command": self._answers[args[3]]}
        else:
            options = dict(zip(args[2::2], args[3::2]))
            assert args[:2] == ["cmd", "submit"] and len(args) == 12, args
            assert set(options) == {"--selector", "--cmd", "--source", "--mode", "--cmd-timeout"}, args
            return self._submit(options)
        return CmdResult(0, json.dumps(document), "", 0.0, False)
