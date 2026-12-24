"""subprocess 薄包裝＋純解析函式。禁 import sw_core（測部署後系統）。"""
from __future__ import annotations

import json
import os
import re
import stat
import subprocess
import time
from pathlib import Path

# udev 依 USB serial 建立的連結目錄；呼叫端每次取用時才讀這個名稱。
BY_ID_DIR = Path("/dev/serial/by-id")

_ANSI = re.compile(r"\x1b(?:\[[0-9;?]*[A-Za-z]|\([A-Za-z]|[=>])")


def strip_ansi(text: str) -> str:
    return _ANSI.sub("", text)


def find_marker(pane_text: str, marker: str) -> bool:
    return marker in strip_ansi(pane_text)


def parse_usbipd_list(output: str) -> list[str]:
    """回傳 Connected 段的 BUSID 清單（序列裝置歸屬由 config 的 serial↔busid 對照另行判定）。"""
    busids: list[str] = []
    in_connected = False
    for line in output.splitlines():
        if line.startswith("Connected:"):
            in_connected = True
            continue
        if line.startswith("Persisted:"):
            break
        if in_connected:
            m = re.match(r"^(\d+-\d+)\s", line)
            if m:
                busids.append(m.group(1))
    return busids


def _usbipd_devices(state: str | None) -> list[tuple[str | None, str]] | None:
    """``usbipd state`` 的 JSON → 每個裝置的 (BUSID, 小寫 USB serial)；沒接上的裝置 BUSID 為 None。

    任一筆缺欄位或型別不對就整份回 None：少看一筆，就不能排除 serial 重複。欄位名與 ``InstanceId`` 最後一段是
    USB serial 屬推論（T6-2 L2／L3 接線設計 P37），待實機盤點；格式不同時結果是核對不成立，不會誤動裝置。
    """
    if not isinstance(state, str):
        return None
    try:
        document = json.loads(state)
    except (ValueError, RecursionError):
        return None
    entries = document.get("Devices") if isinstance(document, dict) else None
    if not isinstance(entries, list):
        return None
    devices: list[tuple[str | None, str]] = []
    for entry in entries:
        if not isinstance(entry, dict) or "BusId" not in entry:
            return None
        busid, instance = entry["BusId"], entry.get("InstanceId")
        if not (busid is None or isinstance(busid, str)) or not isinstance(instance, str):
            return None
        devices.append((busid, instance.rsplit("\\", 1)[-1].casefold()))
    return devices


def _declared_link_ok(board: dict, by_id_dir: Path, serial: str) -> bool:
    """宣告的路徑在 by-id 目錄下、檔名含 ``_<serial>-if``，而且解析到存在的字元裝置。只查檔案屬性，不開裝置。"""
    declared = board.get("device_by_id")
    if not isinstance(declared, str):
        return False
    path = Path(declared)
    if path.parent != Path(by_id_dir) or f"_{serial}-if" not in path.name:
        return False
    try:
        return stat.S_ISCHR(os.stat(path).st_mode)
    except (OSError, ValueError):
        return False


def usb_identity_confirmed(state: str | None, by_id_dir: Path, boards: list[dict], *,
                           require_link: bool) -> bool:
    """``boards`` 每塊板的 BUSID、serial 與宣告路徑是否逐項相符（T6-2 L2／L3 接線設計 UB-1）。

    Windows 端：恰有一個裝置在該 BUSID，它的 serial 就是該板的，而且沒有別的裝置有相同 serial。
    Linux 端（``require_link``）：宣告的 by-id 路徑成立；attach 之前板子不在這一側，傳 False。
    查不清楚（命令失敗、不是 JSON、欄位缺漏、沒有板子）一律回 False。不啟動任何程序。
    """
    devices = _usbipd_devices(state)
    if devices is None or not boards:
        return False
    for board in boards:
        busid, serial = board.get("busid"), board.get("serial")
        if not (isinstance(busid, str) and busid and isinstance(serial, str) and serial):
            return False
        wanted = serial.casefold()
        if [found for bus, found in devices if bus == busid] != [wanted]:
            return False
        if [bus for bus, found in devices if found == wanted] != [busid]:
            return False
        if require_link and not _declared_link_ok(board, by_id_dir, serial):
            return False
    return True


def parse_win_held(payload: dict) -> list[dict]:
    """Windows 端 session list → 仍持有裝置 handle 的 session。"""
    held: list[dict] = []
    for s in payload.get("sessions") or []:
        state = (s.get("state") or "").upper()
        if state in ("DETACHED", "RELEASED", ""):
            continue
        held.append({
            "com": s.get("com") or "",
            "state": state,
            "device_by_id": s.get("device_by_id") or "",
        })
    return held


def match_held_for_serial(held: list[dict], serial: str) -> dict | None:
    for item in held:
        if serial and serial in (item.get("device_by_id") or ""):
            return item
    if held and not any(item.get("device_by_id") for item in held):
        return held[0]
    return None


def plan_hp_rescue(win_available: bool, held_com: str | None, retries_done: int,
                   *, max_retries: int = 2) -> tuple[str, ...]:
    if retries_done >= max_retries:
        return ("fail_attended",)
    if win_available and held_com:
        return (f"win_release:{held_com}", "attach_retry")
    return ("attach_retry",)


def classify_topology_run(rc: int, log_tail: str) -> tuple[str, str, str, str]:
    tail = log_tail or ""
    if rc == 0:
        if "SKIP：" in tail:
            return ("SKIP", "environment", "docker_unavailable", "script 回報 docker 不可用（SKIP）")
        return ("PASS", "", "", "")
    if rc == -1:
        return ("FAIL", "environment", "harness_timeout", "realhw wrapper 整體逾時遭終止")
    fail_lines = [ln.strip() for ln in tail.splitlines() if "FAIL:" in ln]
    reason = fail_lines[-1] if fail_lines else f"script 異常結束 rc={rc}（log 尾段無 FAIL 行）"
    if "docker build 失敗" in tail:
        return ("FAIL", "environment", "docker_build_failed", reason)
    if "逾時未就緒" in tail:
        return ("FAIL", "environment", "harness_not_ready", reason)
    return ("FAIL", "test", "tunnel_assertion_failed", reason)


def remote_state_dir(env: dict[str, str] | None = None) -> Path:
    e = os.environ if env is None else env
    run = (e.get("SERIALWRAP_RUN_DIR") or "").strip()
    if run:
        return Path(os.path.expanduser(run)) / "remote"
    state = (e.get("SERIALWRAP_STATE_DIR") or "").strip()
    if state:
        return Path(os.path.expanduser(state)) / "remote"
    xrt = (e.get("XDG_RUNTIME_DIR") or "").strip()
    if xrt:
        return Path(xrt) / "serialwrap" / "remote"
    state_home = (e.get("XDG_STATE_HOME") or "").strip()
    base = Path(os.path.expanduser(state_home)) if state_home else Path.home() / ".local/state"
    return base / "serialwrap" / "run" / "remote"


def _run(argv: list[str], timeout: float = 30.0) -> subprocess.CompletedProcess:
    return subprocess.run(argv, capture_output=True, text=True, encoding="utf-8",
                          errors="replace", timeout=timeout)


class SwCli:
    """已安裝 serialwrap CLI 的薄包裝；stdout 嘗試 JSON 解析。

    exe 可注入絕對路徑以 pin 部署版（#154 防線）；預設 "serialwrap" 走 PATH，行為不變。
    endpoint（Stage 3 P-5，選填）：有值時每次呼叫的 argv 為 ``[exe, "--endpoint", endpoint, *args]``
    （``--endpoint`` 是根層選項）；未給時 argv 與既往相同。throwaway daemon 不經這個類別，不受影響。
    """

    def __init__(self, exe: str = "serialwrap", endpoint: str | None = None) -> None:
        self._exe = exe
        self._endpoint = endpoint

    def run(self, *args: str, timeout: float = 30.0) -> dict:
        prefix = ["--endpoint", self._endpoint] if self._endpoint else []
        cp = _run([self._exe, *prefix, *args], timeout=timeout)
        out = cp.stdout.strip()
        try:
            data = json.loads(out) if out else {}
        except json.JSONDecodeError:
            data = {"_raw": out}
        data["_rc"] = cp.returncode
        data["_stderr"] = cp.stderr.strip()
        return data

    def sessions(self) -> list[dict]:
        return self.run("session", "list").get("sessions") or []

    def session(self, com: str) -> dict:
        for s in self.sessions():
            if s.get("com") == com:
                return s
        return {}

    def submit_and_wait(self, com: str, cmd: str, *, cmd_timeout: float = 12.0,
                        settle_s: float = 1.5, poll_s: float = 0.5,
                        source: str | None = None) -> dict:
        """cmd submit → 輪詢 cmd status 到 done（坑：submit 後立刻讀有 line race）。"""
        argv = ["cmd", "submit", "--selector", com, "--cmd", cmd,
                "--cmd-timeout", str(cmd_timeout)]
        if source:
            argv.extend(("--source", source))
        sub = self.run(*argv)
        cmd_id = sub.get("cmd_id")
        if not cmd_id:
            return {"_error": "submit 未回 cmd_id", **sub}
        deadline = time.monotonic() + cmd_timeout + 10
        time.sleep(settle_s)
        while time.monotonic() < deadline:
            st = self.run("cmd", "status", "--cmd-id", str(cmd_id))
            command = st.get("command") or {}
            if command.get("status") in ("done", "error", "timeout"):
                return command
            time.sleep(poll_s)
        return {"_error": "cmd status 輪詢逾時", "cmd_id": cmd_id}

    def wait_state(self, com: str, want: str, *, timeout_s: float, poll_s: float = 2.0) -> bool:
        deadline = time.monotonic() + timeout_s
        while time.monotonic() < deadline:
            if self.session(com).get("state") == want:
                return True
            time.sleep(poll_s)
        return False


class TmuxCtl:
    def __init__(self, prefix: str) -> None:
        self._prefix = prefix

    def name(self, tag: str) -> str:
        return f"{self._prefix}-{tag}-{os.getpid()}"

    def new(self, session: str, command: str) -> None:
        _run(["tmux", "new-session", "-d", "-s", session, command])

    def send(self, session: str, text: str, *, enter: bool = True) -> None:
        _run(["tmux", "send-keys", "-t", session, "-l", "--", text])
        if enter:
            _run(["tmux", "send-keys", "-t", session, "Enter"])

    def send_key(self, session: str, key: str) -> None:  # 例："Tab"、"Enter"
        _run(["tmux", "send-keys", "-t", session, key])

    def capture(self, session: str) -> str:
        return _run(["tmux", "capture-pane", "-p", "-t", session]).stdout

    def alive(self, session: str) -> bool:
        return _run(["tmux", "has-session", "-t", session]).returncode == 0

    def pane_pid(self, session: str) -> str:
        return _run(["tmux", "display-message", "-p", "-t", session,
                     "#{pane_pid}"]).stdout.strip()

    def capture_history(self, session: str) -> tuple[str, bool]:
        """含 scrollback 的整段擷取；回傳 (文字, 是否可能被截斷)。

        ``history_size`` 達到 ``history_limit`` 時舊行已被捲出 scrollback，擷取不完整，呼叫端不得據此判 PASS。
        """
        text = _run(["tmux", "capture-pane", "-p", "-S", "-", "-t", session]).stdout
        info = _run(["tmux", "display-message", "-p", "-t", session,
                     "#{history_size} #{history_limit}"]).stdout.split()
        truncated = (len(info) != 2 or not info[0].isdigit() or not info[1].isdigit()
                     or int(info[1]) <= 0 or int(info[0]) >= int(info[1]))
        return text, truncated

    def kill(self, session: str) -> None:
        _run(["tmux", "kill-session", "-t", session])


class Usbipd:
    def __init__(self, exe: str) -> None:
        self._exe = exe

    def list_busids(self) -> list[str]:
        return parse_usbipd_list(_run([self._exe, "list"]).stdout)

    def state(self) -> str | None:
        """``usbipd state`` 的 stdout（唯讀查詢）；命令失敗、逾時或無法啟動都回 None。"""
        try:
            cp = _run([self._exe, "state"])
        except (OSError, subprocess.SubprocessError):
            return None
        return cp.stdout if cp.returncode == 0 else None

    def detach(self, busid: str) -> None:
        _run([self._exe, "detach", "-b", busid])

    def attach(self, busid: str) -> int:
        return _run([self._exe, "attach", "-w", "-b", busid], timeout=60).returncode


class Systemd:
    UNIT = "serialwrap"

    def restart(self) -> int:
        return _run(["sudo", "-n", "systemctl", "restart", self.UNIT]).returncode

    def main_pid(self) -> int:
        out = _run(["systemctl", "show", "-p", "MainPID", self.UNIT]).stdout
        try:
            return int(out.strip().split("=", 1)[1])
        except (IndexError, ValueError):
            return 0


def cfg_endpoint(cfg: dict) -> str | None:
    """設定的受測端點（非空字串才算）；沒設回 None，代表受測的是部署中的預設 daemon。"""
    value = cfg.get("endpoint")
    return value if isinstance(value, str) and value.strip() else None


def endpoint_socket_path(endpoint: str) -> str | None:
    """由 explicit endpoint 求本側 Unix socket 路徑（格式同 ``sw-proto`` 的 ``parse_endpoint``）。

    不含 ``://`` 時就是 socket 路徑本身；``unix:///abs`` 取路徑部分；其他形式（含 ``tcp://``）回 None。
    """
    if not isinstance(endpoint, str) or not endpoint.strip():
        return None
    if "://" not in endpoint:
        return endpoint
    if not endpoint.startswith("unix://"):
        return None
    path = endpoint[len("unix://"):]
    if not path.startswith("/") or "?" in path or "#" in path:
        return None
    return path


class EndpointDaemon:
    """本側 daemon 的重啟驅動（Stage 3 P-8；擁有者 12-19 裁決 D1 (a)＋編排者更正）。

    介面與 ``Systemd`` 相同（``restart() -> int``、``main_pid() -> int``），只在設定（realhw 設定檔或
    reliability 的 testbed）有 ``endpoint`` 時取代 ``Systemd`` 放進 ``ctx.systemd``。重啟改用本側 daemon 的 on-demand ``daemon restart``
    （CLI 內部 stop → 等舊行程全數退出 → 以同一 socket start），不經 sudo／systemctl。
    """

    def __init__(self, exe: str, endpoint: str) -> None:
        self._exe = exe
        self._endpoint = endpoint
        self._sw = SwCli(exe, endpoint=endpoint)

    def main_pid(self) -> int:
        """經帶 ``--endpoint`` 的 ``daemon status`` 取 pid；``ok`` 為真且 pid 是大於 0 的 int（bool 不算）才回傳，否則 0。"""
        try:
            doc = self._sw.run("daemon", "status")
        except (OSError, subprocess.SubprocessError):
            return 0
        pid = doc.get("pid")
        if doc.get("ok") is True and isinstance(pid, int) and not isinstance(pid, bool) and pid > 0:
            return pid
        return 0

    def restart(self) -> int:
        """依序：求 socket 路徑 → 起點 pid → ``[exe, "--socket", path, "daemon", "restart"]`` → 終點 pid 必須改變。

        任一步失敗都回非 0；socket 路徑求不到或起點 pid 取不到時不呼叫 restart。不重試、不自行 sleep。
        """
        socket_path = endpoint_socket_path(self._endpoint)
        if socket_path is None:
            return 2
        pid0 = self.main_pid()
        if pid0 <= 0:
            return 3
        try:
            cp = _run([self._exe, "--socket", socket_path, "daemon", "restart"], timeout=60.0)
        except (OSError, subprocess.SubprocessError):
            return 4
        if cp.returncode != 0:
            return cp.returncode if cp.returncode > 0 else 4
        pid1 = self.main_pid()
        if pid1 <= 0 or pid1 == pid0:
            return 5
        return 0


class WinSwCli:
    """Windows 端 serialwrap.exe 薄包裝。"""

    def __init__(self, exe: str) -> None:
        self._exe = exe or ""

    def available(self) -> bool:
        return bool(self._exe) and Path(self._exe).exists()

    def run(self, *args: str, timeout: float = 30.0) -> dict:
        if not self.available():
            return {"_rc": -1, "_stderr": "win serialwrap.exe 未設定或不存在", "_raw": ""}
        cp = _run([self._exe, *args], timeout=timeout)
        out = cp.stdout.strip()
        try:
            data = json.loads(out) if out else {}
        except json.JSONDecodeError:
            data = {"_raw": out}
        data["_rc"] = cp.returncode
        data["_stderr"] = cp.stderr.strip()
        return data

    def held_devices(self) -> list[dict]:
        return parse_win_held(self.run("session", "list"))

    def release(self, com: str) -> dict:
        return self.run("device", "release", "--selector", com,
                        "--source", "agent:realhw", "--reason", "realhw hp-rescue")
