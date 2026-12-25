"""P1 裝置交接（destructive）：device release/attach 與外部持有者、跨 daemon restart 持久。

用 COM1（brcm/BDK 板）當交接對象——release 後 COM0（prpl）不受擾。
"""
from __future__ import annotations

import json
import os
import time
from collections.abc import Sequence
from pathlib import Path
from typing import Any

from ..harness import Case, CaseResult, register
from .p1_restart import restart_unproven


def _parse_pos_int(value: Any) -> int | None:
    if isinstance(value, bool):
        return None
    if isinstance(value, int):
        return value if value > 0 else None
    if isinstance(value, str) and value.strip().isdigit():
        num = int(value.strip())
        return num if num > 0 else None
    return None


def _read_ppid_map() -> dict[int, int]:
    """讀取 /proc/<pid>/stat 建立 pid→ppid 對照（純唯讀，避免額外子程序）。"""
    ppids: dict[int, int] = {}
    proc_root = Path("/proc")
    if not proc_root.is_dir():
        return ppids
    try:
        entries = list(proc_root.iterdir())
    except OSError:
        return ppids
    for entry in entries:
        if not entry.name.isdigit():
            continue
        pid = int(entry.name)
        try:
            text = (entry / "stat").read_text(encoding="utf-8", errors="replace")
        except OSError:
            continue
        rparen = text.rfind(")")
        if rparen < 0:
            continue
        rest = text[rparen + 2 :].split()
        if len(rest) >= 2 and rest[1].lstrip("-").isdigit():
            ppids[pid] = int(rest[1])
    return ppids


def _pane_descendants(pane_pid: int | None) -> set[int]:
    """回傳 pane_pid 本身及其所有子孫 PID（須在 tmux.kill 前呼叫，避免 shell 先退使子孫孤立）。"""
    if pane_pid is None or pane_pid <= 0:
        return set()
    ppid_map = _read_ppid_map()
    tree = {pane_pid}
    while True:
        found = {pid for pid, parent in ppid_map.items() if parent in tree}
        if found <= tree:
            break
        tree.update(found)
    return tree


def _pid_state(pid: int) -> str | None:
    """回傳行程狀態碼（'S'/'R'/'Z'/'X'...），行程不存在回 None。"""
    proc_stat = Path(f"/proc/{pid}/stat")
    if proc_stat.is_file():
        try:
            text = proc_stat.read_text(encoding="utf-8", errors="replace")
            rparen = text.rfind(")")
            if rparen >= 0:
                state = text[rparen + 2 : rparen + 3]
                if state:
                    return state
        except OSError:
            return None
    try:
        os.kill(pid, 0)
    except ProcessLookupError:
        return None
    except PermissionError:
        return "S"
    return "S"


def _is_pid_alive(pid: int) -> bool:
    """行程仍存活且尚未進入 zombie（Z）／dead（X）時回 True；zombie 已由核心關閉全部 fd。"""
    state = _pid_state(pid)
    return state is not None and state not in ("Z", "X")


def _resolve_holder_pids(held_pids_raw: Any, observed: Sequence[int] | set[int]) -> tuple[list[int], str | None]:
    """決定要等哪些 PID 退出：只信「本次 minicom 實際持有該 tty」的已觀測集合（V053-5d631ff-6）。

    ``observed`` 是 minicom 開啟後、attach 之前自 ``/proc/<pid>/fd`` 量到的持有者；
    不以整個 pane 行程樹或不相干的旁觀 PID 代替。DEVICE_STILL_HELD 帶 ``pids`` 時，
    必須與已觀測集合有交集（否則 daemon 看到的持有者不是本次 minicom），回報錯誤說明；
    沒帶 ``pids``（例如 ``holder_unknown``）時仍用先前確認過的已觀測 PID。
    """
    seen = sorted({int(p) for p in observed if int(p) > 0})
    reported: set[int] = set()
    if isinstance(held_pids_raw, (list, tuple)):
        for raw in held_pids_raw:
            parsed = _parse_pos_int(raw)
            if parsed is not None:
                reported.add(parsed)
    if not seen:
        return [], "沒有已觀測到持有該 tty 的本次 minicom PID"
    if reported and not (reported & set(seen)):
        return [], (
            f"DEVICE_STILL_HELD.pids={sorted(reported)} 與本次 minicom 實際持有者 {seen} 沒有交集，"
            "daemon 看到的持有者不是本次建立的 minicom"
        )
    return seen, None


def _wait_pids_exit(pids: Sequence[int], *, timeout_s: float = 15.0, poll_s: float = 0.2) -> list[int]:
    """等待所有目標 PID 實際退出（或轉為 zombie）；回傳逾時時仍在存活的 PID 清單（空串列表示全數退出）。"""
    targets = sorted({int(p) for p in pids if int(p) > 0})
    if not targets:
        return []
    deadline = time.monotonic() + timeout_s
    while True:
        alive = [pid for pid in targets if _is_pid_alive(pid)]
        if not alive:
            return []
        if time.monotonic() >= deadline:
            return alive
        time.sleep(poll_s)


def _pane_holder_pids(pane_pid: int | None, real_device: str) -> set[int]:
    """pane 行程樹內實際開啟指定 tty 裝置的 PID 集合（唯讀掃 /proc/<pid>/fd）；沒有或無 /proc 則為空集合。"""
    if pane_pid is None or not real_device:
        return set()
    holders: set[int] = set()
    for pid in _pane_descendants(pane_pid):
        fd_dir = Path(f"/proc/{pid}/fd")
        try:
            fds = list(fd_dir.iterdir())
        except OSError:
            continue
        for fd_link in fds:
            try:
                if os.path.realpath(os.readlink(fd_link)) == real_device:
                    holders.add(pid)
                    break
            except OSError:
                continue
    return holders


def _wait_holder_opened(ctx, ses: str, attached: str, *, timeout_s: float = 10.0, poll_s: float = 0.2) -> set[int]:
    """等本次 tmux 啟動的 minicom 實際開啟目標 tty，回傳實際持有該 tty 的 PID 集合；逾時仍沒有則回空集合。"""
    if not attached:
        return set()
    real_dev = os.path.realpath(attached)
    pane_pid_fn = getattr(ctx.tmux, "pane_pid", None)
    deadline = time.monotonic() + timeout_s
    while True:
        raw_pid = pane_pid_fn(ses) if callable(pane_pid_fn) else ""
        holders = _pane_holder_pids(_parse_pos_int(raw_pid), real_dev)
        if holders:
            return holders
        if time.monotonic() >= deadline:
            return set()
        time.sleep(poll_s)


def _case(id, title, hints=(), requires=(), destructive=True):
    def deco(fn):
        register(Case(id=id, tier="p1", title=title, run=fn,
                      destructive=destructive, requires=requires, hints=tuple(hints)))
        return fn
    return deco


def _force_ready(ctx, com: str, timeout_s: float) -> None:
    """finally 還原：確保外部持有者已無、COM 收回並回 READY。"""
    if ctx.sw.session(com).get("state") == "READY":
        return
    ctx.sw.run("device", "attach", "--selector", com, "--force")
    ctx.sw.wait_state(com, "READY", timeout_s=timeout_s)


@_case("p1-ho-cycle", "release→外部獨佔→attach 回 DEVICE_STILL_HELD→收回 READY",
       hints=("foreign_holders 只掃 serialwrapd fd，外部 minicom 不列入——僅供參考",
              "DEVICE_STILL_HELD 靠 _probe_external_holder 掃 /proc；kill 外部後才收得回",
              "收回後回 READY 靠 login FSM 重登：brcm/BDK 板需 credential（#140）——"
              "deployed daemon 缺 #140 修正時可能靜默送空帳密卡 ATTACHED 不回 READY，"
              "FAIL 時先查 daemon 版本與 profile env_file 帳密"),
       requires=("two_boards", "second_board", "tmux"))
def p1_ho_cycle(ctx):
    ready_wait = ctx.cfg["timeouts"]["ready_wait_s"]
    attached = ctx.sw.session("COM1").get("attached_real_path")
    if not attached:
        return CaseResult("FAIL", reason="COM1 無 attached_real_path，無法起外部持有者",
                          category="test", reason_code="attached_path_missing")
    rel = ctx.sw.run("device", "release", "--selector", "COM1",
                     "--source", "agent:realhw", "--reason", "realhw p1-ho-cycle")
    ctx.note("release.json", str(rel))
    s = ctx.sw.session("COM1")
    if s.get("state") != "RELEASED":
        return CaseResult("FAIL", reason=f"release 後 COM1 非 RELEASED（{s.get('state')}）",
                          category="test", reason_code="release_state_wrong")
    ses = ctx.tmux.name("hocycle")
    started = False
    pane_pid_fn = getattr(ctx.tmux, "pane_pid", None)
    try:
        ctx.tmux.new(ses, f"minicom -D {attached} -b 115200")  # 外部獨佔持有者
        started = True
        # V053-5d631ff-6：先證明「本次」minicom 真的持有該 tty，才開始交接；證明不了就 FAIL 並寫明，
        # 不讓旁觀行程恰好持有 tty 而自行退出的情況冒充本次交接成功。
        observed = _wait_holder_opened(ctx, ses, attached, timeout_s=10.0)
        raw_pane_pid = pane_pid_fn(ses) if callable(pane_pid_fn) else ""
        ctx.note("minicom-holder.json", json.dumps(
            {"tty": attached, "real_tty": os.path.realpath(attached), "pane_pid": raw_pane_pid,
             "observed_holder_pids": sorted(observed)}, ensure_ascii=False))
        if not observed:
            return CaseResult(
                "FAIL",
                reason=f"無法證明本次 minicom 持有 {attached}（pane_pid={raw_pane_pid or '未知'}，10s 內 pane 行程樹沒有任何行程開啟該 tty）；未開始交接",
                category="environment",
                reason_code="minicom_not_holding_tty",
            )
        ctx.note("daemon-status.json", str(ctx.sw.run("daemon", "status")))  # foreign_holders 供參
        att = ctx.sw.run("device", "attach", "--selector", "COM1")
        ctx.note("attach-held.json", str(att))
        if att.get("error_code") != "DEVICE_STILL_HELD":
            return CaseResult("FAIL",
                              reason=f"外部持有時 attach 未回 DEVICE_STILL_HELD（{att.get('error_code')}）",
                              category="test", reason_code="still_held_not_detected")
        # 等待對象＝已觀測到持有該 tty 的本次 minicom PID；DEVICE_STILL_HELD.pids 必須與它相符。
        holder_pids, mismatch = _resolve_holder_pids(att.get("pids"), observed)
        ctx.tmux.kill(ses)
        started = False
        if mismatch:
            return CaseResult(
                "FAIL",
                reason=mismatch,
                category="environment",
                reason_code="holder_pid_mismatch",
            )
        still_alive = _wait_pids_exit(holder_pids, timeout_s=15.0)
        ctx.note(
            "holder-wait.json",
            json.dumps(
                {
                    "pane_pid": raw_pane_pid,
                    "held_pids": att.get("pids"),
                    "waited_pids": holder_pids,
                    "still_alive": still_alive,
                },
                ensure_ascii=False,
            ),
        )
        if still_alive:
            return CaseResult(
                "FAIL",
                reason=f"kill 外部持有者後逾時未退出，仍在的 PID：{still_alive}",
                category="environment",
                reason_code="holder_exit_timeout",
            )
        att2 = ctx.sw.run("device", "attach", "--selector", "COM1")
        ctx.note("attach-ok.json", str(att2))
        if not ctx.sw.wait_state("COM1", "READY", timeout_s=ready_wait):
            return CaseResult("FAIL", reason="kill 外部 minicom 後 attach 未回 READY",
                              category="test", reason_code="reclaim_ready_timeout")
        if ctx.sw.session("COM0").get("state") != "READY":
            return CaseResult("FAIL", reason="交接期間 COM0（prpl）被擾動、非 READY",
                              category="test", reason_code="bystander_disturbed")
        return CaseResult("PASS")
    finally:
        if started:
            raw_pid = pane_pid_fn(ses) if callable(pane_pid_fn) else ""
            cleanup_pids = sorted(_pane_descendants(_parse_pos_int(raw_pid)))
            ctx.tmux.kill(ses)
            if cleanup_pids:
                _wait_pids_exit(cleanup_pids, timeout_s=10.0)
        _force_ready(ctx, "COM1", ready_wait)


@_case("p1-ho-persist", "RELEASED 跨 daemon restart 持久（不被搶回）",
       hints=("restart 後 released map 應自 state.json 還原；COM1 保持 RELEASED、COM0 照常 READY",
              "systemd_restart_ineffective＝MainPID 沒換：daemon 沒重啟過，RELEASED 還在不代表持久"),
       requires=("two_boards", "second_board", "supervisor_runtime"))
def p1_ho_persist(ctx):
    ready_wait = ctx.cfg["timeouts"]["ready_wait_s"]
    reboot_wait = ctx.cfg["timeouts"]["reboot_wait_s"]
    rel = ctx.sw.run("device", "release", "--selector", "COM1",
                     "--source", "agent:realhw", "--reason", "realhw p1-ho-persist")
    ctx.note("release.json", str(rel))
    if ctx.sw.session("COM1").get("state") != "RELEASED":
        return CaseResult("FAIL", reason="release 後 COM1 非 RELEASED",
                          category="test", reason_code="release_state_wrong")
    try:
        pid0 = ctx.systemd.main_pid()
        rc = ctx.systemd.restart()
        if rc != 0:
            return CaseResult("FAIL", reason=f"systemctl restart 回 rc={rc}",
                              category="environment", reason_code="systemd_restart_failed")
        if not ctx.sw.wait_state("COM0", "READY", timeout_s=reboot_wait):
            return CaseResult("FAIL", reason="restart 後 COM0 未回 READY",
                              category="test", reason_code="restart_ready_timeout")
        unproven = restart_unproven(pid0, ctx.systemd.main_pid())
        if unproven is not None:
            return unproven
        s1 = ctx.sw.session("COM1")
        ctx.note("com1-after-restart.json", str(s1))
        if s1.get("state") != "RELEASED":
            return CaseResult("FAIL",
                              reason=f"restart 後 COM1 未保持 RELEASED（{s1.get('state')}），被搶回",
                              category="test", reason_code="released_not_persisted")
        att = ctx.sw.run("device", "attach", "--selector", "COM1")
        ctx.note("attach.json", str(att))
        if not ctx.sw.wait_state("COM1", "READY", timeout_s=ready_wait):
            return CaseResult("FAIL", reason="attach 後 COM1 未回 READY",
                              category="test", reason_code="reclaim_ready_timeout")
        return CaseResult("PASS")
    finally:
        _force_ready(ctx, "COM1", ready_wait)
