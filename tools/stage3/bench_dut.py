"""實機測試板的重開與指紋（T6-2 L2／L3 接線設計 §3.6 PR F）；供 A/B manifest 的 ``reset_argv``、``fingerprint_argv`` 使用。

用法::

    python3 -m tools.stage3 bench-dut reset --cli {cli_exe} --endpoint {endpoint} \\
        --board COM0=<板號> --board COM1=<板號>
    python3 -m tools.stage3 bench-dut fingerprint …（參數相同）

- 每塊板都必須指定板號（``/proc/nvram/boardid`` 的值）。USB 序號只能認線，不能認板：同一條線可能被換接到不可重開的板子。
  兩個動作都先核對每塊板，``reset`` 讀完基準後再核對一次；任一塊不符或讀不到，就一塊都不重開。重開命令本身也帶著板號條件，
  由板子自己比對，相符才執行：核對之後才換線時，換上來的板子不會重開。
- ``reset``：先讀到每塊板的重開前基準，才對每塊板各送**一次** ``reboot``，再等到板端 boot ID 改變（沒有 boot ID 的
  板子改看 uptime 變小，規則同 ``realhw.reboot_proof``）。全部證明重開才回 0，並輸出每塊板的
  秒數。任一塊讀不到基準時，一塊都不重開。
- ``fingerprint``：讀 ``/proc/version`` 與 ``/etc/openwrt_release``，向 stdout 輸出一個 JSON 物件，鍵為 ``<COM>.<欄位>``，值都是
  字串。只讀不寫。
- 端點套用與 A/B manifest 相同的規則（IN-1），正式 daemon 的 socket 目錄一律拒絕，指過去的符號連結也拒絕；
  A/B 執行時還必須與 ``SW_STAGE3_DUT_ENDPOINT``（已核對過板子的那個 daemon）相同。所有 serialwrap 呼叫都帶 ``--endpoint``。
- 以 COM 名稱在 ``session list`` 找到唯一的 session 後，一律用完整 ``session_id`` 指定對象：``--selector COM1`` 也會比對
  alias，另一塊板的 alias 剛好叫 ``COM1`` 時會送錯板子。
- 重開只送一次，失敗不重送。送出失敗時板子仍可能已收到，訊息會照實說明。
- 時間上限由呼叫端以 ``SW_STAGE3_DUT_BUDGET_S`` 給定；沒有給或不合法就不執行。

結束碼：0 成功；1 有板子沒完成（stderr 指出哪一塊與原因）；2 輸入不合法。輸出不含 console 原文。
"""

from __future__ import annotations

import json
import math
import os
import re
import secrets
import sys
import time
from typing import Any, Callable, Mapping, Sequence

from realhw import reboot_proof

from .ab_manifest import _OFFICIAL_SOCKET_DIR_NAME, validate_linux_endpoint
from .dut_state import DUT_BUDGET_KEY, DUT_ENDPOINT_KEY
from .proc import Runner, run_cmd, run_json
from .reason_codes import HarnessError

_BASELINE_S = 30.0
_CALL_TIMEOUT_S = 15.0
_READ_S = 25.0
_POLL_S = 0.5
_SETTLE_S = 3.0
_MARGIN_S = 2.0                 # 在呼叫端強制結束之前自己先收尾並說明原因
_TERMINAL = ("done", "error", "timeout", "canceled")
_ERROR_CODE = re.compile(r"[A-Z][A-Z0-9_]{0,63}")
_RELEASE = re.compile(r"DISTRIB_(ID|RELEASE|REVISION|TARGET)=['\"]?([^'\"]*)['\"]?")
_BOARD_ID_PATH = "/proc/nvram/boardid"
_BOARD = re.compile(r"(COM[0-9]+)=([A-Za-z0-9][A-Za-z0-9_.-]{0,63})")
_SOURCE = "agent:stage3-bench-dut"


def _on_board(board_id: str, action: str, otherwise: str = "") -> str:
    """只在板號完全相符的板子上執行 ``action`` 的單行命令；讀不到板號算不符。

    刻意用 ``case``：傳送途中換線時，換上來的板子可能只收到一段，甚至把兩次的片段接成一行。``action`` 後面固定有 ``;;``，
    少了前面的比對就是語法錯誤，整行都不執行；板號比對兩份，片段接起來時不會剛好變成另一塊板的板號。
    ``board_id`` 只含 ``_BOARD`` 允許的字元，不需跳脫，也不會等於讀取失敗時的 ``/``。
    """
    other = f" *) {otherwise};;" if otherwise else ""
    return f"v=$(cat {_BOARD_ID_PATH}||echo /);case $v=$v in {board_id}={board_id}) {action};;{other} esac"


class _Bench:
    """對指定 endpoint 的 serialwrap 呼叫；每個呼叫的逾時都不超過剩餘時間。"""

    def __init__(self, cli: str, endpoint: str, budget_s: float, *, run: Runner, clock: Callable[[], float],
                 sleep: Callable[[float], None], env: Mapping[str, str]) -> None:
        self._prefix = [cli, "--endpoint", endpoint]
        self._run, self._clock, self._sleep, self._env = run, clock, sleep, dict(env)
        self._deadline = clock() + budget_s

    def now(self) -> float:
        return self._clock()

    def remaining(self) -> float:
        return self._deadline - self._clock()

    def pause(self, seconds: float) -> None:
        self._sleep(max(0.0, min(seconds, self.remaining())))

    def call(self, *args: str) -> dict[str, Any]:
        """回傳 JSON 物件；無法執行、逾時或不是 JSON 時回空物件，非零結束碼只保留 ``error_code``。"""
        remaining = self.remaining()
        if remaining <= 0:
            return {}
        try:
            result, document = run_json(self._run, [*self._prefix, *args], env=self._env,
                                        timeout=min(_CALL_TIMEOUT_S, remaining))
        except OSError:
            return {}
        if document is None or result.timed_out:
            return {}
        return document if result.rc == 0 else {"error_code": document.get("error_code")}

    def submit(self, session_id: str, command: str, cmd_timeout: int, *flags: str) -> tuple[str, str]:
        """送一次命令；接受時回 ``(cmd_id, "")``，否則回 ``("", 受控的錯誤碼)``。"""
        answer = self.call("cmd", "submit", "--selector", session_id, "--cmd", command, "--source", _SOURCE,
                           "--mode", "line", "--cmd-timeout", str(cmd_timeout), *flags)
        cmd_id = answer.get("cmd_id")
        if answer.get("ok") is True and isinstance(cmd_id, str) and cmd_id:
            return cmd_id, ""
        code = answer.get("error_code")
        return "", code if isinstance(code, str) and _ERROR_CODE.fullmatch(code) else "no reply"

    def output(self, session_id: str, command: str) -> str | None:
        """執行一條唯讀命令並回傳輸出；沒有正常完成回 None。"""
        cmd_id, _ = self.submit(session_id, command, 12)
        if not cmd_id:
            return None
        until = self._clock() + _READ_S
        while self._clock() < until and self.remaining() > 0:
            row = self.call("cmd", "status", "--cmd-id", cmd_id).get("command")
            status = row.get("status") if isinstance(row, dict) else None
            if status == "done":
                return str(row.get("stdout") or "")
            if status in _TERMINAL:
                return None
            self.pause(_POLL_S)
        return None

    def reading(self, session_id: str, board_id: str) -> reboot_proof.Reading:
        """板號與 boot ID／uptime 在同一條命令內取得；板號不符時沒有讀值。"""
        nonce = secrets.token_hex(4)
        text = self.output(session_id, _on_board(board_id, reboot_proof.probe_command(nonce)))
        if text is None:
            return reboot_proof.Reading("", "", "no answer")
        kind, value = reboot_proof.parse_probe(text, nonce)
        return reboot_proof.Reading(kind, value if kind else "", "" if kind else value)

    def is_board(self, session_id: str, board_id: str) -> bool | None:
        """由板子自己比對板號；讀不到板號算不符，console 雜訊使結果不完整時回 None。"""
        nonce = secrets.token_hex(4)
        text = self.output(session_id, _on_board(board_id, f"echo ID={nonce}", f"echo NO={nonce}")) or ""
        lines = {line.strip() for line in text.replace("\r", "\n").split("\n")}
        same, other = f"ID={nonce}" in lines, f"NO={nonce}" in lines
        return same if same != other else None

    def _rows(self) -> list[dict[str, Any]]:
        rows = self.call("session", "list").get("sessions")
        return [row for row in rows if isinstance(row, dict)] if isinstance(rows, list) else []

    def sessions(self, boards: Sequence[str]) -> dict[str, str] | None:
        """COM → ``session_id``；任一 COM 不是恰好一列、沒有 ID 或 ID 重複時回 None。"""
        rows, found = self._rows(), {}
        for com in boards:
            ids = [row.get("session_id") for row in rows if row.get("com") == com]
            if len(ids) != 1 or not isinstance(ids[0], str) or not ids[0]:
                return None
            found[com] = ids[0]
        return found if len(set(found.values())) == len(found) else None

    def ready(self, session_id: str) -> bool:
        found = [row for row in self._rows() if row.get("session_id") == session_id]
        if len(found) != 1:
            return False
        row = found[0]
        return (row.get("state") == "READY" and row.get("boot_quiet_remaining_s") is None
                and not row.get("ready_reconfirm_pending") and not row.get("ready_reconfirm_failed"))


def _section(text: str | None, begin: str, end: str) -> list[str] | None:
    """兩個標記之間的各行（去掉 CR 與前後空白）；標記不是各恰好一行時回 None。"""
    lines = [line.strip() for line in (text or "").replace("\r", "\n").split("\n")]
    if lines.count(begin) != 1 or lines.count(end) != 1 or lines.index(begin) > lines.index(end):
        return None
    return lines[lines.index(begin) + 1:lines.index(end)]


def _retry(bench: _Bench, window_s: float, attempt: Callable[[], Any]) -> Any:
    """在時限內重試唯讀查詢，至少試兩次（console 雜訊可能毀掉一次）；都不成立回 None。"""
    until, tries = bench.now() + window_s, 0
    while bench.remaining() > 0:
        value = attempt()
        tries += 1
        if value is not None:
            return value
        if tries >= 2 and bench.now() >= until:
            return None
        bench.pause(_SETTLE_S)
    return None


def identify(bench: _Bench, boards: Mapping[str, str], expected: Mapping[str, str]) -> list[str]:
    """逐塊核對板號；不符就立刻停，不再向其他板子送命令。空清單表示全部相符。"""
    for com, session_id in boards.items():
        same = _retry(bench, _BASELINE_S,
                      lambda: bench.is_board(session_id, expected[com]) if bench.ready(session_id) else None)
        if same is None:
            return [f"{com}: board identity unknown"]
        if not same:
            return [f"{com}: NOT the expected board"]
    return []


def reset(bench: _Bench, boards: Mapping[str, str], expected: Mapping[str, str],
          seconds: dict[str, float]) -> list[str]:
    """重開全部板子（COM → ``session_id``）並逐塊證明；回傳失敗說明，空清單表示全部完成。"""
    def baseline(com: str) -> reboot_proof.Reading | None:
        value = bench.reading(boards[com], expected[com]) if bench.ready(boards[com]) else None
        return value if value is not None and value.ok else None

    before = {com: _retry(bench, _BASELINE_S, lambda com=com: baseline(com)) for com in boards}
    missing = [f"{com}: no baseline before reboot" for com in boards if before[com] is None]
    if missing:
        return missing
    wrong = identify(bench, boards, expected)
    if wrong:
        return wrong
    failures: list[str] = []
    started = bench.now()
    pending: list[str] = []
    for com in boards:
        cmd_id, code = bench.submit(boards[com], _on_board(expected[com], "reboot"), 10, "--expect-reboot")
        if cmd_id:
            pending.append(com)
        else:
            failures.append(f"{com}: reboot submission failed ({code}); it may still have been delivered")
    last = {com: "no reading after reboot" for com in pending}
    while pending and bench.remaining() > 0:
        for com in list(pending):
            if not bench.ready(boards[com]):
                continue
            after = bench.reading(boards[com], expected[com])
            if reboot_proof.changed(before[com], after):
                pending.remove(com)
                seconds[com] = round(bench.now() - started, 1)
            elif after.ok:
                last[com] = f"{after.kind} does not prove a reboot"
            elif bench.is_board(boards[com], expected[com]) is False:
                pending.remove(com)
                failures.append(f"{com}: NOT the expected board after reboot")
        if pending:
            bench.pause(_SETTLE_S)
    return failures + [f"{com}: {last[com]}" for com in pending]


def _fingerprint_command(nonce: str) -> str:
    """``RL=`` 表示發行檔讀完，``RN=`` 表示沒有這個檔；檔案存在但讀不出來時兩者都不印。"""
    return (f'n={nonce};f=/etc/openwrt_release;echo "FP<$n";cat /proc/version;'
            'if [ -e $f ];then cat $f&&printf "\\nRL=%s\\n" $n;else echo "RN=$n";fi;echo "FP>$n"')


def fingerprint(bench: _Bench, boards: Mapping[str, str]) -> tuple[dict[str, str], list[str]]:
    """每塊板的核心版本與發行資訊；確定沒有 ``openwrt_release`` 的板子只有 ``kernel``。"""
    def identity(com: str) -> dict[str, str] | None:
        nonce = secrets.token_hex(4)
        text = bench.output(boards[com], _fingerprint_command(nonce))
        body = _section(text, f"FP<{nonce}", f"FP>{nonce}")
        if body is None:
            return None
        kernels = [line for line in body if line.startswith("Linux version ")]
        has_release, no_release = f"RL={nonce}" in body, f"RN={nonce}" in body
        if len(kernels) != 1 or has_release == no_release:
            return None
        fields = {f"{com}.kernel": kernels[0]}
        release = {match.group(1).lower(): match.group(2) for match in filter(None, map(_RELEASE.fullmatch, body))}
        if has_release and not release:
            return None
        return fields | {f"{com}.{key}": value for key, value in release.items()}

    document: dict[str, str] = {}
    failures: list[str] = []
    for com in boards:
        fields = _retry(bench, 0.0, lambda com=com: identity(com))
        if fields is None:
            failures.append(f"{com}: fingerprint unreadable")
        else:
            document.update(fields)
    return document, failures


def _budget(env: Mapping[str, str]) -> float | None:
    raw = env.get(DUT_BUDGET_KEY, "")
    value = float(raw) if raw.isascii() and raw.isdecimal() else math.nan
    return value - _MARGIN_S if math.isfinite(value) and value > _MARGIN_S else None


def _endpoint_allowed(endpoint: str, env: Mapping[str, str]) -> bool:
    try:
        validate_linux_endpoint(endpoint)
        resolved = os.path.realpath(endpoint)      # 只核對目錄；長度限制只適用於實際傳給 CLI 的路徑
    except (HarnessError, OSError, ValueError):
        return False
    return _OFFICIAL_SOCKET_DIR_NAME not in resolved.split("/")[:-1] and env.get(DUT_ENDPOINT_KEY, endpoint) == endpoint


def main(action: str, *, cli: str, endpoint: str, boards: Sequence[str], run: Runner = run_cmd,
         clock: Callable[[], float] = time.monotonic, sleep: Callable[[float], None] = time.sleep,
         env: Mapping[str, str] | None = None) -> int:
    env = os.environ if env is None else env
    budget = _budget(env)
    parsed = [match.groups() if (match := _BOARD.fullmatch(board)) else ("", "") for board in boards]
    expected = dict(parsed)
    if (budget is None or not _endpoint_allowed(endpoint, env) or not parsed or "" in expected
            or not len(set(expected.values())) == len(expected) == len(parsed)):
        print("bench-dut: invalid boards, endpoint or budget", file=sys.stderr)
        return 2
    bench = _Bench(cli, endpoint, budget, run=run, clock=clock, sleep=sleep, env=env)
    sessions = _retry(bench, 0.0, lambda: bench.sessions(list(expected)))
    document: dict[str, Any] = {}
    if sessions is None:
        failures = ["boards do not map to distinct sessions"]
    else:
        failures = identify(bench, sessions, expected)
        if not failures and action == "reset":
            failures = reset(bench, sessions, expected, document)
        elif not failures:
            document, failures = fingerprint(bench, sessions)
    if not failures:
        print(json.dumps(document, ensure_ascii=False, sort_keys=True, separators=(",", ":")))
    for failure in failures:
        print(f"bench-dut {action}: {failure}", file=sys.stderr)
    return 1 if failures else 0
