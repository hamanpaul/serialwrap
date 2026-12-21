"""Stage 3 各案例 runner 的 suite adapter 共用介面。"""

from __future__ import annotations

import json
import math
import os
import time
from collections import defaultdict
from collections.abc import Mapping, Sequence
from dataclasses import dataclass
from pathlib import Path
from typing import Any, Callable

import yaml

from tools.stage3 import release_check
from tools.stage3.safe_text import exception_label, token_label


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
        if "evidence_layer" not in identity and source.get("evidence_layer") is not None:
            identity["evidence_layer"] = source.get("evidence_layer")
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
        f"run identity missing: {token_label(case_id)}"
        for case_id in blackbox
        if listed is None or case_id not in listed
    ]


def _daemon_live_violations(deployed: Any) -> list[str]:
    """L23-6：L2／L3 的 live daemon 量測必須有起點與終點兩筆，且每筆都在安裝目錄內、沒有量測錯誤。

    pid 改變（例如 D1 (a) 的本側 daemon 重啟）本身不算違規（§12.2 C-33）；image 是否為本側 daemon
    由 L23-5 的分類結果判定。
    """
    live = deployed.get("daemon_live") if isinstance(deployed, Mapping) else None
    if not isinstance(live, list):
        return ["deployed daemon unmeasured"]
    violations: list[str] = []
    if len(live) < 2:
        violations.append("deployed daemon unmeasured")
    for record in live:
        if not isinstance(record, Mapping):
            if "deployed daemon unmeasured" not in violations:
                violations.append("deployed daemon unmeasured")
            continue
        if record.get("in_install") is not True or record.get("error") is not None:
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
    """
    violations: list[str] = []
    identity = run.identity if isinstance(run.identity, Mapping) else {}
    rows = _run_rows(identity)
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
                _append_once(violations, "daemon implementation mismatch")
        elif expected_daemon_impl == "rust" and actual_impl != "rust":
            # L1.5 維持「只在預期 rust 時才比」，兩側比對留給 D-PR3（ID-3）。
            _append_once(violations, "daemon implementation mismatch")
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


__all__ = ["REPORT_ENDPOINTS", "RUNNER_BY_SUITE", "SuiteRun", "release_match_paths", "run_side",
           "verify_run_identity"]
