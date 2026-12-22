"""L3 ``python -m realhw`` suite adapter（Task 5B-3，design-5b3-t16a §3.1、§3.3）。

流程（全部在本側 ``run_side`` 的共用 deadline 內）：
1. 本側要交給引擎的案例清單集中成單一參數 ``engine_cases``，在任何檢查之前決定（處置表設計 §6.2；
   目前等於 ``m.case_ids`` 中屬於 realhw 的子集，D-PR1b 改為 ``execution_plan`` 的結果）；
2. L23-2 執行前檢查、L3-1 tier 檢查、L3-4 config 檢查、L3-2 選案與凍結集合精確相等（任何外部命令之前）；
3. L3-3 監管檢查：``supervision-mode`` 必須是 ``on-demand``，且 systemd（Linux）或排程工作（Windows）
   明確不存在；任何一項不成立或無法確認 → ``HARNESS_FAILURE_RETENTION_UNVERIFIED``；
4. 寫 ``inst.root/realhw-config.json``（覆寫 ``serialwrap_exe`` 與 ``endpoint``），以 tier 或單一 ``--only``
   執行一次 realhw，報告直接寫到 ``report_dir/realhw``（L3-4、L3-5）；不呼叫 observer、winexcl、gate；
5. 由報告建身分列並判定狀態（L23-4、L23-5、L23-8、L23-10）。

D8 (b)：rm-topo 案例以 ``SERIALWRAP_CLI_BUNDLE_DIR`` 讓容器掛載本側 bundle 的 CLI；rm-live 的容器端仍用
容器內建的 ``serialwrap``（SPEC-GAP，記在 ``realhw-run.json``）。
"""

from __future__ import annotations

import csv
import datetime
import importlib
import importlib.util
import io
import itertools
import json
import sys
import time
from collections.abc import Mapping, Sequence
from pathlib import Path
from typing import Any, Callable

from tools.stage3.safe_text import exception_label
from . import SuiteRun
from . import l23_common as common


RUNNER = "realhw"
LAYER = "l3"
REPORT_SUBDIR = "realhw"
RUN_RECORD = "realhw-run.json"
RETENTION_CODE = "HARNESS_FAILURE_RETENTION_UNVERIFIED"
CLI_BUNDLE_ENV = "SERIALWRAP_CLI_BUNDLE_DIR"
KNOWN_TIERS = frozenset({"p0", "p1", "remote"})
SERVICE_UNIT = "serialwrap.service"
TASK_NAME = "serialwrap"
_PROBE_TIMEOUT_S = 30.0
_SEQUENCE = itertools.count()


def _parse_json(data: bytes) -> Any:
    return json.loads(data.decode("utf-8"))


def _tiers(value: Any) -> list[str] | None:
    if not isinstance(value, str):
        return None
    tiers = [item.strip() for item in value.split(",") if item.strip()]
    return tiers or None


def _config_checks(m: Any, document: Mapping[str, Any], notes: list[str]) -> bool:
    """L3-4：boards 與 DUT 相等、``uart_kind`` 存在時必須是 native、bench lock 非空。"""
    ok = True
    if common.board_coms(document) != set(m.dut.boards):
        notes.append("realhw config boards differ from dut boards")
        ok = False
    if "uart_kind" in document and document.get("uart_kind") != "native":
        notes.append("realhw config uart_kind is not native")
        ok = False
    if not common.bench_lock_configured(document):
        notes.append("bench lock path not configured")
        ok = False
    return ok


def frozen_selection(repo_root: Path, tiers: Sequence[str]) -> list[str]:
    """L3-2：在本行程內以私有套件名載入凍結的 ``realhw``，回傳該 tier 會選到的 id（registry 順序）。

    只 import ``harness`` 與 ``cases``（不執行任何案例、不啟動程序）；載入期間不寫 bytecode，
    結束後移除私有套件，避免與執行中 checkout 的 ``realhw`` 混用。
    """
    package_dir = Path(repo_root) / "realhw"
    name = f"_sw_stage3_frozen_realhw_{next(_SEQUENCE)}"
    spec = importlib.util.spec_from_file_location(name, package_dir / "__init__.py",
                                                  submodule_search_locations=[str(package_dir)])
    if spec is None or spec.loader is None:
        raise ImportError("frozen realhw package is unavailable")
    previous = sys.dont_write_bytecode
    sys.dont_write_bytecode = True
    try:
        module = importlib.util.module_from_spec(spec)
        sys.modules[name] = module
        spec.loader.exec_module(module)
        importlib.import_module(f"{name}.cases")
        harness = importlib.import_module(f"{name}.harness")
        selected = harness.select_cases(harness.REGISTRY, tiers=list(tiers), only=None, skip=[])
        return [case.id for case in selected]
    finally:
        sys.dont_write_bytecode = previous
        for key in [key for key in sys.modules if key == name or key.startswith(name + ".")]:
            sys.modules.pop(key, None)


def _text(value: Any) -> str:
    if isinstance(value, bytes):
        return value.decode("utf-8", errors="replace")
    return value if isinstance(value, str) else ""


def _probe(run: Callable[..., Any], argv: list[str], env: Mapping[str, str], timeout: float) -> dict[str, Any]:
    """執行一個監管探測命令；例外與逾時都回 ``ok`` 之外的結果（由呼叫端判為無法確認）。"""
    try:
        result = run(argv, env=dict(env), timeout=timeout)
    except Exception as exc:
        return {"argv": list(argv), "rc": None, "stdout": "", "timed_out": False, "error": exception_label(exc)}
    rc = result.rc if isinstance(result.rc, int) and not isinstance(result.rc, bool) else None
    return {"argv": list(argv), "rc": rc, "stdout": _text(result.stdout), "timed_out": bool(result.timed_out),
            "error": None}


def _first_line(text: str) -> str:
    return text.strip().splitlines()[0].strip() if text.strip() else ""


# systemctl 判讀表（推論，HW-02 實機確認）：只有這兩種回應算「unit 不存在且未執行」。
_SYSTEMD_ABSENT = {"is-enabled": (4, "not-found"), "is-active": (3, "inactive")}


def _systemd_absent(answer: Mapping[str, Any], verb: str) -> bool:
    expected_rc, expected_text = _SYSTEMD_ABSENT[verb]
    return (answer.get("error") is None and not answer.get("timed_out")
            and answer.get("rc") == expected_rc and _first_line(answer.get("stdout", "")) == expected_text)


def _task_present(stdout: str) -> bool | None:
    """解析 ``schtasks /Query /FO CSV /NH``；名稱為 ``serialwrap`` 或以 ``\\serialwrap`` 開頭即存在。"""
    try:
        rows = list(csv.reader(io.StringIO(stdout)))
    except csv.Error:
        return None
    for row in rows:
        if not row:
            continue
        name = row[0].strip().casefold()
        if name == TASK_NAME or name.startswith("\\" + TASK_NAME):
            return True
    return False


class _DeadlineExhausted(Exception):
    """監管探測期間共用 suite 期限已用完（或時鐘無效）：不再啟動任何外部查詢。"""


def _supervision_checks(
    m: Any,
    side: Any,
    inst: Any,
    run: Callable[..., Any],
    remaining: Callable[[], float],
    record: dict[str, Any],
) -> str | None:
    """L3-3：回傳 None 表示明確沒有監管；否則回傳原因代號（不執行 realhw）。

    每次探測前以 ``remaining`` 重算共用 suite 期限的剩餘時間，timeout 取 ``min(30, 剩餘)``；用完時丟
    ``_DeadlineExhausted``，已完成的探測仍留在 ``record``。
    """
    probes: list[dict[str, Any]] = []
    record["supervision_probes"] = probes
    reasons: list[str] = []

    def probe(argv: list[str]) -> dict[str, Any]:
        left = remaining()
        if not left > 0:
            raise _DeadlineExhausted
        return _probe(run, argv, inst.env, min(_PROBE_TIMEOUT_S, left))

    mode = probe([str(side.cli_exe), "supervision-mode"])
    probes.append({"argv": mode["argv"], "rc": mode["rc"], "timed_out": mode["timed_out"],
                   "answer": _first_line(mode["stdout"])[:64], "error": mode["error"]})
    if (mode["error"] is not None or mode["timed_out"] or mode["rc"] != 0
            or mode["stdout"].rstrip("\r\n") != "on-demand"):
        reasons.append("supervision-mode is not on-demand")

    if m.platform == "windows":
        tasks = probe(["schtasks", "/Query", "/FO", "CSV", "/NH"])
        present = (_task_present(tasks["stdout"])
                   if tasks["error"] is None and not tasks["timed_out"] and tasks["rc"] == 0 else None)
        probes.append({"argv": tasks["argv"], "rc": tasks["rc"], "timed_out": tasks["timed_out"],
                       "task_present": present, "error": tasks["error"]})
        if present is None:
            reasons.append("scheduled task query unverifiable")
        elif present:
            reasons.append("scheduled task present")
    else:
        for scope in ("user", "system"):
            for verb in ("is-enabled", "is-active"):
                argv = ["systemctl", *(["--user"] if scope == "user" else []), verb, SERVICE_UNIT]
                answer = probe(argv)
                absent = _systemd_absent(answer, verb)
                probes.append({"argv": answer["argv"], "rc": answer["rc"], "timed_out": answer["timed_out"],
                               "answer": _first_line(answer["stdout"])[:64], "absent": absent,
                               "error": answer["error"]})
                if not absent:
                    reasons.append(f"systemd {scope} unit present or unverifiable")
    if not reasons:
        return None
    return "; ".join(dict.fromkeys(reasons))


def _cli_bundle_dir(side: Any) -> str | None:
    """D8 (b)：容器掛載點為 ``<dir>/bin/serialwrap``，只有本側 CLI 恰好在這個位置時才指定。"""
    cli = Path(side.cli_exe)
    if cli.name != "serialwrap" or cli.parent.name != "bin":
        return None
    root = cli.parent.parent
    return str(root) if root / "bin" / cli.name == cli else None


def _utc_now() -> str:
    return datetime.datetime.now(datetime.timezone.utc).isoformat()


def run(
    m: Any,
    side: Any,
    inst: Any,
    *,
    run: Callable[..., Any],
    spawn: Callable[..., Any],
    now: Callable[[], str],
    probe: Any,
    case_ids: Sequence[str],
    not_before: int | None = None,
    clock: Callable[[], float] = time.monotonic,
    started_at: float,
) -> SuiteRun:
    """執行本側 realhw 子集；``case_ids`` 是 ``run_side`` 依凍結 cases.yaml 分到 realhw 的案例。"""
    del spawn, probe, not_before  # 非長跑：不啟動 observer／winexcl／gate，也不做行程掃描（L3-5）
    report_dir = Path(inst.report_dir).resolve()
    notes: list[str] = []
    identity = common.base_identity(m)
    # 本側要交給引擎的案例清單（單一參數；D-PR1b 改為 execution_plan 的結果）。
    engine_cases: tuple[str, ...] = tuple(case_ids)

    def finish(status: str, rc: int | None) -> SuiteRun:
        return SuiteRun(status, rc, report_dir, identity, tuple(dict.fromkeys(notes)))

    if not engine_cases:
        notes.append("no realhw cases to run")
        return finish("INFRA_ERROR", None)

    frozen = getattr(m.suite, "realhw_config_template", None)
    document = common.precheck(m, layer=LAYER, frozen=frozen, label="realhw config template", parse=_parse_json,
                               kind="JSON object", notes=notes)
    if document is None:
        return finish("INFRA_ERROR", None)

    # L3-1：tier 檢查。
    tiers = _tiers(m.suite.tier)
    if tiers is None:
        notes.append("unknown realhw tier")
        return finish("INFRA_ERROR", None)
    if "longrun" in tiers:
        notes.append("longrun tier not supported (OD-113)")
        return finish("INFRA_ERROR", None)
    if any(tier not in KNOWN_TIERS for tier in tiers):
        notes.append("unknown realhw tier")
        return finish("INFRA_ERROR", None)

    if not _config_checks(m, document, notes):
        return finish("INFRA_ERROR", None)

    # L3-2：選案必須與凍結集合精確相等；只有一案時改用 --only（該案仍須在 tier 的選案內）。
    try:
        selection = frozen_selection(Path(m.repo_root), tiers)
    except Exception as exc:
        notes.append(f"frozen realhw selection failed: {exception_label(exc)}")
        return finish("INFRA_ERROR", None)
    if len(engine_cases) == 1:
        only: str | None = engine_cases[0]
        matches = only in selection
    else:
        only = None
        matches = set(selection) == set(engine_cases) and len(selection) == len(engine_cases)
    if not matches:
        notes.append("realhw tier selection differs from the frozen case set")
        return finish("INFRA_ERROR", None)

    context = common.context_path(m)
    if context is None:
        notes.append(f"run context unavailable (cases: {common.ids_label(engine_cases)})")
        return finish("INFRA_ERROR", None)

    remaining = common.remaining_s(m, started_at, clock)
    if not remaining > 0:
        for case_id in engine_cases:
            common.note_case(notes, case_id, common.TIMEOUT_NOTE)
        return finish("INFRA_ERROR", None)

    record: dict[str, Any] = {"runner": RUNNER, "tiers": tiers, "only": only}

    def execute() -> tuple[str, int | None]:
        """監管檢查、寫 config、執行 realhw 並判定；只回傳 (status, rc)，紀錄由外層寫完後才建立結果。"""
        try:
            reason = _supervision_checks(
                m, side, inst, run, lambda: common.remaining_s(m, started_at, clock), record)
        except _DeadlineExhausted:
            for case_id in engine_cases:
                common.note_case(notes, case_id, common.TIMEOUT_NOTE)
            return "INFRA_ERROR", None
        if reason is not None:
            notes.append(f"{RETENTION_CODE}: registered supervisor present or unverifiable ({reason})")
            return "INFRA_ERROR", None
        identity["supervisor_absent"] = True

        # L3-4：realhw config 只覆寫 serialwrap_exe 與 endpoint（P-5 的新鍵）。
        config_path = Path(inst.root) / "realhw-config.json"
        written = dict(document)
        written["serialwrap_exe"] = str(side.cli_exe)
        written["endpoint"] = m.endpoint
        try:
            common.write_json(config_path, written)
        except OSError as exc:
            notes.append(f"realhw config write failed: {exception_label(exc)}")
            return "INFRA_ERROR", None

        target = report_dir / REPORT_SUBDIR
        argv = [sys.executable, "-m", "realhw", "--config", str(config_path)]
        argv.extend(["--only", only] if only is not None else ["--tier", m.suite.tier])
        argv.extend(["--report-dir", str(target)])
        child_env = dict(inst.env)
        child_env[common.CONTEXT_ENV] = str(context)
        bundle_dir = _cli_bundle_dir(side)
        if bundle_dir is not None:
            child_env[CLI_BUNDLE_ENV] = bundle_dir
        else:
            child_env.pop(CLI_BUNDLE_ENV, None)
        record.update({
            "engine": sys.executable,
            "argv": list(argv),
            "cwd": str(Path(m.repo_root)),
            "env_keys": sorted(child_env),
            "config": str(config_path),
            "cli_bundle_dir": bundle_dir,
            # D8 (b)：rm-live 的容器端 CLI 仍是容器內建的 serialwrap，不是本側 bundle（SPEC-GAP）。
            "rm_live_container_cli": "container-builtin (SPEC-GAP, D8 (b))",
        })

        left = common.remaining_s(m, started_at, clock)
        if not left > 0:
            for case_id in engine_cases:
                common.note_case(notes, case_id, common.TIMEOUT_NOTE)
            return "INFRA_ERROR", None
        record["started_at_utc"] = _utc_now()
        try:
            result = run(argv, env=child_env, timeout=left, cwd=Path(m.repo_root), bytes_output=True)
        except Exception as exc:
            record["finished_at_utc"] = _utc_now()
            notes.append(f"realhw launch failed: {exception_label(exc)}")
            return "INFRA_ERROR", None
        record["finished_at_utc"] = _utc_now()
        rc = result.rc if isinstance(result.rc, int) and not isinstance(result.rc, bool) else None
        record["rc"] = rc
        record["timed_out"] = bool(result.timed_out)
        return _judge(m, side, target, engine_cases, rc, bool(result.timed_out), identity, notes), rc

    # 審查 STAGE3-2f0bf34-2：所有路徑都先寫 realhw-run.json 再建立最終結果；寫入失敗時保留 note，
    # 非 FAIL 改為 INFRA_ERROR、FAIL 保持 FAIL（與 L2 相同）。execute() 拋出的例外照常交給 run_side。
    status = "INFRA_ERROR"
    rc: int | None = None
    try:
        status, rc = execute()
    finally:
        try:
            common.write_json(report_dir / RUN_RECORD, record)
        except OSError as exc:
            notes.append(f"{RUN_RECORD} write failed: {exception_label(exc)}")
            status = "FAIL" if status == "FAIL" else "INFRA_ERROR"
    return finish(status, rc)


def _judge(
    m: Any,
    side: Any,
    target: Path,
    engine_cases: Sequence[str],
    rc: int | None,
    timed_out: bool,
    identity: dict[str, Any],
    notes: list[str],
) -> str:
    """L23-8：rc 0／1 為正常範圍，rc 2 為 preflight 拒跑；rc 與報告的 FAIL 必須一致。"""
    if timed_out:
        for case_id in engine_cases:
            common.note_case(notes, case_id, common.TIMEOUT_NOTE)
        return "INFRA_ERROR"
    if rc == 2:
        notes.append("realhw preflight refused")
        return "INFRA_ERROR"
    report = common.read_report(target / "report.json")
    if report is None:
        notes.append("realhw report.json missing or invalid")
        if rc is not None:
            notes.append(f"realhw rc={rc}")
        return "INFRA_ERROR"
    verifiable, failed = common.judge_report(
        m, side, report, layer=LAYER, runner=RUNNER, report_path=f"{REPORT_SUBDIR}/report.json",
        engine_cases=engine_cases, identity=identity, notes=notes,
    )
    if rc not in (0, 1):
        notes.append(f"realhw rc={rc}")
        return "INFRA_ERROR"
    if not verifiable:
        return "INFRA_ERROR"
    if failed != (rc == 1):
        notes.append(f"realhw rc={rc} does not match the report verdicts")
        return "INFRA_ERROR"
    return "FAIL" if failed else "PASS"


__all__ = ["REPORT_SUBDIR", "RETENTION_CODE", "RUNNER", "RUN_RECORD", "frozen_selection", "run"]
