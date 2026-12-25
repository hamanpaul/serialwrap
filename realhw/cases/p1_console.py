"""P1 console 對抗（human console 與 agent 命令共存的邊界）。"""
from __future__ import annotations

import base64
import json
import os
import random
import re
import tempfile
import time
from typing import Any

from ..drivers import find_marker, strip_ansi
from ..harness import Case, CaseResult, register

class PromptRuleUnavailable(Exception):
    """拿不到該板 profile 的 prompt 規則；``args[0]`` 是可直接寫進報告的說明。"""


def _profile_prompt_matcher(ctx, com: str):
    """回傳 ``matches(text) -> bool``：以該板 session 實際使用的 profile 之 prompt_regex 判斷文字是否含新 prompt。

    不在案例內硬編碼 prompt 規則（各板規則不同：prpl 要求尾隨空白、Smart4R 不要求）；
    也不 import sw_core（realhw 測部署後系統）。規則由部署的 CLI 回答：``serialwrap profile test``
    以 session 的 profile 名稱載入實際的 prompt_regex 對樣本做搜尋。拿不到就丟 ``PromptRuleUnavailable``。
    """
    session = ctx.sw.session(com) or {}
    profile = session.get("profile")
    if not isinstance(profile, str) or not profile:
        raise PromptRuleUnavailable(f"{com} 的 session 沒有 profile 名稱，無法取得該板的 prompt 規則")

    def matches(text: str) -> bool:
        with tempfile.TemporaryDirectory(prefix="sw-realhw-prompt-") as tmp:
            sample = os.path.join(tmp, "sample.txt")
            with open(sample, "w", encoding="utf-8", newline="") as fh:
                fh.write(text)
            res = ctx.sw.run("profile", "test", "--profile", profile, "--sample", sample)
        check = ((res or {}).get("checks") or {}).get("prompt_regex")
        if not (res or {}).get("ok") or not isinstance(check, dict):
            raise PromptRuleUnavailable(
                f"`profile test` 無法回答 profile {profile} 的 prompt 規則"
                f"（error_code={(res or {}).get('error_code')} rc={(res or {}).get('_rc')}）"
            )
        if check.get("error") or not check.get("pattern"):
            raise PromptRuleUnavailable(f"profile {profile} 的 prompt_regex 無法使用：{check.get('error') or '空規則'}")
        return bool(check.get("matched"))

    matches("\n")  # 先問一次：profile 不存在、CLI 不支援等問題在輸入任何按鍵之前就暴露
    return matches


def _decode_wal_payload(rec: dict[str, Any]) -> str:
    raw = rec.get("payload_b64")
    if not isinstance(raw, str) or not raw:
        return ""
    try:
        return base64.b64decode(raw, validate=False).decode("utf-8", errors="replace")
    except Exception:
        return ""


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


def _wait_human_line_complete(
    ctx,
    *,
    com: str,
    start_seq: int,
    tx_token: str,
    output_marker: str,
    timeout_s: float,
    prompt_matches,
    poll_s: float = 0.2,
) -> tuple[bool, dict[str, Any]]:
    """以 WAL 事件確認本次 human TX（含 Enter）之後的新 RX 已出現命令輸出與新 prompt（V053-dab4b0c-5／T3）。

    V053-5d631ff-4：每處理完一頁就判斷本板是否完成，不等 WAL 讀空（別塊板持續寫入時永遠讀不空）；
    每輪先檢查期限再做任何等待，單次 export 的逾時不超過剩餘期限，期限內一定結束。
    ``prompt_matches`` 由該板 profile 的 prompt 規則提供（V053-5d631ff-5）。
    """
    t0 = time.monotonic()
    deadline = t0 + timeout_s
    cursor = int(start_seq)
    tx_buf = ""
    tx_enter_seq: int | None = None
    rx_after_tx = ""
    saw_marker = False
    matched_prompt = ""
    last_checked_tail: str | None = None

    def _diag(**extra: Any) -> dict[str, Any]:
        out = {
            "start_seq": start_seq,
            "tx_enter_seq": tx_enter_seq,
            "cursor_seq": cursor,
            "saw_marker": saw_marker,
            "matched_prompt": matched_prompt,
            "elapsed_s": round(time.monotonic() - t0, 3),
        }
        out.update(extra)
        return out

    while True:
        remaining = deadline - time.monotonic()
        if remaining <= 0:
            return False, _diag(rx_tail=strip_ansi(rx_after_tx)[-400:])

        exp = ctx.sw.run("wal", "export", "--from-seq", str(cursor), timeout=max(1.0, min(30.0, remaining)))
        records = exp.get("records") or []
        progressed = False
        for rec in records:
            seq = rec.get("seq")
            if not isinstance(seq, int) or seq <= cursor:
                continue
            cursor = seq
            progressed = True
            rec_com = rec.get("com")
            if rec_com and rec_com != com:
                continue
            direction = str(rec.get("dir") or "").upper()
            text = _decode_wal_payload(rec)
            if not text:
                continue
            if direction == "TX":
                tx_buf += text
                if tx_enter_seq is None:
                    tok_idx = tx_buf.find(tx_token)
                    if tok_idx >= 0:
                        after_tok = tx_buf[tok_idx + len(tx_token) :]
                        if "\r" in after_tok or "\n" in after_tok:
                            tx_enter_seq = seq
            elif direction == "RX" and tx_enter_seq is not None and seq > tx_enter_seq:
                rx_after_tx += text

        # 每頁處理完就判斷：命中即返回，不以 WAL 讀空為條件。
        if tx_enter_seq is not None and rx_after_tx:
            clean_rx = re.sub(r"\r\n|\r", "\n", strip_ansi(rx_after_tx))
            m_idx = clean_rx.find(output_marker)
            if m_idx >= 0:
                saw_marker = True
                after_marker = clean_rx[m_idx + len(output_marker) :]
                if "\n" in after_marker:
                    tail = after_marker.split("\n", 1)[1]
                    if tail != last_checked_tail:
                        last_checked_tail = tail
                        if prompt_matches(tail):
                            matched_prompt = tail.rstrip("\n").rsplit("\n", 1)[-1]
                            return True, _diag()

        if progressed:
            continue  # 還有紀錄可讀：不睡覺，但下一輪開頭會先檢查期限
        remaining = deadline - time.monotonic()
        if remaining <= 0:
            return False, _diag(rx_tail=strip_ansi(rx_after_tx)[-400:])
        time.sleep(min(poll_s, remaining))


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
        # 完整送出（不留半行）：BC-27（issue 364/264）下 human 行由 TX 邊界之後的新 prompt 結案；
        # 以 POSIX 空引號拼接 `echo BUSYCHK''_<token>` 區分命令回顯與實際輸出，並自 WAL 觀測本次 TX
        # 之後的新 RX 出現輸出與新 prompt，再於 60s human_active 視窗內做單次 interactive-open 斷言
        # （V053-dab4b0c-5／T3）。
        # V053-5d631ff-5：prompt 規則取自 COM0 實際 profile；拿不到就在輸入任何東西之前 FAIL 並寫明。
        try:
            prompt_matches = _profile_prompt_matcher(ctx, "COM0")
        except PromptRuleUnavailable as exc:
            return CaseResult("FAIL", reason=f"無法取得 COM0 的 prompt 規則，不能判斷 human 行是否結案：{exc.args[0]}",
                              category="environment", reason_code="prompt_rule_unavailable")
        start_seq = int((ctx.sw.run("wal", "current-seq") or {}).get("seq") or 0)
        token = f"{random.randint(10000, 99999)}"
        marker = f"BUSYCHK_{token}"
        human.send_text(f"echo BUSYCHK''_{token}")
        human.send_key("Enter")

        timeouts = (getattr(ctx, "cfg", None) or {}).get("timeouts") or {}
        active_window_s = float(timeouts.get("human_active_window_s", 60))
        wait_budget_s = min(30.0, max(5.0, active_window_s - 15.0))
        try:
            completed, diag = _wait_human_line_complete(
                ctx,
                com="COM0",
                start_seq=start_seq,
                tx_token=token,
                output_marker=marker,
                timeout_s=wait_budget_s,
                prompt_matches=prompt_matches,
            )
        except PromptRuleUnavailable as exc:  # 等待途中規則突然問不到：照樣寫明原因、不呼叫 interactive-open
            return CaseResult("FAIL", reason=f"等待 human 行結案時無法取得 COM0 的 prompt 規則：{exc.args[0]}",
                              category="environment", reason_code="prompt_rule_unavailable")
        ctx.note("human-line-wait.json", json.dumps(diag, ensure_ascii=False, indent=2))
        if not completed:
            return CaseResult(
                "FAIL",
                reason=(
                    f"human 行於 {wait_budget_s:.1f}s 內未完成"
                    f"（tx_enter_seq={diag.get('tx_enter_seq')} saw_marker={diag.get('saw_marker')}）"
                ),
                category="test",
                reason_code="human_line_not_completed",
            )
        res = ctx.sw.run("session", "interactive-open", "--selector", "COM0",
                         "--owner", "agent:realhw", "--timeout", "10")
        ctx.note("interactive-open.json", str(res))
        iid = res.get("interactive_id") or ""
        if res.get("error_code") != "SESSION_INTERACTIVE_BUSY":
            return CaseResult("FAIL",
                              reason=f"human_active 窗內 agent 竟奪權（error_code={res.get('error_code')} ok={res.get('ok')}）",
                              category="test", reason_code="busy_gate_bypassed")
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
