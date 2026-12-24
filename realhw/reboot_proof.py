"""板子真的重開過的證明（v0.5.3 裁決「TestPilot 與實機案例」C4；realhw 與 regression 共用）。

``reboot`` 被接受、session 走過 RECOVERING 再回到 READY、log 裡有 U-Boot banner，都不能證明板子重開過。
唯一採用的證據是在板子上讀到的值：

- 有 ``/proc/sys/kernel/random/boot_id`` 的板子：重開前後的值不同。
- 沒有這個檔的板子：``/proc/uptime`` 變小。
- 重開前、後必須是同一種證據；讀取失敗不是證據，也不會從 boot_id 退到 uptime。

每次讀取都帶新的 nonce，只採夾在該 nonce 起訖標記之間的內容，緩衝裡的舊輸出與前一次的回應因此不會被採用。
命令回顯印的是未展開的 ``$n``，不會被當成標記。命令不得含 ``reboot`` 字樣，daemon 會把它當成重開指令。
"""
from __future__ import annotations

import dataclasses
import re
import secrets
import time
from typing import Any

from .harness import CaseResult

REASON_CODE = "reboot_unproven"
UNPROVEN = "無法證明重開"
_BOOT_ID_FILE = "/proc/sys/kernel/random/boot_id"
_UUID = re.compile(r"[0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12}", re.I)
_UPTIME = re.compile(r"(\d+\.\d+) \d+\.\d+")
_NO_FILE = "none"
_TERMINAL = ("done", "error", "timeout", "canceled")
_SETTLE_S = 3.0          # 值還沒變時，隔多久再讀一次
_GRACE_S = 30.0          # READY 可能到期限前才回來，至少留這麼久讀一次
_BASELINE_S = 30.0


@dataclasses.dataclass(frozen=True)
class Reading:
    """一次讀取的結果。``kind`` 為 ``boot_id``、``uptime``，或讀不到時的空字串；``info`` 說明來源或失敗原因。"""

    kind: str
    value: str
    info: str

    @property
    def ok(self) -> bool:
        return bool(self.kind)


def reboot_cmd(cfg: dict[str, Any]) -> str:
    """testbed 的 ``reboot_cmd``；沒設或空字串時為 ``reboot``。"""
    return str(cfg.get("reboot_cmd") or "reboot")


def probe_command(nonce: str) -> str:
    """讀 boot_id 與 uptime 的單行命令；boot_id 檔不存在時多印一行 ``none``。刻意短，長命令在 console 會被截斷。"""
    return (f'n={nonce};f={_BOOT_ID_FILE};echo "SW<$n";[ -e $f ]||echo {_NO_FILE};'
            'cat $f /proc/uptime;echo "SW>$n"')


def parse_probe(stdout: str, nonce: str) -> tuple[str, str]:
    """``(kind, value)``；不是這次的完整回應、或內容認不出來時回 ``("", 原因)``。夾在中間的 kernel 訊息忽略。"""
    lines = [line.strip() for line in (stdout or "").replace("\r", "\n").split("\n")]
    begin, end = f"SW<{nonce}", f"SW>{nonce}"
    if lines.count(begin) != 1 or lines.count(end) != 1 or lines.index(begin) > lines.index(end):
        return "", "no_matching_answer"
    body = lines[lines.index(begin) + 1:lines.index(end)]
    boot_ids = [line.lower() for line in body if _UUID.fullmatch(line)]
    if boot_ids:
        return ("boot_id", boot_ids[0]) if len(boot_ids) == 1 else ("", "ambiguous_boot_id")
    if _NO_FILE not in body:
        return "", "boot_id_unreadable"
    uptimes = [match.group(1) for match in map(_UPTIME.fullmatch, body) if match]
    return ("uptime", uptimes[0]) if len(uptimes) == 1 else ("", "uptime_unreadable")


def read(ctx: Any, com: str) -> Reading:
    """在板子上讀一次。被 daemon 拒絕時 ``info`` 以 ``submit:`` 開頭。不保留 console 原文。"""
    nonce = secrets.token_hex(4)
    sub = ctx.sw.run("cmd", "submit", "--selector", com, "--cmd", probe_command(nonce),
                     "--source", "agent:reboot-proof", "--mode", "line", "--cmd-timeout", "12")
    cmd_id = sub.get("cmd_id")
    if not cmd_id:
        return Reading("", "", f"submit:{sub.get('error_code') or sub.get('_stderr') or 'no_cmd_id'}")
    deadline = time.monotonic() + 25.0
    while time.monotonic() < deadline:
        command = ctx.sw.run("cmd", "status", "--cmd-id", str(cmd_id)).get("command") or {}
        status = command.get("status")
        if status == "done":
            kind, value = parse_probe(str(command.get("stdout") or ""), nonce)
            return Reading(kind, value if kind else "", str(cmd_id) if kind else f"{cmd_id}:{value}")
        if status in _TERMINAL:
            return Reading("", "", f"{cmd_id}:{command.get('error_code') or status}")
        time.sleep(0.5)
    return Reading("", "", f"{cmd_id}:status_timeout")


def changed(before: Reading, after: Reading) -> bool:
    """``after`` 是否證明板子在 ``before`` 之後重開過。"""
    if not before.ok or before.kind != after.kind:
        return False
    if before.kind == "boot_id":
        return after.value != before.value
    return float(after.value) < float(before.value)


def _command_ready(session: dict[str, Any]) -> bool:
    return (session.get("state") == "READY" and session.get("boot_quiet_remaining_s") is None
            and not session.get("ready_reconfirm_pending") and not session.get("ready_reconfirm_failed"))


def unproven(detail: str) -> CaseResult:
    return CaseResult("FAIL", reason=f"{UNPROVEN}：{detail}", category="environment", reason_code=REASON_CODE)


class RebootProof:
    """一次重開的前後兩次讀取。用法：``take`` 讀基準 → 送重開指令 → ``wait`` 等到讀出改變的值。"""

    def __init__(self, ctx: Any, com: str, before: Reading) -> None:
        self._ctx, self._com, self.before = ctx, com, before
        self.after = Reading("", "", "尚未讀取")

    @classmethod
    def take(cls, ctx: Any, com: str) -> "RebootProof | CaseResult":
        """重開前的基準。取不到就回 FAIL：沒有基準，之後怎樣都證明不了，也就不必重開板子。

        首次讀取遇到 console 雜訊或逾時（即使單次就耗完 ``_BASELINE_S`` 視窗）仍至少重試一次（5b177e9-5）。
        """
        deadline = time.monotonic() + _BASELINE_S
        attempts = 0
        while True:
            attempts += 1
            before = read(ctx, com)
            if before.ok:
                return cls(ctx, com, before)
            if attempts >= 2 and time.monotonic() >= deadline:
                ctx.note("reboot-proof.txt", f"before: {before}\n")
                return unproven(f"重開前 boot_id 與 uptime 都取不到（{before.info}）")
            time.sleep(_SETTLE_S)

    def check(self) -> bool:
        """現在讀一次，回傳是否已證明重開過。"""
        self.after = read(self._ctx, self._com)
        return changed(self.before, self.after)

    def wait(self, deadline: float) -> CaseResult | None:
        """等到證明成立回 None；到期限仍不成立回 FAIL。只在 session 可下命令時讀，不打擾開機中的板子。"""
        deadline = max(deadline, time.monotonic() + _GRACE_S)
        proven = False
        while True:
            session = self._ctx.sw.session(self._com)
            if _command_ready(session):
                proven = self.check()
            if proven or session.get("ready_reconfirm_failed") or time.monotonic() >= deadline:
                break
            time.sleep(_SETTLE_S)
        self._ctx.note("reboot-proof.txt", f"before: {self.before}\nafter: {self.after}\nproven: {proven}\n")
        return None if proven else self.failure()

    def failure(self) -> CaseResult:
        if not self.after.ok:
            return unproven(f"重開後取不到板端證據（{self.after.info}）")
        return unproven(f"{self.before.kind} 前後為 {self.before.value} → {self.after.value}，板子沒有重開")
