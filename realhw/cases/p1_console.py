"""P1 console 對抗（human console 與 agent 命令共存的邊界）。"""
from __future__ import annotations

import json
import random
import subprocess
import time
from typing import Any

from ..drivers import find_marker, strip_ansi
from ..harness import Case, CaseResult, register


def _wait_human_console_ready(ctx, human, com: str, *, timeout_s: float = 15.0, poll_s: float = 0.2) -> bool:
    """等 human console 取得 raw interactive ownership（tmux-minicom 另確認 minicom 已繪出畫面就緒）。"""
    deadline = time.monotonic() + timeout_s
    owner_since: float | None = None
    is_tmux_minicom = getattr(human, "kind", "") == "tmux-minicom"
    while time.monotonic() < deadline:
        cl = ctx.sw.run("session", "console-list", "--selector", com)
        consoles = cl.get("consoles") or []
        if any(c.get("interactive_owner") for c in consoles):
            if not is_tmux_minicom:
                return True
            if owner_since is None:
                owner_since = time.monotonic()
            capture_fn = getattr(human, "capture", None)
            pane = capture_fn() if callable(capture_fn) else ""
            lower = pane.lower()
            if "ctrl-a" in lower or "welcome to minicom" in lower or "meta-z" in lower:
                return True
            if (time.monotonic() - owner_since) >= 3.0 and pane.strip():
                return True
        time.sleep(poll_s)
    return False


# p1-con-busy 的判定期限（秒）：單一截止時間，涵蓋「按下 Enter」之後的所有 interactive-open 呼叫。
BUSY_PROBE_BUDGET_S = 30.0
BUSY_PROBE_POLL_S = 0.2


def _busy_probe(ctx, *, budget_s: float = BUSY_PROBE_BUDGET_S, poll_s: float = BUSY_PROBE_POLL_S) -> tuple[bool, dict[str, Any]]:
    """反覆呼叫 ``session interactive-open``，只憑 daemon 的回覆判定 human 使用中時 agent 拿不到操作權。

    不讀 WAL、不查 profile、不自己判斷 prompt：human 行是否已結案由 daemon 決定。
    回傳 ``(passed, diag)``；``diag`` 一定含 ``reply``（最後一次原始回覆）、``attempts``、``elapsed_s``，
    FAIL 時另有 ``reason_code``／``reason``，拿到 lease 時帶 ``interactive_id``（呼叫端須收回）。

    | daemon 回覆 | 處理 |
    |---|---|
    | ``SESSION_INTERACTIVE_BUSY``（``ok`` 非 true） | PASS（回覆處理時須仍在期限內，否則 FAIL） |
    | ``SESSION_BUSY``，``detail.reason`` 為 ``human_line_in_flight`` 或沒有附原因 | 等 ``poll_s`` 再問；到期 → FAIL |
    | ``ok: true`` | FAIL（agent 搶到操作權） |
    | 其他 | FAIL，附原始回覆 |

    每次呼叫的逾時不超過剩餘時間；呼叫本身逾時視為 FAIL。
    """
    t0 = time.monotonic()
    deadline = t0 + budget_s
    attempts = 0
    reply: dict[str, Any] = {}
    iid = ""

    def _diag(**extra: Any) -> dict[str, Any]:
        out: dict[str, Any] = {"attempts": attempts, "elapsed_s": round(time.monotonic() - t0, 3), "reply": reply}
        if iid:
            out["interactive_id"] = iid
        out.update(extra)
        return out

    while True:
        remaining = deadline - time.monotonic()
        if remaining <= 0:
            return False, _diag(
                reason_code="human_line_not_completed",
                reason=f"human 行沒有結束：{budget_s:.1f}s 內 interactive-open 一直回 SESSION_BUSY",
            )
        attempts += 1
        try:
            reply = ctx.sw.run("session", "interactive-open", "--selector", "COM0",
                               "--owner", "agent:realhw", "--timeout", "10", timeout=remaining)
        except subprocess.TimeoutExpired:
            reply = {}
            return False, _diag(
                reason_code="interactive_open_timeout",
                reason=f"interactive-open 呼叫在剩餘 {remaining:.1f}s 的期限內沒有回覆",
            )
        if not isinstance(reply, dict):
            reply = {"_raw": repr(reply)}
        iid = str(reply.get("interactive_id") or "")
        code = reply.get("error_code")
        if reply.get("ok") is True:
            return False, _diag(
                reason_code="busy_gate_bypassed",
                reason=f"human_active 窗內 agent 竟奪權（ok=true，interactive_id={iid or '無'}）",
            )
        if code == "SESSION_INTERACTIVE_BUSY":
            # 呼叫的子行程逾時只涵蓋等待 stdout；回覆到達判定點時仍須再核對同一個截止時間，
            # 逾期才處理到的拒絕不能算在 30 秒期限內（V053-3d2ea9a-1）。
            if time.monotonic() >= deadline:
                return False, _diag(
                    reason_code="human_line_not_completed",
                    reason=f"human 行沒有結束：拒絕回覆在 {budget_s:.1f}s 期限之後才處理到：{reply!r}",
                )
            return True, _diag()
        if code == "SESSION_BUSY":
            detail = reply.get("detail")
            if not detail:
                reason = None
            elif isinstance(detail, dict):
                reason = detail.get("reason") or None
            else:
                reason = f"<無法解析的 detail：{detail!r}>"
            if reason in (None, "human_line_in_flight"):
                remaining = deadline - time.monotonic()
                if remaining > 0:
                    time.sleep(min(poll_s, remaining))
                continue
        return False, _diag(
            reason_code="busy_gate_unexpected_reply",
            reason=f"interactive-open 回覆不在預期內（error_code={code} ok={reply.get('ok')}）：{reply!r}",
        )


def _case(id, title, hints=(), requires=(), destructive=False):
    def deco(fn):
        register(Case(id=id, tier="p1", title=title, run=fn,
                      destructive=destructive, requires=requires, hints=tuple(hints)))
        return fn
    return deco


def _open_human(ctx, tag: str):
    human = ctx.human(tag, "minicom")
    human.open("COM0")
    return human


def _human_attached_for_orphan(ctx, human, com: str) -> CaseResult | None:
    consoles = ctx.sw.run("session", "console-list", "--selector", com).get("consoles") or []
    self_test = ctx.sw.run("session", "self-test", "--selector", com)
    ctx.note("console-before-crash.json", str({"consoles": consoles, "self_test": self_test}))
    if not human.alive() or not self_test.get("human_attached") or not consoles:
        return CaseResult(
            "FAIL",
            reason="crash 前 human frontend 未存活或 console 尚未 attach",
            category="environment",
            reason_code="minicom_spawn_failed",
        )
    return None


def _close_lease(ctx, iid: str) -> None:
    if iid:
        ctx.sw.run("session", "interactive-close", "--interactive-id", iid)


@_case("p1-con-fanout", "human 即時看到 agent 命令與回應（T6）",
       hints=("畫面缺 marker 先確認 console 沒掉回 line-buffer、無洩漏 daemon 掉字",),
       requires=("human_frontend", "two_boards"))
def p1_con_fanout(ctx):
    human = _open_human(ctx, "fanout")
    try:
        time.sleep(6)
        markers = [f"T6_{i}_{random.randint(1000, 9999)}" for i in range(3)]
        for m in markers:
            ctx.sw.submit_and_wait("COM0", f"echo {m}")
            time.sleep(0.5)
        time.sleep(2)
        pane = human.capture()
        ctx.note("pane.txt", pane)
        missing = [m for m in markers if not find_marker(pane, m)]
        if missing:
            return CaseResult("FAIL", reason=f"console 畫面缺 marker：{missing}",
                              category="test", reason_code="console_fanout_lost")
        return CaseResult("PASS")
    finally:
        human.close()
        time.sleep(3)


@_case("p1-con-defer", "human 打字不擋 agent（T7 suspend/deferred/resume）",
       hints=("deferred flush 後 human 輸入應自成一行、不與 agent 命令 byte 交錯",
              "T7 deferred 只捕捉 agent 命令『執行期間』抵達的按鍵；submit 之前敲的半行"
              "在 raw 模式即時透傳、會與命令交錯污染 stdout——須於執行視窗內敲（#122 實機）"),
       requires=("human_frontend", "two_boards"))
def p1_con_defer(ctx):
    human = _open_human(ctx, "defer")
    try:
        time.sleep(6)
        # async submit 一個帶延遲的 agent 命令撐開執行視窗，再於視窗內敲 human 半行
        # → 按鍵進 deferred buffer（非即時透傳），故 agent stdout 乾淨、且 resume 後
        # human 輸入 flush。若在 submit 前敲，raw 透傳會讓兩者在共用 UART 行交錯。
        sub = ctx.sw.run("cmd", "submit", "--selector", "COM0",
                         "--cmd", "sleep 2; echo T7_AGENT", "--cmd-timeout", "15")
        cmd_id = sub.get("cmd_id")
        if not cmd_id:
            return CaseResult("FAIL",
                              reason=f"agent 命令 submit 未回 cmd_id（{sub.get('error_code')}）",
                              category="test", reason_code="submit_no_cmd_id")
        t0 = time.monotonic()
        time.sleep(0.4)  # 待命令進入執行（sleep 視窗）
        human.send_text("echo HUMAN_HALF")  # 執行期間敲入 → deferred
        command: dict = {}
        deadline = time.monotonic() + 25
        while time.monotonic() < deadline:
            command = ctx.sw.run("cmd", "status", "--cmd-id", str(cmd_id)).get("command") or {}
            if command.get("status") in ("done", "error", "timeout"):
                break
            time.sleep(0.5)
        took = time.monotonic() - t0
        ctx.note("agent-status.json", str(command))
        if command.get("status") != "done" or "T7_AGENT" not in (command.get("stdout") or ""):
            return CaseResult("FAIL",
                              reason=f"agent 命令未乾淨完成（status={command.get('status')} "
                                     f"stdout={command.get('stdout')!r}）",
                              category="test", reason_code="defer_interleaved")
        if took > 15:
            return CaseResult("FAIL", reason=f"agent 命令耗時 {took:.1f}s（疑似被 human console 阻擋）",
                              category="test", reason_code="defer_agent_blocked")
        human.send_key("Enter")  # flush deferred
        time.sleep(2)
        pane = human.capture()
        ctx.note("pane.txt", pane)
        if not find_marker(pane, "HUMAN_HALF"):
            return CaseResult("FAIL", reason="deferred human 輸入未 flush 回 UART",
                              category="test", reason_code="defer_flush_lost")
        return CaseResult("PASS")
    finally:
        human.send_key("C-u")  # 清殘留輸入行，避免污染後續 console case
        human.close()
        time.sleep(3)


@_case("p1-con-busy", "human_active 窗內 agent 不奪 interactive（SESSION_INTERACTIVE_BUSY）",
       hints=("human_active 窗＝60s（HUMAN_ACTIVE_WINDOW_S）；剛敲鍵即在窗內",),
       requires=("human_frontend", "two_boards"))
def p1_con_busy(ctx):
    human = _open_human(ctx, "conbusy")
    iid = ""
    try:
        if not _wait_human_console_ready(ctx, human, "COM0", timeout_s=15.0):
            return CaseResult("FAIL", reason="human console 未於 15s 內取得 raw interactive ownership",
                              category="environment", reason_code="raw_ownership_not_granted")
        # 完整送出（不留半行）：BC-27（issue 364/264）下 human 行由板子回到 prompt 結案，
        # 結案與否完全由 daemon 判定：送出 `echo …`＋Enter 後反覆呼叫 interactive-open，
        # SESSION_BUSY（human 行在途）就等，SESSION_INTERACTIVE_BUSY 才是 PASS（V053-87074e6-2/3）。
        # 按鍵沒送進去時 agent 會搶到操作權（ok=true），判 FAIL 並收回 lease。
        token = f"{random.randint(10000, 99999)}"
        human.send_text(f"echo BUSYCHK''_{token}")
        human.send_key("Enter")
        passed, diag = _busy_probe(ctx)
        iid = str(diag.get("interactive_id") or "")
        ctx.note("interactive-open.json", json.dumps(diag, ensure_ascii=False, indent=2, default=str))
        if not passed:
            return CaseResult("FAIL", reason=str(diag.get("reason")), category="test",
                              reason_code=str(diag.get("reason_code")))
        return CaseResult("PASS")
    finally:
        _close_lease(ctx, iid)  # 萬一意外拿到 lease，收回
        human.send_key("C-u")
        human.close()
        time.sleep(3)


@_case("p1-con-softpreempt", "閒置降級：agent 軟奪 idle human lease（soft_preempted）",
       hints=("閒置降級不中斷 human console；close 後原 console owner 應恢復",),
       requires=("human_frontend", "two_boards"))
def p1_con_softpreempt(ctx):
    human = _open_human(ctx, "softp")
    iid = ""
    try:
        time.sleep(6)  # 起 minicom 後刻意不輸入
        idle = ctx.cfg["timeouts"]["human_active_window_s"] + 5
        time.sleep(idle)  # 等出 human_active 窗
        res = ctx.sw.run("session", "interactive-open", "--selector", "COM0",
                         "--owner", "agent:realhw", "--timeout", "10")
        ctx.note("interactive-open.json", str(res))
        iid = res.get("interactive_id") or ""
        if not (res.get("ok") and res.get("soft_preempted") and iid):
            return CaseResult("FAIL",
                              reason=f"idle human lease 未被軟奪（ok={res.get('ok')} soft_preempted={res.get('soft_preempted')}）",
                              category="test", reason_code="soft_preempt_denied")
        _close_lease(ctx, iid)
        iid = ""
        time.sleep(2)
        cl = ctx.sw.run("session", "console-list", "--selector", "COM0")
        ctx.note("console-list.json", str(cl))
        consoles = cl.get("consoles") or []
        if not any(c.get("interactive_owner") for c in consoles):
            return CaseResult("FAIL", reason="close 後原 human console owner 未恢復",
                              category="test", reason_code="owner_not_restored")
        return CaseResult("PASS")
    finally:
        _close_lease(ctx, iid)
        human.close()
        time.sleep(3)


@_case("p1-con-liveness", "human console SIGKILL 後孤兒偵測（human_attached 轉 false）",
       hints=("勿 pkill -f（self-match exit 144）；孤兒只來自 SIGKILL/crash",
              "crash() 只終止本 case frontend 啟動的 console，不掃描或終止既有 minicom"),
       requires=("human_frontend", "two_boards", "posix_orphan_semantics"))
def p1_con_liveness(ctx):
    human = ctx.human("liveness", "minicom")
    try:
        human.open("COM0")
    except Exception as exc:
        human.close()
        return CaseResult("FAIL", reason=f"minicom frontend 啟動失敗：{exc}",
                          category="environment", reason_code="minicom_spawn_failed")
    try:
        time.sleep(6)
        missing = _human_attached_for_orphan(ctx, human, "COM0")
        if missing:
            return missing
        killed_pid = human.crash()  # 由 frontend 只終止本 case 的 minicom child
        ctx.note("killed-pids.txt", str(killed_pid))
        deadline = time.monotonic() + 60
        while time.monotonic() < deadline:
            st = ctx.sw.run("session", "self-test", "--selector", "COM0")
            if not st.get("human_attached"):
                ctx.note("selftest.json", str(st))
                return CaseResult("PASS")
            time.sleep(3)
        return CaseResult("FAIL", reason="≤60s 內 human_attached 未轉 false（孤兒未回收）",
                          category="test", reason_code="orphan_not_recycled")
    finally:
        human.close()
        time.sleep(3)


@_case("p1-con-orphan", "孤兒回收後重開 minicom 立即拿回 raw ownership（#76 自癒）",
       hints=("#76 孤兒回收＋自癒；不需 daemon restart",
              "孤兒 lease 由 liveness 探測（self-test）觸發回收、非背景計時器；且『重開拿回 raw』"
              "只在孤兒『已回收後』重開才成立——回收前重開者落 line-buffer 且事後不升等（#122 實機）"),
       requires=("human_frontend", "two_boards", "posix_orphan_semantics"))
def p1_con_orphan(ctx):
    human1 = ctx.human("orphan1", "minicom")
    try:
        human1.open("COM0")
    except Exception as exc:
        human1.close()
        return CaseResult("FAIL", reason=f"minicom frontend 啟動失敗：{exc}",
                          category="environment", reason_code="minicom_spawn_failed")
    human2 = ctx.human("orphan2", "minicom")
    try:
        time.sleep(6)
        missing = _human_attached_for_orphan(ctx, human1, "COM0")
        if missing:
            return missing
        killed_pid = human1.crash()
        ctx.note("killed-pids.txt", str(killed_pid))
        human1.close()
        # 先輪詢 self-test 驅動孤兒回收（human_attached→False），再重開第二個 minicom；
        # 若在回收前重開，第二 console 會落 line-buffer 且事後不再升等（#76 語意）。
        recycled = False
        deadline = time.monotonic() + 60
        while time.monotonic() < deadline:
            st = ctx.sw.run("session", "self-test", "--selector", "COM0")
            if not st.get("human_attached"):
                recycled = True
                break
            time.sleep(3)
        ctx.note("recycle.json", str(st))
        if not recycled:
            return CaseResult("FAIL", reason="≤60s 內孤兒未回收（human_attached 未轉 False）",
                              category="test", reason_code="orphan_not_recycled")
        human2.open("COM0")  # 回收後重開，不 restart daemon
        cl: dict = {}
        owned = False
        deadline = time.monotonic() + 20
        while time.monotonic() < deadline:
            cl = ctx.sw.run("session", "console-list", "--selector", "COM0")
            if any(c.get("interactive_owner") for c in (cl.get("consoles") or [])):
                owned = True
                break
            time.sleep(2)
        ctx.note("console-list.json", str(cl))
        if not owned:
            return CaseResult("FAIL", reason="重開 minicom 未拿回 raw interactive ownership",
                              category="test", reason_code="raw_ownership_not_granted")
        human2.send_text("ec")
        human2.send_key("Tab")
        time.sleep(2)
        pane = human2.capture()
        ctx.note("pane.txt", pane)
        if "echo" not in strip_ansi(pane):
            return CaseResult("FAIL", reason="Tab 補完未出現（raw 路徑疑掉回 line-buffer）",
                              category="test", reason_code="raw_fallback_linebuffer")
        human2.send_key("C-u")
        return CaseResult("PASS")
    finally:
        human1.close()
        human2.close()
        time.sleep(3)


@_case("p1-con-second", "第二個 console 走 line-buffer（恰一個 interactive owner）",
       hints=("第二 console 走 line-buffer 是契約；只第一個拿 raw ownership",),
       requires=("human_frontend", "two_boards"))
def p1_con_second(ctx):
    human1 = _open_human(ctx, "second1")
    human2 = ctx.human("second2", "minicom")
    try:
        time.sleep(6)
        human2.open("COM0")
        time.sleep(6)
        cl = ctx.sw.run("session", "console-list", "--selector", "COM0")
        ctx.note("console-list.json", str(cl))
        consoles = cl.get("consoles") or []
        owners = [c for c in consoles if c.get("interactive_owner")]
        if len(owners) != 1:
            return CaseResult("FAIL",
                              reason=f"interactive_owner 數應為 1，實為 {len(owners)}（consoles={len(consoles)}）",
                              category="test", reason_code="owner_count_mismatch")
        if len(consoles) < 2:
            return CaseResult("FAIL", reason=f"第二 console 未建立（consoles={len(consoles)}）",
                              category="test", reason_code="second_console_missing")
        return CaseResult("PASS")
    finally:
        human1.close()
        human2.close()
        time.sleep(3)
