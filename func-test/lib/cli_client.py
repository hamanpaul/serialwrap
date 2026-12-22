"""serialwrap CLI 執行包裝與每次呼叫的證據記錄。

`cli.ndjson` 每次呼叫恰好落盤一列。呼叫端可帶兩個關鍵字參數（Stage 3 機制設計 r4 §2.② BR-F1）：

- `tags`：呼叫前就能決定的欄位（op 脈絡、`op_kind`、`cmd_ref`、`poll.key`／`poll.attempt`、`argv_template`），
  以 `cli_call_tags()` 組出；
- `annotate(result) -> dict`：回應解析後、落盤前補上回應衍生欄位（`cmd_origin`、`poll.final`）。

逾時、空輸出或非 JSON、正常回應三個結果分支都在落盤前呼叫 `annotate`，併入同一列；不寫補充列，也不回頭改檔。
`annotate` 拋例外時該列照樣落盤，加 `annotate_error`；`op_kind=submit` 的列 `cmd_origin` 為 null，
有輪詢宣告的列 `poll.final` 為假。不帶 `tags` 與 `annotate` 的呼叫，落盤列與先前逐位元組相同。
欄位說明見 `func-test/README.md`「cli.ndjson 每列的 op 脈絡」。
"""
from __future__ import annotations

import json
import os
import pathlib
import subprocess
import time
from typing import Any, Callable, Mapping

from .daemon_harness import resolve_cli_command
from .evidence_log import append_line

# op_kind 對照表的旗標：帶 `--cmd-id` 的子命令都關聯到一個既有命令
CMD_ID_FLAG = "--cmd-id"


def _cmd_id_option(args: list[str]) -> tuple[bool, str | None]:
    """找第一個 `--cmd-id` 旗標，回傳 `(有旗標, 值)`。

    `--cmd-id 值` 與 `--cmd-id=值` 相同；`--cmd-id=` 是有旗標、沒有值。
    """
    prefix = f"{CMD_ID_FLAG}="
    for position, token in enumerate(args):
        if token == CMD_ID_FLAG:
            return True, args[position + 1] if position + 1 < len(args) else None
        if token.startswith(prefix):
            return True, token[len(prefix):] or None
    return False, None


def cli_op_kind(argv: list[Any]) -> str | None:
    """依注入 socket 參數之前的 argv，以固定對照表決定 `op_kind`（BR-F1）。

    `cmd submit` → `submit`；`cmd status` 且帶 `--cmd-id` → `status`；其他帶 `--cmd-id` 的子命令 → `linked`；
    其餘（含不帶 `--cmd-id` 的 `cmd status`）→ None。只看 argv，不看回應。
    """
    args = [str(item) for item in argv]
    has_cmd_id, _ = _cmd_id_option(args)
    if args[:2] == ["cmd", "submit"]:
        return "submit"
    if args[:2] == ["cmd", "status"] and has_cmd_id:
        return "status"
    if has_cmd_id:
        return "linked"
    return None


def cli_cmd_ref(argv: list[Any]) -> str | None:
    """代入後 argv 中 `--cmd-id` 的值；沒有該旗標、旗標後沒有值或 `--cmd-id=` 時為 None。"""
    return _cmd_id_option([str(item) for item in argv])[1]


def cli_call_tags(
    argv: list[Any],
    *,
    op_id: str | None,
    parent_op_id: str | None = None,
    step_index: int | None = None,
    action: str | None = None,
    poll: Mapping[str, Any] | None = None,
    argv_template: list[Any] | None = None,
) -> dict[str, Any]:
    """組出一次呼叫的呼叫前欄位（BR-F1 的「呼叫前」各列）。

    `argv` 是注入 socket 參數之前、變數代入之後的 argv；`argv_template` 是代入前的模板（BR-N1），
    呼叫端沒有模板時等於 `argv`。`poll` 為 `{"key", "attempt"}`，非輪詢呼叫為 None。
    """
    op_kind = cli_op_kind(argv)
    return {
        "op_id": op_id,
        "parent_op_id": parent_op_id,
        "step_index": step_index,
        "action": action,
        "op_kind": op_kind,
        "cmd_ref": cli_cmd_ref(argv) if op_kind in ("status", "linked") else None,
        "poll": None if poll is None else {"key": poll["key"], "attempt": poll["attempt"]},
        "argv_template": list(argv if argv_template is None else argv_template),
    }


def cli_run(
    argv: list[str],
    *,
    socket_path: str,
    env: dict[str, str],
    timeout: float = 10.0,
    log_path: pathlib.Path | None = None,
    tags: Mapping[str, Any] | None = None,
    annotate: Callable[[dict[str, Any]], Mapping[str, Any]] | None = None,
) -> dict[str, Any]:
    """執行 JSON CLI，保留 stdout/stderr 並可追加 cli.ndjson。

    `tags`、`annotate` 見模組說明；`annotate` 收到的是本函式回傳給呼叫端的同一個 `result`。
    """
    endpoint_flag = "--endpoint" if socket_path.startswith("tcp://") or os.name == "nt" else "--socket"
    full_argv = [*resolve_cli_command(), endpoint_flag, socket_path, *argv]
    started_ns = time.monotonic_ns()
    try:
        proc = subprocess.run(
            full_argv,
            env=env,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
            encoding="utf-8",
            errors="replace",
            timeout=timeout,
            check=False,
        )
    except subprocess.TimeoutExpired as exc:
        stdout = exc.stdout.decode(errors="replace") if isinstance(exc.stdout, bytes) else (exc.stdout or "")
        stderr = exc.stderr.decode(errors="replace") if isinstance(exc.stderr, bytes) else (exc.stderr or "")
        result = {"ok": False, "error_code": "CLI_TIMEOUT", "argv": argv, "stdout": stdout, "stderr": stderr, "rc": None}
        _append_log(log_path, full_argv, result, started_ns, _row_annotations(tags, annotate, result))
        return result

    out = (proc.stdout or "").strip()
    if not out:
        result = {
            "ok": False,
            "error_code": "EMPTY_STDOUT",
            "stderr": (proc.stderr or "").strip(),
            "rc": proc.returncode,
        }
    else:
        try:
            obj = json.loads(out)
        except json.JSONDecodeError as exc:
            result = {
                "ok": False,
                "error_code": f"BAD_JSON:{exc}",
                "stdout": out,
                "stderr": (proc.stderr or "").strip(),
                "rc": proc.returncode,
            }
        else:
            if not isinstance(obj, dict):
                result = {"ok": False, "error_code": "INVALID_RESPONSE", "response": obj, "rc": proc.returncode}
            else:
                obj.setdefault("_rc", proc.returncode)
                result = obj
    _append_log(log_path, full_argv, {
        "rc": proc.returncode,
        "stdout": proc.stdout or "",
        "stderr": proc.stderr or "",
        "response": result,
    }, started_ns, _row_annotations(tags, annotate, result))
    return result


def _row_annotations(
    tags: Mapping[str, Any] | None,
    annotate: Callable[[dict[str, Any]], Mapping[str, Any]] | None,
    result: dict[str, Any],
) -> dict[str, Any]:
    """組出要併入落盤列的 op 脈絡欄位：呼叫前的 `tags` 加上 `annotate(result)` 的回應衍生欄位。

    `annotate` 只採用 `cmd_origin` 與 `poll.final` 兩項；不論有無 `log_path`，都在這裡呼叫恰好一次。
    """
    if tags is None and annotate is None:
        return {}
    fields = dict(tags or {})
    poll = dict(fields["poll"]) if isinstance(fields.get("poll"), Mapping) else None
    if annotate is not None:
        try:
            extra = annotate(result)
            if not isinstance(extra, Mapping):
                raise TypeError(f"annotate 須回傳 dict，實際為 {type(extra).__name__}")
            extra_poll = extra.get("poll")
            if extra_poll is not None:
                if poll is None or not isinstance(extra_poll, Mapping) or type(extra_poll.get("final")) is not bool:
                    raise ValueError(f"annotate 回傳的 poll 無效：{extra_poll!r}")
        except Exception as exc:
            fields["annotate_error"] = f"{type(exc).__name__}: {exc}"
            if fields.get("op_kind") == "submit":
                fields["cmd_origin"] = None
            if poll is not None:
                poll["final"] = False
        else:
            if "cmd_origin" in extra:
                fields["cmd_origin"] = extra["cmd_origin"]
            if extra_poll is not None and poll is not None:
                poll["final"] = extra_poll["final"]
    if poll is not None:
        poll.setdefault("final", False)
        fields["poll"] = poll
    return fields


def _append_log(
    path: pathlib.Path | None,
    argv: list[str],
    result: dict[str, Any],
    started_ns: int,
    annotations: Mapping[str, Any] | None = None,
) -> None:
    if path is None:
        return
    path.parent.mkdir(parents=True, exist_ok=True)
    # op 脈絡欄位放在最前面：既有欄位（mono_start_ns、argv 與結果）一律以既有值為準。
    record = {
        **(annotations or {}),
        "mono_start_ns": started_ns,
        "argv": argv,
        **result,
    }
    append_line(path, json.dumps(record, ensure_ascii=False, sort_keys=True, separators=(",", ":")))


__all__ = ["cli_call_tags", "cli_cmd_ref", "cli_op_kind", "cli_run"]
