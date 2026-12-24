"""Case 模型、registry 與過濾、duration 解析、報告產生。純邏輯（可單測）。"""
from __future__ import annotations

import dataclasses
import hashlib
import json
import os
import re
import sys
import time
from pathlib import Path
from typing import Any, Callable


class UnknownCaseError(Exception):
    pass


@dataclasses.dataclass
class CaseResult:
    verdict: str  # PASS | FAIL | SKIP
    reason: str = ""
    evidence: dict[str, str] = dataclasses.field(default_factory=dict)
    duration_s: float = 0.0
    category: str = ""
    reason_code: str = ""


@dataclasses.dataclass(frozen=True)
class Case:
    id: str
    tier: str  # p0 | p1 | remote | longrun
    title: str
    run: Callable[[Any], CaseResult]
    destructive: bool = False
    requires: tuple[str, ...] = ()
    hints: tuple[str, ...] = ()


REGISTRY: list[Case] = []


def register(case: Case) -> Case:
    if any(c.id == case.id for c in REGISTRY):
        raise ValueError(f"duplicate case id: {case.id}")
    REGISTRY.append(case)
    return case


def select_cases(registry: list[Case], *, tiers: list[str], only: str | None, skip: list[str]) -> list[Case]:
    if only is not None:
        hit = [c for c in registry if c.id == only]
        if not hit:
            raise UnknownCaseError(only)
        return hit
    unknown = [s for s in skip if not any(c.id == s for c in registry)]
    if unknown:
        raise UnknownCaseError(",".join(unknown))
    return [c for c in registry if c.tier in tiers and c.id not in skip]


_DUR = re.compile(r"^(\d+)([hms])$")
_CFG_DEFAULTS: dict[str, Any] = {
    "win_serialwrap_exe": "",
    "serialwrap_exe": "",
    "bench_lock_path": "",
    "human_frontend": "auto",
    "cross_os_probe_argv": [],
    "tmux_prefix": "realhw",
}


def parse_duration(text: str) -> int:
    m = _DUR.match(text.strip())
    if not m:
        raise ValueError(f"duration 格式須為 <N>h/<N>m/<N>s：{text!r}")
    n, unit = int(m.group(1)), m.group(2)
    return n * {"h": 3600, "m": 60, "s": 1}[unit]


def load_cfg(config_path: Path | None = None, *,
             injected: dict[str, Any] | None = None) -> dict[str, Any]:
    """realhw 組態單一入口：讀 config.json 或使用注入 dict。"""
    if injected is not None:
        cfg: dict[str, Any] = dict(injected)
    else:
        path = config_path or Path(__file__).parent / "config.json"
        cfg = json.loads(path.read_text(encoding="utf-8"))
    for key, val in _CFG_DEFAULTS.items():
        cfg.setdefault(key, val)
    return cfg


def _subject_line(subject: Any) -> list[str]:
    """C8：受測 daemon 的實作、版本、程式碼指紋；沒有量測時不輸出。"""
    if not isinstance(subject, dict):
        return []
    reason = f"；實作無法判定：{subject['reason']}" if subject.get("reason") else ""
    return [f"- 受測 daemon：{subject.get('implementation')} {subject.get('version')}"
            f"（程式碼指紋 {subject.get('code_fingerprint')}{reason}）"]


def render_report_md(meta: dict[str, Any], results: list[tuple[str, CaseResult]],
                     hints: dict[str, tuple[str, ...]]) -> str:
    counts = {"PASS": 0, "FAIL": 0, "SKIP": 0}
    for _, r in results:
        counts[r.verdict] = counts.get(r.verdict, 0) + 1
    lines = [
        "# realhw 實機穩定性報告",
        "",
        f"- 版本：{meta.get('version')}（git {meta.get('git')}）",
        *_subject_line(meta.get("subject")),
        f"- tiers：{meta.get('tiers')}；開始：{meta.get('started_at')}",
        f"- 結果：PASS: {counts['PASS']}／FAIL: {counts['FAIL']}／SKIP: {counts['SKIP']}",
        "",
        "| case | verdict | 分類 | 時間(s) | 說明 |",
        "|---|---|---|---|---|",
    ]
    for cid, r in results:
        cat = r.category or "-"
        if r.reason_code:
            cat = f"{cat}/{r.reason_code}"
        lines.append(f"| {cid} | {r.verdict} | {cat} | {r.duration_s:.1f} | {r.reason} |")
    fails = [(cid, r) for cid, r in results if r.verdict == "FAIL"]
    if fails:
        lines += ["", "## 失敗案例"]
        for cid, r in fails:
            lines += ["", f"### {cid}", f"- 原因：{r.reason}"]
            if r.category or r.reason_code:
                lines.append(f"- 分類：{r.category or '(空＝Inconclusive)'}／{r.reason_code or '-'}")
            for h in hints.get(cid, ()):
                lines.append(f"- 提示：{h}")
            for k, v in r.evidence.items():
                lines.append(f"- evidence：[{k}]({v})")
    return "\n".join(lines) + "\n"


def write_reports(report_dir: Path, meta: dict[str, Any], results: list[tuple[str, CaseResult]],
                  hints: dict[str, tuple[str, ...]]) -> None:
    report_dir.mkdir(parents=True, exist_ok=True)
    payload = {"meta": meta, "results": [
        {"id": cid, "verdict": r.verdict, "reason": r.reason,
         "category": r.category, "reason_code": r.reason_code,
         "duration_s": r.duration_s, "evidence": r.evidence} for cid, r in results]}
    (report_dir / "report.json").write_text(
        json.dumps(payload, ensure_ascii=False, indent=1), encoding="utf-8")
    (report_dir / "report.md").write_text(render_report_md(meta, results, hints), encoding="utf-8")


@dataclasses.dataclass
class Ctx:
    cfg: dict
    report_dir: Path
    case_dir: Path
    sw: Any
    tmux: Any
    usbipd: Any
    systemd: Any
    win: Any = None
    human: Callable[[str, str], Any] | None = None

    def note(self, name: str, content: str) -> str:
        """寫 evidence 檔，回傳相對路徑（進 CaseResult.evidence）。"""
        self.case_dir.mkdir(parents=True, exist_ok=True)
        p = self.case_dir / name
        p.write_text(content, encoding="utf-8")
        return str(p.relative_to(self.report_dir))


# C5：bench 本身缺的條件（不是工具或版本缺項）。鍵為能力名稱，值為三個入口共用的說明。
UNSUPPORTED_CAPS = {"second_board": "環境不支援：需要兩塊板"}


def capability_note(req: str) -> str:
    """能力缺項的說明；bench 不支援的條件用專屬文字。"""
    return UNSUPPORTED_CAPS.get(req, f"能力缺項：{req}")


def recovery_command(state: str | None) -> tuple[str, ...]:
    """依 session 狀態選語意正確的恢復動詞（對齊 CLI help，勿一律 device attach）：

    - ``RELEASED``：已交接給外部工具→``device attach`` 收回（外部仍持有時回 DEVICE_STILL_HELD）。
    - ``DETACHED``：無 bridge→``session attach`` 建立 bridge。
    - 其餘不健康（``ATTACHED``/``ATTACHING``/``RECOVERING``…非 READY）：``session recover``
      重建 bridge（TARGET_UNRESPONSIVE 用 recover，非 device attach）。

    純函式、無副作用，供 :func:`run_cases` 的 case 間恢復與單測使用。
    """
    if state == "RELEASED":
        return ("device", "attach")
    if state == "DETACHED":
        return ("session", "attach")
    return ("session", "recover")


def run_cases(cases: list[Case], ctx: Ctx, *, boards: list[str],
              missing_caps: dict[str, str] | None = None) -> list[tuple[str, CaseResult]]:
    results: list[tuple[str, CaseResult]] = []
    broken_by: str | None = None
    caps_missing = missing_caps or {}
    for case in cases:
        ctx.case_dir = ctx.report_dir / case.id
        if broken_by and ("two_boards" in case.requires or case.destructive):
            results.append((case.id, CaseResult(
                "SKIP", reason=f"前置不滿足（{broken_by} 後板卡未恢復）",
                category="environment", reason_code=f"broken_by:{broken_by}")))
            continue
        lacking = [req for req in case.requires if req in caps_missing]
        if lacking:
            unsupported = [capability_note(r) for r in lacking if r in UNSUPPORTED_CAPS]
            results.append((case.id, CaseResult(
                "SKIP",
                reason="；".join(unsupported)
                or f"能力缺項（family-gate）：{','.join(caps_missing[r] for r in lacking)}",
                category="environment", reason_code=caps_missing[lacking[0]])))
            continue
        t0 = time.monotonic()
        try:
            r = case.run(ctx)
        except Exception as exc:  # case 內未捕捉例外＝FAIL，不中止套件
            r = CaseResult("FAIL", reason=f"未捕捉例外：{exc!r}",
                           category="", reason_code="uncaught_exception")
        r.duration_s = time.monotonic() - t0
        results.append((case.id, r))
        # case 間恢復檢查：兩板 READY 才續跑依賴板卡的 case。依各板當前狀態選語意正確的
        # 恢復動詞（RELEASED→device attach 收回；DETACHED→session attach；其餘不健康→
        # session recover），而非一律 device attach（後者會強搶已正式交接出去的裝置）。
        not_ready = [b for b in boards if ctx.sw.session(b).get("state") != "READY"]
        if not_ready:
            for b in not_ready:
                verb = recovery_command(ctx.sw.session(b).get("state"))
                ctx.sw.run(*verb, "--selector", b)
            time.sleep(5)
            not_ready = [b for b in boards if not ctx.sw.wait_state(b, "READY", timeout_s=60)]
        if not_ready and broken_by is None:
            broken_by = case.id
    return results


# ---------------------------------------------------------------- Stage 3 產生端共用輔助（5B-3 P-1、P-4、P-6）

STAGE3_CONTEXT_ENV = "SW_STAGE3_RUN_CONTEXT"
# P-6（擁有者 12-19 裁決 D7 (a)）：L2／L3 的安全違規來源尚未補上，產生端只誠實標記「未檢查」。
SAFETY_NOT_CHECKED: dict[str, Any] = {"checked": False, "source": None}


class Stage3ContextError(Exception):
    """``SW_STAGE3_RUN_CONTEXT`` 指向的凍結 context 不可用；``args[0]`` 只含例外型別名（不含訊息與路徑）。"""


def load_stage3_context(environ: Any = None) -> dict[str, Any] | None:
    """P-1：設了 ``SW_STAGE3_RUN_CONTEXT`` 就以 ``tools.stage3.candidate_context`` 驗證七欄位。

    未設（或為空字串）回 None，行為與既往相同；成功回 ``{"sha256", "context"}``；
    不可讀或格式不符丟 ``Stage3ContextError(<型別名>)``，在 except 區塊外丟出，不串接原例外。
    """
    env = os.environ if environ is None else environ
    raw_path = env.get(STAGE3_CONTEXT_ENV)
    if not raw_path:
        return None
    try:
        raw = Path(raw_path).read_bytes()
        # realhw 以 ``python -m realhw`` 或經 regression plugin 載入，repo 根不一定在 sys.path。
        repo_root = str(Path(__file__).resolve().parent.parent)
        if repo_root not in sys.path:
            sys.path.insert(0, repo_root)
        from tools.stage3.candidate_context import load_run_context_bytes

        context = dict(load_run_context_bytes(raw))
    except Exception as exc:
        error = type(exc).__name__
    else:
        return {"sha256": hashlib.sha256(raw).hexdigest(), "context": context}
    raise Stage3ContextError(error)


def declared_daemon_argv(cli_exe: Any) -> list[str] | None:
    """P-4：回傳 ``[<install_dir>/<components.daemon.launcher.path>]``；manifest 未宣告 launcher 或該檔不存在時回 None。

    launcher 路徑取 CLI 所屬安裝的 release manifest；雜湊是否屬於宣告的 daemon component 由
    ``deployed_content.measure`` 自行核對。回 None 時呼叫端照既往不傳 ``daemon_argv``。
    """
    from . import deployed_content

    try:
        install = deployed_content.install_dir(Path(os.fspath(cli_exe)))
        if install is None:
            return None
        manifest = json.loads((install / "release-manifest.json").read_text(encoding="utf-8"))
        launcher = manifest["components"]["daemon"]["launcher"]["path"]
        if not isinstance(launcher, str) or not launcher:
            return None
        path = install / launcher
        return [str(path)] if path.is_file() else None
    except (OSError, ValueError, KeyError, TypeError):
        return None


def measure_deployed(cli_exe: Any) -> dict[str, Any]:
    """P-4：以同一個解析後的 CLI 量測部署內容；有宣告 launcher 時補傳 ``daemon_argv``，否則照既往呼叫。"""
    from . import deployed_content

    daemon_argv = declared_daemon_argv(cli_exe)
    if daemon_argv is None:
        return deployed_content.measure(cli_exe)
    return deployed_content.measure(cli_exe, daemon_argv=daemon_argv)


def status_pid(status: Any) -> int | None:
    """``daemon status`` 回應中大於 0 的 int pid（bool 不算）；沒有時回 None。"""
    pid = status.get("pid") if isinstance(status, dict) else None
    if isinstance(pid, int) and not isinstance(pid, bool) and pid > 0:
        return pid
    return None


def end_live_daemon(sw: Any, install: Path | None) -> dict[str, Any]:
    """P-4：終點 live 量測；pid 取當下的 ``daemon status``。取不到 pid 時記 ``error: "image_unavailable"``。"""
    from . import deployed_content

    try:
        pid = status_pid(sw.run("daemon", "status"))
    except Exception:
        pid = None
    if pid is None:
        return {"pid": None, "image_path": None, "image_sha256": None, "argv": None,
                "in_install": False, "error": "image_unavailable"}
    return deployed_content.live_daemon(pid, install)
