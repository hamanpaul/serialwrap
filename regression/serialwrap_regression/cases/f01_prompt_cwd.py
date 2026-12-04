"""F1：真實 shell 變更 cwd 後的新 prompt 仍能完成命令。"""
from __future__ import annotations

import json
import shlex
import time

from realhw.harness import CaseResult

from ..harness import Case, register


def _run(ctx, com, label, command, evidence):
    """保留 submit、終態及命令前後的 WAL 區間與分頁。"""
    before = ctx.sw.run("wal", "current-seq")
    submit = ctx.sw.run("cmd", "submit", "--selector", com, "--cmd", command,
                        "--source", "agent:serialwrap-regression", "--cmd-timeout", "12")
    cmd_id = submit.get("cmd_id")
    status = {}
    if cmd_id:
        deadline = time.monotonic() + 30
        while time.monotonic() < deadline:
            status = ctx.sw.run("cmd", "status", "--cmd-id", str(cmd_id))
            if (status.get("command") or {}).get("status") in ("done", "error", "timeout"):
                break
            time.sleep(0.5)
    after = ctx.sw.run("wal", "current-seq")
    pages = []
    cursor, end = before.get("seq"), after.get("seq")
    wal_ok = bool(before.get("ok") and after.get("ok") and type(cursor) is int
                  and type(end) is int and cursor <= end)
    if wal_ok:
        for _ in range(100):
            page = ctx.sw.run("log", "tail-raw", "--selector", com,
                              "--from-seq", str(cursor), "--limit", "200")
            pages.append(page)
            records = page.get("records") or []
            if not page.get("ok") or not page.get("wal_file_exists", True):
                wal_ok = False
                break
            seqs = [r.get("seq") for r in records if type(r.get("seq")) is int]
            if seqs:
                cursor = max(cursor, *seqs)
            if cursor >= end or not page.get("truncated"):
                break
            if not seqs:
                wal_ok = False
                break
        else:
            wal_ok = False
    records = [record for page in pages for record in (page.get("records") or [])
               if type(record.get("seq")) is int and before.get("seq", 0) < record["seq"] <= end]
    if wal_ok:
        # WAL seq 全域共用，其他 COM 的紀錄可以造成序號跳號。
        wal_ok = (not any(record.get("loss_flag") for record in records)
                  and any(record.get("dir") == "TX" and record.get("cmd_id") == cmd_id for record in records)
                  and any(record.get("dir") == "RX" for record in records))
    note = {"cmd_id": cmd_id, "command": command, "submit": submit, "status": status,
            "wal_after_seq": before.get("seq"), "wal_through_seq": end,
            "wal_pages": pages, "wal_available": wal_ok}
    evidence[label] = ctx.note(f"{label}.json", json.dumps(note, ensure_ascii=False, indent=2))
    result = status.get("command") or {}
    return result, bool(cmd_id), wal_ok


def _pwd_stdout(result):
    """只去掉 pwd 的單一行結尾，保留路徑內的空白與 tab。"""
    stdout = result.get("stdout") or ""
    if stdout.endswith("\r\n"):
        return stdout[:-2]
    if stdout.endswith("\n"):
        return stdout[:-1]
    return stdout


def f1_prompt_cwd_change_completes(ctx):
    """切到另一個已存在目錄，再檢查 pwd 並盡力還原。"""
    com = ctx.cfg["boards"][0]["com"]
    evidence = {}
    result, has_id, wal_ok = _run(ctx, com, "01-original-pwd", "pwd", evidence)
    original = _pwd_stdout(result)
    if not has_id or result.get("status") != "done" or result.get("partial") is not False or not original.startswith("/") or "\n" in original or "\r" in original:
        return CaseResult("FAIL", reason="無法取得可信的原 cwd", category="test",
                          reason_code="original_pwd_failed", evidence=evidence)
    # / 一定存在；原本在 / 時先確認 /tmp 存在且可進入。
    target = "/" if original != "/" else "/tmp"
    if target == "/tmp":
        check, has_id, available = _run(ctx, com, "02-check-target", "if [ -d /tmp ] && [ -x /tmp ]; then printf AVAILABLE; fi", evidence)
        wal_ok = wal_ok and available
        if not has_id or check.get("status") != "done" or check.get("partial") is not False or (check.get("stdout") or "").strip() != "AVAILABLE":
            return CaseResult("SKIP", reason="原 cwd 為 /，但無法確認 /tmp 可使用", category="environment",
                              reason_code="alternate_cwd_unavailable", evidence=evidence)
    failure = None
    try:
        change, has_id, available = _run(ctx, com, "03-change-cwd", "cd " + shlex.quote(target), evidence)
        wal_ok = wal_ok and available
        if not has_id or change.get("status") != "done" or change.get("partial") is not False:
            failure = "cd 未以非 partial 的 done 完成"
        if failure is None:
            pwd, has_id, available = _run(ctx, com, "04-new-pwd", "pwd", evidence)
            wal_ok = wal_ok and available
            if not has_id or pwd.get("status") != "done" or pwd.get("partial") is not False or _pwd_stdout(pwd) != target:
                failure = "切換後 pwd 未回傳預期目錄"
    finally:
        restore, restored_id, available = _run(ctx, com, "05-restore-cwd", "cd " + shlex.quote(original), evidence)
        wal_ok = wal_ok and available
        if not restored_id or restore.get("status") != "done" or restore.get("partial") is not False:
            failure = (failure + "；" if failure else "") + "恢復原 cwd 失敗"
        else:
            verify, verify_id, available = _run(ctx, com, "06-verify-restored", "pwd", evidence)
            wal_ok = wal_ok and available
            if not verify_id or verify.get("status") != "done" or verify.get("partial") is not False or _pwd_stdout(verify) != original:
                failure = (failure + "；" if failure else "") + "恢復後 pwd 不符"
    if failure:
        return CaseResult("FAIL", reason=failure, category="test", reason_code="cwd_completion_failed", evidence=evidence)
    if not wal_ok:
        return CaseResult("SKIP", reason="WAL 區間不可取得或分頁不完整", category="environment",
                          reason_code="insufficient_evidence", evidence=evidence)
    return CaseResult("PASS", evidence=evidence)


register(Case(id="f1-prompt-cwd-change-completes", family="F1",
              title="切換 cwd 後新 prompt 可完成且恢復原目錄",
              run=f1_prompt_cwd_change_completes, issues=("#294", "#262", "#271"),
              hints=("需要 shell 與擁有者安排實機；保留每筆命令的結果與 WAL 範圍。",)))
