"""Stage 3 各案例 runner 的 suite adapter 共用介面。"""

from __future__ import annotations

import hashlib
import json
import math
import os
import re
import time
from collections import defaultdict
from collections.abc import Mapping, Sequence
from dataclasses import dataclass
from pathlib import Path
from typing import Any, Callable

import yaml

from tools.stage3 import daemon_identity, release_check
from tools.stage3.disposition import DEFAULT_LOCATION
from tools.stage3.safe_text import WITHHELD, exception_label, token_label


RUNNER_BY_SUITE: Mapping[str, str] = {
    "func-test": "bridge",
    "l15-scenario": "bridge",
    "contract-blackbox": "contract-blackbox",
    "windows-native": "windows-native",
    "rust-l1": "rust-l1",
    "regression": "regression",
    "realhw": "realhw",
}

REPORT_ENDPOINTS = "endpoints.json"
_SUPPORTED_RUNNERS = frozenset({"bridge", "contract-blackbox", "regression", "realhw"})
# 多 runner 的固定執行順序（U11）：與 T7B ``ab_diff._RUNNERS`` 一致，輸出可重現。
_RUNNER_ORDER = ("bridge", "contract-blackbox", "regression", "realhw")
# L23-1：每個 runner 只接受的層；不符時沿用 ``unsupported layer for <runner> runner``。
_RUNNER_LAYERS: Mapping[str, str] = {
    "bridge": "l1.5",
    "contract-blackbox": "l1.5",
    "regression": "l2",
    "realhw": "l3",
}
_ENDPOINT_KEYS = ("endpoints", "device_paths", "lock_paths")
# S-I（Stage 3 機制設計 r4 EL-5、EL-6）：執行包裝層寫的環境佐證檔，由 A/B 行程自己的環境變數指定。
EXECUTION_EVIDENCE_ENV = "SW_STAGE3_EXECUTION_EVIDENCE"
EXECUTION_EVIDENCE_SCHEMA = "stage3-execution-evidence.v1"
_ENVIRONMENT_IDS = ("image_id", "vm_id")
_ENVIRONMENT_ID_RE = re.compile(r"[A-Za-z0-9][A-Za-z0-9_.:@/+-]{0,255}")
_SHA256_RE = re.compile(r"[0-9a-f]{64}")
# EL-4（本機靜默窗）在本機執行，沒有映像或 VM；佐證是開始時的 CPU 數與 1 分鐘負載。
_QUIET_WINDOW_LOCATION = "EL-4"
_QUIET_WINDOW_KEYS = frozenset({"schema_version", "execution_location", "cpu_count", "loadavg_1m_start"})

# 身分違規的單案級前綴（s3.md 2026-12-22 登記規則）：固定前綴後接凍結集合內的案例。產生端與 ``partition_side_findings``
# 用同一組常數；L2／L3 沒有逐案列，同名字串不帶案例，屬整側級。
_RUN_IDENTITY_MISSING = "run identity missing"
_DAEMON_IDENTITY_MISSING = "daemon identity missing"
_DAEMON_MISMATCH = "daemon implementation mismatch"
_DAEMON_UNMEASURED = "deployed daemon unmeasured"
_CASE_SCOPED_VIOLATIONS = (_RUN_IDENTITY_MISSING, _DAEMON_IDENTITY_MISSING, _DAEMON_MISMATCH, _DAEMON_UNMEASURED)
_UNVERIFIED_SIDE = "suite artifact identity was not verified"
_UNVERIFIED_CASE = "identity of this case was not verified"
_UNVERIFIED_UNSCOPED = "source is not attributable to a verified case of this side"


@dataclass(frozen=True)
class SuiteRun:
    """單側 suite 執行結果及原始 runner 身分。"""

    status: str
    rc: int | None
    report_dir: Path
    identity: Mapping[str, Any]
    notes: tuple[str, ...]


def _read_case_rows(m: Any) -> dict[str, Mapping[str, Any]]:
    """讀取 manifest 凍結的案例表，不啟動 git 或其他子程序。"""
    path = Path(m.repo_root) / Path(m.case_list.path)
    try:
        document = yaml.safe_load(path.read_text(encoding="utf-8"))
    except (OSError, UnicodeError, yaml.YAMLError, RecursionError) as exc:
        raise ValueError(f"cannot read frozen cases: {type(exc).__name__}: {exc}") from exc
    if not isinstance(document, Mapping) or not isinstance(document.get("cases"), list):
        raise ValueError("frozen cases must contain a cases list")
    rows: dict[str, Mapping[str, Any]] = {}
    for index, row in enumerate(document["cases"]):
        if not isinstance(row, Mapping):
            raise ValueError(f"frozen cases[{index}] must be an object")
        case_id = row.get("case_id")
        suite = row.get("suite")
        if not isinstance(case_id, str) or not case_id or not isinstance(suite, str) or not suite:
            raise ValueError(f"frozen cases[{index}] has an invalid case_id or suite")
        if case_id in rows:
            raise ValueError(f"duplicate frozen case_id: {case_id}")
        rows[case_id] = row
    return rows


def _unique_notes(values: Sequence[str]) -> tuple[str, ...]:
    result: list[str] = []
    for value in values:
        if value not in result:
            result.append(value)
    return tuple(result)


def _finite_clock_value(value: Any) -> float | None:
    """安全轉換單調時鐘值；非數值、bool、溢位與非有限值均視為無效。"""
    if isinstance(value, bool) or not isinstance(value, (int, float)):
        return None
    try:
        converted = float(value)
    except (OverflowError, ValueError):
        return None
    return converted if math.isfinite(converted) else None


def _suite_budget(value: Any) -> float | None:
    """回傳合法的 suite timeout budget，供 adapter 與外層收尾共用。"""
    converted = _finite_clock_value(value)
    return converted if converted is not None and converted > 0 else None


def execution_environment(m: Any) -> tuple[dict[str, Any] | None, str | None]:
    """S-I：本段執行地點的環境佐證；回傳（寫進身分的佐證, 受控 note），兩者至多一個不是 ``None``。

    預設地點 EL-1（``m.execution_location`` 缺值或為 EL-1）不要求，回傳 ``(None, None)``。其他地點的 manifest 只是
    宣告，必須另有 ``SW_STAGE3_EXECUTION_EVIDENCE`` 指向的檔證明：schema 相符、記錄的地點等於宣告、有映像 ID 或
    VM ID、有旗標摘要；EL-4 改為本機靜默窗的規則（``_quiet_window``）。缺漏或不符時回傳 note，adapter 不得啟動
    任何子行程，整側 INFRA。note 不含路徑與檔案內容。
    """
    location = getattr(m, "execution_location", None)
    if location is None or location == DEFAULT_LOCATION:
        return None, None
    path = os.environ.get(EXECUTION_EVIDENCE_ENV)
    if not path:
        return None, "execution environment evidence is not configured"
    try:
        data = Path(path).read_bytes()
        document = json.loads(data.decode("utf-8"))
    except (OSError, ValueError, RecursionError) as exc:
        return None, f"execution environment evidence unreadable: {exception_label(exc)}"
    quiet_window = location == _QUIET_WINDOW_LOCATION
    known = (_QUIET_WINDOW_KEYS if quiet_window
             else {"schema_version", "execution_location", "flags_sha256", *_ENVIRONMENT_IDS})
    if (not isinstance(document, Mapping) or not set(document) <= known
            or document.get("schema_version") != EXECUTION_EVIDENCE_SCHEMA):
        return None, "execution environment evidence is invalid"
    if document.get("execution_location") != location:
        return None, "execution environment evidence differs from the declared location"
    evidence_sha256 = hashlib.sha256(data).hexdigest()
    if quiet_window:
        measured = _quiet_window(document)
        if measured is None:
            return None, "execution environment evidence has no valid quiet window measurement"
        return {"execution_location": location, **measured, "evidence_sha256": evidence_sha256}, None
    ids = {name: document[name] for name in _ENVIRONMENT_IDS if document.get(name) is not None}
    if not ids or any(not isinstance(value, str) or _ENVIRONMENT_ID_RE.fullmatch(value) is None
                      for value in ids.values()):
        return None, "execution environment evidence has no valid image or VM identity"
    flags = document.get("flags_sha256")
    if not isinstance(flags, str) or _SHA256_RE.fullmatch(flags) is None:
        return None, "execution environment evidence has no valid flags digest"
    return {"execution_location": location, **ids, "flags_sha256": flags, "evidence_sha256": evidence_sha256}, None


def _quiet_window(document: Mapping[str, Any]) -> dict[str, Any] | None:
    """EL-4：``cpu_count`` 為正整數、``loadavg_1m_start`` 為有限非負數且不高於 CPU 數；不成立時為 ``None``。"""
    cpu_count = document.get("cpu_count")
    load = document.get("loadavg_1m_start")
    if not isinstance(cpu_count, int) or isinstance(cpu_count, bool) or cpu_count <= 0:
        return None
    measured = _finite_clock_value(load)
    if measured is None or measured < 0 or measured > cpu_count:
        return None
    return {"cpu_count": cpu_count, "loadavg_1m_start": load}


def _aggregate_rc(values: Sequence[Any]) -> int | None:
    """彙總各次子程序 rc：任何不在 {0, 1} 的值優先，其次 1，再次 0；沒有合法值時為 None。"""
    valid = [value for value in values if isinstance(value, int) and not isinstance(value, bool)]
    if not valid:
        return None
    unusual = [value for value in valid if value not in {0, 1}]
    if unusual:
        return unusual[0]
    return 1 if 1 in valid else 0


def _merge_runs(report_dir: Path, runs: Sequence[SuiteRun]) -> SuiteRun:
    """依固定順序合併各 runner 結果：可核對 FAIL ＞ INFRA ＞ PASS；identity 的 runs 取聯集。

    NOT_APPLICABLE 案（Stage 3 N3）由 contract-blackbox adapter 只寫 NA 紀錄，不產生 status、rc、notes 或身分列，
    所以各 runner 的 status 與這裡的彙總只涵蓋實際執行的案（design-newwork §4.2 NA-11）。
    """
    if len(runs) == 1:
        return runs[0]
    statuses = [run.status for run in runs]
    if "FAIL" in statuses:
        status = "FAIL"
    elif all(value == "PASS" for value in statuses):
        status = "PASS"
    else:
        status = "INFRA_ERROR"
    identity: dict[str, Any] = {"runs": [], "deployed_content": [], "stage3_context": []}
    for run in runs:
        source = run.identity if isinstance(run.identity, Mapping) else {}
        for key in ("runs", "deployed_content", "stage3_context"):
            values = source.get(key)
            if isinstance(values, list):
                identity[key].extend(values)
        for key in ("evidence_layer", "execution_environment"):
            if key not in identity and source.get(key) is not None:
                identity[key] = source.get(key)
    notes = _unique_notes(tuple(note for run in runs for note in run.notes))
    return SuiteRun(status, _aggregate_rc([run.rc for run in runs]), report_dir, identity, notes)


def _write_json(path: Path, value: Mapping[str, Any]) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(json.dumps(value, ensure_ascii=False, sort_keys=True, indent=2) + "\n", encoding="utf-8")


def _endpoint_document(report_dir: Path, m: Any = None) -> dict[str, Any]:
    """由引擎實際記錄的 CLI 呼叫收集每案暫存端點；L2／L3 另把 ``m.endpoint`` 列為持久端點（L23-9）。"""
    ephemeral: dict[str, list[str]] = {key: [] for key in _ENDPOINT_KEYS}
    cli_paths = [
        *report_dir.glob("*/bridge/*/cli.ndjson"),
        *report_dir.glob("*/contract-blackbox/*/source/cli-observations.ndjson"),
    ]
    for cli_path in sorted(cli_paths):
        try:
            lines = cli_path.read_text(encoding="utf-8").splitlines()
        except (OSError, UnicodeError):
            continue
        for line in lines:
            try:
                record = json.loads(line)
            except (ValueError, RecursionError):
                continue
            argv = record.get("argv") if isinstance(record, Mapping) else None
            if not isinstance(argv, list):
                continue
            for index, token in enumerate(argv):
                if not isinstance(token, str):
                    continue
                value: Any = None
                if token in {"--socket", "--endpoint"} and index + 1 < len(argv):
                    value = argv[index + 1]
                elif isinstance(token, str) and token.startswith(("--socket=", "--endpoint=")):
                    value = token.partition("=")[2]
                if release_check._valid_endpoint(value) and value not in ephemeral["endpoints"]:
                    ephemeral["endpoints"].append(value)
    # 5B-1／5B-2 的 Linux local-process、D1 與 contract-blackbox 都沒有跨案例保留的端點、裝置或鎖；
    # contract-blackbox 以 env 指定、不在 argv 的 socket 收不到（SPEC-GAP）。
    # L23-9：L2／L3 本側 daemon 的 explicit endpoint 在案例結束後仍存在（直到 deactivate），列為持久端點；
    # 實體板裝置路徑由 manifest 的 release.device_paths 宣告，bench lock 只在引擎執行期間持有，都不列入。
    persistent: list[str] = []
    endpoint = getattr(m, "endpoint", None)
    if getattr(m, "layer", None) in {"l2", "l3"} and release_check._valid_endpoint(endpoint):
        persistent.append(endpoint)
    return {
        "endpoints": persistent,
        "device_paths": [],
        "lock_paths": [],
        "ephemeral": ephemeral,
    }


def _case_label(m: Any) -> str:
    """回傳文字中的案例清單；每個 id 都過 ``token_label``（manifest 的 case id 是自由字串）。"""
    case_ids = getattr(m, "case_ids", ())
    return ",".join(token_label(value) for value in case_ids) or "suite"


def run_side(
    m: Any,
    side: Any,
    inst: Any,
    *,
    run: Callable[..., Any],
    spawn: Callable[..., Any],
    now: Callable[[], str],
    probe: Any,
    not_before: int | None = None,
    clock: Callable[[], float] = time.monotonic,
) -> SuiteRun:
    """依凍結 cases.yaml 分派本側工作；尚未交付的 runner 一律 fail closed。"""
    try:
        raw_started_at = clock()
    except Exception:
        raw_started_at = None
    started_at = _finite_clock_value(raw_started_at)
    report_dir = Path(inst.report_dir).resolve()
    result = SuiteRun("INFRA_ERROR", None, report_dir, {}, ())
    outer_notes: list[str] = []
    try:
        report_dir.mkdir(parents=True, exist_ok=True)
        if started_at is None:
            result = SuiteRun("INFRA_ERROR", None, report_dir, {},
                              (f"suite timeout clock is invalid ({_case_label(m)})",))
        elif not m.case_ids:
            result = SuiteRun("INFRA_ERROR", None, report_dir, {}, ("empty case set",))
        elif m.candidate_context is None:
            result = SuiteRun("INFRA_ERROR", None, report_dir, {},
                              (f"run context unavailable (cases: {_case_label(m)})",))
        else:
            rows = _read_case_rows(m)
            grouped: dict[str, list[str]] = defaultdict(list)
            for case_id in m.case_ids:
                row = rows.get(case_id)
                if row is None:
                    raise ValueError(f"case is missing from frozen cases: {case_id}")
                grouped[str(row["suite"])].append(case_id)

            cases_by_runner: dict[str, list[str]] = {name: [] for name in _RUNNER_ORDER}
            for suite, case_ids in grouped.items():
                runner_name = RUNNER_BY_SUITE.get(suite)
                if runner_name in _SUPPORTED_RUNNERS:
                    cases_by_runner[runner_name].extend(case_ids)
                else:
                    outer_notes.append(
                        f"unsupported runner: {token_label(suite)} ({len(case_ids)} cases): "
                        f"{', '.join(token_label(value) for value in case_ids)}"
                    )

            # 順序固定 bridge → contract-blackbox，共用同一個 started_at／deadline（U11）。
            finished_runs: list[SuiteRun] = []
            for runner_name in _RUNNER_ORDER:
                runner_cases = cases_by_runner[runner_name]
                if not runner_cases:
                    continue
                if m.layer != _RUNNER_LAYERS[runner_name]:
                    outer_notes.append(
                        f"unsupported layer for {runner_name} runner: {m.layer} "
                        f"({', '.join(token_label(value) for value in runner_cases)})"
                    )
                    continue
                if runner_name == "bridge":
                    from . import l15_functest as adapter
                elif runner_name == "contract-blackbox":
                    from . import contract_blackbox as adapter
                elif runner_name == "regression":
                    from . import l2_regression as adapter
                else:
                    from . import l3_realhw as adapter
                finished_runs.append(adapter.run(
                    m, side, inst, run=run, spawn=spawn, now=now, probe=probe,
                    case_ids=tuple(runner_cases), not_before=not_before, clock=clock,
                    started_at=started_at,
                ))
                result = _merge_runs(report_dir, finished_runs)
            if not finished_runs and not outer_notes:
                outer_notes.append(f"no supported cases (cases: {_case_label(m)})")

            if outer_notes:
                combined_notes = _unique_notes((*result.notes, *outer_notes))
                status = "FAIL" if result.status == "FAIL" else "INFRA_ERROR"
                result = SuiteRun(status, result.rc, report_dir, result.identity, combined_notes)
    except (KeyboardInterrupt, SystemExit):
        raise
    except Exception as exc:
        status = "FAIL" if result.status == "FAIL" else "INFRA_ERROR"
        result = SuiteRun(
            status,
            result.rc,
            report_dir,
            result.identity,
            tuple(dict.fromkeys((*result.notes, f"run_side: {exception_label(exc)} ({_case_label(m)})"))),
        )
    finally:
        try:
            _write_json(report_dir / REPORT_ENDPOINTS, _endpoint_document(report_dir, m))
        except Exception as exc:
            note = f"endpoints.json write failed: {exception_label(exc)} (cases: {_case_label(m)})"
            status = "FAIL" if result.status == "FAIL" else "INFRA_ERROR"
            result = SuiteRun(status, result.rc, report_dir, result.identity,
                              tuple(dict.fromkeys((*result.notes, note))))
        budget = _suite_budget(getattr(getattr(m, "suite", None), "timeout_s", None))
        if budget is not None and started_at is not None:
            try:
                deadline = started_at + budget
                finished_at = _finite_clock_value(clock())
                if not math.isfinite(deadline) or finished_at is None:
                    note = f"suite timeout clock is invalid ({_case_label(m)})"
                elif finished_at > deadline:
                    note = f"suite timeout ({_case_label(m)})"
                else:
                    note = None
            except Exception:
                note = f"suite timeout clock is invalid ({_case_label(m)})"
            if note is not None:
                status = "FAIL" if result.status == "FAIL" else "INFRA_ERROR"
                result = SuiteRun(status, result.rc, report_dir, result.identity,
                                  tuple(dict.fromkeys((*result.notes, note))))
    return result


# ---------------------------------------------------------------- 硬體層的靜態預檢（T6-2 L2／L3 接線設計 GT-2）

# regression、reliability、wifi_llapi 等工具共用的鎖檔；模板寫別的路徑就和它們互斥不了。
SHARED_BENCH_LOCK = "~/.local/state/serialwrap/bench.lock"


@dataclass(frozen=True)
class BenchSettings:
    """執行器從凍結模板取得的 bench 設定；內容已經過 ``static_problems`` 的檢查。"""

    lock_path: str
    boards: tuple[Mapping[str, Any], ...]
    cross_os_probe_argv: tuple[str, ...]
    usbipd_exe: str | None


def _hardware_adapter(m: Any) -> Any:
    if m.layer == _RUNNER_LAYERS["regression"]:
        from . import l2_regression as adapter
    elif m.layer == _RUNNER_LAYERS["realhw"]:
        from . import l3_realhw as adapter
    else:
        raise ValueError("static precheck is only defined for l2 and l3")
    return adapter


def _planned_cases(m: Any, side: Any, case_ids: Sequence[str], notes: list[str]) -> tuple[str, ...] | None:
    """本側依凍結處置表會交給引擎的案；與 ``l23_common.select_cases`` 同一規則，但不寫 NA 紀錄。"""
    from .l15_functest import _side_plan

    plan = _side_plan(m, side)
    if plan is None:
        return tuple(case_ids)
    if isinstance(plan, str):
        notes.append(plan)
        return None
    known = {*plan.run_ids, *plan.na_rows, *plan.not_in_segment}
    undisposed = [case_id for case_id in case_ids if case_id not in known]
    if undisposed:
        notes.append(f"case has no disposition row: {', '.join(token_label(value) for value in undisposed)}")
        return None
    run_ids = set(plan.run_ids)
    return tuple(case_id for case_id in case_ids if case_id in run_ids)


def _argv_list(value: Any) -> tuple[str, ...] | None:
    """命令列設定；沒有設定時為空，形狀不合時回 None（字串不得被拆成單字元）。"""
    if value is None:
        return ()
    if not isinstance(value, (list, tuple)) or not all(isinstance(item, str) and item for item in value):
        return None
    return tuple(value)


def _board_problems(m: Any, document: Mapping[str, Any]) -> list[str]:
    """板子對照：模板的每塊板都要能和 manifest 宣告的裝置路徑互相核對；com 集合由 adapter 檢查。"""
    rows = document.get("boards")
    boards = {row.get("com"): row for row in rows if isinstance(row, Mapping)} if isinstance(rows, list) else {}
    problems: list[str] = []
    serials: list[str] = []
    busids: list[str] = []
    for index, com in enumerate(m.dut.boards):
        label = token_label(com)
        row = boards.get(com)
        if row is None:
            problems.append(f"board not in template: {label}")
            continue
        serial, device = row.get("serial"), row.get("device_by_id")
        if not isinstance(serial, str) or not serial or not isinstance(device, str) or not device:
            problems.append(f"board serial or device path not configured: {label}")
            continue
        serials.append(serial)
        declared = m.release.device_paths[index] if index < len(m.release.device_paths) else None
        if device != declared:
            problems.append(f"board device path differs from release device paths: {label}")
        if f"_{serial}-if" not in os.path.basename(device):
            problems.append(f"board serial does not match its device path: {label}")
        if m.layer == _RUNNER_LAYERS["realhw"]:
            busid = row.get("busid")
            if not isinstance(busid, str) or not busid:
                problems.append(f"board busid not configured: {label}")
            else:
                busids.append(busid)
    if len(set(serials)) != len(serials):
        problems.append("board serials are not unique")
    if len(set(busids)) != len(busids):
        problems.append("board busids are not unique")
    return problems


def _shared_lock_path(document: Mapping[str, Any]) -> str | None:
    """展開後等於共用鎖檔才回傳；只核對、不改值（鎖不同檔就擋不住其他 bench 工具）。"""
    configured = document.get("bench_lock_path")
    if not isinstance(configured, str):
        return None
    expected = os.path.expanduser(SHARED_BENCH_LOCK)
    return expected if os.path.isabs(expected) and os.path.expanduser(configured.strip()) == expected else None


def _static_document(m: Any, side: Any, notes: list[str]) -> dict[str, Any] | None:
    """選案與 adapter 的靜態檢查；全部成立才回傳凍結模板。"""
    adapter = _hardware_adapter(m)
    if not m.case_ids:
        notes.append("empty case set")
        return None
    rows = _read_case_rows(m)
    foreign = [case_id for case_id in m.case_ids
               if RUNNER_BY_SUITE.get(str(rows.get(case_id, {}).get("suite"))) != adapter.RUNNER]
    if foreign:
        # 交給引擎也只會整側 INFRA（``run_side`` 不分派），不必先動到硬體。
        notes.append(f"cases not runnable in this layer: {', '.join(token_label(value) for value in foreign)}")
        return None
    planned = _planned_cases(m, side, m.case_ids, notes)
    if planned is None:
        return None
    return adapter.static_checks(m, m.case_ids, planned, notes)


def static_problems(m: Any, side: Any) -> tuple[str, ...]:
    """GT-2：取得 bench 鎖之前查得出來的問題；空的才可以繼續。不執行外部命令、不寫檔。

    adapter 執行前照常再查一次。讀取失敗也是問題，不拋例外；文字只放受控字串與型別名。
    """
    notes: list[str] = []
    try:
        document = _static_document(m, side, notes)
        if document is not None:
            notes.extend(_board_problems(m, document))
            if _shared_lock_path(document) is None:
                notes.append("bench lock path is not the shared bench lock")
            probe_argv = _argv_list(document.get("cross_os_probe_argv"))
            if probe_argv is None:
                notes.append("cross-os holder check argv is invalid")
            elif not probe_argv and m.layer == _RUNNER_LAYERS["realhw"]:
                notes.append("cross-os holder check not configured")
        elif not notes:
            notes.append("static precheck returned no template")
    except Exception as exc:
        notes.append(f"static precheck failed: {exception_label(exc)}")
    return _unique_notes(notes)


def bench_settings(m: Any) -> BenchSettings:
    """``static_problems`` 兩側都通過後才呼叫：取出執行器自己要用的 bench 設定。

    模板再讀一次並核對凍結的 SHA，因此與檢查過的是同一份內容；不符時拋例外，由呼叫端判 INFRA。
    """
    document = _static_document(m, m.sides[0], [])
    lock_path = _shared_lock_path(document) if document is not None else None
    probe_argv = _argv_list(document.get("cross_os_probe_argv")) if document is not None else None
    if document is None or lock_path is None or probe_argv is None:
        raise ValueError("bench settings are not available")
    usbipd_exe = document.get("usbipd_exe")
    return BenchSettings(
        lock_path=lock_path,
        boards=tuple(dict(board) for board in document["boards"]),
        cross_os_probe_argv=probe_argv,
        usbipd_exe=usbipd_exe if isinstance(usbipd_exe, str) and usbipd_exe else None,
    )


def release_match_paths(m: Any, side: Any) -> tuple[str, ...]:
    """列出側別 daemon、CLI 與 bundle 內宣告的 daemon entry 映像。"""
    paths = [str(side.daemon_exe), os.path.realpath(side.cli_exe)]
    bundle = Path(side.bundle_dir).resolve()
    components = side.manifest_doc.get("components") if isinstance(side.manifest_doc, Mapping) else None
    daemon = components.get("daemon") if isinstance(components, Mapping) else None
    entries = daemon.get("entry") if isinstance(daemon, Mapping) else None
    if isinstance(entries, (list, tuple)):
        for entry in entries:
            if not isinstance(entry, str) or not entry or entry.startswith("-"):
                continue
            try:
                candidate = (bundle / Path(entry)).resolve(strict=True)
                candidate.relative_to(bundle)
                if candidate.is_file():
                    paths.append(os.path.realpath(candidate))
            except (OSError, RuntimeError, ValueError):
                continue
    unique: list[str] = []
    for value in paths:
        if value not in unique:
            unique.append(value)
    return tuple(unique)


def _nested(value: Any, *keys: str) -> Any:
    current = value
    for key in keys:
        if not isinstance(current, Mapping):
            return None
        current = current.get(key)
    return current


def _append_once(values: list[str], value: str) -> None:
    if value not in values:
        values.append(value)


def _run_rows(identity: Mapping[str, Any]) -> list[Mapping[str, Any]]:
    rows = identity.get("runs")
    if not isinstance(rows, list):
        return []
    return [row for row in rows if isinstance(row, Mapping)]


def _deployed_brackets(identity: Mapping[str, Any], rows: Sequence[Mapping[str, Any]]) -> list[Any]:
    if rows:
        return [row.get("deployed_content") for row in rows]
    value = identity.get("deployed_content")
    return value if isinstance(value, list) else [value]


def _case_violation(problem: str, case_id: Any) -> str:
    """單案級違規字串：``<固定前綴>: <case>``。"""
    return f"{problem}: {token_label(case_id)}"


def _unverified_cases(violations: Any, case_ids: frozenset[str]) -> frozenset[str] | None:
    """違規全部是單案級時回傳違規案例；有任何整側級、認不得的字串，或清單是空的（核對沒完成）時回傳 ``None``。

    前綴之後的整段必須等於凍結集合內的案例，不切割字串：偽造的後綴、多餘的字元與不在集合內的案例都算整側級。
    """
    if not isinstance(violations, (list, tuple)) or not violations:
        return None
    # ``token_label`` 不能原樣印出的案例，違規字串只會是 ``<withheld>``，無從得知是哪一案，因此不列入可對應的案例。
    scoped = {_case_violation(problem, case_id): case_id for problem in _CASE_SCOPED_VIOLATIONS
              for case_id in case_ids if token_label(case_id) != WITHHELD}
    if any(not isinstance(value, str) or value not in scoped for value in violations):
        return None
    return frozenset(scoped[value] for value in violations)


def partition_side_findings(
    label: str,
    case_ids: Any,
    violations: Any,
    found: Mapping[str, Any],
) -> tuple[dict[str, list[Any]], list[dict[str, Any]], list[tuple[Any, str]]]:
    """身分核對沒有通過的一側，把單側收集的結果分成「照已核實處理」與「列未核實」（s3.md 2026-12-22 登記規則）。

    只在 ``identity_verified`` 為 false 時呼叫；正常登記與中斷後補登用同一個判斷。本函式不做任何 I/O，``violations``
    與 ``case_ids`` 是什麼值都不拋例外（在登記途中拋錯會連補登一起失敗，遺失來源）。
    回傳（照已核實處理的 ``found`` 子集, 附 ``unverified_reason`` 的未核實來源列, 未核實安全 token 與理由）：

    - 只有單案級違規：違規案例、不在凍結集合的案例列未核實，其餘照已核實處理；
    - 有任何整側級或認不得的違規，或核對沒完成（``violations`` 為空）：全部列未核實。

    安全 token 的形狀是 ``<側>:<case>:<invariant>``。案例名或 invariant 含冒號時可能對到不只一案，所有對得上的案例
    都已核實才算已核實；對不上任何凍結案例（含沒有案例欄）一律未核實。
    """
    known = case_ids if isinstance(case_ids, (list, tuple)) else ()
    frozen = frozenset(value for value in known if isinstance(value, str))
    unverified = _unverified_cases(violations, frozen)

    def refusal(cases: Sequence[Any]) -> str | None:
        """這筆來源不能照已核實處理的理由；``None`` 表示可以。"""
        if unverified is None:
            return _UNVERIFIED_SIDE
        if any(case in unverified for case in cases):
            return _UNVERIFIED_CASE
        return None if cases else _UNVERIFIED_UNSCOPED

    trusted: dict[str, list[Any]] = {"failures": [], "unverified_failures": [], "safety_violations": []}
    rows: list[dict[str, Any]] = []
    for key in ("failures", "unverified_failures"):
        for row in found[key]:
            why = refusal([case for case in frozen if case == row.get("case")])
            if why is None:
                trusted[key].append(row)
            else:
                rows.append({**row, "unverified_reason": why})
    tokens: list[tuple[Any, str]] = []
    for token in found["safety_violations"]:
        why = refusal([case for case in frozen if isinstance(token, str) and token.startswith(f"{label}:{case}:")])
        if why is None:
            trusted["safety_violations"].append(token)
        else:
            tokens.append((token, why))
    return trusted, rows, tokens


def _blackbox_identity_gaps(m: Any, side: Any, rows: Sequence[Mapping[str, Any]]) -> list[str]:
    """NA-12（design-newwork §4.2、§11 U-13）：L1.5 contract-blackbox 每個應實際執行的案都要有身分列。

    免列的只有本側依 manifest 角色適用的 NOT_APPLICABLE 清單案，清單取自 ``m.tools`` 凍結的規則檔，與 adapter
    跳過時用的是同一份（``contract_blackbox.not_applicable_cases``）；不依「缺 run 目錄」或 identity 自報推斷。
    清單無法確立時不排除任何案（fail closed）。bridge 案維持 5B-1 的判定（身分列逐 run 產生、缺 run 由 adapter
    記 note），不在此逐案檢查。所有案都有身分列時不讀任何檔。
    """
    if getattr(m, "layer", None) != "l1.5":
        return []
    present = {row.get("case_id") for row in rows if isinstance(row.get("case_id"), str)}
    absent = [case_id for case_id in getattr(m, "case_ids", ()) or () if case_id not in present]
    if not absent:
        return []
    try:
        case_rows = _read_case_rows(m)
    except Exception:
        return ["run identity unverifiable: frozen cases unreadable"]
    blackbox = [
        case_id for case_id in absent
        if RUNNER_BY_SUITE.get(str(case_rows[case_id].get("suite")) if case_id in case_rows else "")
        == "contract-blackbox"
    ]
    if not blackbox:
        return []
    from . import contract_blackbox

    listed = contract_blackbox.not_applicable_cases(m, side)
    return [
        _case_violation(_RUN_IDENTITY_MISSING, case_id)
        for case_id in blackbox
        if listed is None or case_id not in listed
    ]


def under_test_rows(rows: Any) -> list[Any]:
    """ID-6、S-H：受測 daemon 的量測列。只排除明確宣告 ``role: auxiliary`` 的列，沒有 role 或不認得的一律當受測。"""
    if not isinstance(rows, (list, tuple)):
        return []
    return [row for row in rows if not (isinstance(row, Mapping) and row.get("role") == "auxiliary")]


def measured_implementation(side: Any, rows: Sequence[Any]) -> str | None:
    """ID-3：受測 daemon 量測列的實作；每一筆都經共用分類器判定且結果相同才採用，否則（含零筆）為 ``None``。

    bundle 根取本側凍結的 ``side.bundle_dir``：T3 已確認受測 CLI 就是該目錄的 CLI 元件，所以執行時的安裝目錄與它
    相同；部署樹是否相符由 ``deployed tree mismatch`` 另外核對。
    """
    results = {daemon_identity.classify(row, side.manifest_doc, side.bundle_dir)[0] for row in rows}
    return next(iter(results)) if len(results) == 1 else None


def _in_source_build(row: Any, source_builds: Any) -> bool:
    """DP-12：這筆量測的 image 是否位於本次建置的 daemon bundle 目錄內（建置紀錄所列 manifest 的所在目錄）。

    依路徑階層比較，不是字串前綴：``bundle-other`` 不算在 ``bundle`` 內。量測有錯誤或沒有建置紀錄都不成立。
    """
    image = row.get("image_path") if isinstance(row, Mapping) else None
    if not isinstance(image, str) or "\0" in image or not os.path.isabs(image) or row.get("error") is not None:
        return False
    actual = Path(os.path.realpath(image))
    for build in source_builds if isinstance(source_builds, (list, tuple)) else ():
        if not isinstance(build, Mapping) or build.get("component") != "daemon":
            continue
        manifest = build.get("manifest_path")
        if (isinstance(manifest, str) and "\0" not in manifest and os.path.isabs(manifest)
                and Path(os.path.realpath(manifest)).parent in actual.parents):
            return True
    return False


def _l15_daemon_violations(side: Any, row: Mapping[str, Any], declared: Any, *, source_built: bool,
                           daemonless: bool = False) -> list[str]:
    """ID-3、ID-4、DP-12：一筆 L1.5 身分列的 daemon 實測核對；兩側同一規則，不看 runner 自報的標籤。

    contract-blackbox 讀 harness 每次啟動 daemon 寫的身分列，bridge 讀 func-test 的 ``deployed_content.daemon_live``。
    沒有任何受測量測時分別記 ``daemon identity missing: <case>``、``deployed daemon unmeasured: <case>``。每一筆受測
    量測都要分類為本側 manifest 宣告的實作，否則記 ``daemon implementation mismatch: <case>``；處置登記 daemon 為
    ``source_commit_build`` 的案（``source_built``）不是本側 artifact，改為每一筆都要位於本次建置目錄內。

    contract-blackbox 的零列（ID-4）：沒有任何受測列時只記 missing，不再為同一原因多記 mismatch；凍結處置標
    ``daemonless``（``daemonless``）且身分檔確實一列都沒有（含 auxiliary 列：有列就是有啟動 daemon）時不記違規。
    有列時一律照常核對，登記與否不影響。
    """
    case_id = row.get("case_id")
    if row.get("runner") == "contract-blackbox":
        recorded = row.get("daemon_identity")
        rows = under_test_rows(recorded)
        if not rows:
            if daemonless and isinstance(recorded, (list, tuple)) and not recorded:
                return []
            return [_case_violation(_DAEMON_IDENTITY_MISSING, case_id)]
        missing = _DAEMON_IDENTITY_MISSING
    else:
        rows = under_test_rows(_nested(row, "deployed_content", "daemon_live"))
        missing = _DAEMON_UNMEASURED
    violations = [] if rows else [_case_violation(missing, case_id)]
    if source_built:
        matched = bool(rows) and all(_in_source_build(item, row.get("source_builds")) for item in rows)
    else:
        matched = declared in (daemon_identity.PYTHON, daemon_identity.RUST) and (
            measured_implementation(side, rows) == declared)
    if not matched:
        violations.append(_case_violation(_DAEMON_MISMATCH, case_id))
    return violations


def _source_built_daemon_cases(m: Any, side: Any, rows: Sequence[Mapping[str, Any]]) -> frozenset[str]:
    """DP-12：凍結處置登記受測 daemon 為 ``source_commit_build`` 的案；沒有 contract-blackbox 身分列時不讀檔。"""
    if not any(row.get("runner") == "contract-blackbox" for row in rows):
        return frozenset()
    from . import contract_blackbox

    return contract_blackbox.source_built_daemon_cases(m, side)


def _daemonless_daemon_cases(m: Any, side: Any, rows: Sequence[Mapping[str, Any]]) -> frozenset[str]:
    """ID-4：凍結處置標 ``daemonless`` 的案；沒有 contract-blackbox 身分列、處置沒有凍結或無法確立時為空集合。

    空集合的結果是零列照記 missing（fail closed）；授權只來自凍結處置，不採信 run 身分列自己帶的註記。
    """
    if not any(row.get("runner") == "contract-blackbox" for row in rows):
        return frozenset()
    from . import contract_blackbox

    return contract_blackbox.daemonless_cases(m, side)


def _no_case_executed(m: Any, side: Any, identity: Mapping[str, Any]) -> bool:
    """C-1（D-PR1b 裁定第 6 點）：L2／L3 本側依凍結處置沒有任何案交給引擎，而且確實沒有任何執行紀錄。

    依據是處置，不是「身分列是空的」：處置無法確立、沒有凍結，或有任何一案應執行時回 ``False``，照常要求身分。
    """
    if getattr(m, "layer", None) not in {"l2", "l3"} or any(
            identity.get(key) for key in ("runs", "deployed_content", "stage3_context")):
        return False
    from . import contract_blackbox

    skipped = contract_blackbox.not_applicable_cases(m, side)
    case_ids = getattr(m, "case_ids", ()) or ()
    return bool(case_ids) and bool(skipped) and all(case_id in skipped for case_id in case_ids)


def identity_checked(m: Any, side: Any, run: SuiteRun) -> bool:
    """RN-3：本側有沒有案交給引擎、因而有身分可以核對。

    ``verify_run_identity`` 對「一案都沒跑」回空清單，那只表示沒有違規，不表示核對過；呼叫端兩者都成立才能宣稱已核實。
    """
    return not _no_case_executed(m, side, run.identity)


def _daemon_live_violations(deployed: Any) -> list[str]:
    """L23-6：L2／L3 的 live daemon 量測必須有起點與終點兩筆，且每筆都在安裝目錄內、沒有量測錯誤。

    pid 改變（例如 D1 (a) 的本側 daemon 重啟）本身不算違規（§12.2 C-33）；image 是否為本側 daemon
    由 L23-5 的分類結果判定。
    """
    live = deployed.get("daemon_live") if isinstance(deployed, Mapping) else None
    if not isinstance(live, list):
        return [_DAEMON_UNMEASURED]
    start = deployed.get("start")
    install = start.get("install_dir") if isinstance(start, Mapping) else None
    violations: list[str] = []
    if len(live) < 2:
        violations.append(_DAEMON_UNMEASURED)
    for record in live:
        if not isinstance(record, Mapping):
            if _DAEMON_UNMEASURED not in violations:
                violations.append(_DAEMON_UNMEASURED)
            continue
        # v053 E3：以 py/bin/python3 啟動檔啟動的 Python daemon，image 是主機直譯器（量測的 in_install 為 False）；
        # argv[0] 是起點安裝目錄內的啟動檔才算在安裝目錄內（daemon_identity.launcher_in_install）。
        in_install = record.get("in_install") is True or daemon_identity.launcher_in_install(record, install)
        if not in_install or record.get("error") is not None:
            if "deployed daemon outside install" not in violations:
                violations.append("deployed daemon outside install")
    return violations


def verify_run_identity(
    m: Any,
    side: Any,
    run: SuiteRun,
    *,
    expected_trees: Mapping[str, str],
) -> list[str]:
    """核對原始 runner 報告中的 artifact、context 與實際部署樹。

    身分列只列實際執行的 run（NA-12）：本側依凍結清單不執行的 NOT_APPLICABLE 案沒有身分列，不因此報錯；
    其他 contract-blackbox 案缺身分列時記 ``run identity missing: <case>``。

    回傳的字串分兩級，由 ``partition_side_findings`` 判讀：``_CASE_SCOPED_VIOLATIONS`` 前綴帶凍結案例者只影響該案，
    其餘（CLI／daemon SHA、release、context、部署樹等）影響整側。不論哪一級，本側都是未通過核對。

    L2／L3 本側沒有任何案交給引擎時（C-1）沒有受測物可核對，回傳空清單。這只表示「不要求」，不表示已核對。
    """
    violations: list[str] = []
    identity = run.identity if isinstance(run.identity, Mapping) else {}
    if _no_case_executed(m, side, identity):
        return violations
    rows = _run_rows(identity)
    source_built = _source_built_daemon_cases(m, side, rows) if m.layer == "l1.5" else frozenset()
    daemonless = _daemonless_daemon_cases(m, side, rows) if m.layer == "l1.5" else frozenset()
    components = side.manifest_doc.get("components") if isinstance(side.manifest_doc, Mapping) else None
    expected_cli = _nested(components, "cli", "sha256")
    expected_daemon_impl = _nested(components, "daemon", "implementation")
    expected_daemon_sha = _nested(components, "daemon", "launcher", "sha256")
    expected_release_sha = getattr(side.release_manifest, "sha256", None)

    if not rows:
        if m.layer == "l1.5":
            _append_once(violations, "cli sha256 mismatch")
            _append_once(violations, "daemon sha256 mismatch")
            _append_once(violations, "release manifest mismatch")
            _append_once(violations, "run context missing")
        else:
            _append_once(violations, "cli not pinned")
    for gap in _blackbox_identity_gaps(m, side, rows):
        _append_once(violations, gap)

    context_expected = None
    if m.candidate_context is not None and isinstance(m.candidate_context_doc, Mapping):
        context_expected = {
            "sha256": m.candidate_context.sha256,
            "context": dict(m.candidate_context_doc),
        }
    contexts_seen = 0
    for row in rows:
        artifacts = row.get("artifacts")
        if not isinstance(artifacts, Mapping):
            artifacts = {}
        actual_cli = _nested(artifacts, "cli", "sha256")
        if not isinstance(expected_cli, str) or actual_cli != expected_cli:
            _append_once(violations, "cli sha256 mismatch")

        daemon = artifacts.get("daemon")
        if not isinstance(daemon, Mapping):
            daemon = {}
        actual_impl = daemon.get("implementation")
        if m.layer in {"l2", "l3"}:
            # L23-5（處置表設計 §6.2）：兩側都依本側 manifest 宣告比對（A 須 python、B 須 rust）；
            # adapter 由共用分類器得到的 None 一律不符。
            if (expected_daemon_impl not in {"python", "rust"} or actual_impl is None
                    or actual_impl != expected_daemon_impl):
                _append_once(violations, _DAEMON_MISMATCH)
        else:
            # ID-3：L1.5 兩側都以實測分類核對；身分列的 implementation 只供報告，不參與判定。
            for violation in _l15_daemon_violations(side, row, expected_daemon_impl,
                                                    source_built=row.get("case_id") in source_built,
                                                    daemonless=row.get("case_id") in daemonless):
                _append_once(violations, violation)
        actual_daemon_sha = daemon.get("sha256")
        if not isinstance(expected_daemon_sha, str) or actual_daemon_sha != expected_daemon_sha:
            _append_once(violations, "daemon sha256 mismatch")

        actual_release_sha = artifacts.get("release_manifest_sha256")
        if (not isinstance(actual_release_sha, str) or not isinstance(expected_release_sha, str)
                or actual_release_sha != expected_release_sha):
            _append_once(violations, "release manifest mismatch")

        if m.layer in {"l2", "l3"}:
            cli_identity = row.get("cli_identity")
            if not isinstance(cli_identity, Mapping) or cli_identity.get("pinned") is not True:
                _append_once(violations, "cli not pinned")
            for violation in _daemon_live_violations(row.get("deployed_content")):
                _append_once(violations, violation)

        stage3_context = row.get("stage3_context")
        if stage3_context is None:
            _append_once(violations, "run context missing")
        else:
            contexts_seen += 1
            if (context_expected is None or not isinstance(stage3_context, Mapping)
                    or dict(stage3_context) != context_expected):
                _append_once(violations, "run context mismatch")

    if rows and contexts_seen != len(rows):
        _append_once(violations, "run context missing")

    brackets = _deployed_brackets(identity, rows)
    if not brackets or any(not isinstance(item, Mapping) for item in brackets):
        _append_once(violations, "deployed content unmeasured")
        return violations

    measured_pairs: list[tuple[str, str]] = []
    for bracket in brackets:
        pair_values: list[tuple[str, str]] = []
        valid = True
        for endpoint in ("start", "end"):
            measurement = bracket.get(endpoint)
            if not isinstance(measurement, Mapping) or measurement.get("error") is not None:
                valid = False
                continue
            bundle_tree = measurement.get("bundle_tree_sha256")
            runtime_tree = measurement.get("runtime_tree_sha256")
            if not isinstance(bundle_tree, str) or not bundle_tree or not isinstance(runtime_tree, str) or not runtime_tree:
                valid = False
                continue
            pair_values.append((bundle_tree, runtime_tree))
        if not valid or len(pair_values) != 2:
            _append_once(violations, "deployed content unmeasured")
            continue
        if pair_values[0] != pair_values[1]:
            _append_once(violations, "deployed content changed during suite")
        measured_pairs.extend(pair_values)

    if measured_pairs and any(pair != measured_pairs[0] for pair in measured_pairs[1:]):
        _append_once(violations, "deployed content changed during suite")
    expected_pair = (
        expected_trees.get("bundle_tree_sha256") if isinstance(expected_trees, Mapping) else None,
        expected_trees.get("runtime_tree_sha256") if isinstance(expected_trees, Mapping) else None,
    )
    if (not measured_pairs or not all(isinstance(value, str) and value for value in expected_pair)
            or any(pair != expected_pair for pair in measured_pairs)):
        _append_once(violations, "deployed tree mismatch")
    return violations


__all__ = ["BenchSettings", "EXECUTION_EVIDENCE_ENV", "EXECUTION_EVIDENCE_SCHEMA", "REPORT_ENDPOINTS",
           "RUNNER_BY_SUITE", "SHARED_BENCH_LOCK", "SuiteRun", "bench_settings", "execution_environment",
           "identity_checked", "measured_implementation", "partition_side_findings", "release_match_paths",
           "run_side", "static_problems", "under_test_rows", "verify_run_identity"]
