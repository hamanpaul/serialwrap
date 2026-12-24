"""L3 ``python -m realhw`` suite adapter（Task 5B-3，design-5b3-t16a §3.1、§3.3）。

流程（全部在本側 ``run_side`` 的共用 deadline 內）：
1. 本側要交給引擎的案例清單集中成單一參數 ``engine_cases``，在任何檢查之前決定（處置表設計 DP-10）：
   沒有凍結處置表時為 ``m.case_ids`` 中屬於 realhw 的子集；有處置表時再與 ``execution_plan`` 的 ``run_ids``
   取交集，本側不跑的案寫 NA 紀錄。交集為空時到此為止：不做下列任何步驟；
2. L23-2 執行前檢查、L3-1 tier 檢查、L3-4 config 檢查、L3-2 選案核對、T6-2 RS-2 資源標記格式
   （任何外部命令之前）；
3. L3-3 監管檢查：``supervision-mode`` 必須是 ``on-demand``，且 systemd（Linux）或排程工作（Windows）
   明確不存在；任何一項不成立或無法確認 → ``HARNESS_FAILURE_RETENTION_UNVERIFIED``；
4. 寫 ``inst.root/realhw-config.json``（覆寫 ``serialwrap_exe`` 與 ``endpoint``），以 tier 或單一 ``--only``
   執行一次 realhw，報告直接寫到 ``report_dir/realhw``（L3-4、L3-5）；不呼叫 observer、winexcl、gate；
5. 由報告建身分列並判定狀態（L23-4、L23-5、L23-8、L23-10）。

逐案執行（擁有者 2026-12-19 裁決 (a)）：處置表把本 runner 分到的案拿掉一部分、且剩下的集合不等於 tier 選案時，
依 tier 選案順序對剩下的案逐一 ``--only <id>``（不用 ``--skip``、不改 realhw）。監管檢查與寫 config 只做一次，
整段共用 suite 期限；各案原始報告在 ``report_dir/realhw/cases/<id>/``，``report_dir/realhw/report.json`` 是由
它們合成的檔（``merged`` 記各原始報告的 SHA256）。每次呼叫各一筆身分列。

D8 (b)：rm-topo 案例以 ``SERIALWRAP_CLI_BUNDLE_DIR`` 讓容器掛載本側 bundle 的 CLI；rm-live 的容器端仍用
容器內建的 ``serialwrap``（SPEC-GAP，記在 ``realhw-run.json``）。
"""

from __future__ import annotations

import csv
import datetime
import hashlib
import importlib
import importlib.util
import io
import itertools
import json
import re
import sys
import time
from collections.abc import Mapping, Sequence
from dataclasses import dataclass
from pathlib import Path
from typing import Any, Callable

from tools.stage3 import proc
from tools.stage3.safe_text import exception_label, token_label
from . import SuiteRun
from . import l23_common as common


RUNNER = "realhw"
LAYER = "l3"
REPORT_SUBDIR = "realhw"
CASES_SUBDIR = "cases"
MERGED_SCHEMA = "stage3-l3-merged.v1"
RUN_RECORD = "realhw-run.json"
RETENTION_CODE = "HARNESS_FAILURE_RETENTION_UNVERIFIED"
CLI_BUNDLE_ENV = "SERIALWRAP_CLI_BUNDLE_DIR"
# C10：本側 manifest 宣告的 daemon 實作（A 側為 python、B 側為 rust），供 rm-topo 五支核對容器內受測身分。
DAEMON_IMPLEMENTATION_ENV = "SW_STAGE3_DAEMON_IMPLEMENTATION"
# RS-2：本側的隨機標記（16 個小寫十六進位字元）；realhw 的 remote 案用它命名與清掃容器、網路。
RESOURCE_TAG_ENV = "SW_STAGE3_RESOURCE_TAG"
_RESOURCE_TAG_RE = re.compile(r"[0-9a-f]{16}")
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
    """L3-4：boards 與 DUT 相等、``uart_kind`` 存在時必須是 native、bench lock 非空。

    UB-4（T6-2 L2／L3 接線設計 §2.9）：``win_serialwrap_exe`` 必須明寫空字串。有值時 realhw 的熱插拔案會去
    release Windows 端 serialwrap 持有的裝置。
    """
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
    if document.get("win_serialwrap_exe") != "":
        notes.append("realhw config win_serialwrap_exe is not empty")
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


@dataclass(frozen=True)
class StaticPlan:
    """靜態檢查通過後的執行方式：凍結模板、tier、單案時的 ``--only`` 與逐案執行的順序。"""

    document: dict[str, Any]
    tiers: list[str]
    only: str | None
    order: tuple[str, ...] | None  # 逐案執行的順序；None 表示單次呼叫


def static_plan(m: Any, case_ids: Sequence[str], engine_cases: Sequence[str], notes: list[str]) -> StaticPlan | None:
    """不需要外部命令、不寫檔的檢查與選案；任一不成立回 None 並記 note。"""
    frozen = getattr(m.suite, "realhw_config_template", None)
    document = common.precheck(m, layer=LAYER, frozen=frozen, label="realhw config template", parse=_parse_json,
                               kind="JSON object", notes=notes)
    if document is None:
        return None

    # L3-1：tier 檢查。
    tiers = _tiers(m.suite.tier)
    if tiers is None:
        notes.append("unknown realhw tier")
        return None
    if "longrun" in tiers:
        notes.append("longrun tier not supported (OD-113)")
        return None
    if any(tier not in KNOWN_TIERS for tier in tiers):
        notes.append("unknown realhw tier")
        return None

    if not _config_checks(m, document, notes):
        return None

    # L3-2：選案必須與凍結集合精確相等；只有一案時改用 --only（該案仍須在 tier 的選案內）。
    try:
        tier_cases = frozen_selection(Path(m.repo_root), tiers)
    except Exception as exc:
        notes.append(f"frozen realhw selection failed: {exception_label(exc)}")
        return None
    only: str | None = None
    order: tuple[str, ...] | None = None  # 逐案執行的順序；None 表示單次呼叫
    reduced = len(engine_cases) < len(case_ids)  # 處置表拿掉了本 runner 分到的案（含登記在其他地點者）
    if reduced and set(engine_cases) != set(tier_cases):
        # 逐案 --only：每一案都要在 tier 的凍結選案內，順序取選案順序。
        order = tuple(case_id for case_id in tier_cases if case_id in engine_cases)
        matches = len(order) == len(engine_cases)
    elif len(engine_cases) == 1:
        only = engine_cases[0]
        matches = only in tier_cases
    else:
        matches = set(tier_cases) == set(engine_cases) and len(tier_cases) == len(engine_cases)
    if not matches:
        notes.append("realhw tier selection differs from the frozen case set")
        return None
    return StaticPlan(document, tiers, only, order)


def static_checks(m: Any, case_ids: Sequence[str], engine_cases: Sequence[str],
                  notes: list[str]) -> dict[str, Any] | None:
    """同 L2 的介面：全部成立才回傳凍結模板。執行器在取得 bench 鎖之前先查一次（T6-2 L2／L3 接線設計 GT-2）。"""
    plan = static_plan(m, case_ids, engine_cases, notes)
    return None if plan is None else plan.document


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


# systemctl 判讀表：只有這些回應算「unit 不存在且未執行」，兩個查詢必須同時成立。unit 不存在由
# ``is-enabled``（rc 4、``not-found``）證明；``is-active`` 只證明沒在跑，文字必須是 ``inactive``。systemd 255
# 對不存在的 unit 回 rc 4（本機實測），原本要求的 rc 3 一併保留；其他 rc 仍拒跑（T6-2 L2／L3 接線設計 EN-1）。
_SYSTEMD_ABSENT = {"is-enabled": ((4,), "not-found"), "is-active": ((3, 4), "inactive")}


def _systemd_absent(answer: Mapping[str, Any], verb: str) -> bool:
    expected_rcs, expected_text = _SYSTEMD_ABSENT[verb]
    return (answer.get("error") is None and not answer.get("timed_out")
            and answer.get("rc") in expected_rcs and _first_line(answer.get("stdout", "")) == expected_text)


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


def _declared_daemon_implementation(side: Any) -> str | None:
    """C10：取本側 manifest 宣告的 daemon 實作（``python``／``rust``）；缺值回 None。"""
    doc = getattr(side, "manifest_doc", None)
    if not isinstance(doc, Mapping):
        return None
    components = doc.get("components")
    daemon = components.get("daemon") if isinstance(components, Mapping) else None
    impl = daemon.get("implementation") if isinstance(daemon, Mapping) else None
    return impl.strip() if isinstance(impl, str) and impl.strip() else None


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
    if not case_ids:
        return SuiteRun("INFRA_ERROR", None, report_dir, identity, ("no realhw cases to run",))
    # 本側要交給引擎的案例清單（單一參數）：依凍結處置表決定，早於任何檢查、寫檔與外部命令（DP-10）。
    selection = common.select_cases(m, side, case_ids, runner=RUNNER, report_dir=report_dir, notes=notes)
    if selection is None:
        return SuiteRun("INFRA_ERROR", None, report_dir, identity, tuple(dict.fromkeys(notes)))
    engine_cases = selection.engine_cases

    def finish(status: str, rc: int | None) -> SuiteRun:
        return SuiteRun(selection.status(status), rc, report_dir, identity, tuple(dict.fromkeys(notes)))

    if not engine_cases:
        # 處置表規定本側一案都不跑：只寫 NA 紀錄，比照 L1.5 adapter「只有 NA」的結果。
        return finish("PASS", None)

    plan = static_plan(m, case_ids, engine_cases, notes)
    if plan is None:
        return finish("INFRA_ERROR", None)
    document, tiers, only, order = plan.document, plan.tiers, plan.only, plan.order

    context = common.context_path(m)
    if context is None:
        notes.append(f"run context unavailable (cases: {common.ids_label(engine_cases)})")
        return finish("INFRA_ERROR", None)

    # RS-2：格式不符是 harness 設定錯誤。交給引擎的話 remote 案會回 FAIL，本側就被記成產品 FAIL。
    tag = inst.env.get(RESOURCE_TAG_ENV)
    if tag is not None and not _RESOURCE_TAG_RE.fullmatch(tag):
        notes.append("resource tag is invalid")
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

        base_argv = [sys.executable, "-m", "realhw", "--config", str(config_path)]
        child_env = dict(inst.env)
        child_env[common.CONTEXT_ENV] = str(context)
        bundle_dir = _cli_bundle_dir(side)
        if bundle_dir is not None:
            child_env[CLI_BUNDLE_ENV] = bundle_dir
        else:
            child_env.pop(CLI_BUNDLE_ENV, None)
        declared_impl = _declared_daemon_implementation(side)
        if declared_impl is not None:
            child_env[DAEMON_IMPLEMENTATION_ENV] = declared_impl
        else:
            child_env.pop(DAEMON_IMPLEMENTATION_ENV, None)
        record.update({
            "engine": sys.executable,
            "cwd": str(Path(m.repo_root)),
            "env_keys": sorted(child_env),
            "config": str(config_path),
            "cli_bundle_dir": bundle_dir,
            # D8 (b)：rm-live 的容器端 CLI 仍是容器內建的 serialwrap，不是本側 bundle（SPEC-GAP）。
            "rm_live_container_cli": "container-builtin (SPEC-GAP, D8 (b))",
        })

        if order is not None:
            return _run_cases(m, side, report_dir, order, base_argv, child_env, run=run, clock=clock,
                              started_at=started_at, identity=identity, notes=notes, record=record)

        target = report_dir / REPORT_SUBDIR
        argv = [*base_argv, *(["--only", only] if only is not None else ["--tier", m.suite.tier]),
                "--report-dir", str(target)]
        record["argv"] = list(argv)
        left = common.remaining_s(m, started_at, clock)
        if not left > 0:
            for case_id in engine_cases:
                common.note_case(notes, case_id, common.TIMEOUT_NOTE)
            return "INFRA_ERROR", None
        launched, rc, timed_out = _invoke(run, argv, child_env, left, Path(m.repo_root), record, notes)
        if not launched:
            return "INFRA_ERROR", None
        status = _judge(m, side, common.read_report(target / "report.json"), engine_cases, rc, timed_out, identity,
                        notes, report_path=f"{REPORT_SUBDIR}/report.json")
        return status, rc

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


def _invoke(
    run: Callable[..., Any],
    argv: list[str],
    env: Mapping[str, str],
    timeout: float,
    cwd: Path,
    entry: dict[str, Any],
    notes: list[str],
) -> tuple[bool, int | None, bool]:
    """執行一次 realhw，把起訖時間、rc 與逾時寫進 ``entry``；回傳（已啟動, rc, 逾時）。"""
    entry["started_at_utc"] = _utc_now()
    try:
        result = run(argv, env=env, timeout=timeout, cwd=cwd, bytes_output=True,
                     **proc.engine_run_options(env))
    except Exception as exc:
        entry["finished_at_utc"] = _utc_now()
        notes.append(f"realhw launch failed: {exception_label(exc)}")
        return False, None, False
    entry["finished_at_utc"] = _utc_now()
    rc = result.rc if isinstance(result.rc, int) and not isinstance(result.rc, bool) else None
    entry["rc"] = rc
    entry["timed_out"] = bool(result.timed_out)
    return True, rc, bool(result.timed_out)


def _case_report(path: Path) -> tuple[bytes, dict[str, Any] | None]:
    """逐案原始報告只讀一次位元組：算 SHA 與解析用同一份。讀不到時回（空位元組, None）。"""
    try:
        data = path.read_bytes()
    except OSError:
        return b"", None
    return data, common.parse_report(data)


def _empty_or_reported_row(side: Any, report: Mapping[str, Any] | None, case_id: str) -> dict[str, Any]:
    """判讀沒有建出身分列時補一筆（每次呼叫各一筆）：有報告取其量測，否則全缺值，身分核對必然不過。"""
    try:
        return common.identity_row(side, report or {}, runner=RUNNER, case_ids=(case_id,))
    except Exception:
        return common.identity_row(side, {}, runner=RUNNER, case_ids=(case_id,))


def _add_case_notes(notes: list[str], case_id: str, case_notes: Sequence[str]) -> None:
    """單次判讀的受控字串多半不含案例 id：加上該案前綴；已帶前綴者與層級性的 safety note 原樣併入。"""
    prefix = f"{token_label(case_id)}: "
    for note in case_notes:
        if note.startswith(prefix) or note == common.safety_note(LAYER):
            notes.append(note)
        else:
            common.note_case(notes, case_id, note)


def _run_cases(
    m: Any,
    side: Any,
    report_dir: Path,
    order: Sequence[str],
    base_argv: Sequence[str],
    env: Mapping[str, str],
    *,
    run: Callable[..., Any],
    clock: Callable[[], float],
    started_at: float,
    identity: dict[str, Any],
    notes: list[str],
    record: dict[str, Any],
) -> tuple[str, int | None]:
    """依 tier 順序逐案 ``--only``，回傳（本側 status, 彙總 rc）。

    共用 suite 期限：每一案開始前重算剩餘時間，用完就停止。任一案啟動失敗、逾時、preflight 拒跑或報告不可核對
    只讓本側 INFRA，其餘案照常執行；任一案有可核對的 FAIL（含逾時前已寫出的報告，R9）時本側為 FAIL。彙總 rc：
    任一次呼叫沒有 rc 時為 None，否則取最大值。
    """
    runs: list[dict[str, Any]] = []
    record["runs"] = runs
    outcomes: list[str] = []
    safety_flags: list[bool] = []
    versions: list[str | None] = []
    merged_cases: list[dict[str, str]] = []
    collected: list[tuple[str, list[Mapping[str, Any]]]] = []
    for index, case_id in enumerate(order):
        left = common.remaining_s(m, started_at, clock)
        if not left > 0:
            for skipped in order[index:]:
                common.note_case(notes, skipped, common.TIMEOUT_NOTE)
            outcomes.append("INFRA_ERROR")
            break
        relative = f"{CASES_SUBDIR}/{case_id}"
        target = report_dir / REPORT_SUBDIR / CASES_SUBDIR / case_id
        argv = [*base_argv, "--only", case_id, "--report-dir", str(target)]
        entry: dict[str, Any] = {"case_id": case_id, "argv": list(argv), "rc": None}
        runs.append(entry)
        scratch = common.base_identity(m)  # 判讀會覆寫身分欄位：每案另存，再累加
        case_notes: list[str] = []
        status = "INFRA_ERROR"
        data, report = b"", None
        timed_out = False
        try:
            launched, rc, timed_out = _invoke(run, argv, dict(env), left, Path(m.repo_root), entry, case_notes)
            if launched:
                data, report = _case_report(target / "report.json")  # 逾時也讀：是否採用由 _judge 決定
                status = _judge(m, side, report, (case_id,), rc, timed_out, scratch, case_notes,
                                report_path=f"{REPORT_SUBDIR}/{relative}/report.json")
        except Exception as exc:  # noqa: BLE001 — 單案的非預期例外不得讓其他案不跑、或讓已取得的 FAIL 遺失
            case_notes.append(f"realhw case failed: {exception_label(exc)}")
            status = "INFRA_ERROR"
            # 判讀沒做完的案視為不可核對：不採身分量測、不併入合成檔。
            scratch, report = common.base_identity(m), None
        _add_case_notes(notes, case_id, case_notes)
        outcomes.append(status)
        safety_flags.append(scratch["safety_checked"])
        for row in scratch["runs"] or [_empty_or_reported_row(side, report, case_id)]:
            identity["runs"].append(row)
            identity["deployed_content"].append(row["deployed_content"])
            identity["stage3_context"].append(row["stage3_context"])
        if report is None:
            continue
        versions.append(common.daemon_status_version(report))
        rows = common.report_results(report)
        if rows is None:
            continue
        if timed_out:
            # R9：逾時那次只有可核對的 FAIL 能併入；同一份報告的非 FAIL 列不得當成有效結果。
            if status != "FAIL":
                continue
            rows = [row for row in rows if row.get("verdict") == "FAIL"]
        merged_cases.append({"case_id": case_id, "report": f"{relative}/report.json",
                             "report_sha256": hashlib.sha256(data).hexdigest()})
        collected.append((case_id, rows))

    rcs = [entry["rc"] for entry in runs]
    rc_total = None if not rcs or any(value is None for value in rcs) else max(rcs)
    record["rc"] = rc_total
    identity["safety_checked"] = bool(safety_flags) and all(safety_flags)
    identity["daemon_status_version"] = versions[0] if len(set(versions)) == 1 else None
    if "FAIL" in outcomes:
        status = "FAIL"
    else:
        status = "PASS" if set(outcomes) == {"PASS"} else "INFRA_ERROR"
    if runs:
        # 受測案自己的報告沒有自己那一列時（拒跑、缺報告、逾時而非 FAIL），別案報告裡同 id 的列不得拿來補它；
        # 其餘列原樣串接，重複與本側不跑的案的列照留，供比較端看見。
        own = {case_id for case_id, rows in collected if any(row["id"] == case_id for row in rows)}
        merged_results = [row for case_id, rows in collected for row in rows
                          if row["id"] == case_id or row["id"] not in order or row["id"] in own]
        document = {"merged": {"schema": MERGED_SCHEMA, "cases": merged_cases}, "results": merged_results}
        try:
            common.write_json(report_dir / REPORT_SUBDIR / "report.json", document)
            identity["report_path"] = f"{REPORT_SUBDIR}/report.json"
        except Exception as exc:  # noqa: BLE001 — 寫不出合成檔不得讓已取得的 FAIL 遺失
            notes.append(f"realhw merged report write failed: {exception_label(exc)}")
            status = "FAIL" if status == "FAIL" else "INFRA_ERROR"
    return status, rc_total


def _judge(
    m: Any,
    side: Any,
    report: Mapping[str, Any] | None,
    engine_cases: Sequence[str],
    rc: int | None,
    timed_out: bool,
    identity: dict[str, Any],
    notes: list[str],
    *,
    report_path: str,
) -> str:
    """L23-8：rc 0／1 為正常範圍，rc 2 為 preflight 拒跑；rc 與報告的 FAIL 必須一致。

    逾時判定與報告核對分開（R9）：逾時那次的 rc 不核對，現存報告照常核對，只有可核對的 FAIL 有效。
    """
    if timed_out:
        for case_id in engine_cases:
            common.note_case(notes, case_id, common.TIMEOUT_NOTE)
        if report is None:
            return "INFRA_ERROR"
        return common.judge_timed_out_report(
            m, side, report, layer=LAYER, runner=RUNNER, report_path=report_path,
            engine_cases=engine_cases, identity=identity, notes=notes,
        )
    if rc == 2:
        notes.append("realhw preflight refused")
        return "INFRA_ERROR"
    if report is None:
        notes.append("realhw report.json missing or invalid")
        if rc is not None:
            notes.append(f"realhw rc={rc}")
        return "INFRA_ERROR"
    verifiable, failed = common.judge_report(
        m, side, report, layer=LAYER, runner=RUNNER, report_path=report_path,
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
