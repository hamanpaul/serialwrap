"""核心邏輯——registry 載入、testbed、case dict、blackbox 執行、分診 payload。

不 import testpilot（CI 可測）；鏡射 serialwrap_reliability.core 介面、去 longrun、
加 allow_destructive gate 與 family/issues metadata。
"""
from __future__ import annotations

import time
from pathlib import Path
from typing import Any

from serialwrap_regression import harness
from serialwrap_regression.preflight import REPO_ROOT, ensure_realhw_importable, side_endpoint

_TESTBED_DEFAULTS: dict[str, Any] = {
    "serialwrap_exe": "~/.local/bin/serialwrap",
    "bench_lock_path": "",
    "human_frontend": "auto",
    "allow_destructive": False,
    "tmux_prefix": "swreg",
    "timeouts": {"ready_wait_s": 180, "boot_wait_s": 240, "cmd_timeout_s": 12},
}


def load_testbed(path: Path, *, exact: bool = False) -> dict[str, Any]:
    """讀 testbed.yaml（缺檔退 example）；補預設、展開 serialwrap_exe 的 ~。

    ``exact=True``（Stage 3 P-2，``SW_STAGE3_TESTBED``）時只讀 ``path`` 本身，不改讀同目錄的 testbed.yaml。
    """
    import yaml

    real = path.with_name("testbed.yaml")
    src = path if exact else (real if real.is_file() else path)
    cfg: dict[str, Any] = yaml.safe_load(src.read_text(encoding="utf-8")) or {}
    for key, val in _TESTBED_DEFAULTS.items():
        cfg.setdefault(key, val)
    timeouts = dict(_TESTBED_DEFAULTS["timeouts"])
    timeouts.update(cfg.get("timeouts") or {})
    cfg["timeouts"] = timeouts
    cfg["serialwrap_exe"] = str(Path(str(cfg["serialwrap_exe"])).expanduser())
    cfg["_testbed_source"] = str(src)
    return cfg


def load_registry() -> list[harness.Case]:
    return harness.load_registry()


def case_to_dict(case: harness.Case, cfg: dict[str, Any]) -> dict[str, Any]:
    """Case → testpilot case dict 最小形狀（含 family/issues 供報告追溯）。"""
    devices: dict[str, dict[str, str]] = {}
    for index, board in enumerate(cfg.get("boards", [])):
        com = board.get("com")
        if not com:
            raise ValueError(f"boards[{index}] 缺 'com' 欄位（board={board!r}）")
        if str(com) in devices:
            raise ValueError(f"boards[{index}] 的 com={com!r} 重複，topology key 碰撞")
        devices[str(com)] = {
            "role": str(board.get("alias", "")),
            "serial": str(board.get("serial", "")),
            "platform": str(board.get("platform", "")),
        }
    return {
        "id": case.id,
        "name": case.title,
        "topology": {"devices": devices},
        "steps": [{"id": "exec", "action": "run_case", "target": "bench"}],
        "pass_criteria": ["regression_case_verdict"],
        "metadata": {
            "family": case.family,
            "issues": list(case.issues),
            "pending_issue": bool(case.pending_issue),
            "destructive": bool(case.destructive),
            "requires": list(case.requires),
            "hints": list(case.hints),
        },
    }


def build_case_dicts(registry: list[harness.Case], cfg: dict[str, Any]) -> list[dict[str, Any]]:
    """整個 registry → case dicts（依 FAMILY_ORDER 排序＝執行順序）。"""
    return [case_to_dict(case, cfg) for case in harness.ordered(registry)]


class DestructiveLockedError(ValueError):
    """N1：顯式 --case 點名了破壞性案例，但 testbed 未解鎖 allow_destructive。"""


def filter_for_run(cases: list[dict[str, Any]], requested_ids: set[str]) -> list[dict[str, Any]]:
    """點名時取子集；未點名回傳全套供 partition_for_run 分類排除。"""
    if requested_ids:
        return [case for case in cases if case["id"] in requested_ids]
    return list(cases)


def partition_for_run(
    cases: list[dict[str, Any]],
    requested_ids: set[str],
    *,
    allow_destructive: bool,
    missing_caps: dict[str, str] | None = None,
) -> tuple[list[dict[str, Any]], list[dict[str, Any]]]:
    """N1／N2／N3：於 prepare_run() 事先區分「要執行」與「已排除（破壞性未解鎖／環境不支援）」。

    - 未帶 ``--case``（預設執行）：未解鎖的破壞性案例歸 ``destructive_locked``（未執行：破壞性未解鎖）；
      事先可判定的能力缺項歸 ``env_unsupported``（環境不支援：<能力>）。
    - 顯式 ``--case`` 點名：若任一被點名案例為破壞性且 ``allow_destructive`` 為 False，
      立即拋出 :class:`DestructiveLockedError`（絕不得誤判通過）；非破壞性缺能力案例仍歸 ``env_unsupported``。
    """
    ensure_realhw_importable()
    from realhw import harness as rh

    caps = missing_caps or {}
    scope = [case for case in cases if case["id"] in requested_ids] if requested_ids else list(cases)
    if requested_ids and not allow_destructive:
        locked = [str(case["id"]) for case in scope if (case.get("metadata") or {}).get("destructive")]
        if locked:
            raise DestructiveLockedError(
                f"破壞性案例未解鎖（testbed allow_destructive: false）：{','.join(locked)}"
            )

    selected: list[dict[str, Any]] = []
    excluded: list[dict[str, Any]] = []
    for case in scope:
        meta = case.get("metadata") or {}
        if meta.get("destructive") and not allow_destructive:
            excluded.append({
                "id": str(case["id"]),
                "kind": "destructive_locked",
                "reason": "未執行：破壞性未解鎖",
                "reason_code": "destructive_gated",
            })
            continue
        chosen = rh.pick_missing_capability(meta.get("requires") or (), caps)
        if chosen is not None:
            excluded.append({
                "id": str(case["id"]),
                "kind": "env_unsupported",
                "reason": rh.env_unsupported_reason(chosen),
                "reason_code": str(caps[chosen]),
            })
            continue
        selected.append(case)
    return selected, excluded


def runtime_skip(
    case_meta: dict[str, Any],
    missing_caps: dict[str, str],
    broken_by: str | None,
    *,
    allow_destructive: bool,
) -> tuple[str, str] | None:
    """執行期 SKIP 判定：destructive gate → bench 破損 → 能力缺項。"""
    if case_meta.get("destructive") and not allow_destructive:
        return ("destructive_gated", "破壞性 case 未解鎖（testbed allow_destructive: false）")
    requires = [str(req) for req in (case_meta.get("requires") or [])]
    ensure_realhw_importable()
    from realhw.harness import UNSUPPORTED_CAPS, capability_note, pick_missing_capability

    # 「需要兩塊板」只是 bench 條件，不改變板子壞掉後哪些案例要略過。
    if broken_by and (case_meta.get("destructive") or set(requires) - set(UNSUPPORTED_CAPS)):
        return (f"broken_by:{broken_by}", f"前置不滿足（{broken_by} 後板卡未恢復）")
    chosen = pick_missing_capability(requires, missing_caps)
    if chosen is not None:
        return (missing_caps[chosen], capability_note(chosen))
    return None


def make_skip_result(reason_code: str, comment: str) -> Any:
    ensure_realhw_importable()
    from realhw.harness import CaseResult

    return CaseResult("SKIP", reason=comment, category="environment", reason_code=reason_code)


def result_to_dict(result: Any) -> dict[str, Any]:
    return {
        "verdict": str(getattr(result, "verdict", "")),
        "reason": str(getattr(result, "reason", "") or ""),
        "category": str(getattr(result, "category", "") or ""),
        "reason_code": str(getattr(result, "reason_code", "") or ""),
        "evidence": dict(getattr(result, "evidence", {}) or {}),
        "duration_s": float(getattr(result, "duration_s", 0.0) or 0.0),
    }


def failure_payload(result_dict: dict[str, Any]) -> dict[str, Any] | None:
    """PASS → None；其餘 → testpilot `_last_failure` payload（category 不留空）。"""
    verdict = str(result_dict.get("verdict", ""))
    if verdict == "PASS":
        return None
    category = str(result_dict.get("category", "") or "")
    if not category:
        category = "environment" if verdict == "SKIP" else "test"
    evidence = result_dict.get("evidence") or {}
    return {
        "category": category,
        "reason_code": str(result_dict.get("reason_code", "") or ""),
        "comment": str(result_dict.get("reason", "") or f"regression verdict={verdict}"),
        "evidence": [str(v) for v in evidence.values()],
        "metadata": {"regression_verdict": verdict},
    }


_CATEGORY_RESULT_TYPE = {
    "test": "FailTest",
    "semantic": "FailTest",
    "environment": "FailEnv",
    "session": "FailEnv",
    "configuration": "FailConfig",
    "config": "FailConfig",
}


def failure_spec(result_dict: dict[str, Any]) -> tuple[str, str, str] | None:
    """CaseResult dict → testpilot.api.fail() 參數 ``(result_type, comment, reason_code)``。"""
    verdict = str(result_dict.get("verdict", ""))
    if verdict == "PASS":
        return None
    reason_code = str(result_dict.get("reason_code", "") or "")
    comment = str(result_dict.get("reason", "") or f"regression verdict={verdict}")
    category = str(result_dict.get("category", "") or "").strip().lower()
    if verdict == "SKIP":
        return (_CATEGORY_RESULT_TYPE.get(category, "FailEnv"), comment, reason_code)
    result_type = _CATEGORY_RESULT_TYPE.get(category, "FailTest")
    return (result_type, comment, reason_code)


def build_ctx(cfg: dict[str, Any], report_dir: Path) -> Any:
    """建 realhw Ctx（sw 綁 pinned exe；usbipd／win 本 plugin 不用）。"""
    ensure_realhw_importable()
    from realhw import drivers, frontends
    from realhw.harness import Ctx

    exe = str(cfg.get("serialwrap_exe") or "serialwrap")
    # Stage 3 P-5：testbed 有 endpoint 鍵時只有本側 ctx.sw 帶 --endpoint；throwaway daemon 不經此 SwCli。
    endpoint = side_endpoint(cfg)
    sw = drivers.SwCli(exe=exe, endpoint=endpoint) if endpoint else drivers.SwCli(exe=exe)
    tmux = drivers.TmuxCtl(str(cfg.get("tmux_prefix") or "swreg"))
    return Ctx(
        cfg=cfg,
        report_dir=report_dir,
        case_dir=report_dir,
        sw=sw,
        tmux=tmux,
        usbipd=None,
        systemd=drivers.Systemd(),
        win=None,
        human=frontends.make_frontend_factory(cfg, tmux=tmux, sw=sw),
    )


def platform_missing_caps(*, os_name: str | None = None, frontend_ok: bool,
                          cfg: dict[str, Any] | None = None) -> dict[str, str]:
    """轉交共用平台能力判定，讓兩個 plugin 使用同一組 SKIP reason code。"""
    ensure_realhw_importable()
    from realhw.preflight import platform_missing_caps as missing

    return missing(os_name=os_name, frontend_ok=frontend_ok, cfg=cfg)


def run_case_blackbox(case_id: str, ctx: Any) -> Any:
    """black-box 呼叫 case.run(ctx)；未捕捉例外＝FAIL（category=test）。"""
    ensure_realhw_importable()
    from realhw.harness import CaseResult

    target = next((c for c in load_registry() if c.id == case_id), None)
    if target is None:
        return CaseResult(
            "FAIL",
            reason=f"registry 查無 case：{case_id}",
            category="configuration",
            reason_code="invalid_case_config",
        )
    ctx.case_dir = ctx.report_dir / case_id
    t0 = time.monotonic()
    try:
        result = target.run(ctx)
    except Exception as exc:
        result = CaseResult(
            "FAIL",
            reason=f"未捕捉例外：{exc!r}",
            category="test",
            reason_code="uncaught_exception",
        )
    result.duration_s = time.monotonic() - t0
    return result


def recover_boards(ctx: Any, boards: list[str], *, ready_timeout_s: float = 60.0) -> list[str]:
    """case 間恢復：依板卡狀態選語意正確動詞；回未恢復清單。"""
    ensure_realhw_importable()
    from realhw.harness import recovery_command

    not_ready = [b for b in boards if ctx.sw.session(b).get("state") != "READY"]
    if not not_ready:
        return []
    for board in not_ready:
        verb = recovery_command(ctx.sw.session(board).get("state"))
        ctx.sw.run(*verb, "--selector", board)
    time.sleep(5)
    return [b for b in boards if not ctx.sw.wait_state(b, "READY", timeout_s=ready_timeout_s)]


def sweep_tmux(prefix: str) -> list[str]:
    """掃掉殘留 tmux session（收尾）；缺少 tmux 或命令失敗時靜默結束。"""
    import shutil
    import subprocess

    killed: list[str] = []
    if shutil.which("tmux") is None:
        return killed

    try:
        cp = subprocess.run(["tmux", "ls", "-F", "#{session_name}"], capture_output=True, text=True)
    except (OSError, subprocess.SubprocessError):
        return killed
    for name in (cp.stdout or "").splitlines():
        name = name.strip()
        if name.startswith(f"{prefix}-"):
            try:
                subprocess.run(["tmux", "kill-session", "-t", name], capture_output=True, text=True)
            except (OSError, subprocess.SubprocessError):
                continue
            killed.append(name)
    return killed


__all__ = [
    "DestructiveLockedError",
    "REPO_ROOT",
    "build_case_dicts",
    "build_ctx",
    "case_to_dict",
    "failure_payload",
    "failure_spec",
    "filter_for_run",
    "load_registry",
    "load_testbed",
    "make_skip_result",
    "partition_for_run",
    "recover_boards",
    "result_to_dict",
    "run_case_blackbox",
    "runtime_skip",
    "sweep_tmux",
]
