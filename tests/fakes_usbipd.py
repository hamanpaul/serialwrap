"""T6-2 L2／L3 接線 PR A2 的 usbipd 與兩塊板子替身（``tests/test_realhw_{drivers,cases}.py``、
``tests/test_stage3_suites_l23.py`` 用）。

- ``state_document``：``usbipd state`` 輸出的合成 JSON。**推論**（T6-2 L2／L3 接線設計 P37）：頂層是
  ``Devices`` 陣列，每筆有 ``BusId``（未連接但已 persisted 的裝置為 null）與 ``InstanceId``（最後一段是 USB
  serial）。待 a250113 唯讀盤點（設計 §6.2 V3）核對實機格式。
- ``FakeBench``：``usbipd``（``list``／``state``／``detach``／``attach``）、``ctx.sw``、``ctx.systemd`` 與假時鐘。
  ``install`` 把替身攔在真正的呼叫點 ``subprocess.run``；``usbipd`` 以外的命令、沒列出的子命令與其他啟動函式
  一律丟 ``AssertionError``。命令與 ``sleep`` 依序記在同一份 ``events``。

本檔只寫暫存目錄，不啟動任何程序。
"""
from __future__ import annotations

import json
import os
import subprocess
import time
from pathlib import Path
from types import SimpleNamespace
from typing import Any, Callable, Mapping

from realhw import drivers, harness
from realhw.cases import p1_hotplug


USBIPD_EXE = "/nonexistent/sw-fake-usbipd.exe"
ENDPOINT = "/run/sw-stage3-usb.sock"
BOARDS = (
    {"com": "COM0", "serial": "AC01QZT0", "busid": "8-1"},
    {"com": "COM1", "serial": "AQ00OAQ7", "busid": "8-2"},
)
OTHER_SERIAL = "SWOTHER0"


def by_id_name(serial: str) -> str:
    return f"usb-FTDI_FT232R_USB_UART_{serial}-if00-port0"


def instance_id(serial: str) -> str:
    return f"USB\\VID_0403&PID_6001\\{serial}"


def device_entry(busid: str | None, serial: str) -> dict[str, Any]:
    return {"BusId": busid, "Description": "USB Serial Converter", "InstanceId": instance_id(serial)}


def state_document(devices: Mapping[str, str]) -> dict[str, Any]:
    """``{busid: serial}`` 的合成 ``usbipd state``；另附一筆未連接的 persisted 裝置（``BusId`` 為 null）。"""
    entries = [device_entry(busid, serial) for busid, serial in devices.items()]
    entries.append(device_entry(None, "SWPERSIST"))
    return {"Devices": entries}


def refuse_process(*args: Any, **kwargs: Any) -> Any:
    raise AssertionError(f"測試不得啟動真實子程序：{args[:1]!r}")


class FakeBench:
    """兩塊板子的假 bench。``busids`` 是目前插在各 BUSID 上的裝置 serial。"""

    def __init__(self, root: Path) -> None:
        self.root = Path(root)
        self.by_id = self.root / "by-id"
        self.by_id.mkdir(parents=True)
        self.busids = {board["busid"]: board["serial"] for board in BOARDS}
        self.events: list[tuple[Any, ...]] = []
        self.attached = {board["com"]: True for board in BOARDS}
        self.sticky_ready: set[str] = set()  # detach 後仍回 READY 的 com（模擬熱移除沒被偵測到）
        self.hidden: set[str] = set()        # ``usbipd list`` 不列出的 busid
        self.attach_rcs: list[int] = []      # 依序給 attach 的 rc；用完回 0
        self.state_rc = 0
        self.now = 0.0
        self.daemon_pid = 4321               # ``ctx.systemd.main_pid()``；restart 生效時改變
        self.restart_effective = True        # False 模擬 restart 回 0 但行程沒有換
        self._hooks: list[tuple[tuple[Any, ...], Callable[[], None]]] = []
        for board in BOARDS:
            self._link(board["serial"])

    # -- 情境控制

    def once(self, event: tuple[Any, ...], action: Callable[[], None]) -> None:
        """``event`` 第一次發生（其本身效果完成）之後執行 ``action``。"""
        self._hooks.append((event, action))

    def swap(self, busid: str) -> None:
        """該 BUSID 換成別的裝置。"""
        self.busids[busid] = OTHER_SERIAL

    def hide_and_swap(self, busid: str) -> None:
        """``usbipd list`` 之後看不到該 BUSID（收尾因此會想 attach），但實際上插的是別的裝置。"""
        self.hidden.add(busid)
        self.swap(busid)

    def declared_path(self, serial: str) -> str:
        return str(self.by_id / by_id_name(serial))

    # -- 內部

    def _link(self, serial: str) -> None:
        path = self.by_id / by_id_name(serial)
        if not os.path.lexists(path):
            os.symlink(os.devnull, path)  # /dev/null 是字元裝置

    def _record(self, *event: Any) -> None:
        self.events.append(event)
        for index, (expected, action) in enumerate(self._hooks):
            if expected == event:
                del self._hooks[index]
                action()
                return

    def _usbipd(self, args: list[str]) -> tuple[int, str]:
        if args == ["list"]:
            lines = ["Connected:", "BUSID  VID:PID    DEVICE                STATE"]
            lines += [f"{busid}    0403:6001  USB Serial Converter  Attached"
                      for busid in self.busids if busid not in self.hidden]
            lines += ["", "Persisted:", "GUID  DEVICE", ""]
            self._record("list")
            return 0, "\n".join(lines)
        if args == ["state"]:
            payload = json.dumps(state_document(self.busids))
            self._record("state")
            return self.state_rc, payload
        if len(args) == 3 and args[:2] == ["detach", "-b"]:
            busid = args[2]
            for board in BOARDS:
                if board["busid"] == busid:
                    self.attached[board["com"]] = False
                    (self.by_id / by_id_name(board["serial"])).unlink(missing_ok=True)
            self._record("detach", busid)
            return 0, ""
        if len(args) == 4 and args[:3] == ["attach", "-w", "-b"]:
            busid = args[3]
            rc = self.attach_rcs.pop(0) if self.attach_rcs else 0
            if rc == 0:
                for board in BOARDS:
                    if board["busid"] == busid:
                        self.attached[board["com"]] = True
                        if self.busids[busid] == board["serial"]:
                            self._link(board["serial"])
            self._record("attach", busid)
            return rc, ""
        self._record("unexpected", tuple(args))
        raise AssertionError(f"未預期的 usbipd 子命令：{args!r}")

    def run_process(self, argv: Any, *args: Any, **kwargs: Any) -> subprocess.CompletedProcess:
        """``subprocess.run`` 的替身。"""
        words = [os.fspath(token) for token in argv]
        if words[:1] != [USBIPD_EXE]:
            self._record("unexpected", tuple(words))
            raise AssertionError(f"未預期的命令：{words!r}")
        rc, stdout = self._usbipd(words[1:])
        text = bool(kwargs.get("text") or kwargs.get("encoding") or kwargs.get("universal_newlines"))
        out: Any = stdout if text else stdout.encode("utf-8")
        err: Any = "" if text else b""
        if kwargs.get("check") and rc:
            raise subprocess.CalledProcessError(rc, words, out, err)
        return subprocess.CompletedProcess(words, rc, stdout=out, stderr=err)

    # -- 時鐘

    def monotonic(self) -> float:
        return self.now

    def sleep(self, seconds: float) -> None:
        self._record("sleep", seconds)
        self.now += seconds

    # -- ctx.sw 與 ctx.systemd

    def session(self, com: str) -> dict[str, Any]:
        serial = next(board["serial"] for board in BOARDS if board["com"] == com)
        ready = self.attached[com] or com in self.sticky_ready
        return {"com": com, "state": "READY" if ready else "DETACHED",
                "device_by_id": self.declared_path(serial), "attached_real_path": os.devnull}

    def wait_state(self, com: str, want: str, *, timeout_s: float, poll_s: float = 2.0) -> bool:
        return self.session(com)["state"] == want

    def restart(self) -> int:
        self._record("restart")
        if self.restart_effective and self.daemon_pid:
            self.daemon_pid += 1
        return 0

    def main_pid(self) -> int:
        return self.daemon_pid

    # -- 接線

    def install(self, monkeypatch: Any) -> "FakeBench":
        monkeypatch.setattr(subprocess, "run", self.run_process)
        for name in ("Popen", "call", "check_call", "check_output"):
            monkeypatch.setattr(subprocess, name, refuse_process)
        monkeypatch.setattr(os, "system", refuse_process)
        monkeypatch.setattr(p1_hotplug, "time", SimpleNamespace(monotonic=self.monotonic, sleep=self.sleep))
        monkeypatch.setattr(time, "sleep", self.sleep)  # 其他模組的 sleep 也記進事件清單
        # by-id 目錄的接點：正式值是 /dev/serial/by-id，測試改指暫存目錄。
        monkeypatch.setattr(drivers, "BY_ID_DIR", self.by_id, raising=False)
        return self

    def cfg(self, *, stage3: bool) -> dict[str, Any]:
        """``stage3``：設定檔有 ``endpoint`` 鍵、板子帶 ``device_by_id``；否則是平常執行的設定。"""
        boards = [dict(board) for board in BOARDS]
        cfg: dict[str, Any] = {"boards": boards, "usbipd_exe": USBIPD_EXE, "win_serialwrap_exe": "",
                               "timeouts": {"ready_wait_s": 5, "reboot_wait_s": 5}}
        if stage3:
            cfg["endpoint"] = ENDPOINT
            for board in boards:
                board["device_by_id"] = self.declared_path(board["serial"])
        return cfg

    def ctx(self, cfg: dict[str, Any]) -> harness.Ctx:
        """真正的 ``Ctx``、``drivers.Usbipd``、``drivers.WinSwCli``。"""
        report_dir = self.root / "report"
        return harness.Ctx(cfg=cfg, report_dir=report_dir, case_dir=report_dir / "case", sw=self, tmux=None,
                           usbipd=drivers.Usbipd(cfg["usbipd_exe"]), systemd=self,
                           win=drivers.WinSwCli(cfg["win_serialwrap_exe"]), human=None)

    # -- 查詢

    def of(self, kind: str) -> list[str]:
        """``detach``／``attach`` 事件依序的 busid。"""
        return [event[1] for event in self.events if event[0] == kind]

    def unguarded(self) -> list[tuple[Any, ...]]:
        """前一個事件不是 ``state`` 的 ``detach``／``attach``（UB-3：核對與操作之間不插入任何事）。"""
        return [event for index, event in enumerate(self.events)
                if event[0] in ("detach", "attach") and (index == 0 or self.events[index - 1] != ("state",))]


__all__ = [
    "BOARDS",
    "ENDPOINT",
    "FakeBench",
    "OTHER_SERIAL",
    "USBIPD_EXE",
    "by_id_name",
    "device_entry",
    "instance_id",
    "refuse_process",
    "state_document",
]
