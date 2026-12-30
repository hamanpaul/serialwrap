"""P1 命令執行（line／background／interactive 三模式、並發序列化、UART 檔案傳輸）。"""
from __future__ import annotations

import concurrent.futures
import hashlib
import os
import random
import tempfile
import threading
import time

from ..harness import Case, CaseResult, register


def _case(id, title, hints=(), requires=(), destructive=False):
    def deco(fn):
        register(Case(id=id, tier="p1", title=title, run=fn,
                      destructive=destructive, requires=requires, hints=tuple(hints)))
        return fn
    return deco


_TERMINAL = ("done", "error", "timeout", "canceled")


def _wait_terminal(ctx, cmd_id, *, timeout_s: float) -> str | None:
    """等命令到終態並回傳該狀態；期限內沒有到終態回 None。"""
    deadline = time.monotonic() + timeout_s
    while True:
        command = ctx.sw.run("cmd", "status", "--cmd-id", str(cmd_id)).get("command") or {}
        if command.get("status") in _TERMINAL:
            return command["status"]
        if time.monotonic() >= deadline:
            return None
        time.sleep(1)


def _submit_source_wait(ctx, com, cmd, source, *, cmd_timeout=12.0, retries=20):
    """帶 --source 的 submit→輪詢 status；佇列滿（SESSION_QUEUE_FULL）等短暫重試。

    註（#122）：arbiter 對同 session 的並發 submit 走 per-session PriorityQueue 序列化，
    一般不會退 busy；只在 pending 達硬上限退 SESSION_QUEUE_FULL——故此處重試涵蓋
    backpressure 而非 foreground busy。
    """
    for _ in range(retries):
        sub = ctx.sw.run("cmd", "submit", "--selector", com, "--cmd", cmd,
                         "--source", source, "--cmd-timeout", str(cmd_timeout))
        cmd_id = sub.get("cmd_id")
        if not cmd_id:
            if sub.get("error_code") == "SESSION_QUEUE_FULL":
                time.sleep(0.5)
                continue
            return {"_error": "submit 未回 cmd_id", **sub}
        deadline = time.monotonic() + cmd_timeout + 10
        time.sleep(1.0)
        while time.monotonic() < deadline:
            st = ctx.sw.run("cmd", "status", "--cmd-id", str(cmd_id))
            command = st.get("command") or {}
            if command.get("status") in ("done", "error", "timeout"):
                return command
            time.sleep(0.5)
        return {"_error": "cmd status 輪詢逾時", "cmd_id": cmd_id}
    return {"_error": "SESSION_QUEUE_FULL 重試耗盡"}


@_case("p1-cmd-modes", "三模式（line／background／interactive）＋錯誤碼",
       hints=("interactive-send 有效 encoding＝plain/base64/key（無 text）；文字用 plain、按鍵用 key",
              "background 輸出來源：執行至 prompt 即結束者由 command.stdout 承載，"
              "result-tail chunks 承載 prompt 後非同步輸出——marker 檢查須併看兩者（#122 實機）"),
       requires=("two_boards",))
def p1_cmd_modes(ctx):
    # (1) line
    line = ctx.sw.submit_and_wait("COM0", "echo MODE_LINE")
    ctx.note("line.json", str(line))
    if "MODE_LINE" not in (line.get("stdout") or ""):
        return CaseResult("FAIL", reason=f"line 模式 stdout 未含 marker（status={line.get('status')}）",
                          category="test", reason_code="cmd_marker_missing")

    # (2) background：輪詢 result-tail 累積 chunk 收齊 BG_1..3
    sub = ctx.sw.run("cmd", "submit", "--selector", "COM0", "--mode", "background",
                     "--cmd", "for i in 1 2 3; do echo BG_$i; sleep 1; done", "--cmd-timeout", "15")
    cmd_id = sub.get("cmd_id")
    if not cmd_id:
        return CaseResult("FAIL", reason=f"background submit 未回 cmd_id（{sub.get('error_code')}）",
                          category="test", reason_code="submit_no_cmd_id")
    need = [f"BG_{i}" for i in (1, 2, 3)]
    # 部署 daemon（0.2.2）對「執行至 prompt 即結束」的 background 命令，會把輸出
    # 放進 command.stdout（result-tail chunks 只承載 prompt 之後的非同步輸出）；
    # 故 marker 需同時檢查 result-tail chunks 與 cmd status stdout 兩處來源，
    # 兼容 streaming 與 run-to-prompt 兩種 background 行為（#122 實機）。
    tail_text = ""
    status_stdout = ""
    from_chunk = 0
    deadline = time.monotonic() + 30
    ended = False
    while time.monotonic() < deadline:
        tail = ctx.sw.run("cmd", "result-tail", "--cmd-id", str(cmd_id), "--from-chunk", str(from_chunk))
        tail_text += "".join(tail.get("chunks") or [])
        from_chunk = tail.get("next_chunk", from_chunk)
        st = ctx.sw.run("cmd", "status", "--cmd-id", str(cmd_id)).get("command") or {}
        status_stdout = st.get("stdout") or status_stdout
        combined = tail_text + status_stdout
        if all(m in combined for m in need):
            break
        if tail.get("status") in ("done", "error", "timeout") or st.get("status") in ("done", "error", "timeout"):
            if ended:
                break
            ended = True  # 結束後再讀一輪抓尾段 chunk / 最終 stdout
        time.sleep(1)
    combined = tail_text + status_stdout
    ctx.note("background.txt", f"tail={tail_text!r}\nstatus_stdout={status_stdout!r}")
    missing = [m for m in need if m not in combined]
    if missing:
        return CaseResult("FAIL", reason=f"background 輸出缺 marker（chunks+stdout 皆無）：{missing}",
                          category="test", reason_code="background_output_missing")
    # C2：marker 到齊不等於命令結束（prompt 之後仍在前景），未到終態就開 interactive 會被 daemon 拒絕。
    # 期限取命令自己的 --cmd-timeout 再加餘裕。
    ended_as = _wait_terminal(ctx, cmd_id, timeout_s=30)
    ctx.note("background-end.txt", str(ended_as))
    if ended_as is None:
        return CaseResult("FAIL", reason="background 命令輸出到齊後 30s 仍未到終態，不開 interactive",
                          category="test", reason_code="background_not_terminal")

    # (3) interactive
    op = ctx.sw.run("session", "interactive-open", "--selector", "COM0",
                    "--owner", "agent:realhw", "--timeout", "20")
    iid = op.get("interactive_id") or ""
    if not iid:
        return CaseResult("FAIL", reason=f"interactive-open 未回 interactive_id（{op.get('error_code')}）",
                          category="test", reason_code="interactive_open_failed")
    try:
        ctx.sw.run("session", "interactive-send", "--interactive-id", iid,
                   "--data", "echo IA_OK", "--encoding", "plain")
        ctx.sw.run("session", "interactive-send", "--interactive-id", iid,
                   "--data", "enter", "--encoding", "key")
        time.sleep(2)
        stt = ctx.sw.run("session", "interactive-status", "--interactive-id", iid)
        ctx.note("interactive-status.json", str(stt))
        if "IA_OK" not in (stt.get("screen") or ""):
            return CaseResult("FAIL", reason="interactive 畫面未見 IA_OK",
                              category="test", reason_code="interactive_echo_missing")
    finally:
        ctx.sw.run("session", "interactive-close", "--interactive-id", iid)

    # (4) 錯誤面：不存在 selector → SESSION_NOT_FOUND
    err = ctx.sw.run("cmd", "submit", "--selector", "COM9", "--cmd", "echo x", "--cmd-timeout", "5")
    ctx.note("error.json", str(err))
    if err.get("error_code") != "SESSION_NOT_FOUND":
        return CaseResult("FAIL",
                          reason=f"不存在 selector 未回 SESSION_NOT_FOUND（{err.get('error_code')}）",
                          category="test", reason_code="error_code_contract")
    return CaseResult("PASS")


@_case("p1-cmd-serial", "多來源並發序列化（單 UART 單寫入者、無 cross-talk）",
       hints=("arbiter per-session PriorityQueue 序列化並發 submit；SESSION_QUEUE_FULL 退避重試",
              "cross-talk＝某 source stdout 混入他 source marker"),
       requires=("two_boards",))
def p1_cmd_serial(ctx):
    n_threads, rounds = 5, 3
    all_markers = {f"A{n}_R{r}_MARK" for n in range(n_threads) for r in range(rounds)}

    def worker(n: int) -> dict:
        source = f"agent:rhw{n}"
        outs, submits = [], 0
        for r in range(rounds):
            marker = f"A{n}_R{r}_MARK"
            cmd = _submit_source_wait(ctx, "COM0", f"echo {marker}", source)
            submits += 1
            outs.append((marker, cmd.get("status"), cmd.get("stdout") or ""))
        return {"source": source, "outs": outs, "submits": submits}

    start_seq = ctx.sw.run("wal", "current-seq").get("seq") or 0
    with concurrent.futures.ThreadPoolExecutor(max_workers=n_threads) as ex:
        agg = list(ex.map(worker, range(n_threads)))
    ctx.note("agg.json", str(agg))

    submits_by_source = {}
    for w in agg:
        submits_by_source[w["source"]] = w["submits"]
        for marker, status, stdout in w["outs"]:
            if status != "done" or marker not in stdout:
                return CaseResult("FAIL", reason=f"{w['source']} {marker} 未完成（status={status}）",
                                  category="test", reason_code="serial_cmd_incomplete")
            foreign = [m for m in all_markers if m != marker and m in stdout]
            if foreign:
                return CaseResult("FAIL", reason=f"{w['source']} stdout cross-talk 混入 {foreign}",
                                  category="test", reason_code="cross_talk")

    # WAL TX 計數 == 各 source 提交數（本輪 start_seq 起算，避開歷史）
    exp = ctx.sw.run("wal", "export", "--from-seq", str(start_seq))
    tx_by_source: dict[str, int] = {}
    for rec in exp.get("records") or []:
        if rec.get("dir") == "TX":
            src = rec.get("source") or ""
            if src.startswith("agent:rhw"):
                tx_by_source[src] = tx_by_source.get(src, 0) + 1
    ctx.note("tx-by-source.json", str(tx_by_source))
    for source, want in submits_by_source.items():
        if tx_by_source.get(source, 0) != want:
            return CaseResult("FAIL",
                              reason=f"{source} WAL TX 計數 {tx_by_source.get(source, 0)} != 提交數 {want}",
                              category="test", reason_code="wal_tx_count_mismatch")
    return CaseResult("PASS")


_FILE_BYTES = 64 * 1024
_CHUNK_BYTES = 192  # prplOS console 單行約 505 字元就截斷；預設 512 bytes 的分段放不下
# 實際解碼成功且有 md5sum 才算可用；標記由板端算出，指令回顯不會誤認。保持短指令，避免超過 console 行長上限。
_TOOLS_PROBE = (
    "c=c3ctcHJvYmU=; md5sum </dev/null >/dev/null 2>&1 && "
    "case \"$(echo $c|base64 -d 2>/dev/null)$(printf %s $c|openssl enc -base64 -d -A 2>/dev/null)\" in "
    "sw-probe*) echo TOOLS_OK_$((6*7));; esac; echo TOOLS_CHECKED_$((6*7))"
)


@_case("p1-cmd-file", "UART 檔案 push/pull round-trip＋RPC 不凍結",
       hints=("無 health 子命令：以 daemon status 當輕量 RPC 探針量延遲（#52 歷史病灶 19.8s）",
              "file.push/pull 在 target 端用 base64，沒有時改用 openssl（#161）；兩者都缺或缺 md5sum 才 SKIP",
              "檔案 64 KiB：Python daemon 的 pull 受 131072 字元 RX 視窗限制，編碼後放不下 256 KiB",
              "file.* 未在 CLI _LONG_RPC_METHODS（#123 defer）→ 必須顯式全域 --timeout，否則 5s 假逾時",
              "md5 不符先查 UART 傳輸掉字／chunk-size"),
       requires=("two_boards",))
def p1_cmd_file(ctx):
    ctx.case_dir.mkdir(parents=True, exist_ok=True)
    probe = ctx.sw.submit_and_wait("COM0", _TOOLS_PROBE)
    ctx.note("tools-probe.json", str(probe))
    if probe.get("status") != "done" or "TOOLS_CHECKED_42" not in (probe.get("stdout") or ""):
        return CaseResult("FAIL", reason=f"傳檔工具探測沒有完成（status={probe.get('status')!r}）",
                          category="environment", reason_code="tools_probe_failed")
    if "TOOLS_OK_42" not in probe["stdout"]:
        return CaseResult("SKIP", reason="target 沒有可用的 base64／openssl 或缺 md5sum，file push/pull 協定不可用（#122）",
                          category="environment", reason_code="target_tool_missing")
    fd, local = tempfile.mkstemp(prefix="rhw-", suffix=".bin")
    os.close(fd)
    data = random.randbytes(_FILE_BYTES)
    with open(local, "wb") as fh:
        fh.write(data)
    src_md5 = hashlib.md5(data).hexdigest()
    remote = "/tmp/rhw.bin"
    pulled = os.path.join(str(ctx.case_dir), "rhw-pulled.bin")

    try:
        stop = threading.Event()
        max_lat = {"v": 0.0}
        answered: list[bool] = []

        def probe():
            while not stop.is_set():
                t0 = time.monotonic()
                try:
                    # 輕量 RPC；無獨立 health ping 子命令
                    answered.append(ctx.sw.run("daemon", "status").get("ok") is True)
                except Exception:  # 逾時或無法執行同樣是沒有回答，不讓執行緒默默結束
                    answered.append(False)
                max_lat["v"] = max(max_lat["v"], time.monotonic() - t0)
                time.sleep(0.5)

        th = threading.Thread(target=probe, daemon=True)
        th.start()
        try:
            # 全域 --timeout 必須在子命令之前（file.* 不在 CLI LONG_RPC floor，#123 defer）；echo-ACK 節流下
            # 64 KiB 小分段估 1～2 分鐘，留到 300 秒，subprocess 再多 20 秒，避免 client 端假逾時。
            push = ctx.sw.run("--timeout", "300", "file", "push", "--selector", "COM0",
                              "--local", local, "--remote", remote,
                              "--chunk-size", str(_CHUNK_BYTES), timeout=320)
            ctx.note("push.json", str(push))
        finally:
            stop.set()
            th.join(timeout=10)
        if not push.get("ok"):
            return CaseResult("FAIL", reason=f"file push 失敗（{push.get('error_code')}）",
                              category="test", reason_code="file_push_failed")

        pull = ctx.sw.run("--timeout", "180", "file", "pull", "--selector", "COM0",
                          "--remote", remote, "--local", pulled, timeout=200)
        ctx.note("pull.json", str(pull))
        ctx.note("rpc-probe.txt", f"answered={answered} max_latency_s={max_lat['v']:.2f}")
        ctx.sw.submit_and_wait("COM0", f"rm -f {remote}")  # 清理板上暫存
        if not pull.get("ok"):
            return CaseResult("FAIL", reason=f"file pull 失敗（{pull.get('error_code')}）",
                              category="test", reason_code="file_pull_failed")
        try:
            with open(pulled, "rb") as fh:
                dst_md5 = hashlib.md5(fh.read()).hexdigest()
        except OSError as exc:
            return CaseResult("FAIL", reason=f"pull 檔案讀取失敗：{exc!r}",
                              category="test", reason_code="file_pull_read_failed")
        if dst_md5 != src_md5:
            return CaseResult("FAIL", reason=f"round-trip md5 不符（src={src_md5} dst={dst_md5}）",
                              category="test", reason_code="file_md5_mismatch")
        if th.is_alive():
            answered.append(False)  # 最後一次查詢卡住，還沒有回答
        if not answered or not all(answered):
            return CaseResult("FAIL", reason=f"push 期間狀態查詢 {len(answered)} 次，其中 {answered.count(False)} 次沒有回答",
                              category="test", reason_code="rpc_unanswered")
        if max_lat["v"] >= 3.0:
            return CaseResult("FAIL",
                              reason=f"push 期間 RPC 探針最大延遲 {max_lat['v']:.1f}s（≥3s，疑 event loop 凍結）",
                              category="test", reason_code="rpc_freeze")
        return CaseResult("PASS")
    finally:
        # local（mkstemp）在所有 return 路徑（含 push 失敗早退）都須清除，避免長跑殘檔。
        try:
            os.unlink(local)
        except OSError:
            pass
