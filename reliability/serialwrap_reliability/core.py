"""serialwrap_reliability 核心邏輯——不 import testpilot 的薄 adapter。"""
from __future__ import annotations

import dataclasses
import os
import re
import subprocess
import sys
import threading
import time
from pathlib import Path
from typing import Any, Callable


def resolve_repo_root(core_file: Path) -> Path:
    """由模組檔位置推回 repo root；僅支援 editable 安裝。"""
    root = Path(core_file).resolve().parents[2]
    if not (root / "realhw" / "harness.py").is_file():
        raise RuntimeError(
            f"serialwrap_reliability.core 僅支援 editable 安裝；"
            f"REPO_ROOT={root} 下找不到 realhw/harness.py。"
            "請從 repo root 執行 pip install -e reliability/"
        )
    return root


REPO_ROOT: Path = resolve_repo_root(Path(__file__))


def ensure_realhw_importable() -> Path:
    """把 repo root 冪等插入 ``sys.path``，讓 ``import realhw`` 可用。"""
    root = str(REPO_ROOT)
    if root not in sys.path:
        sys.path.insert(0, root)
    return REPO_ROOT


def load_registry() -> list[Any]:
    """載入 realhw registry，回傳淺拷貝。

    首次呼叫會 import ``realhw.cases`` 觸發所有 case 的 ``register()``，
    將結果寫入 ``harness.REGISTRY``；此副作用是 process-wide 且不可逆。
    後續呼叫只讀取既有 registry，不重複註冊。
    """
    ensure_realhw_importable()
    import realhw.cases  # noqa: F401
    from realhw import harness

    return list(harness.REGISTRY)


def synth_longrun_steps(duration_s: int, interval_s: int) -> list[dict[str, Any]]:
    """duration/interval → N 個 checkpoint step（最少 1）。"""
    n = max(1, int(duration_s) // max(1, int(interval_s)))
    return [
        {"id": f"checkpoint-{i:03d}", "action": "longrun_checkpoint", "target": "bench"}
        for i in range(1, n + 1)
    ]


def case_to_dict(case: Any, cfg: dict[str, Any]) -> dict[str, Any]:
    """realhw Case → testpilot case dict 最小形狀。"""
    devices: dict[str, dict[str, str]] = {}
    for index, board in enumerate(cfg.get("boards", [])):
        com = board.get("com")
        if not com:
            raise ValueError(f"boards[{index}] 缺 'com' 欄位（board={board!r}）")
        if str(com) in devices:
            raise ValueError(f"boards[{index}] 的 com={com!r} 與前面的 board 重複，topology key 碰撞")
        devices[str(com)] = {
            "role": str(board.get("alias", "")),
            "serial": str(board.get("serial", "")),
            "busid": str(board.get("busid", "")),
            "platform": str(board.get("platform", "")),
        }
    if case.tier == "longrun":
        interval_s = int((cfg.get("longrun") or {}).get("snapshot_interval_s") or 300)
        steps = synth_longrun_steps(int(cfg.get("duration_s") or 0), interval_s)
    else:
        steps = [{"id": "exec", "action": "run_case", "target": "bench"}]
    return {
        "id": case.id,
        "name": case.title,
        "topology": {"devices": devices},
        "steps": steps,
        "pass_criteria": ["realhw_case_verdict"],
        "metadata": {
            "tier": case.tier,
            "destructive": bool(case.destructive),
            "requires": list(case.requires),
            "hints": list(case.hints),
        },
    }


def build_case_dicts(registry: list[Any], cfg: dict[str, Any]) -> list[dict[str, Any]]:
    """整個 registry → case dicts（維持註冊順序）。"""
    return [case_to_dict(case, cfg) for case in registry]


def filter_for_run(cases: list[dict[str, Any]], requested_ids: set[str]) -> list[dict[str, Any]]:
    """預設排除 destructive；顯式點名時允許。"""
    if requested_ids:
        return [case for case in cases if case["id"] in requested_ids]
    return [case for case in cases if not (case.get("metadata") or {}).get("destructive")]


def partition_for_run(
    cases: list[dict[str, Any]],
    requested_ids: set[str],
    *,
    missing_caps: dict[str, str] | None = None,
) -> tuple[list[dict[str, Any]], list[dict[str, Any]]]:
    """N2／N3：依點名、破壞性門檻與事先可判定能力缺項，把案例分拆為（要執行, 已排除）。

    - 預設執行（未帶 ``--case``）：破壞性案例歸 ``destructive_locked``（未執行：破壞性未解鎖）。
    - 顯式 ``--case`` 點名：reliability 允許執行破壞性案例；但事先可判定的缺能力仍歸 ``env_unsupported``
      （環境不支援：<能力>）。
    """
    ensure_realhw_importable()
    from realhw import harness

    caps = missing_caps or {}
    scope = [case for case in cases if case["id"] in requested_ids] if requested_ids else list(cases)
    selected: list[dict[str, Any]] = []
    excluded: list[dict[str, Any]] = []
    for case in scope:
        meta = case.get("metadata") or {}
        if not requested_ids and meta.get("destructive"):
            excluded.append({
                "id": str(case["id"]),
                "kind": "destructive_locked",
                "reason": "未執行：破壞性未解鎖",
                "reason_code": "destructive_gated",
            })
            continue
        chosen = harness.pick_missing_capability(meta.get("requires") or (), caps)
        if chosen is not None:
            excluded.append({
                "id": str(case["id"]),
                "kind": "env_unsupported",
                "reason": harness.env_unsupported_reason(chosen),
                "reason_code": str(caps[chosen]),
            })
            continue
        selected.append(case)
    return selected, excluded


def result_to_dict(result: Any) -> dict[str, Any]:
    """CaseResult → plain dict。"""
    return {
        "verdict": str(getattr(result, "verdict", "")),
        "reason": str(getattr(result, "reason", "") or ""),
        "category": str(getattr(result, "category", "") or ""),
        "reason_code": str(getattr(result, "reason_code", "") or ""),
        "evidence": dict(getattr(result, "evidence", {}) or {}),
        "duration_s": float(getattr(result, "duration_s", 0.0) or 0.0),
    }


def failure_payload(result_dict: dict[str, Any]) -> dict[str, Any] | None:
    """CaseResult dict → ``_last_failure`` payload。"""
    verdict = str(result_dict.get("verdict", ""))
    if verdict == "PASS":
        return None
    category = str(result_dict.get("category", "") or "")
    if verdict == "SKIP" and not category:
        category = "environment"
    evidence = result_dict.get("evidence") or {}
    return {
        "category": category,
        "reason_code": str(result_dict.get("reason_code", "") or ""),
        "comment": str(result_dict.get("reason", "") or f"realhw verdict={verdict}"),
        "evidence": [str(v) for v in evidence.values()],
        "metadata": {"realhw_verdict": verdict},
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
    """CaseResult dict → testpilot.api.fail() 參數 ``(result_type, comment, reason_code)``。

    PASS 回傳 None；SKIP 對應 ``FailEnv``；沒有 category 的 FAIL 明確對應 ``Inconclusive``，
    避免 testpilot-core 1.0 依階段歸類成 ``FailTest``。
    """
    verdict = str(result_dict.get("verdict", ""))
    if verdict == "PASS":
        return None
    reason_code = str(result_dict.get("reason_code", "") or "")
    comment = str(result_dict.get("reason", "") or f"realhw verdict={verdict}")
    category = str(result_dict.get("category", "") or "").strip().lower()
    if verdict == "SKIP":
        return (_CATEGORY_RESULT_TYPE.get(category, "FailEnv"), comment, reason_code)
    result_type = _CATEGORY_RESULT_TYPE.get(category, "Inconclusive")
    return (result_type, comment, reason_code)


def runtime_skip(
    case_meta: dict[str, Any], missing_caps: dict[str, str], broken_by: str | None
) -> tuple[str, str] | None:
    """執行期 SKIP 判定。"""
    requires = [str(req) for req in (case_meta.get("requires") or [])]
    if broken_by and ("two_boards" in requires or case_meta.get("destructive")):
        return (f"broken_by:{broken_by}", f"前置不滿足（{broken_by} 後板卡未恢復）")
    ensure_realhw_importable()
    from realhw.harness import capability_note, pick_missing_capability

    chosen = pick_missing_capability(requires, missing_caps)
    if chosen is not None:
        return (missing_caps[chosen], capability_note(chosen))
    return None


def make_skip_result(reason_code: str, comment: str) -> Any:
    """合成執行期 SKIP 的 CaseResult。"""
    ensure_realhw_importable()
    from realhw import harness

    return harness.CaseResult(
        "SKIP", reason=comment, category="environment", reason_code=reason_code
    )


def resolved_exe(cfg: dict[str, Any]) -> str:
    """本次執行使用的 serialwrap CLI；testbed 沒設 ``serialwrap_exe`` 時取 PATH 上的。"""
    ensure_realhw_importable()
    from realhw import preflight

    return preflight.resolve_serialwrap_exe(cfg)[0]


def inspect_subject(cfg: dict[str, Any], daemon_status: Any) -> tuple[dict[str, Any], list[str]]:
    """受測 daemon 的身分與拒跑理由（與 ``candidate_bundle`` 不同時才有理由）。"""
    ensure_realhw_importable()
    from realhw import subject

    identity, refusals, _live = subject.inspect(cfg, resolved_exe(cfg), daemon_status)
    return identity, refusals


def side_cli(exe: str, endpoint: str | None) -> Any:
    """受測 daemon 的 CLI；設了 ``endpoint`` 時每次呼叫都帶 ``--endpoint``，不會連到預設 socket。"""
    from realhw import drivers

    return drivers.SwCli(exe=exe, endpoint=endpoint) if endpoint else drivers.SwCli(exe=exe)


def win_cli(cfg: dict[str, Any]) -> Any:
    """Windows 端 CLI。設了 ``endpoint`` 時停用：它只會連 Windows 端的預設 daemon，那不是受測物。"""
    from realhw import drivers

    exe = "" if drivers.cfg_endpoint(cfg) else str(cfg.get("win_serialwrap_exe") or "")
    return drivers.WinSwCli(os.path.expanduser(exe))


def build_ctx(cfg: dict[str, Any], report_dir: Path) -> Any:
    """建 realhw Ctx。"""
    ensure_realhw_importable()
    from realhw import drivers, frontends, harness

    from realhw import preflight

    serialwrap_exe, _identity = preflight.resolve_serialwrap_exe(cfg)
    endpoint = drivers.cfg_endpoint(cfg)
    sw = side_cli(serialwrap_exe, endpoint)
    tmux = drivers.TmuxCtl(str(cfg.get("tmux_prefix") or "realhw"))
    human = frontends.make_frontend_factory(cfg, tmux=tmux, sw=sw)

    return harness.Ctx(
        cfg=cfg,
        report_dir=report_dir,
        case_dir=report_dir,
        sw=sw,
        tmux=tmux,
        usbipd=drivers.Usbipd(str(cfg.get("usbipd_exe") or "")),
        systemd=(drivers.EndpointDaemon(exe=serialwrap_exe, endpoint=endpoint) if endpoint
                 else drivers.Systemd()),
        win=win_cli(cfg),
        human=human,
    )


def run_case_blackbox(case_id: str, ctx: Any) -> Any:
    """black-box 呼叫 realhw ``case.run(ctx)``。"""
    ensure_realhw_importable()
    from realhw import harness

    target = next((case for case in harness.REGISTRY if case.id == case_id), None)
    if target is None:
        return harness.CaseResult(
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
        result = harness.CaseResult(
            "FAIL", reason=f"未捕捉例外：{exc!r}", reason_code="uncaught_exception"
        )
    result.duration_s = time.monotonic() - t0
    return result


def recover_boards(ctx: Any, boards: list[str], *, ready_timeout_s: float = 60.0) -> list[str]:
    """case 間恢復。"""
    ensure_realhw_importable()
    from realhw import harness

    not_ready = [board for board in boards if ctx.sw.session(board).get("state") != "READY"]
    if not not_ready:
        return []
    for board in not_ready:
        verb = harness.recovery_command(ctx.sw.session(board).get("state"))
        ctx.sw.run(*verb, "--selector", board)
    time.sleep(5)
    return [
        board
        for board in boards
        if not ctx.sw.wait_state(board, "READY", timeout_s=ready_timeout_s)
    ]


def sweep_tmux(prefix: str) -> list[str]:
    """掃掉 ``<prefix>-`` 開頭的殘留 tmux session；缺少 tmux 或命令失敗時靜默結束。"""
    killed: list[str] = []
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


def checkpoint_index(step_id: str, *, fallback: int) -> int:
    """``checkpoint-007`` → 7；解析不出退 fallback。"""
    match = re.search(r"(\d+)$", step_id.strip())
    return int(match.group(1)) if match else fallback


class LongrunRunner:
    """背景 thread 跑 realhw 長跑 case。"""

    def __init__(self, run_fn: Callable[[], Any], snapshots_path: Path, duration_s: int) -> None:
        self._run_fn = run_fn
        self._snapshots_path = Path(snapshots_path)
        self._duration_s = max(0, int(duration_s))
        self._result: Any = None
        self._thread: threading.Thread | None = None
        self._started_at = 0.0

    @classmethod
    def skipped(cls, result: Any) -> "LongrunRunner":
        runner = cls(lambda: result, Path("nonexistent-snapshots"), 0)
        runner._result = result
        return runner

    def start(self) -> None:
        if self._thread is not None or self._result is not None:
            return
        self._started_at = time.monotonic()

        def _run() -> None:
            self._result = self._run_fn()

        self._thread = threading.Thread(target=_run, name="reliability-longrun", daemon=True)
        self._thread.start()

    def wait_checkpoint(self, index: int, total: int) -> dict[str, Any]:
        """等到第 index/total 檢查點。"""
        total = max(1, total)
        if self._thread is not None:
            deadline = self._started_at + self._duration_s * (min(index, total) / total)
            while time.monotonic() < deadline and self._thread.is_alive():
                time.sleep(min(5.0, max(0.1, deadline - time.monotonic())))
            if index >= total:
                self._thread.join()
        seen = 0
        if self._snapshots_path.exists():
            text = self._snapshots_path.read_text(encoding="utf-8", errors="replace")
            seen = sum(1 for line in text.splitlines() if line.strip())
        finished = self._thread is None or not self._thread.is_alive()
        return {
            "checkpoint": index,
            "total": total,
            "snapshots_seen": seen,
            "finished": finished,
        }

    def result(self) -> Any:
        """取回結果；未完成時 join。"""
        if self._thread is not None:
            self._thread.join()
        return self._result


def run_preflight(cfg: dict[str, Any]) -> dict[str, Any]:
    """realhw preflight gate。"""
    ensure_realhw_importable()
    from realhw import drivers, frontends, preflight

    serialwrap_exe, _identity = preflight.resolve_serialwrap_exe(cfg)
    sw = side_cli(serialwrap_exe, drivers.cfg_endpoint(cfg))
    win = win_cli(cfg)
    lock_fd = preflight.acquire_benchlock(preflight.bench_lock_path(cfg))
    try:
        checks = preflight.collect(cfg, sw, REPO_ROOT, benchlock_ok=lock_fd is not None, win=win)
        cross_os_guard, cross_os_detail = preflight.cross_os_holder_check(
            cfg, [str(board.get("com") or "") for board in cfg.get("boards", [])]
        )
        if dataclasses.is_dataclass(checks):
            checks = dataclasses.replace(
                checks, cross_os_guard=cross_os_guard, cross_os_detail=cross_os_detail
            )
        elif isinstance(checks, dict):
            checks = dict(checks)
            checks["cross_os_guard"] = cross_os_guard
            checks["cross_os_detail"] = cross_os_detail
        ok, problems = preflight.evaluate(checks)
        cli_version = ""
        daemon_status: dict[str, Any] = {}
        missing_caps: dict[str, str] = {}
        deployed_version = ""
        if ok:
            try:
                cli_version = str(sw.run("--version").get("_raw", "")).strip()
                daemon_status = sw.run("daemon", "status")
            except (OSError, subprocess.SubprocessError) as exc:
                ok = False
                problems.append(f"#154 gate: version probe failed: {exc}")
            else:
                version_problem = preflight.version_gate(
                    cli_version, str(daemon_status.get("version") or "")
                )
                if version_problem:
                    ok = False
                    problems.append(version_problem)
            if ok:
                caps = preflight.collect_capabilities(sw)
                missing_caps = dict(preflight.missing_capabilities(caps))
                frontend_ok, _detail = frontends.frontend_capability(cfg)
                missing_caps.update(preflight.platform_missing_caps(
                    frontend_ok=frontend_ok, cfg=cfg
                ))
                deployed_version = cli_version or str(caps.deployed_version).strip()
        notes: list[str] = []
        if cross_os_guard in {"unknown", "unconfigured"}:
            notes.append(
                f"跨 OS bench 守衛 {cross_os_guard}：{cross_os_detail or '未設定 probe'}"
            )
        return {
            "ok": bool(ok),
            "problems": list(problems),
            "notes": notes,
            "missing_caps": missing_caps,
            "deployed_version": deployed_version,
            "daemon_pid": daemon_status.get("pid"),
            "daemon_status": daemon_status,
            "benchlock_fd": lock_fd,
            "cross_os_guard": cross_os_guard,
            "cross_os_detail": cross_os_detail,
        }
    except Exception:
        if lock_fd is not None:
            os.close(lock_fd)
        raise
