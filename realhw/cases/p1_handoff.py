"""P1 裝置交接（destructive）：device release/attach 與外部持有者、跨 daemon restart 持久。

用 COM1（brcm/BDK 板）當交接對象——release 後 COM0（prpl）不受擾。
"""
from __future__ import annotations

import os
import time

from ..harness import Case, CaseResult, register
from .p1_restart import restart_unproven


def _wait_pid_exit(pid_str: str, *, timeout_s: float = 10.0) -> None:
    """等被終止的外部持有者行程實際退出（minicom 2.9 收 SIGHUP 後需約 2.5~3s 才關 tty）。"""
    if not pid_str or not pid_str.isdigit():
        time.sleep(2)
        return
    pid = int(pid_str)
    deadline = time.monotonic() + timeout_s
    while time.monotonic() < deadline:
        try:
            os.kill(pid, 0)
        except ProcessLookupError:
            time.sleep(0.2)
            return
        except PermissionError:
            pass
        # 行程若已成 zombie（Z），fd 已關閉，不等到逾時
        try:
            stat_text = open(f"/proc/{pid}/stat", encoding="utf-8").read()
            rparen = stat_text.rfind(")")
            if rparen >= 0 and stat_text[rparen + 2 : rparen + 3] == "Z":
                time.sleep(0.2)
                return
        except OSError:
            time.sleep(0.2)
            return
        time.sleep(0.2)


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
    try:
        ctx.tmux.new(ses, f"minicom -D {attached} -b 115200")  # 外部獨佔持有者
        started = True
        time.sleep(3)
        ctx.note("daemon-status.json", str(ctx.sw.run("daemon", "status")))  # foreign_holders 供參
        att = ctx.sw.run("device", "attach", "--selector", "COM1")
        ctx.note("attach-held.json", str(att))
        if att.get("error_code") != "DEVICE_STILL_HELD":
            return CaseResult("FAIL",
                              reason=f"外部持有時 attach 未回 DEVICE_STILL_HELD（{att.get('error_code')}）",
                              category="test", reason_code="still_held_not_detected")
        pane_pid_fn = getattr(ctx.tmux, "pane_pid", None)
        holder_pid = pane_pid_fn(ses) if callable(pane_pid_fn) else ""
        ctx.tmux.kill(ses)
        started = False
        _wait_pid_exit(str(holder_pid or ""), timeout_s=10.0)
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
            ctx.tmux.kill(ses)
            time.sleep(1)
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
