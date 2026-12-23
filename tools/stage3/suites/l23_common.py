"""L2／L3 suite adapter 共用的執行前檢查、身分列與狀態判定（Task 5B-3）。

規則代號依 design-5b3-t16a §3.1（L23-*）與處置表機制設計 r4 §6.2（L23-5 改寫）：
- L23-2：endpoint、凍結模板（只讀一次、核對 SHA、可解析）、``extra_args`` 的執行前檢查；
- L23-4：身分列只取產生端報告 ``meta`` 的量測，缺值留 None，不從 manifest 或模板回填；
- L23-5：每筆 live 量測都交給共用分類器 ``daemon_identity.classify``，全部一致才採用；
- L23-8：報告判讀（未要求的案例 → INFRA）；引擎逾時不代表沒有報告，現存報告照常核對，只有可核對的 FAIL 有效
  （``judge_timed_out_report``）；
- L23-10：``meta.safety`` 不是「已檢查且有來源」時記 ``<layer> safety not checked (s3:32)``。

依處置表選案（處置表設計 DP-6、DP-10、EL-6）：``select_cases`` 是兩個 adapter 共用的唯一入口，在任何檢查、
寫檔、外部命令之前呼叫；沒有凍結處置表時行為與 5B-3 相同。

回傳文字只含受控字串、型別名與經 ``token_label`` 處理的 id，不含例外訊息或路徑。
"""

from __future__ import annotations

import hashlib
import json
import math
import os
from collections.abc import Mapping, Sequence
from dataclasses import dataclass
from pathlib import Path
from typing import Any, Callable

from tools.stage3 import daemon_identity, disposition, release_check
from tools.stage3.ab_verdict import L2_VERDICTS
from tools.stage3.safe_text import exception_label, token_label
from . import _finite_clock_value, _suite_budget
from .l15_functest import _side_plan


CONTEXT_ENV = "SW_STAGE3_RUN_CONTEXT"
# EN-6、LK-3：引擎那一次呼叫的收尾寬限（秒）與 runner 傳入的 bench 鎖描述子（實例環境的 SW_STAGE3_BENCH_LOCK_FD）。
ENGINE_STOP_GRACE_S = 120
BENCH_LOCK_FD_ENV = "SW_STAGE3_BENCH_LOCK_FD"
_MAX_FD = 0x7FFFFFFF
TIMEOUT_NOTE = "case not run after suite timeout"
UNREQUESTED_NOTE = "report contains unrequested case"
VERDICT_NOTE = "report verdict is missing or unknown"
_IMPLEMENTATIONS = frozenset({"python", "rust"})


def engine_run_options(env: Mapping[str, str]) -> dict[str, Any]:
    """引擎（TestPilot、realhw）那一次 ``run`` 呼叫的選項：收尾寬限 120 秒，以及實例環境指定的 bench 鎖描述子。

    只有引擎呼叫使用；監管探測、git、docker 等探測命令一律不帶（不得把鎖外流給它們）。環境值不是十進位整數時
    不傳描述子：引擎會因繼承不到鎖而拒跑（LK-3、LK-4），不會退回自行取鎖。
    """
    options: dict[str, Any] = {"stop_grace_s": ENGINE_STOP_GRACE_S}
    raw = env.get(BENCH_LOCK_FD_ENV)
    if isinstance(raw, str) and raw.isascii() and raw.isdecimal() and int(raw) <= _MAX_FD:
        options["pass_fds"] = (int(raw),)
    return options


def note_case(notes: list[str], case_id: str, detail: str) -> None:
    notes.append(f"{token_label(case_id)}: {detail}")


def ids_label(case_ids: Sequence[str]) -> str:
    """回傳文字中的案例清單；每個 id 都過 ``token_label``（manifest 的 case id 是自由字串）。"""
    return ", ".join(token_label(value) for value in case_ids)


@dataclass(frozen=True)
class CaseSelection:
    """本側交給引擎的案（``engine_cases``，順序同本 runner 分到的案）；``na_failed`` 表示有 NA 紀錄沒寫成。"""

    engine_cases: tuple[str, ...]
    na_failed: bool = False

    def status(self, status: str) -> str:
        """NA 紀錄沒寫成時不得當成已寫：非 FAIL 一律 INFRA。"""
        return "INFRA_ERROR" if self.na_failed and status != "FAIL" else status


def _write_not_applicable(report_dir: Path, case_id: str, runner: str, code: str, disposition_sha256: str,
                          notes: list[str]) -> bool:
    """DP-6：run 目錄只寫 v2 NOT_APPLICABLE 紀錄這一個檔；目錄已存在或為連結、寫入失敗時記受控 note 回 False。"""
    run_path = report_dir / case_id / runner / "1"
    if (run_path.parent.parent.is_symlink() or run_path.parent.is_symlink()
            or os.path.lexists(run_path)):
        note_case(notes, case_id, "run directory already exists or is a link")
        return False
    record = disposition.na_record(case_id, runner=runner, disposition=code, disposition_sha256=disposition_sha256)
    data = (json.dumps(record, ensure_ascii=False, sort_keys=True, separators=(",", ":")) + "\n").encode("utf-8")
    try:
        run_path.mkdir(parents=True)
        with open(run_path / disposition.NA_RECORD_FILE, "xb") as handle:
            handle.write(data)
    except OSError as exc:
        note_case(notes, case_id, f"cannot write not-applicable record: {exception_label(exc)}")
        return False
    return True


def select_cases(
    m: Any,
    side: Any,
    case_ids: Sequence[str],
    *,
    runner: str,
    report_dir: Path,
    notes: list[str],
) -> CaseSelection | None:
    """DP-10：依凍結處置表決定本側交給引擎的案；不交給引擎的案寫 NA 紀錄。

    - 沒有凍結處置表：全部交給引擎（與 5B-3 相同）；
    - 有凍結處置表：``execution_plan`` 的 ``run_ids`` 與 ``case_ids`` 的交集；本側不跑的案寫 v2 NA 紀錄
      （``plan.na_rows`` 只在預設地點非空），登記在其他地點的案什麼都不做（EL-6）；
    - 處置無法確立（讀不到、SHA 不符、不合規），或某案沒有處置列：記 note 回 None，呼叫端判 INFRA，
      不得退回「沒有處置表」的行為。
    """
    plan = _side_plan(m, side)
    if plan is None:
        return CaseSelection(tuple(case_ids))
    if isinstance(plan, str):
        notes.append(f"{plan} ({ids_label(case_ids)})")
        return None
    known = {*plan.run_ids, *plan.na_rows, *plan.not_in_segment}
    undisposed = [case_id for case_id in case_ids if case_id not in known]
    if undisposed:
        notes.append(f"case has no disposition row: {ids_label(undisposed)}")
        return None
    written = [
        _write_not_applicable(report_dir, case_id, runner, plan.na_rows[case_id], plan.disposition_sha256, notes)
        for case_id in case_ids if case_id in plan.na_rows
    ]
    run_ids = set(plan.run_ids)
    return CaseSelection(tuple(case_id for case_id in case_ids if case_id in run_ids), na_failed=not all(written))


def file_sha256(path: Path) -> str | None:
    try:
        return hashlib.sha256(Path(path).read_bytes()).hexdigest()
    except OSError:
        return None


def precheck(
    m: Any,
    *,
    layer: str,
    frozen: Any,
    label: str,
    parse: Callable[[bytes], Any],
    kind: str,
    notes: list[str],
) -> dict[str, Any] | None:
    """L23-2：依序檢查 endpoint、模板 SHA、模板可解析、``extra_args`` 為空；任一不成立回 None 並記 note。

    模板只讀一次：核對 SHA 與解析用的是同一份位元組，避免「核對後被換掉」。
    """
    if not release_check._valid_endpoint(getattr(m, "endpoint", None)):
        notes.append(f"{layer} explicit endpoint is missing or invalid")
        return None
    if frozen is None:
        notes.append(f"{layer} {label} is not configured")
        return None
    try:
        data = (Path(m.repo_root) / Path(frozen.path)).read_bytes()
    except (OSError, TypeError, ValueError) as exc:
        notes.append(f"{layer} {label} unreadable: {exception_label(exc)}")
        return None
    if hashlib.sha256(data).hexdigest() != frozen.sha256:
        notes.append(f"{layer} {label} sha256 differs from the frozen value")
        return None
    try:
        document = parse(data)
    except Exception:
        document = None
    if not isinstance(document, dict):
        notes.append(f"{layer} {label} is not a {kind}")
        return None
    extra_args = getattr(m.suite, "extra_args", ())
    if not isinstance(extra_args, (list, tuple)) or len(extra_args) != 0:
        notes.append(f"{layer} extra_args are not supported")
        return None
    return document


def board_coms(document: Mapping[str, Any]) -> set[str] | None:
    """模板 ``boards[*].com`` 的集合；形狀不合或 com 重複時回 None（視為與 DUT 不符）。"""
    boards = document.get("boards")
    if not isinstance(boards, list):
        return None
    coms: list[str] = []
    for board in boards:
        if not isinstance(board, Mapping):
            return None
        com = board.get("com")
        if not isinstance(com, str) or not com:
            return None
        coms.append(com)
    if len(set(coms)) != len(coms):
        return None
    return set(coms)


def bench_lock_configured(document: Mapping[str, Any]) -> bool:
    value = document.get("bench_lock_path")
    return isinstance(value, str) and bool(value.strip())


def remaining_s(m: Any, started_at: Any, clock: Callable[[], float]) -> float:
    """共用 deadline（``started_at + suite.timeout_s``）在此刻的剩餘秒數；時鐘或預算無效時回 NaN。"""
    budget = _suite_budget(getattr(getattr(m, "suite", None), "timeout_s", None))
    start = _finite_clock_value(started_at)
    try:
        now = _finite_clock_value(clock())
    except Exception:
        now = None
    if budget is None or start is None or now is None:
        return math.nan
    value = start + budget - now
    return value if math.isfinite(value) else math.nan


def context_path(m: Any) -> Path | None:
    context = getattr(m, "candidate_context", None)
    if context is None or getattr(m, "candidate_context_doc", None) is None:
        return None
    return (Path(m.repo_root) / Path(context.path)).resolve()


def write_json(path: Path, value: Mapping[str, Any]) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(json.dumps(value, ensure_ascii=False, sort_keys=True, indent=2) + "\n", encoding="utf-8")


def parse_report(data: bytes) -> dict[str, Any] | None:
    try:
        value = json.loads(data.decode("utf-8"))
    except (UnicodeError, ValueError, RecursionError):
        return None
    return value if isinstance(value, dict) else None


def read_report(path: Path) -> dict[str, Any] | None:
    try:
        data = Path(path).read_bytes()
    except OSError:
        return None
    return parse_report(data)


def report_results(report: Mapping[str, Any]) -> list[Mapping[str, Any]] | None:
    """回傳報告的結果列；``results`` 不是物件串列或任一列缺字串 id 時回 None。"""
    results = report.get("results")
    if not isinstance(results, list):
        return None
    rows: list[Mapping[str, Any]] = []
    for row in results:
        if not isinstance(row, Mapping) or not isinstance(row.get("id"), str) or not row.get("id"):
            return None
        rows.append(row)
    return rows


def classify_live(side: Any, deployed: Any) -> str | None:
    """L23-5（§6.2）：每筆 live 量測都交給共用分類器；全部得到同一個實作才採用，否則 None。

    不先篩 ``error``／``in_install``（分類器依 reason 順序自己判）；沒有量測時不呼叫分類器。
    bundle 根取起點量測實際解析到的安裝目錄（``deployed_content.start.install_dir``），與 live 量測的
    ``in_install`` 同一個基準；部署樹是否等於本側 bundle 由 ``deployed tree mismatch`` 另外核對。
    """
    if not isinstance(deployed, Mapping):
        return None
    live = deployed.get("daemon_live")
    if not isinstance(live, list) or not live:
        return None
    start = deployed.get("start")
    install = start.get("install_dir") if isinstance(start, Mapping) else None
    root = install if isinstance(install, str) and install else None
    results = [daemon_identity.classify(record, side.manifest_doc, root) for record in live]
    implementations = {result[0] if isinstance(result, tuple) and result else None for result in results}
    if len(implementations) != 1:
        return None
    value = next(iter(implementations))
    return value if value in _IMPLEMENTATIONS else None


def safety_checked(meta: Mapping[str, Any]) -> bool:
    """L23-10：只有 ``meta.safety`` 為「已檢查（checked is True）且有來源」的形狀才算已檢查。"""
    safety = meta.get("safety")
    if not isinstance(safety, Mapping) or safety.get("checked") is not True:
        return False
    source = safety.get("source")
    if isinstance(source, str):
        return bool(source.strip())
    return isinstance(source, (Mapping, list)) and bool(source)


def safety_note(layer: str) -> str:
    return f"{layer} safety not checked (s3:32)"


def identity_row(
    side: Any,
    report: Mapping[str, Any],
    *,
    runner: str,
    case_ids: Sequence[str],
) -> dict[str, Any]:
    """L23-4：由報告 ``meta`` 建一筆身分列；缺值留 None，絕不從 manifest 或模板回填。"""
    meta = report.get("meta")
    if not isinstance(meta, Mapping):
        meta = {}
    deployed = meta.get("deployed_content")
    start = deployed.get("start") if isinstance(deployed, Mapping) else None
    if not isinstance(start, Mapping):
        start = {}
    cli_identity = meta.get("cli_identity")
    measured_cli = start.get("cli_sha256")
    identity_cli = cli_identity.get("sha256") if isinstance(cli_identity, Mapping) else None
    cli_sha = measured_cli if isinstance(measured_cli, str) and measured_cli == identity_cli else None
    daemon_sha = start.get("daemon_sha256")
    release_sha = start.get("release_manifest_sha256")
    return {
        "runner": runner,
        "run_index": "0",
        "case_ids": list(case_ids),
        "artifacts": {
            "cli": {"sha256": cli_sha},
            "daemon": {
                "implementation": classify_live(side, deployed),
                "sha256": daemon_sha if isinstance(daemon_sha, str) else None,
            },
            "release_manifest_sha256": release_sha if isinstance(release_sha, str) else None,
        },
        "cli_identity": cli_identity,
        "stage3_context": meta.get("stage3_context"),
        "deployed_content": deployed,
    }


def daemon_status_version(report: Mapping[str, Any]) -> str | None:
    meta = report.get("meta")
    daemon = meta.get("daemon_identity") if isinstance(meta, Mapping) else None
    version = daemon.get("version") if isinstance(daemon, Mapping) else None
    return version if isinstance(version, str) and version else None


def base_identity(m: Any) -> dict[str, Any]:
    return {
        "runs": [],
        "deployed_content": [],
        "stage3_context": [],
        "daemon_status_version": None,
        "report_path": None,
        "explicit_endpoint": m.endpoint if release_check._valid_endpoint(getattr(m, "endpoint", None)) else None,
        "safety_checked": False,
    }


def judge_report(
    m: Any,
    side: Any,
    report: Mapping[str, Any],
    *,
    layer: str,
    runner: str,
    report_path: str,
    engine_cases: Sequence[str],
    identity: dict[str, Any],
    notes: list[str],
) -> tuple[bool, bool]:
    """判讀已複製的報告並填入身分；回傳（報告可核對、含 FAIL）。

    可核對的條件：結果列形狀合法、沒有未要求的案例 id（L23-8）、verdict 都在 ``L2_VERDICTS`` 內（有 FAIL 時
    仍判 FAIL）。缺少要求的 id 交給 T7 完整性檢查。
    """
    rows = report_results(report)
    if rows is None:
        notes.append(f"{runner} report results are invalid")
        return False, False
    requested = set(engine_cases)
    extra = [row["id"] for row in rows if row["id"] not in requested]
    row = identity_row(side, report, runner=runner, case_ids=engine_cases)
    identity["runs"] = [row]
    identity["deployed_content"] = [row["deployed_content"]]
    identity["stage3_context"] = [row["stage3_context"]]
    identity["daemon_status_version"] = daemon_status_version(report)
    identity["report_path"] = report_path
    meta = report.get("meta")
    checked = safety_checked(meta) if isinstance(meta, Mapping) else False
    identity["safety_checked"] = checked
    if not checked:
        notes.append(safety_note(layer))
    if extra:
        notes.append(f"{UNREQUESTED_NOTE}: {ids_label(tuple(dict.fromkeys(extra)))}")
        return False, False
    failed = any(row.get("verdict") == "FAIL" for row in rows)
    malformed = [
        row["id"] for row in rows
        if not isinstance(row.get("verdict"), str) or row["verdict"] not in L2_VERDICTS
    ]
    if malformed:
        notes.append(f"{VERDICT_NOTE}: {ids_label(tuple(dict.fromkeys(malformed)))}")
        # 證據不足不得當成 PASS；同一份報告裡已有的 FAIL 照常保留，不降成 INFRA。
        if not failed:
            return False, False
    return True, failed


def judge_timed_out_report(m: Any, side: Any, report: Mapping[str, Any], **kwargs: Any) -> str:
    """引擎逾時後的現存報告：照 ``judge_report`` 核對（參數相同），回傳本側 status。

    可核對且含 FAIL → ``FAIL``；其餘 → ``INFRA_ERROR``，且該報告不列為有效輸入（``report_path`` 清空）。
    身分欄位保留 ``judge_report`` 由報告 ``meta`` 取得的量測值。
    """
    verifiable, failed = judge_report(m, side, report, **kwargs)
    if verifiable and failed:
        return "FAIL"
    kwargs["identity"]["report_path"] = None
    return "INFRA_ERROR"


__all__ = [
    "CONTEXT_ENV",
    "CaseSelection",
    "TIMEOUT_NOTE",
    "UNREQUESTED_NOTE",
    "VERDICT_NOTE",
    "base_identity",
    "bench_lock_configured",
    "board_coms",
    "classify_live",
    "context_path",
    "file_sha256",
    "identity_row",
    "ids_label",
    "judge_report",
    "judge_timed_out_report",
    "note_case",
    "parse_report",
    "precheck",
    "read_report",
    "remaining_s",
    "report_results",
    "safety_checked",
    "safety_note",
    "select_cases",
    "write_json",
]
