"""F11 RX 洪水/傳輸層（#153 #150）。

實查依據：
- ``serialwrap session activity --selector <sel>``／``session list`` 的 session dict
  自 #153/#150 起新增 ``rx_bytes_last_10s``（近 10s raw RX bytes）、``rx_rate_bps``、
  ``last_rx_age_s``、``last_tx_age_s``、``last_error_detail`` 欄位。
- probe 失敗且 ``rx_bytes_last_10s >= 20000``（``RX_FLOOD_BYTES_PER_10S``）時，
  PROMPT_UNAVAILABLE／*_PROMPT_TIMEOUT 家族反分類為 ``RX_FLOOD``；self-test 於洪水中
  回 ``classification=RX_FLOOD``＋``recommended_action=wait``（而非 TARGET_UNRESPONSIVE
  ／ATTACHED_NOT_READY 誤導上層 recover/重建）。
- 排空後 daemon 於 RX 閒置（3s）自動重探升 READY——自癒本身即 #153 的回歸面。
- 真 transport stall（usbip URB -32）需 usbipd 人工操作，#155 已裁定排除於自動化；
  #150 heuristic 由 pytest（tests/test_transport_stall.py）覆蓋，實機側僅驗觀測面。
"""
from __future__ import annotations

import contextlib
import time

from realhw.harness import CaseResult

from ..harness import Case, register


def _case(id, title, issues, hints=(), requires=(), destructive=False):
    def deco(fn):
        register(Case(id=id, family="F11", title=title, run=fn, issues=tuple(issues),
                      destructive=destructive, requires=tuple(requires), hints=tuple(hints)))
        return fn
    return deco


# 與 sw_core/constants.py 的 RX_FLOOD_BYTES_PER_10S 對齊（case 端獨立常數，
# 避免 import 受測物造成 pinned CLI 與 repo 版本混淆）。
_FLOOD_THRESHOLD = 20_000

# 洪水的秒數：要涵蓋命令逾時、三次 self-test 與 attach，之後自己結束。
_FLOOD_S = 90
# 每批 9 行約 1.8 KB；115200 滿速 90 秒約 570 批。時間判斷失效時由批數收尾。
_FLOOD_MAX_BATCHES = 600
# 洪水佔住前景 shell 並忽略 Ctrl-C，期間探測一定得不到提示符。放在背景時 shell 仍會回應，輸出慢的板子每次探測都擠得過去。
# 以開機秒數計時，不受板端校時影響。
_FLOOD_CMD = (
    "(trap '' INT; P=FFFFFFFFFF; P=$P$P$P$P$P; P=$P$P$P$P; n=0; read u r </proc/uptime; "
    f"e=$((${{u%%.*}}+{_FLOOD_S})); while [ ${{u%%.*}} -lt $e ] && [ $n -lt {_FLOOD_MAX_BATCHES} ]; do "
    "for i in 1 2 3 4 5 6 7 8 9; do echo $i $P; done; n=$((n+1)); read u r </proc/uptime; done)"
)
# 分類與回應裡的指標不是同一瞬間取樣；探測前後都超出閾值一成以上才拿來認定誤分類。
_CLEARLY_FLOODED = _FLOOD_THRESHOLD * 1.1
_TERMINAL = ("done", "error", "timeout", "canceled")


def _misleading_attach(code: str) -> bool:
    """洪水該歸 RX_FLOOD 的分類；單獨的 PROMPT_TIMEOUT 是洪水命令自己留下的，不算。"""
    return code == "PROMPT_UNAVAILABLE" or code.endswith("_PROMPT_TIMEOUT")


def _rx_metric(session: dict) -> object:
    return session.get("rx_bytes_last_10s")


@_case("f11-last-rx-age-sane",
       "session 觀測面須含 last_rx_age_s/last_tx_age_s/last_error_detail 且值合理",
       issues=("#150",))
def f11_last_rx_age_sane(ctx):
    """#150 觀測面缺口不得再現：stall（RX 單邊凍結）過去在 session list 看不出來——
    idle_for_ms 取 max(rx,tx) 被 probe/human TX 拉小。新欄位 last_rx_age_s／last_tx_age_s
    ／last_error_detail 必須存在；剛完成一次 echo 往返後 last_rx_age_s 須為新鮮小值。
    """
    com0 = ctx.cfg["boards"][0]["com"]

    # 1. 鍵存在檢查（COM0）。
    r = ctx.sw.run("session", "activity", "--selector", com0)
    ctx.note(f"{com0}-activity-initial.json", str(r))
    session = r.get("session") or {}
    for key in ("last_rx_age_s", "last_tx_age_s", "last_error_detail"):
        if key not in session:
            return CaseResult(
                "FAIL",
                reason=f"{com0} session activity 缺 {key} 欄位（{sorted(session.keys())!r}，#150 回歸）",
                category="test", reason_code="missing_last_rx_age")

    # 2. 送一次 echo 往返（前置；隔拍讀 activity，line-race 慣例）。
    cmd = ctx.sw.submit_and_wait(com0, "echo ping")
    ctx.note("submit-echo-ping.json", str(cmd))
    if (cmd.get("status") or "") != "done":
        return CaseResult(
            "FAIL",
            reason=f"echo ping 未正常完成（status={cmd.get('status')!r}），無法驗證 age 新鮮度",
            category="environment", reason_code="submit_precondition_failed")
    time.sleep(1)

    # 3. 合理性 oracle：剛完成 RX 往返，age 須為非 null 的新鮮小值。
    r2 = ctx.sw.run("session", "activity", "--selector", com0)
    ctx.note(f"{com0}-activity-after-echo.json", str(r2))
    session2 = r2.get("session") or {}
    for key in ("last_rx_age_s", "last_tx_age_s"):
        val = session2.get(key)
        if not isinstance(val, (int, float)) or isinstance(val, bool) or not (0 <= val < 30):
            return CaseResult(
                "FAIL",
                reason=f"{com0} 剛完成 echo 往返但 {key}={val!r}（期望 0<=age<30，#150 回歸：RX/TX 年齡不可觀測）",
                category="test", reason_code="stale_last_rx_age")

    # 4. 第二塊板只做鍵存在檢查（唯讀，不送命令——foreground-busy 慣例）。
    if len(ctx.cfg["boards"]) > 1:
        com1 = ctx.cfg["boards"][1]["com"]
        r3 = ctx.sw.run("session", "activity", "--selector", com1)
        ctx.note(f"{com1}-activity.json", str(r3))
        session3 = r3.get("session") or {}
        for key in ("last_rx_age_s", "last_tx_age_s", "last_error_detail"):
            if key not in session3:
                return CaseResult(
                    "FAIL",
                    reason=f"{com1} session activity 缺 {key} 欄位（#150 回歸）",
                    category="test", reason_code="missing_last_rx_age")
    return CaseResult("PASS")


@_case("f11-flood-probe-classified",
       "console 洪水下 probe 失敗須分類為 RX_FLOOD（等排空），排空後自癒回 READY",
       issues=("#153",), destructive=True,
       hints=(
           "板端 echo loop 若被 shell buffer 整批吐出，probe 可能擠過縫隙判 OK——"
           "3 次皆 OK 記 SKIP（flood_probe_survived，不可判定、非回歸）。",
           "跑本 case 前 testpilot venv 的 serialwrap client 須 >=0.2.4"
           "（#154 preflight 版本 gate 已強制 pinned CLI＝daemon 版本）。",
       ))
def f11_flood_probe_classified(ctx):
    """#153：console 被灌爆時 probe 失敗曾被誤分類為 PROMPT_UNAVAILABLE／
    TARGET_UNRESPONSIVE（「灌爆」與「死了」擠同一碼），上層被誤導去重建 session
    而非等排空。oracle：洪水中 self-test/attach 不得再回誤導碼且至少一次分類為 RX_FLOOD、
    RX 指標非零、排空後自癒回 READY 且命令可往返。只動 COM0（prpl），COM1 不碰。
    """
    com = ctx.cfg["boards"][0]["com"]
    sess = ctx.sw.session(com)
    ctx.note("precondition-session.json", str(sess))
    if sess.get("state") != "READY":
        return CaseResult("SKIP", reason=f"{com} 非 READY（state={sess.get('state')!r}），無法造洪水",
                          category="environment", reason_code="board_not_ready")
    if "rx_bytes_last_10s" not in sess:
        return CaseResult(
            "FAIL",
            reason=f"{com} session dict 缺 rx_bytes_last_10s（{sorted(sess.keys())!r}，#153 回歸：RX 指標未露出）",
            category="test", reason_code="rx_metric_missing")

    # 命令必定先逾時（救援的 Ctrl-C 被忽略），洪水繼續到 _FLOOD_S 為止。
    started = time.monotonic()
    flood: dict = {}
    try:
        # 提交也在保護範圍內：回應遺失時命令可能已經送出。
        flood = ctx.sw.run("cmd", "submit", "--selector", com, "--cmd", _FLOOD_CMD, "--cmd-timeout", "8", timeout=30.0)
        ctx.note("flood-submit.json", str(flood))
        if not flood.get("ok"):
            # 逾時或不完整的回應分不出命令是否已送出，一律先等可能的洪水結束。
            _settle(ctx, com, time.monotonic() + _FLOOD_S + 10.0)
            return CaseResult("FAIL", reason=f"洪水命令沒有確認受理：{str(flood)[:200]}",
                              category="environment", reason_code="submit_precondition_failed")
        if flood.get("status") == "pending_human":
            return CaseResult("SKIP", reason="human 行尚未送出，洪水命令沒有執行", category="environment",
                              reason_code="flood_blocked_by_human_line")
        # 等命令逾時與救援結束：之前的探測只會得到 SESSION_BUSY，測不到分類。
        status = ""
        while status not in _TERMINAL and time.monotonic() < started + 30.0:
            time.sleep(1.0)
            reply = ctx.sw.run("cmd", "status", "--cmd-id", str(flood.get("cmd_id")))
            status = str((reply.get("command") or {}).get("status") or "")
        ctx.note("flood-command-end.json", status)
        if status not in _TERMINAL:
            # 還在排隊就取消，免得案例結束後才開始輸出。
            ctx.note("flood-cancel.json", str(ctx.sw.run("cmd", "cancel", "--cmd-id", str(flood.get("cmd_id")))))
        # 命令可能排隊後才送出，所以洪水的結束時間從這裡起算，寧可多等。
        ended_at = time.monotonic()
        if status in _TERMINAL:
            result = _during_flood(ctx, com, started)
        else:
            result = CaseResult("SKIP", reason=f"命令 30 秒內沒有結束（status={status!r}）",
                                category="environment", reason_code="flood_command_not_finished")
    except BaseException:
        # 收尾再失敗也不蓋掉原本的例外；_settle 會先等洪水時間過完才查詢。
        with contextlib.suppress(Exception):
            if flood.get("cmd_id"):
                ctx.sw.run("cmd", "cancel", "--cmd-id", str(flood["cmd_id"]))
        with contextlib.suppress(Exception):
            _settle(ctx, com, time.monotonic() + _FLOOD_S + 10.0)
        raise
    problem = _settle(ctx, com, ended_at + _FLOOD_S + 10.0)
    # 既有的 FAIL 保留較具體的原因；SKIP 時板子沒恢復同樣要報。
    return problem if problem is not None and result.verdict != "FAIL" else result


def _during_flood(ctx, com: str, started: float) -> CaseResult:
    # 1. 命令已結束，洪水必須仍在進行。
    metric = _rx_metric(ctx.sw.session(com))
    ctx.note("flood-established-session.json", str(ctx.sw.session(com)))
    if not (isinstance(metric, (int, float)) and metric >= _FLOOD_THRESHOLD):
        return CaseResult(
            "SKIP", reason=f"{com} 命令結束後 rx_bytes_last_10s={metric!r} 未達 {_FLOOD_THRESHOLD}",
            category="environment", reason_code="flood_not_established")

    # 2. 洪水中 self-test（<=3 次、間隔 2s）。oracle O1：誤導碼不得再現。
    seen: list[str] = []
    for attempt in range(3):
        before = _rx_metric(ctx.sw.session(com))
        st = ctx.sw.run("session", "self-test", "--selector", com, timeout=60.0)
        ctx.note(f"selftest-during-flood-{attempt}.json", str(st))
        cls = st.get("classification")
        if not cls:
            return CaseResult("FAIL", reason=f"洪水中 self-test 沒有回傳 classification（{str(st)[:200]}）",
                              category="test", reason_code="selftest_response_incomplete")
        seen.append(str(cls))
        # 用同一次回應的指標；另外查詢的數值晚了一點，可能剛好越過閾值。
        metric = _rx_metric(st) if "rx_bytes_last_10s" in st else _rx_metric(st.get("session") or {})
        over = _clearly_flooded(before, metric)
        if cls in ("TARGET_UNRESPONSIVE", "ATTACHED_NOT_READY") and over:
            return CaseResult(
                "FAIL",
                reason=f"洪水中（rx_bytes_last_10s={metric!r}）self-test 仍判 {cls}（#153 回歸：洪水與死線擠同一碼）",
                category="test", reason_code="flood_misclassified")
        if cls in ("TARGET_UNRESPONSIVE", "ATTACHED_NOT_READY") and any(
                isinstance(m, (int, float)) and m >= _FLOOD_THRESHOLD for m in (before, metric)):
            # 前後只有一邊、或只略超過閾值：可疑但不能定論，不讓後面的 attach 蓋過去。
            return CaseResult("SKIP", reason=f"self-test 判 {cls}，RX 指標（{before!r}、{metric!r}）不足以認定當時已超閾",
                              category="environment", reason_code="flood_classification_ambiguous")
        if cls == "RX_FLOOD":
            break
        time.sleep(2.0)
    if seen == ["OK"] * 3:
        return CaseResult("SKIP", reason="3 次 self-test 皆 OK（probe 從洪水縫隙擠過），本輪不可判定",
                          category="environment", reason_code="flood_probe_survived")

    # 3. 洪水中 attach。oracle O1'：PROMPT_UNAVAILABLE＋超閾＝誤分類；O3：指標非零。
    before = _rx_metric(ctx.sw.session(com))
    att = ctx.sw.run("session", "attach", "--selector", com, timeout=60.0)
    ended = time.monotonic() - started >= _FLOOD_S
    ctx.note("attach-during-flood.json", str(att))
    att_session = att.get("session") or {}
    if "rx_bytes_last_10s" not in att_session:
        return CaseResult("FAIL", reason=f"洪水中 attach 沒有回傳含 RX 指標的 session（{str(att)[:200]}）",
                          category="test", reason_code="attach_response_incomplete")
    codes = [str(att.get("error_code") or ""), str(att_session.get("last_error") or "")]
    metric = _rx_metric(att_session)
    flowing = isinstance(metric, (int, float)) and metric > 0
    if ended:
        return CaseResult("SKIP", reason=f"attach 返回時洪水已超過 {_FLOOD_S} 秒，本輪不可判定",
                          category="environment", reason_code="flood_ended_early")
    misleading = any(_misleading_attach(code) for code in codes)
    if misleading and _clearly_flooded(before, metric):
        return CaseResult(
            "FAIL", reason=f"洪水中（rx_bytes_last_10s={metric!r}）attach 仍回 {codes!r}（#153 回歸）",
            category="test", reason_code="flood_misclassified")
    if misleading:
        return CaseResult("SKIP", reason=f"attach 回 {codes!r}，但前後 RX 指標（{before!r}、{metric!r}）不足以認定當時已超閾",
                          category="environment", reason_code="flood_classification_ambiguous")
    if not flowing:
        return CaseResult(
            "FAIL", reason=f"洪水進行中 rx_bytes_last_10s={metric!r}（期望非零，#153 回歸：RX 指標不誠實）",
            category="test", reason_code="rx_metric_zero_during_flood")
    if "RX_FLOOD" not in seen + codes:
        # 只回 SESSION_BUSY 之類的結果沒有測到分類，不能當作通過。
        return CaseResult("SKIP", reason=f"洪水中沒有觀察到 RX_FLOOD 分類（{seen + codes!r}），本輪不可判定",
                          category="environment", reason_code="flood_classification_not_observed")
    return CaseResult("PASS")


def _clearly_flooded(*metrics) -> bool:
    return all(isinstance(m, (int, float)) and m >= _CLEARLY_FLOODED for m in metrics)


def _settle(ctx, com: str, not_before: float) -> CaseResult | None:
    """等洪水時間過去且排空、session 自癒回 READY（oracle O4）並完成一次命令往返；任一不成立回 FAIL。"""
    # 洪水中的短暫停頓也會讓指標低於閾值，查詢也可能失敗；先等到 not_before（洪水時間過完、10 秒視窗清空）。
    time.sleep(max(0.0, not_before - time.monotonic()))
    deadline = time.monotonic() + 140.0
    drained = False
    while not drained and time.monotonic() < deadline:
        metric = _rx_metric(ctx.sw.session(com))
        drained = isinstance(metric, (int, float)) and metric < _FLOOD_THRESHOLD
        if not drained:
            time.sleep(2.0)
    ctx.note("post-drain-session.json", str(ctx.sw.session(com)))
    ready_timeout_s = float(ctx.cfg["timeouts"]["ready_wait_s"])
    healed = ctx.sw.wait_state(com, "READY", timeout_s=ready_timeout_s)
    ready = healed
    if not healed:
        ctx.note("recover-after-drain.json", str(ctx.sw.run("session", "recover", "--selector", com, timeout=90.0)))
        ready = ctx.sw.wait_state(com, "READY", timeout_s=ready_timeout_s)
    echo = ctx.sw.submit_and_wait(com, "echo f11-$((6*7))-usable") if ready else {}
    ctx.note("final-roundtrip.json", str(echo))
    ctx.note("final-session.json", str(ctx.sw.session(com)))
    if not drained:
        code, reason = "flood_not_drained", "洪水時間過後 140 秒內 RX 指標沒有退回閾值下"
    elif not healed:
        code, reason = "not_ready_after_drain", f"排空後未自癒回 READY（recover 後{'恢復' if ready else '仍未恢復'}，#153 回歸）"
    elif echo.get("status") != "done" or "f11-42-usable" not in str(echo.get("stdout") or ""):
        code, reason = "console_unusable_after_drain", f"排空後命令往返失敗（status={echo.get('status')!r}）"
    else:
        return None
    return CaseResult("FAIL", reason=f"{com} {reason}", category="test", reason_code=code)
